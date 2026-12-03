//! Exact firmware-security image copy `_nv059886rm` / placement `_nv043742rm`.
//! Backend methods are narrow memory-descriptor/OS operations, not a constructor.
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub address_space: u32,
    pub cpu_cache: u32,
}
impl Policy {
    pub const fn from_gpu_530c(value: u32) -> Self {
        match (value >> 4) & 3 {
            1 => Self {
                address_space: 1,
                cpu_cache: 0,
            },
            3 => Self {
                address_space: 2,
                cpu_cache: 2,
            },
            _ => Self {
                address_space: 1,
                cpu_cache: 1,
            },
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Create {
    pub bytes: u64,
    pub alignment: u64,
    pub physically_contiguous: bool,
    pub policy: Policy,
    pub flags: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Map {
    pub offset: u64,
    pub bytes: u64,
    pub map_type: u32,
    pub flags: u32,
}
/// On failure create must retain no descriptor; other errors retain every
/// returned handle. Cleanup failures keep the owner and are retried explicitly.
pub trait Backend {
    type Descriptor: Copy;
    type Mapping: Copy;
    fn create(&mut self, spec: Create) -> Result<Self::Descriptor, NvStatus>;
    fn set_tag(&mut self, descriptor: Self::Descriptor, tag: u32) -> Result<(), NvStatus>;
    fn allocate(&mut self, descriptor: Self::Descriptor) -> Result<(), NvStatus>;
    fn map_cpu(
        &mut self,
        descriptor: Self::Descriptor,
        spec: Map,
    ) -> Result<Self::Mapping, NvStatus>;
    fn copy(
        &mut self,
        descriptor: Self::Descriptor,
        mapping: Self::Mapping,
        source: &[u8],
    ) -> Result<(), NvStatus>;
    fn unmap_cpu(
        &mut self,
        descriptor: Self::Descriptor,
        mapping: Self::Mapping,
    ) -> Result<(), NvStatus>;
    fn free(&mut self, descriptor: Self::Descriptor) -> Result<(), NvStatus>;
    fn destroy(&mut self, descriptor: Self::Descriptor) -> Result<(), NvStatus>;
}
struct Resource<D, M> {
    descriptor: D,
    mapping: Option<M>,
    freed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub status: NvStatus,
    pub copy_present: bool,
    /// Safety extension: failed OS cleanup must not lose its actual resources.
    pub cleanup_pending: bool,
}
#[must_use = "retain this owner and close its resources before releasing the owning GPU/module"]
pub struct CopyOwner<B: Backend> {
    backend: B,
    resource: Option<Resource<B::Descriptor, B::Mapping>>,
    ready: bool,
}
impl<B: Backend> CopyOwner<B> {
    pub const fn new(backend: B) -> Self {
        Self {
            backend,
            resource: None,
            ready: false,
        }
    }
    fn outcome(&self, status: u32) -> Outcome {
        Outcome {
            status: NvStatus(status),
            copy_present: self.ready,
            cleanup_pending: self.resource.is_some() && !self.ready,
        }
    }
    fn failed(&mut self) -> Outcome {
        self.ready = false;
        crate::discard::status(self.cleanup());
        self.outcome(0xffff)
    }
    /// Original missing-image check precedes the existing-descriptor shortcut.
    /// Some(empty) is a non-null image with size0, not the missing-image case.
    pub fn run(&mut self, image: Option<&[u8]>, gpu_530c: u32) -> Outcome {
        let policy = Policy::from_gpu_530c(gpu_530c);
        let Some(image) = image else {
            return self.outcome(0x3d);
        };
        if self.ready {
            return self.outcome(0);
        }
        if self.resource.is_some() {
            return self.outcome(0xffff);
        }
        if image.len() > u32::MAX as usize {
            return self.outcome(0xffff);
        }
        let descriptor = match self.backend.create(Create {
            bytes: image.len() as u64,
            alignment: 0,
            physically_contiguous: true,
            policy,
            flags: 0,
        }) {
            Ok(value) => value,
            Err(source) => {
                crate::note::dropped("src/nvidia/src/gpu/rom_fw.rs:131", source);
                return self.outcome(0xffff);
            }
        };
        self.resource = Some(Resource {
            descriptor,
            mapping: None,
            freed: false,
        });
        if self.backend.set_tag(descriptor, 0x3d).is_err()
            || self.backend.allocate(descriptor).is_err()
        {
            return self.failed();
        }
        let mapping = match self.backend.map_cpu(
            descriptor,
            Map {
                offset: 0,
                bytes: image.len() as u64,
                map_type: 1,
                flags: 3,
            },
        ) {
            Ok(value) => value,
            Err(source) => {
                crate::note::dropped("src/nvidia/src/gpu/rom_fw.rs:154", source);
                return self.failed();
            }
        };
        if let Some(resource) = self.resource.as_mut() {
            resource.mapping = Some(mapping);
        }
        if self.backend.copy(descriptor, mapping, image).is_err() {
            return self.failed();
        }
        if self.backend.unmap_cpu(descriptor, mapping).is_err() {
            return self.failed();
        }
        if let Some(resource) = self.resource.as_mut() {
            resource.mapping = None;
        }
        self.ready = true;
        self.outcome(0)
    }
    /// Caller must quiesce any device consumer before reclaiming a published
    /// copy. Each completed cleanup step is retained across retryable failures.
    pub fn cleanup(&mut self) -> Result<(), NvStatus> {
        let Some(resource) = self.resource.as_mut() else {
            self.ready = false;
            return Ok(());
        };
        self.ready = false;
        if let Some(mapping) = resource.mapping {
            self.backend.unmap_cpu(resource.descriptor, mapping)?;
            resource.mapping = None;
        }
        if !resource.freed {
            self.backend.free(resource.descriptor)?;
            resource.freed = true;
        }
        self.backend.destroy(resource.descriptor)?;
        self.resource = None;
        Ok(())
    }
    pub fn descriptor(&self) -> Option<B::Descriptor> {
        if self.ready {
            self.resource.as_ref().map(|r| r.descriptor)
        } else {
            None
        }
    }
    pub fn backend(&self) -> &B {
        &self.backend
    }
    pub const fn is_empty(&self) -> bool {
        self.resource.is_none()
    }
    /// Backend extraction is permitted only after complete descriptor cleanup.
    pub fn into_backend(self) -> Result<B, Self> {
        if self.resource.is_none() {
            Ok(self.backend)
        } else {
            Err(self)
        }
    }
}
#[cfg(test)]
mod tests {
    extern crate std;
    use self::std::{vec, vec::Vec};
    use super::*;
    struct Descriptor {
        tag: u32,
        data: Vec<u8>,
        mapped: bool,
    }
    struct Memory {
        descriptor: Option<Descriptor>,
        failure: u32,
        code: u32,
        trace: [u8; 7],
        count: usize,
        last_create: Option<Create>,
        last_map: Option<Map>,
        free_fail: bool,
    }
    impl Memory {
        fn new() -> Self {
            Self {
                descriptor: None,
                failure: 0,
                code: 0,
                trace: [0; 7],
                count: 0,
                last_create: None,
                last_map: None,
                free_fail: false,
            }
        }
        fn event(&mut self, event: u8) {
            self.trace[self.count] = event;
            self.count += 1;
        }
        fn reset_trace(&mut self) {
            self.trace = [0; 7];
            self.count = 0;
            self.last_create = None;
            self.last_map = None;
        }
    }
    impl Backend for Memory {
        type Descriptor = u64;
        type Mapping = u64;
        fn create(&mut self, spec: Create) -> Result<u64, NvStatus> {
            self.event(1);
            self.last_create = Some(spec);
            if self.failure == 1 {
                return Err(NvStatus(self.code));
            }
            if spec.bytes == 0 {
                return Err(NvStatus(0x1f));
            }
            self.descriptor = Some(Descriptor {
                tag: 0,
                data: Vec::new(),
                mapped: false,
            });
            Ok(1)
        }
        fn set_tag(&mut self, d: u64, tag: u32) -> Result<(), NvStatus> {
            assert_eq!(d, 1);
            self.descriptor.as_mut().unwrap().tag = tag;
            Ok(())
        }
        fn allocate(&mut self, d: u64) -> Result<(), NvStatus> {
            assert_eq!(d, 1);
            self.event(2);
            assert_eq!(self.descriptor.as_ref().unwrap().tag, 0x3d);
            if self.failure == 2 {
                return Err(NvStatus(self.code));
            }
            self.descriptor.as_mut().unwrap().data =
                vec![0; self.last_create.unwrap().bytes as usize];
            Ok(())
        }
        fn map_cpu(&mut self, d: u64, spec: Map) -> Result<u64, NvStatus> {
            assert_eq!(d, 1);
            self.event(3);
            self.last_map = Some(spec);
            if self.failure == 3 {
                return Err(NvStatus(self.code));
            }
            self.descriptor.as_mut().unwrap().mapped = true;
            Ok(77)
        }
        fn copy(&mut self, d: u64, m: u64, source: &[u8]) -> Result<(), NvStatus> {
            assert_eq!((d, m), (1, 77));
            self.event(4);
            let descriptor = self.descriptor.as_mut().unwrap();
            assert!(descriptor.mapped);
            descriptor.data.copy_from_slice(source);
            Ok(())
        }
        fn unmap_cpu(&mut self, d: u64, m: u64) -> Result<(), NvStatus> {
            assert_eq!((d, m), (1, 77));
            self.event(5);
            let descriptor = self.descriptor.as_mut().unwrap();
            assert!(descriptor.mapped);
            descriptor.mapped = false;
            Ok(())
        }
        fn free(&mut self, d: u64) -> Result<(), NvStatus> {
            assert_eq!(d, 1);
            self.event(6);
            if self.free_fail {
                self.free_fail = false;
                return Err(NvStatus(0x40));
            }
            let descriptor = self.descriptor.as_mut().unwrap();
            assert!(!descriptor.mapped);
            descriptor.data.clear();
            Ok(())
        }
        fn destroy(&mut self, d: u64) -> Result<(), NvStatus> {
            assert_eq!(d, 1);
            self.event(7);
            self.descriptor = None;
            Ok(())
        }
    }
    struct Case {
        spec: [u32; 6],
        status: u32,
        present: bool,
        tag: u32,
        digest: u64,
        count: usize,
        trace: [u8; 7],
        create: [u64; 6],
        mapping: [u64; 4],
    }
    include!("rom_fw_vectors.rs");
    #[test]
    fn original_placement_ownership_bytes_arguments_and_failure_order_match() {
        for (index, case) in FW_CASES.iter().enumerate() {
            let [field, size, image, existing, failure, code] = case.spec;
            let mut owner = CopyOwner::new(Memory::new());
            if existing != 0 {
                assert_eq!(owner.run(Some(&[0x5a; 16]), 0).status, NvStatus::OK);
                owner.backend.reset_trace();
            }
            owner.backend.failure = failure;
            owner.backend.code = code;
            let data: Vec<u8> = (0..size).map(|i| (i * 7 + 3) as u8).collect();
            let outcome = owner.run(if image != 0 { Some(&data) } else { None }, field);
            assert_eq!(
                (
                    outcome.status.0,
                    outcome.copy_present,
                    outcome.cleanup_pending
                ),
                (case.status, case.present, false),
                "case {index}"
            );
            assert_eq!(
                (owner.backend.count, owner.backend.trace),
                (case.count, case.trace),
                "case {index}"
            );
            let spec = owner.backend.last_create.map_or([0; 6], |s| {
                [
                    s.bytes,
                    s.alignment,
                    u64::from(s.physically_contiguous),
                    u64::from(s.policy.address_space),
                    u64::from(s.policy.cpu_cache),
                    s.flags,
                ]
            });
            assert_eq!(spec, case.create, "case {index}");
            let map = owner.backend.last_map.map_or([0; 4], |s| {
                [s.offset, s.bytes, u64::from(s.map_type), u64::from(s.flags)]
            });
            assert_eq!(map, case.mapping, "case {index}");
            let tag = owner.backend.descriptor.as_ref().map_or(0, |d| d.tag);
            assert_eq!(tag, case.tag, "case {index}");
            let bytes = owner
                .backend
                .descriptor
                .as_ref()
                .map_or(&[][..], |d| d.data.as_slice());
            let digest = bytes.iter().fold(0xcbf29ce484222325u64, |sum, b| {
                (sum ^ u64::from(*b)).wrapping_mul(0x100000001b3)
            });
            assert_eq!(digest, case.digest, "case {index}");
            owner.backend.reset_trace();
            owner.cleanup().unwrap();
            assert!(owner.into_backend().is_ok());
        }
    }
    #[test]
    fn failed_cleanup_keeps_descriptor_and_blocks_false_existing_success() {
        let mut owner = CopyOwner::new(Memory::new());
        assert_eq!(owner.run(Some(&[1; 16]), 0).status, NvStatus::OK);
        owner.backend.reset_trace();
        owner.backend.free_fail = true;
        assert_eq!(owner.cleanup(), Err(NvStatus(0x40)));
        assert!(owner.descriptor().is_none());
        let count = owner.backend.count;
        assert_eq!(
            owner.run(Some(&[2; 16]), 0),
            Outcome {
                status: NvStatus(0xffff),
                copy_present: false,
                cleanup_pending: true
            }
        );
        assert_eq!(owner.backend.count, count);
        owner.backend.reset_trace();
        owner.cleanup().unwrap();
        assert!(owner.into_backend().is_ok());
    }
}
