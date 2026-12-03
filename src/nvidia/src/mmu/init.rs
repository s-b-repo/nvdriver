//! Selected MMU constructor registry and StateInit big-page policy.
//! No hardware-ready claim follows from completed software configuration.
use super::bar2::{self, Formats};
use crate::gpu::RuntimeVariant;
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    DisablePerAddressSpaceBigPage,
    FermiBigPageSize,
    DisableInvalidate,
    DisableFaultBuffer,
    ForceFullNonReplayable,
}
impl Key {
    pub const fn name(self) -> &'static str {
        match self {
            Self::DisablePerAddressSpaceBigPage => "RmDisableBigPagePerAddressSpace",
            Self::FermiBigPageSize => "RMFermiBigPageSize",
            Self::DisableInvalidate => "RmDisableMmuInvalidate",
            Self::DisableFaultBuffer => "RmDisableHwFaultBuffer",
            Self::ForceFullNonReplayable => "RmForceFullSizeNRFaultBuffer",
        }
    }
}
/// Result of an actually executed registry read. A nonzero NV status leaves the
/// original destination/default intact. Outer Err means no real read executed.
#[derive(Clone, Copy)]
pub struct RegistryRead {
    pub status: NvStatus,
    pub value: u32,
}
pub trait Registry {
    fn read(&mut self, key: Key) -> Result<RegistryRead, NvStatus>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Constructed,
    Registry,
    Configured,
    PagePolicy,
    Ready,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    State,
    MissingPlatform,
    Service(NvStatus),
    Format(bar2::Error),
}
/// Properties are read from the actual retained canonical GPU/FB child images
/// by the owning kernel dispatcher; there are no public snapshot constructors.
#[derive(Clone, Copy)]
pub struct GpuProperties {
    optimize: u32,
    emulation: bool,
    gpu4de2: bool,
    platform54: Option<bool>,
    gpu92c: bool,
    gpu965: bool,
}
impl GpuProperties {
    /// Decode canonical image layout for software policy only. The kernel parent
    /// supplies actual retained images; this decoder grants no ownership authority.
    pub fn from_image(image: &[u8], platform54: bool) -> Result<Self, Error> {
        if image.len() < 0x531c {
            return Err(Error::State);
        }
        Ok(Self {
            optimize: u32::from_le_bytes(image[0x5318..0x531c].try_into().map_err(|source| {
                crate::note::translated("src/nvidia/src/mmu/init.rs:72", Error::State, source)
            })?),
            emulation: image[0x90e] != 0,
            gpu4de2: image[0x4de2] != 0,
            platform54: Some(platform54),
            gpu92c: image[0x92c] != 0,
            gpu965: image[0x965] != 0,
        })
    }
    /// Read the GPU-owned fields before its platform child has been supplied.
    /// No platform default is inferred; configuration remains unavailable.
    pub fn pending_from_image(image: &[u8]) -> Result<Self, Error> {
        let mut properties = Self::from_image(image, false)?;
        properties.platform54 = None;
        Ok(properties)
    }
    pub fn attach_system_os(&mut self, state: &super::system_os::State) {
        self.platform54 = Some(state.is_sim_mods());
    }
    pub fn selected_92c(&self) -> bool {
        self.gpu92c
    }
}
/// Owned software MMU state following original selected005794/040678/040666.
/// The parent keeps the GPU/native-child owners alive and commits output92c to
/// that same image before publishing its BAR2 configuration.
pub struct Initialization {
    phase: Phase,
    pub(crate) properties: GpuProperties,
    override_big: u64,
    actual_big: u64,
    per_address: bool,
    disable_invalidate: bool,
    disable_fault: u8,
    reduced_non_replayable: bool,
    conflict: bool,
    queried: u8,
    formats: Formats,
}
impl Initialization {
    pub fn construct_selected(
        variant: RuntimeVariant,
        properties: GpuProperties,
    ) -> Result<Self, Error> {
        if variant != RuntimeVariant::PfMonolithic {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            phase: Phase::Constructed,
            properties,
            override_big: 0,
            actual_big: 65536,
            per_address: false,
            disable_invalidate: false,
            disable_fault: 0,
            reduced_non_replayable: false,
            conflict: false,
            queried: 0,
            formats: Formats::initialize_selected(variant, 65536).map_err(Error::Format)?,
        })
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn max_va_bytes(&self) -> u64 {
        1u64 << 49
    }
    pub fn queried(&self) -> u8 {
        self.queried
    }
    pub fn conflict(&self) -> bool {
        self.conflict
    }
    pub fn fault_disabled(&self) -> u8 {
        self.disable_fault
    }
    pub fn reduced_non_replayable(&self) -> bool {
        self.reduced_non_replayable
    }
    pub fn invalidate_disabled(&self) -> bool {
        self.disable_invalidate
    }
    pub fn configured_big_page(&self) -> Option<u64> {
        if self.phase == Phase::Ready {
            Some(self.actual_big)
        } else {
            None
        }
    }
    pub fn selected_92c(&self) -> bool {
        self.properties.gpu92c
    }
    pub fn formats(&self) -> Result<&Formats, Error> {
        if self.phase == Phase::Ready {
            Ok(&self.formats)
        } else {
            Err(Error::State)
        }
    }
    fn read<R: Registry>(&mut self, registry: &mut R, key: Key) -> Result<Option<u32>, Error> {
        let r = registry.read(key).map_err(Error::Service)?;
        self.queried += 1;
        Ok(if r.status == NvStatus::OK {
            Some(r.value)
        } else {
            None
        })
    }
    /// Parent policy can advance after software-prefix allocation. Read its
    /// actual current fields at the constructor call, not a stale prefix copy.
    pub fn refresh_parent_properties(&mut self, properties: GpuProperties) -> Result<(), Error> {
        if self.phase != Phase::Constructed {
            return Err(Error::State);
        }
        self.properties = properties;
        Ok(())
    }
    pub fn attach_system_os(&mut self, state: &super::system_os::State) -> Result<(), Error> {
        if self.phase != Phase::Constructed {
            return Err(Error::State);
        }
        self.properties.attach_system_os(state);
        Ok(())
    }
    pub fn configure<R: Registry>(&mut self, registry: &mut R) -> Result<(), Error> {
        if self.phase != Phase::Constructed {
            return Err(Error::State);
        }
        if self.properties.platform54.is_none() {
            return Err(Error::MissingPlatform);
        }
        self.phase = Phase::Registry;
        let result = self.configure_inner(registry);
        self.phase = if result.is_ok() {
            Phase::Configured
        } else {
            Phase::Failed
        };
        result
    }
    fn configure_inner<R: Registry>(&mut self, r: &mut R) -> Result<(), Error> {
        // Selected054326 is false for the actual GV100 HAL index23.
        if let Some(v) = self.read(r, Key::DisablePerAddressSpaceBigPage)? {
            self.per_address = v == 0;
        }
        if let Some(v) = self.read(r, Key::FermiBigPageSize)? {
            if self.properties.optimize != 0 {
                self.conflict = true;
                return Ok(());
            }
            if v == 65536 || v == 131072 {
                self.override_big = u64::from(v);
            }
        } else {
            match self.properties.optimize {
                1 => self.override_big = 131072,
                2 => self.override_big = 65536,
                _ => {}
            }
        }
        if self.read(r, Key::DisableInvalidate)? == Some(1)
            && !self.properties.emulation
            && self.properties.gpu4de2
        {
            self.disable_invalidate = true;
        }
        if let Some(v) = self.read(r, Key::DisableFaultBuffer)? {
            self.disable_fault = v as u8;
        }
        if (self.properties.platform54 == Some(true) && self.properties.emulation)
            || self.properties.gpu4de2
        {
            self.reduced_non_replayable = true;
            if self.read(r, Key::ForceFullNonReplayable)? == Some(1) {
                self.reduced_non_replayable = false;
            }
        }
        Ok(())
    }
    /// Actual040636 arithmetic (including original u32 multiply wrapping). Caller
    /// obtains FB+820 from a completed, retained FB owner, never PCI BAR size.
    /// After this call the parent MUST commit selected_92c to its canonical GPU.
    pub fn initialize_page_policy(&mut self, framebuffer_bytes: u64) -> Result<(), Error> {
        if self.phase != Phase::Configured {
            return Err(Error::State);
        }
        self.phase = Phase::PagePolicy;
        self.actual_big = if self.override_big != 0 {
            self.override_big
        } else {
            let mut big = 65536;
            if self.properties.gpu92c {
                let mb = (framebuffer_bytes.wrapping_add(0xfffff) >> 20) as u32;
                self.properties.gpu92c = mb.max(128).wrapping_mul(1024) > 0x3e87f;
                if self.properties.gpu92c && (self.per_address || !self.properties.gpu965) {
                    big = 131072;
                }
            }
            big
        };
        self.formats = Formats::initialize_selected(RuntimeVariant::PfMonolithic, self.actual_big)
            .map_err(Error::Format)?;
        self.phase = Phase::Ready;
        Ok(())
    }
}

#[cfg(test)]
#[path = "init_tests.rs"]
mod tests;
