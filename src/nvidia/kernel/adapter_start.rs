//! CPU timeout configuration at the adapter factory boundary.
use crate::{
    acr_bringup, bar1_bringup, device_software, fifo_bringup,
    firmware_pack::{self, LoadedPack},
    gpu::{GpuLease, LockedGpuRegisters},
    gpu_registry, gr_bringup,
    hypervisor::BuildProduct,
    irq::ColdRegistration,
    nvdec_bringup, pmu_bringup, runtime_threads,
    scheduling::{Diagnostics, ThreadServices},
    thread_state, timeout_runtime,
};
use nv_rs_abi::NvStatus;
use nv_rs_core::gpu::{
    bringup::ExecutedStatus,
    bus_stage, mc_load, mc_reset,
    stage::{self, Nv033863Record, Sanity},
    thread_timeout::Node,
    timer::init as timer_init,
};
// used only by the codegen audit's PMU wrappers (see `PmuWaitError`)
#[cfg(feature = "codegen_audit")]
use crate::pci::{PmuStartup, PmuStartupOwner};
#[cfg(feature = "codegen_audit")]
use nv_rs_core::gpu::{pmu_sequence, pmu_wait, timeout};
use nv_rs_core::mmu::{bar2_setup, placement, pramin};

unsafe extern "C" {
    fn nv_rs_rm_api_lock();
    fn nv_rs_rm_api_unlock();
    fn nv_rs_hardware_inventory() -> bool;
    fn nv_rs_bringup_level() -> u32;
    fn nv_rs_bringup_bar1() -> bool;
    fn nv_rs_runtime_engines() -> bool;
    fn nv_rs_nvlink_enabled() -> bool;
    fn nv_rs_bringup_note(pci: *mut core::ffi::c_void, code: u32, value: u32);
    fn nv_rs_open_trace_enabled() -> i32;
    fn nv_rs_os_busy_us(microseconds: u32);
    fn nv_rs_vram_limit_mb() -> u32;
    fn nv_rs_vram_limit_mb_map_copy(out: *mut u8, cap: usize) -> usize;
    fn nv_rs_force_pcie_gen() -> u32;
    fn nv_rs_force_pcie_gen_map_copy(out: *mut u8, cap: usize) -> usize;
    fn nv_rs_p100_hbm_ndiv() -> u32;
    fn nv_rs_p100_hbm_ndiv_map_copy(out: *mut u8, cap: usize) -> usize;
    fn nv_rs_hbm_clock_arch_log(
        arch_id: u32,
        from_khz: u32,
        to_khz: u32,
        from_ndiv: u32,
        to_ndiv: u32,
        lock_us: u32,
    );
    fn nv_rs_gddr5x_timing_profile() -> u32;
    fn nv_rs_gddr5x_timing_map_copy(out: *mut u8, cap: usize) -> usize;
    fn nv_rs_gddr5x_timing_log(profile: u32, from_t0: u32, to_t0: u32, from_t1: u32, to_t1: u32);
    fn nv_rs_pci_bdf(
        pci: *mut core::ffi::c_void,
        domain: *mut u16,
        bus: *mut u8,
        dev: *mut u8,
        func: *mut u8,
    ) -> bool;
    fn nv_rs_pci_upstream_max_gen(pci: *mut core::ffi::c_void) -> u32;
    fn nv_rs_pci_upstream_get_target_gen(pci: *mut core::ffi::c_void) -> u32;
    fn nv_rs_pci_upstream_set_target_gen(pci: *mut core::ffi::c_void, target_gen: u32) -> i32;
    fn nv_rs_pci_bar2_map(pci: *mut core::ffi::c_void, bytes: u64) -> i32;
    fn nv_rs_pci_bar2_unmap(pci: *mut core::ffi::c_void);
    fn nv_rs_pci_bar2_read32(pci: *mut core::ffi::c_void, offset: u64, value: *mut u32) -> i32;
    fn nv_rs_pci_bar2_write32(pci: *mut core::ffi::c_void, offset: u64, value: u32) -> i32;
    fn nv_rs_hardware_inventory_log(pci: *mut core::ffi::c_void, offset: u32, value: u32);
    fn nv_rs_rom_acpi_read(
        pci: *mut core::ffi::c_void,
        offset: u32,
        bytes: u32,
        destination: *mut core::ffi::c_void,
        status: *mut u32,
    ) -> i32;
    fn nv_rs_hardware_inventory_firmware(
        pci: *mut core::ffi::c_void,
        error: i32,
        records: u32,
        bytes: u32,
    );
    #[cfg(nv_rs_edu_guest)]
    fn vm_verify_open_irq(pci: *mut core::ffi::c_void, mode: u32) -> i32;
}

struct ApiGuard;

impl ApiGuard {
    unsafe fn acquire() -> Self {
        unsafe {
            nv_rs_rm_api_lock();
            Self
        }
    }
}

impl Drop for ApiGuard {
    fn drop(&mut self) {
        unsafe { nv_rs_rm_api_unlock() };
    }
}

// The ordinary startup path has no diagnostic callbacks. If configuration
// requests one, return the service error rather than claiming it executed.
struct UnavailableDiagnostics;
impl Diagnostics for UnavailableDiagnostics {
    fn print_node(&mut self, _: &Node) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn configured_timeout(&mut self, _: u64) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn assert_timeout(&mut self) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn log_yield(&mut self) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
}

fn status_errno(status: NvStatus) -> i32 {
    match status {
        NvStatus(0x51) => -12,
        NvStatus::NOT_SUPPORTED => -95,
        _ => -5,
    }
}

/// Configure the first software graph under its operation lock. The caller
/// supplies the real entry point address for the registry trace.
/// # Safety
/// The caller holds the selected adapter's access policy in process context.
/// Lock order is GPU operation, then software manager. Registration, clock
/// reads, current-entry reset, and release do not reenter the manager.
pub unsafe fn configure_timeout(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    caller: u64,
) -> Result<(), i32> {
    unsafe {
        configure_timeout_with(lease, guard, |registry, view| {
            let mut services = ThreadServices::new(UnavailableDiagnostics);
            let mut current = registry
                .enter(0, caller, &mut services)
                .map_err(status_errno)?
                .ok_or(-95)?;
            initialize_timeout(view, &mut current, &mut services)
        })
    }
}

unsafe fn configure_timeout_with(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    configure: impl FnOnce(&thread_state::Registry, device_software::View<'_>) -> Result<(), i32>,
) -> Result<(), i32> {
    unsafe {
        runtime_threads::with_configuration(|registry| {
            device_software::with(lease, guard, |view| {
                match view.record.phase() {
                    timeout_runtime::Phase::Configured => return Ok(()),
                    timeout_runtime::Phase::Fresh => {}
                    _ => return Err(-5),
                }
                configure(registry, view)
            })
            .map_err(|error| error.kernel)?
        })?
    }
}

fn initialize_timeout(
    mut view: device_software::View<'_>,
    current: &mut thread_state::Entry<'_>,
    services: &mut ThreadServices<UnavailableDiagnostics>,
) -> Result<(), i32> {
    let mut product = BuildProduct::current().map_err(|_| -95)?;
    view.initialize_timeout(current, &mut product, services)
        .map_err(|error| match error {
            timeout_runtime::Error::Parent(errno) => errno,
            timeout_runtime::Error::Service(status) => status_errno(status),
            _ => -5,
        })
}

/// Read-only GV100 registers logged for bring-up when the module parameter
/// asks for it: identity, interrupt and engine enables, PTIMER, the FIFO
/// configuration with its PBDMA runlist masks, the 64 device-info words, the
/// local memory range and the control and security words of the PMU, SEC2,
/// FECS and GPCCS Falcons. Each entry is a first offset and a word count.
static INVENTORY: [(u32, u32); 23] = [
    (0x0000_0000, 2),
    (0x0000_0a00, 1),
    (0x0000_0100, 2),
    (0x0000_0140, 2),
    (0x0000_0200, 1),
    (0x0000_1100, 1),
    (0x0000_1140, 1),
    (0x0000_9080, 1),
    (0x0000_9400, 1),
    (0x0000_9410, 1),
    (0x0008_8000, 4),
    (0x0000_2004, 1),
    (0x0000_2390, 16),
    (0x0002_2700, 64),
    (0x0010_0ce0, 1),
    (0x0010_a100, 1),
    (0x0010_a240, 1),
    (0x0008_7100, 1),
    (0x0008_7240, 1),
    (0x0040_9100, 1),
    (0x0040_9240, 1),
    (0x0041_a100, 1),
    (0x0041_a240, 1),
];

/// Diagnostic only. It performs no writes and is not part of initialization.
fn log_register_inventory(lease: &GpuLease) -> Result<(), i32> {
    let mut guard = unsafe { lease.lock_register_io() }?;
    for &(first, count) in INVENTORY.iter() {
        for index in 0..count {
            let offset = first + index * 4;
            let value = guard.read(offset)?;
            unsafe { nv_rs_hardware_inventory_log(guard.pci_token(), offset, value) };
        }
    }
    Ok(())
}

/// Diagnostic only. It performs no writes and is not part of initialization.
fn log_inventory(lease: &GpuLease) -> Result<(), i32> {
    log_register_inventory(lease)?;
    // Report whether the packed firmware container is installed and well
    // formed. Nothing is decoded or sent to the GPU here.
    let guard = unsafe { lease.lock_register_io() }?;
    let pci = guard.pci_token();
    drop(guard);
    let (error, records, bytes) = match unsafe { LoadedPack::request_gv100(pci) } {
        Ok(loaded) => match loaded.pack() {
            Ok(pack) => (0, pack.len(), loaded.size() as u32),
            Err(_) => (-22, 0, 0),
        },
        Err(firmware_pack::Error::Request(error)) => (error, 0, 0),
        Err(firmware_pack::Error::Format(_)) => (-22, 0, 0),
    };
    unsafe { nv_rs_hardware_inventory_firmware(pci, error, records, bytes) };
    Ok(())
}

struct McRegisters<'a>(&'a mut LockedGpuRegisters);
impl nv_rs_core::gpu::registers::RegisterIo for McRegisters<'_> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        self.0.read32(offset)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.0.write32(offset, value)
    }
}
impl mc_load::Io for McRegisters<'_> {
    fn delay_us(&mut self, microseconds: u32) -> Result<(), NvStatus> {
        unsafe { nv_rs_os_busy_us(microseconds) };
        Ok(())
    }
}

/// Note codes logged by the first-open hardware bring-up stages.
const NOTE_MC_RESET: u32 = 0x4d43_0003;
const NOTE_MC_RESET_ENABLE: u32 = 0x4d43_0004;
const NOTE_CE_PREBOND: u32 = 0x5343_0002;
const NOTE_RESET_DIAGNOSTIC: u32 = 0x4d43_00d0;
const NOTE_MC_LOAD: u32 = 0x4d43_0001;
/// The PMC enable word or the bus interrupt mask could not be written back
/// at the end of first-open teardown (or the registers could not be locked
/// for it): the value that PMC enable should have.
const NOTE_RESTORE_FAILED: u32 = 0x4d43_00fe;

/// Services of the first-open engine reset _nv043609rm for the unified
/// first-open stage path. The full reset reaches only the register, delay
/// and bus methods; the partial-reset callees have no provider here.
pub(crate) struct McReset<'a>(pub(crate) &'a mut LockedGpuRegisters);
impl McReset<'_> {
    fn note(&mut self, value: u32) {
        unsafe { nv_rs_bringup_note(self.0.pci_token(), NOTE_RESET_DIAGNOSTIC, value) };
    }
}
impl nv_rs_core::gpu::registers::RegisterIo for McReset<'_> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        self.0.read32(offset)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.0.write32(offset, value)
    }
}
impl bus_stage::Diagnostics for McReset<'_> {
    fn log(&mut self, _module: u32, location: u32) -> Result<(), NvStatus> {
        self.note(location);
        Ok(())
    }
    fn log_status(
        &mut self,
        _module: u32,
        location: u32,
        _status: NvStatus,
    ) -> Result<(), NvStatus> {
        self.note(location);
        Ok(())
    }
    fn log_bus_timeout(
        &mut self,
        _module: u32,
        location: u32,
        address: u32,
        detail: u32,
        _bit0: u32,
    ) -> Result<(), NvStatus> {
        self.note(location);
        self.note(address);
        self.note(detail);
        Ok(())
    }
    fn assert_failed(&mut self, line: u32) -> Result<(), NvStatus> {
        self.note(line);
        Ok(())
    }
    fn nv046747(&mut self, _status: NvStatus, line: u32) -> Result<(), NvStatus> {
        self.note(line);
        Ok(())
    }
    fn nv046752(&mut self, _level: u32, _status: NvStatus, line: u32) -> Result<(), NvStatus> {
        self.note(line);
        Ok(())
    }
}
/// The function at OBJBUS+220 uses none of these; StateLoad proper does, and
/// its providers (BAR2 instance block, system-memory flush, GPU+22c8 object)
/// do not exist yet.
impl bus_stage::LoadServices for McReset<'_> {
    fn nv030976(&mut self, _region: u32) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_slot_5c8(&mut self, _region: u32) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_1f80_slot_4e8(&mut self) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn bar2_instance_address(&mut self) -> Result<u64, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn bar2_instance_aperture(&mut self) -> Result<u8, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv039553(&mut self) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv036619(&mut self) -> Result<bool, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_22c8_11d8_present(&mut self) -> Result<bool, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv019282(&mut self, _id: u32, _byte: u8) -> Result<u8, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv019141(&mut self, _id: u32, _byte: u8) -> Result<u8, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
}
impl mc_reset::Services for McReset<'_> {
    fn delay_us(&mut self, microseconds: u32) -> Result<(), NvStatus> {
        unsafe { nv_rs_os_busy_us(microseconds) };
        Ok(())
    }
    /// Needs the FIFO engine table; only the partial reset asks for it.
    fn fifo_engine_reset_bit(
        &mut self,
        _descriptor: u32,
    ) -> Result<Result<u32, NvStatus>, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    /// Needs the constructed timer object; only the partial reset calls it.
    fn timer_slot_180(&mut self, _argument: u32) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    /// _nv018640rm on a bus object as its GV100 constructor leaves it: the
    /// function reads only the interrupt mask word at OBJBUS+668.
    fn bus_slot_220(&mut self) -> Result<ExecutedStatus, NvStatus> {
        let state = bus_stage::State {
            bus_460: 0,
            bus_461: 0,
            bus_467: 0,
            bus_469: 0,
            bus_5e4: 0,
            bus_5e8: 0,
            bus_5f0: 0,
            bus_664: 0,
            bus_668: bus_stage::INTERRUPT_MASK_AT_CONSTRUCT,
            gpu_4dd8: 0,
            gpu_1ec0_4384: 0,
        };
        let (_, status) = bus_stage::load_slot_220(self, state)?;
        Ok(ExecutedStatus::completed(status))
    }
    fn log_status(
        &mut self,
        _module: u32,
        location: u32,
        _status: NvStatus,
    ) -> Result<(), NvStatus> {
        self.note(location);
        Ok(())
    }
    fn nv046747(&mut self, _status: NvStatus, line: u32) -> Result<(), NvStatus> {
        self.note(line);
        Ok(())
    }
}
const NOTE_TIMER_INIT: u32 = 0x544d_0001;
const NOTE_TIMER_DIAGNOSTIC: u32 = 0x544d_00d0;

struct TimerInit<'a> {
    registers: &'a mut LockedGpuRegisters,
    clock: crate::clock::LinuxClock,
}
impl nv_rs_core::gpu::registers::RegisterIo for TimerInit<'_> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        self.registers.read32(offset)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.registers.write32(offset, value)
    }
}
impl timer_init::Io for TimerInit<'_> {
    fn system_time(&mut self) -> Result<timer_init::SystemTime, NvStatus> {
        Ok(self.clock.system_time())
    }
    fn diagnostic(&mut self, event: timer_init::Diagnostic) -> Result<(), NvStatus> {
        let value = match event {
            timer_init::Diagnostic::ControlMessage4e => 0x4e,
            timer_init::Diagnostic::ControlMessage50 => 0x50,
            timer_init::Diagnostic::Assertion50 => 0x1050,
        };
        unsafe { nv_rs_bringup_note(self.registers.pci_token(), NOTE_TIMER_DIAGNOSTIC, value) };
        Ok(())
    }
}

/// GV100 timer StateInitLocked _nv059663rm. The timer object is not
/// constructed here: its byte 24e is the value the GV100 property initializer
/// _nv005844rm selects (clear) and its busy word starts at zero as the
/// original constructor leaves it.
fn timer_init_locked(lease: &GpuLease, guard: &mut LockedGpuRegisters) -> Result<NvStatus, i32> {
    let selection = unsafe {
        device_software::with(lease, guard, |view| {
            view.parent.with_image(|image| timer_init::Selection {
                gpu_90b: image[0x90b] != 0,
                timer_24e: false,
                gpu_998: image[0x998] != 0,
                gpu_69e4: u32::from_le_bytes([
                    image[0x69e4],
                    image[0x69e5],
                    image[0x69e6],
                    image[0x69e7],
                ]),
                gpu_e01: image[0xe01] != 0,
            })
        })
    }
    .map_err(|error| error.kernel)??;
    let mut state = timer_init::InitState::from_owner(0);
    let mut io = TimerInit {
        registers: guard,
        clock: crate::clock::LinuxClock,
    };
    timer_init::initialize_locked(&mut io, &mut state, &selection)
        .map(|executed| executed.status())
        .map_err(status_errno)
}

/// Note codes of the BAR2 bring-up level.
const NOTE_BAR2_STAGE: u32 = 0x4232_0001;
const NOTE_BAR2_BLOCK: u32 = 0x4232_0002;
const NOTE_BAR2_SELF_MAP: u32 = 0x4232_0003;
const NOTE_BAR2_PRAMIN: u32 = 0x4232_0004;
const NOTE_BAR2_VERIFY: u32 = 0x4232_0005;
const NOTE_BAR2_TEARDOWN: u32 = 0x4232_0006;

/// Placement notes. 0x10 to 0x17 carry the register words the placement is
/// computed from, in the order of `placement_register`; the fault-buffer
/// words are the value of the last read.
const NOTE_PLACEMENT_INPUT: u32 = 0x4232_0010;
const NOTE_PLACEMENT_CLASS: u32 = 0x4232_0018;
const NOTE_PLACEMENT_HIDDEN_LIMIT: u32 = 0x4232_0020;
/// Addresses are noted in 4 KiB pages.
const NOTE_PLACEMENT_RESERVED_BASE: u32 = 0x4232_0021;
const NOTE_PLACEMENT_RESERVED_SIZE: u32 = 0x4232_0022;
const NOTE_PLACEMENT_COMPTAG_STORE: u32 = 0x4232_0023;
const NOTE_PLACEMENT_MMU_READ_PAGE: u32 = 0x4232_0024;
const NOTE_PLACEMENT_MMU_WRITE_PAGE: u32 = 0x4232_0025;
const NOTE_PLACEMENT_FLUSH_PAGE: u32 = 0x4232_0026;
const NOTE_PLACEMENT_TEST_PAGE: u32 = 0x4232_0027;
const NOTE_PLACEMENT_WPR_SIZED: u32 = 0x4232_0028;
/// Base of the internal heap region with the cross-object sizes taken as
/// zero, which is the highest base the original can have.
const NOTE_PLACEMENT_INTERNAL_BASE: u32 = 0x4232_0029;
const NOTE_PLACEMENT_REFUSAL: u32 = 0x4232_002f;
/// Refusal reasons of the placement (value of `NOTE_PLACEMENT_REFUSAL`).
const REFUSAL_NOT_3D_CONTROLLER: u32 = 1;
const REFUSAL_REGISTER_WORD: u32 = 2;
/// Detail: `placement_error_code`.
const REFUSAL_PLACEMENT: u32 = 3;
/// The placement registers in note order. A match and not a table: the
/// module must not reference statics through the GOT.
const fn placement_register(index: usize) -> u32 {
    match index {
        0 => placement::FRAMEBUFFER_RANGE,
        1 => placement::ACCESS_COUNTER_ENTRIES,
        2 => FAULT_BUFFER_0_SIZE,
        3 => FAULT_BUFFER_1_SIZE,
        4 => placement::FIFO_CHANNELS,
        5 => placement::COPY_ENGINE_0_CAPABILITIES,
        6 => placement::LTC_GEOMETRY,
        _ => placement::LTC_COUNT,
    }
}
const FAULT_BUFFER_0_SIZE: u32 = 0x10_0e34;
const FAULT_BUFFER_1_SIZE: u32 = 0x10_0e48;
/// PCI configuration word 8 (revision and class code) in the BAR0 mirror.
const PCI_CLASS_REGISTER: u32 = 0x8_8008;
const PRAMIN_WINDOW_REGISTER: u32 = 0x1700;

struct Bar2Io<'a> {
    registers: &'a mut LockedGpuRegisters,
    default_us: u32,
    deadline_ns: u64,
}
impl bar2_setup::Io for Bar2Io<'_> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        nv_rs_core::gpu::registers::RegisterIo::read32(self.registers, offset)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        nv_rs_core::gpu::registers::RegisterIo::write32(self.registers, offset, value)
    }
    fn bar2_read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        let mut value = 0;
        match unsafe {
            nv_rs_pci_bar2_read32(self.registers.pci_token(), u64::from(offset), &mut value)
        } {
            0 => Ok(value),
            _ => Err(NvStatus(0xffff)),
        }
    }
    fn bar2_write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        match unsafe {
            nv_rs_pci_bar2_write32(self.registers.pci_token(), u64::from(offset), value)
        } {
            0 => Ok(()),
            _ => Err(NvStatus(0xffff)),
        }
    }
    /// The mapping is uncached, so stores are not buffered.
    fn write_combine_flush(&mut self) {}
    fn timeout_start(&mut self, _wait: bar2_setup::Wait) {
        self.deadline_ns = crate::clock::LinuxClock
            .monotonic_ns()
            .saturating_add(u64::from(self.default_us) * 1000);
    }
    fn timeout_check(&mut self, _wait: bar2_setup::Wait) -> NvStatus {
        if crate::clock::LinuxClock.monotonic_ns() < self.deadline_ns {
            NvStatus::OK
        } else {
            bar2_setup::TIMEOUT
        }
    }
    /// The memory system's level-2 cache service (_nv041683rm) is not
    /// implemented, so the pattern test stops at its first use.
    fn l2_invalidate_evict(&mut self, _flags: u32) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
}

/// Register access of the placement chain. It remembers the first and the
/// last value read from each placement register.
struct PlacementIo<'a> {
    registers: &'a mut LockedGpuRegisters,
    first: [Option<u32>; 8],
    last: [u32; 8],
}
impl nv_rs_core::gpu::registers::RegisterIo for PlacementIo<'_> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        let value = nv_rs_core::gpu::registers::RegisterIo::read32(self.registers, offset)?;
        let mut index = 0;
        while index < 8 {
            if placement_register(index) == offset {
                self.first[index].get_or_insert(value);
                self.last[index] = value;
            }
            index += 1;
        }
        Ok(value)
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        nv_rs_core::gpu::registers::RegisterIo::write32(self.registers, offset, value)
    }
}
impl nv_rs_core::gpu::gmmu_fault_buffer_size::Services for PlacementIo<'_> {
    /// Only the rewrite form of _nv040937rm logs; its predicates are clear here.
    fn log(&mut self, _module: u32, _location: u32) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv046745(&mut self, _line: u32) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
}

fn placement_error_code(error: placement::Error) -> u32 {
    match error {
        placement::Error::Asserted(line) => 0x1000_0000 | line,
        placement::Error::Status(status) => 0x2000_0000 | status,
        placement::Error::Levels(error) => 0x3000_0000 | (bar2_error_code(error) & 0xff),
        placement::Error::Regions => 0x4000_0000,
        placement::Error::NoSpace => 0x5000_0000,
        placement::Error::Capacity => 0x6000_0000,
        placement::Error::Foreign => 0x7000_0000,
        placement::Error::Register(status) => 0x8000_0000 | status.0,
    }
}

