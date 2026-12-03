//! Live GV100 (Tesla V100) dynamic P0 voltage & NAFLL auto-boost with thermal guard.
//!
//! Raises GV100 core voltage (`NV_THERM_VID0_PWM_0/1` `0x20340`/`0x20344`) and smoothly
//! ramps the four GV100 AVFS NAFLL clock domains (`XBAR`, `NVD`, `SYS`, `GPC`) from
//! VBIOS boot clocks (`NDIV = 74`, `555.0 MHz`) to P0 boost frequencies
//! (`XBAR 1320.0 MHz`, `NVD 1237.5 MHz`, `SYS 1282.5 MHz`, `GPC 1530.0 MHz` default).
//!
//! Includes a 1 Hz on-die thermal guard (`NV_THERM_TEMPENC_TEMP_FIXED_POINT` `0x20400`)
//! with hysteresis that smoothly steps GPC clock & voltage down at `>= 75 C` (`1380 MHz`)
//! and `>= 81 C` (`1200 MHz`), and cleanly restores boot clocks/voltage on teardown.
use crate::gpu::registers::RegisterIo;

/// `NV_PMC_BOOT_0` chip-ID canary (`0x000000`).
pub const PMC_BOOT_0: u32 = 0x0000_0000;
/// Expected `NV_PMC_BOOT_0` value on GV100 (`Tesla V100`).
pub const BOOT0_GV100: u32 = 0x1400_00a1;

/// `NV_THERM_VID0_PWM_0` (period in `[11:0]`) and `NV_THERM_VID0_PWM_1` (duty in `[11:0]`, bit 31 = trigger).
pub const VID0_PWM_0: u32 = 0x0002_0340;
pub const VID0_PWM_1: u32 = 0x0002_0344;
pub const VID_PWM_TRIGGER: u32 = 0x8000_0000;
pub const P0_VID_PERIOD: u32 = 0x0000_00a0; // 160 (exact stock 580.178.04 P0 period)

/// `NV_THERM_TEMPENC_TEMP_FIXED_POINT` (`0x020400`): bits `[8:0]` = on-die temp in deg C.
pub const THERM_TEMP_C: u32 = 0x0002_0400;

/// Derived SYS/HUB clock dividers (`0x1371d0` / `0x1371d8`) set to div-2.0 for P0.
pub const LDIV_0: u32 = 0x0013_71d0;
pub const LDIV_1: u32 = 0x0013_71d8;
pub const P0_LDIV_VAL: u32 = 0x8710_0202;

/// The four active GV100 AVFS NAFLL register bases (verified via 580.178.04 REA + live MMIO).
pub const NAFLL_XBAR: u32 = 0x0013_6400;
pub const NAFLL_NVD: u32 = 0x0013_6600;
pub const NAFLL_SYS: u32 = 0x0013_6e00;
pub const NAFLL_GPC: u32 = 0x0013_2a00;

pub const NAFLL_OFF_CTRL: u32 = 0x00;
pub const NAFLL_OFF_DEBUG2: u32 = 0x50;
pub const NAFLL_OFF_SW_FREQ_REQ: u32 = 0x58;
pub const NAFLL_LOCKED_MASK: u32 = 0x0001_0001;
pub const NAFLL_SW_OVERRIDE_NDIV: u32 = 0x0000_000c; // bits [3:2] = 0b11
pub const NAFLL_NDIV_MASK: u32 = 0x0000_1ff0; // bits [12:4]

/// Target P0 NDIVs (`MHz = ndiv * 7.5`): XBAR=1380.0, NVD=1350.0, SYS=1410.0, GPC=1425.0 MHz.
pub const P0_XBAR_NDIV: u16 = 184; // 1380.0 MHz (matches 1107 MHz HBM2 + NVLink)
pub const P0_NVD_NDIV: u16 = 180; // 1350.0 MHz
pub const P0_SYS_NDIV: u16 = 188; // 1410.0 MHz (FE/SKED/CWD command processor)
pub const DEFAULT_P0_GPC_NDIV: u16 = 190; // 1425.0 MHz (all-load V100-SXM2 sweet spot)
pub const WARM_GPC_NDIV: u16 = 180; // 1350.0 MHz (thermal step 1)
pub const HOT_GPC_NDIV: u16 = 160; // 1200.0 MHz (thermal step 2)
pub const MIN_SAFE_GPC_NDIV: u16 = 74; // 555.0 MHz (boot)
pub const MAX_SAFE_GPC_NDIV: u16 = 204; // 1530.0 MHz (V100-SXM2 factory max boost)

/// Thermal guard thresholds (deg C) with 4-5 C hysteresis (V100 TjMax throttle = 83 C).
pub const TEMP_WARM_ENTER_C: u32 = 75;
pub const TEMP_WARM_EXIT_C: u32 = 71;
pub const TEMP_HOT_ENTER_C: u32 = 81;
pub const TEMP_HOT_EXIT_C: u32 = 76;

