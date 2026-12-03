extern crate std;
use super::*;
use crate::gpu::gmmu_fault_buffer_size as fault_size;
use crate::gpu::registers::RegisterIo;
use crate::mmu::bar2_setup::{Inputs, Wait};
use crate::mmu::placement;
use std::{collections::BTreeMap, format, string::String, vec::Vec};

/// The BAR2 layout of the physical V100 (`mmu::placement` on its registers).
fn v100_plan() -> Plan {
    Plan::new(Inputs {
        visible_limit: 0x1ff_ffff,
        hidden_base: 0x200_0000,
        hidden_limit: 0xa09_0fff,
        rm_aperture_limit: 0xff_ffff,
        reserved_base: 0x7_fffa_0000,
        default_window: 0x7_fff0_0000,
        flush_page: 0x7_fdf7_f000,
        verify_page: 0x7_fdf7_e000,
    })
    .unwrap()
}

/// Replays one oracle row: every device access and service call must be the
/// next recorded event. The placement of BAR2 mappings (v, d), the phase
/// markers (P) and the subcontext-count marker are fixture events.
struct Replay<'a> {
    tokens: Vec<&'a str>,
    position: usize,
    name: &'a str,
    plan: &'a Plan,
    /// BAR2 page number to framebuffer page, from the entries this module
    /// writes into the BAR2 page table.
    pages: BTreeMap<u64, u64>,
}
impl<'a> Replay<'a> {
    fn new(name: &'a str, events: &'a str, plan: &'a Plan) -> Self {
        Self {
            tokens: events
                .split_whitespace()
                .filter(|token| !matches!(token.as_bytes()[0], b'v' | b'd' | b'P'))
                .collect(),
            position: 0,
            name,
            plan,
            pages: BTreeMap::new(),
        }
    }
    fn expect(&mut self, token: &str) {
        let recorded = self
            .tokens
            .get(self.position)
            .unwrap_or_else(|| panic!("{}: {token} after the recorded end", self.name));
        assert_eq!(*recorded, token, "{} event {}", self.name, self.position);
        self.position += 1;
    }
    fn read(&mut self, prefix: &str) -> u64 {
        let recorded = self
            .tokens
            .get(self.position)
            .unwrap_or_else(|| panic!("{}: {prefix} after the recorded end", self.name));
        let value = recorded.strip_prefix(prefix).unwrap_or_else(|| {
            panic!(
                "{} event {}: {recorded} is not {prefix}",
                self.name, self.position
            )
        });
        self.position += 1;
        u64::from_str_radix(value, 16).unwrap()
    }
    fn physical(&self, offset: u32) -> u64 {
        let offset = u64::from(offset);
        if offset >= self.plan.page_levels_va() {
            self.plan.page_directory() + (offset - self.plan.page_levels_va())
        } else if offset & !0xfff == self.plan.flush_va() {
            self.plan.inputs().flush_page + (offset & 0xfff)
        } else {
            let page = self
                .pages
                .get(&(offset >> 12))
                .unwrap_or_else(|| panic!("{}: BAR2 offset {offset:x} is not mapped", self.name));
            page + (offset & 0xfff)
        }
    }
}
impl bar2_setup::Io for Replay<'_> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        Ok(self.read(&format!("r:{offset:x}:")) as u32)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.expect(&format!("w:{offset:x}:{value:x}"));
        Ok(())
    }
    fn bar2_read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        let physical = self.physical(offset);
        Ok(self.read(&format!("L4:{offset:x}:{physical:x}:")) as u32)
    }
    fn bar2_write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        let physical = self.physical(offset);
        self.expect(&format!("S4:{offset:x}:{physical:x}:{value:x}"));
        Ok(())
    }
    fn write_combine_flush(&mut self) {
        self.expect("f");
    }
    fn timeout_start(&mut self, wait: Wait) {
        match wait {
            Wait::Flush => {
                self.expect("tr");
                self.expect("ts:0");
            }
            Wait::InvalidateQueue => self.expect("ts:105"),
            Wait::Bind | Wait::InvalidateAck => unreachable!(),
        }
    }
    fn timeout_check(&mut self, wait: Wait) -> NvStatus {
        NvStatus(self.read(&format!("tc:{:x}:", wait.line())) as u32)
    }
    fn l2_invalidate_evict(&mut self, _: u32) -> Result<(), NvStatus> {
        panic!()
    }
}
impl Io for Replay<'_> {
    fn bar2_copy_to(&mut self, offset: u32, bytes: &[u8]) -> Result<(), NvStatus> {
        let physical = self.physical(offset);
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        self.expect(&format!("C:{offset:x}:{physical:x}:{hex}"));
        // Entries of the BAR2 page table decide what later offsets reach.
        let tables = self.plan.page_tables();
        if physical >= tables {
            for (index, entry) in bytes.as_chunks::<8>().0.iter().enumerate() {
                let entry = u64::from_le_bytes(*entry);
                let page = (physical - tables) / 8 + index as u64;
                if entry & 1 != 0 {
                    self.pages.insert(page, (entry >> 8) << 12);
                } else {
                    self.pages.remove(&page);
                }
            }
        }
        Ok(())
    }
    fn bar2_fill(&mut self, offset: u32, value: u8, bytes: u32) -> Result<(), NvStatus> {
        let physical = self.physical(offset);
        self.expect(&format!("Z:{offset:x}:{physical:x}:{bytes:x}:{value:x}"));
        Ok(())
    }
    fn bar2_write64(&mut self, offset: u32, value: u64) -> Result<(), NvStatus> {
        let physical = self.physical(offset);
        self.expect(&format!("S8:{offset:x}:{physical:x}:{value:x}"));
        Ok(())
    }
    fn allocate_level(&mut self) -> Result<Result<u64, NvStatus>, NvStatus> {
        Ok(Ok(self.read("a:b0:")))
    }
    fn release_level(&mut self, address: u64) -> Result<(), NvStatus> {
        self.expect(&format!("x:{address:x}"));
        Ok(())
    }
    fn unbind(&mut self) -> Result<NvStatus, NvStatus> {
        self.expect("unbind");
        Ok(NvStatus::OK)
    }
}