/// The first-open placement from the registers of this board, read in the
/// original order: LTC count and framebuffer range (region table,
/// _nv043988rm), LTC geometry (_nv045238rm), then the hidden-range chain of
/// _nv039316rm, which also rewrites the two fault-buffer size registers with
/// bit 30 set as _nv040937rm does. Those two registers are written back
/// afterwards if that changed them.
///
/// Refused, with the reason noted: a board whose PCI base/sub-class is neither
/// 3D controller (`0x030200`, headless Tesla V100) nor VGA controller
/// (`0x030000`, display-equipped Quadro GV100 / TITAN V), a register word with
/// the PRI error signature, and every input for which the original asserts or
/// fails. On `0x030000` boards with display not fused off (`0x21c04` bit 0 == 0),
/// `first_open_with_display` adds the 64 KiB `DisplayInstanceMemory` prefix
/// (`_nv037477rm`), any active `VGA_WORKSPACE_BASE` (`0x625f04`) reservation
/// (`_nv060370rm` / `_nv044084rm`), and the 4-head ISO internal-heap
/// reservation (`_nv043815rm`).
/// Assumed and not checked here: no registry override of the original
/// (RMBug1848110War, RMBar2ApertureSizeMB, RMSetMmuDummyPageSize,
/// OverrideFbSize, instance-location overrides), the GV100 defaults of the
/// objects this path does not construct (`HiddenConfig::GV100_FIRST_OPEN`),
/// and no retired page inside the top of the internal heap region.
#[inline(never)]
fn compute_placement(
    guard: &mut LockedGpuRegisters,
    verified_display: Option<placement::VerifiedDisplayClass>,
) -> Result<placement::Placement, i32> {
    let pci = guard.pci_token();
    let note = |code, value| unsafe { nv_rs_bringup_note(pci, code, value) };
    let refuse = |reason, detail| {
        note(NOTE_PLACEMENT_REFUSAL, reason);
        note(NOTE_PLACEMENT_REFUSAL, detail);
        note(NOTE_BAR2_STAGE, 0xffff_0001);
        Err(-95)
    };
    let verified = match verified_display {
        Some(v) => v,
        None => match placement::verify_vga_display_class(guard.read(PCI_CLASS_REGISTER), || {
            guard.read(placement::DISPLAY_FUSE)
        }) {
            Ok(v) => v,
            Err(placement::DisplayVerifyError::BadRegisterWord(reg)) => {
                return refuse(REFUSAL_REGISTER_WORD, reg);
            }
            Err(placement::DisplayVerifyError::Io { errno, .. }) => return Err(errno),
        },
    };
    let class = verified.pci_class;
    note(NOTE_PLACEMENT_CLASS, class);
    let base_class = class >> 8;
    if base_class != 0x03_0200 && base_class != 0x03_0000 {
        return refuse(REFUSAL_NOT_3D_CONTROLLER, class);
    }
    // Reuse the VGA display classification verified during pre_init before mc_reset /
    // mc_load ran so display-aware placement is always consistent with PDISP state.
    let (display, vga_workspace) = match verified.vga_display_present {
        Some(true) => {
            let vga = guard.read(placement::VGA_WORKSPACE_BASE)?;
            if vga == u32::MAX || vga >> 20 == 0xbad {
                return refuse(REFUSAL_REGISTER_WORD, placement::VGA_WORKSPACE_BASE);
            }
            (Some(placement::DisplayReservation::GV100), Some(vga))
        }
        Some(false) | None => (None, None),
    };
    let mut io = PlacementIo {
        registers: guard,
        first: [None; 8],
        last: [0; 8],
    };
    let read = |io: &mut PlacementIo, offset| {
        nv_rs_core::gpu::registers::RegisterIo::read32(io, offset).map_err(|_| -5)
    };
    let ltc_count = read(&mut io, placement::LTC_COUNT)?;
    let framebuffer_range = read(&mut io, placement::FRAMEBUFFER_RANGE)?;
    let ltc_geometry = read(&mut io, placement::LTC_GEOMETRY)?;
    let hidden =
        placement::hidden_aperture_bytes(&mut io, placement::HiddenConfig::GV100_FIRST_OPEN);
    let (first, last) = (io.first, io.last);
    // _nv040937rm leaves bit 30 set; this path leaves the registers as found.
    let mut index = 2;
    while index < 4 {
        if let Some(found) = first[index] {
            if found != last[index] {
                guard.write(placement_register(index), found)?;
            }
        }
        index += 1;
    }
    // A read the PRI hub rejected returns 0xbadXXXXX.
    let mut rejected = None;
    let mut index = 0;
    while index < 8 {
        note(NOTE_PLACEMENT_INPUT + index as u32, last[index]);
        if first[index].is_some() && last[index] >> 20 == 0xbad && rejected.is_none() {
            rejected = Some(placement_register(index));
        }
        index += 1;
    }
    if let Some(register) = rejected {
        return refuse(REFUSAL_REGISTER_WORD, register);
    }
    let computed = hidden.and_then(|hidden_bytes| {
        placement::first_open_with_display(
            placement::Inputs {
                framebuffer_range,
                hidden_bytes,
                ltc_geometry,
                ltc_count,
                workaround: false,
                attribute_bytes: 0,
                other_heap_bytes: 0,
            },
            display,
            vga_workspace,
        )
    });
    let computed = match computed {
        Ok(computed) => computed,
        Err(error) => return refuse(REFUSAL_PLACEMENT, placement_error_code(error)),
    };
    let pages = |address: u64| (address >> 12) as u32;
    note(
        NOTE_PLACEMENT_HIDDEN_LIMIT,
        computed.ranges.hidden_limit as u32,
    );
    note(NOTE_PLACEMENT_RESERVED_BASE, pages(computed.reserved_base));
    note(NOTE_PLACEMENT_RESERVED_SIZE, computed.reserved_size as u32);
    note(
        NOTE_PLACEMENT_COMPTAG_STORE,
        computed.comptag_store.map_or(0, pages),
    );
    note(NOTE_PLACEMENT_MMU_READ_PAGE, pages(computed.mmu_read_page));
    note(
        NOTE_PLACEMENT_MMU_WRITE_PAGE,
        pages(computed.mmu_write_page),
    );
    note(NOTE_PLACEMENT_FLUSH_PAGE, pages(computed.flush_page));
    note(NOTE_PLACEMENT_TEST_PAGE, pages(computed.test_page));
    note(
        NOTE_PLACEMENT_WPR_SIZED,
        computed.later_wpr_sized_request.map_or(0xffff_ffff, pages),
    );
    note(NOTE_PLACEMENT_INTERNAL_BASE, pages(computed.internal_base));
    Ok(computed)
}

fn bar2_error_code(error: bar2_setup::Error) -> u32 {
    match error {
        bar2_setup::Error::Unsupported => 1,
        bar2_setup::Error::Layout => 2,
        bar2_setup::Error::Address => 3,
        bar2_setup::Error::Window(_) => 4,
        bar2_setup::Error::Verify(_) => 5,
        bar2_setup::Error::Register(status) => 0x1000_0000 | status.0,
        bar2_setup::Error::Timeout(wait) => 0x2000_0000 | wait.line(),
        bar2_setup::Error::Wait(wait, _) => 0x3000_0000 | wait.line(),
        bar2_setup::Error::Cache(status) => 0x5000_0000 | status.0,
    }
}

/// Levels 5 to 9 when they run with BAR2 bound, and their results.
struct Upper<'a> {
    firmware: Option<&'a Result<LoadedPack, crate::firmware_pack::Error>>,
    /// The level asked for: 7, 8 or 9.
    level: u32,
    /// Whether `upper_levels` was reached.
    ran: bool,
    nvdec: Option<Result<(), i32>>,
    fifo: Option<Result<(), i32>>,
    graphics: Option<Result<(), i32>>,
    acr: Option<Result<(), i32>>,
    pmu: Option<Result<(), i32>>,
}

/// Levels 5 and 6 inside the BAR2 step, with level 7, level 8 or level 9.
///
/// Level 7 runs Graphics InitLocked, StateLoad and StateUnload
/// (`gr_bringup`) between the host load and the host unload of level 6, on
/// the heap as level 6 has it alone. No ACR routine is called at level 7.
///
/// Level 8 is the ACR level and does not run the Graphics level: the
/// requests the original makes before the runlist buffers come first on the
/// heap model (`acr_bringup::place_first`); when they cannot be made, level 6
/// runs on the heap as it does alone and level 8 refuses.
///
/// Level 9 places the same requests and then runs the ACR level between the
/// host load and the host unload of level 6, with `pmu_bringup` inside it
/// between the ACR load and the ACR unload: the host stays loaded and the
/// regions stay set while Graphics is loaded and the firmware processors are
/// started, as in the original.
#[inline(never)]
fn upper_levels(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    plan: &bar2_setup::Plan,
    computed: &placement::Placement,
    upper: &mut Upper<'_>,
) {
    let pci = guard.pci_token();
    upper.ran = true;
    let acr = upper.level >= 8;
    let top_not_run = |pci| {
        if acr {
            acr_bringup::not_run(pci);
            if upper.level >= 9 {
                pmu_bringup::not_run(pci);
            }
        } else {
            gr_bringup::not_run(pci);
        }
    };
    let Some(firmware) = upper.firmware else {
        top_not_run(pci);
        return;
    };
    let nvdec = nvdec_bringup::run(lease, guard, firmware);
    upper.nvdec = Some(nvdec.map(|_| ()));
    let Ok(nvdec_present) = nvdec else {
        unsafe { nv_rs_bringup_note(pci, fifo_bringup::NOTE_STAGE, fifo_bringup::STAGE_NOT_RUN) };
        top_not_run(pci);
        return;
    };
    let mut heap = computed.heap_after_test().ok();
    if !acr {
        let mut graphics = gr_bringup::Level::new(lease, firmware, computed);
        let fifo = fifo_bringup::run(lease, guard, heap, Some(&mut graphics));
        upper.fifo = Some(fifo.map(|_| ()));
        // The host load did not complete, so the level was not called.
        upper.graphics = Some(graphics.result.unwrap_or_else(|| {
            gr_bringup::not_run(pci);
            Err(-95)
        }));
        return;
    }
    let mut placed = None;
    if let Some((after, first)) = heap
        .as_ref()
        .and_then(|model| acr_bringup::place_first(pci, model, nvdec_present))
    {
        heap = Some(after);
        placed = Some(first);
    }
    if upper.level >= 9 {
        let mut level = pmu_bringup::Level {
            lease,
            firmware,
            plan,
            computed,
            placed,
            acr: None,
            result: None,
            skip_reset: None,
            falcons_started: false,
        };
        let fifo = fifo_bringup::run(lease, guard, heap, Some(&mut level));
        upper.fifo = Some(fifo.map(|_| ()));
        level.post_unload(guard);
        // Without a completed host load neither level was called.
        upper.acr = Some(level.acr.unwrap_or_else(|| {
            acr_bringup::not_run(pci);
            Err(-95)
        }));
        upper.pmu = Some(level.result.unwrap_or_else(|| {
            pmu_bringup::not_run(pci);
            Err(-95)
        }));
        return;
    }
    let fifo = fifo_bringup::run(lease, guard, heap, None);
    upper.fifo = Some(fifo.map(|_| ()));
    match fifo {
        Ok(after) => {
            upper.acr = Some(acr_bringup::run(
                lease,
                guard,
                firmware,
                plan,
                computed.comptag_store,
                after,
                placed,
                None,
            ));
        }
        Err(_) => acr_bringup::not_run(pci),
    }
}

/// Bring-up level 4: the BAR2 part of the GV100 KernelBus InitLocked body
/// (_nv039592rm) on the placement computed from this board's registers
/// (`compute_placement`), a read of the first page-directory words through
/// the new BAR2 mapping and through PRAMIN, then the unbind tail and the
/// saved window. Framebuffer words it wrote stay written. On success it
/// returns the heap model after the test page was released, from which a
/// later level places its own requests.
///
/// With `upper`, levels 5 to 8 run while the space is bound, between the
/// read-back diagnostics and the unbind tail, as the original has BAR2 bound
/// from KernelBus InitLocked on. The register accesses of each level are the
/// same either way.
///
/// With `bar1` (module parameter `bringup_bar1`), the BAR1 option
/// (`bar1_bringup::run`) follows while the space is still bound, and its
/// result is stored there. Without it no BAR1 access is made and the
/// function is as it was for levels 4 to 9.
#[inline(never)]
fn bar2_diag_verify(
    pci: *mut core::ffi::c_void,
    io: &mut Bar2Io<'_>,
    window: &mut pramin::Window,
    plan: &bar2_setup::Plan,
) {
    let note = |code, value| unsafe { nv_rs_bringup_note(pci, code, value) };
    let offset = plan.page_levels_va() as u32;
    for word in [offset, offset + 4] {
        match bar2_setup::Io::bar2_read32(io, word) {
            Ok(value) => note(NOTE_BAR2_SELF_MAP, value),
            Err(status) => note(NOTE_BAR2_SELF_MAP, 0x8000_0000 | status.0),
        }
    }
    let directory = plan.page_directory();
    let through_pramin =
        bar2_setup::Io::write32(io, PRAMIN_WINDOW_REGISTER, (directory >> 16) as u32).and_then(
            |()| {
                let low = bar2_setup::Io::read32(io, 0x70_0000 + (directory & 0xffff) as u32)?;
                let high = bar2_setup::Io::read32(io, 0x70_0004 + (directory & 0xffff) as u32)?;
                Ok((low, high))
            },
        );
    match through_pramin {
        Ok((low, high)) => {
            note(NOTE_BAR2_PRAMIN, low);
            note(NOTE_BAR2_PRAMIN, high);
        }
        Err(status) => note(NOTE_BAR2_PRAMIN, 0x8000_0000 | status.0),
    }
    *window = pramin::Window::new();
    let verified = bar2_setup::set_default_window(io, window, plan)
        .and_then(|()| bar2_setup::verify(io, window, plan));
    note(
        NOTE_BAR2_VERIFY,
        match verified {
            Ok(()) => 0,
            Err(error) => bar2_error_code(error),
        },
    );
}

#[inline(never)]
fn bar2_setup_run(
    pci: *mut core::ffi::c_void,
    io: &mut Bar2Io<'_>,
    window: &mut pramin::Window,
    plan: &bar2_setup::Plan,
) -> Result<(), bar2_setup::Error> {
    let note = |code, value| unsafe { nv_rs_bringup_note(pci, code, value) };
    let mut outcome = bar2_setup::set_default_window(io, window, plan);
    note(NOTE_BAR2_STAGE, 0x0001_0000 | u32::from(outcome.is_err()));
    if outcome.is_ok() {
        outcome = bar2_setup::setup_gpu_va_space(io, window, plan);
        note(NOTE_BAR2_STAGE, 0x0002_0000 | u32::from(outcome.is_err()));
    }
    if outcome.is_ok() {
        outcome = bar2_setup::commit(io, window, plan);
        note(NOTE_BAR2_STAGE, 0x0003_0000 | u32::from(outcome.is_err()));
    }
    outcome
}

#[inline(never)]
fn bar2_bringup(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    verified_display: Option<placement::VerifiedDisplayClass>,
    upper: Option<&mut Upper<'_>>,
    bar1: Option<&mut Option<Result<(), i32>>>,
) -> Result<Option<placement::InternalHeap<4>>, i32> {
    let pci = guard.pci_token();
    let note = |code, value| unsafe { nv_rs_bringup_note(pci, code, value) };
    let default_us = unsafe {
        device_software::with(lease, guard, |mut view| {
            view.with_timeout_data(|data| data.default_us)
        })
    }
    .map_err(|error| error.kernel)?
    .map_err(|_| -95)?;
    let computed = compute_placement(guard, verified_display)?;
    let saved_window = guard.read(PRAMIN_WINDOW_REGISTER)?;
    let inputs = bar2_setup::Inputs {
        visible_limit: computed.ranges.visible_limit,
        hidden_base: computed.ranges.hidden_base,
        hidden_limit: computed.ranges.hidden_limit,
        rm_aperture_limit: placement::DEFAULT_RM_APERTURE_LIMIT,
        // `bar2_setup::Plan` places [BAR1_inst, BAR2_inst, PD, PT] starting at
        // `reserved_base`. On display-enabled GV100 SKUs, DisplayInstanceMemory
        // precedes BAR1_inst inside `[computed.reserved_base .. bar1_instance_block())`;
        // on headless Tesla V100 `layout.bar1_instance == 0` so this is identical.
        reserved_base: computed.bar1_instance_block(),
        // _nv039600rm: MemoryManager+830 megabytes less 1 MiB.
        default_window: (computed.megabytes << 20) - 0x10_0000,
        flush_page: computed.flush_page,
        verify_page: computed.test_page,
    };
    let plan = match bar2_setup::Plan::new(inputs) {
        Ok(plan) => plan,
        Err(error) => {
            note(NOTE_BAR2_STAGE, 0xffff_0002);
            note(NOTE_BAR2_STAGE, bar2_error_code(error));
            return Err(-95);
        }
    };
    let mapped = unsafe { nv_rs_pci_bar2_map(pci, plan.bar2_mapping_bytes()) };
    if mapped != 0 {
        note(NOTE_BAR2_STAGE, 0xffff_0003);
        return Err(mapped);
    }
    let mut window = pramin::Window::new();
    let mut io = Bar2Io {
        registers: guard,
        default_us,
        deadline_ns: 0,
    };
    let outcome = bar2_setup_run(pci, &mut io, &mut window, &plan);
    if let Err(error) = outcome {
        note(NOTE_BAR2_STAGE, bar2_error_code(error));
    }
    if let Ok(block) = bar2_setup::Io::read32(&mut io, 0x1714) {
        note(NOTE_BAR2_BLOCK, block);
    }
    if outcome.is_ok() {
        bar2_diag_verify(pci, &mut io, &mut window, &plan);
    }
    if let (Some(upper), Ok(())) = (upper, &outcome) {
        upper_levels(lease, guard, &plan, &computed, upper);
    }
    if let Some(bar1) = bar1 {
        *bar1 = Some(match outcome {
            Ok(()) => bar1_bringup::run(guard, &plan, &computed, default_us),
            Err(_) => {
                bar1_bringup::not_run(pci);
                Err(-95)
            }
        });
    }
    let mut io = Bar2Io {
        registers: guard,
        default_us,
        deadline_ns: 0,
    };
    let torn_down = bar2_setup::teardown(&mut io, &mut window, &plan);
    note(
        NOTE_BAR2_TEARDOWN,
        match torn_down {
            Ok(()) => 0,
            Err(error) => bar2_error_code(error),
        },
    );
    unsafe { nv_rs_pci_bar2_unmap(pci) };
    guard.write(PRAMIN_WINDOW_REGISTER, saved_window)?;
    match (outcome, torn_down) {
        (Ok(()), Ok(())) => Ok(computed.heap_after_test().ok()),
        _ => Err(-5),
    }
}

/// Unified owner of the GPU lock interval and hardware bring-up stages for
/// the unicast first-open stage wrappers (`stage::pre_init` / `_nv031503rm`,
/// `stage::init` / `_nv031501rm`, `stage::load` / `_nv031502rm`) and teardown.
///
/// The original takes every GPU lock for the INIT module. This owner takes
/// the selected GPU's operation mutex while the caller holds the RM API lock.
///
/// `level == 0` keeps the default no-write gate: `stage::pre_init` runs the
/// retained GPU image sanity check and stops at `state_pre_init` with
/// `NvStatus::NOT_SUPPORTED` (`-EOPNOTSUPP`), performing zero register writes.
///
/// `level >= 1` (selected by `bringup=1..=9` or `runtime_engines=1` which sets
/// `level = 9`) executes the real GV100 hardware bring-up stages through the
/// faithful unicast stage pipeline:
/// - `stage::pre_init` (`_nv031503rm`): sanity gate, cold-POST VBIOS PMU
///   Devinit (`_nv031121rm` / `_nv000283rm`) if `0x2240c` bit 1 is clear,
///   PMC/BUS register save, and pre-stage engine reset (`_nv043609rm`,
///   level >= 3).
/// - `stage::init` (`_nv031501rm`): `OBJMC` engine enable (`mc_load::load`)
///   and `OBJTMR` `StateInitLocked` (`timer_init_locked`, level >= 2).
/// - `stage::load` (`_nv031502rm`): `KernelBus` BAR2 setup (`bar2_bringup`,
///   level >= 4), Levels 5–9 (`nvdec_bringup`, `fifo_bringup`, `gr_bringup` +
///   golden GR context, `acr_bringup`, `pmu_bringup` + SEC2/FECS/GPCCS),
///   `bar1_bringup` (when `bringup_bar1=1` or persistent `run_runtime_hold`
///   when `runtime_engines=1`), reverse-order engine unload, and the faithful
///   `stage::load` tail (`gpu_e01`, `nv038618`, `gpu_4de7_and_52f9`,
///   `link_encryption`, `attach_mask`, `set_system_encryption`,
///   `record_init_status`).
/// - `teardown()`: optional post-bring-up inventory pass, unconditional
///   `PMC_ENABLE` / `BUS_INTR_EN_0` restore, and ACR WPR region check.
struct StageOwner<'a> {
    lease: &'a GpuLease,
    guard: Option<LockedGpuRegisters>,
    firmware: Option<Result<LoadedPack, firmware_pack::Error>>,
    level: u32,
    runtime: bool,
    inventory: bool,
    bar1_option: bool,
    pci_token: *mut core::ffi::c_void,
    probed_gpu: stage::ProbedGpu,
    verified_display: Option<placement::VerifiedDisplayClass>,
    gpu_1f70_190a: Option<bool>,
    gpu_52fc: bool,
    gpu_6d29: bool,
    gpu_e01: bool,
    gpu_4de7_and_52f9: bool,
    system_encryption: bool,
    saved_regs: Option<(u32, u32)>,
    mc_reset_status: Option<Result<NvStatus, NvStatus>>,
    mc_load_status: Option<Result<NvStatus, NvStatus>>,
    timer_status: Option<Result<NvStatus, i32>>,
    bar2_result: Option<Result<Option<placement::InternalHeap<4>>, i32>>,
    nvdec_result: Option<Result<(), i32>>,
    fifo_result: Option<Result<(), i32>>,
    graphics_result: Option<Result<(), i32>>,
    acr_result: Option<Result<(), i32>>,
    pmu_result: Option<Result<(), i32>>,
    bar1_result: Option<Result<(), i32>>,
    upper_ran: bool,
    stage_errno: Option<i32>,
}

impl<'a> StageOwner<'a> {
    fn new(
        lease: &'a GpuLease,
        firmware: Option<Result<LoadedPack, firmware_pack::Error>>,
        level: u32,
        runtime: bool,
        inventory: bool,
        bar1_option: bool,
    ) -> Self {
        Self {
            lease,
            guard: None,
            firmware,
            level,
            runtime,
            inventory,
            bar1_option,
            pci_token: core::ptr::null_mut(),
            probed_gpu: stage::ProbedGpu {
                gpu_id: 0,
                init_attempted: false,
                init_status: NvStatus::OK,
            },
            verified_display: None,
            gpu_1f70_190a: None,
            gpu_52fc: false,
            gpu_6d29: false,
            gpu_e01: false,
            gpu_4de7_and_52f9: false,
            system_encryption: false,
            saved_regs: None,
            mc_reset_status: None,
            mc_load_status: None,
            timer_status: None,
            bar2_result: None,
            nvdec_result: None,
            fifo_result: None,
            graphics_result: None,
            acr_result: None,
            pmu_result: None,
            bar1_result: None,
            upper_ran: false,
            stage_errno: None,
        }
    }

    fn note_status(pci: *mut core::ffi::c_void, code: u32, status: Result<NvStatus, NvStatus>) {
        let value = match status {
            Ok(status) => status.0,
            Err(status) => 0x8000_0000 | status.0,
        };
        unsafe { nv_rs_bringup_note(pci, code, value) };
    }

