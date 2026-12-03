//! GV100 OBJACR Unload: the run of the second HS ACR image, which clears the
//! protected-region registers the Load step left set.
//!
//! Original call chain (chip HAL 0x23, bound by _nv005947rm, _nv006035rm,
//! _nv006032rm, _nv006033rm and _nv005876rm):
//!
//! * Unload _nv016962rm: unless GPU+91d is set, or GPU+69e4 is 1 with byte
//!   +1eb of the GPU+22c0 object clear, OBJACR+130 (_nv016972rm); on success
//!   OBJACR+37d is cleared; then the function at +1b8 of the GPU+20c8 object
//!   when that object's byte +2d8 is set.
//! * _nv016972rm: nothing when the PMU's byte +9a2 is set or the gate
//!   _nv016925rm (region 1 through OBJACR+150, _nv016745rm) finds no region;
//!   the signature placement _nv016965rm on the image the constructor
//!   _nv016731rm prepared with _nv016905rm (type 6: image and layout of the
//!   bundle of OBJACR+2d0, signature records of the bundle of OBJACR+2e0); a
//!   system-memory allocation with owner tag 0xa7 that receives the image;
//!   the boot descriptor with DMA index 4 and the allocation's bus address;
//!   the PMU function at +2e0 (_nv052043rm) because OBJACR+38b is clear; the
//!   status check OBJACR+158 (_nv016730rm) with type 6; PMU+f60 = 0x14 and
//!   the release of the allocation.
//! * _nv052043rm: the state word of the PMU+b08 object (_nv051835rm), the
//!   saved MAILBOX0 (PMU+2d0, _nv052261rm), OBJMC+198, the reset of the
//!   PMU+a00 object twice (_nv052192rm: hold, then release), its interrupt
//!   mask function (_nv052197rm), the five DMA index words (_nv051924rm,
//!   _nv051927rm), DMACTL, the function at +70 of the PMU+c20 object
//!   (_nv052291rm), the boot descriptor to DMEM, the boot loader to IMEM,
//!   the boot vector, the start (_nv052256rm) and the wait _nv052647rm
//!   (_nv052260rm, _nv052215rm).
//! * _nv052192rm with hold: _nv052223rm, _nv052197rm, the halt request
//!   _nv028516rm (_nv028520rm, _nv041589rm), _nv052194rm (_nv030971rm,
//!   _nv052248rm, _nv052252rm) and the wait for the reset bit. With release:
//!   _nv052194rm, the memory scrub wait Falcon+1a0 (_nv028785rm), the two
//!   clock-gating tables (_nv052188rm: GPU+5c8 _nv030977rm, _nv030976rm), the
//!   idle wait _nv052213rm, a read of register 0 and _nv052197rm.
//!
//! The image does not run on SEC2: on a GV100 the Load image runs on SEC2
//! and this one on the PMU, from system memory. The status check nevertheless
//! reads the mailboxes of the SEC2 Falcon, because OBJACR+37f is set; that is
//! what the original instructions do and what `unload` does.
//!
//! Every function here is compared with those instructions by
//! `tools/check_gpu_acr_unload_binary.py`
//! (reports/gpu-acr-unload-validation.json). The physical transcript of the
//! original contains no unload, so this module has instruction-emulation
//! evidence only.
//!
//! Original branches that return `Unsupported` instead of being guessed:
//! OBJACR+391 (_nv016970rm), OBJACR+38b (the image on SEC2), OBJACR+390 with a
//! true result of the GPU+20c8 function at +270, the Falcon bytes +3b6, +3be
//! and +28c4, and OBJACR+38a or +380 (another Falcon for the status check).
use super::{
    acr_load::{self, DescriptorRequest, Error, Unsupported},
    acr_wpr_region, clock_gating, falcon_imem,
    firmware_pack::Pack,
    firmware_signature,
    firmware_unpack::Workspace,
    nvdec_hs_run::{self as flcn, Falcon, GpuFlags},
};
use nv_rs_abi::NvStatus;