/// Every store, fill, copy, flush, register access, level allocation and
/// release of the PMU address space, with BAR2 offset, framebuffer address
/// and bytes, against the original functions executed by
/// tools/check_gpu_pmu_vaspace_binary.py, in the order of the PMU class's
/// InitLocked, Load, Unload and Destroy.
#[test]
#[ignore = "requires the original PMU address-space oracle"]
fn compare_original_pmu_vaspace() {
    let path = std::env::var_os("NV_RS_PMU_VASPACE_ORACLE").expect("generate the oracle first");
    let fixture = std::fs::read_to_string(path).unwrap();
    let plan = v100_plan();
    let (mut count, mut accesses) = (0, 0usize);
    for line in fixture.lines() {
        let fields: Vec<&str> = line.split(';').collect();
        let [name, inputs, statuses, addresses, events] = fields.as_slice() else {
            panic!("malformed PMU address-space oracle");
        };
        let words = |text: &str| -> Vec<u64> {
            text.split_whitespace()
                .map(|word| u64::from_str_radix(word, 16).unwrap())
                .collect()
        };
        let inputs = words(inputs);
        let [instance, surface, bytes, subcontexts, bar2_base, levels] = inputs[..6] else {
            panic!("malformed PMU address-space oracle");
        };
        let buffers: Vec<(u64, u64)> = inputs[6 + levels as usize..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0], pair[1]))
            .collect();
        assert!(words(statuses).iter().all(|status| *status == 0), "{line}");
        let addresses = words(addresses);
        assert_eq!(addresses[..2], [VA_START, VA_EXTENT]);
        let mut replay = Replay::new(name, events, &plan);
        let total = replay.tokens.len();
        let mut space = Space::new(bar2_base as u32, subcontexts as u32);
        // InitLocked.
        replay.expect(&format!("a:e:{instance:x}"));
        space
            .instance_block_zero(&mut replay, &plan, instance)
            .unwrap();
        replay.expect(&format!("a:e:{surface:x}"));
        space
            .surface_zero(&mut replay, &plan, surface, bytes)
            .unwrap();
        // Load.
        assert_eq!(space.map_begin(&mut replay, &plan), Ok(Ok(addresses[2])));
        assert_eq!(
            space.instance_block_init(&mut replay, &plan),
            Ok(NvStatus::OK)
        );
        bus_flush(&mut replay, &plan).unwrap();
        replay.expect("bind");
        assert_eq!(space.map_finish(&mut replay, &plan), Ok(NvStatus::OK));
        let offset = space.surface_cpu_map(&mut replay, &plan).unwrap();
        assert_eq!(space.surface_offset(), Some(offset));
        assert_eq!(
            space.surface_store_address(&mut replay),
            Ok(bytes >= 0x1_0608)
        );
        for (index, (size, address)) in buffers.iter().enumerate() {
            replay.expect(&format!("a:e:{address:x}"));
            assert_eq!(
                space.map_system(&mut replay, &plan, *address, *size),
                Ok(Ok(addresses[3 + index]))
            );
        }
        // Unload.
        space.surface_cpu_unmap(&mut replay).unwrap();
        assert_eq!(space.release(), Err(NvStatus::NOT_SUPPORTED));
        assert_eq!(
            space.unmap(&mut replay, &plan, addresses[2]),
            Ok(NvStatus::OK)
        );
        for index in (0..buffers.len()).rev() {
            assert_eq!(
                space.unmap(&mut replay, &plan, addresses[3 + index]),
                Ok(NvStatus::OK)
            );
        }
        assert!(!space.in_use() && space.root().is_none());
        // Destroy.
        for (_, address) in &buffers {
            replay.expect(&format!("x:{address:x}"));
        }
        replay.expect(&format!("x:{surface:x}"));
        replay.expect(&format!("x:{instance:x}"));
        space.release().unwrap();
        assert_eq!(
            replay.position, total,
            "{name}: events left after the teardown"
        );
        count += 1;
        accesses += total;
    }
    assert!(count >= 40);
    std::println!("{count} original PMU address-space cases, {accesses} events equal");
}