    #[inline(never)]
    fn run_pre_init(&mut self) -> Result<ExecutedStatus, NvStatus> {
        let guard = self.guard.as_mut().ok_or(NvStatus::INVALID_LOCK_STATE)?;
        self.pci_token = guard.pci_token();
        // Original _nv000790rm pre-stage order:
        // 1. PTIMER InitLocked (line 649) so PTIMER ticks for Devinit delays.
        // 2. Cold-POST via VBIOS PMU Devinit (_nv000283rm, line 741) if 0x2240c bit 1 is clear.
        // 3. Engine reset (_nv043609rm, step 15 A.4).
        #[cfg(not(nv_rs_edu_guest))]
        {
            let pre_devinit = guard.read(nv_rs_core::gpu::vbios_devinit::REG_DEVINIT_COMPLETED);
            let verified_cold_reset =
                matches!(pre_devinit, Ok(w) if crate::gpu::is_verified_cold_reset_word(w));
            if pre_devinit.unwrap_or(0)
                & nv_rs_core::gpu::vbios_devinit::DEVINIT_COMPLETED_BIT
                == 0
            {
                let _ = timer_init_locked(self.lease, guard);
                crate::devinit_bringup::cold_post_if_needed(guard, self.firmware.as_ref());
            }
            if verified_cold_reset {
                guard.retire_gv100_recovery_after_verified_reset();
            }
        }
        let image_fields = unsafe {
            device_software::with(self.lease, guard, |view| {
                view.parent.with_image(|image| {
                    let word = |at: usize| {
                        u32::from_le_bytes([image[at], image[at + 1], image[at + 2], image[at + 3]])
                    };
                    (
                        image[0x52fc] != 0,
                        image[0x6d29] != 0,
                        image[0xe01] != 0,
                        image[0x4de7] != 0 && image[0x52f9] != 0,
                        word(0xca4),
                        word(0x69e4),
                        word(0xdec),
                    )
                })
            })
        };
        let (gpu_52fc, gpu_6d29, gpu_e01, gpu_4de7_and_52f9, gpu_id, gpu_69e4, gpu_dec) =
            match image_fields {
                Ok(Ok(fields)) => fields,
                Ok(Err(errno)) => {
                    self.stage_errno = Some(errno);
                    return Err(NvStatus(0x40));
                }
                Err(error) => {
                    self.stage_errno = Some(error.kernel);
                    return Err(NvStatus(0x40));
                }
            };
        self.gpu_52fc = gpu_52fc;
        self.gpu_6d29 = gpu_6d29;
        self.gpu_e01 = gpu_e01;
        self.gpu_4de7_and_52f9 = gpu_4de7_and_52f9;
        self.probed_gpu.gpu_id = gpu_id;
        // On VGA-class GV100 boards with display not fused off (`0x21c04` bit 0 == 0),
        // stock 580.178.04 instantiates OBJDISP (`gpu+0x1f70`) with `+0x190a == 0`,
        // keeping `PMC_ENABLE` bit 30 (`PDISP`) enabled across `mc_reset` and `mc_load`.
        // Verify PCI class and (for VGA) display fuse once before mutating any engine
        // state, failing closed on unreadable/PRI-error registers so PDISP is never
        // cleared on a display-equipped board, and reuse the verified result in
        // `compute_placement`.
        #[cfg(not(nv_rs_edu_guest))]
        {
            let verified_display = match placement::verify_vga_display_class(
                guard.read(PCI_CLASS_REGISTER),
                || guard.read(placement::DISPLAY_FUSE),
            ) {
                Ok(v) => v,
                Err(err) => {
                    self.stage_errno = Some(err.errno());
                    return Err(NvStatus(0x40));
                }
            };
            self.verified_display = Some(verified_display);
            self.gpu_1f70_190a = verified_display.mc_gpu_1f70_190a();
        }
        let saved = match guard.read(mc_load::PMC_ENABLE) {
            Ok(v) => v,
            Err(errno) => {
                self.stage_errno = Some(errno);
                return Err(NvStatus(0x40));
            }
        };
        let saved_bus_mask = match guard.read(bus_stage::BUS_INTR_EN_0) {
            Ok(v) => v,
            Err(errno) => {
                self.stage_errno = Some(errno);
                return Err(NvStatus(0x40));
            }
        };
        self.saved_regs = Some((saved, saved_bus_mask));
        if self.level >= 3
            && unsafe { nv_rs_runtime_engines() && nv_rs_nvlink_enabled() }
            && nv_rs_core::gpu::nvlink_gv100::prebond_gv100_ce_pce2lce(guard)
        {
            // CEs were left disabled with another PCE2LCE map (warm handoff from stock, #134).
            unsafe { nv_rs_bringup_note(self.pci_token, NOTE_CE_PREBOND, 1) };
        }
        if self.level >= 3 {
            let mut state = mc_reset::State {
                gpu_96c: 0,
                gpu_de8: 0,
                mc_1c0: 0,
                kernel_bif_2358: 0,
                intr_16d0: 0,
            };
            let reset = mc_reset::reset_engines(
                &mut McReset(guard),
                mc_reset::Inputs {
                    gpu_1f70_190a: self.gpu_1f70_190a,
                    gpu_52fc,
                    gpu_6d29,
                    gpu_2328_7f9: None,
                    gpu_69e4,
                    gpu_dec,
                },
                &mut state,
                mc_reset::EngineList::all(),
                0,
            );
            Self::note_status(self.pci_token, NOTE_MC_RESET, reset);
            unsafe { nv_rs_bringup_note(self.pci_token, NOTE_MC_RESET_ENABLE, state.gpu_de8) };
            self.mc_reset_status = Some(reset);
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }

    #[inline(never)]
    fn run_init(&mut self) -> Result<ExecutedStatus, NvStatus> {
        let guard = self.guard.as_mut().ok_or(NvStatus::INVALID_LOCK_STATE)?;
        let outcome = match self.mc_reset_status {
            None | Some(Ok(NvStatus::OK)) => mc_load::load(
                &mut McRegisters(guard),
                mc_load::Inputs {
                    gpu_1f70_190a: self.gpu_1f70_190a,
                    gpu_52fc: self.gpu_52fc,
                    gpu_6d29: self.gpu_6d29,
                },
            ),
            Some(Ok(status)) | Some(Err(status)) => Err(status),
        };
        Self::note_status(self.pci_token, NOTE_MC_LOAD, outcome);
        self.mc_load_status = Some(outcome);
        if self.level >= 2 && outcome == Ok(NvStatus::OK) {
            let timer = timer_init_locked(self.lease, guard);
            Self::note_status(
                self.pci_token,
                NOTE_TIMER_INIT,
                timer.map_err(|_| NvStatus::NOT_SUPPORTED),
            );
            self.timer_status = Some(timer);
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }

    #[inline(never)]
    fn run_load(&mut self) -> Result<ExecutedStatus, NvStatus> {
        let guard = self.guard.as_mut().ok_or(NvStatus::INVALID_LOCK_STATE)?;
        let pci = self.pci_token;
        let outcome = self.mc_load_status.unwrap_or(Err(NvStatus::NOT_SUPPORTED));
        // Levels 7 to 9 keep BAR2 bound until their own end, so levels 5 and
        // up run inside the BAR2 step (`upper_levels`); otherwise they follow it.
        let mut upper = Upper {
            firmware: self.firmware.as_ref(),
            level: self.level,
            ran: false,
            nvdec: None,
            fifo: None,
            graphics: None,
            acr: None,
            pmu: None,
        };
        let mut bar1: Option<Result<(), i32>> = None;
        let bar2 = if self.level >= 4 && outcome == Ok(NvStatus::OK) {
            Some(bar2_bringup(
                self.lease,
                guard,
                self.verified_display,
                if self.level >= 7 {
                    Some(&mut upper)
                } else {
                    None
                },
                if self.bar1_option {
                    Some(&mut bar1)
                } else {
                    None
                },
            ))
        } else {
            if self.bar1_option {
                // The option needs the bound BAR2 space of level 4.
                bar1_bringup::not_run(pci);
                bar1 = Some(Err(-95));
            }
            None
        };
        let ran = upper.ran;
        let (upper_nvdec, upper_fifo, graphics, acr, pmu) = (
            upper.nvdec,
            upper.fifo,
            upper.graphics,
            upper.acr,
            upper.pmu,
        );
        let nvdec = match &self.firmware {
            _ if ran => upper_nvdec,
            Some(firmware) if outcome == Ok(NvStatus::OK) => {
                Some(nvdec_bringup::run(self.lease, guard, firmware).map(|_| ()))
            }
            _ => None,
        };
        // After level 5 completed, on the heap model level 4 computed.
        let fifo = match (&bar2, &nvdec) {
            _ if ran => upper_fifo,
            (Some(Ok(heap)), Some(Ok(()))) if self.level >= 6 => {
                Some(fifo_bringup::run(self.lease, guard, *heap, None).map(|_| ()))
            }
            _ => {
                if self.level >= 6 {
                    unsafe {
                        nv_rs_bringup_note(
                            pci,
                            fifo_bringup::NOTE_STAGE,
                            fifo_bringup::STAGE_NOT_RUN,
                        )
                    };
                }
                None
            }
        };
        if self.level >= 8 && !ran {
            acr_bringup::not_run(pci);
            if self.level >= 9 {
                pmu_bringup::not_run(pci);
            }
        } else if self.level == 7 && !ran {
            gr_bringup::not_run(pci);
        }
        self.upper_ran = ran;
        self.bar2_result = bar2;
        self.nvdec_result = nvdec;
        self.fifo_result = fifo;
        self.graphics_result = graphics;
        self.acr_result = acr;
        self.pmu_result = pmu;
        self.bar1_result = bar1;
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }

    #[inline(never)]
    fn teardown(&mut self) -> Result<(), i32> {
        let Some((saved, saved_bus_mask)) = self.saved_regs.take() else {
            return Ok(());
        };
        // (Review finding F6.) The inventory is logged with the level's state,
        // as before, but its failure no longer skips the restores: both writes
        // are attempted whatever the inventory, the lock or the other write
        // returned, and the first error is reported afterwards.
        let inventory_result = if self.inventory {
            log_inventory(self.lease)
        } else {
            Ok(())
        };
        let mut regions_clear = true;
        let restored = match unsafe { self.lease.lock_register_io() }
            .or_else(|_| unsafe { self.lease.lock_register_io() })
        {
            Ok(mut guard) => {
                let pmc = guard.write(mc_load::PMC_ENABLE, saved);
                unsafe { nv_rs_os_busy_us(2) };
                let bus = if self.mc_reset_status.is_some() {
                    guard.write(bus_stage::BUS_INTR_EN_0, saved_bus_mask)
                } else {
                    Ok(())
                };
                let restored = nv_rs_core::gpu::level_guard::first_error([pmc, bus]);
                // Levels 8 and 9: the protected regions once more, as the last
                // register access of the run.
                if self.level >= 8 && self.upper_ran {
                    regions_clear = acr_bringup::regions_clear_at_end(&mut guard);
                }
                restored
            }
            Err(error) => Err(error),
        };
        if restored.is_err() && !self.pci_token.is_null() {
            unsafe { nv_rs_bringup_note(self.pci_token, NOTE_RESTORE_FAILED, saved) };
        }
        inventory_result?;
        restored?;
        if !regions_clear {
            return Err(-5);
        }
        Ok(())
    }

    #[inline(never)]
    fn finish_result(
        &mut self,
        pre_init_outcome: Result<NvStatus, NvStatus>,
        init_outcome: Option<Result<NvStatus, NvStatus>>,
        load_outcome: Option<Result<NvStatus, NvStatus>>,
    ) -> Result<(), i32> {
        let teardown_result = self.teardown();
        teardown_result?;
        if let Some(errno) = self.stage_errno {
            return Err(errno);
        }
        if let Some(outcome) = self.mc_load_status {
            match outcome {
                Ok(NvStatus::OK) => {}
                Ok(status) | Err(status) => return Err(status_errno(status)),
            }
        }
        match self.timer_status {
            None | Some(Ok(NvStatus::OK)) => {}
            Some(Ok(status)) => return Err(status_errno(status)),
            Some(Err(error)) => return Err(error),
        }
        self.bar2_result
            .map_or(Ok(()), |result| result.map(|_| ()))?;
        self.nvdec_result.unwrap_or(Ok(()))?;
        self.fifo_result.unwrap_or(Ok(()))?;
        self.graphics_result.unwrap_or(Ok(()))?;
        self.acr_result.unwrap_or(Ok(()))?;
        self.pmu_result.unwrap_or(Ok(()))?;
        self.bar1_result.unwrap_or(Ok(()))?;
        let pre_status = pre_init_outcome.map_err(status_errno)?;
        if pre_status != NvStatus::OK {
            return Err(status_errno(pre_status));
        }
        if let Some(outcome) = init_outcome {
            let status = outcome.map_err(status_errno)?;
            if status != NvStatus::OK {
                return Err(status_errno(status));
            }
        }
        if let Some(outcome) = load_outcome {
            let status = outcome.map_err(status_errno)?;
            if status != NvStatus::OK {
                return Err(status_errno(status));
            }
        }
        if self.runtime {
            Ok(())
        } else {
            Err(-95)
        }
    }
}

impl stage::Services for StageOwner<'_> {
    fn acquire_gpu_locks(&mut self) -> Result<ExecutedStatus, NvStatus> {
        if self.guard.is_some() {
            return Err(NvStatus::INVALID_LOCK_STATE);
        }
        // First open runs on one sleepable task, which also drops the guard.
        let guard = unsafe { self.lease.lock_register_io() };
        self.guard = Some(guard.map_err(|_| NvStatus(0x40))?);
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn release_gpu_locks(&mut self) {
        self.guard = None;
    }
    fn sanity(&mut self) -> Result<Sanity, NvStatus> {
        let guard = self.guard.as_mut().ok_or(NvStatus::INVALID_LOCK_STATE)?;
        unsafe {
            device_software::with(self.lease, guard, |view| {
                view.parent.with_image(|image| Sanity {
                    gpu_908: u32::from_le_bytes([
                        image[0x908],
                        image[0x909],
                        image[0x90a],
                        image[0x90b],
                    ]),
                    connected_915: image[0x915] != 0,
                    gpu_917: image[0x917] != 0,
                    gpu_918: u16::from_le_bytes([image[0x918], image[0x919]]),
                    gpu_91d: image[0x91d] != 0,
                })
            })
        }
        .map_err(|_| NvStatus(0x40))?
        .map_err(|_| NvStatus(0x40))
    }
    fn state_pre_init(&mut self) -> Result<ExecutedStatus, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        self.run_pre_init()
    }
    fn state_init(&mut self) -> Result<ExecutedStatus, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        self.run_init()
    }
    fn state_load(&mut self, _flags: u32) -> Result<ExecutedStatus, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        self.run_load()
    }
    fn record_init_status(&mut self, status: NvStatus) -> Result<(), NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        let mut table = [self.probed_gpu];
        let _ = stage::set_init_status(&mut table, self.probed_gpu.gpu_id, status);
        self.probed_gpu = table[0];
        Ok(())
    }
    fn gpu_e01(&mut self) -> Result<bool, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        Ok(self.gpu_e01)
    }
    fn nv038618(&mut self) -> Result<bool, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        Ok(false)
    }
    fn nv033863(&mut self) -> Result<Option<Nv033863Record>, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv026825(&mut self, _: Nv033863Record) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_4de7_and_52f9(&mut self) -> Result<bool, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        Ok(self.gpu_4de7_and_52f9)
    }
    fn instance_3b124(&mut self) -> Result<Option<bool>, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn nv060518(&mut self) -> Result<ExecutedStatus, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn link_encryption(&mut self) -> Result<bool, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        Ok(false)
    }
    fn attach_mask(&mut self) -> Result<u32, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        Ok(1)
    }
    fn system_encryption(&mut self) -> Result<bool, NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        Ok(self.system_encryption)
    }
    fn set_system_encryption(&mut self, enabled: bool) -> Result<(), NvStatus> {
        if self.level == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        self.system_encryption = enabled;
        Ok(())
    }
    fn diagnostic(&mut self, _: stage::Diagnostic) {}
}

#[inline(never)]
pub(crate) fn effective_force_pcie_gen(pci: *mut core::ffi::c_void) -> u32 {
    let global = unsafe { nv_rs_force_pcie_gen() };
    let (mut domain, mut bus, mut dev, mut func) = (0u16, 0u8, 0u8, 0u8);
    if unsafe { nv_rs_pci_bdf(pci, &mut domain, &mut bus, &mut dev, &mut func) } {
        let mut buf = [core::mem::MaybeUninit::<u8>::uninit(); 256];
        let n = unsafe { nv_rs_force_pcie_gen_map_copy(buf.as_mut_ptr().cast::<u8>(), 256) }
            .min(256);
        if n > 0 {
            let slice = unsafe { core::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n) };
            return nv_rs_core::gpu::pcie_bif::effective_pcie_gen_for_bdf(
                global, slice, domain, bus, dev, func,
            );
        }
    }
    global
}

/// Applies the opt-in `force_pcie_gen` / `force_pcie_gen_map` override (#168), clamping to both
/// the GPU's `device_max` and the upstream root port / bridge `PCI_EXP_LNKCAP` max speed.
/// Returns `Some((before, target, after))` if a link speed transition was attempted and succeeded.
#[inline(never)]
pub(crate) fn apply_opt_in_pcie_gen_override<R: nv_rs_core::gpu::registers::RegisterIo>(
    pci: *mut core::ffi::c_void,
    io: &mut R,
    device_max: nv_rs_core::gpu::pcie_bif::PcieSpeed,
    delay_us: impl FnMut(u32),
) -> Option<(
    nv_rs_core::gpu::pcie_bif::PcieSpeed,
    nv_rs_core::gpu::pcie_bif::PcieSpeed,
    nv_rs_core::gpu::pcie_bif::PcieSpeed,
)> {
    let req_gen = effective_force_pcie_gen(pci);
    let upstream_raw = unsafe { nv_rs_pci_upstream_max_gen(pci) };
    nv_rs_core::gpu::pcie_bif::apply_pcie_gen_override_with_upstream(
        req_gen,
        device_max,
        upstream_raw,
        || unsafe { nv_rs_pci_upstream_get_target_gen(pci) },
        |target_gen| unsafe { nv_rs_pci_upstream_set_target_gen(pci, target_gen) },
        io,
        delay_us,
    )
}

#[inline(never)]
fn run_first_open_stages(
    lease: &GpuLease,
    inventory: bool,
    runtime: bool,
    level: u32,
) -> Result<(), i32> {
    if inventory {
        log_inventory(lease)?;
    }
    // Opt-in PCIe link-speed override for Volta / CMP 100-210 & legacy hosts (#168).
    #[cfg(not(nv_rs_edu_guest))]
    if level >= 1 {
        let pci = lease.pci_token();
        if effective_force_pcie_gen(pci) >= 2 {
            let mut guard = unsafe { lease.lock_register_io() }?;
            let _ = apply_opt_in_pcie_gen_override(
                pci,
                &mut guard,
                nv_rs_core::gpu::pcie_bif::PcieSpeed::Gen3,
                |us| unsafe { nv_rs_os_busy_us(us) },
            );
        }
    }
    // Level 5+ needs the firmware container. Request it while the register lock
    // is not held (`request_firmware` may sleep).
    let firmware = if level >= 5 {
        let pci = unsafe { lease.lock_register_io() }?.pci_token();
        Some(unsafe { LoadedPack::request_gv100(pci) })
    } else {
        None
    };
    let bar1_option = unsafe { nv_rs_bringup_bar1() };
    let mut stages = StageOwner::new(lease, firmware, level, runtime, inventory, bar1_option);
    let pre_init_outcome = stage::pre_init(&mut stages);
    let mut init_outcome = None;
    let mut load_outcome = None;
    if level >= 1 && pre_init_outcome == Ok(NvStatus::OK) {
        let init = stage::init(&mut stages);
        init_outcome = Some(init);
        if init == Ok(NvStatus::OK) {
            load_outcome = Some(stage::load(&mut stages, 0));
        }
    }
    stages.finish_result(pre_init_outcome, init_outcome, load_outcome)
}

/// Note codes for Maxwell (`GM107`–`GM206`) & Pascal (`GP100`–`GP108`) pre-GSP bring-up.
const NOTE_LEGACY_CHIP: u32 = 0x4c47_0001;
const NOTE_LEGACY_STAGE: u32 = 0x4c47_0002;
const NOTE_LEGACY_ACR: u32 = 0x4c47_0003;
const NOTE_LEGACY_FECS_SZ: u32 = 0x4c47_0004;
const NOTE_LEGACY_FW: u32 = 0x4c47_0005;
const NOTE_LEGACY_ACR_MB0: u32 = 0x4c47_0006;
const NOTE_LEGACY_HBM_RESTORE_FAIL: u32 = 0x4c47_0007;
const NOTE_LEGACY_HBM_LOCK_FAIL: u32 = 0x4c47_0008;
/// GK208 read-only diagnostics (first-open, before ENOTSUP): probed VRAM bytes
/// (0 when the GM10x/FBPA + `0x100ce0` reads are implausible on this chip).
const NOTE_KEPLER_VRAM: u32 = 0x4c47_0010;
/// `NV_PTOP_DEVICE_INFO` (`0x22700`) scan: entries scanned, then `(gr_runlist << 16) | ce_runlist`.
const NOTE_KEPLER_PTOP_ENTRIES: u32 = 0x4c47_0011;
const NOTE_KEPLER_PTOP_RUNLISTS: u32 = 0x4c47_0012;
/// Raw GM10x FBPA-sizing registers on GK208 (`0x22438` NUM_FBPS, `0x2243c`
/// NUM_FBPAS, `0x21c14` FUSE_OPT_FBIO, `0x11020c` FBPA_CSTATUS[0]).
const NOTE_KEPLER_FBPA: u32 = 0x4c47_0013;
/// `NV_PMC_ENABLE` (0x200) before/after setting PMFB (bit 3, envytools GF100+
/// PMC_ENABLE map; PBFB is bit 20). Cold-open inventory read `0xc0010020`
/// (PBFB set, PMFB clear) while FBPA reads bus-errored, so PMFB is enabled
/// with readback verification before the FBPA diagnostics below.
const NOTE_KEPLER_PMC_BEFORE: u32 = 0x4c47_0017;
const NOTE_KEPLER_PMC_AFTER: u32 = 0x4c47_0018;
/// Extended raw reads after PMC_ENABLE=all-on: FBP disabled mask (`0x22554`),
/// NUM_FBPAS_PER_FBP (`0x22458`), and the PFB window around FBPA_CSTATUS.
const NOTE_KEPLER_RAW2: u32 = 0x4c47_0021;
/// ACPI `_ROM` VBIOS probe: status word, then first four u32 words of the
/// image (signature `0x??aa55` in LE word 0, PCIR pointer at byte 0x18).
const NOTE_KEPLER_ROM_STATUS: u32 = 0x4c47_0060;
/// GK208 display tier-1 (read-only DCB enumeration, trial230): +0 dcb
/// offset, +1..+6 raw DCB header words, +7 walk status (0 ok, 1 offset
/// lookup failed, 2 offset 0, 3 bounds, 5 bad signature, 6 entry size
/// != 8, otherwise the raw `parse_header` NvStatus), +8 packed
/// `(output_count | distinct_connectors << 8)`, +9 connector-table
/// pointer, +0xa raw word at DCB+24 (hdr tail), +0xb raw connector
/// header word at the connector pointer (0xffffffff if none), per
/// output i at +0x10+3i (raw path, raw caps, raw connector
/// word or 0xffffffff), connector table raws at +0x40+i.
const NOTE_KEPLER_DCB: u32 = 0x4c47_0400;

/// Read-only DCB enumeration from the captured VBIOS image (nouveau
/// `dcb_table` semantics: u16 offset at image+0x36, DCB 4.x entries of
/// 8 bytes). Pure memory parse + bringup-note logging: no register
/// writes, no modeset/engine state. The internal panel on this Optimus
/// unit is Intel's; a DCB entry here only says what NVIDIA's VBIOS
/// describes, never that scanout is available.
#[inline(never)]
fn log_kepler_dcb(pci_tok: *mut core::ffi::c_void, data: &[u8]) {
    use nv_rs_core::gpu::rom_dcb_factory::{legacy_offset, ImageView};
    let note = |code: u32, value: u32| unsafe { nv_rs_bringup_note(pci_tok, code, value) };
    let rd = |off: usize| -> u32 {
        match data.get(off..off + 4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            None => 0xffff_ffff,
        }
    };
    let offset = match legacy_offset(ImageView::Bytes(data), ImageView::MissingObject) {
        Ok(v) => v,
        Err(_) => {
            note(NOTE_KEPLER_DCB + 7, 1);
            return;
        }
    };
    note(NOTE_KEPLER_DCB, offset);
    if offset == 0 {
        note(NOTE_KEPLER_DCB + 7, 2);
        return;
    }
    let base = offset as usize;
    for i in 0..6u32 {
        note(NOTE_KEPLER_DCB + 1 + i, rd(base + 4 * i as usize));
    }
    let mut hdr = [0u8; 60];
    match nv_rs_core::gpu::rom_dcb::parse_header(data, offset, &mut hdr) {
        Ok(NvStatus::OK) => {}
        Ok(st) => {
            note(NOTE_KEPLER_DCB + 7, st.0);
            return;
        }
        Err(_) => {
            note(NOTE_KEPLER_DCB + 7, 3);
            return;
        }
    }
    if u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) != 0x4edc_bdcb {
        note(NOTE_KEPLER_DCB + 7, 5);
        return;
    }
    let hdr_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let entry_count = usize::from(hdr[4]);
    let entry_size = usize::from(hdr[5]);
    if entry_size != 8 {
        note(NOTE_KEPLER_DCB + 7, 6);
        return;
    }
    let conn_ptr = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]) as usize;
    note(NOTE_KEPLER_DCB + 9, conn_ptr as u32);
    note(NOTE_KEPLER_DCB + 0x0a, rd(base + 24));
    note(
        NOTE_KEPLER_DCB + 0x0b,
        if conn_ptr != 0 { rd(conn_ptr) } else { 0xffff_ffff },
    );
    // Connector table (nouveau conn.c shape): version, hdr_size,
    // count, entry_size=4; raw words logged at +0x40+i.
    let mut conn_start: usize = 0;
    let mut conn_count: usize = 0;
    if conn_ptr != 0 {
        if let Some(ch) = data.get(conn_ptr..conn_ptr + 4) {
            let hdr_size = usize::from(ch[1]);
            conn_count = usize::from(ch[2]);
            if ch[0] != 0 && hdr_size >= 4 && ch[3] == 4 {
                conn_start = conn_ptr + hdr_size;
                for i in 0..conn_count.min(16) {
                    note(NOTE_KEPLER_DCB + 0x40 + i as u32, rd(conn_start + i * 4));
                }
            } else {
                conn_count = 0;
            }
        }
    }
    let mut outputs: u32 = 0;
    let mut seen_conn: u16 = 0;
    let mut status: u32 = 0;
    for i in 0..entry_count.min(16) {
        let off = base + hdr_len + i * 8;
        let raw_path = rd(off);
        let raw_caps = rd(off + 4);
        if raw_path == 0xffff_ffff || raw_caps == 0xffff_ffff {
            status = 3;
            break;
        }
        let entry = nv_rs_core::gpu::rom_dcb::Dcb4xDeviceEntry::decode(raw_path, raw_caps);
        let conn_raw = if conn_start != 0 && usize::from(entry.connector_index) < conn_count {
            rd(conn_start + usize::from(entry.connector_index) * 4)
        } else {
            0xffff_ffff
        };
        let slot = NOTE_KEPLER_DCB + 0x10 + 3 * i as u32;
        note(slot, raw_path);
        note(slot + 1, raw_caps);
        note(slot + 2, conn_raw);
        if raw_path == 0 || entry.is_eol() {
            break;
        }
        if entry.is_skip() {
            continue;
        }
        outputs += 1;
        if entry.connector_index < 16 {
            seen_conn |= 1u16 << entry.connector_index;
        }
    }
    note(NOTE_KEPLER_DCB + 7, status);
    note(
        NOTE_KEPLER_DCB + 8,
        outputs | (u32::from(seen_conn.count_ones()) << 8),
    );
}

