//! Original BIF +0x558=_nv017188 -> _nv017186 and selected GV100 children.
//! Actual register programming, cached state and ordered owned-pool reset.
//! Actual object/child callbacks still require owned state and a real dispatcher.
use super::{LoadInputs, LoadIo, LoadState, POLL_BUDGET_EXHAUSTED};
use nv_rs_abi::NvStatus;
pub struct ClockManagerSnapshot {
    pub pool_present: bool,
}
impl ClockManagerSnapshot {
    pub fn decode_original_layout(clock: &[u8]) -> Result<Self, NvStatus> {
        let b = clock.get(0x8a0..0x8a8).ok_or(NvStatus::INVALID_ARGUMENT)?;
        Ok(Self {
            pool_present: u64::from_le_bytes(b.try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/gv100_error_init.rs:13",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?) != 0,
        })
    }
}
pub struct ErrorState {
    pub bif_994: u32,
    pub bif_97b: bool,
    pub bif_97c: u8,
    pub bif_9ec: u32,
    pub bif_9f0: u32,
    pub bif_9b0: u32,
    pub bif_9b4: u32,
    pub bif_9b8: u32,
    pub bif_9bc: u32,
    pub bif_9c0: u32,
    pub bif_9e4: bool,
    /// Shared original GPU policy word; providers changing other groups must
    /// keep this same owned state synchronized rather than allocate a new copy.
    pub gpu_6d90: u32,
}
impl ErrorState {
    pub fn decode_original_layout(gpu: &[u8], bif: &[u8]) -> Result<Self, NvStatus> {
        fn byte(b: &[u8], o: usize) -> Result<u8, NvStatus> {
            b.get(o).copied().ok_or(NvStatus::INVALID_ARGUMENT)
        }
        fn word(b: &[u8], o: usize) -> Result<u32, NvStatus> {
            let v = b.get(o..o + 4).ok_or(NvStatus::INVALID_ARGUMENT)?;
            Ok(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
        }
        Ok(Self {
            bif_994: word(bif, 0x994)?,
            bif_97b: byte(bif, 0x97b)? != 0,
            bif_97c: byte(bif, 0x97c)?,
            bif_9ec: word(bif, 0x9ec)?,
            bif_9f0: word(bif, 0x9f0)?,
            bif_9b0: word(bif, 0x9b0)?,
            bif_9b4: word(bif, 0x9b4)?,
            bif_9b8: word(bif, 0x9b8)?,
            bif_9bc: word(bif, 0x9bc)?,
            bif_9c0: word(bif, 0x9c0)?,
            bif_9e4: byte(bif, 0x9e4)? != 0,
            gpu_6d90: word(gpu, 0x6d90)?,
        })
    }
}
fn clear_if_set<B: LoadIo>(io: &mut B, offset: u32, bits: u32) -> Result<(), NvStatus> {
    let old = io.read32(offset)?;
    if old & bits != 0 {
        io.write32(offset, old & !bits)?;
    }
    Ok(())
}
fn stop_clock<B: LoadIo>(io: &mut B) -> Result<NvStatus, NvStatus> {
    let old = io.read32(0x1370a0)?;
    if old & 2 == 0 {
        return Ok(NvStatus::OK);
    }
    io.write32(0x1370a0, old & !2)?;
    if io.read32(0x1370a0)? & 0x10000 != 0 {
        return Ok(NvStatus::OK);
    }
    let budget = io.begin_bif_timeout_with(0x14, 0x82)?;
    let mut status = NvStatus::OK;
    for _ in 0..budget.get() {
        // Original _nv049819 is return-only; no invented delay/yield.
        if io.read32(0x1370a0)? & 0x10000 != 0 {
            return Ok(status);
        }
        status = io.check_bif_timeout(0xfe)?;
        if status == NvStatus(0x65) {
            return Ok(status);
        }
    }
    Err(POLL_BUDGET_EXHAUSTED)
}
fn clock_prepare<B: LoadIo>(io: &mut B, p: &LoadInputs) -> Result<(), NvStatus> {
    let Some(clock) = &p.clock_manager else {
        return Ok(());
    };
    // Selected +1c0=_nv020163 ignores the executed +1e0 status, including65.
    crate::discard::status(stop_clock(io)?);
    clear_if_set(io, 0x1371c8, 0x10030003)?;
    clear_if_set(io, 0x1371cc, 0x10030003)?;
    // +1e8=_nv021132 is return-only in this selected chip HAL.
    let old = io.read32(0x137c10)?;
    if old | 0x1001 != old {
        io.write32(0x137c10, old | 0x1001)?;
    }
    clear_if_set(io, 0x137c04, 3)?;
    if clock.pool_present {
        crate::gpu::clock_pool::reset_present(io).map_err(crate::gpu::clock_pool::Error::status)?;
    }
    Ok(())
}
/// Full selected BIF error/control setup body. Checked faults stop with prior
/// writes retained; the wrapper mask is not attempted after lost/unavailable IO.
pub fn initialize<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
) -> Result<NvStatus, NvStatus> {
    if !p.gpu_4de4 {
        s.error.bif_9f0 = 0x32a; // +568=_nv017383
        crate::discard::status(io.read32(0x88088)?);
        if s.error.bif_994 > 1 {
            crate::discard::status(io.read32(0x8a088)?);
        }
        let value = io.read32(0x8c384)?;
        if value & 1 == 0 {
            io.write32(0x8c384, value | 1)?;
        }
        clock_prepare(io, p)?;
        let old324 = io.read32(0x8d324)?;
        let old328 = io.read32(0x8d328)?;
        // Fresh instruction MOVZX R8D,AX deliberately discards upper16 bits.
        io.write32(0x8d328, (old328 & 0xffff) | 0x1010000)?;
        let original154 = io.read32(0x88154)?;
        if s.error.bif_97c == 1 {
            io.write32(0x88154, (original154 & 0xffffff8f) | 0x20)?;
        }
        // +818=_nv017783. The following read snapshots the newly written value.
        let old450 = io.read32(0x137450)?;
        io.write32(
            0x137450,
            (old450 & 0x7ff00000) | (s.error.bif_9f0 & 0xfffff),
        )?;
        let saved450 = io.read32(0x137450)?;
        let config658 = io.read32(0x88658)?;
        let old008 = io.read32(0x8e008)?;
        io.write32(0x8e008, (old008 & !0x10) | 8)?;
        io.write32(0x88658, (config658 & 0xffffffce) | 0xf04)?;
        let base324 = (old324 & 0xbe) | s.error.bif_9ec.wrapping_mul(64000);
        io.write32(0x8d324, base324 | 0xe)?;
        let config88 = io.read32(0x88088)?;
        io.write32(0x88088, config88 | 0x100)?;
        if s.error.bif_994 > 1 {
            let value = io.read32(0x8a088)?;
            io.write32(0x8a088, value | 0x100)?;
        }
        s.error.bif_9b4 = base324 | 0xe;
        s.error.bif_9bc = original154;
        if p.gpu_9a8 {
            s.bif_95e = false;
            // _nv031133 ->031134 group10/sentinel/value1, original data row10:
            // word index0,shift8,mask3. No physical register write occurs here.
            s.error.gpu_6d90 = (s.error.gpu_6d90 & !0x300) | 0x100;
        }
        if !s.bif_95e {
            s.error.bif_9c0 = saved450 | 0x80000000;
            s.error.bif_9b8 = if s.error.bif_97c == 1 {
                (original154 & 0xffffff8f) | 0x40
            } else {
                original154
            };
            s.error.bif_9b0 = base324 | if s.l1ss.bif_95f { 0xf } else { 0x4f };
            s.error.bif_9e4 = true;
        } else {
            s.error.bif_9c0 = saved450;
            s.error.bif_9b8 = original154;
            s.error.bif_9b0 = base324 | if s.l1ss.bif_95f { 0 } else { 0x4e };
            s.error.bif_9e4 = false;
        }
    }
    // _nv017188 wrapper always performs this after its executed core result.
    let value = io.read32(0x8d100)?;
    io.write32(
        0x8d100,
        if s.error.bif_97b {
            (value & 0xffff0000) | 0xff
        } else {
            value | 0xffff
        },
    )?;
    Ok(NvStatus::OK)
}