/// Bundle of OBJACR+2d0 (_nv016853rm): the image (tags 0x26, 0x24) and its
/// layout (0x1a, 0x19).
pub const BUNDLE_IMAGE: u32 = 0x114_1350;
/// Bundle of OBJACR+2e0 (_nv016844rm): the signature records.
pub const BUNDLE_SIGNATURES: u32 = 0x114_1058;
/// The two records of the bundle of PMU+370 (_nv052066rm, 0x11432e0): tag
/// 0x12, the boot loader's entry and size, and tag 0x23, its code. The
/// container holds them as directly selected descriptors.
pub const LOADER_HEADER: u32 = 0x114_fb00;
pub const LOADER_CODE: u32 = 0x114_fb18;
/// Owner tag stored at +a0 of the descriptor before its allocation.
pub const TAG_IMAGE: u32 = 0xa7;
/// DMA index of the boot descriptor: the fifth of the words the launcher
/// writes at 0x10ae00.
pub const DMA_INDEX: u32 = 4;
/// Image type passed to the PMU launcher and to the status check.
pub const IMAGE_TYPE: u32 = 6;
/// PMU+f60 when no image is running.
pub const NO_IMAGE: u32 = 0x14;
/// Statuses the original returns on the modelled paths.
pub const BUSY: NvStatus = NvStatus(99);
pub const RESET_NOT_ALLOWED: NvStatus = NvStatus(0x1b);
pub const SCRUB_SKIPPED: NvStatus = NvStatus(0x10);
/// Table of the two clock-gating families (_nv052188rm).
pub const PMU_TABLE: u32 = 0x10_a000;
/// Lines the three waits pass to _nv059505rm.
pub const HALT_REQUEST_LINE: u32 = 0x5b;
pub const HOLD_CHECK_LINE: u32 = 0xc4;
pub const IDLE_CHECK_LINE: u32 = 0x16b;
pub const RUN_CHECK_LINE: u32 = 0x101;

const IRQSCLR: u32 = 0x04;
const IRQMSET: u32 = 0x10;
const IRQMCLR: u32 = 0x14;
const IRQDEST: u32 = 0x1c;
const IDLE: u32 = 0x4c;
const ICD_COMMAND: u32 = 0xa4;
const HWCFG: u32 = 0x108;
const RESET: u32 = 0x3c0;
const RESET_ALLOWED: u32 = 0x3c4;
const DMA_WORDS: u32 = 0x10_ae00;
const REG_10AE24: u32 = 0x10_ae24;
const REG_1221FC: u32 = 0x12_21fc;
const BOOT0: u32 = 0;

/// Services of other objects beyond those of the Load step. The PMU class
/// function at vtable +508, called when the idle wait or the run wait ends
/// by time, is `acr_load::Services::pmu_slot_508`.
pub trait Services: acr_load::Services + acr_wpr_region::Services {
    /// The function at +160 of the GPU+1ec8 object, called by _nv041589rm
    /// when the word GPU+e00 is zero. A nonzero status ends the reset's
    /// first half.
    fn power_slot_160(&mut self) -> Result<NvStatus, NvStatus>;
    /// _nv031481rm(mask of _nv031415rm, seven engines, 0), called in the
    /// idle wait after each busy reading.
    fn interrupt_service(&mut self) -> Result<(), NvStatus>;
    /// MemorySystem+f10, called when MemorySystem+8ccf is set.
    fn memory_slot_f10(&mut self) -> Result<(), NvStatus>;
    /// The function at +1b8 of the GPU+20c8 object.
    fn vbios_slot_1b8(&mut self) -> Result<(), NvStatus>;
}

/// The bytes of the PMU Falcon object the chain reads or keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PmuFalcon {
    /// Saved, cleared for the run and restored.
    pub byte_3a7: bool,
    pub byte_3aa: bool,
    /// Set: no idle wait.
    pub byte_3af: bool,
    pub byte_3b6: bool,
    /// Set: the halt request first sets bit 8 of base+0x48.
    pub byte_3bb: bool,
    pub byte_3be: bool,
    pub byte_28c4: bool,
}

/// PMU object state the launcher changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PmuState {
    /// +f34 and +f38: MAILBOX0 as first read by PMU+2d0.
    pub saved_mailbox: Option<u32>,
    /// +42f: set from the start until the wait saw the halt.
    pub byte_42f: bool,
    /// +f60: type of the image started last, `NO_IMAGE` afterwards.
    pub word_f60: u32,
}

