//! Replays the record of the original's per-context `rm_gpu_ops_*` paths
//! (tools/check_uvm_gpu_ops2_binary.py, `target/uvm/original-gpu-ops2.txt`) against
//! `uvm::device`, `uvm::address_space`, `uvm::external_ptes` and `uvm::channel`.
//!
//! Per operation of a case the Rust function runs against two providers built from the
//! record: the RM API answers every request with the recorded reply after comparing the
//! request (interface, handles, class or command, parameter bytes) in order, and the
//! object provider is a small model of the world the harness constructed (line `world`,
//! plus the objects the case names). Compared with no mask: the status and the result
//! summary of every operation. The only parameter bytes not compared are the ones the
//! original itself leaves uninitialized (`UNINITIALIZED`).
use super::address_space::{self, AddressSpace, AddressSpaceInfo};
use super::channel::{self, RetainedChannel};
use super::device::{self, Callbacks, Device, Devices};
use super::external_ptes::{self, Memory, MemoryInfo, MemorySpace, MemoryView, PteRequest};
use super::gpu_ops::*;
use super::objects::*;
use super::status;
use nv_rs_abi::NvStatus;
extern crate std;
use std::{cell::RefCell, format, rc::Rc, string::String, vec, vec::Vec};

/// Commands whose request block the original fills only up to the given length (the rest
/// is heap content): NV2080_CTRL_CMD_FIFO_GET_INFO is allocated without clearing and only
/// the table size and the first index are written.
const UNINITIALIZED: [(u32, usize); 1] = [(0x2080_1109, 8)];
/// The pointer token of the record (kernel pointers are written as 0x1000).
const POINTER: u64 = 0x1000;
/// Mapping tokens of the harness: one per mapped object.
const MAPPING: u64 = 0x71_0000_0000;

fn hex(text: &str) -> u64 {
    u64::from_str_radix(text, 16).unwrap_or_else(|_| panic!("not hexadecimal: {text}"))
}

fn bytes(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|index| hex(&text[2 * index..2 * index + 2]) as u8)
        .collect()
}

/// `len:off=hex,off=hex` with the zero bytes left out.
fn sparse(text: &str) -> Vec<u8> {
    let (length, runs) = text.split_once(':').unwrap();
    let mut block = vec![0u8; hex(length) as usize];
    for run in runs.split(',').filter(|run| !run.is_empty()) {
        let (offset, data) = run.split_once('=').unwrap();
        let data = bytes(data);
        let offset = hex(offset) as usize;
        block[offset..offset + data.len()].copy_from_slice(&data);
    }
    block
}

/// The world of a case and what the operations so far did to it.
#[derive(Default)]
struct State<'a> {
    calls: Vec<&'a str>,
    next: usize,
    interface: u32,
    gpu: Option<GpuProps>,
    session: u32,
    /// The user's client (unknown clients answer INVALID_CLIENT).
    user: u32,
    /// `object` lines: resources of the user's client.
    objects: Vec<UserObject>,
    /// VA space objects: (externally owned, ATS, committed directory).
    spaces: Vec<(bool, bool, Option<u64>)>,
    /// Handles of the session's client that refer to a VA space object.
    session_spaces: Vec<(u32, usize)>,
    /// Balance of the lock set.
    locked: bool,
    /// `memory` lines: fixture memory objects, and `same` lines (duplicate, original).
    memories: Vec<FixtureMemory>,
    aliases: Vec<(u32, u32)>,
    /// Status of gpuGetGidInfo (`gid` lines).
    gid_status: u32,
    /// The L2 cache was evicted during the operation.
    evicted: bool,
    iommu: i64,
}

struct FixtureMemory {
    handle: u32,
    pages: Vec<u64>,
    view: MemoryView,
}

/// The UUID the harness gives the GPU.
const GPU_UUID: [u8; 16] = [
    0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce, 0xcf,
];

struct UserObject {
    client: u32,
    handle: u32,
    kind: ResourceKind,
    parent: u32,
    parent_kind: ResourceKind,
    parent_instance: Option<u32>,
    space: Option<usize>,
}

fn kind_of(text: &str) -> ResourceKind {
    match text {
        "client" => ResourceKind::Client,
        "device" => ResourceKind::Device,
        "subdevice" => ResourceKind::Subdevice,
        "vaspace" => ResourceKind::VaSpace,
        other => panic!("resource kind {other}"),
    }
}

impl<'a> State<'a> {
    fn space_of(&self, handle: u32) -> Option<usize> {
        self.session_spaces
            .iter()
            .find(|entry| entry.0 == handle)
            .map(|entry| entry.1)
    }

