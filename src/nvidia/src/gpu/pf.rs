//! Selected PF-monolithic PreInit/Load wrappers _nv031221/_nv031218.
//! Base engine passes alone are insufficient. Required children have no success
//! defaults, and returning OK here never publishes hardware readiness.
use super::{bringup::ExecutedStatus, RuntimeVariant};
use nv_rs_abi::NvStatus;
#[path = "pf_board_ids.rs"]
mod board_ids;
#[path = "pf_illumination.rs"]
pub mod illumination;
#[path = "pf_pcirom.rs"]
pub mod pcirom;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VbiosId(pub u64);
#[derive(Clone, Copy)]
pub struct Vbios {
    pub id: VbiosId,
    pub platform_58c: u32,
    pub flag_2cf: bool,
    pub word_2d0: u16,
    pub flag_2d2: bool,
}
#[derive(Clone, Copy)]
pub struct CpuSignature {
    pub word_118: u32,
    pub word_11c: u32,
}
/// Actual selected GPU+688 callback. Keep both original stores rather than
/// applying GV100's value to every hardware-family binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreInitTimingBinding {
    Nv030840,
    Nv030841,
}
pub struct State {
    pub illumination: illumination::State,
    /// Selected GPU+688 (_nv030841rm) initializes this raw software field.
    pub gpu_6b40: u32,
    pub timing_binding: PreInitTimingBinding,
    pub illumination_identity: illumination::GpuIdentity,
    pub runtime: RuntimeVariant,
    pub gpu_6d2a: bool,
    pub word_6d3e: u16,
    pub flag_6d40: bool,
    /// Original RM control architecture units (GV1000x140), not BOOT bits0x14.
    pub architecture_d00: u32,
    pub implementation_d04: u32,
    pub gpu_984: bool,
    pub gpu_985: bool,
    pub cpu: Option<CpuSignature>,
    pub vbios: Option<Vbios>,
    pub gpu_914: bool,
    pub attached_915: bool,
    pub reset_918: u8,
    pub gpu_69e4: u32,
    pub gpu_6df0: u32,
    pub gpu_6e00: u64,
    pub gpu_6e10: u64,
    /// Legacy name: GPU+cee is the PCI device ID, upper half of packed+cec.
    pub board_id_cee: u16,
    pub board_policy_9ad: bool,
    pub engine_2068_present: bool,
    pub engine_2068_child_present: bool,
    pub engine_2068_child_324_bit0: bool,
    pub first_error_category_6990: u32,
    pub first_error_status_6994: NvStatus,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Nv030826,
    BasePreInit,
    Engine1ec0C68(u32),
    Vbios1a0(VbiosId),
    Vbios248(VbiosId),
    BaseLoad(u32),
    Nv030852,
    Nv050291,
    Nv050526,
    BoardNv000080(u16),
    Gpu5e8,
}
pub struct Admission {
    pub status: NvStatus,
    pub blocked: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diagnostic {
    PreInitFailure(NvStatus),
    LoadFailure(FailureStage, NvStatus),
    BoardOperationFailure(u16, NvStatus),
    PciRomDeviceMismatch { pci_device: u16, rom_device: u16 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureStage {
    Admission,
    Blocked,
    GpuUnavailable,
    Engine1ec0,
    Vbios248,
    BaseLoad,
}
pub trait Io: illumination::Io {
    /// Actual child calls may update the supplied software fields. The owner
    /// must retain the original child topology through the complete operation;
    /// it must not replace/free the captured VBIOS or engine2068 objects.
    fn call(&mut self, call: Call, state: &mut State) -> Result<ExecutedStatus, NvStatus>;
    fn admission(&mut self, state: &mut State) -> Result<Admission, NvStatus>;
    fn vbios_250(&mut self, vbios: VbiosId, state: &mut State) -> Result<bool, NvStatus>;
    /// Retain the requested VBIOS owner and actual primary/alternate ROM views
    /// through comparison. Slice lengths match original declared image lengths;
    /// no guessed ID/default image and no sysfs/foreign-driver borrowing.
    fn pcirom_images(&mut self, vbios: VbiosId) -> Result<pcirom::Images<'_>, NvStatus>;
    fn diagnostic(&mut self, event: Diagnostic);
}
fn call<I: Io>(io: &mut I, op: Call, state: &mut State) -> Result<NvStatus, NvStatus> {
    Ok(io.call(op, state)?.status())
}
fn require_pf(state: &State) -> Result<(), NvStatus> {
    if state.runtime == RuntimeVariant::PfMonolithic {
        Ok(())
    } else {
        Err(NvStatus::NOT_SUPPORTED)
    }
}
fn first_error(state: &mut State, status: NvStatus) {
    if state.first_error_category_6990 == 0 {
        state.first_error_category_6990 = 0x14;
        state.first_error_status_6994 = status;
    }
}
fn load_failure<I: Io>(
    io: &mut I,
    state: &mut State,
    stage: FailureStage,
    status: NvStatus,
) -> NvStatus {
    io.diagnostic(Diagnostic::LoadFailure(stage, status));
    first_error(state, status);
    status
}
pub fn pre_init<I: Io>(io: &mut I, state: &mut State) -> Result<NvStatus, NvStatus> {
    require_pf(state)?;
    state.gpu_6b40 = match state.timing_binding {
        PreInitTimingBinding::Nv030840 => 8_000_000,
        PreInitTimingBinding::Nv030841 => 20_000_000,
    };
    if state.gpu_6d2a {
        crate::discard::status(call(io, Call::Nv030826, state)?);
    }
    // _nv031055: full word6d3e and nonzero byte6d40, proven in original asm.
    let status = if state.word_6d3e != 0 || state.flag_6d40 {
        NvStatus::NOT_SUPPORTED
    } else {
        NvStatus::OK
    };
    if status != NvStatus::OK {
        io.diagnostic(Diagnostic::PreInitFailure(status));
        return Ok(status);
    }
    if let Some(vbios) = state.vbios {
        if let Some(cpu) = state.cpu {
            let family = cpu.word_118 & 15;
            let extended = (cpu.word_118 >> 4) & 255;
            let model_low = cpu.word_11c & 15;
            let model_high = (cpu.word_11c >> 4) & 15;
            let signature_matches = (family == 15
                && extended == 10
                && model_low == 0
                && model_high == 4)
                || (family == 6 && extended == 0 && matches!(model_low, 7 | 10) && model_high == 9);
            if vbios.platform_58c == 0x24 || (vbios.platform_58c == 0x23 && signature_matches) {
                state.gpu_984 = true;
            }
        }
        if vbios.platform_58c == 0x27 {
            state.gpu_985 = true;
        }
    }
    call(io, Call::BasePreInit, state)
}
pub fn load<I: Io>(io: &mut I, state: &mut State, flags: u32) -> Result<NvStatus, NvStatus> {
    require_pf(state)?;
    let captured_vbios = state.vbios.map(|v| v.id);
    let captured_engine_2068 = state.engine_2068_present;
    let admission = io.admission(state)?;
    let mut pending = admission.status;
    if pending != NvStatus::OK && pending != NvStatus::NOT_SUPPORTED {
        return Ok(load_failure(io, state, FailureStage::Admission, pending));
    }
    if pending == NvStatus::OK && admission.blocked {
        return Ok(load_failure(
            io,
            state,
            FailureStage::Blocked,
            NvStatus(0xb),
        ));
    }
    if !state.attached_915 || state.reset_918 != 0 {
        return Ok(load_failure(
            io,
            state,
            FailureStage::GpuUnavailable,
            NvStatus(0xf),
        ));
    }
    // _nv054331 -> _nv030933/_nv031281: exact Pascal tuples1d..22.
    let forced = state.architecture_d00 == 0x130
        && matches!(state.implementation_d04, 0 | 2 | 4 | 6 | 7 | 8)
        && state.gpu_914;
    let vbios_policy = match captured_vbios {
        None => None,
        Some(id) => {
            let current = state.vbios.filter(|v| v.id == id).ok_or(NvStatus(0x40))?;
            Some(current.flag_2cf && (current.word_2d0 != 0 || current.flag_2d2))
        }
    };
    if forced || vbios_policy == Some(true) {
        pending = call(io, Call::Engine1ec0C68(flags), state)?;
        if pending != NvStatus::OK {
            return Ok(load_failure(io, state, FailureStage::Engine1ec0, pending));
        }
    }
    if let Some(id) = captured_vbios {
        crate::discard::status(call(io, Call::Vbios1a0(id), state)?);
        if state.gpu_69e4 != 4 {
            pending = call(io, Call::Vbios248(id), state)?;
            if pending != NvStatus::OK && io.vbios_250(id, state)? {
                return Ok(load_failure(io, state, FailureStage::Vbios248, pending));
            }
            pending = NvStatus::OK;
        }
    } else if forced {
        pending = NvStatus::OK;
    }
    if state.gpu_69e4 != 4 {
        let current_vbios = state.vbios.map(|v| v.id).ok_or(NvStatus(0x40))?;
        let comparison = pcirom::compare(state.board_id_cee, io.pcirom_images(current_vbios)?)?;
        pending = comparison.status;
        if pending != NvStatus::OK {
            io.diagnostic(Diagnostic::PciRomDeviceMismatch {
                pci_device: state.board_id_cee,
                rom_device: comparison.rom_device,
            });
        }
    }
    if state.gpu_6df0 == 0 {
        state.gpu_6e00 = 0;
        state.gpu_6e10 = 0;
    }
    let base = call(io, Call::BaseLoad(flags), state)?;
    if base != NvStatus::OK {
        return Ok(load_failure(io, state, FailureStage::BaseLoad, base));
    }
    // Original load ignores an executed illumination child NV_STATUS, while a
    // missing ownership/HAL service must still stop the incomplete operation.
    crate::discard::status(illumination::initialize_logo(io, &mut state.illumination)?);
    crate::discard::status(illumination::initialize_sli(
        io,
        &mut state.illumination,
        state.illumination_identity,
    )?);
    crate::discard::status(call(io, Call::Nv030852, state)?);
    state.board_policy_9ad = board_ids::IDS
        .iter()
        .any(|id| *id as u16 == state.board_id_cee);
    if captured_engine_2068 && state.engine_2068_child_present && state.engine_2068_child_324_bit0 {
        crate::discard::status(call(io, Call::Nv050291, state)?);
        crate::discard::status(call(io, Call::Nv050526, state)?);
    }
    let board_id = state.board_id_cee;
    let board_status = call(io, Call::BoardNv000080(board_id), state)?;
    if board_status != NvStatus::OK {
        io.diagnostic(Diagnostic::BoardOperationFailure(board_id, board_status));
    }
    crate::discard::status(call(io, Call::Gpu5e8, state)?);
    if pending != NvStatus::OK {
        first_error(state, pending);
    }
    Ok(NvStatus::OK)
}

#[cfg(test)]
#[path = "pf_tests.rs"]
mod tests;
