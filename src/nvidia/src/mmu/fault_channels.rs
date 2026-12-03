//! Owned channel-instance lookup and selected monolithic RC preparation.
//! Preparation records recovery work; it never acknowledges a reset/completion.
use super::{
    engine_cache::Published,
    engine_discovery::{self, Column, Selector},
    fault_decode::{Exception, Parsed},
};
use crate::gpu::{timeout::GpuId, RuntimeVariant};
use core::sync::atomic::{AtomicU64, Ordering};
use nv_rs_abi::NvStatus;
static NEXT: AtomicU64 = AtomicU64::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aperture {
    Video,
    Coherent,
    Noncoherent,
}
impl Aperture {
    pub fn from_fault(raw: u32) -> Result<Self, NvStatus> {
        match raw {
            0 => Ok(Self::Video),
            2 => Ok(Self::Coherent),
            3 => Ok(Self::Noncoherent),
            _ => Err(NvStatus(0x1e)),
        }
    }
    pub fn normalized(self) -> u8 {
        match self {
            Self::Video => 0,
            Self::Coherent | Self::Noncoherent => 3,
        }
    }
}
/// Must name the actual per-GPU instance descriptor's device-visible address.
/// Coherent/noncoherent sysmem compare equal in original043846; vidmem does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instance {
    pub address: u64,
    pub aperture: Aperture,
    pub gfid: u32,
}
impl Instance {
    pub fn matches(self, other: Self) -> bool {
        self.address == other.address
            && self.gfid == other.gfid
            && self.aperture.normalized() == other.aperture.normalized()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    owner: u64,
    slot: usize,
    generation: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Capacity,
    Duplicate,
    Token,
    Busy,
    Gpu,
    InvalidMask,
    Unsupported,
    Original(NvStatus),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultMask {
    gpu: GpuId,
    engine: u32,
    bits: u64,
}
impl FaultMask {
    /// Result of the selected actual RC engine-fault mask HAL, for this fault ID.
    /// This validates representation, not HAL ownership or fault servicing.
    pub fn from_rc_hal(gpu: GpuId, engine: u32, bits: u64) -> Result<Self, Error> {
        if bits >> 61 != 0 {
            Err(Error::InvalidMask)
        } else {
            Ok(Self { gpu, engine, bits })
        }
    }
    fn merge_channel(self, rc_engine: u32) -> Result<u64, Error> {
        if rc_engine >= 61 {
            Err(Error::InvalidMask)
        } else {
            Ok(self.bits | (1u64 << rc_engine) | (1 << 6))
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    Prepared,
    Failed(NvStatus),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub gpu: GpuId,
    pub gr_recorded: bool,
    pub descriptor: u32,
    pub rc_engine: u32,
    pub mask: u64,
    pub exception: Exception,
    pub parsed: Parsed,
    pub state: RecoveryState,
}
struct Channel<T> {
    instance: Instance,
    runlist: u32,
    resources: T,
    recovery: Option<Prepared>,
    generation: u64,
}
/// Fixed-capacity owner of actual channel/instance resource objects T. Supplying
/// instance descriptors does not allocate or schedule a channel. Existing live
/// descriptor/GFID discovery and external FIFO/RC serialization remain required.
/// A recovery borrow prevents removal; dropped/failed recovery stays in the
/// registry and removal is refused. No reset-complete operation is provided.
pub struct Channels<T, const N: usize> {
    gpu: GpuId,
    owner: u64,
    next: u64,
    slots: [Option<Channel<T>>; N],
}
impl<T, const N: usize> Channels<T, N> {
    pub fn new(gpu: GpuId) -> Result<Self, Error> {
        if N == 0 {
            return Err(Error::Capacity);
        }
        let owner = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|source| {
                crate::note::translated(
                    "src/nvidia/src/mmu/fault_channels.rs:131",
                    Error::Capacity,
                    source,
                )
            })?;
        Ok(Self {
            gpu,
            owner,
            next: 1,
            slots: core::array::from_fn(|_| None),
        })
    }
    pub fn insert(
        &mut self,
        instance: Instance,
        runlist: u32,
        resources: T,
    ) -> Result<Token, (Error, T)> {
        if instance.address & 4095 != 0 {
            return Err((Error::Original(NvStatus::INVALID_ARGUMENT), resources));
        }
        if self
            .slots
            .iter()
            .flatten()
            .any(|c| c.instance.matches(instance))
        {
            return Err((Error::Duplicate, resources));
        }
        let Some(slot) = self.slots.iter().position(Option::is_none) else {
            return Err((Error::Capacity, resources));
        };
        let Some(next) = self.next.checked_add(1) else {
            return Err((Error::Capacity, resources));
        };
        let generation = self.next;
        self.next = next;
        self.slots[slot] = Some(Channel {
            instance,
            runlist,
            resources,
            recovery: None,
            generation,
        });
        Ok(Token {
            owner: self.owner,
            slot,
            generation,
        })
    }
    fn channel_mut(&mut self, token: Token) -> Result<&mut Channel<T>, Error> {
        if token.owner != self.owner {
            return Err(Error::Token);
        }
        self.slots
            .get_mut(token.slot)
            .and_then(Option::as_mut)
            .filter(|c| c.generation == token.generation)
            .ok_or(Error::Token)
    }
    pub fn lookup(&self, fault: &Parsed) -> Result<Token, Error> {
        let key = Instance {
            address: fault.instance_address,
            aperture: Aperture::from_fault(fault.instance_aperture).map_err(Error::Original)?,
            gfid: fault.gfid,
        };
        let (slot, c) = self
            .slots
            .iter()
            .enumerate()
            .find_map(|(i, c)| {
                c.as_ref()
                    .filter(|c| c.instance.matches(key))
                    .map(|c| (i, c))
            })
            .ok_or(Error::Original(NvStatus(0x21)))?;
        Ok(Token {
            owner: self.owner,
            slot,
            generation: c.generation,
        })
    }
    pub fn remove(&mut self, token: Token) -> Result<T, Error> {
        if self.channel_mut(token)?.recovery.is_some() {
            return Err(Error::Busy);
        }
        let Some(slot) = self.slots.get_mut(token.slot).and_then(|slot| slot.take()) else {
            return Err(Error::Token);
        };
        Ok(slot.resources)
    }
    /// The mask must be the actual selected RC HAL result. The engine-cache view
    /// must belong to this GPU; cross-GPU masks/caches are never silently reused.
    /// This implements descriptor/RC-engine resolution and exact61-bit mask union,
    /// unconditional bit6 and exception retention. Actual fault-source cancellation,
    /// RC object publication, GR context actions and channel reset are still pending.
    pub fn prepare<'a>(
        &'a mut self,
        fault: Parsed,
        engines: &Published<'_>,
        mask: FaultMask,
        variant: RuntimeVariant,
    ) -> Result<Recovery<'a, T>, Error> {
        if variant != RuntimeVariant::PfMonolithic {
            return Err(Error::Unsupported);
        }
        if engines.owner().gpu() != self.gpu || mask.gpu != self.gpu {
            return Err(Error::Gpu);
        }
        if mask.engine != fault.engine {
            return Err(Error::InvalidMask);
        }
        let token = self.lookup(&fault)?;
        let c = self.channel_mut(token)?;
        if c.recovery.is_some() {
            return Err(Error::Busy);
        }
        let descriptor = engine_discovery::translate(
            engines.records(),
            Selector::Column(Column::RUNLIST, c.runlist),
            Column::DESCRIPTOR,
        )
        .map_err(Error::Original)?
        .value;
        let rc_engine = engine_discovery::translate(
            engines.records(),
            Selector::Column(Column::DESCRIPTOR, descriptor),
            Column::new(5).map_err(Error::Original)?,
        )
        .map_err(Error::Original)?
        .value;
        c.recovery = Some(Prepared {
            gpu: mask.gpu,
            gr_recorded: false,
            descriptor,
            rc_engine,
            mask: mask.merge_channel(rc_engine)?,
            exception: fault.exception(),
            parsed: fault,
            state: RecoveryState::Prepared,
        });
        Ok(Recovery { channel: c })
    }
    pub fn recovery(&mut self, token: Token) -> Result<Option<&Prepared>, Error> {
        Ok(self.channel_mut(token)?.recovery.as_ref())
    }
}
/// Exclusive actual channel resources remain owned by the registry throughout
/// future reset operations. Dropping this borrow does not mark recovery complete.
pub struct Recovery<'a, T> {
    channel: &'a mut Channel<T>,
}
impl<T> Recovery<'_, T> {
    /// `None` when the channel is no longer pending recovery.
    pub fn prepared(&self) -> Option<&Prepared> {
        self.channel.recovery.as_ref()
    }
    pub fn resources(&mut self) -> &mut T {
        &mut self.channel.resources
    }
    pub fn fail(&mut self, status: NvStatus) {
        if let Some(recovery) = self.channel.recovery.as_mut() {
            recovery.state = RecoveryState::Failed(status);
        }
    }
}
impl<R, G> Recovery<'_, super::gr_fault::Runtime<R, G>> {
    /// Complete the actual owned GR fault-recording stage. No channel reset or
    /// selection restoration is acknowledged. A missing real context fails and
    /// stays attached to the pending channel; re-entry never appends twice.
    pub fn record_gr_context(&mut self) -> Result<super::gr_fault::Disposition, Error> {
        use super::gr_fault::Disposition;
        let Some(prepared) = self.prepared().copied() else {
            return Err(Error::Original(NvStatus(0x57)));
        };
        if prepared.state != RecoveryState::Prepared || prepared.gr_recorded {
            return Err(Error::Busy);
        }
        if prepared.descriptor >> 8 != 0xd334df {
            return Ok(Disposition::NonGraphics);
        }
        if prepared.exception.0[4] & 255 == 0 {
            return Ok(Disposition::NonGpc);
        }
        let Some(context) = self.channel.resources.gr.as_mut() else {
            self.fail(NvStatus(0x57));
            return Err(Error::Original(NvStatus(0x57)));
        };
        if context.gpu() != prepared.gpu {
            self.fail(NvStatus::INVALID_ARGUMENT);
            return Err(Error::Gpu);
        }
        context.record(&prepared.parsed);
        let Some(recovery) = self.channel.recovery.as_mut() else {
            return Err(Error::Original(NvStatus(0x57)));
        };
        recovery.gr_recorded = true;
        Ok(Disposition::Recorded)
    }
}

#[cfg(test)]
#[path = "fault_channels_tests.rs"]
mod tests;
