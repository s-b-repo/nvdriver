//! Original016741 HS-image framebuffer allocation/copy prefix. Address space2
//! is FBMEM, not SYS. Real VRAM allocation and CPU mapping are mandatory leaves;
//! coherent SYS DMA is not substituted. This grants no authentication token.
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub bytes: u32,
    pub alignment: u32,
    pub contiguous: bool,
    pub cache_type: u32,
    pub flags: u64,
    pub usage: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceError<E> {
    Unavailable(E),
    Executed(NvStatus),
}
pub trait VramIo {
    type Allocation;
    type Mapping;
    type Unavailable;
    /// Original043694 descriptor creation, explicitly FBMEM2. On error no new
    /// allocation/descriptor may escape; original043694 cleans its own failures.
    fn create(
        &mut self,
        request: Request,
    ) -> Result<Self::Allocation, ServiceError<Self::Unavailable>>;
    /// Original043691. Partial backing on error remains owned by allocation.
    fn allocate(
        &mut self,
        allocation: &mut Self::Allocation,
    ) -> Result<(), ServiceError<Self::Unavailable>>;
    /// Original043739(...,0), no mapping may escape an error.
    fn map_cpu(
        &mut self,
        allocation: &mut Self::Allocation,
    ) -> Result<Self::Mapping, ServiceError<Self::Unavailable>>;
    /// Original052695 bounded whole rounded-image copy. Errors retain mapping and
    /// any partial writes, and cannot be interpreted as a completed image.
    fn copy(
        &mut self,
        mapping: &mut Self::Mapping,
        source: &[u8],
    ) -> Result<(), ServiceError<Self::Unavailable>>;
    /// Original043773(...,0x10). On error mapping must stay owned and retriable.
    fn unmap_cpu(
        &mut self,
        allocation: &mut Self::Allocation,
        mapping: &mut Self::Mapping,
        flags: u32,
    ) -> Result<(), ServiceError<Self::Unavailable>>;
    /// Original043704 then043699; failed release retains the descriptor/token.
    fn release(
        &mut self,
        allocation: &mut Self::Allocation,
    ) -> Result<(), ServiceError<Self::Unavailable>>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    Size,
    Padding,
    Service(ServiceError<E>),
}
pub struct Failure<B: VramIo> {
    pub error: Error<B::Unavailable>,
    pub retained: Image<B>,
}
#[must_use = "retain failed VRAM/mapping tokens and explicitly close after hardware users are drained"]
pub struct Image<B: VramIo> {
    allocation: Option<B::Allocation>,
    mapping: Option<B::Mapping>,
    bytes: u32,
    copied: bool,
}
impl<B: VramIo> Image<B> {
    pub fn prepare(io: &mut B, declared: u32, padded: &[u8]) -> Result<Self, Failure<B>> {
        let mut image = Self {
            allocation: None,
            mapping: None,
            bytes: 0,
            copied: false,
        };
        match image.build(io, declared, padded) {
            Ok(()) => Ok(image),
            Err(error) => Err(Failure {
                error,
                retained: image,
            }),
        }
    }
    fn build(
        &mut self,
        io: &mut B,
        declared: u32,
        padded: &[u8],
    ) -> Result<(), Error<B::Unavailable>> {
        if declared == 0 {
            return Err(Error::Size);
        }
        let bytes = declared
            .checked_add(255)
            .map(|n| n & !255)
            .ok_or(Error::Size)?;
        let source = padded.get(..bytes as usize).ok_or(Error::Padding)?;
        self.allocation = Some(
            io.create(Request {
                bytes,
                alignment: 256,
                contiguous: true,
                cache_type: 1,
                flags: 0,
                usage: 0x82,
            })
            .map_err(Error::Service)?,
        );
        self.bytes = bytes;
        let allocation = self.allocation.as_mut().ok_or(Error::Padding)?;
        io.allocate(allocation).map_err(Error::Service)?;
        let mapping = io.map_cpu(allocation).map_err(Error::Service)?;
        self.mapping = Some(mapping);
        io.copy(self.mapping.as_mut().ok_or(Error::Padding)?, source)
            .map_err(Error::Service)?;
        io.unmap_cpu(
            allocation,
            self.mapping.as_mut().ok_or(Error::Padding)?,
            0x10,
        )
        .map_err(Error::Service)?;
        self.mapping = None;
        self.copied = true;
        Ok(())
    }
    /// Only the owning real VRAM descriptor can be passed to the selected Falcon
    /// mapper028379. A raw physical, CPU or DMA address cannot stand in for its VA.
    pub fn allocation(&self) -> Option<&B::Allocation> {
        if self.copied {
            self.allocation.as_ref()
        } else {
            None
        }
    }
    pub fn bytes(&self) -> u32 {
        self.bytes
    }
    pub fn close(&mut self, io: &mut B) -> Result<(), Error<B::Unavailable>> {
        self.copied = false;
        if let Some(allocation) = self.allocation.as_mut() {
            if let Some(mapping) = self.mapping.as_mut() {
                io.unmap_cpu(allocation, mapping, 0x10)
                    .map_err(Error::Service)?;
                self.mapping = None;
            }
            io.release(allocation).map_err(Error::Service)?;
            self.allocation = None;
            self.bytes = 0;
        }
        Ok(())
    }
}
/// Real016953 per-region framebuffer allocation path. Size/alignment and policy
/// must come from actual016940 request aggregation and selected ACR state. This
/// does not invent engine requests, protected ranges or hardware WPR ownership.
#[derive(Clone, Copy)]
pub struct RegionSpec {
    pub bytes: u32,
    pub alignment: u32,
    pub shadow: bool,
    pub backup: bool,
}
pub struct RegionFailure<B: VramIo> {
    pub error: Error<B::Unavailable>,
    pub cleanup_error: Option<Error<B::Unavailable>>,
    pub retained: Region<B>,
}
#[must_use = "retain actual region allocations until WPR/Falcon users are drained and release completes"]
pub struct Region<B: VramIo> {
    allocations: [Option<B::Allocation>; 3],
    bytes: u32,
    complete: bool,
}
impl<B: VramIo> Region<B> {
    /// This is explicitly the primary-FBMEM branch (actualACR392==0). A system
    /// primary requires its own system owner/path, not a framebuffer substitution.
    pub fn allocate_framebuffer(io: &mut B, spec: RegionSpec) -> Result<Self, RegionFailure<B>> {
        let mut region = Self {
            allocations: [None, None, None],
            bytes: 0,
            complete: false,
        };
        match region.build(io, spec) {
            Ok(()) => Ok(region),
            Err(error) => {
                let cleanup_error = region.close(io).err();
                Err(RegionFailure {
                    error,
                    cleanup_error,
                    retained: region,
                })
            }
        }
    }
    fn build(&mut self, io: &mut B, spec: RegionSpec) -> Result<(), Error<B::Unavailable>> {
        if spec.bytes == 0 || !spec.alignment.is_power_of_two() {
            return Err(Error::Size);
        }
        self.bytes = spec
            .bytes
            .checked_add(spec.alignment - 1)
            .map(|bytes| bytes & !(spec.alignment - 1))
            .ok_or(Error::Size)?;
        for index in 0..3 {
            if index == 1 && !spec.shadow || index == 2 && !spec.backup {
                continue;
            }
            self.allocations[index] = Some(
                io.create(Request {
                    bytes: self.bytes,
                    alignment: spec.alignment,
                    contiguous: true,
                    cache_type: 1,
                    flags: 4,
                    usage: 0x16 + index as u32,
                })
                .map_err(Error::Service)?,
            );
            io.allocate(self.allocations[index].as_mut().ok_or(Error::Padding)?)
                .map_err(Error::Service)?;
        }
        if spec.backup {
            self.allocations.swap(0, 2)
        }
        self.complete = true;
        Ok(())
    }
    pub fn primary(&self) -> Option<&B::Allocation> {
        if self.complete {
            self.allocations[0].as_ref()
        } else {
            None
        }
    }
    pub fn shadow(&self) -> Option<&B::Allocation> {
        if self.complete {
            self.allocations[1].as_ref()
        } else {
            None
        }
    }
    pub fn bytes(&self) -> u32 {
        self.bytes
    }
    pub fn close(&mut self, io: &mut B) -> Result<(), Error<B::Unavailable>> {
        self.complete = false;
        for allocation in &mut self.allocations {
            if let Some(token) = allocation.as_mut() {
                io.release(token).map_err(Error::Service)?;
                *allocation = None;
            }
        }
        self.bytes = 0;
        Ok(())
    }
}
