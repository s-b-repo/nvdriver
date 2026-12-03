//! Exact selected GV100 packet decode and _nv040826 exception dispatch.
//! Actual channel/instance lookup, RC/reset and event actions remain mandatory.
use super::fault_ring::{Deferred, Packet};
use crate::gpu::RuntimeVariant;
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OorArchitecture {
    X86_64,
    Ppc64Le,
    Arm,
    Aarch64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressPolicy {
    architecture: OorArchitecture,
    cpu_shift: u8,
    gpu_shift: u8,
}
impl AddressPolicy {
    pub fn new(
        architecture: OorArchitecture,
        cpu_shift: u8,
        max_va_size: u64,
    ) -> Result<Self, NvStatus> {
        if cpu_shift == 0 || cpu_shift > 64 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(Self {
            architecture,
            cpu_shift,
            gpu_shift: max_va_size.trailing_zeros() as u8,
        })
    }
    pub fn canonicalize(self, address: u64) -> u64 {
        if self.architecture == OorArchitecture::Ppc64Le {
            return address;
        }
        let width = if self.gpu_shift >= self.cpu_shift {
            self.cpu_shift
        } else {
            match self.architecture {
                OorArchitecture::X86_64 => 48,
                OorArchitecture::Arm | OorArchitecture::Aarch64 => 49,
                OorArchitecture::Ppc64Le => 64,
            }
        };
        ((address << (64 - width)) as i64 >> (64 - width)) as u64
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub instance_address: u64,
    pub instance_aperture: u32,
    pub gfid: u32,
    pub address: u64,
    pub timestamp: u64,
    pub fault_type: u32,
    pub access_type: u32,
    pub engine: u32,
    pub client: u32,
    pub client_type: u32,
    pub gpc: u32,
    pub flags: u8,
}
impl Parsed {
    /// Selected _nv040870 plus _nv040810 (fault types0..15 are identity).
    /// Bit validity is decoded, not presumed: queue admission is a separate gate.
    pub fn decode(
        packet: &Packet,
        policy: AddressPolicy,
        variant: RuntimeVariant,
    ) -> Result<Self, NvStatus> {
        if variant != RuntimeVariant::PfMonolithic {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        let w = packet.0;
        let fault_type = w[7] & 31;
        if fault_type > 15 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(Self {
            instance_address: (u64::from(w[1]) << 32) | u64::from(w[0] & 0xffff_f000),
            instance_aperture: (w[0] >> 8) & 3,
            gfid: 0,
            address: policy.canonicalize((u64::from(w[3]) << 32) | u64::from(w[2] & 0xffff_f000)),
            timestamp: u64::from(w[4]) | (u64::from(w[5]) << 32),
            fault_type,
            access_type: (w[7] >> 16) & 15,
            engine: w[6] & 511,
            client: (w[7] >> 8) & 127,
            client_type: (w[7] >> 20) & 1,
            gpc: (w[7] >> 24) & 31,
            flags: ((w[7] >> 31) & 1) as u8
                | (((w[7] >> 29) & 1) << 1) as u8
                | (((w[7] >> 7) & 1) << 2) as u8
                | (((w[7] >> 30) & 1) << 3) as u8,
        })
    }
    /// Defined original parsed fields. Original high flag nibble/padding are
    /// unspecified; deterministic zeros here are not full byte-parity claims.
    pub fn defined_bytes(self) -> [u8; 64] {
        let mut out = [0; 64];
        out[0..8].copy_from_slice(&self.instance_address.to_le_bytes());
        out[8..12].copy_from_slice(&self.instance_aperture.to_le_bytes());
        out[12..16].copy_from_slice(&self.gfid.to_le_bytes());
        out[16..24].copy_from_slice(&self.address.to_le_bytes());
        out[24..32].copy_from_slice(&self.timestamp.to_le_bytes());
        for (i, value) in [
            self.fault_type,
            self.access_type,
            self.engine,
            self.client,
            self.client_type,
            self.gpc,
        ]
        .iter()
        .enumerate()
        {
            out[32 + i * 4..36 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        out[56] = self.flags;
        out
    }
    pub fn exception(self) -> Exception {
        let mut words = [0; 22];
        words[0] = self.address as u32;
        words[1] = (self.address >> 32) as u32;
        words[2] = self.fault_type;
        words[3] = self.client;
        if self.client_type == 0 {
            words[4] = 1;
            words[5] = self.gpc;
        }
        words[6] = self.access_type;
        words[7] = self.engine;
        Exception(words)
    }
}
/// Exactly88 initialized bytes created by selected _nv040826. Remaining fields
/// are zero, including non-GPC location on this original-version path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception(pub [u32; 22]);
/// Concrete selected dispatcher requires every external action. In particular
/// service must perform actual instance/channel lookup and recovery; recording
/// a diagnostic or acknowledging an event is not a replacement for that action.
pub trait Actions {
    fn record_exception(&mut self, parsed: &Parsed, exception: &Exception) -> Result<(), NvStatus>;
    fn service(&mut self, parsed: &Parsed, exception: &Exception) -> Result<(), NvStatus>;
    fn poison_enabled(&mut self) -> Result<bool, NvStatus>;
    fn poison_event(&mut self, error_id: u32, location_type: u32) -> Result<(), NvStatus>;
    fn notify(&mut self, handled_any: bool) -> Result<(), NvStatus>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Decode,
    Diagnostic,
    Service,
    PoisonPredicate,
    PoisonEvent,
    Complete,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub step: Step,
    pub parsed: Option<Parsed>,
    pub exception: Option<Exception>,
    pub service_error: Option<NvStatus>,
}
pub struct SelectedDeferred<A> {
    actions: A,
    policy: AddressPolicy,
    progress: Progress,
}
impl<A: Actions> SelectedDeferred<A> {
    pub fn new(
        actions: A,
        policy: AddressPolicy,
        variant: RuntimeVariant,
    ) -> Result<Self, (NvStatus, A)> {
        if variant != RuntimeVariant::PfMonolithic {
            return Err((NvStatus::NOT_SUPPORTED, actions));
        }
        Ok(Self {
            actions,
            policy,
            progress: Progress {
                step: Step::Decode,
                parsed: None,
                exception: None,
                service_error: None,
            },
        })
    }
    pub fn progress(&self) -> Progress {
        self.progress
    }
}
impl<A: Actions> Deferred for SelectedDeferred<A> {
    fn handle(&mut self, packet: &Packet) -> Result<(), NvStatus> {
        self.progress = Progress {
            step: Step::Decode,
            parsed: None,
            exception: None,
            service_error: None,
        };
        let parsed = Parsed::decode(packet, self.policy, RuntimeVariant::PfMonolithic).map_err(
            |source| {
                crate::note::mapped(
                    "src/nvidia/src/mmu/fault_decode.rs:207",
                    NvStatus(0x25),
                    source,
                )
            },
        )?;
        let exception = parsed.exception();
        self.progress.parsed = Some(parsed);
        self.progress.exception = Some(exception);
        self.progress.step = Step::Diagnostic;
        self.actions.record_exception(&parsed, &exception)?;
        self.progress.step = Step::Service;
        let service = self.actions.service(&parsed, &exception);
        self.progress.service_error = service.err();
        if parsed.fault_type == 14 {
            self.progress.step = Step::PoisonPredicate;
            if self.actions.poison_enabled()? {
                self.progress.step = Step::PoisonEvent;
                self.actions.poison_event(10, 0)?;
            }
        }
        self.progress.step = Step::Complete;
        service
    }
    fn notify(&mut self, handled_any: bool) -> Result<(), NvStatus> {
        self.actions.notify(handled_any)
    }
}
#[cfg(test)]
#[path = "fault_decode_tests.rs"]
mod tests;
