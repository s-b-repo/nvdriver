//! GV100 PMU `RM_PMU_UNIT_VOLT` (`0x0e`) Level-3 HS dynamic voltage scaling.
//!
//! All unit IDs, RPC function IDs, super-surface offsets, and packed BOARDOBJGRP layouts
//! are recovered verbatim from proprietary 580.178.04 `nv-kernel.o_binary`:
//! - `RM_PMU_UNIT_VOLT = 0x0e`:
//!   - `BOARDOBJ_GRP_CMD` (`func = 0`, `_nv012207rm` `0x6ab1490`)
//!   - `VOLT_SET_VOLTAGE` (`func = 2`, `_nv060974rm` `0x6b35730`, `rpc_size = 0xd8`)
//!   - `VOLT_LOAD` (`func = 3`, `_nv060702rm` `0x6b46a30`, `rpc_size = 0x10`)
//!   - `VOLT_RAIL_GET_VOLTAGE` (`func = 4`, `_nv060955rm` `0x6b3b340`, `rpc_size = 0x18`)
//!   - `VOLT_SANITY_CHECK` (`func = 5`, `_nv060973rm` `0x6b35870`, `rpc_size = 0xd8`)
//! - Super-surface `CMD_SET` regions (GV100 `0x20_7a00`):
//!   - `VOLT_DEVICE` (`classId = 0x13`, `_nv060941rm` `0x6b3fb50`): `off=0x1e4b50, hdr=0x10, entry=0x40, fb=0x810`
//!   - `VOLT_RAIL` (`classId = 0x12`, `_nv060968rm` `0x6b3a6b0`): `off=0x1e5770, hdr=0x20, entry=0x50, fb=0xa20`
//!   - `VOLT_POLICY` (`classId = 0x14`, `_nv060945rm` `0x6b43c20`): `off=0x1e5360, hdr=0x10, entry=0x20, fb=0x410`
//! - Upload order (`_nv060700rm` `0x6b464a0` -> `_nv060702rm` `0x6b46a30`):
//!   1. `VOLT_DEVICE` (`classId = 0x13`)
//!   2. `VOLT_RAIL` (`classId = 0x12`)
//!   3. `VOLT_POLICY` (`classId = 0x14`)
//!   4. `VOLT_LOAD` (`unit = 0x0e, func = 3`)
use crate::gpu::pmu_pmgr::write_boardobjgrp_e32_header;

/// `RM_PMU_UNIT_VOLT` (`0x0e`).
pub const UNIT_VOLT: u8 = 0x0e;
pub const FUNC_BOARDOBJ_GRP_CMD: u8 = 0x00;
pub const FUNC_VOLT_SET_VOLTAGE: u8 = 0x02;
pub const FUNC_VOLT_LOAD: u8 = 0x03;
pub const FUNC_VOLT_RAIL_GET_VOLTAGE: u8 = 0x04;
pub const FUNC_VOLT_SANITY_CHECK: u8 = 0x05;

/// BOARDOBJGRP class IDs for `RM_PMU_UNIT_VOLT`.
pub const CLASS_VOLT_RAIL: u8 = 0x12;
pub const CLASS_VOLT_DEVICE: u8 = 0x13;
pub const CLASS_VOLT_POLICY: u8 = 0x14;

/// GV100 super-surface offsets & sizes (`CMD_SET`).
pub const SS_OFF_VOLT_DEVICE_SET: u32 = 0x001e_4b50;
pub const SS_SIZE_VOLT_DEVICE_SET: u32 = 0x0810;
pub const VOLT_DEVICE_HDR_BYTES: usize = 0x10;
pub const VOLT_DEVICE_ENTRY_BYTES: usize = 0x40;

pub const SS_OFF_VOLT_POLICY_SET: u32 = 0x001e_5360;
pub const SS_SIZE_VOLT_POLICY_SET: u32 = 0x0410;
pub const VOLT_POLICY_HDR_BYTES: usize = 0x10;
pub const VOLT_POLICY_ENTRY_BYTES: usize = 0x20;

pub const SS_OFF_VOLT_RAIL_SET: u32 = 0x001e_5770;
pub const SS_SIZE_VOLT_RAIL_SET: u32 = 0x0a20;
pub const VOLT_RAIL_HDR_BYTES: usize = 0x20;
pub const VOLT_RAIL_ENTRY_BYTES: usize = 0x50;

