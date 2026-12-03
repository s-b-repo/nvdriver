//! Owned selected053812/053822 MMU RC issue sequence. No reset-complete proof.
use super::{
    engine_cache::Published,
    engine_discovery::{self, Column, Selector},
    fault_channels::Recovery,
};
use crate::gpu::{timeout::GpuId, RuntimeVariant};
use nv_rs_abi::NvStatus;
const MASK: u64 = (1u64 << 61) - 1;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    MmuFault,
    Alternate,
}
impl Mode {
    pub fn operation(self) -> u32 {
        match self {
            Self::MmuFault => 0x81,
            Self::Alternate => 0x83,
        }
    }
}
/// Partial acquisition must return its owned token; None asserts that no
/// access/selection effect occurred. An error must never free active resources.
pub struct AttemptFailure<T> {
    pub status: NvStatus,
    pub retained: Option<T>,
    pub executed: Option<NvStatus>,
}
pub struct Selected<T> {
    pub owner: T,
    pub status: NvStatus,
}
pub struct ControlFailure {
    pub unavailable: NvStatus,
    pub executed: Option<NvStatus>,
}
/// Mandatory actual HAL/services. There is no production implementation here.
/// Access owns original access-mode state plus required global/RC locks and
/// thread/module/device authority and the caller's actual initialized recovery
/// timeout. Each RC+100 call must receive that same timeout. Gr owns actual
/// selected-GR and saved state.
/// Types must enforce task-affine cleanup and retain active state on Drop.
/// Fallible wrappers must report partial effects, not fabricate success from a
/// missing void HAL. Engine resources E name the actual053822 engine/RC pair.
pub trait Backend<T, E> {
    type Access;
    type Gr;
    fn enter_access(&mut self, gpu: GpuId) -> Result<Self::Access, AttemptFailure<Self::Access>>;
    fn leave_access(&mut self, access: &mut Self::Access) -> Result<(), NvStatus>;
    /// Ok certifies actual owned GR context is usable for the next HAL call,
    /// even with nonzero native status. Otherwise return retained outer failure.
    fn select_gr(
        &mut self,
        access: &mut Self::Access,
        index: u8,
    ) -> Result<Selected<Self::Gr>, AttemptFailure<Self::Gr>>;
    /// Inner status certifies token retirement and usable Access. Uncertain
    /// actual TLS/locks/owner state is outer failure and retains the token.
    fn restore_gr(
        &mut self,
        access: &mut Self::Access,
        gr: &mut Self::Gr,
    ) -> Result<NvStatus, ControlFailure>;
    fn gr_operation(
        &mut self,
        access: &mut Self::Access,
        gr: &mut Self::Gr,
        channel: &mut T,
        operation: u32,
    ) -> Result<(), NvStatus>;
    fn engine_operation(
        &mut self,
        access: &mut Self::Access,
        engine: &mut E,
        channel: &mut T,
        operation: u32,
    ) -> Result<(), NvStatus>;
    /// Inner status is actual028131 execution with valid owners. Missing or
    /// foreign context is outer unavailability, never an executed NV status.
    fn channel_bit6(
        &mut self,
        access: &mut Self::Access,
        channel: &mut T,
    ) -> Result<NvStatus, NvStatus>;
    fn remaining_engine_reset(
        &mut self,
        access: &mut Self::Access,
        remaining: &mut u64,
    ) -> Result<(), NvStatus>;
    fn report_engine_lookup(
        &mut self,
        access: &mut Self::Access,
        descriptor: u32,
        status: NvStatus,
    ) -> Result<(), NvStatus>;
    fn report_forbidden(&mut self, access: &mut Self::Access, bits: u64) -> Result<(), NvStatus>;
    fn report_unhandled(&mut self, access: &mut Self::Access, bits: u64) -> Result<(), NvStatus>;
}
struct Engine<E> {
    descriptor: u32,
    resources: E,
    lookup_status: Option<NvStatus>,
}
/// Owns the actual ordered RC list1 engine objects. Duplicates are preserved,
/// like the original list; missing objects/RC pairs must not be registered as
/// valid E. Iterator/descriptor discovery and external serialization are required.
pub struct Engines<E, const N: usize> {
    gpu: GpuId,
    items: [Option<Engine<E>>; N],
    len: usize,
}
impl<E, const N: usize> Engines<E, N> {
    pub fn new(gpu: GpuId) -> Self {
        Self {
            gpu,
            items: core::array::from_fn(|_| None),
            len: 0,
        }
    }
    pub fn push(&mut self, descriptor: u32, resources: E) -> Result<(), E> {
        if self.len == N {
            return Err(resources);
        }
        self.items[self.len] = Some(Engine {
            descriptor,
            resources,
            lookup_status: None,
        });
        self.len += 1;
        Ok(())
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    New,
    Access,
    SelectGr,
    GrOperation,
    RestoreGr,
    EngineLookup,
    EngineOperation,
    ForbiddenBits,
    ChannelBit6,
    RemainingReset,
    Unhandled,
    RestoreAccess,
    Issued,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Unsupported,
    Gpu,
    Mask,
    Backend(NvStatus),
    /// Internal invariant violation: a live access token, a selected GR owner or
    /// an engine slot the published table claims is present went missing.
    State,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub failed_at: Option<Phase>,
    pub requested: u64,
    pub remaining: u64,
    pub processed: u64,
    pub gr_index: Option<u8>,
    pub engine_index: usize,
    pub operation_attempted: bool,
    pub unhandled: u64,
    pub bit6_status: Option<NvStatus>,
    pub select_status: [Option<NvStatus>; 8],
    pub restore_status: [Option<NvStatus>; 8],
    pub cleanup_restore_status: Option<NvStatus>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issued {
    pub processed: u64,
    pub remaining: u64,
    pub operation: u32,
    pub unhandled: u64,
}
/// Owns all objects and partial acquisition tokens, while borrowing the pending
/// actual channel. A failed run cannot restart and duplicate engine actions.
/// Explicit restoration only restores control state; channel remains pending.
pub struct Execution<'a, 'c, B: Backend<T, E>, T, E, const N: usize> {
    channel: Recovery<'a, T>,
    backend: B,
    engines: Engines<E, N>,
    table: &'c Published<'c>,
    mode: Mode,
    access: Option<B::Access>,
    selected: Option<B::Gr>,
    progress: Progress,
}
impl<'a, 'c, B: Backend<T, E>, T, E, const N: usize> Execution<'a, 'c, B, T, E, N> {
    pub fn new(
        channel: Recovery<'a, T>,
        backend: B,
        engines: Engines<E, N>,
        table: &'c Published<'c>,
        mode: Mode,
    ) -> Self {
        // A channel that is not pending recovery requests no work; defaulting to
        // an empty mask keeps this constructor panic-free.
        let requested = channel.prepared().map_or(0, |prepared| prepared.mask);
        Self {
            channel,
            backend,
            engines,
            table,
            mode,
            access: None,
            selected: None,
            progress: Progress {
                phase: Phase::New,
                failed_at: None,
                requested,
                remaining: requested,
                processed: 0,
                gr_index: None,
                engine_index: 0,
                operation_attempted: false,
                unhandled: 0,
                bit6_status: None,
                select_status: [None; 8],
                restore_status: [None; 8],
                cleanup_restore_status: None,
            },
        }
    }
    pub fn engine_lookup_status(&self, index: usize) -> Option<NvStatus> {
        self.engines.items.get(index)?.as_ref()?.lookup_status
    }
    pub fn progress(&self) -> Progress {
        self.progress
    }
    pub fn has_access(&self) -> bool {
        self.access.is_some()
    }
    pub fn has_selected_gr(&self) -> bool {
        self.selected.is_some()
    }
    fn fail(&mut self, error: Error) -> Error {
        self.progress.failed_at = Some(self.progress.phase);
        self.progress.phase = Phase::Failed;
        let status = match error {
            Error::Backend(s) => s,
            _ => NvStatus::NOT_SUPPORTED,
        };
        self.channel.fail(status);
        error
    }
    /// Issue the exact selected protocol through actual services. Returned Issued
    /// means each backend call returned; it is not a GPU reset/completion/readiness
    /// token. Unhandled work remains explicit in Issued; it is never a drain proof.
    pub fn run(&mut self, variant: RuntimeVariant) -> Result<Issued, Error> {
        if self.progress.phase != Phase::New {
            return Err(Error::Busy);
        }
        match self.run_inner(variant) {
            Ok(report) => Ok(report),
            Err(error) => Err(self.fail(error)),
        }
    }
    fn run_inner(&mut self, variant: RuntimeVariant) -> Result<Issued, Error> {
        if variant != RuntimeVariant::PfMonolithic {
            return Err(Error::Unsupported);
        }
        let Some(prepared) = self.channel.prepared() else {
            return Err(Error::Busy);
        };
        if prepared.state != super::fault_channels::RecoveryState::Prepared {
            return Err(Error::Busy);
        }
        if prepared.descriptor >> 8 == 0xd334df
            && prepared.exception.0[4] & 255 != 0
            && !prepared.gr_recorded
        {
            return Err(Error::Busy);
        }
        let gpu = prepared.gpu;
        if self.engines.gpu != gpu || self.table.owner().gpu() != gpu {
            return Err(Error::Gpu);
        }
        if self.progress.requested & !MASK != 0 {
            return Err(Error::Mask);
        }
        self.progress.phase = Phase::Access;
        self.access = Some(match self.backend.enter_access(gpu) {
            Ok(a) => a,
            Err(f) => {
                self.access = f.retained;
                return Err(Error::Backend(f.status));
            }
        });
        let access = self.access.as_mut().ok_or(Error::State)?;
        for index in 0..8 {
            let bit = 1u64 << (index + 51);
            if self.progress.requested & bit == 0 {
                continue;
            }
            self.progress.gr_index = Some(index);
            self.progress.operation_attempted = false;
            self.progress.phase = Phase::SelectGr;
            self.selected = Some(match self.backend.select_gr(access, index) {
                Ok(outcome) => {
                    self.progress.select_status[index as usize] = Some(outcome.status);
                    outcome.owner
                }
                Err(f) => {
                    self.progress.select_status[index as usize] = f.executed;
                    self.selected = f.retained;
                    return Err(Error::Backend(f.status));
                }
            });
            let selected = self.selected.as_mut().ok_or(Error::State)?;
            self.progress.phase = Phase::GrOperation;
            self.progress.operation_attempted = true;
            self.backend
                .gr_operation(
                    access,
                    selected,
                    self.channel.resources(),
                    self.mode.operation(),
                )
                .map_err(Error::Backend)?;
            self.progress.processed |= bit;
            self.progress.phase = Phase::RestoreGr;
            match self.backend.restore_gr(access, selected) {
                Ok(status) => self.progress.restore_status[index as usize] = Some(status),
                Err(f) => {
                    self.progress.restore_status[index as usize] = f.executed;
                    return Err(Error::Backend(f.unavailable));
                }
            }
            self.selected = None;
        }
        self.progress.gr_index = None;
        for index in 0..self.engines.len {
            self.progress.engine_index = index;
            self.progress.operation_attempted = false;
            self.progress.phase = Phase::EngineLookup;
            let engine = self
                .engines
                .items
                .get_mut(index)
                .and_then(|slot| slot.as_mut())
                .ok_or(Error::State)?;
            let rc = match engine_discovery::translate(
                self.table.records(),
                Selector::Column(Column::DESCRIPTOR, engine.descriptor),
                Column::new(5).map_err(Error::Backend)?,
            ) {
                Ok(value) => {
                    engine.lookup_status = Some(NvStatus::OK);
                    value.value
                }
                Err(status) => {
                    engine.lookup_status = Some(status);
                    self.backend
                        .report_engine_lookup(access, engine.descriptor, status)
                        .map_err(Error::Backend)?;
                    continue;
                }
            };
            if rc >= 61 {
                return Err(Error::Mask);
            }
            let bit = 1u64 << rc;
            if self.progress.remaining & bit == 0 {
                continue;
            }
            self.progress.phase = Phase::EngineOperation;
            self.progress.operation_attempted = true;
            self.backend
                .engine_operation(
                    access,
                    &mut engine.resources,
                    self.channel.resources(),
                    self.mode.operation(),
                )
                .map_err(Error::Backend)?;
            self.progress.processed |= bit;
        }
        self.progress.engine_index = self.engines.len;
        let forbidden = self.progress.remaining & 0x38;
        if forbidden != 0 {
            self.progress.phase = Phase::ForbiddenBits;
            self.backend
                .report_forbidden(access, forbidden)
                .map_err(Error::Backend)?;
        }
        if self.progress.remaining & (1 << 6) != 0 {
            self.progress.phase = Phase::ChannelBit6;
            self.progress.operation_attempted = true;
            self.progress.bit6_status = Some(
                self.backend
                    .channel_bit6(access, self.channel.resources())
                    .map_err(Error::Backend)?,
            );
            self.progress.remaining &= !(1 << 6);
            self.progress.processed |= 1 << 6;
        }
        if self.mode == Mode::Alternate {
            self.progress.phase = Phase::RemainingReset;
            self.progress.operation_attempted = true;
            self.backend
                .remaining_engine_reset(access, &mut self.progress.remaining)
                .map_err(Error::Backend)?;
            if self.progress.remaining & !MASK != 0 {
                return Err(Error::Mask);
            }
        }
        self.progress.unhandled = self.progress.remaining & !self.progress.processed;
        if self.progress.unhandled != 0 {
            self.progress.phase = Phase::Unhandled;
            for bit in 0..61 {
                let mask = 1u64 << bit;
                if self.progress.unhandled & mask != 0 {
                    self.backend
                        .report_unhandled(access, mask)
                        .map_err(Error::Backend)?;
                }
            }
        }
        self.progress.phase = Phase::RestoreAccess;
        self.backend.leave_access(access).map_err(Error::Backend)?;
        self.access = None;
        self.progress.phase = Phase::Issued;
        Ok(Issued {
            processed: self.progress.processed,
            remaining: self.progress.remaining,
            operation: self.mode.operation(),
            unhandled: self.progress.unhandled,
        })
    }
    /// Restore held GR/access after failed or uncertain issue. No operation is
    /// retried, processed masks are preserved, and recovery stays failed/pending.
    pub fn restore_after_failure(&mut self) -> Result<(), Error> {
        if self.progress.phase != Phase::Failed {
            return Err(Error::Busy);
        }
        if let Some(gr) = self.selected.as_mut() {
            match self
                .backend
                .restore_gr(self.access.as_mut().ok_or(Error::Busy)?, gr)
            {
                Ok(status) => self.progress.cleanup_restore_status = Some(status),
                Err(f) => {
                    self.progress.cleanup_restore_status = f.executed;
                    return Err(Error::Backend(f.unavailable));
                }
            }
            self.selected = None;
        }
        if let Some(access) = self.access.as_mut() {
            self.backend.leave_access(access).map_err(Error::Backend)?;
            self.access = None;
        }
        Ok(())
    }
}
#[cfg(test)]
#[path = "mmu_recovery_tests.rs"]
mod tests;
