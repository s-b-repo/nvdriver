//! Base GPU StateLoad pass _nv031217rm (matching 580 source: gpuStateLoad_IMPL
//! with gpuStatePreLoad inlined). Every callee is a caller-supplied service: an
//! unavailable service is an outer `Err` and stops the pass. An executed callee
//! reports its own status inside `Ok`. The PostLoad pass _nv031219rm is one of
//! those callees and is not implemented here.
use super::bringup::ExecutedStatus;
use nv_rs_abi::NvStatus;

pub const NOT_SUPPORTED: NvStatus = NvStatus::NOT_SUPPORTED;
/// Engine Load status that the pass logs before failing on it.
pub const INVALID_ADDRESS: NvStatus = NvStatus(0x1e);
/// Bit 0 of the flags argument.
pub const PRESERVING: u32 = 1;
/// Engine transition ids passed to _nv026840rm, _nv026839rm and _nv013524rm.
pub const TRANSITION_PRE_LOAD: u32 = 4;
pub const TRANSITION_LOAD: u32 = 5;
/// First-failure categories written to GPU+6990.
pub const FAILURE_PRE_LOAD_ENGINE: u32 = 0x10;
pub const FAILURE_PRE_LOAD_UNKNOWN: u32 = 0x11;
pub const FAILURE_LOAD_ENGINE: u32 = 0x12;
pub const FAILURE_LOAD_UNKNOWN: u32 = 0x13;
/// GPU+cac value for which the broadcast loop visits only this GPU.
const NO_DEVICE_CAC: u32 = 0x20;

/// GPU fields the pass reads and writes. Names carry the original offsets.
/// The fields are a snapshot: only the services that receive the state can
/// change them while the pass runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// Bytes e00, e01 and e02 in one little-endian word.
    pub gpu_e00: u32,
    pub gpu_c9c: u32,
    pub gpu_ca4: u32,
    pub gpu_cac: u32,
    pub gpu_95c: bool,
    /// GPU+1fc8 is not null.
    pub gpu_1fc8: bool,
    pub client_423c: u32,
    pub subdevice_4244: u32,
    pub gpu_4de7: bool,
    pub gpu_52f9: bool,
    pub gpu_543e: bool,
    pub gpu_5440: bool,
    pub gpu_4138: u64,
    pub gpu_4218: u64,
    pub gpu_52f1: bool,
    pub gpu_52f3: bool,
    /// First-failure record: category and status.
    pub failure_6990: u32,
    pub failure_6994: u32,
}

/// Opaque engine object identity returned by _nv030522rm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Engine(pub u64);

/// Opaque GPU object identity: this GPU, its parent or an iterated GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gpu(pub u64);

type Service<T> = Result<T, NvStatus>;
type Executed<T> = Result<Result<T, NvStatus>, NvStatus>;