/// OBJACR bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcrBytes {
    pub byte_37b: bool,
    /// Set: the status check reads the SEC2 Falcon's mailboxes.
    pub byte_37f: bool,
    pub byte_380: bool,
    pub byte_38a: bool,
    pub byte_38b: bool,
    pub byte_390: bool,
    pub byte_391: bool,
}
impl AcrBytes {
    /// The GV100 values of _nv005809rm; the constructor _nv016731rm changes
    /// none of them without a registry value.
    pub const GV100: Self = Self {
        byte_37b: false,
        byte_37f: true,
        byte_380: false,
        byte_38a: false,
        byte_38b: false,
        byte_390: false,
        byte_391: false,
    };
}

/// What Unload reads from objects this module does not own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inputs {
    pub acr: AcrBytes,
    pub gpu: GpuFlags,
    pub gpu_91d: bool,
    pub gpu_69e4: u32,
    /// Byte +1eb of the GPU+22c0 object.
    pub gpu_22c0_1eb: bool,
    /// GPU+914 and GPU+252c: the cache argument of the allocation.
    pub gpu_914: bool,
    pub gpu_252c: u32,
    pub gpu_97c: bool,
    pub gpu_4de4: bool,
    /// The word at GPU+e00.
    pub gpu_e00: u16,
    /// GPU+997, read by OBJMC+198.
    pub gpu_997: bool,
    /// GPU+1ea0 is set.
    pub mc_present: bool,
    /// Byte +9a2 of the PMU object.
    pub pmu_9a2: bool,
    /// State word at +80 of the object behind PMU+b08: above 1 the launcher
    /// refuses with 99.
    pub pmu_state: u32,
    /// Byte +108 of the GPU+1e70 object.
    pub gpu_1e70_108: bool,
    /// Byte +234 of the GPU+22c8 object, with its child at +11b8 present.
    pub lpwr_234: bool,
    pub memory_8ccf: bool,
    /// Byte +2d8 of the GPU+20c8 object.
    pub vbios_2d8: bool,
    pub clock: clock_gating::Inputs,
    /// Bytes 4 to 15 and 0x4c to 0x53 of the boot descriptor. The original
    /// builds the descriptor on its stack and never stores these twenty
    /// bytes. Zero is what a caller without a reason to do otherwise passes.
    pub stale: [u32; 5],
    /// Largest number of 32-bit words one IMEM transfer may write.
    pub max_imem_words: u32,
}

/// The image as the constructor leaves it at OBJACR+3c0.
pub struct Image<'a> {
    prepared: flcn::Prepared<'a>,
    /// OBJACR+3c0: the record's decoded size.
    bytes: u32,
}
impl Image<'_> {
    /// The bytes the original copies into the allocation.
    pub fn upload_bytes(&self) -> u32 {
        self.bytes.wrapping_add(0xff) & !0xff
    }
}

/// The PMU Falcon for the register helpers.
const fn pmu() -> Falcon {
    let mut falcon = Falcon::gv100_nvdec(0);
    falcon.base = acr_load::PMU_BASE;
    falcon.base2 = 0;
    falcon.engine = 0;
    falcon
}

/// Scratch `prepare` and `unload` share: the decoded image rounded up to 256
/// bytes with the tail `nvdec_hs_run::prepare` uses, then the boot loader
/// code and one small record.
pub fn scratch_bytes(pack: &Pack<'_>) -> Result<usize, Error> {
    let image = [0x26, 0x24, 0x23]
        .into_iter()
        .filter_map(|tag| flcn::tagged(pack, BUNDLE_IMAGE, tag))
        .map(|record| record.header.decoded_size as usize)
        .max()
        .ok_or(Error::Layout)?;
    let loader = pack
        .descriptor(LOADER_CODE)
        .ok_or(Error::Layout)?
        .header
        .decoded_size as usize;
    Ok(((image + 255) & !255) + flcn::SCRATCH_TAIL_BYTES + loader + flcn::SMALL_RECORD_BYTES)
}

/// Whether the container holds every record `prepare` and `unload` read.
pub fn records_present(pack: &Pack<'_>) -> bool {
    [(0x26, 0x1a), (0x24, 0x19)]
        .into_iter()
        .all(|(image, layout)| {
            flcn::tagged(pack, BUNDLE_IMAGE, image).is_some()
                && flcn::tagged(pack, BUNDLE_IMAGE, layout).is_some()
        })
        && [
            acr_load::HS_TAGS.location,
            acr_load::HS_TAGS.index,
            acr_load::HS_TAGS.debug,
            acr_load::HS_TAGS.production,
        ]
        .into_iter()
        .all(|tag| flcn::tagged(pack, BUNDLE_SIGNATURES, tag).is_some())
        && pack.descriptor(LOADER_HEADER).is_some()
        && pack.descriptor(LOADER_CODE).is_some()
}