/// Transcript lines 147335-147416 of target/trace/b3-bar0.txt without the PMU
/// registers (0x10a000 block): kind, register, value.
const TRACED_BAR0: &str = "\
    R 100c80 208001; W 100cb8 7fffa20; W 100cec 0; W 100cbc 80000005;\
    R 100c80 208001; W 070000 1; R 070000 0; R 100c80 208001;\
    W 100cb8 7fffa20; W 100cec 0; W 100cbc 80000005; R 100c80 208001;\
    R 100c80 208001; W 100cb8 7fffa20; W 100cec 0; W 100cbc 80000005;\
    R 100c80 208001; R 100c80 208001; W 100cb8 7fffa20; W 100cec 0;\
    W 100cbc 80000005; R 100c80 208001; R 100c80 208001; W 100cb8 7fffa20;\
    W 100cec 0; W 100cbc 80000005; R 100c80 208001; R 100c80 208001;\
    W 100cb8 7fffa20; W 100cec 0; W 100cbc 80000005; R 100c80 208001;\
    R 100c80 208001; W 100cb8 7fdf7d0; W 100cec 0; W 100cbc 800000c1;\
    R 100c80 200001; R 100c80 208001; W 070000 1; R 070000 0;\
    W 070000 1; R 070000 0; R 100c80 208001; W 100cb8 7fffa20;\
    W 100cec 0; W 100cbc 80000005; R 100c80 208001; R 100c80 208001;\
    W 100cb8 7fdf7d0; W 100cec 0; W 100cbc 800000c1; R 100c80 200001;\
    R 100c80 208001; W 070000 1; R 070000 0; W 070000 1;\
    R 070000 0; R 100c80 208001; W 100cb8 7fdf7d0; W 100cec 0;\
    W 100cbc 800000c1; R 100c80 200001; R 100c80 208001; W 070000 1;\
    R 070000 0; W 070000 1; R 070000 0;\
";
/// BAR2 accesses of the same interval (217505.793352 to 217506.032780) in
/// target/trace/b3-bar12-rle.txt: U a byte copy without data (offset, bytes), Z a
/// zero fill, R a 32-bit read, W4/W8 a store with its value.
const TRACED_BAR2: &str = "\
    U fae010 8; R fa9000; Z 2000 1000; R fa9000; Z 2000 20; R fa9000;\
    W8 1208 23ffffff; W4 1204 7; W4 1200 fdf7dc00; R fa9000; W4 12a4 7; W4 12a0 fdf7dc00;\
    W4 12b4 1; W4 12b0 1; W4 12c4 1; W4 12c0 1; W4 12d4 1; W4 12d0 1;\
    W4 12e4 1; W4 12e0 1; W4 12f4 1; W4 12f0 1; W4 1304 1; W4 1300 1;\
    W4 1314 1; W4 1310 1; W4 1324 1; W4 1320 1; W4 1334 1; W4 1330 1;\
    W4 1344 1; W4 1340 1; W4 1354 1; W4 1350 1; W4 1364 1; W4 1360 1;\
    W4 1374 1; W4 1370 1; W4 1384 1; W4 1380 1; W4 1394 1; W4 1390 1;\
    W4 13a4 1; W4 13a0 1; W4 13b4 1; W4 13b0 1; W4 13c4 1; W4 13c0 1;\
    W4 13d4 1; W4 13d0 1; W4 13e4 1; W4 13e0 1; W4 13f4 1; W4 13f0 1;\
    W4 1404 1; W4 1400 1; W4 1414 1; W4 1410 1; W4 1424 1; W4 1420 1;\
    W4 1434 1; W4 1430 1; W4 1444 1; W4 1440 1; W4 1454 1; W4 1450 1;\
    W4 1464 1; W4 1460 1; W4 1474 1; W4 1470 1; W4 1484 1; W4 1480 1;\
    W4 1494 1; W4 1490 1; W4 14a4 1; W4 14a0 1; W4 14b4 1; W4 14b0 1;\
    W4 14c4 1; W4 14c0 1; W4 14d4 1; W4 14d0 1; W4 14e4 1; W4 14e0 1;\
    W4 14f4 1; W4 14f0 1; W4 1504 1; W4 1500 1; W4 1514 1; W4 1510 1;\
    W4 1524 1; W4 1520 1; W4 1534 1; W4 1530 1; W4 1544 1; W4 1540 1;\
    W4 1554 1; W4 1550 1; W4 1564 1; W4 1560 1; W4 1574 1; W4 1570 1;\
    W4 1584 1; W4 1580 1; W4 1594 1; W4 1590 1; W4 15a4 1; W4 15a0 1;\
    W4 15b4 1; W4 15b0 1; W4 15c4 1; W4 15c0 1; W4 15d4 1; W4 15d0 1;\
    W4 15e4 1; W4 15e0 1; W4 15f4 1; W4 15f0 1; W4 1604 1; W4 1600 1;\
    W4 1614 1; W4 1610 1; W4 1624 1; W4 1620 1; W4 1634 1; W4 1630 1;\
    W4 1644 1; W4 1640 1; W4 1654 1; W4 1650 1; W4 1664 1; W4 1660 1;\
    W4 1674 1; W4 1670 1; W4 1684 1; W4 1680 1; W4 1694 1; W4 1690 1;\
    W4 1298 1; R fa9000; U fae018 8; R fa9000; Z 3000 1000; R fa9000;\
    U 2000 8; R fa9000; U fae020 8; R fa9000; Z 4000 1000; R fa9000;\
    U 3000 8; R fa9000; U fae028 8; R fa9000; Z 5000 1000; R fa9000;\
    U 4000 8; R fa9000; U fae030 8; R fa9000; Z 6000 1000; R fa9000;\
    U 5200 10; R fa9000; U fae038 8; R fa9000; Z 7000 1000; R fa9000;\
    U 5210 10; R fa9000; U 6000 1000; R fa9000; U 7000 40; R fa9000;\
    R fa9000; U fae040 1040; R fa9000; W4 18600 fdb98000; W4 18604 7; U 7040 10;\
    R fa9000; R fa9000; U 7050 100; R fa9000; R fa9000;\
";