pub trait Services {
    /// _nv049674rm: the counter value. A failed read leaves the original's
    /// zero initial value in place.
    fn performance_counter(&mut self) -> Executed<u64>;
    fn nv013521(&mut self) -> Service<()>;
    fn nv060495(&mut self) -> Service<ExecutedStatus>;
    /// GPU+2f8. The original reads GPU+4de7 and GPU+52f9 again after it.
    fn init_sriov(&mut self, state: &mut State) -> Service<ExecutedStatus>;
    /// GPU+358.
    fn create_default_client_share(&mut self) -> Service<ExecutedStatus>;
    /// _nv030693rm; `None` when null.
    fn nv030693(&mut self) -> Service<Option<u64>>;
    /// Method +528 of the _nv030693rm object.
    fn nv030693_method_528(&mut self, object: u64) -> Service<ExecutedStatus>;
    /// _nv031390rm.
    fn bc_enabled(&mut self) -> Service<bool>;
    /// GPU+dc0 and GPU+db0.
    fn descriptor_count(&mut self) -> Service<u32>;
    fn descriptor(&mut self, index: u32) -> Service<u32>;
    /// _nv030522rm.
    fn engine(&mut self, descriptor: u32) -> Service<Option<Engine>>;
    /// Word 4c of the engine object.
    fn engine_word_4c(&mut self, engine: Engine) -> Service<u32>;
    /// _nv026840rm(engine, transition, data) and _nv026839rm(engine, transition, data).
    fn log_transition_pre(&mut self, engine: Engine, transition: u32) -> Service<()>;
    fn log_transition_post(&mut self, engine: Engine, transition: u32) -> Service<()>;
    /// Engine vtable +60.
    fn engine_pre_load(&mut self, engine: Engine, flags: u32) -> Service<ExecutedStatus>;
    /// Engine vtable +68.
    fn engine_load(&mut self, engine: Engine, flags: u32) -> Service<ExecutedStatus>;
    /// _nv054117rm(0, 0). The original ignores its result.
    fn release_gpu_locks(&mut self) -> Service<()>;
    /// _nv054115rm(0, 0x400001).
    fn acquire_gpu_locks(&mut self) -> Service<ExecutedStatus>;
    /// _nv013524rm(GPU, GPU+6998, transition, word 4c, start time, GPU+db0
    /// list, index). The original reads GPU+6990 again after it.
    fn store_engine_failure(
        &mut self,
        state: &mut State,
        transition: u32,
        word_4c: u32,
        start: u64,
        index: u32,
    ) -> Service<()>;
    fn nv060467(&mut self) -> Service<()>;
    fn nv060465(&mut self) -> Service<ExecutedStatus>;
    fn nv030853(&mut self) -> Service<ExecutedStatus>;
    /// GPU+4298 control 0x2080017e with an 8-byte result.
    fn control_2080017e(&mut self, client: u32, subdevice: u32) -> Executed<u64>;
    /// Quadword ab90 of the _nv000672rm entry; `None` when the entry is null.
    fn instance_quad_ab90(&mut self, instance: u32) -> Service<Option<u64>>;
    /// The original executes UD2 here and never returns. The sink names the
    /// outer error that ends the pass.
    fn invalid_instruction(&mut self) -> NvStatus;
    /// _nv031447rm.
    fn nv031447(&mut self) -> Service<u32>;
    /// _nv031219rm(GPU object, flags): the PostLoad pass. It owns its own
    /// entries in the first-failure record of the state.
    fn post_load(&mut self, state: &mut State, gpu: Gpu, flags: u32) -> Service<ExecutedStatus>;
    /// This GPU object as a loop subject.
    fn this_gpu(&mut self) -> Service<Gpu>;
    /// Word 908, byte 90c and word c9c of a GPU object.
    fn gpu_word_908(&mut self, gpu: Gpu) -> Service<u32>;
    fn gpu_byte_90c(&mut self, gpu: Gpu) -> Service<bool>;
    fn gpu_word_c9c(&mut self, gpu: Gpu) -> Service<u32>;
    /// Clears bytes 948 and 9a6 of a GPU object.
    fn clear_gpu_948_9a6(&mut self, gpu: Gpu) -> Service<()>;
    /// _nv031400rm: attach count and attach mask.
    fn attach_info(&mut self) -> Service<(u32, u32)>;
    /// _nv031424rm(mask, iterator).
    fn next_gpu(&mut self, mask: u32, iterator: &mut u32) -> Service<Option<Gpu>>;
    fn nv031415(&mut self) -> Service<u32>;
    fn nv031475(&mut self, value: u32) -> Service<()>;
    fn nv000797(&mut self) -> Service<()>;
    /// _nv031494rm(value, 1).
    fn nv031494(&mut self, value: u32) -> Service<()>;
    /// _nv031407rm object and its word 50.
    fn nv031407(&mut self) -> Service<u64>;
    fn nv031407_word_50(&mut self, object: u64) -> Service<u32>;
    /// _nv031395rm(GPU+cac).
    fn device_gpu_mask(&mut self, cac: u32) -> Service<u32>;
    /// _nv031426rm.
    fn parent_gpu(&mut self) -> Service<Gpu>;
    /// _nv031478rm(GPU, 1, 0, begin, "gpuStateLoad_IMPL").
    fn nv031478(&mut self, begin: bool) -> Service<()>;
    /// _nv031482rm.
    fn set_bc_enabled(&mut self, enabled: bool) -> Service<()>;
    fn nv036619(&mut self) -> Service<bool>;
    /// _nv041837rm(GPU, GPU+1fc8).
    fn nv041837(&mut self) -> Service<bool>;
    /// _nv031288rm(system+218, instance, {GPU+ca4, 0}).
    fn nv031288(&mut self, instance: u32, gpu_ca4: u32) -> Service<ExecutedStatus>;
    /// _nv043825rm(GPU, GPU+1ed0).
    fn nv043825(&mut self) -> Service<ExecutedStatus>;
    /// _nv047869rm(0xe813abb, code, argument).
    fn log(&mut self, code: u32, argument: Option<u32>);
    /// _nv047869rm(0xe813abb, code, first, second).
    fn log2(&mut self, code: u32, first: u32, second: u32);
    /// _nv046745rm(line).
    fn assert_site(&mut self, line: u32);
    /// _nv046747rm(status, line).
    fn assert_status(&mut self, status: NvStatus, line: u32);
    /// _nv046751rm(4, line).
    fn check_level4(&mut self, line: u32);
}