/// _nv016905rm(gpu, acr, 6, OBJACR+3c0), as the constructor calls it: one
/// read of 0x10ac08 chooses the image record. `scratch` needs
/// `scratch_bytes`; the part after the image stays free for `unload`.
pub fn prepare<'a, S: Services>(
    io: &mut S,
    pack: &Pack<'_>,
    workspace: &mut Workspace,
    scratch: &'a mut [u8],
) -> Result<Result<(Image<'a>, &'a mut [u8]), NvStatus>, Error> {
    let loader = pack
        .descriptor(LOADER_CODE)
        .ok_or(Error::Layout)?
        .header
        .decoded_size as usize;
    let split = scratch
        .len()
        .checked_sub(loader + flcn::SMALL_RECORD_BYTES)
        .ok_or(Error::Buffer)?;
    let (scratch, rest) = scratch.split_at_mut(split);
    let debug = io.read32(flcn::REG_10AC08)? >> 20 & 1 != 0;
    let bytes = flcn::image_tags(pack, BUNDLE_IMAGE, debug)
        .and_then(|tags| flcn::tagged(pack, BUNDLE_IMAGE, tags.0))
        .map(|record| record.header.decoded_size)
        .ok_or(Error::Layout)?;
    Ok(
        match flcn::prepare_tagged(
            pack,
            BUNDLE_IMAGE,
            BUNDLE_SIGNATURES,
            debug,
            acr_load::HS_TAGS,
            workspace,
            scratch,
        )? {
            Ok(prepared) => Ok((Image { prepared, bytes }, rest)),
            Err(status) => Err(status),
        },
    )
}

/// _nv016925rm: whether region 1 reads as set.
pub fn region_set<S: Services>(io: &mut S, acr: AcrBytes) -> Result<bool, Error> {
    if acr.byte_37b {
        return Ok(false);
    }
    Ok(match acr_wpr_region::read_region(io, 1)? {
        Ok(region) => region.end != 0 && region.start <= region.end,
        Err(source) => {
            crate::note::dropped("src/nvidia/src/gpu/acr_unload.rs:323", source);
            false
        }
    })
}

/// _nv052197rm(gpu, object, enable).
fn interrupt_mask<S: Services>(io: &mut S, falcon: &Falcon, enable: bool) -> Result<(), Error> {
    flcn::wr(io, falcon, IRQMCLR, 0xffff)?;
    if enable {
        flcn::wr(io, falcon, IRQDEST, 0xff81_ff52)?;
        flcn::wr(io, falcon, IRQMSET, 0xf3)?;
    }
    Ok(())
}

fn stopped(gpu: GpuFlags) -> bool {
    gpu.byte_917 || gpu.byte_918 || gpu.byte_919 || gpu.byte_926
}

/// _nv028516rm with Falcon+2a8 (_nv028520rm): the halt request.
fn halt<S: Services>(
    io: &mut S,
    falcon: &Falcon,
    state: &PmuFalcon,
    inputs: &Inputs,
) -> Result<NvStatus, Error> {
    io.gpu_section(true)?;
    let status = 'request: {
        if stopped(inputs.gpu) || inputs.gpu_97c {
            break 'request NvStatus::OK;
        }
        // _nv041589rm.
        if inputs.gpu_e00 == 0 {
            let status = io.power_slot_160()?;
            if status != NvStatus::OK {
                break 'request status;
            }
        }
        let mut timeout = io.timeout_start(0, 0)?;
        if state.byte_3bb {
            let value = flcn::rd(io, falcon, flcn::ITFEN)?;
            flcn::wr(io, falcon, flcn::ITFEN, value | 0x100)?;
        }
        flcn::wr(io, falcon, ICD_COMMAND, 2)?;
        loop {
            if flcn::rd(io, falcon, ICD_COMMAND)? & 0x200 != 0 {
                break NvStatus::OK;
            }
            let status = io.timeout_check(&mut timeout, HALT_REQUEST_LINE)?;
            if status != NvStatus::OK {
                break status;
            }
        }
    };
    io.gpu_section(false)?;
    Ok(status)
}