/// GK208 display-domain script survey (trial233): static walk of the
/// BIT init scripts (no register access) recording, per script, the
/// opcode count and whether any register operand lands in the
/// PDISP range `0x600000..=0x640000`. Answers offline whether this
/// VBIOS ever programs the display engine.
/// Notes `0x4c470620` script table offset, `0x4c470621+i` per-script
/// packed `(opcode_count | display_writes << 12 | abort << 24)`,
/// `0x4c470630+i` first display-range registers seen.
#[inline(never)]
fn log_kepler_rom_disp(pci_tok: *mut core::ffi::c_void, data: &[u8]) {
    let note = |code: u32, value: u32| unsafe { nv_rs_bringup_note(pci_tok, code, value) };
    let rd8 = |o: usize| -> u32 { data.get(o).copied().unwrap_or(0) as u32 };
    let rd16 = |o: usize| -> u32 {
        u16::from_le_bytes([*data.get(o).unwrap_or(&0), *data.get(o + 1).unwrap_or(&0)]) as u32
    };
    let rd32 = |o: usize| -> u32 {
        match data.get(o..o + 4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            None => 0,
        }
    };
    let Ok(bit) = nv_rs_core::gpu::rom_bit::locate(data, 0) else {
        note(0x4c47_0620, 0xffff_ffff);
        return;
    };
    if bit.offset == 0 {
        note(0x4c47_0620, 0xffff_fffe);
        return;
    }
    use nv_rs_core::gpu::rom_bit::BitTokenId;
    let init = match nv_rs_core::gpu::rom_bit::find_bit_token(data, bit.offset, BitTokenId::Init) {
        Ok(Some(t)) => t,
        _ => {
            note(0x4c47_0620, 0xffff_fffd);
            return;
        }
    };
    note(0x4c47_0620, init.data_ptr);
    let table = init.data_ptr as usize;
    let mut seen = [0u32; 8];
    let mut seen_n = 0usize;
    let range_hit = |reg: u32| (0x600000..=0x640000).contains(&reg) && reg >= 0x600000;
    for s in 0..6u32 {
        let start = rd16(table + 4 * s as usize) as usize;
        if start == 0 || start + 4 > data.len() {
            continue;
        }
        let mut off = start;
        let mut count = 0u32;
        let mut disp_writes = 0u32;
        let mut abort = 0u32;
        let mut guard = 0u32;
        while guard < 4096 {
            guard += 1;
            let op = rd8(off);
            let range_hit = |reg: u32| {
                (0x600000..=0x640000).contains(&reg) && reg >= 0x600000
            };
            // Static length walker (mirrors vbios_exec's arms; never
            // touches hardware). Jumps are followed linearly.
            let next: Option<usize> = match op {
                0x71 | 0x36 | 0x92 | 0xaa => Some(off + if op == 0xaa { 4 } else { 1 }),
                0x8c | 0x8d | 0x8e | 0x63 => Some(off + 1),
                0x33 => {
                    // REPEAT count: skip body once (static count only).
                    Some(off + 2)
                }
                0x38 => Some(off + 1),
                0x72 => Some(off + 1),
                0x7a => {
                    if range_hit(rd32(off + 1)) {
                        disp_writes += 1;
                        if seen_n < seen.len() {
                            seen[seen_n] = rd32(off + 1);
                            seen_n += 1;
                        }
                    }
                    Some(off + 9)
                }
                0x77 => {
                    if range_hit(rd32(off + 1)) {
                        disp_writes += 1;
                    }
                    Some(off + 7)
                }
                0x6e => {
                    if range_hit(rd32(off + 1)) {
                        disp_writes += 1;
                    }
                    Some(off + 13)
                }
                0x47 | 0x48 => {
                    if range_hit(rd32(off + 1)) {
                        disp_writes += 1;
                    }
                    Some(off + 9)
                }
                0x58 => {
                    let cnt = rd8(off + 5) as usize;
                    if range_hit(rd32(off + 1)) {
                        disp_writes += 1;
                    }
                    Some(off + 6 + cnt * 4)
                }
                0x91 => {
                    let cnt = rd8(off + 5) as usize;
                    if range_hit(rd32(off + 1)) {
                        disp_writes += 1;
                    }
                    Some(off + 6 + cnt * 4)
                }
                0x96 => {
                    if range_hit(rd32(off + 8)) {
                        disp_writes += 1;
                    }
                    Some(off + 17)
                }
                0x6b => Some(off + 2),
                0x5b => Some(off + 3),
                0x5c => Some(rd16(off + 1) as usize),
                0x79 => Some(off + 7),
                0x4b => Some(off + 9),
                0x59 => Some(off + 7),
                0x87 => {
                    let cnt = rd8(off + 5) as usize;
                    Some(off + 2 + cnt * 4)
                }
                0x32 => {
                    let cnt = rd8(off + 6) as usize;
                    Some(off + 11 + cnt * 4)
                }
                0x34 => {
                    let cnt = rd8(off + 7) as usize;
                    Some(off + 12 + cnt * 2)
                }
                0x4a => {
                    let cnt = rd8(off + 6) as usize;
                    Some(off + 11 + cnt * 4)
                }
                0x51 => Some(off + 5 + rd8(off + 4) as usize),
                0x52 => Some(off + 4),
                0x53 => Some(off + 3),
                0x54 => Some(off + 2 + rd8(off + 1) as usize * 2),
                0x62 | 0x69 => Some(off + 5),
                0x78 => Some(off + 6),
                0x3b | 0x3c | 0x39 => Some(off + 2),
                0x37 => Some(off + 11),
                0x4c => Some(off + 4 + rd8(off + 3) as usize * 3),
                0x4d => Some(off + 4 + rd8(off + 3) as usize * 2),
                0x4e => Some(off + 4 + rd8(off + 3) as usize),
                0x5e => Some(off + 6),
                0x4f => Some(off + 5),
                0x50 => Some(off + 3 + rd8(off + 2) as usize * 2),
                _ => {
                    abort = op;
                    break;
                }
            };
            match next {
                Some(n) if n > off && n + 4 <= data.len() => {
                    off = n;
                    count += 1;
                }
                Some(n) if n != off && n + 2 <= data.len() => {
                    off = n;
                    count += 1;
                }
                _ => break,
            }
        }
        note(
            0x4c47_0621 + s,
            count | (disp_writes << 12) | (abort << 24),
        );
        let _ = range_hit;
    }
    for (i, &v) in seen.iter().enumerate() {
        if v != 0 {
            note(0x4c47_0630 + i as u32, v);
        }
    }
}

/// VBIOS init-script interpreter subset (nouveau `bios/init.c` semantics) for
/// GK208 devinit: executes register-write opcodes from the captured VBIOS
/// image under the register lock. Unknown/display/IO/PLL opcodes are logged
/// (note `0x4c4700e0 | opcode`, value = script offset) and abort the script.
/// `execute` mirrors nouveau's bitfield (1 = exec, bit1 = inhibit).
struct VbiosInitCtx {
    script_table: u32,
    cond_table: u32,
    macro_table: u32,
    xlat_table: u32,
    group_count: u32,
    strap: u32,
    execute: u8,
}
fn vbios_exec_on(ctx: &VbiosInitCtx) -> bool {
    ctx.execute == 1 || (ctx.execute & 5) == 5
}
fn vbios_rd08(data: &[u8], off: usize) -> u32 {
    u32::from(*data.get(off).unwrap_or(&0))
}
fn vbios_rd16(data: &[u8], off: usize) -> u32 {
    let lo = vbios_rd08(data, off);
    let hi = vbios_rd08(data, off + 1);
    lo | (hi << 8)
}
fn vbios_rd32(data: &[u8], off: usize) -> u32 {
    vbios_rd16(data, off) | (vbios_rd16(data, off + 2) << 16)
}
fn vbios_mangle(reg: u32) -> u32 {
    // Strip register-index low bits and display head/or/link mangling bits;
    // GK208 POST scripts executed here are memory-clock scripts whose
    // register addresses are unmangled in practice.
    reg & 0x1fff_ffff & !0x3
}
fn vbios_rd(ctx: &VbiosInitCtx, guard: &mut LockedGpuRegisters, reg: u32) -> u32 {
    if vbios_exec_on(ctx) {
        guard.read(vbios_mangle(reg)).unwrap_or(0)
    } else {
        0
    }
}
fn vbios_wr(ctx: &VbiosInitCtx, guard: &mut LockedGpuRegisters, reg: u32, val: u32) {
    if vbios_exec_on(ctx) {
        let r = vbios_mangle(reg);
        // Never let a POST script drop PMC HOST (bit0) or GR (bit12)
        // enables: an all-ones re-enable afterwards is a GR-domain
        // reset edge that stops a running FECS hub (trial209).
        let val = if r == 0x200 { val | 0x1001 } else { val };
        let _ = guard.write(r, val);
    }
}
fn vbios_mask(ctx: &VbiosInitCtx, guard: &mut LockedGpuRegisters, reg: u32, mask: u32, val: u32) {
    if vbios_exec_on(ctx) {
        let r = vbios_mangle(reg);
        if let Ok(old) = guard.read(r) {
            let mut v = (old & !mask) | val;
            if r == 0x200 {
                v |= 0x1001;
            }
            let _ = guard.write(r, v);
        }
    }
}
fn vbios_cond_met(
    data: &[u8],
    ctx: &VbiosInitCtx,
    guard: &mut LockedGpuRegisters,
    cond: u32,
) -> bool {
    if ctx.cond_table == 0 {
        return false;
    }
    let b = ctx.cond_table as usize + cond as usize * 12;
    let reg = vbios_rd32(data, b);
    let msk = vbios_rd32(data, b + 4);
    let val = vbios_rd32(data, b + 8);
    (vbios_rd(ctx, guard, reg) & msk) == val
}
fn vbios_shift(data: u32, shift: u32) -> u32 {
    if shift < 0x80 {
        data >> shift
    } else {
        data << (0x100 - shift)
    }
}
#[allow(clippy::too_many_arguments)]
fn vbios_exec(
    data: &[u8],
    mut offset: usize,
    ctx: &mut VbiosInitCtx,
    guard: &mut LockedGpuRegisters,
    pci_tok: *mut core::ffi::c_void,
    depth: u32,
) -> Option<usize> {
    if depth > 16 {
        return None;
    }
    loop {
        if offset == 0 || offset >= data.len() {
            return None;
        }
        let op = data[offset] as u32;
        // Log skipped-opcode sites (PLL/IO/I2C/TMDS) for offline analysis:
        // code 0x4c470700|opcode, value = ROM offset of the opcode.
        if matches!(
            op,
            0x79 | 0x4b
                | 0x59
                | 0x87
                | 0x32
                | 0x34
                | 0x4a
                | 0x51
                | 0x52
                | 0x53
                | 0x54
                | 0x62
                | 0x69
                | 0x78
                | 0x3b
                | 0x3c
                | 0x39
                | 0x37
                | 0x3a
                | 0x4c
                | 0x4d
                | 0x4e
                | 0x5e
                | 0x4f
                | 0x50
        ) {
            unsafe { nv_rs_bringup_note(pci_tok, 0x4c47_0700 | op, offset as u32) };
        }
        let rd8 = |o: usize| vbios_rd08(data, offset + o);
        let rd16 = |o: usize| vbios_rd16(data, offset + o);
        let rd32 = |o: usize| vbios_rd32(data, offset + o);
        match op {
            0x71 => return Some(offset + 1), // DONE
            0x36 => return Some(offset + 1), // END_REPEAT
            0x8c | 0x8d | 0x8e | 0x63 => {
                offset += 1;
            }
            0xaa => {
                offset += 4;
            }
            0x33 => {
                // REPEAT count: body runs count times, ends at END_REPEAT/DONE.
                let count = rd8(1);
                let body = offset + 2;
                let mut next = body;
                for _ in 0..count {
                    match vbios_exec(data, body, ctx, guard, pci_tok, depth + 1) {
                        Some(n) => next = n,
                        None => return None,
                    }
                }
                offset = next;
            }
            0x38 => {
                ctx.execute ^= 0x02;
                offset += 1;
            }
            0x72 => {
                ctx.execute &= 0xfd;
                offset += 2 - 1;
            }
            0x7a => {
                // ZM_REG
                let reg = rd32(1);
                let mut val = rd32(5);
                if reg == 0x200 {
                    val |= 0x1001;
                }
                vbios_wr(ctx, guard, reg, val);
                offset += 9;
            }
            0x77 => {
                vbios_wr(ctx, guard, rd32(1), rd16(5));
                offset += 7;
            }
            0x6e => {
                // NV_REG mask,data
                let (reg, mask, val) = (rd32(1), rd32(5), rd32(9));
                vbios_mask(ctx, guard, reg, !mask, val);
                offset += 13;
            }
            0x47 => {
                let (reg, mask) = (rd32(1), rd32(5));
                vbios_mask(ctx, guard, reg, mask, 0);
                offset += 9;
            }
            0x48 => {
                let (reg, mask) = (rd32(1), rd32(5));
                vbios_mask(ctx, guard, reg, 0, mask);
                offset += 9;
            }
            0x58 => {
                // ZM_REG_SEQUENCE
                let mut base = rd32(1);
                let count = rd8(5);
                offset += 6;
                for _ in 0..count {
                    vbios_wr(ctx, guard, base, vbios_rd32(data, offset));
                    base += 4;
                    offset += 4;
                }
            }
            0x91 => {
                // ZM_REG_GROUP same address
                let reg = rd32(1);
                let count = rd8(5);
                offset += 6;
                for _ in 0..count {
                    vbios_wr(ctx, guard, reg, vbios_rd32(data, offset));
                    offset += 4;
                }
            }
            0xa9 => {
                // GPIO_NE: count byte + func list; GPIO resets not yet wired
                // on the GK208 path, skip the opcode payload.
                let count = rd8(1) as usize;
                offset += 2 + count;
            }
            0x97 => {
                // ZM_MASK_ADD addr,mask,add: R = (R & mask) | ((R + add) & ~mask)
                let (reg, mask, add) = (rd32(1), rd32(5), rd32(9));
                offset += 13;
                if vbios_exec_on(ctx) {
                    let cur = vbios_rd(ctx, guard, reg);
                    let v = (cur & mask) | ((cur.wrapping_add(add)) & !mask);
                    vbios_wr(ctx, guard, reg, v);
                }
            }
            0x90 => {
                // COPY_ZM_REG sreg,dreg
                let (sreg, dreg) = (rd32(1), rd32(5));
                let v = vbios_rd(ctx, guard, sreg);
                vbios_wr(ctx, guard, dreg, v);
                offset += 9;
            }
            0x8f => {
                // RAM_RESTRICT_ZM_GROUP addr,incr,num; count groups of strap-indexed u32s
                let mut addr = rd32(1);
                let incr = rd8(5);
                let num = rd8(6);
                offset += 7;
                for _ in 0..num {
                    for j in 0..ctx.group_count {
                        let v = vbios_rd32(data, offset);
                        if j == ctx.strap {
                            vbios_wr(ctx, guard, addr, v);
                        }
                        offset += 4;
                    }
                    addr += incr;
                }
            }
            0x74 => {
                // TIME usec
                let usec = rd16(1);
                offset += 3;
                if vbios_exec_on(ctx) {
                    unsafe { nv_rs_os_busy_us(usec) };
                }
            }
            0x57 => {
                // LTIME msec
                let msec = rd16(1);
                offset += 3;
                if vbios_exec_on(ctx) {
                    let mut left = msec * 1000;
                    while left > 0 {
                        let step = left.min(10_000);
                        unsafe { nv_rs_os_busy_us(step) };
                        left -= step;
                    }
                }
            }
            0x75 => {
                let cond = rd8(1);
                offset += 2;
                if !vbios_cond_met(data, ctx, guard, cond) {
                    ctx.execute |= 0x02;
                }
            }
            0x56 => {
                // CONDITION_TIME cond,retry: poll cond up to ~2s
                let (cond, retry) = (rd8(1), rd8(2));
                offset += 3;
                if vbios_exec_on(ctx) {
                    let tries = (retry as u32 * 50).min(100);
                    let mut met = false;
                    for _ in 0..tries {
                        if vbios_cond_met(data, ctx, guard, cond) {
                            met = true;
                            break;
                        }
                        unsafe { nv_rs_os_busy_us(20_000) };
                    }
                    if !met {
                        ctx.execute |= 0x02;
                    }
                }
            }
            0x73 => {
                let (mask, val) = (rd32(1), rd32(5));
                offset += 9;
                if (vbios_rd(ctx, guard, 0x101000) & mask) != val {
                    ctx.execute |= 0x02;
                }
            }
            0x6d => {
                let (mask, val) = (rd8(1), rd8(2));
                offset += 3;
                if (vbios_rd(ctx, guard, 0x100000) & mask) != val {
                    ctx.execute |= 0x02;
                }
            }
            0x49 => {
                // INDEX_ADDRESS_LATCHED creg,dreg,mask,data,count,(iaddr,idata)*
                let (creg, dreg, mask, val) = (rd32(1), rd32(5), rd32(9), rd32(13));
                let count = rd8(17);
                offset += 18;
                for _ in 0..count {
                    let (ia, id) = (vbios_rd08(data, offset), vbios_rd08(data, offset + 1));
                    vbios_wr(ctx, guard, dreg, id);
                    vbios_mask(ctx, guard, creg, !mask, val | ia);
                    offset += 2;
                }
            }
            0x6f => {
                // MACRO idx: table entry u32 addr,data at macro*8
                let m = rd8(1) as usize;
                offset += 2;
                if ctx.macro_table != 0 {
                    let b = ctx.macro_table as usize + m * 8;
                    let (a, d) = (vbios_rd32(data, b), vbios_rd32(data, b + 4));
                    vbios_wr(ctx, guard, a, d);
                }
            }
            0x65 => {
                // RESET reg,data1,data2 (force-exec, with 0x184c save dance)
                let (reg, d1, d2) = (rd32(1), rd32(5), rd32(9));
                offset += 13;
                if vbios_exec_on(ctx) {
                    let saved = guard.read(0x184c).unwrap_or(0);
                    let _ = guard.write(0x184c, saved & !0xf00);
                    let _ = guard.write(reg, d1);
                    unsafe { nv_rs_os_busy_us(10) };
                    let _ = guard.write(reg, d2);
                    let _ = guard.write(0x184c, saved);
                    if let Ok(v) = guard.read(0x1850) {
                        let _ = guard.write(0x1850, v & !1);
                    }
                }
            }
            0x5f => {
                // COPY_NV_REG sreg,shift,smask,sxor,dreg,dmask
                let (sreg, shift, smask, sxor, dreg, dmask) =
                    (rd32(1), rd8(5), rd32(6), rd32(10), rd32(14), rd32(18));
                let v = vbios_shift(vbios_rd(ctx, guard, sreg), shift);
                vbios_mask(ctx, guard, dreg, !dmask, (v & smask) ^ sxor);
                offset += 22;
            }
            0x96 => {
                // XLAT saddr,sshift,smask,index,daddr,dmask,shift
                let (saddr, ssh, smask, idx, daddr, dmask, sh) = (
                    rd32(1),
                    rd8(5),
                    rd8(6),
                    rd8(7),
                    rd32(8),
                    rd32(12),
                    rd8(16),
                );
                offset += 17;
                let mut v = vbios_shift(vbios_rd(ctx, guard, saddr), ssh) & smask;
                if ctx.xlat_table != 0 {
                    let eoff = vbios_rd16(data, ctx.xlat_table as usize + idx as usize * 2);
                    if eoff != 0 {
                        v = vbios_rd08(data, eoff as usize + v as usize) << sh;
                    }
                }
                vbios_mask(ctx, guard, daddr, !dmask, v);
            }
            0x6b => {
                // SUB index via script table
                let idx = rd8(1) as usize;
                offset += 2;
                if vbios_exec_on(ctx) && ctx.script_table != 0 {
                    let a = vbios_rd16(
                        data,
                        ctx.script_table as usize + idx * 2,
                    ) as usize;
                    if a != 0 {
                        let _ = vbios_exec(data, a, ctx, guard, pci_tok, depth + 1);
                    }
                }
            }
            0x5b => {
                let a = rd16(1) as usize;
                offset += 3;
                if vbios_exec_on(ctx) && a != 0 {
                    let _ = vbios_exec(data, a, ctx, guard, pci_tok, depth + 1);
                }
            }
            0x5c => {
                let t = rd16(1) as usize;
                if vbios_exec_on(ctx) {
                    offset = t;
                } else {
                    offset += 3;
                }
            }
            // PLL / IO-restrict / IO / I2C / TMDS opcodes: log and skip by
            // their nouveau lengths; executing them needs subsystems not yet
            // present on the GK208 path (PLL calc, VGA IO, I2C, aux).
            0x79 => {
                offset += 7;
            }
            0x4b => {
                offset += 9;
            }
            0x59 => {
                offset += 7;
            }
            0x87 => {
                let count = ctx.group_count as usize;
                offset += 2 + count * 4;
            }
            0x32 => {
                let count = rd8(6) as usize;
                offset += 11 + count * 4;
            }
            0x34 => {
                let count = rd8(7) as usize;
                offset += 12 + count * 2;
            }
            0x4a => {
                let count = rd8(6) as usize;
                offset += 11 + count * 4;
            }
            0x51 => {
                let count = rd8(4) as usize;
                offset += 5 + count;
            }
            0x52 => {
                offset += 4;
            }
            0x53 => {
                offset += 3;
            }
            0x54 => {
                let count = rd8(1) as usize;
                offset += 2 + count * 2;
            }
            0x62 | 0x69 => {
                offset += if op == 0x62 { 5 } else { 5 };
            }
            0x78 => {
                offset += 6;
            }
            0x3b | 0x3c | 0x39 => {
                offset += 2;
            }
            0x37 => {
                offset += 11;
            }
            0x3a => {
                let (cond, size) = (rd8(1), rd8(2));
                offset += 3;
                match cond {
                    0 | 1 | 2 | 5 | 7 => {}
                    _ => {
                        offset += size as usize;
                    }
                }
            }
            0x4c => {
                let count = rd8(3) as usize;
                offset += 4 + count * 3;
            }
            0x4d => {
                let count = rd8(3) as usize;
                offset += 4 + count * 2;
            }
            0x4e => {
                let count = rd8(3) as usize;
                offset += 4 + count;
            }
            0x5e => {
                offset += 6;
            }
            0x4f => {
                offset += 5;
            }
            0x50 => {
                let count = rd8(2) as usize;
                offset += 3 + count * 2;
            }
            _ => {
                if op == 0x92 || op == 0xaa {
                    offset += if op == 0xaa { 4 } else { 1 };
                } else {
                    unsafe {
                        nv_rs_bringup_note(pci_tok, 0x4c47_00e0 | op, offset as u32);
                    }
                    return None;
                }
            }
        }
    }
}

const LEGACY_ACR_MAX_IMAGE: usize = 24_576;

struct LegacyAcrScratch {
    ws: nv_rs_core::gpu::firmware_unpack::Workspace,
    image: [u8; LEGACY_ACR_MAX_IMAGE],
    meta: [u8; 64],
}

