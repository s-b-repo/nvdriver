//! Live GV100 (Tesla V100) HBM2 memory-clock unlocker.
//!
//! Raises GV100 HBM2 memory clock from NVIDIA's driver-locked 877.5 MHz (`NDIV = 65`)
//! to 1053.0 MHz (`NDIV = 78`, +20% bandwidth, default) or 1080.0 MHz (`NDIV = 80`, +23%)
//! via a single write to the write-only multicast HBM PLL coefficient register `0x98BC98`,
//! with full `PMC_BOOT_0` canary, PRI-ring read-guard, 16-partition lock polling, readback
//! verification, and automatic rollback on failure.
//!
//! Hardware register map & safety invariants derived from `FBR-RAM-Downloader` (`v100-unlock`, MIT).
use crate::gpu::registers::RegisterIo;

/// `NV_PMC_BOOT_0` chip-ID canary register (`0x000000`).
pub const PMC_BOOT_0: u32 = 0x0000_0000;
/// Expected `NV_PMC_BOOT_0` value on GV100 (`Tesla V100`).
pub const BOOT0_GV100: u32 = 0x1400_00a1;

/// Write-only multicast HBM PLL coefficient register (`0x98BC98`): one write updates all
/// 16 FBPA memory partitions simultaneously. NEVER read `0x988000..0x98C000` (hangs PRI ring).
pub const HBMPLL_COEFF_MC: u32 = 0x0098_bc98;
pub const NO_READ_START: u32 = 0x0098_8000;
pub const NO_READ_END: u32 = 0x0098_c000;

/// 16 FBPA memory partitions across 4 HBM2 stacks on GV100.
pub const FBPA_COUNT: usize = 16;
pub const FBPA_CFG_BASE: u32 = 0x0090_3c90;
pub const FBPA_COEFF_BASE: u32 = 0x0090_3c98;
pub const FBPA_STRIDE: u32 = 0x4000;
/// `PLL_LOCK` bit in `FBPA_CFG` (`bit 5`).
pub const CFG_PLL_LOCK: u32 = 1 << 5;

/// 8 HBM PLLs (each driving 2 partitions), each with a 36-bit free-running DRAM cycle counter.
pub const HBM_PLL_COUNT: usize = 8;
pub const DRAM_COUNTER_BASE: u32 = 0x0013_0000;
pub const DRAM_COUNTER_STRIDE: u32 = 0x100;

/// Stock GV100 HBM PLL dividers (`MHz = 27.0 * NDIV / MDIV / PLDIV = 13.5 * NDIV`).
pub const STOCK_MDIV: u8 = 2;
pub const STOCK_PLDIV: u8 = 1;
/// Lowest stock NDIV (V100-FHHL: 810.0 MHz).
pub const MIN_STOCK_NDIV: u8 = 60;
/// Default daily target NDIV (`78` = 1053.0 MHz, +20% bandwidth over 877.5 MHz).
pub const DEFAULT_TARGET_NDIV: u8 = 78;
/// Sprint target NDIV (`80` = 1080.0 MHz, +23% bandwidth).
pub const SPRINT_TARGET_NDIV: u8 = 80;
/// Hard safety ceiling (`82` = 1107.0 MHz, V100S factory spec).
pub const MAX_SAFE_NDIV: u8 = 82;

const LOCK_POLL_US: u32 = 20;
const LOCK_TIMEOUT_POLLS: u32 = 25_000; // 500 ms

#[inline]
pub const fn fbpa_cfg(i: usize) -> u32 {
    FBPA_CFG_BASE + (i as u32) * FBPA_STRIDE
}

#[inline]
pub const fn fbpa_coeff(i: usize) -> u32 {
    FBPA_COEFF_BASE + (i as u32) * FBPA_STRIDE
}

#[inline]
pub const fn dram_counter_lo(j: usize) -> u32 {
    DRAM_COUNTER_BASE + (j as u32) * DRAM_COUNTER_STRIDE + 0x34
}

#[inline]
pub const fn dram_counter_hi(j: usize) -> u32 {
    DRAM_COUNTER_BASE + (j as u32) * DRAM_COUNTER_STRIDE + 0x38
}

#[inline]
pub const fn is_bus_error(val: u32) -> bool {
    val == u32::MAX || (val & 0xfff0_0000) == 0xbad0_0000
}

#[inline]
pub const fn is_forbidden_read(off: u32) -> bool {
    off >= NO_READ_START && off < NO_READ_END
}

/// GV100 HBM PLL coefficient: `PLDIV` in `[21:16]`, `NDIV` in `[15:8]`, `MDIV` in `[7:0]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HbmCoeff(pub u32);

impl HbmCoeff {
    #[inline]
    pub const fn mdiv(self) -> u8 {
        self.0 as u8
    }

    #[inline]
    pub const fn ndiv(self) -> u8 {
        (self.0 >> 8) as u8
    }

    #[inline]
    pub const fn pldiv(self) -> u8 {
        ((self.0 >> 16) & 0x3f) as u8
    }

    #[inline]
    pub const fn with_ndiv(self, ndiv: u8) -> Self {
        Self((self.0 & !0xff00) | ((ndiv as u32) << 8))
    }

    /// Frequency in kHz (`27_000 * NDIV / (MDIV * PLDIV)`).
    #[inline]
    pub const fn khz(self) -> u32 {
        let m = if self.mdiv() == 0 {
            1
        } else {
            self.mdiv() as u32
        };
        let p = if self.pldiv() == 0 {
            1
        } else {
            self.pldiv() as u32
        };
        (27_000u32 * (self.ndiv() as u32)) / (m * p)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HbmUnlockStatus {
    /// Disabled (`target_ndiv == 0`) or non-GV100 silicon.
    Skipped,
    /// Card is already at or above `target_ndiv` (e.g. V100S at 1107 MHz).
    AlreadyAtOrAbove { current: HbmCoeff },
    /// Successfully raised HBM2 clock and verified lock + readback on all 16 partitions.
    Unlocked {
        from: HbmCoeff,
        to: HbmCoeff,
        lock_us: u32,
    },
    /// Survey/lock/readback failed; card was left untouched or verified rolled back to `from`.
    FailedRolledBack,
    /// Lock/readback failed and rollback to `from` could not be verified.
    /// Callers must treat the live clock as unknown and retain `from` for teardown restore.
    FailedUnverified { from: HbmCoeff },
}

fn safe_read(io: &mut impl RegisterIo, off: u32) -> Option<u32> {
    if is_forbidden_read(off) {
        return None;
    }
    let v = io.read32(off).ok()?;
    if is_bus_error(v) {
        return None;
    }
    Some(v)
}

fn check_canary(io: &mut impl RegisterIo) -> bool {
    safe_read(io, PMC_BOOT_0) == Some(BOOT0_GV100)
}

/// Surveys all 16 GV100 FBPA partitions; returns `Some(coeff)` iff all 16 are locked,
/// agree on the same coefficient, and pass `PMC_BOOT_0` canary before and after.
pub fn survey_gv100_hbm(io: &mut impl RegisterIo) -> Option<HbmCoeff> {
    if !check_canary(io) {
        return None;
    }
    let mut first = 0u32;
    for i in 0..FBPA_COUNT {
        let cfg = safe_read(io, fbpa_cfg(i))?;
        let coeff = safe_read(io, fbpa_coeff(i))?;
        if (cfg & CFG_PLL_LOCK) == 0 {
            return None;
        }
        if i == 0 {
            first = coeff;
        } else if coeff != first {
            return None;
        }
    }
    if !check_canary(io) {
        return None;
    }
    Some(HbmCoeff(first))
}

fn program_coeff(
    io: &mut impl RegisterIo,
    coeff: HbmCoeff,
    mut delay_us: impl FnMut(u32),
) -> Option<u32> {
    if !check_canary(io) {
        return None;
    }
    io.write32(HBMPLL_COEFF_MC, coeff.0).ok()?;
    crate::discard::status(safe_read(io, fbpa_coeff(0))?);
    if !check_canary(io) {
        return None;
    }
    let mut elapsed_us = 0u32;
    for _ in 0..LOCK_TIMEOUT_POLLS {
        let mut all_locked = true;
        for i in 0..FBPA_COUNT {
            match safe_read(io, fbpa_cfg(i)) {
                Some(cfg) if (cfg & CFG_PLL_LOCK) != 0 => {}
                _ => {
                    all_locked = false;
                    break;
                }
            }
        }
        if all_locked {
            let confirmed = survey_gv100_hbm(io)?;
            if confirmed == coeff {
                return Some(elapsed_us);
            }
            return None;
        }
        delay_us(LOCK_POLL_US);
        elapsed_us = elapsed_us.saturating_add(LOCK_POLL_US);
    }
    None
}

/// Attempts to raise a GV100 card's HBM2 clock to `target_ndiv` (default `78` = 1053 MHz).
///
/// - Returns `Skipped` if `target_ndiv == 0` or the card is not a GV100.
/// - Clamps `target_ndiv` to `MAX_SAFE_NDIV` (`82` = 1107 MHz).
/// - Never lowers a card already at or above `target_ndiv`.
/// - Automatically rolls back to `from` if lock or readback fails.
pub fn unlock_gv100_hbm(
    io: &mut impl RegisterIo,
    target_ndiv: u8,
    mut delay_us: impl FnMut(u32),
) -> HbmUnlockStatus {
    if target_ndiv == 0 || !check_canary(io) {
        return HbmUnlockStatus::Skipped;
    }
    let target = target_ndiv.min(MAX_SAFE_NDIV);
    let Some(from) = survey_gv100_hbm(io) else {
        return HbmUnlockStatus::FailedRolledBack;
    };
    if from.mdiv() != STOCK_MDIV
        || from.pldiv() != STOCK_PLDIV
        || from.ndiv() < MIN_STOCK_NDIV
        || from.ndiv() > MAX_SAFE_NDIV
    {
        return HbmUnlockStatus::Skipped;
    }
    if from.ndiv() >= target {
        return HbmUnlockStatus::AlreadyAtOrAbove { current: from };
    }
    let to = from.with_ndiv(target);
    match program_coeff(io, to, &mut delay_us) {
        Some(lock_us) => HbmUnlockStatus::Unlocked { from, to, lock_us },
        None => {
            if program_coeff(io, from, &mut delay_us).is_some() {
                HbmUnlockStatus::FailedRolledBack
            } else {
                HbmUnlockStatus::FailedUnverified { from }
            }
        }
    }
}

/// Restores a GV100 card's HBM2 clock back to `original` on driver teardown.
pub fn restore_gv100_hbm(
    io: &mut impl RegisterIo,
    original: HbmCoeff,
    delay_us: impl FnMut(u32),
) -> bool {
    program_coeff(io, original, delay_us).is_some()
}

/// Programs GV100 HBM2 PLL to `target_ndiv` in `[MIN_STOCK_NDIV, MAX_SAFE_NDIV]`
/// (supporting both upward unlock and downward stability backoff / live sysfs step-down).
pub fn set_gv100_hbm_ndiv(
    io: &mut impl RegisterIo,
    target_ndiv: u8,
    mut delay_us: impl FnMut(u32),
) -> HbmUnlockStatus {
    if target_ndiv == 0 {
        return HbmUnlockStatus::Skipped;
    }
    let target = target_ndiv.clamp(MIN_STOCK_NDIV, MAX_SAFE_NDIV);
    let Some(from) = survey_gv100_hbm(io) else {
        return HbmUnlockStatus::FailedRolledBack;
    };
    if from.mdiv() != STOCK_MDIV
        || from.pldiv() != STOCK_PLDIV
        || from.ndiv() < MIN_STOCK_NDIV
        || from.ndiv() > MAX_SAFE_NDIV
    {
        return HbmUnlockStatus::Skipped;
    }
    if from.ndiv() == target {
        return HbmUnlockStatus::AlreadyAtOrAbove { current: from };
    }
    let to = from.with_ndiv(target);
    match program_coeff(io, to, &mut delay_us) {
        Some(lock_us) => HbmUnlockStatus::Unlocked { from, to, lock_us },
        None => {
            if program_coeff(io, from, &mut delay_us).is_some() {
                HbmUnlockStatus::FailedRolledBack
            } else {
                HbmUnlockStatus::FailedUnverified { from }
            }
        }
    }
}

/// Stock GV100 Tesla V100 HBM2 NDIV (`65` = 877.5 MHz at 27 MHz XTAL / 2).
pub const STOCK_V100_NDIV: u8 = 65;

/// Deterministic GV100 HBM2 stability backoff ladder (NDIV -> MHz at 27 MHz XTAL / 2):
/// `82` (1107.0 MHz) -> `78` (1053.0 MHz) -> `74` (999.0 MHz) -> `70` (945.0 MHz)
/// -> `67` (904.5 MHz) -> `65` (877.5 MHz stock).
pub const HBM_BACKOFF_LADDER: [u8; 6] = [82, 78, 74, 70, 67, STOCK_V100_NDIV];

/// Returns the next lower stability rung strictly below `current_ndiv`, or `None` if already
/// at or below stock (`65` = 877.5 MHz).
#[inline]
pub const fn next_lower_hbm_ndiv(current_ndiv: u8) -> Option<u8> {
    let mut i = 0usize;
    while i < HBM_BACKOFF_LADDER.len() {
        let rung = HBM_BACKOFF_LADDER[i];
        if rung < current_ndiv {
            return Some(rung);
        }
        i += 1;
    }
    None
}

/// Memory-subsystem trigger reason for adaptive HBM2 stability backoff (#260).
///
/// Bitmask values are shared with `nv_rs_hbm_clock_backoff_log` in `gpu_owner.c` so each
/// de-rate logs the exact hardware signal(s) that caused it at `pr_warn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HbmBackoffReason {
    /// New FBPA DRAM single-bit ECC error (SEC counter incremented).
    EccSbe = 1 << 0,
    /// New FBPA DRAM double-bit ECC error (DED counter incremented).
    EccDbe = 1 << 1,
    /// Hardware CE VRAM scrub timed out waiting for completion semaphore.
    CeTimeout = 1 << 2,
    /// Live RC recovery for a DRAM/ECC Xid (48, 63, 64, 94, 95).
    EccPoisonXid = 1 << 3,
}

impl HbmBackoffReason {
    #[inline]
    pub const fn bit(self) -> u32 {
        self as u32
    }
}

/// Returns `true` only for NVIDIA Xid codes indicating genuine DRAM/ECC memory errors
/// (Xid 48 DBE, Xid 63/64 ECC page retirement, Xid 94/95 contained/uncontained ECC poison).
/// Non-ECC software/MMU/channel faults (e.g., Xid 31 MMU fault, Xid 13 GR exception) must
/// not trigger HBM2 clock de-rating (#260).
#[inline]
pub const fn is_hbm_ecc_xid(xid_code: u32) -> bool {
    matches!(xid_code, 48 | 63 | 64 | 94 | 95)
}

/// Adaptive HBM2 stability backoff controller: starts at the requested NDIV and
/// automatically steps down on genuine memory-subsystem instability (FBPA ECC SBE/DBE,
/// ECC poison Xids, or CE scrub timeout) until stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HbmAutoBackoff {
    pub user_ndiv: u8,
    pub active_ndiv: u8,
    pub ceiling_ndiv: u8,
    pub backoff_count: u32,
}