    fn take(&mut self, kind: &str) -> (Vec<&'a str>, Vec<&'a str>) {
        let line = self
            .calls
            .get(self.next)
            .unwrap_or_else(|| panic!("unrecorded {kind} request"));
        self.next += 1;
        let (request, reply) = line.split_once(" -> ").unwrap();
        let request: Vec<&str> = request.split(' ').collect();
        assert_eq!(
            request[1], kind,
            "request {} of the operation: {line}",
            self.next
        );
        assert_eq!(
            hex(request[2]) as u32,
            self.interface,
            "interface of {line}"
        );
        (request[3..].to_vec(), reply.split(' ').collect())
    }
}

#[derive(Clone)]
struct Api<'a>(Rc<RefCell<State<'a>>>);
#[derive(Clone)]
struct World<'a>(Rc<RefCell<State<'a>>>);

fn same(expected: &[&str], actual: &[u32], what: &str) {
    let expected: Vec<u32> = expected.iter().map(|text| hex(text) as u32).collect();
    assert_eq!(expected, actual, "{what}");
}

impl RmApi for Api<'_> {
    fn alloc(
        &mut self,
        client: u32,
        parent: u32,
        object: &mut u32,
        class: u32,
        params: AllocParams<'_>,
    ) -> Result<NvStatus, Unavailable> {
        let (request, reply) = self.0.borrow_mut().take("alloc");
        same(&request[..4], &[client, parent, *object, class], "alloc");
        let handle_in = *object;
        *object = hex(reply[1]) as u32;
        match params {
            AllocParams::None => assert_eq!((request[4], reply[2]), ("-", "-")),
            AllocParams::Handle => {
                assert_eq!(sparse(request[4]), handle_in.to_le_bytes());
                assert_eq!(sparse(reply[2]), object.to_le_bytes());
            }
            AllocParams::Bytes(block) => {
                assert_eq!(sparse(request[4]), block, "parameters of class {class:#x}");
                block.copy_from_slice(&sparse(reply[2]));
            }
        }
        if class == 0x90f1 && reply[0] == "0" {
            // A space of the session's own: never externally owned.
            let mut state = self.0.borrow_mut();
            state.spaces.push((false, false, None));
            let index = state.spaces.len() - 1;
            state.session_spaces.push((*object, index));
        }
        Ok(NvStatus(hex(reply[0]) as u32))
    }

    fn control(
        &mut self,
        client: u32,
        object: u32,
        command: u32,
        params: &mut [u8],
    ) -> Result<NvStatus, Unavailable> {
        let (request, reply) = self.0.borrow_mut().take("control");
        same(&request[..3], &[client, object, command], "control");
        let recorded = sparse(request[3]);
        assert_eq!(recorded.len(), params.len(), "size of control {command:#x}");
        let compared = UNINITIALIZED
            .iter()
            .find(|entry| entry.0 == command)
            .map_or(params.len(), |entry| entry.1);
        assert_eq!(
            recorded[..compared],
            params[..compared],
            "parameters of control {command:#x}"
        );
        params.copy_from_slice(&sparse(reply[1]));
        if reply[0] == "0" && (command == 0x80_1813 || command == 0x80_1814) {
            // The model of the two directory controls: commit records the root (in this
            // fixture the GPU address of a system-memory root equals its CPU address),
            // revoke forgets it.
            let mut state = self.0.borrow_mut();
            let handle = u32::from_le_bytes(
                recorded[if command == 0x80_1813 { 0x10 } else { 0 }..][..4]
                    .try_into()
                    .unwrap(),
            );
            let root = crate::le::u64(&recorded, 0);
            if let Some(index) = state.space_of(handle) {
                if state.spaces[index].0 {
                    state.spaces[index].2 = (command == 0x80_1813).then_some(root);
                }
            }
        }
        Ok(NvStatus(hex(reply[0]) as u32))
    }

    fn class_list(
        &mut self,
        client: u32,
        device: u32,
        count: &mut u32,
        classes: Option<&mut [u32]>,
    ) -> Result<NvStatus, Unavailable> {
        let (request, reply) = self.0.borrow_mut().take("classlist");
        same(
            &request[..4],
            &[client, device, *count, u32::from(classes.is_some())],
            "class list",
        );
        *count = hex(reply[1]) as u32;
        if let (Some(buffer), true) = (classes, reply[2] != "-") {
            for (slot, class) in buffer.iter_mut().zip(reply[2].split(',')) {
                *slot = hex(class) as u32;
            }
        }
        Ok(NvStatus(hex(reply[0]) as u32))
    }

    fn free(&mut self, client: u32, object: u32) -> Result<NvStatus, Unavailable> {
        let mut state = self.0.borrow_mut();
        let (request, reply) = state.take("free");
        same(&request[..2], &[client, object], "free");
        state.session_spaces.retain(|entry| entry.0 != object);
        Ok(NvStatus(hex(reply[0]) as u32))
    }

    fn share(
        &mut self,
        client: u32,
        object: u32,
        policy: &[u8; 12],
    ) -> Result<NvStatus, Unavailable> {
        let (request, reply) = self.0.borrow_mut().take("share");
        same(&request[..2], &[client, object], "share");
        assert_eq!(bytes(request[2]), policy);
        Ok(NvStatus(hex(reply[0]) as u32))
    }

    fn interface(&mut self, interface: Interface) -> Result<(), Unavailable> {
        self.0.borrow_mut().interface = interface as u32;
        Ok(())
    }

    fn dup_object(
        &mut self,
        client: u32,
        parent: u32,
        object: &mut u32,
        source_client: u32,
        source_object: u32,
        flags: u32,
    ) -> Result<NvStatus, Unavailable> {
        let mut state = self.0.borrow_mut();
        let (request, reply) = state.take("dup");
        same(
            &request[..6],
            &[client, parent, *object, source_client, source_object, flags],
            "dup",
        );
        *object = hex(reply[1]) as u32;
        if reply[0] == "0" {
            let space = state
                .objects
                .iter()
                .find(|entry| entry.client == source_client && entry.handle == source_object)
                .and_then(|entry| entry.space);
            if let Some(space) = space {
                state.session_spaces.push((*object, space));
            }
        }
        Ok(NvStatus(hex(reply[0]) as u32))
    }

    fn map_to_cpu(
        &mut self,
        client: u32,
        device: u32,
        memory: u32,
        offset: u64,
        length: u64,
        flags: u32,
    ) -> Result<Result<CpuMapping, NvStatus>, Unavailable> {
        let (request, reply) = self.0.borrow_mut().take("map");
        same(&request[..3], &[client, device, memory], "map");
        assert_eq!(
            [hex(request[3]), hex(request[4]), hex(request[5])],
            [offset, length, u64::from(flags)],
            "map"
        );
        let result = NvStatus(hex(reply[0]) as u32);
        Ok(if result.0 == 0 {
            Ok(CpuMapping(MAPPING + u64::from(memory & 0xffff) * 0x10_0000))
        } else {
            Err(result)
        })
    }

    fn unmap_from_cpu(
        &mut self,
        client: u32,
        device: u32,
        memory: u32,
        _mapping: CpuMapping,
        flags: u32,
    ) -> Result<NvStatus, Unavailable> {
        let (request, reply) = self.0.borrow_mut().take("unmap");
        same(&request[..3], &[client, device, memory], "unmap");
        assert_eq!(
            (request[3], hex(request[4])),
            ("1", u64::from(flags)),
            "unmap"
        );
        Ok(NvStatus(hex(reply[0]) as u32))
    }
}

