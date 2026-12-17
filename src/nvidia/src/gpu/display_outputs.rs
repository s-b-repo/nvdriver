//! VBIOS DCB 4.x board display-output and connector enumeration (Issue #189).
//!
//! Walks the VBIOS DCB header and 8-byte device entry table using the 580-parity
//! decoders in [`super::rom_dcb`] (`_nv000066rm`, `_nv021849rm`, `_nv060138rm`),
//! optionally pairing each display output with its physical connector entry from
//! the DCB connector table.

use super::display::DisplayProfile;
use super::rom_dcb::{self, Dcb4xDeviceEntry, DcbConnectorEntry, DcbDeviceType};
use nv_rs_abi::NvStatus;

/// Maximum outputs tracked per display head group (matches `NVKMS_MAX_CONNECTORS_PER_DISP`).
pub const MAX_BOARD_OUTPUTS: usize = 16;

/// `NV_ERR_BUFFER_TOO_SMALL` (0x03) — DCB contains more outputs than `MAX_BOARD_OUTPUTS`.
pub const NV_ERR_BUFFER_TOO_SMALL: NvStatus = NvStatus(0x03);
/// `NV_ERR_INVALID_DATA` (0x25) — malformed DCB header, signature, or entry size.
pub const NV_ERR_INVALID_DATA: NvStatus = NvStatus(0x25);
/// `NV_ERR_INVALID_OFFSET` (0x37) — DCB offset or table extends past the VBIOS image.
pub const NV_ERR_INVALID_OFFSET: NvStatus = NvStatus(0x37);
/// `NV_ERR_INVALID_STATE` (0x40) — DCB claims a display head beyond the silicon profile.
pub const NV_ERR_INVALID_STATE: NvStatus = NvStatus(0x40);

/// DCB 4.x signature (`"DCBN"` / `0x4edcbdcb`).
const DCB_SIGNATURE: u32 = 0x4edc_bdcb;

/// One enumerated physical display output on a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayOutput {
    pub entry: Dcb4xDeviceEntry,
    pub connector: Option<DcbConnectorEntry>,
}

impl DisplayOutput {
    pub const fn device_type(&self) -> Option<DcbDeviceType> {
        self.entry.device_type()
    }

    pub const fn is_dp(&self) -> bool {
        matches!(self.entry.device_type(), Some(DcbDeviceType::Dp))
    }

    pub const fn is_tmds(&self) -> bool {
        matches!(self.entry.device_type(), Some(DcbDeviceType::Tmds))
    }

    pub const fn is_lvds(&self) -> bool {
        matches!(self.entry.device_type(), Some(DcbDeviceType::Lvds))
    }
}

/// Complete set of physical display outputs enumerated from a board's VBIOS DCB table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardOutputs {
    outputs: [Option<DisplayOutput>; MAX_BOARD_OUTPUTS],
    count: usize,
    distinct_connectors: usize,
}

impl BoardOutputs {
    /// Empty (headless) board output set.
    pub const fn headless() -> Self {
        Self {
            outputs: [None; MAX_BOARD_OUTPUTS],
            count: 0,
            distinct_connectors: 0,
        }
    }

    /// Returns `true` when the board has zero physical display outputs (e.g. datacenter SKU).
    pub const fn is_headless(&self) -> bool {
        self.count == 0
    }

    /// Number of enumerated DCB display device entries.
    pub const fn output_count(&self) -> usize {
        self.count
    }

    /// Number of distinct physical connector indices referenced by the board's outputs.
    pub const fn connector_count(&self) -> usize {
        self.distinct_connectors
    }

    /// Returns the `index`-th enumerated output, if present.
    pub const fn get(&self, index: usize) -> Option<DisplayOutput> {
        if index < self.count {
            self.outputs[index]
        } else {
            None
        }
    }

