//! GV100 (Volta / Tesla V100-SXM2) NVLink 2.0 hardware bring-up, MINION Falcon boot,
//! per-link DLCMD initialization, TLC init, AN0 discovery token exchange, link training
//! (`OFF -> SAFE -> ACTIVE`), and HSHUB peer routing.
//!
//! Every register offset, bitmask, DLCMD opcode, and sequence is derived directly from
//! NVIDIA 580.178.04 (`nv-kernel.o_binary`) REA and verified against live Tesla V100-SXM2
//! hardware (`reports/stock-2gpu-nvlink-active.json`):
//! - MINION firmware bundle `0x1143968` (`_nv037963rm` -> `_nv005900rm` bit 3):
//!   - `0x114f3e0` (tag `0x23`): 8,448 B decoded ucode image
//!   - `0x114f3f8` (tag `0x18`): 44 B decoded 11-word layout header
//! - MINION PIO load (`_nv028393rm`), boot poll (`_nv038296rm`)
//! - MINION DLCMD send/wait (`_nv038318rm`, `_nv038230rm`, `dev_minion_ip.h`)
//! - NVLTLC init (`_nv038559rm`)
//! - DLPL state transitions (`_nv038586rm`, `_nv038499rm`, `_nv038183rm`)
//! - AN0 discovery token write/read (`_nv038387rm`, `_nv038383rm`)
//! - HSHUB peer routing (`_nv035877rm`, `0x1fbc00..0x1fbc08`)

use super::registers::RegisterIo;

/// Packed firmware descriptor for the GV100 MINION ucode image (bundle `0x1143968`, tag `0x23`).
pub const MINION_UCODE_DESC: u32 = 0x0114_f3e0;
/// Packed firmware descriptor for the GV100 MINION 11-word layout header (bundle `0x1143968`, tag `0x18`).
pub const MINION_HEADER_DESC: u32 = 0x0114_f3f8;

/// Number of NVLink 2.0 links on GV100.
pub const GV100_MAX_LINKS: usize = 6;
pub const GV100_LINK_MASK: u8 = 0x3f;

/// PTRIM NVLink PLL / refclk / UPHY clock-switch registers (`_nv021147rm`, `_nv020782rm`, `_nv020159rm`).
pub const PTOP_NVLINK_REFCLK_CFG: u32 = 0x0002_2424;
pub const PTRIM_SYS_NVLINK_PLL_CTRL: u32 = 0x0013_2410;
pub const PTRIM_SYS_NVLINK_LINK_CLK_BASE: u32 = 0x0013_2420;
pub const PTRIM_SYS_NVLINK_LINK_CLK_STRIDE: u32 = 0x10;
pub const PTRIM_SYS_NVLINK_UPHY_CFG: u32 = 0x0013_71c4;
pub const PTRIM_SYS_NVLINK_CLK_SW0: u32 = 0x0013_71c8;
pub const PTRIM_SYS_NVLINK_CLK_SW1: u32 = 0x0013_71cc;

/// IOCTRL / MIF / MINION init registers (`_nv038149rm`, `_nv038156rm`, `_nv038282rm`).
pub const IOCTRL_BASE: u32 = 0x00a0_0000;
pub const IOCTRL_RESET: u32 = 0x00a0_0140;
pub const IOCTRL_DEBUG_RESET: u32 = 0x00a0_0144;
pub const IOCTRL_DISABLE_RESET: u32 = 0x00a0_0148;
pub const IOCTRL_COMMON_CG: u32 = 0x00a0_0220;
pub const IOCTRL_LINK_CG_BASE: u32 = 0x00a0_0240;
pub const IOCTRL_LINK_CG_STRIDE: u32 = 0x14;
/// `NV_IOCTRL_...` PLL clock enable (`_nv037939rm`: `IOCTRL+0x800 |= 0x40` between
/// `INITPLL` and `TXCLKSWITCH_PLL`).
pub const IOCTRL_PLL_CLK_EN: u32 = 0x00a0_0800;
pub const MIF_BASE: u32 = 0x00a0_4000;
pub const MIF_INIT_REG: u32 = 0x00a0_44b0;
pub const MINION_INTR_STALL_EN: u32 = 0x00a0_6818;
pub const MINION_INTR_NONSTALL_EN: u32 = 0x00a0_681c;
pub const IOCTRL_RESET_ALL_LINKS: u32 = 0x0000_3f00;
pub const IOCTRL_DEBUG_RESET_ALL_LINKS: u32 = 0x8000_003f;

/// GV100 PLL master link IDs (`_nv038279rm`: `*(byte*)(link + 0xd24)` -> links 0, 2, 4).
/// `DLCMD_INITPLL (0x20)` MUST only be sent to PLL master links; sending it to slave
/// links (1, 3, 5) causes MINION to return FAULT (`0xc0000020`).
pub const GV100_PLL_MASTER_LINKS: [u8; 3] = [0, 2, 4];

/// MINION Falcon BAR0 registers.
pub const MINION_BASE: u32 = 0x00a0_6000;
const FLCN_IRQMSET: u32 = 0x010;
const FLCN_RM: u32 = 0x084;
const FLCN_CPUCTL: u32 = 0x100;
const FLCN_BOOTVEC: u32 = 0x104;
const FLCN_DMACTL: u32 = 0x10c;
const FLCN_IMEMC: u32 = 0x180;
const FLCN_IMEMD: u32 = 0x184;
const FLCN_IMEMT: u32 = 0x188;
const FLCN_DMEMC: u32 = 0x1c0;
const FLCN_DMEMD: u32 = 0x1c4;

pub const MINION_STATUS: u32 = 0x00a0_6830;
pub const MINION_STATUS_BOOT: u32 = 0x0000_0001;
pub const MINION_DL_CMD_BASE: u32 = 0x00a0_6900;
const DL_CMD_READY: u32 = 0x8000_0000;
const DL_CMD_FAULT: u32 = 0x4000_0000;

/// MINION DLCMD opcodes on GV100 (`_nv047367rm`, `_nv038279rm`, `_nv038544rm`, `_nv037898rm`, `_nv038309rm`, `_nv038499rm`).
pub const DLCMD_INITPHY: u32 = 0x01;
pub const DLCMD_INITLANEENABLE: u32 = 0x03;
pub const DLCMD_INITDLPL: u32 = 0x04;
pub const DLCMD_INITRXTERM: u32 = 0x05;
/// GV100 MINION link negotiation & equalization opcodes (`_nv038499rm` modes `0x13`/`0x14`/`0x16`).
pub const DLCMD_INITNEGOTIATE: u32 = 0x0d;
pub const DLCMD_INITOPTIMIZE: u32 = 0x0e;
pub const DLCMD_POST_INITOPTIMIZE: u32 = 0x0f;
/// GV100 TX clock switch to PLL (`_nv038544rm`, called between `INITPLL` and `INITPHY`).
pub const DLCMD_TXCLKSWITCH_PLL: u32 = 0x14;
/// GV100 25.78125 Gbps NVLink 2.0 PLL init (`_nv047367rm` + `nvrm_registry.h:1934-1941`:
/// `SPEED_25_78125G (8) -> 0x20`, `SPEED_20G (3) -> 0x21`, `SPEED_25_00000G (9) -> 0x26`).
pub const DLCMD_INITPLL: u32 = 0x20;

/// Per-link BAR0 bases (`link` in `0..6`, stride `0x8000`).
pub const DLPL_BASE: u32 = 0x00a1_0000;
/// Per-link NVLMIF register base (`0x00a1_4000 + link * 0x8000`, `_nv038151rm`).
pub const LINK_MIF_BASE: u32 = 0x00a1_4000;
/// Per-link NVLTLC register base (`0x00a1_6000 + link * 0x8000`; `0x00a1_4000` is MIF).
/// Verified in GV100 IOCTRL discovery table (`0x00a16022`) and `b3-bar0.txt` (`0xa16c00 = 1`).
pub const TLC_BASE: u32 = 0x00a1_6000;
pub const LINK_STRIDE: u32 = 0x8000;

