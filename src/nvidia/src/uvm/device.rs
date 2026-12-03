//! `rm_gpu_ops_device_create` -> `_nv046795rm` (nvGpuOpsDeviceCreate) and
//! `rm_gpu_ops_device_destroy` -> `_nv046796rm` (nvGpuOpsDeviceDestroy), 580.178.04.
//!
//! The original keeps three structures: `struct gpuDevice` (0x1a0 bytes, one per call),
//! and, shared through the session, a `deviceDesc` (0x60 bytes, keyed by device instance)
//! with its `subDeviceDesc` (0xd8 bytes, reference counted). Here they are `Device` and
//! the entries of `Devices`, which the caller keeps next to the `Session`.
//!
//! Compared with the original by `tools/check_uvm_gpu_ops2_binary.py` (cases `device-*`
//! of `target/uvm/original-gpu-ops2.txt`), replayed by `uvm::gpu_ops2_tests`. Reproduced
//! on purpose, because the RM API request sequence is the observable behaviour:
//!
//! * every `device_create` maps the usermode region and runs the ECC and NVLink set-up
//!   again, also when the RM subdevice is shared with an earlier device;
//! * a failed create destroys the usermode region twice (once in its own unwinding and
//!   once in nvGpuOpsDeviceDestroy);
//! * a failed ECC or NVLink set-up leaves its interrupt-tree object, mapping and event
//!   allocated (they go with the subdevice);
//! * the NVLink recovery flag is never set, so the NVLink tear-down never runs.
//!
//! Not reproduced (refused): architectures other than Volta, and SMC partitions on a GPU
//! with MIG in use.
use super::gpu_ops::{
    find_device_classes, AllocParams, CpuMapping, DeviceClasses, GpuInfo, RmApi, Session,
    Unavailable, MAX_CLASSES,
};
use super::objects::{GpuProps, Objects};
use super::status;
use nv_rs_abi::NvStatus;

/// GPU_ARCHITECTURE_VOLTA.
pub const ARCH_VOLTA: u32 = 0x140;
/// NV_MAX_DEVICES and NV_MAX_SUBDEVICES.
pub const MAX_DEVICES: usize = 32;
pub const MAX_SUBDEVICES: usize = 8;

const NV01_DEVICE_0: u32 = 0x80;
const NV20_SUBDEVICE_0: u32 = 0x2080;
const VOLTA_USERMODE_A: u32 = 0xc361;
const GF100_SUBDEVICE_MASTER: u32 = 0x90e6;
const NV01_EVENT_KERNEL_CALLBACK_EX: u32 = 0x7e;
const NOTIFIER_ECC_DBE: u32 = 0x70;
const NOTIFIER_NVLINK_UNCONTAINED_ERROR: u32 = 0xbe;
const EVENT_SET_NOTIFICATION: u32 = 0x2080_0301;
const MASTER_GET_ECC_INTR_OFFSET_MASK: u32 = 0x90e6_0101;
/// NVOS33_FLAGS_ACCESS: read-only and write-only.
const MAP_READ_ONLY: u32 = 1;
const MAP_WRITE_ONLY: u32 = 2;
/// Size of the usermode region mapping and of the interrupt-tree mapping.
const USERMODE_REGION_SIZE: u64 = 0x1_0000;
const MASTER_MAP_SIZE: u64 = 0x1000;
/// UvmGpuInfo::smcEnabled.
const INFO_SMC_ENABLED: usize = 0x88;

/// ECC or NVLink error-notification state of an RM subdevice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntrState {
    pub offset: u32,
    pub mask: u32,
    pub mapping: Option<CpuMapping>,
    /// GF100_SUBDEVICE_MASTER handle (for NVLink: only when it allocated its own).
    pub master: u32,
    pub callback: u32,
    pub initialized: bool,
    pub enabled: bool,
}

