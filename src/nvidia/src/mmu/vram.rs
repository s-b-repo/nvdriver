//! Selected GV100 framebuffer ranges and unpublished allocation ownership.
//! LOCAL_MEMORY_RANGE is the original041679/043988 source, not BAR1 length.
//! Owning an arena does not initialize DRAM, scrub VPR, stop engines, or remove
//! OS framebuffer users. A kernel supplier must prove those before admission.
use super::pramin::Registers;
use core::{
    num::NonZeroU64,
    sync::atomic::{AtomicU64, Ordering},
};
use nv_rs_abi::NvStatus;
/// Register read by the original `_nv041679rm` local-memory-size HAL.
pub const LOCAL_MEMORY_RANGE: u32 = 0x0010_0ce0;
static NEXT: AtomicU64 = AtomicU64::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    pub end: u64,
}
impl Range {
    fn overlap(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Register(NvStatus),
    VprScrubRequired,
    Geometry,
    Busy,
    Capacity,
    Invalid,
    Foreign,
}
/// Original041679: register100ce0, ECC consumes one-sixteenth of the lower
/// range. This is addressable usable size, not a proof of trained/live memory.
pub fn usable_bytes(raw: u32) -> u64 {
    let bytes = u64::from((raw >> 4) & 0x3f) << ((raw & 15) + 20);
    if raw & (1 << 30) != 0 {
        bytes / 16 * 15
    } else {
        bytes
    }
}

/// Read the original local-memory-size HAL through a caller-owned register reader.
///
/// The caller selects the matching HAL and holds its register lock. This performs
/// one read, preserves the reader's error, and does not infer capacity from BAR1.
/// Zero remains zero, as in `_nv041679rm`; this does not establish DRAM readiness
/// or subtract firmware, display, or allocator reservations.
pub fn read_usable_bytes<E>(read: impl FnOnce(u32) -> Result<u32, E>) -> Result<u64, E> {
    read(LOCAL_MEMORY_RANGE).map(usable_bytes)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Discovered {
    bytes: u64,
    partitions: u32,
    wpr: [Option<Range>; 2],
}
impl Discovered {
    pub fn bytes(self) -> u64 {
        self.bytes
    }
    pub fn partitions(self) -> u32 {
        self.partitions
    }
    pub fn protected(self) -> [Option<Range>; 2] {
        self.wpr
    }
    /// Returns a copy whose addressable VRAM size is clamped downward to `limit_mb` MiB
    /// (`0` = unclamped) while preserving partition count and hardware WPR ranges.
    #[inline]
    pub const fn with_vram_limit_mb(mut self, limit_mb: u32) -> Self {
        self.bytes = clamp_vram_bytes(self.bytes, limit_mb);
        self
    }
}
/// 3-tier VRAM sizing across Maxwell–Blackwell (`_nv005925rm`):
/// - Maxwell (`GM10x`/`GM20x`, `_nv041677rm`): `NV_PFB_FBPA_CSTATUS` (`0x10f20c`, MB in `[19:0]`).
/// - Pascal/Volta/Turing (`GP10x`/`GV100`/`TU10x`, `_nv041679rm`): `0x100ce0` bitfield (`usable_bytes`).
/// - Ampere+ (`GA100+`, `_nv041678rm`): `0x1183a4` (MB in `[19:0]` `<< 20`).
pub fn read_vram_bytes_for_family(
    family: crate::gpu::chip_arch::ArchFamily,
    mut read32: impl FnMut(u32) -> Option<u32>,
) -> Option<u64> {
    use crate::gpu::chip_arch::ArchFamily;
    let valid = |v: u32| v != 0 && v != 0xffff_ffff && (v >> 20) != 0xbad;
    let bytes = match family {
        ArchFamily::Maxwell1 | ArchFamily::Maxwell2 => {
            if let Some(raw) = read32(0x0010_f20c).filter(|&v| valid(v)) {
                let mb = u64::from(raw & 0x000f_ffff);
                if mb >= 64 {
                    mb << 20
                } else {
                    usable_bytes(read32(0x0010_0ce0).filter(|&v| valid(v))?)
                }
            } else {
                usable_bytes(read32(0x0010_0ce0).filter(|&v| valid(v))?)
            }
        }
        ArchFamily::Pascal | ArchFamily::Volta | ArchFamily::Turing => {
            usable_bytes(read32(0x0010_0ce0).filter(|&v| valid(v))?)
        }
        ArchFamily::Ampere
        | ArchFamily::Ada
        | ArchFamily::Hopper
        | ArchFamily::Blackwell1
        | ArchFamily::Blackwell2
        | ArchFamily::Rubin => {
            let raw = read32(0x0011_83a4).filter(|&v| valid(v))?;
            u64::from(raw & 0x000f_ffff) << 20
        }
    };
    if (0x0400_0000..=(1u64 << 42)).contains(&bytes) {
        Some(bytes)
    } else {
        None
    }
}

/// Clamps detected physical VRAM size downward when an opt-in `vram_limit_mb` override is set
/// (`#174`: allows unlocked CMP 100-100 / CMP 170HX cards with defective upper HBM banks to clamp
/// cleanly to their verified good ceiling as a single source of truth; never exceeds `detected_bytes`).
#[inline]
pub const fn clamp_vram_bytes(detected_bytes: u64, limit_mb: u32) -> u64 {
    if limit_mb == 0 {
        return detected_bytes;
    }
    let limit_bytes = (limit_mb as u64) << 20;
    if limit_bytes < detected_bytes {
        limit_bytes
    } else {
        detected_bytes
    }
}

/// Resolves the effective VRAM limit in MiB for a PCI BDF, preferring a per-BDF entry in
/// `vram_limit_mb_map` (e.g. `"0000:41:00.0=40960,42:00.0=0"`) over the global `vram_limit_mb`.
///
/// An explicit `=0` entry disables clamping for that specific board even when a global
/// ceiling is set.
pub fn effective_vram_limit_mb_for_bdf(
    global_limit_mb: u32,
    map_spec: &[u8],
    domain: u16,
    bus: u8,
    dev: u8,
    func: u8,
) -> u32 {
    if !map_spec.is_empty() {
        crate::gpu::hbm_clock::parse_bdf_clock_override_bytes(map_spec, domain, bus, dev, func)
            .unwrap_or(global_limit_mb)
    } else {
        global_limit_mb
    }
}

/// Clamps a GSP-RM client heap end address `[heap_base, natural_last]` downward to an
/// absolute VRAM ceiling of `limit_mb` MiB (`limit_bytes - 1`) while leaving WPR2 / FRTS /
/// internal top-of-VRAM allocations intact (`#174`: single source of truth for `client_last`,
/// `Node` allocator, `FB_GET_INFO_V2`, and `NVOS32_FUNCTION_INFO`).
///
/// Returns `None` if `natural_last < heap_base` or the configured ceiling falls below
/// `heap_base` (empty client heap), so callers reject or avoid publishing an inverted range.
#[inline]
pub const fn clamp_client_heap_last(
    heap_base: u64,
    natural_last: u64,
    limit_mb: u32,
) -> Option<u64> {
    if natural_last < heap_base {
        return None;
    }
    if limit_mb == 0 {
        return Some(natural_last);
    }
    let ceiling = ((limit_mb as u64) << 20).saturating_sub(1);
    if ceiling < heap_base {
        return None;
    }
    Some(if ceiling < natural_last {
        ceiling
    } else {
        natural_last
    })
}

/// Computes the effective `vram_limit_bytes` cap for `NV2080_CTRL_CMD_FB_GET_INFO_V2`
/// `RAM_SIZE` patching on GSP-RM GPUs: returns `0` when no limit is configured (`limit_mb == 0`)
/// or physical framebuffer size is unknown, and otherwise bounds `limit_mb << 20` by the physical
/// framebuffer size (`physical_fb_bytes`) so an oversized limit neither inflates `RAM_SIZE` past
/// installed VRAM nor lowers a valid firmware `RAM_SIZE` to the smaller client-heap size.
#[inline]
pub const fn effective_vram_limit_bytes(physical_fb_bytes: u64, limit_mb: u32) -> u64 {
    if limit_mb == 0 || physical_fb_bytes == 0 {
        return 0;
    }
    let configured = (limit_mb as u64) << 20;
    if configured < physical_fb_bytes {
        configured
    } else {
        physical_fb_bytes
    }
}

/// Computes `(vram_cursor, vram_floor, video_last)` for a GV100-class VRAM ceiling:
/// - `vram_usable == 0` (unprobed fallback): assumes 32 GiB (`0x8_0000_0000`).
/// - `vram_usable >= 1 GiB`: reserves top 48 MiB (`0x0300_0000`) for placement/PMU/WPR,
///   places the internal downward allocator in `[top - 512 MiB .. top - 48 MiB)`, and
///   exposes `[0 .. top - 512 MiB)` as the RM user video heap.
/// - `0 < vram_usable < 1 GiB` (e.g. a small `vram_limit_mb` clamp): scales the reserved
///   headroom and internal window proportionally inside `[0, vram_usable)` so neither the
///   allocator window nor `video_last` ever exceeds the clamped limit.
#[inline]
pub const fn gv100_vram_window(vram_usable: u64) -> (u64, u64, u64) {
    if vram_usable == 0 {
        let top = 0x8_0000_0000u64;
        let cursor = top - 0x0300_0000;
        let floor = top - 0x2000_0000;
        return (cursor, floor, floor - 1);
    }
    if vram_usable >= 0x4000_0000 {
        let cursor = vram_usable - 0x0300_0000;
        let floor = vram_usable - 0x2000_0000;
        return (cursor, floor, floor - 1);
    }
    let top = vram_usable & !0xfff;
    let reserve_top = (top / 16) & !0xfff;
    let engine_span = (top / 4) & !0xfff;
    let cursor = top.saturating_sub(reserve_top);
    let floor = cursor.saturating_sub(engine_span);
    (cursor, floor, floor.saturating_sub(1))
}

/// Computes `(vram_cursor, vram_floor, video_last)` for Maxwell/Pascal legacy pre-GSP GPUs:
/// - `vram_bytes == 0` (unprobed fallback): assumes 16 GiB (`0x4_0000_0000`).
/// - `vram_bytes >= 512 MiB`: reserves `min(total / 8, 512 MiB)` at top with a 48 MiB top guard.
/// - `0 < vram_bytes < 512 MiB` (small `vram_limit_mb` / `vram_limit_map` clamp): scales the
///   reserved region (`total / 8`) and top guard (`reserved / 4`) strictly inside `[0, vram_bytes)`
///   so `video_last < vram_floor <= vram_cursor <= vram_bytes` always holds.
#[inline]
pub const fn legacy_vram_window(vram_bytes: u64) -> (u64, u64, u64) {
    if vram_bytes == 0 {
        let top = 16 * 1024 * 1024 * 1024u64;
        let floor = top - 512 * 1024 * 1024;
        let cursor = top - 48 * 1024 * 1024;
        return (cursor, floor, floor - 1);
    }
    if vram_bytes >= 512 * 1024 * 1024 {
        let reserved = if vram_bytes / 8 < 512 * 1024 * 1024 {
            (vram_bytes / 8) & !0xfff
        } else {
            512 * 1024 * 1024
        };
        let floor = vram_bytes.saturating_sub(reserved);
        let cursor = vram_bytes.saturating_sub(48 * 1024 * 1024);
        return (cursor, floor, floor.saturating_sub(1));
    }
    let top = vram_bytes & !0xfff;
    let reserved = (top / 8) & !0xfff;
    let floor = top.saturating_sub(reserved);
    let top_guard = (reserved / 4) & !0xfff;
    let cursor = top.saturating_sub(top_guard);
    (cursor, floor, floor.saturating_sub(1))
}

#[derive(Default)]
pub struct Probe {
    wpr_selector: Option<u32>,
    vpr_selector: Option<u32>,
}
impl Probe {
    pub const fn new() -> Self {
        Self {
            wpr_selector: None,
            vpr_selector: None,
        }
    }
    pub fn recovery_required(&self) -> bool {
        self.wpr_selector.is_some() || self.vpr_selector.is_some()
    }
    pub fn recover(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        if let Some(selector) = self.wpr_selector {
            io.write32(0x100cd4, selector).map_err(Error::Register)?;
            self.wpr_selector = None;
        }
        if let Some(selector) = self.vpr_selector {
            io.write32(0x100cd0, selector).map_err(Error::Register)?;
            self.vpr_selector = None;
        }
        Ok(())
    }
    /// Caller serializes the entire selector sequence. Uncertain register IO
    /// retains original selector values and requires recover before retry.
    pub fn discover(&mut self, io: &mut impl Registers) -> Result<Discovered, Error> {
        if self.recovery_required() {
            return Err(Error::Busy);
        }
        let bytes = usable_bytes(io.read32(0x100ce0).map_err(Error::Register)?);
        let partitions = io.read32(0x12006c).map_err(Error::Register)? & 0x1f;
        if !(0x200000..=1u64 << 40).contains(&bytes) || partitions == 0 {
            return Err(Error::Geometry);
        }
        self.vpr_selector = Some(io.read32(0x100cd0).map_err(Error::Register)? & 15);
        io.write32(0x100cd0, 2).map_err(Error::Register)?;
        let scrub = io.read32(0x100cd0).map_err(Error::Register)? & 16 != 0;
        self.recover(io)?;
        if scrub {
            return Err(Error::VprScrubRequired);
        }
        self.wpr_selector = Some(io.read32(0x100cd4).map_err(Error::Register)? & 15);
        let mut wpr = [None; 2];
        for (index, slot) in wpr.iter_mut().enumerate() {
            // Exact016745 start/end decoding; supported region count2 is the
            // executed005947+148→016916 and016731 constructor result.
            io.write32(0x100cd4, (index as u32 + 1) * 2)
                .map_err(Error::Register)?;
            let start = u64::from(io.read32(0x100cd4).map_err(Error::Register)? >> 4) << 12;
            io.write32(0x100cd4, (index as u32 + 1) * 2 + 1)
                .map_err(Error::Register)?;
            let last = u64::from(io.read32(0x100cd4).map_err(Error::Register)? >> 4) << 12;
            if start <= last {
                *slot = Some(Range {
                    start,
                    end: last.checked_add(0x20000).ok_or(Error::Geometry)?,
                });
            }
        }
        self.recover(io)?;
        Ok(Discovered {
            bytes,
            partitions,
            wpr,
        })
    }
}
struct Record {
    generation: u64,
    range: Range,
    pins: u32,
}
static NEXT_ALLOCATION: AtomicU64 = AtomicU64::new(1);
/// Opaque allocation identity; it is not a GPU VA or a CPU mapping.
pub struct Allocation {
    owner: u64,
    slot: usize,
    generation: u64,
}
pub struct Pin {
    owner: u64,
    slot: usize,
    generation: u64,
}
/// Stable caller-owned slot storage. Kernel owners allocate it separately and
/// initialize each slot directly; no large array crosses a return-value ABI.
pub struct Slot {
    record: Option<Record>,
}
impl Slot {
    pub const fn empty() -> Self {
        Self { record: None }
    }
}
pub struct Heap<'a, const N: usize> {
    owner: NonZeroU64,
    facts: Discovered,
    records: &'a mut [Slot; N],
}
impl<'a, const N: usize> Heap<'a, N> {
    /// Borrow exclusive initialized slot storage for the complete heap lifetime.
    /// Active records cannot be replaced, moved, or aliased by another heap.
    pub fn new(facts: Discovered, records: &'a mut [Slot; N]) -> Result<Self, Error> {
        if records.iter().any(|slot| slot.record.is_some()) {
            return Err(Error::Busy);
        }
        let owner = NonZeroU64::new(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
                .map_err(|source| {
                    crate::note::translated(
                        "src/nvidia/src/mmu/vram.rs:170",
                        Error::Capacity,
                        source,
                    )
                })?,
        )
        .ok_or(Error::Capacity)?;
        Ok(Self {
            owner,
            facts,
            records,
        })
    }
    fn index(&self, a: &Allocation) -> Result<usize, Error> {
        if a.owner != self.owner.get() {
            return Err(Error::Foreign);
        }
        self.records
            .get(a.slot)
            .and_then(|slot| slot.record.as_ref())
            .filter(|r| r.generation == a.generation)
            .map(|_| a.slot)
            .ok_or(Error::Foreign)
    }
    pub fn pin_count(&self, a: &Allocation) -> Result<u32, Error> {
        Ok(self.records[self.index(a)?]
            .record
            .as_ref()
            .ok_or(Error::Foreign)?
            .pins)
    }
    pub fn range(&self, a: &Allocation) -> Result<Range, Error> {
        Ok(self.records[self.index(a)?]
            .record
            .as_ref()
            .ok_or(Error::Foreign)?
            .range)
    }
    pub fn allocate(&mut self, bytes: u64, alignment: u64) -> Result<Allocation, Error> {
        if bytes == 0 || alignment < 256 || !alignment.is_power_of_two() {
            return Err(Error::Invalid);
        }
        let slot = self
            .records
            .iter()
            .position(|slot| slot.record.is_none())
            .ok_or(Error::Capacity)?;
        let mut at = 0x40000u64;
        loop {
            at = at
                .checked_add(alignment - 1)
                .map(|v| v & !(alignment - 1))
                .ok_or(Error::Capacity)?;
            let end = at.checked_add(bytes).ok_or(Error::Capacity)?;
            if end > self.facts.bytes - 0x100000 {
                return Err(Error::Capacity);
            }
            let candidate = Range { start: at, end };
            let mut next = at;
            for reserved in self.facts.wpr.iter().flatten().copied().chain(
                self.records
                    .iter()
                    .filter_map(|slot| slot.record.as_ref())
                    .map(|r| r.range),
            ) {
                if candidate.overlap(reserved) {
                    next = next.max(reserved.end);
                }
            }
            if next == at {
                let generation = NEXT_ALLOCATION
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
                    .map_err(|source| {
                        crate::note::translated(
                            "src/nvidia/src/mmu/vram.rs:238",
                            Error::Capacity,
                            source,
                        )
                    })?;
                self.records[slot].record = Some(Record {
                    generation,
                    range: candidate,
                    pins: 0,
                });
                return Ok(Allocation {
                    owner: self.owner.get(),
                    slot,
                    generation,
                });
            }
            at = next;
        }
    }
    pub fn pin(&mut self, a: &Allocation) -> Result<Pin, Error> {
        let i = self.index(a)?;
        let r = self.records[i].record.as_mut().ok_or(Error::Foreign)?;
        r.pins = r.pins.checked_add(1).ok_or(Error::Capacity)?;
        Ok(Pin {
            owner: a.owner,
            slot: a.slot,
            generation: a.generation,
        })
    }
    pub fn unpin(&mut self, p: Pin) -> Result<(), (Error, Pin)> {
        let a = Allocation {
            owner: p.owner,
            slot: p.slot,
            generation: p.generation,
        };
        let i = match self.index(&a) {
            Ok(i) => i,
            Err(e) => return Err((e, p)),
        };
        let Some(r) = self.records[i].record.as_mut() else {
            return Err((Error::Foreign, p));
        };
        if r.pins == 0 {
            return Err((Error::Invalid, p));
        }
        r.pins -= 1;
        Ok(())
    }
    pub fn free(&mut self, a: &Allocation) -> Result<(), Error> {
        let i = self.index(a)?;
        if self.records[i].record.as_ref().ok_or(Error::Foreign)?.pins != 0 {
            return Err(Error::Busy);
        }
        self.records[i].record = None;
        Ok(())
    }
    pub fn empty(&self) -> bool {
        self.records.iter().all(|slot| slot.record.is_none())
    }
}
#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    struct Io {
        wpr: u32,
        vpr: u32,
        calls: usize,
        fail: usize,
        scrub: bool,
    }
    impl Registers for Io {
        fn read32(&mut self, o: u32) -> Result<u32, NvStatus> {
            self.calls += 1;
            if self.calls == self.fail {
                return Err(NvStatus(0x65));
            }
            Ok(match o {
                0x100ce0 => 0x80,
                0x12006c => 2,
                0x100cd0 => self.vpr | if self.scrub { 16 } else { 0 },
                0x100cd4 => {
                    self.wpr
                        | match self.wpr {
                            2 => 0x1000,
                            3 => 0x1200,
                            4 => 0x3000,
                            _ => 0,
                        }
                }
                _ => panic!("unexpectedread"),
            })
        }
        fn write32(&mut self, o: u32, v: u32) -> Result<(), NvStatus> {
            self.calls += 1;
            match o {
                0x100cd0 => self.vpr = v,
                0x100cd4 => self.wpr = v,
                _ => panic!("unexpectedwrite"),
            };
            if self.calls == self.fail {
                Err(NvStatus(0x65))
            } else {
                Ok(())
            }
        }
    }
    fn io() -> Io {
        Io {
            wpr: 5,
            vpr: 7,
            calls: 0,
            fail: 0,
            scrub: false,
        }
    }
    mod original {
        include!("vram_size_vectors.rs");
    }
    #[test]
    fn complete_register_size_fields_match_original_instructions() {
        for &(raw, expected) in original::VECTORS {
            assert_eq!(usable_bytes(raw), expected);
        }
    }
    #[test]
    fn local_memory_reader_preserves_capacity_ecc_and_read_failures() {
        for (raw, expected) in [
            (0x6a, 6u64 << 30),
            (0x3a, 3u64 << 30),
            (0x20a, 32u64 << 30),
            (0x4000_006a, (6u64 << 30) / 16 * 15),
            (0, 0),
        ] {
            let bytes = read_usable_bytes(|offset| {
                assert_eq!(offset, LOCAL_MEMORY_RANGE);
                Ok::<_, NvStatus>(raw)
            });
            assert_eq!(bytes, Ok(expected));
        }
        assert_eq!(
            read_usable_bytes(|_| Err::<u32, _>(NvStatus(0x65))),
            Err(NvStatus(0x65))
        );
    }
    #[test]
    fn discovered_protection_ranges_and_owned_allocator_never_overlap() {
        let mut io = io();
        let facts = Probe::new().discover(&mut io).unwrap();
        assert_eq!((io.wpr, io.vpr), (5, 7));
        assert_eq!(facts.bytes(), 8 << 20);
        assert_eq!(facts.partitions(), 2);
        assert_eq!(
            facts.protected(),
            [
                Some(Range {
                    start: 0x100000,
                    end: 0x140000
                }),
                None
            ]
        );
        let mut storage = [const { Slot::empty() }; 2];
        let mut heap = Heap::new(facts, &mut storage).unwrap();
        let a = heap.allocate(0x100000, 0x40000).unwrap();
        assert_eq!(heap.range(&a).unwrap().start, 0x140000);
        let b = heap.allocate(256, 256).unwrap();
        assert_eq!(heap.range(&b).unwrap().start, 0x40000);
        assert!(matches!(heap.allocate(256, 256), Err(Error::Capacity)));
        let p = heap.pin(&a).unwrap();
        assert_eq!(heap.free(&a), Err(Error::Busy));
        let mut other_storage = [const { Slot::empty() }; 2];
        let mut foreign = Heap::new(facts, &mut other_storage).unwrap();
        let c = foreign.allocate(256, 256).unwrap();
        assert_eq!(foreign.range(&a), Err(Error::Foreign));
        let (e, p) = foreign.unpin(p).err().unwrap();
        assert_eq!(e, Error::Foreign);
        assert!(heap.unpin(p).is_ok());
        heap.free(&a).unwrap();
        assert_eq!(heap.range(&a), Err(Error::Foreign));
        heap.free(&b).unwrap();
        foreign.free(&c).unwrap();
        assert!(heap.empty());
    }
    #[test]
    fn all_selector_failures_retain_restoration_and_active_vpr_is_refused() {
        let mut baseline = io();
        Probe::new().discover(&mut baseline).unwrap();
        for fail in 1..=baseline.calls {
            let mut io = io();
            io.fail = fail;
            let mut probe = Probe::new();
            assert!(probe.discover(&mut io).is_err());
            io.fail = 0;
            probe.recover(&mut io).unwrap();
            assert_eq!((io.wpr, io.vpr), (5, 7));
        }
        let mut io = io();
        io.scrub = true;
        let mut probe = Probe::new();
        assert_eq!(probe.discover(&mut io), Err(Error::VprScrubRequired));
        assert!(!probe.recovery_required());
        assert_eq!((io.wpr, io.vpr), (5, 7));
    }

    #[test]
    fn clamp_vram_bytes_preserves_unlocked_cmp_and_clamps_downward_only() {
        use crate::gpu::chip_arch::ArchFamily;

        let g12 = 12u64 << 30;
        let g22 = 22u64 << 30;
        let g40 = 40u64 << 30;
        let g64 = 64u64 << 30;
        let g80 = 80u64 << 30;
        // 0 = unclamped (preserves full 12 GiB CMP 100-100 / 22 GiB 2080 Ti / 64 GiB CMP 170HX).
        assert_eq!(clamp_vram_bytes(g12, 0), g12);
        assert_eq!(clamp_vram_bytes(g22, 0), g22);
        assert_eq!(clamp_vram_bytes(g64, 0), g64);
        // Clamps 80 GiB CMP 170HX safely down to 40 GiB (40960 MiB), and 12 GiB CMP 100-100 to 11264 MiB.
        assert_eq!(clamp_vram_bytes(g80, 40960), g40);
        assert_eq!(clamp_vram_bytes(g12, 11264), 11264u64 << 20);
        // Never exceeds physical detected VRAM.
        assert_eq!(clamp_vram_bytes(g12, 65536), g12);

        // Live hardware register detection for unlocked CMP 100-100 (12 GiB GP100),
        // 22 GiB RTX 2080 Ti (TU102), and 40/64/80 GiB CMP 170HX (GA100) has zero SKU caps.
        // 0x100ce0: 12 GiB = 12 << (10 + 20) -> base=12 (0xc << 4), range=10 (0xa).
        let raw_12g_100ce0 = (12u32 << 4) | 10u32;
        assert_eq!(
            read_vram_bytes_for_family(ArchFamily::Pascal, |r| (r == 0x10_0ce0)
                .then_some(raw_12g_100ce0)),
            Some(g12)
        );
        // 22 GiB = 22 << (10 + 20) -> base=22 (0x16 << 4), range=10.
        let raw_22g_100ce0 = (22u32 << 4) | 10u32;
        assert_eq!(
            read_vram_bytes_for_family(ArchFamily::Turing, |r| (r == 0x10_0ce0)
                .then_some(raw_22g_100ce0)),
            Some(g22)
        );
        // GA100 0x1183a4 reports exact MiB in [19:0]: 40960 / 65536 / 81920 MiB.
        for (mb, expected) in [(40960u32, g40), (65536u32, g64), (81920u32, g80)] {
            assert_eq!(
                read_vram_bytes_for_family(ArchFamily::Ampere, |r| (r == 0x11_83a4).then_some(mb)),
                Some(expected)
            );
        }

        // Per-BDF vram_limit_mb_map overrides global ceiling and supports explicit =0 unclamped.
        let map = b"0000:41:00.0=40960,42:00.0=0,43:00.0=11264";
        assert_eq!(
            effective_vram_limit_mb_for_bdf(32768, map, 0, 0x41, 0, 0),
            40960
        );
        assert_eq!(
            effective_vram_limit_mb_for_bdf(32768, map, 0, 0x42, 0, 0),
            0
        );
        assert_eq!(
            effective_vram_limit_mb_for_bdf(32768, map, 0, 0x43, 0, 0),
            11264
        );
        assert_eq!(
            effective_vram_limit_mb_for_bdf(32768, map, 0, 0x44, 0, 0),
            32768
        );

        // GSP-RM client_last clamping uses limit_bytes - 1 as an absolute VRAM ceiling,
        // keeps WPR2/internal top intact, and returns None when the ceiling falls below heap_base.
        let heap_base = 0x20_0000u64;
        let natural_last = (63u64 << 30) - 1;
        assert_eq!(
            clamp_client_heap_last(heap_base, natural_last, 0),
            Some(natural_last)
        );
        assert_eq!(
            clamp_client_heap_last(heap_base, natural_last, 40960),
            Some((40960u64 << 20) - 1)
        );
        // Limits whose absolute ceiling falls below heap_base (2 MiB) yield an empty heap (None).
        assert_eq!(clamp_client_heap_last(heap_base, natural_last, 1), None);
        assert_eq!(clamp_client_heap_last(heap_base, natural_last, 2), None);
        assert_eq!(
            clamp_client_heap_last(heap_base, natural_last, 3),
            Some((3u64 << 20) - 1)
        );
        // Clamping above natural_last never expands past GSP-reserved top-of-VRAM.
        assert_eq!(
            clamp_client_heap_last(heap_base, natural_last, 81920),
            Some(natural_last)
        );

        // Discovered::with_vram_limit_mb preserves WPR & partition count while clamping downward only.
        let mut reg_io = io();
        let disc = Probe::new().discover(&mut reg_io).unwrap();
        assert_eq!(disc.bytes(), 8u64 << 20);
        let clamped = disc.with_vram_limit_mb(4);
        assert_eq!(clamped.bytes(), 4u64 << 20);
        assert_eq!(clamped.partitions(), disc.partitions());
        assert_eq!(clamped.protected(), disc.protected());
        assert_eq!(disc.with_vram_limit_mb(256).bytes(), disc.bytes());

        // gv100_vram_window keeps cursor/floor/video_last within [0, clamped_vram) even for
        // sub-1 GiB limits instead of falling back to 32 GiB.
        assert_eq!(
            gv100_vram_window(0),
            (0x7_fd00_0000, 0x7_e000_0000, 0x7_dfff_ffff)
        );
        assert_eq!(
            gv100_vram_window(16u64 << 30),
            (0x3_fd00_0000, 0x3_e000_0000, 0x3_dfff_ffff)
        );
        for small_mb in [16u64, 64, 256, 512, 768] {
            let limit = small_mb << 20;
            let (cursor, floor, video_last) = gv100_vram_window(limit);
            assert!(video_last < floor, "small_mb={small_mb}");
            assert!(floor < cursor, "small_mb={small_mb}");
            assert!(cursor < limit, "small_mb={small_mb}");
        }

        // legacy_vram_window preserves small clamped limits (< 256 MiB / < 512 MiB) instead of
        // jumping up to 16 GiB, keeping video_last < floor < cursor < limit.
        assert_eq!(
            legacy_vram_window(0),
            (
                (16u64 << 30) - (48 << 20),
                (16u64 << 30) - (512 << 20),
                (16u64 << 30) - (512 << 20) - 1,
            )
        );
        for mb in [16u64, 64, 128, 256, 512, 4096] {
            let limit = mb << 20;
            let (cursor, floor, video_last) = legacy_vram_window(limit);
            assert!(video_last < floor, "legacy mb={mb}");
            assert!(floor < cursor, "legacy mb={mb}");
            assert!(cursor < limit, "legacy mb={mb}");
        }
    }
}
