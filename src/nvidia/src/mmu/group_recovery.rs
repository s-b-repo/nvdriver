//! Selected028131 sibling/FIFO recovery and owned scheduling-state transitions.
//! Runtime discovery, PDB rewrite, transport and event services are mandatory.
use super::gv100_channel::Id;
use crate::gpu::{registers::RegisterIo, timeout::GpuId, RuntimeVariant};
use core::sync::atomic::{AtomicU64, Ordering};
use nv_rs_abi::NvStatus;
static NEXT: AtomicU64 = AtomicU64::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub gpu: GpuId,
    pub byte917: u8,
    pub word918: u16,
    pub byte926: u8,
    pub byte52f3: u8,
    pub byte52f2: u8,
    pub byte4ddf: u8,
    pub rc289: u8,
}
impl Policy {
    /// Original040361 guarded runlist map lookup; missing map entry is false.
    pub fn engine_managed(self, runlist: u32, entry: Option<(u32, u8)>) -> Result<bool, Error> {
        if self.byte917 != 0
            || self.word918 != 0
            || self.byte926 != 0
            || self.byte52f3 == 0
            || self.byte52f2 != 0
        {
            return Ok(false);
        }
        match entry {
            None => Ok(false),
            Some((key, value)) if key == runlist => Ok(value != 0),
            _ => Err(Error::Invalid),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupKey {
    owner: u64,
    index: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub id: u32,
    pub runlist: u32,
    pub engine_type: u32,
    pub context: u32,
    pub flags: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scheduling {
    pub references: u32,
    pub state: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub saved_context: u64,
    pub subdevice_mask: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelMetadata {
    pub id: Id,
    pub engine_type: u32,
    pub mode: u32,
    pub ramfc_address: u64,
    pub userd_address: u64,
    pub ramfc_aperture: u8,
    pub userd_aperture: u8,
    pub word3a4: u32,
    pub word3a8: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    None,
    GroupTransition,
}
/// Callback addresses/context pointers are an owned transport lowering step.
/// The backend must install a real pinned completion for GroupTransition,
/// never send the zero placeholder region as an actual completion callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub bytes: [u8; 120],
    pub completion: Completion,
}
fn put16(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 2].copy_from_slice(&(value as u16).to_le_bytes());
}
fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}
pub fn group_message(identity: Identity, operation: u8) -> Message {
    let mut bytes = [0; 120];
    put16(&mut bytes, 0, 0xa04);
    bytes[4] = operation;
    bytes[5] = identity.engine_type as u8;
    put16(&mut bytes, 6, identity.id);
    put16(&mut bytes, 8, identity.context);
    Message {
        bytes,
        completion: if operation == 10 || operation == 11 {
            Completion::GroupTransition
        } else {
            Completion::None
        },
    }
}
/// Original021390/013344 packet fields, with actual AT_GPU RAMFC/userd address
/// and aperture inputs. Narrowing is intentional original wire-field behavior.
pub fn channel_message(group: Identity, channel: ChannelMetadata) -> Message {
    let mut bytes = [0; 120];
    put16(&mut bytes, 0, 0x2c04);
    bytes[4] = 4;
    bytes[5] = channel.engine_type as u8;
    put16(&mut bytes, 6, channel.id.value());
    put16(&mut bytes, 8, group.context);
    put16(&mut bytes, 10, group.flags);
    put16(&mut bytes, 12, group.id);
    put64(&mut bytes, 16, channel.ramfc_address);
    put64(&mut bytes, 24, channel.userd_address);
    bytes[32] = channel.mode as u8;
    bytes[33] = channel.ramfc_aperture;
    bytes[34] = channel.userd_aperture;
    put32(&mut bytes, 36, channel.word3a4);
    put32(&mut bytes, 40, channel.word3a8);
    Message {
        bytes,
        completion: Completion::None,
    }
}
/// Must own actual GPU/RC/FIFO/access and scheduler context. Async submission
/// must retain real callback/resource leases without storing borrowed pointers
/// into this movable Runtime. Scheduler waits use actual initialized timeout
/// state retained by the service owner on failure; no invented clock/defaults.
pub trait Services<C, G, U>: RegisterIo {
    fn validate_context(
        &mut self,
        gpu: GpuId,
        active: &mut G,
        channel: &mut C,
        trigger: Id,
    ) -> Result<(), NvStatus>;
    fn set_group_use(
        &mut self,
        group: &mut G,
        in_use: bool,
        flags: u8,
    ) -> Result<NvStatus, NvStatus>;
    fn submit(&mut self, group: &mut G, message: &Message) -> Result<NvStatus, NvStatus>;
    fn begin_wait(&mut self, group: &mut G) -> Result<(), NvStatus>;
    fn check_wait(&mut self) -> Result<NvStatus, NvStatus>;
    fn process_events(&mut self, group: &mut G) -> Result<Option<u32>, NvStatus>;
    fn yield_cpu(&mut self) -> Result<(), NvStatus>;
    fn rewrite_binding(&mut self, channel: &mut C, saved: Binding) -> Result<NvStatus, NvStatus>;
}
struct Group<G> {
    identity: Identity,
    map: Option<(u32, u8)>,
    scheduler: Scheduling,
    resources: G,
}
struct Member<C> {
    group: usize,
    metadata: ChannelMetadata,
    binding: Binding,
    flags: u32,
    forced_state: u32,
    resources: C,
    binding_status: Option<NvStatus>,
}
struct User<U> {
    faulted: bool,
    resources: U,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    New,
    Validate,
    DisableGroup,
    Wait,
    MarkUsers,
    DisableChannel,
    ForceState,
    RewriteBinding,
    EnableGroup,
    PreemptGroup,
    ResumeGroup,
    Issued,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Capacity,
    Invalid,
    Key,
    Missing,
    Unsupported,
    Busy,
    Backend(NvStatus),
    PollBudget,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub failed_at: Option<Phase>,
    pub member: usize,
    pub users_marked: usize,
    pub mmio_issued: usize,
    pub bindings_rewritten: usize,
    pub operation_attempted: bool,
}
/// Actual executed helper statuses; no missing operation is represented here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Statuses {
    pub initial: Option<NvStatus>,
    pub preempt: Option<NvStatus>,
    pub resume: Option<NvStatus>,
    pub enable: Option<NvStatus>,
}
/// Actual ordered resource-server sibling snapshot, potentially spanning more
/// than one group. Includes the original028060 selected user/client scope.
/// Scope discovery/locking must be established by actual runtime construction;
/// a fabricated empty sibling set is rejected because trigger must be present.
pub struct Runtime<C, G, U, const NG: usize, const NC: usize, const NU: usize> {
    owner: u64,
    policy: Policy,
    groups: [Option<Group<G>>; NG],
    members: [Option<Member<C>>; NC],
    users: [Option<User<U>>; NU],
    ng: usize,
    nc: usize,
    nu: usize,
    progress: Progress,
    statuses: Statuses,
}
impl<C, G, U, const NG: usize, const NC: usize, const NU: usize> Runtime<C, G, U, NG, NC, NU> {
    pub fn new(policy: Policy) -> Result<Self, Error> {
        let owner = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|source| {
                crate::note::translated(
                    "src/nvidia/src/mmu/group_recovery.rs:242",
                    Error::Capacity,
                    source,
                )
            })?;
        Ok(Self {
            owner,
            policy,
            groups: core::array::from_fn(|_| None),
            members: core::array::from_fn(|_| None),
            users: core::array::from_fn(|_| None),
            ng: 0,
            nc: 0,
            nu: 0,
            statuses: Statuses::default(),
            progress: Progress {
                phase: Phase::New,
                failed_at: None,
                member: 0,
                users_marked: 0,
                mmio_issued: 0,
                bindings_rewritten: 0,
                operation_attempted: false,
            },
        })
    }
    pub fn add_group(
        &mut self,
        identity: Identity,
        map: Option<(u32, u8)>,
        scheduler: Scheduling,
        resources: G,
    ) -> Result<GroupKey, (Error, G)> {
        if self.progress.phase != Phase::New {
            return Err((Error::Busy, resources));
        }
        if self.ng == NG {
            return Err((Error::Capacity, resources));
        }
        let index = self.ng;
        self.groups[index] = Some(Group {
            identity,
            map,
            scheduler,
            resources,
        });
        self.ng += 1;
        Ok(GroupKey {
            owner: self.owner,
            index,
        })
    }
    pub fn add_member(
        &mut self,
        group: GroupKey,
        metadata: ChannelMetadata,
        binding: Binding,
        flags: u32,
        forced_state: u32,
        resources: C,
    ) -> Result<(), (Error, C)> {
        if self.progress.phase != Phase::New {
            return Err((Error::Busy, resources));
        }
        if group.owner != self.owner || group.index >= self.ng {
            return Err((Error::Key, resources));
        }
        if self.nc == NC {
            return Err((Error::Capacity, resources));
        }
        if self.members[..self.nc]
            .iter()
            .flatten()
            .any(|m| m.metadata.id == metadata.id)
        {
            return Err((Error::Invalid, resources));
        }
        self.members[self.nc] = Some(Member {
            group: group.index,
            metadata,
            binding,
            flags,
            forced_state,
            resources,
            binding_status: None,
        });
        self.nc += 1;
        Ok(())
    }
    pub fn add_user(&mut self, faulted: bool, resources: U) -> Result<(), (Error, U)> {
        if self.progress.phase != Phase::New {
            return Err((Error::Busy, resources));
        }
        if self.nu == NU {
            return Err((Error::Capacity, resources));
        }
        self.users[self.nu] = Some(User { faulted, resources });
        self.nu += 1;
        Ok(())
    }
    pub fn user_state(&self, index: usize) -> Option<bool> {
        self.users.get(index)?.as_ref().map(|u| u.faulted)
    }
    pub fn user_resources(&mut self, index: usize) -> Option<&mut U> {
        Some(&mut self.users.get_mut(index)?.as_mut()?.resources)
    }
    pub fn statuses(&self) -> Statuses {
        self.statuses
    }
    pub fn binding_status(&self, index: usize) -> Option<NvStatus> {
        self.members.get(index)?.as_ref()?.binding_status
    }
    pub fn progress(&self) -> Progress {
        self.progress
    }
    pub fn member_state(&self, index: usize) -> Option<(u32, u32)> {
        self.members
            .get(index)?
            .as_ref()
            .map(|m| (m.flags, m.forced_state))
    }
    pub fn scheduler(&self, key: GroupKey) -> Result<Scheduling, Error> {
        if key.owner != self.owner || key.index >= self.ng {
            return Err(Error::Key);
        }
        Ok(self.groups[key.index].as_ref().ok_or(Error::Key)?.scheduler)
    }
    fn managed(&self, index: usize) -> Result<bool, Error> {
        let g = self.groups[index].as_ref().ok_or(Error::Invalid)?;
        self.policy.engine_managed(g.identity.runlist, g.map)
    }
    fn pause<B: Services<C, G, U>>(
        &mut self,
        io: &mut B,
        index: usize,
        max_polls: usize,
    ) -> Result<NvStatus, Error> {
        let g = self.groups[index].as_mut().ok_or(Error::Invalid)?;
        let mut send = true;
        if g.scheduler.state == 4 {
            if g.scheduler.references != 0 {
                return Ok(NvStatus(0x40));
            }
            g.scheduler.references = 1;
        } else {
            g.scheduler.references = g.scheduler.references.wrapping_add(1);
            if g.scheduler.references != 1 {
                if g.scheduler.state != 2 && g.scheduler.state != 3 {
                    return Ok(NvStatus(0x40));
                }
                send = false;
            }
        }
        if send {
            if g.scheduler.state != 1 && g.scheduler.state != 4 {
                return Ok(NvStatus(0x40));
            }
            g.scheduler.state = 2;
            let status = io
                .submit(&mut g.resources, &group_message(g.identity, 10))
                .map_err(Error::Backend)?;
            if status != NvStatus::OK {
                return Ok(status);
            }
        }
        self.progress.phase = Phase::Wait;
        io.begin_wait(&mut g.resources).map_err(Error::Backend)?;
        if g.scheduler.state == 3 {
            return Ok(NvStatus::OK);
        }
        for _ in 0..max_polls {
            let status = io.check_wait().map_err(Error::Backend)?;
            if status != NvStatus::OK && status != NvStatus(0x65) {
                return Ok(status);
            }
            if let Some(state) = io
                .process_events(&mut g.resources)
                .map_err(Error::Backend)?
            {
                g.scheduler.state = state;
            }
            if g.scheduler.state == 3 {
                return Ok(NvStatus::OK);
            }
            if status == NvStatus(0x65) {
                return Ok(status);
            }
            io.yield_cpu().map_err(Error::Backend)?;
        }
        Err(Error::PollBudget)
    }
    fn resume<B: Services<C, G, U>>(
        &mut self,
        io: &mut B,
        index: usize,
    ) -> Result<NvStatus, Error> {
        let g = self.groups[index].as_mut().ok_or(Error::Invalid)?;
        if g.scheduler.references == 0 || g.scheduler.state != 3 {
            return Ok(NvStatus(0x40));
        }
        g.scheduler.references -= 1;
        if g.scheduler.references == 0 {
            g.scheduler.state = 4;
            let status = io
                .submit(&mut g.resources, &group_message(g.identity, 12))
                .map_err(Error::Backend)?;
            if status != NvStatus::OK {
                return Ok(status);
            }
            g.scheduler.state = 1;
        }
        Ok(NvStatus::OK)
    }
    /// Selected027719 writes actual CCSR control zero, then clears software bit0.
    /// On partial error, no replay or owner extraction is permitted. The known
    /// selected FIFO+2c8=028125 is an original empty return0 body, so no fictitious
    /// runlist interrupt-clear write is inserted at the final stage.
    pub fn recover<B: Services<C, G, U>>(
        &mut self,
        io: &mut B,
        trigger: Id,
        variant: RuntimeVariant,
        max_polls: usize,
    ) -> Result<Progress, Error> {
        if self.progress.phase != Phase::New {
            return Err(Error::Busy);
        }
        match self.run(io, trigger, variant, max_polls) {
            Ok(()) => {
                self.progress.phase = Phase::Issued;
                Ok(self.progress)
            }
            Err(e) => {
                self.progress.failed_at = Some(self.progress.phase);
                self.progress.phase = Phase::Failed;
                Err(e)
            }
        }
    }
    fn run<B: Services<C, G, U>>(
        &mut self,
        io: &mut B,
        trigger: Id,
        variant: RuntimeVariant,
        max_polls: usize,
    ) -> Result<(), Error> {
        self.progress.phase = Phase::Validate;
        if variant != RuntimeVariant::PfMonolithic {
            return Err(Error::Unsupported);
        }
        let trigger_index = self.members[..self.nc]
            .iter()
            .position(|m| m.as_ref().is_some_and(|m| m.metadata.id == trigger))
            .ok_or(Error::Missing)?;
        let original = self.members[trigger_index]
            .as_ref()
            .ok_or(Error::Missing)?
            .group;
        let group = self
            .groups
            .get_mut(original)
            .and_then(|slot| slot.as_mut())
            .ok_or(Error::Invalid)?;
        let member = self
            .members
            .get_mut(trigger_index)
            .and_then(|slot| slot.as_mut())
            .ok_or(Error::Invalid)?;
        io.validate_context(
            self.policy.gpu,
            &mut group.resources,
            &mut member.resources,
            trigger,
        )
        .map_err(Error::Backend)?;
        self.progress.phase = Phase::DisableGroup;
        self.progress.operation_attempted = true;
        self.statuses.initial = Some(if self.managed(original)? {
            self.pause(io, original, max_polls)?
        } else {
            let group = self
                .groups
                .get_mut(original)
                .and_then(|slot| slot.as_mut())
                .ok_or(Error::Invalid)?;
            io.set_group_use(&mut group.resources, false, 1)
                .map_err(Error::Backend)?
        });
        self.progress.phase = Phase::MarkUsers;
        for user in self.users[..self.nu].iter_mut().flatten() {
            user.faulted = true;
            self.progress.users_marked += 1;
        }
        if self.policy.byte4ddf != 0 && self.policy.rc289 == 0 {
            return Ok(());
        }
        let mut last_group = original;
        for index in 0..self.nc {
            self.progress.member = index;
            let m = self.members[index].as_mut().ok_or(Error::Invalid)?;
            last_group = m.group;
            let saved = m.binding;
            self.progress.phase = Phase::DisableChannel;
            self.progress.operation_attempted = true;
            io.write32(0x800000 + m.metadata.id.value() * 8, 0)
                .map_err(Error::Backend)?;
            self.progress.mmio_issued += 1;
            m.flags &= !1;
            self.progress.phase = Phase::ForceState;
            m.forced_state = 1;
            self.progress.phase = Phase::RewriteBinding;
            let status = io
                .rewrite_binding(&mut m.resources, saved)
                .map_err(Error::Backend)?;
            m.binding_status = Some(status);
            if status == NvStatus::OK {
                self.progress.bindings_rewritten += 1;
            }
        }
        // Original reuses the final sibling's FIFO-channel pointer for route choice,
        // while the final group enable/resume targets the original triggering group.
        if self.managed(last_group)? {
            self.progress.phase = Phase::PreemptGroup;
            let m = self
                .members
                .get(self.nc - 1)
                .and_then(|slot| slot.as_ref())
                .ok_or(Error::Invalid)?;
            let g = self
                .groups
                .get_mut(last_group)
                .and_then(|slot| slot.as_mut())
                .ok_or(Error::Invalid)?;
            self.statuses.preempt = Some(
                io.submit(&mut g.resources, &channel_message(g.identity, m.metadata))
                    .map_err(Error::Backend)?,
            );
            self.progress.phase = Phase::ResumeGroup;
            self.statuses.resume = Some(self.resume(io, original)?);
        } else {
            self.progress.phase = Phase::EnableGroup;
            let group = self
                .groups
                .get_mut(original)
                .and_then(|slot| slot.as_mut())
                .ok_or(Error::Invalid)?;
            self.statuses.enable = Some(
                io.set_group_use(&mut group.resources, true, 0)
                    .map_err(Error::Backend)?,
            );
        }
        Ok(())
    }
}
#[cfg(test)]
#[path = "group_recovery_tests.rs"]
mod tests;
