//! Further verified GV100 stage bodies behind the engine set, on top of
//! `engine_bodies::FirstEngines`. Each is an existing function called
//! unchanged, or a constant leaf read at instruction level.
//!
//! | class | slot | original | Rust |
//! |---|---|---|---|
//! | OBJTMR | PreInitLocked | `_nv059666rm` | `timer_pre_init_locked`: 0 when OBJTMR+24e is clear |
//! | OBJTMR | InitUnlocked | `_nv059664rm` | `timer_init_unlocked`: one callee, its status |
//! | OBJTMR | Load | `_nv059665rm` | `timer::load::state_load` over the constructed (empty) event lists |
//! | OBJHSHUBMANAGER | InitLocked | `_nv035792rm` | constant 0 |
//! | VirtMemAllocator | PostLoad | `_nv026119rm` | constant 0 |
//! | OBJSEC2 | PostLoad | `_nv055934rm` | constant 0 |
//! | KernelFifo | Load | `_nv040425rm` (HAL +100) | constant 0 |
//! | OBJDPAUX | Load | `_nv026431rm` (HAL +328) | constant 0 |
//!
//! The five constants are `xor eax, eax; ret` (REA Ghidra listings,
//! evidence `ev_cb1798b4…`, `ev_d3b6afc7…`, `ev_efd37ea5…`, `ev_1f61d305…`,
//! `ev_771bea75…`). `_nv059665rm` reads OBJTMR+250 and +258 first and
//! returns 0 without a call when both are null (REA listing, evidence
//! `ev_7f701d46…`: `cmp qword [rsi+250], 0`, `mov rbx, [rsi+258]`, `jz` to
//! the `test rbx, rbx` that ends the walk).
//!
//! `_nv059666rm` (REA listing, evidence `ev_6218dec7…`) returns 0 at once
//! when byte OBJTMR+24e is zero, which it is on a GV100. With the byte set
//! it does what InitLocked does behind its own gate (busy word, the time
//! programming at OBJTMR+190 unless GPU+998 with GPU+69e4 = 4 or GPU+e01);
//! no oracle case reaches that branch, so it is answered with an outer
//! `Err`. `_nv059664rm` (evidence `ev_fb2533d4…`) is one call,
//! `_nv006684rm(OBJTMR+2520, OBJTMR, 0, OBJTMR, 0, _nv016382rm, 0)`, whose
//! result it returns: the creation of the timer's own event, a service of
//! the platform (`TimerServices`).
//!
//! OBJTMR Load is connected for that state only. With an event queued it
//! re-arms the alarm, enables the callback interrupt and restarts the OS
//! timers; the owner of those events (the scheduling callers and the OS
//! timer handles) is not behind the engine set, so a non-empty list is
//! answered with an outer `Err` like any other missing body. On a physical
//! first open an alarm is queued by then (transcript lines 139250-139259).
//!
//! Oracle: tools/check_gpu_engine_live_binary.py runs these eight and the
//! fifteen bodies of `engine_bodies` as original code inside the original
//! passes over the constructed GPU; `tests` replays every register access,
//! callee, state change and status against the Rust dispatcher.
use super::{
    bringup::ExecutedStatus,
    engine_bodies::{FirstEngines, Platform, Presence, OBJTMR},
    engine_construct::TimerLists,
    engine_set::{Bodies, Callback, Slot},
    timer::{interrupt::Kind, load},
};
use core::num::{NonZeroU32, NonZeroU64};
use nv_rs_abi::NvStatus;

pub const CLOCK_MANAGER: u32 = 0xbc_add3;
pub const FAN: u32 = 0xad_d018;
pub const GCX: u32 = 0x45_07c4;
pub const GRAPHICS: u32 = 0xd3_34df;
pub const GRAPHICS_MANAGER: u32 = 0x2f_465a;
pub const HSHUB: u32 = 0x5b_3331;
pub const KERNEL_BIF: u32 = 0xdb_e523;
pub const KERNEL_BUS: u32 = 0xd2_ac57;
pub const KERNEL_CE: u32 = 0x24_2aca;
pub const KERNEL_FIFO: u32 = 0xf3_e155;
pub const KERNEL_GMMU: u32 = 0x29_362f;
pub const KERNEL_GRAPHICS: u32 = 0xea_3fa9;
pub const KERNEL_HWPM: u32 = 0xc8_c00f;
pub const KERNEL_MEMORY_SYSTEM: u32 = 0x7f_aff1;
pub const KERNEL_MIG_MANAGER: u32 = 0x01_c1bf;
pub const KERNEL_NVLINK: u32 = 0xce_6818;
pub const KERNEL_PERF: u32 = 0xc5_3a57;
pub const KERNEL_PMU: u32 = 0xab_9d7d;
pub const LPWR: u32 = 0x11_2230;
pub const MEMORY_MANAGER: u32 = 0x22_ad47;
pub const MEMORY_SYSTEM: u32 = 0x17_4e21;
pub const MIG_MANAGER: u32 = 0xfd_75d0;
pub const NV_DEBUG_DUMP: u32 = 0x7e_80a2;
pub const NVLINK: u32 = 0x79_0a3c;
pub const OBJBIF: u32 = 0xd1_c956;
pub const OBJACR: u32 = 0xdb_32a1;
pub const OBJBSP: u32 = 0x8f_99e1;
pub const OBJCE: u32 = 0x79_3ceb;
pub const OBJCIPHER: u32 = 0x8d_d911;
pub const OBJDPAUX: u32 = 0xfd_2ab9;
pub const OBJFBFLCN: u32 = 0x8a_20bf;
pub const OBJFIFO: u32 = 0xb0_2365;
pub const OBJGMMU: u32 = 0xd7_a41d;
pub const OBJHDACODEC: u32 = 0xa5_76e2;
pub const OBJHSHUBMANAGER: u32 = 0xbb_32b9;
pub const OBJHWPM: u32 = 0x97_e43b;
pub const OBJINFOROM: u32 = 0x0e_1639;
pub const OBJLSFM: u32 = 0x9a_25e4;
pub const OBJMSENC: u32 = 0xe9_7b6c;
pub const OBJUVM: u32 = 0xf9_a17d;
pub const OBJVBIOS: u32 = 0x5d_c772;
pub const OBJVOLT: u32 = 0xa6_8120;
pub const PERF: u32 = 0xed_0b65;
pub const PMGR: u32 = 0x89_4574;
pub const PMU: u32 = 0xf3_d722;
pub const THERM: u32 = 0x6c_1e56;
pub const VIRT_MEM_ALLOCATOR: u32 = 0x89_9e48;
pub const OBJSEC2: u32 = 0x28_c408;

