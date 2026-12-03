extern crate std;
use super::*;
use crate::gpu::{
    bus_stage,
    engine_bodies::{self, Arguments, States},
    engine_construct::{self, child, child_present, Constructed},
    engine_live_support::{image, load, poke, Block, Call, Event, Image, Live},
    engine_set::{
        tests::{run_passes, Journal, World},
        Binding, EngineSet,
    },
    intr_init, kernel_mc, mc_init, mc_load,
    registers::RegisterIo,
    timer::{
        self,
        init::{Diagnostic, Selection, SystemTime},
    },
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    format,
    rc::Rc,
    string::{String, ToString},
    vec::Vec,
};

type Service<T> = Result<T, NvStatus>;

fn executed(status: u64) -> Service<ExecutedStatus> {
    Ok(ExecutedStatus::completed(NvStatus(status as u32)))
}

/// The platform of the bodies, answering every register access and callee
/// with what the original run recorded for the same callback, in order. A
/// request the original did not make at that point fails the test.
struct Replay {
    blocks: Vec<Block>,
    block: usize,
    cursor: usize,
    /// GPU child offset -> object present, from `engine_construct`.
    children: BTreeMap<u16, bool>,
    gpu: engine_construct::GpuFields,
    intr_3f7: bool,
    selection_24e: bool,
    mc_load_inputs: Service<mc_load::Inputs>,
    /// The pointer at 11d8 of the GPU+22c8 object (Lpwr) is set.
    lpwr_11d8: bool,
    /// The pointer at 11c0 of the GPU+22c8 object (Lpwr) is set (`_nv043154rm`).
    lpwr_11c0: bool,
    /// `KernelBif` (`GPU+0x1e90`) `_nv039138rm` return value (`None` if absent).
    kbif_bus_type: Option<u32>,
    observed: BTreeMap<u32, bool>,
    default_present: BTreeMap<u32, bool>,
    reads: usize,
    writes: usize,
    calls: usize,
}

impl Replay {
    fn place(&self) -> String {
        let block = &self.blocks[self.block];
        format!(
            "{:x} {} event {}",
            block.descriptor,
            block.slot.name(),
            self.cursor
        )
    }
    fn next(&mut self) -> Event {
        let event = self.blocks[self.block]
            .events
            .get(self.cursor)
            .cloned()
            .unwrap_or_else(|| panic!("{}: the original made no further request", self.place()));
        self.cursor += 1;
        event
    }
    fn call(&mut self, name: &str) -> Call {
        match self.next() {
            Event::Call(call) if call.name == name => {
                self.calls += 1;
                call
            }
            other => panic!(
                "{}: expected {name}, the original has {other:?}",
                self.place()
            ),
        }
    }
    /// A callee reached through an object's function table: any name.
    fn any_call(&mut self) -> Call {
        match self.next() {
            Event::Call(call) => {
                self.calls += 1;
                call
            }
            other => panic!(
                "{}: expected a call, the original has {other:?}",
                self.place()
            ),
        }
    }
    /// `_nv049786rm(GPU, key)`: the fixture of the oracle has no key.
    fn registry(&mut self, key: &str) -> Service<Result<u32, NvStatus>> {
        match self.next() {
            Event::Registry { key: found, status } if found == key => {
                assert_ne!(
                    status, 0,
                    "{key}: a present key needs its value in the oracle"
                );
                self.calls += 1;
                Ok(Err(NvStatus(status)))
            }
            other => panic!(
                "{}: expected registry {key}, the original has {other:?}",
                self.place()
            ),
        }
    }
    fn child(&self, offset: u16) -> Service<bool> {
        Ok(self.children[&offset])
    }
    fn unexpected<T>(&self, what: &str) -> Service<T> {
        panic!("{}: {what} is not on the original's path", self.place())
    }
    fn apply_body_u64(&self, base: u32, dst: &mut u64) {
        let mut buf = dst.to_le_bytes();
        for (_, ch) in self.blocks[self.block]
            .changes
            .iter()
            .filter(|(by_body, c)| *by_body && (base..base + 8).contains(&c.offset))
        {
            let start = (ch.offset - base) as usize;
            let n = ch.new.len().min(8 - start);
            buf[start..start + n].copy_from_slice(&ch.new[..n]);
        }
        *dst = u64::from_le_bytes(buf);
    }
}

impl RegisterIo for Replay {
    fn read32(&mut self, offset: u32) -> Service<u32> {
        match self.next() {
            Event::Read {
                offset: found,
                value,
            } if found == offset => {
                self.reads += 1;
                Ok(value)
            }
            other => panic!(
                "{}: read of {offset:x}, the original has {other:?}",
                self.place()
            ),
        }
    }
    fn write32(&mut self, offset: u32, value: u32) -> Service<()> {
        match self.next() {
            Event::Write {
                offset: found,
                value: expected,
            } if found == offset && expected == value => {
                self.writes += 1;
                Ok(())
            }
            other => panic!(
                "{}: write {offset:x} = {value:x}, the original has {other:?}",
                self.place()
            ),
        }
    }
}

impl Arguments for Replay {
    fn gpu_90f(&mut self) -> Service<u8> {
        Ok(self.gpu.gpu_90f)
    }
    fn gpu_e00(&mut self) -> Service<bool> {
        Ok(self.gpu.gpu_e00)
    }
    fn mc_load_inputs(&mut self) -> Service<mc_load::Inputs> {
        self.mc_load_inputs
    }
    fn intr_3f7(&mut self) -> Service<bool> {
        Ok(self.intr_3f7)
    }
    fn gmmu_present(&mut self) -> Service<bool> {
        self.child(child::GPU_1F90)
    }
    fn timer_selection(&mut self) -> Service<Selection> {
        Ok(Selection {
            gpu_90b: self.gpu.gpu_90b,
            timer_24e: self.selection_24e,
            gpu_998: self.gpu.gpu_998,
            gpu_69e4: self.gpu.gpu_69e4,
            gpu_e01: self.gpu.gpu_e01,
        })
    }
}