impl Objects for World<'_> {
    fn gpu_of_device(
        &mut self,
        client: u32,
        _device: u32,
    ) -> Result<Result<GpuProps, NvStatus>, Unavailable> {
        let state = self.0.borrow();
        assert_eq!(client, state.session);
        Ok(Ok(state.gpu.unwrap()))
    }

    fn resource_ref(
        &mut self,
        client: u32,
        object: u32,
    ) -> Result<Result<ResourceRef, NvStatus>, Unavailable> {
        let state = self.0.borrow();
        if client != state.user && client != state.session {
            return Ok(Err(status::INVALID_CLIENT));
        }
        Ok(state
            .objects
            .iter()
            .find(|entry| entry.client == client && entry.handle == object)
            .map(|entry| ResourceRef {
                kind: entry.kind,
                parent: entry.parent,
                parent_kind: entry.parent_kind,
                parent_device_instance: entry.parent_instance,
            })
            .ok_or(status::OBJECT_NOT_FOUND))
    }

    fn va_space(
        &mut self,
        client: u32,
        _device: u32,
        va_space: u32,
    ) -> Result<Result<VaSpaceView, NvStatus>, Unavailable> {
        let state = self.0.borrow();
        assert_eq!(client, state.session);
        Ok(state
            .space_of(va_space)
            .map(|index| {
                let (externally_owned, ats_enabled, page_directory) = state.spaces[index];
                VaSpaceView {
                    externally_owned,
                    ats_enabled,
                    page_directory,
                }
            })
            .ok_or(status::OBJECT_NOT_FOUND))
    }

    fn channels_of_va_space(
        &mut self,
        _client: u32,
        _device: u32,
        _va_space: u32,
        _out: &mut [(u32, u32)],
    ) -> Result<Result<usize, NvStatus>, Unavailable> {
        Ok(Ok(0))
    }
}