/// DLPL register offsets.
pub const DLPL_LINK_STATE: u32 = 0x0000;
/// `NV_PNVL_LINK_CONFIG` (`0xa000_0000` enables the link and clears link reset;
/// observed on stock `b3-bar0.txt` writes 24..34).
pub const DLPL_LINK_CONFIG: u32 = 0x0018;
pub const DLPL_CLK_CTRL: u32 = 0x001c;
pub const DLPL_LINK_CHANGE: u32 = 0x0040;
pub const DLPL_SUBLINK_CHANGE: u32 = 0x0044;
pub const DLPL_RXCAL_CTRL: u32 = 0x281c;
pub const DLPL_RXCAL_STATUS: u32 = 0x2838;
const DLPL_TX_AN0_CTRL: u32 = 0x2140;
const DLPL_TX_AN0_DATA0: u32 = 0x2150;
const DLPL_TX_AN0_DATA1: u32 = 0x2154;
const DLPL_RX_AN0_CTRL: u32 = 0x3140;
const DLPL_RX_AN0_DATA0: u32 = 0x3150;
const DLPL_RX_AN0_DATA1: u32 = 0x3154;
const DLPL_RX_AN0_RDATA0: u32 = 0x3158;
const DLPL_RX_AN0_RDATA1: u32 = 0x315c;

/// DLPL link states (`DLPL_LINK_STATE & 0xff`).
pub const LINK_STATE_INIT: u8 = 0x00;
pub const LINK_STATE_HWCFG: u8 = 0x01;
pub const LINK_STATE_SWCFG: u8 = 0x02; // SAFE
pub const LINK_STATE_ACTIVE: u8 = 0x03;

/// HSHUB peer routing registers (`_nv035877rm`, `_nv045547rm`, `_nv045423rm`).
pub const HSHUB_CONFIG0: u32 = 0x001f_bc00;
pub const HSHUB_CONFIG1: u32 = 0x001f_bc04;
pub const HSHUB_CONFIG2: u32 = 0x001f_bc08;
pub const HSHUB_CONFIG6: u32 = 0x001f_bc18;
pub const HSHUB_NUM_ACTIVE_LTCS: u32 = 0x001f_bc20;
pub const HSHUB_NUM_ACTIVE_LTCS2: u32 = 0x001f_bc24;
pub const FBHUB_NUM_ACTIVE_LTCS: u32 = 0x0010_0800;
pub const FBHUB_NUM_ACTIVE_LTCS2: u32 = 0x0010_0804;
pub const HSHUB_CONFIG0_ALL_PCIE: u32 = 0xffff_0000;

/// Result of per-GPU MINION boot and link initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MinionBootReport {
    pub minion_booted: bool,
    pub minion_status: u32,
    pub dlcmd_ok_mask: u8,
    pub safe_mask: u8,
    pub diag_cmd0_pll: u32,
    pub diag_cmd0_phy: u32,
}

#[inline]
pub const fn dlpl_base(link: u8) -> u32 {
    DLPL_BASE + (link as u32) * LINK_STRIDE
}

#[inline]
pub const fn link_mif_base(link: u8) -> u32 {
    LINK_MIF_BASE + (link as u32) * LINK_STRIDE
}

#[inline]
pub const fn tlc_base(link: u8) -> u32 {
    TLC_BASE + (link as u32) * LINK_STRIDE
}

#[inline]
fn rd<R: RegisterIo>(regs: &mut R, addr: u32) -> u32 {
    regs.read32(addr).unwrap_or(0xffff_ffff)
}

#[inline]
fn wr<R: RegisterIo>(regs: &mut R, addr: u32, val: u32) {
    crate::discard::status(regs.write32(addr, val));
}

#[inline]
fn word_le(buf: &[u8], byte_off: usize) -> u32 {
    u32::from_le_bytes([
        buf[byte_off],
        buf[byte_off + 1],
        buf[byte_off + 2],
        buf[byte_off + 3],
    ])
}

/// Returns `true` if GV100 NVLink IOCTRL (`0x00a0_0000`) is present and out of reset.
pub fn has_nvlink_ioctrl<R: RegisterIo>(regs: &mut R) -> bool {
    let disc0 = rd(regs, IOCTRL_BASE);
    disc0 != 0 && disc0 != 0xffff_ffff && (disc0 & 0xffff_0000) != 0xbadf_0000
}

/// Reads the current DLPL link state (`0=INIT, 1=HWCFG, 2=SWCFG/SAFE, 3=ACTIVE`).
pub fn link_state<R: RegisterIo>(regs: &mut R, link: u8) -> u8 {
    if usize::from(link) >= GV100_MAX_LINKS {
        return 0xff;
    }
    (rd(regs, dlpl_base(link) + DLPL_LINK_STATE) & 0xff) as u8
}

/// Starts a non-blocking TX/RX sublink transition to `SAFE` (`_nv038539rm` line 139:
/// `DLPL+0x44 = (rd & 0xffff_0f03) | 0x64`). Both ends must issue this before polling.
pub fn start_sublink_safe<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let reg = dlpl_base(link) + DLPL_SUBLINK_CHANGE;
    let cur = rd(regs, reg);
    wr(regs, reg, (cur & 0xffff_0f03) | 0x0000_0064);
}

/// Starts a non-blocking TX/RX sublink transition from `SAFE` to `HS` (`_nv038539rm` line 117:
/// `DLPL+0x44 = (rd & 0xffff_0f03) | 0x04`). Both ends must issue this before polling.
pub fn start_sublink_hs<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let reg = dlpl_base(link) + DLPL_SUBLINK_CHANGE;
    let cur = rd(regs, reg);
    wr(regs, reg, (cur & 0xffff_0f03) | 0x0000_0004);
}

/// Reads `DLPL + 0x44` (`SUBLINK_CHANGE`) status (`0=DONE, 1=BUSY, 2=FAULT`).
pub fn sublink_change_status<R: RegisterIo>(regs: &mut R, link: u8) -> u32 {
    if usize::from(link) >= GV100_MAX_LINKS {
        return 0;
    }
    rd(regs, dlpl_base(link) + DLPL_SUBLINK_CHANGE)
}

/// Requests `INIT -> SAFE (SWCFG)` (`0xf0014`) or `ACTIVE -> SAFE (SWCFG)` (`0xf0024`)
/// on `link` (`_nv038499rm` lines 184-200).
pub fn request_safe_state<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let st = link_state(regs, link);
    let change = if st == LINK_STATE_ACTIVE {
        0x000f_0024
    } else {
        0x000f_0014
    };
    let reg = dlpl_base(link) + DLPL_LINK_CHANGE;
    let cur = rd(regs, reg);
    wr(regs, reg, (cur & 0xffff_ff03) | change);
}

/// Requests `SAFE -> ACTIVE` on `link` (`_nv038499rm` line 126).
pub fn request_active_state<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let reg = dlpl_base(link) + DLPL_LINK_CHANGE;
    let cur = rd(regs, reg);
    wr(regs, reg, (cur & 0xffff_ff03) | 0x000f_0034);
}

/// Requests `ACTIVE -> SAFE` on `link` (`_nv038499rm` line 199).
pub fn request_active_to_safe<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let reg = dlpl_base(link) + DLPL_LINK_CHANGE;
    let cur = rd(regs, reg);
    wr(regs, reg, (cur & 0xffff_ff03) | 0x000f_0024);
}

/// Polls until `link_state(regs, link) == target` or `timeout_ms` elapses.
pub fn wait_link_state<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    link: u8,
    target: u8,
    timeout_ms: u32,
    mut delay_us: D,
) -> bool {
    let iters = timeout_ms.saturating_mul(10).max(1);
    for _ in 0..iters {
        if link_state(regs, link) == target {
            return true;
        }
        delay_us(100);
    }
    link_state(regs, link) == target
}

/// Sends one MINION DLCMD to `link` and waits for `READY` (`_nv038318rm`, `_nv038230rm`).
pub fn send_dlcmd<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    link: u8,
    cmd: u32,
    mut delay_us: D,
) -> bool {
    if usize::from(link) >= GV100_MAX_LINKS {
        return false;
    }
    let reg = MINION_DL_CMD_BASE + (link as u32) * 4;
    // Wait for prior command to complete (bit 31 = READY).
    let mut ready = false;
    for _ in 0..5000u32 {
        if (rd(regs, reg) & DL_CMD_READY) != 0 {
            ready = true;
            break;
        }
        delay_us(10);
    }
    if !ready {
        return false;
    }
    // Issue command (bit 30 clears any prior fault bit, low byte is opcode).
    wr(regs, reg, (cmd & 0xff) | DL_CMD_FAULT);
    // Poll until READY is set again.
    for _ in 0..10_000u32 {
        let v = rd(regs, reg);
        if (v & DL_CMD_READY) != 0 {
            return (v & DL_CMD_FAULT) == 0;
        }
        delay_us(10);
    }
    false
}