/// Register values of the traced V100 that `mmu::placement` starts from
/// (target/trace/b3-bar0.txt lines 37529-37598).
const V100: [(u32, u32); 8] = [
    (placement::FRAMEBUFFER_RANGE, 0x20a),
    (placement::ACCESS_COUNTER_ENTRIES, 0x1000),
    (0x10_0e34, 0x6000_2061),
    (0x10_0e48, 0x4000_1800),
    (placement::FIFO_CHANNELS, 0x1000),
    (placement::COPY_ENGINE_0_CAPABILITIES, 0x1ff),
    (placement::LTC_GEOMETRY, 0x401c_0002),
    (placement::LTC_COUNT, 0x10),
];

struct Registers(BTreeMap<u32, u32>);
impl RegisterIo for Registers {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        Ok(self.0[&offset])
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.0.insert(offset, value);
        Ok(())
    }
}
impl fault_size::Services for Registers {
    fn log(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
        Ok(())
    }
    fn nv046745(&mut self, _: u32) -> Result<(), NvStatus> {
        Ok(())
    }
}

/// What the placement model gives the PMU on the traced V100, in the
/// original's order of requests: the regions, instance block and super
/// surface of the InitLocked bodies, the runlist buffers, the requests of
/// the HS load (made and released), and then the page levels of the PMU
/// address space.
struct Placed {
    plan: Plan,
    instance: u64,
    surface: placement::Allocation,
    heap: placement::InternalHeap<4>,
}

