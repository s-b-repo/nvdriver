//! BIT discovery `_nv000892rm` and header checksum `_nv000890rm`.
use super::rom_validate::SafetyError;
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitLocation {
    pub status: NvStatus,
    pub offset: u32,
}
fn read<const N: usize>(data: &[u8], offset: usize) -> [u8; N] {
    // Original formatted reader zeros an entire scalar on an out-of-image read.
    data.get(offset..offset + N)
        .and_then(|s| s.try_into().ok())
        .unwrap_or([0; N])
}
/// Preserve original preexisting offset behavior, including offset0 as the
/// sentinel. Bounds failed scalar reads return0 exactly as the original reader.
/// Lengths below3 would underflow the original loop bound and are rejected.
pub fn locate(data: &[u8], existing: u32) -> Result<BitLocation, SafetyError> {
    if data.len() < 3 || data.len() > u32::MAX as usize {
        return Err(SafetyError::Bounds);
    }
    let mut offset = existing;
    if data.len() != 3 {
        for index in 0..data.len() - 3 {
            if u16::from_le_bytes(read(data, index)) == 0xb8ff
                && u32::from_le_bytes(read(data, index + 2)) == 0x00544942
            {
                offset = index as u32;
                let bytes = read::<1>(data, index + 8)[0] as usize;
                let checksum = (0..bytes).fold(0u8, |sum, n| {
                    sum.wrapping_add(read::<1>(data, index + n)[0])
                });
                if checksum != 0 {
                    offset = 0;
                }
            }
            if offset != 0 {
                break;
            }
        }
    }
    Ok(BitLocation {
        status: if offset != 0 {
            NvStatus::OK
        } else {
            NvStatus(0xffff)
        },
        offset,
    })
}

/// `_nv000891rm`: BIT B/i version cross-check before the DCB patch decision.
/// The caller supplies the actual current image offset and object+50 gate.
/// Initial formatted-read failure propagates; later record failures become
/// NV_ERR_GENERIC just as the original wrapper specifies.
pub fn check_versions(data: &[u8], offset: u32, read_disabled: bool) -> NvStatus {
    if read_disabled {
        return NvStatus(0x6d);
    }
    let offset = offset as usize;
    let Some(header) = data.get(offset..offset.saturating_add(12)) else {
        return NvStatus(0x37);
    };
    let header_bytes = header[8] as usize;
    let entry_bytes = header[9] as usize;
    let entries = header[10] as usize;
    if entry_bytes < 6 {
        return NvStatus(0x40);
    }
    let format_bytes = if entry_bytes < 8 { 6 } else { 8 };
    let mut bios = None;
    let mut info = None;
    for index in 0..entries {
        let position = offset
            .saturating_add(header_bytes)
            .saturating_add(entry_bytes * index);
        let Some(entry) = data.get(position..position.saturating_add(format_bytes)) else {
            return NvStatus(0xffff);
        };
        if entry[1] < 3 {
            let record_offset = if format_bytes == 6 {
                u16::from_le_bytes([entry[4], entry[5]]) as usize
            } else {
                crate::le::u32(entry, 4) as usize
            };
            let needed = match entry[0] {
                b'B' => 22,
                b'i' => 11,
                _ => 0,
            };
            if needed != 0 {
                let Some(record) = data.get(record_offset..record_offset.saturating_add(needed))
                else {
                    return NvStatus(0xffff);
                };
                let version = crate::le::u32(record, 0);
                if entry[0] == b'B' {
                    bios = Some(version);
                } else {
                    info = Some(version);
                }
            }
        }
        if let (Some(bios), Some(info)) = (bios, info) {
            return if (bios ^ info) & 0xffff0000 == 0 {
                NvStatus::OK
            } else {
                NvStatus(0xffff)
            };
        }
    }
    NvStatus(0xffff)
}