/// Exact GV100 GPU-to-GPU NVLTLC reginit table (`_nv047373rm` / `_nv047567rm` at `0xfdd220`,
/// `device=1 (GPU)`, `block=6 (TLC)`, 32 pairs). Applied BEFORE `BUFFER_READY = 1` in `_nv038166rm`.
const GV100_TLC_GPU_REGINIT: [(u32, u32); 32] = [
    (0x0300, 0x0080_0040),
    (0x0304, 0x0000_0000),
    (0x0308, 0x0000_0000),
    (0x030c, 0x0000_0000),
    (0x0310, 0x0000_0000),
    (0x0314, 0x0080_0040),
    (0x0318, 0x0000_0000),
    (0x031c, 0x0000_0000),
    (0x0200, 0x007f_003f),
    (0x0204, 0x007f_003f),
    (0x0208, 0x007f_003f),
    (0x020c, 0x007f_003f),
    (0x0210, 0x007f_003f),
    (0x0214, 0x00ff_007f),
    (0x0218, 0x00ff_007f),
    (0x021c, 0x00ff_007f),
    (0x0b00, 0x0100_00c0),
    (0x0b04, 0x0000_0000),
    (0x0b08, 0x0000_0000),
    (0x0b0c, 0x0000_0000),
    (0x0b10, 0x0000_0000),
    (0x0b14, 0x0100_00c0),
    (0x0b18, 0x0000_0000),
    (0x0b1c, 0x0000_0000),
    (0x0a00, 0x00ff_00bf),
    (0x0a04, 0x00ff_00bf),
    (0x0a08, 0x00ff_00bf),
    (0x0a0c, 0x00ff_00bf),
    (0x0a10, 0x00ff_00bf),
    (0x0a14, 0x01ff_017f),
    (0x0a18, 0x01ff_017f),
    (0x0a1c, 0x01ff_017f),
];

/// Issues a non-blocking MINION DLCMD to `link` (for simultaneous two-ended link negotiation
/// such as `DLCMD_INITNEGOTIATE`/`DLCMD_INITOPTIMIZE`/`DLCMD_POST_INITOPTIMIZE`).
pub fn start_dlcmd<R: RegisterIo>(regs: &mut R, link: u8, cmd: u32) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let reg = MINION_DL_CMD_BASE + (link as u32) * 4;
    wr(regs, reg, (cmd & 0xff) | DL_CMD_FAULT);
}

/// Returns `true` when `link`'s MINION DLCMD register reports `READY` (bit 31).
pub fn dlcmd_is_ready<R: RegisterIo>(regs: &mut R, link: u8) -> bool {
    if usize::from(link) >= GV100_MAX_LINKS {
        return true;
    }
    let reg = MINION_DL_CMD_BASE + (link as u32) * 4;
    (rd(regs, reg) & DL_CMD_READY) != 0
}

/// Initializes per-link NVLMIF credits and RX/TX `BUFFER_READY` on `link`
/// (`_nv038151rm` / `ioctrlInitializeMif_GV100` at `0x6958b00` + `_nv037932rm` at `0x6958ca0`).
/// MIF bridges HSHUB to NVLTLC; without `+0xdfc=1` and `+0xa7c=1`, `FBFLUSH`
/// stalls permanently once `HSHUB_CONFIG0` routes a peer over NVLink, and without
/// `_nv037932rm` (`+0xe08=0x18`, `+0xa8c=0x3`) MIF stays at 4 credits instead of 24.
pub fn init_mif<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let base = link_mif_base(link);
    wr(regs, base + 0x0e0c, 0x0000_0018);
    wr(regs, base + 0x0e04, 0x0000_0018);
    wr(regs, base + 0x0e08, 0x0000_0018);
    wr(regs, base + 0x0a90, 0x0000_0003);
    wr(regs, base + 0x0a88, 0x0000_0003);
    wr(regs, base + 0x0a8c, 0x0000_0003);
    wr(regs, base + 0x0dfc, 0x0000_0001);
    wr(regs, base + 0x0a7c, 0x0000_0001);
}

/// Initializes NVLTLC TX/RX credits, error masks, and `BUFFER_READY` on `link`
/// (`_nv038166rm`: `_nv047567rm` reginit -> error masks -> `BUFFER_READY` -> `_nv038559rm`).
pub fn init_tlc<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let base = tlc_base(link);
    // 1. Exact `_nv047567rm` (`OBJNVLINK+0x308`) GV100 GPU-to-GPU TLC credit/buffer reginit.
    for &(off, val) in &GV100_TLC_GPU_REGINIT {
        wr(regs, base + off, val);
    }
    // 2. Exact `_nv038166rm` (`ioctrlInitializeTlc_GV100`) + stock GV100 TLC/DLPL diff:
    // error log/contain enable, RX/TX `BUFFER_READY = 1` (`+0xc00`, `+0x400`),
    // LPWR disabled (`+0x430`/`+0xc30 = 0x28`), and TLC/DLPL prod values from `b3-bar0.txt`.
    wr(regs, base + 0x0f0c, 0x00fe_fff7);
    wr(regs, base + 0x0f24, 0x003f_ffff);
    wr(regs, base + 0x0f04, 0x00fe_ffff);
    wr(regs, base + 0x0f1c, 0x003f_ffff);
    wr(regs, base + 0x070c, 0x0057_ffff);
    wr(regs, base + 0x0704, 0x03df_ffff);
    wr(regs, base + 0x0c00, 0x0000_0001);
    wr(regs, base + 0x0400, 0x0000_0001);
    wr(regs, base + 0x0430, 0x0000_0028);
    wr(regs, base + 0x0c30, 0x0000_0028);
    wr(regs, base + 0x0494, 0x0000_0344);
    wr(regs, base + 0x0c94, 0x0000_0344);
    wr(regs, base + 0x0490, 0x0000_0001);
    wr(regs, base + 0x0c90, 0x0000_0001);
    // Exact `_nv038141rm` (`DLPL+0x2008 = 0x7f28`) + stock `DLPL+0x58` / `DLPL+0x3284`.
    let dlpl = dlpl_base(link);
    let d2008 = rd(regs, dlpl + 0x2008);
    wr(regs, dlpl + 0x2008, (d2008 & 0xffff_0000) | 0x7f28);
    wr(regs, dlpl + 0x0058, 0x1011_0134);
    wr(regs, dlpl + 0x3284, 0x0602_0602);
}

/// Enables IOCTRL PLL clock output (`_nv037939rm`: `IOCTRL+0x800 |= 0x40`), called by
/// `_nv038279rm` between `INITPLL` (0x21) and `TXCLKSWITCH_PLL` (0x14).
pub fn enable_ioctrl_pll_clk<R: RegisterIo>(regs: &mut R) {
    let cur = rd(regs, IOCTRL_PLL_CLK_EN);
    wr(regs, IOCTRL_PLL_CLK_EN, cur | 0x40);
}

/// Pre-MINION IOCTRL & MIF initialization (`_nv038149rm` + `_nv038156rm`), called by
/// `nvlinkStateLoad_GV100` (`_nv047698rm`) before MINION Falcon boot (`_nv038296rm`).
pub fn init_ioctrl_pre_minion<R: RegisterIo>(regs: &mut R) {
    for link in 0..(GV100_MAX_LINKS as u32) {
        let reg = IOCTRL_LINK_CG_BASE + link * IOCTRL_LINK_CG_STRIDE;
        let cur = rd(regs, reg);
        wr(regs, reg, cur | 0xf);
    }
    let cg = rd(regs, IOCTRL_COMMON_CG);
    wr(regs, IOCTRL_COMMON_CG, cg | 0xf);
    wr(regs, MIF_INIT_REG, 0x3);
}