impl Memory for World<'_> {
    fn memory(
        &mut self,
        _client: u32,
        handle: u32,
    ) -> Result<Result<MemoryView, NvStatus>, Unavailable> {
        let state = self.0.borrow();
        let original = state
            .aliases
            .iter()
            .find(|alias| alias.0 == handle)
            .map_or(handle, |alias| alias.1);
        Ok(state
            .memories
            .iter()
            .find(|memory| memory.handle == original)
            .map(|memory| memory.view)
            .ok_or(status::OBJECT_NOT_FOUND))
    }

    fn descriptor(&mut self, descriptor: u64) -> Result<MemoryView, Unavailable> {
        let state = self.0.borrow();
        Ok(state
            .memories
            .iter()
            .find(|memory| u64::from(memory.handle) == descriptor)
            .map(|memory| memory.view)
            .unwrap())
    }

    fn release_descriptor(&mut self, descriptor: u64) -> Result<(), Unavailable> {
        let mut state = self.0.borrow_mut();
        let before = state.memories.len();
        state
            .memories
            .retain(|memory| u64::from(memory.handle) != descriptor);
        assert_eq!(state.memories.len() + 1, before);
        Ok(())
    }

    fn page_addresses(
        &mut self,
        descriptor: u64,
        offset: u64,
        page_size: u64,
        out: &mut [u64],
    ) -> Result<(), Unavailable> {
        let state = self.0.borrow();
        let memory = state
            .memories
            .iter()
            .find(|memory| u64::from(memory.handle) == descriptor)
            .unwrap();
        for (index, slot) in out.iter_mut().enumerate() {
            *slot = if memory.view.contiguous {
                memory.pages[0] + offset + index as u64 * page_size
            } else {
                assert!(page_size <= 0x1000);
                memory.pages[(offset / 0x1000) as usize + index]
            };
        }
        Ok(())
    }

    fn map_iommu(&mut self, _descriptor: u64) -> Result<NvStatus, Unavailable> {
        self.0.borrow_mut().iommu += 1;
        Ok(status::OK)
    }

    fn unmap_iommu(&mut self, _descriptor: u64) -> Result<(), Unavailable> {
        self.0.borrow_mut().iommu -= 1;
        Ok(())
    }

    fn gpu_uuid(&mut self, _descriptor: u64) -> Result<Result<[u8; 16], NvStatus>, Unavailable> {
        let status = self.0.borrow().gid_status;
        Ok(if status == 0 {
            Ok(GPU_UUID)
        } else {
            Err(NvStatus(status))
        })
    }

    fn evict_l2_system_memory(&mut self) -> Result<(), Unavailable> {
        self.0.borrow_mut().evicted = true;
        Ok(())
    }
}

/// `memory <handle> <address space> <base or pages> <size> <GPU page size> <contiguous>
/// <GPU cached> <descriptor flags> <PTE kind> <parent class> <has GPU>`. A descriptor
/// without a page size gets the memory manager's default, which for the sizes of the
/// record is 2 MiB from 2 MiB and 4 KiB below (observed in the record itself).
fn memory(line: &str, state: &mut State<'_>) {
    let field: Vec<&str> = line.split(' ').collect();
    let size = hex(field[4]);
    let flags = hex(field[8]);
    let kind = hex(field[9]) as u32;
    let page_size = match hex(field[5]) {
        0 if size >= 0x20_0000 => 0x20_0000,
        0 => 0x1000,
        set => set,
    };
    let has_gpu = field[11] == "1";
    let handle = hex(field[1]) as u32;
    state.memories.push(FixtureMemory {
        handle,
        pages: field[3].split(',').map(hex).collect(),
        view: MemoryView {
            descriptor: u64::from(handle),
            space: if field[2] == "1" {
                MemorySpace::System
            } else {
                MemorySpace::Video
            },
            gpu_id: has_gpu.then(|| state.gpu.unwrap().gpu_id),
            parent: kind_of(field[10]),
            page_size,
            size,
            actual_size: size,
            contiguous: field[6] == "1",
            pte_kind: kind,
            mapping_kind: kind,
            compressible: false,
            gpu_uncached: field[7] == "0",
            device_read_only: flags >> 33 & 1 != 0,
            encrypted: flags >> 11 & 1 != 0,
            privileged: flags >> 13 & 1 != 0,
            map_syscoh_over_bar1: flags >> 39 & 1 != 0,
            egm: false,
            device_descendant: has_gpu,
        },
    });
}