/// Records a category only while the first-failure record is empty.
fn record(state: &mut State, category: u32, status: NvStatus) -> NvStatus {
    if state.failure_6990 == 0 {
        state.failure_6990 = category;
        state.failure_6994 = status.0;
    }
    status
}

fn unknown(state: &mut State, status: NvStatus) -> NvStatus {
    record(state, FAILURE_LOAD_UNKNOWN, status)
}

fn full_sriov(state: &State) -> bool {
    state.gpu_4de7 && !state.gpu_52f9
}

/// Engine failure: category and status first, then the transition details,
/// then `fallback` if the record reads empty after _nv013524rm.
fn engine_failure<S: Services>(
    services: &mut S,
    state: &mut State,
    (category, fallback): (u32, u32),
    transition: u32,
    (engine, index): (Engine, u32),
    start: u64,
    status: NvStatus,
) -> Service<NvStatus> {
    if state.failure_6990 != 0 {
        return Ok(status);
    }
    state.failure_6990 = category;
    state.failure_6994 = status.0;
    let word_4c = services.engine_word_4c(engine)?;
    services.store_engine_failure(state, transition, word_4c, start, index)?;
    Ok(record(state, fallback, status))
}

/// gpuStatePreLoad. The inner `Err` is the executed failure, already recorded.
fn pre_load<S: Services>(
    services: &mut S,
    state: &mut State,
    flags: u32,
) -> Service<Result<(), NvStatus>> {
    let count = services.descriptor_count()?;
    let start = match services.performance_counter()? {
        Ok(start) => start,
        Err(status) => {
            services.log(0x0b8e_1000, Some(status.0));
            services.assert_status(status, 0xb8e);
            0
        }
    };
    for index in 0..count {
        let descriptor = services.descriptor(index)?;
        let Some(engine) = services.engine(descriptor)? else {
            continue;
        };
        services.log_transition_pre(engine, TRANSITION_PRE_LOAD)?;
        let executed = services.engine_pre_load(engine, flags);
        services.log_transition_post(engine, TRANSITION_PRE_LOAD)?;
        let status = executed?.status();
        if services.bc_enabled()? {
            services.log(0x0bac_0000, None);
            services.assert_site(0xbac);
        }
        if status != NvStatus::OK && status != NOT_SUPPORTED {
            return Ok(Err(engine_failure(
                services,
                state,
                (FAILURE_PRE_LOAD_ENGINE, FAILURE_PRE_LOAD_UNKNOWN),
                TRANSITION_PRE_LOAD,
                (engine, index),
                start,
                status,
            )?));
        }
        services.release_gpu_locks()?;
        let locked = services.acquire_gpu_locks()?.status();
        if locked != NvStatus::OK {
            return Ok(Err(record(state, FAILURE_PRE_LOAD_UNKNOWN, locked)));
        }
    }
    Ok(Ok(()))
}

/// The per-engine Load loop. `start` is the counter read at pass entry.
fn load_engines<S: Services>(
    services: &mut S,
    state: &mut State,
    flags: u32,
    start: u64,
) -> Service<Result<(), NvStatus>> {
    for index in 0..services.descriptor_count()? {
        let descriptor = services.descriptor(index)?;
        let Some(engine) = services.engine(descriptor)? else {
            continue;
        };
        services.log_transition_pre(engine, TRANSITION_LOAD)?;
        let executed = services.engine_load(engine, flags);
        services.log_transition_post(engine, TRANSITION_LOAD)?;
        let status = executed?.status();
        if status == INVALID_ADDRESS {
            services.log(0x0c65_0000, None);
        }
        if services.bc_enabled()? {
            services.log(0x0c6e_0000, None);
            services.assert_site(0xc6e);
        }
        if status != NvStatus::OK && status != NOT_SUPPORTED {
            return Ok(Err(engine_failure(
                services,
                state,
                (FAILURE_LOAD_ENGINE, FAILURE_LOAD_UNKNOWN),
                TRANSITION_LOAD,
                (engine, index),
                start,
                status,
            )?));
        }
        services.release_gpu_locks()?;
        let locked = services.acquire_gpu_locks()?.status();
        if locked != NvStatus::OK {
            return Ok(Err(unknown(state, locked)));
        }
    }
    Ok(Ok(()))
}