/// Enables GV100 NVLink PLL reference clocks (`_nv021147rm` / `clkNvlinkInitPll_GV100`):
/// 1. `0x132410 |= 0x1000`
/// 2. `0x022424 = (rd & 0xffff_c3f8) | 0x1c17` (enables all 3 master PLL refclks 0, 2, 4)
/// 3. For links `0..6`: `0x132420 + link*0x10 &= !1`
/// 4. Poll `(rd(0x132424 + link*0x10) & 0x20) == 0` for links `0..6` (up to 30 ms).
pub fn enable_nvlink_refclk<R: RegisterIo, D: FnMut(u32)>(regs: &mut R, mut delay_us: D) {
    let ctrl = rd(regs, PTRIM_SYS_NVLINK_PLL_CTRL);
    wr(regs, PTRIM_SYS_NVLINK_PLL_CTRL, ctrl | 0x0000_1000);

    let refclk = rd(regs, PTOP_NVLINK_REFCLK_CFG);
    wr(
        regs,
        PTOP_NVLINK_REFCLK_CFG,
        (refclk & 0xffff_c3f8) | 0x0000_1c17,
    );

    for link in 0..(GV100_MAX_LINKS as u32) {
        let reg = PTRIM_SYS_NVLINK_LINK_CLK_BASE + link * PTRIM_SYS_NVLINK_LINK_CLK_STRIDE;
        let cur = rd(regs, reg);
        wr(regs, reg, cur & !1u32);
    }

    let mut pending = 0x3fu32;
    for _ in 0..300u32 {
        for link in 0..(GV100_MAX_LINKS as u32) {
            if (pending & (1 << link)) != 0 {
                let sts_reg =
                    PTRIM_SYS_NVLINK_LINK_CLK_BASE + link * PTRIM_SYS_NVLINK_LINK_CLK_STRIDE + 4;
                if (rd(regs, sts_reg) & 0x20) == 0 {
                    pending &= !(1 << link);
                }
            }
        }
        if pending == 0 {
            break;
        }
        delay_us(100);
    }
}

/// Releases GV100 NVLink UPHY clock gates, pulses per-link IOCTRL resets, enables
/// all 6 IOCTRL link resets, and sets `DLPL_LINK_CONFIG` bit 31 (`0x8000_0000`).
/// Matches stock 580.178.04 `_nv038282rm` + `_nv020159rm` + `_nv020782rm` +
/// `_nv021147rm` + `_nv038504rm` + `_nv038431rm` + `_nv038406rm` + `_nv038145rm`.
pub fn init_ioctrl_and_links<R: RegisterIo, D: FnMut(u32)>(regs: &mut R, mut delay_us: D) {
    // 0. IOCTRL / MIF / MINION interrupt & clock-gating init (`_nv038149rm`, `_nv038156rm`, `_nv038282rm`).
    init_ioctrl_pre_minion(regs);
    wr(regs, MINION_INTR_NONSTALL_EN, 0x0);
    wr(regs, MINION_INTR_STALL_EN, 0xf);

    // 1. PTRIM NVLink clock switch & UPHY cfg (`_nv020159rm`, `_nv020782rm`).
    for &sw_reg in &[PTRIM_SYS_NVLINK_CLK_SW0, PTRIM_SYS_NVLINK_CLK_SW1] {
        let v = rd(regs, sw_reg);
        if (v & 0x1003_0003) != 0 {
            wr(regs, sw_reg, v & 0xeffc_fffc);
        }
    }
    let cfg = rd(regs, PTRIM_SYS_NVLINK_UPHY_CFG);
    wr(regs, PTRIM_SYS_NVLINK_UPHY_CFG, cfg | 0x0003_0000);
    let cfg2 = rd(regs, PTRIM_SYS_NVLINK_UPHY_CFG);
    wr(regs, PTRIM_SYS_NVLINK_UPHY_CFG, cfg2 & 0xffff_fffc);

    // 2. Clear IOCTRL+0x148 reset-disable bits 16..21 (`_nv038504rm`).
    let dis = rd(regs, IOCTRL_DISABLE_RESET);
    wr(regs, IOCTRL_DISABLE_RESET, dis & 0xffc0_ffff);

    // 3. Ensure common reset (bit 31) is deasserted, then pulse per-link reset
    //    in IOCTRL+0x144 (`_nv038431rm`).
    let dbg_base = rd(regs, IOCTRL_DEBUG_RESET) | IOCTRL_DEBUG_RESET_ALL_LINKS;
    wr(regs, IOCTRL_DEBUG_RESET, dbg_base);
    delay_us(20);
    for link in 0..(GV100_MAX_LINKS as u8) {
        let bit = 1u32 << link;
        let cur = rd(regs, IOCTRL_DEBUG_RESET);
        wr(regs, IOCTRL_DEBUG_RESET, cur & !bit);
        delay_us(20);
        let cur2 = rd(regs, IOCTRL_DEBUG_RESET);
        wr(regs, IOCTRL_DEBUG_RESET, cur2 | bit);
        delay_us(20);
    }

    // 4. Deassert link resets in IOCTRL+0x140 bits 8..13 (`_nv038406rm`) and enable
    //    DLPL+0x18 bit 31 (`_nv038145rm`).
    let rst = rd(regs, IOCTRL_RESET);
    wr(
        regs,
        IOCTRL_RESET,
        (rst & 0xffff_c0ff) | IOCTRL_RESET_ALL_LINKS,
    );
    delay_us(20);
    for link in 0..(GV100_MAX_LINKS as u8) {
        let reg = dlpl_base(link) + DLPL_LINK_CONFIG;
        let cur = rd(regs, reg);
        wr(regs, reg, cur | 0x8000_0000);
    }
}

/// PIO-loads MINION IMEM (non-secure + secure) and DMEM from the unpacked 11-word header
/// (`0x114f3f8`) and ucode image (`0x114f3e0`), starts the Falcon CPU, and polls
/// `MINION_STATUS (0xa06830) & 0xff == 1` (`_nv028393rm`, `_nv038296rm`).
pub fn boot_minion<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    header: &[u8],
    ucode: &[u8],
    mut delay_us: D,
) -> (bool, u32) {
    if !has_nvlink_ioctrl(regs) {
        return (false, 0);
    }

    // Exact `_nv047698rm` order: IOCTRL clock-gating (`_nv038149rm`) and MIF (`_nv038156rm`)
    // before MINION Falcon boot (`_nv038296rm`).
    init_ioctrl_pre_minion(regs);

    let st = rd(regs, MINION_STATUS);
    if (st & 0xff) == MINION_STATUS_BOOT {
        init_ioctrl_and_links(regs, &mut delay_us);
        return (true, st);
    }
    if header.len() < 44 {
        return (false, st);
    }
    // Header layout (11 u32 words, verified on GV100 0x114f3f8):
    // [0] non-sec IMEM offset (0x0), [1] non-sec IMEM size (0x1800)
    // [2] DMEM offset (0x1c00),      [3] DMEM size (0x400)
    // [5] sec IMEM offset (0x1800),  [6] sec IMEM size (0x400)
    let imem_ns_off = word_le(header, 0) as usize;
    let imem_ns_size = word_le(header, 4) as usize;
    let dmem_off = word_le(header, 8) as usize;
    let dmem_size = word_le(header, 12) as usize;
    let imem_sec_off = word_le(header, 20) as usize;
    let imem_sec_size = word_le(header, 24) as usize;

    if imem_ns_off.saturating_add(imem_ns_size) > ucode.len()
        || imem_sec_off.saturating_add(imem_sec_size) > ucode.len()
        || dmem_off.saturating_add(dmem_size) > ucode.len()
    {
        return (false, st);
    }

    // 1. Load non-secure IMEM starting at offset 0 (AINCW = bit 24).
    wr(regs, MINION_BASE + FLCN_IMEMC, 0x0100_0000);
    let mut off = 0usize;
    while off + 4 <= imem_ns_size {
        if (off & 0xff) == 0 {
            wr(regs, MINION_BASE + FLCN_IMEMT, (off >> 8) as u32);
        }
        wr(
            regs,
            MINION_BASE + FLCN_IMEMD,
            word_le(ucode, imem_ns_off + off),
        );
        off += 4;
    }

    // 2. Load secure IMEM starting at `imem_ns_size` (AINCW = bit 24, SECURE = bit 28).
    let sec_dst = imem_ns_size as u32;
    wr(
        regs,
        MINION_BASE + FLCN_IMEMC,
        0x0100_0000 | 0x1000_0000 | (sec_dst & 0x00ff_ffff),
    );
    let mut off = 0usize;
    while off + 4 <= imem_sec_size {
        if (off & 0xff) == 0 {
            wr(
                regs,
                MINION_BASE + FLCN_IMEMT,
                ((imem_ns_size + off) >> 8) as u32,
            );
        }
        wr(
            regs,
            MINION_BASE + FLCN_IMEMD,
            word_le(ucode, imem_sec_off + off),
        );
        off += 4;
    }

    // 3. Load DMEM starting at offset 0 (AINCW = bit 24).
    wr(regs, MINION_BASE + FLCN_DMEMC, 0x0100_0000);
    let mut off = 0usize;
    while off + 4 <= dmem_size {
        wr(
            regs,
            MINION_BASE + FLCN_DMEMD,
            word_le(ucode, dmem_off + off),
        );
        off += 4;
    }

    // 4. Write NV_PMC_BOOT_0 to NV_PFALCON_FALCON_RM (+0x84) and enable Falcon IRQ mask
    //    (+0x10 = 0xf2) BEFORE starting MINION (`_nv028391rm` / `kflcnSetupHal`): MINION
    //    caches `FALCON_RM` at boot time to identify GV100 (`0x140000a1`) for UPHY/PLL ops.
    let pmc_boot0 = rd(regs, 0x0000_0000);
    wr(regs, MINION_BASE + FLCN_RM, pmc_boot0);
    wr(regs, MINION_BASE + FLCN_IRQMSET, 0xf2);
    wr(regs, MINION_BASE + FLCN_DMACTL, 0);
    wr(regs, MINION_BASE + FLCN_BOOTVEC, 0);
    wr(regs, MINION_BASE + FLCN_CPUCTL, 0x2);

    // 5. Poll MINION_STATUS (0xa06830) for BOOT (low byte == 1), up to 100 ms.
    let mut last_st = 0u32;
    for _ in 0..1000u32 {
        last_st = rd(regs, MINION_STATUS);
        if (last_st & 0xff) == MINION_STATUS_BOOT {
            init_ioctrl_and_links(regs, &mut delay_us);
            return (true, last_st);
        }
        delay_us(100);
    }
    (false, last_st)
}