fn placed() -> Placed {
    let mut registers = Registers(V100.iter().copied().collect());
    let hidden_bytes =
        placement::hidden_aperture_bytes(&mut registers, placement::HiddenConfig::GV100_FIRST_OPEN)
            .unwrap();
    let first = placement::first_open(placement::Inputs {
        framebuffer_range: registers.0[&placement::FRAMEBUFFER_RANGE],
        hidden_bytes,
        ltc_geometry: registers.0[&placement::LTC_GEOMETRY],
        ltc_count: registers.0[&placement::LTC_COUNT],
        workaround: false,
        attribute_bytes: 0,
        other_heap_bytes: 0,
    })
    .unwrap();
    let plan = Plan::new(Inputs {
        visible_limit: first.ranges.visible_limit,
        hidden_base: first.ranges.hidden_base,
        hidden_limit: first.ranges.hidden_limit,
        rm_aperture_limit: placement::DEFAULT_RM_APERTURE_LIMIT,
        reserved_base: first.reserved_base,
        default_window: (first.megabytes << 20) - 0x10_0000,
        flush_page: first.flush_page,
        verify_page: first.test_page,
    })
    .unwrap();
    assert_eq!(plan, v100_plan());
    let mut heap = first.heap_after_test().unwrap();
    let surface = crate::gpu::pmu_surface_size::super_surface(
        crate::gpu::pmu_surface_size::GV100_CHIP_WORD,
        || unreachable!(),
    );
    let init = placement::init_locked(
        &mut heap,
        placement::InitLockedRequests {
            wpr: Some(placement::WPR_REQUEST_GV100),
            wpr_shadow: true,
            pmu_instance_block: true,
            pmu_surface_bytes: Some(surface.bytes),
        },
    )
    .unwrap();
    let mut buffers = [[0; placement::RUNLIST_BUFFERS]; 13];
    placement::fifo_init(
        &mut heap,
        placement::InitRequests {
            wpr: None,
            wpr_shadow: false,
            pmu_surface_bytes: None,
            channels: 0x1000,
        },
        &mut buffers,
    )
    .unwrap();
    // The HS ACR load on SEC2: image (18,176 bytes), instance block and five
    // page levels, all released again before the PMU Load.
    let load = placement::HsLoad::allocate(&mut heap, 0x4700).unwrap();
    load.release(&mut heap).unwrap();
    assert_eq!(surface.bytes, 0x20_7a00);
    Placed {
        plan,
        instance: init.pmu_instance_block.unwrap().address,
        surface: init.pmu_surface.unwrap(),
        heap,
    }
}

/// Records BAR0 accesses and BAR2 accesses as the tracer logged them: byte
/// copies and zero fills as runs that join when they continue each other.
struct Recorder {
    heap: placement::InternalHeap<4>,
    /// Values the register reads return, in order (the transcript's).
    reads: Vec<(u32, u32)>,
    bar0: Vec<String>,
    bar2: Vec<(char, u32, u64)>,
    stores: Vec<String>,
    levels: Vec<u64>,
    unbound: u32,
    recording: bool,
}
impl Recorder {
    fn run(&mut self, kind: char, offset: u32, bytes: u64) {
        if !self.recording {
            return;
        }
        if let Some(last) = self.bar2.last_mut() {
            if last.0 == kind && u64::from(last.1) + last.2 == u64::from(offset) {
                last.2 += bytes;
                return;
            }
        }
        self.bar2.push((kind, offset, bytes));
    }
    fn flush(&mut self) {
        // The stores end a run in the tracer's order of events.
        if self.recording {
            self.bar2.push(('|', 0, 0));
        }
    }
    fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut stores = self.stores.iter();
        for (kind, offset, bytes) in &self.bar2 {
            match kind {
                'U' | 'Z' => out.push(format!("{kind} {offset:x} {bytes:x}")),
                'R' => out.push(format!("R {offset:x}")),
                'W' => out.push(stores.next().unwrap().clone()),
                _ => {}
            }
        }
        out
    }
}
impl bar2_setup::Io for Recorder {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        if !self.recording {
            return Ok(if offset == 0x10_0c80 { 0x20_8001 } else { 0 });
        }
        let (register, value) = self.reads.remove(0);
        assert_eq!(register, offset, "read out of the transcript's order");
        self.bar0.push(format!("R {offset:06x} {value:x}"));
        Ok(value)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        if self.recording {
            self.bar0.push(format!("W {offset:06x} {value:x}"));
        }
        Ok(())
    }
    fn bar2_read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        if self.recording {
            self.bar2.push(('R', offset, 4));
        }
        Ok(0)
    }
    fn bar2_write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        if self.recording {
            self.bar2.push(('W', offset, 4));
            self.stores.push(format!("W4 {offset:x} {value:x}"));
        }
        Ok(())
    }
    fn write_combine_flush(&mut self) {
        self.flush();
    }
    fn timeout_start(&mut self, _: Wait) {}
    fn timeout_check(&mut self, _: Wait) -> NvStatus {
        NvStatus::OK
    }
    fn l2_invalidate_evict(&mut self, _: u32) -> Result<(), NvStatus> {
        panic!()
    }
}
impl Io for Recorder {
    fn bar2_copy_to(&mut self, offset: u32, bytes: &[u8]) -> Result<(), NvStatus> {
        self.run('U', offset, bytes.len() as u64);
        Ok(())
    }
    fn bar2_fill(&mut self, offset: u32, value: u8, bytes: u32) -> Result<(), NvStatus> {
        assert_eq!(value, 0);
        self.run('Z', offset, u64::from(bytes));
        Ok(())
    }
    fn bar2_write64(&mut self, offset: u32, value: u64) -> Result<(), NvStatus> {
        if self.recording {
            self.bar2.push(('W', offset, 8));
            self.stores.push(format!("W8 {offset:x} {value:x}"));
        }
        Ok(())
    }
    fn allocate_level(&mut self) -> Result<Result<u64, NvStatus>, NvStatus> {
        Ok(match self.heap.allocate(placement::PAGE_LEVEL_REQUEST) {
            Ok(granted) => {
                self.levels.push(granted.address);
                Ok(granted.address)
            }
            Err(_) => Err(NvStatus(0x1a)),
        })
    }
    fn release_level(&mut self, address: u64) -> Result<(), NvStatus> {
        self.levels.retain(|level| *level != address);
        self.heap
            .release(placement::Allocation {
                address,
                bytes: 0x1000,
            })
            .map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/pmu_bar2_tests.rs:555",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })
    }
    fn unbind(&mut self) -> Result<NvStatus, NvStatus> {
        self.unbound += 1;
        Ok(NvStatus::OK)
    }
}