/// Loads and runs the REA-verified Maxwell/Pascal ACR HS Falcon binary from the packed
/// `gm20x.fw` / `gp100.fw` / `gp10x.fw` container onto `falcon_base` (`0x10a000` PMU or
/// `0x087000` SEC2), returning `MAILBOX0` after Falcon halt.
#[inline(never)]
fn run_legacy_acr_hs_falcon(
    guard: &mut LockedGpuRegisters,
    pack: &nv_rs_core::gpu::firmware_pack::Pack<'_>,
    chip_id: nv_rs_core::gpu::legacy_hal::chip::ChipId,
    falcon_base: u32,
) -> Result<u32, i32> {
    use nv_rs_core::gpu::firmware_unpack::{self, Limits};

    unsafe extern "C" {
        fn nv_rs_clock_store_alloc(bytes: usize) -> *mut core::ffi::c_void;
    }

    let Some((acr_bundle, sig_bundle)) = chip_id.acr_firmware_bundles() else {
        return Ok(0);
    };

    let img_rec = pack.tagged(acr_bundle, 0x23).ok_or(-2)?;
    let hdr_rec = pack.tagged(acr_bundle, 0x18).ok_or(-2)?;
    let ptr = unsafe { nv_rs_clock_store_alloc(core::mem::size_of::<LegacyAcrScratch>()) };
    if ptr.is_null() {
        return Err(-12);
    }
    struct ScratchGuard(*mut core::ffi::c_void);
    impl Drop for ScratchGuard {
        fn drop(&mut self) {
            unsafe extern "C" {
                fn nv_rs_clock_store_free(pointer: *mut core::ffi::c_void) -> i32;
            }
            let _ = unsafe { nv_rs_clock_store_free(self.0) };
        }
    }
    let _free = ScratchGuard(ptr);
    let scratch = unsafe { &mut *ptr.cast::<LegacyAcrScratch>() };

    let limits = Limits {
        max_output: LEGACY_ACR_MAX_IMAGE,
        max_blocks: 1024,
        max_symbols: 1_000_000,
    };
    let img_len = firmware_unpack::unpack(
        img_rec.header,
        img_rec.stored,
        &mut scratch.image,
        &mut scratch.ws,
        limits,
    )
    .map_err(|_| -22)?
    .bytes();
    let hdr_len = firmware_unpack::unpack(
        hdr_rec.header,
        hdr_rec.stored,
        &mut scratch.meta,
        &mut scratch.ws,
        Limits {
            max_output: 64,
            max_blocks: 64,
            max_symbols: 4096,
        },
    )
    .map_err(|_| -22)?
    .bytes();
    if hdr_len < 36 {
        return Err(-22);
    }

    let rd32 = |buf: &[u8], off: usize| -> u32 {
        u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    };
    let os_code_off = rd32(&scratch.meta, 0) as usize;
    let os_code_sz = rd32(&scratch.meta, 4) as usize;
    let os_data_off = rd32(&scratch.meta, 8) as usize;
    let os_data_sz = rd32(&scratch.meta, 12) as usize;
    let app_code_off = rd32(&scratch.meta, 20) as usize;
    let app_code_sz = rd32(&scratch.meta, 24) as usize;

    // Patch 16-byte HS signature (prod tag 0x3d when SCP debug-mode bit is clear, else dbg 0x39).
    if let Some(loc_rec) = pack.tagged(sig_bundle, 0x3b) {
        if loc_rec.stored.len() >= 4 {
            let patch_loc = rd32(loc_rec.stored, 0) as usize;
            let scp_ctl = guard.read(falcon_base + 0x1008).unwrap_or(0);
            let is_debug = (scp_ctl & (1 << 20)) != 0;
            let sig_rec = if is_debug {
                pack.tagged(sig_bundle, 0x39)
                    .or_else(|| pack.tagged(sig_bundle, 0x3d))
            } else {
                pack.tagged(sig_bundle, 0x3d)
                    .or_else(|| pack.tagged(sig_bundle, 0x39))
            };
            if let Some(sig) = sig_rec {
                if sig.stored.len() >= 16 && patch_loc + 16 <= img_len {
                    for i in 0..16 {
                        scratch.image[patch_loc + i] = sig.stored[i];
                    }
                }
            }
        }
    }

    // Wait for Falcon IMEM/DMEM scrubbing idle (`DMACTL` bits 2:1).
    for _ in 0..10_000 {
        let dma = guard.read(falcon_base + 0x10c)?;
        if (dma & 0x6) == 0 {
            break;
        }
        unsafe { nv_rs_os_busy_us(1) };
    }

    // Helper: upload a 4-byte aligned IMEM slice (with optional SEC bit for HS app code).
    let mut load_imem =
        |dst_off: usize, src_off: usize, len: usize, sec: bool| -> Result<(), i32> {
            if src_off + len > img_len {
                return Err(-22);
            }
            let sec_bit = if sec { 1u32 << 28 } else { 0 };
            guard.write(
                falcon_base + 0x180,
                (dst_off as u32 & 0xffff) | (1 << 24) | sec_bit,
            )?;
            let mut off = 0usize;
            while off < len {
                if (dst_off + off) % 256 == 0 {
                    guard.write(falcon_base + 0x188, ((dst_off + off) >> 8) as u32)?;
                }
                let w = rd32(&scratch.image, src_off + off);
                guard.write(falcon_base + 0x184, w)?;
                off += 4;
            }
            Ok(())
        };

    load_imem(os_code_off, os_code_off, os_code_sz, false)?;
    load_imem(app_code_off, app_code_off, app_code_sz, true)?;

    // Upload OS/app data into DMEM (`DMEMC` +0x1c0 auto-inc, `DMEMD` +0x1c4).
    if os_data_off + os_data_sz > img_len {
        return Err(-22);
    }
    guard.write(falcon_base + 0x1c0, 1 << 24)?;
    let mut off = 0usize;
    while off < os_data_sz {
        let w = rd32(&scratch.image, os_data_off + off);
        guard.write(falcon_base + 0x1c4, w)?;
        off += 4;
    }

    // Kick Falcon HS execution at BOOTVEC=0 and wait for CPUCTL.HALTED (bit 4).
    guard.write(falcon_base + 0x040, 0)?;
    guard.write(falcon_base + 0x104, 0)?;
    guard.write(falcon_base + 0x100, 0x2)?;
    for _ in 0..200_000 {
        let cpuctl = guard.read(falcon_base + 0x100)?;
        if (cpuctl & 0x10) != 0 {
            break;
        }
        unsafe { nv_rs_os_busy_us(1) };
    }
    guard.read(falcon_base + 0x040)
}

/// Executes a slice of `legacy_hal::MmioOp` against a locked BAR0 register guard,
/// returning the last read value (if any). A poll that reads a lost BAR0 or never
/// matches reports `-5` (`-EIO`) / `-110` (`-ETIMEDOUT`) instead of continuing
/// silently with a stale readback.
#[inline(never)]
fn exec_legacy_mmio_ops(
    guard: &mut LockedGpuRegisters,
    ops: &[nv_rs_core::gpu::legacy_hal::MmioOp],
) -> Result<u32, i32> {
    use nv_rs_core::gpu::legacy_hal::MmioOp;
    nv_rs_core::gpu::legacy_hal::pre_gsp_boot::exec_mmio_ops(
        |op| match op {
            MmioOp::Write32 { reg, val } => guard.write(reg, val).map(|()| 0),
            MmioOp::Read32 { reg } => guard.read(reg),
            MmioOp::Poll32 { .. } => Err(-22),
        },
        ops,
        || unsafe { nv_rs_os_busy_us(1) },
    )
    .map_err(|error| match error {
        nv_rs_core::gpu::legacy_hal::pre_gsp_boot::ExecError::Register(errno) => errno,
        nv_rs_core::gpu::legacy_hal::pre_gsp_boot::ExecError::BusLost => -5,
        nv_rs_core::gpu::legacy_hal::pre_gsp_boot::ExecError::Timeout => -110,
    })
}

/// Live pre-GSP bring-up for Maxwell (`GM107`–`GM206`) and Pascal (`GP100`–`GP108`),
/// wired directly to `nv_rs_core::gpu::legacy_hal::{chip, mmu_v1, mmu_v2_pascal, pre_gsp_boot, fifo}`.
///
/// GV100 (Volta) never enters this function and remains 100% on the existing faithful
/// `run_first_open_stages` path.
#[inline(never)]
fn boot_maxwell_pascal_pre_gsp(
    lease: &GpuLease,
    profile: &'static nv_rs_core::gpu::legacy_hal::chip::ChipProfile,
    level: u32,
    runtime: bool,
) -> Result<(), i32> {
    use nv_rs_core::gpu::legacy_hal::chip::ChipId;
    if !runtime || level == 0 || profile.id != ChipId::Gp100 {
        return boot_maxwell_pascal_pre_gsp_inner(lease, profile, level, runtime);
    }
    let mut guard = unsafe { lease.lock_register_io()? };
    let owner_slot = crate::gpu_registry::key_for(lease)?.index() as usize;
    PascalFlushOwnerStore::prepare(owner_slot, &mut guard)?;
    let page = match PascalFlushPage::allocate(owner_slot, &mut guard) {
        Ok(page) => page,
        Err(error) => {
            PascalFlushOwnerStore::cancel(owner_slot, guard.pci_token());
            return Err(error);
        }
    };
    let configured = page.program(&mut guard);
    if let Err(error) = configured {
        return retire_pascal_flush_page(page, &mut guard).and(Err(error));
    }
    drop(guard);

    let result = boot_maxwell_pascal_pre_gsp_inner(lease, profile, level, runtime);
    let mut guard = match unsafe { lease.lock_register_io() } {
        Ok(guard) => guard,
        Err(error) => {
            if let Err(page) = PascalFlushOwnerStore::retain_reserved(page) {
                return Err(PascalFlushRetireFailure {
                    error: -16,
                    owner: Some(page),
                }
                .preserve());
            }
            return Err(error);
        }
    };
    let retired = retire_pascal_flush_page(page, &mut guard);
    result.and(retired)
}

fn retire_pascal_flush_page(
    page: PascalFlushPage,
    guard: &mut LockedGpuRegisters,
) -> Result<(), i32> {
    match page.retire(guard) {
        Ok(()) => Ok(()),
        Err(failure) => Err(failure.preserve()),
    }
}

#[allow(dead_code)] // backing/mapping tokens document and retain the force-close ownership set
struct PascalFlushPage {
    owner_slot: usize,
    pci: *mut core::ffi::c_void,
    dma: crate::dma::LinuxDma,
    backing: nv_rs_core::dma::Backing,
    mapping: nv_rs_core::dma::DeviceMapping,
}

enum PascalFlushOwnerState {
    Reserved(*mut core::ffi::c_void),
    Retiring(*mut core::ffi::c_void),
    Retained(PascalFlushPage),
    RetainedConflict(PascalFlushPage, PascalFlushPage),
    MarkerConflict(*mut core::ffi::c_void, PascalFlushPage),
}

struct PascalFlushOwnerStore(
    core::cell::UnsafeCell<[Option<PascalFlushOwnerState>; crate::gpu_registry::MAX_GPUS]>,
);

// Every access is serialized by the same IRQ-saving registry lock that owns
// the stable GPU slot index. DMA cleanup and MMIO happen only after releasing it.
unsafe impl Sync for PascalFlushOwnerStore {}

static PASCAL_FLUSH_OWNERS: PascalFlushOwnerStore = PascalFlushOwnerStore(
    core::cell::UnsafeCell::new([const { None }; crate::gpu_registry::MAX_GPUS]),
);

impl PascalFlushOwnerStore {
    fn lock() -> usize {
        unsafe extern "C" {
            fn nv_rs_gpu_registry_lock() -> usize;
        }
        unsafe { nv_rs_gpu_registry_lock() }
    }

    fn unlock(flags: usize) {
        unsafe extern "C" {
            fn nv_rs_gpu_registry_unlock(flags: usize);
        }
        unsafe { nv_rs_gpu_registry_unlock(flags) }
    }

    fn prepare(slot: usize, guard: &mut LockedGpuRegisters) -> Result<(), i32> {
        let pci = guard.pci_token();
        let flags = Self::lock();
        let slots = unsafe { &mut *PASCAL_FLUSH_OWNERS.0.get() };
        let target = &mut slots[slot];
        let retained = match target.take() {
            None => {
                *target = Some(PascalFlushOwnerState::Reserved(pci));
                None
            }
            Some(PascalFlushOwnerState::Retained(page)) if page.pci == pci => {
                *target = Some(PascalFlushOwnerState::Retiring(pci));
                Some(page)
            }
            Some(state) => {
                *target = Some(state);
                Self::unlock(flags);
                return Err(-16);
            }
        };
        Self::unlock(flags);
        if let Some(page) = retained {
            match page.retire_unreserved(guard) {
                Ok(()) => Self::transition_marker(slot, pci, true, None)?,
                Err(failure) => {
                    let error = failure.error;
                    Self::transition_marker(slot, pci, false, failure.owner)?;
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn cancel(slot: usize, pci: *mut core::ffi::c_void) {
        let flags = Self::lock();
        let target = &mut unsafe { &mut *PASCAL_FLUSH_OWNERS.0.get() }[slot];
        if matches!(target, Some(PascalFlushOwnerState::Reserved(owner)) if *owner == pci) {
            *target = None;
        }
        Self::unlock(flags);
    }

    fn begin_retire(page: &PascalFlushPage) -> Result<(), i32> {
        let slot = page.owner_slot;
        let flags = Self::lock();
        let target = &mut unsafe { &mut *PASCAL_FLUSH_OWNERS.0.get() }[slot];
        let result = match target {
            Some(PascalFlushOwnerState::Reserved(pci)) if *pci == page.pci => {
                *target = Some(PascalFlushOwnerState::Retiring(page.pci));
                Ok(())
            }
            _ => Err(-16),
        };
        Self::unlock(flags);
        result
    }

    fn retain_reserved(page: PascalFlushPage) -> Result<(), PascalFlushPage> {
        let slot = page.owner_slot;
        let pci = page.pci;
        let flags = Self::lock();
        let target = &mut unsafe { &mut *PASCAL_FLUSH_OWNERS.0.get() }[slot];
        if matches!(target, Some(PascalFlushOwnerState::Reserved(owner)) if *owner == pci) {
            *target = Some(PascalFlushOwnerState::Retained(page));
            Self::unlock(flags);
            return Ok(());
        }
        Self::unlock(flags);
        Err(page)
    }

    fn transition_marker(
        slot: usize,
        pci: *mut core::ffi::c_void,
        reserve: bool,
        retained: Option<PascalFlushPage>,
    ) -> Result<(), i32> {
        let flags = Self::lock();
        let target = &mut unsafe { &mut *PASCAL_FLUSH_OWNERS.0.get() }[slot];
        let result = if matches!(target, Some(PascalFlushOwnerState::Retiring(owner)) if *owner == pci)
        {
            *target = retained.map(PascalFlushOwnerState::Retained).or_else(|| {
                reserve.then_some(PascalFlushOwnerState::Reserved(pci))
            });
            Ok(())
        } else {
            Err(-16)
        };
        Self::unlock(flags);
        result
    }

    fn retain_retiring(page: PascalFlushPage) {
        let slot = page.owner_slot;
        let pci = page.pci;
        let flags = Self::lock();
        let target = &mut unsafe { &mut *PASCAL_FLUSH_OWNERS.0.get() }[slot];
        *target = match target.take() {
            Some(PascalFlushOwnerState::Retiring(owner)) if owner == pci => {
                Some(PascalFlushOwnerState::Retained(page))
            }
            Some(PascalFlushOwnerState::Retained(prior)) => {
                Some(PascalFlushOwnerState::RetainedConflict(prior, page))
            }
            Some(PascalFlushOwnerState::Reserved(owner))
            | Some(PascalFlushOwnerState::Retiring(owner)) => {
                Some(PascalFlushOwnerState::MarkerConflict(owner, page))
            }
            Some(PascalFlushOwnerState::RetainedConflict(first, second)) => {
                // A conflict state rejects every new prepare, so a third owner
                // cannot be produced through the serialized runtime path.
                *target = Some(PascalFlushOwnerState::RetainedConflict(first, second));
                Self::unlock(flags);
                return;
            }
            Some(PascalFlushOwnerState::MarkerConflict(owner, prior)) => {
                *target = Some(PascalFlushOwnerState::MarkerConflict(owner, prior));
                Self::unlock(flags);
                return;
            }
            None => Some(PascalFlushOwnerState::Retained(page)),
        };
        Self::unlock(flags);
    }
}

struct PascalFlushRetireFailure {
    error: i32,
    owner: Option<PascalFlushPage>,
}

impl PascalFlushRetireFailure {
    fn preserve(self) -> i32 {
        let error = self.error;
        if let Some(owner) = self.owner {
            PascalFlushOwnerStore::retain_retiring(owner);
        }
        error
    }
}

impl PascalFlushPage {
    fn allocate(owner_slot: usize, guard: &mut LockedGpuRegisters) -> Result<Self, i32> {
        use nv_rs_core::dma::Backend;
        use nv_rs_core::gpu::acr_inputs::FLUSH_BYTES;
        let mut dma = unsafe { crate::dma::LinuxDma::from_owned_pci(guard.pci_token(), 32) }
            .map_err(|error| error.0)?;
        let backing = match dma.allocate(FLUSH_BYTES, FLUSH_BYTES) {
            Ok(backing) => backing,
            Err(error) => return dma.close_in_place().map_err(|e| e.0).and(Err(error.0)),
        };
        let mapping = match dma.map(&backing) {
            Ok(mapping) => mapping,
            Err(error) => {
                dma.release(&backing).map_err(|e| e.0)?;
                dma.close_in_place().map_err(|e| e.0)?;
                return Err(error.0);
            }
        };
        if mapping.address == 0 || mapping.address % FLUSH_BYTES != 0
            || mapping.address.checked_add(FLUSH_BYTES).is_none_or(|end| end > 1u64 << 32)
        {
            dma.unmap(&backing, &mapping).map_err(|e| e.0)?;
            dma.release(&backing).map_err(|e| e.0)?;
            dma.close_in_place().map_err(|e| e.0)?;
            return Err(-22);
        }
        Ok(Self {
            owner_slot,
            pci: guard.pci_token(),
            dma,
            backing,
            mapping,
        })
    }

    fn program(&self, guard: &mut LockedGpuRegisters) -> Result<(), i32> {
        use nv_rs_core::gpu::acr_inputs::{FLUSH_ADDRESS_REGISTER, FLUSH_ADDRESS_SHIFT};
        let previous = guard.read(FLUSH_ADDRESS_REGISTER)?;
        let address = (self.mapping.address >> FLUSH_ADDRESS_SHIFT) as u32;
        unsafe { nv_rs_bringup_note(guard.pci_token(), 0x4c47_00e0, previous) };
        guard.write(FLUSH_ADDRESS_REGISTER, address)?;
        if guard.read(FLUSH_ADDRESS_REGISTER)? != address {
            return Err(-5);
        }
        unsafe { nv_rs_bringup_note(guard.pci_token(), 0x4c47_00e1, address) };
        Ok(())
    }

    fn retire(self, guard: &mut LockedGpuRegisters) -> Result<(), PascalFlushRetireFailure> {
        if let Err(error) = PascalFlushOwnerStore::begin_retire(&self) {
            return Err(PascalFlushRetireFailure { error, owner: Some(self) });
        }
        let slot = self.owner_slot;
        let pci = self.pci;
        match self.retire_unreserved(guard) {
            Ok(()) => PascalFlushOwnerStore::transition_marker(slot, pci, false, None)
                .map_err(|error| PascalFlushRetireFailure { error, owner: None }),
            Err(failure) => Err(failure),
        }
    }

    fn retire_unreserved(
        mut self,
        guard: &mut LockedGpuRegisters,
    ) -> Result<(), PascalFlushRetireFailure> {
        use nv_rs_core::gpu::acr_inputs::FLUSH_ADDRESS_REGISTER;
        unsafe extern "C" {
            fn nv_rs_pci_quiesce_dma(pci: *mut core::ffi::c_void) -> i32;
        }
        let status = unsafe { nv_rs_pci_quiesce_dma(guard.pci_token()) };
        if status != 0 {
            return Err(PascalFlushRetireFailure { error: status, owner: Some(self) });
        }
        // Do not republish the previous driver's retired IOVA. Keep the
        // new mapping alive if clearing the register cannot be verified.
        let idle = match guard.read(0x88004) {
            Ok(idle) => idle,
            Err(error) => return Err(PascalFlushRetireFailure { error, owner: Some(self) }),
        };
        if idle == u32::MAX || (idle & 0xfff0_0000) == 0xbad0_0000 || idle & 4 != 0 {
            return Err(PascalFlushRetireFailure { error: -5, owner: Some(self) });
        }
        if let Err(error) = guard.write(FLUSH_ADDRESS_REGISTER, 0) {
            return Err(PascalFlushRetireFailure { error, owner: Some(self) });
        }
        match guard.read(FLUSH_ADDRESS_REGISTER) {
            Ok(0) => {}
            Ok(_) => return Err(PascalFlushRetireFailure { error: -5, owner: Some(self) }),
            Err(error) => return Err(PascalFlushRetireFailure { error, owner: Some(self) }),
        }
        // All device reachability checks above have succeeded. Let the one
        // owned DMA context retire its mapping, backing and PCI reference as a
        // single cleanup operation; a partial unmap must never be retried.
        if let Err(error) = unsafe { self.dma.force_close() } {
            return Err(PascalFlushRetireFailure {
                error: error.0,
                owner: Some(self),
            });
        }
        Ok(())
    }
}

#[inline(never)]
fn boot_maxwell_pascal_pre_gsp_inner(
    lease: &GpuLease,
    profile: &'static nv_rs_core::gpu::legacy_hal::chip::ChipProfile,
    level: u32,
    runtime: bool,
) -> Result<(), i32> {
    use nv_rs_core::gpu::legacy_hal::{mmu_v2_pascal, pre_gsp_boot, MmioOp};

    let pci = lease.pci_token();
    unsafe {
        unsafe extern "C" {
            fn nv_rs_pci_bus_master(pci: *mut core::ffi::c_void, enable: bool) -> i32;
        }
        let _ = nv_rs_pci_bus_master(pci, true);
        open_trace_note(pci, 0x06);
        nv_rs_bringup_note(pci, NOTE_LEGACY_CHIP, profile.hal_index);
        nv_rs_bringup_note(pci, NOTE_LEGACY_STAGE, 1);
    }
    if level == 0 {
        return Err(-95);
    }
    // Load the Maxwell/Pascal pre-GSP firmware pack (gm20x.fw / gp100.fw / gp10x.fw) in
    // sleepable context before locking BAR0 register I/O.
    let legacy_fw = unsafe { LoadedPack::request_legacy(pci, profile.id) };
    match &legacy_fw {
        Ok(loaded) => {
            let count = loaded.pack().map(|p| p.len()).unwrap_or(0);
            unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_FW, count) };
        }
        Err(_) => {
            unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_FW, 0) };
        }
    }

    let mut guard = unsafe { lease.lock_register_io() }?;