const RAMP_STEP_NDIV: u16 = 16;
const RAMP_DELAY_US: u32 = 500;
const VR_SETTLE_US: u32 = 2_000;
const VID_POLL_LIMIT: u32 = 1_000;

#[inline]
pub const fn ndiv_to_khz(ndiv: u16) -> u32 {
    (ndiv as u32) * 7_500
}

/// Calibrated GV100 VID0 PWM duty for a given GPC NDIV (period = 160).
///
/// Derived from live stock 580.178.04 VF points on Tesla V100-SXM2-32GB:
/// - `NDIV 173 (1297.5 MHz)` -> `duty 68 (0x44)`
/// - `NDIV 179 (1342.5 MHz)` -> `duty 72 (0x48)`
/// - Extrapolated slope `+2/3` duty per NDIV + 1-step margin:
///   - `NDIV 160 (1200.0 MHz)` -> `duty 62 (0x3e)`
///   - `NDIV 184 (1380.0 MHz)` -> `duty 76 (0x4c)`
///   - `NDIV 204 (1530.0 MHz)` -> `duty 90 (0x5a)`
#[inline]
pub const fn vid_duty_for_ndiv(ndiv: u16) -> u32 {
    if ndiv <= 160 {
        return 62;
    }
    let delta = (ndiv as u32) - 160;
    let duty = 62 + (delta * 2 + 1) / 3 + 1;
    if duty > 96 {
        96
    } else {
        duty
    }
}

#[inline]
const fn is_bus_error(val: u32) -> bool {
    val == u32::MAX || (val & 0xfff0_0000) == 0xbad0_0000
}

#[inline]
fn rd<R: RegisterIo>(regs: &mut R, offset: u32) -> u32 {
    regs.read32(offset).unwrap_or(u32::MAX)
}

#[inline]
fn wr<R: RegisterIo>(regs: &mut R, offset: u32, value: u32) {
    crate::discard::status(regs.write32(offset, value));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThermalTier {
    Full = 0,
    Warm = 1,
    Hot = 2,
}

/// Saved boot state + live dynamic boost state for thermal guard & clean teardown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedP0State {
    pub vid_pwm0: u32,
    pub vid_pwm1: u32,
    pub ldiv0: u32,
    pub ldiv1: u32,
    pub orig_ndiv: [u16; 4],
    pub max_gpc_ndiv: u16,
    pub cur_gpc_ndiv: u16,
    pub cur_vid_duty: u32,
    pub tier: ThermalTier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum P0BoostStatus {
    Boosted {
        saved: SavedP0State,
        gpc_from_khz: u32,
        gpc_to_khz: u32,
        xbar_to_khz: u32,
    },
    Disabled,
    NotGv100(u32),
    NafllNotReady(u32),
    InvalidTarget(u16),
}

const NAFLLS: [u32; 4] = [NAFLL_XBAR, NAFLL_NVD, NAFLL_SYS, NAFLL_GPC];
const VID_DUTY_UNKNOWN: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VidWriteResult {
    Applied,
    PreWriteFailed,
    PostWriteAmbiguous,
}

fn write_vid_pwm<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    period: u32,
    duty: u32,
    delay_us: &mut D,
) -> VidWriteResult {
    let cur0 = rd(regs, VID0_PWM_0);
    let cur1 = rd(regs, VID0_PWM_1);
    if is_bus_error(cur0) || is_bus_error(cur1) {
        return VidWriteResult::PreWriteFailed;
    }
    let new0 = (cur0 & 0xffff_f000) | (period & 0x0fff);
    let new1 = (cur1 & 0xffff_f000) | (duty & 0x0fff) | VID_PWM_TRIGGER;
    wr(regs, VID0_PWM_0, new0);
    wr(regs, VID0_PWM_1, new1);
    let mut polls = 0u32;
    while polls < VID_POLL_LIMIT {
        let v = rd(regs, VID0_PWM_1);
        if is_bus_error(v) {
            return VidWriteResult::PostWriteAmbiguous;
        }
        if (v & VID_PWM_TRIGGER) == 0 {
            return VidWriteResult::Applied;
        }
        delay_us(10);
        polls += 1;
    }
    VidWriteResult::PostWriteAmbiguous
}

fn write_nafll_ndiv<R: RegisterIo>(regs: &mut R, base: u32, ndiv: u16) -> bool {
    let cur = rd(regs, base + NAFLL_OFF_SW_FREQ_REQ);
    if is_bus_error(cur) {
        return false;
    }
    let next = (cur & !(NAFLL_NDIV_MASK | NAFLL_SW_OVERRIDE_NDIV))
        | (((ndiv as u32) & 0x1ff) << 4)
        | NAFLL_SW_OVERRIDE_NDIV;
    wr(regs, base + NAFLL_OFF_SW_FREQ_REQ, next);
    true
}