/// _nv052194rm(gpu, object, release): the reset register through
/// _nv052252rm, which reads it back ten times.
fn reset_register<S: Services>(
    io: &mut S,
    falcon: &Falcon,
    release: bool,
) -> Result<NvStatus, Error> {
    // GPU+7c0, _nv030971rm(gpu, 1).
    io.read32(REG_1221FC)?;
    if flcn::rd(io, falcon, RESET_ALLOWED)? >> 4 & 1 == 0 {
        return Ok(RESET_NOT_ALLOWED);
    }
    flcn::wr(io, falcon, RESET, u32::from(!release))?;
    for _ in 0..10 {
        flcn::rd(io, falcon, RESET)?;
    }
    Ok(NvStatus::OK)
}

/// _nv052213rm: waits until base+0x4c reads idle.
fn idle_wait<S: Services>(
    io: &mut S,
    falcon: &Falcon,
    state: &PmuFalcon,
    inputs: &Inputs,
) -> Result<NvStatus, Error> {
    let gpu = inputs.gpu;
    if !gpu.byte_915 || gpu.byte_918 || state.byte_3af {
        return Ok(NvStatus::OK);
    }
    let mut timeout = io.timeout_start(0, 0)?;
    let mut status = NvStatus::OK;
    while flcn::rd(io, falcon, IDLE)? & 0xffff != 0 {
        io.interrupt_service()?;
        if status == flcn::TIMEOUT {
            io.pmu_slot_508()?;
            return Ok(status);
        }
        if stopped(gpu) {
            return Ok(NvStatus::OK);
        }
        status = io.timeout_check(&mut timeout, IDLE_CHECK_LINE)?;
    }
    Ok(NvStatus::OK)
}

/// Falcon+1a0, _nv028785rm, with its status: 0x10 when one of the GPU bytes
/// stops it, the status of a time check that ended the wait otherwise (a
/// wait that ended by time is a success when the next reading is done).
fn scrub_wait<S: Services>(io: &mut S, falcon: &Falcon, gpu: GpuFlags) -> Result<NvStatus, Error> {
    if stopped(gpu) {
        return Ok(SCRUB_SKIPPED);
    }
    io.gpu_section(true)?;
    let mailbox = flcn::rd(io, falcon, flcn::MAILBOX0)?;
    flcn::wr(io, falcon, flcn::MAILBOX0, mailbox)?;
    let mut timeout = io.timeout_start(0, 0)?;
    let status = loop {
        if flcn::scrub_done(io, falcon)? {
            break NvStatus::OK;
        }
        let status = io.timeout_check(&mut timeout, flcn::SCRUB_CHECK_LINE)?;
        if status == flcn::TIMEOUT && flcn::scrub_done(io, falcon)? {
            break NvStatus::OK;
        }
        if status != NvStatus::OK {
            break status;
        }
    };
    io.gpu_section(false)?;
    Ok(status)
}

/// _nv052192rm(gpu, object, release). The launcher discards the status.
fn reset<S: Services>(
    io: &mut S,
    falcon: &Falcon,
    state: &PmuFalcon,
    inputs: &Inputs,
    release: bool,
) -> Result<NvStatus, Error> {
    let gpu = inputs.gpu;
    if !gpu.byte_915 || gpu.byte_918 {
        return Ok(NvStatus::OK);
    }
    if release {
        let status = reset_register(io, falcon, true)?;
        if status != NvStatus::OK {
            return Ok(status);
        }
        let status = scrub_wait(io, falcon, gpu)?;
        if status != NvStatus::OK {
            return Ok(status);
        }
        // _nv052188rm; byte +f8 of the object is set on a GV100.
        clock_gating::load_slcg(io, inputs.clock, PMU_TABLE)?;
        clock_gating::load_blcg(io, inputs.clock, PMU_TABLE)?;
        let status = idle_wait(io, falcon, state, inputs)?;
        if status != NvStatus::OK {
            return Ok(status);
        }
        io.read32(BOOT0)?;
        interrupt_mask(io, falcon, true)?;
        return Ok(NvStatus::OK);
    }
    // _nv052223rm: bit 0 set, the Falcon is already held.
    if flcn::rd(io, falcon, RESET)? & 1 != 0 {
        return Ok(NvStatus::OK);
    }
    interrupt_mask(io, falcon, false)?;
    if state.byte_3a7 {
        return Ok(NvStatus::OK);
    }
    if inputs.gpu_4de4 {
        let status = idle_wait(io, falcon, state, inputs)?;
        if status != NvStatus::OK {
            return Ok(status);
        }
    }
    let status = halt(io, falcon, state, inputs)?;
    if status != NvStatus::OK {
        return Ok(status);
    }
    let status = reset_register(io, falcon, false)?;
    if status != NvStatus::OK {
        return Ok(status);
    }
    let mut timeout = io.timeout_start(0, 0)?;
    let mut status = NvStatus::OK;
    while flcn::rd(io, falcon, RESET)? & 1 == 0 {
        if status == flcn::TIMEOUT {
            return Ok(status);
        }
        if stopped(gpu) {
            return Ok(NvStatus::OK);
        }
        status = io.timeout_check(&mut timeout, HOLD_CHECK_LINE)?;
    }
    Ok(NvStatus::OK)
}

