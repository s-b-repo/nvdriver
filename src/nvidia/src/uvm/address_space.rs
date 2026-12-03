//! Address spaces of the UVM interface (580.178.04):
//!
//! | entry point | inner function | public name |
//! |---|---|---|
//! | `rm_gpu_ops_dup_address_space` | `_nv046800rm` | nvGpuOpsDupAddressSpace |
//! | `rm_gpu_ops_address_space_create` | `_nv046771rm` | nvGpuOpsAddressSpaceCreate |
//! | (both) | `_nv029315rm` | getAddressSpaceInfo |
//! | `rm_gpu_ops_address_space_destroy` | `_nv046772rm` | nvGpuOpsAddressSpaceDestroy |
//! | `rm_gpu_ops_set_page_directory` | `_nv046861rm` | nvGpuOpsSetPageDirectory |
//! | `rm_gpu_ops_unset_page_directory` | `_nv046867rm` | nvGpuOpsUnsetPageDirectory |
//!
//! Compared with the original by `tools/check_uvm_gpu_ops2_binary.py` (cases `as-*`),
//! where the VA space objects, DupObject and the controls `0x801806`, `0x801813` and
//! `0x801814` are executed original code on the original's own GPU object.
//!
//! What the directory commit does is the control's business, not this module's. For the
//! externally owned space of a user context (the only kind `dup_address_space` accepts)
//! the original's handler records the root and touches no register: no instance block is
//! written and no TLB invalidate is issued (see `analysis/closed-driver-580/uvm.md`).
//!
//! Refused here: a GPU with MIG in use, a VA space whose parent is not a device (the
//! original dereferences a null `Device` there), and channels of the session's own client
//! bound to the space (the disable/enable control around the commit; needs kernel
//! channel objects, and never happens for a user's space).
use super::device::{Device, Devices};
use super::gpu_ops::{AllocParams, Interface, RmApi, Unavailable};
use super::objects::{LockSet, Locks, Objects, ResourceKind};
use super::status;
use nv_rs_abi::NvStatus;

const FERMI_VASPACE_A: u32 = 0x90f1;
/// NV_VASPACE_ALLOCATION_FLAGS_SHARED_MANAGEMENT and _ENABLE_NVLINK_ATS.
const FLAG_SHARED_MANAGEMENT: u32 = 0x4;
const FLAG_ENABLE_NVLINK_ATS: u32 = 0x10;
/// NV04_DUP_HANDLE_FLAGS_REJECT_KERNEL_DUP_PRIVILEGE.
pub const DUP_REJECT_KERNEL_PRIVILEGE: u32 = 1;
/// NVC361_TIME_0 and NVC361_TIME_1 in the usermode region.
const USERMODE_TIME_0: u64 = 0x80;
const USERMODE_TIME_1: u64 = 0x84;
/// NV2080_CTRL_FIFO_DISABLE_CHANNELS_MAX_ENTRIES.
const MAX_CHANNELS: usize = 64;

pub const ADDRESS_SPACE_INFO_SIZE: usize = 0x30;

/// `struct gpuAddressSpace` (0x90 bytes in the closed object): the handle under the
/// session's client and, for a space UVM created itself, its range. The allocation trees
/// of the original are empty on these paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressSpace {
    pub handle: u32,
    pub va_base: u64,
    pub va_size: u64,
}

/// `UvmGpuAddressSpaceInfo` (0x30 bytes), kept as bytes because the original writes
/// single fields and returns early.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressSpaceInfo(pub [u8; ADDRESS_SPACE_INFO_SIZE]);

/// Field offsets of `UvmGpuAddressSpaceInfo`.
pub mod info {
    pub const BIG_PAGE_SIZE: usize = 0x00;
    pub const ATS_ENABLED: usize = 0x08;
    /// Kernel addresses of the two timer words.
    pub const TIME_0: usize = 0x10;
    pub const TIME_1: usize = 0x18;
    pub const MAX_SUBCTX_COUNT: usize = 0x20;
    pub const SMC_GPC_COUNT: usize = 0x2c;
}