impl HbmAutoBackoff {
    pub const fn new(initial_ndiv: u8) -> Self {
        Self {
            user_ndiv: initial_ndiv,
            active_ndiv: initial_ndiv,
            ceiling_ndiv: MAX_SAFE_NDIV,
            backoff_count: 0,
        }
    }

    /// Called when a memory-subsystem instability signal (CE scrub timeout, FBPA ECC
    /// SBE/DBE, or ECC poison Xid) occurs.
    /// Returns `Some(new_ndiv)` when HBM2 should be stepped down to the next lower rung.
    pub fn on_instability(&mut self) -> Option<u8> {
        if self.active_ndiv <= STOCK_V100_NDIV {
            return None;
        }
        let next = next_lower_hbm_ndiv(self.active_ndiv)?;
        self.active_ndiv = next;
        self.ceiling_ndiv = next;
        self.backoff_count = self.backoff_count.saturating_add(1);
        Some(next)
    }

    /// Polls `v100_hbm_ndiv` when no explicit sysfs write event was observed.
    /// Returns `Some(target)` only when the value differs from the last applied `user_ndiv`
    /// so automatic backoffs are preserved across polling ticks.
    pub fn on_user_request(&mut self, requested_ndiv: u8) -> Option<u8> {
        if requested_ndiv == self.user_ndiv {
            return None;
        }
        self.on_user_write(requested_ndiv)
    }

    /// Called on an explicit sysfs write to `v100_hbm_ndiv` / `v100_hbm_ndiv_map` (#260).
    /// Unlike value-polling [`Self::on_user_request`], re-writing the *same* `requested_ndiv`
    /// after an adaptive backoff re-applies `target` and restores `ceiling_ndiv` whenever
    /// `target != active_ndiv`.
    pub fn on_user_write(&mut self, requested_ndiv: u8) -> Option<u8> {
        self.user_ndiv = requested_ndiv;
        let target = if requested_ndiv == 0 {
            STOCK_V100_NDIV
        } else {
            requested_ndiv.clamp(MIN_STOCK_NDIV, MAX_SAFE_NDIV)
        };
        self.ceiling_ndiv = target;
        if target != self.active_ndiv {
            self.active_ndiv = target;
            Some(target)
        } else {
            None
        }
    }
}

/// GV100 FBPA ECC register offsets (16 partitions at `0x0090_0000 + i * 0x4000`,
/// 2 subpartitions per partition at `+4 * s`, matching 580.178.04 `dev_fbpa.h` and
/// physical Tesla V100 BAR0 readback):
/// - `+0x0478 + 4*s`: `NV_PFB_FBPA_ECC_STATUS`
/// - `+0x0480 + 4*s`: `NV_PFB_FBPA_ECC_SEC_COUNT`
/// - `+0x0488 + 4*s`: `NV_PFB_FBPA_ECC_DED_COUNT`
pub const FBPA_ECC_BASE: u32 = 0x0090_0000;
pub const FBPA_ECC_STRIDE: u32 = 0x0000_4000;
pub const FBPA_ECC_SUBPARTITIONS: u32 = 2;
pub const FBPA_ECC_SUBP_STRIDE: u32 = 4;
pub const FBPA_ECC_STATUS_OFF: u32 = 0x0478;
pub const FBPA_ECC_SEC_COUNT_OFF: u32 = 0x0480;
pub const FBPA_ECC_DED_COUNT_OFF: u32 = 0x0488;

/// Live snapshot of GV100 BAR0 FBPA DRAM ECC counters across all 16 partitions.
/// GV100 FBPA hardware ECC counters are 16-bit saturating (`& 0xffff`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FbpaEccSnapshot {
    pub total_sbe: u64,
    pub total_dbe: u64,
    pub per_fbpa_sbe: [u16; FBPA_COUNT],
    pub per_fbpa_dbe: [u16; FBPA_COUNT],
    pub valid_partitions: u32,
}

impl FbpaEccSnapshot {
    pub const fn zero() -> Self {
        Self {
            total_sbe: 0,
            total_dbe: 0,
            per_fbpa_sbe: [0; FBPA_COUNT],
            per_fbpa_dbe: [0; FBPA_COUNT],
            valid_partitions: 0,
        }
    }
}

#[inline]
fn is_valid_bar0_word(v: u32) -> bool {
    v != 0xffff_ffff && (v >> 20) != 0xbad
}

/// Polls all 16 GV100 FBPA ECC partitions across both subpartitions
/// (`0x900000 + i*0x4000 + {0x478, 0x480, 0x488} + 4*s`).
/// Floorswept or `0xbadf` partitions are skipped safely.
pub fn poll_gv100_fbpa_ecc(io: &mut impl RegisterIo) -> FbpaEccSnapshot {
    let mut snap = FbpaEccSnapshot {
        total_sbe: 0,
        total_dbe: 0,
        per_fbpa_sbe: [core::hint::black_box(0u16); FBPA_COUNT],
        per_fbpa_dbe: [core::hint::black_box(0u16); FBPA_COUNT],
        valid_partitions: 0,
    };
    for i in 0..FBPA_COUNT {
        let base = FBPA_ECC_BASE + (i as u32) * FBPA_ECC_STRIDE;
        let mut part_valid = false;
        let mut part_sbe = 0u16;
        let mut part_dbe = 0u16;
        for s in 0..FBPA_ECC_SUBPARTITIONS {
            let subp = s * FBPA_ECC_SUBP_STRIDE;
            let Ok(status) = io.read32(base + FBPA_ECC_STATUS_OFF + subp) else {
                continue;
            };
            if !is_valid_bar0_word(status) {
                continue;
            }
            let Ok(sec) = io.read32(base + FBPA_ECC_SEC_COUNT_OFF + subp) else {
                continue;
            };
            let Ok(ded) = io.read32(base + FBPA_ECC_DED_COUNT_OFF + subp) else {
                continue;
            };
            if !is_valid_bar0_word(sec) || !is_valid_bar0_word(ded) {
                continue;
            }
            part_valid = true;
            // Lower 16 bits hold the saturated subpartition error counter on GV100 FBPA.
            part_sbe = part_sbe.saturating_add((sec & 0xffff) as u16);
            part_dbe = part_dbe.saturating_add((ded & 0xffff) as u16);
        }
        if part_valid {
            snap.per_fbpa_sbe[i] = part_sbe;
            snap.per_fbpa_dbe[i] = part_dbe;
            snap.total_sbe = snap.total_sbe.saturating_add(u64::from(part_sbe));
            snap.total_dbe = snap.total_dbe.saturating_add(u64::from(part_dbe));
            snap.valid_partitions += 1;
        }
    }
    snap
}

/// Lifecycle state of an [`HbmSession`]. Any state other than [`HbmSessionState::Ready`]
/// inhibits further HBMPLL register writes to protect the card from blind stepping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HbmSessionState {
    Ready,
    SurveyFailed,
    RolledBack,
    ClockUnknown,
}

/// Safe HBM2 clock management session combining verified baseline survey/restore
/// (`SurveyFailed`/`RolledBack`/`ClockUnknown` write-inhibit) with [`HbmAutoBackoff`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HbmSession {
    pub state: HbmSessionState,
    pub baseline: Option<HbmCoeff>,
    pub current_khz: u32,
    pub backoff: HbmAutoBackoff,
}

impl HbmSession {
    /// Surveys the card's HBM2 PLL baseline and, when `target_ndiv > 0`, attempts the
    /// initial flagship unlock. If survey fails, enters `SurveyFailed` (`current_khz = 0`).
    pub fn begin(
        io: &mut impl RegisterIo,
        target_ndiv: u8,
        mut delay_us: impl FnMut(u32),
    ) -> (Self, HbmUnlockStatus) {
        let Some(base) = survey_gv100_hbm(io) else {
            let mut backoff = HbmAutoBackoff::new(STOCK_V100_NDIV);
            backoff.user_ndiv = target_ndiv;
            return (
                Self {
                    state: HbmSessionState::SurveyFailed,
                    baseline: None,
                    current_khz: 0,
                    backoff,
                },
                HbmUnlockStatus::FailedRolledBack,
            );
        };
        let mut backoff = HbmAutoBackoff::new(base.ndiv());
        backoff.user_ndiv = target_ndiv;
        let st = unlock_gv100_hbm(io, target_ndiv, &mut delay_us);
        match st {
            HbmUnlockStatus::Unlocked { from, to, .. } => {
                backoff.active_ndiv = to.ndiv();
                (
                    Self {
                        state: HbmSessionState::Ready,
                        baseline: Some(from),
                        current_khz: to.khz(),
                        backoff,
                    },
                    st,
                )
            }
            HbmUnlockStatus::AlreadyAtOrAbove { current } => {
                backoff.active_ndiv = current.ndiv();
                (
                    Self {
                        state: HbmSessionState::Ready,
                        baseline: Some(base),
                        current_khz: current.khz(),
                        backoff,
                    },
                    st,
                )
            }
            HbmUnlockStatus::Skipped => (
                Self {
                    state: HbmSessionState::Ready,
                    baseline: Some(base),
                    current_khz: base.khz(),
                    backoff,
                },
                st,
            ),
            HbmUnlockStatus::FailedRolledBack => {
                let (state, khz) = match survey_gv100_hbm(io) {
                    Some(cur) => (HbmSessionState::RolledBack, cur.khz()),
                    None => (HbmSessionState::ClockUnknown, 0),
                };
                (
                    Self {
                        state,
                        baseline: Some(base),
                        current_khz: khz,
                        backoff,
                    },
                    st,
                )
            }
            HbmUnlockStatus::FailedUnverified { from } => (
                Self {
                    state: HbmSessionState::ClockUnknown,
                    baseline: Some(from),
                    current_khz: 0,
                    backoff,
                },
                st,
            ),
        }
    }