/// Exact RPC buffer sizes from 580.178.04.
pub const RPC_SIZE_BOARDOBJGRP_CMD: usize = 0x14;
pub const RPC_SIZE_VOLT_LOAD: usize = 0x10;
pub const RPC_SIZE_VOLT_RAIL_GET_VOLTAGE: usize = 0x18;
pub const RPC_SIZE_VOLT_SET_VOLTAGE: usize = 0xd8;

/// Strict silicon voltage safety limits (microvolts) for Tesla V100 (GV100).
pub const MIN_SAFE_VOLT_UV: u32 = 800_000; // 0.80 V
pub const BOOT_VOLT_UV: u32 = 830_000; // 0.83 V (VBIOS VID0_PWM_1 = 0x43)
pub const MAX_SAFE_VOLT_UV: u32 = 1_050_000; // 1.05 V hard compile-time ceiling
pub const MAX_VOLT_STEP_UV: u32 = 25_000; // 25 mV max step per RPC

/// `NV2080_CTRL_VOLT_VOLT_POLICY_CLIENT_PERF_CORE_VF_SEQ` (`0x01`).
pub const VOLT_CLIENT_PERF_CORE_VF_SEQ: u8 = 0x01;

/// Hard-clamps any requested microvolt target to `[MIN_SAFE_VOLT_UV, MAX_SAFE_VOLT_UV]`.
#[inline]
pub const fn clamp_safe_volt_uv(uv: u32) -> u32 {
    if uv < MIN_SAFE_VOLT_UV {
        MIN_SAFE_VOLT_UV
    } else if uv > MAX_SAFE_VOLT_UV {
        MAX_SAFE_VOLT_UV
    } else {
        uv
    }
}

/// Calibrated GV100 (Tesla V100-SXM2) target LOGIC rail voltage (uV) for a given GPC NDIV.
///
/// - `NDIV <= 172 (1290.0 MHz)` -> `830_000 uV` (0.83 V, verified stable on all 8/8 bins)
/// - `NDIV  = 190 (1425.0 MHz)` -> `950_000 uV` (0.95 V, v0.2.0 default sweet spot)
/// - `NDIV  = 204 (1530.0 MHz)` -> `1_015_000 uV` (1.015 V, V100-SXM2 factory peak boost)
#[inline]
pub const fn target_volt_uv_for_ndiv(ndiv: u16) -> u32 {
    if ndiv <= 172 {
        return BOOT_VOLT_UV;
    }
    if ndiv >= 204 {
        return 1_015_000;
    }
    // Linear ramp from (172 -> 830 mV) to (190 -> 950 mV) to (204 -> 1015 mV).
    let uv = if ndiv <= 190 {
        let d = (ndiv - 172) as u32;
        BOOT_VOLT_UV + (d * 120_000) / 18
    } else {
        let d = (ndiv - 190) as u32;
        950_000 + (d * 65_000) / 14
    };
    // Round to 5,000 uV (5 mV) PWM step resolution matching VBIOS P[20].
    let rounded = ((uv + 2_500) / 5_000) * 5_000;
    clamp_safe_volt_uv(rounded)
}

/// Computes the next safe voltage step from `current_uv` toward `target_uv` (`<= 25 mV` delta).
#[inline]
pub const fn next_volt_step_uv(current_uv: u32, target_uv: u32) -> u32 {
    let clamped_target = clamp_safe_volt_uv(target_uv);
    if current_uv < clamped_target {
        let next = current_uv.saturating_add(MAX_VOLT_STEP_UV);
        if next > clamped_target {
            clamped_target
        } else {
            next
        }
    } else if current_uv > clamped_target {
        let next = current_uv.saturating_sub(MAX_VOLT_STEP_UV);
        if next < clamped_target {
            clamped_target
        } else {
            next
        }
    } else {
        clamped_target
    }
}

/// Parsed VBIOS `BIT 'P'` `P[20]` `VOLT_DEVICE` entry (v1.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VbiosVoltDevice {
    pub index: u8,
    pub dev_type: u8,
    pub pwm_period_raw: u32,
    pub volt_step_uv: u32,
    pub min_uv: u32,
    pub max_uv: u32,
}