fn items(text: &str) -> Vec<String> {
    text.split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(String::from)
        .collect()
}

/// The mapping part of the traced PMU Load, from the addresses the placement
/// model gives on the traced board's registers: BAR0 lines 147335-147416
/// (the PMU's own registers between them belong to `pmu_ls_start`) and every
/// BAR2 access of the interval, with the values of all stores. The trace
/// holds no data for byte copies, so entry values are compared by the
/// oracle test only. The two system-memory mappings of the traced Load are
/// made with addresses of this test's choosing (the trace does not show
/// them); their position, size and register sequence are the trace's.
#[test]
fn traced_load_is_reproduced_from_the_placement() {
    let placed = placed();
    assert_eq!(placed.instance, 0x7_fdf7_e000);
    assert_eq!(placed.surface.address, 0x7_fdb9_8000);
    let expected_bar0 = items(TRACED_BAR0);
    let mut io = Recorder {
        heap: placed.heap,
        reads: expected_bar0
            .iter()
            .filter(|line| line.starts_with('R'))
            .map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                (
                    u32::from_str_radix(fields[1], 16).unwrap(),
                    u32::from_str_radix(fields[2], 16).unwrap(),
                )
            })
            .collect(),
        bar0: Vec::new(),
        bar2: Vec::new(),
        stores: Vec::new(),
        levels: Vec::new(),
        unbound: 0,
        recording: false,
    };
    let plan = &placed.plan;
    // The traced board: the instance block's mapping is the first after the
    // flush page's (BAR2 offset 0x1000), 64 subcontexts.
    let mut space = Space::new(0x1000, 64);
    // InitLocked: these accesses fall into the trace's lost events.
    space
        .instance_block_zero(&mut io, plan, placed.instance)
        .unwrap();
    space
        .surface_zero(&mut io, plan, placed.surface.address, 0x20_7a00)
        .unwrap();
    // Load.
    io.recording = true;
    assert_eq!(space.map_begin(&mut io, plan), Ok(Ok(0x400_0000)));
    assert_eq!(space.instance_block_init(&mut io, plan), Ok(NvStatus::OK));
    bus_flush(&mut io, plan).unwrap();
    // Here the PMU's bind (transcript lines 147342-147351).
    assert_eq!(space.map_finish(&mut io, plan), Ok(NvStatus::OK));
    assert_eq!(space.root(), Some(0x7_fdf7_d000));
    assert_eq!(
        io.levels,
        [
            0x7_fdf7_d000,
            0x7_fdf7_c000,
            0x7_fdf7_b000,
            0x7_fdf7_a000,
            0x7_fdf7_9000,
            0x7_fdf7_8000
        ]
    );
    assert_eq!(space.surface_cpu_map(&mut io, plan), Ok(0x8000));
    assert_eq!(space.surface_store_address(&mut io), Ok(true));
    assert_eq!(
        space.map_system(&mut io, plan, 0x1234_5000, 0x19d0),
        Ok(Ok(0x420_8000))
    );
    assert_eq!(
        space.map_system(&mut io, plan, 0x2345_0000, 0x1_f5b0),
        Ok(Ok(0x420_a000))
    );
    assert!(io.reads.is_empty());
    let traced: Vec<String> = expected_bar0
        .iter()
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            format!("{} {} {}", fields[0], fields[1], fields[2])
        })
        .collect();
    assert_eq!(io.bar0, traced);
    let (model, traced) = (io.lines(), items(TRACED_BAR2));
    for (index, (ours, theirs)) in model.iter().zip(&traced).enumerate() {
        assert_eq!(ours, theirs, "BAR2 access {index}");
    }
    assert_eq!(model.len(), traced.len());
    assert_eq!(io.unbound, 0);

    // The Unload, which the trace does not hold: the levels go back to the
    // heap and the unbind runs once, when the last mapping goes.
    io.recording = false;
    let before = io.heap;
    space.surface_cpu_unmap(&mut io).unwrap();
    assert_eq!(space.unmap(&mut io, plan, 0x400_0000), Ok(NvStatus::OK));
    assert_eq!(io.levels.len(), 5);
    assert_eq!(space.unmap(&mut io, plan, 0x420_a000), Ok(NvStatus::OK));
    assert_eq!(io.unbound, 0);
    assert_eq!(space.unmap(&mut io, plan, 0x420_8000), Ok(NvStatus::OK));
    assert_eq!((io.unbound, io.levels.len()), (1, 0));
    assert_ne!(io.heap.free_ranges(), before.free_ranges());
    space.release().unwrap();
}

