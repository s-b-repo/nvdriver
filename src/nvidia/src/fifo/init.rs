//! Actual GV100 selected FIFO initialization leaves. Executing these leaves
//! alone does not establish completion of the enclosing engine-state graph.
use crate::gpu::registers::RegisterIo;
use nv_rs_abi::NvStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    pub channels: u32,
    pub groups: u32,
    pub group_bitmap_words: u32,
    pub group_bitmap_last_word: u32,
}
/// Whole040227 ordinary shared-CHRAM path: both heaps and TSG bitmap use the
/// same selected count. An actual registry override is consumed only on the
/// uncached count calculation; callers must not repeatedly reapply it.
pub fn capacity(reported: u32, registry_override: Option<u32>) -> Result<Capacity, NvStatus> {
    let count = registry_override.map_or(reported, |limit| reported.min(limit));
    if count == 0 {
        return Err(NvStatus(0x40));
    }
    let words = count.checked_add(31).ok_or(NvStatus(0x1f))? / 32;
    Ok(Capacity {
        channels: count,
        groups: count,
        group_bitmap_words: words,
        group_bitmap_last_word: if count & 31 == 0 {
            0
        } else {
            u32::MAX << (count & 31)
        },
    })
}
/// Original027729 reads the actual count, not the separate027830 maximum.
/// Original's diagnostic on zero does not convert it into a default count.
pub fn read_capacity(io: &mut impl RegisterIo, limit: Option<u32>) -> Result<Capacity, NvStatus> {
    capacity(io.read32(0x2008)?, limit)
}
/// Actual same-device GPU+210 PCI-config operation, not a guessed BAR value.
pub trait PciConfig {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus>;
}
/// Selected OBJBIF+318=017752 called by028308 before FIFO interrupt setup.
/// The source maps either config-read failure to status0x52.
pub fn initialize_bif_fifo(
    io: &mut impl RegisterIo,
    config: &mut impl PciConfig,
) -> Result<(), NvStatus> {
    let low = config.read32(0x14).map_err(|source| {
        crate::note::mapped("src/nvidia/src/fifo/init.rs:48", NvStatus(0x52), source)
    })?;
    let high = config.read32(0x18).map_err(|source| {
        crate::note::mapped("src/nvidia/src/fifo/init.rs:49", NvStatus(0x52), source)
    })?;
    io.write32(0x12d0, (low >> 26) | ((high & 0xff) << 6))
}
/// Actual GV100 GPU210→218031092 accesses PCI config through BAR0's shadow.
/// Unlike a different OS accessor, this selected helper always returns NV_OK
/// after a read; transport failures still stop this implementation truthfully.
pub fn initialize_bif_fifo_shadow(io: &mut impl RegisterIo) -> Result<(), NvStatus> {
    let low = io.read32(0x88014)?;
    let high = io.read32(0x88018)?;
    io.write32(0x12d0, (low >> 26) | ((high & 0xff) << 6))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterruptMasks {
    pub fifo: u32,
    pub scheduler: u32,
}
/// Exact027874 policy from the two actual GPU constructor fields. Their
/// physical ownership/provenance is required at the kernel factory boundary.
pub const fn interrupt_masks(gpu_911: bool, gpu_93b: bool) -> InterruptMasks {
    if gpu_911 {
        InterruptMasks {
            fifo: 0x7fff_ffff,
            scheduler: if gpu_93b { 0xc000_0000 } else { 0x8000_0000 },
        }
    } else {
        InterruptMasks {
            fifo: u32::MAX,
            scheduler: 0,
        }
    }
}
///027982: scheduler mask first, pending FIFO interrupt W1C second, enable last.
pub fn initialize_interrupts(
    io: &mut impl RegisterIo,
    masks: InterruptMasks,
) -> Result<(), NvStatus> {
    io.write32(0x2528, masks.scheduler)?;
    io.write32(0x2100, u32::MAX)?;
    io.write32(0x2140, masks.fifo)
}
///027979: exact selected PBDMA interrupt initialization, including write order.
/// Count is the actual KernelFifo+288 result, never runqueue count or constant2.
pub fn initialize_pbdma_interrupts(io: &mut impl RegisterIo, count: u8) -> Result<(), NvStatus> {
    for index in 0..u32::from(count) {
        let base = 0x40000 + index * 0x2000;
        let raw = io.read32(base + 0x13c)?;
        io.write32(base + 0x13c, raw & 0xffff_f7ff)?;
        io.write32(base + 0x108, u32::MAX)?;
        io.write32(base + 0x10c, 0xffff_f7ff)?;
        io.write32(base + 0x148, u32::MAX)?;
        io.write32(base + 0x14c, u32::MAX)?;
    }
    Ok(())
}
/// Selected028308 tail +640/508/518/500/510. The last two are actual no-op
/// bodies; 027667 deliberately overwrites027665's timeout values, as original.
pub fn initialize_timeouts(
    io: &mut impl RegisterIo,
    pbdmas: u8,
    timeout: u32,
    flag_7c7: bool,
) -> Result<(), NvStatus> {
    let raw = io.read32(0x2a04)?;
    io.write32(0x2a04, (raw & 0xc000_0000) | 1_000_000)?;
    let first = if flag_7c7 {
        0x3fff_ffff
    } else {
        match timeout {
            0 => 0xffff,
            1 => 0,
            value => value,
        }
    };
    for index in 0..u32::from(pbdmas) {
        io.write32(0x4012c + index * 0x2000, first)?;
    }
    for index in 0..u32::from(pbdmas) {
        io.write32(0x4012c + index * 0x2000, 1_000_000)?;
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub struct RegisterOverride {
    pub encoded_address: u32,
    pub mask: u32,
    pub value: u32,
}
///030171 selected through FIFO+128: apply only actual owned override table
/// entries in this engine's inclusive register range. This is NOT a FIFO reset.
pub fn apply_register_overrides(
    io: &mut impl RegisterIo,
    entries: &[RegisterOverride],
) -> Result<(), NvStatus> {
    for entry in entries {
        let address = entry.encoded_address & 0x0fff_ffff;
        if (0x2000..=0x3fff).contains(&address) {
            let raw = io.read32(address)?;
            io.write32(address, (raw & !entry.mask) | entry.value)?;
        }
    }
    Ok(())
}
/// Actual engine/runlist stop/wait/re-enable ownership, required by027753.
/// An implementation must execute027770/027803 semantics, not return success
/// because the channel's completion semaphore happened to match.
pub trait Scheduling {
    fn disable_and_wait(&mut self, io: &mut impl RegisterIo) -> Result<(), NvStatus>;
    fn enable(&mut self, io: &mut impl RegisterIo) -> Result<(), NvStatus>;
}
pub fn set_timeslice(
    io: &mut impl RegisterIo,
    scheduling: &mut impl Scheduling,
    enabled: bool,
    count: u32,
) -> Result<(), NvStatus> {
    if count & 0x8000_0000 != 0 || (enabled && count == 0) {
        return Err(NvStatus(0x1f));
    }
    scheduling.disable_and_wait(io)?;
    io.write32(0x2a0c, count | if enabled { 0x8000_0000 } else { 0 })?;
    scheduling.enable(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::{cell::RefCell, rc::Rc, vec::Vec};
    struct InitCase {
        kind: u32,
        args: &'static [u32],
        status: u32,
        ops: &'static [(u32, u32, u32)],
    }
    type CapacityCase = (u32, Option<u32>, u32, u32, u32, u32);
    include!("init_vectors.rs");
    struct Io {
        raw: u32,
        high: Option<u32>,
        events: Rc<RefCell<Vec<(u32, u32, u32)>>>,
        fail: Option<usize>,
    }
    impl RegisterIo for Io {
        fn read32(&mut self, address: u32) -> Result<u32, NvStatus> {
            if self.fail == Some(self.events.borrow().len()) {
                return Err(NvStatus(0x65));
            }
            let value = if address == 0x88018 {
                self.high.unwrap_or(self.raw)
            } else {
                self.raw
            };
            self.events.borrow_mut().push((0, address, value));
            Ok(value)
        }
        fn write32(&mut self, address: u32, value: u32) -> Result<(), NvStatus> {
            if self.fail == Some(self.events.borrow().len()) {
                return Err(NvStatus(0x65));
            }
            self.events.borrow_mut().push((1, address, value));
            Ok(())
        }
    }
    struct S {
        events: Rc<RefCell<Vec<(u32, u32, u32)>>>,
        pre: u32,
        post: u32,
    }
    impl Scheduling for S {
        fn disable_and_wait(&mut self, _io: &mut impl RegisterIo) -> Result<(), NvStatus> {
            self.events.borrow_mut().push((2, 0, self.pre));
            if self.pre == 0 {
                Ok(())
            } else {
                Err(NvStatus(self.pre))
            }
        }
        fn enable(&mut self, _io: &mut impl RegisterIo) -> Result<(), NvStatus> {
            self.events.borrow_mut().push((3, 0, self.post));
            if self.post == 0 {
                Ok(())
            } else {
                Err(NvStatus(self.post))
            }
        }
    }
    struct Config {
        events: Rc<RefCell<Vec<(u32, u32, u32)>>>,
        low: u32,
        high: u32,
        fail: u32,
    }
    impl PciConfig for Config {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            let status = if offset == self.fail { 0x31 } else { 0 };
            self.events.borrow_mut().push((4, offset, status));
            if status != 0 {
                Err(NvStatus(status))
            } else {
                Ok(if offset == 0x14 { self.low } else { self.high })
            }
        }
    }
    #[test]
    fn original_selected_mmio_bodies_and_order_match() {
        for case in INIT_CASES {
            let events = Rc::new(RefCell::new(Vec::new()));
            let a = case.args;
            let mut io = Io {
                raw: match case.kind {
                    1 | 2 => a[1],
                    6 => a[0],
                    _ => 0xa5a5a5a5,
                },
                events: events.clone(),
                high: if case.kind == 6 { Some(a[1]) } else { None },
                fail: None,
            };
            let result = match case.kind {
                0 => initialize_interrupts(&mut io, interrupt_masks(a[0] != 0, a[1] != 0)),
                1 => initialize_pbdma_interrupts(&mut io, a[0] as u8),
                2 => initialize_timeouts(&mut io, a[0] as u8, a[2], a[3] != 0),
                3 => {
                    let entries: Vec<_> = a
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|w| RegisterOverride {
                            encoded_address: w[0],
                            mask: w[1],
                            value: w[2],
                        })
                        .collect();
                    apply_register_overrides(&mut io, &entries)
                }
                4 => set_timeslice(
                    &mut io,
                    &mut S {
                        events: events.clone(),
                        pre: a[2],
                        post: a[3],
                    },
                    a[0] != 0,
                    a[1],
                ),
                5 => initialize_bif_fifo(
                    &mut io,
                    &mut Config {
                        events: events.clone(),
                        low: a[0],
                        high: a[1],
                        fail: a[2],
                    },
                ),
                6 => initialize_bif_fifo_shadow(&mut io),
                _ => panic!("unknown original case"),
            };
            assert_eq!(result.err().map_or(0, |e| e.0), case.status);
            assert_eq!(&*events.borrow(), case.ops, "kind{} args{:?}", case.kind, a);
        }
    }
    #[test]
    fn whole_original_chid_tsg_manager_capacity_and_tail_match() {
        for &(reported, limit, status, count, words, tail) in CAPACITY_CASES {
            let result = capacity(reported, limit);
            assert_eq!(result.err().map_or(0, |e| e.0), status);
            if let Ok(c) = result {
                assert_eq!(
                    (
                        c.channels,
                        c.groups,
                        c.group_bitmap_words,
                        c.group_bitmap_last_word
                    ),
                    (count, count, words, tail)
                );
            }
        }
        assert_eq!(capacity(u32::MAX, None), Err(NvStatus(0x1f)));
    }
    #[test]
    fn every_failed_register_access_stops_without_following_writes() {
        for fail in 0..18 {
            let events = Rc::new(RefCell::new(Vec::new()));
            let mut io = Io {
                raw: u32::MAX,
                high: None,
                events: events.clone(),
                fail: Some(fail),
            };
            let result = initialize_pbdma_interrupts(&mut io, 3);
            assert_eq!(result, Err(NvStatus(0x65)));
            assert_eq!(events.borrow().len(), fail);
        }
    }
}