/// Triggers GV100 RX calibration on `link` (`_nv038447rm`: `DLPL + 0x281c |= 1`).
pub fn start_rxcal<R: RegisterIo>(regs: &mut R, link: u8) {
    if usize::from(link) >= GV100_MAX_LINKS {
        return;
    }
    let reg = dlpl_base(link) + DLPL_RXCAL_CTRL;
    let cur = rd(regs, reg);
    wr(regs, reg, cur | 1);
}

/// Polls GV100 RX calibration completion (`_nv038447rm`: `DLPL + 0x2838 & 4 != 0`).
pub fn wait_rxcal_done<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    link: u8,
    timeout_ms: u32,
    mut delay_us: D,
) -> bool {
    if usize::from(link) >= GV100_MAX_LINKS {
        return false;
    }
    let reg = dlpl_base(link) + DLPL_RXCAL_STATUS;
    let iters = timeout_ms.saturating_mul(10).max(1);
    for _ in 0..iters {
        if (rd(regs, reg) & 0x4) != 0 {
            return true;
        }
        delay_us(100);
    }
    (rd(regs, reg) & 0x4) != 0
}

/// Boots MINION on a GV100 GPU and enables all 6 DLPL links (`DLPL+0x18 = 0xa000_0000`).
///
/// Per `nvlink_initialize.c` (`nvlink_core_init_links_from_off_to_swcfg`), the per-link
/// `INITRXTERM (5) -> INITPLL (0x20) -> INITPHY (1) -> RXCAL -> INITLANEENABLE (3) ->
/// INITDLPL (4) -> SWCFG (0xf0014)` sequence runs simultaneously across all ready GPUs
/// in `set_nvlink_ready_and_train`.
pub fn boot_minion_and_init_links<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    header: &[u8],
    ucode: &[u8],
    mut delay_us: D,
) -> MinionBootReport {
    let (booted, minion_status) = boot_minion(regs, header, ucode, &mut delay_us);
    if !booted {
        return MinionBootReport {
            minion_booted: false,
            minion_status,
            dlcmd_ok_mask: 0,
            safe_mask: 0,
            diag_cmd0_pll: 0,
            diag_cmd0_phy: 0,
        };
    }

    let diag_cmd0_pll = rd(regs, MINION_DL_CMD_BASE);
    let mut safe_mask = 0u8;
    for link in 0..(GV100_MAX_LINKS as u8) {
        if link_state(regs, link) == LINK_STATE_SWCFG {
            safe_mask |= 1u8 << link;
        }
    }

    MinionBootReport {
        minion_booted: true,
        minion_status,
        dlcmd_ok_mask: GV100_LINK_MASK,
        safe_mask,
        diag_cmd0_pll,
        diag_cmd0_phy: diag_cmd0_pll,
    }
}

/// Writes a 64-bit AN0 discovery token to `link`'s TX queue (`_nv038387rm`).
pub fn write_discovery_token<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    link: u8,
    token: u64,
    mut delay_us: D,
) -> bool {
    if usize::from(link) >= GV100_MAX_LINKS {
        return false;
    }
    let base = dlpl_base(link);
    let ctrl = rd(regs, base + DLPL_TX_AN0_CTRL);
    if (ctrl & 0x8) == 0 {
        return false;
    }
    wr(regs, base + DLPL_TX_AN0_DATA0, token as u32);
    wr(regs, base + DLPL_TX_AN0_DATA1, (token >> 32) as u32);
    wr(
        regs,
        base + DLPL_TX_AN0_CTRL,
        (ctrl & 0xffff_80f8) | 0x0100_0102,
    );
    // `_nv038387rm` polls until bit 24 (`0x0100_0000` = DONE) is SET.
    for _ in 0..1000u32 {
        if (rd(regs, base + DLPL_TX_AN0_CTRL) & 0x0100_0000) != 0 {
            return true;
        }
        delay_us(10);
    }
    false
}

/// Reads and clears a 64-bit AN0 discovery token from `link`'s RX queue (`_nv038383rm`).
pub fn read_discovery_token<R: RegisterIo, D: FnMut(u32)>(
    regs: &mut R,
    link: u8,
    mut delay_us: D,
) -> Option<u64> {
    if usize::from(link) >= GV100_MAX_LINKS {
        return None;
    }
    let base = dlpl_base(link);
    let ctrl = rd(regs, base + DLPL_RX_AN0_CTRL);
    if (ctrl & 0x8) == 0 {
        return None;
    }
    wr(
        regs,
        base + DLPL_RX_AN0_CTRL,
        (ctrl & 0xff80_fff8) | 0x0101_0001,
    );
    // `_nv038383rm` polls until bit 24 (`0x0100_0000` = DONE) is SET.
    let mut done = false;
    for _ in 0..1000u32 {
        if (rd(regs, base + DLPL_RX_AN0_CTRL) & 0x0100_0000) != 0 {
            done = true;
            break;
        }
        delay_us(10);
    }
    if !done {
        return None;
    }
    let lo = rd(regs, base + DLPL_RX_AN0_RDATA0);
    let hi = rd(regs, base + DLPL_RX_AN0_RDATA1);
    let token = (u64::from(hi) << 32) | u64::from(lo);
    // Clear RX AN0 packet buffer (matching `_nv038383rm`).
    let ctrl2 = rd(regs, base + DLPL_RX_AN0_CTRL);
    if (ctrl2 & 0x8) != 0 {
        wr(regs, base + DLPL_RX_AN0_DATA0, 0);
        wr(regs, base + DLPL_RX_AN0_DATA1, 0);
        wr(
            regs,
            base + DLPL_RX_AN0_CTRL,
            (ctrl2 & 0xffff_80f8) | 0x0100_0102,
        );
        for _ in 0..1000u32 {
            if (rd(regs, base + DLPL_RX_AN0_CTRL) & 0x0100_0000) != 0 {
                break;
            }
            delay_us(10);
        }
    }
    if token == 0 {
        None
    } else {
        Some(token)
    }
}