    #[inline]
    pub const fn write_inhibited(&self) -> bool {
        !matches!(self.state, HbmSessionState::Ready)
    }

    /// Programs a new NDIV target if not write-inhibited. On lock failure, rolls back
    /// and inhibits further writes (`RolledBack` or `ClockUnknown`).
    pub fn step_to(
        &mut self,
        io: &mut impl RegisterIo,
        target_ndiv: u8,
        mut delay_us: impl FnMut(u32),
    ) -> HbmUnlockStatus {
        if self.write_inhibited() {
            return HbmUnlockStatus::Skipped;
        }
        let st = set_gv100_hbm_ndiv(io, target_ndiv, &mut delay_us);
        match st {
            HbmUnlockStatus::Unlocked { to, .. } => {
                self.backoff.active_ndiv = to.ndiv();
                self.current_khz = to.khz();
            }
            HbmUnlockStatus::AlreadyAtOrAbove { current } => {
                self.backoff.active_ndiv = current.ndiv();
                self.current_khz = current.khz();
            }
            HbmUnlockStatus::FailedRolledBack => match survey_gv100_hbm(io) {
                Some(cur) => {
                    self.state = HbmSessionState::RolledBack;
                    self.backoff.active_ndiv = cur.ndiv();
                    self.current_khz = cur.khz();
                }
                None => {
                    self.state = HbmSessionState::ClockUnknown;
                    self.current_khz = 0;
                }
            },
            HbmUnlockStatus::FailedUnverified { from } => {
                if self.baseline.is_none() {
                    self.baseline = Some(from);
                }
                self.state = HbmSessionState::ClockUnknown;
                self.current_khz = 0;
            }
            HbmUnlockStatus::Skipped => {}
        }
        st
    }

    /// Steps down one rung on instability (CE timeout / ECC error / RC fault).
    pub fn on_instability(
        &mut self,
        io: &mut impl RegisterIo,
        delay_us: impl FnMut(u32),
    ) -> Option<HbmUnlockStatus> {
        if self.write_inhibited() {
            return None;
        }
        let next = self.backoff.on_instability()?;
        Some(self.step_to(io, next, delay_us))
    }

    /// Polls `v100_hbm_ndiv` when no explicit sysfs write generation change occurred.
    /// Writing `0` actively restores the surveyed hardware baseline NDIV.
    pub fn on_user_request(
        &mut self,
        io: &mut impl RegisterIo,
        requested_ndiv: u8,
        delay_us: impl FnMut(u32),
    ) -> Option<HbmUnlockStatus> {
        if self.write_inhibited() {
            return None;
        }
        let mut target = self.backoff.on_user_request(requested_ndiv)?;
        if requested_ndiv == 0 {
            if let Some(base) = self.baseline {
                target = base.ndiv();
                self.backoff.ceiling_ndiv = target;
                self.backoff.active_ndiv = target;
            }
        }
        Some(self.step_to(io, target, delay_us))
    }

    /// Applies an explicit sysfs write to `v100_hbm_ndiv` / `v100_hbm_ndiv_map` (#260),
    /// allowing the user to re-apply the *same* NDIV value after an adaptive backoff.
    pub fn on_user_write(
        &mut self,
        io: &mut impl RegisterIo,
        requested_ndiv: u8,
        delay_us: impl FnMut(u32),
    ) -> Option<HbmUnlockStatus> {
        if self.write_inhibited() {
            return None;
        }
        if requested_ndiv == 0 {
            if let Some(base) = self.baseline {
                self.backoff.user_ndiv = 0;
                let target = base.ndiv();
                self.backoff.ceiling_ndiv = target;
                if target == self.backoff.active_ndiv {
                    return None;
                }
                self.backoff.active_ndiv = target;
                return Some(self.step_to(io, target, delay_us));
            }
        }
        let target = self.backoff.on_user_write(requested_ndiv)?;
        Some(self.step_to(io, target, delay_us))
    }

    /// Restores the verified baseline HBM2 PLL coefficient on teardown and verifies readback.
    pub fn restore(&mut self, io: &mut impl RegisterIo, mut delay_us: impl FnMut(u32)) -> bool {
        let Some(base) = self.baseline else {
            return false;
        };
        if !restore_gv100_hbm(io, base, &mut delay_us) {
            self.state = HbmSessionState::ClockUnknown;
            self.current_khz = 0;
            return false;
        }
        match survey_gv100_hbm(io) {
            Some(cur) if cur.ndiv() == base.ndiv() => {
                self.current_khz = cur.khz();
                self.backoff.active_ndiv = cur.ndiv();
                true
            }
            _ => {
                self.state = HbmSessionState::ClockUnknown;
                self.current_khz = 0;
                false
            }
        }
    }
}

fn trim_ascii_bytes(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn parse_dec_u32(s: &[u8]) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let mut acc = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

fn parse_hex_u16(s: &[u8]) -> Option<u16> {
    if s.is_empty() {
        return None;
    }
    let mut acc = 0u16;
    for &b in s {
        let d = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        acc = acc.checked_mul(16)?.checked_add(u16::from(d))?;
    }
    Some(acc)
}

fn find_byte(s: &[u8], needle: u8) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn rfind_byte(s: &[u8], needle: u8) -> Option<usize> {
    let mut i = s.len();
    while i > 0 {
        i -= 1;
        if s[i] == needle {
            return Some(i);
        }
    }
    None
}

fn parse_bdf_entry_bytes(entry_raw: &[u8]) -> Option<(Option<u16>, u8, u8, u8, u32)> {
    let entry = trim_ascii_bytes(entry_raw);
    if entry.is_empty() {
        return None;
    }
    let eq_pos = find_byte(entry, b'=')?;
    let bdf = trim_ascii_bytes(&entry[..eq_pos]);
    let val = parse_dec_u32(trim_ascii_bytes(&entry[eq_pos + 1..]))?;
    let dot_pos = rfind_byte(bdf, b'.')?;
    let func = parse_hex_u16(&bdf[dot_pos + 1..]).and_then(|v| u8::try_from(v).ok())?;
    let dev_part = &bdf[..dot_pos];
    let c1 = find_byte(dev_part, b':')?;
    let after_c1 = &dev_part[c1 + 1..];
    let (dom_opt, b_bytes, d_bytes) = match find_byte(after_c1, b':') {
        Some(c2) => {
            let d_tail = &after_c1[c2 + 1..];
            if find_byte(d_tail, b':').is_some() {
                return None;
            }
            let dom = parse_hex_u16(&dev_part[..c1])?;
            (Some(dom), &after_c1[..c2], d_tail)
        }
        None => (None, &dev_part[..c1], after_c1),
    };
    let bus = parse_hex_u16(b_bytes).and_then(|v| u8::try_from(v).ok())?;
    let dev = parse_hex_u16(d_bytes).and_then(|v| u8::try_from(v).ok())?;
    Some((dom_opt, bus, dev, func, val))
}

/// Pure byte-slice parser for comma-separated per-PCI-BDF clock overrides such as
/// `b"0000:81:00.0=67,82:00.0=82"` (avoids pulling prebuilt `libcore` `from_utf8`/`memchr`
/// into `#![no_std]` kernel objects under `-Z function-return=thunk-extern`).
pub fn parse_bdf_clock_override_bytes(
    spec: &[u8],
    domain: u16,
    bus: u8,
    dev: u8,
    func: u8,
) -> Option<u32> {
    let mut matched = None;
    let mut rest = spec;
    while !rest.is_empty() {
        let (entry_raw, next) = match find_byte(rest, b',') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, &[][..]),
        };
        rest = next;
        let Some((dom_opt, b, d, f, val)) = parse_bdf_entry_bytes(entry_raw) else {
            continue;
        };
        if dom_opt.is_none_or(|dom| dom == domain) && b == bus && d == dev && f == func {
            matched = Some(val);
        }
    }
    matched
}

/// Parses a comma-separated per-PCI-BDF clock override specification such as
/// `"0000:81:00.0=67,82:00.0=82"` (case-insensitive hex BDF, decimal NDIV value)
/// and returns the override for `(domain, bus, dev, func)` if present.
/// Supports both full `dddd:bb:dd.f=val` and short `bb:dd.f=val` (matches any domain).
pub fn parse_bdf_clock_override(
    spec: &str,
    domain: u16,
    bus: u8,
    dev: u8,
    func: u8,
) -> Option<u32> {
    parse_bdf_clock_override_bytes(spec.as_bytes(), domain, bus, dev, func)
}

// ============================================================================
// Multi-generation HBM2 / HBM2e support: GP100 (P100/CMP 100-100),
// GV100 (V100/CMP 100-210), and GA100 (A100/CMP 170HX) — Issues #1 & #170.
// ============================================================================

/// GP100 HBMPLL unicast CFG base (`0x901248`, stride `0x4000`, 580.178.04 `_nv020152rm`).
pub const GP100_HBMPLL_CFG_BASE: u32 = 0x0090_1248;
/// GP100 HBMPLL unicast COEFF base (`0x901250`, stride `0x4000`, 580.178.04 `_nv020152rm`).
pub const GP100_HBMPLL_COEFF_BASE: u32 = 0x0090_1250;
/// GP100 HBMPLL broadcast COEFF write register (`0x9A1250`, 580.178.04 `_nv020152rm`).
pub const GP100_HBMPLL_COEFF_BC: u32 = 0x009a_1250;
/// GP100 active HBMPLL FBPA sites (4 stacks: sites 2, 6, 10, 14).
pub const GP100_HBMPLL_SITES: [u8; 4] = [2, 6, 10, 14];
/// GP100 stock HBM2 NDIV (`53` -> 715.5 MHz at `MDIV=2, PLDIV=1`).
pub const GP100_STOCK_NDIV: u8 = 53;
/// GP100 conservative safety bounds (`45` = 607.5 MHz .. `66` = 891.0 MHz).
pub const GP100_MIN_NDIV: u8 = 45;
pub const GP100_MAX_SAFE_NDIV: u8 = 66;
pub const GP100_BACKOFF_LADDER: [u8; 5] = [66, 62, 58, 55, GP100_STOCK_NDIV];

/// GV100 active HBMPLL FBPA sites (`0..16`).
pub const GV100_HBMPLL_SITES: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// GA100 FBPA0 HBMPLL priv-level mask (`0x903C7C`); bit 4 (`0x10`) = host level-0 write enable.
pub const GA100_HBMPLL_PLM: u32 = 0x0090_3c7c;
/// `WRITE_PROTECTION_LEVEL0_ENABLE` bit in `GA100_HBMPLL_PLM`.
pub const GA100_PLM_WRITE_L0: u32 = 1 << 4;
/// GA100 active HBMPLL FBPA sites (`0..12`, 6 HBM2e stacks x 2 FBPAs).
pub const GA100_HBMPLL_SITES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
/// GA100 stock HBM2e NDIV (`64` -> 1728.0 MHz at `MDIV=1, PLDIV=1`).
pub const GA100_STOCK_NDIV: u8 = 64;
/// GA100 conservative safety bounds (`30` = 810 MHz .. `80` = 2160 MHz; serving ref `70` = 1890 MHz).
pub const GA100_MIN_NDIV: u8 = 30;
pub const GA100_MAX_SAFE_NDIV: u8 = 80;
pub const GA100_BACKOFF_LADDER: [u8; 6] = [80, 76, 72, 70, 67, GA100_STOCK_NDIV];

