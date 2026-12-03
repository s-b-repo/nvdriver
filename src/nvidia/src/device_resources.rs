//! Device/Subdevice ownership, recovered from the 580.178.04 constructors.
//!
//! This is a backend building block, not a GPU initialization implementation.
//! The OS/HAL provider must own a ready GPU and perform the security, sharing,
//! VA-space and (where required) firmware/RPC construction transaction. PCI
//! preparation alone cannot satisfy that contract. No provider is installed by
//! default. The fixed record capacity is an explicit current limitation.
use crate::{
    device_share::{ClientSecurityServices, SavedShare, ShareFacts},
    resources::ResourceDescriptor,
    rm::{Object, ResourceBackend},
};
use nv_rs_abi::{NvStatus, RmAlloc, RmControl};

pub const DEVICE: u32 = 0x80;
pub const SUBDEVICE: u32 = 0x2080;
const INVALID_STATE: NvStatus = NvStatus(0x40);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceParams {
    pub instance: u32,
    pub client_share: u32,
    pub target_client: u32,
    pub target_device: u32,
    pub flags: u32,
    pub va_size: u64,
    pub va_start: u64,
    pub va_limit: u64,
    pub va_mode: u32,
}
impl DeviceParams {
    pub fn decode(bytes: &[u8]) -> Result<Self, NvStatus> {
        if bytes.is_empty() {
            return Ok(Self::default());
        }
        if bytes.len() != 56 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let u32_at = |n| crate::le::u32(bytes, n);
        let u64_at = |n| crate::le::u64(bytes, n);
        let mut p = Self {
            instance: u32_at(0),
            client_share: u32_at(4),
            target_client: u32_at(8),
            target_device: u32_at(12),
            flags: u32_at(16),
            va_size: u64_at(24),
            va_start: 0,
            va_limit: 0,
            va_mode: u32_at(48),
        };
        if p.flags & 0x800 != 0 {
            p.va_start = u64_at(32);
            p.va_limit = u64_at(40);
            if p.va_limit == 0 || p.va_limit < p.va_start {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
        }
        Ok(p)
    }
}

/// Borrowed provider-owned GPU identity; selection acquires no new resources.
/// The provider must validate its generation/readiness again during construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuSelection {
    pub token: u64,
    pub ready: bool,
    pub virtualized: bool,
}

pub trait DeviceProvider: ClientSecurityServices {
    /// Match gpumgr instance/enabled selection: absent instance => 0x22,
    /// disabled => 0x1f. Must never borrow a GPU owned by another driver.
    fn select_device(&mut self, instance: u32) -> Result<GpuSelection, NvStatus>;
    fn share_facts(&mut self, gpu: GpuSelection) -> Result<ShareFacts, NvStatus>;
    /// Bind the GPU reference, validate GPU accessibility/reset policy, and
    /// perform required RPC using the core-validated lazy share state. VA
    /// allocation is deferred until first use, not performed here. On Err unwind all
    /// state; no partially constructed reference may escape. The supplied root
    /// is a resource namespace, not an authenticated OS principal.
    fn construct_device(
        &mut self,
        gpu: GpuSelection,
        request: &RmAlloc,
        share: SavedShare,
        first_for_client: bool,
    ) -> Result<u64, NvStatus>;
    /// Validate global subdevice ID and membership in this device's GPU group;
    /// absent/mismatched IDs must return INVALID_CLASS, never use ID as index.
    fn select_subdevice(
        &mut self,
        device_token: u64,
        instance: u32,
    ) -> Result<GpuSelection, NvStatus>;
    /// Register subdevice, initialize notification/semaphore state and perform
    /// required RPC. Err must unregister and unwind temporary allocations.
    fn construct_subdevice(
        &mut self,
        gpu: GpuSelection,
        device_token: u64,
        request: &RmAlloc,
        instance: u32,
    ) -> Result<u64, NvStatus>;
    /// On error retain the entire reference for retry. On success release all
    /// GPU/VA/RPC/notifier resources. Children have already been destroyed.
    fn destroy(&mut self, class: u32, token: u64) -> Result<(), NvStatus>;
    fn control(
        &mut self,
        class: u32,
        token: u64,
        request: &RmControl,
        params: &mut [u8],
    ) -> NvStatus;
}

