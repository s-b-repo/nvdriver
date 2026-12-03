//! Caller-owned, unpublished native020153 helper subgraph. Actual020711/712
//! construction and shared dispatch, not an invented complete37-slot factory.
//! Existing type200 resource bytes supply untouched initial state. The complete
//! factory/policy/slot graph is still required before any pool publication.
use super::{clock_objects as co, clock_pool as cp, registers::RegisterIo};
use co::{
    BaseState, FixedMethod, Header, ListId, ListLayout, OriginalMethod, RecordId, RecordLink,
    TemplateId,
};
use core::{
    num::NonZeroU32,
    sync::atomic::{AtomicU32, Ordering},
};
use cp::{MethodId, ObjectId};
use nv_rs_abi::NvStatus;

include!("clock_owned_templates.rs");
const LEVEL_BASE: usize = 0x910;
const LEVEL_STRIDE: usize = 0x5370;
const CRYSTAL_OFFSET: usize = 0x4ef8;
include!("clock_owned_call_offsets.rs");
const MIN_POOL_BYTES: usize = 0x2a491;
static NEXT_NAMESPACE: AtomicU32 = AtomicU32::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalParentId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    Absent,
    Internal(ObjectId),
    External(ExternalParentId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Pool { level: u8, offset: u16 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Crystal020712,
    Conditional020711,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub location: Location,
    pub kind: Kind,
    pub parent: Parent,
    pub method_8: Option<MethodId>,
    pub template_0: Option<TemplateId>,
    pub methods_10_38: [Option<MethodId>; 6],
    pub word_50: u64,
    pub word_58: u32,
    pub byte_5c: u8,
    pub complete: bool,
}
struct Entry {
    location: Location,
    kind: Kind,
    parent: Parent,
    object: cp::Object,
    base: BaseState,
    complete: bool,
}
/// Vacant capacity is not a constructed/default object. All live entries are
/// inserted by the verified native constructors below using actual seed bytes.
pub struct Slot {
    entry: Option<Entry>,
}
impl Slot {
    pub const fn vacant() -> Self {
        Self { entry: None }
    }
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.entry.as_ref().map(|e| Snapshot {
            location: e.location,
            kind: e.kind,
            parent: e.parent,
            method_8: e.object.method_8,
            template_0: e.base.template_0,
            methods_10_38: e.base.methods_10_38,
            word_50: e.base.word_50,
            word_58: e.base.word_58,
            byte_5c: e.base.byte_5c,
            complete: e.complete,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildError {
    Backend(NvStatus),
    Capacity,
    OccupiedStorage,
    ShortPool,
    NamespaceExhausted,
    MissingParent,
    WrongOwner,
    UnresolvedEmbeddedParent,
    MissingType200,
    MissingBacking,
    InvalidResourceLink,
    ResourceCycle,
    ShortClockManager,
    UninitializedClockManager,
}
/// Actual preexisting ClockManager+1300 PLL-settle-time scalar tested by020153.
/// This object is not a native helper target and is never reinitialized here.
pub struct ClockManagerSeed {
    pub owner: NonZeroU32,
    pub pll_settle_time_1300: NonZeroU32,
}
impl ClockManagerSeed {
    pub fn decode_original_layout(owner: NonZeroU32, clock: &[u8]) -> Result<Self, BuildError> {
        let raw = clock
            .get(0x1300..0x1304)
            .ok_or(BuildError::ShortClockManager)?;
        let value = u32::from_le_bytes(raw.try_into().map_err(|source| {
            crate::note::translated(
                "src/nvidia/src/gpu/clock_owned.rs:114",
                BuildError::ShortClockManager,
                source,
            )
        })?);
        Ok(Self {
            owner,
            pll_settle_time_1300: NonZeroU32::new(value)
                .ok_or(BuildError::UninitializedClockManager)?,
        })
    }
}
/// Actual preallocated object-store entry029329 {kind0,object8,next10}, with
/// an added Rust owner capability. A matching null object is an error, not a
/// request to allocate or skip to a later duplicate type200.
pub struct Resource<'a> {
    pub kind: u32,
    pub owner: NonZeroU32,
    pub object: Option<&'a mut [u8]>,
    pub next: Option<usize>,
}
pub struct Backing<'a> {
    pub owner: NonZeroU32,
    pub bytes: &'a mut [u8],
}
pub fn lookup_type200<'a>(
    resources: &'a mut [Resource<'_>],
    mut head: Option<usize>,
    owner: NonZeroU32,
) -> Result<Backing<'a>, BuildError> {
    let mut found = None;
    for _ in 0..=resources.len() {
        let Some(index) = head else { break };
        let entry = resources
            .get(index)
            .ok_or(BuildError::InvalidResourceLink)?;
        if entry.owner != owner {
            return Err(BuildError::WrongOwner);
        }
        if entry.kind == 0x200 {
            found = Some(index);
            break;
        }
        head = entry.next;
    }
    let Some(index) = found else {
        return Err(if head.is_some() {
            BuildError::ResourceCycle
        } else {
            BuildError::MissingType200
        });
    };
    let entry = &mut resources[index];
    Ok(Backing {
        owner,
        bytes: entry
            .object
            .as_deref_mut()
            .ok_or(BuildError::MissingBacking)?,
    })
}
pub trait Services: RegisterIo {
    fn owner_key(&self) -> NonZeroU32;
    fn validate_external_parent(&mut self, parent: ExternalParentId) -> Result<(), NvStatus>;
    fn clock_assert_020158(&mut self) -> Result<(), NvStatus>;
    fn external_deactivate(&mut self, object: ObjectId, method: MethodId) -> Result<(), NvStatus>;
}
/// `slots` and the resource backing must come from caller/heap storage. This
/// type puts neither the large factory pool nor a fixed object arena on the
/// kernel stack. It retains exclusive storage and backend owner for its life.
pub struct Registry<'a, B> {
    slots: &'a mut [Slot],
    _resource: &'a mut [u8],
    services: &'a mut B,
    namespace: u32,
    owner: NonZeroU32,
    len: usize,
    failed: Option<NvStatus>,
}
fn header(id: TemplateId) -> Option<Header> {
    HEADERS.iter().find(|(key, _)| *key == id).map(|(_, h)| *h)
}
impl<'a, B: Services> Registry<'a, B> {
    /// Construct actual native helper objects at their original020153 offsets:
    /// crystal then3f58/bc8/3340/2528/1ab0 for each of8levels. This
    /// helper group is a strict subset of020153; full earlier factory/VBIOS/
    /// memory-system/clock policy must still execute in its original order.
    /// Resource bytes provide actual seed fields at the helper-entry stage,
    /// not a guessed zero allocation. Live Rust object state resides in slots;
    /// the borrowed resource is retained, not exposed as a completed pool image.
    /// No active slot/depth/current-pool is fabricated or published here.
    /// Do not run this isolated helper builder AFTER clock_level::Producer: that
    /// producer already executed every helper. Full graph binding must decode
    /// its construction journal and final images without rerunning MMIO.
    pub fn construct_helpers(
        slots: &'a mut [Slot],
        backing: Backing<'a>,
        embedded: ClockManagerSeed,
        services: &'a mut B,
    ) -> Result<Self, BuildError> {
        if slots.len() < 48 || slots.len() > u16::MAX as usize {
            return Err(BuildError::Capacity);
        }
        if slots.iter().any(|s| s.entry.is_some()) {
            return Err(BuildError::OccupiedStorage);
        }
        if backing.owner != services.owner_key() || embedded.owner != services.owner_key() {
            return Err(BuildError::WrongOwner);
        }
        if backing.bytes.len() < MIN_POOL_BYTES {
            return Err(BuildError::ShortPool);
        }
        let namespace = NEXT_NAMESPACE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n <= u16::MAX as u32).then_some(n + 1)
            })
            .map_err(|source| {
                crate::note::translated(
                    "src/nvidia/src/gpu/clock_owned.rs:226",
                    BuildError::NamespaceExhausted,
                    source,
                )
            })?;
        let owner = services.owner_key();
        let mut registry = Self {
            slots,
            _resource: backing.bytes,
            services,
            namespace,
            owner,
            len: 0,
            failed: None,
        };
        // NonZero PLL-settle-time seed is intentionally not replaced with an invented
        // initialized PLL policy; it is an actual caller prerequisite.
        _ = embedded.pll_settle_time_1300;
        for level in 0..8_u8 {
            let parent = if level == 0 {
                Parent::Absent
            } else {
                Parent::Internal(
                    registry
                        .find(Location::Pool {
                            level: level - 1,
                            offset: CRYSTAL_OFFSET as u16,
                        })
                        .ok_or(BuildError::MissingParent)?,
                )
            };
            let byte_5c = registry.seed(level, CRYSTAL_OFFSET);
            registry.construct(
                Location::Pool {
                    level,
                    offset: CRYSTAL_OFFSET as u16,
                },
                Kind::Crystal020712,
                parent,
                byte_5c,
            )?;
            for offset in CONDITIONAL_OFFSETS {
                registry.conditional_level(level, offset)?;
            }
        }
        Ok(registry)
    }
    fn seed(&self, level: u8, offset: usize) -> u8 {
        self._resource[LEVEL_BASE + usize::from(level) * LEVEL_STRIDE + offset + 0x5c]
    }
    fn conditional_level(&mut self, level: u8, offset: usize) -> Result<ObjectId, BuildError> {
        let parent = if level == 0 {
            Parent::Absent
        } else {
            Parent::Internal(
                self.find(Location::Pool {
                    level: level - 1,
                    offset: offset as u16,
                })
                .ok_or(BuildError::MissingParent)?,
            )
        };
        self.construct(
            Location::Pool {
                level,
                offset: offset as u16,
            },
            Kind::Conditional020711,
            parent,
            self.seed(level, offset),
        )
    }
    fn check_owner(&self) -> Result<(), NvStatus> {
        if self.services.owner_key() == self.owner {
            Ok(())
        } else {
            Err(NvStatus(0x40))
        }
    }
    fn active(&self) -> Result<(), NvStatus> {
        self.check_owner()?;
        if self.failed.is_some() {
            Err(NvStatus(0x40))
        } else {
            Ok(())
        }
    }
    /// Safety/backend failure is not an original callback return. Until actual
    /// recovery exists the owned graph is quarantined, including a retained
    /// temporary return-only method. It cannot be retried as successful init.
    pub fn quarantined_error(&self) -> Option<NvStatus> {
        self.failed
    }
    fn missing_shape<T>(&mut self, id: ObjectId) -> Result<T, NvStatus> {
        self.entry(id)?;
        self.failed = Some(NvStatus::NOT_SUPPORTED);
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn index(&self, id: ObjectId) -> Result<usize, NvStatus> {
        self.check_owner()?;
        let raw = id.0.get();
        let low = (raw & 0xffff) as usize;
        if raw >> 16 != self.namespace || low == 0 || low > self.len {
            return Err(NvStatus(0x40));
        }
        Ok(low - 1)
    }
    fn entry(&self, id: ObjectId) -> Result<&Entry, NvStatus> {
        self.slots[self.index(id)?]
            .entry
            .as_ref()
            .ok_or(NvStatus(0x40))
    }
    fn entry_mut(&mut self, id: ObjectId) -> Result<&mut Entry, NvStatus> {
        self.active()?;
        let index = self.index(id)?;
        self.slots[index].entry.as_mut().ok_or(NvStatus(0x40))
    }
    fn object_id(&self, index: usize) -> Option<ObjectId> {
        NonZeroU32::new((self.namespace << 16) | (index as u32 + 1)).map(ObjectId)
    }
    pub fn find(&self, location: Location) -> Option<ObjectId> {
        self.slots[..self.len]
            .iter()
            .position(|s| s.entry.as_ref().is_some_and(|e| e.location == location))
            .and_then(|i| self.object_id(i))
    }
    pub fn snapshot(&self, id: ObjectId) -> Result<Snapshot, NvStatus> {
        let index = self.index(id)?;
        self.slots[index].snapshot().ok_or(NvStatus(0x40))
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    fn validate_parent(&mut self, parent: Parent) -> Result<(), BuildError> {
        match parent {
            Parent::Absent => Ok(()),
            Parent::Internal(id) => {
                let e = self.entry(id).map_err(BuildError::Backend)?;
                if e.complete {
                    Ok(())
                } else {
                    Err(BuildError::MissingParent)
                }
            }
            Parent::External(id) => self
                .services
                .validate_external_parent(id)
                .map_err(BuildError::Backend),
        }
    }
    fn construct(
        &mut self,
        location: Location,
        kind: Kind,
        parent: Parent,
        byte_5c: u8,
    ) -> Result<ObjectId, BuildError> {
        self.check_owner().map_err(BuildError::Backend)?;
        self.validate_parent(parent)?;
        if self.len == self.slots.len() {
            return Err(BuildError::Capacity);
        }
        let template = match kind {
            Kind::Crystal020712 => CRYSTAL_TEMPLATE,
            Kind::Conditional020711 => {
                if parent == Parent::Absent {
                    CONDITIONAL_BASE_TEMPLATE
                } else {
                    CONDITIONAL_PARENT_TEMPLATE
                }
            }
        };
        let h = header(template).ok_or(BuildError::MissingParent)?;
        let index = self.len;
        let id = self.object_id(index).ok_or(BuildError::Capacity)?;
        self.slots[index].entry = Some(Entry {
            location,
            kind,
            parent,
            object: cp::Object {
                method_8: h.method_8,
            },
            base: BaseState {
                template_0: h.template_0,
                methods_10_38: h.methods_10_38,
                word_50: 0xffffffff00000000,
                word_58: 0,
                byte_5c,
            },
            complete: false,
        });
        self.len += 1;
        if kind == Kind::Crystal020712 {
            match parent {
                Parent::Absent => {
                    let boot = self
                        .services
                        .read32(0x101000)
                        .map_err(BuildError::Backend)?;
                    self.entry_mut(id)
                        .map_err(BuildError::Backend)?
                        .base
                        .word_50 |= if boot & 0x40 == 0 { 27000 } else { 25000 };
                }
                Parent::Internal(previous) => {
                    let prior = self.entry(previous).map_err(BuildError::Backend)?;
                    let (value, aux) = (prior.base.word_50, prior.base.word_58);
                    let entry = self.entry_mut(id).map_err(BuildError::Backend)?;
                    entry.base.word_50 = value;
                    entry.base.word_58 = aux;
                }
                Parent::External(_) => return Err(BuildError::UnresolvedEmbeddedParent),
            }
        }
        self.entry_mut(id).map_err(BuildError::Backend)?.complete = true;
        Ok(id)
    }

    pub fn deactivate(&mut self, id: ObjectId) -> Result<(), NvStatus> {
        self.active()?;
        let e = self.entry(id)?;
        if !e.complete {
            return Err(NvStatus(0x40));
        }
        let method = e.object.method_8.ok_or(NvStatus(0x40))?;
        cp::Io::deactivate(self, id, method)
    }
}
impl<B: Services> cp::Io for Registry<'_, B> {
    fn current_pool(&mut self) -> Result<Option<cp::PoolId>, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    } // Full020153 is not complete/published.
    fn pool(&mut self, _: cp::PoolId) -> Result<&mut cp::Pool, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn node(&mut self, _: cp::NodeId) -> Result<&mut cp::Node, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn object(&mut self, id: ObjectId) -> Result<&mut cp::Object, NvStatus> {
        Ok(&mut self.entry_mut(id)?.object)
    }
    fn deactivate(&mut self, id: ObjectId, method: MethodId) -> Result<(), NvStatus> {
        self.active()?;
        let e = self.entry(id)?;
        if !e.complete {
            return Err(NvStatus(0x40));
        }
        let result = co::deactivate(self, id, method).map_err(co::Error::status);
        if let Err(cause) = result {
            self.failed = Some(cause);
        }
        result
    }
}
impl<B: Services> co::Io for Registry<'_, B> {
    fn original_method(&mut self, id: MethodId) -> Result<OriginalMethod, NvStatus> {
        self.active()?;
        Ok(OriginalMethod::from_580_text_offset(id.0.get() - 1))
    }
    fn base_state(&mut self, id: ObjectId) -> Result<&mut BaseState, NvStatus> {
        Ok(&mut self.entry_mut(id)?.base)
    }
    fn template(&mut self, id: TemplateId) -> Result<Header, NvStatus> {
        self.check_owner()?;
        match header(id) {
            Some(h) => Ok(h),
            None => {
                self.failed = Some(NvStatus::NOT_SUPPORTED);
                Err(NvStatus::NOT_SUPPORTED)
            }
        }
    }
    fn noop_method(&mut self) -> Result<MethodId, NvStatus> {
        Ok(NOOP_METHOD)
    }
    fn word_40(&mut self, id: ObjectId) -> Result<u64, NvStatus> {
        Ok(match self.entry(id)?.parent {
            Parent::Absent => 0,
            Parent::Internal(p) => u64::from(p.0.get()),
            Parent::External(p) => (1_u64 << 63) | u64::from(p.0.get()),
        })
    }
    fn fixed_method(&mut self, m: FixedMethod) -> Result<MethodId, NvStatus> {
        Ok(match m {
            FixedMethod::Nv020586 => FIXED_020586,
            FixedMethod::Nv020592 => FIXED_020592,
            FixedMethod::Nv021059 => FIXED_021059,
        })
    }
    fn clock_assert(&mut self, _: ObjectId) -> Result<(), NvStatus> {
        self.check_owner()?;
        let result = self.services.clock_assert_020158();
        if let Err(cause) = result {
            self.failed = Some(cause);
        }
        result
    }
    fn external_deactivate(&mut self, id: ObjectId, m: MethodId) -> Result<(), NvStatus> {
        self.entry(id)?;
        let result = self.services.external_deactivate(id, m);
        if let Err(cause) = result {
            self.failed = Some(cause);
        }
        result
    }
    fn child_60(&mut self, id: ObjectId) -> Result<Option<ObjectId>, NvStatus> {
        self.missing_shape(id)
    }
    fn list_count(&mut self, id: ObjectId, _: ListLayout) -> Result<u8, NvStatus> {
        self.missing_shape(id)
    }
    fn child_list(&mut self, id: ObjectId, _: ListLayout) -> Result<Option<ListId>, NvStatus> {
        self.missing_shape(id)
    }
    fn list_child(&mut self, _: ListId, _: u8) -> Result<Option<ObjectId>, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn word_74(&mut self, id: ObjectId) -> Result<&mut u16, NvStatus> {
        self.missing_shape(id)
    }
    fn byte_80(&mut self, id: ObjectId) -> Result<&mut u8, NvStatus> {
        self.missing_shape(id)
    }
    fn divider_state(&mut self, id: ObjectId) -> Result<&mut co::DividerState, NvStatus> {
        self.missing_shape(id)
    }
    fn word_68(&mut self, id: ObjectId) -> Result<&mut u64, NvStatus> {
        self.missing_shape(id)
    }
    fn word_a8(&mut self, id: ObjectId) -> Result<&mut u16, NvStatus> {
        self.missing_shape(id)
    }
    fn word_bc(&mut self, id: ObjectId) -> Result<&mut u16, NvStatus> {
        self.missing_shape(id)
    }
    fn wide_divider_state(&mut self, id: ObjectId) -> Result<&mut co::WideDividerState, NvStatus> {
        self.missing_shape(id)
    }
    fn record_link(&mut self, id: ObjectId, _: RecordLink) -> Result<Option<RecordId>, NvStatus> {
        self.missing_shape(id)
    }
    fn record(&mut self, _: RecordId) -> Result<&mut cp::Record, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};
    include!("clock_owned_oracle.rs");
    fn nz(v: u32) -> NonZeroU32 {
        NonZeroU32::new(v).unwrap()
    }
    struct World {
        boot: u32,
        reads: Vec<u32>,
        owner: NonZeroU32,
        fail: Option<NvStatus>,
        external_parent: bool,
        assertions: u32,
    }
    impl RegisterIo for World {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            self.reads.push(offset);
            assert_eq!(offset, 0x101000);
            self.fail.map_or(Ok(self.boot), Err)
        }
        fn write32(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
            panic!("native constructors do not write hardware")
        }
    }
    impl Services for World {
        fn owner_key(&self) -> NonZeroU32 {
            self.owner
        }
        fn validate_external_parent(&mut self, parent: ExternalParentId) -> Result<(), NvStatus> {
            if self.external_parent && parent.0 == nz(17) {
                Ok(())
            } else {
                Err(NvStatus::NOT_SUPPORTED)
            }
        }
        fn clock_assert_020158(&mut self) -> Result<(), NvStatus> {
            self.assertions += 1;
            Err(NvStatus::NOT_SUPPORTED)
        }
        fn external_deactivate(&mut self, _: ObjectId, _: MethodId) -> Result<(), NvStatus> {
            Err(NvStatus::NOT_SUPPORTED)
        }
    }
    fn world(seed: u32) -> World {
        World {
            boot: seed.wrapping_mul(0x9e3779b9) ^ 0xa5a55a5a,
            reads: Vec::new(),
            owner: nz(1),
            fail: None,
            external_parent: true,
            assertions: 0,
        }
    }
    fn storage() -> Vec<Slot> {
        (0..48).map(|_| Slot::vacant()).collect()
    }
    fn backing(seed: u32) -> Vec<u8> {
        let mut raw = vec![0xa5; MIN_POOL_BYTES];
        for level in 0..8 {
            raw[LEVEL_BASE + level * LEVEL_STRIDE + CRYSTAL_OFFSET + 0x5c] =
                (seed + level as u32 * 13) as u8;
            for (j, offset) in CONDITIONAL_OFFSETS.into_iter().enumerate() {
                raw[LEVEL_BASE + level * LEVEL_STRIDE + offset + 0x5c] =
                    (seed + level as u32 * 13 + (j as u32 + 1) * 7) as u8;
            }
        }
        raw
    }
    fn embedded(_seed: u32, _parent: bool) -> ClockManagerSeed {
        ClockManagerSeed {
            owner: nz(1),
            pll_settle_time_1300: nz(1),
        }
    }
    fn mix(hash: &mut u64, value: u32) {
        for b in value.to_le_bytes() {
            *hash = (*hash ^ u64::from(b)).wrapping_mul(1099511628211);
        }
    }
    fn snapshot<B: Services>(registry: &Registry<'_, B>, hash: &mut u64, reads: u32) {
        mix(hash, registry.len() as u32);
        mix(hash, reads);
        for i in 0..registry.len() {
            let s = registry.snapshot(registry.object_id(i).unwrap()).unwrap();
            assert!(s.complete);
            mix(
                hash,
                match s.location {
                    Location::Pool { level, offset } => {
                        (u32::from(level) << 16) | u32::from(offset)
                    }
                },
            );
            mix(
                hash,
                match s.kind {
                    Kind::Crystal020712 => 0,
                    Kind::Conditional020711 => 1,
                },
            );
            mix(
                hash,
                match s.parent {
                    Parent::Absent => 0,
                    Parent::Internal(p) => {
                        assert_eq!(p.0.get() >> 16, registry.namespace);
                        p.0.get() & 0xffff
                    }
                    Parent::External(_) => 0xfffffff0,
                },
            );
            mix(hash, s.template_0.unwrap().0.get());
            mix(hash, s.method_8.unwrap().0.get());
            for m in s.methods_10_38 {
                mix(hash, m.map_or(0, |m| m.0.get()));
            }
            mix(hash, s.word_50 as u32);
            mix(hash, (s.word_50 >> 32) as u32);
            mix(hash, s.word_58);
            mix(hash, u32::from(s.byte_5c));
        }
    }
    #[test]
    fn original_c_512_native_factory_helper_graphs_with_owned_dispatch() {
        let mut hash = 14695981039346656037_u64;
        let mut cases = 0;
        for parent in [false, true] {
            for seed in 0..256 {
                let mut slots = storage();
                let mut raw = backing(seed);
                let mut services = world(seed);
                let mut registry = Registry::construct_helpers(
                    &mut slots,
                    Backing {
                        owner: nz(1),
                        bytes: &mut raw,
                    },
                    embedded(seed, parent),
                    &mut services,
                )
                .unwrap();
                assert_eq!(registry.services.reads, [0x101000]);
                snapshot(&registry, &mut hash, 1);
                for i in 0..registry.len() {
                    let id = registry.object_id(i).expect("live object id");
                    registry.deactivate(id).unwrap();
                }
                snapshot(&registry, &mut hash, 1);
                assert_eq!(registry.services.assertions, 0);
                assert_eq!(
                    cp::Io::current_pool(&mut registry),
                    Err(NvStatus::NOT_SUPPORTED)
                );
                cases += 1;
            }
        }
        assert_eq!(cases, ORIGINAL_CASES);
        assert_eq!(hash, ORIGINAL_HASH);
    }
    #[test]
    fn existing_store_lookup_never_allocates_or_skips_matching_null_payload() {
        let mut first = vec![0x11; 32];
        let mut second = vec![0x22; 32];
        let mut entries = [
            Resource {
                kind: 1,
                owner: nz(1),
                object: Some(&mut first),
                next: Some(1),
            },
            Resource {
                kind: 0x200,
                owner: nz(1),
                object: Some(&mut second),
                next: None,
            },
        ];
        assert_eq!(
            lookup_type200(&mut entries, Some(0), nz(1)).unwrap().bytes[0],
            0x22
        );
        entries[0].kind = 0x200;
        entries[0].object = None;
        assert!(matches!(
            lookup_type200(&mut entries, Some(0), nz(1)),
            Err(BuildError::MissingBacking)
        ));
        entries[0].kind = 1;
        entries[1].kind = 2;
        entries[1].next = Some(0);
        assert!(matches!(
            lookup_type200(&mut entries, Some(0), nz(1)),
            Err(BuildError::ResourceCycle)
        ));
        assert!(matches!(
            lookup_type200(&mut entries, Some(2), nz(1)),
            Err(BuildError::InvalidResourceLink)
        ));
        assert!(matches!(
            lookup_type200(&mut entries, None, nz(1)),
            Err(BuildError::MissingType200)
        ));
        assert!(matches!(
            lookup_type200(&mut entries, Some(0), nz(2)),
            Err(BuildError::WrongOwner)
        ));
    }
    #[test]
    fn read_failure_retains_real_constructor_header_and_partial_state() {
        let mut slots = storage();
        let mut raw = backing(7);
        let mut services = world(7);
        services.fail = Some(NvStatus(0x51));
        assert!(matches!(
            Registry::construct_helpers(
                &mut slots,
                Backing {
                    owner: nz(1),
                    bytes: &mut raw
                },
                embedded(7, false),
                &mut services
            ),
            Err(BuildError::Backend(NvStatus(0x51)))
        ));
        let partial = slots[0].snapshot().unwrap();
        assert!(!partial.complete);
        assert_eq!(partial.word_50, 0xffffffff00000000);
        assert_eq!(partial.word_58, 0);
        assert_eq!(partial.byte_5c, 7);
        assert_eq!(partial.template_0, Some(CRYSTAL_TEMPLATE));
        assert!(slots[1].snapshot().is_none());
        assert!(matches!(
            Registry::construct_helpers(
                &mut slots,
                Backing {
                    owner: nz(1),
                    bytes: &mut raw
                },
                embedded(7, false),
                &mut services
            ),
            Err(BuildError::OccupiedStorage)
        ));
    }
    #[test]
    fn storage_owner_and_generation_are_enforced_without_empty_pool_success() {
        let mut slots = storage();
        let mut raw = backing(0);
        let mut services = world(0);
        assert!(matches!(
            Registry::construct_helpers(
                &mut slots,
                Backing {
                    owner: nz(2),
                    bytes: &mut raw
                },
                embedded(0, false),
                &mut services
            ),
            Err(BuildError::WrongOwner)
        ));
        let old = {
            let registry = Registry::construct_helpers(
                &mut slots,
                Backing {
                    owner: nz(1),
                    bytes: &mut raw,
                },
                embedded(0, false),
                &mut services,
            )
            .unwrap();
            registry
                .find(Location::Pool {
                    level: 0,
                    offset: CRYSTAL_OFFSET as u16,
                })
                .unwrap()
        };
        for slot in &mut slots {
            *slot = Slot::vacant();
        } // Explicit unpublished software-storage disposal.
        let mut registry = Registry::construct_helpers(
            &mut slots,
            Backing {
                owner: nz(1),
                bytes: &mut raw,
            },
            embedded(0, false),
            &mut services,
        )
        .unwrap();
        assert_eq!(registry.snapshot(old), Err(NvStatus(0x40)));
        let id = registry
            .find(Location::Pool {
                level: 0,
                offset: CRYSTAL_OFFSET as u16,
            })
            .unwrap();
        registry.services.owner = nz(2);
        assert_eq!(registry.deactivate(id), Err(NvStatus(0x40)));
    }
    #[test]
    fn actual_clock_prerequisite_requires_pll_settle_scalar_without_parent_fields() {
        assert!(matches!(
            ClockManagerSeed::decode_original_layout(nz(1), &[0; 4]),
            Err(BuildError::ShortClockManager)
        ));
        let mut bytes = [0_u8; 0x135d];
        assert!(matches!(
            ClockManagerSeed::decode_original_layout(nz(1), &bytes),
            Err(BuildError::UninitializedClockManager)
        ));
        bytes[0x1300] = 1;
        bytes[0x1340..].fill(0xff);
        let seed = ClockManagerSeed::decode_original_layout(nz(1), &bytes).unwrap();
        assert_eq!(seed.pll_settle_time_1300, nz(1));
    }
    #[test]
    fn unavailable_owned_dispatch_is_quarantined_even_for_later_noop() {
        let mut slots = storage();
        let mut raw = backing(5);
        let mut services = world(5);
        let mut registry = Registry::construct_helpers(
            &mut slots,
            Backing {
                owner: nz(1),
                bytes: &mut raw,
            },
            embedded(5, false),
            &mut services,
        )
        .unwrap();
        let id = registry
            .find(Location::Pool {
                level: 0,
                offset: CRYSTAL_OFFSET as u16,
            })
            .unwrap();
        co::Io::base_state(&mut registry, id).unwrap().word_50 &= 0xffffffff00000000;
        assert_eq!(registry.deactivate(id), Err(NvStatus::NOT_SUPPORTED));
        assert_eq!(registry.quarantined_error(), Some(NvStatus::NOT_SUPPORTED));
        assert_eq!(registry.deactivate(id), Err(NvStatus(0x40)));
        assert_eq!(
            cp::Io::deactivate(&mut registry, id, NOOP_METHOD),
            Err(NvStatus(0x40))
        );
        assert_eq!(
            co::deactivate(&mut registry, id, NOOP_METHOD),
            Err(co::Error::Backend(NvStatus(0x40)))
        );
        assert!(co::Io::base_state(&mut registry, id).is_err());
        assert_eq!(registry.services.assertions, 1);
        assert_eq!(registry.snapshot(id).unwrap().byte_5c, 5);
    }
}