/// GPU+4218 from control 0x2080017e or from the _nv000672rm instance entry.
fn init_gpu_4218<S: Services>(
    services: &mut S,
    state: &mut State,
) -> Service<Result<(), NvStatus>> {
    state.gpu_4218 = 0;
    if state.gpu_e00 & 0x00ff_00ff == 0 {
        match services.control_2080017e(state.client_423c, state.subdevice_4244)? {
            Ok(value) => state.gpu_4218 = value,
            // 4218 stays 0 when the control is not supported, exactly as the
            // original's missing-control path does.
            Err(NOT_SUPPORTED) => return Ok(Ok(())),
            Err(status) => {
                services.log(0x0c9c_1000, Some(0));
                return Ok(Err(unknown(state, status)));
            }
        }
    } else if state.gpu_4de7 {
        if state.gpu_e00 & 0xff == 0 {
            return Err(services.invalid_instruction());
        }
        let Some(value) = services.instance_quad_ab90(state.gpu_c9c)? else {
            services.log(0x1d5d_0000, None);
            services.assert_site(0x1d5d);
            return Err(services.invalid_instruction());
        };
        state.gpu_4218 = value;
    }
    Ok(Ok(()))
}

/// One broadcast loop interval over the GPUs of this device.
struct Broadcast {
    mask: u32,
    restore: bool,
    first: Gpu,
}

fn broadcast_begin<S: Services>(services: &mut S, state: &State) -> Service<Broadcast> {
    if state.gpu_cac == NO_DEVICE_CAC {
        services.nv031478(true)?;
        return Ok(Broadcast {
            mask: 0,
            restore: false,
            first: services.this_gpu()?,
        });
    }
    let mask = services.device_gpu_mask(state.gpu_cac)?;
    let parent = services.parent_gpu()?;
    let mask = mask & !(1u32 << (services.gpu_word_c9c(parent)? & 31));
    let restore = services.bc_enabled()?;
    services.nv031478(true)?;
    let first = services.parent_gpu()?;
    services.set_bc_enabled(false)?;
    Ok(Broadcast {
        mask,
        restore,
        first,
    })
}

fn broadcast_end<S: Services>(services: &mut S, restore: bool) -> Service<()> {
    if restore {
        services.set_bc_enabled(true)?;
    }
    services.nv031478(false)
}

/// Whether a broadcast loop body runs for this GPU.
fn selected<S: Services>(services: &mut S, mask: u32, gpu: Gpu) -> Service<bool> {
    Ok(
        mask == 0
            || services.gpu_word_908(gpu)? & 0x00ff_ff00 == 0
            || services.gpu_byte_90c(gpu)?,
    )
}

fn resume_recheck<S: Services>(services: &mut S, state: &State) -> Service<bool> {
    let this = services.this_gpu()?;
    Ok(services.gpu_byte_90c(this)? && state.gpu_5440)
}

/// PostLoad for a lone GPU. The inner `Err` is the executed PostLoad failure.
fn post_load_single<S: Services>(
    services: &mut S,
    state: &mut State,
    flags: u32,
) -> Service<Result<(), NvStatus>> {
    let this = services.this_gpu()?;
    let status = services.post_load(state, this, flags)?.status();
    if status != NvStatus::OK {
        return Ok(Err(unknown(state, status)));
    }
    if resume_recheck(services, state)? {
        let mut iterator = 0;
        let mut powered = 1u32;
        let (count, mask) = services.attach_info()?;
        while let Some(gpu) = services.next_gpu(mask, &mut iterator)? {
            if services.gpu_word_908(gpu)? & 0x00ff_ff00 == 0 {
                powered = powered.wrapping_add(1);
            }
        }
        if count == powered {
            let value = services.nv031415()?;
            services.nv031475(value)?;
            services.nv000797()?;
        }
    }
    Ok(Ok(()))
}