/// GA100 full-sequence HBM2e clock/refresh auxiliary registers (`170tune` / `cmpunlocker`).
pub const GA100_PRI_FENCE: u32 = 0x0012_11fc;
pub const GA100_FBIO_BCAST: u32 = 0x009a_0590;
pub const GA100_HBM_SREF: u32 = 0x009a_031c;
pub const GA100_DDLL_CAL: u32 = 0x009a_11dc;
pub const GA100_DDLL_ST0: u32 = 0x009a_0674;
pub const GA100_DDLL_ST1: u32 = 0x009a_0678;

/// Supported HBM2 / HBM2e GPU generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HbmArch {
    Gp100,
    Gv100,
    Ga100,
}

impl HbmArch {
    #[inline]
    pub const fn log_id(self) -> u32 {
        match self {
            Self::Gp100 => 1,
            Self::Gv100 => 2,
            Self::Ga100 => 3,
        }
    }
}

/// Result of checking an optional HBMPLL priv-level mask before writing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HbmPlmStatus {
    /// No PLM gate or level-0 host writes are enabled.
    Writable,
    /// Host level-0 write protection is closed (e.g. stock GA100 `0xFFFF_FFCF`).
    Closed { raw_plm: u32 },
    /// Register read returned a bus/PRI error.
    BusError,
}

/// Architecture-parameterized HBM2 / HBM2e PLL profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HbmArchProfile {
    pub arch: HbmArch,
    /// Expected `BootId::boot0_arch` (`0x130` GP100, `0x140` GV100, `0x170` GA100).
    pub boot0_arch: u32,
    /// Expected `BootId::boot0_impl` (`0x0` for GP100, GV100, GA100).
    pub boot0_impl: u32,
    pub fbpa_cfg_base: u32,
    pub fbpa_coeff_base: u32,
    pub fbpa_stride: u32,
    pub coeff_write_reg: u32,
    pub plm_reg: Option<u32>,
    pub plm_write_l0_mask: u32,
    pub sites: &'static [u8],
    pub expected_mdiv: u8,
    /// Optional alternate valid stock MDIV (e.g. GP100 boards reporting `0x00013501` with
    /// `MDIV=1, NDIV=53, PLDIV=1` feeding the fixed `/2` HBM2 divider alongside `MDIV=2`).
    pub alt_expected_mdiv: Option<u8>,
    pub expected_pldiv: u8,
    pub min_ndiv: u8,
    pub stock_ndiv: u8,
    pub max_safe_ndiv: u8,
    pub backoff_ladder: &'static [u8],
}

impl HbmArchProfile {
    #[inline]
    pub const fn accepts_mdiv(&self, mdiv: u8) -> bool {
        if mdiv == self.expected_mdiv {
            return true;
        }
        match self.alt_expected_mdiv {
            Some(alt) => mdiv == alt,
            None => false,
        }
    }

    /// Computes effective HBM clock frequency in kHz for `coeff` under `self`.
    /// On GP100 boards reporting `MDIV=1` (`0x00013501`, 1431 MHz VCO feeding a fixed `/2`
    /// HBM2 clock divider), returns `13_500 * NDIV / PLDIV` (= `715_500 kHz` at `NDIV=53`).
    #[inline]
    pub const fn coeff_khz(&self, coeff: HbmCoeff) -> u32 {
        match self.arch {
            HbmArch::Gp100 if coeff.mdiv() == 1 => {
                let p = if coeff.pldiv() == 0 {
                    1
                } else {
                    coeff.pldiv() as u32
                };
                (13_500u32 * (coeff.ndiv() as u32)) / p
            }
            _ => coeff.khz(),
        }
    }
    #[inline]
    pub const fn site_cfg(&self, site: u8) -> u32 {
        self.fbpa_cfg_base + (site as u32) * self.fbpa_stride
    }

    #[inline]
    pub const fn site_coeff(&self, site: u8) -> u32 {
        self.fbpa_coeff_base + (site as u32) * self.fbpa_stride
    }

    #[inline]
    pub const fn matches_boot0(&self, boot0: u32) -> bool {
        if is_bus_error(boot0) || boot0 == 0 {
            return false;
        }
        let id = crate::gpu::chip_arch::BootId::decode(boot0, 0);
        id.boot0_arch == self.boot0_arch && id.boot0_impl == self.boot0_impl
    }

    /// Returns the next lower stability rung strictly below `current_ndiv`.
    pub const fn next_lower_ndiv(&self, current_ndiv: u8) -> Option<u8> {
        let mut i = 0usize;
        while i < self.backoff_ladder.len() {
            let rung = self.backoff_ladder[i];
            if rung < current_ndiv {
                return Some(rung);
            }
            i += 1;
        }
        None
    }
}

/// GP100 (`Tesla P100` / `CMP 100-100`) HBM2 profile (`_nv020152rm`).
/// Accepts both `MDIV=2` (`0x00013502`) and `MDIV=1` (`0x00013501`, 1431 MHz VCO with fixed `/2`
/// HBM2 clock divider), preserving the board's existing `MDIV`/`PLDIV` bits on NDIV updates.
pub const PROFILE_GP100: HbmArchProfile = HbmArchProfile {
    arch: HbmArch::Gp100,
    boot0_arch: 0x130,
    boot0_impl: 0x0,
    fbpa_cfg_base: GP100_HBMPLL_CFG_BASE,
    fbpa_coeff_base: GP100_HBMPLL_COEFF_BASE,
    fbpa_stride: FBPA_STRIDE,
    coeff_write_reg: GP100_HBMPLL_COEFF_BC,
    plm_reg: None,
    plm_write_l0_mask: 0,
    sites: &GP100_HBMPLL_SITES,
    expected_mdiv: STOCK_MDIV,
    alt_expected_mdiv: Some(1),
    expected_pldiv: STOCK_PLDIV,
    min_ndiv: GP100_MIN_NDIV,
    stock_ndiv: GP100_STOCK_NDIV,
    max_safe_ndiv: GP100_MAX_SAFE_NDIV,
    backoff_ladder: &GP100_BACKOFF_LADDER,
};

/// GV100 (`Tesla V100` / `CMP 100-210`) HBM2 profile (`_nv020153rm`).
pub const PROFILE_GV100: HbmArchProfile = HbmArchProfile {
    arch: HbmArch::Gv100,
    boot0_arch: 0x140,
    boot0_impl: 0x0,
    fbpa_cfg_base: FBPA_CFG_BASE,
    fbpa_coeff_base: FBPA_COEFF_BASE,
    fbpa_stride: FBPA_STRIDE,
    coeff_write_reg: HBMPLL_COEFF_MC,
    plm_reg: None,
    plm_write_l0_mask: 0,
    sites: &GV100_HBMPLL_SITES,
    expected_mdiv: STOCK_MDIV,
    alt_expected_mdiv: None,
    expected_pldiv: STOCK_PLDIV,
    min_ndiv: MIN_STOCK_NDIV,
    stock_ndiv: STOCK_V100_NDIV,
    max_safe_ndiv: MAX_SAFE_NDIV,
    backoff_ladder: &HBM_BACKOFF_LADDER,
};

/// GA100 (`A100` / `CMP 170HX`) HBM2e profile (`170tune` / `cmpunlocker`).
pub const PROFILE_GA100: HbmArchProfile = HbmArchProfile {
    arch: HbmArch::Ga100,
    boot0_arch: 0x170,
    boot0_impl: 0x0,
    fbpa_cfg_base: FBPA_CFG_BASE,
    fbpa_coeff_base: FBPA_COEFF_BASE,
    fbpa_stride: FBPA_STRIDE,
    coeff_write_reg: HBMPLL_COEFF_MC,
    plm_reg: Some(GA100_HBMPLL_PLM),
    plm_write_l0_mask: GA100_PLM_WRITE_L0,
    sites: &GA100_HBMPLL_SITES,
    expected_mdiv: 1,
    alt_expected_mdiv: None,
    expected_pldiv: 1,
    min_ndiv: GA100_MIN_NDIV,
    stock_ndiv: GA100_STOCK_NDIV,
    max_safe_ndiv: GA100_MAX_SAFE_NDIV,
    backoff_ladder: &GA100_BACKOFF_LADDER,
};

/// Resolves the static [`HbmArchProfile`] matching `PMC_BOOT_0`, if any.
#[inline]
pub const fn profile_for_boot0(boot0: u32) -> Option<&'static HbmArchProfile> {
    if PROFILE_GP100.matches_boot0(boot0) {
        Some(&PROFILE_GP100)
    } else if PROFILE_GV100.matches_boot0(boot0) {
        Some(&PROFILE_GV100)
    } else if PROFILE_GA100.matches_boot0(boot0) {
        Some(&PROFILE_GA100)
    } else {
        None
    }
}

fn check_profile_canary(io: &mut impl RegisterIo, profile: &HbmArchProfile) -> bool {
    match safe_read(io, PMC_BOOT_0) {
        Some(boot0) => profile.matches_boot0(boot0),
        None => false,
    }
}

/// Checks whether host level-0 writes to the HBMPLL COEFF register are permitted.
pub fn check_plm_writable(io: &mut impl RegisterIo, profile: &HbmArchProfile) -> HbmPlmStatus {
    let Some(plm_reg) = profile.plm_reg else {
        return HbmPlmStatus::Writable;
    };
    let Some(raw_plm) = safe_read(io, plm_reg) else {
        return HbmPlmStatus::BusError;
    };
    if (raw_plm & profile.plm_write_l0_mask) != 0 {
        HbmPlmStatus::Writable
    } else {
        HbmPlmStatus::Closed { raw_plm }
    }
}

/// Surveys all active HBMPLL sites for `profile`; returns `Some(coeff)` iff every site is
/// locked (without all-ones / PRI bus errors), agrees on the same coefficient, and passes
/// `PMC_BOOT_0` canary before and after.
pub fn survey_hbm_for_profile(
    io: &mut impl RegisterIo,
    profile: &HbmArchProfile,
) -> Option<HbmCoeff> {
    if profile.sites.is_empty() || !check_profile_canary(io, profile) {
        return None;
    }
    let mut first = 0u32;
    let mut idx = 0usize;
    while idx < profile.sites.len() {
        let site = profile.sites[idx];
        let cfg = safe_read(io, profile.site_cfg(site))?;
        let coeff = safe_read(io, profile.site_coeff(site))?;
        if (cfg & CFG_PLL_LOCK) == 0 {
            return None;
        }
        if idx == 0 {
            first = coeff;
        } else if coeff != first {
            return None;
        }
        idx += 1;
    }
    if !check_profile_canary(io, profile) {
        return None;
    }
    Some(HbmCoeff(first))
}

fn program_coeff_for_profile(
    io: &mut impl RegisterIo,
    profile: &HbmArchProfile,
    coeff: HbmCoeff,
    mut delay_us: impl FnMut(u32),
) -> Option<u32> {
    if profile.sites.is_empty() || !check_profile_canary(io, profile) {
        return None;
    }
    if check_plm_writable(io, profile) != HbmPlmStatus::Writable {
        return None;
    }
    io.write32(profile.coeff_write_reg, coeff.0).ok()?;
    let _ = safe_read(io, profile.site_coeff(profile.sites[0]))?;
    if !check_profile_canary(io, profile) {
        return None;
    }
    let mut elapsed_us = 0u32;
    let mut polls = 0u32;
    while polls < LOCK_TIMEOUT_POLLS {
        let mut all_locked = true;
        let mut idx = 0usize;
        while idx < profile.sites.len() {
            let site = profile.sites[idx];
            match safe_read(io, profile.site_cfg(site)) {
                Some(cfg) if (cfg & CFG_PLL_LOCK) != 0 => {}
                _ => {
                    all_locked = false;
                    break;
                }
            }
            idx += 1;
        }
        if all_locked {
            let confirmed = survey_hbm_for_profile(io, profile)?;
            if confirmed == coeff {
                return Some(elapsed_us);
            }
            return None;
        }
        delay_us(LOCK_POLL_US);
        elapsed_us = elapsed_us.saturating_add(LOCK_POLL_US);
        polls += 1;
    }
    None
}