/// Parses active `VOLT_DEVICE` entries from VBIOS `BIT 'P'` `P[20]` (v1.0, `esz = 28`).
pub fn parse_vbios_volt_devices(table: &[u8], out: &mut [VbiosVoltDevice; 4]) -> usize {
    if table.len() < 4 || (table[0] & 0xf0) != 0x10 {
        return 0;
    }
    let hsz = usize::from(table[1]);
    let esz = usize::from(table[2]);
    let ecnt = usize::from(table[3]);
    if esz < 24 || hsz > table.len() {
        return 0;
    }
    let mut n = 0usize;
    for idx in 0..ecnt.min(32) {
        let Some(off) = idx.checked_mul(esz).and_then(|d| hsz.checked_add(d)) else {
            break;
        };
        let Some(end) = off.checked_add(esz) else {
            break;
        };
        let Some(e) = table.get(off..end) else {
            break;
        };
        let dev_type = e[0];
        if dev_type == 0 || dev_type == 0xff {
            continue;
        }
        if n >= out.len() {
            break;
        }
        // On GV100 P[20] (28-byte entry): step_uv is at +24..+26 (`0x1388` = 5,000 uV).
        let step_uv = if esz >= 26 {
            u32::from(u16::from_le_bytes([e[24], e[25]]))
        } else {
            5_000
        };
        out[n] = VbiosVoltDevice {
            index: idx as u8,
            dev_type,
            pwm_period_raw: 0x00a0,
            volt_step_uv: if step_uv == 0 { 5_000 } else { step_uv },
            min_uv: MIN_SAFE_VOLT_UV,
            max_uv: MAX_SAFE_VOLT_UV,
        };
        n += 1;
    }
    n
}

/// Serializes the minimal GV100 `VOLT_DEVICE` BOARDOBJGRP header (`0x10` bytes) for PWM VID0.
pub fn write_volt_device_grp_hdr(buf: &mut [u8; VOLT_DEVICE_HDR_BYTES], obj_mask: u32) {
    let zero = core::hint::black_box(0u8);
    for b in buf.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    let slots = (32 - obj_mask.leading_zeros()) as u8;
    write_boardobjgrp_e32_header(buf, CLASS_VOLT_DEVICE, slots, obj_mask);
}

/// Serializes GV100 `RM_PMU_VOLT_VOLT_DEVICE_PWM_BOARDOBJ_SET` (`0x40` bytes,
/// `_nv060673rm` + `_nv016574rm` + VBIOS `BIT 'P'` `P[27][0]`).
pub fn write_volt_device_pwm_entry(
    buf: &mut [u8; VOLT_DEVICE_ENTRY_BYTES],
    raw_period: u32,
    volt_base_uv: i32,
    volt_offset_scale_uv: i32,
) {
    let zero = core::hint::black_box(0u8);
    for b in buf.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    buf[0x00] = 0x03; // super.type = VOLT_DEVICE_TYPE_PWM
    buf[0x01] = 0x03; // type = VOLT_DEVICE_TYPE_PWM
    buf[0x02] = 0x01; // voltDomain = LOGIC
    buf[0x03] = 0xff; // i2cDevIdx = INVALID
    buf[0x04] = 0x01; // operationType = DEFAULT
    let min_b = 300_000u32.to_le_bytes();
    let max_b = 1_300_000u32.to_le_bytes();
    let dly_b = 128u32.to_le_bytes();
    let base_b = volt_base_uv.to_le_bytes();
    let scale_b = volt_offset_scale_uv.to_le_bytes();
    let per_b = raw_period.to_le_bytes();
    let inv_b = 0xffff_ffffu32.to_le_bytes();
    for j in 0..4 {
        buf[0x08 + j] = core::hint::black_box(min_b[j]);
        buf[0x0c + j] = core::hint::black_box(max_b[j]);
        buf[0x10 + j] = core::hint::black_box(dly_b[j]);
        buf[0x14 + j] = core::hint::black_box(base_b[j]);
        buf[0x18 + j] = core::hint::black_box(scale_b[j]);
        buf[0x20 + j] = core::hint::black_box(per_b[j]);
        buf[0x28 + j] = core::hint::black_box(inv_b[j]);
    }
    buf[0x1c] = 0x04; // source = RM_PMU_PMGR_PWM_SOURCE_THERM_VID_PWM_0
    buf[0x24] = 0xff; // gpioPin = INVALID
    buf[0x30] = 0x00; // bTrigger / hiOffset
}