/// Exact `_nv000069rm` (`biosCalculateSizes`): computes `(packed_bytes, unpacked_bytes)`
/// for a VBIOS structure format string (`'b'`, `'s'`, `'w'`, `'d'`, optional decimal count).
pub fn bios_calc_sizes(fmt: &[u8]) -> (u32, u32) {
    let mut i = 0usize;
    let mut packed = 0u32;
    let mut unpacked = 0u32;
    while i < fmt.len() && fmt[i] != 0 {
        let mut count = 0u32;
        if fmt[i].is_ascii_digit() {
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                count = count
                    .wrapping_mul(10)
                    .wrapping_add(u32::from(fmt[i] - b'0'));
                i += 1;
            }
            if count == 0 {
                count = 1;
            }
        } else {
            count = 1;
        }
        if i >= fmt.len() || fmt[i] == 0 {
            break;
        }
        let ch = fmt[i];
        i += 1;
        match ch {
            b'b' | b's' => {
                packed = packed.wrapping_add(count);
                unpacked = unpacked.wrapping_add(count.wrapping_mul(4));
            }
            b'w' => {
                packed = packed.wrapping_add(count.wrapping_mul(2));
                unpacked = unpacked.wrapping_add(count.wrapping_mul(4));
            }
            b'd' => {
                packed = packed.wrapping_add(count.wrapping_mul(4));
                unpacked = unpacked.wrapping_add(count.wrapping_mul(4));
            }
            _ => {}
        }
    }
    (packed, unpacked)
}

/// Exact `_nv000070rm` (`biosUnpackData`): unpacks VBIOS bytes into `u32` fields according to `fmt`.
/// Returns `Ok((unpacked_bytes, field_count))` on success or `Err(NvStatus(0xffff))` on unknown
/// format specifier or truncated input/output buffer.
pub fn bios_unpack_data(fmt: &[u8], src: &[u8], dst: &mut [u32]) -> Result<(u32, u32), NvStatus> {
    let mut fi = 0usize;
    let mut si = 0usize;
    let mut di = 0usize;
    while fi < fmt.len() && fmt[fi] != 0 {
        let mut count = 0u32;
        if fmt[fi].is_ascii_digit() {
            while fi < fmt.len() && fmt[fi].is_ascii_digit() {
                count = count
                    .wrapping_mul(10)
                    .wrapping_add(u32::from(fmt[fi] - b'0'));
                fi += 1;
            }
            if count == 0 {
                count = 1;
            }
        } else {
            count = 1;
        }
        if fi >= fmt.len() || fmt[fi] == 0 {
            return Err(NvStatus(0xffff));
        }
        let ch = fmt[fi];
        fi += 1;
        for _ in 0..count {
            if di >= dst.len() {
                return Err(NvStatus(0xffff));
            }
            let val = match ch {
                b'b' => {
                    let b = *src.get(si).ok_or(NvStatus(0xffff))?;
                    si += 1;
                    u32::from(b)
                }
                b's' => {
                    let b = *src.get(si).ok_or(NvStatus(0xffff))?;
                    si += 1;
                    (b as i8) as i32 as u32
                }
                b'w' => {
                    let s = src.get(si..si + 2).ok_or(NvStatus(0xffff))?;
                    si += 2;
                    u32::from(u16::from_le_bytes([s[0], s[1]]))
                }
                b'd' => {
                    let s = src.get(si..si + 4).ok_or(NvStatus(0xffff))?;
                    si += 4;
                    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
                }
                _ => return Err(NvStatus(0xffff)),
            };
            dst[di] = val;
            di += 1;
        }
    }
    Ok(((di as u32).wrapping_mul(4), di as u32))
}

