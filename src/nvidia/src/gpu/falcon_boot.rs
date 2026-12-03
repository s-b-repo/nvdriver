//! Selected GV100005876+248=028470 first ACR HS virtual-DMA launch parent.
//! Real clock/reset, framebuffer image, Falcon VM/instance, DMEM/start/wait
//! providers are mandatory. No synthetic owner, WPR authorization or ready
//! token is created. Missing leaves quarantine the retained partial owner.
use super::{acr_image::ServiceError, falcon_imem, registers::RegisterIo};
use nv_rs_abi::NvStatus;
pub type ServiceResult<T, E> = Result<T, ServiceError<E>>;
/// Canonical fields of the actual constructed Falcon owner. There is no Default
/// or constructor that manufactures initialized hardware state.
pub struct EngineState {
    pub busy: bool,
    pub privileged: bool,
    pub reset_flag_a: bool,
    pub reset_flag_b: bool,
    pub virtual_dma: bool,
    pub second_mapping: bool,
    pub running: bool,
}
pub struct Ownership<V, M> {
    pub vm: Option<V>,
    pub image: Option<M>,
}
pub trait BootIo: RegisterIo + Sized {
    type Unavailable;
    type Bootloader;
    type Image;
    type Vm;
    type Mapping;
    fn engine(&mut self) -> &mut EngineState;
    /// Actual presence of GPU1ea0; an unavailable provider is not absent hardware.
    fn clock_present(&mut self) -> Result<bool, Self::Unavailable>;
    fn bootloader(&mut self) -> ServiceResult<Self::Bootloader, Self::Unavailable>;
    fn metadata(owner: &Self::Bootloader) -> &[u8];
    fn code(owner: &Self::Bootloader) -> &[u8];
    /// Original clock+198 and028467 respectively; preserve canonical field changes.
    fn gate_clock(&mut self) -> Result<(), Self::Unavailable>;
    fn reset_hold(&mut self, hold: bool) -> Result<(), Self::Unavailable>;
    /// Original028746 begins049598(1), then writes interrupt-clear14=ffffffff.
    fn delay_one_microsecond(&mut self) -> Result<(), Self::Unavailable>;
    /// Selected028420 real class90f1/64MiB VM and618 instance binding.
    fn create_vm(&mut self) -> ServiceResult<Self::Vm, Self::Unavailable>;
    /// Selected028379 framebuffer validation and026096 mapping into that VM.
    fn map_image(
        &mut self,
        vm: &mut Self::Vm,
        image: &Self::Image,
    ) -> ServiceResult<Self::Mapping, Self::Unavailable>;
    fn mapped_address(mapping: &Self::Mapping) -> u64;
    /// Actual028759, including owned instance/PDB, register writes and polls.
    fn bind_instance(&mut self, vm: &mut Self::Vm, dma_index: u32)
        -> Result<(), Self::Unavailable>;
    /// Only used if the real instance binder changes virtual_dma to false.
    fn legacy_dma_setup(&mut self) -> Result<(), Self::Unavailable>;
    /// Selected028457/028456 descriptor write. Original records executed errors
    /// but continues; unavailable execution must remain an outer failure.
    fn copy_dmem(&mut self, descriptor: &[u8; 0x54]) -> ServiceResult<NvStatus, Self::Unavailable>;
    fn start(&mut self) -> Result<(), Self::Unavailable>;
    /// Selected028781/028782 wait+actual teardown. Tokens remain in ownership on
    /// failure and are removed only after actual unmap/release completes. On
    /// success canonical running/virtual_dma and owner tokens must be cleared.
    fn wait_finish(
        &mut self,
        ownership: &mut Ownership<Self::Vm, Self::Mapping>,
    ) -> ServiceResult<NvStatus, Self::Unavailable>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    New,
    Launching,
    Complete,
    Failed,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Quarantined,
    Service(ServiceError<E>),
    Unavailable(E),
    Register(NvStatus),
    Bootloader(falcon_imem::Error),
    OwnershipIncomplete,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub executed_status: NvStatus,
    pub dmem_status: NvStatus,
}
/// Must be retained after errors: a failed original child can leave reset flags,
/// an instance, VM, mapping or in-flight Falcon. No implicit Drop destroys them.
#[must_use = "retain the boot owner until actual recovery/completion drains its hardware mappings"]
pub struct Bootstrap<B: BootIo> {
    io: B,
    bootloader: Option<B::Bootloader>,
    ownership: Ownership<B::Vm, B::Mapping>,
    phase: Phase,
}
impl<B: BootIo> Bootstrap<B> {
    pub fn new(io: B) -> Self {
        Self {
            io,
            bootloader: None,
            ownership: Ownership {
                vm: None,
                image: None,
            },
            phase: Phase::New,
        }
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn ownership(&self) -> &Ownership<B::Vm, B::Mapping> {
        &self.ownership
    }
    /// Runs actual recovery/teardown against retained tokens. This never clears
    /// quarantine or creates a retry/readiness grant; caller still owns the
    /// original reset/timeout and GPU-operation serialization contract.
    pub fn with_recovery<R>(
        &mut self,
        recovery: impl FnOnce(&mut B, &mut Ownership<B::Vm, B::Mapping>) -> R,
    ) -> Option<R> {
        if matches!(self.phase, Phase::Failed | Phase::Complete) {
            Some(recovery(&mut self.io, &mut self.ownership))
        } else {
            None
        }
    }
    pub fn io(&self) -> &B {
        &self.io
    }
    /// Executes only the original first virtual-DMA HS launch: index1,
    /// framebuffer2,cache1,virtual1,wait1 and no second image. Actual WPR/image
    /// preparation and selected clock/Falcon ownership must precede this call.
    pub fn launch(
        &mut self,
        descriptor: &mut [u8; 0x54],
        image: &B::Image,
        max_bootloader_words: u32,
    ) -> Result<Receipt, Error<B::Unavailable>> {
        if self.phase != Phase::New {
            return Err(Error::Quarantined);
        }
        self.phase = Phase::Launching;
        let result = self.inner(descriptor, image, max_bootloader_words);
        self.phase = match &result {
            Ok(r) if r.executed_status == NvStatus::OK => Phase::Complete,
            _ => Phase::Failed,
        };
        result
    }
    fn inner(
        &mut self,
        descriptor: &mut [u8; 0x54],
        image: &B::Image,
        max_words: u32,
    ) -> Result<Receipt, Error<B::Unavailable>> {
        if !self.io.clock_present().map_err(Error::Unavailable)? {
            return Err(Error::Service(ServiceError::Executed(NvStatus(0x56))));
        }
        if self.io.engine().busy {
            return Err(Error::Service(ServiceError::Executed(NvStatus(99))));
        }
        let privileged = self.io.engine().privileged;
        self.bootloader = Some(self.io.bootloader().map_err(Error::Service)?);
        let bootloader = self
            .bootloader
            .as_ref()
            .ok_or(Error::Bootloader(falcon_imem::Error::Empty))?;
        let metadata = B::metadata(bootloader);
        let code = B::code(bootloader);
        let header = metadata
            .get(..16)
            .ok_or(Error::Bootloader(falcon_imem::Error::Bounds))?;
        let bytes = crate::le::u32(header, 12);
        if bytes & 255 != 0 {
            return Err(Error::Service(ServiceError::Executed(NvStatus(0x40))));
        }
        // Bounded checks precede reset/register mutation. Original's unchecked data
        // cannot justify an unbounded word transfer in the standalone kernel.
        if bytes == 0 || bytes as usize > code.len() {
            return Err(Error::Bootloader(falcon_imem::Error::Bounds));
        }
        if bytes / 4 > max_words {
            return Err(Error::Bootloader(falcon_imem::Error::Budget));
        }
        let flag_a = self.io.engine().reset_flag_a;
        self.io.engine().reset_flag_a = false;
        let flag_b = self.io.engine().reset_flag_b;
        self.io.engine().reset_flag_b = false;
        self.io.engine().privileged = true;
        self.io.gate_clock().map_err(Error::Unavailable)?;
        for hold in [true, false, true] {
            self.io.reset_hold(hold).map_err(Error::Unavailable)?;
        }
        self.io.engine().privileged = privileged;
        self.io
            .delay_one_microsecond()
            .map_err(Error::Unavailable)?;
        self.io.write32(0x14, u32::MAX).map_err(Error::Register)?;
        let saved_dma = self.io.read32(4).map_err(Error::Register)?;
        self.io.engine().virtual_dma = true;
        self.io.write32(4, 0).map_err(Error::Register)?;
        self.io.engine().second_mapping = false;
        self.ownership.vm = Some(self.io.create_vm().map_err(Error::Service)?);
        let vm = self
            .ownership
            .vm
            .as_mut()
            .ok_or(Error::OwnershipIncomplete)?;
        self.ownership.image = Some(self.io.map_image(vm, image).map_err(Error::Service)?);
        let address = B::mapped_address(
            self.ownership
                .image
                .as_ref()
                .ok_or(Error::OwnershipIncomplete)?,
        );
        descriptor[0x24..0x2c].copy_from_slice(&address.to_le_bytes());
        let data = crate::le::u64(descriptor, 0x40);
        descriptor[0x40..0x48].copy_from_slice(&data.wrapping_add(address).to_le_bytes());
        self.io
            .bind_instance(
                self.ownership
                    .vm
                    .as_mut()
                    .ok_or(Error::OwnershipIncomplete)?,
                1,
            )
            .map_err(Error::Unavailable)?;
        if !self.io.engine().virtual_dma {
            self.io.write32(0x10c, 0).map_err(Error::Register)?;
            self.io.legacy_dma_setup().map_err(Error::Unavailable)?;
        }
        let dmem_status = self.io.copy_dmem(descriptor).map_err(Error::Service)?;
        let hardware = self.io.read32(0x108).map_err(Error::Register)?;
        let (transfer, entry) = falcon_imem::bootloader_transfer(metadata, code, hardware)
            .map_err(Error::Bootloader)?;
        falcon_imem::load(&mut self.io, code, transfer, max_words).map_err(Error::Bootloader)?;
        self.io.write32(0x40, 0xfe).map_err(Error::Register)?;
        self.io.write32(0x104, entry).map_err(Error::Register)?;
        self.io.start().map_err(Error::Unavailable)?;
        self.io.engine().running = true;
        let status = self
            .io
            .wait_finish(&mut self.ownership)
            .map_err(Error::Service)?;
        // Original restores this register and both flags after executed wait errors
        // too. An unavailable service above keeps partial state for actual recovery.
        self.io.write32(4, saved_dma).map_err(Error::Register)?;
        self.io.engine().reset_flag_a = flag_a;
        self.io.engine().reset_flag_b = flag_b;
        if status == NvStatus::OK
            && (self.ownership.vm.is_some()
                || self.ownership.image.is_some()
                || self.io.engine().running
                || self.io.engine().virtual_dma)
        {
            return Err(Error::OwnershipIncomplete);
        }
        Ok(Receipt {
            executed_status: status,
            dmem_status,
        })
    }
}
