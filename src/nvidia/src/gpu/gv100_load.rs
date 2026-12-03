//! Ordered GV100 OBJBIF StateLoad core _nv017632, not whole GPU StateLoad.
//! Untranslated children are mandatory backend operations, never success stubs.
use super::power::{self, PowerInputs, PowerIo, PowerState};
use crate::gpu::registers::RegisterIo;
use core::num::NonZeroU32;
use nv_rs_abi::NvStatus;

pub struct LoadInputs {
    pub runtime_variant: crate::gpu::RuntimeVariant,
    pub clock_manager: Option<error_init::ClockManagerSnapshot>,
    pub gpu_9a8: bool,
    pub access: access::AccessInputs,
    pub upstream: l1ss::Upstream,
    pub gpu_4de4: bool,
    pub power: PowerInputs,
    pub gpu_916: bool,
    pub gpu_943: bool,
    pub gpu_944: bool,
    pub gpu_945: bool,
    pub gpu_946: bool,
    pub gpu_947: bool,
    pub gpu_2457: bool,
    pub gpu_6d47: u8,
    pub gpu_4de5: bool,
    pub gpu_4de6: bool,
    pub gpu_1f70_present: bool,
    pub gpu_1f70_190a: bool,
    pub platform_4e: bool,
    pub platform_4f: bool,
    pub platform_50: bool,
    pub platform_51: bool,
    pub platform_53: bool,
    pub platform_54: bool,
    pub platform_55: bool,
    pub platform_58: bool,
    pub gpu_1e60_4d: bool,
    pub gpu_2068_present: bool,
    pub gpu_2068_330: bool,
    pub gpu_22c8_11d8_present: bool,
    /// Actual _nv031447 linked-GPU count; None means unresolved, not one GPU.
    pub linked_gpu_count: Option<u32>,
}
pub struct LoadState {
    pub register_policy: register_policy::State,
    pub power: PowerState,
    pub l1ss: l1ss::L1ssState,
    pub error: error_init::ErrorState,
    pub policy: aspm::PolicyState,
    pub bif_952: bool,
    pub bif_956: bool,
    pub bif_95b: bool,
    pub bif_95c: bool,
    pub bif_95e: bool,
    pub bif_969: bool,
    pub bif_96a: bool,
    pub bif_96d: bool,
    pub bif_96e: bool,
    pub bif_973: bool,
    pub bif_977: bool,
    pub bif_981: bool,
    pub platform_65: bool,
    pub bif_9a8: u32,
    pub bif_9ac: u32,
    pub bif_12c8: bool,
    pub bif_12c9: bool,
}
/// A safety bound exhausted before the original clock reported expiry. This is
/// deliberately distinct from executed original timeout0x65.
pub const POLL_BUDGET_EXHAUSTED: NvStatus = NvStatus(0x40);
pub trait LoadIo: PowerIo + crate::gpu::clock_pool::Io {
    /// Existing GPU-cache / OS PCI lookup used only by original _nv030949.
    /// This must inspect the supplied address; missing support is outer Err.
    fn pci_function_present(&mut self, address: access::PciAddress) -> Result<bool, NvStatus>;
    /// Read-only target PCI config access: None=absent target; Err=read/backend
    /// failure. Successful ffffffff remains data, not an invented read error.
    fn read_pci_config32(
        &mut self,
        address: access::PciAddress,
        offset: u32,
    ) -> Result<Option<u32>, NvStatus>;
    /// Must own/serialize upstream PCIe policy and retain target reference.
    /// Err=unavailable ownership/backend; Ok=status from an executed write.
    fn write_owned_upstream_config32(
        &mut self,
        address: access::PciAddress,
        offset: u32,
        value: u32,
    ) -> Result<NvStatus, NvStatus>;
    /// Current original OBJTMR time, not an arbitrary wall/CPU-clock substitute.
    fn bif_policy_timer_now_ns(&mut self) -> Result<aspm::TimerRead, NvStatus>;
    /// Actually arm the original012120 callback on a live owned GPU/BIF state.
    /// The scheduler must retain/revalidate ownership across removal/cancel and
    /// serialize callback state, deduplicate same owner+callback, and report
    /// executed allocation failure as status (original059618 free-list empty).
    /// Dispatch removes its pending node before callback rearming. No missing
    /// backend may return Ok as a stub.
    fn arm_owned_bif_policy_callback(
        &mut self,
        request: aspm::ScheduleRequest,
    ) -> Result<NvStatus, NvStatus>;
    /// Start original configured GPU timeout (_nv059509, interval0/flags0),
    /// and return a finite safety cap. No guessed timeout duration is supplied.
    fn begin_bif_timeout(&mut self) -> Result<NonZeroU32, NvStatus>;
    /// Original nondefault interval/flags request, not a guessed default clock.
    fn begin_bif_timeout_with(&mut self, interval: u32, flags: u32)
        -> Result<NonZeroU32, NvStatus>;
    /// Execute the original timer check (_nv059505, source line0x2a3).
    /// Outer Err means unavailable/backend failure; Ok(0x65) is clock expiry.
    fn check_bif_timeout(&mut self, source_line: u32) -> Result<NvStatus, NvStatus>;
}
fn rmw<B: RegisterIo>(io: &mut B, offset: u32, clear: u32, set: u32) -> Result<(), NvStatus> {
    let old = io.read32(offset)?;
    io.write32(offset, (old & !clear) | set)
}
fn predicate_424(p: &LoadInputs, s: &LoadState) -> bool {
    if s.bif_95b {
        return true;
    }
    if p.power.gpu_940 {
        return p.gpu_943;
    }
    if !p.platform_4f {
        return !p.power.gpu_94c && !s.bif_96d;
    }
    if !p.platform_50 {
        return !p.power.gpu_94c && (!s.bif_96d || p.platform_53);
    }
    !p.platform_53 || !p.power.gpu_94c
}
fn predicate_430(p: &LoadInputs, s: &LoadState) -> bool {
    if s.bif_95c {
        return true;
    }
    if p.power.gpu_940 {
        return p.gpu_944 || !p.gpu_2457;
    }
    if p.gpu_945 {
        return p.gpu_946 && !p.power.gpu_94c;
    }
    if !p.platform_4f {
        return !p.power.gpu_94c && !s.bif_96e;
    }
    if p.platform_51 {
        return !p.platform_54 || !p.power.gpu_94c;
    }
    !p.power.gpu_94c && (!s.bif_96e || p.platform_54)
}
fn set_4a8<B: RegisterIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &LoadState,
    enabled: bool,
) -> Result<(), NvStatus> {
    if p.power.gpu_5420 {
        return Ok(());
    }
    let selected = enabled || predicate_430(p, s) || !p.platform_55;
    // +0x728=_nv017074 always precedes the 0x88150 update.
    rmw(io, 0x8b980, 0xff0000, if selected { 0 } else { 0x20000 })?;
    rmw(io, 0x88150, 0x100, if selected { 0x100 } else { 0 })
}
/// Execute all parent control flow. Backend-required children must be implemented
/// to complete it. Checked register faults stop with earlier state/writes retained;
/// no rollback or Ready state is implied by this callback returning success.
pub fn state_load_core<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
    flags: u32,
) -> Result<(), NvStatus> {
    power::apply_power_policy(io, &p.power, &mut s.power)?;
    // +0x4f0=_nv017590 -> +0x500=_nv017587.
    rmw(io, 0x8b940, 0x1f, 2)?;
    rmw(io, 0x8c384, 0, 0xc0000004)?;
    rmw(io, 0x88708, 0, 1)?;
    if flags & 4 != 0 {
        crate::discard::status(aspm::begin(io, p, s)?);
        rmw(io, 0x88064, 3, 0)?;
    }
    // +0x200=_nv017110 checks MC enable. Original asserts if bit5 is clear;
    // this standalone implementation fails instead of continuing past assertion.
    if io.read32(0x200)? & 0x20 == 0 {
        return Err(NvStatus(0x40));
    }
    // +0x330=_nv017287, modifiers +0x5a8=_nv017313 and +0x5b0=_nv017315
    // are both original no-ops on this exact GV100 binding.
    io.write32(0x88484, 0x11b)?;
    // +0x600=_nv017302 returns ffff if !bif_952, which parent ignores.
    if s.bif_952 {
        rmw(io, 0x88484, 0, 2)?;
        rmw(io, 0x8841c, 0, 0x800000)?;
    }
    // These two configuration-read failures are the parent's fatal ffff path.
    let cap = io.read32(0x8807c).map_err(|source| {
        crate::note::mapped(
            "src/nvidia/src/gpu/gv100_load.rs:194",
            NvStatus(0xffff),
            source,
        )
    })?;
    if cap & 0x20 != 0 && !p.platform_58 {
        let old = io.read32(0x88080).map_err(|source| {
            crate::note::mapped(
                "src/nvidia/src/gpu/gv100_load.rs:196",
                NvStatus(0xffff),
                source,
            )
        })?;
        io.write32(0x88080, old | 0x100)?;
    }
    if predicate_424(p, s) && !p.power.gpu_5420 {
        rmw(io, 0x88150, 0, 0x80)?;
    }
    if predicate_430(p, s) {
        set_4a8(io, p, s, true)?;
        s.bif_95e = true;
        s.bif_969 = true;
    }
    // +0x788=_nv017329 returns zero; no hardware or software work.
    if !p.gpu_2068_present || !p.gpu_2068_330 || !s.power.gpu_2068_33f {
        let mode = if s.bif_956 {
            4
        } else if s.power.bif_955 {
            3
        } else if s.power.bif_954 {
            2
        } else {
            1
        };
        crate::discard::status(link::select_link_mode(io, p, s, mode)?);
    }
    let enabled = if p.platform_4e {
        let count = p.linked_gpu_count.ok_or(NvStatus::NOT_SUPPORTED)?;
        count > 1 || p.gpu_947 || p.gpu_1e60_4d
    } else {
        p.gpu_1e60_4d
    };
    rmw(io, 0x88150, 0x6000000, if enabled { 0x6000000 } else { 0 })?;
    // +0x278=_nv017173. Its original read failure logs and returns; checked
    // backend failure stops here, preserving the known partial state.
    rmw(io, 0x8814c, 0, 0x80000000)?;
    if p.gpu_916 {
        crate::discard::status(io.read32(0x88144)?);
        io.write32(0x88144, 0x120)?;
    }
    register_policy::apply(
        io,
        &mut s.register_policy,
        &mut s.error.gpu_6d90,
        register_policy::Region::Bif,
    )?;
    if s.bif_977 && p.gpu_22c8_11d8_present {
        register_policy::child_callback_108(&mut s.register_policy);
    }
    crate::discard::status(error_init::initialize(io, p, s)?);
    crate::discard::status(l1ss::configure(io, p, s)?);
    // +0x1e0=_nv017808.
    rmw(
        io,
        0x88144,
        0x10000ff,
        0x30 | ((u32::from(p.gpu_6d47) & 1) << 24),
    )?;
    rmw(io, 0x88658, 0, 0xf00)?;
    register_policy::apply(
        io,
        &mut s.register_policy,
        &mut s.error.gpu_6d90,
        register_policy::Region::BifAux,
    )?;
    rmw(io, 0x8b8c0, 4, 0)?;
    // GPU+0x2058 is ClockManager classbcadd3. Its selected GV100 +0x1e8
    // callback is _nv021132 (return only), not neighboring _nv021131's MMIO.
    // Both presence branches therefore have no operation at this point.
    detect_platform_65(io, p, s)?;
    program_platform_substates(io, p, s)?;
    if s.bif_96a {
        set_4a8(io, p, s, false)?;
        s.bif_96a = false;
    }
    // +0x6d0=_nv017067 and +0x6f8=_nv017561 are proven no-ops.
    if s.bif_973 {
        rmw(io, 0x8b800, 0xf8000000, 0xa0000000)?;
    }
    Ok(())
}