/// PostLoad for every selected GPU once _nv031447rm reports more than one.
/// Returns the status the pass carries to its tail.
fn post_load_broadcast<S: Services>(
    services: &mut S,
    state: &mut State,
    flags: u32,
) -> Service<NvStatus> {
    let object = services.nv031407()?;
    let mut iterator = 0;
    let Broadcast {
        mask,
        restore,
        first,
    } = broadcast_begin(services, state)?;
    let mut ready = 0u32;
    let mut current = Some(first);
    while let Some(gpu) = current {
        if selected(services, mask, gpu)? {
            ready = ready.wrapping_add(1);
        }
        current = services.next_gpu(mask, &mut iterator)?;
    }
    broadcast_end(services, restore)?;
    if services.nv031447()? != ready
        || services.nv031407_word_50(object)? & !(1u32 << (state.gpu_c9c & 31)) != 0
    {
        return Ok(NvStatus::OK);
    }

    iterator = 0;
    let Broadcast {
        mask,
        restore,
        first,
    } = broadcast_begin(services, state)?;
    current = Some(first);
    while let Some(gpu) = current {
        if selected(services, mask, gpu)? {
            services.clear_gpu_948_9a6(gpu)?;
        }
        current = services.next_gpu(mask, &mut iterator)?;
    }
    broadcast_end(services, restore)?;

    iterator = 0;
    let Broadcast {
        mask,
        restore,
        first,
    } = broadcast_begin(services, state)?;
    let mut status = NvStatus::OK;
    current = Some(first);
    while let Some(gpu) = current {
        if selected(services, mask, gpu)? {
            status = services.post_load(state, gpu, flags)?.status();
            if status != NvStatus::OK {
                break;
            }
        }
        current = services.next_gpu(mask, &mut iterator)?;
    }
    broadcast_end(services, restore)?;
    if resume_recheck(services, state)? {
        let value = services.nv031415()?;
        services.nv031475(value)?;
        services.nv000797()?;
        services.nv031494(value)?;
    }
    Ok(status)
}

/// GPU+1fc8 is set and _nv041837rm accepts it.
fn nv041837_active<S: Services>(services: &mut S, state: &State) -> Service<bool> {
    Ok(state.gpu_1fc8 && services.nv041837()?)
}

/// Returns the executed original status. The caller holds the GPU locks.
pub fn load<S: Services>(services: &mut S, state: &mut State, flags: u32) -> Service<NvStatus> {
    let start = match services.performance_counter()? {
        Ok(start) => start,
        Err(status) => {
            services.log(0x0bdc_1000, Some(status.0));
            services.assert_status(status, 0xbdc);
            0
        }
    };
    state.gpu_4138 = 0;
    services.nv013521()?;
    let preserving = flags & PRESERVING != 0;
    if full_sriov(state) && preserving {
        let status = services.nv060495()?.status();
        if status != NvStatus::OK {
            services.log(0x0bf2_1000, Some(status.0));
            return Ok(unknown(state, status));
        }
    }
    let status = services.init_sriov(state)?.status();
    if status != NvStatus::OK {
        services.log(0x0c01_1000, Some(status.0));
        return Ok(unknown(state, status));
    }
    if !preserving {
        let status = services.create_default_client_share()?.status();
        if status != NvStatus::OK {
            return Ok(unknown(state, status));
        }
    } else if full_sriov(state) {
        if let Some(object) = services.nv030693()? {
            let status = services.nv030693_method_528(object)?.status();
            if status != NvStatus::OK {
                services.log(0x0c0e_1000, Some(status.0));
                return Ok(unknown(state, status));
            }
        }
    }
    if services.bc_enabled()? {
        services.log(0x0c25_0000, None);
        services.assert_site(0xc25);
    }
    if let Err(status) = pre_load(services, state, flags)? {
        return Ok(status);
    }
    if preserving && state.gpu_543e {
        services.nv060467()?;
        let status = services.nv060465()?.status();
        if status != NvStatus::OK {
            services.log(0x0c3c_1000, Some(status.0));
            return Ok(unknown(state, status));
        }
    }
    state.gpu_52f1 = true;
    if let Err(status) = load_engines(services, state, flags, start)? {
        return Ok(status);
    }
    if services.nv030853()?.status() != NvStatus::OK {
        services.log(0x0c96_0000, None);
        services.check_level4(0xc96);
    }
    if let Err(status) = init_gpu_4218(services, state)? {
        return Ok(status);
    }
    let status = if services.nv031447()? <= 1 {
        if let Err(status) = post_load_single(services, state, flags)? {
            return Ok(status);
        }
        NvStatus::OK
    } else {
        post_load_broadcast(services, state, flags)?
    };
    if services.nv036619()? && !state.gpu_95c && !nv041837_active(services, state)? {
        let executed = services.nv031288(state.gpu_c9c, state.gpu_ca4)?.status();
        if executed != NvStatus::OK {
            services.log2(0x0cfe_1100, executed.0, state.gpu_ca4);
        }
    }
    state.gpu_52f1 = false;
    state.gpu_52f3 = true;
    if !nv041837_active(services, state)? && !preserving {
        let checked = services.nv043825()?.status();
        if checked != NvStatus::OK {
            services.log(0x0d1d_1000, Some(checked.0));
            services.assert_status(checked, 0xd1d);
            return Ok(unknown(state, checked));
        }
    }
    if status != NvStatus::OK {
        unknown(state, status);
    }
    Ok(status)
}

#[cfg(test)]
#[path = "base_load_tests.rs"]
mod tests;
