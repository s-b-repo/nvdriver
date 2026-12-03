//! RM GPU-instance allocation, separate from prepared-storage keys and GPU IDs.
//! Original031359 selects the lowest free bit among32 live GPU handles. An
//! exclusive reservation spans construction. A failed partial construction can
//! retain an owned pending slot until its resources have actually been destroyed.
use core::sync::atomic::{AtomicU64, Ordering};
use nv_rs_abi::NvStatus;
pub const LIMIT: usize = 32;
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub instance: u32,
    pub status: NvStatus,
}
/// Whole031359 policy on a valid live handle list. Bounds errors are caller
/// invariant failures, distinct from the original executed full-table result.
pub fn next_instance(live: &[u32]) -> Result<Selection, NvStatus> {
    if live.len() > LIMIT || live.iter().any(|&id| id >= LIMIT as u32) {
        return Err(NvStatus(0x40));
    }
    if live.len() == LIMIT {
        return Ok(Selection {
            instance: LIMIT as u32,
            status: NvStatus::INSUFFICIENT_RESOURCES,
        });
    }
    let mut free = u32::MAX;
    for &id in live {
        free &= !(1 << id);
    }
    Ok(Selection {
        instance: free.trailing_zeros(),
        status: NvStatus::OK,
    })
}

/// Internal linear ownership, not the externally visible instance number.
#[derive(Debug)]
#[must_use = "release the RM instance after its GPU has been destroyed"]
pub struct Instance {
    owner: u64,
    epoch: u64,
    index: u32,
}
impl Instance {
    pub fn index(&self) -> u32 {
        self.index
    }
}
/// Linear cleanup credential for a partially constructed GPU. This is neither
/// a committed instance nor a GPU initialization/readiness capability. Dropping
/// it deliberately leaves the slot occupied; only its allocator can release it.
#[derive(Debug)]
#[must_use = "retain until partial GPU cleanup completes, then release_pending"]
pub struct PendingInstance {
    owner: u64,
    epoch: u64,
    index: u32,
}
impl PendingInstance {
    pub fn index(&self) -> u32 {
        self.index
    }
}
pub struct Instances {
    owner: u64,
    next_epoch: u64,
    slots: [u64; LIMIT],
    pending: u32,
}
/// Small initialization recipe for final owned storage. Offsets are computed
/// from this exact Rust type, not a duplicated foreign layout or padding read.
pub struct Initializer {
    owner: u64,
}
impl Initializer {
    pub fn write(self, mut field: impl FnMut(usize, u64, u8)) {
        field(core::mem::offset_of!(Instances, owner), self.owner, 8);
        field(core::mem::offset_of!(Instances, next_epoch), 1, 8);
        for index in 0..LIMIT {
            field(
                core::mem::offset_of!(Instances, slots) + index * 8,
                core::hint::black_box(0),
                8,
            );
        }
        field(core::mem::offset_of!(Instances, pending), 0, 4);
    }
}
#[must_use = "keep the reservation through construction; dropping it rolls back"]
pub struct Reservation<'a> {
    allocator: &'a mut Instances,
    index: usize,
    detached: bool,
}
pub struct PendingReleaseFailure {
    pub status: NvStatus,
    pub pending: PendingInstance,
}
pub struct ReleaseFailure {
    pub status: NvStatus,
    pub instance: Instance,
}
impl Instances {
    pub fn prepare() -> Result<Initializer, NvStatus> {
        let owner = NEXT_OWNER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/instances.rs:108",
                    NvStatus::INSUFFICIENT_RESOURCES,
                    source,
                )
            })?;
        Ok(Initializer { owner })
    }
    pub fn new() -> Result<Self, NvStatus> {
        let initializer = Self::prepare()?;
        Ok(Self {
            owner: initializer.owner,
            next_epoch: 1,
            slots: core::array::from_fn(|_| core::hint::black_box(0)),
            pending: 0,
        })
    }
    /// The enclosing RM API/attach owner serializes access. No registry/GPU
    /// readiness is published by a reservation or by its software commit.
    pub fn reserve(&mut self) -> Result<Reservation<'_>, NvStatus> {
        let index = self
            .slots
            .iter()
            .position(|&epoch| epoch == 0)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        let next = self
            .next_epoch
            .checked_add(1)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        self.slots[index] = self.next_epoch;
        self.next_epoch = next;
        Ok(Reservation {
            allocator: self,
            index,
            detached: false,
        })
    }
    pub fn release(&mut self, instance: Instance) -> Result<(), ReleaseFailure> {
        if instance.owner != self.owner
            || instance.index >= LIMIT as u32
            || self.slots[instance.index as usize] != instance.epoch
            || self.pending & (1 << instance.index) != 0
        {
            return Err(ReleaseFailure {
                status: NvStatus(0x40),
                instance,
            });
        }
        self.slots[instance.index as usize] = 0;
        Ok(())
    }
    /// Call only after all resources of the partial GPU have been destroyed.
    /// Failed validation returns the credential for its actual allocator/retry.
    pub fn release_pending(
        &mut self,
        pending: PendingInstance,
    ) -> Result<(), PendingReleaseFailure> {
        if pending.owner != self.owner
            || pending.index >= LIMIT as u32
            || self.slots[pending.index as usize] != pending.epoch
            || self.pending & (1 << pending.index) == 0
        {
            return Err(PendingReleaseFailure {
                status: NvStatus(0x40),
                pending,
            });
        }
        self.slots[pending.index as usize] = 0;
        self.pending &= !(1 << pending.index);
        Ok(())
    }
    pub fn pending_count(&self) -> usize {
        self.pending.count_ones() as usize
    }
    /// All occupied slots, including retained failed constructions. A manager
    /// must not close while a pending slot still protects partial resources.
    pub fn live_count(&self) -> usize {
        self.slots.iter().filter(|&&epoch| epoch != 0).count()
    }
}
impl Reservation<'_> {
    pub fn index(&self) -> u32 {
        self.index as u32
    }
    /// End the exclusive borrow without releasing the slot. Use when partial
    /// GPU resources could not close; the enclosing owner retains both graph
    /// and credential until cleanup really succeeds. There is no pending-to-live
    /// promotion; a failed construction must be destroyed before a fresh attempt.
    pub fn retain_for_cleanup(mut self) -> PendingInstance {
        self.detached = true;
        self.allocator.pending |= 1 << self.index;
        PendingInstance {
            owner: self.allocator.owner,
            epoch: self.allocator.slots[self.index],
            index: self.index as u32,
        }
    }
    /// Call only after actual software GPU construction/binding succeeds. This
    /// is not StateInit/Load completion or an initialized group capability.
    pub fn commit(mut self) -> Instance {
        self.detached = true;
        Instance {
            owner: self.allocator.owner,
            epoch: self.allocator.slots[self.index],
            index: self.index as u32,
        }
    }
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.detached {
            self.allocator.slots[self.index] = 0;
        }
    }
}

#[cfg(test)]
#[path = "instances_tests.rs"]
mod tests;