/// The PMU class's reset sequence _nv052253rm on a Falcon that is no longer
/// light-secure (the class's Unload cleared Falcon+3a7), which that Unload
/// runs after a detach command that failed: the idle wait _nv052213rm, whose
/// result is not examined, then _nv052192rm with false and with true, either
/// of which ends the sequence with its status.
///
/// The order is the one `pmu_ls_start` reproduces for the light-secure
/// Falcon (rows of its oracle); the bodies are those of this module's
/// launcher (rows of the unload oracle). The combination itself was not
/// executed as one original call.
pub fn pmu_reset_sequence<S: Services>(
    io: &mut S,
    state: &PmuFalcon,
    inputs: &Inputs,
) -> Result<NvStatus, Error> {
    let falcon = pmu();
    idle_wait(io, &falcon, state, inputs)?;
    let status = reset(io, &falcon, state, inputs, false)?;
    if status != NvStatus::OK {
        return Ok(status);
    }
    reset(io, &falcon, state, inputs, true)
}

/// Public entry point for PMU+2e0 `_nv052043rm` (used by both ACR Unload and
/// GV100 Cold-POST VBIOS Devinit `_nv000286rm`).
pub fn launch_hs<S: Services>(
    io: &mut S,
    pack: &Pack<'_>,
    workspace: &mut Workspace,
    scratch: &mut [u8],
    state: &mut PmuFalcon,
    pmu_state: &mut PmuState,
    inputs: &Inputs,
    descriptor: &[u8; 0x54],
) -> Result<NvStatus, Error> {
    launch(
        io, pack, workspace, scratch, state, pmu_state, inputs, descriptor,
    )
}