/// `subDeviceDesc`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RmSubDevice {
    pub instance: u32,
    pub handle: u32,
    pub ref_count: u64,
    pub ecc: IntrState,
    pub nvlink: IntrState,
    /// The usermode region object (class 0xc361) and its 64 KiB write-only mapping: the
    /// work-submission doorbell and the timer words UVM reads.
    pub client_region: u32,
    pub client_region_mapping: Option<CpuMapping>,
}

/// `deviceDesc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RmDevice {
    /// makeDeviceDescriptorKey: the device instance (the swizz id in the upper half is
    /// used for MIG devices only).
    pub key: u64,
    pub handle: u32,
    pub arch: u32,
    pub implementation: u32,
    pub gpu_id: u32,
    pub sub_device_count: u32,
    pub subdevices: [Option<RmSubDevice>; MAX_SUBDEVICES],
}

/// The session's device tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Devices {
    pub slots: [Option<RmDevice>; MAX_DEVICES],
}

impl Devices {
    pub const fn new() -> Self {
        Self {
            slots: [None; MAX_DEVICES],
        }
    }
    fn find(&self, key: u64) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.is_some_and(|device| device.key == key))
    }
    fn device(&mut self, index: usize) -> Result<&mut RmDevice, Unavailable> {
        self.slots[index]
            .as_mut()
            .ok_or(Unavailable("UVM device refers to a released RM device"))
    }
    fn subdevice(&mut self, at: (usize, usize)) -> Result<&mut RmSubDevice, Unavailable> {
        self.device(at.0)?.subdevices[at.1]
            .as_mut()
            .ok_or(Unavailable("UVM device refers to a released RM subdevice"))
    }
    /// The RM subdevice of a device (for the entry points that read its ECC, NVLink or
    /// usermode state).
    pub fn subdevice_of(&self, device: &Device) -> Option<&RmSubDevice> {
        self.slots[device.at.0].as_ref()?.subdevices[device.at.1].as_ref()
    }
    pub fn device_of(&self, device: &Device) -> Option<&RmDevice> {
        self.slots[device.at.0].as_ref()
    }
}

impl Default for Devices {
    fn default() -> Self {
        Self::new()
    }
}

/// `gpuFbInfo` as queryFbInfo fills it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbInfo {
    pub max_allocatable_address: u64,
    pub heap_size: u32,
    pub reserved_heap_size: u32,
    /// The NvBool bytes are kept as the controls returned them (the original copies
    /// them without normalizing).
    pub zero_fb: u8,
    pub max_vidmem_page_size: u64,
    pub static_bar1_enabled: u8,
    pub static_bar1_write_combined: u8,
    pub static_bar1_start_offset: u64,
    pub static_bar1_size: u64,
    pub heap_start: u32,
}

/// `struct gpuDevice`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Slot of its `RmDevice` in `Devices` and of its `RmSubDevice` in that.
    pub at: (usize, usize),
    pub session: Session,
    pub handle: u32,
    pub subhandle: u32,
    pub device_instance: u32,
    pub subdevice_instance: u32,
    pub gpu_id: u32,
    pub classes: DeviceClasses,
    pub is_tcc_mode: bool,
    pub is_wddm_mode: bool,
    pub is_mig_device: bool,
    pub fb: FbInfo,
    /// The caller's `UvmGpuInfo`, copied.
    pub info: GpuInfo,
    /// The paging-channel RPC mutex exists (heavy SR-IOV only).
    pub paging_channel_mutex: bool,
}

/// Kernel pointers the original puts into the two event allocations
/// (`NV0005_ALLOC_PARAMETERS::data`): the adapter's callback descriptors for the ECC
/// double-bit error and the NVLink uncontained error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Callbacks {
    pub ecc: u64,
    pub nvlink: u64,
}

/// Heap buffers of the original, owned by the caller.
pub struct Scratch {
    pub classes: [u32; MAX_CLASSES],
    pub block: [u8; 0x5b8],
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            classes: [0; MAX_CLASSES],
            block: [0; 0x5b8],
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

fn quad(bytes: &[u8], offset: usize) -> u64 {
    crate::le::u64(bytes, offset)
}

/// Everything one `device_create` works on.
struct Work<'a, A: RmApi, O: Objects> {
    api: &'a mut A,
    objects: &'a mut O,
    devices: &'a mut Devices,
    callbacks: Callbacks,
}

