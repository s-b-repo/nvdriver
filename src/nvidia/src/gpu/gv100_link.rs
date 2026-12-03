//! Original GV100 _nv017755 -> _nv017105 link-control operation.
use super::{set_4a0, set_4a8, LoadInputs, LoadIo, LoadState, POLL_BUDGET_EXHAUSTED};
use nv_rs_abi::NvStatus;

fn spend(left: &mut u32) -> Result<(), NvStatus> {
    if *left == 0 {
        return Err(POLL_BUDGET_EXHAUSTED);
    }
    *left -= 1;
    Ok(())
}
/// Execute original +0x468 wrapper, including prerequisite validation and speed
/// publication. Original _nv031156 software validation is implemented directly;
/// its conditional OS PCI lookup must be actually implemented by the backend.
pub fn select_link_mode<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
    requested: u32,
) -> Result<NvStatus, NvStatus> {
    let status = super::access::validate(io, &p.access)?;
    if status != NvStatus::OK {
        return Ok(status);
    }
    let current = (io.read32(0x88088)? >> 16) & 15;
    let requested = if (1..=3).contains(&requested) {
        requested
    } else {
        0
    };
    if !(s.bif_9a8 < current && s.bif_9a8 != 0) && requested == current {
        s.bif_9a8 = requested;
        return Ok(NvStatus::OK);
    }
    crate::discard::status(train_link(io, p, s, requested)?);
    let current = (io.read32(0x88088)? >> 16) & 15;
    s.bif_9a8 = current;
    Ok(if current == requested {
        NvStatus::OK
    } else {
        NvStatus(0xffff)
    })
}
/// Exact selected _nv017105 physical operation. Executed status failures restore
/// saved controls; checked backend faults stop with partial state retained.
pub fn train_link<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
    mode: u32,
) -> Result<NvStatus, NvStatus> {
    if !(1..=3).contains(&mode)
        || (mode == 2 && !s.power.bif_954)
        || (mode == 3 && !s.power.bif_955)
    {
        return Ok(NvStatus::OK);
    }
    // +0x528=_nv017318; preserve both original controls before forcing them.
    let controls = io.read32(0x88150)?;
    s.bif_12c8 = controls & 0x80 != 0;
    s.bif_12c9 = controls & 0x100 != 0;
    set_4a0(io, p, s, true)?;
    set_4a8(io, p, s, true)?;
    let saved = io.read32(0x8b8c0)?;
    io.write32(0x8b8c0, saved | 4)?;
    if p.gpu_4de5 {
        io.write32(0x137450, 3)?;
    }
    let mut budget = io.begin_bif_timeout()?.get();
    // Phase1: timer check precedes read; original proceeds on real expiry.
    let initial = loop {
        spend(&mut budget)?;
        let timer = io.check_bif_timeout(0x4fc)?;
        let value = io.read32(0x8c040)?;
        if value & 31 == 0 || timer == NvStatus(0x65) {
            break value;
        }
    };
    let target = (initial & 0xfff3ffff)
        | match mode {
            2 => 0x40000,
            3 => 0,
            _ => 0x80000,
        };
    let lanes = (io.read32(0x88088)? >> 20) & 0x3f;
    let target = (target & 0xff8fffff)
        | match lanes {
            1 => 0x700000,
            2 => 0x600000,
            4 => 0x500000,
            8 => 0x400000,
            _ => 0,
        };
    // Phase2 reuses the same configured timer/deadline and finite cap.
    loop {
        spend(&mut budget)?;
        io.write32(0x8c040, target)?;
        let actual = io.read32(0x8c040)?;
        let timer = io.check_bif_timeout(0x549)?;
        if actual == target || timer == NvStatus(0x65) {
            break;
        }
    }
    // Phase3 starts one new configured timer for all eleven retries.
    let mut budget = io.begin_bif_timeout()?.get();
    let mut observed = target;
    let mut success = false;
    // Original R15 retains this trigger across retries; the scratch slot used
    // for observed link speed is different (fresh instructions627683a/6276904).
    let trigger = (target & !15) | 1;
    for _ in 0..11 {
        io.write32(0x8c040, trigger)?;
        loop {
            spend(&mut budget)?;
            let timer = io.check_bif_timeout(0x55b)?;
            let actual = io.read32(0x8c040)?;
            if (actual != u32::MAX && actual & 31 == 0) || timer == NvStatus(0x65) {
                break;
            }
        }
        let config = io.read32(0x88088)?;
        observed = if config == u32::MAX {
            config
        } else {
            (config >> 16) & 15
        };
        let timer = io.check_bif_timeout(0x57f)?;
        if observed == mode {
            success = true;
            break;
        }
        if timer == NvStatus(0x65) {
            break;
        }
    }
    let status = if success {
        NvStatus::OK
    } else {
        let value = io.read32(0x8c040)?;
        io.write32(
            0x8c040,
            (value & 0xfff3ffff)
                | match observed {
                    2 => 0x40000,
                    3 => 0,
                    _ => 0x80000,
                },
        )?;
        s.bif_9ac = s.bif_9ac.wrapping_add(1);
        NvStatus(0xffff)
    };
    io.write32(0x8b8c0, saved)?;
    // +0x530=_nv017323 restores via policy-aware callbacks, not raw saved bits.
    set_4a0(io, p, s, s.bif_12c8)?;
    set_4a8(io, p, s, s.bif_12c9)?;
    Ok(status)
}
