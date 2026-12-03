//! Actual GV100006032+78 selection052252 PMU reset control. Unlike another HAL's
//! 052251, this body writes the whole register then performs ten readbacks. A
//! completed transcript is not PMU readiness, firmware authentication or WPR
//! ownership. Actual firmware/engine/access/recovery prerequisites are external.
use super::registers::RegisterIo;
use nv_rs_abi::NvStatus;
const REGISTER: u32 = 0x10a3c0;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Transport failed after the write was attempted. The generic interface
    /// cannot prove that a failing write had no hardware side effect.
    WriteAttempted,
    Readbacks {
        completed: u8,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: NvStatus,
    pub phase: Phase,
}
/// Exact selected original body. Caller must own the actual GV100 PMU/access
/// and firmware-reset lifecycle. No pulse ordering or guessed delay is added.
/// Read values (including all ones) are deliberately ignored as in052252.
/// Availability errors stay outer failures; no timeout/status is synthesized.
pub fn set_hold<B: RegisterIo>(io: &mut B, hold: bool) -> Result<(), Failure> {
    io.write32(REGISTER, u32::from(hold))
        .map_err(|status| Failure {
            status,
            phase: Phase::WriteAttempted,
        })?;
    for completed in 0..10 {
        crate::discard::status(io.read32(REGISTER).map_err(|status| Failure {
            status,
            phase: Phase::Readbacks { completed },
        })?);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};
    include!("pmu_reset_original.rs");
    struct Backend {
        pattern: u32,
        events: Vec<(u32, u32, u32)>,
        fail_read: Option<usize>,
        fail_write: bool,
        reads: usize,
    }
    impl RegisterIo for Backend {
        fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
            self.events.push((1, offset, value));
            if self.fail_write {
                Err(NvStatus::NOT_SUPPORTED)
            } else {
                Ok(())
            }
        }
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            let n = self.reads;
            self.reads += 1;
            if self.fail_read == Some(n) {
                return Err(NvStatus(0x40));
            }
            self.events.push((2, offset, self.pattern));
            Ok(self.pattern)
        }
    }
    #[test]
    fn selected_original_reset_write_and_ten_readbacks_match_actual_instructions() {
        for &(argument, pattern, hash) in RESET_VECTORS {
            let mut io = Backend {
                pattern,
                events: Vec::new(),
                fail_read: None,
                fail_write: false,
                reads: 0,
            };
            assert_eq!(set_hold(&mut io, argument != 0), Ok(()));
            let mut h = 14695981039346656037u64;
            for &(kind, offset, value) in &io.events {
                for byte in kind
                    .to_le_bytes()
                    .into_iter()
                    .chain(offset.to_le_bytes())
                    .chain(value.to_le_bytes())
                {
                    h = (h ^ u64::from(byte)).wrapping_mul(1099511628211);
                }
            }
            assert_eq!(h, hash);
            assert_eq!(io.reads, 10);
        }
    }
    #[test]
    fn unavailable_transport_preserves_write_attempt_and_partial_readback_progress() {
        let mut io = Backend {
            pattern: 0,
            events: Vec::new(),
            fail_read: Some(3),
            fail_write: false,
            reads: 0,
        };
        assert_eq!(
            set_hold(&mut io, true),
            Err(Failure {
                status: NvStatus(0x40),
                phase: Phase::Readbacks { completed: 3 }
            })
        );
        assert_eq!(io.reads, 4);
        assert_eq!(io.events[0], (1, REGISTER, 1));
        assert_eq!(io.events.len(), 4);
        let mut io = Backend {
            fail_read: None,
            fail_write: true,
            events: Vec::new(),
            reads: 0,
            ..io
        };
        assert_eq!(
            set_hold(&mut io, false),
            Err(Failure {
                status: NvStatus::NOT_SUPPORTED,
                phase: Phase::WriteAttempted
            })
        );
        assert_eq!(io.events, vec![(1, REGISTER, 0)]);
        assert_eq!(io.reads, 0);
    }
}