/// Programs a GP100 / GV100 / GA100 HBM PLL to an exact `target_ndiv` (clamped to the
/// profile's safe range), verifying PLM (on GA100), all-site PLL lock, and readback, with
/// automatic rollback to `from` on failure.
///
/// Unlike [`unlock_gv100_hbm`], which is strictly raise-only, this exact-target setter
/// writes in either direction (raising or lowering) whenever `from.ndiv() != target` and
/// returns [`HbmUnlockStatus::Unlocked`] on verified lock; it returns
/// [`HbmUnlockStatus::AlreadyAtOrAbove`] only when `from.ndiv() == target` (no-op).
/// Returns [`HbmUnlockStatus::Skipped`] when `target_ndiv == 0`, silicon does not match
/// `profile`, or GA100 PLM is closed (`WRITE_L0 == 0`).
pub fn set_hbm_ndiv_for_profile(
    io: &mut impl RegisterIo,
    profile: &HbmArchProfile,
    target_ndiv: u8,
    mut delay_us: impl FnMut(u32),
) -> HbmUnlockStatus {
    if target_ndiv == 0 || !check_profile_canary(io, profile) {
        return HbmUnlockStatus::Skipped;
    }
    if check_plm_writable(io, profile) != HbmPlmStatus::Writable {
        return HbmUnlockStatus::Skipped;
    }
    let target = target_ndiv.clamp(profile.min_ndiv, profile.max_safe_ndiv);
    let Some(from) = survey_hbm_for_profile(io, profile) else {
        return HbmUnlockStatus::FailedRolledBack;
    };
    if !profile.accepts_mdiv(from.mdiv())
        || from.pldiv() != profile.expected_pldiv
        || from.ndiv() < profile.min_ndiv
        || from.ndiv() > profile.max_safe_ndiv
    {
        return HbmUnlockStatus::Skipped;
    }
    if from.ndiv() == target {
        return HbmUnlockStatus::AlreadyAtOrAbove { current: from };
    }
    let to = from.with_ndiv(target);
    match program_coeff_for_profile(io, profile, to, &mut delay_us) {
        Some(lock_us) => HbmUnlockStatus::Unlocked { from, to, lock_us },
        None => {
            if program_coeff_for_profile(io, profile, from, &mut delay_us).is_some() {
                HbmUnlockStatus::FailedRolledBack
            } else {
                HbmUnlockStatus::FailedUnverified { from }
            }
        }
    }
}

/// Restores a GP100 / GV100 / GA100 HBM PLL back to `original` on teardown.
pub fn restore_hbm_for_profile(
    io: &mut impl RegisterIo,
    profile: &HbmArchProfile,
    original: HbmCoeff,
    delay_us: impl FnMut(u32),
) -> bool {
    program_coeff_for_profile(io, profile, original, delay_us).is_some()
}

/// Resolves the effective NDIV override for a PCI BDF (`map` overrides `global`, with an
/// explicit `0` entry forcing stock even if `global > 0`).
pub fn effective_hbm_ndiv_for_bdf(
    global_ndiv: u32,
    map_spec: &[u8],
    domain: u16,
    bus: u8,
    dev: u8,
    func: u8,
) -> u8 {
    let raw = if !map_spec.is_empty() {
        parse_bdf_clock_override_bytes(map_spec, domain, bus, dev, func).unwrap_or(global_ndiv)
    } else {
        global_ndiv
    };
    if raw > u32::from(u8::MAX) {
        u8::MAX
    } else {
        raw as u8
    }
}

/// Multi-generation HBM2/HBM2e runtime clock session with baseline restore & backoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultiGenHbmSession {
    pub profile: &'static HbmArchProfile,
    pub state: HbmSessionState,
    pub baseline: Option<HbmCoeff>,
    pub active_ndiv: u8,
    pub current_khz: u32,
    pub backoff_enabled: bool,
    pub needs_restore: bool,
}

impl MultiGenHbmSession {
    /// Surveys baseline HBMPLL state for `profile` and, if `target_ndiv > 0`, applies it.
    pub fn begin(
        io: &mut impl RegisterIo,
        profile: &'static HbmArchProfile,
        target_ndiv: u8,
        mut delay_us: impl FnMut(u32),
    ) -> (Self, HbmUnlockStatus) {
        let Some(base) = survey_hbm_for_profile(io, profile) else {
            return (
                Self {
                    profile,
                    state: HbmSessionState::SurveyFailed,
                    baseline: None,
                    active_ndiv: profile.stock_ndiv,
                    current_khz: 0,
                    backoff_enabled: false,
                    needs_restore: false,
                },
                HbmUnlockStatus::FailedRolledBack,
            );
        };
        let st = set_hbm_ndiv_for_profile(io, profile, target_ndiv, &mut delay_us);
        match st {
            HbmUnlockStatus::Unlocked { from, to, .. } => (
                Self {
                    profile,
                    state: HbmSessionState::Ready,
                    baseline: Some(from),
                    active_ndiv: to.ndiv(),
                    current_khz: profile.coeff_khz(to),
                    backoff_enabled: true,
                    needs_restore: true,
                },
                st,
            ),
            HbmUnlockStatus::AlreadyAtOrAbove { current } => (
                Self {
                    profile,
                    state: HbmSessionState::Ready,
                    baseline: None,
                    active_ndiv: current.ndiv(),
                    current_khz: profile.coeff_khz(current),
                    backoff_enabled: target_ndiv != 0,
                    needs_restore: false,
                },
                st,
            ),
            HbmUnlockStatus::Skipped => (
                Self {
                    profile,
                    state: HbmSessionState::Ready,
                    baseline: None,
                    active_ndiv: base.ndiv(),
                    current_khz: profile.coeff_khz(base),
                    backoff_enabled: false,
                    needs_restore: false,
                },
                st,
            ),
            HbmUnlockStatus::FailedRolledBack => {
                // `FailedRolledBack` means either the setter's pre-write survey failed (no write
                // attempted) or rollback to the pre-write coefficient verified. In neither case
                // did `begin()` leave a pending restore obligation.
                let (state, active, khz) = match survey_hbm_for_profile(io, profile) {
                    Some(cur) => (
                        HbmSessionState::RolledBack,
                        cur.ndiv(),
                        profile.coeff_khz(cur),
                    ),
                    None => (HbmSessionState::ClockUnknown, base.ndiv(), 0),
                };
                (
                    Self {
                        profile,
                        state,
                        baseline: None,
                        active_ndiv: active,
                        current_khz: khz,
                        backoff_enabled: false,
                        needs_restore: false,
                    },
                    st,
                )
            }
            HbmUnlockStatus::FailedUnverified { from } => (
                Self {
                    profile,
                    state: HbmSessionState::ClockUnknown,
                    baseline: Some(from),
                    active_ndiv: from.ndiv(),
                    current_khz: 0,
                    backoff_enabled: false,
                    needs_restore: true,
                },
                st,
            ),
        }
    }

    /// Steps down one stability ladder rung if live ECC or compute instability is observed.
    pub fn step_down_on_instability(
        &mut self,
        io: &mut impl RegisterIo,
        mut delay_us: impl FnMut(u32),
    ) -> Option<HbmUnlockStatus> {
        if !self.backoff_enabled || self.state != HbmSessionState::Ready {
            return None;
        }
        let live = survey_hbm_for_profile(io, self.profile)?;
        let Some(next) = self.profile.next_lower_ndiv(live.ndiv()) else {
            self.active_ndiv = live.ndiv();
            self.current_khz = self.profile.coeff_khz(live);
            return None;
        };
        let st = set_hbm_ndiv_for_profile(io, self.profile, next, &mut delay_us);
        match st {
            HbmUnlockStatus::Unlocked { from, to, .. } => {
                if self.baseline.is_none() {
                    self.baseline = Some(from);
                }
                self.needs_restore = true;
                self.active_ndiv = to.ndiv();
                self.current_khz = self.profile.coeff_khz(to);
            }
            HbmUnlockStatus::AlreadyAtOrAbove { current } => {
                self.active_ndiv = current.ndiv();
                self.current_khz = self.profile.coeff_khz(current);
            }
            HbmUnlockStatus::FailedRolledBack => match survey_hbm_for_profile(io, self.profile) {
                Some(cur) if cur.ndiv() == live.ndiv() => {
                    self.state = HbmSessionState::RolledBack;
                    self.active_ndiv = cur.ndiv();
                    self.current_khz = self.profile.coeff_khz(cur);
                }
                Some(cur) => {
                    // Do not create a new restore obligation when no unrolled-back write occurred,
                    // while preserving any obligation from an earlier tune.
                    self.state = HbmSessionState::ClockUnknown;
                    self.active_ndiv = cur.ndiv();
                    self.current_khz = 0;
                }
                None => {
                    self.state = HbmSessionState::ClockUnknown;
                    self.current_khz = 0;
                }
            },
            HbmUnlockStatus::FailedUnverified { from } => {
                if self.baseline.is_none() {
                    self.baseline = Some(from);
                }
                self.state = HbmSessionState::ClockUnknown;
                self.current_khz = 0;
                self.needs_restore = true;
            }
            HbmUnlockStatus::Skipped => {
                self.state = HbmSessionState::ClockUnknown;
                self.current_khz = 0;
            }
        }
        Some(st)
    }

    /// Restores the factory baseline HBMPLL coefficient on teardown.
    pub fn restore(&mut self, io: &mut impl RegisterIo, mut delay_us: impl FnMut(u32)) -> bool {
        if !self.needs_restore {
            return false;
        }
        let Some(base) = self.baseline else {
            return false;
        };
        if !restore_hbm_for_profile(io, self.profile, base, &mut delay_us) {
            self.state = HbmSessionState::ClockUnknown;
            self.current_khz = 0;
            return false;
        }
        self.active_ndiv = base.ndiv();
        self.current_khz = self.profile.coeff_khz(base);
        self.baseline = None;
        self.needs_restore = false;
        true
    }
}

/// Canonical order- and format-independent 64-bit hash of a `v100_hbm_ndiv_map`
/// byte buffer, treating short `bb:dd.f=val` entries as having `default_domain`
/// so equivalent parsed rewrites (e.g. `81:00.0=81` vs `0000:81:00.0=81` or
/// whitespace/order changes) hash identically while edits to another GPU's value
/// produce a distinct hash.
pub fn hash_bdf_clock_map_bytes_for_domain(spec: &[u8], default_domain: u16) -> u64 {
    let mut acc = 0u64;
    let mut count = 0u64;
    let mut rest = spec;
    while !rest.is_empty() {
        let (entry_raw, next) = match find_byte(rest, b',') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, &[][..]),
        };
        rest = next;
        let entry = trim_ascii_bytes(entry_raw);
        if entry.is_empty() {
            continue;
        }
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        if let Some((dom_opt, b, d, f, val)) = parse_bdf_entry_bytes(entry) {
            let dom = dom_opt.unwrap_or(default_domain);
            // Hash the NDIV value that the consumer applies (clamped to u8::MAX).
            let val = val.min(255);
            let canonical = [
                1u8,
                (dom & 0xff) as u8,
                (dom >> 8) as u8,
                b,
                d,
                f,
                (val & 0xff) as u8,
                ((val >> 8) & 0xff) as u8,
                ((val >> 16) & 0xff) as u8,
                ((val >> 24) & 0xff) as u8,
            ];
            let mut i = 0;
            while i < canonical.len() {
                h ^= u64::from(canonical[i]);
                h = h.wrapping_mul(0x0100_0000_01b3);
                i += 1;
            }
        } else {
            // Preserve unparseable tokens in the hash so edits to malformed entries stay distinct.
            h ^= 0xff;
            h = h.wrapping_mul(0x0100_0000_01b3);
            let mut i = 0;
            while i < entry.len() {
                h ^= u64::from(entry[i]);
                h = h.wrapping_mul(0x0100_0000_01b3);
                i += 1;
            }
        }
        // Finalize per-entry avalanche before commutative accumulation.
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        acc = acc.wrapping_add(h);
        count += 1;
    }
    acc ^ count.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// Canonical 64-bit hash of a `v100_hbm_ndiv_map` byte buffer assuming PCI domain 0