    // 0. 3-tier VRAM sizing (Maxwell: per-FBPA CSTATUS sum of `_nv043986rm`/`_nv043987rm`,
    //    Pascal `0x100ce0` bitfield; stock uses `_nv041679rm` from GP102, GP100 takes `_nv043987rm`),
    //    NV_PMC_ENABLE (0x200) & NV_PTOP_DEVICE_INFO (0x22700, _nv028142rm) runlist discovery.
    let family = if profile.id.is_kepler() {
        nv_rs_core::gpu::chip_arch::ArchFamily::Kepler
    } else if profile.id.is_pascal() {
        nv_rs_core::gpu::chip_arch::ArchFamily::Pascal
    } else if profile.id.is_maxwell_gen1() {
        // GM107/GM108 (HAL 0x18/0x19) take `_nv043986rm`; `hal_index <= 1` never matched (#245).
        nv_rs_core::gpu::chip_arch::ArchFamily::Maxwell1
    } else {
        nv_rs_core::gpu::chip_arch::ArchFamily::Maxwell2
    };
    #[cfg(nv_rs_edu_guest)]
    let posted_vram = None;
    #[cfg(not(nv_rs_edu_guest))]
    let posted_vram = if runtime && profile.id == nv_rs_core::gpu::legacy_hal::chip::ChipId::Gp104 {
        crate::devinit_bringup::gp104_runtime_vram(&mut guard, lease.device()?, &legacy_fw)?
    } else {
        None
    };
    let probed_vram_bytes = posted_vram.or_else(|| {
        nv_rs_core::mmu::vram::read_vram_bytes_for_family(family, |reg| guard.read(reg).ok())
    });
    // Capacity admission precedes every dependent hardware setup (PCIe and HBM
    // restore/tune below): a cold GP100 with no physical probe fails here with
    // -5 before any NEW obligation is created. Pre-existing retained state is
    // not orphaned: a pending HBM/GDDR5X baseline stays owned by the lease and
    // is retried on the next open, and the wrapper-owned flush page is retired
    // or retained by its own path - this early return does not claim complete
    // initial hardware quiescence. The configured vram_limit_mb clamp is
    // applied after admission, so a probed board with a small administrative
    // limit stays admitted and is clamped, never rejected.
    let probed = probed_vram_bytes.is_some();
    let vram_bytes = match nv_rs_core::mmu::vram::legacy_runtime_capacity(
        profile.id,
        probed,
        probed_vram_bytes.unwrap_or(0),
        effective_vram_limit_mb(pci),
    ) {
        Some(bytes) => bytes,
        None => {
            // No NEW obligation exists yet, but a retained HBM baseline from
            // an earlier session still belongs to this board: attempt its
            // restore so repeated failed opens cannot leave it dangling.
            // Tuning and initialization stay refused.
            if profile.id == nv_rs_core::gpu::legacy_hal::chip::ChipId::Gp100 {
                if let Some(pending) = lease.gp100_hbm_baseline() {
                    if restore_gp100_hbm_baseline(pci, &mut guard, pending) {
                        lease.clear_gp100_hbm_baseline();
                    }
                }
            }
            return Err(-5);
        }
    };
    // USERD-BAR1 eligibility keeps the base semantics for every legacy chip
    // (physically probed and clamped to at least 256 MiB); it is deliberately
    // independent of the GP100 admission gate above.
    // USERD eligibility uses the base pre-promotion computation: the
    // probed value (or the absent-probe fallback) clamped by the limit.
    // A small measured probe must NOT be promoted by the RM fallback when
    // deciding whether USERD BAR1 setup may run.
    let eligible_bytes = nv_rs_core::mmu::vram::clamp_vram_bytes(
        probed_vram_bytes.unwrap_or(16 * 1024 * 1024 * 1024),
        effective_vram_limit_mb(pci),
    );
    let userd_eligible =
        nv_rs_core::mmu::vram::legacy_userd_eligible(probed_vram_bytes.is_some(), eligible_bytes);
    // Opt-in PCIe link-speed override (Gen1->Gen2/Gen3 for P104-100/P106-100/CMP 100-100, #168).
    let _ = apply_opt_in_pcie_gen_override(
        pci,
        &mut guard,
        nv_rs_core::gpu::pcie_bif::PcieSpeed::Gen3,
        |us| unsafe { nv_rs_os_busy_us(us) },
    );
    // Opt-in GP100 (Tesla P100 / CMP 100-100) HBM2 clock override (default 0=stock, #1 #170).
    // Any pending baseline from an earlier failed restore or unverified tune lives in `KernelGpu`
    // (outliving this call) and MUST be restored before any new tuning or ACR/FECS bring-up.
    if profile.id == nv_rs_core::gpu::legacy_hal::chip::ChipId::Gp100 {
        if let Some(pending) = lease.gp100_hbm_baseline() {
            if restore_gp100_hbm_baseline(pci, &mut guard, pending) {
                lease.clear_gp100_hbm_baseline();
            } else {
                return Err(-5);
            }
        }
        if !lease.reserve_gp100_hbm_slot() {
            // Retained baseline table full: leave GP100 at stock rather than tuning without recovery storage.
        } else {
            match apply_opt_in_gp100_hbm(pci, &mut guard) {
                Gp100HbmTuneOutcome::Unchanged => {
                    lease.release_unused_gp100_hbm_slot();
                }
                Gp100HbmTuneOutcome::Tuned { baseline } => {
                    lease.record_gp100_hbm_baseline(baseline);
                }
                Gp100HbmTuneOutcome::FailedUnverified { baseline } => {
                    lease.record_gp100_hbm_baseline(baseline);
                    if restore_gp100_hbm_baseline(pci, &mut guard, baseline) {
                        lease.clear_gp100_hbm_baseline();
                    }
                    return Err(-5);
                }
            }
        }
    }
    // Opt-in Pascal GP102/GP104 GDDR5X runtime memory-timing tightening (#171).
    // Any pending baseline from an earlier failed restore or failed rollback lives in
    // `RETAINED_GDDR5X_BASELINES` (outliving this call) and MUST be restored before any
    // new tuning or ACR/FECS bring-up.
    if profile.id.is_pascal() {
        if let Some(pending) = load_retained_gddr5x_baseline(pci) {
            if nv_rs_core::gpu::gddr5x_timings::restore_baseline(&mut guard, &pending).is_ok() {
                clear_retained_gddr5x_baseline(pci);
            } else {
                return Err(-5);
            }
        }
        match apply_opt_in_gddr5x_timings(pci, &mut guard) {
            Gddr5xApplyOutcome::Unchanged => {}
            Gddr5xApplyOutcome::Applied(snap) => {
                retain_gddr5x_baseline(pci, snap);
            }
            Gddr5xApplyOutcome::RollbackFailed(snap) => {
                retain_gddr5x_baseline(pci, snap);
                if nv_rs_core::gpu::gddr5x_timings::restore_baseline(&mut guard, &snap).is_ok() {
                    clear_retained_gddr5x_baseline(pci);
                }
                return Err(-5);
            }
        }
    }

    let init_res: Result<u64, i32> = (|| {
        let _pmc_enable = guard.read(0x0000_0200).unwrap_or(0);
        let _ptop = pre_gsp_boot::parse_ptop_device_info(|reg| guard.read(reg).ok());
        // 1. ACR bootstrap plan (`_nv016915rm` GM10X unsupported, `_nv016827rm` GM20X PMU,
        //    `_nv016828rm` GP100 PMU, `_nv016888rm` GP102..GP108 SEC2) + WPR1 bounds query
        //    + live HS Falcon ACR execution when the extracted firmware pack is installed.
        match pre_gsp_boot::acr_bootstrap_plan(profile.id) {
            Ok(plan) => {
                unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_ACR, plan.falcon_base) };
                let wpr_ops = pre_gsp_boot::encode_wpr_query_mmio();
                let _ = exec_legacy_mmio_ops(&mut guard, &wpr_ops)?;
                if let Ok(loaded) = &legacy_fw {
                    if let Ok(pack) = loaded.pack() {
                        if let Ok(mb0) = run_legacy_acr_hs_falcon(
                            &mut guard,
                            &pack,
                            profile.id,
                            plan.falcon_base,
                        ) {
                            unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_ACR_MB0, mb0) };
                        }
                    }
                }
            }
            Err(_) => {
                // GM107/GM108: ACR not supported (`0x56`), proceed cleanly without ACR.
                unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_ACR, 0) };
            }
        }

        // 2. PMU PRI engine reset (`_nv052252rm` on GP102..GP108: `0x10a3c0` + 10 readbacks).
        if profile.pmu_pri_reset {
            let mut pmu_ops = [MmioOp::Read32 { reg: 0 }; 11];
            if let Ok(n) = pre_gsp_boot::pmu_pri_reset_mmio(profile.id, false, &mut pmu_ops) {
                let _ = exec_legacy_mmio_ops(&mut guard, &pmu_ops[..n])?;
            }
        }

        // 3. Pascal `0xb069` single-queue replayable fault interrupt (`_nv040696rm`: `0x160 = 0x200`).
        if profile.id.is_pascal() {
            if let Ok(op) =
                mmu_v2_pascal::fault_intr_mmio(mmu_v2_pascal::PASCAL_FAULT_QUEUE_REPLAYABLE, true)
            {
                let _ = exec_legacy_mmio_ops(&mut guard, &[op])?;
            }
        }

        // 3b. GK208: boot FECS/GPCCS falcons (hub+gpc microcode load, nouveau
        // gf100_gr_init_ctxctl_int shape) so FECS method discovery below can
        // respond. Without a running FECS, PFIFO ctx-load never completes.
        // Exact nouveau int-path sequence: mc_unk260(0) -> load hub+gpc ->
        // mc_unk260(1) -> csdata x5 -> start HUB only (hub inits the GPCs;
        // GPCCS is NOT started here) -> poll 0x409800 bit31 -> size at
        // 0x409804. No 0x409614/0x41a614 reset writes on this path.
        let mut gk208_hub_size: u32 = 0;
        if profile.id == nv_rs_core::gpu::legacy_hal::chip::ChipId::Gk208 {
            use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
            static FECS_BOOTED: AtomicBool = AtomicBool::new(false);
            static GK208_HUB_SIZE: AtomicU32 = AtomicU32::new(0);
            // Trial207: hub CPU stops between activations (UC_CTRL
            // STOPPED bit4 set, INTR_EN/mailbox0 cleared by the stop)
            // even though it survives GR selftest teardown. Re-boot
            // the hub whenever it is stopped, not only once per load.
            let hub_stopped = match guard.read(0x409100) {
                Ok(v) => v & 0x10 != 0,
                Err(_) => true,
            };
            unsafe {
                nv_rs_bringup_note(pci, 0x4c47_06bd, hub_stopped as u32);
            }
            if FECS_BOOTED.swap(true, Ordering::SeqCst) && !hub_stopped {
                // already booted this load; reuse the cached hub size
                gk208_hub_size = GK208_HUB_SIZE.load(Ordering::SeqCst);
            } else {
            let load_imem = |guard: &mut LockedGpuRegisters, base: u32, words: &[u32]| {
                let _ = guard.write(base + 0x180, 1 << 24);
                let mut tag = 0u32;
                let mut i = 0usize;
                while i < words.len() {
                    if i & 0x3f == 0 {
                        let _ = guard.write(base + 0x188, tag);
                        tag += 1;
                    }
                    let _ = guard.write(base + 0x184, words[i]);
                    i += 1;
                }
                while i & 0x3f != 0 {
                    let _ = guard.write(base + 0x184, 0);
                    i += 1;
                }
            };
            let load_dmem = |guard: &mut LockedGpuRegisters, base: u32, words: &[u32]| {
                let _ = guard.write(base + 0x1c0, 1 << 24);
                for &w in words {
                    let _ = guard.write(base + 0x1c4, w);
                }
            };
            // Read with error encoding: Ok(v)=v, Err(e)=0xbadf0000|(e&0xffff),
            // so a bus-errored BAR0 read is distinguishable from a real 0.
            let rd_enc = |guard: &mut LockedGpuRegisters, reg: u32| -> u32 {
                match guard.read(reg) {
                    Ok(v) => v,
                    Err(e) => 0xbadf_0000 | ((e as u32) & 0xffff),
                }
            };
            unsafe {
                nv_rs_bringup_note(pci, 0x4c47_0600, rd_enc(&mut guard, 0x200));
            }
            {
                // PMU boot (nouveau gk208_pmu: gf100_pmu_enabled/reset +
                // gt215_pmu_init, embedded fuc5). PMU owns power gating;
                // GR domain regs read badf until PMU runs.
                let pmc0 = guard.read(0x200).unwrap_or(0);
                if pmc0 & 0x2000 != 0 {
                    let _ = guard.write(0x10a014, 0x0000_ffff);
                    for _ in 0..2000 {
                        if guard.read(0x10a04c).unwrap_or(1) == 0 {
                            break;
                        }
                        unsafe { nv_rs_os_busy_us(1000) };
                    }
                }
                // gf100_pmu_reset: mc_disable + mc_enable (PMC bit13).
                if let Ok(old) = guard.read(0x200) {
                    let _ = guard.write(0x200, old & !0x2000);
                }
                if let Ok(old) = guard.read(0x200) {
                    let _ = guard.write(0x200, old | 0x2000);
                }
                let _ = guard.read(0x200);
                let mut scrub = 0u32;
                for _ in 0..2000 {
                    scrub = guard.read(0x10a10c).unwrap_or(0);
                    if scrub & 0x6 == 0 {
                        break;
                    }
                    unsafe { nv_rs_os_busy_us(1000) };
                }
                let _ = guard.write(0x10a1c0, 0x0100_0000);
                for &w in &crate::gk208_pmu_fw::GK208_PMU_DATA {
                    let _ = guard.write(0x10a1c4, w);
                }
                let _ = guard.write(0x10a180, 0x0100_0000);
                {
                    let mut tag = 0u32;
                    for (i, &w) in crate::gk208_pmu_fw::GK208_PMU_CODE.iter().enumerate() {
                        if i & 0x3f == 0 {
                            let _ = guard.write(0x10a188, tag);
                            tag += 1;
                        }
                        let _ = guard.write(0x10a184, w);
                    }
                }
                let _ = guard.write(0x10a10c, 0);
                let _ = guard.write(0x10a104, 0);
                let _ = guard.write(0x10a100, 2);
                let mut send_cfg = 0u32;
                for _ in 0..2000 {
                    send_cfg = guard.read(0x10a4d0).unwrap_or(0);
                    if send_cfg != 0 {
                        break;
                    }
                    unsafe { nv_rs_os_busy_us(1000) };
                }
                let mut recv_cfg = 0u32;
                for _ in 0..2000 {
                    recv_cfg = guard.read(0x10a4dc).unwrap_or(0);
                    if recv_cfg != 0 {
                        break;
                    }
                    unsafe { nv_rs_os_busy_us(1000) };
                }
                let _ = guard.write(0x10a010, 0x0000_00e0);
                let _ = (pmc0, scrub);
                unsafe {
                    nv_rs_bringup_note(pci, 0x4c47_06a2, send_cfg);
                    nv_rs_bringup_note(pci, 0x4c47_06a3, recv_cfg);
                }
            }
            {
                // gk110_pmu_pgob (called from gf100_gr_oneinit): PMC/PMU
                // power sequence that brings the GR domain out of reset.
                let mask = |guard: &mut LockedGpuRegisters, reg: u32, m: u32, v: u32| {
                    if let Ok(old) = guard.read(reg) {
                        let _ = guard.write(reg, (old & !m) | v);
                    }
                };
                mask(&mut guard, 0x000200, 0x00001000, 0);
                let _ = guard.read(0x000200);
                mask(&mut guard, 0x000200, 0x08000000, 0x08000000);
                unsafe { nv_rs_os_busy_us(50_000) };
                mask(&mut guard, 0x10a78c, 0x00000002, 0x00000002);
                mask(&mut guard, 0x10a78c, 0x00000001, 0x00000001);
                mask(&mut guard, 0x10a78c, 0x00000001, 0x00000000);
                mask(&mut guard, 0x0206b4, 0x00000000, 0x00000000);
                const MAGIC: [(u32, u32); 16] = [
                    (0x020520, 0xfffffffc),
                    (0x020524, 0xfffffffe),
                    (0x020524, 0xfffffffc),
                    (0x020524, 0xfffffff8),
                    (0x020524, 0xffffffe0),
                    (0x020530, 0xfffffffe),
                    (0x02052c, 0xfffffffa),
                    (0x02052c, 0xfffffff0),
                    (0x02052c, 0xffffffc0),
                    (0x02052c, 0xffffff00),
                    (0x02052c, 0xfffffc00),
                    (0x02052c, 0xfffcfc00),
                    (0x02052c, 0xfff0fc00),
                    (0x02052c, 0xff80fc00),
                    (0x020528, 0xfffffffe),
                    (0x020528, 0xfffffffc),
                ];
                let mut magic_done = 0u32;
                for &(addr, data) in &MAGIC {
                    let _ = guard.write(addr, data);
                    for _ in 0..2000 {
                        match guard.read(addr) {
                            Ok(v) if v & 0x8000_0000 == 0 => break,
                            _ => unsafe { nv_rs_os_busy_us(1000) },
                        }
                    }
                    magic_done += 1;
                }
                mask(&mut guard, 0x10a78c, 0x00000002, 0x00000000);
                mask(&mut guard, 0x10a78c, 0x00000001, 0x00000001);
                mask(&mut guard, 0x10a78c, 0x00000001, 0x00000000);
                mask(&mut guard, 0x000200, 0x08000000, 0x00000000);
                mask(&mut guard, 0x000200, 0x00001000, 0x00001000);
                let _ = guard.read(0x000200);
                unsafe {
                    nv_rs_bringup_note(pci, 0x4c47_06b0, magic_done);
                    nv_rs_bringup_note(pci, 0x4c47_06b1, rd_enc(&mut guard, 0x400700));
                    // CE0 domain probes (next-blocker diagnostics):
                    // CE0 base regs + ENG_CLK for CE0.
                    nv_rs_bringup_note(pci, 0x4c47_06c0, rd_enc(&mut guard, 0x104000));
                    nv_rs_bringup_note(pci, 0x4c47_06c1, rd_enc(&mut guard, 0x20210));
                    nv_rs_bringup_note(pci, 0x4c47_06c2, rd_enc(&mut guard, 0x104904));
                }
            }
            {
                // GR mmio init packs (nouveau gf100_gr_mmio over
                // gk208_gr_pack_mmio): initialize GR unit registers so
                // FECS golden save / ctx-load see valid state.
                for &(addr, count, pitch, data) in &crate::gk208_gr_packs::GK208_GR_PACK {
                    let mut a = addr;
                    let mut left = count;
                    while left > 0 {
                        let _ = guard.write(a, data);
                        a = a.wrapping_add(pitch);
                        left -= 1;
                    }
                }
                unsafe {
                    nv_rs_bringup_note(pci, 0x4c47_06b4, rd_enc(&mut guard, 0x400700));
                }
            }
            // Nouveau gf100_gr_init pre-ctxctl prelude: mask 0x400500
            // clear, then set 0x400500=0x10001, 0x400100/0x40013c=
            // all-ones, 0x400124=2.
            {
                let cur = guard.read(0x400500).unwrap_or(0);
                let _ = guard.write(0x400500, cur & !0x0001_0001);
                let _ = guard.write(0x400500, 0x0001_0001);
                let _ = guard.write(0x400100, 0xffff_ffff);
                let _ = guard.write(0x40013c, 0xffff_ffff);
                let _ = guard.write(0x400124, 2);
            }
            let _ = guard.write(0x260, 0);
            load_dmem(&mut guard, 0x409000, &crate::gk208_fecs_fw::GK208_FECS_DATA);
            load_imem(&mut guard, 0x409000, &crate::gk208_fecs_fw::GK208_FECS_CODE);
            load_dmem(&mut guard, 0x41a000, &crate::gk208_fecs_fw::GK208_GPCCS_DATA);
            load_imem(&mut guard, 0x41a000, &crate::gk208_fecs_fw::GK208_GPCCS_CODE);
            let _ = guard.write(0x260, 1);
            // csdata register lists (nouveau gf100_gr_init_csdata): queue
            // (count,addr) headers into falcon DMEM at `star`.
            let mut init_csdata = |guard: &mut LockedGpuRegisters,
                                   falcon: u32,
                                   starstar: u32,
                                   base: u32,
                                   pack: &[(u32, u32, u32)]| {
                let _ = guard.write(falcon + 0x1c0, 0x0200_0000 + starstar);
                let mut star = guard.read(falcon + 0x1c4).unwrap_or(0);
                let temp = guard.read(falcon + 0x1c4).unwrap_or(0);
                if temp > star {
                    star = temp;
                }
                let _ = guard.write(falcon + 0x1c0, 0x0100_0000 + star);
                let mut addr = 0u32;
                let mut prev = u32::MAX;
                let mut xfer = 0u32;
                for &(a, count, pitch) in pack {
                    let mut head = a.wrapping_sub(base);
                    let tail = head.wrapping_add(count.wrapping_mul(pitch));
                    while head < tail {
                        if head != prev.wrapping_add(4) || xfer >= 32 {
                            if xfer != 0 {
                                xfer -= 1;
                                let _ = guard.write(falcon + 0x1c4, (xfer << 26) | addr);
                                star += 4;
                            }
                            addr = head;
                            xfer = 0;
                        }
                        prev = head;
                        xfer += 1;
                        head = head.wrapping_add(pitch);
                    }
                }
                xfer = xfer.wrapping_sub(1);
                let _ = guard.write(falcon + 0x1c4, (xfer << 26) | addr);
                let _ = guard.write(falcon + 0x1c0, 0x0100_0004 + starstar);
                let _ = guard.write(falcon + 0x1c4, star + 4);
            };
            use crate::gk208_csdata as csd;
            init_csdata(&mut guard, 0x409000, 0x000, 0x000000, &csd::GK208_CSDATA_HUB);
            init_csdata(&mut guard, 0x41a000, 0x000, 0x418000, &csd::GK208_CSDATA_GPC_0);
            init_csdata(&mut guard, 0x41a000, 0x000, 0x418000, &csd::GK208_CSDATA_GPC_1);
            init_csdata(&mut guard, 0x41a000, 0x004, 0x419800, &csd::GK208_CSDATA_TPC);
            init_csdata(&mut guard, 0x41a000, 0x008, 0x41be00, &csd::GK208_CSDATA_PPC);
            // Start HUB only; hub ucode initializes the GPC falcons itself
            // (nouveau gf100_gr_init_ctxctl_int). Do not start GPCCS here.
            // ENTRY=0 explicit (generic falcon_init does this; ctxctl_int
            // relies on the reset default, verify rather than assume).
            let _ = guard.write(0x409104, 0);
            let _ = guard.write(0x40910c, 0);
            let _ = guard.write(0x409100, 2);
            unsafe { nv_rs_bringup_note(pci, 0x4c47_0607, rd_enc(&mut guard, 0x409100)) };
            let mut fecs_status = 0u32;
            for _ in 0..2000 {
                fecs_status = guard.read(0x409800).unwrap_or(0);
                if fecs_status & 0x8000_0000 != 0 {
                    break;
                }
                unsafe { nv_rs_os_busy_us(1000) };
            }
            if fecs_status & 0x8000_0000 != 0 {
                gk208_hub_size = guard.read(0x409804).unwrap_or(0);
                GK208_HUB_SIZE.store(gk208_hub_size, Ordering::SeqCst);
            }
            unsafe {
                nv_rs_bringup_note(pci, 0x4c47_0609, fecs_status);
                nv_rs_bringup_note(pci, 0x4c47_0608, rd_enc(&mut guard, 0x409100));
                nv_rs_bringup_note(pci, 0x4c47_060a, gk208_hub_size);
                nv_rs_bringup_note(pci, 0x4c47_060d, rd_enc(&mut guard, 0x409800));
                nv_rs_bringup_note(pci, 0x4c47_061a, rd_enc(&mut guard, 0x41a100));
            }
            }
        }

        // 4. FECS golden context size discovery (`FECS_METHOD_DISCOVER_IMAGE_SIZE = 0x10`).
        // GK208 hub-ready path: nouveau int path reads the size directly
        // from 0x409804 once bit31 of 0x409800 sets; prefer that over the
        // method-push mailbox. On GK208 the internal hub ucode main loop
        // only dequeues FIFO cmds 1 (ctx_chan), 2 (save) and 0x4001
        // (ctxsw); methods 0x10/0x09 are signed-firmware WRCMDs the int
        // hub never acks. Pushing them here only clears mailbox0 and
        // queues hub errors, so GK208 takes the size from 0x409804 with
        // no method push at all (nouveau gf100_gr_init_ctxctl_int).
        let gk208_hub_ok = profile.id == nv_rs_core::gpu::legacy_hal::chip::ChipId::Gk208
            && gk208_hub_size >= 0x1000
            && gk208_hub_size != u32::MAX
            && (gk208_hub_size & 0xffff_0000) != 0xbadf_0000;
        let fecs_size = if gk208_hub_ok {
            gk208_hub_size
        } else {
            let fecs_ops = pre_gsp_boot::fecs_method_push_mmio(
                pre_gsp_boot::FECS_METHOD_DISCOVER_IMAGE_SIZE,
                0,
            );
            exec_legacy_mmio_ops(&mut guard, &fecs_ops)?
        };
        let main_ctx_size = if fecs_size >= 0x1000
            && fecs_size != u32::MAX
            && (fecs_size & 0xffff_0000) != 0xbadf_0000
        {
            if !gk208_hub_ok {
                // Trigger golden GR context save via FECS when FECS responded with a valid image size.
                let save_ops = pre_gsp_boot::fecs_method_push_mmio(
                    pre_gsp_boot::FECS_METHOD_GOLDEN_IMAGE_SAVE,
                    0,
                );
                let _ = exec_legacy_mmio_ops(&mut guard, &save_ops);
            }
            u64::from(fecs_size)
        } else {
            0x18_0000
        };
        unsafe {
            nv_rs_bringup_note(pci, NOTE_LEGACY_FECS_SZ, main_ctx_size as u32);
            nv_rs_bringup_note(pci, NOTE_LEGACY_STAGE, 2);
        }
        Ok(main_ctx_size)
    })();
    let main_ctx_size = match init_res {
        Ok(sz) => sz,
        Err(err) => {
            if let Some(base) = lease.gp100_hbm_baseline() {
                if restore_gp100_hbm_baseline(pci, &mut guard, base) {
                    lease.clear_gp100_hbm_baseline();
                }
            }
            if let Some(snap) = load_retained_gddr5x_baseline(pci) {
                if nv_rs_core::gpu::gddr5x_timings::restore_baseline(&mut guard, &snap).is_ok() {
                    clear_retained_gddr5x_baseline(pci);
                }
            }
            return Err(err);
        }
    };

    drop(guard);

    #[cfg(not(nv_rs_edu_guest))]
    if runtime {
        unsafe extern "C" {
            fn nv_rs_runtime_park_wait(pci: *mut core::ffi::c_void) -> i32;
            fn nv_rs_runtime_gr_reset_complete(pci: *mut core::ffi::c_void, rc: i32);
            fn nv_rs_runtime_hshub_complete(pci: *mut core::ffi::c_void, rc: i32);
        }
        unsafe {
            // `nv_rs_runtime_park_wait` drops the RM API lock while parked and takes it
            // again at stop, so the caller must own it across activate, park and
            // deactivate, as the GV100 path (`ApiGuard`) and `ga10x::open` do. Without
            // it this thread exits holding the lock and the next remove deadlocks.
            let _api = ApiGuard::acquire();
            crate::rmapi_node::activate_legacy_runtime(
                pci,
                profile,
                main_ctx_size,
                vram_bytes,
                userd_eligible,
            )?;
            crate::rmapi_node::update_live_telemetry(pci, 0, None, None, None);
            nv_rs_bringup_note(pci, NOTE_LEGACY_STAGE, 3);
            let mut park_err: Option<i32> = None;
            loop {
                match nv_rs_runtime_park_wait(pci) {
                    0 => break,
                    1 => nv_rs_runtime_gr_reset_complete(pci, -95),
                    2 => crate::rmapi_node::update_live_telemetry(pci, 0, None, None, None),
                    3 => nv_rs_runtime_hshub_complete(pci, -95),
                    rc => {
                        if rc < 0 {
                            park_err = Some(rc);
                        }
                        break;
                    }
                }
            }
            let mut restore_err: Option<i32> = None;
            if profile.id.is_pascal() {
                match lease.lock_register_io() {
                    Ok(mut g) => {
                        if let Some(base) = lease.gp100_hbm_baseline() {
                            if restore_gp100_hbm_baseline(pci, &mut g, base) {
                                lease.clear_gp100_hbm_baseline();
                            } else {
                                restore_err = Some(-5);
                            }
                        }
                        if let Some(snap) = load_retained_gddr5x_baseline(pci) {
                            if nv_rs_core::gpu::gddr5x_timings::restore_baseline(&mut g, &snap)
                                .is_ok()
                            {
                                clear_retained_gddr5x_baseline(pci);
                            } else if restore_err.is_none() {
                                restore_err = Some(-5);
                            }
                        }
                        if let Ok(op) = mmu_v2_pascal::fault_intr_mmio(
                            mmu_v2_pascal::PASCAL_FAULT_QUEUE_REPLAYABLE,
                            false,
                        ) {
                            let _ = exec_legacy_mmio_ops(&mut g, &[op]);
                        }
                    }
                    Err(err) => {
                        if lease.gp100_hbm_baseline().is_some() {
                            nv_rs_bringup_note(pci, NOTE_LEGACY_HBM_LOCK_FAIL, err as u32);
                            restore_err = Some(err);
                        }
                        if load_retained_gddr5x_baseline(pci).is_some() && restore_err.is_none() {
                            restore_err = Some(err);
                        }
                    }
                }
            }
            crate::rmapi_node::deactivate_runtime(pci);
            return match restore_err.or(park_err) {
                Some(err) => Err(err),
                None => Ok(()),
            };
        }
    }

    let mut restore_err: Option<i32> = None;
    let has_gp100_hbm = lease.gp100_hbm_baseline().is_some();
    let has_gddr5x = load_retained_gddr5x_baseline(pci).is_some();
    if has_gp100_hbm || has_gddr5x {
        match unsafe { lease.lock_register_io() } {
            Ok(mut g) => {
                if let Some(base) = lease.gp100_hbm_baseline() {
                    if restore_gp100_hbm_baseline(pci, &mut g, base) {
                        lease.clear_gp100_hbm_baseline();
                    } else {
                        restore_err = Some(-5);
                    }
                }
                if let Some(snap) = load_retained_gddr5x_baseline(pci) {
                    if nv_rs_core::gpu::gddr5x_timings::restore_baseline(&mut g, &snap).is_ok() {
                        clear_retained_gddr5x_baseline(pci);
                    } else if restore_err.is_none() {
                        restore_err = Some(-5);
                    }
                }
            }
            Err(err) => {
                if has_gp100_hbm {
                    unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_HBM_LOCK_FAIL, err as u32) };
                }
                restore_err = Some(err);
            }
        }
    }

    if let Some(err) = restore_err {
        Err(err)
    } else if runtime {
        Ok(())
    } else {
        Err(-95)
    }
}