/// PMU+2e0, _nv052043rm(gpu, pmu, descriptor, 4, 1, 1, 0, 1, 6, 0, 0).
/// `scratch` holds the boot loader code and one small record.
fn launch<S: Services>(
    io: &mut S,
    pack: &Pack<'_>,
    workspace: &mut Workspace,
    scratch: &mut [u8],
    state: &mut PmuFalcon,
    pmu_state: &mut PmuState,
    inputs: &Inputs,
    descriptor: &[u8; 0x54],
) -> Result<NvStatus, Error> {
    let falcon = pmu();
    if !inputs.mc_present {
        return Ok(NvStatus::NOT_SUPPORTED);
    }
    if inputs.pmu_state > 1 {
        return Ok(BUSY);
    }
    // PMU+2d0, _nv052261rm.
    if pmu_state.saved_mailbox.is_none() {
        pmu_state.saved_mailbox = Some(flcn::rd(io, &falcon, flcn::MAILBOX0)?);
    }
    // The records the constructor part _nv051982rm unpacked.
    let header = pack.descriptor(LOADER_HEADER).ok_or(Error::Layout)?;
    let code = pack.descriptor(LOADER_CODE).ok_or(Error::Layout)?;
    let code_bytes = code.header.decoded_size as usize;
    let (code_area, rest) = scratch
        .split_at_mut_checked(code_bytes)
        .ok_or(Error::Buffer)?;
    let small = rest
        .get_mut(..flcn::SMALL_RECORD_BYTES)
        .ok_or(Error::Buffer)?;
    let words: [u32; 4] = flcn::words(flcn::small::<16>(&header, workspace, small)?);
    flcn::decode(&code, code_area, code_bytes, workspace)?;
    let (entry, bytes) = (words[0], words[3]);
    if bytes & 0xff != 0 {
        return Ok(NvStatus(0x40));
    }
    if bytes as usize > code_bytes || bytes >> 2 > inputs.max_imem_words {
        return Err(Error::Buffer);
    }
    let saved = (state.byte_3a7, state.byte_3aa);
    state.byte_3a7 = false;
    state.byte_3aa = false;
    acr_load::mc_gate(io, inputs.gpu_997)?;
    // Both statuses are discarded.
    reset(io, &falcon, state, inputs, false)?;
    reset(io, &falcon, state, inputs, true)?;
    interrupt_mask(io, &falcon, false)?;
    // PMU+278 and +280: indexes 0 and 2 for the framebuffer, 1 unused, 3
    // and 4 for system memory.
    for (index, value) in [4, 0, 4, 5, 6].into_iter().enumerate() {
        io.write32(DMA_WORDS + index as u32 * 4, value)?;
    }
    let value = flcn::rd(io, &falcon, flcn::DMACTL)?;
    flcn::wr(io, &falcon, flcn::DMACTL, value & !1)?;
    // _nv052291rm.
    let value = io.read32(REG_10AE24)?;
    io.write32(REG_10AE24, value | 0x80)?;
    // The status of the descriptor transfer is only logged.
    acr_load::dmem(io, &falcon, 0, descriptor)?;
    let hardware = flcn::rd(io, &falcon, HWCFG)?;
    flcn::imem(
        io,
        &falcon,
        code_area,
        falcon_imem::Transfer {
            destination: (hardware & 0x1ff)
                .wrapping_sub(bytes >> 8)
                .wrapping_mul(0x100),
            bytes,
            secure: 0,
            tag: entry << 8,
            port: 0,
        },
        inputs.max_imem_words,
    )?;
    flcn::wr(io, &falcon, flcn::BOOTVEC, entry << 8)?;
    // _nv052256rm; Falcon+3a7 is clear here, so the alias is not written.
    let value = flcn::rd(io, &falcon, flcn::CPUCTL)?;
    flcn::wr(io, &falcon, flcn::CPUCTL, value | flcn::CPUCTL_STARTCPU)?;
    pmu_state.byte_42f = true;
    pmu_state.word_f60 = IMAGE_TYPE;
    // _nv052647rm with _nv052260rm: a status other than zero and 0x65 does
    // not end the wait and is returned once the Falcon halts.
    let mut timeout = io.timeout_start(0, 0)?;
    let mut status = NvStatus::OK;
    loop {
        if flcn::rd(io, &falcon, flcn::CPUCTL)? & flcn::CPUCTL_HALTED != 0 {
            break;
        }
        if status == flcn::TIMEOUT {
            io.pmu_slot_508()?;
            break;
        }
        status = io.timeout_check(&mut timeout, RUN_CHECK_LINE)?;
    }
    if status == NvStatus::OK {
        flcn::wr(io, &falcon, IRQSCLR, 0x10)?;
        pmu_state.byte_42f = false;
    }
    state.byte_3a7 = saved.0;
    state.byte_3aa = saved.1;
    Ok(status)
}