/// Serializes the GV100 `VOLT_RAIL` BOARDOBJGRP header (`0x20` bytes, `_nv060777rm` `0x6b3c750`).
pub fn write_volt_rail_grp_hdr(
    buf: &mut [u8; VOLT_RAIL_HDR_BYTES],
    obj_mask: u32,
    volt_domain_hal: u8,
) {
    let zero = core::hint::black_box(0u8);
    for b in buf.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    let slots = (32 - obj_mask.leading_zeros()) as u8;
    write_boardobjgrp_e32_header(buf, CLASS_VOLT_RAIL, slots, obj_mask);
    buf[0x0c] = volt_domain_hal;
    let m = obj_mask.to_le_bytes();
    for j in 0..4 {
        buf[0x10 + j] = core::hint::black_box(m[j]);
    }
}

/// Serializes GV100 `RM_PMU_VOLT_VOLT_RAIL_BOARDOBJ_SET` (`0x50` bytes,
/// `_nv060766rm` + `_nv060764rm`) for rail 0 (`LOGIC`).
pub fn write_volt_rail_logic_entry(buf: &mut [u8; VOLT_RAIL_ENTRY_BYTES], boot_uv: u32) {
    let zero = core::hint::black_box(0u8);
    for b in buf.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    buf[0x00] = 0x01; // super.type = VOLT_RAIL_3X
    let boot_b = boot_uv.to_le_bytes();
    let mask_b = 1u32.to_le_bytes();
    for j in 0..4 {
        buf[0x04 + j] = core::hint::black_box(boot_b[j]);
        buf[0x1c + j] = core::hint::black_box(mask_b[j]);
        buf[0x28 + j] = core::hint::black_box(boot_b[j]);
    }
    // Unused VFE / PWR equation indices = 0xffff / 0xff (INVALID).
    for off in [0x08usize, 0x0a, 0x0c, 0x12, 0x14, 0x18, 0x40] {
        buf[off] = 0xff;
        buf[off + 1] = 0xff;
    }
    buf[0x0e] = 0x00; // voltDevIdxDefault = 0
    buf[0x0f] = 0xff; // voltDevIdxIpcVmin = INVALID
    buf[0x10] = 0x00; // voltDevIdxBoot = 0
    buf[0x16] = 0xff; // pwrEquIdx = INVALID
    buf[0x1a] = 0xff; // leakagePwrEquIdx = INVALID
    buf[0x32] = 0x01; // voltDomain = LOGIC
    buf[0x33] = 0x00; // voltDevIdx = 0
    buf[0x42] = 0xff; // unused
}

/// Serializes the GV100 `VOLT_POLICY` BOARDOBJGRP header (`0x10` bytes, `_nv016606rm`).
pub fn write_volt_policy_grp_hdr(
    buf: &mut [u8; VOLT_POLICY_HDR_BYTES],
    obj_mask: u32,
    perf_core_vf_seq_policy_idx: u8,
) {
    let zero = core::hint::black_box(0u8);
    for b in buf.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    let slots = (32 - obj_mask.leading_zeros()) as u8;
    write_boardobjgrp_e32_header(buf, CLASS_VOLT_POLICY, slots, obj_mask);
    buf[0x0c] = perf_core_vf_seq_policy_idx;
}

/// Serializes GV100 `RM_PMU_VOLT_VOLT_POLICY_SINGLE_RAIL_BOARDOBJ_SET` (`0x20` bytes,
/// `_nv060720rm` + `_nv060718rm`).
pub fn write_volt_policy_single_rail_entry(buf: &mut [u8; VOLT_POLICY_ENTRY_BYTES], rail_idx: u8) {
    let zero = core::hint::black_box(0u8);
    for b in buf.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    buf[0x00] = 0x01; // super.type = VOLT_POLICY_TYPE_SINGLE_RAIL
    buf[0x01] = 0x01; // type = VOLT_POLICY_TYPE_SINGLE_RAIL
    buf[0x04] = rail_idx;
}

/// Builds a `RM_PMU_UNIT_VOLT` `BOARDOBJ_GRP_CMD` RPC (`_nv012207rm`, `0x14` bytes).
pub fn build_volt_boardobjgrp_set_rpc(class_id: u8) -> [u8; RPC_SIZE_BOARDOBJGRP_CMD] {
    let mut rpc = [0u8; RPC_SIZE_BOARDOBJGRP_CMD];
    rpc[0] = 0x00;
    rpc[1] = UNIT_VOLT;
    rpc[2] = FUNC_BOARDOBJ_GRP_CMD;
    rpc[0x10] = class_id;
    rpc[0x11] = 0x00; // bCopyOut = false (CMD_SET)
    rpc
}