fn set_4a0<B: RegisterIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &LoadState,
    enabled: bool,
) -> Result<(), NvStatus> {
    if p.power.gpu_5420 {
        return Ok(());
    }
    let selected = enabled || predicate_424(p, s);
    rmw(io, 0x88150, 0x80, if selected { 0x80 } else { 0 })
}
#[path = "gv100_access.rs"]
pub mod access;
#[path = "gv100_aspm.rs"]
pub mod aspm;
#[path = "gv100_error_init.rs"]
pub mod error_init;
#[path = "gv100_l1ss.rs"]
pub mod l1ss;
#[path = "gv100_link.rs"]
pub mod link;
#[path = "gv100_register_policy.rs"]
pub mod register_policy;

fn detect_platform_65<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
) -> Result<(), NvStatus> {
    if p.gpu_4de6
        && p.power.gpu_94c
        && s.bif_981
        && !s.platform_65
        && io.read32(0x880a0)? & 0x400 != 0
    {
        s.platform_65 = true;
    }
    Ok(())
}
fn program_platform_substates<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &LoadState,
) -> Result<(), NvStatus> {
    if !s.platform_65 {
        if !p.gpu_4de5 {
            rmw(io, 0x88a20, 0, 0x100)?;
        }
        return Ok(());
    }
    // _nv054326 tests architectures0x120/impl0,4,6. Original _nv031281
    // identifies GV100 as0x140/impl0, so its special-device clear branch is dead.
    let config = io.read32(0x880a0)? | 0x400;
    io.write32(0x880a0, config)?;
    let value = (config & 0xe3ffe3ff) | 0x17ff17ff;
    io.write32(0x88254, value)?;
    io.write32(0x88a14, (value & 0xe000e000) | 0x08280828)?;
    io.write32(0x88a1c, 0x800100fa)?;
    let latency = if !p.gpu_1f70_present || p.gpu_1f70_190a {
        100
    } else {
        30
    };
    // Parent _nv017634 ignores this executed child's return status, including
    // actual clock timeout. Availability/safety-cap errors still propagate.
    crate::discard::status(program_substate_timing(
        io,
        s.platform_65,
        latency,
        2,
        latency,
        2,
    )?);
    Ok(())
}
/// Exact _nv017819 programming and bounded status poll. Requires platform65
/// already established by the caller. Partial writes are retained on any failure.
/// The configured original clock must be implemented by the backend.
pub fn program_substate_timing<B: LoadIo>(
    io: &mut B,
    platform_65: bool,
    a: u32,
    b: u32,
    c: u32,
    d: u32,
) -> Result<NvStatus, NvStatus> {
    if !platform_65 {
        return Ok(NvStatus::NOT_SUPPORTED);
    }
    let old = io.read32(0x88a10)?;
    io.write32(
        0x88a10,
        (old & 0xe000e000) | (a & 0x3ff) | ((b & 7) << 10) | ((c & 0x3ff) << 16) | ((d & 7) << 26),
    )?;
    rmw(io, 0x88a20, 0, 1)?;
    let budget = io.begin_bif_timeout()?;
    let mut status = NvStatus::OK;
    for _ in 0..budget.get() {
        if io.read32(0x88a20)? & 1 == 0 {
            return Ok(status);
        }
        status = io.check_bif_timeout(0x2a3)?;
        if status == NvStatus(0x65) {
            return Ok(status);
        }
    }
    Err(POLL_BUDGET_EXHAUSTED)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::BTreeMap, vec, vec::Vec};
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        Read(u32),
        Write(u32, u32),
        ClockPool,
        UpstreamWrite(access::PciAddress, u32, u32),
        PolicyNow,
        PolicyArm(aspm::ScheduleRequest),
        StartTimeout,
        StartTimeoutWith(u32, u32),
        CheckTimeout(u32),
        PciPresent(access::PciAddress),
        PciConfig(access::PciAddress, u32),
    }
    struct Io {
        regs: BTreeMap<u32, u32>,
        trace: Vec<Event>,
        fail_read: Option<u32>,
        clear_after: Option<usize>,
        poll_reads: usize,
        timer_status: Result<NvStatus, NvStatus>,
        budget: NonZeroU32,
        pci_present: Result<bool, NvStatus>,
        auto_link_clear: bool,
        config_sequence: Vec<u32>,
        config_reads: usize,
        root_config: Result<Option<u32>, NvStatus>,
        root_read_count: usize,
        root_fail_at: Option<usize>,
        fail_write: Option<u32>,
        fail_operation: Option<usize>,
        operation_count: usize,
        upstream_write: Result<NvStatus, NvStatus>,
        policy_now: Result<aspm::TimerRead, NvStatus>,
        policy_arm: Result<NvStatus, NvStatus>,
    }
    impl Io {
        fn new() -> Self {
            Self {
                regs: BTreeMap::from([(0x200, 0x20), (0x88088, 1 << 16)]),
                trace: Vec::new(),
                fail_read: None,
                clear_after: None,
                poll_reads: 0,
                timer_status: Ok(NvStatus(0x65)),
                budget: NonZeroU32::new(4).unwrap(),
                pci_present: Ok(true),
                auto_link_clear: false,
                config_sequence: Vec::new(),
                config_reads: 0,
                root_config: Ok(Some(15)),
                root_read_count: 0,
                root_fail_at: None,
                fail_write: None,
                fail_operation: None,
                operation_count: 0,
                upstream_write: Err(NvStatus::NOT_SUPPORTED),
                policy_now: Ok(aspm::TimerRead::Value(100)),
                policy_arm: Err(NvStatus::NOT_SUPPORTED),
            }
        }
    }
    impl RegisterIo for Io {
        fn read32(&mut self, o: u32) -> Result<u32, NvStatus> {
            self.trace.push(Event::Read(o));
            let operation = self.operation_count;
            self.operation_count += 1;
            if self.fail_operation == Some(operation) {
                return Err(NvStatus(0x51));
            }
            if o == 0x88088 {
                let n = self.config_reads;
                self.config_reads += 1;
                if let Some(value) = self.config_sequence.get(n) {
                    return Ok(*value);
                }
            }
            if o == 0x8c040 && self.auto_link_clear {
                let value = self.regs.get(&o).copied().unwrap_or(0);
                self.regs.insert(o, value & !31);
            }
            if o == 0x88a20 && self.regs.get(&o).copied().unwrap_or(0) & 1 != 0 {
                self.poll_reads += 1;
                if self.clear_after == Some(self.poll_reads) {
                    self.regs.insert(o, self.regs[&o] & !1);
                }
            }
            if self.fail_read == Some(o) {
                Err(NvStatus(0x51))
            } else {
                Ok(*self.regs.get(&o).unwrap_or(&0))
            }
        }
        fn write32(&mut self, o: u32, v: u32) -> Result<(), NvStatus> {
            self.trace.push(Event::Write(o, v));
            let operation = self.operation_count;
            self.operation_count += 1;
            if self.fail_operation == Some(operation) {
                return Err(NvStatus(0x51));
            }
            if self.fail_write == Some(o) {
                return Err(NvStatus(0x51));
            }
            self.regs.insert(o, v);
            Ok(())
        }
    }
    impl PowerIo for Io {
        fn vbios_device_id(&mut self) -> Result<u16, NvStatus> {
            Ok(0x1234)
        }
        fn fuse_policy(&mut self, _key: u32) -> Result<power::FusePolicy, NvStatus> {
            Ok(power::FusePolicy::Value(0))
        }
        fn fuse_write_57c(&mut self) -> Result<NvStatus, NvStatus> {
            Ok(NvStatus::OK)
        }
    }
    impl crate::gpu::clock_pool::Io for Io {
        fn current_pool(&mut self) -> Result<Option<crate::gpu::clock_pool::PoolId>, NvStatus> {
            self.trace.push(Event::ClockPool);
            Err(NvStatus::NOT_SUPPORTED)
        }
        fn pool(
            &mut self,
            _: crate::gpu::clock_pool::PoolId,
        ) -> Result<&mut crate::gpu::clock_pool::Pool, NvStatus> {
            Err(NvStatus::NOT_SUPPORTED)
        }
        fn node(
            &mut self,
            _: crate::gpu::clock_pool::NodeId,
        ) -> Result<&mut crate::gpu::clock_pool::Node, NvStatus> {
            Err(NvStatus::NOT_SUPPORTED)
        }
        fn object(
            &mut self,
            _: crate::gpu::clock_pool::ObjectId,
        ) -> Result<&mut crate::gpu::clock_pool::Object, NvStatus> {
            Err(NvStatus::NOT_SUPPORTED)
        }
        fn deactivate(
            &mut self,
            _: crate::gpu::clock_pool::ObjectId,
            _: crate::gpu::clock_pool::MethodId,
        ) -> Result<(), NvStatus> {
            Err(NvStatus::NOT_SUPPORTED)
        }
    }
    impl LoadIo for Io {
        fn pci_function_present(&mut self, address: access::PciAddress) -> Result<bool, NvStatus> {
            self.trace.push(Event::PciPresent(address));
            self.pci_present
        }
        fn read_pci_config32(
            &mut self,
            address: access::PciAddress,
            offset: u32,
        ) -> Result<Option<u32>, NvStatus> {
            self.trace.push(Event::PciConfig(address, offset));
            let index = self.root_read_count;
            self.root_read_count += 1;
            if self.root_fail_at == Some(index) {
                return Err(NvStatus(0x51));
            }
            self.root_config
        }
        fn write_owned_upstream_config32(
            &mut self,
            address: access::PciAddress,
            offset: u32,
            value: u32,
        ) -> Result<NvStatus, NvStatus> {
            self.trace
                .push(Event::UpstreamWrite(address, offset, value));
            if self.upstream_write == Ok(NvStatus::OK) {
                self.root_config = Ok(Some(value));
            }
            self.upstream_write
        }
        fn bif_policy_timer_now_ns(&mut self) -> Result<aspm::TimerRead, NvStatus> {
            self.trace.push(Event::PolicyNow);
            self.policy_now
        }
        fn arm_owned_bif_policy_callback(
            &mut self,
            request: aspm::ScheduleRequest,
        ) -> Result<NvStatus, NvStatus> {
            self.trace.push(Event::PolicyArm(request));
            self.policy_arm
        }
        fn begin_bif_timeout(&mut self) -> Result<NonZeroU32, NvStatus> {
            self.trace.push(Event::StartTimeout);
            Ok(self.budget)
        }
        fn begin_bif_timeout_with(
            &mut self,
            interval: u32,
            flags: u32,
        ) -> Result<NonZeroU32, NvStatus> {
            self.trace.push(Event::StartTimeoutWith(interval, flags));
            Ok(self.budget)
        }
        fn check_bif_timeout(&mut self, line: u32) -> Result<NvStatus, NvStatus> {
            self.trace.push(Event::CheckTimeout(line));
            self.timer_status
        }
    }
    fn inputs() -> LoadInputs {
        let mut raw = vec![0; 0x69e8];
        raw[0x915] = 1;
        LoadInputs {
            runtime_variant: crate::gpu::RuntimeVariant::PfMonolithic,
            clock_manager: None,
            gpu_9a8: false,
            access: access::AccessInputs::decode_original_layout(&raw, None).unwrap(),
            upstream: l1ss::Upstream::decode_original_layout(&raw, &[0; 0x67]).unwrap(),
            gpu_4de4: false,
            power: PowerInputs::decode_original_layout(&vec![0; 0x5421], &[0; 0x67], &[0; 0x70])
                .unwrap(),
            gpu_916: false,
            gpu_943: false,
            gpu_944: false,
            gpu_945: false,
            gpu_946: false,
            gpu_947: false,
            gpu_2457: false,
            gpu_6d47: 0,
            gpu_4de5: false,
            gpu_4de6: false,
            gpu_1f70_present: false,
            gpu_1f70_190a: false,
            platform_4e: false,
            platform_4f: false,
            platform_50: false,
            platform_51: false,
            platform_53: false,
            platform_54: false,
            platform_55: false,
            platform_58: false,
            gpu_1e60_4d: false,
            gpu_2068_present: false,
            gpu_2068_330: false,
            gpu_22c8_11d8_present: true,
            linked_gpu_count: None,
        }
    }
    fn state() -> LoadState {
        LoadState {
            register_policy: register_policy::State::decode_original_layout(
                &vec![0; 0x6dca],
                None,
                None,
            )
            .unwrap(),
            l1ss: l1ss::L1ssState::decode_original_layout(&vec![0; 0x9ec]).unwrap(),
            policy: aspm::PolicyState::decode_original_layout(&vec![0; 0xa34]).unwrap(),
            error: error_init::ErrorState::decode_original_layout(
                &vec![0; 0x6d94],
                &vec![0; 0x9f4],
            )
            .unwrap(),
            power: PowerState::decode_original_layout(&vec![0; 0xa3c], &[0; 0x340], &[0; 0x14f])
                .unwrap(),
            bif_952: false,
            bif_956: false,
            bif_95b: false,
            bif_95c: false,
            bif_95e: false,
            bif_969: false,
            bif_96a: false,
            bif_96d: true,
            bif_96e: true,
            bif_973: false,
            bif_977: true,
            bif_981: false,
            platform_65: false,
            bif_9a8: 0,
            bif_9ac: 0,
            bif_12c8: false,
            bif_12c9: false,
        }
    }
    #[test]
    fn parent_policy_write_order_and_selected_child_noop() {
        let mut io = Io::new();
        let mut s = state();
        state_load_core(&mut io, &inputs(), &mut s, 4).unwrap();
        assert!(!io.trace.contains(&Event::ClockPool));
        let first = io
            .trace
            .iter()
            .position(|e| *e == Event::Write(0x884e8, 0x44))
            .unwrap();
        let pre_second = io
            .trace
            .iter()
            .position(|e| *e == Event::Write(0x88658, 0xf04))
            .unwrap();
        let second = io
            .trace
            .iter()
            .position(|e| *e == Event::Write(0x8e000, 0x4b))
            .unwrap();
        assert!(first < pre_second && pre_second < second);
        assert!(!io
            .trace
            .iter()
            .any(|e| matches!(e, Event::Write(0x884ec, _))));
        assert_eq!(io.regs[&0x8b940], 2);
        assert_eq!(io.regs[&0x8c384], 0xc0000005);
        assert_eq!(io.regs[&0x88708], 1);
        assert_eq!(io.regs[&0x8814c], 0x80000000);
        assert_eq!(io.regs[&0x88144], 0x30);
        assert_eq!(io.regs[&0x88658], 0xf04);
    }
    #[test]
    fn fatal_configuration_errors_map_to_original_parent_status() {
        for offset in [0x8807c, 0x88080] {
            let mut io = Io::new();
            io.regs.insert(0x8807c, 0x20);
            io.fail_read = Some(offset);
            assert_eq!(
                state_load_core(&mut io, &inputs(), &mut state(), 0),
                Err(NvStatus(0xffff))
            );
            assert_eq!(io.trace.last(), Some(&Event::Read(offset)));
        }
    }
    #[test]
    fn capability_skip_group_requirements_and_late_register_programming() {
        let mut io = Io::new();
        let mut p = inputs();
        let mut s = state();
        p.platform_4e = true;
        p.linked_gpu_count = None;
        assert_eq!(
            state_load_core(&mut io, &p, &mut s, 0),
            Err(NvStatus::NOT_SUPPORTED)
        );
        p.linked_gpu_count = Some(2);
        p.gpu_916 = true;
        p.gpu_6d47 = 1;
        p.platform_55 = true;
        s.bif_952 = true;
        s.bif_973 = true;
        s.bif_96a = true;
        let mut io = Io::new();
        state_load_core(&mut io, &p, &mut s, 0).unwrap();
        assert_eq!(io.regs[&0x88484] & 2, 2);
        assert_eq!(io.regs[&0x8841c] & 0x800000, 0x800000);
        assert_eq!(io.regs[&0x88144], 0x1000130);
        assert_eq!(io.regs[&0x88150] & 0x6000100, 0x6000000);
        assert_eq!(io.regs[&0x8b980] & 0xff0000, 0x20000);
        assert_eq!(io.regs[&0x8b800], 0xa0000000);
        assert!(!s.bif_96a);
    }
    #[test]
    fn branch_predicates_publish_95e_969_and_program_both_children() {
        let mut io = Io::new();
        let mut s = state();
        s.bif_95b = true;
        s.bif_95c = true;
        state_load_core(&mut io, &inputs(), &mut s, 0).unwrap();
        assert!(s.bif_95e && s.bif_969);
        assert_eq!(io.regs[&0x88150] & 0x180, 0x180);
        let mut io = Io::new();
        let mut p = inputs();
        p.power.gpu_5420 = true;
        let mut s = state();
        s.bif_95b = true;
        s.bif_95c = true;
        state_load_core(&mut io, &p, &mut s, 0).unwrap();
        assert!(s.bif_95e && s.bif_969);
        assert_eq!(io.regs[&0x88150] & 0x180, 0);
    }
    #[test]
    fn timing_poll_order_success_actual_expiry_and_safety_exhaustion_are_distinct() {
        let mut suppressed = Io::new();
        assert_eq!(
            program_substate_timing(&mut suppressed, false, 100, 2, 100, 2),
            Ok(NvStatus::NOT_SUPPORTED)
        );
        assert!(suppressed.trace.is_empty());
        let mut io = Io::new();
        io.clear_after = Some(2);
        io.timer_status = Ok(NvStatus::OK);
        assert_eq!(
            program_substate_timing(&mut io, true, 100, 2, 100, 2),
            Ok(NvStatus::OK)
        );
        assert_eq!(io.regs[&0x88a10], 0x08640864);
        assert_eq!(
            io.trace,
            vec![
                Event::Read(0x88a10),
                Event::Write(0x88a10, 0x08640864),
                Event::Read(0x88a20),
                Event::Write(0x88a20, 1),
                Event::StartTimeout,
                Event::Read(0x88a20),
                Event::CheckTimeout(0x2a3),
                Event::Read(0x88a20)
            ]
        );
        let mut io = Io::new();
        assert_eq!(
            program_substate_timing(&mut io, true, 30, 2, 30, 2),
            Ok(NvStatus(0x65))
        );
        assert_eq!(io.poll_reads, 1);
        let mut io = Io::new();
        io.timer_status = Ok(NvStatus::OK);
        assert_eq!(
            program_substate_timing(&mut io, true, 30, 2, 30, 2),
            Err(POLL_BUDGET_EXHAUSTED)
        );
        assert_eq!(io.poll_reads, 4);
        assert_ne!(POLL_BUDGET_EXHAUSTED, NvStatus(0x65));
        assert_eq!(io.regs[&0x88a20] & 1, 1);
        let mut io = Io::new();
        io.timer_status = Err(NvStatus::NOT_SUPPORTED);
        assert_eq!(
            program_substate_timing(&mut io, true, 30, 2, 30, 2),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.poll_reads, 1);
    }
    #[test]
    fn platform_detection_and_both_substate_latency_branches() {
        for (present, flag, latency) in [(false, false, 100), (true, true, 100), (true, false, 30)]
        {
            let mut io = Io::new();
            io.regs.insert(0x880a0, 0x400);
            let mut p = inputs();
            p.gpu_4de6 = true;
            p.power.gpu_94c = true;
            p.gpu_1f70_present = present;
            p.gpu_1f70_190a = flag;
            let mut s = state();
            s.bif_981 = true;
            state_load_core(&mut io, &p, &mut s, 0).unwrap();
            assert!(s.platform_65);
            assert_eq!(io.regs[&0x88484], 0x11b);
            assert_eq!(io.regs[&0x88254], 0x17ff17ff);
            assert_eq!(io.regs[&0x88a14], 0x08280828);
            assert_eq!(io.regs[&0x88a1c], 0x800100fa);
            assert_eq!(io.regs[&0x88a10], (latency << 16) | latency | 0x08000800);
            assert!(io.trace.contains(&Event::CheckTimeout(0x2a3)));
        }
        let mut io = Io::new();
        let mut p = inputs();
        p.gpu_4de5 = true;
        state_load_core(&mut io, &p, &mut state(), 0).unwrap();
        assert!(!io.trace.contains(&Event::Read(0x88a20)));
    }
    #[test]
    fn link_training_success_orders_three_phases_and_restores_controls() {
        let mut io = Io::new();
        io.auto_link_clear = true;
        io.timer_status = Ok(NvStatus::OK);
        io.config_sequence = vec![0x410000, 0x410000, 0x420000, 0x420000];
        io.regs.insert(0x8b8c0, 0x10);
        let mut p = inputs();
        p.platform_55 = true;
        let mut s = state();
        s.power.bif_954 = true;
        assert_eq!(
            link::select_link_mode(&mut io, &p, &mut s, 2),
            Ok(NvStatus::OK)
        );
        assert_eq!(s.bif_9a8, 2);
        assert_eq!(s.bif_9ac, 0);
        assert_eq!(io.regs[&0x8b8c0], 0x10);
        assert_eq!(io.regs[&0x88150] & 0x180, 0);
        assert_eq!(
            io.trace
                .iter()
                .filter(|e| **e == Event::StartTimeout)
                .count(),
            2
        );
        let checks: Vec<_> = io
            .trace
            .iter()
            .filter_map(|e| {
                if let Event::CheckTimeout(line) = e {
                    Some(*line)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(checks, [0x4fc, 0x549, 0x55b, 0x57f]);
        assert!(io.trace.contains(&Event::Write(0x8c040, 0x540001)));
    }
    #[test]
    fn eleven_link_retries_keep_target_and_failure_restores_saved_register() {
        let mut io = Io::new();
        io.auto_link_clear = true;
        io.timer_status = Ok(NvStatus::OK);
        io.budget = NonZeroU32::new(32).unwrap();
        io.regs.insert(0x88088, 0x410000);
        io.regs.insert(0x8b8c0, 0x1230);
        let mut p = inputs();
        p.platform_55 = true;
        let mut s = state();
        s.power.bif_954 = true;
        s.bif_9ac = u32::MAX;
        assert_eq!(
            link::select_link_mode(&mut io, &p, &mut s, 2),
            Ok(NvStatus(0xffff))
        );
        assert_eq!(s.bif_9a8, 1);
        assert_eq!(s.bif_9ac, 0);
        assert_eq!(io.regs[&0x8b8c0], 0x1230);
        let triggers: Vec<_> = io
            .trace
            .iter()
            .filter(|e| matches!(e,Event::Write(0x8c040,v) if *v&15==1))
            .collect();
        assert_eq!(triggers.len(), 11);
        assert!(triggers
            .iter()
            .all(|e| **e == Event::Write(0x8c040, 0x540001)));
        assert_eq!(io.regs[&0x8c040] & 0xc0000, 0x80000);
    }
    #[test]
    fn link_access_unavailable_modes_and_safety_expiry_are_distinct() {
        let mut io = Io::new();
        io.pci_present = Err(NvStatus::NOT_SUPPORTED);
        let mut p = inputs();
        p.access.gpu_908 = 0x100;
        p.access.gpu_69e4 = 3;
        assert_eq!(
            link::select_link_mode(&mut io, &p, &mut state(), 1),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.trace, [Event::PciPresent(p.access.pci)]);
        let mut io = Io::new();
        let mut s = state();
        assert_eq!(
            link::train_link(&mut io, &inputs(), &mut s, 2),
            Ok(NvStatus::OK)
        );
        assert!(io.trace.is_empty());
        let mut io = Io::new();
        io.timer_status = Ok(NvStatus::OK);
        io.budget = NonZeroU32::new(1).unwrap();
        assert_eq!(
            link::train_link(&mut io, &inputs(), &mut state(), 1),
            Err(POLL_BUDGET_EXHAUSTED)
        );
        assert_eq!(io.regs[&0x8b8c0] & 4, 4);
        let mut io = Io::new();
        io.timer_status = Ok(NvStatus(0x65));
        let mut s = state();
        s.power.bif_954 = true;
        assert_eq!(
            link::train_link(&mut io, &inputs(), &mut s, 2),
            Ok(NvStatus(0xffff))
        );
        assert_eq!(s.bif_9ac, 1);
        assert_eq!(io.regs[&0x8b8c0], 0);
    }
    #[test]
    fn link_mode_and_lane_masks_match_original_table_for_all_selected_modes() {
        for mode in 1..=3 {
            for (lanes, bits) in [
                (1, 0x700000),
                (2, 0x600000),
                (4, 0x500000),
                (8, 0x400000),
                (3, 0),
            ] {
                let mut io = Io::new();
                io.auto_link_clear = true;
                io.regs.insert(0x88088, (lanes << 20) | (mode << 16));
                let mut s = state();
                s.power.bif_954 = true;
                s.power.bif_955 = true;
                let speed = match mode {
                    1 => 0x80000,
                    2 => 0x40000,
                    _ => 0,
                };
                assert_eq!(
                    link::train_link(&mut io, &inputs(), &mut s, mode),
                    Ok(NvStatus::OK)
                );
                assert!(io.trace.contains(&Event::Write(0x8c040, bits | speed)));
            }
        }
    }
    #[test]
    fn access_status_precedence_and_all_software_authorizations() {
        let mut p = inputs();
        p.access.gpu_908 = 0x100;
        assert_eq!(
            access::validate(&mut Io::new(), &p.access),
            Ok(NvStatus(0x11))
        );
        for selector in 0..6 {
            let mut p = inputs();
            p.access.gpu_908 = 0x100;
            match selector {
                0 => p.access.gpu_908 = 0xff000001,
                1 => p.access.gpu_69e4 = 1,
                2 => p.access.gpu_963 = true,
                3 => p.access.peer_2430_100 = true,
                4 => p.access.gpu_949 = true,
                _ => p.access.gpu_90c = true,
            }
            let mut io = Io::new();
            assert_eq!(access::validate(&mut io, &p.access), Ok(NvStatus::OK));
            assert!(io.trace.is_empty());
        }
        for selector in 0..3 {
            let mut p = inputs();
            p.access.gpu_915 = false;
            match selector {
                0 => p.access.gpu_917 = true,
                1 => p.access.gpu_918 = 0x100,
                _ => p.access.gpu_926 = true,
            }
            assert_eq!(
                access::validate(&mut Io::new(), &p.access),
                Ok(NvStatus(0x10))
            );
        }
        let mut p = inputs();
        p.access.gpu_915 = false;
        assert_eq!(
            access::validate(&mut Io::new(), &p.access),
            Ok(NvStatus(0xf))
        );
    }
    #[test]
    fn access_os_query_order_and_unavailability_are_preserved() {
        let mut p = inputs();
        p.access.gpu_908 = 0x100;
        p.access.gpu_69e4 = 3;
        let mut io = Io::new();
        io.pci_present = Ok(false);
        assert_eq!(access::validate(&mut io, &p.access), Ok(NvStatus(0x11)));
        assert_eq!(io.trace, [Event::PciPresent(p.access.pci)]);
        p.access.gpu_963 = true;
        assert_eq!(access::validate(&mut io, &p.access), Ok(NvStatus::OK));
        io.pci_present = Err(NvStatus::NOT_SUPPORTED);
        assert_eq!(
            access::validate(&mut io, &p.access),
            Err(NvStatus::NOT_SUPPORTED)
        );
        p.access.gpu_908 = 0;
        let before = io.trace.len();
        assert_eq!(access::validate(&mut io, &p.access), Ok(NvStatus::OK));
        assert_eq!(io.trace.len(), before);
    }
    #[test]
    fn access_decoder_checks_optional_peer_and_preserves_packed_address() {
        let mut raw = vec![0; 0x69e8];
        raw[0x915] = 1;
        raw[0xd70..0xd78].copy_from_slice(&0x1122334455667788u64.to_le_bytes());
        let p = access::AccessInputs::decode_original_layout(&raw, None).unwrap();
        assert_eq!(
            p.pci,
            access::PciAddress {
                domain: 0x11223344,
                bus: 0x77,
                slot: 0x88,
                function: 0
            }
        );
        assert!(!p.peer_2430_100);
        raw[0x2430] = 1;
        assert!(access::AccessInputs::decode_original_layout(&raw, None).is_err());
        assert!(access::AccessInputs::decode_original_layout(&raw, Some(&[0; 0x100])).is_err());
        let mut peer = [0; 0x101];
        peer[0x100] = 1;
        assert!(
            access::AccessInputs::decode_original_layout(&raw, Some(&peer))
                .unwrap()
                .peer_2430_100
        );
        assert!(access::AccessInputs::decode_original_layout(&raw[..0x69e7], Some(&peer)).is_err());
    }
    fn upstream_inputs() -> LoadInputs {
        let mut p = inputs();
        p.gpu_2457 = true;
        p.upstream.valid = true;
        p.upstream.extended_config_supported = true;
        p.upstream.l1ss_capability = 0x100;
        p
    }
    #[test]
    fn l1ss_reads_all_upstream_words_then_writes_base_not_cached_enable_variants() {
        let p = upstream_inputs();
        let mut io = Io::new();
        let mut s = state();
        assert_eq!(l1ss::configure(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(
            io.trace,
            [
                Event::PciConfig(p.upstream.address, 0x100),
                Event::PciConfig(p.upstream.address, 0x104),
                Event::PciConfig(p.upstream.address, 0x108),
                Event::PciConfig(p.upstream.address, 0x10c),
                Event::Write(0x88260, 0x40320003)
            ]
        );
        assert_eq!(s.l1ss.capabilities, 15);
        assert_eq!(s.l1ss.bif_9c4, 0x4032000b);
        assert_eq!(s.l1ss.bif_9c8, 0x40320007);
        assert_eq!(s.l1ss.bif_9cc, 0x4032000f);
        assert!(s.l1ss.bif_9e6);
    }
    #[test]
    fn l1ss_disabled_status_override_timing_and_own_function_fallback() {
        let p = upstream_inputs();
        let mut io = Io::new();
        let mut s = state();
        s.l1ss.bif_95f = true;
        s.l1ss.bif_966 = true;
        s.l1ss.bif_9d8 = 0x2ab;
        s.l1ss.bif_9da = 5;
        assert_eq!(l1ss::configure(&mut io, &p, &mut s), Ok(NvStatus(0xffff)));
        assert_eq!(io.regs[&0x88260], 0xa2ab0003);
        assert_eq!(s.l1ss.bif_9c4, 0xa2ab0003);
        assert_eq!(s.l1ss.bif_9c8, 0xa2ab0003);
        assert_eq!(s.l1ss.bif_9cc, 0xa2ab0003);
        assert!(!s.l1ss.bif_9e6);
        let mut p = inputs();
        p.gpu_4de6 = true;
        p.power.gpu_94c = true;
        let mut io = Io::new();
        io.regs.insert(0x88260, 12);
        let mut s = state();
        s.bif_981 = true;
        assert_eq!(l1ss::configure(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(
            io.trace,
            [Event::Read(0x88260), Event::Write(0x88260, 0x40320000)]
        );
        assert_eq!(s.l1ss.bif_9cc, 0x4032000c);
    }
    #[test]
    fn l1ss_early_skip_metadata_absence_and_zero_caps_do_not_invent_success() {
        for which in 0..2 {
            let mut p = upstream_inputs();
            let mut s = state();
            let mut io = Io::new();
            io.root_config = Err(NvStatus::NOT_SUPPORTED);
            if which == 0 {
                p.gpu_4de4 = true
            } else {
                s.bif_969 = true
            };
            assert_eq!(l1ss::configure(&mut io, &p, &mut s), Ok(NvStatus::OK));
            assert!(io.trace.is_empty());
        }
        let mut p = upstream_inputs();
        p.upstream.valid = false;
        let mut io = Io::new();
        assert_eq!(
            l1ss::configure(&mut io, &p, &mut state()),
            Ok(NvStatus(0xffff))
        );
        assert!(io.trace.is_empty());
        p.upstream.valid = true;
        io.root_config = Ok(Some(0));
        assert_eq!(
            l1ss::configure(&mut io, &p, &mut state()),
            Ok(NvStatus(0xffff))
        );
        assert_eq!(io.root_read_count, 4);
        assert!(!io.trace.iter().any(|e| matches!(e, Event::Write(..))));
        p.upstream.l1ss_capability = 0xff4;
        let mut io = Io::new();
        assert_eq!(
            l1ss::configure(&mut io, &p, &mut state()),
            Err(NvStatus::INVALID_ARGUMENT)
        );
        assert!(io.trace.is_empty());
    }
    #[test]
    fn l1ss_upstream_read_failure_absent_device_and_write_failure_stay_distinct() {
        let p = upstream_inputs();
        for index in 0..4 {
            let mut io = Io::new();
            io.root_fail_at = Some(index);
            let mut s = state();
            assert_eq!(l1ss::configure(&mut io, &p, &mut s), Err(NvStatus(0x51)));
            assert_eq!(io.root_read_count, index + 1);
            assert!(!s.l1ss.bif_9e6);
            assert!(!io.trace.iter().any(|e| matches!(e, Event::Write(..))));
        }
        let mut io = Io::new();
        io.root_config = Ok(None);
        assert_eq!(
            l1ss::configure(&mut io, &p, &mut state()),
            Err(NvStatus(0x10))
        );
        let mut io = Io::new();
        io.fail_write = Some(0x88260);
        let mut s = state();
        assert_eq!(l1ss::configure(&mut io, &p, &mut s), Err(NvStatus(0x51)));
        assert_eq!(s.l1ss.bif_9cc, 0x4032000f);
        assert!(!s.l1ss.bif_9e6);
        let mut io = Io::new();
        io.root_config = Ok(Some(u32::MAX));
        assert_eq!(l1ss::configure(&mut io, &p, &mut state()), Ok(NvStatus::OK));
    }
    #[test]
    fn l1ss_bounded_snapshot_decoders_preserve_upstream_bdf_and_cached_state() {
        let mut gpu = vec![0; 0x24a8];
        gpu[0x2480..0x2484].copy_from_slice(&0x12345u32.to_le_bytes());
        gpu[0x2484] = 254;
        gpu[0x2485] = 31;
        gpu[0x2486] = 7;
        gpu[0x2487] = 1;
        gpu[0x24a4..0x24a8].copy_from_slice(&0xff0u32.to_le_bytes());
        let mut platform = [0; 0x49];
        platform[0x48] = 1;
        let p = l1ss::Upstream::decode_original_layout(&gpu, &platform).unwrap();
        assert_eq!(
            p.address,
            access::PciAddress {
                domain: 0x12345,
                bus: 254,
                slot: 31,
                function: 7
            }
        );
        assert!(p.valid && p.extended_config_supported);
        assert_eq!(p.l1ss_capability, 0xff0);
        assert!(l1ss::Upstream::decode_original_layout(&gpu[..0x24a7], &platform).is_err());
        assert!(l1ss::Upstream::decode_original_layout(&gpu, &platform[..0x48]).is_err());
        let mut bif = vec![0; 0x9ec];
        bif[0x9eb] = 1;
        bif[0x9e9] = 1;
        bif[0x9d8..0x9da].copy_from_slice(&0x2abu16.to_le_bytes());
        bif[0x9da] = 5;
        let s = l1ss::L1ssState::decode_original_layout(&bif).unwrap();
        assert_eq!(s.capabilities, 5);
        assert_eq!(s.bif_9d8, 0x2ab);
        assert_eq!(s.bif_9da, 5);
        assert!(l1ss::L1ssState::decode_original_layout(&bif[..0x9eb]).is_err());
    }
    #[test]
    fn l1ss_runtime_routes_do_not_apply_pf_pcie_predicate_to_vf() {
        let mut p = upstream_inputs();
        p.runtime_variant = crate::gpu::RuntimeVariant::Vf;
        let mut io = Io::new();
        assert_eq!(
            l1ss::configure(&mut io, &p, &mut state()),
            Ok(NvStatus(0xffff))
        );
        assert!(io.trace.is_empty());
        p.runtime_variant = crate::gpu::RuntimeVariant::PfKernelOnly;
        assert_eq!(l1ss::configure(&mut io, &p, &mut state()), Ok(NvStatus::OK));
        assert_eq!(io.root_read_count, 4);
    }
    #[test]
    fn error_init_exact_truncation_dual_function_enables_and_cache_values() {
        let mut io = Io::new();
        let mut s = state();
        s.error.bif_994 = 2;
        s.error.bif_97c = 1;
        s.error.bif_9ec = 1;
        io.regs.extend([
            (0x8d324, 0x11),
            (0x8d328, 0xdeadbeef),
            (0x88154, 0xdead0070),
            (0x137450, u32::MAX),
            (0x8a088, 0xabc00004),
            (0x8d100, 0x12345678),
        ]);
        assert_eq!(
            error_init::initialize(&mut io, &inputs(), &mut s),
            Ok(NvStatus::OK)
        );
        assert_eq!(s.error.bif_9f0, 0x32a);
        assert_eq!(io.regs[&0x8d328], 0x0101beef);
        assert_eq!(io.regs[&0x88154], 0xdead0020);
        assert_eq!(io.regs[&0x8a088], 0xabc00104);
        assert_eq!(io.regs[&0x88088] & 0x100, 0x100);
        assert_eq!(io.regs[&0x8d324], 0xfa1e);
        assert_eq!(s.error.bif_9b4, 0xfa1e);
        assert_eq!(s.error.bif_9bc, 0xdead0070);
        assert_eq!(s.error.bif_9b8, 0xdead0040);
        assert_eq!(s.error.bif_9b0, 0xfa5f);
        assert_eq!(s.error.bif_9c0, 0xfff0032a);
        assert!(s.error.bif_9e4);
        assert_eq!(io.regs[&0x8d100], 0x1234ffff);
        let read0 = io
            .trace
            .iter()
            .position(|e| *e == Event::Read(0x88088))
            .unwrap();
        let read1 = io
            .trace
            .iter()
            .position(|e| *e == Event::Read(0x8a088))
            .unwrap();
        let mc = io
            .trace
            .iter()
            .position(|e| *e == Event::Read(0x8c384))
            .unwrap();
        assert!(read0 < read1 && read1 < mc);
    }
    #[test]
    fn error_init_suppressed_core_still_executes_selected_wrapper_mask() {
        for (masked, expected) in [(false, 0x1234ffff), (true, 0x123400ff)] {
            let mut io = Io::new();
            io.regs.insert(0x8d100, 0x12345678);
            let mut p = inputs();
            p.gpu_4de4 = true;
            let mut s = state();
            s.error.bif_97b = masked;
            assert_eq!(
                error_init::initialize(&mut io, &p, &mut s),
                Ok(NvStatus::OK)
            );
            assert_eq!(
                io.trace,
                [Event::Read(0x8d100), Event::Write(0x8d100, expected)]
            );
            assert_eq!(s.error.bif_9f0, 0);
        }
    }
    #[test]
    fn error_init_clock_sequence_consumes_real_expiry_but_not_unavailable_cleanup() {
        let mut io = Io::new();
        io.regs.extend([
            (0x1370a0, 2),
            (0x1371c8, 0x10030003),
            (0x1371cc, 0x10030003),
            (0x137c04, 3),
        ]);
        let mut p = inputs();
        p.clock_manager = Some(error_init::ClockManagerSnapshot {
            pool_present: false,
        });
        error_init::initialize(&mut io, &p, &mut state()).unwrap();
        assert!(io.trace.contains(&Event::StartTimeoutWith(0x14, 0x82)));
        assert!(io.trace.contains(&Event::CheckTimeout(0xfe)));
        assert_eq!(io.regs[&0x1371c8], 0);
        assert_eq!(io.regs[&0x1371cc], 0);
        assert_eq!(io.regs[&0x137c10], 0x1001);
        assert_eq!(io.regs[&0x137c04], 0);
        let mut io = Io::new();
        p.clock_manager = Some(error_init::ClockManagerSnapshot { pool_present: true });
        assert_eq!(
            error_init::initialize(&mut io, &p, &mut state()),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.trace.last(), Some(&Event::ClockPool));
        assert!(!io.trace.contains(&Event::Read(0x8d324)));
        let mut io = Io::new();
        io.regs.insert(0x1370a0, 2);
        io.timer_status = Ok(NvStatus::OK);
        io.budget = NonZeroU32::new(2).unwrap();
        assert_eq!(
            error_init::initialize(&mut io, &p, &mut state()),
            Err(POLL_BUDGET_EXHAUSTED)
        );
        assert!(!io.trace.contains(&Event::Read(0x1371c8)));
    }
    #[test]
    fn error_init_policy_and_all_cached_enable_modes_follow_original_inputs() {
        for (enabled, disable, expected_mask) in [
            (false, false, 0x4f),
            (false, true, 0xf),
            (true, false, 0x4e),
            (true, true, 0),
        ] {
            let mut io = Io::new();
            let mut s = state();
            s.bif_95e = enabled;
            s.l1ss.bif_95f = disable;
            error_init::initialize(&mut io, &inputs(), &mut s).unwrap();
            assert_eq!(s.error.bif_9b0, expected_mask);
            assert_eq!(s.error.bif_9e4, !enabled);
        }
        let mut p = inputs();
        p.gpu_9a8 = true;
        let mut s = state();
        s.bif_95e = true;
        s.error.gpu_6d90 = u32::MAX;
        error_init::initialize(&mut Io::new(), &p, &mut s).unwrap();
        assert!(!s.bif_95e);
        assert_eq!(s.error.gpu_6d90, 0xfffffdff);
        assert!(s.error.bif_9e4);
    }
    #[test]
    fn error_init_every_checked_operation_failure_stops_without_followup() {
        let mut baseline = Io::new();
        let mut s = state();
        s.error.bif_994 = 2;
        error_init::initialize(&mut baseline, &inputs(), &mut s).unwrap();
        for fail in 0..baseline.operation_count {
            let mut io = Io::new();
            io.fail_operation = Some(fail);
            let mut s = state();
            s.error.bif_994 = 2;
            assert_eq!(
                error_init::initialize(&mut io, &inputs(), &mut s),
                Err(NvStatus(0x51))
            );
            assert_eq!(io.operation_count, fail + 1);
            assert!(matches!(
                io.trace.last(),
                Some(Event::Read(_) | Event::Write(..))
            ));
        }
    }
    #[test]
    fn error_init_decoders_require_actual_clock_pool_and_full_state_snapshots() {
        let mut clock = vec![0; 0x8a8];
        assert!(
            !error_init::ClockManagerSnapshot::decode_original_layout(&clock)
                .unwrap()
                .pool_present
        );
        clock[0x8a0] = 1;
        assert!(
            error_init::ClockManagerSnapshot::decode_original_layout(&clock)
                .unwrap()
                .pool_present
        );
        assert!(error_init::ClockManagerSnapshot::decode_original_layout(&clock[..0x8a7]).is_err());
        assert!(
            error_init::ErrorState::decode_original_layout(&vec![0; 0x6d93], &vec![0; 0x9f4])
                .is_err()
        );
        assert!(
            error_init::ErrorState::decode_original_layout(&vec![0; 0x6d94], &vec![0; 0x9f3])
                .is_err()
        );
    }
    fn aspm_inputs() -> LoadInputs {
        let mut p = inputs();
        p.upstream.valid = true;
        p.upstream.pcie_capability = 0x80;
        p
    }
    #[test]
    fn aspm_immediate_upstream_before_own_saves_prior_low_bits_and_only_replaces_bit1() {
        let mut p = aspm_inputs();
        let mut io = Io::new();
        io.upstream_write = Ok(NvStatus::OK);
        io.root_config = Ok(Some(0x87654321));
        io.regs.insert(0x88088, 0x12345679);
        let mut s = state();
        s.policy.control_a24 = 3;
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(s.policy.saved_up_a2c, 1);
        assert_eq!(s.policy.saved_down_a30, 1);
        assert_eq!(
            io.trace,
            [
                Event::PciConfig(p.upstream.address, 0x90),
                Event::UpstreamWrite(p.upstream.address, 0x90, 0x87654323),
                Event::Read(0x88088),
                Event::Write(0x88088, 0x1234567b)
            ]
        );
        s.policy.control_a24 = 0x23;
        s.policy.saved_up_a2c = 0;
        s.policy.saved_down_a30 = 2;
        io.trace.clear();
        aspm::begin(&mut io, &p, &mut s).unwrap();
        assert_eq!(
            io.trace[1],
            Event::UpstreamWrite(p.upstream.address, 0x90, 0x87654321)
        );
        assert_eq!(io.regs[&0x88088], 0x1234567b);
        p.runtime_variant = crate::gpu::RuntimeVariant::Vf;
        io.trace.clear();
        aspm::begin(&mut io, &p, &mut s).unwrap();
        assert!(!io
            .trace
            .iter()
            .any(|e| matches!(e, Event::PciConfig(..) | Event::UpstreamWrite(..))));
    }
    #[test]
    fn aspm_owned_write_unavailability_and_executed_failure_have_different_paths() {
        let p = aspm_inputs();
        let mut io = Io::new();
        let mut s = state();
        s.policy.control_a24 = 3;
        assert_eq!(
            aspm::begin(&mut io, &p, &mut s),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert!(matches!(io.trace.last(), Some(Event::UpstreamWrite(..))));
        assert!(!io.trace.contains(&Event::Read(0x88088)));
        let mut io = Io::new();
        io.upstream_write = Ok(NvStatus(0xffff));
        aspm::begin(&mut io, &p, &mut s).unwrap();
        assert!(io.trace.contains(&Event::Read(0x88088)));
        let mut io = Io::new();
        io.root_config = Ok(None);
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Err(NvStatus(0x10)));
        assert_eq!(io.trace.len(), 1);
        let mut io = Io::new();
        io.fail_read = Some(0x88088);
        s.policy.control_a24 = 1;
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Err(NvStatus(0x51)));
    }
    #[test]
    fn aspm_deferred_original_one_second_deadline_and_two_phase_callback_are_exact() {
        let mut p = inputs();
        let mut io = Io::new();
        io.policy_arm = Ok(NvStatus::OK);
        let mut s = state();
        s.policy.control_a24 = 0x101;
        s.policy.phase_a28 = 9;
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(s.policy.phase_a28, 0);
        assert_eq!(
            io.trace,
            [
                Event::PolicyNow,
                Event::PolicyArm(aspm::ScheduleRequest {
                    deadline_ns: 1_000_000_100,
                    parameter5: 1,
                    parameter6: 0
                })
            ]
        );
        p.access.gpu_90c = true;
        io.trace.clear();
        aspm::on_alarm(&mut io, &p, &mut s).unwrap();
        assert_eq!(s.policy.phase_a28, 0);
        assert_eq!(io.trace.len(), 2);
        p.access.gpu_90c = false;
        io.trace.clear();
        aspm::on_alarm(&mut io, &p, &mut s).unwrap();
        assert_eq!(s.policy.phase_a28, 1);
        assert_eq!(io.trace.len(), 2);
        io.trace.clear();
        aspm::on_alarm(&mut io, &p, &mut s).unwrap();
        assert_eq!(
            io.trace,
            [Event::Read(0x88088), Event::Write(0x88088, 0x10002)]
        );
    }
    #[test]
    fn aspm_timer_and_scheduler_unavailability_cannot_masquerade_as_executed_failures() {
        let p = inputs();
        let mut s = state();
        s.policy.control_a24 = 0x101;
        let mut io = Io::new();
        io.policy_now = Err(NvStatus::NOT_SUPPORTED);
        assert_eq!(
            aspm::begin(&mut io, &p, &mut s),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.trace, [Event::PolicyNow]);
        let mut io = Io::new();
        io.policy_now = Ok(aspm::TimerRead::ProviderFailure(NvStatus(0x10)));
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(io.trace, [Event::PolicyNow]);
        let mut io = Io::new();
        assert_eq!(
            aspm::begin(&mut io, &p, &mut s),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.trace.len(), 2);
        let mut io = Io::new();
        io.policy_arm = Ok(NvStatus(0x1a));
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(s.policy.phase_a28, 0);
        let mut io = Io::new();
        io.policy_now = Ok(aspm::TimerRead::Value(u64::MAX));
        assert_eq!(aspm::begin(&mut io, &p, &mut s), Ok(NvStatus::OK));
        assert_eq!(io.trace, [Event::PolicyNow]);
    }
    #[test]
    fn aspm_gpu_time_guard_and_policy_decoder_require_real_state() {
        let mut p = inputs();
        let mut s = state();
        s.policy.control_a24 = 0x101;
        p.access.gpu_915 = false;
        let mut io = Io::new();
        aspm::begin(&mut io, &p, &mut s).unwrap();
        assert!(io.trace.is_empty());
        let mut raw = vec![0; 0xa34];
        raw[0xa24..0xa28].copy_from_slice(&0x12345678u32.to_le_bytes());
        raw[0xa28] = 1;
        raw[0xa2c] = 3;
        raw[0xa30] = 2;
        let v = aspm::PolicyState::decode_original_layout(&raw).unwrap();
        assert_eq!(v.control_a24, 0x12345678);
        assert_eq!(v.phase_a28, 1);
        assert_eq!(v.saved_up_a2c, 3);
        assert_eq!(v.saved_down_a30, 2);
        assert!(aspm::PolicyState::decode_original_layout(&raw[..0xa33]).is_err());
    }
    struct AlarmVector {
        flags: u32,
        saved_up: u32,
        saved_down: u32,
        phase: u32,
        busy: u8,
        next_phase: u32,
        first: u8,
        second: u8,
        armed: u8,
    }
    mod alarm_oracle {
        include!("gv100_aspm_alarm_vectors.rs");
    }
    #[test]
    fn aspm_alarm_state_and_operations_match1152_literal_original_c_cases() {
        assert_eq!(alarm_oracle::VECTORS.len(), 1152);
        for v in alarm_oracle::VECTORS {
            let mut p = aspm_inputs();
            p.access.gpu_90c = v.busy != 0;
            let mut io = Io::new();
            io.upstream_write = Ok(NvStatus::OK);
            io.policy_arm = Ok(NvStatus::OK);
            let mut s = state();
            s.policy.control_a24 = v.flags;
            s.policy.saved_up_a2c = v.saved_up;
            s.policy.saved_down_a30 = v.saved_down;
            s.policy.phase_a28 = v.phase;
            aspm::on_alarm(&mut io, &p, &mut s).unwrap();
            assert_eq!(s.policy.phase_a28, v.next_phase);
            let actions: Vec<_> = io
                .trace
                .iter()
                .filter_map(|e| match e {
                    Event::UpstreamWrite(_, _, value) => Some(10 | u8::from(value & 2 != 0)),
                    Event::Write(0x88088, value) => Some(8 | u8::from(value & 2 != 0)),
                    _ => None,
                })
                .collect();
            let got = [
                actions.first().copied().unwrap_or(0),
                actions.get(1).copied().unwrap_or(0),
            ];
            assert_eq!(got, [v.first, v.second]);
            assert_eq!(
                io.trace
                    .iter()
                    .filter(|e| matches!(e, Event::PolicyArm(_)))
                    .count(),
                usize::from(v.armed)
            );
        }
    }
}