impl<A: RmApi, O: Objects> Work<'_, A, O> {
    fn gpu(&mut self, device: &Device) -> Result<Result<GpuProps, NvStatus>, Unavailable> {
        self.objects
            .gpu_of_device(device.session.handle, device.handle)
    }

    /// nvGpuOpsRmDeviceCreate.
    fn rm_device_create(&mut self, device: &mut Device) -> Result<NvStatus, Unavailable> {
        let key = u64::from(device.device_instance);
        if let Some(index) = self.devices.find(key) {
            device.at.0 = index;
            device.handle = self.devices.device(index)?.handle;
            return Ok(status::OK);
        }
        let Some(index) = self.devices.slots.iter().position(Option::is_none) else {
            return Err(Unavailable("more RM devices than NV_MAX_DEVICES"));
        };
        let client = device.session.handle;
        let mut params = [0u8; 0x38];
        params[..4].copy_from_slice(&device.device_instance.to_le_bytes());
        params[4..8].copy_from_slice(&client.to_le_bytes());
        device.handle = 0;
        let result = self.api.alloc(
            client,
            client,
            &mut device.handle,
            NV01_DEVICE_0,
            AllocParams::Bytes(&mut params),
        )?;
        if result != status::OK {
            return Ok(result);
        }
        let gpu = match self.gpu(device)? {
            Ok(gpu) => gpu,
            Err(result) => {
                self.api.free(client, device.handle)?;
                return Ok(result);
            }
        };
        self.devices.slots[index] = Some(RmDevice {
            key,
            handle: device.handle,
            arch: gpu.arch,
            implementation: gpu.implementation,
            gpu_id: device.gpu_id,
            sub_device_count: 0,
            subdevices: [None; MAX_SUBDEVICES],
        });
        device.at.0 = index;
        Ok(status::OK)
    }

    /// nvGpuOpsRmDeviceDestroy (`_nv046858rm`).
    fn rm_device_destroy(&mut self, device: &Device) -> Result<(), Unavailable> {
        let rm_device = *self.devices.device(device.at.0)?;
        if rm_device.sub_device_count == 0 {
            self.devices.slots[device.at.0] = None;
            self.api.free(device.session.handle, rm_device.handle)?;
        }
        Ok(())
    }

    /// nvGpuOpsRmSubDeviceCreate.
    fn rm_subdevice_create(&mut self, device: &mut Device) -> Result<NvStatus, Unavailable> {
        let rm_device = self.devices.device(device.at.0)?;
        if let Some(index) = rm_device.subdevices.iter().position(|slot| {
            slot.is_some_and(|subdevice| subdevice.instance == device.subdevice_instance)
        }) {
            let Some(subdevice) = rm_device.subdevices.get_mut(index).and_then(Option::as_mut)
            else {
                return Err(Unavailable("UVM device refers to a released RM subdevice"));
            };
            subdevice.ref_count += 1;
            device.at.1 = index;
            device.subhandle = subdevice.handle;
            return Ok(status::OK);
        }
        let Some(index) = rm_device.subdevices.iter().position(Option::is_none) else {
            return Err(Unavailable("more RM subdevices than NV_MAX_SUBDEVICES"));
        };
        let mut params = device.subdevice_instance.to_le_bytes();
        device.subhandle = 0;
        let result = self.api.alloc(
            device.session.handle,
            device.handle,
            &mut device.subhandle,
            NV20_SUBDEVICE_0,
            AllocParams::Bytes(&mut params),
        )?;
        if result != status::OK {
            return Ok(result);
        }
        let rm_device = self.devices.device(device.at.0)?;
        rm_device.subdevices[index] = Some(RmSubDevice {
            instance: device.subdevice_instance,
            handle: device.subhandle,
            ref_count: 1,
            ..RmSubDevice::default()
        });
        rm_device.sub_device_count += 1;
        device.at.1 = index;
        Ok(status::OK)
    }

    /// gpuDeviceMapUsermodeRegion.
    fn map_usermode_region(&mut self, device: &Device) -> Result<NvStatus, Unavailable> {
        let client = device.session.handle;
        let mut handle = 0;
        let result = self.api.alloc(
            client,
            device.subhandle,
            &mut handle,
            VOLTA_USERMODE_A,
            AllocParams::None,
        )?;
        if result != status::OK {
            return Ok(result);
        }
        match self.api.map_to_cpu(
            client,
            device.subhandle,
            handle,
            0,
            USERMODE_REGION_SIZE,
            MAP_WRITE_ONLY,
        )? {
            Ok(mapping) => {
                let subdevice = self.devices.subdevice(device.at)?;
                subdevice.client_region = handle;
                subdevice.client_region_mapping = Some(mapping);
                Ok(status::OK)
            }
            Err(result) => {
                self.api.free(client, handle)?;
                Ok(result)
            }
        }
    }

    /// gpuDeviceUnmapCpuFreeHandle (`_nv030307rm`).
    fn unmap_free(
        &mut self,
        device: &Device,
        handle: u32,
        mapping: Option<CpuMapping>,
        flags: u32,
    ) -> Result<(), Unavailable> {
        let client = device.session.handle;
        if let Some(mapping) = mapping {
            self.api
                .unmap_from_cpu(client, device.subhandle, handle, mapping, flags)?;
        }
        if handle != 0 {
            self.api.free(client, handle)?;
        }
        Ok(())
    }

    /// gpuDeviceDestroyUsermodeRegion. The original does not clear the handle or the
    /// mapping, so a second call repeats both requests.
    fn destroy_usermode_region(&mut self, device: &Device) -> Result<(), Unavailable> {
        let subdevice = *self.devices.subdevice(device.at)?;
        self.unmap_free(
            device,
            subdevice.client_region,
            subdevice.client_region_mapping,
            0,
        )
    }

    /// The part ECC and NVLink set-up share: map the interrupt tree, read offset and
    /// mask, allocate the event and enable the notification.
    fn notification_setup(
        &mut self,
        device: &Device,
        master: u32,
        ecc: bool,
        callback: u64,
        scratch: &mut Scratch,
    ) -> Result<NvStatus, Unavailable> {
        let client = device.session.handle;
        let mapping = match self.api.map_to_cpu(
            client,
            device.subhandle,
            master,
            0,
            MASTER_MAP_SIZE,
            MAP_READ_ONLY,
        )? {
            Ok(mapping) => mapping,
            Err(result) => return Ok(result),
        };
        self.state(device, ecc)?.mapping = Some(mapping);
        let block = &mut scratch.block[..0x10];
        block.fill(0);
        let result = self
            .api
            .control(client, master, MASTER_GET_ECC_INTR_OFFSET_MASK, block)?;
        if result != status::OK {
            return Ok(result);
        }
        let (offset, mask) = (word(block, 0), word(block, if ecc { 4 } else { 0xc }));
        let state = self.state(device, ecc)?;
        state.offset = offset;
        state.mask = mask;
        let notifier = if ecc {
            NOTIFIER_ECC_DBE
        } else {
            NOTIFIER_NVLINK_UNCONTAINED_ERROR
        };
        // NV0005_ALLOC_PARAMETERS: hParentClient, hSrcResource, hClass, notifyIndex, data.
        let mut event = [0u8; 0x18];
        event[..4].copy_from_slice(&client.to_le_bytes());
        event[8..12].copy_from_slice(&NV01_EVENT_KERNEL_CALLBACK_EX.to_le_bytes());
        event[12..16].copy_from_slice(&notifier.to_le_bytes());
        event[16..24].copy_from_slice(&callback.to_le_bytes());
        let mut handle = 0;
        let result = self.api.alloc(
            client,
            device.subhandle,
            &mut handle,
            NV01_EVENT_KERNEL_CALLBACK_EX,
            AllocParams::Bytes(&mut event),
        )?;
        if result != status::OK {
            return Ok(result);
        }
        self.state(device, ecc)?.callback = handle;
        // NV2080_CTRL_EVENT_SET_NOTIFICATION: ACTION_SINGLE (1) for ECC, ACTION_REPEAT (2)
        // for NVLink.
        let mut notification = [0u8; 0x14];
        notification[..4].copy_from_slice(&notifier.to_le_bytes());
        notification[4..8].copy_from_slice(&(if ecc { 1u32 } else { 2 }).to_le_bytes());
        self.api.control(
            client,
            device.subhandle,
            EVENT_SET_NOTIFICATION,
            &mut notification,
        )
    }

    fn state(&mut self, device: &Device, ecc: bool) -> Result<&mut IntrState, Unavailable> {
        let subdevice = self.devices.subdevice(device.at)?;
        Ok(if ecc {
            &mut subdevice.ecc
        } else {
            &mut subdevice.nvlink
        })
    }

    /// gpuDeviceRmSubDeviceInitEcc.
    fn init_ecc(
        &mut self,
        device: &Device,
        scratch: &mut Scratch,
    ) -> Result<NvStatus, Unavailable> {
        let gpu = match self.gpu(device)? {
            Ok(gpu) => gpu,
            Err(result) => return Ok(result),
        };
        *self.state(device, true)? = IntrState::default();
        if gpu.mig_in_use {
            // Without a subscribed partition the original returns here; with one the
            // caller has already been refused.
            return Ok(status::OK);
        }
        let result = self.init_ecc_body(device, scratch)?;
        if result == status::OK {
            self.state(device, true)?.initialized = true;
        } else {
            self.deinit_ecc(device)?;
        }
        Ok(result)
    }

    fn init_ecc_body(
        &mut self,
        device: &Device,
        scratch: &mut Scratch,
    ) -> Result<NvStatus, Unavailable> {
        let client = device.session.handle;
        // NV2080_CTRL_CMD_GPU_QUERY_ECC_STATUS: 36 units of 0x28 bytes, `enabled` at +0
        // and `supported` at +2.
        scratch.block.fill(0);
        let result = self
            .api
            .control(client, device.subhandle, 0x2080_012f, &mut scratch.block)?;
        if result == status::NOT_SUPPORTED {
            return Ok(status::OK);
        }
        if result != status::OK {
            return Ok(result);
        }
        let (units, _) = scratch.block[..0x5a0].as_chunks::<0x28>();
        let supported = units.iter().any(|unit| unit[2] != 0);
        let all_enabled = units.iter().all(|unit| unit[2] == 0 || unit[0] != 0);
        if !(supported && all_enabled) {
            return Ok(status::OK);
        }
        self.state(device, true)?.enabled = true;
        let mut master = 0;
        let mut parameter = [0u8; 4];
        let result = self.api.alloc(
            client,
            device.subhandle,
            &mut master,
            GF100_SUBDEVICE_MASTER,
            AllocParams::Bytes(&mut parameter),
        )?;
        if result != status::OK {
            return Ok(result);
        }
        self.state(device, true)?.master = master;
        self.notification_setup(device, master, true, self.callbacks.ecc, scratch)
    }

    /// gpuDeviceRmSubDeviceDeinitEcc (`_nv030305rm`).
    fn deinit_ecc(&mut self, device: &Device) -> Result<(), Unavailable> {
        let state = *self.state(device, true)?;
        if !(state.initialized && state.enabled) {
            return Ok(());
        }
        let client = device.session.handle;
        let mut notification = [0u8; 0x14];
        notification[..4].copy_from_slice(&NOTIFIER_ECC_DBE.to_le_bytes());
        self.api.control(
            client,
            device.subhandle,
            EVENT_SET_NOTIFICATION,
            &mut notification,
        )?;
        self.unmap_free(device, state.master, state.mapping, MAP_READ_ONLY)?;
        if state.callback != 0 {
            self.api.free(client, state.callback)?;
        }
        let state = self.state(device, true)?;
        state.mapping = None;
        state.initialized = false;
        state.enabled = false;
        Ok(())
    }

    /// gpuDeviceRmSubDeviceInitNvlink.
    fn init_nvlink(
        &mut self,
        device: &Device,
        scratch: &mut Scratch,
    ) -> Result<NvStatus, Unavailable> {
        if let Err(result) = self.gpu(device)? {
            return Ok(result);
        }
        *self.state(device, false)? = IntrState::default();
        let result = self.init_nvlink_body(device, scratch)?;
        if result == status::OK {
            self.state(device, false)?.initialized = true;
        }
        // gpuDeviceRmSubDeviceDeinitNvlink (`_nv030306rm`) needs the recovery flag, which
        // nothing sets: nothing to undo here.
        Ok(result)
    }

    fn init_nvlink_body(
        &mut self,
        device: &Device,
        scratch: &mut Scratch,
    ) -> Result<NvStatus, Unavailable> {
        let client = device.session.handle;
        // NV2080_CTRL_CMD_NVLINK_GET_NVLINK_CAPS: SUPPORTED is bit 0 of byte 0,
        // UNCONTAINED_ERROR_RECOVERY bit 5 of byte 1.
        let mut caps = [0u8; 0x30];
        let result = self
            .api
            .control(client, device.subhandle, 0x2080_3001, &mut caps)?;
        if result != status::OK || caps[0] & 1 == 0 || caps[1] & 0x20 == 0 {
            return Ok(status::OK);
        }
        let ecc = *self.state(device, true)?;
        let master = if ecc.enabled {
            ecc.master
        } else {
            let mut master = 0;
            let mut parameter = [0u8; 4];
            let result = self.api.alloc(
                client,
                device.subhandle,
                &mut master,
                GF100_SUBDEVICE_MASTER,
                AllocParams::Bytes(&mut parameter),
            )?;
            if result != status::OK {
                return Ok(result);
            }
            self.state(device, false)?.master = master;
            master
        };
        self.notification_setup(device, master, false, self.callbacks.nvlink, scratch)
    }

    /// queryFbInfo.
    fn query_fb_info(
        &mut self,
        device: &mut Device,
        scratch: &mut Scratch,
    ) -> Result<NvStatus, Unavailable> {
        let gpu = match self.gpu(device)? {
            Ok(gpu) => gpu,
            Err(source) => {
                crate::note::dropped("src/nvidia/src/uvm/device.rs:631", source);
                return Ok(status::INVALID_ARGUMENT);
            }
        };
        device.fb = FbInfo::default();
        if gpu.zero_fb {
            return Ok(status::OK);
        }
        let (client, subdevice) = (device.session.handle, device.subhandle);
        // NV2080_CTRL_CMD_FB_GET_INFO_V2: HEAP_SIZE (9), VISTA_RESERVED_HEAP_SIZE (0x15),
        // FB_IS_BROKEN (0x18), HEAP_START (0x1e).
        let block = &mut scratch.block[..0x404];
        block.fill(0);
        block[..4].copy_from_slice(&4u32.to_le_bytes());
        for (entry, index) in [9u32, 0x15, 0x18, 0x1e].into_iter().enumerate() {
            block[4 + 8 * entry..8 + 8 * entry].copy_from_slice(&index.to_le_bytes());
        }
        let result = self.api.control(client, subdevice, 0x2080_1303, block)?;
        if result != status::OK {
            return Ok(result);
        }
        let data: [u32; 4] = core::array::from_fn(|entry| word(block, 8 + 8 * entry));
        // NV2080_CTRL_CMD_FB_GET_FB_REGION_INFO: the count, then 0x38-byte regions with
        // the limit at +8.
        let block = &mut scratch.block[..0x388];
        block.fill(0);
        let result = self.api.control(client, subdevice, 0x2080_1320, block)?;
        if result != status::OK {
            return Ok(result);
        }
        let regions = word(block, 0) as usize;
        if regions > (0x388 - 8) / 0x38 {
            // The original would read past its block.
            return Err(Unavailable("FB region count beyond the control's table"));
        }
        let limit = (0..regions)
            .map(|region| quad(block, 0x10 + 0x38 * region))
            .max()
            .unwrap_or(0);
        // NV2080_CTRL_CMD_GPU_GET_MAX_SUPPORTED_PAGE_SIZE.
        let mut page_size = [0u8; 8];
        let result = self
            .api
            .control(client, subdevice, 0x2080_0188, &mut page_size)?;
        if result != status::OK {
            return Ok(result);
        }
        device.fb = FbInfo {
            max_allocatable_address: limit,
            heap_size: data[0],
            reserved_heap_size: data[1],
            zero_fb: data[2] as u8,
            max_vidmem_page_size: u64::from_le_bytes(page_size),
            heap_start: data[3],
            ..FbInfo::default()
        };
        // NV2080_CTRL_CMD_FB_GET_STATIC_BAR1_INFO.
        let mut bar1 = [0u8; 0x18];
        let result = self
            .api
            .control(client, subdevice, 0x2080_1354, &mut bar1)?;
        if result != status::OK {
            return Ok(result);
        }
        device.fb.static_bar1_enabled = bar1[0];
        device.fb.static_bar1_write_combined = bar1[1];
        device.fb.static_bar1_start_offset = quad(&bar1, 8);
        device.fb.static_bar1_size = quad(&bar1, 0x10);
        Ok(status::OK)
    }

    /// nvGpuOpsDeviceDestroy (`_nv046796rm`).
    fn destroy(&mut self, device: &Device) -> Result<(), Unavailable> {
        // nvGpuOpsFindAndDestroyP2pInfo: the session's P2P cache is empty on these paths.
        let subdevice = self.devices.subdevice(device.at)?;
        subdevice.ref_count -= 1;
        if subdevice.ref_count == 0 {
            self.destroy_usermode_region(device)?;
            self.deinit_ecc(device)?;
            let handle = self.devices.subdevice(device.at)?.handle;
            let rm_device = self.devices.device(device.at.0)?;
            rm_device.sub_device_count -= 1;
            rm_device.subdevices[device.at.1] = None;
            self.api.free(device.session.handle, handle)?;
            self.rm_device_destroy(device)?;
        }
        Ok(())
    }
}