    /// Enumerates all display outputs from `image` starting at `dcb_offset`.
    ///
    /// Matches stock 580.178.04 DCB 4.x parsing (`_nv000066rm` + `_nv021849rm`):
    /// - Rejects out-of-bounds offsets with [`NV_ERR_INVALID_OFFSET`].
    /// - Rejects invalid DCB versions, signatures (`!= 0x4edcbdcb`), or non-8-byte
    ///   device entries with [`NV_ERR_INVALID_DATA`].
    /// - Skips `Dcb4xDeviceEntry::is_skip()` (`dev_type == 0xf`) entries and
    ///   terminates cleanly on `Dcb4xDeviceEntry::is_eol()` (`dev_type == 0xe`) or
    ///   an all-zero path word (`raw_path == 0`).
    /// - Optionally decodes the DCB connector table when present and pairs each
    ///   output's `connector_index` with its [`DcbConnectorEntry`].
    pub fn enumerate(image: &[u8], dcb_offset: u32) -> Result<Self, NvStatus> {
        if (dcb_offset as usize) >= image.len() {
            return Err(NV_ERR_INVALID_OFFSET);
        }
        let mut hdr = [0u8; 60];
        let st = rom_dcb::parse_header(image, dcb_offset, &mut hdr)
            .map_err(|_| NV_ERR_INVALID_OFFSET)?;
        if st == NV_ERR_INVALID_OFFSET {
            return Err(NV_ERR_INVALID_OFFSET);
        }
        if st != NvStatus::OK {
            return Err(NV_ERR_INVALID_DATA);
        }
        let sig = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
        if sig != DCB_SIGNATURE {
            return Err(NV_ERR_INVALID_DATA);
        }
        let hdr_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let entry_count = usize::from(hdr[4]);
        let entry_size = usize::from(hdr[5]);
        if entry_count > 0 && entry_size != 8 {
            return Err(NV_ERR_INVALID_DATA);
        }

        // Optional DCB 4.x connector table pointer (DCB header bytes 20..22 -> values[11] -> hdr[36..40]).
        let conn_ptr = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]) as usize;
        let connectors = parse_connector_table(image, conn_ptr);

        let entries_start = (dcb_offset as usize)
            .checked_add(hdr_len)
            .ok_or(NV_ERR_INVALID_OFFSET)?;

        let mut out = Self::headless();
        let mut seen_conn_mask: u16 = 0;

        for i in 0..entry_count {
            let off = entries_start
                .checked_add(i.saturating_mul(8))
                .ok_or(NV_ERR_INVALID_OFFSET)?;
            let end = off.checked_add(8).ok_or(NV_ERR_INVALID_OFFSET)?;
            let slice = image.get(off..end).ok_or(NV_ERR_INVALID_OFFSET)?;
            let raw_path = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            let raw_caps = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]);
            if raw_path == 0 {
                break;
            }
            let entry = Dcb4xDeviceEntry::decode(raw_path, raw_caps);
            if entry.is_eol() {
                break;
            }
            if entry.is_skip() {
                continue;
            }
            if out.count >= MAX_BOARD_OUTPUTS {
                return Err(NV_ERR_BUFFER_TOO_SMALL);
            }
            let conn = connectors
                .get(usize::from(entry.connector_index))
                .copied()
                .flatten();
            out.outputs[out.count] = Some(DisplayOutput {
                entry,
                connector: conn,
            });
            out.count += 1;
            if entry.connector_index < 16 {
                seen_conn_mask |= 1u16 << entry.connector_index;
            }
        }
        out.distinct_connectors = seen_conn_mask.count_ones() as usize;
        Ok(out)
    }

    /// Verifies that no enumerated output claims a head index `>= profile.max_heads`.
    pub fn validate_heads(&self, profile: &DisplayProfile) -> Result<(), NvStatus> {
        let allowed_mask: u8 = if profile.max_heads >= 8 {
            0xff
        } else {
            (1u8 << profile.max_heads).wrapping_sub(1)
        };
        for output in self.outputs.iter().take(self.count).flatten() {
            if (output.entry.head_mask & !allowed_mask) != 0 {
                return Err(NV_ERR_INVALID_STATE);
            }
        }
        Ok(())
    }
}

