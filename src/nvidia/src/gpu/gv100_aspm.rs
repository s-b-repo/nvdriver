//! Original _nv017073, _nv012119/120/121 and selected +450=_nv017749.
//! Own-device control is concrete. Upstream writes require an ownership-backed
//! provider; deferred callbacks require an owned scheduler. Neither has a stub.
use super::{LoadInputs, LoadIo, LoadState};
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    Upstream,
    Function0,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub port: Port,
    pub enabled: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerRead {
    Value(u64),
    ProviderFailure(NvStatus),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduleRequest {
    pub deadline_ns: u64,
    pub parameter5: u32,
    pub parameter6: u32,
}
pub struct PolicyState {
    pub control_a24: u32,
    pub phase_a28: u32,
    pub saved_up_a2c: u32,
    pub saved_down_a30: u32,
}
impl PolicyState {
    pub fn decode_original_layout(bif: &[u8]) -> Result<Self, NvStatus> {
        fn word(b: &[u8], o: usize) -> Result<u32, NvStatus> {
            let v = b.get(o..o + 4).ok_or(NvStatus::INVALID_ARGUMENT)?;
            Ok(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
        }
        Ok(Self {
            control_a24: word(bif, 0xa24)?,
            phase_a28: word(bif, 0xa28)?,
            saved_up_a2c: word(bif, 0xa2c)?,
            saved_down_a30: word(bif, 0xa30)?,
        })
    }
}
/// Selected +450 never changes a24, so this plan preserves the original reload
/// and upstream-before-function0 ordering under the owning serialization lock.
pub fn plan(control: u32, saved_up: u32, saved_down: u32) -> [Option<Change>; 2] {
    let (up, down) = match (control >> 4) & 3 {
        0 => (true, true),
        2 => (saved_up & 2 != 0, saved_down & 2 != 0),
        _ => return [None, None],
    };
    let mut result = [None, None];
    let mut next = 0;
    if control & 2 != 0 {
        result[next] = Some(Change {
            port: Port::Upstream,
            enabled: up,
        });
        next += 1;
    }
    if control & 1 != 0 {
        result[next] = Some(Change {
            port: Port::Function0,
            enabled: down,
        });
    }
    result
}
fn apply<B: LoadIo>(io: &mut B, p: &LoadInputs, s: &mut LoadState) -> Result<(), NvStatus> {
    for change in plan(
        s.policy.control_a24,
        s.policy.saved_up_a2c,
        s.policy.saved_down_a30,
    )
    .into_iter()
    .flatten()
    {
        match change.port {
            Port::Function0 => {
                let old = io.read32(0x88088)?;
                s.policy.saved_down_a30 = old & 3;
                io.write32(0x88088, if change.enabled { old | 2 } else { old & !2 })?;
            }
            Port::Upstream => {
                let port = &p.upstream;
                // Original +200 returns1 forVF,3 for both selected PF routes.
                if p.runtime_variant == crate::gpu::RuntimeVariant::Vf
                    || !port.valid
                    || port.pcie_capability == 0
                {
                    continue;
                }
                if port.address.domain > i32::MAX as u32
                    || port.address.slot > 31
                    || port.address.function > 7
                    || port.pcie_capability & 3 != 0
                    || port.pcie_capability > 0xfec
                {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let offset = port.pcie_capability + 0x10;
                let old = io
                    .read_pci_config32(port.address, offset)?
                    .ok_or(NvStatus(0x10))?;
                s.policy.saved_up_a2c = old & 3;
                // This primitive must own/serialize the upstream policy and
                // retain its target reference; the Linux read-only adapter
                // deliberately does not implement unowned upstream writes.
                crate::discard::status(io.write_owned_upstream_config32(
                    port.address,
                    offset,
                    if change.enabled { old | 2 } else { old & !2 },
                )?);
            }
        }
    }
    Ok(())
}
fn schedule<B: LoadIo>(io: &mut B, p: &LoadInputs) -> Result<(), NvStatus> {
    // Original059578 rejects lost/disabled GPU before invoking timer+1b8.
    // Their executed status is consumed by the calling017073/012120.
    if p.access.gpu_917 || p.access.gpu_918 != 0 || p.access.gpu_926 || !p.access.gpu_915 {
        return Ok(());
    }
    let now = match io.bif_policy_timer_now_ns()? {
        TimerRead::Value(now) => now,
        TimerRead::ProviderFailure(_) => return Ok(()),
    };
    // _nv059619 uses (param4 low32)*1,000,000,000. Here param4 is exactly1.
    // Original overflow/status failure is consumed by017073/012120; no job is
    // claimed armed when there is no representable deadline.
    let Some(deadline_ns) = now.checked_add(1_000_000_000) else {
        return Ok(());
    };
    crate::discard::status(io.arm_owned_bif_policy_callback(ScheduleRequest {
        deadline_ns,
        parameter5: 1,
        parameter6: 0,
    })?);
    Ok(())
}
/// Original _nv017073 entry, not an indication the deferred policy has run.
pub fn begin<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
) -> Result<NvStatus, NvStatus> {
    if s.policy.control_a24 & 0x100 == 0 {
        apply(io, p, s)?;
    } else {
        s.policy.phase_a28 = 0;
        schedule(io, p)?;
    }
    Ok(NvStatus::OK)
}
/// Original _nv012120 callback. Runtime dispatch must retain a live GPU/BIF
/// owner, serialize this state, and supply CURRENT GPU90c, not an old snapshot.
/// Missing scheduling/ownership support is an outer error, never optional skip.
pub fn on_alarm<B: LoadIo>(
    io: &mut B,
    p: &LoadInputs,
    s: &mut LoadState,
) -> Result<NvStatus, NvStatus> {
    if s.policy.phase_a28 == 1 {
        apply(io, p, s)?;
    } else {
        if !p.access.gpu_90c {
            s.policy.phase_a28 = 1;
        }
        schedule(io, p)?;
    }
    Ok(NvStatus::OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) struct Vector {
        pub flags: u32,
        pub saved_up: u32,
        pub saved_down: u32,
        pub first: u8,
        pub second: u8,
    }
    mod oracle {
        include!("gv100_aspm_vectors.rs");
    }
    fn encode(change: Option<Change>) -> u8 {
        match change {
            None => 0,
            Some(c) => 8 | if c.port == Port::Upstream { 2 } else { 0 } | u8::from(c.enabled),
        }
    }
    #[test]
    fn literal_original_c_policy_bodies_match_all8192_recorded_calls() {
        assert_eq!(oracle::VECTORS.len(), 8192);
        for v in oracle::VECTORS {
            let p = plan(v.flags, v.saved_up, v.saved_down);
            assert_eq!([encode(p[0]), encode(p[1])], [v.first, v.second]);
        }
    }
}