fn ramp_naflls<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    from: [u16; 4],
    to: [u16; 4],
    delay_us: &mut D,
) -> bool {
    let mut cur = from;
    loop {
        let mut any_moved = false;
        let mut i = 0usize;
        while i < 4 {
            if cur[i] < to[i] {
                let next = cur[i].saturating_add(RAMP_STEP_NDIV).min(to[i]);
                if !write_nafll_ndiv(regs, NAFLLS[i], next) {
                    return false;
                }
                cur[i] = next;
                any_moved = true;
            } else if cur[i] > to[i] {
                let next = cur[i].saturating_sub(RAMP_STEP_NDIV).max(to[i]);
                if !write_nafll_ndiv(regs, NAFLLS[i], next) {
                    return false;
                }
                cur[i] = next;
                any_moved = true;
            }
            i += 1;
        }
        if !any_moved {
            break;
        }
        delay_us(RAMP_DELAY_US);
    }
    true
}

fn ramp_single_gpc<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    from: u16,
    to: u16,
    delay_us: &mut D,
) -> (u16, bool) {
    let mut cur = from;
    while cur != to {
        let next = if cur < to {
            cur.saturating_add(RAMP_STEP_NDIV).min(to)
        } else {
            cur.saturating_sub(RAMP_STEP_NDIV).max(to)
        };
        if !write_nafll_ndiv(regs, NAFLL_GPC, next) {
            return (cur, false);
        }
        cur = next;
        delay_us(RAMP_DELAY_US);
    }
    (cur, true)
}

/// Raises GV100 voltage and smoothly ramps XBAR/NVD/SYS/GPC NAFLLs to P0 boost.
///
/// Pass `target_gpc_ndiv == 0` to leave clocks at VBIOS boot defaults.
#[inline(never)]
pub fn boost_gv100_p0<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    target_gpc_ndiv: u16,
    mut delay_us: D,
) -> P0BoostStatus {
    if target_gpc_ndiv == 0 {
        return P0BoostStatus::Disabled;
    }
    if !(MIN_SAFE_GPC_NDIV..=MAX_SAFE_GPC_NDIV).contains(&target_gpc_ndiv) {
        return P0BoostStatus::InvalidTarget(target_gpc_ndiv);
    }

    let boot0 = rd(regs, PMC_BOOT_0);
    if boot0 != BOOT0_GV100 {
        return P0BoostStatus::NotGv100(boot0);
    }

    let mut orig_ndiv = [0u16; 4];
    let mut i = 0usize;
    while i < 4 {
        let ctrl = rd(regs, NAFLLS[i] + NAFLL_OFF_CTRL);
        if is_bus_error(ctrl) || (ctrl & NAFLL_LOCKED_MASK) != NAFLL_LOCKED_MASK {
            return P0BoostStatus::NafllNotReady(NAFLLS[i]);
        }
        let req = rd(regs, NAFLLS[i] + NAFLL_OFF_SW_FREQ_REQ);
        if is_bus_error(req) {
            return P0BoostStatus::NafllNotReady(NAFLLS[i]);
        }
        orig_ndiv[i] = ((req >> 4) & 0x1ff) as u16;
        i += 1;
    }

    let vid_pwm0 = rd(regs, VID0_PWM_0);
    let vid_pwm1 = rd(regs, VID0_PWM_1);
    let ldiv0 = rd(regs, LDIV_0);
    let ldiv1 = rd(regs, LDIV_1);
    if is_bus_error(vid_pwm0) {
        return P0BoostStatus::NafllNotReady(VID0_PWM_0);
    }
    if is_bus_error(vid_pwm1) {
        return P0BoostStatus::NafllNotReady(VID0_PWM_1);
    }
    if is_bus_error(ldiv0) {
        return P0BoostStatus::NafllNotReady(LDIV_0);
    }
    if is_bus_error(ldiv1) {
        return P0BoostStatus::NafllNotReady(LDIV_1);
    }

    let duty = vid_duty_for_ndiv(target_gpc_ndiv);
    let saved = SavedP0State {
        vid_pwm0,
        vid_pwm1,
        ldiv0,
        ldiv1,
        orig_ndiv,
        max_gpc_ndiv: target_gpc_ndiv,
        cur_gpc_ndiv: target_gpc_ndiv,
        cur_vid_duty: duty,
        tier: ThermalTier::Full,
    };

    // Step 1: Raise core voltage rail FIRST and wait for VR settling.
    match write_vid_pwm(regs, P0_VID_PERIOD, duty, &mut delay_us) {
        VidWriteResult::Applied => {}
        VidWriteResult::PreWriteFailed => return P0BoostStatus::NafllNotReady(VID0_PWM_1),
        VidWriteResult::PostWriteAmbiguous => {
            // Best-effort rollback of VID0_PWM if the trigger poll timed out after writes.
            let _ = write_vid_pwm(regs, vid_pwm0, vid_pwm1, &mut delay_us);
            return P0BoostStatus::NafllNotReady(VID0_PWM_1);
        }
    }
    delay_us(VR_SETTLE_US);

    // Step 2: Set derived SYS/HUB LDIV to div-2.0 before raising fabric clocks.
    wr(regs, LDIV_0, P0_LDIV_VAL);
    wr(regs, LDIV_1, P0_LDIV_VAL);

    // Step 3: Smoothly ramp XBAR, NVD, SYS, and GPC NAFLLs to P0 targets.
    let targets = [P0_XBAR_NDIV, P0_NVD_NDIV, P0_SYS_NDIV, target_gpc_ndiv];
    if !ramp_naflls(regs, orig_ndiv, targets, &mut delay_us) {
        restore_gv100_p0(regs, saved, &mut delay_us);
        return P0BoostStatus::NafllNotReady(NAFLL_GPC);
    }

    P0BoostStatus::Boosted {
        saved,
        gpc_from_khz: ndiv_to_khz(orig_ndiv[3]),
        gpc_to_khz: ndiv_to_khz(target_gpc_ndiv),
        xbar_to_khz: ndiv_to_khz(P0_XBAR_NDIV),
    }
}