/// Standard VBIOS BIT token identifiers parsed by `_nv037435rm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BitTokenId {
    /// `0x42` (`'B'`): BIOSDATA (version, OEM version, checksum, build date).
    BiosData = 0x42,
    /// `0x43` (`'C'`): CLOCK pointers (PLL info, VBE mode, clock tables).
    Clock = 0x43,
    /// `0x44` (`'D'`): DFP / Panel pointers.
    Dfp = 0x44,
    /// `0x49` (`'I'`): INIT scripts / devinit pointers.
    Init = 0x49,
    /// `0x4d` (`'M'`): MEMORY pointers (FB strap, memory info/training tables).
    Memory = 0x4d,
    /// `0x50` (`'P'`): PERF pointers (P-state, voltage, power, thermal tables).
    Perf = 0x50,
    /// `0x55` (`'U'`): DISPLAY / TMDS / DP info pointers.
    Display = 0x55,
    /// `0x56` (`'V'`): VIRTUAL_PSTATES / VField pointers.
    Virtual = 0x56,
    /// `0x69` (`'i'`): INTERNAL_USE (board ID, SKU, chip ID, feature flags).
    InternalUse = 0x69,
    /// `0x6d` (`'m'`): MXM_DATA pointers.
    MxmData = 0x6d,
    /// `0x70` (`'p'`): FALCON_DATA (PMU / Devinit / SEC2 ucode lookup table).
    FalconData = 0x70,
}

impl BitTokenId {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0x42 => Some(Self::BiosData),
            0x43 => Some(Self::Clock),
            0x44 => Some(Self::Dfp),
            0x49 => Some(Self::Init),
            0x4d => Some(Self::Memory),
            0x50 => Some(Self::Perf),
            0x55 => Some(Self::Display),
            0x56 => Some(Self::Virtual),
            0x69 => Some(Self::InternalUse),
            0x6d => Some(Self::MxmData),
            0x70 => Some(Self::FalconData),
            _ => None,
        }
    }
}

/// Decoded BIT header (`"1w1d1w4b"`, 12 bytes) matching `_nv037435rm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitHeader {
    pub id: u16,
    pub signature: u32,
    pub bcd_version: u16,
    pub header_size: u8,
    pub token_size: u8,
    pub token_entries: u8,
    pub checksum: u8,
}

/// Decoded BIT token directory entry (`"2b2w"` or `"2b1w1d"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitTokenEntry {
    pub id: u8,
    pub data_version: u8,
    pub data_size: u16,
    pub data_ptr: u32,
}

/// Decoded BIT `'B'` (`0x42`) BIOSDATA record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitBiosData {
    pub bios_version: u32,
    pub oem_version: u8,
    pub bios_checksum: u8,
    pub int15_callbacks_post: u16,
    pub int15_callbacks_system: u16,
    pub board_id: u16,
    pub frame_count: u16,
    pub build_date: [u8; 8],
}

/// Decoded BIT `'P'` (`0x50`) PERF / THERM / POWER table pointers (v1/v2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitPerfPtrs {
    pub perf_table_ptr: u32,
    pub memory_clock_table_ptr: u32,
    pub voltage_table_ptr: u32,
    pub thermal_table_ptr: u32,
    pub power_sensors_ptr: u32,
    pub power_capping_ptr: u32,
}

/// Decoded BIT `'C'` (`0x43`) CLOCK table pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitClockPtrs {
    pub pll_info_ptr: u32,
    pub vbe_mode_pclk_ptr: u32,
    pub clocks_table_ptr: u32,
    pub clock_programming_ptr: u32,
}

/// Decoded BIT `'M'` (`0x4d`) MEMORY table pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitMemoryPtrs {
    pub mem_strap_data_ptr: u32,
    pub mem_strap_xlat_ptr: u32,
    pub mem_info_table_ptr: u32,
    pub mem_training_table_ptr: u32,
}

/// Decoded BIT `'U'` (`0x55`) DISPLAY / DP table pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitDisplayPtrs {
    pub dp_info_table_ptr: u32,
    pub tmds_info_table_ptr: u32,
}

/// Parses the 12-byte BIT header at `offset` (`_nv037435rm`).
pub fn parse_bit_header(data: &[u8], offset: u32) -> Result<BitHeader, NvStatus> {
    let off = offset as usize;
    let hdr = data
        .get(off..off.saturating_add(12))
        .ok_or(NvStatus(0x37))?;
    let id = u16::from_le_bytes([hdr[0], hdr[1]]);
    let signature = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]);
    if id != 0xb8ff || signature != 0x0054_4942 {
        return Err(NvStatus(0x40));
    }
    if hdr[9] < 6 {
        return Err(NvStatus(0x40));
    }
    Ok(BitHeader {
        id,
        signature,
        bcd_version: u16::from_le_bytes([hdr[6], hdr[7]]),
        header_size: hdr[8],
        token_size: hdr[9],
        token_entries: hdr[10],
        checksum: hdr[11],
    })
}