/// Builds a `RM_PMU_RPC_ID_VOLT_LOAD` RPC (`_nv060702rm` `0x6b46a30`, `0x10` bytes).
pub fn build_volt_load_rpc() -> [u8; RPC_SIZE_VOLT_LOAD] {
    let mut rpc = [0u8; RPC_SIZE_VOLT_LOAD];
    rpc[0] = 0x00;
    rpc[1] = UNIT_VOLT;
    rpc[2] = FUNC_VOLT_LOAD;
    rpc
}

/// Builds a `RM_PMU_RPC_ID_VOLT_VOLT_RAIL_GET_VOLTAGE` RPC (`_nv060955rm` `0x6b3b340`, `0x18` bytes).
pub fn build_volt_rail_get_voltage_rpc(rail_idx: u8) -> [u8; RPC_SIZE_VOLT_RAIL_GET_VOLTAGE] {
    let mut rpc = [0u8; RPC_SIZE_VOLT_RAIL_GET_VOLTAGE];
    rpc[0] = 0x00;
    rpc[1] = UNIT_VOLT;
    rpc[2] = FUNC_VOLT_RAIL_GET_VOLTAGE;
    rpc[0x14] = rail_idx;
    rpc
}

/// Extracts `voltageuV` from a completed `VOLT_RAIL_GET_VOLTAGE` RPC reply (`+0x10`).
pub fn parse_volt_rail_get_voltage_reply(rpc: &[u8; RPC_SIZE_VOLT_RAIL_GET_VOLTAGE]) -> u32 {
    u32::from_le_bytes([rpc[0x10], rpc[0x11], rpc[0x12], rpc[0x13]])
}

/// Initializes a `RM_PMU_RPC_ID_VOLT_VOLT_SET_VOLTAGE` RPC (`_nv060974rm` `0x6b35730`, `0xd8` bytes)
/// targeting a single rail (`rail_idx = 0` for `LOGIC`) with strict safety clamping.
pub fn init_volt_set_voltage_rpc(
    rpc: &mut [u8; RPC_SIZE_VOLT_SET_VOLTAGE],
    client_id: u8,
    rail_idx: u8,
    target_uv: u32,
) {
    let zero = core::hint::black_box(0u8);
    for b in rpc.iter_mut() {
        *b = core::hint::black_box(zero);
    }
    let clamped_uv = clamp_safe_volt_uv(target_uv);
    let uv = clamped_uv.to_le_bytes();
    rpc[1] = UNIT_VOLT;
    rpc[2] = FUNC_VOLT_SET_VOLTAGE;
    rpc[0x10] = client_id;
    rpc[0x14] = 1;
    rpc[0x18] = rail_idx;
    for j in 0..4 {
        rpc[0x1c + j] = core::hint::black_box(uv[j]);
        rpc[0x20 + j] = core::hint::black_box(uv[j]);
    }
}

/// VBIOS `BIT 'P'` (`0x50`) Performance Table pointers parsed from a GPU's VBIOS ROM
/// (`_nv060700rm` / `_nv016598rm`, `GPU_PREREQ` 6/7 V/F init).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BitPerfTables {
    pub pstate_ptr: u32,
    pub vfe_var_ptr: u32,
    pub vfe_equ_ptr: u32,
    pub volt_rail_ptr: u32,
    pub volt_device_ptr: u32,
    pub volt_policy_ptr: u32,
    pub clk_domain_ptr: u32,
    pub clk_prog_ptr: u32,
    pub clk_vf_point_ptr: u32,
}

impl BitPerfTables {
    /// Parses a VBIOS `BIT 'P'` (`0x50`) token payload (v2, >= 0x64 bytes) to extract
    /// the ROM offsets of the VOLT, VFE, and CLK BOARDOBJGRP tables.
    pub fn parse_bit_p_token(token: &[u8]) -> Option<Self> {
        if token.len() < 0x5c {
            return None;
        }
        let rd32 = |off: usize| -> u32 {
            if off + 4 <= token.len() {
                u32::from_le_bytes([token[off], token[off + 1], token[off + 2], token[off + 3]])
            } else {
                0
            }
        };
        Some(Self {
            pstate_ptr: rd32(0x00),
            vfe_var_ptr: rd32(0x40),
            vfe_equ_ptr: rd32(0x44),
            volt_rail_ptr: rd32(0x4c),
            volt_device_ptr: rd32(0x50),
            volt_policy_ptr: rd32(0x54),
            clk_domain_ptr: rd32(0x28),
            clk_prog_ptr: rd32(0x2c),
            clk_vf_point_ptr: rd32(0x30),
        })
    }
}