impl Locks for World<'_> {
    fn acquire(&mut self, set: LockSet, client: u32) -> Result<NvStatus, Unavailable> {
        let mut state = self.0.borrow_mut();
        assert!(!state.locked);
        // `call lock <API lock flags> <client lock flags> <client> <GPU locks>`.
        let line = state.calls.get(state.next).copied().unwrap_or("");
        state.next += 1;
        let (request, reply) = line.split_once(" -> ").unwrap();
        let request: Vec<&str> = request.split(' ').collect();
        assert_eq!(request[..2], ["call", "lock"], "{line}");
        let expected = match set {
            LockSet::ReadAll => [2, 1, client, 3],
            LockSet::WriteAll => [0, 1, client, 3],
            LockSet::ReadNoGpu => [2, 1, client, 0],
            // The fixture's system object has the force-shared-lock property set.
            LockSet::ReadForcedAll => [10, 0, client, 3],
        };
        same(&request[2..], &expected, "lock set");
        let result = NvStatus(hex(reply.split(' ').next().unwrap()) as u32);
        state.locked = result.0 == 0;
        Ok(result)
    }

    fn release(&mut self) -> Result<(), Unavailable> {
        let mut state = self.0.borrow_mut();
        assert!(state.locked);
        let line = state.calls.get(state.next).copied().unwrap_or("");
        state.next += 1;
        assert_eq!(line, "call unlock -> 0 real");
        state.locked = false;
        Ok(())
    }
}

/// The `world` line: architecture, implementation, GPU id, zero-FB property, virtual,
/// SR-IOV, heavy SR-IOV, MIG manager present, session client, user client, user device,
/// user subdevice.
fn world(line: &str, state: &mut State<'_>) {
    let field: Vec<u64> = line.split(' ').skip(1).map(hex).collect();
    state.gpu = Some(GpuProps {
        arch: field[0] as u32,
        implementation: field[1] as u32,
        gpu_id: field[2] as u32,
        zero_fb: field[3] != 0,
        // The instancing state is never enabled in the record.
        mig_in_use: false,
        virtual_without_sriov: field[4] != 0 && field[5] == 0,
        heavy_sriov: field[5] != 0 && field[6] != 0,
    });
    state.session = field[8] as u32;
    state.user = field[9] as u32;
    state.interface = Interface::ExternalKernel as u32;
}

/// `object <client> <handle> <class> <parent> <parent class> <parent device instance>
/// <externally owned> <ATS>`.
fn object(line: &str, state: &mut State<'_>) {
    let field: Vec<&str> = line.split(' ').collect();
    let class = kind_of(field[3]);
    let space = (class == ResourceKind::VaSpace).then(|| {
        state.spaces.push((field[7] == "1", field[8] == "1", None));
        state.spaces.len() - 1
    });
    let parent_kind = kind_of(field[5]);
    state.objects.push(UserObject {
        client: hex(field[1]) as u32,
        handle: hex(field[2]) as u32,
        kind: class,
        parent: hex(field[4]) as u32,
        parent_kind,
        parent_instance: (parent_kind == ResourceKind::Device).then(|| hex(field[6]) as u32),
        space,
    });
}

fn mapped(mapping: Option<CpuMapping>) -> u32 {
    u32::from(mapping.is_some())
}

/// The summary `device_summary` of the harness prints for the original's structures.
fn device_summary(device: &Device, devices: &Devices) -> String {
    let rm_device = devices.device_of(device).unwrap();
    let sub = devices.subdevice_of(device).unwrap();
    let classes = &device.classes;
    let fb = &device.fb;
    format!(
        "{:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} \
         {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} | \
         {:x} {:x} {:x} {:x} {:x} | \
         {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x}",
        device.handle,
        device.subhandle,
        device.device_instance,
        device.subdevice_instance,
        device.gpu_id,
        classes.host,
        classes.copy_engine,
        classes.sec2,
        classes.compute,
        classes.fault_buffer,
        classes.access_counter_buffer,
        u8::from(device.is_tcc_mode),
        u8::from(device.is_wddm_mode),
        u8::from(device.is_mig_device),
        fb.max_allocatable_address,
        fb.heap_size,
        fb.reserved_heap_size,
        fb.zero_fb,
        fb.max_vidmem_page_size,
        fb.static_bar1_enabled,
        fb.static_bar1_write_combined,
        fb.static_bar1_start_offset,
        fb.static_bar1_size,
        fb.heap_start,
        u8::from(device.paging_channel_mutex),
        rm_device.handle,
        rm_device.sub_device_count,
        rm_device.arch,
        rm_device.implementation,
        rm_device.gpu_id,
        sub.handle,
        sub.ref_count,
        sub.ecc.offset,
        sub.ecc.mask,
        mapped(sub.ecc.mapping),
        sub.ecc.master,
        sub.ecc.callback,
        u8::from(sub.ecc.initialized),
        u8::from(sub.ecc.enabled),
        sub.nvlink.offset,
        sub.nvlink.mask,
        mapped(sub.nvlink.mapping),
        sub.nvlink.master,
        sub.nvlink.callback,
        u8::from(sub.nvlink.initialized),
        u8::from(sub.nvlink.enabled),
        sub.client_region,
        mapped(sub.client_region_mapping),
    )
}

