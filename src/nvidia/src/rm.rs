//! Per-open-file resource namespace and backend-owned object lifetimes.
//!
//! Allocation metadata is published only after backend construction succeeds.
//! GPU classes require a real backend. The default backend cannot allocate them.
//! Caller security, privileged class checks and DMA ownership belong to the OS
//! adapter/backend; a parent-list match is not a privilege grant.
use crate::{
    resources::{lookup, parameter_size, ResourceDescriptor},
    transport::RmBackend,
};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use nv_rs_abi::{NvStatus, RmAlloc, RmControl, RmFree};
static NEXT_CLIENT: AtomicU32 = AtomicU32::new(0);
// Process-context reservation registry. Kernel adapter serializes RM calls
// with its device mutex; atomics also protect independent host test instances.
// Never acquire this bounded lock from an interrupt callback.
const CLIENT_SLOTS: usize = 4096;
static CLIENT_IDS: [AtomicU32; CLIENT_SLOTS] = [const { AtomicU32::new(0) }; CLIENT_SLOTS];
static CLIENT_LOCK: AtomicBool = AtomicBool::new(false);
struct ClientGuard;
impl ClientGuard {
    fn lock() -> Self {
        while CLIENT_LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}
impl Drop for ClientGuard {
    fn drop(&mut self) {
        CLIENT_LOCK.store(false, Ordering::Release);
    }
}
fn reserve_client(requested: u32) -> Result<u32, NvStatus> {
    let _guard = ClientGuard::lock();
    let slot = CLIENT_IDS
        .iter()
        .position(|x| x.load(Ordering::Relaxed) == 0)
        .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
    if requested != 0 {
        if CLIENT_IDS
            .iter()
            .any(|x| x.load(Ordering::Relaxed) == requested)
        {
            return Err(NvStatus(0x19));
        }
        CLIENT_IDS[slot].store(requested, Ordering::Relaxed);
        return Ok(requested);
    }
    const BASE: u32 = 0xc1d00000;
    const INDEX_MASK: u32 = 0x000fffff;
    let mut index = NEXT_CLIENT.load(Ordering::Relaxed);
    for _ in 0..1024 {
        let mut candidate = BASE | index;
        let next = (index + 1) & INDEX_MASK;
        loop {
            if !CLIENT_IDS
                .iter()
                .any(|x| x.load(Ordering::Relaxed) == candidate)
            {
                CLIENT_IDS[slot].store(candidate, Ordering::Relaxed);
                NEXT_CLIENT.store(next, Ordering::Relaxed);
                return Ok(candidate);
            }
            let Some(value) = candidate.checked_add(0x400) else {
                break;
            };
            if value & !INDEX_MASK != BASE {
                break;
            }
            candidate = value;
        }
        index = next;
    }
    Err(NvStatus::INSUFFICIENT_RESOURCES)
}
fn release_client(root: u32) {
    let _guard = ClientGuard::lock();
    if let Some(slot) = CLIENT_IDS
        .iter()
        .find(|x| x.load(Ordering::Relaxed) == root)
    {
        slot.store(0, Ordering::Relaxed);
    }
}
const INVALID_CLIENT: NvStatus = NvStatus(0x23);
const INVALID_NEW: NvStatus = NvStatus(0x34);
const INVALID_PARENT: NvStatus = NvStatus(0x36);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Object {
    pub root: u32,
    pub handle: u32,
    pub parent: u32,
    pub class: u32,
    pub internal_class: u32,
    pub cookie: u64,
}
/// A successful create transfers ownership of cookie to the manager. On error,
/// the backend must unwind all temporary hardware/OS resources itself.
pub trait ResourceBackend {
    fn create(
        &mut self,
        descriptor: &'static ResourceDescriptor,
        parent: Object,
        request: &RmAlloc,
        params: &mut [u8],
    ) -> Result<u64, NvStatus>;
    /// Failure retains ownership and must leave the object usable for retry.
    fn destroy(&mut self, object: Object) -> Result<(), NvStatus>;
    fn control(&mut self, object: Object, request: &RmControl, params: &mut [u8]) -> NvStatus;
}
pub struct NoHardware;
impl ResourceBackend for NoHardware {
    fn create(
        &mut self,
        _: &'static ResourceDescriptor,
        _: Object,
        _: &RmAlloc,
        _: &mut [u8],
    ) -> Result<u64, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn destroy(&mut self, _: Object) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn control(&mut self, _: Object, _: &RmControl, _: &mut [u8]) -> NvStatus {
        NvStatus::NOT_SUPPORTED
    }
}
pub struct PerFileRm<const N: usize, B: ResourceBackend = NoHardware> {
    objects: [Option<Object>; N],
    backend: B,
}
impl<const N: usize> PerFileRm<N, NoHardware> {
    pub const fn new() -> Self {
        Self::with_backend(NoHardware)
    }
}
impl<const N: usize> Default for PerFileRm<N, NoHardware> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const N: usize, B: ResourceBackend> PerFileRm<N, B> {
    pub const fn with_backend(backend: B) -> Self {
        Self {
            objects: [None; N],
            backend,
        }
    }
    pub fn live_count(&self) -> usize {
        self.objects.iter().flatten().count()
    }
    pub fn root_count(&self) -> usize {
        self.objects
            .iter()
            .flatten()
            .filter(|o| o.handle == o.root)
            .count()
    }
    pub fn object(&self, root: u32, handle: u32) -> Option<Object> {
        self.objects
            .iter()
            .flatten()
            .find(|o| o.root == root && o.handle == handle)
            .copied()
    }
    fn validate_client(&self, root: u32) -> Result<(), NvStatus> {
        self.object(root, root)
            .filter(|o| o.parent == 0)
            .map(|_| ())
            .ok_or(INVALID_CLIENT)
    }
    fn free_slot(&self) -> Result<usize, NvStatus> {
        self.objects
            .iter()
            .position(Option::is_none)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)
    }
    fn next_object(&self, root: u32) -> Result<u32, NvStatus> {
        let mut value = 1u32;
        // At most N occupied values, so N+1 candidates suffice without wrapping.
        for _ in 0..=N {
            if value != root && self.object(root, value).is_none() {
                return Ok(value);
            }
            value = value
                .checked_add(1)
                .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        }
        Err(NvStatus::INSUFFICIENT_RESOURCES)
    }
    pub fn control_preflight_status(&self, r: &RmControl) -> Option<NvStatus> {
        if r.cmd & 0x3fff == 0 {
            return Some(NvStatus::OK);
        }
        if let Some(status) = crate::transport::control_flags_status(r.cmd, r.flags) {
            return Some(status);
        }
        if let Err(status) = self.validate_client(r.h_client) {
            return Some(status);
        }
        if (r.params == 0) != (r.params_size == 0) {
            return Some(NvStatus::INVALID_ARGUMENT);
        }
        let expected = match r.cmd {
            0xd01 => Some(12),
            0xd02 => Some(16),
            _ => None,
        };
        if expected.is_some_and(|n| r.params_size != n) {
            return Some(NvStatus::INVALID_ARGUMENT);
        }
        if r.params_size != 0 && r.params.checked_add(u64::from(r.params_size)).is_none() {
            return Some(NvStatus(0x1e));
        }
        // Resource lookup is after API parameter copy-in in original serverControl.
        None
    }
    fn allocate_inner(&mut self, r: &mut RmAlloc, params: &mut [u8]) -> Result<(), NvStatus> {
        if r.flags != 0 || r.rights != 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        let desc = lookup(r.class).ok_or(NvStatus::INVALID_CLASS)?;
        let size = parameter_size(r.class, r.params != 0)? as usize;
        if size != params.len() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let slot = self.free_slot()?;
        if matches!(r.class, 0 | 1 | 0x41) {
            // serverAllocClient chooses hClient from hRoot (compatibility
            // mode), overwrites hObjectNew and ignores its requested value.
            let root = reserve_client(r.h_root)?;
            let object = Object {
                root,
                handle: root,
                parent: 0,
                class: 0x41,
                internal_class: desc.internal_class,
                cookie: 0,
            };
            r.h_new = root;
            if r.h_parent != 0 {
                release_client(root);
                return Err(NvStatus(0x57));
            }
            self.objects[slot] = Some(object);
            if params.len() == 4 {
                params.copy_from_slice(&root.to_le_bytes());
            }
            return Ok(());
        }
        self.validate_client(r.h_root)?;
        let parent_handle = if r.h_parent == 0 {
            r.h_root
        } else {
            r.h_parent
        };
        let parent = self.object(r.h_root, parent_handle).ok_or(INVALID_PARENT)?;
        if !desc.any_parent && !desc.parents.contains(&parent.internal_class) {
            return Err(INVALID_PARENT);
        }
        let handle = if r.h_new == 0 {
            self.next_object(r.h_root)?
        } else {
            r.h_new
        };
        if self.object(r.h_root, handle).is_some() {
            return Err(INVALID_NEW);
        }
        if !desc.multi_instance
            && self.objects.iter().flatten().any(|o| {
                o.root == r.h_root
                    && o.parent == parent_handle
                    && o.internal_class == desc.internal_class
            })
        {
            return Err(NvStatus::STATE_IN_USE);
        }
        // Constructors receive the resolved resource identity, including generated
        // handles and implicit-root parents, before the object is published.
        let mut resolved = *r;
        resolved.h_new = handle;
        resolved.h_parent = parent_handle;
        let cookie = self.backend.create(desc, parent, &resolved, params)?;
        self.objects[slot] = Some(Object {
            root: r.h_root,
            handle,
            parent: parent_handle,
            class: r.class,
            internal_class: desc.internal_class,
            cookie,
        });
        r.h_new = handle;
        Ok(())
    }
    fn descendant(&self, object: Object, ancestor: Object) -> bool {
        let mut current = object;
        for _ in 0..N {
            if current.root == ancestor.root && current.handle == ancestor.handle {
                return true;
            }
            if current.parent == 0 {
                return false;
            }
            let Some(parent) = self.object(current.root, current.parent) else {
                return false;
            };
            current = parent;
        }
        false
    }
    fn free_tree(&mut self, target: Object) -> Result<(), NvStatus> {
        loop {
            let leaf = self.objects.iter().enumerate().find_map(|(i, o)| {
                let o = (*o)?;
                if !self.descendant(o, target) {
                    return None;
                }
                if self
                    .objects
                    .iter()
                    .flatten()
                    .any(|c| c.root == o.root && c.parent == o.handle)
                {
                    return None;
                }
                Some((i, o))
            });
            let Some((i, o)) = leaf else {
                return Err(NvStatus::INVALID_LOCK_STATE);
            };
            if o.parent != 0 {
                self.backend.destroy(o)?;
            }
            self.objects[i] = None;
            if o.parent == 0 {
                release_client(o.root);
            }
            if o.handle == target.handle {
                return Ok(());
            }
        }
    }
    pub fn close(&mut self) -> Result<(), NvStatus> {
        while let Some(root) = self
            .objects
            .iter()
            .flatten()
            .find(|o| o.parent == 0)
            .copied()
        {
            self.free_tree(root)?;
        }
        Ok(())
    }
}
impl<const N: usize, B: ResourceBackend> RmBackend for PerFileRm<N, B> {
    fn control_preflight(&mut self, r: &RmControl) -> Option<NvStatus> {
        self.control_preflight_status(r)
    }
    fn allocate(&mut self, r: &mut RmAlloc, p: &mut [u8]) -> NvStatus {
        self.allocate_inner(r, p).err().unwrap_or(NvStatus::OK)
    }
    fn free(&mut self, r: &mut RmFree) -> NvStatus {
        if self.validate_client(r.h_root).is_err() {
            return NvStatus(0x33); // RM free client lookup: INVALID_OBJECT_HANDLE
        }
        let Some(o) = self.object(r.h_root, r.h_object) else {
            // RS_COMPATABILITY_MODE: absent resource with valid client is a no-op.
            return NvStatus::OK;
        };
        // NVOS00 hParent is not forwarded by original _nv000641rm:
        // RM_API.Free receives (root,object,flags=0,security). Do not invent
        // an additional parent check absent from that userspace path.
        self.free_tree(o).err().unwrap_or(NvStatus::OK)
    }
    fn control(&mut self, r: &mut RmControl, p: &mut [u8]) -> NvStatus {
        if let Some(status) = self.control_preflight_status(r) {
            return status;
        }
        let Some(o) = self.object(r.h_client, r.h_object) else {
            return NvStatus(0x57);
        };
        if p.len() != r.params_size as usize {
            return NvStatus::INVALID_ARGUMENT;
        }
        if matches!(r.cmd, 0xd01 | 0xd02) && o.parent == 0 && r.flags & 4 != 0 {
            // Exact generated FinnRmApiGetUnserializedSize has no ROOT_CLIENT
            // interface case (0xd), so serverDeserializeCtrlDown returns6a.
            return NvStatus(0x6a);
        }
        if r.cmd == 0xd01 && o.parent == 0 {
            if p.len() != 12 {
                return NvStatus::INVALID_ARGUMENT;
            }
            let queried = crate::le::u32(p, 0);
            let Some(target) = self.object(r.h_client, queried) else {
                return NvStatus(0x57);
            };
            if target.parent == 0 {
                return NvStatus(0x31);
            }
            return self.backend.control(o, r, p);
        }
        if r.cmd == 0xd02 && o.parent == 0 {
            if p.len() != 16 {
                return NvStatus::INVALID_ARGUMENT;
            }
            let queried = crate::le::u32(p, 0);
            let index = crate::le::u32(p, 4);
            let Some(target) = self.object(r.h_client, queried) else {
                return NvStatus(0x57);
            };
            match index {
                1 => p[8..12].copy_from_slice(&target.parent.to_le_bytes()),
                2 => p[8..16].copy_from_slice(&u64::from(target.class).to_le_bytes()),
                _ => return NvStatus::INVALID_ARGUMENT,
            }
            return NvStatus::OK;
        }
        self.backend.control(o, r, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct TestBackend {
        destroyed: [u32; 16],
        count: usize,
        fail_create: bool,
        fail_destroy: u32,
    }
    impl TestBackend {
        fn new() -> Self {
            Self {
                destroyed: [0; 16],
                count: 0,
                fail_create: false,
                fail_destroy: 0,
            }
        }
    }
    impl ResourceBackend for TestBackend {
        fn create(
            &mut self,
            _: &'static ResourceDescriptor,
            _: Object,
            r: &RmAlloc,
            _: &mut [u8],
        ) -> Result<u64, NvStatus> {
            if self.fail_create {
                Err(NvStatus(0x51))
            } else {
                Ok(u64::from(r.class))
            }
        }
        fn destroy(&mut self, o: Object) -> Result<(), NvStatus> {
            if self.fail_destroy == o.handle {
                return Err(NvStatus::STATE_IN_USE);
            };
            self.destroyed[self.count] = o.handle;
            self.count += 1;
            Ok(())
        }
        fn control(&mut self, _: Object, _: &RmControl, p: &mut [u8]) -> NvStatus {
            if let Some(b) = p.first_mut() {
                *b = 9
            };
            NvStatus::OK
        }
    }
    fn request(root: u32, parent: u32, new: u32, class: u32) -> RmAlloc {
        RmAlloc {
            h_root: root,
            h_parent: parent,
            h_new: new,
            class,
            params: 0,
            rights: 0,
            params_size: 0,
            flags: 0,
            status: 0,
        }
    }
    fn root<const N: usize, B: ResourceBackend>(m: &mut PerFileRm<N, B>) -> u32 {
        let mut r = request(0, 0, 0, 0x41);
        assert_eq!(m.allocate(&mut r, &mut []), NvStatus::OK);
        r.h_new
    }
    fn device<const N: usize, B: ResourceBackend>(
        m: &mut PerFileRm<N, B>,
        root: u32,
        handle: u32,
    ) -> NvStatus {
        let mut r = request(root, root, handle, 0x80);
        r.params = 0x1000;
        m.allocate(&mut r, &mut [0; 56])
    }
    #[test]
    fn requested_client_id_and_failed_parent_reservation_rollback() {
        let mut a = PerFileRm::<4>::new();
        let mut b = PerFileRm::<4>::new();
        let requested = 0x2468ab01;
        let mut r = request(requested, 0, 0xdeadbeef, 0x41);
        assert_eq!(a.allocate(&mut r, &mut []), NvStatus::OK);
        assert_eq!(r.h_new, requested);
        let mut duplicate = request(requested, 0, 0, 0x41);
        assert_eq!(b.allocate(&mut duplicate, &mut []), NvStatus(0x19));
        let mut c = RmControl {
            h_client: requested,
            h_object: requested,
            cmd: 0xd02,
            flags: 0,
            params: 0x1000,
            params_size: 16,
            status: 0,
        };
        assert_eq!(b.control(&mut c, &mut [0; 16]), INVALID_CLIENT);
        a.close().unwrap();
        assert_eq!(b.allocate(&mut duplicate, &mut []), NvStatus::OK);
        b.close().unwrap();
        let mut bad_parent = request(requested, 0xfffffff0, 7, 0x41);
        assert_eq!(a.allocate(&mut bad_parent, &mut []), NvStatus(0x57));
        assert_eq!(bad_parent.h_new, requested);
        assert_eq!(a.live_count(), 0);
        let mut retry = request(requested, 0, 0, 0x41);
        assert_eq!(a.allocate(&mut retry, &mut []), NvStatus::OK);
        a.close().unwrap();
    }
    #[test]
    fn original_control_error_ordering_and_preserved_output() {
        let mut m = PerFileRm::<4>::new();
        let h = root(&mut m);
        let mut c = RmControl {
            h_client: 0,
            h_object: h,
            cmd: 0xd02,
            flags: 0,
            params: 0,
            params_size: 15,
            status: 0,
        };
        assert_eq!(m.control(&mut c, &mut [0xa5; 15]), INVALID_CLIENT);
        c.h_client = h;
        assert_eq!(
            m.control(&mut c, &mut [0xa5; 15]),
            NvStatus::INVALID_ARGUMENT
        );
        c.params = 0x1000;
        c.params_size = 16;
        c.h_object = 0xfffffff0;
        assert_eq!(m.control(&mut c, &mut [0xa5; 16]), NvStatus(0x57));
        c.h_object = h;
        let mut p = [0xa5; 16];
        p[..4].copy_from_slice(&h.to_le_bytes());
        p[4..8].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(m.control(&mut c, &mut p), NvStatus::OK);
        assert_eq!(&p[8..12], &[0; 4]);
        assert_eq!(&p[12..], &[0xa5; 4]);
        for flags in [1, 2, 3] {
            c.flags = flags;
            assert_eq!(m.control(&mut c, &mut p), NvStatus::INVALID_ARGUMENT);
        }
        for flags in [8, 16, 32] {
            c.flags = flags;
            p[4..8].copy_from_slice(&2u32.to_le_bytes());
            assert_eq!(m.control(&mut c, &mut p), NvStatus::OK);
            assert_eq!(&p[8..16], &0x41u64.to_le_bytes());
        }
        c.flags = 0;
        c.cmd = 0xd01;
        c.params_size = 12;
        let mut p = [0xa5; 12];
        p[..4].copy_from_slice(&h.to_le_bytes());
        p[4..8].fill(0);
        assert_eq!(m.control(&mut c, &mut p), NvStatus(0x31));
        assert_eq!(&p[8..], &[0xa5; 4]);
        p[..4].copy_from_slice(&0xfffffff0u32.to_le_bytes());
        assert_eq!(m.control(&mut c, &mut p), NvStatus(0x57));
        m.close().unwrap();
    }
    #[test]
    fn original_software_client_contracts() {
        let mut m = PerFileRm::<4>::new();
        let h = root(&mut m);
        let mut missing = RmFree {
            h_root: h,
            h_parent: h,
            h_object: 0xfffffff0,
            status: 0,
        };
        assert_eq!(m.free(&mut missing), NvStatus::OK);
        let mut null = RmControl {
            h_client: 0xffffffff,
            h_object: 0xffffffff,
            cmd: 0x20800000,
            flags: 1,
            params: u64::MAX,
            params_size: 4,
            status: 0,
        };
        assert_eq!(m.control(&mut null, &mut []), NvStatus::OK);
        let mut query = RmControl {
            h_client: h,
            h_object: h,
            cmd: 0xd02,
            flags: 0,
            params: 0x1000,
            params_size: 16,
            status: 0,
        };
        let mut p = [0xa5u8; 16];
        p[..4].copy_from_slice(&h.to_le_bytes());
        p[4..8].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(m.control(&mut query, &mut p), NvStatus::OK);
        assert_eq!(crate::le::u64(&p, 8), 0x41);
        p[4..8].copy_from_slice(&1u32.to_le_bytes());
        p[12..16].fill(0xa5);
        assert_eq!(m.control(&mut query, &mut p), NvStatus::OK);
        assert_eq!(&p[8..12], &[0; 4]);
        assert_eq!(&p[12..16], &[0xa5; 4]);
        let mut f = RmFree {
            h_root: h,
            h_parent: 0,
            h_object: h,
            status: 0,
        };
        assert_eq!(m.free(&mut f), NvStatus::OK);
        assert_eq!(m.free(&mut f), NvStatus(0x33));
    }
    #[test]
    fn free_ignores_unused_parent_argument_like_original_wrapper() {
        let mut m = PerFileRm::<1>::new();
        let h = root(&mut m);
        let mut f = RmFree {
            h_root: h,
            h_parent: 0xdeadbeef,
            h_object: h,
            status: 0,
        };
        assert_eq!(m.free(&mut f), NvStatus::OK);
        assert_eq!(m.live_count(), 0);
    }
    #[test]
    fn roots_are_file_owned_and_not_gpu_success() {
        let mut a = PerFileRm::<4>::new();
        let mut b = PerFileRm::<4>::new();
        let ar = root(&mut a);
        let br = root(&mut b);
        assert_ne!(ar, br);
        assert_eq!(device(&mut a, br, 100), INVALID_CLIENT);
        assert_eq!(device(&mut a, ar, 100), NvStatus::NOT_SUPPORTED);
        assert_eq!(a.live_count(), 1);
        a.close().unwrap();
        assert_eq!(a.live_count(), 0);
        assert_eq!(b.live_count(), 1);
    }
    #[test]
    fn failed_construct_and_capacity_do_not_publish() {
        let mut m = PerFileRm::<2, _>::with_backend(TestBackend::new());
        let r = root(&mut m);
        m.backend.fail_create = true;
        assert_eq!(device(&mut m, r, 100), NvStatus(0x51));
        assert!(m.object(r, 100).is_none());
        m.backend.fail_create = false;
        assert_eq!(device(&mut m, r, 100), NvStatus::OK);
        assert_eq!(device(&mut m, r, 101), NvStatus::INSUFFICIENT_RESOURCES);
        assert_eq!(m.live_count(), 2);
    }
    #[test]
    fn child_before_parent_and_destroy_retry() {
        let mut m = PerFileRm::<8, _>::with_backend(TestBackend::new());
        let r = root(&mut m);
        assert_eq!(device(&mut m, r, 100), NvStatus::OK);
        let mut sub = request(r, 100, 101, 0x2080);
        sub.params = 0x1000;
        assert_eq!(m.allocate(&mut sub, &mut [0; 4]), NvStatus::OK);
        m.backend.fail_destroy = 101;
        assert_eq!(m.close(), Err(NvStatus::STATE_IN_USE));
        assert_eq!(m.live_count(), 3);
        m.backend.fail_destroy = 0;
        m.close().unwrap();
        assert_eq!(&m.backend.destroyed[..2], &[101, 100]);
        assert_eq!(m.live_count(), 0);
    }
    #[test]
    fn root_output_parameter_and_exhaustion() {
        let mut m = PerFileRm::<1>::new();
        let mut r = request(0, 0, 0, 0x41);
        r.params = 0x1000;
        let mut out = [0u8; 4];
        assert_eq!(m.allocate(&mut r, &mut out), NvStatus::OK);
        assert_eq!(u32::from_le_bytes(out), r.h_new);
        let mut r2 = request(0, 0, 0, 0x41);
        assert_eq!(
            m.allocate(&mut r2, &mut []),
            NvStatus::INSUFFICIENT_RESOURCES
        );
        assert_eq!(r2.h_new, 0);
    }
    #[test]
    fn parent_class_duplicates_and_missing_control() {
        let mut m = PerFileRm::<8, _>::with_backend(TestBackend::new());
        let r = root(&mut m);
        let mut sub = request(r, r, 101, 0x2080);
        sub.params = 0x1000;
        assert_eq!(m.allocate(&mut sub, &mut [0; 4]), INVALID_PARENT);
        assert_eq!(device(&mut m, r, 100), NvStatus::OK);
        assert_eq!(device(&mut m, r, 100), INVALID_NEW);
        let mut c = RmControl {
            h_client: r,
            h_object: 999,
            cmd: 0xd02,
            flags: 0,
            params: 0,
            params_size: 0,
            status: 0,
        };
        assert_eq!(m.control(&mut c, &mut []), NvStatus::INVALID_ARGUMENT);
        c.params = 0x1000;
        c.params_size = 16;
        assert_eq!(m.control(&mut c, &mut [0; 16]), NvStatus(0x57));
    }
}