struct Quiet {
    next: u64,
    fail_at: Option<u32>,
    allocated: u32,
    released: u32,
    unbound: u32,
    writes: u32,
}
impl Quiet {
    fn new() -> Self {
        Self {
            next: 0x10_0000,
            fail_at: None,
            allocated: 0,
            released: 0,
            unbound: 0,
            writes: 0,
        }
    }
}
impl bar2_setup::Io for Quiet {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        Ok(if offset == 0x10_0c80 { 0x20_8001 } else { 0 })
    }
    fn write32(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
        self.writes += 1;
        Ok(())
    }
    fn bar2_read32(&mut self, _: u32) -> Result<u32, NvStatus> {
        Ok(0)
    }
    fn bar2_write32(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
        self.writes += 1;
        Ok(())
    }
    fn write_combine_flush(&mut self) {}
    fn timeout_start(&mut self, _: Wait) {}
    fn timeout_check(&mut self, _: Wait) -> NvStatus {
        NvStatus::OK
    }
    fn l2_invalidate_evict(&mut self, _: u32) -> Result<(), NvStatus> {
        panic!()
    }
}
impl Io for Quiet {
    fn bar2_copy_to(&mut self, _: u32, _: &[u8]) -> Result<(), NvStatus> {
        self.writes += 1;
        Ok(())
    }
    fn bar2_fill(&mut self, _: u32, _: u8, _: u32) -> Result<(), NvStatus> {
        self.writes += 1;
        Ok(())
    }
    fn bar2_write64(&mut self, _: u32, _: u64) -> Result<(), NvStatus> {
        self.writes += 1;
        Ok(())
    }
    fn allocate_level(&mut self) -> Result<Result<u64, NvStatus>, NvStatus> {
        if self.fail_at == Some(self.allocated) {
            return Ok(Err(NvStatus(0x1a)));
        }
        self.allocated += 1;
        self.next += 0x1000;
        Ok(Ok(self.next))
    }
    fn release_level(&mut self, _: u64) -> Result<(), NvStatus> {
        self.released += 1;
        Ok(())
    }
    fn unbind(&mut self) -> Result<NvStatus, NvStatus> {
        self.unbound += 1;
        Ok(NvStatus::OK)
    }
}

#[test]
fn entries_and_constants() {
    assert_eq!((VA_START, VA_LIMIT), (0x400_0000, 0x23ff_ffff));
    assert_eq!(
        page_entry(Memory::Framebuffer, 0x7_fdb9_8000),
        Ok(0x7fdb_9801)
    );
    assert_eq!(page_entry(Memory::System, 0x1234_5000), Ok(0x0123_450f));
    assert_eq!(
        page_entry(Memory::System, 1 << 47),
        Err(NvStatus::NOT_SUPPORTED)
    );
    assert!(core::mem::size_of::<Space>() <= 512);
}

