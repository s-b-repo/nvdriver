//! Candidate delta transformation `_nv059879rm` and `_nv060161rm` children.
//! Actual selected GPU register routing is required; no source is published.
use super::rom_validate::SafetyError;
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Safety(SafetyError),
    Register(NvStatus),
}
impl From<SafetyError> for Error {
    fn from(value: SafetyError) -> Self {
        Self::Safety(value)
    }
}
/// Value from the actual GPU+1e78 direct/indirect register route selected by
/// original060162. Implementations must own access policy, locks and lifetime.
pub trait Registers {
    fn read_selected(&mut self, address: u32) -> Result<u32, NvStatus>;
}
fn range(data: &[u8], declared: usize, offset: usize, bytes: usize) -> Result<&[u8], Error> {
    let end = offset.checked_add(bytes).ok_or(SafetyError::Bounds)?;
    if end > declared {
        return Err(SafetyError::Bounds.into());
    }
    data.get(offset..end).ok_or(SafetyError::Bounds.into())
}
fn word(data: &[u8], declared: usize, offset: usize) -> Result<u16, Error> {
    Ok(crate::le::u16(range(data, declared, offset, 2)?, 0))
}
fn dword(data: &[u8], declared: usize, offset: usize) -> Result<u32, Error> {
    Ok(crate::le::u32(range(data, declared, offset, 4)?, 0))
}
fn write(data: &mut [u8], offset: usize, bytes: &[u8]) -> Result<(), Error> {
    let end = offset.checked_add(bytes.len()).ok_or(SafetyError::Bounds)?;
    data.get_mut(offset..end)
        .ok_or(SafetyError::Bounds)?
        .copy_from_slice(bytes);
    Ok(())
}
fn table_span(data: &[u8], declared: usize, base: usize) -> Result<usize, Error> {
    let header = range(data, declared, base, 3)?;
    Ok(3 + header[1] as usize * header[2] as usize)
}
fn condition_value<R: Registers>(
    data: &[u8],
    declared: usize,
    base: usize,
    id: u8,
    registers: &mut R,
) -> Result<u32, Error> {
    let first = range(data, declared, base, 3)?;
    let first_stride = first[1] as usize;
    let second = base
        .checked_add(table_span(data, declared, base)?)
        .ok_or(SafetyError::Bounds)?;
    let header = range(data, declared, second, 3)?;
    let mut value = 0u32;
    for index in 0..header[2] as usize {
        let item = range(data, declared, second + 3 + index * header[1] as usize, 3)?;
        if item[0] != id {
            continue;
        }
        let selector = u16::from_le_bytes([item[1], item[2]]);
        let definition = range(
            data,
            declared,
            base + 3 + ((selector >> 10) & 0x3f) as usize * first_stride,
            13,
        )?;
        let address = crate::le::u32(definition, 1);
        let register = registers.read_selected(address).map_err(Error::Register)?;
        let start = (selector & 31) as u8;
        let end = ((selector >> 5) & 31) as u8;
        let width = end.wrapping_sub(start).wrapping_add(1);
        let mask = u32::MAX >> ((32u8.wrapping_sub(width)) & 31);
        value = (register >> start) & mask | value.wrapping_shl(u32::from(width & 31));
    }
    Ok(value)
}
fn apply_delta(data: &mut [u8], declared: usize, start: usize, bytes: usize) -> Result<(), Error> {
    let end = start.checked_add(bytes).ok_or(SafetyError::Bounds)?;
    let mut source = start;
    let mut destination = 0usize;
    while source < end {
        let header = range(data, declared, source, 2)?;
        let skip = header[0];
        let run = if header[1] == 0 {
            256
        } else {
            header[1] as usize
        };
        let (skip, payload) = if skip == 0xff {
            (word(data, declared, source + 2)? as usize, source + 4)
        } else {
            (skip as usize, source + 2)
        };
        destination = destination.checked_add(skip).ok_or(SafetyError::Bounds)?;
        // Original reads/writes each byte in order, even on overlapping regions.
        for index in 0..run {
            let byte = range(data, declared, payload + index, 1)?[0];
            write(data, destination + index, &[byte])?;
        }
        destination = destination.checked_add(run).ok_or(SafetyError::Bounds)?;
        source = payload.checked_add(run).ok_or(SafetyError::Bounds)?;
    }
    Ok(())
}
fn find_patch_pointer(data: &[u8], declared: usize, bit: usize) -> Result<Option<usize>, Error> {
    let Ok(header) = range(data, declared, bit, 12) else {
        return Ok(None);
    };
    let stride = header[9] as usize;
    if stride < 6 {
        return Ok(None);
    }
    let format = if stride < 8 { 6 } else { 8 };
    for index in 0..header[10] as usize {
        let position = bit + header[8] as usize + stride * index;
        let Ok(entry) = range(data, declared, position, format) else {
            continue;
        };
        if entry[0] != b'B' || entry[1] != 2 || u16::from_le_bytes([entry[2], entry[3]]) <= 27 {
            continue;
        }
        let pointer = if format == 6 {
            u16::from_le_bytes([entry[4], entry[5]]) as usize
        } else {
            crate::le::u32(entry, 4) as usize
        };
        if range(data, declared, pointer, 28).is_ok() {
            return Ok(Some(pointer + 26));
        }
    }
    Ok(None)
}
/// Complete backed CPU-data subset. `data` is owned allocation capacity;
/// `declared` is the current VBIOS+2f0 length. Mutations are staged exactly and
/// may survive a safety/register error. The original void helpers could access
/// unbacked memory or loop with zero ROM size; these are explicit errors here.
pub fn transform<R: Registers>(
    data: &mut [u8],
    declared: &mut usize,
    bit: u32,
    registers: &mut R,
) -> Result<NvStatus, Error> {
    if *declared > data.len() {
        return Err(SafetyError::Bounds.into());
    }
    let old = *declared;
    let old_rom = range(data, old, 2, 1).map_or(0, |b| b[0] as usize * 512);
    let Some(pointer) = find_patch_pointer(data, old, bit as usize)? else {
        return Ok(NvStatus(0xffff));
    };
    let patch = word(data, old, pointer)? as usize;
    if patch == 0 {
        return Ok(NvStatus(0xffff));
    }
    // Original060207 aligns word writes downward; getters do not.
    write(data, pointer & !1, &[0, 0])?;
    write(data, 2, &[(patch >> 9) as u8])?;
    match word(data, old, 0x18) {
        Ok(header) => {
            if dword(data, old, header as usize)
                .is_ok_and(|sig| [0x52494350, 0x5344504e, 0x53494752].contains(&sig))
            {
                write(
                    data,
                    (header as usize + 0x10) & !1,
                    &((patch >> 9) as u16).to_le_bytes(),
                )?;
            }
        }
        // No header at 0x18 means no RICR/SDPN/SIGR patch to relocate.
        Err(source) => crate::note::dropped("src/nvidia/src/gpu/rom_transform.rs:161", source),
    }
    range(data, old, patch, 16)?;
    let base = patch + 16;
    let second = base
        .checked_add(table_span(data, old, base)?)
        .ok_or(SafetyError::Bounds)?;
    let mut record = second
        .checked_add(table_span(data, old, second)?)
        .ok_or(SafetyError::Bounds)?;
    loop {
        let header = range(data, old, record, 14)?;
        let patch_bytes = crate::le::u32(header, 4) as usize;
        let last = header[8] & 2 != 0;
        let count = header[13] as usize;
        let conditions = record + 14 + header[11] as usize + header[12] as usize;
        let payload = conditions
            .checked_add(count * 9)
            .ok_or(SafetyError::Bounds)?;
        let mut accepted = true;
        for index in 0..count {
            let condition = range(data, old, conditions + index * 9, 9)?;
            let id = condition[0];
            let min = crate::le::u32(condition, 1);
            let max = crate::le::u32(condition, 5);
            let value = condition_value(data, old, base, id, registers)?;
            if value < min || max < value {
                accepted = false;
                break;
            }
        }
        if accepted {
            apply_delta(data, old, payload, patch_bytes)?;
        }
        record = payload
            .checked_add(patch_bytes)
            .ok_or(SafetyError::Bounds)?;
        if last {
            break;
        }
    }
    let prefix = range(data, old, 2, 1)?[0] as usize * 512;
    if prefix == 0 || prefix > old {
        return Err(SafetyError::Bounds.into());
    }
    let checksum = data[..prefix - 1]
        .iter()
        .fold(0u8, |sum, b| sum.wrapping_add(*b));
    write(data, prefix - 1, &[0u8.wrapping_sub(checksum)])?;
    if old_rom != prefix && old_rom < old {
        let bytes = old - old_rom;
        let mut offset = 0;
        while offset + 4 <= bytes {
            let value = dword(data, old, old_rom + offset)?;
            write(data, prefix + offset, &value.to_le_bytes())?;
            offset += 4;
        }
        while offset < bytes {
            let value = range(data, old, old_rom + offset, 1)?[0];
            write(data, prefix + offset, &[value])?;
            offset += 1;
        }
    }
    let new = old
        .checked_add(prefix)
        .and_then(|n| n.checked_sub(old_rom))
        .ok_or(SafetyError::Bounds)?;
    if new > data.len() {
        return Err(SafetyError::Bounds.into());
    }
    *declared = new;
    Ok(NvStatus::OK)
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Case {
        spec: [u32; 18],
        status: u32,
        bytes: usize,
        digest: u64,
        count: usize,
        trace: [u32; 16],
    }
    include!("rom_transform_vectors.rs");
    fn put16(data: &mut [u8], offset: usize, value: u16) {
        data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn put32(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn fixture(spec: &[u32; 18]) -> [u8; 4096] {
        let [patch, oldunits, _, stride, token, bsize, bdata, pcir, encoding, conditions, minimum, maximum, _, _, records, query, selectors, _] =
            *spec;
        let mut data = [0u8; 4096];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i * 5 + 17) as u8;
        }
        data[2] = oldunits as u8;
        put16(&mut data, 0x18, pcir as u16);
        put32(&mut data, pcir as usize, 0x52494350);
        put16(&mut data, pcir as usize + 0x10, oldunits as u16);
        data[128..140].copy_from_slice(&[
            0xff,
            0xb8,
            b'B',
            b'I',
            b'T',
            0,
            0,
            0,
            12,
            stride as u8,
            1,
            0,
        ]);
        data[140..144].copy_from_slice(&[b'B', token as u8, bsize as u8, (bsize >> 8) as u8]);
        if stride < 8 {
            put16(&mut data, 144, bdata as u16);
        } else {
            put32(&mut data, 144, bdata);
        }
        put16(&mut data, bdata as usize + 26, patch as u16);
        if patch != 0 {
            let patch = patch as usize;
            data[patch..patch + 8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            put32(&mut data, patch + 8, 0xaabbccdd);
            put32(&mut data, patch + 12, 0x12345678);
            let table = patch + 16;
            data[table..table + 3].copy_from_slice(&[1, 13, 2]);
            for (i, register) in [0x200, 0x204].into_iter().enumerate() {
                let p = table + 3 + i * 13;
                data[p] = 0;
                put32(&mut data, p + 1, register);
                put32(&mut data, p + 5, 0xaabbccdd);
                put32(&mut data, p + 9, 0x11223344);
            }
            let second = table + 29;
            data[second..second + 3].copy_from_slice(&[1, 3, selectors as u8]);
            let definitions = [(7, 3 << 5), (7, 4 | (7 << 5) | (1 << 10)), (8, 31 << 5)];
            for (i, (id, selector)) in definitions.into_iter().enumerate().take(selectors as usize)
            {
                let p = second + 3 + i * 3;
                data[p] = id;
                put16(&mut data, p + 1, selector);
            }
            let mut record = second + 3 + selectors as usize * 3;
            for i in 0..records as usize {
                let mut payload = [0u8; 258];
                let skip = (32 + i * 8) as u8;
                let bytes = match encoding {
                    0 => {
                        payload[..5].copy_from_slice(&[skip, 3, 0xde, 0xad, 0xbe]);
                        5
                    }
                    1 => {
                        payload[..7].copy_from_slice(&[0xff, 3, 0x2c, 1, 0xde, 0xad, 0xbe]);
                        7
                    }
                    2 => {
                        payload[0] = 16;
                        for j in 0..256 {
                            payload[2 + j] = j as u8;
                        }
                        258
                    }
                    3 => {
                        payload[..3].copy_from_slice(&[2, 1, 3]);
                        3
                    }
                    _ => {
                        payload[..7].copy_from_slice(&[0xff, 3, 0xac, 0x0d, 0xde, 0xad, 0xbe]);
                        7
                    }
                };
                put32(&mut data, record, 0x12345678);
                put32(&mut data, record + 4, bytes as u32);
                data[record + 8] = if i == records as usize - 1 { 2 } else { 0 };
                put16(&mut data, record + 9, 0);
                data[record + 11..record + 14].copy_from_slice(&[0, 0, conditions as u8]);
                let mut cursor = record + 14;
                for c in 0..conditions {
                    data[cursor] = if c == 0 { query as u8 } else { 8 };
                    put32(&mut data, cursor + 1, if c == 0 { minimum } else { 0 });
                    put32(
                        &mut data,
                        cursor + 5,
                        if c == 0 { maximum } else { u32::MAX },
                    );
                    cursor += 9;
                }
                data[cursor..cursor + bytes].copy_from_slice(&payload[..bytes]);
                record = cursor + bytes;
            }
        }
        data
    }
    struct Source {
        a: u32,
        b: u32,
        trace: [u32; 16],
        count: usize,
    }
    impl Registers for Source {
        fn read_selected(&mut self, address: u32) -> Result<u32, NvStatus> {
            self.trace[self.count] = address;
            self.count += 1;
            Ok(match address {
                0x200 => self.a,
                0x204 => self.b,
                _ => panic!("unselected register"),
            })
        }
    }
    #[test]
    fn original_candidate_every_byte_length_status_and_register_order_match() {
        for (index, case) in TRANSFORM_CASES.iter().enumerate() {
            let mut data = fixture(&case.spec);
            let mut declared = case.spec[2] as usize;
            let mut source = Source {
                a: case.spec[12],
                b: case.spec[13],
                trace: [0; 16],
                count: 0,
            };
            let status = transform(&mut data, &mut declared, case.spec[17], &mut source)
                .unwrap_or_else(|error| panic!("case {index} {:?}: {error:?}", case.spec));
            assert_eq!(
                (status.0, declared),
                (case.status, case.bytes),
                "case {index} {:?}",
                case.spec
            );
            let digest = data.iter().fold(0xcbf29ce484222325u64, |sum, b| {
                (sum ^ u64::from(*b)).wrapping_mul(0x100000001b3)
            });
            assert_eq!(digest, case.digest, "case {index} {:?}", case.spec);
            assert_eq!(
                (source.count, source.trace),
                (case.count, case.trace),
                "case {index}"
            );
        }
    }
    #[test]
    fn unbacked_input_cannot_write_outside_allocation() {
        let mut source = Source {
            a: 0,
            b: 0,
            trace: [0; 16],
            count: 0,
        };
        assert_eq!(
            transform(&mut [0; 8], &mut 9, 0, &mut source),
            Err(Error::Safety(SafetyError::Bounds))
        );
    }
    #[test]
    fn register_failure_preserves_earlier_mutations_without_committing_length() {
        struct Failed;
        impl Registers for Failed {
            fn read_selected(&mut self, address: u32) -> Result<u32, NvStatus> {
                assert_eq!(address, 0x200);
                Err(NvStatus(0x40))
            }
        }
        let case = TRANSFORM_CASES
            .iter()
            .find(|c| c.spec[0] == 1024 && c.spec[1] == 3 && c.spec[3] == 8 && c.spec[9] == 1)
            .unwrap();
        let mut data = fixture(&case.spec);
        let mut declared = case.spec[2] as usize;
        assert_eq!(
            transform(&mut data, &mut declared, 128, &mut Failed),
            Err(Error::Register(NvStatus(0x40)))
        );
        assert_eq!(declared, case.spec[2] as usize);
        assert_eq!(&data[282..284], &[0, 0]);
        assert_eq!(data[2], 2);
        assert_eq!(&data[0x50..0x52], &[2, 0]);
    }
}