impl AddressSpaceInfo {
    pub const fn new() -> Self {
        Self([0; ADDRESS_SPACE_INFO_SIZE])
    }
    fn put32(&mut self, offset: usize, value: u32) {
        self.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(&mut self, offset: usize, value: u64) {
        self.0[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    pub fn big_page_size(&self) -> u64 {
        crate::le::u64(&self.0, 0)
    }
    pub fn max_subctx_count(&self) -> u32 {
        crate::le::u32(&self.0, 0x20)
    }
}

impl Default for AddressSpaceInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// The 0x808-byte block of NV2080_CTRL_CMD_FIFO_GET_INFO, owned by the caller.
pub struct Scratch {
    pub fifo_info: [u8; 0x808],
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            fifo_info: [0; 0x808],
        }
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    crate::le::u32(bytes, offset)
}

/// getAddressSpaceInfo (`_nv029315rm`).
fn address_space_info(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    devices: &Devices,
    device: &Device,
    space: &AddressSpace,
    mig_in_use: bool,
    out: &mut AddressSpaceInfo,
    scratch: &mut Scratch,
) -> Result<NvStatus, Unavailable> {
    let client = device.session.handle;
    // NV0080_CTRL_CMD_DMA_ADV_SCHED_GET_VA_CAPS: hVASpace at +0xa4, bigPageSize at +0xc.
    let mut caps = [0u8; 0xc0];
    caps[0xa4..0xa8].copy_from_slice(&space.handle.to_le_bytes());
    let result = api.control(client, device.handle, 0x80_1806, &mut caps)?;
    if result != status::OK {
        return Ok(result);
    }
    out.put64(info::BIG_PAGE_SIZE, u64::from(word(&caps, 0xc)));
    let view = match objects.va_space(client, device.handle, space.handle)? {
        Ok(view) => view,
        Err(result) => return Ok(result),
    };
    out.0[info::ATS_ENABLED] = u8::from(view.ats_enabled);
    // On Volta the timer is read through the usermode region mapping. Without one the
    // original asserts and still stores the two offsets.
    let Some(subdevice) = devices.subdevice_of(device) else {
        return Err(Unavailable("UVM device refers to a released RM subdevice"));
    };
    let mapping = subdevice
        .client_region_mapping
        .map_or(0, |mapping| mapping.0);
    out.put64(info::TIME_0, mapping.wrapping_add(USERMODE_TIME_0));
    out.put64(info::TIME_1, mapping.wrapping_add(USERMODE_TIME_1));
    if mig_in_use {
        return Err(Unavailable(
            "MIG in use: the sub-context and GPC counts come from the GPU instance \
             (getAddressSpaceInfo), which is not implemented",
        ));
    }
    // NV2080_CTRL_CMD_FIFO_GET_INFO, one entry, index MAX_SUBCONTEXT_PER_GROUP (3). The
    // original leaves the rest of its block uninitialized; the data word is stored
    // whatever the status.
    let block = &mut scratch.fifo_info;
    block.fill(0);
    block[..4].copy_from_slice(&1u32.to_le_bytes());
    block[4..8].copy_from_slice(&3u32.to_le_bytes());
    let result = api.control(client, subdevice.handle, 0x2080_1109, block)?;
    out.put32(info::MAX_SUBCTX_COUNT, word(block, 8));
    Ok(result)
}

/// `rm_gpu_ops_dup_address_space` -> `_nv046800rm`: a reference of the session's client
/// to a user's externally owned VA space. `out` is cleared first and holds whatever was
/// stored before a failure.
pub fn dup_address_space(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    devices: &Devices,
    device: &Device,
    user_client: u32,
    user_va_space: u32,
    out: &mut AddressSpaceInfo,
    scratch: &mut Scratch,
) -> Result<Result<AddressSpace, NvStatus>, Unavailable> {
    *out = AddressSpaceInfo::new();
    api.interface(Interface::ExternalKernel)?;
    let reference = match objects.resource_ref(user_client, user_va_space)? {
        Ok(reference) => reference,
        Err(result) => return Ok(Err(result)),
    };
    if reference.kind != ResourceKind::VaSpace {
        return Ok(Err(status::INVALID_OBJECT));
    }
    let Some(instance) = reference.parent_device_instance else {
        return Err(Unavailable(
            "VA space whose parent is not a device: nvGpuOpsDupAddressSpace dereferences \
             a null Device there",
        ));
    };
    if instance != device.device_instance {
        return Ok(Err(status::OTHER_DEVICE_FOUND));
    }
    let client = device.session.handle;
    let mut space = AddressSpace {
        handle: 0,
        va_base: 0,
        va_size: 0,
    };
    let result = api.dup_object(
        client,
        device.handle,
        &mut space.handle,
        user_client,
        user_va_space,
        DUP_REJECT_KERNEL_PRIVILEGE,
    )?;
    if result != status::OK {
        return Ok(Err(result));
    }
    let result: Result<NvStatus, Unavailable> = (|| {
        let gpu = match objects.gpu_of_device(client, device.handle)? {
            Ok(gpu) => gpu,
            Err(result) => return Ok(result),
        };
        let view = match objects.va_space(client, device.handle, space.handle)? {
            Ok(view) => view,
            Err(result) => return Ok(result),
        };
        if !view.externally_owned {
            return Ok(status::INVALID_FLAGS);
        }
        address_space_info(
            api,
            objects,
            devices,
            device,
            &space,
            gpu.mig_in_use,
            out,
            scratch,
        )
    })();
    match result {
        Ok(st) if st == status::OK => Ok(Ok(space)),
        Ok(st) => {
            api.free(client, space.handle)?;
            Ok(Err(st))
        }
        Err(unavailable) => {
            api.free(client, space.handle)?;
            Err(unavailable)
        }
    }
}

/// `rm_gpu_ops_address_space_create` -> `_nv046771rm`: a VA space of the session's own
/// (UVM's kernel address space under stock UVM). With a size it is under shared
/// management; without one RM manages it and fills in base and size.
pub fn address_space_create(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    devices: &Devices,
    device: &Device,
    va_base: u64,
    va_size: u64,
    enable_ats: bool,
    out: &mut AddressSpaceInfo,
    scratch: &mut Scratch,
) -> Result<Result<AddressSpace, NvStatus>, Unavailable> {
    *out = AddressSpaceInfo::new();
    api.interface(Interface::ExternalKernel)?;
    let flags = match (va_size != 0, enable_ats) {
        (false, false) => 0,
        // The original asserts and returns before anything is allocated.
        (false, true) => return Ok(Err(status::INVALID_ARGUMENT)),
        (true, false) => FLAG_SHARED_MANAGEMENT,
        (true, true) => FLAG_SHARED_MANAGEMENT | FLAG_ENABLE_NVLINK_ATS,
    };
    let client = device.session.handle;
    let mut space = AddressSpace {
        handle: 0,
        va_base,
        va_size,
    };
    let gpu = match objects.gpu_of_device(client, device.handle)? {
        Ok(gpu) => gpu,
        Err(result) => {
            // The original frees its still-null handle here.
            api.free(client, 0)?;
            return Ok(Err(result));
        }
    };
    // NV_VASPACE_ALLOCATION_PARAMETERS: index 0 (GPU_NEW), flags, vaSize at +8, vaBase at
    // +0x28.
    let mut params = [0u8; 0x38];
    params[4..8].copy_from_slice(&flags.to_le_bytes());
    params[8..16].copy_from_slice(&va_size.to_le_bytes());
    params[0x28..0x30].copy_from_slice(&va_base.to_le_bytes());
    let result = api.alloc(
        client,
        device.handle,
        &mut space.handle,
        FERMI_VASPACE_A,
        AllocParams::Bytes(&mut params),
    )?;
    if result != status::OK {
        return Ok(Err(result));
    }
    space.va_base = crate::le::u64(&params, 0x28);
    space.va_size = crate::le::u64(&params, 8);
    let result = match address_space_info(
        api,
        objects,
        devices,
        device,
        &space,
        gpu.mig_in_use,
        out,
        scratch,
    ) {
        Ok(result) => result,
        Err(unavailable) => {
            api.free(client, space.handle)?;
            return Err(unavailable);
        }
    };
    if result != status::OK {
        api.free(client, space.handle)?;
        return Ok(Err(result));
    }
    Ok(Ok(space))
}

/// `rm_gpu_ops_address_space_destroy` -> `_nv046772rm`. The original returns nothing.
pub fn address_space_destroy(
    api: &mut impl RmApi,
    device: &Device,
    space: AddressSpace,
) -> Result<(), Unavailable> {
    api.interface(Interface::ExternalKernel)?;
    if space.handle != 0 {
        api.free(device.session.handle, space.handle)?;
    }
    Ok(())
}

/// nvGpuOpsDisableVaSpaceChannels (`_nv046799rm`) and nvGpuOpsEnableVaSpaceChannels
/// (`_nv046805rm`): NV2080_CTRL_CMD_FIFO_DISABLE_CHANNELS for the channels of the
/// session's client bound to the space. With none (always, for a user's space) nothing is
/// issued.
fn toggle_channels(
    objects: &mut impl Objects,
    device: &Device,
    space: &AddressSpace,
) -> Result<NvStatus, Unavailable> {
    let mut channels = [(0u32, 0u32); MAX_CHANNELS];
    match objects.channels_of_va_space(
        device.session.handle,
        device.handle,
        space.handle,
        &mut channels,
    )? {
        Ok(0) => Ok(status::OK),
        Ok(_) => Err(Unavailable(
            "channels of the UVM session's own client are bound to this VA space: the \
             FIFO_DISABLE_CHANNELS request around the directory change is not reproduced \
             (needs kernel channel objects)",
        )),
        Err(result) => Ok(result),
    }
}

/// `rm_gpu_ops_set_page_directory` -> `_nv046861rm`. Returns the GPU physical address
/// of the committed root (`dmaAddress`).
///
/// `video_memory` selects the aperture of the root: video memory, or coherent system
/// memory, where `physical_address` is a CPU physical address the handler registers with
/// the OS layer.
pub fn set_page_directory(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    locks: &mut impl Locks,
    device: &Device,
    space: &AddressSpace,
    physical_address: u64,
    entries: u32,
    video_memory: bool,
    pasid: u32,
) -> Result<Result<u64, NvStatus>, Unavailable> {
    if entries == 0 {
        return Ok(Err(status::INVALID_ARGUMENT));
    }
    let client = device.session.handle;
    let result = locks.acquire(LockSet::ReadAll, client)?;
    if result != status::OK {
        return Ok(Err(result));
    }
    let result = (|| {
        api.interface(Interface::GpuLockInternal)?;
        set_locked(
            api,
            objects,
            device,
            space,
            physical_address,
            entries,
            video_memory,
            pasid,
        )
    })();
    locks.release()?;
    result
}

fn set_locked(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    device: &Device,
    space: &AddressSpace,
    physical_address: u64,
    entries: u32,
    video_memory: bool,
    pasid: u32,
) -> Result<Result<u64, NvStatus>, Unavailable> {
    let client = device.session.handle;
    if let Err(result) = objects.gpu_of_device(client, device.handle)? {
        return Ok(Err(result));
    }
    let Ok(view) = objects.va_space(client, device.handle, space.handle)? else {
        return Ok(Err(status::INVALID_ARGUMENT));
    };
    if view.externally_owned {
        // An externally owned space takes one directory only.
        if view.page_directory.is_some() {
            return Ok(Err(status::NOT_SUPPORTED));
        }
        let result = toggle_channels(objects, device, space)?;
        if result != status::OK {
            toggle_channels(objects, device, space)?;
            return Ok(Err(result));
        }
    }
    // NV0080_CTRL_DMA_SET_PAGE_DIRECTORY_PARAMS: physAddress, numEntries, flags
    // (aperture: 0 video memory, 1 coherent system memory; bit 3 all channels),
    // hVASpace, chId, subDeviceId (unicast: instance + 1), pasid.
    let mut params = [0u8; 0x20];
    params[..8].copy_from_slice(&physical_address.to_le_bytes());
    params[8..12].copy_from_slice(&entries.to_le_bytes());
    params[12..16].copy_from_slice(&(u32::from(!video_memory) | 8).to_le_bytes());
    params[16..20].copy_from_slice(&space.handle.to_le_bytes());
    params[24..28].copy_from_slice(&device.subdevice_instance.wrapping_add(1).to_le_bytes());
    params[28..32].copy_from_slice(&pasid.to_le_bytes());
    let result = api.control(client, device.handle, 0x80_1813, &mut params)?;
    let mut address = 0;
    if result == status::OK {
        // memdescGetPhysAddr(vaspaceGetPageDirBase(), AT_GPU, 0).
        match objects.va_space(client, device.handle, space.handle)? {
            Ok(after) => match after.page_directory {
                Some(root) => address = root,
                None => {
                    return Err(Unavailable(
                        "VA space reports no page directory after a successful commit",
                    ))
                }
            },
            Err(source) => {
                crate::note::dropped("src/nvidia/src/uvm/address_space.rs:468", source);
                return Err(Unavailable("VA space vanished during the commit"));
            }
        }
    }
    if view.externally_owned {
        toggle_channels(objects, device, space)?;
    }
    Ok(if result == status::OK {
        Ok(address)
    } else {
        Err(result)
    })
}

/// `rm_gpu_ops_unset_page_directory` -> `_nv046867rm`.
pub fn unset_page_directory(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    locks: &mut impl Locks,
    device: &Device,
    space: &AddressSpace,
) -> Result<NvStatus, Unavailable> {
    let client = device.session.handle;
    let result = locks.acquire(LockSet::ReadAll, client)?;
    if result != status::OK {
        return Ok(result);
    }
    let result = (|| {
        api.interface(Interface::GpuLockInternal)?;
        unset_locked(api, objects, device, space)
    })();
    locks.release()?;
    result
}

fn unset_locked(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    device: &Device,
    space: &AddressSpace,
) -> Result<NvStatus, Unavailable> {
    let client = device.session.handle;
    if let Err(result) = objects.gpu_of_device(client, device.handle)? {
        return Ok(result);
    }
    let Ok(view) = objects.va_space(client, device.handle, space.handle)? else {
        return Ok(status::INVALID_ARGUMENT);
    };
    if view.externally_owned {
        let result = toggle_channels(objects, device, space)?;
        if result != status::OK {
            toggle_channels(objects, device, space)?;
            return Ok(result);
        }
    }
    // NV0080_CTRL_DMA_UNSET_PAGE_DIRECTORY_PARAMS: hVASpace, subDeviceId.
    let mut params = [0u8; 8];
    params[..4].copy_from_slice(&space.handle.to_le_bytes());
    params[4..8].copy_from_slice(&device.subdevice_instance.wrapping_add(1).to_le_bytes());
    let result = api.control(client, device.handle, 0x80_1814, &mut params)?;
    if view.externally_owned {
        toggle_channels(objects, device, space)?;
    }
    Ok(result)
}