/// One operation: the `op` line, its `call` lines and the `ret` line.
struct Operation<'a> {
    /// `memory`, `same` and `gid` lines in front of the operation.
    notes: Vec<&'a str>,
    text: Vec<&'a str>,
    calls: Vec<&'a str>,
    ret: &'a str,
    registers: &'a str,
}

fn operations<'a>(lines: &[&'a str]) -> Vec<Operation<'a>> {
    let mut list: Vec<Operation<'a>> = Vec::new();
    let mut notes = Vec::new();
    for line in lines {
        if let Some(text) = line.strip_prefix("op ") {
            list.push(Operation {
                notes: core::mem::take(&mut notes),
                text: text.split(' ').collect(),
                calls: Vec::new(),
                ret: "",
                registers: "",
            });
        } else if line.starts_with("call ") {
            list.last_mut().unwrap().calls.push(line);
        } else if let Some(ret) = line.strip_prefix("ret ") {
            list.last_mut().unwrap().ret = ret;
        } else if let Some(registers) = line.strip_prefix("registers ") {
            list.last_mut().unwrap().registers = registers;
        } else if ["memory ", "same ", "gid "]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            notes.push(*line);
        }
    }
    list
}

#[derive(Default)]
struct Counts {
    cases: usize,
    operations: usize,
    calls: usize,
}