/// for short `bb:dd.f=val` entries.
pub fn hash_bdf_clock_map_bytes(spec: &[u8]) -> u64 {
    hash_bdf_clock_map_bytes_for_domain(spec, 0)
}

/// Snapshot of the HBM NDIV sysfs parameters as seen by one GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HbmNdivSnapshot {
    pub ndiv: u8,
    pub map_entry: Option<u8>,
    pub map_hash: u64,
    pub global_gen: u32,
    pub map_gen: u32,
}

/// Per-GPU tracker determining whether a new sysfs write to `v100_hbm_ndiv` or
/// `v100_hbm_ndiv_map` explicitly targeted this GPU (and should therefore clear
/// an active backoff and re-apply even when the requested NDIV equals the
/// previous request).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HbmWriteTracker {
    prev_map_entry: Option<u8>,
    prev_map_hash: u64,
    seen_global_gen: u32,
    seen_map_gen: u32,
}

impl HbmWriteTracker {
    pub const fn new(initial: HbmNdivSnapshot) -> Self {
        Self {
            prev_map_entry: initial.map_entry,
            prev_map_hash: initial.map_hash,
            seen_global_gen: initial.global_gen,
            seen_map_gen: initial.map_gen,
        }
    }

    /// Observe the latest sysfs snapshot and return `true` iff an explicit write
    /// targeted this GPU:
    /// - When governed by a per-BDF map entry (`cur.map_entry.is_some()`), returns
    ///   `true` on a new `map_gen` only if this GPU's entry changed OR the user
    ///   re-wrote the identical map string. Editing another GPU's entry in the
    ///   shared map leaves this GPU's backed-off clock intact.
    /// - When governed by global `v100_hbm_ndiv` (`cur.map_entry.is_none()`),
    ///   returns `true` on a new `global_gen`.
    pub fn observe(&mut self, cur: HbmNdivSnapshot) -> bool {
        let global_wrote = cur.global_gen != self.seen_global_gen;
        let map_wrote = cur.map_gen != self.seen_map_gen;
        let targets_this_gpu = if cur.map_entry.is_some() {
            map_wrote
                && (cur.map_entry != self.prev_map_entry || cur.map_hash == self.prev_map_hash)
        } else {
            global_wrote
        };
        self.prev_map_entry = cur.map_entry;
        self.prev_map_hash = cur.map_hash;
        self.seen_global_gen = cur.global_gen;
        self.seen_map_gen = cur.map_gen;
        targets_this_gpu
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nv_rs_abi::NvStatus;

    struct MockGv100 {
        boot0: u32,
        coeff: [u32; FBPA_COUNT],
        cfg: [u32; FBPA_COUNT],
        writes: usize,
        read_forbidden: bool,
    }

    impl MockGv100 {
        fn new(ndiv: u8) -> Self {
            let c = HbmCoeff(0x0001_0002 | ((ndiv as u32) << 8)).0;
            Self {
                boot0: BOOT0_GV100,
                coeff: [c; FBPA_COUNT],
                cfg: [CFG_PLL_LOCK; FBPA_COUNT],
                writes: 0,
                read_forbidden: false,
            }
        }
    }

    impl RegisterIo for MockGv100 {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            if is_forbidden_read(offset) {
                self.read_forbidden = true;
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            if offset == PMC_BOOT_0 {
                return Ok(self.boot0);
            }
            for i in 0..FBPA_COUNT {
                if offset == fbpa_cfg(i) {
                    return Ok(self.cfg[i]);
                }
                if offset == fbpa_coeff(i) {
                    return Ok(self.coeff[i]);
                }
            }
            Ok(0)
        }

        fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
            self.writes += 1;
            if offset == HBMPLL_COEFF_MC {
                self.coeff = [value; FBPA_COUNT];
            }
            Ok(())
        }
    }

    #[test]
    fn gv100_hbm_unlock_877_to_1053_and_restore() {
        let mut gpu = MockGv100::new(65);
        assert_eq!(HbmCoeff(gpu.coeff[0]).khz(), 877_500);
        let st = unlock_gv100_hbm(&mut gpu, DEFAULT_TARGET_NDIV, |_| {});
        assert_eq!(
            st,
            HbmUnlockStatus::Unlocked {
                from: HbmCoeff(0x0001_4102),
                to: HbmCoeff(0x0001_4e02),
                lock_us: 0,
            }
        );
        assert!(!gpu.read_forbidden);
        assert_eq!(HbmCoeff(gpu.coeff[0]).khz(), 1_053_000);
        assert!(restore_gv100_hbm(&mut gpu, HbmCoeff(0x0001_4102), |_| {}));
        assert_eq!(HbmCoeff(gpu.coeff[0]).khz(), 877_500);
    }

    #[test]
    fn gv100_hbm_leaves_v100s_untouched_and_skips_non_gv100() {
        let mut v100s = MockGv100::new(82);
        assert_eq!(
            unlock_gv100_hbm(&mut v100s, DEFAULT_TARGET_NDIV, |_| {}),
            HbmUnlockStatus::AlreadyAtOrAbove {
                current: HbmCoeff(0x0001_5202),
            }
        );
        assert_eq!(v100s.writes, 0);

        let mut other = MockGv100::new(65);
        other.boot0 = 0x1620_00a1; // TU102
        assert_eq!(
            unlock_gv100_hbm(&mut other, DEFAULT_TARGET_NDIV, |_| {}),
            HbmUnlockStatus::Skipped
        );
        assert_eq!(other.writes, 0);
    }

    #[test]
    fn adaptive_hbm_backoff_ladder_and_bidirectional_step_down() {
        let mut backoff = HbmAutoBackoff::new(82);
        assert_eq!(backoff.on_instability(), Some(78));
        assert_eq!(backoff.on_instability(), Some(74));
        assert_eq!(backoff.on_instability(), Some(70));
        assert_eq!(backoff.on_instability(), Some(67));
        assert_eq!(backoff.on_instability(), Some(65));
        assert_eq!(backoff.on_instability(), None);
        assert_eq!(backoff.backoff_count, 5);

        // User can explicitly override via sysfs (both up and down to stock 0 -> 65).
        assert_eq!(backoff.on_user_request(78), Some(78));
        assert_eq!(backoff.on_user_request(0), Some(65));

        // Issue #260: after backing off from 81 -> 78, polling 81 must preserve backoff,
        // while an explicit sysfs re-write of the *same* 81 must climb back to 81.
        let mut b2 = HbmAutoBackoff::new(81);
        assert_eq!(b2.on_instability(), Some(78));
        assert_eq!(b2.on_user_request(81), None);
        assert_eq!(b2.active_ndiv, 78);
        assert_eq!(b2.on_user_write(81), Some(81));
        assert_eq!(b2.active_ndiv, 81);
        assert_eq!(b2.ceiling_ndiv, 81);
        // Re-writing 81 when already running at 81 is a no-op.
        assert_eq!(b2.on_user_write(81), None);

        // Issue #260: only DRAM/ECC Xids qualify for HBM backoff, not generic MMU/GR Xids.
        for ecc_xid in [48, 63, 64, 94, 95] {
            assert!(is_hbm_ecc_xid(ecc_xid), "expected ECC Xid {ecc_xid}");
        }
        for non_ecc_xid in [0, 8, 13, 31, 32, 43, 45, 79] {
            assert!(
                !is_hbm_ecc_xid(non_ecc_xid),
                "unexpected ECC Xid {non_ecc_xid}"
            );
        }

        // Bidirectional hardware PLL programming: 65 -> 82 -> 67 -> 65.
        let mut gpu = MockGv100::new(65);
        assert!(matches!(
            set_gv100_hbm_ndiv(&mut gpu, 82, |_| {}),
            HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 82
        ));
        assert!(matches!(
            set_gv100_hbm_ndiv(&mut gpu, 67, |_| {}),
            HbmUnlockStatus::Unlocked { from, to, .. } if from.ndiv() == 82 && to.ndiv() == 67
        ));
        assert!(matches!(
            set_gv100_hbm_ndiv(&mut gpu, 65, |_| {}),
            HbmUnlockStatus::Unlocked { from, to, .. } if from.ndiv() == 67 && to.ndiv() == 65
        ));
    }