/// Reads the `index`-th BIT token entry (`"2b2w"` when `token_size < 8`, `"2b1w1d"` otherwise).
pub fn read_bit_token(
    data: &[u8],
    bit_offset: u32,
    hdr: &BitHeader,
    index: usize,
) -> Result<BitTokenEntry, NvStatus> {
    if index >= hdr.token_entries as usize {
        return Err(NvStatus(0x37));
    }
    let pos = (bit_offset as usize)
        .saturating_add(hdr.header_size as usize)
        .saturating_add((hdr.token_size as usize).saturating_mul(index));
    let wide = hdr.token_size >= 8;
    let need = if wide { 8 } else { 6 };
    let entry = data
        .get(pos..pos.saturating_add(need))
        .ok_or(NvStatus(0x37))?;
    let data_ptr = if wide {
        u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]])
    } else {
        u32::from(u16::from_le_bytes([entry[4], entry[5]]))
    };
    Ok(BitTokenEntry {
        id: entry[0],
        data_version: entry[1],
        data_size: u16::from_le_bytes([entry[2], entry[3]]),
        data_ptr,
    })
}

/// Finds the first BIT token with `token_id` in the BIT directory at `bit_offset`.
pub fn find_bit_token(
    data: &[u8],
    bit_offset: u32,
    token_id: BitTokenId,
) -> Result<Option<BitTokenEntry>, NvStatus> {
    let hdr = parse_bit_header(data, bit_offset)?;
    for idx in 0..hdr.token_entries as usize {
        let tok = read_bit_token(data, bit_offset, &hdr, idx)?;
        if tok.id == token_id as u8 {
            return Ok(Some(tok));
        }
    }
    Ok(None)
}

/// Decodes a BIT `'B'` (`0x42`) BIOSDATA record at `tok.data_ptr`.
pub fn parse_bit_bios_data(data: &[u8], tok: &BitTokenEntry) -> Result<BitBiosData, NvStatus> {
    if tok.id != BitTokenId::BiosData as u8 {
        return Err(NvStatus(0x40));
    }
    let off = tok.data_ptr as usize;
    let rec = data
        .get(off..off.saturating_add(22))
        .ok_or(NvStatus(0x37))?;
    let mut build_date = [0u8; 8];
    build_date.copy_from_slice(&rec[14..22]);
    Ok(BitBiosData {
        bios_version: u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]),
        oem_version: rec[4],
        bios_checksum: rec[5],
        int15_callbacks_post: u16::from_le_bytes([rec[6], rec[7]]),
        int15_callbacks_system: u16::from_le_bytes([rec[8], rec[9]]),
        board_id: u16::from_le_bytes([rec[10], rec[11]]),
        frame_count: u16::from_le_bytes([rec[12], rec[13]]),
        build_date,
    })
}