/// What the OBJTMR / VirtMemAllocator bodies of this module call.
pub trait TimerServices {
    /// `_nv006684rm(OBJTMR+2520, OBJTMR, 0, OBJTMR, 0, _nv016382rm, 0)`: the
    /// executed status.
    fn nv006684_event_2520(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `GPU+0x1e90` (`KernelBif`) -> `_nv039138rm`: `None` if `KernelBif` is absent,
    /// else `if kbif+0x334 == 0 { kbif+0x344 & 0xffff } else { kbif+0x344 }`.
    fn kbif_bus_type(&mut self) -> Result<Option<u32>, NvStatus>;
    /// Whether `Lpwr+0x11c0` (`GPU+0x22c8 + 0x11c0`) is non-null (`_nv043154rm`).
    fn lpwr_11c0_present(&mut self) -> Result<bool, NvStatus>;
    /// Calls `(**(code **)(*(long *)(lpwr + 0x11c0) + 0xb0))()` (`_nv042964rm` on GV100).
    fn lpwr_11c0_call_b0(&mut self) -> Result<(), NvStatus>;
    /// `KernelPerf+0x100` HAL call (`_nv042117rm` on GV100) for `_nv042120rm` / `_nv042121rm`.
    fn kperf_call_100(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// Whether `SYS+0x220` (`_nv029075rm + 0x220`) is non-null.
    fn sys_220_present(&mut self) -> Result<bool, NvStatus>;
    /// `_nv051131rm()` called by `KernelPerf InitLocked` (`_nv042120rm`).
    fn kperf_nv051131(&mut self) -> Result<(), NvStatus>;
    /// `GPU+0x94d == 0` check and `_nv051132rm()` called by `KernelPerf Load` (`_nv042121rm`).
    fn kperf_nv051132_if_enabled(&mut self) -> Result<(), NvStatus>;
    /// `OBJGMMU+0x2b0` HAL call (`_nv029430rm` on GV100) when `gpu == _nv031426rm()`.
    fn gmmu_post_load_2b0(&mut self) -> Result<(), NvStatus>;
    /// `OBJBIF+0x7e8` HAL call (`_nv017202rm` on GV100) for `_nv017796rm`.
    fn bif_pre_init_7e8(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `_nv051535rm`, `_nv036736rm`, `_nv036741rm` sequence for `Pmgr PreInitLocked` (`_nv051784rm`).
    fn pmgr_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `_nv053858rm` + `_nv046906rm` for `NvDebugDump InitLocked` (`_nv046909rm`).
    fn nvd_init_locked_calls(&mut self) -> Result<(), NvStatus>;
    /// `MemoryManager+0x1e8` (`_nv043876rm`), optional `+0x148` when `(flags & 0x21) == 1`,
    /// and `_nv043864rm` for `MemoryManager Load` (`_nv044121rm`).
    fn memmgr_load_calls(&mut self, flags: u32) -> Result<(), NvStatus>;
    /// `OBJGMMU+0x2d0(gpu, gmmu, 0xff)` (`_nv029571rm`) for `Nvlink PostLoad` (`_nv047700rm`).
    fn nvlink_post_load_gmmu_2d0(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJVBIOS+0x1e8` (`_nv059948rm`) and conditional `_nv059951rm` for `_nv060193rm`.
    fn vbios_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelMemorySystem+0x168` (`_nv041665rm`) for `KernelMemorySystem PreLoad` (`_nv041692rm`).
    fn kmemsys_pre_load_168(&mut self) -> Result<(), NvStatus>;
    /// `KernelMemorySystem PreInitLocked` (`_nv041691rm`): `_nv052687rm(0x28)` stored at `+0x290`,
    /// then `KernelMemorySystem+0x178` (`_nv041632rm`).
    fn kmemsys_pre_init_locked_calls(
        &mut self,
        kmemsys_290: &mut u32,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `_nv051365rm` (and conditional `_nv042815rm`) for `Lpwr Load` (`_nv043151rm`).
    fn lpwr_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `_nv027320rm` + `_nv053004rm` for `OBJFBFLCN PostLoad` (`_nv027312rm`).
    fn fbflcn_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelBif+0x1c0` (`_nv039181rm`) for `KernelBif PostLoad` (`_nv039254rm`).
    fn kbif_post_load_1c0(&mut self) -> Result<(), NvStatus>;
    /// `_nv041842rm(gpu, kmig)` for `MIGManager InitLocked` (`_nv046207rm`).
    fn mig_init_locked_calls(&mut self) -> Result<(), NvStatus>;
    /// `KernelBif Load` (`_nv039252rm`): `+0x140`, `+0x1a0`, `_nv039092rm`, `+0x108`,
    /// `+0x118`, and `_nv049813rm`.
    fn kbif_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `Fan Load` (`_nv027165rm`) on passive SXM2 GV100: logs `_nv047869rm` when fan mask is 0.
    fn fan_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `KernelMIGManager+0x150` (`_nv041814rm`) for `KernelMIGManager InitLocked` (`_nv041881rm`).
    fn kmig_init_locked_150(&mut self) -> Result<(), NvStatus>;
    /// `_nv030875rm()` for `KernelCE InitLocked` (`_nv039835rm`).
    fn kce_init_locked_calls(&mut self) -> Result<(), NvStatus>;
    /// `_nv027520rm`, `_nv030608rm`, `_nv040200rm` for `KernelGraphics Load` (`_nv041067rm`).
    fn kgr_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJCE InitUnlocked` (`_nv019107rm`): `_nv053817rm` x2, `_nv018857rm`,
    /// `_nv019166rm`, `_nv019282rm`, `_nv019141rm`.
    fn objce_init_unlocked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJCIPHER PreInitUnlocked` (`_nv019420rm`): `_nv054301rm`, `_nv019415rm`.
    fn objcipher_pre_init_unlocked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Hshub InitLocked` (`_nv035860rm`): `_nv035779rm`, `+0x108`, `+0x110`,
    /// `_nv035645rm`, `_nv041838rm`.
    fn hshub_init_locked_calls(&mut self) -> Result<(), NvStatus>;
    /// `MemorySystem InitUnlocked` (`_nv045883rm`): `_nv000182rm`, `_nv047868rm`, `_nv000234rm`.
    fn memsys_init_unlocked_calls(&mut self) -> Result<(), NvStatus>;
    /// `OBJFBFLCN InitUnlocked` (`_nv027308rm`): `_nv052999rm` x2, `+0x190`, `_nv028797rm`.
    fn fbflcn_init_unlocked_calls(&mut self) -> Result<(), NvStatus>;
    /// `OBJMSENC InitUnlocked` (`_nv046438rm`): `_nv053817rm` x2, `_nv019166rm`,
    /// `+0x68`, `+0x80`, `_nv019282rm`, `_nv019141rm`, `_nv028797rm`.
    fn msenc_init_unlocked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJSEC2 InitUnlocked` (`_nv055926rm`): `_nv053817rm` x2, `_nv028639rm`,
    /// `_nv028658rm`, `_nv028797rm`.
    fn sec2_init_unlocked_calls(&mut self) -> Result<(), NvStatus>;
    /// `GCX PreLoad` (`_nv029252rm`): `GCX+0x1c0` (`_nv029254rm`).
    fn gcx_pre_load_1c0(&mut self) -> Result<(), NvStatus>;
    /// `Hshub Load` (`_nv035861rm`): `_nv035779rm()`.
    fn hshub_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `KernelBus Load` (`_nv039596rm`): `KernelBus+0x3a8` (`_nv039312rm`).
    fn kbus_load_3a8(&mut self) -> Result<(), NvStatus>;
    /// `OBJMSENC Load` (`_nv046443rm`): `_nv030195rm`, `_nv028572rm`, `+0x2b8` (`_nv046424rm`).
    fn msenc_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `GraphicsManager PostLoad` (`_nv034083rm`): `MIGManager+0x160` (`_nv046151rm`),
    /// `GraphicsManager+0x280` (`_nv034085rm`).
    fn gmgr_post_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `Nvlink PreInitLocked` (`_nv047702rm`): tail-calls `_nv047612rm()`.
    fn nvlink_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJBSP InitUnlocked` (`_nv018407rm`): `_nv053817rm` x2, `_nv019166rm`,
    /// `+0x60`, `+0x78`, `_nv019282rm`, `_nv019141rm`, `_nv028797rm`.
    fn objbsp_init_unlocked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJCE PreLoad` (`_nv019113rm`): `_nv019105rm` (sets `+0x489` when non-zero),
    /// `_nv037825rm`, optional `GPU+0x5c8` + `_nv030976rm`, and `OBJCE+0x398` (`_nv019112rm`).
    fn objce_pre_load_calls(
        &mut self,
        ce_489: &mut u8,
        ce_485: &mut u8,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJHDACODEC Load` (`_nv034708rm`): writes `0x10ecc0 = 0xffffffff` via `_nv003747rm`.
    fn hdacodec_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `KernelBus PreInitLocked` (`_nv039599rm`): `+0x100`, `_nv039376rm`, `_nv039375rm`, `_nv039334rm`.
    fn kbus_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJLSFM PreInitLocked` (`_nv043239rm`): `_nv030951rm`.
    fn lsfm_pre_init_locked_calls(&mut self) -> Result<(), NvStatus>;
    /// `OBJACR InitLocked` (`_nv016955rm`): `_nv030951rm`, 3 registry reads,
    /// `_nv016940rm`, `_nv016953rm`, `_nv016937rm`.
    fn acr_init_locked_calls(&mut self) -> Result<(), NvStatus>;
    /// `KernelFifo InitLocked` (`_nv040424rm`): `+0x160`, `_nv040227rm`, `_nv042153rm`,
    /// `+0x248`, `_nv052691rm`, `_nv043257rm`.
    fn kfifo_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJGMMU Load` (`_nv029563rm`): 5 HAL calls, `_nv029597rm`, 2 HAL calls.
    fn gmmu_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `OBJBSP Load` (`_nv018410rm`): `_nv028572rm`, `OBJCIPHER+0x198`, increments `+0x448`, `+0x1e0`.
    fn objbsp_load_calls(&mut self, bsp_448: &mut u32) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJHWPM Load` (`_nv036574rm`): `OBJHWPM+0x100`, `GPU+0x5c8`, increments `+0x82c`.
    fn objhwpm_load_calls(&mut self, hwpm_82c: &mut u32) -> Result<ExecutedStatus, NvStatus>;
    /// `Lpwr PostLoad` (`_nv043152rm`): `_nv042890rm`, `_nv019317rm`, `_nv014048rm`,
    /// `_nv043010rm`, `_nv042890rm`.
    fn lpwr_post_load_calls(&mut self) -> Result<(), NvStatus>;
    /// `Graphics PreInitLocked` (`_nv033667rm`): sets `GraphicsManager+0x650 |= 2`,
    /// calls `_nv041838rm`, `_nv031779rm` x2, `_nv031723rm`, `_nv031724rm`,
    /// `Graphics+0xd10`, `Graphics+0x1348`, `_nv033505rm`, `_nv041838rm`.
    fn graphics_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `ClockManager InitUnlocked` (`_nv021153rm`).
    fn clk_init_unlocked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `ClockManager InitLocked` (`_nv021152rm`).
    fn clk_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Pmgr InitLocked` (`_nv051782rm`).
    fn pmgr_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Therm InitLocked` (`_nv059396rm`): sets `Therm+0x708e = 1` and initializes thermal sensors/policies.
    fn therm_init_locked_calls(&mut self, therm_708e: &mut u8) -> Result<ExecutedStatus, NvStatus>;
    /// `MemorySystem PreInitUnlocked` (`_nv045897rm`).
    fn memsys_pre_init_unlocked_calls(
        &mut self,
        memsys_8cb5: &mut u8,
        memsys_8bfc: &mut u32,
        memsys_8c11: &mut u8,
        memsys_8c15: &mut u8,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `MemorySystem PreInitLocked` (`_nv045895rm`).
    fn memsys_pre_init_locked_calls(
        &mut self,
        memsys_13e8: &mut u64,
        memsys_3f58: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `MemorySystem PostLoad` (`_nv045894rm`).
    fn memsys_post_load_calls(&mut self, memsys_8c48: &mut u8) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJCE PreInitLocked` (`_nv019109rm`): calls `OBJCE+0x250` (`_nv019098rm`).
    fn objce_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `GraphicsManager InitLocked` (`_nv034082rm`).
    fn gmgr_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Fan InitLocked` (`_nv027162rm`).
    fn fan_init_locked_calls(
        &mut self,
        fan_14c: &mut u32,
        fan_154: &mut u32,
        fan_178: &mut [u32; 6],
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `Lpwr PreLoad` (`_nv043155rm`).
    fn lpwr_pre_load_calls(&mut self, lpwr_1208: &mut u64) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJINFOROM Load` (`_nv037346rm`).
    fn inforom_load_calls(&mut self, inforom_1f80: &mut u8) -> Result<ExecutedStatus, NvStatus>;
    /// `Perf PostLoad` (`_nv050988rm`): calls `_nv050734rm`.
    fn perf_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelGraphics InitLocked` (`_nv041066rm`): `_nv030463rm` + `_nv052687rm(0x60)`.
    fn kgr_init_locked_calls(&mut self, kgr_1e0: &mut u64) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJBSP InitLocked` (`_nv018405rm`): allocates 8B caps, queries 6 fuses + HAL caps.
    fn objbsp_init_locked_calls(
        &mut self,
        objbsp_4b8: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJMSENC InitLocked` (`_nv046437rm`): allocates 5B caps, queries 2 fuses.
    fn objmsenc_init_locked_calls(
        &mut self,
        objmsenc_308: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelCE Load` (`_nv039837rm`): queries CE mapping, initializes GRCE/LCE state.
    fn kce_load_calls(
        &mut self,
        kce0_24c: &mut u8,
        kce0_238: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJUVM InitUnlocked` (`_nv059806rm`): resolves RM client, allocates UVM buffer table.
    fn objuvm_init_unlocked_calls(
        &mut self,
        objuvm_230: &mut u64,
        objuvm_218: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelHwpm InitUnlocked` (`_nv041551rm`): initializes PMA stream counts, apertures, and events.
    fn khwpm_init_unlocked_calls(
        &mut self,
        khwpm_118: &mut u32,
        khwpm_11c: &mut u32,
        khwpm_124: &mut u32,
        khwpm_130: &mut u64,
        khwpm_138: &mut u64,
        khwpm_140: &mut u64,
        khwpm_148: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `MemoryManager PreInitLocked` (`_nv044123rm`): calls `_nv044065rm` to initialize FB/BAR region layout.
    fn memmgr_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `MemorySystem InitLocked` (`_nv045882rm`): calls HAL `+0x1c8`, `_nv046906rm`, HAL `+0x1070`,
    /// `_nv053004rm(gpu+0x4118, 0x29)`, HAL `+0x518`, HAL `+0x520`.
    fn memsys_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJHWPM InitUnlocked` (`_nv036573rm`): queries HWPM caps/registry and allocates 7 event handles
    /// plus 2 profiler structs at `OBJHWPM+0x8a0..+0x8e8`.
    fn objhwpm_init_unlocked_calls(
        &mut self,
        objhwpm_8a0: &mut [u64; 9],
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `ClockManager Load` (`_nv021154rm`): allocates sequencer script and loads clock domains/PLLs.
    fn clk_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Pmgr Load` (`_nv051783rm`): loads PMGR sensors, power devices, policies, and GPIO/I2C state.
    fn pmgr_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Nvlink Load` (`_nv047699rm`): discovers and initializes the 6 GV100 NVLink links and state masks.
    fn nvlink_load_calls(
        &mut self,
        nvlink_c70: &mut u64,
        nvlink_c88: &mut u64,
        nvlink_c90: &mut u64,
        nvlink_30700: &mut u64,
        nvlink_30740: &mut u32,
        nvlink_link_d30: &mut [u8; 6],
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelGmmu PostLoad` (`_nv040959rm`): registers class `0x90f1` on primary GPU and calls HAL `+0x198`, `+0x320`.
    fn kgmmu_post_load_calls(&mut self, flags: u32) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJINFOROM PostLoad` (`_nv037348rm`): calls HAL `+0x350` (`_nv036916rm`), logging on `0x56`.
    fn inforom_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJFIFO PostLoad` (`_nv028310rm`): calls `_nv028210rm` and `_nv027969rm`.
    fn objfifo_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJACR PreInitLocked` (`_nv016961rm`): calls `+0x108`, `+0x118`, `+0x100`, and `+0x130(0)`.
    fn objacr_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Perf InitLocked` (`_nv050986rm`): initializes P-state limits, perf tables, and PMU perf state.
    fn perf_init_locked_calls(
        &mut self,
        perf_35d: &mut u8,
        perf_35f: &mut u8,
        perf_1b64: &mut u32,
        perf_8e0c8: &mut [u32; 6],
        perf_8e0e4: &mut u64,
        perf_8f210: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJFIFO InitLocked` (`_nv028307rm`): initializes RC, FIFO channels/runlists, PG engines, and NVD.
    fn objfifo_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJBIF InitLocked` (`_nv017792rm`): probes PCIe power-control registry keys and initializes
    /// ASPM/L1SS tables at `OBJBIF+0xa54..+0xb98` and `+0xbcb`.
    fn objbif_init_locked_calls(
        &mut self,
        objbif_a54: &mut [u8; 0x144],
        objbif_bcb: &mut u8,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelBif InitLocked` (`_nv039251rm`): calls `_nv058764rm`, `+0x210(1/0)`, `+0x298`,
    /// `_nv049712rm`, `_nv039256rm`, `+0x110`, and `GPU+0x200`.
    fn kbif_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelMemorySystem InitLocked` (`_nv041688rm`): calls `+0x160` (`_nv041625rm`) and
    /// allocates `0x1e0` bytes stored at `KernelMemorySystem+0x298`.
    fn kmemsys_init_locked_calls(
        &mut self,
        kmemsys_298: &mut u64,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `MemoryManager InitLocked` (`_nv044120rm`): initializes heap/PMA, queries registry overrides,
    /// sets `+0x460`, `+0xbc0`, `+0xcfc`, and registers FIFO/scrub callbacks.
    fn memmgr_init_locked_calls(
        &mut self,
        memmgr_460: &mut u64,
        memmgr_bc0: &mut u32,
        memmgr_cfc: &mut u32,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJGMMU InitLocked` (`_nv029562rm`): allocates MMU read/write dummy pages and calls `+0x1a8`.
    fn objgmmu_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelGmmu InitLocked` (`_nv040957rm`): allocates `0x10` bytes at `+0x490`, queries
    /// `0x20800a59`, and calls `+0x338` (`_nv040727rm`).
    fn kgmmu_init_locked_calls(&mut self, kgmmu_490: &mut u64) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJLSFM InitLocked` (`_nv043236rm`): discovers LS falcons, computes WPR size at `+0x194`,
    /// and registers WPR region request with `OBJACR`.
    fn objlsfm_init_locked_calls(&mut self, lsfm_194: &mut u32)
        -> Result<ExecutedStatus, NvStatus>;
    /// `KernelMemorySystem PostLoad` (`_nv041690rm`): checks `_nv049754rm` and `_nv036619rm`.
    fn kmemsys_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJLSFM Load` (`_nv043238rm`): walks falcons via `_nv030464rm` and calls `+0x118`
    /// (`_nv028385rm`) on LS-managed falcons.
    fn objlsfm_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelBus InitLocked` (`_nv039595rm`): sets up BAR2, verifies BAR2 access, and calls
    /// `_nv044135rm`, `_nv039592rm`, `+0x110` (`_nv039594rm`), and `_nv044030rm`.
    fn kbus_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Pmu InitLocked` (`_nv051858rm`): initializes PMU surfaces/instance block, registers
    /// `0x88cace` PMU-init listeners via `_nv030645rm`/`_nv004633rm`, and fires prereq `0x2c`.
    fn pmu_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJBIF Load` (`_nv017793rm`): loads PCIe BIF HAL hooks, LPWR CG/PG settings, and ASPM state.
    fn objbif_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Therm Load` (`_nv059397rm`): initializes thermal policies, limits, sensors, and prereq `0x22`.
    fn therm_load_calls(
        &mut self,
        therm_load: &mut super::engine_bodies::ThermLoadState,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelGmmu Load` (`_nv040958rm`): calls HAL `+0x348` (`_nv040729rm`).
    fn kgmmu_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJFBFLCN Load` (`_nv027311rm`): calls `_nv027289rm` and `_nv028572rm`.
    fn objfbflcn_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Perf Load` (`_nv050987rm`): loads P-states, perf limits, policies, and sets `Perf+0x881ec`.
    fn perf_load_calls(&mut self, perf_881ec: &mut u32) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJBIF PostLoad` (`_nv017795rm`): delegates to `_nv017790rm`.
    fn objbif_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelBus PostLoad` (`_nv039597rm`): calls HAL `+0x470` (`_nv039462rm`) and `_nv039639rm`.
    fn kbus_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelFifo PostLoad` (`_nv040427rm`): calls `_nv040366rm`, allocates fault/usermode buffer,
    /// and calls HAL `+0x208` (`_nv040417rm`).
    fn kfifo_post_load_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `Graphics InitLocked` (`_nv033663rm`): checks MIG (`_nv041838rm`), runs `_nv033300rm`,
    /// sets `Graphics+0x1589`/`+0x1604`, runs `_nv033662rm`, sets `+0x162c`, registers NVD/LPWR.
    fn gr_init_locked_calls(
        &mut self,
        gr_1589: &mut u16,
        gr_1604: &mut u32,
        gr_1620: &mut u32,
        gr_162c: &mut u32,
    ) -> Result<ExecutedStatus, NvStatus>;
    /// `Graphics Load` (`_nv033665rm`): checks MIG (`_nv041838rm`), sets timeout (`_nv059509rm`),
    /// calls `_nv033664rm`, sets `Graphics+0x1620 = 1`, and rechecks MIG (`_nv041838rm`).
    fn gr_load_calls(&mut self, flags: u32, gr_1620: &mut u32) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJSEC2 Load` (`_nv055933rm`): boots SEC2 (`_nv055814rm`), enables PMU/device clocks
    /// (`_nv028500rm`, `GPU+0x5c8`), and checks `_nv030868rm` / `_nv030878rm`.
    fn objsec2_load_calls(&mut self, flags: u32) -> Result<ExecutedStatus, NvStatus>;
    /// `OBJFIFO Load` (`_nv028309rm`): sets timeout (`_nv059509rm`), calls `_nv028308rm`, and
    /// invokes `OBJFIFO+0x780` (`_nv028288rm`).
    fn objfifo_load_calls(&mut self, flags: u32) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelNvlink PreInitLocked` (`_nv042087rm` -> `_nv042062rm`): queries NVLink config
    /// (`_nv041914rm` via `0x20800a87`) and tears down absent ioctrl children (`0..3`).
    fn knvlink_pre_init_locked_calls(&mut self) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelNvlink Load` (`_nv042082rm`): applies link/ioctrl masks, runs topology/link
    /// discovery (`_nv042090rm`, `_nv042071rm`, `_nv042055rm`, `+0x1a0`), and loads active links.
    fn knvlink_load_calls(&mut self, flags: u32) -> Result<ExecutedStatus, NvStatus>;
    /// `KernelNvlink PostLoad` (`_nv042085rm`): syncs link state (`_nv041946rm`, `_nv042021rm`),
    /// runs peer/topology post-load, and invokes `+0x190` and `+0x108`.
    fn knvlink_post_load_calls(&mut self, flags: u32) -> Result<ExecutedStatus, NvStatus>;
}

/// `_nv026428rm` (`OBJDPAUX InitLocked`): clears DP AUX interrupt status (`0xdc60 = 0xffffffff`)
/// and disables all 7 DP AUX channel interrupts (`0xdc68 = 0x07777777`).
pub fn dpaux_init_locked(
    io: &mut impl super::registers::RegisterIo,
) -> Result<ExecutedStatus, NvStatus> {
    io.write32(0xdc60, 0xffff_ffff)?;
    io.write32(0xdc68, 0x0777_7777)?;
    Ok(ExecutedStatus::completed(NvStatus::OK))
}

/// `_nv042120rm` (`KernelPerf InitLocked`): calls `KernelPerf+0x100`, then `_nv051131rm`
/// if `SYS+0x220` is non-null, returning the status of `+0x100`.
pub fn kperf_init_locked<S: TimerServices>(services: &mut S) -> Result<ExecutedStatus, NvStatus> {
    let status = services.kperf_call_100()?;
    if services.sys_220_present()? {
        services.kperf_nv051131()?;
    }
    Ok(status)
}

/// `_nv042121rm` (`KernelPerf Load`): calls `KernelPerf+0x100`, then `_nv051132rm`
/// if `GPU+0x94d == 0` and `SYS+0x220 != 0`, returning `NV_OK`.
pub fn kperf_load<S: TimerServices>(services: &mut S) -> Result<ExecutedStatus, NvStatus> {
    crate::discard::status(services.kperf_call_100()?);
    if services.sys_220_present()? {
        services.kperf_nv051132_if_enabled()?;
    }
    Ok(ExecutedStatus::completed(NvStatus::OK))
}

/// `_nv029564rm` (`OBJGMMU PostLoad`): when `(flags & 1) == 0`, calls `OBJGMMU+0x2b0`
/// on the primary GPU and returns `NV_OK`.
pub fn gmmu_post_load<S: TimerServices>(
    services: &mut S,
    flags: u32,
) -> Result<ExecutedStatus, NvStatus> {
    if (flags & 1) == 0 {
        services.gmmu_post_load_2b0()?;
    }
    Ok(ExecutedStatus::completed(NvStatus::OK))
}

/// `_nv043154rm` (`Lpwr PreInitLocked`): if `Lpwr+0x11c0` is non-null, calls its
/// vtable slot `+0xb0`, then returns `NV_OK`.
pub fn lpwr_pre_init_locked<S: TimerServices>(
    services: &mut S,
) -> Result<ExecutedStatus, NvStatus> {
    if services.lpwr_11c0_present()? {
        services.lpwr_11c0_call_b0()?;
    }
    Ok(ExecutedStatus::completed(NvStatus::OK))
}

/// `_nv026118rm` -> `_nv026109rm` (`VirtMemAllocator InitLocked`): sets
/// `VirtMemAllocator+0x120 = 2`, and ORs bit 0 when `KernelBif` is present and
/// `_nv039138rm` returns `1` as `i16`.
pub fn vma_init_locked(
    vma_120: &mut u32,
    kbif_bus_type: Option<u32>,
) -> Result<ExecutedStatus, NvStatus> {
    *vma_120 = 2;
    if let Some(bus_type) = kbif_bus_type {
        if (bus_type as i16) == 1 {
            *vma_120 |= 1;
        }
    }
    Ok(ExecutedStatus::completed(NvStatus::OK))
}

/// `_nv059666rm` with OBJTMR+24e clear. The branch behind a set byte has no
/// oracle case and is not answered.
pub fn timer_pre_init_locked(timer_24e: bool) -> Result<ExecutedStatus, NvStatus> {
    if timer_24e {
        return Err(NvStatus::NOT_SUPPORTED);
    }
    Ok(ExecutedStatus::completed(NvStatus::OK))
}

/// `_nv059664rm`: the status of its one callee.
pub fn timer_init_unlocked<S: TimerServices>(services: &mut S) -> Result<ExecutedStatus, NvStatus> {
    services.nv006684_event_2520()
}

/// A token of a list that has no entry: it has no value.
#[derive(Clone, Copy, Debug)]
pub enum Never {}

/// OBJTMR with both event lists empty. Only the two head reads can be
/// reached; everything else would need an event.
struct EmptyTimerLists;

const NO_EVENT: NvStatus = NvStatus::NOT_SUPPORTED;

impl load::OsRelative for EmptyTimerLists {
    type Event = Never;
    type Gpu = Never;
    type Handle = Never;
    fn resolve_timer_gpu(&mut self) -> Result<Never, NvStatus> {
        Err(NO_EVENT)
    }
    fn os_handle(&mut self, event: &Never) -> Result<Option<Never>, NvStatus> {
        match *event {}
    }
    fn start_nano_timer(
        &mut self,
        gpu: &Never,
        _handle: &Never,
        _nanoseconds: NonZeroU64,
    ) -> Result<ExecutedStatus, NvStatus> {
        match *gpu {}
    }
    fn event_flags(&mut self, event: &Never) -> Result<u32, NvStatus> {
        match *event {}
    }
    fn set_event_flags(&mut self, event: &Never, _flags: u32) -> Result<(), NvStatus> {
        match *event {}
    }
    fn diagnostic(&mut self, _event: load::Diagnostic) -> Result<(), NvStatus> {
        Err(NO_EVENT)
    }
}

impl load::StateLoad for EmptyTimerLists {
    type Alarm = Never;
    fn os_active_head(&mut self) -> Result<Option<Never>, NvStatus> {
        Ok(None)
    }
    fn alarm_active_head(&mut self) -> Result<Option<Never>, NvStatus> {
        Ok(None)
    }
    fn callback_kind(&mut self) -> Result<Kind, NvStatus> {
        Err(NO_EVENT)
    }
    fn callback_pending(&mut self, _kind: Kind) -> Result<u32, NvStatus> {
        Err(NO_EVENT)
    }
    fn alarm_deadline_ns(&mut self, event: &Never) -> Result<u64, NvStatus> {
        match *event {}
    }
    fn rearm_alarm(&mut self, _deadline_ns: u64) -> Result<(), NvStatus> {
        Err(NO_EVENT)
    }
    fn enable_callback(&mut self, _kind: Kind) -> Result<ExecutedStatus, NvStatus> {
        Err(NO_EVENT)
    }
    fn monotonic_ns(&mut self) -> Result<u64, NvStatus> {
        Err(NO_EVENT)
    }
    fn set_os_start_ns(&mut self, event: &Never, _start_ns: u64) -> Result<(), NvStatus> {
        match *event {}
    }
    fn os_period_ns(&mut self, event: &Never) -> Result<u64, NvStatus> {
        match *event {}
    }
    fn next_os_event(&mut self, event: &Never) -> Result<Option<Never>, NvStatus> {
        match *event {}
    }
}

/// `_nv059665rm` for the lists as given. Queued events have no owner here.
pub fn timer_state_load(lists: &TimerLists, flags: u32) -> Result<ExecutedStatus, NvStatus> {
    if lists.alarm_250 || lists.os_258 {
        return Err(NvStatus::NOT_SUPPORTED);
    }
    match load::state_load(&mut EmptyTimerLists, flags, NonZeroU32::MIN) {
        Ok(_receipt) => Ok(ExecutedStatus::completed(NvStatus::OK)),
        Err(failure) => Err(match failure.reason {
            load::FailureReason::Unavailable(status) => status,
            load::FailureReason::SafetyLimit => NvStatus::NOT_SUPPORTED,
        }),
    }
}

/// `FirstEngines` and the bodies of this module.
pub struct MoreEngines<'a, P: Platform + Presence + TimerServices> {
    pub first: FirstEngines<'a, P>,
    pub timer_lists: &'a TimerLists,
}

impl<P: Platform + Presence + TimerServices> Bodies for MoreEngines<'_, P> {
    fn call(&mut self, callback: &Callback, flags: u32) -> Result<ExecutedStatus, NvStatus> {
        match (
            callback.descriptor >> 8,
            callback.slot,
            callback.binding.body,
        ) {
            (OBJTMR, Slot::PreInitLocked, 59666) => {
                let selection = self.first.platform.timer_selection()?;
                timer_pre_init_locked(selection.timer_24e)
            }
            (OBJTMR, Slot::InitUnlocked, 59664) => timer_init_unlocked(self.first.platform),
            (OBJTMR, Slot::Load, 59665) => timer_state_load(self.timer_lists, flags),
            (OBJHDACODEC, Slot::InitLocked, 34705) => {
                // `_nv034705rm` [A]: `*(u32 *)(hdacodec + 0x218) = 5; return 0;`
                self.first.states.hdacodec_218 = 5;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (VIRT_MEM_ALLOCATOR, Slot::InitLocked, 26118) => {
                let bus_type = self.first.platform.kbif_bus_type()?;
                vma_init_locked(&mut self.first.states.vma_120, bus_type)
            }
            (LPWR, Slot::PreInitLocked, 43154) => lpwr_pre_init_locked(self.first.platform),
            (KERNEL_PERF, Slot::InitLocked, 42120) => kperf_init_locked(self.first.platform),
            (KERNEL_PERF, Slot::Load, 42121) => kperf_load(self.first.platform),
            (OBJGMMU, Slot::PostLoad, 29564) => gmmu_post_load(self.first.platform, flags),
            (OBJBIF, Slot::PreInitLocked, 17796) => self.first.platform.bif_pre_init_7e8(),
            (PMGR, Slot::PreInitLocked, 51784) => self.first.platform.pmgr_pre_init_locked_calls(),
            (NV_DEBUG_DUMP, Slot::InitLocked, 46909) => {
                self.first.platform.nvd_init_locked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (MEMORY_MANAGER, Slot::Load, 44121) => {
                self.first.platform.memmgr_load_calls(flags)?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (NVLINK, Slot::PostLoad, 47700) => self.first.platform.nvlink_post_load_gmmu_2d0(),
            (OBJVBIOS, Slot::PreInitLocked, 60193) => {
                self.first.platform.vbios_pre_init_locked_calls()
            }
            (KERNEL_MEMORY_SYSTEM, Slot::PreLoad, 41692) => {
                self.first.platform.kmemsys_pre_load_168()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_MEMORY_SYSTEM, Slot::PreInitLocked, 41691) => self
                .first
                .platform
                .kmemsys_pre_init_locked_calls(&mut self.first.states.kmemsys_290),
            (LPWR, Slot::Load, 43151) => self.first.platform.lpwr_load_calls(),
            (OBJFBFLCN, Slot::PostLoad, 27312) => self.first.platform.fbflcn_post_load_calls(),
            (OBJDPAUX, Slot::InitLocked, 26428) => dpaux_init_locked(self.first.platform),
            (KERNEL_BIF, Slot::PostLoad, 39254) => {
                self.first.platform.kbif_post_load_1c0()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (MIG_MANAGER, Slot::InitLocked, 46207) => {
                self.first.platform.mig_init_locked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_BIF, Slot::Load, 39252) => {
                self.first.platform.kbif_load_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (FAN, Slot::Load, 27165) => {
                self.first.platform.fan_load_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_BUS, Slot::PreLoad, 39600) => {
                if (flags & 1) != 0 {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_MIG_MANAGER, Slot::InitLocked, 41881) => {
                self.first.platform.kmig_init_locked_150()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_CE, Slot::InitLocked, 39835) => {
                self.first.platform.kce_init_locked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_GRAPHICS, Slot::Load, 41067) => self.first.platform.kgr_load_calls(),
            (OBJCE, Slot::InitUnlocked, 19107) => self.first.platform.objce_init_unlocked_calls(),
            (OBJCIPHER, Slot::PreInitUnlocked, 19420) => {
                self.first.platform.objcipher_pre_init_unlocked_calls()
            }
            (HSHUB, Slot::InitLocked, 35860) => {
                self.first.platform.hshub_init_locked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (MEMORY_SYSTEM, Slot::InitUnlocked, 45883) => {
                self.first.platform.memsys_init_unlocked_calls()?;
                self.first.states.memsys_8cf1 = 0;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (OBJFBFLCN, Slot::InitUnlocked, 27308) => {
                self.first.platform.fbflcn_init_unlocked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (OBJMSENC, Slot::InitUnlocked, 46438) => {
                self.first.platform.msenc_init_unlocked_calls()
            }
            (OBJSEC2, Slot::InitUnlocked, 55926) => {
                self.first.platform.sec2_init_unlocked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (GCX, Slot::PreLoad, 29252) => {
                self.first.states.gcx_1f8 = 1;
                self.first.states.gcx_1fb = 1;
                self.first.platform.gcx_pre_load_1c0()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (HSHUB, Slot::Load, 35861) => {
                self.first.platform.hshub_load_calls()?;
                if (flags & 5) == 5 {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_BUS, Slot::Load, 39596) => {
                if (flags & 5) != 0 {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                self.first.platform.kbus_load_3a8()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (OBJMSENC, Slot::Load, 46443) => self.first.platform.msenc_load_calls(),
            (GRAPHICS_MANAGER, Slot::PostLoad, 34083) => {
                self.first.platform.gmgr_post_load_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (NVLINK, Slot::PreInitLocked, 47702) => {
                self.first.platform.nvlink_pre_init_locked_calls()
            }
            (OBJBSP, Slot::InitUnlocked, 18407) => self.first.platform.objbsp_init_unlocked_calls(),
            (OBJCE, Slot::PreLoad, 19113) => {
                let idx = (callback.descriptor & 0xff) as usize;
                if idx >= self.first.states.objce_485.len() || (flags & 1) != 0 {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                if self.first.states.objce_485[idx] != 0 {
                    return Ok(ExecutedStatus::completed(NvStatus::OK));
                }
                self.first.platform.objce_pre_load_calls(
                    &mut self.first.states.objce_489[idx],
                    &mut self.first.states.objce_485[idx],
                )
            }
            (OBJHDACODEC, Slot::Load, 34708) => {
                self.first.platform.hdacodec_load_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_BUS, Slot::PreInitLocked, 39599) => {
                self.first.platform.kbus_pre_init_locked_calls()
            }
            (OBJLSFM, Slot::PreInitLocked, 43239) => {
                self.first.platform.lsfm_pre_init_locked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (OBJACR, Slot::InitLocked, 16955) => {
                self.first.platform.acr_init_locked_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (KERNEL_FIFO, Slot::InitLocked, 40424) => self.first.platform.kfifo_init_locked_calls(),
            (OBJGMMU, Slot::Load, 29563) => {
                self.first.platform.gmmu_load_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (OBJBSP, Slot::Load, 18410) => self
                .first
                .platform
                .objbsp_load_calls(&mut self.first.states.objbsp_448),
            (OBJHWPM, Slot::Load, 36574) => self
                .first
                .platform
                .objhwpm_load_calls(&mut self.first.states.objhwpm_82c),
            (LPWR, Slot::PostLoad, 43152) => {
                self.first.platform.lpwr_post_load_calls()?;
                Ok(ExecutedStatus::completed(NvStatus::OK))
            }
            (GRAPHICS, Slot::PreInitLocked, 33667) => {
                self.first.states.gmgr_650 |= 2;
                self.first.platform.graphics_pre_init_locked_calls()
            }
            (CLOCK_MANAGER, Slot::InitUnlocked, 21153) => {
                self.first.platform.clk_init_unlocked_calls()
            }
            (CLOCK_MANAGER, Slot::InitLocked, 21152) => self.first.platform.clk_init_locked_calls(),
            (PMGR, Slot::InitLocked, 51782) => self.first.platform.pmgr_init_locked_calls(),
            (THERM, Slot::InitLocked, 59396) => self
                .first
                .platform
                .therm_init_locked_calls(&mut self.first.states.therm_708e),
            (MEMORY_SYSTEM, Slot::PreInitUnlocked, 45897) => {
                self.first.platform.memsys_pre_init_unlocked_calls(
                    &mut self.first.states.memsys_8cb5,
                    &mut self.first.states.memsys_8bfc,
                    &mut self.first.states.memsys_8c11,
                    &mut self.first.states.memsys_8c15,
                )
            }
            (MEMORY_SYSTEM, Slot::PreInitLocked, 45895) => {
                self.first.platform.memsys_pre_init_locked_calls(
                    &mut self.first.states.memsys_13e8,
                    &mut self.first.states.memsys_3f58,
                )
            }
            (MEMORY_SYSTEM, Slot::PostLoad, 45894) => self
                .first
                .platform
                .memsys_post_load_calls(&mut self.first.states.memsys_8c48),
            (OBJCE, Slot::PreInitLocked, 19109) => {
                self.first.platform.objce_pre_init_locked_calls()
            }
            (GRAPHICS_MANAGER, Slot::InitLocked, 34082) => {
                self.first.platform.gmgr_init_locked_calls()
            }
            (FAN, Slot::InitLocked, 27162) => self.first.platform.fan_init_locked_calls(
                &mut self.first.states.fan_14c,
                &mut self.first.states.fan_154,
                &mut self.first.states.fan_178,
            ),
            (LPWR, Slot::PreLoad, 43155) => self
                .first
                .platform
                .lpwr_pre_load_calls(&mut self.first.states.lpwr_1208),
            (OBJINFOROM, Slot::Load, 37346) => self
                .first
                .platform
                .inforom_load_calls(&mut self.first.states.inforom_1f80),
            (PERF, Slot::PostLoad, 50988) => self.first.platform.perf_post_load_calls(),
            (KERNEL_GRAPHICS, Slot::InitLocked, 41066) => self
                .first
                .platform
                .kgr_init_locked_calls(&mut self.first.states.kgr_1e0),
            (OBJBSP, Slot::InitLocked, 18405) => self
                .first
                .platform
                .objbsp_init_locked_calls(&mut self.first.states.objbsp_4b8),
            (OBJMSENC, Slot::InitLocked, 46437) => {
                let inst = (callback.descriptor & 0xff) as usize;
                self.first
                    .platform
                    .objmsenc_init_locked_calls(&mut self.first.states.objmsenc_308[inst])
            }
            (KERNEL_CE, Slot::Load, 39837) => self.first.platform.kce_load_calls(
                &mut self.first.states.kce0_24c,
                &mut self.first.states.kce0_238,
            ),
            (OBJUVM, Slot::InitUnlocked, 59806) => self.first.platform.objuvm_init_unlocked_calls(
                &mut self.first.states.objuvm_230,
                &mut self.first.states.objuvm_218,
            ),
            (KERNEL_HWPM, Slot::InitUnlocked, 41551) => {
                self.first.platform.khwpm_init_unlocked_calls(
                    &mut self.first.states.khwpm_118,
                    &mut self.first.states.khwpm_11c,
                    &mut self.first.states.khwpm_124,
                    &mut self.first.states.khwpm_130,
                    &mut self.first.states.khwpm_138,
                    &mut self.first.states.khwpm_140,
                    &mut self.first.states.khwpm_148,
                )
            }
            (MEMORY_MANAGER, Slot::PreInitLocked, 44123) => {
                self.first.platform.memmgr_pre_init_locked_calls()
            }
            (MEMORY_SYSTEM, Slot::InitLocked, 45882) => {
                self.first.platform.memsys_init_locked_calls()
            }
            (OBJHWPM, Slot::InitUnlocked, 36573) => self
                .first
                .platform
                .objhwpm_init_unlocked_calls(&mut self.first.states.objhwpm_8a0),
            (CLOCK_MANAGER, Slot::Load, 21154) => self.first.platform.clk_load_calls(),
            (PMGR, Slot::Load, 51783) => self.first.platform.pmgr_load_calls(),
            (NVLINK, Slot::Load, 47699) => self.first.platform.nvlink_load_calls(
                &mut self.first.states.nvlink_c70,
                &mut self.first.states.nvlink_c88,
                &mut self.first.states.nvlink_c90,
                &mut self.first.states.nvlink_30700,
                &mut self.first.states.nvlink_30740,
                &mut self.first.states.nvlink_link_d30,
            ),
            (KERNEL_GMMU, Slot::PostLoad, 40959) => {
                self.first.platform.kgmmu_post_load_calls(flags)
            }
            (OBJINFOROM, Slot::PostLoad, 37348) => self.first.platform.inforom_post_load_calls(),
            (OBJFIFO, Slot::PostLoad, 28310) => self.first.platform.objfifo_post_load_calls(),
            (OBJACR, Slot::PreInitLocked, 16961) => {
                self.first.platform.objacr_pre_init_locked_calls()
            }
            (PERF, Slot::InitLocked, 50986) => self.first.platform.perf_init_locked_calls(
                &mut self.first.states.perf_35d,
                &mut self.first.states.perf_35f,
                &mut self.first.states.perf_1b64,
                &mut self.first.states.perf_8e0c8,
                &mut self.first.states.perf_8e0e4,
                &mut self.first.states.perf_8f210,
            ),
            (OBJFIFO, Slot::InitLocked, 28307) => self.first.platform.objfifo_init_locked_calls(),
            (OBJBIF, Slot::InitLocked, 17792) => self.first.platform.objbif_init_locked_calls(
                &mut self.first.states.objbif_a54,
                &mut self.first.states.objbif_bcb,
            ),
            (KERNEL_BIF, Slot::InitLocked, 39251) => self.first.platform.kbif_init_locked_calls(),
            (KERNEL_MEMORY_SYSTEM, Slot::InitLocked, 41688) => self
                .first
                .platform
                .kmemsys_init_locked_calls(&mut self.first.states.kmemsys_298),
            (MEMORY_MANAGER, Slot::InitLocked, 44120) => {
                self.first.platform.memmgr_init_locked_calls(
                    &mut self.first.states.memmgr_460,
                    &mut self.first.states.memmgr_bc0,
                    &mut self.first.states.memmgr_cfc,
                )
            }
            (OBJGMMU, Slot::InitLocked, 29562) => self.first.platform.objgmmu_init_locked_calls(),
            (KERNEL_GMMU, Slot::InitLocked, 40957) => self
                .first
                .platform
                .kgmmu_init_locked_calls(&mut self.first.states.kgmmu_490),
            (OBJLSFM, Slot::InitLocked, 43236) => self
                .first
                .platform
                .objlsfm_init_locked_calls(&mut self.first.states.lsfm_194),
            (KERNEL_MEMORY_SYSTEM, Slot::PostLoad, 41690) => {
                self.first.platform.kmemsys_post_load_calls()
            }
            (OBJLSFM, Slot::Load, 43238) => self.first.platform.objlsfm_load_calls(),
            (KERNEL_BUS, Slot::InitLocked, 39595) => self.first.platform.kbus_init_locked_calls(),
            (PMU, Slot::InitLocked, 51858) => self.first.platform.pmu_init_locked_calls(),
            (OBJBIF, Slot::Load, 17793) => self.first.platform.objbif_load_calls(),
            (THERM, Slot::Load, 59397) => self
                .first
                .platform
                .therm_load_calls(&mut self.first.states.therm_load),
            (KERNEL_GMMU, Slot::Load, 40958) => self.first.platform.kgmmu_load_calls(),
            (OBJFBFLCN, Slot::Load, 27311) => self.first.platform.objfbflcn_load_calls(),
            (PERF, Slot::Load, 50987) => self
                .first
                .platform
                .perf_load_calls(&mut self.first.states.perf_881ec),
            (OBJBIF, Slot::PostLoad, 17795) => self.first.platform.objbif_post_load_calls(),
            (KERNEL_BUS, Slot::PostLoad, 39597) => self.first.platform.kbus_post_load_calls(),
            (KERNEL_FIFO, Slot::PostLoad, 40427) => self.first.platform.kfifo_post_load_calls(),
            (GRAPHICS, Slot::InitLocked, 33663) => self.first.platform.gr_init_locked_calls(
                &mut self.first.states.gr_1589,
                &mut self.first.states.gr_1604,
                &mut self.first.states.gr_1620,
                &mut self.first.states.gr_162c,
            ),
            (GRAPHICS, Slot::Load, 33665) => self
                .first
                .platform
                .gr_load_calls(flags, &mut self.first.states.gr_1620),
            (OBJSEC2, Slot::Load, 55933) => self.first.platform.objsec2_load_calls(flags),
            (OBJFIFO, Slot::Load, 28309) => self.first.platform.objfifo_load_calls(flags),
            (KERNEL_NVLINK, Slot::PreInitLocked, 42087) => {
                self.first.platform.knvlink_pre_init_locked_calls()
            }
            (KERNEL_NVLINK, Slot::Load, 42082) => self.first.platform.knvlink_load_calls(flags),
            (KERNEL_NVLINK, Slot::PostLoad, 42085) => {
                self.first.platform.knvlink_post_load_calls(flags)
            }
            (PMU, Slot::PreInitLocked, 52516)
            | (PMU, Slot::PostLoad, 51861)
            | (OBJFBFLCN, Slot::InitLocked, 27306)
            | (OBJVOLT, Slot::Load, 60810)
            | (MEMORY_MANAGER, Slot::PostLoad, 44122)
            | (GCX, Slot::PostLoad, 29251) => Ok(ExecutedStatus::completed(NvStatus::OK)),
            (OBJHSHUBMANAGER, Slot::InitLocked, 35792)
            | (KERNEL_PMU, Slot::InitLocked, 42134)
            | (VIRT_MEM_ALLOCATOR, Slot::PostLoad, 26119)
            | (OBJSEC2, Slot::PostLoad, 55934)
            | (KERNEL_FIFO, Slot::Load, 40425)
            | (KERNEL_MEMORY_SYSTEM, Slot::Load, 41689)
            | (OBJDPAUX, Slot::Load, 26431) => Ok(ExecutedStatus::completed(NvStatus::OK)),
            _ => self.first.call(callback, flags),
        }
    }
    fn is_present(&mut self, callback: &Callback) -> Result<bool, NvStatus> {
        self.first.is_present(callback)
    }
    fn gpu_slot_128(&mut self, descriptor: u32) -> Result<bool, NvStatus> {
        self.first.gpu_slot_128(descriptor)
    }
}

/// The callbacks `MoreEngines` answers: (class id, slot, body symbol).
pub const CONNECTED: [(u32, Slot, u32); 138] = [
    (GRAPHICS, Slot::InitLocked, 33663),
    (GRAPHICS, Slot::Load, 33665),
    (OBJSEC2, Slot::Load, 55933),
    (OBJFIFO, Slot::Load, 28309),
    (KERNEL_NVLINK, Slot::PreInitLocked, 42087),
    (KERNEL_NVLINK, Slot::Load, 42082),
    (KERNEL_NVLINK, Slot::PostLoad, 42085),
    (KERNEL_BUS, Slot::InitLocked, 39595),
    (PMU, Slot::InitLocked, 51858),
    (OBJBIF, Slot::Load, 17793),
    (THERM, Slot::Load, 59397),
    (KERNEL_GMMU, Slot::Load, 40958),
    (OBJFBFLCN, Slot::Load, 27311),
    (PERF, Slot::Load, 50987),
    (OBJBIF, Slot::PostLoad, 17795),
    (KERNEL_BUS, Slot::PostLoad, 39597),
    (KERNEL_FIFO, Slot::PostLoad, 40427),
    (OBJACR, Slot::PreInitLocked, 16961),
    (PERF, Slot::InitLocked, 50986),
    (OBJFIFO, Slot::InitLocked, 28307),
    (OBJBIF, Slot::InitLocked, 17792),
    (KERNEL_BIF, Slot::InitLocked, 39251),
    (KERNEL_MEMORY_SYSTEM, Slot::InitLocked, 41688),
    (MEMORY_MANAGER, Slot::InitLocked, 44120),
    (OBJGMMU, Slot::InitLocked, 29562),
    (KERNEL_GMMU, Slot::InitLocked, 40957),
    (OBJLSFM, Slot::InitLocked, 43236),
    (KERNEL_MEMORY_SYSTEM, Slot::PostLoad, 41690),
    (MEMORY_MANAGER, Slot::PreInitLocked, 44123),
    (MEMORY_SYSTEM, Slot::InitLocked, 45882),
    (OBJHWPM, Slot::InitUnlocked, 36573),
    (CLOCK_MANAGER, Slot::Load, 21154),
    (PMGR, Slot::Load, 51783),
    (NVLINK, Slot::Load, 47699),
    (KERNEL_GMMU, Slot::PostLoad, 40959),
    (OBJINFOROM, Slot::PostLoad, 37348),
    (OBJFIFO, Slot::PostLoad, 28310),
    (KERNEL_MEMORY_SYSTEM, Slot::PreInitLocked, 41691),
    (KERNEL_CE, Slot::Load, 39837),
    (OBJUVM, Slot::InitUnlocked, 59806),
    (KERNEL_HWPM, Slot::InitUnlocked, 41551),
    (KERNEL_GRAPHICS, Slot::InitLocked, 41066),
    (OBJBSP, Slot::InitLocked, 18405),
    (OBJMSENC, Slot::InitLocked, 46437),
    (OBJVBIOS, Slot::PreInitLocked, 60193),
    (MEMORY_SYSTEM, Slot::PreInitUnlocked, 45897),
    (MEMORY_SYSTEM, Slot::PreInitLocked, 45895),
    (OBJCE, Slot::PreInitLocked, 19109),
    (GRAPHICS_MANAGER, Slot::InitLocked, 34082),
    (FAN, Slot::InitLocked, 27162),
    (LPWR, Slot::PreLoad, 43155),
    (OBJINFOROM, Slot::Load, 37346),
    (PERF, Slot::PostLoad, 50988),
    (CLOCK_MANAGER, Slot::InitUnlocked, 21153),
    (CLOCK_MANAGER, Slot::InitLocked, 21152),
    (PMGR, Slot::InitLocked, 51782),
    (THERM, Slot::InitLocked, 59396),
    (GRAPHICS, Slot::PreInitLocked, 33667),
    (OBJACR, Slot::InitLocked, 16955),
    (OBJBIF, Slot::PreInitLocked, 17796),
    (OBJBSP, Slot::InitUnlocked, 18407),
    (OBJBSP, Slot::Load, 18410),
    (OBJCE, Slot::InitUnlocked, 19107),
    (OBJCE, Slot::PreLoad, 19113),
    (OBJCIPHER, Slot::PreInitUnlocked, 19420),
    (OBJFBFLCN, Slot::InitLocked, 27306),
    (OBJGMMU, Slot::Load, 29563),
    (OBJHDACODEC, Slot::Load, 34708),
    (OBJHWPM, Slot::Load, 36574),
    (OBJLSFM, Slot::PreInitLocked, 43239),
    (OBJLSFM, Slot::Load, 43238),
    (KERNEL_BUS, Slot::PreInitLocked, 39599),
    (KERNEL_FIFO, Slot::InitLocked, 40424),
    (LPWR, Slot::PostLoad, 43152),
    (NVLINK, Slot::PreInitLocked, 47702),
    (PMU, Slot::PostLoad, 51861),
    (HSHUB, Slot::InitLocked, 35860),
    (HSHUB, Slot::Load, 35861),
    (MEMORY_SYSTEM, Slot::InitUnlocked, 45883),
    (MEMORY_SYSTEM, Slot::PostLoad, 45894),
    (MEMORY_MANAGER, Slot::PostLoad, 44122),
    (OBJFBFLCN, Slot::InitUnlocked, 27308),
    (OBJMSENC, Slot::InitUnlocked, 46438),
    (OBJMSENC, Slot::Load, 46443),
    (OBJSEC2, Slot::InitUnlocked, 55926),
    (GCX, Slot::PreLoad, 29252),
    (GCX, Slot::PostLoad, 29251),
    (GRAPHICS_MANAGER, Slot::PostLoad, 34083),
    (KERNEL_BIF, Slot::Load, 39252),
    (KERNEL_BIF, Slot::PostLoad, 39254),
    (KERNEL_BUS, Slot::PreLoad, 39600),
    (KERNEL_BUS, Slot::Load, 39596),
    (KERNEL_CE, Slot::InitLocked, 39835),
    (KERNEL_GRAPHICS, Slot::Load, 41067),
    (KERNEL_MIG_MANAGER, Slot::InitLocked, 41881),
    (MIG_MANAGER, Slot::InitLocked, 46207),
    (FAN, Slot::Load, 27165),
    (PMGR, Slot::PreInitLocked, 51784),
    (PMU, Slot::PreInitLocked, 52516),
    (super::engine_bodies::OBJMC, Slot::PreInitUnlocked, 43631),
    (super::engine_bodies::OBJMC, Slot::InitUnlocked, 43629),
    (super::engine_bodies::OBJMC, Slot::InitLocked, 43628),
    (super::engine_bodies::OBJMC, Slot::Load, 43630),
    (super::engine_bodies::KERNEL_MC, Slot::InitLocked, 41564),
    (super::engine_bodies::KERNEL_MC, Slot::Load, 41565),
    (super::engine_bodies::INTR, Slot::PreInitLocked, 37777),
    (super::engine_bodies::INTR, Slot::InitUnlocked, 37773),
    (super::engine_bodies::INTR, Slot::InitLocked, 37772),
    (super::engine_bodies::INTR, Slot::Load, 37775),
    (OBJTMR, Slot::PreInitLocked, 59666),
    (OBJTMR, Slot::InitUnlocked, 59664),
    (OBJTMR, Slot::InitLocked, 59663),
    (OBJTMR, Slot::Load, 59665),
    (super::engine_bodies::OBJBUS, Slot::PreInitLocked, 18656),
    (super::engine_bodies::OBJBUS, Slot::InitLocked, 18653),
    (super::engine_bodies::OBJBUS, Slot::Load, 18654),
    (super::engine_bodies::OBJBUS, Slot::PostLoad, 18655),
    (LPWR, Slot::PreInitLocked, 43154),
    (LPWR, Slot::Load, 43151),
    (NV_DEBUG_DUMP, Slot::InitLocked, 46909),
    (OBJFBFLCN, Slot::PostLoad, 27312),
    (OBJHDACODEC, Slot::InitLocked, 34705),
    (OBJHSHUBMANAGER, Slot::InitLocked, 35792),
    (OBJVOLT, Slot::Load, 60810),
    (KERNEL_MEMORY_SYSTEM, Slot::PreLoad, 41692),
    (KERNEL_PERF, Slot::InitLocked, 42120),
    (KERNEL_PERF, Slot::Load, 42121),
    (KERNEL_PMU, Slot::InitLocked, 42134),
    (MEMORY_MANAGER, Slot::Load, 44121),
    (NVLINK, Slot::PostLoad, 47700),
    (OBJGMMU, Slot::PostLoad, 29564),
    (VIRT_MEM_ALLOCATOR, Slot::InitLocked, 26118),
    (VIRT_MEM_ALLOCATOR, Slot::PostLoad, 26119),
    (OBJSEC2, Slot::PostLoad, 55934),
    (KERNEL_FIFO, Slot::Load, 40425),
    (KERNEL_MEMORY_SYSTEM, Slot::Load, 41689),
    (OBJDPAUX, Slot::InitLocked, 26428),
    (OBJDPAUX, Slot::Load, 26431),
];

#[cfg(test)]
#[path = "engine_bodies_more_tests.rs"]
mod tests;