#[derive(Clone, Copy)]
struct Record {
    root: u32,
    handle: u32,
    parent: u32,
    class: u32,
    instance: u32,
    token: u64,
    cookie: u64,
    share: Option<SavedShare>,
}

pub struct DeviceResources<P, const N: usize> {
    provider: P,
    records: [Option<Record>; N],
    next_cookie: u64,
}
impl<P: DeviceProvider, const N: usize> DeviceResources<P, N> {
    pub const fn new(provider: P) -> Self {
        Self {
            provider,
            records: [None; N],
            next_cookie: 1,
        }
    }
    pub fn live_count(&self) -> usize {
        self.records.iter().flatten().count()
    }
    pub fn saved_share(&self, object: Object) -> Option<SavedShare> {
        self.record(object)?.share
    }
    fn record(&self, o: Object) -> Option<Record> {
        self.records
            .iter()
            .flatten()
            .find(|r| {
                r.root == o.root
                    && r.handle == o.handle
                    && r.class == o.class
                    && r.cookie == o.cookie
            })
            .copied()
    }
}
impl<P: DeviceProvider, const N: usize> ResourceBackend for DeviceResources<P, N> {
    fn create(
        &mut self,
        d: &'static ResourceDescriptor,
        parent: Object,
        r: &RmAlloc,
        bytes: &mut [u8],
    ) -> Result<u64, NvStatus> {
        if !matches!(d.class, DEVICE | SUBDEVICE) {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        if parent.root != r.h_root || parent.handle != r.h_parent {
            return Err(NvStatus(0x36));
        }
        let slot = self
            .records
            .iter()
            .position(Option::is_none)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        let next = self
            .next_cookie
            .checked_add(1)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        let (instance, token, share) = if d.class == DEVICE {
            if parent.class != 0x41 {
                return Err(NvStatus(0x36));
            }
            let p = DeviceParams::decode(bytes)?;
            let gpu = self.provider.select_device(p.instance)?;
            if !gpu.ready {
                return Err(INVALID_STATE);
            }
            let first = !self
                .records
                .iter()
                .flatten()
                .any(|x| x.root == r.h_root && x.class == DEVICE && x.instance == p.instance);
            // Bare-metal permits multiple Device references for an instance;
            // the proprietary constructor rejects duplicates only for virtual GPUs.
            if !first && gpu.virtualized {
                return Err(NvStatus::INSUFFICIENT_RESOURCES);
            }
            let facts = self.provider.share_facts(gpu)?;
            let share = SavedShare::prepare(r.h_root, r.h_new, p, facts, &mut self.provider)?;
            (
                p.instance,
                self.provider.construct_device(gpu, r, share, first)?,
                Some(share),
            )
        } else {
            if parent.class != DEVICE {
                return Err(NvStatus(0x36));
            }
            let device = self.record(parent).ok_or(INVALID_STATE)?;
            let instance = match bytes.len() {
                0 => 0,
                4 => crate::le::u32(bytes, 0),
                _ => return Err(NvStatus::INVALID_ARGUMENT),
            };
            let gpu = self.provider.select_subdevice(device.token, instance)?;
            if !gpu.ready {
                return Err(INVALID_STATE);
            }
            if self.records.iter().flatten().any(|x| {
                x.root == r.h_root
                    && x.parent == parent.handle
                    && x.class == SUBDEVICE
                    && x.instance == instance
            }) {
                return Err(NvStatus::INSUFFICIENT_RESOURCES);
            }
            (
                instance,
                self.provider
                    .construct_subdevice(gpu, device.token, r, instance)?,
                None,
            )
        };
        let cookie = self.next_cookie;
        self.next_cookie = next;
        self.records[slot] = Some(Record {
            root: r.h_root,
            handle: r.h_new,
            parent: parent.handle,
            class: d.class,
            instance,
            token,
            cookie,
            share,
        });
        Ok(cookie)
    }
    fn destroy(&mut self, o: Object) -> Result<(), NvStatus> {
        let record = self.record(o).ok_or(INVALID_STATE)?;
        if self
            .records
            .iter()
            .flatten()
            .any(|x| x.root == o.root && x.parent == o.handle)
        {
            return Err(INVALID_STATE);
        }
        self.provider.destroy(record.class, record.token)?;
        let slot = self
            .records
            .iter()
            .position(|x| x.is_some_and(|x| x.cookie == record.cookie))
            .ok_or(INVALID_STATE)?;
        self.records[slot] = None;
        Ok(())
    }
    fn control(&mut self, o: Object, r: &RmControl, bytes: &mut [u8]) -> NvStatus {
        match self.record(o) {
            Some(record) => self.provider.control(record.class, record.token, r, bytes),
            None => INVALID_STATE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{resources::lookup, rm::PerFileRm, transport::RmBackend};
    use nv_rs_abi::RmFree;
    use std::{cell::RefCell, rc::Rc, vec::Vec};
    extern crate std;

    #[derive(Default)]
    struct Trace {
        created: Vec<(u32, u32, u32, bool)>,
        destroyed: Vec<u32>,
        ready: bool,
        virtualized: bool,
        fail_create: bool,
        fail_destroy: bool,
    }
    struct Provider(Rc<RefCell<Trace>>);
    impl crate::device_share::TokenValidation for Provider {
        fn validate_tokens(&mut self, owner: u64, current: u64) -> NvStatus {
            if owner == current {
                NvStatus::OK
            } else {
                NvStatus(0x23)
            }
        }
    }
    impl ClientSecurityServices for Provider {
        fn context(&mut self) -> Result<crate::device_share::ValidationContext, NvStatus> {
            // Test fixture only; no OS security identity is fabricated in production.
            Ok(crate::device_share::ValidationContext {
                enabled: true,
                strict: true,
                caller: Some(crate::device_share::CallerSecurity {
                    privilege: 0,
                    os_info: 1,
                    token: Some(1),
                }),
            })
        }
        fn lookup_identity(
            &mut self,
            _: u32,
        ) -> Result<crate::device_share::ClientIdentity, NvStatus> {
            Err(NvStatus(0x23))
        }
    }
    impl DeviceProvider for Provider {
        fn share_facts(&mut self, _: GpuSelection) -> Result<ShareFacts, NvStatus> {
            Ok(ShareFacts {
                gpu_mask: 1,
                vaspace_class: Some(0x90f1),
                split_vas: false,
                virtualized: false,
                sriov: false,
                default_client_share: 0,
                pma_initialized: false,
                pma_client_tables: false,
            })
        }
        fn select_device(&mut self, instance: u32) -> Result<GpuSelection, NvStatus> {
            if instance != 0 {
                return Err(NvStatus::INVALID_CLASS);
            }
            let t = self.0.borrow();
            Ok(GpuSelection {
                token: 123,
                ready: t.ready,
                virtualized: t.virtualized,
            })
        }
        fn construct_device(
            &mut self,
            _: GpuSelection,
            r: &RmAlloc,
            _: SavedShare,
            first: bool,
        ) -> Result<u64, NvStatus> {
            let mut t = self.0.borrow_mut();
            if t.fail_create {
                return Err(NvStatus(0x1b));
            }
            t.created.push((DEVICE, r.h_new, r.h_parent, first));
            Ok(u64::from(r.h_new))
        }
        fn select_subdevice(&mut self, _: u64, instance: u32) -> Result<GpuSelection, NvStatus> {
            self.select_device(instance)
        }
        fn construct_subdevice(
            &mut self,
            _: GpuSelection,
            _: u64,
            r: &RmAlloc,
            _: u32,
        ) -> Result<u64, NvStatus> {
            let mut t = self.0.borrow_mut();
            if t.fail_create {
                return Err(NvStatus(0x1b));
            }
            t.created.push((SUBDEVICE, r.h_new, r.h_parent, false));
            Ok(u64::from(r.h_new))
        }
        fn destroy(&mut self, class: u32, _: u64) -> Result<(), NvStatus> {
            let mut t = self.0.borrow_mut();
            if t.fail_destroy {
                return Err(INVALID_STATE);
            }
            t.destroyed.push(class);
            Ok(())
        }
        fn control(&mut self, _: u32, _: u64, _: &RmControl, _: &mut [u8]) -> NvStatus {
            NvStatus::NOT_SUPPORTED
        }
    }
    fn request(root: u32, parent: u32, class: u32) -> RmAlloc {
        RmAlloc {
            h_root: root,
            h_parent: parent,
            h_new: 0,
            class,
            params: 0,
            rights: 0,
            params_size: 0,
            flags: 0,
            status: 0,
        }
    }
    fn setup() -> (
        PerFileRm<16, DeviceResources<Provider, 8>>,
        Rc<RefCell<Trace>>,
        u32,
    ) {
        let t = Rc::new(RefCell::new(Trace {
            ready: true,
            ..Trace::default()
        }));
        let mut rm = PerFileRm::with_backend(DeviceResources::new(Provider(t.clone())));
        let mut r = request(0, 0, 0x41);
        assert_eq!(rm.allocate(&mut r, &mut []), NvStatus::OK);
        (rm, t, r.h_new)
    }
    #[test]
    fn defaults_and_reserved_ranges_match_original() {
        assert_eq!(DeviceParams::decode(&[]), Ok(DeviceParams::default()));
        let mut p = [0xff; 56];
        p[16..20].copy_from_slice(&0u32.to_le_bytes());
        let decoded = DeviceParams::decode(&p).unwrap();
        assert_eq!((decoded.va_start, decoded.va_limit), (0, 0));
        p[16..20].copy_from_slice(&0x800u32.to_le_bytes());
        p[32..40].copy_from_slice(&8u64.to_le_bytes());
        p[40..48].copy_from_slice(&7u64.to_le_bytes());
        assert_eq!(DeviceParams::decode(&p), Err(NvStatus::INVALID_ARGUMENT));
        p[40..48].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(DeviceParams::decode(&p), Err(NvStatus::INVALID_ARGUMENT));
        p[40..48].copy_from_slice(&8u64.to_le_bytes());
        assert_eq!(DeviceParams::decode(&p).unwrap().va_limit, 8);
    }
    #[test]
    fn tree_passes_resolved_ids_and_destroys_children_first() {
        let (mut rm, t, root) = setup();
        let mut d = request(root, 0, DEVICE);
        assert_eq!(rm.allocate(&mut d, &mut []), NvStatus::OK);
        let mut s = request(root, d.h_new, SUBDEVICE);
        assert_eq!(rm.allocate(&mut s, &mut []), NvStatus::OK);
        assert_eq!(t.borrow().created[0], (DEVICE, d.h_new, root, true));
        assert_eq!(t.borrow().created[1], (SUBDEVICE, s.h_new, d.h_new, false));
        rm.close().unwrap();
        assert_eq!(t.borrow().destroyed, [SUBDEVICE, DEVICE]);
        assert_eq!(rm.live_count(), 0);
    }
    #[test]
    fn prepared_gpu_and_failed_security_do_not_publish_objects() {
        let (mut rm, t, root) = setup();
        t.borrow_mut().ready = false;
        assert_eq!(
            rm.allocate(&mut request(root, root, DEVICE), &mut []),
            INVALID_STATE
        );
        assert!(t.borrow().created.is_empty());
        t.borrow_mut().ready = true;
        t.borrow_mut().fail_create = true;
        assert_eq!(
            rm.allocate(&mut request(root, root, DEVICE), &mut []),
            NvStatus(0x1b)
        );
        assert_eq!(rm.live_count(), 1);
        rm.close().unwrap();
    }
    #[test]
    fn foreign_security_precedes_zero_va_size_and_never_calls_gpu_constructor() {
        let (mut rm, trace, root) = setup();
        let mut request = request(root, root, DEVICE);
        request.params = 1;
        request.params_size = 56;
        let mut params = [0u8; 56];
        params[4..8].copy_from_slice(&999u32.to_le_bytes());
        params[16..20].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(rm.allocate(&mut request, &mut params), NvStatus(0x23));
        params[4..8].fill(0);
        assert_eq!(
            rm.allocate(&mut request, &mut params),
            NvStatus::INVALID_ARGUMENT
        );
        assert!(trace.borrow().created.is_empty());
        assert_eq!(rm.live_count(), 1);
        params[24..32].copy_from_slice(&4096u64.to_le_bytes());
        assert_eq!(rm.allocate(&mut request, &mut params), NvStatus::OK);
        rm.close().unwrap();
    }
    #[test]
    fn duplicate_subdevice_is_per_parent_and_virtual_device_is_per_client() {
        let (mut rm, t, root) = setup();
        let mut a = request(root, root, DEVICE);
        let mut b = request(root, root, DEVICE);
        assert_eq!(rm.allocate(&mut a, &mut []), NvStatus::OK);
        assert_eq!(rm.allocate(&mut b, &mut []), NvStatus::OK);
        assert!(!t.borrow().created[1].3);
        let mut sa = request(root, a.h_new, SUBDEVICE);
        assert_eq!(rm.allocate(&mut sa, &mut []), NvStatus::OK);
        assert_eq!(
            rm.allocate(&mut request(root, a.h_new, SUBDEVICE), &mut []),
            NvStatus::INSUFFICIENT_RESOURCES
        );
        assert_eq!(
            rm.allocate(&mut request(root, b.h_new, SUBDEVICE), &mut []),
            NvStatus::OK
        );
        t.borrow_mut().virtualized = true;
        assert_eq!(
            rm.allocate(&mut request(root, root, DEVICE), &mut []),
            NvStatus::INSUFFICIENT_RESOURCES
        );
        rm.close().unwrap();
    }
    #[test]
    fn failed_destroy_retains_tree_for_retry() {
        let (mut rm, t, root) = setup();
        let mut d = request(root, root, DEVICE);
        assert_eq!(rm.allocate(&mut d, &mut []), NvStatus::OK);
        let mut s = request(root, d.h_new, SUBDEVICE);
        assert_eq!(rm.allocate(&mut s, &mut []), NvStatus::OK);
        t.borrow_mut().fail_destroy = true;
        assert_eq!(rm.close(), Err(INVALID_STATE));
        assert_eq!(rm.live_count(), 3);
        t.borrow_mut().fail_destroy = false;
        assert_eq!(
            rm.free(&mut RmFree {
                h_root: root,
                h_parent: 0,
                h_object: d.h_new,
                status: 0
            }),
            NvStatus::OK
        );
        assert_eq!(rm.live_count(), 1);
        rm.close().unwrap();
    }
    #[test]
    fn stale_cookies_and_invalid_group_cannot_acquire_resources() {
        let trace = Rc::new(RefCell::new(Trace {
            ready: true,
            ..Trace::default()
        }));
        let mut b: DeviceResources<_, 2> = DeviceResources::new(Provider(trace));
        let root = Object {
            root: 9,
            handle: 9,
            parent: 0,
            class: 0x41,
            internal_class: 0x37a701,
            cookie: 0,
        };
        let mut d = request(9, 9, DEVICE);
        d.h_new = 10;
        let cookie = b
            .create(lookup(DEVICE).unwrap(), root, &d, &mut [])
            .unwrap();
        let mut object = Object {
            root: 9,
            handle: 10,
            parent: 9,
            class: DEVICE,
            internal_class: 0xe0ac20,
            cookie,
        };
        let mut s = request(9, 10, SUBDEVICE);
        s.h_new = 11;
        assert_eq!(
            b.create(
                lookup(SUBDEVICE).unwrap(),
                object,
                &s,
                &mut 1u32.to_le_bytes()
            ),
            Err(NvStatus::INVALID_CLASS)
        );
        object.cookie += 1;
        assert_eq!(
            b.create(lookup(SUBDEVICE).unwrap(), object, &s, &mut []),
            Err(INVALID_STATE)
        );
        object.cookie = cookie;
        b.destroy(object).unwrap();
        assert_eq!(b.destroy(object), Err(INVALID_STATE));
    }
}