impl mc_init::Diagnostics for Replay {
    fn log(&mut self, _module: u32, _location: u32) -> Service<()> {
        self.unexpected("an OBJMC log")
    }
    fn assert_failed(&mut self, _line: u32) -> Service<()> {
        self.unexpected("an OBJMC assertion")
    }
}
impl mc_init::PreInitServices for Replay {
    fn nv031034(&mut self, index: u32, key: u32) -> Service<ExecutedStatus> {
        let call = self.call("_nv031034rm");
        assert_eq!((call.arg(1), call.arg(2)), (index.into(), key.into()));
        executed(call.value())
    }
    fn disable_gr_auto(&mut self) -> Service<Result<u32, NvStatus>> {
        self.registry("DisableGrAuto")
    }
    fn nv031133(&mut self, _index: u32, _key: u32, _value: u32) -> Service<ExecutedStatus> {
        executed(self.call("_nv031133rm").value())
    }
}
impl mc_init::InitLockedServices for Replay {
    fn nv054113(&mut self) -> Service<bool> {
        Ok(self.call("_nv054113rm").value() & 0xff != 0)
    }
    fn gpu_1ec0_present(&mut self) -> Service<bool> {
        self.child(child::GPU_1EC0)
    }
    fn nv044918(&mut self) -> Service<ExecutedStatus> {
        let call = self.call("_nv044918rm");
        assert_eq!(call.args[1], "MemorySystem");
        executed(call.value())
    }
    fn gpu_20e8_present(&mut self) -> Service<bool> {
        self.child(child::GPU_20E8)
    }
    fn gpu_20e8_slot_1b0(&mut self) -> Service<ExecutedStatus> {
        // The GV100 function at slot 1b0 of the I2c object.
        let call = self.call("_nv036695rm");
        assert_eq!(call.args[1], "I2c");
        executed(call.value())
    }
    fn gpu_2120_present(&mut self) -> Service<bool> {
        self.child(child::GPU_2120)
    }
}
impl mc_init::InitUnlockedServices for Replay {
    fn nv054113(&mut self) -> Service<bool> {
        Ok(self.call("_nv054113rm").value() & 0xff != 0)
    }
    fn enable_core_voltage(&mut self) -> Service<Result<u32, NvStatus>> {
        self.registry("EnableCoreVoltage")
    }
    fn override_idle_slowdown_settings(&mut self) -> Service<Result<u32, NvStatus>> {
        self.registry("RmOverrideIdleSlowdownSettings")
    }
    fn enable_pre_exception(&mut self) -> Service<Result<u32, NvStatus>> {
        self.registry("RmEnablePreException")
    }
    fn skip_rc_on_exceptions(&mut self) -> Service<Result<u32, NvStatus>> {
        self.registry("RMSkipRCOnExceptions")
    }
}
impl mc_load::Io for Replay {
    fn delay_us(&mut self, microseconds: u32) -> Service<()> {
        // _nv049598rm(microseconds) is the delay the body calls.
        assert_eq!(self.call("_nv049598rm").arg(0), microseconds.into());
        Ok(())
    }
}
impl kernel_mc::InitServices for Replay {
    fn latency_timer_control(&mut self) -> Service<Result<u32, NvStatus>> {
        self.registry("PciLatencyTimerControl")
    }
    fn gpu_22f8_present(&mut self) -> Service<bool> {
        self.child(child::GPU_22F8)
    }
    fn register_nv013997(&mut self) -> Service<()> {
        let call = self.call("_nv046906rm");
        assert_eq!(
            (
                &call.args[1][..],
                &call.args[2][..],
                call.arg(3),
                call.arg(4)
            ),
            ("NvDebugDump", "_nv013997rm", 1, 0xf)
        );
        assert_eq!(call.args[5], "KernelMc");
        Ok(())
    }
}
impl kernel_mc::LoadServices for Replay {
    fn bus_type(&mut self) -> Service<u32> {
        Ok(self.call("_nv030428rm").value() as u32)
    }
    fn config_read32(&mut self, offset: u32) -> Service<Result<u32, NvStatus>> {
        let call = self.call("_nv031094rm");
        assert_eq!(call.arg(1), offset.into());
        Ok(match call.value() {
            0 => Ok(call.outs[0] as u32),
            status => Err(NvStatus(status as u32)),
        })
    }
    fn config_write32(&mut self, offset: u32, value: u32) -> Service<ExecutedStatus> {
        let call = self.call("_nv031264rm");
        assert_eq!((call.arg(1), call.arg(2)), (offset.into(), value.into()));
        executed(call.value())
    }
}
impl intr_init::Diagnostics for Replay {
    fn print(&mut self, line: u32, _value: u32) {
        panic!(
            "{}: Intr print {line:x} is not on the original's path",
            self.place()
        );
    }
    fn assert_failed(&mut self, _status: NvStatus, line: u32) {
        panic!(
            "{}: Intr assertion {line:x} is not on the original's path",
            self.place()
        );
    }
}
impl intr_init::PreInitServices for Replay {
    fn build_table_310(&mut self, flags: u32) -> Service<ExecutedStatus> {
        let call = self.call("_nv037657rm");
        assert_eq!(
            (&call.args[1][..], &call.args[2][..], call.arg(3)),
            ("Intr", "Intr+430", flags.into())
        );
        executed(call.value())
    }
    fn free(&mut self, _allocation: u64) -> Service<()> {
        self.unexpected("freeing an interrupt subtree")
    }
    fn next_intr_service(&mut self, cursor: &mut u32) -> Service<Option<u32>> {
        let call = self.call("_nv030645rm");
        assert_eq!(call.arg(2), 0x2271cc);
        *cursor = call.outs[0] as u32;
        Ok((call.result != "0").then_some(*cursor))
    }
    fn register_intr_service(
        &mut self,
        _child: u32,
        table: &mut [u8; intr_init::SERVICE_TABLE_BYTES],
    ) -> Service<()> {
        // The method at +18 of the child's table, whichever class it is.
        let call = self.any_call();
        assert_eq!(call.args[2], "Intr+450", "{}", call.name);
        for change in &call.mem {
            for (index, byte) in change.new.iter().enumerate() {
                let offset = change.offset as usize + index;
                if change.object == "Intr" && (0x450..0x450 + table.len()).contains(&offset) {
                    table[offset - 0x450] = *byte;
                }
            }
        }
        Ok(())
    }
    fn gpu_160(&mut self, _table: &mut [u8; intr_init::SERVICE_TABLE_BYTES]) -> Service<()> {
        // Bound to the empty body on GV100.
        let call = self.call("_nv031139rm");
        assert!(call.mem.is_empty());
        Ok(())
    }
    fn list_clear_15c0(&mut self) -> Service<()> {
        assert_eq!(self.call("_nv042691rm").args[0], "Intr+15c0");
        Ok(())
    }
}
impl intr_init::InitUnlockedServices for Replay {
    fn registry_dword(&mut self, name: &'static str) -> Service<Result<u32, NvStatus>> {
        self.registry(name)
    }
    fn gpu_mask(&mut self) -> Service<u32> {
        self.unexpected("the GPU mask")
    }
    fn next_gpu(&mut self, _mask: u32, _cursor: &mut u32) -> Service<Option<u32>> {
        self.unexpected("a GPU walk")
    }
    fn set_gpu_intr_3f5(&mut self, _instance: u32) -> Service<()> {
        self.unexpected("another GPU's Intr")
    }
}
impl timer::init::Io for Replay {
    fn system_time(&mut self) -> Service<SystemTime> {
        // _nv049684rm(&seconds, &microseconds).
        let call = self.call("_nv049684rm");
        Ok(SystemTime {
            seconds: call.outs[0] as u32,
            microseconds: call.outs[1] as u32,
        })
    }
    fn diagnostic(&mut self, _diagnostic: Diagnostic) -> Service<()> {
        self.unexpected("a timer diagnostic")
    }
}
impl TimerServices for Replay {
    fn nv006684_event_2520(&mut self) -> Service<ExecutedStatus> {
        let call = self.call("_nv006684rm");
        assert_eq!(
            (
                &call.args[0][..],
                &call.args[1][..],
                &call.args[3][..],
                &call.args[5][..]
            ),
            ("OBJTMR+2520", "OBJTMR", "OBJTMR", "_nv016382rm")
        );
        assert_eq!((call.arg(2), call.arg(4)), (0, 0));
        executed(call.value())
    }
    fn kbif_bus_type(&mut self) -> Service<Option<u32>> {
        Ok(self.kbif_bus_type)
    }
    fn lpwr_11c0_present(&mut self) -> Service<bool> {
        Ok(self.lpwr_11c0)
    }
    fn lpwr_11c0_call_b0(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn kperf_call_100(&mut self) -> Service<ExecutedStatus> {
        let call = self.any_call();
        executed(call.value())
    }
    fn sys_220_present(&mut self) -> Service<bool> {
        Ok(true)
    }
    fn kperf_nv051131(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv051131rm"));
        Ok(())
    }
    fn kperf_nv051132_if_enabled(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv051132rm"));
        Ok(())
    }
    fn gmmu_post_load_2b0(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn bif_pre_init_7e8(&mut self) -> Service<ExecutedStatus> {
        let call = self.any_call();
        executed(call.value())
    }
    fn pmgr_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv051535rm"));
        if self.children[&child::GPU_20E8] {
            crate::discard::status(self.call("_nv036736rm"));
            let tail = self.call("_nv036741rm");
            return executed(tail.value());
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn nvd_init_locked_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv053858rm"));
        crate::discard::status(self.call("_nv046906rm"));
        Ok(())
    }
    fn memmgr_load_calls(&mut self, flags: u32) -> Service<()> {
        crate::discard::status(self.any_call());
        if (flags & 0x21) == 1 {
            crate::discard::status(self.any_call());
        }
        crate::discard::status(self.call("_nv043864rm"));
        Ok(())
    }
    fn nvlink_post_load_gmmu_2d0(&mut self) -> Service<ExecutedStatus> {
        let call = self.any_call();
        executed(call.value())
    }
    fn vbios_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let check = self.any_call();
        if (check.value() & 0xff) != 0 {
            let res = self.call("_nv059951rm");
            return executed(res.value());
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kmemsys_pre_load_168(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn kmemsys_pre_init_locked_calls(&mut self, kmemsys_290: &mut u32) -> Service<ExecutedStatus> {
        let alloc = self.call("_nv052687rm");
        if alloc.result == "0" {
            return executed(0x1a);
        }
        if let Some((_, ch)) = self.blocks[self.block]
            .changes
            .iter()
            .find(|(by_body, c)| *by_body && c.object == "KernelMemorySystem" && c.offset == 0x290)
        {
            *kmemsys_290 = crate::le::u32(&ch.new, 0);
        }
        let res = self.any_call();
        if res.value() != 0 {
            *kmemsys_290 = 0;
        }
        executed(res.value())
    }
    fn lpwr_load_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv051365rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn fbflcn_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r1 = self.call("_nv027320rm");
        if r1.value() != 0 {
            return executed(r1.value());
        }
        let r2 = self.call("_nv053004rm");
        executed(r2.value())
    }
    fn kbif_post_load_1c0(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn mig_init_locked_calls(&mut self) -> Service<()> {
        let check = self.call("_nv041842rm");
        assert_eq!(check.value() & 0xff, 0);
        Ok(())
    }
    fn kbif_load_calls(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv039092rm"));
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv049813rm"));
        Ok(())
    }
    fn fan_load_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv026989rm"));
        Ok(())
    }
    fn kmig_init_locked_150(&mut self) -> Service<()> {
        let check = self.any_call();
        assert_eq!(check.value() & 0xff, 0);
        Ok(())
    }
    fn kce_init_locked_calls(&mut self) -> Service<()> {
        let check = self.call("_nv030875rm");
        assert_eq!(check.value() & 0xff, 0);
        Ok(())
    }
    fn kgr_load_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv027520rm"));
        crate::discard::status(self.call("_nv030608rm"));
        let res = self.call("_nv040200rm");
        executed(res.value())
    }
    fn objce_init_unlocked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv053817rm"));
        crate::discard::status(self.call("_nv053817rm"));
        crate::discard::status(self.call("_nv018857rm"));
        let res = self.call("_nv019166rm");
        if res.value() != 0 {
            return executed(res.value());
        }
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019141rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objcipher_pre_init_unlocked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv054301rm"));
        let res = self.call("_nv019415rm");
        executed(res.value())
    }
    fn hshub_init_locked_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv035779rm"));
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        let res = self.call("_nv035645rm");
        assert_eq!(res.value(), 0);
        crate::discard::status(self.call("_nv041838rm"));
        Ok(())
    }
    fn memsys_init_unlocked_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv000182rm"));
        crate::discard::status(self.call("_nv047868rm"));
        crate::discard::status(self.call("_nv000234rm"));
        Ok(())
    }
    fn fbflcn_init_unlocked_calls(&mut self) -> Service<()> {
        let r1 = self.call("_nv052999rm");
        assert_eq!(r1.value(), 0);
        let r2 = self.call("_nv052999rm");
        assert_eq!(r2.value(), 0);
        let r3 = self.any_call();
        assert_eq!(r3.value(), 0);
        let r4 = self.call("_nv028797rm");
        assert_eq!(r4.value(), 0);
        Ok(())
    }
    fn msenc_init_unlocked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv053817rm"));
        crate::discard::status(self.call("_nv053817rm"));
        let r = self.call("_nv019166rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019141rm"));
        let r = self.call("_nv028797rm");
        executed(r.value())
    }
    fn sec2_init_unlocked_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv053817rm"));
        crate::discard::status(self.call("_nv053817rm"));
        let r = self.call("_nv028639rm");
        assert_eq!(r.value(), 0);
        crate::discard::status(self.call("_nv028658rm"));
        let r = self.call("_nv028797rm");
        assert_eq!(r.value(), 0);
        Ok(())
    }
    fn gcx_pre_load_1c0(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn hshub_load_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv035779rm"));
        Ok(())
    }
    fn kbus_load_3a8(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn msenc_load_calls(&mut self) -> Service<ExecutedStatus> {
        let present = self.call("_nv030195rm");
        if (present.value() & 0xff) == 0 {
            return Ok(ExecutedStatus::completed(NvStatus::OK));
        }
        let r = self.call("_nv028572rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.any_call();
        executed(r.value())
    }
    fn gmgr_post_load_calls(&mut self) -> Service<()> {
        let r1 = self.any_call();
        assert_eq!(r1.value(), 0);
        let r2 = self.any_call();
        assert_eq!(r2.value(), 0);
        let r3 = self.call("_nv037165rm");
        assert_eq!(r3.value(), 0);
        let r4 = self.call("_nv041842rm");
        assert_eq!(r4.value() & 0xff, 0);
        Ok(())
    }
    fn nvlink_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv047612rm");
        executed(r.value())
    }
    fn objbsp_init_unlocked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv053817rm"));
        crate::discard::status(self.call("_nv053817rm"));
        let r = self.call("_nv019166rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019141rm"));
        let r = self.call("_nv028797rm");
        executed(r.value())
    }
    fn objce_pre_load_calls(
        &mut self,
        ce_489: &mut u8,
        ce_485: &mut u8,
    ) -> Service<ExecutedStatus> {
        let r = self.call("_nv019105rm");
        if r.value() != 0 {
            *ce_489 = 1;
        }
        let r = self.call("_nv037825rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        if *ce_489 != 0 {
            crate::discard::status(self.call("_nv030977rm"));
            crate::discard::status(self.call("_nv030976rm"));
        }
        let r = self.any_call();
        if r.value() == 0 {
            *ce_485 = 1;
        }
        executed(r.value())
    }
    fn hdacodec_load_calls(&mut self) -> Service<()> {
        let call = self.call("_nv003747rm");
        assert_eq!((call.arg(1), call.arg(2)), (0x10ecc0, 0xffff_ffff));
        Ok(())
    }
    fn kbus_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv039376rm"));
        crate::discard::status(self.call("_nv039375rm"));
        let r = self.call("_nv039334rm");
        executed(if r.value() == 0 { 0 } else { 0x1a })
    }
    fn lsfm_pre_init_locked_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv030951rm"));
        Ok(())
    }
    fn acr_init_locked_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv030951rm"));
        crate::discard::status(self.registry("RMPsdlCertSize")?);
        crate::discard::status(self.registry("RMCreateAcrRegion1")?);
        crate::discard::status(self.registry("RMCreateAcrRegion2")?);
        crate::discard::status(self.call("_nv016940rm"));
        crate::discard::status(self.call("_nv016953rm"));
        crate::discard::status(self.call("_nv016937rm"));
        Ok(())
    }
    fn kfifo_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv040227rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv042153rm"));
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv052691rm"));
        crate::discard::status(self.call("_nv043257rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn gmmu_load_calls(&mut self) -> Service<()> {
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv029597rm"));
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        Ok(())
    }
    fn objbsp_load_calls(&mut self, bsp_448: &mut u32) -> Service<ExecutedStatus> {
        let r = self.call("_nv028572rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.any_call());
        *bsp_448 = bsp_448.wrapping_add(1);
        let r = self.any_call();
        executed(r.value())
    }
    fn objhwpm_load_calls(&mut self, hwpm_82c: &mut u32) -> Service<ExecutedStatus> {
        let r = self.any_call();
        if r.value() == 0 {
            crate::discard::status(self.call("_nv030977rm"));
        }
        *hwpm_82c = hwpm_82c.wrapping_add(1);
        executed(r.value())
    }
    fn lpwr_post_load_calls(&mut self) -> Service<()> {
        crate::discard::status(self.call("_nv042890rm"));
        crate::discard::status(self.call("_nv019317rm"));
        crate::discard::status(self.call("_nv014048rm"));
        crate::discard::status(self.call("_nv043010rm"));
        crate::discard::status(self.call("_nv042890rm"));
        Ok(())
    }
    fn graphics_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv041838rm"));
        crate::discard::status(self.call("_nv031779rm"));
        crate::discard::status(self.call("_nv031779rm"));
        let r = self.call("_nv031723rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv031724rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let c = self.any_call();
        if (c.value() & 0xff) != 0 {
            crate::discard::status(self.any_call());
        }
        crate::discard::status(self.call("_nv033505rm"));
        crate::discard::status(self.call("_nv041838rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn clk_init_unlocked_calls(&mut self) -> Service<ExecutedStatus> {
        let locked = self.call("_nv054113rm");
        assert_eq!(locked.value() & 0xff, 0);
        crate::discard::status(self.registry("RmCLFCDisable")?);
        crate::discard::status(self.any_call());
        for name in [
            "_nv019963rm",
            "_nv019811rm",
            "_nv020032rm",
            "_nv019997rm",
            "_nv019984rm",
            "_nv020053rm",
            "_nv020046rm",
            "_nv020010rm",
            "_nv020018rm",
            "_nv020023rm",
            "_nv019920rm",
        ] {
            let r = self.call(name);
            if r.value() != 0 && !(name == "_nv020053rm" && r.value() == 0x56) {
                return executed(r.value());
            }
        }
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv020550rm"));
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv019941rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv019994rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv060037rm"));
        let r = self.call("_nv020677rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv031344rm"));
        let r = self.call("_nv020410rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv019943rm");
        executed(r.value())
    }
    fn clk_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let locked = self.call("_nv054113rm");
        assert_ne!(locked.value() & 0xff, 0);
        crate::discard::status(self.call("_nv000235rm"));
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv020548rm"));
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        let r = self.call("_nv056279rm");
        crate::discard::status(self.call("_nv020312rm"));
        executed(r.value())
    }
    fn pmgr_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.any_call());
        for name in [
            "_nv051533rm",
            "_nv051675rm",
            "_nv051664rm",
            "_nv051697rm",
            "_nv051579rm",
            "_nv051734rm",
            "_nv051679rm",
            "_nv051743rm",
            "_nv051501rm",
            "_nv051629rm",
            "_nv051780rm",
            "_nv049536rm",
            "_nv051553rm",
            "_nv051521rm",
        ] {
            let r = self.call(name);
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn therm_init_locked_calls(&mut self, therm_708e: &mut u8) -> Service<ExecutedStatus> {
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv058838rm"));
        crate::discard::status(self.call("_nv030152rm"));
        crate::discard::status(self.call("_nv059504rm"));
        *therm_708e = 1;
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv059382rm"));
        crate::discard::status(self.call("_nv059089rm"));
        crate::discard::status(self.call("_nv059142rm"));
        crate::discard::status(self.call("_nv059047rm"));
        crate::discard::status(self.call("_nv059411rm"));
        crate::discard::status(self.call("_nv052626rm"));
        for name in [
            "_nv059438rm",
            "_nv059430rm",
            "_nv059214rm",
            "_nv059442rm",
            "_nv053004rm",
        ] {
            let r = self.call(name);
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn memsys_pre_init_unlocked_calls(
        &mut self,
        memsys_8cb5: &mut u8,
        memsys_8bfc: &mut u32,
        memsys_8c11: &mut u8,
        memsys_8c15: &mut u8,
    ) -> Service<ExecutedStatus> {
        for key in [
            "RMAssertOnEccErrors",
            "RmOrigFbReqSize",
            "RMDisableZBCDefaultLoad",
            "RMAsrEnable",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        crate::discard::status(self.call("_nv030176rm"));
        crate::discard::status(self.registry("RMAsrWakeup")?);
        *memsys_8cb5 = 1;
        for key in [
            "RML2MaxWaysSysmem",
            "RML2PreFill",
            "RMFermiL2CacheBypass",
            "RMAltL2ArbCYA",
            "RMDisableRCOnDBE",
            "RMROPL2FuseMaskForFModel",
            "RMDisplayRemapSupport",
            "RmAllowComptagZero",
            "RMAERRForceDisable",
            "RMIsoCommitUnallocate",
            "RMG5xL2VidmemPromote",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        *memsys_8bfc = 0x1551_1554;
        crate::discard::status(self.registry("NvLinkPeerThroughL2")?);
        crate::discard::status(self.registry("RMDisableWarBug1761410")?);
        crate::discard::status(self.registry("RMSysmemSelectAtomicsConfig")?);
        *memsys_8c11 = 1;
        crate::discard::status(self.registry("RMSysmemSelectAtomicsConfigNcoh")?);
        *memsys_8c15 = 1;
        for key in [
            "ForceP2P",
            "RMDisableFbAddressRetraining",
            "RMDisableIntrIllegalCompstatAccess",
            "RMBug1790718War",
            "RMDisablePostL2Compression",
            "RMDisableLRCCoalescing",
            "RmEnableL2CohErrorIntr",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        crate::discard::status(self.call("_nv000299rm"));
        crate::discard::status(self.call("_nv044391rm"));
        for name in [
            "_nv019282rm",
            "_nv019141rm",
            "_nv019282rm",
            "_nv019141rm",
            "_nv019282rm",
            "_nv019141rm",
            "_nv019282rm",
            "_nv019141rm",
            "_nv019141rm",
            "_nv019141rm",
            "_nv019282rm",
            "_nv019141rm",
            "_nv019141rm",
            "_nv019141rm",
            "_nv019141rm",
        ] {
            crate::discard::status(self.call(name));
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn memsys_pre_init_locked_calls(
        &mut self,
        memsys_13e8: &mut u64,
        memsys_3f58: &mut u64,
    ) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv045521rm"));
        crate::discard::status(self.registry("RmProtectedMemorySizeInMB")?);
        crate::discard::status(self.any_call());
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.any_call());
        crate::discard::status(self.call("_nv045514rm"));
        crate::discard::status(self.any_call());
        let gr_present = self.any_call();
        if (gr_present.value() & 0xff) != 0 {
            crate::discard::status(self.any_call());
        }
        crate::discard::status(self.call("_nv045274rm"));
        crate::discard::status(self.call("_nv045419rm"));
        crate::discard::status(self.any_call());
        crate::discard::status(self.registry("RMCompbitBackingSize")?);
        *memsys_13e8 = 0x0000_0002_0000_0002;
        crate::discard::status(self.call("_nv043742rm"));
        crate::discard::status(self.registry("RMZBCFlushEnable")?);
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        crate::discard::status(self.any_call());
        *memsys_3f58 = u64::MAX;
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn memsys_post_load_calls(&mut self, memsys_8c48: &mut u8) -> Service<ExecutedStatus> {
        let present = self.call("_nv030908rm");
        if (present.value() & 0xff) != 0 {
            crate::discard::status(self.call("_nv052691rm"));
            crate::discard::status(self.call("_nv043257rm"));
            crate::discard::status(self.call("_nv052687rm"));
            *memsys_8c48 = 1;
            let r = self.any_call();
            if r.value() != 0 {
                crate::discard::status(self.call("_nv047868rm"));
            }
            crate::discard::status(self.call("_nv052701rm"));
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objce_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let res = self.any_call();
        executed(res.value())
    }
    fn gmgr_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv000333rm"));
        crate::discard::status(self.call("_nv000260rm"));
        let r = self.any_call();
        if r.value() != 0 {
            return executed(r.value());
        }
        for key in [
            "RMDebugSetSMCMode",
            "RMDebugSMCDynamicTpcFs",
            "RMDebugOverrideSMCHwGpcReorder",
            "RmSkylineInstCount",
            "RmVgpcSkyline",
            "RmVgpcSkyline1",
            "RmVgpcSingletonMask",
            "RmVgpcSkylineHalf",
            "RmVgpcSkylineHalf1",
            "RmVgpcSingletonMaskHalf",
            "RmVgpcSkylineMiniHalf",
            "RmVgpcSkylineMiniHalf1",
            "RmVgpcSingletonMaskMiniHalf",
            "RmVgpcSkylineQuarter",
            "RmVgpcSkylineQuarter1",
            "RmVgpcSingletonMaskQuarter",
            "RmVgpcSkylineMiniQuarter",
            "RmVgpcSkylineMiniQuarter1",
            "RmVgpcSingletonMaskMiniQuarter",
            "RmVgpcSkylineEighth",
            "RmVgpcSkylineEighth1",
            "RmVgpcSingletonMaskEighth",
            "RmSkipSkylineChecker",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn fan_init_locked_calls(
        &mut self,
        fan_14c: &mut u32,
        fan_154: &mut u32,
        fan_178: &mut [u32; 6],
    ) -> Service<ExecutedStatus> {
        let enabled = self.call("_nv027150rm");
        if (enabled.value() & 0xff) != 0 {
            let r = self.call("_nv027163rm");
            if r.value() != 0x56 {
                return executed(r.value());
            }
        }
        crate::discard::status(self.call("_nv013315rm"));
        crate::discard::status(self.call("_nv013320rm"));
        crate::discard::status(self.call("_nv027151rm"));
        *fan_14c = 1;
        let c1 = self.call("_nv013275rm");
        if (c1.value() & 0xff) != 0 {
            *fan_14c |= 4;
        }
        let c2 = self.call("_nv027000rm");
        if (c2.value() & 0xff) == 0 {
            *fan_154 = *fan_14c & 1;
            crate::discard::status(self.call("_nv030022rm"));
            crate::discard::status(self.call("_nv030022rm"));
            crate::discard::status(self.call("_nv027045rm"));
        }
        *fan_178 = [1; 6];
        crate::discard::status(self.call("_nv013276rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn lpwr_pre_load_calls(&mut self, lpwr_1208: &mut u64) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv042937rm"));
        crate::discard::status(self.call("_nv042890rm"));
        crate::discard::status(self.call("_nv053226rm"));
        crate::discard::status(self.call("_nv019318rm"));
        let r = self.call("_nv042971rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.any_call());
        *lpwr_1208 = u64::MAX;
        crate::discard::status(self.call("_nv042890rm"));
        crate::discard::status(self.call("_nv014047rm"));
        crate::discard::status(self.call("_nv042937rm"));
        crate::discard::status(self.call("_nv042917rm"));
        for _ in 0..6 {
            crate::discard::status(self.call("_nv042890rm"));
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn inforom_load_calls(&mut self, inforom_1f80: &mut u8) -> Service<ExecutedStatus> {
        let r1 = self.call("_nv036881rm");
        if r1.value() != 0 {
            crate::discard::status(self.call("_nv047869rm"));
        }
        crate::discard::status(self.call("_nv037246rm"));
        let present = self.call("_nv037134rm");
        if (present.value() & 0xff) == 0 {
            crate::discard::status(self.call("_nv017001rm"));
        }
        crate::discard::status(self.call("_nv037132rm"));
        let r2 = self.call("_nv037095rm");
        if r2.value() != 0 {
            crate::discard::status(self.call("_nv047868rm"));
        }
        let r3 = self.call("_nv037095rm");
        if r3.value() != 0 {
            crate::discard::status(self.call("_nv047868rm"));
        }
        let r4 = self.call("_nv037282rm");
        if r4.value() != 0 {
            crate::discard::status(self.call("_nv047869rm"));
            crate::discard::status(self.call("_nv047868rm"));
        }
        *inforom_1f80 = 1;
        crate::discard::status(self.call("_nv052687rm"));
        let r5 = self.call("_nv031075rm");
        if r5.value() == 0 {
            crate::discard::status(self.call("_nv052701rm"));
            let r6 = self.call("_nv037029rm");
            if r6.value() != 0 {
                crate::discard::status(self.call("_nv047868rm"));
            }
            let r7 = self.call("_nv036971rm");
            if r7.value() != 0 {
                crate::discard::status(self.call("_nv047868rm"));
            }
        } else {
            crate::discard::status(self.call("_nv047868rm"));
            crate::discard::status(self.call("_nv052701rm"));
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn perf_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv050957rm"));
        let r = self.call("_nv050734rm");
        executed(r.value())
    }
    fn kgr_init_locked_calls(&mut self, kgr_1e0: &mut u64) -> Service<ExecutedStatus> {
        let r = self.call("_nv030463rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv052687rm"));
        self.apply_body_u64(0x1e0, kgr_1e0);
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objbsp_init_locked_calls(&mut self, objbsp_4b8: &mut u64) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv052687rm"));
        for _ in 0..6 {
            crate::discard::status(self.call("_nv029006rm"));
        }
        crate::discard::status(self.call("_nv046913rm"));
        crate::discard::status(self.call("_nv018388rm"));
        crate::discard::status(self.call("_nv018387rm"));
        crate::discard::status(self.call("_nv046969rm"));
        self.apply_body_u64(0x4b8, objbsp_4b8);
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objmsenc_init_locked_calls(&mut self, objmsenc_308: &mut u64) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv052687rm"));
        crate::discard::status(self.call("_nv029006rm"));
        crate::discard::status(self.call("_nv029006rm"));
        self.apply_body_u64(0x308, objmsenc_308);
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kce_load_calls(&mut self, kce0_24c: &mut u8, kce0_238: &mut u64) -> Service<ExecutedStatus> {
        let r = self.call("_nv039705rm");
        if r.value() != 0 {
            *kce0_24c = 1;
            crate::discard::status(self.call("_nv052687rm"));
            self.apply_body_u64(0x238, kce0_238);
            let r2 = self.call("_nv039762rm");
            if r2.value() != 0 {
                return executed(r2.value());
            }
            let r3 = self.call("_nv039840rm");
            if r3.value() != 0 {
                return executed(r3.value());
            }
        }
        crate::discard::status(self.call("_nv030875rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objuvm_init_unlocked_calls(
        &mut self,
        objuvm_230: &mut u64,
        objuvm_218: &mut u64,
    ) -> Service<ExecutedStatus> {
        let r = self.call("_nv054239rm");
        *objuvm_230 = r.value();
        crate::discard::status(self.call("_nv054281rm"));
        crate::discard::status(self.call("_nv052687rm"));
        self.apply_body_u64(0x218, objuvm_218);
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn khwpm_init_unlocked_calls(
        &mut self,
        khwpm_118: &mut u32,
        khwpm_11c: &mut u32,
        khwpm_124: &mut u32,
        khwpm_130: &mut u64,
        khwpm_138: &mut u64,
        khwpm_140: &mut u64,
        khwpm_148: &mut u64,
    ) -> Service<ExecutedStatus> {
        *khwpm_118 = 1;
        crate::discard::status(self.call("_nv041543rm"));
        *khwpm_11c = 1;
        *khwpm_124 = 1;
        *khwpm_138 = 0x1_0000_0000;
        *khwpm_140 = 0xff_0000_0000;
        *khwpm_148 = 0x1_0000_0000;
        crate::discard::status(self.registry("RmHwpmExtendedBuffer"));
        crate::discard::status(self.call("_nv052687rm"));
        self.apply_body_u64(0x130, khwpm_130);
        crate::discard::status(self.call("_nv006684rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn memmgr_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv044065rm");
        executed(r.value())
    }
    fn memsys_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv045881rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r2 = self.call("_nv046906rm");
        if r2.value() != 0 {
            return executed(r2.value());
        }
        crate::discard::status(self.call("_nv045950rm"));
        let r3 = self.call("_nv053004rm");
        if r3.value() != 0 {
            return executed(r3.value());
        }
        crate::discard::status(self.call("_nv045253rm"));
        crate::discard::status(self.call("_nv044503rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objhwpm_init_unlocked_calls(
        &mut self,
        objhwpm_8a0: &mut [u64; 9],
    ) -> Service<ExecutedStatus> {
        let r = self.call("_nv036293rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv036289rm"));
        crate::discard::status(self.call("_nv036317rm"));
        crate::discard::status(self.call("_nv036449rm"));
        crate::discard::status(self.call("_nv036446rm"));
        crate::discard::status(self.call("_nv036423rm"));
        let r2 = self.call("_nv036434rm");
        if r2.value() != 0 {
            return executed(r2.value());
        }
        crate::discard::status(self.call("_nv036177rm"));
        crate::discard::status(self.registry("RmProfilerFeature"));
        crate::discard::status(self.registry("RmProfilerControl"));
        crate::discard::status(self.registry("RmHwpmExtendedBuffer"));
        crate::discard::status(self.call("_nv030946rm"));
        crate::discard::status(self.call("_nv030946rm"));
        for _ in 0..7 {
            let r_ev = self.call("_nv006684rm");
            if r_ev.value() != 0 {
                return executed(r_ev.value());
            }
        }
        crate::discard::status(self.call("_nv006679rm"));
        crate::discard::status(self.call("_nv051430rm"));
        crate::discard::status(self.call("_nv036416rm"));
        crate::discard::status(self.call("_nv052687rm"));
        crate::discard::status(self.call("_nv052687rm"));
        crate::discard::status(self.call("_nv006684rm"));
        crate::discard::status(self.call("_nv019282rm"));
        for (idx, slot) in objhwpm_8a0.iter_mut().enumerate() {
            let base = 0x8a0 + (idx as u32) * 8;
            let mut buf = slot.to_le_bytes();
            for (_, ch) in self.blocks[self.block]
                .changes
                .iter()
                .filter(|(by_body, c)| *by_body && (base..base + 8).contains(&c.offset))
            {
                let start = (ch.offset - base) as usize;
                let n = ch.new.len().min(8 - start);
                buf[start..start + n].copy_from_slice(&ch.new[..n]);
            }
            *slot = u64::from_le_bytes(buf);
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn clk_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv056228rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv021074rm"));
        let r2 = self.call("_nv020584rm");
        if r2.value() != 0 {
            return executed(r2.value());
        }
        crate::discard::status(self.call("_nv019812rm"));
        let r3 = self.call("_nv020411rm");
        if r3.value() != 0 {
            return executed(r3.value());
        }
        crate::discard::status(self.call("_nv020571rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn pmgr_load_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv051502rm"));
        crate::discard::status(self.call("_nv051534rm"));
        crate::discard::status(self.call("_nv051665rm"));
        crate::discard::status(self.call("_nv051735rm"));
        crate::discard::status(self.call("_nv051680rm"));
        crate::discard::status(self.call("_nv051744rm"));
        let r = self.call("_nv049537rm");
        executed(r.value())
    }
    fn nvlink_load_calls(
        &mut self,
        nvlink_c70: &mut u64,
        nvlink_c88: &mut u64,
        nvlink_c90: &mut u64,
        nvlink_30700: &mut u64,
        nvlink_30740: &mut u32,
        nvlink_link_d30: &mut [u8; 6],
    ) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv035784rm"));
        crate::discard::status(self.call("_nv041840rm"));
        crate::discard::status(self.call("_nv051762rm"));
        crate::discard::status(self.call("_nv047422rm"));
        crate::discard::status(self.call("_nv047264rm"));
        crate::discard::status(self.call("_nv047187rm"));
        crate::discard::status(self.call("_nv056228rm"));
        crate::discard::status(self.call("_nv047178rm"));
        crate::discard::status(self.call("_nv047684rm"));
        crate::discard::status(self.call("_nv047587rm"));
        crate::discard::status(self.call("_nv047685rm"));
        crate::discard::status(self.call("_nv035754rm"));
        *nvlink_c70 = 0x3f;
        for link in 0..6u32 {
            crate::discard::status(self.call("_nv049086rm"));
            crate::discard::status(self.call("_nv049086rm"));
            crate::discard::status(self.call("_nv005245rm"));
            crate::discard::status(self.call("_nv047361rm"));
            let active = self.call("_nv038211rm");
            if active.value() != 0 {
                *nvlink_c90 |= 1u64 << link;
            }
            crate::discard::status(self.call("_nv047225rm"));
        }
        crate::discard::status(self.call("_nv047625rm"));
        crate::discard::status(self.call("_nv047698rm"));
        crate::discard::status(self.call("_nv047229rm"));
        crate::discard::status(self.call("_nv047564rm"));
        crate::discard::status(self.call("_nv047196rm"));
        *nvlink_c88 = 0x3f;
        let timeout = self.call("_nv049688rm");
        *nvlink_30740 = timeout.value() as u32;
        crate::discard::status(self.call("_nv006684rm"));
        self.apply_body_u64(0x30700, nvlink_30700);
        crate::discard::status(self.call("_nv020782rm"));
        for slot in nvlink_link_d30.iter_mut() {
            crate::discard::status(self.call("_nv049684rm"));
            *slot = 1;
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kgmmu_post_load_calls(&mut self, flags: u32) -> Service<ExecutedStatus> {
        if (flags & 1) == 0 {
            crate::discard::status(self.call("_nv031407rm"));
            let r = self.call("_nv031331rm");
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        let r2 = self.call("_nv040690rm");
        if r2.value() != 0 {
            return executed(r2.value());
        }
        let r3 = self.call("_nv040829rm");
        executed(r3.value())
    }
    fn inforom_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv036916rm");
        if r.value() != 0 {
            crate::discard::status(self.call("_nv047869rm"));
        }
        executed(r.value())
    }
    fn objfifo_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv028210rm");
        if r.value() != 0 {
            crate::discard::status(self.call("_nv047869rm"));
            crate::discard::status(self.call("_nv046747rm"));
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv027969rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objacr_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        for name in ["_nv016733rm", "_nv016735rm", "_nv016960rm", "_nv016972rm"] {
            let r = self.call(name);
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn perf_init_locked_calls(
        &mut self,
        perf_35d: &mut u8,
        perf_35f: &mut u8,
        perf_1b64: &mut u32,
        perf_8e0c8: &mut [u32; 6],
        perf_8e0e4: &mut u64,
        perf_8f210: &mut u64,
    ) -> Service<ExecutedStatus> {
        crate::discard::status(self.registry("RMDisablePStates")?);
        crate::discard::status(self.registry("AllowMaxPerf")?);
        *perf_35d = 1;
        *perf_35f = 1;
        for name in [
            "_nv050705rm",
            "_nv052626rm",
            "_nv050321rm",
            "_nv051981rm",
            "_nv051038rm",
            "_nv050732rm",
            "_nv050980rm",
        ] {
            crate::discard::status(self.call(name));
        }
        *perf_8e0e4 = u64::MAX;
        for _ in 0..0x200 {
            crate::discard::status(self.call("_nv050336rm"));
        }
        *perf_1b64 = 10;
        *perf_8e0c8 = [1; 6];
        for name in [
            "_nv050385rm",
            "_nv050910rm",
            "_nv050973rm",
            "_nv050552rm",
            "_nv050390rm",
            "_nv050391rm",
            "_nv050401rm",
            "_nv050478rm",
            "_nv050630rm",
            "_nv000268rm",
            "_nv000208rm",
            "_nv050633rm",
            "_nv051069rm",
            "_nv050998rm",
            "_nv006684rm",
        ] {
            crate::discard::status(self.call(name));
        }
        self.apply_body_u64(0x8f210, perf_8f210);
        for name in [
            "_nv050473rm",
            "_nv050771rm",
            "_nv050849rm",
            "_nv050762rm",
            "_nv050767rm",
            "_nv050565rm",
            "_nv050943rm",
            "_nv053834rm",
            "_nv050474rm",
            "_nv050408rm",
            "_nv050970rm",
            "_nv050405rm",
        ] {
            crate::discard::status(self.call(name));
        }
        crate::discard::status(self.registry("RMEnablePowerSupplyCapacity")?);
        for name in ["_nv050364rm", "_nv050470rm", "_nv052628rm", "_nv050400rm"] {
            crate::discard::status(self.call(name));
        }
        crate::discard::status(self.registry("PerfPmaControlReg")?);
        let r = self.call("_nv053004rm");
        executed(r.value())
    }
    fn objfifo_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv053815rm"));
        let r = self.call("_nv028306rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv030608rm"));
        let count = self.call("_nv027890rm").value();
        for _ in 0..count {
            crate::discard::status(self.call("_nv040256rm"));
            crate::discard::status(self.call("_nv040256rm"));
            crate::discard::status(self.call("_nv019141rm"));
            crate::discard::status(self.call("_nv019282rm"));
        }
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019282rm"));
        crate::discard::status(self.call("_nv019141rm"));
        crate::discard::status(self.call("_nv046906rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objbif_init_locked_calls(
        &mut self,
        objbif_a54: &mut [u8; 0x144],
        objbif_bcb: &mut u8,
    ) -> Service<ExecutedStatus> {
        let r = self.call("_nv017578rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        for name in [
            "_nv046886rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046886rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046885rm",
            "_nv046885rm",
        ] {
            crate::discard::status(self.call(name));
        }
        *objbif_bcb |= 0x80;
        for key in [
            "PCIEPowerControl_0000000000000000_10de1db5124910de",
            "PCIEPowerControl_0000000000000000",
            "PCIEPowerControl",
        ] {
            crate::discard::status(self.registry(key)?);
            crate::discard::status(self.call("_nv049668rm"));
            crate::discard::status(self.call("_nv049690rm"));
            crate::discard::status(self.call("_nv012135rm"));
        }
        crate::discard::status(self.call("_nv046529rm"));
        crate::discard::status(self.call("_nv047867rm"));
        crate::discard::status(self.call("_nv030939rm"));
        crate::discard::status(self.registry("RMEnableASPMDT")?);
        crate::discard::status(self.call("_nv017195rm"));
        crate::discard::status(self.call("_nv049690rm"));
        crate::discard::status(self.call("_nv017575rm"));
        // Initialize 6 entries of 0x20 bytes at OBJBIF+0xa54..+0xb14.
        for i in 0..6 {
            let base = i * 0x20;
            objbif_a54[base..base + 2].copy_from_slice(&0x03ffu16.to_le_bytes());
            objbif_a54[base + 2] = 0x0b;
            objbif_a54[base + 0x10] = 0;
            objbif_a54[base + 0x14] = 0;
            objbif_a54[base + 0x15] = 0x10;
        }
        // OBJBIF+0xb10 = 5u16.
        objbif_a54[0xbc..0xbe].copy_from_slice(&5u16.to_le_bytes());
        // Initialize 6 entries of 0x16 bytes at OBJBIF+0xb14..+0xb98.
        for i in 0..6 {
            let base = 0xc0 + i * 0x16;
            objbif_a54[base..base + 4].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
            objbif_a54[base + 8] = 0;
            objbif_a54[base + 9] = 0;
            objbif_a54[base + 10] = 0;
            objbif_a54[base + 0xb] = 0x0b;
            objbif_a54[base + 0xd] = 0x0b;
            objbif_a54[base + 0xf] = 0x0b;
            objbif_a54[base + 0x11] = 0x0b;
            objbif_a54[base + 0x13] = 0x0b;
        }
        crate::discard::status(self.call("_nv047869rm"));
        crate::discard::status(self.call("_nv000247rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kbif_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv058764rm"));
        crate::discard::status(self.call("_nv039185rm"));
        crate::discard::status(self.call("_nv039185rm"));
        let r = self.call("_nv039188rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv049712rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv039256rm"));
        crate::discard::status(self.call("_nv039175rm"));
        // `_nv039175rm` detects PCIe and sets `KernelBif+0x344 = 1`.
        self.kbif_bus_type = Some(1);
        crate::discard::status(self.call("_nv030428rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kmemsys_init_locked_calls(&mut self, kmemsys_298: &mut u64) -> Service<ExecutedStatus> {
        let r = self.call("_nv041625rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv052687rm"));
        self.apply_body_u64(0x298, kmemsys_298);
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn memmgr_init_locked_calls(
        &mut self,
        memmgr_460: &mut u64,
        memmgr_bc0: &mut u32,
        memmgr_cfc: &mut u32,
    ) -> Service<ExecutedStatus> {
        let r = self.call("_nv043997rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        for key in [
            "OverrideFbSize",
            "RMForcePteKind",
            "RMDisableScrubOnFree",
            "RMDisableFastScrubber",
            "RMSysmemPageSize",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        *memmgr_460 = self.call("_nv049672rm").value();
        for key in [
            "RMAllowSysmemLargePages",
            "RMIncreaseRsvdMemorySizeMB",
            "RMDisableNoncontigAlloc",
            "RmFbsrPagedDMA",
            "RMIgnoreUpperMemory",
            "RMBug1698088War",
            "RmFbsrFileMode",
            "RMNoECCFBScrub",
            "RMInitScrub",
            "RMDisableAsyncMemScrub",
            "RM1441072",
            "RMEnablePMA",
            "RmFbsrWDDMMode",
            "RMEnablePmaManagedPtables",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        crate::discard::status(self.call("_nv043929rm"));
        for key in [
            "RmEnableLocalizedMemory",
            "RmDisableGlobalCeUtils",
            "RM64kBug5123775War",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        for name in [
            "_nv043872rm",
            "_nv044103rm",
            "_nv044093rm",
            "_nv030608rm",
            "_nv030608rm",
            "_nv040200rm",
            "_nv044077rm",
            "_nv043809rm",
            "_nv043851rm",
            "_nv044060rm",
        ] {
            crate::discard::status(self.call(name));
        }
        *memmgr_bc0 = 3;
        for name in [
            "_nv027334rm",
            "_nv027334rm",
            "_nv027334rm",
            "_nv027334rm",
            "_nv030245rm",
            "_nv051455rm",
            "_nv031550rm",
            "_nv031549rm",
            "_nv054239rm",
            "_nv054281rm",
            "_nv056383rm",
            "_nv054200rm",
        ] {
            crate::discard::status(self.call(name));
        }
        *memmgr_cfc = 0xcaf0_0002;
        crate::discard::status(self.call("_nv054239rm"));
        crate::discard::status(self.call("_nv054199rm"));
        let r = self.call("_nv054203rm");
        executed(r.value())
    }
    fn objgmmu_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        let size = self.call("_nv029392rm");
        if size.value() != 0 {
            for _ in 0..2 {
                crate::discard::status(self.call("_nv043743rm"));
                let r = self.call("_nv043694rm");
                if r.value() != 0 {
                    return executed(r.value());
                }
                let r = self.call("_nv043692rm");
                if r.value() != 0 {
                    return executed(r.value());
                }
                let r = self.call("_nv043684rm");
                if r.value() != 0 {
                    return executed(r.value());
                }
            }
        }
        let r = self.call("_nv029560rm");
        executed(r.value())
    }
    fn kgmmu_init_locked_calls(&mut self, kgmmu_490: &mut u64) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv052687rm"));
        self.apply_body_u64(0x490, kgmmu_490);
        let r = self.call("_nv013558rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv040727rm");
        executed(r.value())
    }
    fn objlsfm_init_locked_calls(&mut self, lsfm_194: &mut u32) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv005245rm"));
        for _ in 0..9 {
            crate::discard::status(self.call("_nv030464rm"));
        }
        crate::discard::status(self.call("_nv043182rm"));
        crate::discard::status(self.call("_nv043182rm"));
        crate::discard::status(self.call("_nv030464rm"));
        for _ in 0..3 {
            crate::discard::status(self.call("_nv030464rm"));
            crate::discard::status(self.call("_nv043182rm"));
        }
        loop {
            let r = self.call("_nv030464rm");
            if r.value() != 0 {
                break;
            }
        }
        for _ in 0..3 {
            crate::discard::status(self.call("_nv016941rm"));
        }
        crate::discard::status(self.call("_nv043212rm"));
        for _ in 0..5 {
            crate::discard::status(self.call("_nv043197rm"));
        }
        *lsfm_194 = 0x000c_1000;
        let r = self.call("_nv016949rm");
        executed(r.value())
    }
    fn kmemsys_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv049754rm"));
        crate::discard::status(self.call("_nv036619rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objlsfm_load_calls(&mut self) -> Service<ExecutedStatus> {
        let mut idx = 0u32;
        loop {
            let r = self.call("_nv030464rm");
            if r.value() != 0 {
                break;
            }
            if matches!(idx, 1 | 2 | 3 | 4 | 8) {
                let s = self.call("_nv028385rm");
                if s.value() != 0 {
                    return executed(s.value());
                }
            }
            idx += 1;
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kbus_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        for name in ["_nv044135rm", "_nv039592rm", "_nv039594rm", "_nv044030rm"] {
            let r = self.call(name);
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn pmu_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        for name in [
            "_nv052645rm",
            "_nv052623rm",
            "_nv052270rm",
            "_nv028385rm",
            "_nv052583rm",
        ] {
            let r = self.call(name);
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        if self.call("_nv052305rm").value() & 0xff != 0 {
            let r = self.call("_nv006739rm");
            if r.value() != 0 {
                return executed(r.value());
            }
            let r = self.call("_nv052320rm");
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        let r = self.call("_nv028797rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        loop {
            let entry = self.call("_nv030645rm");
            if entry.result == "0" {
                break;
            }
            let r = self.call("_nv004633rm");
            if r.value() != 0 {
                return executed(r.value());
            }
        }
        let r = self.call("_nv053004rm");
        executed(r.value())
    }
    fn objbif_load_calls(&mut self) -> Service<ExecutedStatus> {
        for name in [
            "_nv017825rm",
            "_nv017569rm",
            "_nv017571rm",
            "_nv017691rm",
            "_nv017815rm",
            "_nv017320rm",
            "_nv017148rm",
        ] {
            crate::discard::status(self.call(name));
        }
        if self.call("_nv054300rm").value() & 0xff == 0 && self.call("_nv017092rm").value() != 0 {
            crate::discard::status(self.call("_nv047869rm"));
        }
        if self.call("_nv017632rm").value() == 0 {
            for _ in 0..3 {
                crate::discard::status(self.call("_nv019141rm"));
                crate::discard::status(self.call("_nv019282rm"));
            }
            crate::discard::status(self.call("_nv019221rm"));
        }
        let r = self.call("_nv017654rm");
        executed(r.value())
    }
    fn therm_load_calls(
        &mut self,
        tl: &mut engine_bodies::ThermLoadState,
    ) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv059071rm"));
        crate::discard::status(self.call("_nv030977rm"));
        crate::discard::status(self.call("_nv030153rm"));
        if self.call("_nv059497rm").value() != 0 {
            tl.therm_34c = 1;
        }
        crate::discard::status(self.call("_nv059418rm"));
        tl.therm_705c = 0x7f;
        tl.therm_7064 = 0x7f;
        tl.therm_7124 = 5;
        crate::discard::status(self.call("_nv016137rm"));
        crate::discard::status(self.call("_nv047867rm"));
        for key in [
            "LocalTempHighLimit",
            "ExtTempHighLimit",
            "ThermalSBH1",
            "ThermalSBH2",
        ] {
            crate::discard::status(self.registry(key)?);
        }
        tl.therm_7114 = 0x6e;
        crate::discard::status(self.registry("ThermalPolicySW1")?);
        tl.therm_708d = 1;
        crate::discard::status(self.call("_nv059095rm"));
        tl.therm_34b = 1;
        tl.therm_648 = 1;
        tl.therm_6eb0 = 0x7f;
        tl.therm_6eb4 = 2;
        tl.therm_6ebc = 1;
        tl.therm_6ec0 = 0x7f;
        tl.therm_6ec4 = 2;
        tl.therm_6ecc = 1;
        self.apply_body_u64(0x7180, &mut tl.therm_7180);
        self.apply_body_u64(0x7788, &mut tl.therm_7788);
        crate::discard::status(self.call("_nv059451rm"));
        crate::discard::status(self.call("_nv058925rm"));
        if self.call("_nv059407rm").value() != 0 {
            crate::discard::status(self.call("_nv047869rm"));
        }
        for name in [
            "_nv027135rm",
            "_nv049759rm",
            "_nv059049rm",
            "_nv059393rm",
            "_nv059413rm",
        ] {
            crate::discard::status(self.call(name));
        }
        tl.therm_708c = 1;
        crate::discard::status(self.call("_nv059216rm"));
        let r = self.call("_nv053004rm");
        tl.therm_348 = 1;
        executed(r.value())
    }
    fn kgmmu_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv040729rm");
        executed(r.value())
    }
    fn objfbflcn_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv027289rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv028572rm");
        executed(r.value())
    }
    fn perf_load_calls(&mut self, perf_881ec: &mut u32) -> Service<ExecutedStatus> {
        for name in [
            "_nv053004rm",
            "_nv050687rm",
            "_nv051039rm",
            "_nv050733rm",
            "_nv015078rm",
            "_nv050553rm",
            "_nv019833rm",
        ] {
            crate::discard::status(self.call(name));
        }
        for _ in 0..6 {
            crate::discard::status(self.call("_nv050337rm"));
        }
        for name in ["_nv050392rm", "_nv050526rm", "_nv050772rm"] {
            crate::discard::status(self.call(name));
        }
        *perf_881ec = 1;
        for name in [
            "_nv050409rm",
            "_nv050364rm",
            "_nv050983rm",
            "_nv050328rm",
            "_nv050772rm",
        ] {
            crate::discard::status(self.call(name));
        }
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objbif_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv017790rm");
        executed(r.value())
    }
    fn kbus_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv039462rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv039639rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn kfifo_post_load_calls(&mut self) -> Service<ExecutedStatus> {
        let r = self.call("_nv040366rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv031482rm"));
        let r = self.call("_nv043694rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        let r = self.call("_nv043692rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv031482rm"));
        crate::discard::status(self.call("_nv040417rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn gr_init_locked_calls(
        &mut self,
        gr_1589: &mut u16,
        gr_1604: &mut u32,
        gr_1620: &mut u32,
        gr_162c: &mut u32,
    ) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv041838rm"));
        *gr_1620 = 0;
        let r = self.call("_nv033300rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        *gr_1589 = 0x0101;
        *gr_1604 = 8;
        let r = self.call("_nv033662rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        *gr_162c = 1_000_000;
        crate::discard::status(self.call("_nv046906rm"));
        let r = self.call("_nv019166rm");
        crate::discard::status(self.call("_nv041838rm"));
        executed(r.value())
    }
    fn gr_load_calls(&mut self, _flags: u32, gr_1620: &mut u32) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv041838rm"));
        crate::discard::status(self.call("_nv059509rm"));
        crate::discard::status(self.call("_nv033664rm"));
        *gr_1620 = 1;
        crate::discard::status(self.call("_nv041838rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objsec2_load_calls(&mut self, _flags: u32) -> Service<ExecutedStatus> {
        let r = self.call("_nv055814rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv028500rm"));
        crate::discard::status(self.call("_nv030977rm"));
        crate::discard::status(self.call("_nv030868rm"));
        crate::discard::status(self.call("_nv030878rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn objfifo_load_calls(&mut self, _flags: u32) -> Service<ExecutedStatus> {
        crate::discard::status(self.call("_nv059509rm"));
        let r = self.call("_nv028308rm");
        if r.value() != 0 {
            return executed(r.value());
        }
        crate::discard::status(self.call("_nv028288rm"));
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn knvlink_pre_init_locked_calls(&mut self) -> Service<ExecutedStatus> {
        // Physical-only on GV100 (absent in emulated attach); tested directly below.
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn knvlink_load_calls(&mut self, _flags: u32) -> Service<ExecutedStatus> {
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn knvlink_post_load_calls(&mut self, _flags: u32) -> Service<ExecutedStatus> {
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
}
impl bus_stage::Diagnostics for Replay {
    fn log(&mut self, _module: u32, _location: u32) -> Service<()> {
        self.unexpected("an OBJBUS log")
    }
    fn log_status(&mut self, _module: u32, _location: u32, _status: NvStatus) -> Service<()> {
        self.unexpected("an OBJBUS log")
    }
    fn log_bus_timeout(
        &mut self,
        _module: u32,
        _location: u32,
        _address: u32,
        _detail: u32,
        _bit0: u32,
    ) -> Service<()> {
        self.unexpected("an OBJBUS timeout log")
    }
    fn assert_failed(&mut self, _line: u32) -> Service<()> {
        self.unexpected("an OBJBUS assertion")
    }
    fn nv046747(&mut self, _status: NvStatus, _line: u32) -> Service<()> {
        self.unexpected("an OBJBUS assertion")
    }
    fn nv046752(&mut self, _level: u32, _status: NvStatus, _line: u32) -> Service<()> {
        self.unexpected("an OBJBUS assertion")
    }
}
impl bus_stage::PreInitServices for Replay {
    fn gpu_1f80_slot_168(&mut self, argument: u32) -> Service<ExecutedStatus> {
        // The GV100 function at slot 168 of the KernelBus object.
        let call = self.call("_nv039317rm");
        assert_eq!(
            (&call.args[1][..], call.arg(2)),
            ("KernelBus", argument.into())
        );
        executed(call.value())
    }
    fn gpu_1fb8_present(&mut self) -> Service<bool> {
        self.child(child::GPU_1FB8)
    }
    fn nv034073(&mut self, a: u32, b: u32, c: u32, d: u32) -> Service<ExecutedStatus> {
        let call = self.call("_nv034073rm");
        assert_eq!(call.args[1], "GraphicsManager");
        assert_eq!(
            [call.arg(2), call.arg(3), call.arg(4), call.arg(5)],
            [a.into(), b.into(), c.into(), d.into()]
        );
        // The result is a pointer the body ignores.
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
}
impl bus_stage::InitServices for Replay {
    fn gpu_slot_598(&mut self, index: u32) -> Service<ExecutedStatus> {
        // GPU+598 is _nv030482rm on GV100.
        let call = self.call("_nv030482rm");
        assert_eq!(call.args[1], format!("OBJBUS+{:x}", 0x470 + 0x30 * index));
        assert_eq!(call.arg(2), index.into());
        executed(call.value())
    }
}
impl bus_stage::LoadServices for Replay {
    fn nv030976(&mut self, region: u32) -> Service<ExecutedStatus> {
        let call = self.call("_nv030976rm");
        assert_eq!(call.arg(1), region.into());
        executed(call.value())
    }
    fn gpu_slot_5c8(&mut self, region: u32) -> Service<ExecutedStatus> {
        // GPU+5c8 is _nv030977rm on GV100; its result is ignored.
        let call = self.call("_nv030977rm");
        assert_eq!(call.arg(1), region.into());
        Ok(ExecutedStatus::completed(NvStatus::OK))
    }
    fn gpu_1f80_slot_4e8(&mut self) -> Service<ExecutedStatus> {
        self.unexpected("KernelBus slot 4e8")
    }
    fn bar2_instance_address(&mut self) -> Service<u64> {
        self.unexpected("the BAR2 instance block")
    }
    fn bar2_instance_aperture(&mut self) -> Service<u8> {
        self.unexpected("the BAR2 instance block")
    }
    fn nv039553(&mut self) -> Service<ExecutedStatus> {
        self.unexpected("the system-memory flush")
    }
    fn nv036619(&mut self) -> Service<bool> {
        Ok(self.call("_nv036619rm").value() & 0xff != 0)
    }
    fn gpu_22c8_11d8_present(&mut self) -> Service<bool> {
        Ok(self.children[&child::GPU_22C8] && self.lpwr_11d8)
    }
    fn nv019282(&mut self, id: u32, _byte: u8) -> Service<u8> {
        let call = self.call("_nv019282rm");
        assert_eq!(call.arg(2), id.into());
        Ok(call.outs[0] as u8)
    }
    fn nv019141(&mut self, id: u32, _byte: u8) -> Service<u8> {
        let call = self.call("_nv019141rm");
        assert_eq!(call.arg(2), id.into());
        Ok(call.outs[0] as u8)
    }
}
impl engine_bodies::Presence for Replay {
    fn is_present(&mut self, callback: &Callback) -> Service<bool> {
        Ok(self.observed[&callback.descriptor])
    }
    fn gpu_slot_128(&mut self, descriptor: u32) -> Service<bool> {
        Ok(self.default_present[&descriptor])
    }
}

/// The provider under test behind the dispatcher: `MoreEngines` for the
/// callbacks it has, compared with the original's run of the same callback;
/// the oracle's recorder (status 0) for every other one.
struct Checked {
    replay: Replay,
    states: States,
    timer_lists: engine_construct::TimerLists,
    locked: Rc<Cell<bool>>,
    events: Vec<String>,
    compared: Vec<(u32, Slot)>,
    state_bytes: usize,
}

impl Journal for Checked {
    fn journal(&mut self) -> &mut Vec<String> {
        &mut self.events
    }
}

/// `before` with the block's changes to bytes of the image applied in order.
fn expected_image(before: &Image, block: &Block) -> Image {
    let mut image = before.clone();
    for (by_body, change) in &block.changes {
        for (index, byte) in change.new.iter().enumerate() {
            let offset = change.offset + index as u32;
            match image
                .iter_mut()
                .find(|((object, at), _)| *object == change.object && *at == offset)
            {
                Some((_, slot)) => *slot = *byte,
                // Everything a body stores must be a field of the states.
                None => assert!(
                    !by_body,
                    "{:x} {}: the body changed {}+{offset:x}, which no state holds",
                    block.descriptor,
                    block.slot.name(),
                    change.object
                ),
            }
        }
    }
    image
}

impl Bodies for Checked {
    fn call(&mut self, callback: &Callback, flags: u32) -> Service<ExecutedStatus> {
        let index = self.replay.blocks.iter().position(|block| {
            block.descriptor == callback.descriptor && block.slot == callback.slot
        });
        let before = image(&self.states);
        if let Some(index) = index {
            self.replay.block = index;
            self.replay.cursor = 0;
        }
        let result = MoreEngines {
            first: engine_bodies::FirstEngines {
                platform: &mut self.replay,
                states: &mut self.states,
            },
            timer_lists: &self.timer_lists,
        }
        .call(callback, flags);
        let status = match (result, index) {
            (Ok(executed), Some(index)) => {
                let block = self.replay.blocks[index].clone();
                let name = format!("{:x} {}", block.descriptor, block.slot.name());
                assert_eq!(
                    self.replay.cursor,
                    block.events.len(),
                    "{name}: requests left over"
                );
                assert_eq!(executed.status().0, block.status, "{name}: status");
                assert_eq!(self.locked.get(), block.locked, "{name}: lock");
                assert_eq!(
                    (callback.binding.wrapper, callback.binding.body),
                    (block.wrapper, block.body),
                    "{name}"
                );
                // What the callees stored in fields of the states.
                for (by_body, change) in &block.changes {
                    if !by_body {
                        for (at, byte) in change.new.iter().enumerate() {
                            poke(
                                &mut self.states,
                                &change.object,
                                change.offset + at as u32,
                                *byte,
                            );
                        }
                    }
                }
                let expected = expected_image(&before, &block);
                let found = image(&self.states);
                for (key, byte) in &expected {
                    assert_eq!(found[key], *byte, "{name}: {}+{:x}", key.0, key.1);
                }
                self.state_bytes += expected.len();
                self.compared.push((callback.descriptor, callback.slot));
                executed.status().0
            }
            // The oracle's recorder: no body ran, status 0.
            (Err(_), None) => {
                assert_eq!(before, image(&self.states));
                0
            }
            (Ok(_), None) => panic!(
                "{:x} {} was answered, but the original run did not execute it",
                callback.descriptor,
                callback.slot.name()
            ),
            (Err(status), Some(_)) => panic!(
                "{:x} {}: no body ({status:?}), but the original run executed it",
                callback.descriptor,
                callback.slot.name()
            ),
        };
        self.events.push(format!(
            "callback {:x} {} {} {} {} {:x}",
            callback.descriptor,
            callback.slot.name(),
            callback.binding.wrapper,
            callback.binding.body,
            u8::from(self.locked.get()),
            status
        ));
        Ok(ExecutedStatus::completed(NvStatus(status)))
    }
    fn is_present(&mut self, callback: &Callback) -> Service<bool> {
        engine_bodies::Presence::is_present(&mut self.replay, callback)
    }
    fn gpu_slot_128(&mut self, descriptor: u32) -> Service<bool> {
        engine_bodies::Presence::gpu_slot_128(&mut self.replay, descriptor)
    }
}

fn checked(live: &Live, set: &EngineSet, locked: Rc<Cell<bool>>) -> Checked {
    let built: Constructed = engine_construct::tests::constructed(live);
    let children = [
        child::GPU_1EC0,
        child::GPU_1F70,
        child::GPU_1F80,
        child::GPU_1F90,
        child::GPU_1FB8,
        child::GPU_2068,
        child::GPU_20E8,
        child::GPU_2120,
        child::GPU_22C8,
        child::GPU_22F8,
    ]
    .into_iter()
    .map(|offset| (offset, child_present(set, offset).unwrap()))
    .collect();
    let lpwr_11d8 = live.foreign["gpu_22c8_11d8"]
        .as_ref()
        .is_some_and(|bytes| bytes.iter().any(|byte| *byte != 0));
    let lpwr_11c0 = live
        .foreign
        .get("gpu_22c8_11c0")
        .and_then(|v| v.as_ref())
        .is_some_and(|bytes| bytes.iter().any(|byte| *byte != 0));
    let kbif_bus_type = match (
        live.foreign.get("gpu_1e90_334").and_then(|v| v.as_ref()),
        live.foreign.get("gpu_1e90_344").and_then(|v| v.as_ref()),
    ) {
        (Some(b334), Some(b344)) if b334.len() == 1 && b344.len() == 4 => {
            let v344 = crate::le::u32(b344, 0);
            Some(if b334[0] == 0 { v344 & 0xffff } else { v344 })
        }
        _ => None,
    };
    Checked {
        replay: Replay {
            blocks: live.blocks.clone(),
            block: 0,
            cursor: 0,
            children,
            gpu: built.gpu,
            intr_3f7: built.intr_3f7,
            selection_24e: built.timer_24e,
            mc_load_inputs: built.mc_load_inputs(set),
            lpwr_11d8,
            lpwr_11c0,
            kbif_bus_type,
            observed: live.observed.clone(),
            default_present: live.default_present.clone(),
            reads: 0,
            writes: 0,
            calls: 0,
        },
        timer_lists: built.timer_lists,
        states: built.states,
        locked,
        events: Vec::new(),
        compared: Vec::new(),
        state_bytes: 0,
    }
}

#[test]
#[ignore = "requires the engine live oracle"]
fn the_connected_bodies_do_what_the_original_does_inside_the_passes() {
    let live = load();
    let set = engine_construct::tests::set_of(&live);
    let locked = Rc::new(Cell::new(false));
    let provider = checked(&live, &set, locked.clone());
    let mut world = World::over(set, provider, locked);
    run_passes(&mut world);
    assert_eq!(world.unavailable, None);
    let provider = &world.recorder;
    // Every callback the original executed was executed here, and no other.
    let expected: Vec<(u32, Slot)> = live
        .blocks
        .iter()
        .map(|block| (block.descriptor, block.slot))
        .collect();
    assert_eq!(provider.compared, expected);
    let mut unique: Vec<(u32, Slot)> = expected
        .iter()
        .map(|(descriptor, slot)| (descriptor >> 8, *slot))
        .collect();
    unique.sort_by_key(|(c, s)| (*c, s.index()));
    unique.dedup();
    // KernelNvlink (PreInitLocked, Load, PostLoad) is physical-only and absent
    // in the emulated attach's walk; every other CONNECTED callback is in `unique`.
    const PHYSICAL_ONLY_CONNECTED: usize = 3;
    assert_eq!(unique.len() + PHYSICAL_ONLY_CONNECTED, CONNECTED.len());
    for ((descriptor, slot), block) in expected.iter().zip(&live.blocks) {
        assert!(
            CONNECTED.contains(&(descriptor >> 8, *slot, block.body)),
            "{descriptor:x} {}",
            slot.name()
        );
    }
    // The whole walk: the same callbacks in the same order with the same
    // lock state and statuses, and the three passes return 0.
    let callbacks: Vec<&String> = provider
        .events
        .iter()
        .filter(|event| event.starts_with("callback "))
        .collect();
    assert_eq!(callbacks.len(), live.callbacks.len());
    for (found, expected) in callbacks.iter().zip(&live.callbacks) {
        assert_eq!(*found, expected);
    }
    let statuses: Vec<String> = provider
        .events
        .iter()
        .filter(|event| event.starts_with("status "))
        .map(|event| event.rsplit_once(' ').unwrap().0.to_string())
        .collect();
    let expected: Vec<String> = live
        .passes
        .iter()
        .map(|(pass, status)| format!("status {pass} {status:x}"))
        .collect();
    assert_eq!(statuses, expected);
    // MemoryManager InitLocked registers its CE scrubber callback (_nv044064rm) with KernelFifo;
    // with KernelBus InitLocked live, OBJFIFO PostLoad now maps and submits the scrubber channel
    // and times out (0x65) while OBJFIFO Load is still a recorder. All 189 callbacks match bit-for-bit.
    assert_eq!(live.passes, [(31220, 0), (31215, 0), (31217, 0x65)]);
    // Sizes of the comparison, so that an oracle that lost its content fails.
    let replay = &provider.replay;
    let total: usize = live.blocks.iter().map(|block| block.events.len()).sum();
    assert_eq!(replay.reads + replay.writes + replay.calls, total);
    assert!(replay.reads >= 11 && replay.writes >= 14 && replay.calls >= 100);
    assert!(provider.state_bytes > 23 * 4000);
    // A body symbol of another chip in a connected slot is not answered.
    let provider = &mut world.recorder;
    let other = MoreEngines {
        first: engine_bodies::FirstEngines {
            platform: &mut provider.replay,
            states: &mut provider.states,
        },
        timer_lists: &provider.timer_lists,
    }
    .call(&callback(KERNEL_FIFO, Slot::Load, 40426), 0);
    assert_eq!(
        other.map(|executed| executed.status()),
        Err(NvStatus::NOT_SUPPORTED)
    );
}

fn callback(class_id: u32, slot: Slot, body: u32) -> Callback {
    Callback {
        descriptor: class_id << 8,
        slot,
        binding: Binding {
            wrapper: 0,
            body,
            hal_slot: 0,
        },
    }
}

#[test]
fn timer_load_is_answered_only_for_empty_lists() {
    let empty = engine_construct::CONSTRUCTED_TIMER_LISTS;
    assert_eq!(
        timer_state_load(&empty, 0).map(|executed| executed.status()),
        Ok(NvStatus::OK)
    );
    // The flags argument is ignored by the original.
    assert_eq!(
        timer_state_load(&empty, 5).map(|executed| executed.status()),
        Ok(NvStatus::OK)
    );
    assert_eq!(
        timer_pre_init_locked(false).map(|executed| executed.status()),
        Ok(NvStatus::OK)
    );
    // The branch behind OBJTMR+24e has no oracle case.
    assert_eq!(
        timer_pre_init_locked(true).map(|executed| executed.status()),
        Err(NvStatus::NOT_SUPPORTED)
    );
    for (alarm_250, os_258) in [(true, false), (false, true), (true, true)] {
        let lists = engine_construct::TimerLists { alarm_250, os_258 };
        assert_eq!(
            timer_state_load(&lists, 0).map(|executed| executed.status()),
            Err(NvStatus::NOT_SUPPORTED)
        );
    }
}

#[test]
fn the_connected_list_names_each_callback_once_with_its_table_body() {
    for (index, (class_id, slot, body)) in CONNECTED.iter().enumerate() {
        assert!(!CONNECTED[..index].contains(&(*class_id, *slot, *body)));
        let class = crate::gpu::engine_set::class_of(class_id << 8).unwrap();
        assert_eq!(
            class.stage[slot.index()].map(|binding| binding.body),
            Some(*body),
            "{} {}",
            class.name,
            slot.name()
        );
    }
}

#[test]
fn kernel_nvlink_physical_only_callbacks_are_in_connected_and_table() {
    for (slot, body) in [
        (Slot::PreInitLocked, 42087),
        (Slot::Load, 42082),
        (Slot::PostLoad, 42085),
    ] {
        assert!(CONNECTED.contains(&(KERNEL_NVLINK, slot, body)));
        let class = crate::gpu::engine_set::class_of(KERNEL_NVLINK << 8).unwrap();
        assert_eq!(
            class.stage[slot.index()].map(|binding| binding.body),
            Some(body)
        );
    }
}