/// Decodes BIT `'P'` (`0x50`) PERF/THERM/POWER table pointers (`_nv037435rm`).
pub fn parse_bit_perf_ptrs(data: &[u8], tok: &BitTokenEntry) -> Result<BitPerfPtrs, NvStatus> {
    if tok.id != BitTokenId::Perf as u8 {
        return Err(NvStatus(0x40));
    }
    let off = tok.data_ptr as usize;
    let sz = tok.data_size as usize;
    let rec = data
        .get(off..off.saturating_add(sz))
        .ok_or(NvStatus(0x37))?;
    let rd_u32 = |pos: usize| -> u32 {
        rec.get(pos..pos + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .unwrap_or(0)
    };
    if tok.data_version >= 2 {
        Ok(BitPerfPtrs {
            perf_table_ptr: rd_u32(0),
            memory_clock_table_ptr: rd_u32(4),
            voltage_table_ptr: rd_u32(16),
            thermal_table_ptr: rd_u32(28),
            power_sensors_ptr: rd_u32(36),
            power_capping_ptr: rd_u32(40),
        })
    } else {
        Ok(BitPerfPtrs {
            perf_table_ptr: rd_u32(0),
            memory_clock_table_ptr: rd_u32(4),
            voltage_table_ptr: rd_u32(12),
            thermal_table_ptr: rd_u32(16),
            power_sensors_ptr: 0,
            power_capping_ptr: 0,
        })
    }
}

/// Decodes BIT `'C'` (`0x43`) CLOCK table pointers.
pub fn parse_bit_clock_ptrs(data: &[u8], tok: &BitTokenEntry) -> Result<BitClockPtrs, NvStatus> {
    if tok.id != BitTokenId::Clock as u8 {
        return Err(NvStatus(0x40));
    }
    let off = tok.data_ptr as usize;
    let sz = tok.data_size as usize;
    let rec = data
        .get(off..off.saturating_add(sz))
        .ok_or(NvStatus(0x37))?;
    let rd_u32 = |pos: usize| -> u32 {
        rec.get(pos..pos + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .unwrap_or(0)
    };
    Ok(BitClockPtrs {
        pll_info_ptr: rd_u32(0),
        vbe_mode_pclk_ptr: rd_u32(4),
        clocks_table_ptr: rd_u32(8),
        clock_programming_ptr: rd_u32(12),
    })
}

/// Decodes BIT `'M'` (`0x4d`) MEMORY table pointers.
pub fn parse_bit_memory_ptrs(data: &[u8], tok: &BitTokenEntry) -> Result<BitMemoryPtrs, NvStatus> {
    if tok.id != BitTokenId::Memory as u8 {
        return Err(NvStatus(0x40));
    }
    let off = tok.data_ptr as usize;
    let sz = tok.data_size as usize;
    let rec = data
        .get(off..off.saturating_add(sz))
        .ok_or(NvStatus(0x37))?;
    let rd_u32 = |pos: usize| -> u32 {
        rec.get(pos..pos + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .unwrap_or(0)
    };
    Ok(BitMemoryPtrs {
        mem_strap_data_ptr: rd_u32(0),
        mem_strap_xlat_ptr: rd_u32(4),
        mem_info_table_ptr: rd_u32(8),
        mem_training_table_ptr: rd_u32(12),
    })
}

/// Decodes BIT `'U'` (`0x55`) DISPLAY / DP table pointers.
pub fn parse_bit_display_ptrs(
    data: &[u8],
    tok: &BitTokenEntry,
) -> Result<BitDisplayPtrs, NvStatus> {
    if tok.id != BitTokenId::Display as u8 {
        return Err(NvStatus(0x40));
    }
    let off = tok.data_ptr as usize;
    let sz = tok.data_size as usize;
    let rec = data
        .get(off..off.saturating_add(sz))
        .ok_or(NvStatus(0x37))?;
    let rd_u32 = |pos: usize| -> u32 {
        rec.get(pos..pos + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .unwrap_or(0)
    };
    Ok(BitDisplayPtrs {
        dp_info_table_ptr: rd_u32(0),
        tmds_info_table_ptr: rd_u32(4),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Case {
        spec: [u32; 6],
        status: u32,
        offset: u32,
    }
    include!("rom_bit_vectors.rs");
    struct VersionCase {
        spec: [u32; 13],
        status: u32,
    }
    include!("rom_bit_version_vectors.rs");
    #[test]
    fn original_scan_checksum_and_existing_offset_match() {
        for (index, case) in BIT_CASES.iter().enumerate() {
            let [size, pos, good, length, existing, second] = case.spec;
            let mut data = [0x11u8; 512];
            for (position, valid) in [(pos, good), (second, 1)] {
                if position == u32::MAX {
                    continue;
                }
                let p = position as usize;
                data[p..p + 6].copy_from_slice(&[0xff, 0xb8, 0x42, 0x49, 0x54, 0]);
                data[p + 8] = length as u8;
                if length >= 7 {
                    data[p + 6] = 0;
                    let sum = data[p..p + length as usize]
                        .iter()
                        .fold(0u8, |sum, b| sum.wrapping_add(*b));
                    data[p + 6] = 0u8.wrapping_sub(sum).wrapping_add(u8::from(valid == 0));
                }
            }
            let actual = locate(&data[..size as usize], existing).unwrap();
            assert_eq!(
                actual,
                BitLocation {
                    status: NvStatus(case.status),
                    offset: case.offset
                },
                "case {index} {:?}",
                case.spec
            );
        }
    }
    #[test]
    fn original_underflow_lengths_are_explicitly_rejected() {
        for bytes in 0..3 {
            assert_eq!(locate(&[0; 3][..bytes], 1), Err(SafetyError::Bounds));
        }
    }
    #[test]
    fn original_b_and_i_gate_statuses_match() {
        for (index, case) in VERSION_CASES.iter().enumerate() {
            let [declared, table, header_bytes, entry_bytes, count, order, bversion, iversion, btoken, itoken, boff, ioff, disabled] =
                case.spec;
            let mut data = [0u8; 1024];
            let table = table as usize;
            data[table + 8..table + 11].copy_from_slice(&[
                header_bytes as u8,
                entry_bytes as u8,
                count as u8,
            ]);
            let ids = match order {
                0 => *b"BiB",
                1 => *b"iBi",
                2 => *b"xyB",
                3 => [b'B'; 3],
                _ => *b"BiB",
            };
            for (entry, id) in ids.iter().copied().enumerate().take(count as usize) {
                let position = table + header_bytes as usize + entry_bytes as usize * entry;
                let version = if id == b'B' { btoken } else { itoken };
                let pointer = if id == b'B' { boff } else { ioff };
                data[position..position + 4].copy_from_slice(&[
                    id,
                    version as u8,
                    if id == b'B' { 22 } else { 11 },
                    0,
                ]);
                if entry_bytes < 8 {
                    data[position + 4..position + 6]
                        .copy_from_slice(&(pointer as u16).to_le_bytes());
                } else {
                    data[position + 4..position + 8].copy_from_slice(&pointer.to_le_bytes());
                }
            }
            if boff as usize + 22 <= data.len() {
                data[boff as usize..boff as usize + 4].copy_from_slice(&bversion.to_le_bytes());
            }
            if ioff as usize + 11 <= data.len() {
                data[ioff as usize..ioff as usize + 4].copy_from_slice(&iversion.to_le_bytes());
            }
            assert_eq!(
                check_versions(&data[..declared as usize], table as u32, disabled != 0).0,
                case.status,
                "case {index} {:?}",
                case.spec
            );
        }
    }

    #[test]
    fn bios_calc_sizes_and_unpack_match_nv000069rm_and_nv000070rm() {
        assert_eq!(bios_calc_sizes(b"1w1d1w4b"), (12, 28));
        assert_eq!(bios_calc_sizes(b"2b2w"), (6, 16));
        assert_eq!(bios_calc_sizes(b"2b1w1d"), (8, 16));
        assert_eq!(bios_calc_sizes(b"4b1w"), (6, 20));
        assert_eq!(bios_calc_sizes(b"1d1w"), (6, 8));
        assert_eq!(bios_calc_sizes(b"2s"), (2, 8));

        let raw = [0x80u8, 0x7f, 0x34, 0x12, 0x78, 0x56, 0x34, 0x12];
        let mut out = [0u32; 4];
        let (bytes, count) = bios_unpack_data(b"1s1b1w1d", &raw, &mut out).unwrap();
        assert_eq!((bytes, count), (16, 4));
        assert_eq!(out, [0xffff_ff80, 0x7f, 0x1234, 0x1234_5678]);
        assert_eq!(
            bios_unpack_data(b"1q", &raw, &mut out),
            Err(NvStatus(0xffff))
        );
    }

    #[test]
    fn bit_tokens_and_table_ptrs_decode_cleanly() {
        let mut rom = [0u8; 512];
        // BIT header at 0x20: 12B header, 6B token entries, 5 entries
        rom[0x20..0x2c].copy_from_slice(&[
            0xff, 0xb8, b'B', b'I', b'T', 0x00, 0x00, 0x01, 12, 6, 5, 0x00,
        ]);
        // Tokens: 'B' (0x42), 'C' (0x43), 'M' (0x4d), 'P' (0x50), 'U' (0x55)
        let tokens: [(u8, u8, u16, u16); 5] = [
            (0x42, 1, 22, 0x80),
            (0x43, 2, 16, 0xa0),
            (0x4d, 2, 16, 0xc0),
            (0x50, 2, 44, 0xe0),
            (0x55, 1, 8, 0x120),
        ];
        for (i, (id, ver, sz, ptr)) in tokens.iter().enumerate() {
            let p = 0x2c + i * 6;
            rom[p] = *id;
            rom[p + 1] = *ver;
            rom[p + 2..p + 4].copy_from_slice(&sz.to_le_bytes());
            rom[p + 4..p + 6].copy_from_slice(&ptr.to_le_bytes());
        }
        // 'B' BIOSDATA at 0x80
        rom[0x80..0x84].copy_from_slice(&0x8800_1234u32.to_le_bytes());
        rom[0x84] = 0x02;
        rom[0x8a..0x8c].copy_from_slice(&0x0503u16.to_le_bytes());
        rom[0x8e..0x96].copy_from_slice(b"04/12/18");
        // 'C' CLOCK at 0xa0
        rom[0xa0..0xa4].copy_from_slice(&0x1000u32.to_le_bytes());
        rom[0xa8..0xac].copy_from_slice(&0x2000u32.to_le_bytes());
        // 'M' MEMORY at 0xc0
        rom[0xc8..0xcc].copy_from_slice(&0x3000u32.to_le_bytes());
        // 'P' PERF v2 at 0xe0
        rom[0xe0..0xe4].copy_from_slice(&0x4000u32.to_le_bytes());
        rom[0xfc..0x100].copy_from_slice(&0x5000u32.to_le_bytes());
        rom[0x108..0x10c].copy_from_slice(&0x6000u32.to_le_bytes());
        // 'U' DISPLAY at 0x120
        rom[0x120..0x124].copy_from_slice(&0x7000u32.to_le_bytes());

        let tok_b = find_bit_token(&rom, 0x20, BitTokenId::BiosData)
            .unwrap()
            .unwrap();
        let b = parse_bit_bios_data(&rom, &tok_b).unwrap();
        assert_eq!(b.bios_version, 0x8800_1234);
        assert_eq!(b.board_id, 0x0503);
        assert_eq!(&b.build_date, b"04/12/18");

        let tok_c = find_bit_token(&rom, 0x20, BitTokenId::Clock)
            .unwrap()
            .unwrap();
        let c = parse_bit_clock_ptrs(&rom, &tok_c).unwrap();
        assert_eq!(c.pll_info_ptr, 0x1000);
        assert_eq!(c.clocks_table_ptr, 0x2000);

        let tok_m = find_bit_token(&rom, 0x20, BitTokenId::Memory)
            .unwrap()
            .unwrap();
        assert_eq!(
            parse_bit_memory_ptrs(&rom, &tok_m)
                .unwrap()
                .mem_info_table_ptr,
            0x3000
        );

        let tok_p = find_bit_token(&rom, 0x20, BitTokenId::Perf)
            .unwrap()
            .unwrap();
        let p = parse_bit_perf_ptrs(&rom, &tok_p).unwrap();
        assert_eq!(p.perf_table_ptr, 0x4000);
        assert_eq!(p.thermal_table_ptr, 0x5000);
        assert_eq!(p.power_capping_ptr, 0x6000);

        let tok_u = find_bit_token(&rom, 0x20, BitTokenId::Display)
            .unwrap()
            .unwrap();
        assert_eq!(
            parse_bit_display_ptrs(&rom, &tok_u)
                .unwrap()
                .dp_info_table_ptr,
            0x7000
        );
    }
}