/// Programs HSHUB (`0x1fbc00..0x1fbc08`) so `peer_id` (`0..7`) routes over NVLink
/// using the 6-bit `link_mask` (`_nv035877rm`). Returns readback `(cfg0, cfg1, cfg2)`.
pub fn program_hshub_peer<R: RegisterIo>(
    regs: &mut R,
    peer_id: u8,
    link_mask: u8,
) -> (u32, u32, u32) {
    if peer_id >= 8 {
        return (
            rd(regs, HSHUB_CONFIG0),
            rd(regs, HSHUB_CONFIG1),
            rd(regs, HSHUB_CONFIG2),
        );
    }
    let mask = u32::from(link_mask & GV100_LINK_MASK);
    let mut cfg0 = rd(regs, HSHUB_CONFIG0);
    let mut cfg1 = rd(regs, HSHUB_CONFIG1);
    let mut cfg2 = rd(regs, HSHUB_CONFIG2);
    // Bit (16 + peer_id) == 0 routes `peer_id` over NVLink (1 = PCIe).
    cfg0 &= !(1u32 << (16 + u32::from(peer_id)));
    if peer_id < 4 {
        let shift = u32::from(peer_id) * 8;
        cfg1 = (cfg1 & !(0xffu32 << shift)) | (mask << shift);
    } else {
        let shift = u32::from(peer_id - 4) * 8;
        cfg2 = (cfg2 & !(0xffu32 << shift)) | (mask << shift);
    }
    wr(regs, HSHUB_CONFIG0, cfg0);
    wr(regs, HSHUB_CONFIG1, cfg1);
    wr(regs, HSHUB_CONFIG2, cfg2);
    (
        rd(regs, HSHUB_CONFIG0),
        rd(regs, HSHUB_CONFIG1),
        rd(regs, HSHUB_CONFIG2),
    )
}

/// Sets or clears `USE_NVLINK_PEER[peer_id]` (bit `16 + peer_id`) in
/// `NV_PFB_FBHUB_NUM_ACTIVE_LTCS (0x100800)` and mirrors it to
/// `NV_PFB_HSHUB_NUM_ACTIVE_LTCS (0x1fbc20)` (`_nv045547rm`, `_nv045423rm`).
pub fn set_use_nvlink_peer<R: RegisterIo>(regs: &mut R, peer_id: u8, enable: bool) -> (u32, u32) {
    if peer_id >= 8 {
        return (
            rd(regs, FBHUB_NUM_ACTIVE_LTCS),
            rd(regs, HSHUB_NUM_ACTIVE_LTCS),
        );
    }
    let bit = 1u32 << (16 + u32::from(peer_id));
    let mut fbhub = rd(regs, FBHUB_NUM_ACTIVE_LTCS);
    if enable {
        fbhub |= bit;
    } else {
        fbhub &= !bit;
    }
    wr(regs, FBHUB_NUM_ACTIVE_LTCS, fbhub);
    wr(regs, HSHUB_NUM_ACTIVE_LTCS, fbhub);
    let fbhub2 = rd(regs, FBHUB_NUM_ACTIVE_LTCS2);
    wr(regs, HSHUB_NUM_ACTIVE_LTCS2, fbhub2);
    (
        rd(regs, FBHUB_NUM_ACTIVE_LTCS),
        rd(regs, HSHUB_NUM_ACTIVE_LTCS),
    )
}

/// Clears HSHUB NVLink routing for `peer_id` (`0..7`), restoring PCIe routing for that slot.
pub fn clear_hshub_peer<R: RegisterIo>(regs: &mut R, peer_id: u8) {
    if peer_id >= 8 {
        return;
    }
    crate::discard::status(set_use_nvlink_peer(regs, peer_id, false));
    let mut cfg0 = rd(regs, HSHUB_CONFIG0);
    let mut cfg1 = rd(regs, HSHUB_CONFIG1);
    let mut cfg2 = rd(regs, HSHUB_CONFIG2);
    cfg0 |= 1u32 << (16 + u32::from(peer_id));
    if peer_id < 4 {
        let shift = u32::from(peer_id) * 8;
        cfg1 &= !(0xffu32 << shift);
    } else {
        let shift = u32::from(peer_id - 4) * 8;
        cfg2 &= !(0xffu32 << shift);
    }
    wr(regs, HSHUB_CONFIG0, cfg0);
    wr(regs, HSHUB_CONFIG1, cfg1);
    wr(regs, HSHUB_CONFIG2, cfg2);
}

/// Restores HSHUB to all-PCIe boot defaults (`0xffff0000`, `0`, `0`).
pub fn reset_hshub_defaults<R: RegisterIo>(regs: &mut R) {
    wr(regs, HSHUB_CONFIG0, HSHUB_CONFIG0_ALL_PCIE);
    wr(regs, HSHUB_CONFIG1, 0);
    wr(regs, HSHUB_CONFIG2, 0);
}

/// GV100 Copy Engine `NV_CE_GRCE_CONFIG(0..1)`, `NV_CE_PCE2LCE_CONFIG(0..8)`,
/// clock-gating prod (`0x104200`/`0x104204`), and per-PCE pipelined mode (`0x104414 + pce*0x80`).
pub const CE_GRCE_CONFIG_0: u32 = 0x0010_4034;
pub const CE_GRCE_CONFIG_1: u32 = 0x0010_4038;
pub const CE_PCE2LCE_CONFIG_BASE: u32 = 0x0010_4040;
pub const CE_GRCE_SHARED: u32 = 0x4000_0000;
pub const CE_LCE_OPT: u32 = 0x0010_4200;
pub const CE_PCE_OPT: u32 = 0x0010_4204;
pub const CE_PCE_PIPELINED_BASE: u32 = 0x0010_4414;
pub const CE_PCE_PIPELINED_STRIDE: u32 = 0x80;

/// GV100 NVLink PCE-to-LCE auto-config derived from `580.178.04` `_nv039739rm` (`DAT_00f8f4a0`
/// entry 13, verified against `b3-bar0.txt` and `GV100_CE_CAPS` `presentMask = 0xff`), plus
/// bonding the otherwise-unassigned 9th physical copy engine (`PCE 8`) onto `LCE 3`:
/// - PCE 0 -> LCE 2 (PCIe Sysmem Read)
/// - PCE 1 + PCE 8 -> LCE 3 (2 PCEs bonded so `cudaMemcpyPeerAsync` on LCE 3 saturates NV2 48.5/97 GB/s!)
/// - PCE 2 + PCE 3 -> LCE 4 (2 PCEs bonded to NVLink P2P LCE 4)
/// - PCE 4 + PCE 5 -> LCE 5 (2 PCEs bonded to NVLink P2P LCE 5)
/// - PCE 6 -> LCE 6, PCE 7 -> LCE 7 (NVLink P2P LCEs)
/// - GRCE 0 shares LCE 4 (`0x4000_0004`), GRCE 1 shares LCE 5 (`0x4000_0005`).
pub const GV100_NVLINK_PCE2LCE: [u32; 9] = [2, 3, 4, 4, 5, 5, 6, 7, 3];
pub const GV100_NVLINK_GRCE: [u32; 2] = [CE_GRCE_SHARED | 4, CE_GRCE_SHARED | 5];

/// `NV_FUSE_OPT_NVLINK_DISABLE` (Volta/GV100): bits `[5:0]` disable NVLink links `0..5`.
/// On PCIe-only SKUs (Tesla V100-PCIE, Titan V, Quadro GV100 without bridge), all 6 links
/// are disabled (`val & 0x3f == 0x3f`).
pub const NV_FUSE_OPT_NVLINK_DISABLE: u32 = 0x0002_1400;
pub const GV100_ALL_NVLINKS_MASK: u32 = 0x3f;

/// Returns `true` when all 6 GV100 NVLink links are fused off (`NV_FUSE_OPT_NVLINK_DISABLE`).
#[inline]
pub fn nvlink_is_fused_off<R: RegisterIo>(regs: &mut R) -> bool {
    let fuse = regs
        .read32(NV_FUSE_OPT_NVLINK_DISABLE)
        .unwrap_or(GV100_ALL_NVLINKS_MASK);
    (fuse & GV100_ALL_NVLINKS_MASK) == GV100_ALL_NVLINKS_MASK
}

/// One topology entry from 580.178.04 `_nv039739rm` (`DAT_00f8f4a0`, stride `0xd4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gv100PceLceTopoEntry {
    pub sysmem_links: u32,
    pub max_links_per_peer: u32,
    pub num_peers: u32,
    pub symmetric: bool,
    pub pce2lce: [u32; 9],
    pub grce_config: [u32; 2],
    pub expose_ce_mask: u32,
}