    #[test]
    fn hbm_session_survey_backoff_inhibit_and_fbpa_ecc_poll() {
        // 1. Normal session: survey 65 -> unlock 82 -> instability step-down 78 -> verified restore 65.
        let mut gpu = MockGv100::new(65);
        let (mut sess, st) = HbmSession::begin(&mut gpu, 82, |_| {});
        assert_eq!(sess.state, HbmSessionState::Ready);
        assert_eq!(sess.current_khz, 1_107_000);
        assert!(matches!(st, HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 82));
        let st2 = sess.on_instability(&mut gpu, |_| {});
        assert!(matches!(st2, Some(HbmUnlockStatus::Unlocked { to, .. }) if to.ndiv() == 78));
        assert_eq!(sess.current_khz, 1_053_000);
        // Polling the same requested NDIV preserves backoff; explicit sysfs re-write climbs back.
        assert!(sess.on_user_request(&mut gpu, 82, |_| {}).is_none());
        let st_reapply = sess.on_user_write(&mut gpu, 82, |_| {});
        assert!(matches!(
            st_reapply,
            Some(HbmUnlockStatus::Unlocked { from, to, .. }) if from.ndiv() == 78 && to.ndiv() == 82
        ));
        assert_eq!(sess.current_khz, 1_107_000);
        // Re-writing 82 while already at 82 is a no-op.
        assert!(sess.on_user_write(&mut gpu, 82, |_| {}).is_none());
        assert!(sess.restore(&mut gpu, |_| {}));
        assert_eq!(sess.current_khz, 877_500);

        // 1b. Non-65 surveyed hardware baseline is restored verbatim when user writes 0.
        let mut custom_gpu = MockGv100::new(66);
        let (mut custom_sess, _) = HbmSession::begin(&mut custom_gpu, 80, |_| {});
        assert_eq!(custom_sess.current_khz, 1_080_000);
        let st_zero = custom_sess.on_user_request(&mut custom_gpu, 0, |_| {});
        assert!(matches!(
            st_zero,
            Some(HbmUnlockStatus::Unlocked { to, .. }) if to.ndiv() == 66
        ));
        assert_eq!(custom_sess.current_khz, 891_000);

        // 2. Survey failure enters SurveyFailed with write-inhibit and current_khz == 0.
        let mut bad = MockGv100::new(65);
        bad.cfg[0] = 0; // unlocked PLL -> survey_gv100_hbm returns None
        let (mut bad_sess, _) = HbmSession::begin(&mut bad, 82, |_| {});
        assert_eq!(bad_sess.state, HbmSessionState::SurveyFailed);
        assert!(bad_sess.write_inhibited());
        assert_eq!(bad_sess.current_khz, 0);
        let writes_before = bad.writes;
        assert!(bad_sess.on_user_request(&mut bad, 78, |_| {}).is_none());
        assert!(bad_sess.on_instability(&mut bad, |_| {}).is_none());
        assert_eq!(bad.writes, writes_before);

        // 3. FBPA ECC register polling skips 0xbadf partitions and sums both subpartitions
        //    at exact GV100 offsets: +0x478/+0x47c status, +0x480/+0x484 SEC, +0x488/+0x48c DED.
        assert_eq!(FBPA_ECC_STATUS_OFF, 0x0478);
        assert_eq!(FBPA_ECC_SEC_COUNT_OFF, 0x0480);
        assert_eq!(FBPA_ECC_DED_COUNT_OFF, 0x0488);
        struct MockEcc {
            sbe: [[u32; 2]; FBPA_COUNT],
            dbe: [[u32; 2]; FBPA_COUNT],
            floorswept_mask: u16,
        }
        impl RegisterIo for MockEcc {
            fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
                if offset >= FBPA_ECC_BASE {
                    let idx = ((offset - FBPA_ECC_BASE) / FBPA_ECC_STRIDE) as usize;
                    let reg = (offset - FBPA_ECC_BASE) % FBPA_ECC_STRIDE;
                    if idx < FBPA_COUNT {
                        if (self.floorswept_mask & (1u16 << idx)) != 0 {
                            return Ok(0xbadf_5040);
                        }
                        return Ok(match reg {
                            0x0478 | 0x047c => 0x0000_0002,
                            0x0480 => self.sbe[idx][0],
                            0x0484 => self.sbe[idx][1],
                            0x0488 => self.dbe[idx][0],
                            0x048c => self.dbe[idx][1],
                            _ => 0,
                        });
                    }
                }
                Ok(0)
            }
            fn write32(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
                Ok(())
            }
        }
        let mut mock_ecc = MockEcc {
            sbe: [[0; 2]; FBPA_COUNT],
            dbe: [[0; 2]; FBPA_COUNT],
            floorswept_mask: 1u16 << 15,
        };
        mock_ecc.sbe[0][0] = 3;
        mock_ecc.sbe[6][0] = 137;
        mock_ecc.sbe[6][1] = 2;
        mock_ecc.sbe[7][0] = 5;
        mock_ecc.dbe[7][1] = 1;
        mock_ecc.sbe[15][0] = 99; // floorswept -> ignored
        let snap = poll_gv100_fbpa_ecc(&mut mock_ecc);
        assert_eq!(snap.valid_partitions, 15);
        assert_eq!(snap.total_sbe, 147);
        assert_eq!(snap.total_dbe, 1);
        assert_eq!(snap.per_fbpa_sbe[0], 3);
        assert_eq!(snap.per_fbpa_sbe[6], 139);
        assert_eq!(snap.per_fbpa_sbe[7], 5);
        assert_eq!(snap.per_fbpa_dbe[7], 1);
        assert_eq!(snap.per_fbpa_sbe[15], 0);
    }

    #[test]
    fn per_bdf_clock_override_parses_full_and_short_bdfs() {
        let spec = "0000:81:00.0=67, 82:00.0=82, 0001:b3:00.0=0, bogus, 81:00.1=74";
        assert_eq!(parse_bdf_clock_override(spec, 0, 0x81, 0, 0), Some(67));
        assert_eq!(parse_bdf_clock_override(spec, 0, 0x82, 0, 0), Some(82));
        assert_eq!(parse_bdf_clock_override(spec, 1, 0xb3, 0, 0), Some(0));
        assert_eq!(parse_bdf_clock_override(spec, 0, 0xb3, 0, 0), None);
        assert_eq!(parse_bdf_clock_override(spec, 0, 0x81, 0, 1), Some(74));
        assert_eq!(parse_bdf_clock_override(spec, 0, 0xc1, 0, 0), None);
        assert_eq!(parse_bdf_clock_override("", 0, 0x81, 0, 0), None);
    }

    struct MockMultiGenHbm {
        boot0: u32,
        profile: &'static HbmArchProfile,
        plm: u32,
        coeff: [u32; 16],
        cfg: [u32; 16],
        writes: usize,
        last_write_reg: u32,
        inject_all_ones_cfg_after_write: bool,
        inject_all_ones_cfg_on_write: Option<usize>,
    }

    impl MockMultiGenHbm {
        fn new(boot0: u32, profile: &'static HbmArchProfile, ndiv: u8, plm: u32) -> Self {
            let c = ((profile.expected_pldiv as u32) << 16)
                | ((ndiv as u32) << 8)
                | (profile.expected_mdiv as u32);
            Self {
                boot0,
                profile,
                plm,
                coeff: [c; 16],
                cfg: [CFG_PLL_LOCK; 16],
                writes: 0,
                last_write_reg: 0,
                inject_all_ones_cfg_after_write: false,
                inject_all_ones_cfg_on_write: None,
            }
        }
    }

    impl RegisterIo for MockMultiGenHbm {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            if is_forbidden_read(offset) {
                panic!("forbidden multicast PRI read at 0x{offset:x}");
            }
            if offset == PMC_BOOT_0 {
                return Ok(self.boot0);
            }
            if self.profile.plm_reg == Some(offset) {
                return Ok(self.plm);
            }
            for &site in self.profile.sites {
                if offset == self.profile.site_cfg(site) {
                    if (self.inject_all_ones_cfg_after_write && self.writes > 0)
                        || self.inject_all_ones_cfg_on_write == Some(self.writes)
                    {
                        return Ok(u32::MAX);
                    }
                    return Ok(self.cfg[site as usize]);
                }
                if offset == self.profile.site_coeff(site) {
                    return Ok(self.coeff[site as usize]);
                }
            }
            Ok(0)
        }

        fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
            self.writes += 1;
            self.last_write_reg = offset;
            if offset == self.profile.coeff_write_reg {
                for &site in self.profile.sites {
                    self.coeff[site as usize] = value;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn profile_selection_matches_gp100_gv100_ga100_and_rejects_others() {
        assert_eq!(
            profile_for_boot0(0x1300_00a1).map(|p| p.arch),
            Some(HbmArch::Gp100)
        );
        assert_eq!(
            profile_for_boot0(0x1400_00a1).map(|p| p.arch),
            Some(HbmArch::Gv100)
        );
        assert_eq!(
            profile_for_boot0(0x1700_00a1).map(|p| p.arch),
            Some(HbmArch::Ga100)
        );
        assert_eq!(profile_for_boot0(0x1320_00a1), None); // GP102 GDDR5X
        assert_eq!(profile_for_boot0(0x1720_00a1), None); // GA102 GDDR6X
        assert_eq!(profile_for_boot0(u32::MAX), None);
    }

    #[test]
    fn gp100_p100_unlock_backoff_and_restore_use_4_sites_and_broadcast_reg() {
        let mut mock = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0);
        let base = survey_hbm_for_profile(&mut mock, &PROFILE_GP100).unwrap();
        assert_eq!(base.ndiv(), 53);
        assert_eq!(base.khz(), 715_500); // 715.5 MHz

        let (mut sess, st) = MultiGenHbmSession::begin(&mut mock, &PROFILE_GP100, 62, |_| {});
        assert!(matches!(st, HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 62));
        assert_eq!(mock.last_write_reg, GP100_HBMPLL_COEFF_BC);
        assert_eq!(sess.active_ndiv, 62);
        assert_eq!(sess.current_khz, 837_000); // 837.0 MHz

        // Backoff steps down ladder 62 -> 58.
        let step = sess.step_down_on_instability(&mut mock, |_| {}).unwrap();
        assert!(matches!(step, HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 58));
        assert_eq!(sess.active_ndiv, 58);

        // Teardown restores exact stock 715.5 MHz (NDIV 53).
        assert!(sess.restore(&mut mock, |_| {}));
        assert_eq!(sess.active_ndiv, 53);
        assert_eq!(sess.current_khz, 715_500);
    }

    #[test]
    fn ga100_rejects_closed_plm_and_unlocks_when_plm_write_l0_open() {
        // Stock GA100 with closed PLM (0xFFFF_FFCF -> bit 4 = 0): zero writes!
        let mut closed =
            MockMultiGenHbm::new(0x1700_00a1, &PROFILE_GA100, GA100_STOCK_NDIV, 0xffff_ffcf);
        assert_eq!(
            check_plm_writable(&mut closed, &PROFILE_GA100),
            HbmPlmStatus::Closed {
                raw_plm: 0xffff_ffcf
            }
        );
        let st = set_hbm_ndiv_for_profile(&mut closed, &PROFILE_GA100, 70, |_| {});
        assert_eq!(st, HbmUnlockStatus::Skipped);
        assert_eq!(closed.writes, 0);

        // Unlocked GA100 (CMP 170HX PLM 0xFFFF_FFDF -> bit 4 = 1): 1728 -> 1890 MHz!
        let mut open =
            MockMultiGenHbm::new(0x1700_00a1, &PROFILE_GA100, GA100_STOCK_NDIV, 0xffff_ffdf);
        let base = survey_hbm_for_profile(&mut open, &PROFILE_GA100).unwrap();
        assert_eq!(base.ndiv(), 64);
        assert_eq!(base.khz(), 1_728_000);

        let (mut sess, st2) = MultiGenHbmSession::begin(&mut open, &PROFILE_GA100, 70, |_| {});
        assert!(matches!(st2, HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 70));
        assert_eq!(open.last_write_reg, HBMPLL_COEFF_MC);
        assert_eq!(sess.current_khz, 1_890_000);

        assert!(sess.restore(&mut open, |_| {}));
        assert_eq!(sess.active_ndiv, 64);
        assert_eq!(sess.current_khz, 1_728_000);
    }

    #[test]
    fn ga100_all_ones_false_lock_distinguishes_verified_and_unverified_rollback() {
        // 1. Transient all-ones on write 1 only -> rollback write 2 verifies -> FailedRolledBack.
        let mut verified =
            MockMultiGenHbm::new(0x1700_00a1, &PROFILE_GA100, GA100_STOCK_NDIV, 0xffff_ffdf);
        verified.inject_all_ones_cfg_on_write = Some(1);
        let st_ok = set_hbm_ndiv_for_profile(&mut verified, &PROFILE_GA100, 72, |_| {});
        assert_eq!(st_ok, HbmUnlockStatus::FailedRolledBack);
        assert_eq!(HbmCoeff(verified.coeff[0]).ndiv(), GA100_STOCK_NDIV);

        // 2. Persistent all-ones across rollback -> FailedUnverified { from }.
        let mut unverified =
            MockMultiGenHbm::new(0x1700_00a1, &PROFILE_GA100, GA100_STOCK_NDIV, 0xffff_ffdf);
        let stock_coeff = HbmCoeff(unverified.coeff[0]);
        unverified.inject_all_ones_cfg_after_write = true;
        let st_unv = set_hbm_ndiv_for_profile(&mut unverified, &PROFILE_GA100, 72, |_| {});
        assert_eq!(
            st_unv,
            HbmUnlockStatus::FailedUnverified { from: stock_coeff }
        );
        // Rollback still attempted writing the stock NDIV back after the failed lock attempt.
        assert_eq!(HbmCoeff(unverified.coeff[0]).ndiv(), GA100_STOCK_NDIV);
    }

    #[test]
    fn multigen_session_disabled_or_skipped_never_writes_pll() {
        // Disabled (`target_ndiv == 0`) on a V100S already above stock NDIV (82 > 65):
        // must survey without enabling backoff or restore writes.
        let mut v100s = MockMultiGenHbm::new(0x1400_00a1, &PROFILE_GV100, 82, 0);
        let (mut sess, st) = MultiGenHbmSession::begin(&mut v100s, &PROFILE_GV100, 0, |_| {});
        assert_eq!(st, HbmUnlockStatus::Skipped);
        assert!(!sess.backoff_enabled);
        assert!(!sess.needs_restore);
        assert_eq!(sess.baseline, None);
        assert!(sess.step_down_on_instability(&mut v100s, |_| {}).is_none());
        assert!(!sess.restore(&mut v100s, |_| {}));
        assert_eq!(v100s.writes, 0);

        // Closed GA100 PLM (`Skipped`) likewise performs zero writes on backoff/restore.
        let mut closed = MockMultiGenHbm::new(0x1700_00a1, &PROFILE_GA100, 70, 0xffff_ffcf);
        let (mut ga_sess, ga_st) =
            MultiGenHbmSession::begin(&mut closed, &PROFILE_GA100, 76, |_| {});
        assert_eq!(ga_st, HbmUnlockStatus::Skipped);
        assert!(!ga_sess.backoff_enabled);
        assert!(ga_sess
            .step_down_on_instability(&mut closed, |_| {})
            .is_none());
        assert!(!ga_sess.restore(&mut closed, |_| {}));
        assert_eq!(closed.writes, 0);
    }

    #[test]
    fn multigen_session_uncertain_backoff_invalidates_state_but_keeps_baseline() {
        let mut mock = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0);
        let stock = HbmCoeff(mock.coeff[0]);
        let (mut sess, st) = MultiGenHbmSession::begin(&mut mock, &PROFILE_GP100, 62, |_| {});
        assert!(matches!(st, HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 62));
        assert_eq!(sess.baseline, Some(stock));

        // Inject persistent bus error once the step-down write occurs so neither
        // the step-down nor its rollback can verify.
        mock.writes = 0;
        mock.inject_all_ones_cfg_after_write = true;
        let step = sess.step_down_on_instability(&mut mock, |_| {}).unwrap();
        assert!(matches!(step, HbmUnlockStatus::FailedUnverified { .. }));
        assert_eq!(sess.state, HbmSessionState::ClockUnknown);
        assert_eq!(sess.current_khz, 0);
        assert_eq!(sess.baseline, Some(stock));
        assert!(sess.needs_restore);

        // Further automatic backoff is inhibited while ClockUnknown.
        let writes_before = mock.writes;
        assert!(sess.step_down_on_instability(&mut mock, |_| {}).is_none());
        assert_eq!(mock.writes, writes_before);

        // Once hardware recovers, teardown restore still recovers the saved factory baseline.
        mock.inject_all_ones_cfg_after_write = false;
        assert!(sess.restore(&mut mock, |_| {}));
        assert_eq!(sess.active_ndiv, GP100_STOCK_NDIV);
        assert_eq!(sess.current_khz, stock.khz());
        assert!(!sess.needs_restore);
    }

    #[test]
    fn hbm_write_tracker_preserves_backoff_when_other_gpu_map_entry_changes() {
        let snap = |map: &str, global: u8, global_gen: u32, map_gen: u32, bus: u8| {
            let entry = parse_bdf_clock_override(map, 0, bus, 0, 0).map(|v| v.min(255) as u8);
            HbmNdivSnapshot {
                ndiv: entry.unwrap_or(global),
                map_entry: entry,
                map_hash: hash_bdf_clock_map_bytes(map.as_bytes()),
                global_gen,
                map_gen,
            }
        };

        // Initial map: GPU A (0x81) = 81, GPU B (0x82) = 82.
        let mut tracker_a = HbmWriteTracker::new(snap("81:00.0=81,82:00.0=82", 0, 0, 1, 0x81));
        let mut tracker_b = HbmWriteTracker::new(snap("81:00.0=81,82:00.0=82", 0, 0, 1, 0x82));

        // Unchanged poll -> neither GPU sees a write.
        assert!(!tracker_a.observe(snap("81:00.0=81,82:00.0=82", 0, 0, 1, 0x81)));
        assert!(!tracker_b.observe(snap("81:00.0=81,82:00.0=82", 0, 0, 1, 0x82)));

        // User edits ONLY GPU B (82 -> 80). GPU A's backed-off clock must NOT reset!
        assert!(!tracker_a.observe(snap("81:00.0=81,82:00.0=80", 0, 0, 2, 0x81)));
        assert!(tracker_b.observe(snap("81:00.0=81,82:00.0=80", 0, 0, 2, 0x82)));

        // User explicitly re-writes the exact same map string (with trailing newline)
        // to re-apply GPU A after backoff -> targets GPU A!
        assert!(tracker_a.observe(snap("81:00.0=81,82:00.0=80\n", 0, 0, 3, 0x81)));
        assert!(tracker_b.observe(snap("81:00.0=81,82:00.0=80\n", 0, 0, 3, 0x82)));

        // Unrelated global v100_hbm_ndiv write does NOT disturb map-governed GPU A.
        assert!(!tracker_a.observe(snap("81:00.0=81,82:00.0=80", 78, 1, 3, 0x81)));

        // Equivalent parsed map rewrites (short vs full domain BDF, whitespace, entry order)
        // MUST be recognized as an explicit re-apply for GPU A.
        assert!(tracker_a.observe(snap("0000:82:00.0=80, 0000:81:00.0=81", 78, 1, 4, 0x81)));
        // Editing another GPU's value still does NOT trigger GPU A.
        assert!(!tracker_a.observe(snap("0000:82:00.0=78, 0000:81:00.0=81", 78, 1, 5, 0x81)));
        // Values above 255 clamp to 255 in the consumer, so 256 and 255 must hash identically
        // and be treated as an explicit re-apply rather than another GPU's edit.
        let mut tracker_hi = HbmWriteTracker::new(snap("81:00.0=256,82:00.0=80", 0, 0, 1, 0x81));
        assert!(tracker_hi.observe(snap("81:00.0=255,82:00.0=80", 0, 0, 2, 0x81)));

        // GPU C (0x83, not in map) IS governed by global v100_hbm_ndiv, and is NOT
        // disturbed by map edits for A/B.
        let mut tracker_c = HbmWriteTracker::new(snap("81:00.0=81,82:00.0=80", 78, 1, 3, 0x83));
        assert!(!tracker_c.observe(snap("81:00.0=82,82:00.0=80", 78, 1, 4, 0x83)));
        assert!(tracker_c.observe(snap("81:00.0=82,82:00.0=80", 78, 2, 4, 0x83)));
    }

    #[test]
    fn multigen_session_already_at_target_saves_first_backoff_baseline() {
        let mut mock = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, 62, 0);
        let coeff_62 = HbmCoeff(mock.coeff[0]);
        let (mut sess, st) = MultiGenHbmSession::begin(&mut mock, &PROFILE_GP100, 62, |_| {});
        assert_eq!(st, HbmUnlockStatus::AlreadyAtOrAbove { current: coeff_62 });
        assert_eq!(sess.baseline, None);
        assert!(!sess.needs_restore);
        assert_eq!(mock.writes, 0);

        // First backoff replaces 62 -> 58 and saves 62 as the restore baseline.
        let step = sess.step_down_on_instability(&mut mock, |_| {}).unwrap();
        assert!(
            matches!(step, HbmUnlockStatus::Unlocked { from, to, .. } if from == coeff_62 && to.ndiv() == 58)
        );
        assert_eq!(sess.baseline, Some(coeff_62));
        assert!(sess.needs_restore);

        // Teardown restores 62.
        assert!(sess.restore(&mut mock, |_| {}));
        assert_eq!(sess.active_ndiv, 62);
        assert_eq!(HbmCoeff(mock.coeff[0]).ndiv(), 62);
    }

    #[test]
    fn multigen_session_survey_failure_without_write_never_schedules_restore() {
        // Custom RegisterIo that succeeds on the first survey in begin() (4 sites),
        // then fails every subsequent CFG read before any write is attempted.
        struct FailAfterFirstSurvey {
            inner: MockMultiGenHbm,
            cfg_reads: usize,
            fail_after: usize,
        }
        impl RegisterIo for FailAfterFirstSurvey {
            fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
                if self
                    .inner
                    .profile
                    .sites
                    .iter()
                    .any(|&s| self.inner.profile.site_cfg(s) == offset)
                {
                    self.cfg_reads += 1;
                    if self.cfg_reads > self.fail_after {
                        return Ok(u32::MAX);
                    }
                }
                self.inner.read32(offset)
            }
            fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
                self.inner.write32(offset, value)
            }
        }

        let mut io = FailAfterFirstSurvey {
            inner: MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0),
            cfg_reads: 0,
            fail_after: 4, // exactly 1 full GP100 survey (4 sites)
        };
        let (mut sess, st) = MultiGenHbmSession::begin(&mut io, &PROFILE_GP100, 62, |_| {});
        assert_eq!(st, HbmUnlockStatus::FailedRolledBack);
        assert_eq!(io.inner.writes, 0);
        assert!(!sess.needs_restore);
        assert_eq!(sess.baseline, None);

        // Even once reads recover, restore() must not write the PLL.
        io.fail_after = usize::MAX;
        assert!(!sess.restore(&mut io, |_| {}));
        assert_eq!(io.inner.writes, 0);
    }

    #[test]
    fn multigen_session_step_down_reads_live_ndiv_and_never_raises_clock() {
        let mut mock = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0);
        let (mut sess, st) = MultiGenHbmSession::begin(&mut mock, &PROFILE_GP100, 62, |_| {});
        assert!(matches!(st, HbmUnlockStatus::Unlocked { to, .. } if to.ndiv() == 62));
        assert_eq!(sess.active_ndiv, 62);

        // Simulate hardware externally dropping to NDIV 55 while cached active_ndiv is still 62.
        let lowered = HbmCoeff(mock.coeff[0]).with_ndiv(55).0;
        mock.coeff.fill(lowered);
        // Step down must read live 55 and target 53 (NOT raise to 58 from cached 62).
        let step = sess.step_down_on_instability(&mut mock, |_| {}).unwrap();
        assert!(
            matches!(step, HbmUnlockStatus::Unlocked { from, to, .. } if from.ndiv() == 55 && to.ndiv() == 53)
        );
        assert_eq!(sess.active_ndiv, 53);
    }

    #[test]
    fn gp100_accepts_independently_captured_mdiv1_coeff_0x00013501_and_rejects_mdiv3() {
        // Independently captured GP100 stock register value: PLDIV=1, NDIV=53 (0x35), MDIV=1.
        let mut mock = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0);
        mock.coeff.fill(0x0001_3501);

        let (mut sess, st) = MultiGenHbmSession::begin(&mut mock, &PROFILE_GP100, 62, |_| {});
        assert!(
            matches!(st, HbmUnlockStatus::Unlocked { from, to, .. } if from.0 == 0x0001_3501 && to.0 == 0x0001_3e01)
        );
        assert_eq!(PROFILE_GP100.coeff_khz(HbmCoeff(0x0001_3501)), 715_500);
        assert_eq!(sess.current_khz, 837_000);
        assert!(sess.restore(&mut mock, |_| {}));
        assert_eq!(mock.coeff[0], 0x0001_3501);
        assert_eq!(sess.current_khz, 715_500);

        // Unsupported MDIV=3 (0x0001_3503) is still safely skipped with zero writes.
        let mut bad = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0);
        bad.coeff.fill(0x0001_3503);
        let st_bad = set_hbm_ndiv_for_profile(&mut bad, &PROFILE_GP100, 62, |_| {});
        assert_eq!(st_bad, HbmUnlockStatus::Skipped);
        assert_eq!(bad.writes, 0);
    }

    #[test]
    fn multigen_session_refreshes_clock_at_lowest_rung_and_clears_baseline_on_restore() {
        // 1. Live drop to lowest rung (53) refreshes active_ndiv/current_khz without writing PLL.
        let mut mock = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, GP100_STOCK_NDIV, 0);
        let (mut sess, _) = MultiGenHbmSession::begin(&mut mock, &PROFILE_GP100, 62, |_| {});
        assert_eq!(sess.active_ndiv, 62);
        let writes_before = mock.writes;
        let at_floor = HbmCoeff(mock.coeff[0]).with_ndiv(53).0;
        mock.coeff.fill(at_floor);
        assert!(sess.step_down_on_instability(&mut mock, |_| {}).is_none());
        assert_eq!(mock.writes, writes_before);
        assert_eq!(sess.active_ndiv, 53);
        assert_eq!(sess.current_khz, 715_500);

        // 2. Successful restore clears baseline so a later backoff captures the new live clock (66).
        let mut mock2 = MockMultiGenHbm::new(0x1300_00a1, &PROFILE_GP100, 62, 0);
        let (mut sess2, _) = MultiGenHbmSession::begin(&mut mock2, &PROFILE_GP100, 62, |_| {});
        assert_eq!(sess2.baseline, None);
        assert!(sess2.step_down_on_instability(&mut mock2, |_| {}).is_some());
        assert_eq!(sess2.active_ndiv, 58);
        assert_eq!(sess2.baseline.map(|c| c.ndiv()), Some(62));
        assert!(sess2.restore(&mut mock2, |_| {}));
        assert_eq!(sess2.baseline, None);
        assert!(!sess2.needs_restore);
        // External shift to NDIV 66 -> next backoff records 66 as baseline, not stale 62.
        let shifted = HbmCoeff(mock2.coeff[0]).with_ndiv(66).0;
        mock2.coeff.fill(shifted);
        assert!(sess2.step_down_on_instability(&mut mock2, |_| {}).is_some());
        assert_eq!(sess2.active_ndiv, 62);
        assert_eq!(sess2.baseline.map(|c| c.ndiv()), Some(66));
        assert!(sess2.restore(&mut mock2, |_| {}));
        assert_eq!(HbmCoeff(mock2.coeff[0]).ndiv(), 66);
    }
}