/// 1 Hz dynamic thermal guard: reads on-die temperature (`0x20400`) and smoothly
/// adjusts GPC NAFLL & VID0 voltage with hysteresis.
///
/// Returns `Some((temp_c, new_gpc_khz))` only when a tier transition occurs.
#[inline(never)]
pub fn thermal_tick_gv100_p0<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    state: &mut SavedP0State,
    mut delay_us: D,
) -> Option<(u32, u32)> {
    let raw = rd(regs, THERM_TEMP_C);
    if is_bus_error(raw) {
        return None;
    }
    let temp_c = raw & 0x1ff;
    let next_tier = match state.tier {
        ThermalTier::Full => {
            if temp_c >= TEMP_HOT_ENTER_C {
                ThermalTier::Hot
            } else if temp_c >= TEMP_WARM_ENTER_C {
                ThermalTier::Warm
            } else {
                ThermalTier::Full
            }
        }
        ThermalTier::Warm => {
            if temp_c >= TEMP_HOT_ENTER_C {
                ThermalTier::Hot
            } else if temp_c <= TEMP_WARM_EXIT_C {
                ThermalTier::Full
            } else {
                ThermalTier::Warm
            }
        }
        ThermalTier::Hot => {
            if temp_c <= TEMP_WARM_EXIT_C {
                ThermalTier::Full
            } else if temp_c <= TEMP_HOT_EXIT_C {
                ThermalTier::Warm
            } else {
                ThermalTier::Hot
            }
        }
    };
    let next_ndiv = match next_tier {
        ThermalTier::Full => state.max_gpc_ndiv,
        ThermalTier::Warm => state.max_gpc_ndiv.min(WARM_GPC_NDIV),
        ThermalTier::Hot => state.max_gpc_ndiv.min(HOT_GPC_NDIV),
    };
    let next_duty = vid_duty_for_ndiv(next_ndiv);
    let volt_synced = state.cur_vid_duty != VID_DUTY_UNKNOWN && state.cur_vid_duty == next_duty;
    if next_tier == state.tier && state.cur_gpc_ndiv == next_ndiv && volt_synced {
        return None;
    }
    if next_ndiv > state.cur_gpc_ndiv {
        // Raising clock: raise voltage FIRST (and always reprogram when voltage is unknown),
        // wait VR settle, then ramp clock UP.
        if !volt_synced {
            match write_vid_pwm(regs, P0_VID_PERIOD, next_duty, &mut delay_us) {
                VidWriteResult::Applied => {
                    delay_us(VR_SETTLE_US);
                    state.cur_vid_duty = next_duty;
                }
                VidWriteResult::PreWriteFailed => return None,
                VidWriteResult::PostWriteAmbiguous => {
                    state.cur_vid_duty = VID_DUTY_UNKNOWN;
                    return None;
                }
            }
        }
        let (reached, ok) = ramp_single_gpc(regs, state.cur_gpc_ndiv, next_ndiv, &mut delay_us);
        state.cur_gpc_ndiv = reached;
        if !ok {
            return None;
        }
    } else if next_ndiv < state.cur_gpc_ndiv {
        // Lowering clock: ramp clock DOWN first; only lower voltage once the
        // clock ramp completed cleanly so GPC is never undervolted.
        let (reached, ok) = ramp_single_gpc(regs, state.cur_gpc_ndiv, next_ndiv, &mut delay_us);
        state.cur_gpc_ndiv = reached;
        if !ok {
            return None;
        }
        if !volt_synced {
            match write_vid_pwm(regs, P0_VID_PERIOD, next_duty, &mut delay_us) {
                VidWriteResult::Applied => {
                    delay_us(VR_SETTLE_US);
                    state.cur_vid_duty = next_duty;
                }
                VidWriteResult::PreWriteFailed => {}
                VidWriteResult::PostWriteAmbiguous => {
                    state.cur_vid_duty = VID_DUTY_UNKNOWN;
                }
            }
        }
    } else if !volt_synced {
        // Clock already matches target NDIV, but a previous voltage write failed or
        // became ambiguous: reconcile VID PWM on this tick without changing clocks.
        match write_vid_pwm(regs, P0_VID_PERIOD, next_duty, &mut delay_us) {
            VidWriteResult::Applied => {
                delay_us(VR_SETTLE_US);
                state.cur_vid_duty = next_duty;
            }
            VidWriteResult::PreWriteFailed => {}
            VidWriteResult::PostWriteAmbiguous => {
                state.cur_vid_duty = VID_DUTY_UNKNOWN;
            }
        }
        if next_tier == state.tier {
            return None;
        }
    }
    state.tier = next_tier;
    Some((temp_c, ndiv_to_khz(next_ndiv)))
}