/// OBJACR+130, _nv016972rm.
fn unlock<S: Services>(
    io: &mut S,
    pack: &Pack<'_>,
    workspace: &mut Workspace,
    image: &mut Image<'_>,
    scratch: &mut [u8],
    falcon: &mut PmuFalcon,
    pmu_state: &mut PmuState,
    inputs: &Inputs,
) -> Result<NvStatus, Error> {
    let acr = inputs.acr;
    if acr.byte_391 {
        return Err(Error::Unsupported(Unsupported::ImageType));
    }
    if falcon.byte_3b6 || falcon.byte_3be || falcon.byte_28c4 || acr.byte_38a || acr.byte_380 {
        return Err(Error::Unsupported(Unsupported::Preamble));
    }
    if inputs.pmu_9a2 || !region_set(io, acr)? {
        return Ok(NvStatus::OK);
    }
    // _nv016965rm; PMU+3d8 reads the fuse word.
    let prepared = &mut image.prepared;
    let debug_fuse = io.read32(flcn::REG_10AC08)? >> 20 & 1 != 0;
    firmware_signature::apply(
        prepared.image,
        &prepared.production_signature[..prepared.signature_bytes as usize],
        &prepared.debug_signature[..prepared.signature_bytes as usize],
        firmware_signature::Policy {
            debug_fuse,
            signature_version: 0,
            maximum_version: prepared.versions[0],
            signature_count: prepared.signature_count,
            signature_bytes: prepared.signature_bytes,
            patch_location: prepared.patch_location,
            patch_index: prepared.patch_index,
        },
    )
    .map_err(Error::Signature)?;
    if acr.byte_390 && io.vbios_slot_270()? {
        return Err(Error::Unsupported(Unsupported::SecondImage));
    }
    if acr.byte_38b {
        return Err(Error::Unsupported(Unsupported::SecondImage));
    }
    let bytes = image.bytes.wrapping_add(0xff) & !0xff;
    let source = image
        .prepared
        .image
        .get(..bytes as usize)
        .ok_or(Error::Layout)?;
    let layout = image.prepared.layout.0;
    let allocation = match io.descriptor_create(DescriptorRequest {
        bytes: u64::from(bytes),
        alignment: 0x100,
        contiguous: true,
        space: acr_load::SPACE_SYSTEM,
        cache: if inputs.gpu_914 { inputs.gpu_252c } else { 1 },
        flags: 0,
    })? {
        Ok(allocation) => allocation,
        Err(status) => return Ok(status),
    };
    let status = 'run: {
        let address = match io.descriptor_allocate(allocation, TAG_IMAGE)? {
            Ok(address) => address,
            Err(status) => break 'run status,
        };
        io.gpu_section(true)?;
        let mapped = io.map(allocation, 0)?;
        if mapped {
            io.store_words(allocation, 0, source)?;
            io.unmap(allocation, 0)?;
        }
        io.gpu_section(false)?;
        if !mapped {
            break 'run acr_load::NO_MEMORY;
        }
        let mut descriptor = [0u8; 0x54];
        for (offset, value) in [
            (0x04, inputs.stale[0]),
            (0x08, inputs.stale[1]),
            (0x0c, inputs.stale[2]),
            (0x20, DMA_INDEX),
            (0x24, address as u32),
            (0x28, (address >> 32) as u32),
            (0x2c, layout[0]),
            (0x30, layout[1]),
            (0x34, layout[5]),
            (0x38, layout[6]),
            (0x4c, inputs.stale[3]),
            (0x50, inputs.stale[4]),
        ] {
            acr_load::put(&mut descriptor, offset, value);
        }
        let data = address.wrapping_add(u64::from(layout[2]));
        acr_load::put(&mut descriptor, 0x40, data as u32);
        acr_load::put(&mut descriptor, 0x44, (data >> 32) as u32);
        acr_load::put(&mut descriptor, 0x48, layout[3]);
        if inputs.lpwr_234 {
            io.lpwr_slot_178()?;
        }
        if inputs.gpu_1e70_108 {
            io.gpu_1e70_slot_100()?;
        }
        if inputs.memory_8ccf {
            io.memory_slot_f10()?;
        }
        let status = launch(
            io,
            pack,
            workspace,
            scratch,
            falcon,
            pmu_state,
            inputs,
            &descriptor,
        )?;
        if status != NvStatus::OK {
            break 'run status;
        }
        // OBJACR+158 with type 6: OBJACR+37f chooses the Falcon.
        let mut checked = pmu();
        if acr.byte_37f {
            checked.base = acr_load::SEC2_BASE;
        }
        acr_load::run_status(io, &checked)?
    };
    pmu_state.word_f60 = NO_IMAGE;
    acr_load::release(io, Some(allocation))?;
    Ok(status)
}

/// OBJACR Unload, _nv016962rm. `image` and `scratch` come from `prepare`.
/// `acr_37d` is OBJACR+37d, cleared unless the unlock run failed.
pub fn unload<S: Services>(
    io: &mut S,
    pack: &Pack<'_>,
    workspace: &mut Workspace,
    image: &mut Image<'_>,
    scratch: &mut [u8],
    falcon: &mut PmuFalcon,
    pmu_state: &mut PmuState,
    acr_37d: &mut bool,
    inputs: &Inputs,
) -> Result<NvStatus, Error> {
    let mut status = NvStatus::OK;
    if !inputs.gpu_91d && (inputs.gpu_69e4 != 1 || inputs.gpu_22c0_1eb) {
        status = unlock(
            io, pack, workspace, image, scratch, falcon, pmu_state, inputs,
        )?;
    }
    if status == NvStatus::OK {
        *acr_37d = false;
    }
    if inputs.vbios_2d8 {
        io.vbios_slot_1b8()?;
    }
    Ok(status)
}

#[cfg(test)]
#[path = "acr_unload_tests.rs"]
mod tests;