/// `rm_gpu_ops_device_create` -> `_nv046795rm`.
pub fn device_create(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    devices: &mut Devices,
    session: Session,
    info: &GpuInfo,
    uuid: &[u8; 16],
    create_smc_partition: bool,
    callbacks: Callbacks,
    scratch: &mut Scratch,
) -> Result<Result<Device, NvStatus>, Unavailable> {
    let client = session.handle;
    // NV0000_CTRL_CMD_GPU_GET_UUID_INFO: binary format (2) at +0x100; gpuId at +0x104,
    // device instance at +0x108, subdevice instance at +0x10c.
    let mut uuid_info = [0u8; 0x110];
    uuid_info[..16].copy_from_slice(uuid);
    uuid_info[0x100] = 2;
    let result = api.control(client, client, 0x274, &mut uuid_info)?;
    if result != status::OK {
        return Ok(Err(result));
    }
    let mut device = Device {
        at: (0, 0),
        session,
        handle: 0,
        subhandle: 0,
        device_instance: word(&uuid_info, 0x108),
        subdevice_instance: word(&uuid_info, 0x10c),
        gpu_id: word(&uuid_info, 0x104),
        classes: DeviceClasses::default(),
        is_tcc_mode: false,
        is_wddm_mode: false,
        is_mig_device: create_smc_partition,
        fb: FbInfo::default(),
        info: info.clone(),
        paging_channel_mutex: false,
    };
    let mut work = Work {
        api,
        objects,
        devices,
        callbacks,
    };
    let result = work.rm_device_create(&mut device)?;
    if result != status::OK {
        return Ok(Err(result));
    }
    let arch = work.devices.device(device.at.0)?.arch;
    if arch != ARCH_VOLTA {
        work.rm_device_destroy(&device)?;
        return Err(Unavailable(
            "nvGpuOpsDeviceCreate is reproduced for Volta (architecture 0x140) only",
        ));
    }
    let result = work.rm_subdevice_create(&mut device)?;
    if result != status::OK {
        work.rm_device_destroy(&device)?;
        return Ok(Err(result));
    }
    let smc_enabled = info.0[INFO_SMC_ENABLED] != 0;
    let result = create_tail(&mut work, &mut device, smc_enabled, scratch)?;
    Ok(if result == status::OK {
        Ok(device)
    } else {
        Err(result)
    })
}