/// Ordered PMU `BOARDOBJGRP` + `LOAD` RPC initialization steps matching 580.178.04
/// `_nv060700rm` & `_nv016598rm` (`GPU_PREREQ` 6/7) for safe all-bin GV100 V/F boost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VfInitStep {
    pub unit_id: u8,
    pub func_id: u8,
    pub class_id: u8,
}

/// Exact 580.178.04 PMU V/F BOARDOBJGRP + LOAD sequence (`VFE -> THERM -> VOLT -> CLK -> PERF`).
pub const GV100_VF_INIT_SEQUENCE: [VfInitStep; 10] = [
    VfInitStep {
        unit_id: 0x0b,
        func_id: 0x00,
        class_id: 0x01,
    }, // PERF VFE_VAR
    VfInitStep {
        unit_id: 0x0b,
        func_id: 0x00,
        class_id: 0x02,
    }, // PERF VFE_EQU
    VfInitStep {
        unit_id: 0x08,
        func_id: 0x00,
        class_id: 0x01,
    }, // THERM_DEVICE
    VfInitStep {
        unit_id: UNIT_VOLT,
        func_id: FUNC_BOARDOBJ_GRP_CMD,
        class_id: CLASS_VOLT_DEVICE,
    },
    VfInitStep {
        unit_id: UNIT_VOLT,
        func_id: FUNC_BOARDOBJ_GRP_CMD,
        class_id: CLASS_VOLT_RAIL,
    },
    VfInitStep {
        unit_id: UNIT_VOLT,
        func_id: FUNC_BOARDOBJ_GRP_CMD,
        class_id: CLASS_VOLT_POLICY,
    },
    VfInitStep {
        unit_id: UNIT_VOLT,
        func_id: FUNC_VOLT_LOAD,
        class_id: 0,
    },
    VfInitStep {
        unit_id: 0x0c,
        func_id: 0x00,
        class_id: 0x01,
    }, // CLK_DOMAIN
    VfInitStep {
        unit_id: 0x0c,
        func_id: 0x00,
        class_id: 0x02,
    }, // CLK_PROG
    VfInitStep {
        unit_id: 0x0c,
        func_id: 0x00,
        class_id: 0x03,
    }, // CLK_VF_POINT
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voltage_clamps_and_vf_curve_are_safe() {
        assert_eq!(clamp_safe_volt_uv(500_000), MIN_SAFE_VOLT_UV);
        assert_eq!(clamp_safe_volt_uv(1_500_000), MAX_SAFE_VOLT_UV);
        assert_eq!(target_volt_uv_for_ndiv(172), 830_000);
        assert_eq!(target_volt_uv_for_ndiv(190), 950_000);
        assert_eq!(target_volt_uv_for_ndiv(204), 1_015_000);
        assert!(target_volt_uv_for_ndiv(250) <= MAX_SAFE_VOLT_UV);
    }

    #[test]
    fn voltage_stepping_respects_25mv_cap() {
        let mut cur = 830_000;
        let target = 950_000;
        let mut steps = 0;
        while cur != target {
            let next = next_volt_step_uv(cur, target);
            assert!(next - cur <= MAX_VOLT_STEP_UV);
            cur = next;
            steps += 1;
        }
        assert_eq!(steps, 5); // 830 -> 855 -> 880 -> 905 -> 930 -> 950
    }

    #[test]
    fn parses_live_v100_sxm2_volt_device_fixture() {
        // Exact header + 2 active entries from 0000:1a:00.0 PROM 0x348a8 (BIT P[20]).
        let mut tbl = [0u8; 10 + 4 * 28];
        tbl[..10].copy_from_slice(&[0x10, 0x0a, 0x1c, 0x04, 0xff, 0xff, 0x01, 0xe0, 0x01, 0x00]);
        let e0 = 10;
        tbl[e0] = 0x01;
        tbl[e0 + 24..e0 + 26].copy_from_slice(&5_000u16.to_le_bytes());
        let e1 = 10 + 28;
        tbl[e1] = 0x01;
        tbl[e1 + 24..e1 + 26].copy_from_slice(&5_000u16.to_le_bytes());

        let mut out = [VbiosVoltDevice {
            index: 0,
            dev_type: 0,
            pwm_period_raw: 0,
            volt_step_uv: 0,
            min_uv: 0,
            max_uv: 0,
        }; 4];
        let n = parse_vbios_volt_devices(&tbl, &mut out);
        assert_eq!(n, 2);
        assert_eq!(out[0].volt_step_uv, 5_000);
        assert_eq!(out[1].index, 1);
    }

    #[test]
    fn parses_active_volt_devices_past_disabled_leading_slots() {
        // 8 slots: slots 0..4 disabled (0x00/0xff), slots 4 and 6 active.
        let mut tbl = [0u8; 10 + 8 * 28];
        tbl[..10].copy_from_slice(&[0x10, 0x0a, 0x1c, 0x08, 0xff, 0xff, 0x01, 0xe0, 0x01, 0x00]);
        for i in 0..4 {
            tbl[10 + i * 28] = if i % 2 == 0 { 0x00 } else { 0xff };
        }
        let e4 = 10 + 4 * 28;
        tbl[e4] = 0x03;
        tbl[e4 + 24..e4 + 26].copy_from_slice(&6_250u16.to_le_bytes());
        let e6 = 10 + 6 * 28;
        tbl[e6] = 0x01;
        tbl[e6 + 24..e6 + 26].copy_from_slice(&5_000u16.to_le_bytes());

        let mut out = [VbiosVoltDevice {
            index: 0,
            dev_type: 0,
            pwm_period_raw: 0,
            volt_step_uv: 0,
            min_uv: 0,
            max_uv: 0,
        }; 4];
        let n = parse_vbios_volt_devices(&tbl, &mut out);
        assert_eq!(n, 2);
        assert_eq!(out[0].index, 4);
        assert_eq!(out[0].dev_type, 0x03);
        assert_eq!(out[0].volt_step_uv, 6_250);
        assert_eq!(out[1].index, 6);
        assert_eq!(out[1].dev_type, 0x01);
    }

    #[test]
    fn volt_set_voltage_rpc_matches_580_178_04_layout() {
        let mut rpc = [0u8; RPC_SIZE_VOLT_SET_VOLTAGE];
        init_volt_set_voltage_rpc(&mut rpc, VOLT_CLIENT_PERF_CORE_VF_SEQ, 0, 950_000);
        assert_eq!(rpc[1], UNIT_VOLT);
        assert_eq!(rpc[2], FUNC_VOLT_SET_VOLTAGE);
        assert_eq!(rpc[0x10], VOLT_CLIENT_PERF_CORE_VF_SEQ);
        assert_eq!(crate::le::u32(&rpc, 0x14), 1);
        assert_eq!(rpc[0x18], 0);
        assert_eq!(crate::le::u32(&rpc, 0x1c), 950_000);
        // Verify overvolt request is hard-clamped to 1.05 V.
        init_volt_set_voltage_rpc(&mut rpc, VOLT_CLIENT_PERF_CORE_VF_SEQ, 0, 1_400_000);
        assert_eq!(crate::le::u32(&rpc, 0x1c), MAX_SAFE_VOLT_UV);
    }

    #[test]
    fn bit_p_perf_table_parser_and_vf_init_sequence_match_580_rea() {
        let mut token = [0u8; 0x64];
        token[0x28..0x2c].copy_from_slice(&0x1000u32.to_le_bytes());
        token[0x40..0x44].copy_from_slice(&0x2000u32.to_le_bytes());
        token[0x4c..0x50].copy_from_slice(&0x3000u32.to_le_bytes());
        token[0x50..0x54].copy_from_slice(&0x3100u32.to_le_bytes());
        token[0x54..0x58].copy_from_slice(&0x3200u32.to_le_bytes());
        let parsed = BitPerfTables::parse_bit_p_token(&token).unwrap();
        assert_eq!(parsed.clk_domain_ptr, 0x1000);
        assert_eq!(parsed.vfe_var_ptr, 0x2000);
        assert_eq!(parsed.volt_rail_ptr, 0x3000);
        assert_eq!(parsed.volt_device_ptr, 0x3100);
        assert_eq!(parsed.volt_policy_ptr, 0x3200);
        assert_eq!(GV100_VF_INIT_SEQUENCE.len(), 10);
        assert_eq!(GV100_VF_INIT_SEQUENCE[6].func_id, FUNC_VOLT_LOAD);
    }
}