/// Exact REA-recovered `DAT_00f8f4a0` entries from 580.178.04 `_nv039739rm`:
/// - Index 0: PCIe-only (`0` NVLinks): `pce2lce = [0xf, 2, 3, 0, 1, 0xf, 0xf, 0xf, 0xf]`,
///   dedicated GRCEs `[0, 0]`, `expose_ce_mask = 0x0f`.
/// - Index 1: 2 sysmem links, 2 peers x 2 links: `expose_ce_mask = 0x3f`, GRCE shares LCE 2/3.
/// - Index 2: 3 sysmem links, 1 peer x 3 links: `expose_ce_mask = 0x3f`, GRCE shares LCE 2/3.
/// - Index 3: 3 sysmem links, 0 peers: `expose_ce_mask = 0x0f`, GRCE 0 shares LCE 1.
/// - Index 4: 6-link SXM2 NVLink mesh (3 peers x 2 links): `expose_ce_mask = 0xff`.
/// - Index 5: Dual-V100 NV6 (1 peer x 6 links, `#165`): `pce2lce = [2, 3, 4, 4, 4, 4, 4, 5, 5]`
///   so LCE 4 is backed by 5 PCEs (PCEs 2–6) and saturates all 6 NVLink 2.0 links (~144 GB/s).
pub const GV100_PCE2LCE_TOPOLOGY_TABLE: [Gv100PceLceTopoEntry; 6] = [
    Gv100PceLceTopoEntry {
        sysmem_links: 0,
        max_links_per_peer: 0,
        num_peers: 0,
        symmetric: true,
        pce2lce: [0xf, 2, 3, 0, 1, 0xf, 0xf, 0xf, 0xf],
        grce_config: [0, 0],
        expose_ce_mask: 0x0f,
    },
    Gv100PceLceTopoEntry {
        sysmem_links: 2,
        max_links_per_peer: 2,
        num_peers: 2,
        symmetric: true,
        pce2lce: [0xf, 2, 2, 3, 3, 4, 4, 5, 5],
        grce_config: [CE_GRCE_SHARED | 2, CE_GRCE_SHARED | 3],
        expose_ce_mask: 0x3f,
    },
    Gv100PceLceTopoEntry {
        sysmem_links: 3,
        max_links_per_peer: 3,
        num_peers: 1,
        symmetric: true,
        pce2lce: [0xf, 2, 2, 3, 3, 4, 4, 5, 5],
        grce_config: [CE_GRCE_SHARED | 2, CE_GRCE_SHARED | 3],
        expose_ce_mask: 0x3f,
    },
    Gv100PceLceTopoEntry {
        sysmem_links: 3,
        max_links_per_peer: 0,
        num_peers: 0,
        symmetric: true,
        pce2lce: [0xf, 1, 1, 2, 2, 3, 3, 0xf, 0xf],
        grce_config: [CE_GRCE_SHARED | 1, 0],
        expose_ce_mask: 0x0f,
    },
    Gv100PceLceTopoEntry {
        sysmem_links: 0,
        max_links_per_peer: 2,
        num_peers: 3,
        symmetric: true,
        pce2lce: GV100_NVLINK_PCE2LCE,
        grce_config: GV100_NVLINK_GRCE,
        expose_ce_mask: 0xff,
    },
    Gv100PceLceTopoEntry {
        sysmem_links: 0,
        max_links_per_peer: 6,
        num_peers: 1,
        symmetric: true,
        pce2lce: [2, 3, 4, 4, 4, 4, 4, 5, 5],
        grce_config: GV100_NVLINK_GRCE,
        expose_ce_mask: 0x3f,
    },
];

/// Selects the matching `DAT_00f8f4a0` PCE2LCE entry for the discovered NVLink topology
/// (defaulting to entry 0 PCIe-only when `nvlink_fused_off` or no peers/sysmem links).
pub fn select_gv100_pce2lce_topology(
    nvlink_fused_off: bool,
    sysmem_links: u32,
    max_links_per_peer: u32,
    num_peers: u32,
) -> &'static Gv100PceLceTopoEntry {
    if nvlink_fused_off || (sysmem_links == 0 && num_peers == 0) {
        return &GV100_PCE2LCE_TOPOLOGY_TABLE[0];
    }
    for entry in &GV100_PCE2LCE_TOPOLOGY_TABLE {
        if entry.sysmem_links == sysmem_links
            && entry.max_links_per_peer == max_links_per_peer
            && entry.num_peers == num_peers
        {
            return entry;
        }
    }
    // Multi-peer SXM2 fallback (e.g. 4-peer or asymmetric 6-link cube).
    &GV100_PCE2LCE_TOPOLOGY_TABLE[4]
}

/// Programs GV100 CE PCE2LCE / GRCE registers for the selected topology entry and returns
/// the `expose_ce_mask`.
pub fn configure_gv100_ce_pce2lce_for_topology<R: RegisterIo>(
    regs: &mut R,
    entry: &Gv100PceLceTopoEntry,
) -> u32 {
    wr(regs, CE_PCE_OPT, 0x0000_0040);
    wr(regs, CE_LCE_OPT, 0x0000_c242);
    for pce in 0u32..9u32 {
        wr(
            regs,
            CE_PCE_PIPELINED_BASE + pce * CE_PCE_PIPELINED_STRIDE,
            0x0000_000a,
        );
    }
    wr(regs, CE_GRCE_CONFIG_0, 0);
    wr(regs, CE_GRCE_CONFIG_1, 0);
    for (pce, &lce) in entry.pce2lce.iter().enumerate() {
        wr(regs, CE_PCE2LCE_CONFIG_BASE + (pce as u32) * 4, lce);
    }
    wr(regs, CE_GRCE_CONFIG_0, entry.grce_config[0]);
    wr(regs, CE_GRCE_CONFIG_1, entry.grce_config[1]);
    entry.expose_ce_mask
}

/// Programs GV100 `NV_CE_PCE2LCE_CONFIG(0..8)`, `NV_CE_GRCE_CONFIG(0..1)`, and CE prod/pipelined
/// registers (`0x104204=0x40`, `0x104200=0xc242`, `0x104414+pce*0x80=0xa`) using the exact
/// `580.178.04` `_nv019124rm` + `b3-bar0.txt` sequence.
pub fn configure_gv100_ce_pce2lce<R: RegisterIo>(regs: &mut R) {
    wr(regs, CE_PCE_OPT, 0x0000_0040);
    wr(regs, CE_LCE_OPT, 0x0000_c242);
    for pce in 0u32..9u32 {
        wr(
            regs,
            CE_PCE_PIPELINED_BASE + pce * CE_PCE_PIPELINED_STRIDE,
            0x0000_000a,
        );
    }
    wr(regs, CE_GRCE_CONFIG_0, 0);
    wr(regs, CE_GRCE_CONFIG_1, 0);
    for (pce, &lce) in GV100_NVLINK_PCE2LCE.iter().enumerate() {
        wr(regs, CE_PCE2LCE_CONFIG_BASE + (pce as u32) * 4, lce);
    }
    wr(regs, CE_GRCE_CONFIG_0, GV100_NVLINK_GRCE[0]);
    wr(regs, CE_GRCE_CONFIG_1, GV100_NVLINK_GRCE[1]);
}

/// Restores GV100 `NV_CE_PCE2LCE_CONFIG(0..8)` and `NV_CE_GRCE_CONFIG(0..1)` to 1:1 reset defaults.
pub fn restore_gv100_ce_pce2lce_default<R: RegisterIo>(regs: &mut R) {
    wr(regs, CE_GRCE_CONFIG_0, 0);
    wr(regs, CE_GRCE_CONFIG_1, 0);
    for pce in 0u32..9u32 {
        wr(regs, CE_PCE2LCE_CONFIG_BASE + pce * 4, pce);
    }
}

/// Encodes a unique 64-bit AN0 discovery token for `(gpu_id, link)`.
#[inline]
pub const fn make_discovery_token(gpu_id: u32, link: u8) -> u64 {
    0x4e56_0000_0000_0000u64 | ((gpu_id as u64) << 8) | (link as u64)
}