/// Decodes the optional DCB 4.x connector table (`version`, `hdr_size`, `entry_count`, `entry_size`).
fn parse_connector_table(
    image: &[u8],
    conn_ptr: usize,
) -> [Option<DcbConnectorEntry>; MAX_BOARD_OUTPUTS] {
    let mut table = [None; MAX_BOARD_OUTPUTS];
    if conn_ptr == 0 || conn_ptr.saturating_add(4) > image.len() {
        return table;
    }
    if image[conn_ptr] == 0 {
        return table;
    }
    let hdr_size = usize::from(image[conn_ptr + 1]);
    let count = usize::from(image[conn_ptr + 2]);
    let entry_size = usize::from(image[conn_ptr + 3]);
    if hdr_size < 4 || entry_size != 4 {
        return table;
    }
    let start = match conn_ptr.checked_add(hdr_size) {
        Some(v) => v,
        None => return table,
    };
    for (i, slot) in table.iter_mut().enumerate().take(count) {
        let off = start.saturating_add(i * 4);
        if let Some(b) = image.get(off..off + 4) {
            let entry = DcbConnectorEntry::decode(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            if !entry.is_skip() {
                *slot = Some(entry);
            }
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::chip_arch::ArchFamily;
    use crate::gpu::display::DisplayProfile;

    fn make_dcb41_image(entries: &[(u32, u32)], conn_entries: &[u32]) -> [u8; 512] {
        let mut img = [0u8; 512];
        let dcb_off = 64usize;
        let hdr_len = 25u8;
        let conn_off = 320usize;
        // DCB 4.1 header
        img[dcb_off] = 0x41; // version
        img[dcb_off + 1] = hdr_len; // header size
        img[dcb_off + 2] = entries.len() as u8; // entry count
        img[dcb_off + 3] = 8; // entry size
                              // offset 4..6: I2C table ptr (0)
                              // offset 6..10: signature 0x4edcbdcb
        img[dcb_off + 6..dcb_off + 10].copy_from_slice(&DCB_SIGNATURE.to_le_bytes());
        // offset 20..22: connector table ptr (values[9] in parse_header)
        if !conn_entries.is_empty() {
            img[dcb_off + 20..dcb_off + 22].copy_from_slice(&(conn_off as u16).to_le_bytes());
            img[conn_off] = 0x40;
            img[conn_off + 1] = 4;
            img[conn_off + 2] = conn_entries.len() as u8;
            img[conn_off + 3] = 4;
            for (i, &w) in conn_entries.iter().enumerate() {
                let p = conn_off + 4 + i * 4;
                img[p..p + 4].copy_from_slice(&w.to_le_bytes());
            }
        }
        let start = dcb_off + usize::from(hdr_len);
        for (i, &(path, caps)) in entries.iter().enumerate() {
            let p = start + i * 8;
            img[p..p + 4].copy_from_slice(&path.to_le_bytes());
            img[p + 4..p + 8].copy_from_slice(&caps.to_le_bytes());
        }
        img
    }

    fn dcb_path(dev_type: u32, i2c: u32, head_mask: u32, conn_idx: u32, or_mask: u32) -> u32 {
        (dev_type & 0xf)
            | ((i2c & 0xf) << 4)
            | ((head_mask & 0xf) << 8)
            | ((conn_idx & 0xf) << 12)
            | ((or_mask & 0xf) << 24)
    }

    #[test]
    fn enumerates_four_connector_consumer_card() {
        let entries = [
            (dcb_path(6, 0, 0xf, 0, 0x1), 0x10), // DP on conn 0
            (dcb_path(6, 1, 0xf, 1, 0x2), 0x10), // DP on conn 1
            (dcb_path(6, 2, 0xf, 2, 0x4), 0x10), // DP on conn 2
            (dcb_path(2, 3, 0xf, 3, 0x8), 0x10), // HDMI/TMDS on conn 3
            (0x0000_000e, 0),                    // EOL
        ];
        // Connector types: 0x46 = DP (loc 3, Hotplug C = bit 16), 0x61 = HDMI-A (loc 0, Hotplug A = bit 12)
        let conns = [0x0001_0346, 0x0000_1146, 0x0000_2246, 0x0000_1061];
        let img = make_dcb41_image(&entries, &conns);
        let board = BoardOutputs::enumerate(&img, 64).expect("valid consumer DCB");
        assert!(!board.is_headless());
        assert_eq!(board.output_count(), 4);
        assert_eq!(board.connector_count(), 4);
        let conn0 = board.get(0).unwrap().connector.unwrap();
        assert!(board.get(0).unwrap().is_dp());
        assert_eq!(conn0.connector_type, 0x46);
        assert_eq!(conn0.location, 3);
        assert_eq!(conn0.hotplug_mask, 0x04);
        let conn3 = board.get(3).unwrap().connector.unwrap();
        assert!(board.get(3).unwrap().is_tmds());
        assert_eq!(conn3.connector_type, 0x61);
        assert_eq!(conn3.location, 0);
        assert_eq!(conn3.hotplug_mask, 0x01);
        assert_eq!(
            board.validate_heads(&DisplayProfile::for_family(ArchFamily::Ampere)),
            Ok(())
        );
    }

    #[test]
    fn skips_type_f_and_stops_on_type_e() {
        let entries = [
            (dcb_path(6, 0, 0x1, 0, 0x1), 0x10), // DP
            (0x0000_000f, 0),                    // Skip (0xf)
            (dcb_path(2, 1, 0x2, 1, 0x2), 0x10), // TMDS
            (0x0000_000e, 0),                    // EOL (0xe)
            (dcb_path(6, 2, 0x4, 2, 0x4), 0x10), // After EOL — must not be read
        ];
        let img = make_dcb41_image(&entries, &[]);
        let board = BoardOutputs::enumerate(&img, 64).expect("valid DCB");
        assert_eq!(board.output_count(), 2);
        assert!(board.get(0).unwrap().is_dp());
        assert!(board.get(1).unwrap().is_tmds());
    }

    #[test]
    fn enumerates_headless_datacenter_sku() {
        let entries = [(0x0000_000e, 0)];
        let img = make_dcb41_image(&entries, &[]);
        let board = BoardOutputs::enumerate(&img, 64).expect("valid headless DCB");
        assert!(board.is_headless());
        assert_eq!(board.output_count(), 0);
        assert_eq!(board.connector_count(), 0);
    }

    /// GK208M (Toshiba L50-A0329) live-logged DCB shape (trials 229-231,
    /// notes 4c470400-40b): version 0x40, header len 27, entry count 0,
    /// connector table version 0x40 / hdr 5 / count 0 / size 4. The board
    /// VBIOS describes zero display outputs — Intel owns every connector on
    /// this muxless Optimus unit, so the NVIDIA side must stay headless.
    fn make_toshiba_gk208_dcb() -> [u8; 512] {
        let mut img = [0u8; 512];
        let dcb = 64usize;
        img[dcb] = 0x40; // version 4.0 (live: 0x40)
        img[dcb + 1] = 27; // header length (live: 27)
        img[dcb + 2] = 0; // entry count (live: 0)
        img[dcb + 3] = 8; // entry size (live: 8)
        img[dcb + 6..dcb + 10].copy_from_slice(&DCB_SIGNATURE.to_le_bytes());
        // Connector table ptr at DCB+20 (live: 0x6514), valid header with 0.
        let conn = 320usize;
        img[dcb + 20..dcb + 22].copy_from_slice(&(conn as u16).to_le_bytes());
        img[conn] = 0x40;
        img[conn + 1] = 5;
        img[conn + 2] = 0;
        img[conn + 3] = 4;
        img
    }

    #[test]
    fn toshiba_gk208_dcb_is_headless_with_empty_connector_table() {
        let img = make_toshiba_gk208_dcb();
        let board = BoardOutputs::enumerate(&img, 64).expect("valid GK208M DCB");
        assert!(board.is_headless());
        assert_eq!(board.output_count(), 0);
        assert_eq!(board.connector_count(), 0);
        // Kepler profile: zero output descriptors means display_present
        // stays 0 (caps honesty, commit 4cb6be9a).
        let prof = DisplayProfile::for_family(ArchFamily::Kepler);
        assert_eq!(prof.disp_class, 0);
        assert_eq!(
            board.validate_heads(&prof),
            Ok(()),
            "zero outputs never claim a head"
        );
        // The header we generate matches the live-logged words exactly.
        let mut hdr = [0u8; 60];
        assert_eq!(
            rom_dcb::parse_header(&img, 64, &mut hdr),
            Ok(NvStatus::OK)
        );
        assert_eq!(u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]), 27);
        assert_eq!(hdr[4], 0);
        assert_eq!(hdr[5], 8);
        assert_eq!(
            u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]),
            320
        );
    }

    #[test]
    fn rejects_invalid_offsets_signatures_and_excess_heads() {
        let img = [0u8; 64];
        assert_eq!(
            BoardOutputs::enumerate(&img, 64),
            Err(NV_ERR_INVALID_OFFSET)
        );
        assert_eq!(BoardOutputs::enumerate(&img, 0), Err(NV_ERR_INVALID_DATA));

        // Claim head 3 (bit 3 = 0x8) on a 2-head profile
        let entries = [(dcb_path(6, 0, 0x8, 0, 0x1), 0x10)];
        let img2 = make_dcb41_image(&entries, &[]);
        let board = BoardOutputs::enumerate(&img2, 64).expect("valid DCB");
        let mut two_head = DisplayProfile::for_family(ArchFamily::Volta);
        two_head.max_heads = 2;
        assert_eq!(board.validate_heads(&two_head), Err(NV_ERR_INVALID_STATE));
    }

    #[test]
    fn rejects_output_table_overflow() {
        let mut entries = [(0u32, 0u32); MAX_BOARD_OUTPUTS + 1];
        for (i, slot) in entries.iter_mut().enumerate() {
            *slot = (dcb_path(6, (i & 0xf) as u32, 0x1, 0, 0x1), 0x10);
        }
        let img = make_dcb41_image(&entries, &[]);
        assert_eq!(
            BoardOutputs::enumerate(&img, 64),
            Err(NV_ERR_BUFFER_TOO_SMALL)
        );
    }

    #[test]
    fn ignores_disabled_connector_table_version_zero() {
        let entries = [(dcb_path(6, 0, 0x1, 0, 0x1), 0x10), (0x0000_000e, 0)];
        let conns = [0x0010_0046];
        let mut img = make_dcb41_image(&entries, &conns);
        // DCB 4.x spec: connector table version 0 disables the table.
        img[320] = 0;
        let board = BoardOutputs::enumerate(&img, 64).expect("valid DCB");
        assert_eq!(board.output_count(), 1);
        assert_eq!(board.get(0).unwrap().connector, None);
    }
}