/// Resolves the effective opt-in downward VRAM ceiling (MiB) for `pci`, honoring
/// per-BDF `vram_limit_mb_map` overrides over the global `vram_limit_mb` (#174).
/// Kept `#[inline(never)]` so the 256-byte map buffer stays out of caller frames.
#[inline(never)]
pub(crate) fn effective_vram_limit_mb(pci: *mut core::ffi::c_void) -> u32 {
    let global = unsafe { nv_rs_vram_limit_mb() };
    let mut map_buf = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let map_len =
        unsafe { nv_rs_vram_limit_mb_map_copy(map_buf.as_mut_ptr().cast::<u8>(), 256) }.min(256);
    if map_len == 0 {
        return global;
    }
    let mut dom = 0u16;
    let mut bus = 0u8;
    let mut dev = 0u8;
    let mut func = 0u8;
    if unsafe { nv_rs_pci_bdf(pci, &mut dom, &mut bus, &mut dev, &mut func) } {
        let slice = unsafe { core::slice::from_raw_parts(map_buf.as_ptr().cast::<u8>(), map_len) };
        nv_rs_core::mmu::vram::effective_vram_limit_mb_for_bdf(global, slice, dom, bus, dev, func)
    } else {
        global
    }
}

enum Gp100HbmTuneOutcome {
    Unchanged,
    Tuned {
        baseline: nv_rs_core::gpu::hbm_clock::HbmCoeff,
    },
    FailedUnverified {
        baseline: nv_rs_core::gpu::hbm_clock::HbmCoeff,
    },
}

#[inline(never)]
fn restore_gp100_hbm_baseline(
    pci: *mut core::ffi::c_void,
    guard: &mut LockedGpuRegisters,
    base: nv_rs_core::gpu::hbm_clock::HbmCoeff,
) -> bool {
    let ok = nv_rs_core::gpu::hbm_clock::restore_hbm_for_profile(
        guard,
        &nv_rs_core::gpu::hbm_clock::PROFILE_GP100,
        base,
        |us| unsafe { nv_rs_os_busy_us(us) },
    );
    if !ok {
        unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_HBM_RESTORE_FAIL, base.0) };
    }
    ok
}

/// Applies opt-in GP100 (Tesla P100 / CMP 100-100) HBM2 clock override (#1, #170).
/// Kept `#[inline(never)]` so the 256-byte BDF map buffer stays out of the caller's frame.
#[inline(never)]
fn apply_opt_in_gp100_hbm(
    pci: *mut core::ffi::c_void,
    guard: &mut LockedGpuRegisters,
) -> Gp100HbmTuneOutcome {
    use nv_rs_core::gpu::hbm_clock::{
        effective_hbm_ndiv_for_bdf, set_hbm_ndiv_for_profile, HbmArch, HbmUnlockStatus,
        PROFILE_GP100,
    };
    let global_ndiv = unsafe { nv_rs_p100_hbm_ndiv() };
    let mut map_buf = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let map_len =
        unsafe { nv_rs_p100_hbm_ndiv_map_copy(map_buf.as_mut_ptr().cast::<u8>(), 256) }.min(256);
    let mut dom = 0u16;
    let mut bus = 0u8;
    let mut dev = 0u8;
    let mut func = 0u8;
    let target = if map_len > 0
        && unsafe { nv_rs_pci_bdf(pci, &mut dom, &mut bus, &mut dev, &mut func) }
    {
        let slice = unsafe { core::slice::from_raw_parts(map_buf.as_ptr().cast::<u8>(), map_len) };
        effective_hbm_ndiv_for_bdf(global_ndiv, slice, dom, bus, dev, func)
    } else if global_ndiv > u32::from(u8::MAX) {
        u8::MAX
    } else {
        global_ndiv as u8
    };
    if target == 0 {
        return Gp100HbmTuneOutcome::Unchanged;
    }
    match set_hbm_ndiv_for_profile(guard, &PROFILE_GP100, target, |us| unsafe {
        nv_rs_os_busy_us(us);
    }) {
        HbmUnlockStatus::Unlocked { from, to, lock_us } => {
            unsafe {
                nv_rs_hbm_clock_arch_log(
                    HbmArch::Gp100.log_id(),
                    PROFILE_GP100.coeff_khz(from),
                    PROFILE_GP100.coeff_khz(to),
                    u32::from(from.ndiv()),
                    u32::from(to.ndiv()),
                    lock_us,
                );
            }
            Gp100HbmTuneOutcome::Tuned { baseline: from }
        }
        HbmUnlockStatus::FailedUnverified { from } => {
            unsafe { nv_rs_bringup_note(pci, NOTE_LEGACY_HBM_RESTORE_FAIL, from.0) };
            Gp100HbmTuneOutcome::FailedUnverified { baseline: from }
        }
        _ => Gp100HbmTuneOutcome::Unchanged,
    }
}

struct RetainedGddr5xBaseline {
    bdf_key: core::sync::atomic::AtomicU64,
    boot0: core::sync::atomic::AtomicU32,
    config3: core::sync::atomic::AtomicU32,
    config4: core::sync::atomic::AtomicU32,
}

#[allow(clippy::declare_interior_mutable_const)]
const EMPTY_RETAINED_GDDR5X: RetainedGddr5xBaseline = RetainedGddr5xBaseline {
    bdf_key: core::sync::atomic::AtomicU64::new(0),
    boot0: core::sync::atomic::AtomicU32::new(0),
    config3: core::sync::atomic::AtomicU32::new(0),
    config4: core::sync::atomic::AtomicU32::new(0),
};

static RETAINED_GDDR5X_BASELINES: [RetainedGddr5xBaseline; 16] = [EMPTY_RETAINED_GDDR5X; 16];

fn gddr5x_pci_key(pci: *mut core::ffi::c_void) -> u64 {
    let mut dom = 0u16;
    let mut bus = 0u8;
    let mut dev = 0u8;
    let mut func = 0u8;
    if unsafe { nv_rs_pci_bdf(pci, &mut dom, &mut bus, &mut dev, &mut func) } {
        (1u64 << 63)
            | (u64::from(dom) << 16)
            | (u64::from(bus) << 8)
            | (u64::from(dev) << 3)
            | u64::from(func)
    } else {
        (1u64 << 62) | (pci as usize as u64)
    }
}

fn retain_gddr5x_baseline(
    pci: *mut core::ffi::c_void,
    snap: nv_rs_core::gpu::gddr5x_timings::Gddr5xTimingSnapshot,
) {
    use core::sync::atomic::Ordering;
    let key = gddr5x_pci_key(pci);
    for slot in RETAINED_GDDR5X_BASELINES.iter() {
        if slot.bdf_key.load(Ordering::Acquire) == key {
            // Preserve the original factory snapshot if already retained.
            return;
        }
    }
    for slot in RETAINED_GDDR5X_BASELINES.iter() {
        if slot
            .bdf_key
            .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            slot.boot0.store(snap.boot0, Ordering::Release);
            slot.config3.store(snap.config3, Ordering::Release);
            slot.config4.store(snap.config4, Ordering::Release);
            return;
        }
    }
}

fn load_retained_gddr5x_baseline(
    pci: *mut core::ffi::c_void,
) -> Option<nv_rs_core::gpu::gddr5x_timings::Gddr5xTimingSnapshot> {
    use core::sync::atomic::Ordering;
    let key = gddr5x_pci_key(pci);
    for slot in RETAINED_GDDR5X_BASELINES.iter() {
        if slot.bdf_key.load(Ordering::Acquire) == key {
            let boot0 = slot.boot0.load(Ordering::Acquire);
            if boot0 == 0 {
                return None;
            }
            return Some(nv_rs_core::gpu::gddr5x_timings::Gddr5xTimingSnapshot {
                boot0,
                fbio_broadcast: 0,
                timing1_refresh: 0,
                config0: 0,
                config1: 0,
                config2: 0,
                config3: slot.config3.load(Ordering::Acquire),
                config4: slot.config4.load(Ordering::Acquire),
            });
        }
    }
    None
}

fn clear_retained_gddr5x_baseline(pci: *mut core::ffi::c_void) {
    use core::sync::atomic::Ordering;
    let key = gddr5x_pci_key(pci);
    for slot in RETAINED_GDDR5X_BASELINES.iter() {
        if slot.bdf_key.load(Ordering::Acquire) == key {
            slot.boot0.store(0, Ordering::Release);
            slot.config3.store(0, Ordering::Release);
            slot.config4.store(0, Ordering::Release);
            slot.bdf_key.store(0, Ordering::Release);
            return;
        }
    }
}

enum Gddr5xApplyOutcome {
    Unchanged,
    Applied(nv_rs_core::gpu::gddr5x_timings::Gddr5xTimingSnapshot),
    RollbackFailed(nv_rs_core::gpu::gddr5x_timings::Gddr5xTimingSnapshot),
}

/// Applies opt-in Pascal GP102/GP104 GDDR5X runtime memory timings (#171).
/// Kept `#[inline(never)]` so the 256-byte BDF map buffer stays out of the caller's frame.
#[inline(never)]
fn apply_opt_in_gddr5x_timings(
    pci: *mut core::ffi::c_void,
    guard: &mut LockedGpuRegisters,
) -> Gddr5xApplyOutcome {
    use nv_rs_core::gpu::gddr5x_timings::{
        Gddr5xTimingError, Gddr5xTimingProfile, apply_profile, effective_profile_for_bdf,
    };
    let global_raw = unsafe { nv_rs_gddr5x_timing_profile() };
    let mut map_buf = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let map_len = unsafe { nv_rs_gddr5x_timing_map_copy(map_buf.as_mut_ptr().cast::<u8>(), 256) }
        .min(256);
    let mut dom = 0u16;
    let mut bus = 0u8;
    let mut dev = 0u8;
    let mut func = 0u8;
    let target = if map_len > 0
        && unsafe { nv_rs_pci_bdf(pci, &mut dom, &mut bus, &mut dev, &mut func) }
    {
        let map_slice = unsafe { core::slice::from_raw_parts(map_buf.as_ptr().cast::<u8>(), map_len) };
        effective_profile_for_bdf(global_raw, map_slice, dom, bus, dev, func)
    } else {
        Gddr5xTimingProfile::from_raw(global_raw).unwrap_or(Gddr5xTimingProfile::Stock)
    };
    if target == Gddr5xTimingProfile::Stock {
        return Gddr5xApplyOutcome::Unchanged;
    }
    match apply_profile(guard, target) {
        Ok(outcome) => {
            unsafe {
                nv_rs_gddr5x_timing_log(
                    outcome.profile.as_u32(),
                    u32::from(outcome.from_t0),
                    u32::from(outcome.to_t0),
                    u32::from(outcome.from_t1),
                    u32::from(outcome.to_t1),
                );
            }
            Gddr5xApplyOutcome::Applied(outcome.snapshot)
        }
        Err(Gddr5xTimingError::RollbackFailed { baseline }) => {
            Gddr5xApplyOutcome::RollbackFailed(baseline)
        }
        Err(_) => Gddr5xApplyOutcome::Unchanged,
    }
}

/// Resolves `(runtime_engines, bringup_level)` uniformly across GSP-RM, Maxwell/Pascal,
/// and GV100 bring-up: an explicit `bringup=N` (`N > 0`) diagnostic staging request always
/// takes precedence over the default `runtime_engines=1` runtime mode.
#[inline]
unsafe fn resolve_bringup_mode() -> (bool, u32) {
    let bringup_req = unsafe { nv_rs_bringup_level() };
    let runtime = if bringup_req > 0 {
        false
    } else {
        unsafe { nv_rs_runtime_engines() }
    };
    let level = if runtime { 9 } else { bringup_req };
    (runtime, level)
}

/// Emit an open-path trace step (note `0x4c4700f0`) when the `open_trace`
/// module parameter is enabled. Used to time the sequence between the
/// device-node open and the first legacy bring-up note.
fn open_trace_note(pci: *mut core::ffi::c_void, step: u32) {
    if unsafe { nv_rs_open_trace_enabled() } != 0 {
        unsafe { nv_rs_bringup_note(pci, 0x4c47_00f0, step) };
    }
}

