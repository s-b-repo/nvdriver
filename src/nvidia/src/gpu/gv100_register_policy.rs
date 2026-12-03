//! Selected GPU+740/750/768 register-policy path for the two BIF StateLoad
//! regions. Original _nv030976 ->031034 ->031133/134; all three RM variants
//! select the same030423/030519/030894/031029 methods for GV100. Other regions,
//! including proxy/virtual400000..400003, are deliberately outside this API.
use crate::gpu::registers::RegisterIo;
use nv_rs_abi::NvStatus;

pub struct Inputs {
    pub gpu_6a6c: u32,
    pub gpu_6a80: u32,
    pub gpu_6d62: bool,
    /// Actual GPU22c8 -> owner11d8 -> child183, not inferred from PCI.
    pub child_183: bool,
}
impl Inputs {
    pub fn decode_original_layout(
        gpu: &[u8],
        owner_22c8: Option<&[u8]>,
        child_11d8: Option<&[u8]>,
    ) -> Result<Self, NvStatus> {
        fn ptr(b: &[u8], o: usize) -> Result<bool, NvStatus> {
            let v = b.get(o..o + 8).ok_or(NvStatus::INVALID_ARGUMENT)?;
            Ok(u64::from_le_bytes(v.try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/gv100_register_policy.rs:23",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?) != 0)
        }
        fn word(b: &[u8], o: usize) -> Result<u32, NvStatus> {
            let v = b.get(o..o + 4).ok_or(NvStatus::INVALID_ARGUMENT)?;
            Ok(u32::from_le_bytes(v.try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/gv100_register_policy.rs:28",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?))
        }
        let child_183 = if ptr(gpu, 0x22c8)? {
            let owner = owner_22c8.ok_or(NvStatus::INVALID_ARGUMENT)?;
            if ptr(owner, 0x11d8)? {
                *child_11d8
                    .ok_or(NvStatus::INVALID_ARGUMENT)?
                    .get(0x183)
                    .ok_or(NvStatus::INVALID_ARGUMENT)?
                    != 0
            } else {
                false
            }
        } else {
            false
        };
        Ok(Self {
            gpu_6a6c: word(gpu, 0x6a6c)?,
            gpu_6a80: word(gpu, 0x6a80)?,
            gpu_6d62: *gpu.get(0x6d62).ok_or(NvStatus::INVALID_ARGUMENT)? != 0,
            child_183,
        })
    }
}
pub struct State {
    /// Owned policy/child_11d8 fields may be changed by mandatory child callbacks
    /// between the two region calls. Keep this mirror synchronized.
    pub inputs: Inputs,
    pub gpu_6dc9: bool,
}
impl State {
    pub fn decode_original_layout(
        gpu: &[u8],
        owner_22c8: Option<&[u8]>,
        child_11d8: Option<&[u8]>,
    ) -> Result<Self, NvStatus> {
        Ok(Self {
            inputs: Inputs::decode_original_layout(gpu, owner_22c8, child_11d8)?,
            gpu_6dc9: *gpu.get(0x6dc9).ok_or(NvStatus::INVALID_ARGUMENT)? != 0,
        })
    }
}
#[derive(Clone, Copy)]
pub enum Region {
    Bif,
    BifAux,
}
impl Region {
    fn register(self) -> (u32, u32) {
        // Original relocation-backed030423/030556 descriptors, each count1.
        match self {
            Self::Bif => (0x884e8, 0x44),
            Self::BifAux => (0x8e000, 0x4b),
        }
    }
}
/// Selected child+108=_nv019295rm: ENDBR64; RET. The actual original
/// constructor006445 selects binder005862; chipHAL0x23 picks this method for
/// all RM variants. Nearby019288's884ec write belongs to different chipHALs.
/// No shared state mutation, register IO, or status result occurs here.
pub fn child_callback_108(_state: &mut State) {}

fn status(s: &mut State) -> u32 {
    // Both region keys take030519 fallbackb33b1500. Group7 table row is
    // (7,0,18,15); subtype sentinel row (b33b1500,0,7,5,28,15).
    match (s.inputs.gpu_6a6c >> 18) & 15 {
        2 => {
            s.gpu_6dc9 = true;
            (s.inputs.gpu_6a80 >> 28) & 15
        }
        0 if !s.inputs.gpu_6d62 => {
            // Actual selected GPU+6e8=_nv031029 returns0 without operations.
            0
        }
        value => value,
    }
}
/// Cached policy is committed before the checked register write, matching the
/// original ordering. A backend error retains this partial state and propagates;
/// missing access is never represented as an executed successful callback.
pub fn apply<B: RegisterIo>(
    io: &mut B,
    s: &mut State,
    gpu_6d90: &mut u32,
    region: Region,
) -> Result<(), NvStatus> {
    if s.inputs.child_183 {
        return Ok(());
    }
    let enabled = status(s) != 1;
    *gpu_6d90 = (*gpu_6d90 & !0x3c0000) | (u32::from(enabled) << 18);
    let (offset, value) = region.register();
    io.write32(offset, if enabled { value } else { 0 })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;
    include!("gv100_register_policy_oracle.rs");
    struct Io {
        writes: Vec<(u32, u32)>,
        fail: bool,
    }
    impl RegisterIo for Io {
        fn read32(&mut self, _: u32) -> Result<u32, NvStatus> {
            panic!("original two-region policy has no reads")
        }
        fn write32(&mut self, o: u32, v: u32) -> Result<(), NvStatus> {
            self.writes.push((o, v));
            if self.fail {
                Err(NvStatus(0x51))
            } else {
                Ok(())
            }
        }
    }
    fn mix(hash: &mut u64, value: u32) {
        for b in value.to_le_bytes() {
            *hash = (*hash ^ u64::from(b)).wrapping_mul(1099511628211);
        }
    }
    #[test]
    fn literal_original_c_oracle_3072_cases() {
        let mut hash = 14695981039346656037_u64;
        let mut count = 0;
        for region in [Region::Bif, Region::BifAux] {
            for global in 0..16 {
                for local in 0..16 {
                    for disable_getter in [false, true] {
                        for child_11d8 in 0..3 {
                            let p = Inputs {
                                gpu_6a6c: global << 18,
                                gpu_6a80: (local << 28) | 0x1234567,
                                gpu_6d62: disable_getter,
                                child_183: child_11d8 == 2,
                            };
                            let mut s = State {
                                inputs: p,
                                gpu_6dc9: (global + local) & 1 != 0,
                            };
                            let mut word = 0xa5a55a5a;
                            let mut io = Io {
                                writes: Vec::new(),
                                fail: false,
                            };
                            apply(&mut io, &mut s, &mut word, region).unwrap();
                            let (offset, value) = io.writes.first().copied().unwrap_or((0, 0));
                            for v in [
                                word,
                                u32::from(s.gpu_6dc9),
                                io.writes.len() as u32,
                                offset,
                                value,
                            ] {
                                mix(&mut hash, v);
                            }
                            count += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(count, ORIGINAL_POLICY_CASES);
        assert_eq!(hash, ORIGINAL_POLICY_HASH);
    }
    #[test]
    fn failed_write_retains_policy_and_override_seen() {
        let mut io = Io {
            writes: Vec::new(),
            fail: true,
        };
        let p = Inputs {
            gpu_6a6c: 2 << 18,
            gpu_6a80: 1 << 28,
            gpu_6d62: false,
            child_183: false,
        };
        let mut s = State {
            inputs: p,
            gpu_6dc9: false,
        };
        let mut word = u32::MAX;
        assert_eq!(
            apply(&mut io, &mut s, &mut word, Region::BifAux),
            Err(NvStatus(0x51))
        );
        assert!(s.gpu_6dc9);
        assert_eq!(word, !0x3c0000);
        assert_eq!(io.writes, [(0x8e000, 0)]);
    }
    #[test]
    fn policy_and_child_flag_updates_between_regions_are_observed() {
        let mut io = Io {
            writes: Vec::new(),
            fail: false,
        };
        let mut s = State {
            inputs: Inputs {
                gpu_6a6c: 1 << 18,
                gpu_6a80: 0,
                gpu_6d62: false,
                child_183: false,
            },
            gpu_6dc9: false,
        };
        let mut word = 0x100;
        apply(&mut io, &mut s, &mut word, Region::Bif).unwrap();
        assert_eq!(io.writes, [(0x884e8, 0)]);
        s.inputs.child_183 = true;
        apply(&mut io, &mut s, &mut word, Region::BifAux).unwrap();
        assert_eq!(io.writes.len(), 1);
        s.inputs.child_183 = false;
        s.inputs.gpu_6a6c = 0;
        apply(&mut io, &mut s, &mut word, Region::BifAux).unwrap();
        assert_eq!(io.writes[1], (0x8e000, 0x4b));
        assert_eq!(word, 0x40100); // Group10 remains intact.
    }
    #[test]
    fn bounded_decode_requires_actual_present_child_snapshots() {
        let mut gpu = std::vec![0; 0x6dca];
        assert!(
            !Inputs::decode_original_layout(&gpu, None, None)
                .unwrap()
                .child_183
        );
        gpu[0x22c8] = 1;
        assert!(Inputs::decode_original_layout(&gpu, None, None).is_err());
        let mut owner = std::vec![0; 0x11e0];
        assert!(
            !Inputs::decode_original_layout(&gpu, Some(&owner), None)
                .unwrap()
                .child_183
        );
        owner[0x11d8] = 1;
        assert!(Inputs::decode_original_layout(&gpu, Some(&owner), None).is_err());
        let mut child = [0; 0x184];
        child[0x183] = 7;
        assert!(
            Inputs::decode_original_layout(&gpu, Some(&owner), Some(&child))
                .unwrap()
                .child_183
        );
        assert!(State::decode_original_layout(&gpu[..0x6dc9], Some(&owner), Some(&child)).is_err());
    }
}