fn run_case(name: &str, lines: &[&str], counts: &mut Counts) {
    let state = Rc::new(RefCell::new(State::default()));
    world(lines[0], &mut state.borrow_mut());
    let mut other_instance = false;
    for line in lines {
        if line.starts_with("object ") {
            object(line, &mut state.borrow_mut());
        } else if *line == "poke gpu 92b 1" {
            state.borrow_mut().gpu.as_mut().unwrap().zero_fb = true;
        } else if *line == "poke device 0 18 1" {
            other_instance = true;
        } else {
            assert!(!line.starts_with("poke "), "{line}");
        }
    }
    let (mut api, mut objects) = (Api(state.clone()), World(state.clone()));
    let mut locks = World(state.clone());
    let mut memories = World(state.clone());
    let session = Session {
        handle: state.borrow().session,
    };
    let mut devices = std::boxed::Box::new(Devices::new());
    let mut scratch = std::boxed::Box::new(device::Scratch::new());
    let mut space_scratch = std::boxed::Box::new(address_space::Scratch::new());
    let mut created: Vec<Device> = Vec::new();
    // Devices and spaces by their index in the case (the `op` lines name them so).
    let mut all_devices: Vec<Device> = Vec::new();
    let mut spaces: Vec<AddressSpace> = Vec::new();
    let mut destroyed = 0;
    for operation in operations(&lines[1..]) {
        {
            let mut state = state.borrow_mut();
            state.calls = operation.calls.clone();
            state.next = 0;
            state.interface = Interface::ExternalKernel as u32;
            state.evicted = false;
            for note in &operation.notes {
                if note.starts_with("memory ") {
                    memory(note, &mut state);
                } else if let Some(alias) = note.strip_prefix("same ") {
                    let (duplicate, original) = alias.split_once(' ').unwrap();
                    state
                        .aliases
                        .push((hex(duplicate) as u32, hex(original) as u32));
                } else {
                    state.gid_status = hex(note.strip_prefix("gid ").unwrap()) as u32;
                }
            }
        }
        let number = |index: usize| hex(operation.text[index]);
        let (expected_status, expected) =
            operation.ret.split_once(' ').unwrap_or((operation.ret, ""));
        let (result, summary) = match operation.text[0] {
            "device_create" => {
                let uuid: [u8; 16] = bytes(operation.text[1]).try_into().unwrap();
                let info = GpuInfo(sparse(operation.text[3]).try_into().unwrap());
                let result = device::device_create(
                    &mut api,
                    &mut objects,
                    &mut devices,
                    session,
                    &info,
                    &uuid,
                    operation.text[2] == "1",
                    Callbacks {
                        ecc: POINTER,
                        nvlink: POINTER,
                    },
                    &mut scratch,
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                match result {
                    Ok(mut device) => {
                        let summary = device_summary(&device, &devices);
                        if other_instance {
                            device.device_instance = 1;
                        }
                        created.push(device.clone());
                        all_devices.push(device);
                        (NvStatus(0), summary)
                    }
                    Err(result) => (result, String::from("-")),
                }
            }
            "dup_address_space" | "address_space_create" => {
                let device = &all_devices[number(1) as usize];
                let mut info = AddressSpaceInfo([0xa5; address_space::ADDRESS_SPACE_INFO_SIZE]);
                let result = if operation.text[0] == "dup_address_space" {
                    address_space::dup_address_space(
                        &mut api,
                        &mut objects,
                        &devices,
                        device,
                        number(2) as u32,
                        number(3) as u32,
                        &mut info,
                        &mut space_scratch,
                    )
                } else {
                    address_space::address_space_create(
                        &mut api,
                        &mut objects,
                        &devices,
                        device,
                        number(2),
                        number(3),
                        operation.text[4] != "0",
                        &mut info,
                        &mut space_scratch,
                    )
                }
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                let block: String = info.0.iter().map(|byte| format!("{byte:02x}")).collect();
                match result {
                    Ok(space) => {
                        spaces.push(space);
                        (
                            NvStatus(0),
                            format!(
                                "{:x} {:x} {:x} {block}",
                                space.handle, space.va_base, space.va_size
                            ),
                        )
                    }
                    Err(result) => (result, format!("- - - {block}")),
                }
            }
            "address_space_destroy" => {
                address_space::address_space_destroy(
                    &mut api,
                    &all_devices[0],
                    spaces[number(1) as usize],
                )
                .unwrap();
                (NvStatus(0), String::new())
            }
            "set_page_directory" => {
                // The aperture argument is an NvBool: only its low byte counts.
                let result = address_space::set_page_directory(
                    &mut api,
                    &mut objects,
                    &mut locks,
                    &all_devices[0],
                    &spaces[number(1) as usize],
                    number(2),
                    number(3) as u32,
                    operation.text[4].parse::<u64>().unwrap() & 0xff != 0,
                    number(5) as u32,
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                // The second word of the result line is what the fixture's OS layer saw.
                let pages = operation.ret.rsplit(' ').next().unwrap();
                match result {
                    Ok(address) => (NvStatus(0), format!("{address:x} {pages}")),
                    Err(result) => (result, format!("a5a5a5a5a5a5a5a5 {pages}")),
                }
            }
            "get_external_alloc_ptes" => {
                let size = number(5) as usize;
                let mut buffer = vec![0xa5u8; size];
                let request = PteRequest {
                    caching_type: number(6) as u32,
                    mapping_type: number(7) as u32,
                    mapping_page_size: number(8),
                    format_type: number(9) as u32,
                    element_bits: number(10) as u32,
                    compression_type: number(11) as u32,
                };
                let result = external_ptes::get_external_alloc_ptes(
                    &mut objects,
                    &mut memories,
                    &mut locks,
                    &all_devices[0],
                    &spaces[number(1) as usize],
                    number(2) as u32,
                    number(3),
                    number(4),
                    &request,
                    &mut buffer,
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                buffer.extend_from_slice(&[0xa5; 16]);
                let block: String = buffer.iter().map(|byte| format!("{byte:02x}")).collect();
                assert_eq!(
                    state.borrow().evicted,
                    operation.registers != "- -",
                    "{name}: L2 eviction"
                );
                match result {
                    Ok(result) => (
                        NvStatus(0),
                        format!(
                            "{:x} {:x} {:x} {:x} {block}",
                            result.written,
                            result.remaining,
                            result.pte_size,
                            u8::from(result.l2_invalidate_at_unmap)
                        ),
                    ),
                    Err(result) => (
                        result,
                        format!("a5a5a5a5a5a5a5a5 a5a5a5a5a5a5a5a5 a5a5a5a5 a5 {block}"),
                    ),
                }
            }
            "get_channel_resource_ptes" => {
                let size = number(5) as usize;
                let mut buffer = vec![0xa5u8; size];
                let request = PteRequest {
                    caching_type: number(6) as u32,
                    mapping_type: number(7) as u32,
                    mapping_page_size: number(8),
                    ..PteRequest::default()
                };
                let result = channel::get_channel_resource_ptes(
                    &mut objects,
                    &mut memories,
                    &mut locks,
                    &all_devices[0],
                    &spaces[number(1) as usize],
                    number(2),
                    number(3),
                    number(4),
                    &request,
                    &mut buffer,
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                buffer.extend_from_slice(&[0xa5; 16]);
                let block: String = buffer.iter().map(|byte| format!("{byte:02x}")).collect();
                match result {
                    Ok(result) => (
                        NvStatus(0),
                        format!(
                            "{:x} {:x} {:x} {:x} {block}",
                            result.written,
                            result.remaining,
                            result.pte_size,
                            u8::from(result.l2_invalidate_at_unmap)
                        ),
                    ),
                    Err(result) => (
                        result,
                        format!("a5a5a5a5a5a5a5a5 a5a5a5a5a5a5a5a5 a5a5a5a5 a5 {block}"),
                    ),
                }
            }
            "release_channel" => {
                let count = number(2) as u32;
                let mut resources = [0u64; channel::MAX_RESOURCES];
                for (index, slot) in resources.iter_mut().take(count as usize).enumerate() {
                    *slot = 0x6100 + index as u64;
                }
                let held = state.borrow().memories.len();
                let locked = operation.calls.iter().any(|line| line.ends_with("0 real"));
                channel::release_channel(
                    &mut api,
                    &mut memories,
                    &mut locks,
                    &all_devices[0],
                    RetainedChannel {
                        tsg_duplicate: number(3) as u32,
                        context_share_duplicate: number(4) as u32,
                        retainer: number(5) as u32,
                        resources,
                        resource_count: count,
                    },
                )
                .unwrap();
                // With the locks every shadow descriptor is dropped; without, none. The
                // case's remaining fixture descriptors (same names) are dropped here.
                let mut state = state.borrow_mut();
                if locked {
                    assert_eq!(state.memories.len() + count as usize, held);
                } else {
                    assert_eq!(state.memories.len(), held);
                    state
                        .memories
                        .retain(|memory| memory.handle & 0xff00 != 0x6100);
                }
                (NvStatus(0), String::new())
            }
            "dup_memory" => {
                let mut info = MemoryInfo([0xa5; external_ptes::MEMORY_INFO_SIZE]);
                let result = external_ptes::dup_memory(
                    &mut api,
                    &mut objects,
                    &mut memories,
                    &mut locks,
                    &all_devices[0],
                    number(2) as u32,
                    number(3) as u32,
                    (operation.text[4] == "1").then_some(&mut info),
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                let block: String = info.0.iter().map(|byte| format!("{byte:02x}")).collect();
                match result {
                    Ok(handle) => (NvStatus(0), format!("{handle:x} {block}")),
                    Err(result) => (result, format!("a5a5a5a5 {block}")),
                }
            }
            "free_duped_handle" => {
                let result = external_ptes::free_duped_handle(
                    &mut api,
                    &mut objects,
                    &mut memories,
                    &mut locks,
                    &all_devices[0],
                    number(2) as u32,
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                (result, String::new())
            }
            "unset_page_directory" => {
                let result = address_space::unset_page_directory(
                    &mut api,
                    &mut objects,
                    &mut locks,
                    &all_devices[0],
                    &spaces[number(1) as usize],
                )
                .unwrap_or_else(|unavailable| panic!("{name}: {unavailable:?}"));
                (
                    result,
                    String::from(operation.ret.rsplit(' ').next().unwrap()),
                )
            }
            "device_destroy" => {
                // The record destroys in the order the harness chose; the cases that
                // destroy out of order say so in their name.
                let index = match name {
                    "device-twice-10" if destroyed == 0 => 1,
                    "device-twice-10" => 0,
                    _ => 0,
                };
                let device = created.remove(index.min(created.len() - 1));
                destroyed += 1;
                let result =
                    device::device_destroy(&mut api, &mut objects, &mut devices, device).unwrap();
                (result, String::new())
            }
            other => panic!("unknown operation {other}"),
        };
        let state = state.borrow();
        assert_eq!(
            state.next,
            state.calls.len(),
            "{name}: RM API requests of {}",
            operation.text[0]
        );
        assert_eq!(
            u64::from(result.0),
            hex(expected_status),
            "{name}: status of {}",
            operation.text[0]
        );
        assert_eq!(summary, expected, "{name}: result of {}", operation.text[0]);
        counts.operations += 1;
        counts.calls += state.next;
    }
    if created.is_empty() {
        assert_eq!(*devices, Devices::new(), "{name}: session device tree");
    }
    assert!(!state.borrow().locked, "{name}: lock set left held");
}

#[test]
#[ignore = "needs NV_RS_UVM_GPU_OPS2_ORACLE (target/uvm/original-gpu-ops2.txt)"]
fn original_gpu_ops2_record_is_reproduced() {
    let path = std::env::var("NV_RS_UVM_GPU_OPS2_ORACLE").unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
    let mut counts = Counts::default();
    let mut index = 0;
    while index < lines.len() {
        let name = lines[index].strip_prefix("case ").unwrap();
        let end = lines[index + 1..]
            .iter()
            .position(|line| line.starts_with("case "))
            .map_or(lines.len(), |offset| index + 1 + offset);
        let body = &lines[index + 1..end];
        index = end;
        if ["device-", "as-", "mem-", "chan-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            run_case(name, body, &mut counts);
        } else {
            panic!("unknown case {name}");
        }
        counts.cases += 1;
    }
    assert!(counts.cases >= 200);
    std::println!(
        "{} cases, {} operations, {} RM API requests",
        counts.cases,
        counts.operations,
        counts.calls
    );
}