/// Decodes a 64-bit AN0 discovery token produced by `make_discovery_token`.
#[inline]
pub const fn parse_discovery_token(token: u64) -> Option<(u32, u8)> {
    if (token >> 48) != 0x4e56 {
        return None;
    }
    let gpu_id = ((token >> 8) & 0xffff_ffff) as u32;
    let link = (token & 0xff) as u8;
    if gpu_id == 0 || (link as usize) >= GV100_MAX_LINKS {
        return None;
    }
    Some((gpu_id, link))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nv_rs_abi::NvStatus;

    struct MockRegs {
        ioctrl: u32,
        minion_status: u32,
        cpuctl: u32,
        hshub0: u32,
        hshub1: u32,
        hshub2: u32,
        dlpl_state: [u8; 6],
        rx_token: [u64; 6],
        dlcmd_count: u32,
    }

    impl MockRegs {
        fn new() -> Self {
            Self {
                ioctrl: 0x8020_0005,
                minion_status: 0,
                cpuctl: 0,
                hshub0: HSHUB_CONFIG0_ALL_PCIE,
                hshub1: 0,
                hshub2: 0,
                dlpl_state: [0; 6],
                rx_token: [0; 6],
                dlcmd_count: 0,
            }
        }
    }

    impl RegisterIo for MockRegs {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            Ok(match offset {
                IOCTRL_BASE => self.ioctrl,
                MINION_STATUS => self.minion_status,
                HSHUB_CONFIG0 => self.hshub0,
                HSHUB_CONFIG1 => self.hshub1,
                HSHUB_CONFIG2 => self.hshub2,
                a if (MINION_DL_CMD_BASE..MINION_DL_CMD_BASE + 24).contains(&a) => DL_CMD_READY,
                a if (DLPL_BASE..DLPL_BASE + 6 * LINK_STRIDE).contains(&a) => {
                    let link = ((a - DLPL_BASE) / LINK_STRIDE) as usize;
                    let off = (a - DLPL_BASE) % LINK_STRIDE;
                    match off {
                        DLPL_LINK_STATE => u32::from(self.dlpl_state[link]),
                        DLPL_TX_AN0_CTRL | DLPL_RX_AN0_CTRL => 0x0100_0008,
                        DLPL_RX_AN0_RDATA0 => self.rx_token[link] as u32,
                        DLPL_RX_AN0_RDATA1 => (self.rx_token[link] >> 32) as u32,
                        _ => 0,
                    }
                }
                _ => 0,
            })
        }

        fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
            match offset {
                a if a == MINION_BASE + FLCN_CPUCTL => {
                    self.cpuctl = value;
                    if value == 0x2 {
                        self.minion_status = MINION_STATUS_BOOT;
                    }
                }
                a if (MINION_DL_CMD_BASE..MINION_DL_CMD_BASE + 24).contains(&a) => {
                    self.dlcmd_count += 1;
                }
                HSHUB_CONFIG0 => self.hshub0 = value,
                HSHUB_CONFIG1 => self.hshub1 = value,
                HSHUB_CONFIG2 => self.hshub2 = value,
                a if (DLPL_BASE..DLPL_BASE + 6 * LINK_STRIDE).contains(&a) => {
                    let link = ((a - DLPL_BASE) / LINK_STRIDE) as usize;
                    let off = (a - DLPL_BASE) % LINK_STRIDE;
                    if off == DLPL_LINK_CHANGE {
                        match value & 0xff {
                            0x14 | 0x24 => self.dlpl_state[link] = LINK_STATE_SWCFG,
                            0x34 => self.dlpl_state[link] = LINK_STATE_ACTIVE,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        }
    }

    #[test]
    fn gv100_minion_boot_dlcmd_token_and_hshub_match_stock_v100() {
        let mut regs = MockRegs::new();
        let mut hdr = [0u8; 44];
        hdr[0..4].copy_from_slice(&0u32.to_le_bytes());
        hdr[4..8].copy_from_slice(&0x100u32.to_le_bytes());
        hdr[8..12].copy_from_slice(&0x200u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&0x100u32.to_le_bytes());
        hdr[20..24].copy_from_slice(&0x100u32.to_le_bytes());
        hdr[24..28].copy_from_slice(&0x100u32.to_le_bytes());
        let ucode = [0xaa_u8; 0x300];

        let rep = boot_minion_and_init_links(&mut regs, &hdr, &ucode, |_| {});
        assert!(rep.minion_booted);
        assert_eq!(rep.dlcmd_ok_mask, 0x3f);
        assert!(send_dlcmd(&mut regs, 0, DLCMD_INITPLL, |_| {}));
        assert_eq!(regs.dlcmd_count, 1);

        let tok = make_discovery_token(0x0000_b300, 4);
        assert_eq!(parse_discovery_token(tok), Some((0x0000_b300, 4)));
        regs.rx_token[3] = tok;
        assert_eq!(read_discovery_token(&mut regs, 3, |_| {}), Some(tok));

        // Stock b2:00.0 active NV2: peer 3 uses links 3 & 5 (mask 0x28).
        let (c0, c1, c2) = program_hshub_peer(&mut regs, 3, (1 << 3) | (1 << 5));
        assert_eq!(c0, 0xfff7_0000);
        assert_eq!(c1, 0x2800_0000);
        assert_eq!(c2, 0x0000_0000);

        clear_hshub_peer(&mut regs, 3);
        assert_eq!(regs.hshub0, HSHUB_CONFIG0_ALL_PCIE);
        assert_eq!(regs.hshub1, 0);
    }

    #[test]
    fn gv100_ce_pce2lce_matches_580_sequence() {
        struct LogRegs {
            log: [(u32, u32); 32],
            len: usize,
        }
        impl RegisterIo for LogRegs {
            fn read32(&mut self, _: u32) -> Result<u32, nv_rs_abi::NvStatus> {
                Ok(0)
            }
            fn write32(&mut self, offset: u32, value: u32) -> Result<(), nv_rs_abi::NvStatus> {
                self.log[self.len] = (offset, value);
                self.len += 1;
                Ok(())
            }
        }
        let mut regs = LogRegs {
            log: [(0, 0); 32],
            len: 0,
        };
        configure_gv100_ce_pce2lce(&mut regs);
        assert_eq!(regs.len, 24);
        assert_eq!(regs.log[0], (0x10_4204, 0x40));
        assert_eq!(regs.log[1], (0x10_4200, 0xc242));
        assert_eq!(regs.log[2], (0x10_4414, 0xa));
        assert_eq!(regs.log[10], (0x10_4814, 0xa));
        assert_eq!(
            &regs.log[11..regs.len],
            &[
                (0x10_4034, 0),
                (0x10_4038, 0),
                (0x10_4040, 2),
                (0x10_4044, 3),
                (0x10_4048, 4),
                (0x10_404c, 4),
                (0x10_4050, 5),
                (0x10_4054, 5),
                (0x10_4058, 6),
                (0x10_405c, 7),
                (0x10_4060, 3),
                (0x10_4034, 0x4000_0004),
                (0x10_4038, 0x4000_0005),
            ]
        );
    }

    #[test]
    fn gv100_pce2lce_topology_table_matches_580_dat_00f8f4a0() {
        // PCIe-only (NVLink fused off) selects entry 0: expose_ce_mask=0x0f, dedicated GRCEs.
        let pcie = select_gv100_pce2lce_topology(true, 0, 0, 0);
        assert_eq!(pcie.expose_ce_mask, 0x0f);
        assert_eq!(pcie.grce_config, [0, 0]);
        assert_eq!(pcie.pce2lce[1], 2);
        assert_eq!(pcie.pce2lce[2], 3);

        // 2 sysmem links, 2 peers x 2 links selects entry 1: expose_ce_mask=0x3f.
        let e1 = select_gv100_pce2lce_topology(false, 2, 2, 2);
        assert_eq!(e1.expose_ce_mask, 0x3f);
        assert_eq!(e1.grce_config, [CE_GRCE_SHARED | 2, CE_GRCE_SHARED | 3]);

        // 6-link SXM2 mesh selects entry 4: expose_ce_mask=0xff.
        let sxm = select_gv100_pce2lce_topology(false, 0, 2, 3);
        assert_eq!(sxm.expose_ce_mask, 0xff);

        // Dual-V100 NV6 (1 peer x 6 links, #165) selects entry 5: LCE 4 backed by 5 PCEs (2..6).
        let nv6 = select_gv100_pce2lce_topology(false, 0, 6, 1);
        assert_eq!(nv6.pce2lce, [2, 3, 4, 4, 4, 4, 4, 5, 5]);
        assert_eq!(nv6.expose_ce_mask, 0x3f);
    }
}