/// Everything after the RM subdevice exists; on failure the device is destroyed.
fn create_tail<A: RmApi, O: Objects>(
    work: &mut Work<'_, A, O>,
    device: &mut Device,
    smc_enabled: bool,
    scratch: &mut Scratch,
) -> Result<NvStatus, Unavailable> {
    /// How far the set-up got, for the unwinding order of the original.
    #[derive(PartialEq, PartialOrd)]
    enum Stage {
        Subdevice,
        Usermode,
        Ecc,
        Nvlink,
    }
    let mut stage = Stage::Subdevice;
    let result = 'setup: {
        if device.is_mig_device {
            // nvGpuOpsRmSmcPartitionCreate.
            if !smc_enabled {
                break 'setup status::INVALID_ARGUMENT;
            }
            match work.gpu(device)? {
                Ok(gpu) if gpu.mig_in_use => {
                    work.destroy(device)?;
                    return Err(Unavailable(
                        "SMC partition of a GPU with MIG in use \
                         (nvGpuOpsRmSmcPartitionCreate) is not implemented",
                    ));
                }
                Ok(_) => break 'setup status::INVALID_STATE,
                Err(result) => break 'setup result,
            }
        }
        // The usermode region is mapped for the device when SMC is disabled.
        if !smc_enabled {
            let result = work.map_usermode_region(device)?;
            if result != status::OK {
                break 'setup result;
            }
        }
        stage = Stage::Usermode;
        let result = work.init_ecc(device, scratch)?;
        if result != status::OK {
            break 'setup result;
        }
        stage = Stage::Ecc;
        let result = work.init_nvlink(device, scratch)?;
        if result != status::OK {
            break 'setup result;
        }
        stage = Stage::Nvlink;
        let result = work.query_fb_info(device, scratch)?;
        if result != status::OK {
            break 'setup result;
        }
        device.is_tcc_mode = false;
        device.is_wddm_mode = true;
        let result = find_device_classes(
            work.api,
            device.session.handle,
            device.handle,
            &mut device.classes,
            &mut scratch.classes,
        )?;
        if result != status::OK {
            break 'setup result;
        }
        match work.gpu(device)? {
            Ok(gpu) => {
                device.paging_channel_mutex = gpu.heavy_sriov;
                return Ok(status::OK);
            }
            Err(result) => result,
        }
    };
    if stage >= Stage::Ecc {
        work.deinit_ecc(device)?;
    }
    if stage >= Stage::Usermode {
        work.destroy_usermode_region(device)?;
    }
    work.destroy(device)?;
    Ok(result)
}

/// `rm_gpu_ops_device_destroy` -> `_nv046796rm`. Always succeeds.
pub fn device_destroy(
    api: &mut impl RmApi,
    objects: &mut impl Objects,
    devices: &mut Devices,
    device: Device,
) -> Result<NvStatus, Unavailable> {
    let mut work = Work {
        api,
        objects,
        devices,
        callbacks: Callbacks { ecc: 0, nvlink: 0 },
    };
    work.destroy(&device)?;
    Ok(status::OK)
}