/// # Safety
/// A published owner serializes device-node access against destruction of
/// the key storage. This entry runs in sleepable VFS context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nv_rs_gpu_first_open(key: *const gpu_registry::Key) -> i32 {
    unsafe {
        if key.is_null()
            || !(key as usize).is_multiple_of(core::mem::align_of::<gpu_registry::Key>())
        {
            return -22;
        }
        let result: Result<(), i32> = (|| {
            let lease = gpu_registry::acquire(key.read())?;
            open_trace_note(lease.pci_token(), 0x02);
            lease.with_open_power(|| {
                open_trace_note(lease.pci_token(), 0x03);
                // Detect architecture from (PMC_BOOT_0, PMC_BOOT_42):
                // - Turing / Ampere / Ada / Hopper / Blackwell -> GSP-RM firmware loader & live RPC session.
                // - Maxwell (GM107-GM206) / Pascal (GP100-GP108) -> pre-GSP legacy_hal bring-up & runtime.
                // - Volta (GV100) -> existing pre-GSP faithful first-open path (100% unchanged).
                let boot = lease.boot()?;
                open_trace_note(lease.pci_token(), 0x04);
                let boot_id =
                    nv_rs_core::gpu::chip_arch::BootId::from_pmc_boot(boot.boot0, boot.boot42);
                if crate::gsp_bringup::is_gsp_rm_arch(&boot_id) {
                    // A GSP-RM card has no pre-GSP stage path, and that path's entry
                    // is the only cold-open caller of the inventory, so record the
                    // read-only registers here. The inventory describes the card,
                    // not the level: `boot_gsp_rm` returns at its level-0 gate
                    // before any other read. No write is made and no GSP register
                    // state is touched. The GV100 firmware container probe stays on
                    // the pre-GSP path, where that container is the one consumed.
                    if nv_rs_hardware_inventory() {
                        log_register_inventory(&lease)?;
                    }
                    let (_runtime, level) = resolve_bringup_mode();
                    return crate::gsp_bringup::boot_gsp_rm(&lease, boot_id, level);
                }
                if boot_id.arch_family()
                    == Some(nv_rs_core::gpu::chip_arch::ArchFamily::Kepler)
                {
                    // GK208: probe/inventory only so far. Record the read-only
                    // register inventory when asked, then refuse bring-up with
                    // ENOTSUP instead of running Maxwell/Pascal register
                    // sequences whose GK208 encodings are not yet REA-verified.
                    // No register writes are made on this path.
                    if nv_rs_hardware_inventory() {
                        log_register_inventory(&lease)?;
                    }
                    // ACPI _ROM VBIOS probe (sleepable, before register lock):
                    // BAR0 PROM window reads zero on GK208; nouveau uses the
                    // ACPI image on Optimus. Read first 64 bytes, emit status
                    // plus the first four words (signature / PCIR pointer).
                    {
                        let mut rom_head = [0u8; 64];
                        let mut rom_status: u32 = 0xffff;
                        let rc = unsafe {
                            nv_rs_rom_acpi_read(
                                lease.pci_token(),
                                0,
                                rom_head.len() as u32,
                                rom_head.as_mut_ptr().cast(),
                                &mut rom_status,
                            )
                        };
                        let pci_tok = lease.pci_token();
                        unsafe {
                            nv_rs_bringup_note(
                                pci_tok,
                                NOTE_KEPLER_ROM_STATUS,
                                (rom_status & 0xffff) | ((rc as u32 & 0xffff) << 16),
                            );
                            for i in 0..4 {
                                let w = u32::from_le_bytes([
                                    rom_head[i * 4],
                                    rom_head[i * 4 + 1],
                                    rom_head[i * 4 + 2],
                                    rom_head[i * 4 + 3],
                                ]);
                                nv_rs_bringup_note(pci_tok, NOTE_KEPLER_ROM_STATUS + 1 + i as u32, w);
                            }
                            // PCIR pointer is the LE u16 at image offset 0x18.
                            let pcir = u16::from_le_bytes([rom_head[0x18], rom_head[0x19]]);
                            nv_rs_bringup_note(
                                pci_tok,
                                NOTE_KEPLER_ROM_STATUS + 5,
                                u32::from(pcir),
                            );
                        }
                        // Full image capture via chunked _ROM reads (<=4096/call),
                        // PCIR image size at pcir+0x10 in 512-byte units, then BIT
                        // locate + Perf/Memory/Init token pointers and rammap header.
                        let mut pcir_hdr = [0u8; 64];
                        let mut pcir_status: u32 = 0xffff;
                        let pcir_off = u32::from(u16::from_le_bytes([
                            rom_head[0x18],
                            rom_head[0x19],
                        ]));
                        let _ = unsafe {
                            nv_rs_rom_acpi_read(
                                lease.pci_token(),
                                pcir_off,
                                pcir_hdr.len() as u32,
                                pcir_hdr.as_mut_ptr().cast(),
                                &mut pcir_status,
                            )
                        };
                        let size_units =
                            u16::from_le_bytes([pcir_hdr[0x10], pcir_hdr[0x11]]) as usize;
                        let total = (size_units.saturating_mul(512)).min(0x80000);
                        let pci_tok = lease.pci_token();
                        unsafe {
                            nv_rs_bringup_note(pci_tok, NOTE_KEPLER_ROM_STATUS + 6, total as u32);
                        }
                        if total >= 0x1000 {
                            if let Some(mut rom_buf) =
                                crate::devinit_bringup::HeapBuf::alloc(total)
                            {
                                let mut captured = 0usize;
                                let mut read_ok = true;
                                while captured < total {
                                    let chunk = (total - captured).min(4096);
                                    let mut st: u32 = 0xffff;
                                    let dst = &mut rom_buf.as_mut_slice()[captured..captured + chunk];
                                    let rc = unsafe {
                                        nv_rs_rom_acpi_read(
                                            lease.pci_token(),
                                            captured as u32,
                                            chunk as u32,
                                            dst.as_mut_ptr().cast(),
                                            &mut st,
                                        )
                                    };
                                    if rc != 0 || st != 0 {
                                        read_ok = false;
                                        break;
                                    }
                                    captured += chunk;
                                }
                                unsafe {
                                    nv_rs_bringup_note(
                                        pci_tok,
                                        NOTE_KEPLER_ROM_STATUS + 7,
                                        captured as u32 | ((read_ok as u32) << 31),
                                    );
                                }
                                if read_ok {
                                    let data = rom_buf.as_slice();
                                    // Display tier-1: read-only DCB
                                    // enumeration (notes 0x4c470400+),
                                    // independent of BIT success below.
                                    log_kepler_dcb(pci_tok, data);
                                    // Trial233: static survey of the init
                                    // scripts for display-range writes.
                                    log_kepler_rom_disp(pci_tok, data);
                                    if let Ok(loc) =
                                        nv_rs_core::gpu::rom_bit::locate(data, 0)
                                    {
                                        unsafe {
                                            nv_rs_bringup_note(
                                                pci_tok,
                                                NOTE_KEPLER_ROM_STATUS + 8,
                                                loc.offset,
                                            );
                                        }
                                        if loc.offset != 0 {
                                            use nv_rs_core::gpu::rom_bit::BitTokenId;
                                            let perf = nv_rs_core::gpu::rom_bit::find_bit_token(
                                                data,
                                                loc.offset,
                                                BitTokenId::Perf,
                                            )
                                            .ok()
                                            .flatten();
                                            let init = nv_rs_core::gpu::rom_bit::find_bit_token(
                                                data,
                                                loc.offset,
                                                BitTokenId::Init,
                                            )
                                            .ok()
                                            .flatten();
                                            let mem = nv_rs_core::gpu::rom_bit::find_bit_token(
                                                data,
                                                loc.offset,
                                                BitTokenId::Memory,
                                            )
                                            .ok()
                                            .flatten();
                                            unsafe {
                                                nv_rs_bringup_note(
                                                    pci_tok,
                                                    NOTE_KEPLER_ROM_STATUS + 9,
                                                    perf.map(|t| t.data_ptr).unwrap_or(0),
                                                );
                                                nv_rs_bringup_note(
                                                    pci_tok,
                                                    NOTE_KEPLER_ROM_STATUS + 11,
                                                    init.map(|t| t.data_ptr).unwrap_or(0),
                                                );
                                                nv_rs_bringup_note(
                                                    pci_tok,
                                                    NOTE_KEPLER_ROM_STATUS + 12,
                                                    mem.map(|t| t.data_ptr).unwrap_or(0),
                                                );
                                            }
                                            // Init ('i') token record first four words (codes 0xa0+i):
                                            // devinit table pointers for the next stage.
                                            if let Some(init_tok) = init {
                                                let ip = init_tok.data_ptr as usize;
                                                for i in 0..4u32 {
                                                    let o = ip + (i as usize) * 4;
                                                    let w = data
                                                        .get(o..o + 4)
                                                        .map(|b| {
                                                            u32::from_le_bytes([
                                                                b[0], b[1], b[2], b[3],
                                                            ])
                                                        })
                                                        .unwrap_or(0);
                                                    unsafe {
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            0x4c47_00a0 + i,
                                                            w,
                                                        );
                                                    }
                                                }
                                            }
                                            // Init table u16 pointers (0xb0+i), script table
                                            // entries (0xc0+j), script0 head words (0xd0+j).
                                            if let Some(init_tok2) = init {
                                                let ip = init_tok2.data_ptr as usize;
                                                let rd16 = |o: usize| -> u32 {
                                                    data.get(o..o + 2)
                                                        .map(|b| {
                                                            u32::from(u16::from_le_bytes([
                                                                b[0], b[1],
                                                            ]))
                                                        })
                                                        .unwrap_or(0)
                                                };
                                                for i in 0..7u32 {
                                                    let w = rd16(ip + (i as usize) * 2);
                                                    unsafe {
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            0x4c47_00b0 + i,
                                                            w,
                                                        );
                                                    }
                                                }
                                                let script_table = rd16(ip) as usize;
                                                if script_table != 0 {
                                                    for j in 0..8u32 {
                                                        let w =
                                                            rd16(script_table + (j as usize) * 2);
                                                        unsafe {
                                                            nv_rs_bringup_note(
                                                                pci_tok,
                                                                0x4c47_00c0 + j,
                                                                w,
                                                            );
                                                        }
                                                    }
                                                    let script0 = rd16(script_table) as usize;
                                                    // Extended script0 dump (codes 0x200+i) for
                                                    // offline interpreter desync analysis.
                                                    if script0 != 0 {
                                                        for j in 0..512u32 {
                                                            let o = script0 + (j as usize) * 4;
                                                            let w = data
                                                                .get(o..o + 4)
                                                                .map(|b| {
                                                                    u32::from_le_bytes([
                                                                        b[0], b[1], b[2], b[3],
                                                                    ])
                                                                })
                                                                .unwrap_or(0);
                                                            unsafe {
                                                                nv_rs_bringup_note(
                                                                    pci_tok,
                                                                    0x4c47_0200 + j,
                                                                    w,
                                                                );
                                                            }
                                                        }
                                                    }
                                                    if script0 != 0 {
                                                        for j in 0..16u32 {
                                                            let o = script0 + (j as usize) * 4;
                                                            let w = data
                                                                .get(o..o + 4)
                                                                .map(|b| {
                                                                    u32::from_le_bytes([
                                                                        b[0], b[1], b[2], b[3],
                                                                    ])
                                                                })
                                                                .unwrap_or(0);
                                                            unsafe {
                                                                nv_rs_bringup_note(
                                                                    pci_tok,
                                                                    0x4c47_00d0 + j,
                                                                    w,
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(perf_tok) = perf {
                                                // BIT 'P' v2: rammap pointer is u32 at data+4.
                                                let p = perf_tok.data_ptr as usize;
                                                let rammap = data
                                                    .get(p + 4..p + 8)
                                                    .map(|b| {
                                                        u32::from_le_bytes([
                                                            b[0], b[1], b[2], b[3],
                                                        ])
                                                    })
                                                    .unwrap_or(0);
                                                unsafe {
                                                    nv_rs_bringup_note(
                                                        pci_tok,
                                                        NOTE_KEPLER_ROM_STATUS + 10,
                                                        rammap,
                                                    );
                                                }
                                                if rammap != 0 {
                                                    let r = rammap as usize;
                                                    let hdr = data
                                                        .get(r..r + 6)
                                                        .map(|b| {
                                                            (u32::from(b[0]) << 24)
                                                                | (u32::from(b[1]) << 16)
                                                                | (u32::from(b[2]) << 8)
                                                                | u32::from(b[3])
                                                        })
                                                        .unwrap_or(0);
                                                    let cnt_snr = data
                                                        .get(r + 4..r + 6)
                                                        .map(|b| {
                                                            (u32::from(b[0]) << 8)
                                                                | u32::from(b[1])
                                                        })
                                                        .unwrap_or(0);
                                                    unsafe {
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            NOTE_KEPLER_ROM_STATUS + 13,
                                                            hdr,
                                                        );
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            NOTE_KEPLER_ROM_STATUS + 14,
                                                            cnt_snr,
                                                        );
                                                    }
                                                    // Per-entry (min_mhz<<16 | max_mhz) and
                                                    // strap-7 sub-entry timing byte (ramcfg+1),
                                                    // codes 0x80+i / 0x90+i for i in 0..cnt.
                                                    let rbase = rammap as usize;
                                                    let (rhdr, rlen, rssz, rcnt, rsnr) = (
                                                        data[rbase + 1] as usize,
                                                        data[rbase + 2] as usize,
                                                        data[rbase + 3] as usize,
                                                        data[rbase + 4] as usize,
                                                        data[rbase + 5] as usize,
                                                    );
                                                    let stride = rlen + rsnr * rssz;
                                                    for i in 0..rcnt.min(16) {
                                                        let eoff = rbase + rhdr + i * stride;
                                                        if eoff + 4 > data.len() {
                                                            break;
                                                        }
                                                        let mn = u16::from_le_bytes([
                                                            data[eoff],
                                                            data[eoff + 1],
                                                        ]) as u32;
                                                        let mx = u16::from_le_bytes([
                                                            data[eoff + 2],
                                                            data[eoff + 3],
                                                        ]) as u32;
                                                        unsafe {
                                                            nv_rs_bringup_note(
                                                                pci_tok,
                                                                0x4c47_0080 + i as u32,
                                                                (mn << 16) | mx,
                                                            );
                                                        }
                                                        let soff = eoff + rlen + 7 * rssz;
                                                        if soff + 2 <= data.len() {
                                                            unsafe {
                                                                nv_rs_bringup_note(
                                                                    pci_tok,
                                                                    0x4c47_0090 + i as u32,
                                                                    u32::from(data[soff + 1]),
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            // Execute POST init scripts in table order
                                            // (nouveau nvbios_post), then re-probe FBPA.
                                            {
                                                let mut guard = lease.lock_register_io()?;
                                                let pci_tok = guard.pci_token();
                                                // POST scripts are one-time devinit
                                                // (nouveau nvbios_post at load).
                                                // Replaying them on every open
                                                // resets the GR domain mid-script
                                                // (PMC bit12 dropped, then the
                                                // all-ones re-enable at the second
                                                // PMC write is a reset edge that
                                                // stops a running FECS hub).
                                                use core::sync::atomic::{
                                                    AtomicBool, Ordering,
                                                };
                                                static POST_DONE: AtomicBool =
                                                    AtomicBool::new(false);
                                                let run_post =
                                                    !POST_DONE.swap(true, Ordering::SeqCst);
                                                unsafe {
                                                    nv_rs_bringup_note(
                                                        pci_tok,
                                                        0x4c47_06be,
                                                        run_post as u32,
                                                    );
                                                }
                                                if run_post {
                                                    let _ =
                                                        guard.write(0x0000_0200, 0xffff_ffff);
                                                }
                                                let strap_raw =
                                                    guard.read(0x0010_1000).unwrap_or(0);
                                                // Memory token record dump for group-count audit.
                                                if let Some(mt) = mem {
                                                    let mp = mt.data_ptr as usize;
                                                    let w0 = vbios_rd32(data, mp);
                                                    let w1 = vbios_rd32(data, mp + 4);
                                                    unsafe {
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            0x4c47_00e9,
                                                            (u32::from(mt.data_version) << 16)
                                                                | u32::from(mt.data_size),
                                                        );
                                                        nv_rs_bringup_note(pci_tok, 0x4c47_00ea, w0);
                                                        nv_rs_bringup_note(pci_tok, 0x4c47_00eb, w1);
                                                    }
                                                }
                                                let group_count = mem
                                                    .map(|t| {
                                                        let p = t.data_ptr as usize;
                                                        if t.data_version == 1 && t.data_size >= 5 {
                                                            u32::from(*data.get(p + 2).unwrap_or(&0))
                                                        } else if t.data_version == 2
                                                            && t.data_size >= 3
                                                        {
                                                            u32::from(*data.get(p).unwrap_or(&0))
                                                        } else {
                                                            0
                                                        }
                                                    })
                                                    .unwrap_or(0);
                                                unsafe {
                                                    nv_rs_bringup_note(
                                                        pci_tok,
                                                        0x4c47_00e7,
                                                        strap_raw,
                                                    );
                                                    nv_rs_bringup_note(
                                                        pci_tok,
                                                        0x4c47_00e8,
                                                        group_count,
                                                    );
                                                }
                                                if let Some(init_tok3) =
                                                    if run_post { init } else { None }
                                                {
                                                    let ib = init_tok3.data_ptr as usize;
                                                    let mut ctx = VbiosInitCtx {
                                                        script_table: vbios_rd16(data, ib),
                                                        cond_table: vbios_rd16(data, ib + 6),
                                                        macro_table: vbios_rd16(data, ib + 4),
                                                        xlat_table: vbios_rd16(data, ib + 16),
                                                        group_count,
                                                        strap: (strap_raw >> 2) & 0xf,
                                                        execute: 1,
                                                    };
                                                    let mut done_mask = 0u32;
                                                    for idx in 0..8u32 {
                                                        if ctx.script_table == 0 {
                                                            break;
                                                        }
                                                        let a = vbios_rd16(
                                                            data,
                                                            ctx.script_table as usize
                                                                + (idx as usize) * 2,
                                                        ) as usize;
                                                        if a == 0 {
                                                            break;
                                                        }
                                                        ctx.execute = 1;
                                                        match vbios_exec(
                                                            data,
                                                            a,
                                                            &mut ctx,
                                                            &mut guard,
                                                            pci_tok,
                                                            0,
                                                        ) {
                                                            Some(_) => {
                                                                done_mask |= 1 << idx;
                                                            }
                                                            None => {
                                                                unsafe {
                                                                    nv_rs_bringup_note(
                                                                        pci_tok,
                                                                        0x4c47_00e2,
                                                                        idx,
                                                                    );
                                                                }
                                                                break;
                                                            }
                                                        }
                                                    }
                                                    let unk =
                                                        vbios_rd16(data, ib + 14) as usize;
                                                    if unk != 0 {
                                                        ctx.execute = 1;
                                                        let _ = vbios_exec(
                                                            data,
                                                            unk,
                                                            &mut ctx,
                                                            &mut guard,
                                                            pci_tok,
                                                            0,
                                                        );
                                                    }
                                                    let fbpa_after =
                                                        guard.read(0x0011_020c).unwrap_or(0);
                                                    unsafe {
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            0x4c47_00e5,
                                                            done_mask,
                                                        );
                                                        nv_rs_bringup_note(
                                                            pci_tok,
                                                            0x4c47_00e6,
                                                            fbpa_after,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Read-only stage-0 diagnostics (no writes): VRAM sizing via
                    // the GM10x FBPA/`0x100ce0` path and PTOP runlist discovery.
                    // These verify which Maxwell-era offsets answer on GK208
                    // before any write sequence is attempted.
                    {
                        let mut guard = lease.lock_register_io()?;
                        let pci_tok = guard.pci_token();
                        // Enable every engine (`PMC_ENABLE = 0xffffffff`), exactly
                        // nouveau's `nv50_mc_init` (used by GK104/GK208 mc) before
                        // FBPA probing; setting PMFB alone left FBPA bus-erroring.
                        // Read back immediately for verification.
                        let pmc_before = guard.read(0x0000_0200).unwrap_or(0);
                        let _ = guard.write(0x0000_0200, 0xffff_ffff);
                        let pmc_readback = guard.read(0x0000_0200).unwrap_or(0);
                        unsafe {
                            nv_rs_bringup_note(pci_tok, NOTE_KEPLER_PMC_BEFORE, pmc_before);
                            nv_rs_bringup_note(pci_tok, NOTE_KEPLER_PMC_AFTER, pmc_readback);
                        }
                        // PFIFO PBDMA BAR1-snoop init (nouveau gk104_fifo_init_pbdmas):
                        // mask 0x2a04 with 0xbfffffff. Without it PFIFO bind fails
                        // with BIND_ERROR SNOOP_WITHOUT_BAR1 (0x252c=2).
                        {
                            let pbdma_before = guard.read(0x0000_2a04).unwrap_or(0);
                            let _ = guard.write(0x0000_2a04, pbdma_before | 0xbfff_ffff);
                            let pbdma_after = guard.read(0x0000_2a04).unwrap_or(0);
                            unsafe {
                                nv_rs_bringup_note(pci_tok, 0x4c47_00f9, pbdma_before);
                                nv_rs_bringup_note(pci_tok, 0x4c47_00fa, pbdma_after);
                            }
                        }
                        // FBPA window may need clock ramp time after all-on; poll
                        // up to ~100 ms for a non-badf FBPA_CSTATUS readback.
                        let mut fbpa_retry_val = 0u32;
                        let mut fbpa_attempts = 0u32;
                        for _ in 0..10 {
                            fbpa_attempts += 1;
                            fbpa_retry_val = guard.read(0x0011_020c).unwrap_or(0);
                            if fbpa_retry_val & 0xffff_0000 != 0xbadf_0000 {
                                break;
                            }
                            unsafe { nv_rs_os_busy_us(10_000) };
                        }
                        unsafe {
                            nv_rs_bringup_note(pci_tok, 0x4c47_0019, fbpa_retry_val);
                            nv_rs_bringup_note(pci_tok, 0x4c47_001a, fbpa_attempts);
                        }
                        // Scan PFB/FBPA windows for any offset that answers on GK208
                        // (codes 0x30+i: 0x110000+i*0x100 for i<16, then 0x100000+(i-16)*0x100).
                        for i in 0..32u32 {
                            let reg = if i < 16 {
                                0x0011_0000 + i * 0x100
                            } else {
                                0x0010_0000 + (i - 16) * 0x100
                            };
                            let raw = guard.read(reg).unwrap_or(0);
                            if raw & 0xffff_0000 != 0xbadf_0000 {
                                unsafe {
                                    nv_rs_bringup_note(pci_tok, 0x4c47_0030 + i, raw);
                                }
                            }
                        }
                        // PROM window probe (BAR0 0x300000): VBIOS signature and
                        // PCI header fields, read-only. Codes 0x50+i for
                        // offsets 0x300000+i*4, i<8.
                        for i in 0..8u32 {
                            let raw = guard.read(0x0030_0000 + i * 4).unwrap_or(0xbadf_0000);
                            unsafe {
                                nv_rs_bringup_note(pci_tok, 0x4c47_0050 + i, raw);
                            }
                        }
                        // RAM strap register (nouveau nvbios_ramcfg_strap: 0x101000 bits[5:2]).
                        let strap_raw = guard.read(0x0010_1000).unwrap_or(0xbadf_0000);
                        unsafe {
                            nv_rs_bringup_note(pci_tok, 0x4c47_0070, strap_raw);
                            nv_rs_bringup_note(pci_tok, 0x4c47_0071, (strap_raw >> 2) & 0xf);
                        }
                        let vram = nv_rs_core::mmu::vram::read_vram_bytes_for_family(
                            nv_rs_core::gpu::chip_arch::ArchFamily::Kepler,
                            |reg| guard.read(reg).ok(),
                        );
                        let ptop = nv_rs_core::gpu::legacy_hal::pre_gsp_boot::parse_ptop_device_info(
                            |reg| guard.read(reg).ok(),
                        );
                        unsafe {
                            nv_rs_bringup_note(
                                pci_tok,
                                NOTE_KEPLER_VRAM,
                                vram.unwrap_or(0) as u32,
                            );
                            nv_rs_bringup_note(
                                pci_tok,
                                NOTE_KEPLER_PTOP_ENTRIES,
                                ptop.entries_scanned,
                            );
                            nv_rs_bringup_note(
                                pci_tok,
                                NOTE_KEPLER_PTOP_RUNLISTS,
                                (ptop.gr_runlist << 16) | ptop.ce_runlist,
                            );
                            for (idx, reg) in [0x0002_2438u32, 0x0002_243c, 0x0002_1c14, 0x0011_020c]
                                .iter()
                                .enumerate()
                            {
                                let raw = guard.read(*reg).unwrap_or(0xbadf_0000 | idx as u32);
                                nv_rs_bringup_note(
                                    pci_tok,
                                    NOTE_KEPLER_FBPA + idx as u32,
                                    raw,
                                );
                            }
                            // [0]=0x22554 FBP_DIS_MASK [1]=0x22458 NUM_FBPAS_PER_FBP
                            // [2]=0x110000 [3]=0x110204 [4]=0x110210 [5]=0x100ce0
                            // [6]=0x100c80 MMU_CTRL [7]=0x111020c FBPA1_CSTATUS
                            for (idx, reg) in [
                                0x0002_2554u32,
                                0x0002_2458,
                                0x0011_0000,
                                0x0011_0204,
                                0x0011_0210,
                                0x0010_0ce0,
                                0x0010_0c80,
                                0x0011_120c,
                            ]
                            .iter()
                            .enumerate()
                            {
                                let raw = guard.read(*reg).unwrap_or(0xbadf_0000);
                                nv_rs_bringup_note(pci_tok, NOTE_KEPLER_RAW2 + idx as u32, raw);
                            }
                        }
                    }
                    // Fall through: GK208 legacy profile (hal 22) now resolves
                    // in profile_for_pmc_boot below and enters the pre-GSP
                    // bring-up stages, which fail closed per-stage on GK208
                    // until each stage is verified on hardware.
                }
                if let Some(legacy_profile) =
                    nv_rs_core::gpu::legacy_hal::chip::profile_for_pmc_boot(boot.boot0, boot.boot42)
                {
                    open_trace_note(lease.pci_token(), 0x05);
                    let (runtime, level) = resolve_bringup_mode();
                    return boot_maxwell_pascal_pre_gsp(&lease, legacy_profile, level, runtime);
                }
                let (pci_token, _irq) = {
                    let mut guard = lease.lock_register_io()?;
                    let pci_token = guard.pci_token();
                    device_software::admit_cold_irq(&lease, &mut guard)?;
                    let irq = ColdRegistration::register(&mut guard)?;
                    #[cfg(nv_rs_edu_guest)]
                    if vm_verify_open_irq(guard.pci_token(), irq.mode()) != 0 {
                        return Err(-5);
                    }
                    (pci_token, irq)
                };
                #[cfg(not(nv_rs_edu_guest))]
                struct ColdIrqPublish(*mut core::ffi::c_void);
                #[cfg(not(nv_rs_edu_guest))]
                impl Drop for ColdIrqPublish {
                    fn drop(&mut self) {
                        crate::rmapi_engine::set_cold_irq_handle(self.0, core::ptr::null_mut());
                    }
                }
                #[cfg(not(nv_rs_edu_guest))]
                crate::rmapi_engine::set_cold_irq_handle(pci_token, _irq.raw_ptr());
                #[cfg(not(nv_rs_edu_guest))]
                let _irq_pub = ColdIrqPublish(pci_token);
                runtime_threads::with(|registry| {
                    let mut services = ThreadServices::new(UnavailableDiagnostics);
                    let mut current = registry
                        .enter(
                            nv_rs_core::gpu::thread_timeout::NODE_DEVICE_INIT,
                            nv_rs_gpu_first_open as *const () as u64,
                            &mut services,
                        )
                        .map_err(status_errno)?
                        .ok_or(-95)?;
                    let _api = ApiGuard::acquire();
                    let mut guard = lease.lock_register_io()?;
                    #[cfg(nv_rs_edu_guest)]
                    let prepared = device_software::prepare_edu(&lease, &mut guard);
                    #[cfg(not(nv_rs_edu_guest))]
                    let prepared = device_software::prepare(&lease, &mut guard);
                    prepared.map_err(|error| error.kernel)?;
                    configure_timeout_with(&lease, &mut guard, |owner, view| {
                        if !core::ptr::eq(owner, current.registry()) {
                            return Err(-19);
                        }
                        initialize_timeout(view, &mut current, &mut services)
                    })?;
                    drop(guard);
                    let inventory = nv_rs_hardware_inventory();
                    let (runtime, level) = resolve_bringup_mode();
                    run_first_open_stages(&lease, inventory, runtime, level)
                })?
            })?
        })();
        result.map_or_else(|error| error, |()| 0)
    }
}

/// The PMU readiness wrappers below are the native-codegen audit's targets (`codegen_audit.rs`,
/// `tools/check_native_codegen.py`): the module itself does not call them.
#[cfg(feature = "codegen_audit")]
#[derive(Debug)]
#[allow(
    dead_code,
    reason = "the payloads are the cause, kept for `Debug`; the audit only compiles the wrappers"
)]
pub(crate) enum PmuWaitError {
    Device(device_software::Error),
    TimeoutAssociation(timeout_runtime::Error),
    Service(NvStatus),
}

/// Drive PMU readiness with the actual timeout record for this locked GPU.
/// # Safety
/// The caller owns the startup phase, same-GPU PMU lifecycle, IRQ dispatcher
/// and any firmware storage. Providers must not reacquire the operation lock.
#[cfg(feature = "codegen_audit")]
pub(crate) unsafe fn wait_pmu_ready(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    services: &mut dyn pmu_wait::Services,
    io: &mut dyn timeout::Io,
    mode: pmu_wait::Mode,
) -> Result<ExecutedStatus, PmuWaitError> {
    unsafe {
        let data = pmu_timeout_data(lease, guard)?;
        pmu_wait::wait(services, io, &data, mode).map_err(PmuWaitError::Service)
    }
}

#[cfg(feature = "codegen_audit")]
unsafe fn pmu_timeout_data(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
) -> Result<timeout::Data, PmuWaitError> {
    unsafe {
        device_software::with(lease, guard, |mut view| {
            view.with_timeout_data(|data| timeout::Data {
                default_us: data.default_us,
                default_flags: data.default_flags,
                gpu: data.gpu,
            })
        })
        .map_err(PmuWaitError::Device)?
        .map_err(PmuWaitError::TimeoutAssociation)
    }
}

/// # Safety
/// The supplied startup owns the serialized services for this GPU for the
/// duration of the wait. Its callbacks must not reacquire the GPU operation lock.
#[cfg(feature = "codegen_audit")]
pub(crate) unsafe fn wait_pmu_startup<O: PmuStartupOwner + ?Sized>(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    startup: &mut PmuStartup<'_, '_, '_, O>,
    io: &mut dyn timeout::Io,
    mode: pmu_wait::Mode,
) -> Result<ExecutedStatus, PmuWaitError> {
    unsafe {
        if !lease.matches_pci(startup.pci_token()) {
            return Err(PmuWaitError::Service(NvStatus(0x40)));
        }
        wait_pmu_ready(lease, guard, startup, io, mode)
    }
}

/// # Safety
/// Same GPU and serialization contract as the startup wait. The completion
/// receiver must remain valid if the command remains in flight after an error.
#[cfg(feature = "codegen_audit")]
pub(crate) unsafe fn submit_pmu_sync<O: PmuStartupOwner + ?Sized>(
    lease: &GpuLease,
    guard: &mut LockedGpuRegisters,
    startup: &mut PmuStartup<'_, '_, '_, O>,
    io: &mut dyn timeout::Io,
    request: pmu_sequence::Request<'_>,
    timeout_us: u32,
    flags: u32,
) -> Result<Result<pmu_sequence::Submitted, pmu_sequence::Error>, PmuWaitError> {
    unsafe {
        if !lease.matches_pci(startup.pci_token()) {
            return Err(PmuWaitError::Service(NvStatus(0x40)));
        }
        let data = pmu_timeout_data(lease, guard)?;
        let mut deadline =
            timeout::Token::start(io, &data, timeout_us, flags).map_err(PmuWaitError::Service)?;
        Ok(startup.submit_sync(io, &data, &mut deadline, request))
    }
}

/// Note codes for PM suspend/resume hardware health checks.
const NOTE_PM_ALIVE: u32 = 0x504d_0001;
const NOTE_PM_LOST: u32 = 0x504d_00ee;

/// Validate `PMC_BOOT_0` readback against the probed GPU identity.
/// Mirrors 580.178.04 `nv_check_gpu_state` (`nv.c:4336-4341`): `0xffff_ffff`
/// or a mismatched `PMC_BOOT_0` reports `-ENODEV` (`NV_ERR_GPU_IS_LOST`).
pub const fn verify_boot0_alive(expected_boot0: u32, observed_boot0: u32) -> Result<(), i32> {
    if observed_boot0 == u32::MAX || observed_boot0 == 0 || observed_boot0 != expected_boot0 {
        Err(-19)
    } else {
        Ok(())
    }
}

/// Verify BAR0 `PMC_BOOT_0` is reachable and matches the probed chip across
/// S3/S4 suspend/resume and RTD3 runtime resume.
/// # Safety
/// `storage` is a live `KernelGpu` owned by the PCI driver.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nv_rs_gpu_pm_verify_alive(storage: *mut crate::gpu::KernelGpu) -> i32 {
    unsafe {
        let lease = match GpuLease::acquire_pinned(storage) {
            Ok(lease) => lease,
            Err(err) => return err,
        };
        let expected = match lease.boot() {
            Ok(boot) => boot.boot0,
            Err(err) => return err,
        };
        let mut guard = match lease.lock_register_io() {
            Ok(guard) => guard,
            Err(err) => return err,
        };
        let observed = match guard.read(0x0000_0000) {
            Ok(val) => val,
            Err(err) => return err,
        };
        match verify_boot0_alive(expected, observed) {
            Ok(()) => {
                // Check NV_PBUS_VBIOS_SCRATCH(4) (0x1410) bit 6 (devinit completed) on resume
                // so cold-POSTed GPUs after D3cold/S3 are flagged for full re-init.
                let vbios_scratch = guard.read(0x0000_1410).unwrap_or(0);
                let devinit_done = (vbios_scratch & (1 << 6)) != 0;
                nv_rs_bringup_note(
                    guard.pci_token(),
                    NOTE_PM_ALIVE,
                    if devinit_done { observed } else { observed | 1 },
                );
                0
            }
            Err(err) => {
                nv_rs_bringup_note(guard.pci_token(), NOTE_PM_LOST, observed);
                err
            }
        }
    }
}

#[cfg(test)]
mod pm_verify_tests {
    use super::verify_boot0_alive;

    #[test]
    fn boot0_alive_accepts_exact_match_and_rejects_lost_gpu() {
        const GV100_BOOT0: u32 = 0x1400_00a1;
        assert_eq!(verify_boot0_alive(GV100_BOOT0, GV100_BOOT0), Ok(()));
        assert_eq!(verify_boot0_alive(GV100_BOOT0, u32::MAX), Err(-19));
        assert_eq!(verify_boot0_alive(GV100_BOOT0, 0), Err(-19));
        assert_eq!(verify_boot0_alive(GV100_BOOT0, 0x1680_00a1), Err(-19));
    }
}
