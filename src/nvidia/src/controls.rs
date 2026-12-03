//! Recovered pure wire contracts. No hardware operation is implemented here.
use nv_rs_abi::NvStatus;
pub const POLICY_QUERY: u32 = 0x20808159;
pub const ARCHITECTURE_PREDICATE: u32 = 0x20808162;
pub const LICENSE_QUERY: u32 = 0x20810108;
pub const POLICY_QUERY_SIZE: usize = 332;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TriState {
    Zero = 0,
    One = 1,
    Unspecified = 2,
}
impl TriState {
    pub const fn from_policy_bit(bit: bool, masked: bool) -> Self {
        if masked {
            Self::Unspecified
        } else if bit {
            Self::One
        } else {
            Self::Zero
        }
    }
}
fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    crate::le::u32(bytes, offset)
}
/// Caller supplies independently initialized GPU policy state; no constant success fallback.
pub fn fill_policy_query(bytes: &mut [u8], values: &[TriState; 41]) -> NvStatus {
    if bytes.len() != POLICY_QUERY_SIZE {
        return NvStatus::INVALID_ARGUMENT;
    }
    let count = u32_at(bytes, 0) as usize;
    if !(1..=41).contains(&count) {
        return NvStatus::INVALID_ARGUMENT;
    }
    let mut status = NvStatus::OK;
    for index in 0..count {
        let offset = 4 + index * 8;
        let selector = u32_at(bytes, offset) as usize;
        let value = match values.get(selector) {
            Some(value) => *value as u32,
            None => {
                status = NvStatus::INVALID_ARGUMENT;
                0
            }
        };
        bytes[offset + 4..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    status
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PredicateState {
    pub architecture: u32,
    pub implementation: u32,
    pub flag_541b: bool,
    pub flag_541d: bool,
    pub flag_541e: bool,
    pub flag_541f: u8,
    pub flag_5420: bool,
}
/// Numeric field names retain uncertainty about private semantic names.
pub const fn architecture_predicate(s: PredicateState) -> u8 {
    if s.architecture == 0x140 && s.implementation == 0 {
        return s.flag_541f;
    }
    let family = (s.architecture == 0x160 && matches!(s.implementation, 2 | 4 | 6 | 8 | 7))
        || (s.architecture == 0x170 && matches!(s.implementation, 0 | 2 | 3 | 4 | 6 | 7 | 15));
    if family {
        s.flag_541f | (!(s.flag_541d || s.flag_5420 || s.flag_541e || s.flag_541b) as u8)
    } else {
        0
    }
}
/// Convert the recovered internal licensing layout, preserving external bytes not written by RM.
/// Acquiring licensing metadata from hardware remains unsupported.
pub fn convert_license_result(internal: &[u8], external: &mut [u8]) -> NvStatus {
    if internal.len() != 952 || external.len() != 992 {
        return NvStatus::INVALID_ARGUMENT;
    }
    let count = u32_at(internal, 132) as usize;
    if count > 3 {
        return NvStatus::INVALID_ARGUMENT;
    }
    external[984] = 0;
    external[0] = internal[0];
    external[132..136].copy_from_slice(&internal[132..136]);
    for index in 0..count {
        let source = 136 + index * 272;
        let dest = 136 + index * 280;
        external[dest..dest + 6].copy_from_slice(&internal[source..source + 6]);
        external[dest + 6..dest + 133].copy_from_slice(&internal[source + 6..source + 133]);
        external[dest + 134..dest + 261].copy_from_slice(&internal[source + 134..source + 261]);
        external[dest + 264..dest + 272]
            .copy_from_slice(&(u32_at(internal, source + 264) as u64).to_le_bytes());
        external[dest + 272] = internal[source + 268];
    }
    NvStatus::OK
}
/// Device metadata acquisition and arbitrary RM dispatch have not been implemented.
pub const fn unsupported_device_control(_command: u32) -> NvStatus {
    NvStatus::NOT_SUPPORTED
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_policy_pairs_do_not_hide_status() {
        let mut bytes = [0u8; 332];
        bytes[..4].copy_from_slice(&2u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&41u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&12u32.to_le_bytes());
        let states = [TriState::Unspecified; 41];
        assert_eq!(
            fill_policy_query(&mut bytes, &states),
            NvStatus::INVALID_ARGUMENT
        );
        assert_eq!(u32_at(&bytes, 8), 0);
        assert_eq!(u32_at(&bytes, 16), 2);
        for count in [0, 42, u32::MAX] {
            bytes[..4].copy_from_slice(&count.to_le_bytes());
            let before = bytes;
            assert_eq!(
                fill_policy_query(&mut bytes, &states),
                NvStatus::INVALID_ARGUMENT
            );
            assert_eq!(bytes, before);
        }
    }
    #[test]
    fn predicate_family_boundaries() {
        let mut s = PredicateState {
            architecture: 0x140,
            implementation: 0,
            flag_541b: false,
            flag_541d: false,
            flag_541e: false,
            flag_541f: 0,
            flag_5420: false,
        };
        assert_eq!(architecture_predicate(s), 0);
        s.architecture = 0x160;
        s.implementation = 2;
        assert_eq!(architecture_predicate(s), 1);
        s.flag_541b = true;
        assert_eq!(architecture_predicate(s), 0);
        s.flag_541f = 1;
        assert_eq!(architecture_predicate(s), 1);
        s.implementation = 3;
        assert_eq!(architecture_predicate(s), 0);
    }
    #[test]
    fn licensing_widening_and_preserved_bytes() {
        let mut source = [0u8; 952];
        let mut dest = [0xa5u8; 992];
        source[132..136].copy_from_slice(&1u32.to_le_bytes());
        source[136 + 264..136 + 268].copy_from_slice(&u32::MAX.to_le_bytes());
        source[136 + 268] = 7;
        assert_eq!(convert_license_result(&source, &mut dest), NvStatus::OK);
        assert_eq!(&dest[400..408], &(u32::MAX as u64).to_le_bytes());
        assert_eq!(dest[408], 7);
        assert_eq!(dest[136 + 133], 0xa5);
        assert_eq!(dest[136 + 261], 0xa5);
        assert_eq!(dest[984], 0);
        assert_eq!(dest[985], 0xa5);
        source[132..136].copy_from_slice(&4u32.to_le_bytes());
        let before = dest;
        assert_eq!(
            convert_license_result(&source, &mut dest),
            NvStatus::INVALID_ARGUMENT
        );
        assert_eq!(dest, before);
    }
}

mod policy_data;
/// Expand original packed fields. Unassigned selectors retain the recovered value2.
pub fn expand_policy(mask: [u8; 6], packed: [u8; 6]) -> [TriState; 41] {
    let mut result = [TriState::Unspecified; 41];
    for (selector, byte, bit) in policy_data::SELECTOR_BITS {
        result[selector] =
            TriState::from_policy_bit(packed[byte] & (1 << bit) != 0, mask[byte] & (1 << bit) != 0);
    }
    result
}
/// Implements only exact original-table matches. HAL-dependent fallback is unsupported.
pub fn matched_device_policy(device: u16, platform: u32) -> Result<[TriState; 41], NvStatus> {
    let mut mask = [255u8; 6];
    for (_, packed) in policy_data::POLICIES {
        for index in 0..6 {
            mask[index] &= !packed[index];
        }
    }
    for (candidate, packed) in policy_data::POLICIES {
        let selector = (packed[0] & 7) as u32;
        if device == candidate && (platform == selector || selector == 5 || platform == u32::MAX) {
            return Ok(expand_policy(mask, packed));
        }
    }
    Err(NvStatus::NOT_SUPPORTED)
}
#[cfg(test)]
mod policy_tests {
    use super::*;
    #[test]
    fn original_bits_and_unknown_fallback() {
        let mut packed = [0; 6];
        packed[1] = 128;
        packed[4] = 8;
        let states = expand_policy([0; 6], packed);
        assert_eq!(states[12], TriState::One);
        assert_eq!(states[37], TriState::One);
        assert_eq!(states[7], TriState::Unspecified);
        assert_eq!(expand_policy([255; 6], packed), [TriState::Unspecified; 41]);
        assert_eq!(
            matched_device_policy(0xffff, 0),
            Err(NvStatus::NOT_SUPPORTED)
        );
        let (device, packed) = policy_data::POLICIES[0];
        let states = matched_device_policy(device, u32::MAX).unwrap();
        assert_eq!(states[12] as u8, packed[1] >> 7);
        assert_eq!(states[37] as u8, packed[4] >> 3 & 1);
    }
}
