//! Selected016753 CPU-shadow branch, explicitly configured by original016731
//! registry RMAcrUseCeForShadowCopy low byte0. Real VRAM, physical addresses,
//! GPU-group ownership and CPU mappings are mandatory. No WPR-ready token.
use super::acr_image::ServiceError;
use core::num::NonZeroU64;
use nv_rs_abi::NvStatus;
pub type ServiceResult<T, E> = Result<T, ServiceError<E>>;
/// Actual primary/shadow allocations and016940 aggregate attributes. Ownership
/// is consumed into the session, so a failed map cannot outlive its region.
pub struct Region<A> {
    pub primary: A,
    pub shadow: Option<A>,
    pub attributes: [u32; 3],
}
pub struct RequestInfo {
    pub status: NvStatus,
    pub region: u32,
    pub offset: u32,
}
pub trait CpuCopyIo: Sized {
    type Allocation;
    type Mapping;
    type Buffer;
    type Group;
    type Gpu;
    type Unavailable;
    fn parent_identity(&self) -> Option<NonZeroU64>;
    fn bytes(&self, allocation: &Self::Allocation) -> Result<u64, Self::Unavailable>;
    fn physical_at(
        &mut self,
        allocation: &Self::Allocation,
        offset: u64,
    ) -> Result<u64, Self::Unavailable>;
    fn allocate_buffer(&mut self, bytes: u32) -> Result<Option<Self::Buffer>, Self::Unavailable>;
    fn release_buffer(&mut self, buffer: &mut Self::Buffer) -> Result<(), Self::Unavailable>;
    /// Must execute actual group ownership/iteration (031478/482/424) or the
    /// proven registered single-GPU case. Missing topology is not an empty group.
    fn begin_group(&mut self) -> Result<Self::Group, Self::Unavailable>;
    fn next_gpu(&mut self, group: &mut Self::Group)
        -> Result<Option<Self::Gpu>, Self::Unavailable>;
    fn should_copy(
        &mut self,
        group: &mut Self::Group,
        gpu: &Self::Gpu,
    ) -> Result<bool, Self::Unavailable>;
    fn end_group(&mut self, group: &mut Self::Group) -> Result<(), Self::Unavailable>;
    fn map(
        &mut self,
        gpu: &Self::Gpu,
        allocation: &mut Self::Allocation,
    ) -> Result<Option<Self::Mapping>, Self::Unavailable>;
    fn read(
        &mut self,
        mapping: &mut Self::Mapping,
        buffer: &mut Self::Buffer,
        bytes: u32,
    ) -> Result<(), Self::Unavailable>;
    fn write(
        &mut self,
        mapping: &mut Self::Mapping,
        buffer: &Self::Buffer,
        bytes: u32,
    ) -> Result<(), Self::Unavailable>;
    /// Failure must retain the live mapping token and its allocation/GPU lifetime.
    fn unmap(
        &mut self,
        allocation: &mut Self::Allocation,
        mapping: &mut Self::Mapping,
        flags: u32,
    ) -> Result<(), Self::Unavailable>;
    /// Actual016932 request-id1 lookup. Its executed failure is ignored by016753,
    /// but unavailable lookup remains an outer failure (never invented zeros).
    fn request_info(
        &mut self,
        regions: &[Option<Region<Self::Allocation>>; 2],
    ) -> ServiceResult<RequestInfo, Self::Unavailable>;
}
#[derive(Clone, Copy)]
pub struct Limits {
    pub max_copy_bytes: u32,
    pub max_group_gpus: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    New,
    Gathering,
    Complete,
    Failed,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Bounds,
    Budget,
    EmptyGroup,
    Quarantined,
    Unavailable(E),
    Executed(NvStatus),
    Service(ServiceError<E>),
}
pub struct Owners<M, T, G> {
    pub mapping: Option<M>,
    pub mapping_target: Option<(usize, bool)>,
    pub buffer: Option<T>,
    pub group: Option<G>,
}
pub struct Receipt {
    pub regions: u32,
    pub copied_gpus: u32,
    pub request_info_status: NvStatus,
}
#[must_use = "retain failed CPU mappings/group ownership and recover before releasing regions"]
pub struct Gather<B: CpuCopyIo> {
    io: B,
    regions: [Option<Region<B::Allocation>>; 2],
    owners: Owners<B::Mapping, B::Buffer, B::Group>,
    phase: Phase,
    copied_gpus: u32,
}
impl<B: CpuCopyIo> Gather<B> {
    pub fn new(io: B, regions: [Option<Region<B::Allocation>>; 2]) -> Self {
        Self {
            io,
            regions,
            owners: Owners {
                mapping: None,
                mapping_target: None,
                buffer: None,
                group: None,
            },
            phase: Phase::New,
            copied_gpus: 0,
        }
    }
    pub fn parent_identity(&self) -> Option<NonZeroU64> {
        self.io.parent_identity()
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn io(&self) -> &B {
        &self.io
    }
    pub fn owners(&self) -> &Owners<B::Mapping, B::Buffer, B::Group> {
        &self.owners
    }
    pub fn with_recovery<R>(
        &mut self,
        operation: impl FnOnce(
            &mut B,
            &mut Owners<B::Mapping, B::Buffer, B::Group>,
            &mut [Option<Region<B::Allocation>>; 2],
        ) -> R,
    ) -> Option<R> {
        if matches!(self.phase, Phase::Failed | Phase::Complete) {
            Some(operation(&mut self.io, &mut self.owners, &mut self.regions))
        } else {
            None
        }
    }
    /// Caller must bind an actual registry-confirmed CPU-copy policy before this
    /// selected branch. The kernel CpuShadowPolicy wrapper enforces that binding.
    pub fn run_cpu_shadow(
        &mut self,
        output: &mut [u8; 0x78],
        limits: Limits,
    ) -> Result<Receipt, Error<B::Unavailable>> {
        if self.phase != Phase::New {
            return Err(Error::Quarantined);
        }
        self.phase = Phase::Gathering;
        let result = self.inner(output, limits);
        self.phase = if result.is_ok() {
            Phase::Complete
        } else {
            Phase::Failed
        };
        // Like original map-failure cleanup, release group/buffer after mappings are
        // drained. If execution is unavailable, every remaining token stays owned.
        if result.is_err() {
            crate::discard::status(self.cleanup());
        }
        result
    }
    fn cleanup(&mut self) -> Result<(), Error<B::Unavailable>> {
        if self.owners.mapping.is_none() {
            self.owners.mapping_target = None;
        }
        if let Some(mapping) = self.owners.mapping.as_mut() {
            let (index, shadow) = self.owners.mapping_target.ok_or(Error::Bounds)?;
            let region = self
                .regions
                .get_mut(index)
                .and_then(Option::as_mut)
                .ok_or(Error::Bounds)?;
            let allocation = if shadow {
                region.shadow.as_mut().ok_or(Error::Bounds)?
            } else {
                &mut region.primary
            };
            self.io
                .unmap(allocation, mapping, 0x10)
                .map_err(Error::Unavailable)?;
            self.owners.mapping = None;
            self.owners.mapping_target = None;
        }
        if let Some(group) = self.owners.group.as_mut() {
            self.io.end_group(group).map_err(Error::Unavailable)?;
            self.owners.group = None;
        }
        if let Some(buffer) = self.owners.buffer.as_mut() {
            self.io.release_buffer(buffer).map_err(Error::Unavailable)?;
            self.owners.buffer = None;
        }
        Ok(())
    }
    fn inner(
        &mut self,
        output: &mut [u8; 0x78],
        limits: Limits,
    ) -> Result<Receipt, Error<B::Unavailable>> {
        if self.regions[0].is_none() && self.regions[1].is_some() {
            return Err(Error::Bounds);
        }
        output[0x1c..0x20].copy_from_slice(&2u32.to_le_bytes()); // actual016731→016916
        let mut count = 0;
        for index in 0..2 {
            let Some(region) = self.regions[index].as_mut() else {
                break;
            };
            count += 1;
            let bytes = self.io.bytes(&region.primary).map_err(Error::Unavailable)?;
            if bytes == 0 {
                return Err(Error::Bounds);
            }
            let start = self
                .io
                .physical_at(&region.primary, 0)
                .map_err(Error::Unavailable)?;
            let last = self
                .io
                .physical_at(&region.primary, bytes - 1)
                .map_err(Error::Unavailable)?;
            let end = last.wrapping_add(1);
            let at = 0x20 + index * 0x1c;
            for (word, value) in [
                (start >> 8) as u32,
                (end >> 8) as u32,
                index as u32 + 1,
                region.attributes[0],
                region.attributes[1],
                region.attributes[2],
            ]
            .into_iter()
            .enumerate()
            {
                output[at + word * 4..at + word * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
            let Some(shadow) = region.shadow.as_mut() else {
                output[at + 24..at + 28].copy_from_slice(&0u32.to_le_bytes());
                continue;
            };
            let shadow_start = self.io.physical_at(shadow, 0).map_err(Error::Unavailable)?;
            output[at + 24..at + 28].copy_from_slice(&((shadow_start >> 8) as u32).to_le_bytes());
            let copy_bytes = self.io.bytes(shadow).map_err(Error::Unavailable)?;
            if copy_bytes > u64::from(limits.max_copy_bytes)
                || copy_bytes > u64::from(u32::MAX)
                || limits.max_group_gpus == 0
            {
                return Err(Error::Budget);
            }
            self.owners.buffer = self
                .io
                .allocate_buffer(copy_bytes as u32)
                .map_err(Error::Unavailable)?;
            if self.owners.buffer.is_none() {
                return Err(Error::Executed(NvStatus(0x1a)));
            }
            self.owners.group = Some(self.io.begin_group().map_err(Error::Unavailable)?);
            let mut visited = 0;
            loop {
                let group = self.owners.group.as_mut().ok_or(Error::Bounds)?;
                let next = self.io.next_gpu(group).map_err(Error::Unavailable)?;
                let Some(gpu) = next else {
                    if visited == 0 {
                        return Err(Error::EmptyGroup);
                    }
                    break;
                };
                if visited >= limits.max_group_gpus {
                    return Err(Error::Budget);
                }
                visited += 1;
                let group = self.owners.group.as_mut().ok_or(Error::Bounds)?;
                if !self
                    .io
                    .should_copy(group, &gpu)
                    .map_err(Error::Unavailable)?
                {
                    continue;
                }
                self.owners.mapping_target = Some((index, false));
                self.owners.mapping = self
                    .io
                    .map(&gpu, &mut region.primary)
                    .map_err(Error::Unavailable)?;
                if self.owners.mapping.is_none() {
                    return Err(Error::Executed(NvStatus(0x1a)));
                }
                let mapping = self.owners.mapping.as_mut().ok_or(Error::Bounds)?;
                let buffer = self.owners.buffer.as_mut().ok_or(Error::Bounds)?;
                self.io
                    .read(mapping, buffer, copy_bytes as u32)
                    .map_err(Error::Unavailable)?;
                let mapping = self.owners.mapping.as_mut().ok_or(Error::Bounds)?;
                self.io
                    .unmap(&mut region.primary, mapping, 0x10)
                    .map_err(Error::Unavailable)?;
                self.owners.mapping = None;
                self.owners.mapping_target = None;
                self.owners.mapping_target = Some((index, true));
                self.owners.mapping = self.io.map(&gpu, shadow).map_err(Error::Unavailable)?;
                if self.owners.mapping.is_none() {
                    return Err(Error::Executed(NvStatus(0x1a)));
                }
                let mapping = self.owners.mapping.as_mut().ok_or(Error::Bounds)?;
                let buffer = self.owners.buffer.as_ref().ok_or(Error::Bounds)?;
                self.io
                    .write(mapping, buffer, copy_bytes as u32)
                    .map_err(Error::Unavailable)?;
                let mapping = self.owners.mapping.as_mut().ok_or(Error::Bounds)?;
                self.io
                    .unmap(shadow, mapping, 0x10)
                    .map_err(Error::Unavailable)?;
                self.owners.mapping = None;
                self.owners.mapping_target = None;
                self.copied_gpus = self.copied_gpus.checked_add(1).ok_or(Error::Budget)?;
            }
            let group = self.owners.group.as_mut().ok_or(Error::Bounds)?;
            self.io.end_group(group).map_err(Error::Unavailable)?;
            self.owners.group = None;
            let buffer = self.owners.buffer.as_mut().ok_or(Error::Bounds)?;
            self.io.release_buffer(buffer).map_err(Error::Unavailable)?;
            self.owners.buffer = None;
        }
        // Selected+368=016963 is a proven return0. Original016932 clears both output
        // words then looks up request-id1; any executed nonzero result is diagnostic.
        output[0x10..0x18].fill(0);
        let info = self
            .io
            .request_info(&self.regions)
            .map_err(Error::Service)?;
        output[0x10..0x14].copy_from_slice(&info.region.to_le_bytes());
        output[0x14..0x18].copy_from_slice(&info.offset.to_le_bytes());
        Ok(Receipt {
            regions: count,
            copied_gpus: self.copied_gpus,
            request_info_status: info.status,
        })
    }
}
/// Actual constructed016949 request-list fields needed by016932. The embedded
/// suballocation descriptor must remain owned; no caller address substitutes.
pub struct Request<'a, A> {
    pub id: u32,
    pub state: u32,
    pub region: u32,
    pub allocation: &'a A,
}
pub fn request_id_one<B: CpuCopyIo>(
    io: &mut B,
    regions: &[Option<Region<B::Allocation>>; 2],
    requests: &[Request<'_, B::Allocation>],
) -> Result<RequestInfo, Error<B::Unavailable>> {
    let Some(request) = requests
        .iter()
        .find(|r| r.id == 1 && (r.state == 1 || r.state == 2))
    else {
        return Ok(RequestInfo {
            status: NvStatus(0x57),
            region: 0,
            offset: 0,
        });
    };
    let index = request.region.checked_sub(1).ok_or(Error::Bounds)? as usize;
    let region = regions
        .get(index)
        .and_then(Option::as_ref)
        .ok_or(Error::Bounds)?;
    let base = io
        .physical_at(&region.primary, 0)
        .map_err(Error::Unavailable)? as u32;
    let start = io
        .physical_at(request.allocation, 0)
        .map_err(Error::Unavailable)? as u32;
    if request.region != 1 {
        return Ok(RequestInfo {
            status: NvStatus(0x2c),
            region: 0,
            offset: 0,
        });
    }
    Ok(RequestInfo {
        status: NvStatus::OK,
        region: 1,
        offset: start.wrapping_sub(base),
    })
}