/// Restores GV100 NAFLL clocks FIRST, then derived LDIVs, then boot core voltage.
///
/// If reading one NAFLL domain hits a transient bus error, defers ramping that domain until
/// a healthy register read supplies its real current NDIV (never assuming a stale boosted
/// NDIV that could raise clocks above an idle-governed voltage); core VID voltage is lowered
/// only once every NAFLL domain is confirmed restored to `saved.orig_ndiv`.
#[inline(never)]
pub fn restore_gv100_p0<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    saved: SavedP0State,
    mut delay_us: D,
) {
    if rd(regs, PMC_BOOT_0) != BOOT0_GV100 {
        return;
    }
    let mut cur = [0u16; 4];
    let mut cur_known = [false; 4];
    let mut i = 0usize;
    while i < 4 {
        let req = rd(regs, NAFLLS[i] + NAFLL_OFF_SW_FREQ_REQ);
        if !is_bus_error(req) {
            cur[i] = ((req >> 4) & 0x1ff) as u16;
            cur_known[i] = true;
        }
        i += 1;
    }

    // Lower clocks FIRST before lowering voltage; continue ramping readable
    // domains even if one NAFLL domain hits a bus error so partial clock/LDIV
    // teardown still completes while keeping the voltage-drop guard intact.
    let mut failed = [false; 4];
    loop {
        let mut any_moved = false;
        let mut idx = 0usize;
        while idx < 4 {
            if failed[idx] {
                idx += 1;
                continue;
            }
            if !cur_known[idx] {
                let req = rd(regs, NAFLLS[idx] + NAFLL_OFF_SW_FREQ_REQ);
                if is_bus_error(req) {
                    failed[idx] = true;
                    idx += 1;
                    continue;
                }
                cur[idx] = ((req >> 4) & 0x1ff) as u16;
                cur_known[idx] = true;
            }
            if cur[idx] != saved.orig_ndiv[idx] {
                let next = if cur[idx] < saved.orig_ndiv[idx] {
                    cur[idx]
                        .saturating_add(RAMP_STEP_NDIV)
                        .min(saved.orig_ndiv[idx])
                } else {
                    cur[idx]
                        .saturating_sub(RAMP_STEP_NDIV)
                        .max(saved.orig_ndiv[idx])
                };
                if !write_nafll_ndiv(regs, NAFLLS[idx], next) {
                    failed[idx] = true;
                } else {
                    cur[idx] = next;
                    any_moved = true;
                }
            }
            idx += 1;
        }
        if !any_moved {
            break;
        }
        delay_us(RAMP_DELAY_US);
    }

    if !is_bus_error(saved.ldiv0) {
        wr(regs, LDIV_0, saved.ldiv0);
    }
    if !is_bus_error(saved.ldiv1) {
        wr(regs, LDIV_1, saved.ldiv1);
    }
    if !failed[0]
        && !failed[1]
        && !failed[2]
        && !failed[3]
        && write_vid_pwm(regs, saved.vid_pwm0, saved.vid_pwm1, &mut delay_us)
            == VidWriteResult::Applied
    {
        delay_us(VR_SETTLE_US);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nv_rs_abi::NvStatus;
    extern crate std;
    use std::collections::BTreeMap;

    struct MockGv100 {
        regs: BTreeMap<u32, u32>,
    }

    impl MockGv100 {
        fn new(boot0: u32) -> Self {
            let mut regs = BTreeMap::new();
            regs.insert(PMC_BOOT_0, boot0);
            regs.insert(VID0_PWM_0, 0x0000_0360);
            regs.insert(VID0_PWM_1, 0x0000_0000);
            regs.insert(THERM_TEMP_C, 38);
            regs.insert(LDIV_0, 0x8710_0001);
            regs.insert(LDIV_1, 0x8710_0001);
            for &base in &NAFLLS {
                regs.insert(base + NAFLL_OFF_CTRL, 0x0001_0001);
                regs.insert(base + NAFLL_OFF_DEBUG2, 0x0000_4a20);
                regs.insert(base + NAFLL_OFF_SW_FREQ_REQ, 0x3020_04ac);
            }
            Self { regs }
        }
    }

    impl RegisterIo for MockGv100 {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            Ok(*self.regs.get(&offset).unwrap_or(&0))
        }
        fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
            let stored = if offset == VID0_PWM_1 {
                value & !VID_PWM_TRIGGER
            } else {
                value
            };
            self.regs.insert(offset, stored);
            Ok(())
        }
    }

    #[test]
    fn gv100_p0_boost_thermal_guard_and_restore() {
        let mut gpu = MockGv100::new(BOOT0_GV100);
        let st = boost_gv100_p0(&mut gpu, DEFAULT_P0_GPC_NDIV, |_| {});
        let mut saved = match st {
            P0BoostStatus::Boosted {
                saved,
                gpc_from_khz,
                gpc_to_khz,
                xbar_to_khz,
            } => {
                assert_eq!(gpc_from_khz, 555_000);
                assert_eq!(gpc_to_khz, 1_425_000);
                assert_eq!(xbar_to_khz, 1_380_000);
                saved
            }
            other => panic!("unexpected: {:?}", other),
        };
        assert_eq!(rd(&mut gpu, VID0_PWM_0), P0_VID_PERIOD);
        assert_eq!(rd(&mut gpu, VID0_PWM_1), vid_duty_for_ndiv(190));
        assert_eq!(
            (rd(&mut gpu, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            190
        );
        assert_eq!(
            (rd(&mut gpu, NAFLL_XBAR + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            184
        );

        // Cool (40 C): no change
        assert_eq!(thermal_tick_gv100_p0(&mut gpu, &mut saved, |_| {}), None);
        // Warm (76 C): step down to 1350 MHz
        gpu.regs.insert(THERM_TEMP_C, 76);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu, &mut saved, |_| {}),
            Some((76, 1_350_000))
        );
        assert_eq!(
            (rd(&mut gpu, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            180
        );
        // Hot (82 C): step down to 1200 MHz
        gpu.regs.insert(THERM_TEMP_C, 82);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu, &mut saved, |_| {}),
            Some((82, 1_200_000))
        );
        assert_eq!(
            (rd(&mut gpu, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            160
        );
        // Cooldown (68 C): recover back to 1425 MHz
        gpu.regs.insert(THERM_TEMP_C, 68);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu, &mut saved, |_| {}),
            Some((68, 1_425_000))
        );
        assert_eq!(
            (rd(&mut gpu, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            190
        );

        restore_gv100_p0(&mut gpu, saved, |_| {});
        assert_eq!(rd(&mut gpu, VID0_PWM_0), 0x0000_0360);
        assert_eq!(rd(&mut gpu, VID0_PWM_1), 0x0000_0000);
        assert_eq!(
            (rd(&mut gpu, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            74
        );
    }

    #[test]
    fn non_gv100_and_disabled_are_untouched() {
        let mut other = MockGv100::new(0x1620_00a1);
        assert_eq!(
            boost_gv100_p0(&mut other, DEFAULT_P0_GPC_NDIV, |_| {}),
            P0BoostStatus::NotGv100(0x1620_00a1)
        );
        let mut gv = MockGv100::new(BOOT0_GV100);
        assert_eq!(boost_gv100_p0(&mut gv, 0, |_| {}), P0BoostStatus::Disabled);
        assert_eq!(
            boost_gv100_p0(&mut gv, 250, |_| {}),
            P0BoostStatus::InvalidTarget(250)
        );
    }

    #[test]
    fn bus_error_aborts_vid_pwm_and_boost_without_hanging_or_overclocking() {
        let mut gpu = MockGv100::new(BOOT0_GV100);
        gpu.regs.insert(VID0_PWM_0, u32::MAX);
        assert_eq!(
            boost_gv100_p0(&mut gpu, DEFAULT_P0_GPC_NDIV, |_| {}),
            P0BoostStatus::NafllNotReady(VID0_PWM_0)
        );
        // GPC NAFLL must stay at boot NDIV (74) when voltage rail read failed.
        assert_eq!(
            (rd(&mut gpu, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            74
        );

        // If VID0_PWM_1 returns bus error during thermal recovery, do not raise GPC clock.
        let mut gpu2 = MockGv100::new(BOOT0_GV100);
        let P0BoostStatus::Boosted { mut saved, .. } =
            boost_gv100_p0(&mut gpu2, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        gpu2.regs.insert(THERM_TEMP_C, 82);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu2, &mut saved, |_| {}),
            Some((82, 1_200_000))
        );
        gpu2.regs.insert(THERM_TEMP_C, 65);
        gpu2.regs.insert(VID0_PWM_1, u32::MAX);
        let mut delays = 0u32;
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu2, &mut saved, |us| delays += us),
            None
        );
        assert_eq!(delays, 0);
        assert_eq!(saved.cur_gpc_ndiv, HOT_GPC_NDIV);
        assert_eq!(
            (rd(&mut gpu2, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            u32::from(HOT_GPC_NDIV)
        );

        // If NAFLL_GPC write fails on bus error during thermal downclock, do NOT lower VID voltage!
        let mut gpu3 = MockGv100::new(BOOT0_GV100);
        let P0BoostStatus::Boosted { mut saved, .. } =
            boost_gv100_p0(&mut gpu3, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        let duty_before = saved.cur_vid_duty;
        let pwm1_before = rd(&mut gpu3, VID0_PWM_1);
        gpu3.regs.insert(THERM_TEMP_C, 82);
        gpu3.regs
            .insert(NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ, 0xbad0_0001);
        assert_eq!(thermal_tick_gv100_p0(&mut gpu3, &mut saved, |_| {}), None);
        assert_eq!(saved.tier, ThermalTier::Full);
        assert_eq!(saved.cur_gpc_ndiv, DEFAULT_P0_GPC_NDIV);
        assert_eq!(saved.cur_vid_duty, duty_before);
        assert_eq!(rd(&mut gpu3, VID0_PWM_1), pwm1_before);

        // Partial Hot->Full upclock progress (e.g. 160 -> 176 before failure) must still
        // be ramped back down to HOT_GPC_NDIV on a subsequent Hot tick.
        let mut gpu4 = MockGv100::new(BOOT0_GV100);
        let P0BoostStatus::Boosted { mut saved, .. } =
            boost_gv100_p0(&mut gpu4, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        saved.tier = ThermalTier::Hot;
        saved.cur_gpc_ndiv = HOT_GPC_NDIV + 16;
        gpu4.regs.insert(
            NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ,
            (u32::from(saved.cur_gpc_ndiv) << 4) | NAFLL_SW_OVERRIDE_NDIV,
        );
        gpu4.regs.insert(THERM_TEMP_C, 82);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu4, &mut saved, |_| {}),
            Some((82, ndiv_to_khz(HOT_GPC_NDIV)))
        );
        assert_eq!(saved.cur_gpc_ndiv, HOT_GPC_NDIV);

        // Post-write ambiguous PWM failure during downclock must mark cur_vid_duty unknown
        // so the subsequent upclock reprograms and settles voltage before raising GPC.
        struct PollErrorAfterWrite {
            inner: MockGv100,
            arm_poll_fail: bool,
            saw_write: bool,
            pwm_writes: u32,
        }
        impl RegisterIo for PollErrorAfterWrite {
            fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
                if offset == VID0_PWM_1 && self.arm_poll_fail && self.saw_write {
                    self.arm_poll_fail = false;
                    self.saw_write = false;
                    return Ok(u32::MAX);
                }
                self.inner.read32(offset)
            }
            fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
                if offset == VID0_PWM_1 {
                    self.pwm_writes += 1;
                    if self.arm_poll_fail {
                        self.saw_write = true;
                    }
                }
                self.inner.write32(offset, value)
            }
        }
        let mut gpu6 = PollErrorAfterWrite {
            inner: MockGv100::new(BOOT0_GV100),
            arm_poll_fail: false,
            saw_write: false,
            pwm_writes: 0,
        };
        let P0BoostStatus::Boosted { mut saved, .. } =
            boost_gv100_p0(&mut gpu6, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        gpu6.arm_poll_fail = true;
        gpu6.inner.regs.insert(THERM_TEMP_C, 82);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu6, &mut saved, |_| {}),
            Some((82, ndiv_to_khz(HOT_GPC_NDIV)))
        );
        assert_eq!(saved.cur_vid_duty, VID_DUTY_UNKNOWN);
        let writes_after_downclock = gpu6.pwm_writes;
        // Another tick at the SAME hot temperature must retry and reconcile VID PWM.
        assert_eq!(thermal_tick_gv100_p0(&mut gpu6, &mut saved, |_| {}), None);
        assert_eq!(gpu6.pwm_writes, writes_after_downclock + 1);
        assert_eq!(saved.cur_vid_duty, vid_duty_for_ndiv(HOT_GPC_NDIV));
        // Once reconciled, a further tick at the same temperature is a true no-op.
        assert_eq!(thermal_tick_gv100_p0(&mut gpu6, &mut saved, |_| {}), None);
        assert_eq!(gpu6.pwm_writes, writes_after_downclock + 1);
        // Cooldown must reprogram VID0_PWM_1 before upclocking back to Full.
        gpu6.inner.regs.insert(THERM_TEMP_C, 65);
        assert_eq!(
            thermal_tick_gv100_p0(&mut gpu6, &mut saved, |_| {}),
            Some((65, ndiv_to_khz(DEFAULT_P0_GPC_NDIV)))
        );
        assert_eq!(gpu6.pwm_writes, writes_after_downclock + 2);
        assert_eq!(saved.cur_vid_duty, vid_duty_for_ndiv(DEFAULT_P0_GPC_NDIV));

        // Persistent bus error on one NAFLL must still restore the other NAFLL domains
        // and LDIVs, while keeping VID voltage raised for safety.
        let mut gpu7 = MockGv100::new(BOOT0_GV100);
        let P0BoostStatus::Boosted { saved: saved7, .. } =
            boost_gv100_p0(&mut gpu7, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        let pwm1_boosted = rd(&mut gpu7, VID0_PWM_1);
        gpu7.regs
            .insert(NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ, 0xbad0_0001);
        restore_gv100_p0(&mut gpu7, saved7, |_| {});
        assert_eq!(rd(&mut gpu7, VID0_PWM_1), pwm1_boosted);
        assert_eq!(
            (rd(&mut gpu7, NAFLL_XBAR + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            74
        );
        assert_eq!(rd(&mut gpu7, LDIV_0), 0x8710_0001);
        assert_eq!(rd(&mut gpu7, LDIV_1), 0x8710_0001);

        // Transient bus error on the initial NAFLL read must recover during the ramp
        // and complete clock, LDIV, and VID PWM restoration.
        struct TransientNafllRead {
            inner: MockGv100,
            fail_once: bool,
        }
        impl RegisterIo for TransientNafllRead {
            fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
                if offset == NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ && self.fail_once {
                    self.fail_once = false;
                    return Ok(0xbad0_0001);
                }
                self.inner.read32(offset)
            }
            fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
                self.inner.write32(offset, value)
            }
        }
        let mut gpu8 = TransientNafllRead {
            inner: MockGv100::new(BOOT0_GV100),
            fail_once: false,
        };
        let P0BoostStatus::Boosted { saved: saved8, .. } =
            boost_gv100_p0(&mut gpu8, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        gpu8.fail_once = true;
        restore_gv100_p0(&mut gpu8, saved8, |_| {});
        assert_eq!(
            (rd(&mut gpu8, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            74
        );
        assert_eq!(rd(&mut gpu8, LDIV_0), 0x8710_0001);
        assert_eq!(rd(&mut gpu8, VID0_PWM_0), 0x0000_0360);
        assert_eq!(rd(&mut gpu8, VID0_PWM_1), 0x0000_0000);

        // If idle governor already lowered hardware GPC to 74 while saved.cur_gpc_ndiv is still 190,
        // a single transient GPC read error during teardown must re-read 74 and NEVER raise GPC!
        struct IdleGovTransientRead {
            inner: MockGv100,
            fail_once: bool,
            max_gpc_written: u16,
        }
        impl RegisterIo for IdleGovTransientRead {
            fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
                if offset == NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ && self.fail_once {
                    self.fail_once = false;
                    return Ok(0xbad0_0001);
                }
                self.inner.read32(offset)
            }
            fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
                if offset == NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ {
                    let ndiv = ((value >> 4) & 0x1ff) as u16;
                    if ndiv > self.max_gpc_written {
                        self.max_gpc_written = ndiv;
                    }
                }
                self.inner.write32(offset, value)
            }
        }
        let mut gpu9 = IdleGovTransientRead {
            inner: MockGv100::new(BOOT0_GV100),
            fail_once: false,
            max_gpc_written: 0,
        };
        let P0BoostStatus::Boosted { saved: saved9, .. } =
            boost_gv100_p0(&mut gpu9, DEFAULT_P0_GPC_NDIV, |_| {})
        else {
            panic!("expected boost");
        };
        // Simulate idle governor having lowered live GPC to boot NDIV 74 at low duty 62.
        gpu9.inner.regs.insert(
            NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ,
            (74u32 << 4) | NAFLL_SW_OVERRIDE_NDIV,
        );
        gpu9.inner.regs.insert(VID0_PWM_1, 62);
        gpu9.max_gpc_written = 0;
        gpu9.fail_once = true;
        restore_gv100_p0(&mut gpu9, saved9, |_| {});
        assert!(gpu9.max_gpc_written <= 74);
        assert_eq!(
            (rd(&mut gpu9, NAFLL_GPC + NAFLL_OFF_SW_FREQ_REQ) >> 4) & 0x1ff,
            74
        );
        assert_eq!(rd(&mut gpu9, VID0_PWM_0), 0x0000_0360);
        assert_eq!(rd(&mut gpu9, VID0_PWM_1), 0x0000_0000);
    }
}