#[test]
fn what_is_not_reproduced_is_refused() {
    let plan = v100_plan();
    let mut io = Quiet::new();
    // Order: nothing is mapped before the instance block and the surface exist.
    let mut space = Space::new(0x2000, 64);
    assert_eq!(
        space.map_begin(&mut io, &plan),
        Err(NvStatus::INVALID_ARGUMENT)
    );
    space.instance_block_zero(&mut io, &plan, 0x5000).unwrap();
    assert_eq!(
        space.instance_block_zero(&mut io, &plan, 0x5000),
        Err(NvStatus::INVALID_ARGUMENT)
    );
    assert_eq!(
        space.map_system(&mut io, &plan, 0x9000, 0x1000),
        Err(NvStatus::INVALID_ARGUMENT)
    );
    // A surface beyond the first 8 MiB of the space.
    space
        .surface_zero(&mut io, &plan, 0x100_0000, 0x80_0001)
        .unwrap();
    assert_eq!(io.allocated, 0);
    assert_eq!(
        space.map_begin(&mut io, &plan),
        Err(NvStatus::NOT_SUPPORTED)
    );
    assert_eq!(io.allocated, 0);

    // A subcontext count _nv040326rm does not pass on.
    let mut space = Space::new(0x2000, SUBCONTEXT_LIMIT);
    assert_eq!(
        space.instance_block_zero(&mut io, &plan, 0x5000),
        Err(NvStatus::NOT_SUPPORTED)
    );

    // A level that cannot be allocated: the status, then nothing more.
    let mut io = Quiet::new();
    io.fail_at = Some(2);
    let mut space = Space::new(0x2000, 2);
    space.instance_block_zero(&mut io, &plan, 0x5000).unwrap();
    space
        .surface_zero(&mut io, &plan, 0x100_0000, 0x3000)
        .unwrap();
    assert_eq!(space.map_begin(&mut io, &plan), Ok(Ok(VA_START)));
    assert_eq!(space.instance_block_init(&mut io, &plan), Ok(NvStatus::OK));
    assert_eq!(space.map_finish(&mut io, &plan), Ok(NvStatus(0x1a)));
    assert_eq!(
        space.map_finish(&mut io, &plan),
        Err(NvStatus::NOT_SUPPORTED)
    );
    assert_eq!(
        space.unmap(&mut io, &plan, VA_START),
        Err(NvStatus::NOT_SUPPORTED)
    );
    assert_eq!(space.release(), Err(NvStatus::NOT_SUPPORTED));

    // A mapping after a removal while another one remains; a fifth mapping.
    let mut io = Quiet::new();
    let mut space = Space::new(0x2000, 2);
    space.instance_block_zero(&mut io, &plan, 0x5000).unwrap();
    space
        .surface_zero(&mut io, &plan, 0x100_0000, 0x3000)
        .unwrap();
    assert_eq!(space.map_begin(&mut io, &plan), Ok(Ok(VA_START)));
    assert_eq!(space.map_finish(&mut io, &plan), Ok(NvStatus::OK));
    // System memory the oracle did not reach.
    for (address, bytes) in [(1 << 47, 0x1000), ((1 << 47) - 0x1000, 0x1001)] {
        assert_eq!(
            space.map_system(&mut io, &plan, address, bytes),
            Err(NvStatus::NOT_SUPPORTED)
        );
    }
    let mut mapped = [0; 3];
    for slot in mapped.iter_mut() {
        *slot = space
            .map_system(&mut io, &plan, 0x20_0000, 0x1000)
            .unwrap()
            .unwrap();
    }
    assert_eq!(mapped, [0x400_3000, 0x400_4000, 0x400_5000]);
    assert_eq!(
        space.map_system(&mut io, &plan, 0x20_0000, 0x1000),
        Err(NvStatus::NOT_SUPPORTED)
    );
    assert_eq!(space.unmap(&mut io, &plan, mapped[0]), Ok(NvStatus::OK));
    assert_eq!(
        space.map_system(&mut io, &plan, 0x20_0000, 0x1000),
        Err(NvStatus::NOT_SUPPORTED)
    );
    assert_eq!(
        space.unmap(&mut io, &plan, mapped[0]),
        Err(NvStatus::INVALID_ARGUMENT)
    );
    for va in [VA_START, mapped[1]] {
        assert_eq!(space.unmap(&mut io, &plan, va), Ok(NvStatus::OK));
    }
    assert_eq!((io.unbound, io.released), (0, 0));
    assert_eq!(space.unmap(&mut io, &plan, mapped[2]), Ok(NvStatus::OK));
    // Page table, three directories, root.
    assert_eq!((io.unbound, io.allocated, io.released), (1, 5, 5));
    // An emptied space can be used again from the start.
    assert_eq!(space.map_begin(&mut io, &plan), Ok(Ok(VA_START)));
}
