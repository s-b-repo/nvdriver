//! NV01_MEMORY_SYSTEM parameter policy and DMA-backed descriptor ownership.
//! Exact 580.178.04 prefix validation is implemented separately from the current
//! supported allocation subset. Cache/physical-page guarantees come from the
//! actual device DMA adapter, never from user flags or guessed addresses.
use crate::dma::{self, Backend, Handle, Manager, Pin, PinKind};
use nv_rs_abi::NvStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params(pub [u8; 128]);
impl Params {
    pub fn decode(bytes: &[u8]) -> Result<Self, NvStatus> {
        Ok(Self(bytes.try_into().map_err(|source| {
            crate::note::mapped(
                "src/nvidia/src/system_memory.rs:13",
                NvStatus::INVALID_ARGUMENT,
                source,
            )
        })?))
    }
    pub fn u32_at(&self, offset: usize) -> u32 {
        crate::le::u32(&self.0, offset)
    }
    pub fn u64_at(&self, offset: usize) -> u64 {
        crate::le::u64(&self.0, offset)
    }
    fn put32(&mut self, offset: usize, value: u32) {
        self.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(&mut self, offset: usize, value: u64) {
        self.0[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    /// SystemMemory-relevant stdmemValidateParams paths and failure mutations.
    /// The closed VIDMEM-subheap path has extra CC/HAL queries: reject that
    /// unrecovered path explicitly rather than claim its result. Privilege and
    /// hypervisor status must come from authenticated kernel state.
    pub fn validate_prefix(
        &mut self,
        privilege: u32,
        vgx_hypervisor: bool,
    ) -> Result<(), NvStatus> {
        if privilege < 2 && self.u32_at(112) != 0 || self.u64_at(64) == 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut flags = (self.u32_at(8) | 0x8000) & !0x02000000;
        self.put32(8, flags);
        self.put64(96, 0);
        let owner = self.u32_at(0);
        if owner == 0 || owner == u32::MAX || (0xdeaf0000..=0xdeaf0003).contains(&owner) {
            return Err(NvStatus(0x39));
        }
        if self.u32_at(28) & (1 << 19) != 0 && !vgx_hypervisor && privilege < 2 {
            return Err(NvStatus(0x1b));
        }
        if matches!(self.u32_at(4), 3 | 5 | 8) {
            self.put32(28, self.u32_at(28) | (1 << 18));
        }
        if flags & 0x20000 == 0 && (self.u64_at(48) != 0 || self.u64_at(56) != 0) {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if flags & 0x40000 != 0 && self.u32_at(24) & 0x06000000 == 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if self.u32_at(28) & (1 << 27) != 0 {
            if self.u32_at(24) & 0x06000000 == 0 {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if flags & 0x04000000 != 0 && flags & 0x80000 != 0 {
            flags &= !0x400;
            self.put32(8, flags);
        }
        Ok(())
    }
    /// Prefix completed; enforce the SystemMemory rather than VideoMemory or
    /// VirtualMemory class restrictions before selecting supported features.
    pub fn validate_system_class(&self) -> Result<(), NvStatus> {
        if self.u32_at(24) & 0x06000000 == 0 || self.u32_at(8) & 0x80000 != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if self.u32_at(8) & 0x10 != 0 || self.u32_at(28) & 0x40 != 0 || self.u32_at(108) != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(())
    }
}

/// Trusted facts for an actual initialized GPU and a particular DMA backend.
/// This implementation supports ordinary cached image allocations with default
/// physicality and 4KiB pages. Other paths must not be silently approximated.
#[derive(Clone, Copy)]
pub struct Policy {
    pub ready: bool,
    pub privilege: u32,
    pub vgx_hypervisor: bool,
    pub os_page_size: u64,
    /// Actual HAL-selected page size, after its default/large-page policy.
    pub gpu_page_size: u64,
    pub virtualized_or_fwclient: bool,
    pub confidential_computing: bool,
    pub cpu_cache_mode: u32,
    pub physical_contiguous: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub root: u32,
    pub parent: u32,
    pub object: u32,
    pub owner: u32,
    pub size: u64,
    pub limit: u64,
    pub attr: u32,
    pub attr2: u32,
    pub dma: Handle,
    /// Device/IOMMU address, never a CPU physical or userspace address.
    pub device_address: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: NvStatus,
    pub dma_error: Option<dma::Error>,
    /// Failed cleanup retains this DMA owner; retry cleanup_failed().
    pub retained: Option<Handle>,
}
fn status(error: dma::Error) -> NvStatus {
    match error {
        dma::Error::Capacity => NvStatus::INSUFFICIENT_RESOURCES,
        dma::Error::Backend(dma::BackendError(-12)) => NvStatus(0x51),
        dma::Error::Busy => NvStatus::STATE_IN_USE,
        dma::Error::InvalidRequest | dma::Error::Overflow => NvStatus::INVALID_ARGUMENT,
        _ => NvStatus(0x40),
    }
}
fn fail(status: NvStatus) -> Failure {
    Failure {
        status,
        dma_error: None,
        retained: None,
    }
}

pub struct SystemMemory<B: Backend, const N: usize> {
    dma: Manager<B, N>,
    descriptors: [Option<Descriptor>; N],
}
impl<B: Backend, const N: usize> SystemMemory<B, N> {
    pub fn new(dma: Manager<B, N>) -> Self {
        Self {
            dma,
            descriptors: [None; N],
        }
    }
    pub fn descriptor(&self, root: u32, object: u32) -> Option<Descriptor> {
        self.descriptors
            .iter()
            .flatten()
            .find(|d| d.root == root && d.object == object)
            .filter(|d| {
                self.dma
                    .info(d.dma)
                    .is_ok_and(|info| info.usable && info.mapping.is_some())
            })
            .copied()
    }
    /// Ownership persists during failed cleanup even after the DMA address has
    /// been unmapped; descriptor() must not expose that stale address.
    pub fn owns(&self, root: u32, object: u32) -> bool {
        self.descriptors
            .iter()
            .flatten()
            .any(|d| d.root == root && d.object == object)
    }
    pub fn allocate(
        &mut self,
        root: u32,
        parent: u32,
        object: u32,
        params: &mut Params,
        policy: Policy,
    ) -> Result<Descriptor, Failure> {
        if !policy.ready {
            return Err(fail(NvStatus(0x40)));
        }
        params
            .validate_prefix(policy.privilege, policy.vgx_hypervisor)
            .map_err(fail)?;
        params.validate_system_class().map_err(fail)?;
        if self.owns(root, object) {
            return Err(fail(NvStatus(0x34)));
        }
        let slot = self
            .descriptors
            .iter()
            .position(Option::is_none)
            .ok_or_else(|| fail(NvStatus::INSUFFICIENT_RESOURCES))?;
        let attr = params.u32_at(24);
        let page = (attr >> 23) & 3;
        // Explicitly bounded subset pending HAL/page-size/cache/NUMA/RPC work.
        if policy.os_page_size != 4096
            || policy.gpu_page_size != 4096
            || policy.virtualized_or_fwclient
            || policy.confidential_computing
            || policy.cpu_cache_mode > 5
            || policy.cpu_cache_mode != (attr >> 29)
            || !matches!((attr >> 25) & 3, 1 | 3)
            || params.u32_at(4) != 0
            || params.u32_at(8) != 0x8000
            || attr & !(0xe0000000 | 0x06000000 | 0x01800000) != 0
            || page > 1
            || params.u32_at(28) != 0
            || params.u32_at(32) != 0
            || params.u32_at(36) != 0
            || params.u32_at(112) != 0
        {
            return Err(fail(NvStatus::NOT_SUPPORTED));
        }
        let bytes = params
            .u64_at(64)
            .checked_add(4095)
            .map(|v| v & !4095)
            .filter(|v| *v != 0)
            .ok_or_else(|| fail(NvStatus::INVALID_ARGUMENT))?;
        let handle = self.dma.allocate(bytes, 4096).map_err(|f| Failure {
            status: status(f.error),
            dma_error: Some(f.error),
            retained: f.retained,
        })?;
        let info = match self.dma.info(handle) {
            Ok(info) => info,
            Err(error) => return Err(self.rollback(handle, error)),
        };
        let mapping = match info.mapping {
            Some(mapping) => mapping,
            None => return Err(self.rollback(handle, dma::Error::InvalidMapping)),
        };
        let attr = (attr & !(0x18000000 | 0x01800000 | 0x06000000))
            | 0x02000000
            | 0x00800000
            | if policy.physical_contiguous {
                0x10000000
            } else {
                0x08000000
            };
        let descriptor = Descriptor {
            root,
            parent,
            object,
            owner: params.u32_at(0),
            size: bytes,
            limit: bytes - 1,
            attr,
            attr2: params.u32_at(28),
            dma: handle,
            device_address: mapping.address,
        };
        params.put32(24, attr);
        params.put64(64, bytes);
        params.put64(88, bytes - 1);
        // Physical SystemMemory is not automatically mapped into user VA.
        params.put64(96, 0);
        self.descriptors[slot] = Some(descriptor);
        Ok(descriptor)
    }
    pub fn pin(&mut self, root: u32, object: u32, kind: PinKind) -> Result<Pin, NvStatus> {
        let d = self.descriptor(root, object).ok_or(NvStatus(0x57))?;
        self.dma.pin(d.dma, kind).map_err(status)
    }
    pub fn unpin(&mut self, pin: Pin) -> Result<(), dma::PinFailure> {
        self.dma.unpin(pin)
    }
    pub fn sync_for_device(
        &mut self,
        root: u32,
        object: u32,
        offset: u64,
        bytes: u64,
    ) -> Result<(), NvStatus> {
        let d = self.descriptor(root, object).ok_or(NvStatus(0x57))?;
        self.dma
            .sync_for_device(d.dma, offset, bytes)
            .map_err(status)
    }
    pub fn sync_for_cpu(
        &mut self,
        root: u32,
        object: u32,
        offset: u64,
        bytes: u64,
    ) -> Result<(), NvStatus> {
        let d = self.descriptor(root, object).ok_or(NvStatus(0x57))?;
        self.dma.sync_for_cpu(d.dma, offset, bytes).map_err(status)
    }
    pub fn free(&mut self, root: u32, object: u32) -> Result<(), NvStatus> {
        let slot = self
            .descriptors
            .iter()
            .position(|d| d.is_some_and(|d| d.root == root && d.object == object))
            .ok_or(NvStatus(0x57))?;
        let Some(descriptor) = self.descriptors.get_mut(slot).and_then(Option::as_mut) else {
            return Err(NvStatus(0x57));
        };
        let dma = descriptor.dma;
        self.dma.free(dma).map_err(status)?;
        self.descriptors[slot] = None;
        Ok(())
    }
    pub fn cleanup_failed(&mut self, handle: Handle) -> Result<(), dma::Error> {
        // Failed allocations never acquire/publish a Descriptor.
        if self.descriptors.iter().flatten().any(|d| d.dma == handle) {
            return Err(dma::Error::Busy);
        }
        self.dma.free(handle)
    }
    /// Caller must first withdraw GPU mappings, drain work and release pins.
    /// Any failure preserves remaining descriptors/backing for a later retry.
    pub fn close(&mut self) -> Result<(), NvStatus> {
        while let Some(d) = self.descriptors.iter().flatten().next().copied() {
            self.free(d.root, d.object)?;
        }
        self.dma.release_all().map_err(status)
    }
    /// Access to context teardown only after every published and retained DMA
    /// allocation is gone. This cannot bypass a live mapping or pin.
    pub fn backend_mut_if_empty(&mut self) -> Result<&mut B, dma::Error> {
        if self.descriptors.iter().any(Option::is_some) {
            return Err(dma::Error::Busy);
        }
        self.dma.backend_mut_if_empty()
    }
    fn rollback(&mut self, handle: Handle, error: dma::Error) -> Failure {
        Failure {
            status: status(error),
            dma_error: Some(error),
            retained: if self.dma.free(handle).is_err() {
                Some(handle)
            } else {
                None
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};
    extern crate std;
    fn params() -> Params {
        let mut p = Params([0; 128]);
        p.put32(0, 1);
        p.put32(24, 0x22000000); // PCI, cached, default physicality/pages.
        p.put64(64, 4097);
        p
    }
    fn policy() -> Policy {
        Policy {
            ready: true,
            privilege: 0,
            vgx_hypervisor: false,
            os_page_size: 4096,
            gpu_page_size: 4096,
            virtualized_or_fwclient: false,
            confidential_computing: false,
            cpu_cache_mode: 1,
            physical_contiguous: false,
        }
    }
    #[derive(Default)]
    struct Trace {
        allocs: u32,
        releases: u32,
        unmaps: u32,
        fail_map: bool,
        fail_release: bool,
    }
    struct Os(Rc<RefCell<Trace>>);
    impl Backend for Os {
        fn allocate(
            &mut self,
            bytes: u64,
            alignment: u64,
        ) -> Result<dma::Backing, dma::BackendError> {
            let mut t = self.0.borrow_mut();
            t.allocs += 1;
            Ok(dma::Backing {
                token: u64::from(t.allocs),
                cpu_token: 77,
                bytes,
                alignment,
                coherent: true,
            })
        }
        fn map(&mut self, b: &dma::Backing) -> Result<dma::DeviceMapping, dma::BackendError> {
            if self.0.borrow().fail_map {
                return Err(dma::BackendError(-5));
            }
            Ok(dma::DeviceMapping {
                token: b.token,
                address: 0x400000,
                bytes: b.bytes,
            })
        }
        fn sync_for_device(
            &mut self,
            _: &dma::Backing,
            _: &dma::DeviceMapping,
            _: u64,
            _: u64,
        ) -> Result<(), dma::BackendError> {
            Ok(())
        }
        fn sync_for_cpu(
            &mut self,
            _: &dma::Backing,
            _: &dma::DeviceMapping,
            _: u64,
            _: u64,
        ) -> Result<(), dma::BackendError> {
            Ok(())
        }
        fn unmap(
            &mut self,
            _: &dma::Backing,
            _: &dma::DeviceMapping,
        ) -> Result<(), dma::BackendError> {
            self.0.borrow_mut().unmaps += 1;
            Ok(())
        }
        fn release(&mut self, _: &dma::Backing) -> Result<(), dma::BackendError> {
            let mut t = self.0.borrow_mut();
            if t.fail_release {
                return Err(dma::BackendError(-5));
            }
            t.releases += 1;
            Ok(())
        }
    }
    fn pool() -> (SystemMemory<Os, 4>, Rc<RefCell<Trace>>) {
        let t = Rc::new(RefCell::new(Trace::default()));
        let dma = Manager::new(
            Os(t.clone()),
            dma::Constraints {
                dma_bits: 47,
                max_segment_bytes: 1 << 30,
                segment_boundary_mask: u64::MAX,
            },
        )
        .unwrap();
        (SystemMemory::new(dma), t)
    }
    #[test]
    fn initial_failures_do_not_mutate_then_invalid_owner_observes_normalization() {
        let mut p = params();
        p.put64(64, 0);
        p.put64(96, 123);
        p.put32(8, 0x02000000);
        let original = p;
        assert_eq!(p.validate_prefix(0, false), Err(NvStatus::INVALID_ARGUMENT));
        assert_eq!(p, original);
        p.put64(64, 1);
        p.put32(112, 1);
        let original = p;
        assert_eq!(p.validate_prefix(0, false), Err(NvStatus::INVALID_ARGUMENT));
        assert_eq!(p, original);
        p.put32(112, 0);
        p.put32(0, 0xdeaf0002);
        p.0[44..48].fill(0xa5);
        assert_eq!(p.validate_prefix(0, false), Err(NvStatus(0x39)));
        assert_eq!(p.u32_at(8), 0x8000);
        assert_eq!(p.u64_at(96), 0);
        assert_eq!(p.0[44..48], [0xa5; 4]);
    }
    #[test]
    fn source_error_order_and_iso_mutations_survive_failures() {
        let mut p = params();
        p.put32(4, 3);
        p.put32(28, 1 << 19);
        p.put64(48, 1);
        assert_eq!(p.validate_prefix(0, false), Err(NvStatus(0x1b)));
        assert_eq!(p.u32_at(28), 1 << 19);
        assert_eq!(p.validate_prefix(2, false), Err(NvStatus::INVALID_ARGUMENT));
        assert_eq!(p.u32_at(28), (1 << 19) | (1 << 18));
        p.put64(48, 0);
        p.put32(8, 0x04080400);
        p.validate_prefix(2, false).unwrap();
        assert_eq!(p.u32_at(8) & 0x400, 0);
        assert_eq!(p.validate_system_class(), Err(NvStatus::INVALID_ARGUMENT));
    }
    #[test]
    fn valid_allocation_rounds_size_uses_dma_address_and_preserves_padding_offset() {
        let (mut pool, trace) = pool();
        let mut p = params();
        p.0[44..48].fill(0xa7);
        p.put64(80, 0xfeed);
        let d = pool.allocate(1, 2, 3, &mut p, policy()).unwrap();
        assert_eq!((d.size, d.limit, d.device_address), (8192, 8191, 0x400000));
        assert_eq!((p.u64_at(64), p.u64_at(88), p.u64_at(96)), (8192, 8191, 0));
        assert_eq!(p.u64_at(80), 0xfeed);
        assert_eq!(p.0[44..48], [0xa7; 4]);
        assert_eq!(p.u32_at(24), 0x2a800000);
        assert_eq!(trace.borrow().allocs, 1);
        assert_eq!(pool.free(9, 3), Err(NvStatus(0x57)));
        pool.free(1, 3).unwrap();
        assert_eq!(trace.borrow().releases, 1);
    }
    #[test]
    fn unknown_features_and_unready_gpu_allocate_nothing() {
        let (mut pool, trace) = pool();
        let mut p = params();
        let mut facts = policy();
        facts.ready = false;
        assert_eq!(
            pool.allocate(1, 2, 3, &mut p, facts).unwrap_err().status,
            NvStatus(0x40)
        );
        p.put32(8, 0x100);
        assert_eq!(
            pool.allocate(1, 2, 3, &mut p, policy()).unwrap_err().status,
            NvStatus::NOT_SUPPORTED
        );
        p.put32(8, 0);
        p.put32(108, 8);
        assert_eq!(
            pool.allocate(1, 2, 3, &mut p, policy()).unwrap_err().status,
            NvStatus::INVALID_ARGUMENT
        );
        assert_eq!(trace.borrow().allocs, 0);
    }
    #[test]
    fn failed_map_and_failed_rollback_retain_explicit_cleanup_owner() {
        let (mut pool, trace) = pool();
        trace.borrow_mut().fail_map = true;
        trace.borrow_mut().fail_release = true;
        let failure = pool.allocate(1, 2, 3, &mut params(), policy()).unwrap_err();
        assert_eq!(
            failure.dma_error,
            Some(dma::Error::Backend(dma::BackendError(-5)))
        );
        assert!(pool.descriptor(1, 3).is_none());
        let retained = failure.retained.unwrap();
        assert!(pool.cleanup_failed(retained).is_err());
        trace.borrow_mut().fail_release = false;
        pool.cleanup_failed(retained).unwrap();
        assert_eq!(trace.borrow().releases, 1);
    }
    #[test]
    fn mapped_and_inflight_pins_block_free_and_failed_release_is_retriable() {
        let (mut pool, trace) = pool();
        let d = pool.allocate(1, 2, 3, &mut params(), policy()).unwrap();
        let mapping = pool.pin(1, 3, PinKind::GpuMapping).unwrap();
        let flight = pool.pin(1, 3, PinKind::InFlight).unwrap();
        assert_eq!(pool.free(1, 3), Err(NvStatus::STATE_IN_USE));
        assert_eq!(pool.cleanup_failed(d.dma), Err(dma::Error::Busy));
        pool.unpin(mapping).unwrap();
        pool.unpin(flight).unwrap();
        trace.borrow_mut().fail_release = true;
        assert_eq!(pool.free(1, 3), Err(NvStatus(0x40)));
        assert!(pool.owns(1, 3));
        assert!(pool.descriptor(1, 3).is_none());
        assert_eq!(
            pool.allocate(1, 2, 3, &mut params(), policy())
                .unwrap_err()
                .status,
            NvStatus(0x34)
        );
        trace.borrow_mut().fail_release = false;
        pool.free(1, 3).unwrap();
        assert_eq!((trace.borrow().unmaps, trace.borrow().releases), (1, 1));
    }
    #[test]
    fn close_retains_pinned_descriptors_and_drains_orphan_cleanup_on_retry() {
        let (mut pool, trace) = pool();
        pool.allocate(1, 2, 3, &mut params(), policy()).unwrap();
        let pin = pool.pin(1, 3, PinKind::InFlight).unwrap();
        assert_eq!(pool.close(), Err(NvStatus::STATE_IN_USE));
        assert!(pool.owns(1, 3));
        pool.unpin(pin).unwrap();
        pool.close().unwrap();
        trace.borrow_mut().fail_map = true;
        trace.borrow_mut().fail_release = true;
        let failed = pool.allocate(1, 2, 4, &mut params(), policy()).unwrap_err();
        assert_eq!(pool.close(), Err(NvStatus(0x40)));
        trace.borrow_mut().fail_release = false;
        pool.close().unwrap();
        assert_eq!(
            pool.cleanup_failed(failed.retained.unwrap()),
            Err(dma::Error::Stale)
        );
        assert_eq!(trace.borrow().releases, 2);
    }
}
