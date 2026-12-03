//! The control node and the per-GPU device nodes: every escape with a body, on buffers the
//! OS adapter has copied.
//!
//! The adapter's sequence per ioctl is: copy the escape block in; [`ControlNode::prepare`];
//! copy the parameter block in if asked; [`ControlNode::execute`]; perform the user writes;
//! copy the parameter block and the escape block back. Like `nvidia_ioctl`, the ioctl result
//! is `-EINVAL` when the dispatcher refuses the request and 0 otherwise, with the NV status
//! inside the escape block; the block is copied back in both cases.
use crate::gpu_nice::GpuNiceTable;
use crate::inventory;
use crate::mmu::ramin::Aperture;
use crate::resources;
use crate::rmapi::cache::{self, ControlCache, SYSTEM_INSTANCE};
use crate::rmapi::channel::{self, Engine, NoEngine};
use crate::rmapi::client::{self, AttachedGpu, ProbedGpu, SystemView, UserWrites};
use crate::rmapi::control_table::ControlMethod;
use crate::rmapi::escape::{self, Route};
use crate::rmapi::event;
use crate::rmapi::gpu::{Bound, CeState, GpuClasses, Kind};
use crate::rmapi::memory::{self, Backing, MappingContext, NoOs, OsMemory};
use crate::rmapi::providers::class_db::{self, DisplayFuse};
use crate::rmapi::providers::kernel_ce::{self, CeMapping};
use crate::rmapi::server::{self, Alloc, Caller, Control, ControlPlan, NoObjects, Server};
use crate::rmapi::slab::{DefaultAlloc, RmAlloc, Slab};
use crate::rmapi::status;
use crate::rmapi::system::{self, GpuTable, EINVAL};
use nv_rs_abi::NvStatus;

/// Result for an escape that the dispatcher accepts but that has no body in this slice.
pub const EOPNOTSUPP: i32 = -95;
/// Largest parameter block the adapter is asked to copy. Every command with a table entry
/// needs its exact size (e.g., `0x2080a0a4` `PERF_VPSTATES_GET_INFO` is 67,396 bytes);
/// the bound only limits commands that have none, where the original would allocate what
/// the caller asked for.
pub const MAX_PARAMS: usize = 0x2_0000;

/// BAR0 registers the kernel adapter reads, read-only, at the first open of a GV100's
/// device node, in this order: the two words of the original's attach-time display fuse
/// query (`class_db::REGISTERS`), the PCE-LCE words of the copy-engine class update
/// (`kernel_ce::REGISTERS`), the nine GV100 GPC/TPC floorsweeping registers
/// (`0x22430`, `0x22434`, `0x21c1c`, `0x21c38..=0x21c4c`), the FBPA ECC control register
/// (`0x9a050c`), the six GV100 NVLink DLPL `NV_PNVL_LINK_STATE` registers
/// (`0xa10000 + 0x8000 * i`, `i = 0..6`), and the thermal sensor `NV_THERM_I2CS_SENSOR_00`
/// (`0x20400`).
pub const ATTACH_REGISTERS: [u32; 30] = [
    class_db::REGISTERS[0],
    class_db::REGISTERS[1],
    kernel_ce::REGISTERS[0],
    kernel_ce::REGISTERS[1],
    kernel_ce::REGISTERS[2],
    kernel_ce::REGISTERS[3],
    kernel_ce::REGISTERS[4],
    kernel_ce::REGISTERS[5],
    kernel_ce::REGISTERS[6],
    kernel_ce::REGISTERS[7],
    kernel_ce::REGISTERS[8],
    kernel_ce::REGISTERS[9],
    kernel_ce::REGISTERS[10],
    0x22430,
    0x22434,
    0x21c1c,
    0x21c38,
    0x21c3c,
    0x21c40,
    0x21c44,
    0x21c48,
    0x21c4c,
    0x9a_050c,
    0xa1_0000,
    0xa1_8000,
    0xa2_0000,
    0xa2_8000,
    0xa3_0000,
    0xa3_8000,
    0x2_0400,
];

/// One ioctl: who issued it, the escape number and the kind of node it arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub caller: Caller,
    pub escape: u32,
    pub control_node: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The request is complete; return this value after copying the escape block back.
    Finish(i32),
    /// Copy `len` bytes at user address `address` (nothing when `len` is 0), then execute.
    Copy { address: u64, len: usize },
}

/// What `NV_ESC_REGISTER_FD` needs to know about a file of one of the nodes
/// (`nv_file_private_t` +0x58 and +0x68 in the original).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileRole {
    /// A control file has been registered on this file.
    pub registered: bool,
    /// The file is the target of an fd-carrying control (type 1 of +0x68). No such control
    /// has a body yet, so the adapter always passes false.
    pub referenced: bool,
}

/// `NV_ESC_REGISTER_FD` (4 bytes: a descriptor of a control file), the 0xc9 branch of
/// `_nv000800rm`. `target` is the control file the descriptor names, `None` when it names
/// anything else; `same_file` says that it is the calling file itself. On OK the adapter
/// records the association and keeps a reference to the control file until release.
pub fn register_fd(caller: &FileRole, target: Option<&FileRole>, same_file: bool) -> NvStatus {
    if caller.registered {
        return status::INVALID_STATE;
    }
    match target {
        Some(target) if !same_file && !target.registered => {
            if caller.referenced {
                status::IN_USE
            } else {
                status::OK
            }
        }
        _ => status::INVALID_ARGUMENT,
    }
}

/// The client controls see no GPU through this view; it stands in where the request is
/// for a GPU-bound object and the server reads no system state.
struct NoSystem;
impl SystemView for NoSystem {
    fn probed(&self, _: usize) -> Option<ProbedGpu> {
        None
    }
    fn attached(&self, _: usize) -> Option<AttachedGpu> {
        None
    }
    fn imex_channel_count(&self) -> u32 {
        0
    }
}

const CMD_OS_UNIX_EXPORT_OBJECT_TO_FD: u32 = 0x0000_3d05;
const CMD_OS_UNIX_IMPORT_OBJECT_FROM_FD: u32 = 0x0000_3d06;
const CMD_OS_UNIX_GET_EXPORT_OBJECT_INFO: u32 = 0x0000_3d08;
const CMD_OS_UNIX_CREATE_EXPORT_OBJECT_FD: u32 = 0x0000_3d0a;
const CMD_OS_UNIX_EXPORT_OBJECTS_TO_FD: u32 = 0x0000_3d0b;
const CMD_OS_UNIX_IMPORT_OBJECTS_FROM_FD: u32 = 0x0000_3d0c;

#[derive(Clone, Copy)]
struct ExportFd {
    owner: u64,
    device_instance: u32,
    gpu_instance_id: u32,
    max_objects: u16,
    metadata: [u8; 64],
}

#[derive(Clone, Copy)]
struct ExportedObject {
    fd_owner: u64,
    index: u16,
    class: u32,
    internal_class: u32,
    high_priority: bool,
    entry: crate::rmapi::gpu::Entry,
    mem: Option<memory::Object>,
}

struct ExportFdTable<A: RmAlloc = DefaultAlloc> {
    attached_owners: Slab<u64, 0, A>,
    fds: Slab<ExportFd, 0, A>,
    slots: Slab<ExportedObject, 0, A>,
}

impl<A: RmAlloc> ExportFdTable<A> {
    const fn new() -> Self {
        Self {
            attached_owners: Slab::new(),
            fds: Slab::new(),
            slots: Slab::new(),
        }
    }

    fn find_fd(&self, owner: u64) -> Option<usize> {
        self.fds
            .iter()
            .position(|e| e.is_some_and(|f| f.owner == owner))
    }

    fn find_slot(&self, fd_owner: u64, index: u16) -> Option<usize> {
        self.slots
            .iter()
            .position(|e| e.is_some_and(|s| s.fd_owner == fd_owner && s.index == index))
    }

    fn purge_owner(&mut self, owner: u64) {
        for slot in self.attached_owners.iter_mut() {
            if *slot == Some(owner) {
                *slot = None;
            }
        }
        for fd in self.fds.iter_mut() {
            if fd.is_some_and(|f| f.owner == owner) {
                *fd = None;
            }
        }
        for obj in self.slots.iter_mut() {
            if obj.is_some_and(|s| s.fd_owner == owner) {
                *obj = None;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct NegotiatedVersion {
    owner: u64,
    len: u8,
    version: [u8; 64],
}

pub struct ControlNode<const C: usize, const R: usize, A: RmAlloc = DefaultAlloc> {
    pub server: Server<C, R, A>,
    pub gpus: GpuTable,
    /// State of the GPU-bound objects (every one of them is a resource of `server`).
    pub classes: GpuClasses<R, A>,
    /// The control cache (`rmapi::cache`).
    pub cache: ControlCache,
    /// `numa_memblock_size` of the control device (`NV_ESC_SYS_PARAMS`).
    memblock_size: u64,
    /// POSIX FD export/import state (`NV_ESC_ATTACH_GPUS_TO_FD`, `0x3d05..0x3d0c`).
    exports: ExportFdTable<A>,
    /// Per-file (`owner`) negotiated driver version from `NV_ESC_CHECK_VERSION_STR` (`0xd2`).
    negotiated_versions: Slab<NegotiatedVersion, 0, A>,
    /// Optional isolated policy store for unit tests.
    #[cfg(test)]
    test_version_store: Option<client::VersionStore>,
    /// Per-PID / per-TSG GPU nice & desktop priority state.
    pub gpu_nice: GpuNiceTable,
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    crate::le::u32(bytes, offset)
}
fn quad(bytes: &[u8], offset: usize) -> u64 {
    crate::le::u64(bytes, offset)
}
fn set_word(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn set_quad(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// Offset of the NV status in the escape block, by escape and block size.
pub fn status_offset(escape: u32, size: usize) -> Option<usize> {
    match (escape, size) {
        (escape::RM_ALLOC_MEMORY, 0x38) => Some(40),
        (escape::RM_ALLOC_OBJECT, 0x14) => Some(0x10),
        (escape::RM_FREE, 0x10) => Some(12),
        (escape::RM_CONTROL, 0x20) => Some(28),
        (escape::RM_ALLOC, 0x20) => Some(28),
        (escape::RM_ALLOC, 0x30) => Some(40),
        (escape::RM_CONFIG_GET, 0x14) => Some(0x10),
        (escape::RM_CONFIG_SET, 0x18) => Some(0x14),
        (escape::RM_DUP_OBJECT, 0x1c) => Some(24),
        (escape::RM_SHARE, 0x18) => Some(20),
        (escape::RM_CONFIG_GET_EX, 0x20) => Some(0x18),
        (escape::RM_CONFIG_SET_EX, 0x20) => Some(0x18),
        (escape::RM_I2C_ACCESS, 0x20) => Some(0x18),
        (escape::RM_IDLE_CHANNELS, 0x38) => Some(0x30),
        (escape::RM_VID_HEAP_CONTROL, 0xb8) => Some(0x14),
        (escape::RM_ACCESS_REGISTRY, 0x48) => Some(0x40),
        (escape::RM_MAP_MEMORY, 0x38) => Some(40),
        (escape::RM_UNMAP_MEMORY, 0x20) => Some(24),
        (escape::RM_GET_EVENT_DATA, 0x10) => Some(0x0c),
        (escape::RM_ALLOC_CONTEXT_DMA2, 0x38) => Some(0x30),
        (0x57, 0x40) => Some(0x38),
        (0x58, 0x30) => Some(0x28),
        (escape::RM_BIND_CONTEXT_DMA, 0x10) => Some(0x0c),
        (escape::RM_UPDATE_DEVICE_MAPPING_INFO, 0x28) => Some(32),
        (escape::LOCKLESS_DIAGNOSTIC, 0x3c34) => Some(0x04),
        (escape::STATUS_CODE, 0xc) => Some(8),
        _ => None,
    }
}

/// The nested user buffers of a control: `len` bytes to copy in from `input` before the
/// request runs and to copy out to `output` after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nested {
    pub input: u64,
    pub output: u64,
    pub len: usize,
}

/// Most channel handles one 0x80170d request may carry (the original bounds the nested
/// copy by its parameter-size limit; the bound here only limits the adapter's buffer).
pub const CHANNEL_LIST_MAX: u32 = 0x1000;

fn control_request(top: &[u8]) -> Control {
    Control {
        client: word(top, 0),
        object: word(top, 4),
        cmd: word(top, 8),
        flags: word(top, 12),
        params_size: word(top, 24),
        pointer_nonnull: quad(top, 16) != 0,
    }
}

impl<const C: usize, const R: usize, A: RmAlloc> Default for ControlNode<C, R, A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const C: usize, const R: usize, A: RmAlloc> ControlNode<C, R, A> {
    pub const fn new() -> Self {
        Self {
            server: Server::new(),
            gpus: GpuTable::new(),
            classes: GpuClasses::new(),
            cache: ControlCache::new(),
            memblock_size: 0,
            exports: ExportFdTable::new(),
            negotiated_versions: Slab::new(),
            #[cfg(test)]
            test_version_store: None,
            gpu_nice: GpuNiceTable::new(),
        }
    }

    /// Resolves the target `gpu_id` for a GPU-scoped RM escape (`0x29`/`0x2a`/`0x2b`/`0x34`/`0x57`)
    /// so mixed Pre-GSP (e.g. GV100) + GSP-RM (e.g. Blackwell) hosts only forward escapes
    /// belonging to a GPU with an active GSP-RM session (#127).
    pub fn escape_target_gpu_id(&self, escape: u32, top: &[u8], params: &[u8]) -> Option<u32> {
        if top.len() < 12 {
            return None;
        }
        let client = word(top, 0);
        let known_gpu = |gid: u32| (gid != 0).then_some(gid);
        match escape {
            // NV_ESC_RM_ALLOC (0x2b): [0]=hRoot, [4]=hParent, [8]=hObjectNew, [12]=hClass.
            0x2b if top.len() >= 16 => {
                let parent = word(top, 4);
                let class = word(top, 12);
                if class == 0x80 && params.len() >= 4 {
                    let instance = word(params, 0);
                    return self
                        .gpus
                        .gpu_id_of_instance(instance)
                        .or_else(|| self.gpus.gpu_id_of_minor(instance));
                }
                self.classes
                    .find(client, parent)
                    .and_then(|e| known_gpu(e.gpu_id))
            }
            // NV_ESC_RM_FREE (0x29): [0]=hRoot, [4]=hParent, [8]=hObjectOld.
            0x29 => {
                let obj = word(top, 8);
                let parent = word(top, 4);
                self.classes
                    .find(client, obj)
                    .or_else(|| self.classes.find(client, parent))
                    .and_then(|e| known_gpu(e.gpu_id))
            }
            // NV_ESC_RM_CONTROL (0x2a): [0]=hClient, [4]=hObject.
            0x2a => {
                let obj = word(top, 4);
                self.classes
                    .find(client, obj)
                    .and_then(|e| known_gpu(e.gpu_id))
            }
            // NV_ESC_RM_DUP_OBJECT (0x34): [0]=hClient, [4]=hParent, [12]=hClientSrc, [16]=hObjectSrc.
            0x34 if top.len() >= 20 => {
                let parent = word(top, 4);
                let src_client = word(top, 12);
                let src_obj = word(top, 16);
                self.classes
                    .find(client, parent)
                    .or_else(|| self.classes.find(src_client, src_obj))
                    .and_then(|e| known_gpu(e.gpu_id))
            }
            // NV_ESC_RM_MAP_MEMORY_DMA (0x57): [0]=hClient, [4]=hDevice.
            0x57 => {
                let dev = word(top, 4);
                self.classes
                    .find(client, dev)
                    .and_then(|e| known_gpu(e.gpu_id))
            }
            _ => None,
        }
    }

    /// Whether an escape that `escape_target_gpu_id` routes to a GSP-RM session may be
    /// forwarded for `caller`. The forwarding path sends the caller's handles to GSP-RM
    /// as-is and skips `execute_full`, so the client checks that `execute_full` makes come
    /// first: the caller must own `hClient` (word 0), and for `NV_ESC_RM_DUP_OBJECT` the
    /// source client must pass the share policy of `Server::dup_resource`. A refused escape
    /// goes through `execute_full`, which returns the status for it.
    pub fn gsp_forward_allowed(&self, caller: &Caller, escape: u32, top: &[u8]) -> bool {
        if top.len() < 4 || !self.server.client_owned_by(word(top, 0), caller) {
            return false;
        }
        match escape {
            0x34 => {
                top.len() >= 20
                    && self
                        .server
                        .may_dup_from(caller, word(top, 12), word(top, 16))
            }
            _ => true,
        }
    }

    #[cfg(test)]
    #[inline]
    fn version_store(&self) -> &client::VersionStore {
        if let Some(ref store) = self.test_version_store {
            return store;
        }
        client::global_version_store()
    }

    /// Configures an isolated [`client::VersionStore`] on this node for unit tests.
    #[cfg(test)]
    pub fn configure_version_for_test(&mut self, strict: bool, auto_mode: bool, fallback: &[u8]) {
        let store = client::VersionStore::new();
        store.set_strict_check(strict);
        store.set_auto_mode(auto_mode);
        store.set_override(fallback);
        self.test_version_store = Some(store);
    }

    #[cfg(test)]
    pub fn active_version_for_test(&self, out: &mut [u8; 64]) -> usize {
        self.version_store().copy_version(out)
    }

    fn copy_negotiated_version(&self, owner: u64, out: &mut [u8; 64]) -> usize {
        for entry in self.negotiated_versions.iter().flatten() {
            if entry.owner == owner {
                let len = usize::from(entry.len).min(63);
                let mut i = 0usize;
                while i < len {
                    out[i] = core::hint::black_box(entry.version[i]);
                    i += 1;
                }
                out[len] = 0;
                return len;
            }
        }
        0
    }

    #[inline(never)]
    fn set_negotiated_version_in(
        slots: &mut Slab<NegotiatedVersion, 0, A>,
        owner: u64,
        version: &[u8],
    ) -> bool {
        let len = version.len().min(63);
        if len == 0 {
            return false;
        }
        for entry in slots.iter_mut().flatten() {
            if entry.owner == owner {
                entry.len = len as u8;
                let mut i = 0usize;
                while i < len {
                    entry.version[i] = core::hint::black_box(version[i]);
                    i += 1;
                }
                entry.version[len] = 0;
                return true;
            }
        }
        if let Some(slot) = slots.ensure_slot() {
            let mut entry = NegotiatedVersion {
                owner,
                len: len as u8,
                version: [0; 64],
            };
            let mut i = 0usize;
            while i < len {
                entry.version[i] = core::hint::black_box(version[i]);
                i += 1;
            }
            *slot = Some(entry);
            true
        } else {
            false
        }
    }

    /// Executes `NV_ESC_CHECK_VERSION_STR` (`0xd2`) for file `owner`.
    pub fn check_version_str(&mut self, owner: u64, bytes: &mut [u8]) -> i32 {
        let mut cur_buf = [0u8; 64];
        let cur_len = self.copy_negotiated_version(owner, &mut cur_buf);
        let cur_slice = (cur_len > 0).then_some(&cur_buf[..cur_len]);
        #[cfg(test)]
        let store = self
            .test_version_store
            .as_ref()
            .unwrap_or_else(|| client::global_version_store());
        #[cfg(not(test))]
        let store = client::global_version_store();
        let slots = &mut self.negotiated_versions;
        store.perform_version_check(bytes, cur_slice, |negotiated| {
            Self::set_negotiated_version_in(slots, owner, negotiated)
        })
    }

    /// The cache key of a request the cache may answer or keep: the command is cacheable
    /// in the current mode and the request passed what `_nv015942rm` checks before the
    /// lookup (not a NULL command, `flags & 3` clear, an existing client, the table's size
    /// and a pointer). `None` in the key means the object has no GPU attribute.
    fn cache_request(
        &self,
        caller: &Caller,
        request: &Control,
    ) -> Option<(&'static ControlMethod, Option<u8>)> {
        if request.cmd & 0x3fff == 0
            || request.flags & 3 != 0
            || request.cmd == client::CMD_BUILD_VERSION
            || self.server.client_owner(request.client) != Some(caller.owner)
        {
            return None;
        }
        let method = server::control_info(request.cmd)?;
        if !cache::cacheable(method, self.cache.mode)
            || request.params_size != method.param_size
            || !request.pointer_nonnull
        {
            return None;
        }
        let key = if request.cmd >> 16 == 0 {
            Some(SYSTEM_INSTANCE)
        } else {
            self.classes.cache_instance(request.client, request.object)
        };
        Some((method, key))
    }

    /// What has to be copied before [`Self::execute`]. Only a control request that ends
    /// before its parameter copy changes `top` (its status field).
    pub fn prepare(&self, call: &Call, top: &mut [u8]) -> Step {
        let Call {
            caller,
            escape,
            control_node,
        } = *call;
        let none = Step::Copy { address: 0, len: 0 };
        if matches!(
            escape,
            system::ESC_CARD_INFO
                | system::ESC_ATTACH_GPUS_TO_FD
                | system::ESC_SYS_PARAMS
                | system::ESC_CHECK_VERSION_STR
                | system::ESC_NUMA_INFO
                | system::ESC_WAIT_OPEN_COMPLETE
        ) {
            return none;
        }
        let class = if escape == escape::RM_ALLOC && top.len() >= 16 {
            word(top, 12)
        } else {
            0
        };
        let Route::Accept { class, .. } = escape::route(escape, top.len(), control_node, class)
        else {
            return none;
        };
        match escape {
            escape::RM_ALLOC => {
                let address = quad(top, 16);
                match resources::parameter_size(class, address != 0) {
                    Ok(len) => Step::Copy {
                        address,
                        len: len as usize,
                    },
                    Err(source) => {
                        crate::note::dropped("src/nvidia/src/rmapi/node.rs:359", source);
                        none
                    }
                }
            }
            escape::RM_CONTROL
                if self
                    .cache_request(&caller, &control_request(top))
                    .is_some_and(|(method, key)| {
                        method.param_size as usize <= MAX_PARAMS
                            && key.is_some_and(|key| self.cache.may_hit(key, method, caller.admin))
                    }) =>
            {
                // A stored reply may answer: the block is needed whatever the normal
                // path would say. (The original does not read the user block of a
                // CACHEABLE command at all; here it is copied and overwritten.)
                Step::Copy {
                    address: quad(top, 16),
                    len: word(top, 24) as usize,
                }
            }
            escape::RM_CONTROL => match self.server.control_plan(&caller, &control_request(top)) {
                ControlPlan::Done(status) => {
                    set_word(top, 28, status.0);
                    Step::Finish(0)
                }
                ControlPlan::Copy(len) if len > MAX_PARAMS => {
                    set_word(top, 28, status::INVALID_ARGUMENT.0);
                    Step::Finish(0)
                }
                ControlPlan::Copy(len) => Step::Copy {
                    address: quad(top, 16),
                    len,
                },
            },
            _ => none,
        }
    }

    /// The parameter copy the adapter was asked for faulted: the request ends with
    /// INVALID_ADDRESS in its status field (reads) or keeps an earlier error (writes).
    pub fn copy_fault(escape: u32, top: &mut [u8], output: bool) -> i32 {
        let Some(offset) = status_offset(escape, top.len()) else {
            return EINVAL;
        };
        if !output || word(top, offset) == 0 {
            set_word(top, offset, status::INVALID_ADDRESS.0);
        }
        0
    }

    /// The nested buffers of a control request, when the command has some: 0x80170d
    /// `NV0080_CTRL_CMD_FIFO_GET_CHANNELLIST` carries `numChannels` handles at
    /// `pChannelHandleList` and receives as many channel ids at `pChannelList`
    /// (`embedded_param_copy.c`). The adapter copies `len` bytes in, passes them to
    /// [`Self::execute_full`] and copies them out when the status is OK.
    pub fn nested_plan(top: &[u8], params: &[u8]) -> Option<Nested> {
        if top.len() != 0x20 {
            return None;
        }
        let cmd = word(top, 8);
        if cmd == channel::CMD_CHANNEL_LIST && params.len() == 24 {
            let count = word(params, 0);
            return (count != 0 && count <= CHANNEL_LIST_MAX).then(|| Nested {
                input: quad(params, 8),
                output: quad(params, 16),
                len: 4 * count as usize,
            });
        }
        if cmd == crate::rmapi::gpu::CMD_GR_INFO && params.len() == 32 {
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 0x3a && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == crate::rmapi::gpu::CMD_BUS_INFO && params.len() == 16 {
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 0x34 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == 0x80_1104 && params.len() == 16 {
            // NV0080_CTRL_CMD_GR_GET_INFO: { u32 grInfoListSize; u32 pad; NvP64 grInfoList; }
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 0x3a && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == 0x80_1102 && params.len() == 16 {
            // NV0080_CTRL_CMD_GR_GET_CAPS: { u32 capsTblSize; u32 pad; NvP64 capsTbl; }
            let len = word(params, 0);
            let ptr = quad(params, 8);
            return (len != 0 && len <= 23 && ptr != 0).then_some(Nested {
                input: ptr,
                output: ptr,
                len: len as usize,
            });
        }
        if cmd == 0x80_1301 && params.len() == 16 {
            // NV0080_CTRL_CMD_FB_GET_CAPS: { u32 capsTblSize; u32 pad; NvP64 capsTbl; }
            let len = word(params, 0);
            let ptr = quad(params, 8);
            return (len != 0 && len <= 3 && ptr != 0).then_some(Nested {
                input: ptr,
                output: ptr,
                len: len as usize,
            });
        }
        if cmd == 0x80_1701 && params.len() == 16 {
            // NV0080_CTRL_CMD_FIFO_GET_CAPS: { u32 capsTblSize; u32 pad; NvP64 capsTbl; }
            let len = word(params, 0);
            let ptr = quad(params, 8);
            return (len != 0 && len <= 2 && ptr != 0).then_some(Nested {
                input: ptr,
                output: ptr,
                len: len as usize,
            });
        }
        if cmd == 0x2080_1301 && params.len() == 16 {
            // NV2080_CTRL_CMD_FB_GET_INFO: { u32 fbInfoListSize; u32 pad; NvP64 fbInfoList; }
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 128 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == 0x2080_0101 && params.len() == 16 {
            // NV2080_CTRL_CMD_GPU_GET_INFO: { u32 gpuInfoListSize; u32 pad; NvP64 gpuInfoList; }
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 0x46 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == 0x2080_0123 && params.len() == 16 {
            // NV2080_CTRL_CMD_GPU_GET_ENGINES: { u32 engineCount; u32 pad; NvP64 engineList; }
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 0x54 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 4 * count as usize,
            });
        }
        if cmd == 0x2080_0124 && params.len() == 16 {
            // NV2080_CTRL_CMD_GPU_GET_ENGINE_CLASSLIST: { u32 engineType; u32 numClasses; NvP64 classList; }
            let count = word(params, 4);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 200 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 4 * count as usize,
            });
        }
        if cmd == crate::rmapi::gpu::CMD_BIOS_INFO && params.len() == 16 {
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 32 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == memory::CMD_MEM_SURFACE_INFO && params.len() == 16 {
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 64 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 8 * count as usize,
            });
        }
        if cmd == 0x80_0201 && params.len() == 16 {
            let count = word(params, 0);
            let list_ptr = quad(params, 8);
            return (count != 0 && count <= 200 && list_ptr != 0).then(|| Nested {
                input: list_ptr,
                output: list_ptr,
                len: 4 * count as usize,
            });
        }
        if cmd == 0x80_1b01 && params.len() == 16 {
            let len = word(params, 0);
            let ptr = quad(params, 8);
            return (len != 0 && len <= 64 && ptr != 0).then_some(Nested {
                input: ptr,
                output: ptr,
                len: len as usize,
            });
        }
        // 0x0080_1c01 NV0080_CTRL_CMD_NVDEC_GET_CAPS (`_nv012973rm`, 24 B):
        // { u32 capsTblSize @ 0, u32 pad @ 4, NvP64 capsTbl @ 8, u32 instanceId @ 16 }.
        if cmd == 0x80_1c01 && params.len() == 24 {
            let len = word(params, 0);
            let ptr = quad(params, 8);
            return (len == 8 && ptr != 0).then_some(Nested {
                input: ptr,
                output: ptr,
                len: len as usize,
            });
        }
        None
    }

    /// Drops a placeholder handle that `server.alloc` inserted before a downstream
    /// GSP-RM mirror allocation failed, so retries with the same handle do not hit `IN_USE`.
    /// Uses the caller's real `OsMemory` so any unreferenced `System` backing pages and
    /// kernel mappings are freed cleanly rather than leaked.
    pub fn drop_failed_alloc(
        &mut self,
        os: &mut dyn OsMemory,
        owner: u64,
        client: u32,
        object: u32,
    ) {
        let caller = Caller {
            owner,
            admin: true,
            gpu_access: !0u32,
            pid: 0,
            pinned: false,
        };
        let mut engine = NoEngine;
        let mut bound = Bound {
            classes: &mut self.classes,
            gpus: &mut self.gpus,
            os,
            engine: &mut engine,
            nested: &mut [],
        };
        let _ = self.server.free(&caller, client, object, &mut bound);
    }

    /// Runs the escape without an operating-system side for memory objects: system
    /// memory and user pages are unavailable.
    pub fn execute(
        &mut self,
        call: &Call,
        top: &mut [u8],
        params: &mut [u8],
        writes: &mut UserWrites,
    ) -> i32 {
        self.execute_with(&mut NoOs, call, top, params, writes)
    }

    /// `NV_ESC_RM_DUP_OBJECT` (`_nv000655rm`, NVOS55_PARAMETERS): duplicates a resource
    /// (including `Kind::Memory` VRAM/sysmem objects for CUDA IPC) into another client.
    fn dup_object(&mut self, caller: &Caller, top: &mut [u8]) -> NvStatus {
        let dst_client = word(top, 0);
        let dst_parent = word(top, 4);
        let mut dst_handle = word(top, 8);
        let src_client = word(top, 12);
        let src_handle = word(top, 16);
        let Some(src_entry) = self.classes.find(src_client, src_handle) else {
            return status::OBJECT_NOT_FOUND;
        };
        let src_mem = if src_entry.kind == Kind::Memory {
            self.classes.memory.find(src_client, src_handle)
        } else {
            None
        };
        if !self.classes.has_entry_room()
            || (src_mem.is_some() && !self.classes.memory.has_room())
            || (src_entry.kind == Kind::VaSpace && !self.classes.has_space_room())
        {
            return status::INSUFFICIENT_RESOURCES;
        }
        let obj = match self.server.dup_resource(
            caller,
            dst_client,
            dst_parent,
            &mut dst_handle,
            src_client,
            src_handle,
        ) {
            Ok(obj) => obj,
            Err(st) => return st,
        };
        let mut inserted_mem = false;
        if let Some(mut mem) = src_mem {
            mem.client = obj.client;
            mem.handle = obj.handle;
            mem.duped = true;
            if self.classes.memory.insert(mem).is_err() {
                self.server.remove_resource(obj.client, obj.handle);
                return status::INSUFFICIENT_RESOURCES;
            }
            inserted_mem = true;
        }
        let mut inserted_space = false;
        if src_entry.kind == Kind::VaSpace {
            if !self
                .classes
                .dup_space(src_client, src_handle, obj.client, obj.handle)
            {
                if inserted_mem {
                    let _ = self.classes.memory.remove(obj.client, obj.handle);
                }
                self.server.remove_resource(obj.client, obj.handle);
                return status::INSUFFICIENT_RESOURCES;
            }
            inserted_space = true;
        }
        let mut dup_entry = src_entry;
        dup_entry.client = obj.client;
        dup_entry.handle = obj.handle;
        dup_entry.parent = obj.parent;
        if self.classes.insert_entry(dup_entry).is_err() {
            if inserted_space {
                self.classes.remove_space(obj.client, obj.handle);
            }
            if inserted_mem {
                let _ = self.classes.memory.remove(obj.client, obj.handle);
            }
            self.server.remove_resource(obj.client, obj.handle);
            return status::INSUFFICIENT_RESOURCES;
        }
        set_word(top, 8, dst_handle);
        status::OK
    }

    /// `NV_ESC_RM_SHARE` (`_nv000663rm`, NVOS57_PARAMETERS): records/validates share policy.
    fn share_object(&mut self, caller: &Caller, top: &[u8]) -> NvStatus {
        let client = word(top, 0);
        let handle = word(top, 4);
        // RS_SHARE_POLICY at offset +8: target (u32 @ +8), accessMask (u32 @ +12),
        // type (u16 @ +16), action (u16 @ +18).
        let target = word(top, 8);
        let type_action = word(top, 16);
        let share_type = (type_action & 0xffff) as u16;
        let action = (type_action >> 16) as u16;
        self.server
            .share_resource(caller, client, handle, target, share_type, action)
    }

    /// `NV_ESC_RM_MAP_MEMORY` (NVOS33 and a descriptor): `_nv000661rm`, then
    /// `rm_create_mmap_context` `_nv054155rm`. The reply holds the address and the flags.
    fn map_memory(&mut self, os: &mut dyn OsMemory, caller: &Caller, top: &mut [u8]) -> NvStatus {
        let (client, device, handle) = (word(top, 0), word(top, 4), word(top, 8));
        let (mut offset, mut length) = (quad(top, 16), quad(top, 24));
        let descriptor = word(top, 48) as i32;
        let sent = word(top, 44);
        // The dispatcher forces the caching type to the default before the call.
        set_word(top, 44, memory::map_flags_sent(sent));
        if self.server.client_owner(client) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        let Some(target) = self.classes.find(client, handle) else {
            return status::OBJECT_NOT_FOUND;
        };
        // The device handle names a device or a subdevice of the client.
        if device == client {
            return status::INVALID_OBJECT_PARENT;
        }
        let Some(parent) = self.classes.find(client, device) else {
            return status::OBJECT_NOT_FOUND;
        };
        if !matches!(parent.kind, Kind::Device | Kind::Subdevice) {
            return status::INVALID_OBJECT_PARENT;
        }
        let mut userd_block = None;
        let object = match target.kind {
            Kind::Memory => match self.classes.memory.find(client, handle) {
                Some(object) => object,
                None => return status::INVALID_STATE,
            },
            // Maxwell (`0xb06f`) / Pascal (`0xc06f`) pre-Volta CUDA maps the channel handle
            // directly via NV_ESC_RM_MAP_MEMORY to get its BAR1 USERD doorbell page.
            Kind::Channel => {
                let Some(channel) = self.classes.channels.channel(client, handle) else {
                    return status::NOT_SUPPORTED;
                };
                if channel.gpu != parent.gpu_id {
                    return status::INVALID_OBJECT_PARENT;
                }
                let size = if channel.pascal_bar1_userd {
                    userd_block = Some(channel.id / channel::CHID_BLOCK);
                    crate::fifo::USERD_BYTES as u64
                } else {
                    if channel.userd_aperture != Aperture::Video
                        || (!channel.internal_userd && channel.userd == 0)
                        || self
                            .gpus
                            .facts(channel.gpu)
                            .is_some_and(|gpu| matches!(gpu.arch(), [0x130, 0 | 4, _]))
                    {
                        // Only the driver-owned Pascal pool has an established BAR1 route.
                        return status::NOT_SUPPORTED;
                    }
                    if channel.internal_userd {
                        crate::fifo::USERD_BYTES as u64
                    } else {
                        0x1000
                    }
                };
                memory::Object {
                    client,
                    handle,
                    gpu: channel.gpu,
                    size,
                    backing: Backing::Video {
                        offset: channel.userd & !0x1ff,
                        bytes: size,
                        page: 0x1000,
                        pte_kind: 0,
                        scatter_id: 0,
                    },
                    p2p: 0,
                    duped: false,
                }
            }
            Kind::Device | Kind::Subdevice => return status::INVALID_OBJECT_PARENT,
            // A class without a CPU mapping.
            _ => return status::NOT_SUPPORTED,
        };
        if matches!(
            object.backing,
            Backing::Virtual { .. } | Backing::UserPages { .. }
        ) {
            return status::NOT_SUPPORTED;
        }
        let flags = match memory::map_flags(sent) {
            Ok(flags) => flags,
            Err(status) => return status,
        };
        if target.kind == Kind::Channel && (flags & (1 << 17)) != 0 {
            offset = 0;
            length = object.size;
        }
        if let Err(status) = memory::map_range(object.size, offset, length) {
            return status;
        }
        if !self.classes.memory.mapping_room() {
            return status::INSUFFICIENT_RESOURCES;
        }
        match object.backing {
            Backing::System { pages, .. } => {
                let flags = match memory::map_direct(flags) {
                    Ok(flags) => flags,
                    Err(status) => return status,
                };
                let address = match os.user_map(
                    pages,
                    offset / 0x1000,
                    (offset % 0x1000) as u32,
                    length,
                    memory::map_protection(flags),
                ) {
                    Ok(address) => address,
                    Err(status) => return status,
                };
                top[32..40].copy_from_slice(&address.to_le_bytes());
                set_word(top, 44, flags);
                // rm_create_mmap_context: the page of the allocation behind the address,
                // then the context the later mmap consumes.
                let base = address & !0xfff;
                let Some(page_index) = os.match_offset(pages, base) else {
                    os.user_unmap(pages, address);
                    return status::OBJECT_NOT_FOUND;
                };
                let result = os.add_context(&MappingContext {
                    descriptor,
                    protection: memory::map_protection(flags),
                    pages,
                    page_index,
                    address,
                    size: length,
                    offset: offset & !0xfff,
                    area_base: base,
                    area_size: ((address & 0xfff) + length).div_ceil(0x1000) * 0x1000,
                    caching: flags >> 23 & 7,
                });
                if result != status::OK {
                    os.user_unmap(pages, address);
                    return result;
                }
                crate::discard::status(self.classes.memory.add_mapping(memory::Mapping {
                    client,
                    memory: handle,
                    address,
                    video: false,
                    userd_cookie: 0,
                }));
                status::OK
            }
            Backing::Video { .. } => {
                let Some((phys, seg_avail)) = self.classes.memory.video_phys_at(&object, offset)
                else {
                    return status::INVALID_BASE;
                };
                if seg_avail < length {
                    return status::NOT_SUPPORTED;
                }
                let result = if let Some(block) = userd_block {
                    os.map_pascal_userd(object.gpu, phys, length, descriptor, caller.owner, block)
                } else {
                    os.map_video(object.gpu, phys, length, descriptor)
                        .map(|address| (address, 0))
                };
                let (address, userd_cookie) = match result {
                    Ok(values) => values,
                    Err(status) => return status,
                };
                top[32..40].copy_from_slice(&address.to_le_bytes());
                if target.kind == Kind::Channel {
                    set_word(top, 44, flags);
                } else {
                    // A BAR1 mapping is reflected and write-combined (observed on the original:
                    // the workload's request 0xc0000 comes back as 0x010d0000).
                    set_word(top, 44, flags & !(7 << 23) & !(3 << 15) | 2 << 23 | 2 << 15);
                }
                if let Err(error) = self.classes.memory.add_mapping(memory::Mapping {
                    client,
                    memory: handle,
                    address,
                    video: true,
                    userd_cookie,
                }) {
                    if userd_cookie != 0 {
                        os.unmap_pascal_userd(userd_cookie);
                    }
                    return error;
                }
                status::OK
            }
            Backing::Register {
                offset: base,
                write_only,
                bar1,
                ..
            } => {
                let in_bar1 = if bar1 {
                    os.map_doorbell(object.gpu, offset, length, descriptor)
                } else {
                    Err(status::NOT_SUPPORTED)
                };
                let address = match in_bar1.or_else(|_| {
                    os.map_register(object.gpu, base + offset, length, write_only, descriptor)
                }) {
                    Ok(address) => address,
                    Err(status) => return status,
                };
                top[32..40].copy_from_slice(&address.to_le_bytes());
                // Register mappings return caching type 6 (default/uncached; observed on
                // 0xc361 and 0x90e6 in rmapi-userspace.md).
                set_word(top, 44, flags & !(7 << 23) | (6 << 23));
                crate::discard::status(self.classes.memory.add_mapping(memory::Mapping {
                    client,
                    memory: handle,
                    address,
                    video: false,
                    userd_cookie: 0,
                }));
                status::OK
            }
            _ => status::NOT_SUPPORTED,
        }
    }

    /// `NV_ESC_RM_UNMAP_MEMORY` (NVOS34): the mapping is named by the object and the
    /// address; the device handle and the flags of the request are not looked at.
    fn unmap_memory(&mut self, os: &mut dyn OsMemory, caller: &Caller, top: &[u8]) -> NvStatus {
        let (client, handle, address) = (word(top, 0), word(top, 8), quad(top, 16));
        if self.server.client_owner(client) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        let Some(mapping) = self.classes.memory.take_mapping(client, handle, address) else {
            return status::OBJECT_NOT_FOUND;
        };
        if mapping.userd_cookie != 0 {
            os.unmap_pascal_userd(mapping.userd_cookie);
            return status::OK;
        }
        match self
            .classes
            .memory
            .find(client, handle)
            .map(|object| (object.gpu, object.backing))
        {
            Some((_, Backing::System { pages, .. })) => os.user_unmap(pages, mapping.address),
            Some((gpu, Backing::Video { .. })) => os.unmap_video(gpu, mapping.address),
            Some((gpu, Backing::Register { .. })) => os.unmap_register(gpu, mapping.address),
            _ => {}
        }
        status::OK
    }

    /// `NV_ESC_RM_UPDATE_DEVICE_MAPPING_INFO` (`_nv054198rm`): the address a mapping is
    /// known by becomes the one the process moved it to.
    fn update_mapping(&mut self, caller: &Caller, top: &[u8]) -> NvStatus {
        let (client, handle) = (word(top, 0), word(top, 8));
        let (old, new) = (quad(top, 16), quad(top, 24));
        if self.server.client_owner(client) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        // The device handle may be the device or a subdevice; the client itself is
        // refused. Other values are not established and pass.
        if word(top, 4) == client {
            return status::INVALID_OBJECT_HANDLE;
        }
        match self.classes.memory.mapping_mut(client, handle, old) {
            Some(mapping) => {
                mapping.address = new;
                status::OK
            }
            None => status::OBJECT_NOT_FOUND,
        }
    }

    /// `NV_ESC_RM_MAP_MEMORY_DMA` (`_nv000659rm`, NVOS46_PARAMETERS, 64 bytes).
    /// `dmaOffset` is at `+0x30`, `status` is at `+0x38`.
    fn map_memory_dma(
        &mut self,
        engine: &mut dyn Engine,
        caller: &Caller,
        top: &mut [u8],
    ) -> NvStatus {
        let client = word(top, 0);
        let dma = word(top, 8);
        let handle = word(top, 12);
        if self.server.client_owner(client) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        if self.server.object(client, handle).is_none() {
            return status::OBJECT_NOT_FOUND;
        }
        let mem_offset = quad(top, 0x10);
        let req_len = quad(top, 0x18);
        let in_va = quad(top, 0x30);
        let dma_range = match self.classes.memory.find(client, dma).map(|m| m.backing) {
            Some(Backing::Virtual { range, .. }) => range,
            _ => None,
        };
        let va = if let Some(range) = dma_range {
            if in_va >= range.base && in_va <= range.last {
                in_va
            } else {
                range.base.wrapping_add(in_va)
            }
        } else if in_va != 0 {
            in_va
        } else {
            0x2_0000_0000u64 | (u64::from(handle & 0xffff) << 20)
        };
        let (mem_h, ctx_off) = self.classes.resolve_memory_with_offset(client, handle);
        let Some(eff_offset) = mem_offset.checked_add(ctx_off) else {
            return status::INVALID_ARGUMENT;
        };
        if let Some(mem) = self.classes.memory.find(client, mem_h) {
            let (gpu, size, backing) = (mem.gpu, mem.size, mem.backing);
            if eff_offset > size {
                return status::INVALID_ARGUMENT;
            }
            let avail = size - eff_offset;
            let map_len = if let Some(range) = dma_range {
                if va < range.base || va > range.last {
                    return status::INVALID_ARGUMENT;
                }
                let range_avail = range.last.saturating_sub(va).saturating_add(1);
                if req_len != 0 {
                    let requested = req_len.min(avail);
                    if requested > range_avail {
                        return status::INVALID_ARGUMENT;
                    }
                    requested
                } else {
                    avail.min(range_avail)
                }
            } else if req_len != 0 {
                req_len.min(avail)
            } else {
                avail
            };
            top[0x30..0x38].copy_from_slice(&va.to_le_bytes());
            match backing {
                Backing::System { pages, .. } | Backing::UserPages { pages, .. } => {
                    return engine.map_default_sysmem(
                        gpu,
                        va,
                        pages,
                        eff_offset / 0x1000,
                        map_len.div_ceil(0x1000),
                    );
                }
                Backing::Video { pte_kind, .. } => {
                    if (va & 0xfff) != 0 || (eff_offset & 0xfff) != 0 || (map_len & 0xfff) != 0 {
                        return status::INVALID_ARGUMENT;
                    }
                    if map_len != 0 && va.checked_add(map_len - 1).is_none() {
                        return status::NO_MEMORY;
                    }
                    if let Err(st) = self.classes.memory.visit_video_range(
                        &mem,
                        eff_offset,
                        map_len,
                        |cur, phys, chunk| {
                            if (cur & 0xfff) != 0 || (phys & 0xfff) != 0 || (chunk & 0xfff) != 0 {
                                Err(status::INVALID_ARGUMENT)
                            } else {
                                Ok(())
                            }
                        },
                    ) {
                        return st;
                    }
                    let mut mapped_bytes = 0u64;
                    return match self.classes.memory.visit_video_range(
                        &mem,
                        eff_offset,
                        map_len,
                        |cur, phys, chunk| {
                            let dst_va = va.checked_add(cur).ok_or(status::NO_MEMORY)?;
                            let st = engine.map_default_vram(gpu, dst_va, phys, chunk, pte_kind);
                            if st == status::OK {
                                mapped_bytes = mapped_bytes.saturating_add(chunk);
                                Ok(())
                            } else {
                                Err(st)
                            }
                        },
                    ) {
                        Ok(()) => status::OK,
                        Err(st) => {
                            if mapped_bytes > 0 {
                                engine.unmap_default_vram(gpu, va, mapped_bytes);
                            }
                            st
                        }
                    };
                }
                _ => {}
            }
        }
        status::OK
    }

    /// `NV_ESC_RM_UNMAP_MEMORY_DMA` (`_nv000665rm`, NVOS47_PARAMETERS, 48 bytes).
    fn unmap_memory_dma(&self, caller: &Caller, top: &[u8]) -> NvStatus {
        let client = word(top, 0);
        if self.server.client_owner(client) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        status::OK
    }

    /// `NV_ESC_RM_VID_HEAP_CONTROL` (`0x4a`, `NVOS32_PARAMETERS` 0xb8 bytes, status at `+0x14`):
    /// matches `RmDeprecatedVidHeapControl` (`rmapi_deprecated_vidheapctrl.c`, 580.126.09).
    #[inline(never)]
    fn vid_heap_control(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        caller: &Caller,
        top: &mut [u8],
    ) -> NvStatus {
        if top.len() < 0xb8 {
            return status::INVALID_PARAM_STRUCT;
        }
        let h_root = word(top, 0x00);
        let h_parent = word(top, 0x04);
        let func = word(top, 0x08);
        let h_vaspace = word(top, 0x0c);
        let ivc_heap = i16::from_le_bytes([top[0x10], top[0x11]]);
        if self.server.client_owner(h_root) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        if ivc_heap > 0 {
            return status::NOT_SUPPORTED;
        }
        const FLAG_HANDLE_PROVIDED: u32 = 0x0000_4000;
        const FLAG_USE_BEGIN_END: u32 = 0x0002_0000;
        const FLAG_VIRTUAL: u32 = 0x0008_0000;
        const FREE_HANDLE_PROVIDED: u32 = 0x0000_0001;

        match func {
            // NVOS32_FUNCTION_ALLOC_SIZE (2), ALLOC_TILED_PITCH_HEIGHT (6), ALLOC_SIZE_RANGE (14)
            2 | 6 | 14 => {
                let mut block = [0u8; memory::PARAMS];
                let flags = word(top, 0x34);
                let (
                    attr_off,
                    format_off,
                    compr_off,
                    zcull_off,
                    stride_off,
                    size_off,
                    align_off,
                    off_off,
                    lim_off,
                    addr_off,
                    rlo_off,
                    rhi_off,
                    attr2_off,
                    ctag_off,
                    numa_off,
                ) = match func {
                    // NVOS32_PARAMETERS::data.AllocSize
                    2 => {
                        set_word(&mut block, 12, word(top, 0x4c)); // width
                        set_word(&mut block, 16, word(top, 0x50)); // height
                        (
                            0x38, 0x3c, 0x40, 0x44, 0x48, 0x58, 0x60, 0x68, 0x70, 0x78, 0x80, 0x88,
                            0x90, 0x94, 0x98,
                        )
                    }
                    // NVOS32_PARAMETERS::data.AllocTiledPitchHeight (580 nvos.h):
                    // height@0x38, pitch@0x3c, attr@0x40, width@0x44, format@0x48,
                    // comprCovg@0x4c, zcullCovg@0x50, partitionStride@0x54, size@0x58...
                    6 => {
                        let height = word(top, 0x38);
                        let pitch = word(top, 0x3c);
                        set_word(&mut block, 16, height);
                        set_word(&mut block, 20, pitch);
                        set_word(&mut block, 12, word(top, 0x44)); // width
                        (
                            0x40, 0x48, 0x4c, 0x50, 0x54, 0x58, 0x60, 0x68, 0x70, 0x78, 0x80, 0x88,
                            0x90, 0x94, 0x98,
                        )
                    }
                    // NVOS32_PARAMETERS::data.AllocSizeRange
                    _ => (
                        0x38, 0x3c, 0x40, 0x44, 0x48, 0x50, 0x58, 0x60, 0x68, 0x80, 0x70, 0x78,
                        0x88, 0x8c, 0x90,
                    ),
                };
                let attr = word(top, attr_off);
                let req_size = if func == 6 {
                    let s = quad(top, size_off);
                    if s != 0 {
                        s
                    } else {
                        let height = word(top, 0x38);
                        let pitch = (word(top, 0x3c) as i32).max(0) as u32;
                        u64::from(height).saturating_mul(u64::from(pitch))
                    }
                } else {
                    quad(top, size_off)
                };
                set_word(&mut block, 0, word(top, 0x28)); // owner
                set_word(&mut block, 4, word(top, 0x30)); // type
                set_word(&mut block, 8, flags);
                set_word(&mut block, 24, attr);
                set_word(&mut block, 32, word(top, format_off)); // format
                set_word(&mut block, 36, word(top, compr_off)); // comprCovg
                set_word(&mut block, 40, word(top, zcull_off)); // zcullCovg
                set_word(&mut block, 108, h_vaspace);
                let attr2 = word(top, attr2_off);
                set_word(&mut block, 28, attr2);
                set_quad(&mut block, 64, req_size);
                set_quad(&mut block, 72, quad(top, align_off));
                set_quad(&mut block, 80, quad(top, off_off));
                set_quad(&mut block, 88, quad(top, lim_off));
                set_quad(&mut block, 96, quad(top, addr_off));
                if func == 14 || (flags & FLAG_USE_BEGIN_END) != 0 {
                    set_quad(&mut block, 48, quad(top, rlo_off));
                    set_quad(&mut block, 56, quad(top, rhi_off));
                }
                set_word(&mut block, 104, word(top, ctag_off));
                set_word(&mut block, 120, word(top, numa_off));
                set_word(top, stride_off, 256); // partitionStride = 256

                let h_mem = if (flags & FLAG_HANDLE_PROVIDED) != 0 {
                    word(top, 0x2c)
                } else {
                    0
                };
                let class = if (flags & FLAG_VIRTUAL) != 0 {
                    memory::CLASS_VIRTUAL
                } else if ((attr >> 25) & 3) == 0 {
                    memory::CLASS_VIDEO
                } else {
                    memory::CLASS_SYSTEM
                };
                let mut req = Alloc {
                    root: h_root,
                    parent: h_parent,
                    new: h_mem,
                    class,
                    flags: 0,
                };
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                let st = self
                    .server
                    .alloc(caller, &mut req, true, &mut block, &mut bound);
                set_word(top, 0x2c, req.new);
                set_quad(top, 0x18, 0); // total
                set_quad(top, 0x20, 0); // free
                if func == 6 {
                    set_word(top, 0x3c, word(&block, 20)); // pitch
                }
                set_quad(top, size_off, quad(&block, 64));
                set_quad(top, off_off, quad(&block, 80));
                set_word(top, attr_off, word(&block, 24)); // attr
                set_word(top, attr2_off, word(&block, 28)); // attr2
                set_word(top, format_off, word(&block, 32)); // format
                set_quad(top, lim_off, quad(&block, 88));
                set_quad(top, addr_off, quad(&block, 96));
                set_word(top, compr_off, word(&block, 36)); // comprCovg
                set_word(top, zcull_off, word(&block, 40)); // zcullCovg
                set_word(top, ctag_off, word(&block, 104));
                st
            }
            // NVOS32_FUNCTION_FREE (3): data.Free { owner(+0x28), hMemory(+0x2c), flags(+0x30) }.
            3 => {
                if (word(top, 0x30) & FREE_HANDLE_PROVIDED) == 0 {
                    return status::INVALID_ARGUMENT;
                }
                let h_mem = word(top, 0x2c);
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                self.server.free(caller, h_root, h_mem, &mut bound).status
            }
            // NVOS32_FUNCTION_INFO (5): total(+0x18), free(+0x20), Info { attr(+0x28), offset(+0x30), size(+0x38), base(+0x40) }.
            5 => {
                let Some(dev) = self.classes.find(h_root, h_parent) else {
                    return status::INVALID_OBJECT_PARENT;
                };
                let (base, res) =
                    if let Some(v) = self.gpus.facts_mut(dev.gpu_id).and_then(|f| f.video) {
                        let tot = if v.base <= v.last {
                            v.last.saturating_sub(v.base).saturating_add(1)
                        } else {
                            0
                        };
                        let region = super::memory::Extent {
                            base: v.base,
                            last: v.last,
                        };
                        let stats = self
                            .classes
                            .memory
                            .video_heap_stats_with_base(dev.gpu_id, region)
                            .map(|(used, largest_free, largest_free_base)| {
                                (
                                    tot,
                                    tot.saturating_sub(used),
                                    largest_free,
                                    largest_free_base,
                                )
                            });
                        (v.base, stats)
                    } else {
                        (0u64, Ok((0, 0, 0, 0)))
                    };
                match res {
                    Ok((total, free, largest_free, largest_free_base)) => {
                        set_quad(top, 0x18, total);
                        set_quad(top, 0x20, free);
                        set_quad(top, 0x30, largest_free_base); // largest free region base
                        set_quad(top, 0x38, largest_free);
                        set_quad(top, 0x40, base);
                        status::OK
                    }
                    Err(st) => st,
                }
            }
            // NVOS32_FUNCTION_HW_FREE (20): data.HwFree { hResourceHandle(+0x28), flags(+0x2c) }.
            20 => {
                let h_mem = word(top, 0x28);
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                self.server.free(caller, h_root, h_mem, &mut bound).status
            }
            // NVOS32_FUNCTION_ALLOC_OS_DESCRIPTOR (27): translates to NV01_MEMORY_SYSTEM_OS_DESCRIPTOR (0x71).
            27 => {
                let flags = word(top, 0x30);
                let h_mem = if (flags & FLAG_HANDLE_PROVIDED) != 0 {
                    word(top, 0x28)
                } else {
                    0
                };
                let mut block = [0u8; memory::OS_DESCRIPTOR_PARAMS];
                set_word(&mut block, 0, word(top, 0x2c)); // type
                set_word(&mut block, 4, flags);
                set_word(&mut block, 8, word(top, 0x34)); // attr
                set_word(&mut block, 12, word(top, 0x38)); // attr2
                set_quad(&mut block, 16, quad(top, 0x40)); // descriptor
                set_quad(&mut block, 24, quad(top, 0x48)); // limit
                set_word(&mut block, 32, word(top, 0x50)); // descriptorType
                let mut req = Alloc {
                    root: h_root,
                    parent: h_parent,
                    new: h_mem,
                    class: memory::CLASS_OS_DESCRIPTOR,
                    flags: 0,
                };
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                let st = self
                    .server
                    .alloc(caller, &mut req, true, &mut block, &mut bound);
                set_word(top, 0x28, req.new);
                st
            }
            _ => status::NOT_SUPPORTED,
        }
    }

    /// `NV_ESC_RM_ALLOC_MEMORY` (`_nv000636rm` -> `_nv000736rm` -> `_nv015905rm` +
    /// `_nv054155rm`, NVOS02_PARAMETERS_WITH_FD, 56 bytes) for `0x3e` (system) or `0x40`
    /// (video) memory: converts NVOS02 into `NV_MEMORY_ALLOCATION_PARAMS`, allocates, and
    /// when `class == 0x3e` and mapping is requested (`flags >> 30 == 0`), maps and attaches
    /// the mmap context on `fd` (`top[48..52]`).
    #[inline(never)]
    fn alloc_legacy_memory(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        caller: &Caller,
        top: &mut [u8],
    ) -> NvStatus {
        let (root, parent, new, class, flags) = (
            word(top, 0),
            word(top, 4),
            word(top, 8),
            word(top, 12),
            word(top, 16),
        );
        // NV01_MEMORY_LOCAL_USER (0x40) with NVOS02_FLAGS_ALLOC_NONE (`_rmAllocMemoryLocalUser`,
        // 580.126.09): clients query total framebuffer size via *pLimit = memSize - 1 and receive
        // a valid memory handle backed by NV01_MEMORY_SYSTEM_DYNAMIC (no heap allocation).
        if class == memory::CLASS_VIDEO && ((flags >> 16) & 3) == 1 {
            let Some(dev) = self.classes.find(root, parent) else {
                return status::INVALID_OBJECT_PARENT;
            };
            let vram_bytes = self
                .gpus
                .facts_mut(dev.gpu_id)
                .map(|f| {
                    if let Some(v) = f.video {
                        if v.base <= v.last {
                            v.last.saturating_sub(v.base).saturating_add(1)
                        } else {
                            0
                        }
                    } else if let Some(b) = &f.bars {
                        b.bar1_size
                    } else {
                        0
                    }
                })
                .unwrap_or(0);
            let mut dyn_params = [0u8; 24];
            set_word(&mut dyn_params, 16, 0xffff_ffff);
            let mut alloc = Alloc {
                root,
                parent,
                new,
                class: 0x70,
                flags: 0,
            };
            let mut bound = Bound {
                classes: &mut self.classes,
                gpus: &mut self.gpus,
                os,
                engine,
                nested: &mut [],
            };
            let rc = self
                .server
                .alloc(caller, &mut alloc, true, &mut dyn_params, &mut bound);
            if rc == status::OK {
                set_word(top, 8, alloc.new);
                top[32..40].copy_from_slice(&vram_bytes.saturating_sub(1).to_le_bytes());
            }
            return rc;
        }
        let loc_field = (flags >> 8) & 0xf;
        let loc_ok = if class == memory::CLASS_SYSTEM {
            loc_field == 0
        } else {
            loc_field == 0 || loc_field == 2
        };
        if !loc_ok || ((flags >> 16) & 3) == 1 {
            return status::INVALID_FLAGS;
        }
        let limit = quad(top, 32);
        let size = limit.saturating_add(1);
        let mut block = [0u8; memory::PARAMS];
        set_word(&mut block, 0, 0x7368_696d);
        if (flags & 0x80000) != 0 {
            set_word(&mut block, 4, 0xd);
        }
        let location = if class == memory::CLASS_SYSTEM {
            1u32 << 25
        } else {
            0u32
        };
        let physicality = if (flags >> 4) & 0xf == 0 {
            2u32 << 27
        } else {
            1u32 << 27
        };
        let coherency = match (flags >> 12) & 0xf {
            0 => 0u32,
            1 => 1u32 << 29,
            2 => 2u32 << 29,
            3 => 3u32 << 29,
            4 => 4u32 << 29,
            5 => 5u32 << 29,
            _ => return status::INVALID_FLAGS,
        };
        set_word(&mut block, 24, location | physicality | coherency);
        let mut attr2 = if (flags & 0x40000) == 0 { 8u32 } else { 4u32 };
        if (flags & 0x100000) != 0 {
            attr2 |= 0x10000;
        }
        if (flags & 0x200000) != 0 {
            attr2 |= 0x400000;
        }
        if (flags & 0x400000) != 0 {
            attr2 |= 0x800000;
        }
        if (flags & 0x8000000) != 0 {
            attr2 |= 0x80000000;
        }
        match (flags >> 25) & 3 {
            1 => attr2 |= 0x2000000,
            2 => attr2 |= 0x4000000,
            _ => {}
        }
        set_word(&mut block, 28, attr2);
        if (flags & 0x80000) != 0 {
            set_word(&mut block, 8, 0x2000000);
        }
        block[64..72].copy_from_slice(&size.to_le_bytes());
        block[88..96].copy_from_slice(&limit.to_le_bytes());
        top[24..32].fill(0);
        let mut alloc = Alloc {
            root,
            parent,
            new,
            class,
            flags: 0,
        };
        let mut bound = Bound {
            classes: &mut self.classes,
            gpus: &mut self.gpus,
            os,
            engine,
            nested: &mut [],
        };
        let result = self
            .server
            .alloc(caller, &mut alloc, true, &mut block, &mut bound);
        if result != status::OK {
            return result;
        }
        top[32..40].copy_from_slice(&block[88..96]);
        if class != memory::CLASS_SYSTEM || (flags >> 30) != 0 {
            return status::OK;
        }
        let Some(object) = self.classes.memory.find(root, new) else {
            return status::INVALID_STATE;
        };
        let Backing::System { pages, .. } = object.backing else {
            return status::OK;
        };
        let address = match os.user_map(pages, 0, 0, size, 3) {
            Ok(address) => address,
            Err(status) => return status,
        };
        top[24..32].copy_from_slice(&address.to_le_bytes());
        let base = address & !0xfff;
        let Some(page_index) = os.match_offset(pages, base) else {
            os.user_unmap(pages, address);
            return status::OBJECT_NOT_FOUND;
        };
        let descriptor = word(top, 48) as i32;
        let ctx_status = os.add_context(&MappingContext {
            descriptor,
            protection: 3,
            pages,
            page_index,
            address,
            size,
            offset: 0,
            area_base: base,
            area_size: ((address & 0xfff) + size).div_ceil(0x1000) * 0x1000,
            caching: 6,
        });
        if ctx_status != status::OK {
            os.user_unmap(pages, address);
            return ctx_status;
        }
        crate::discard::status(self.classes.memory.add_mapping(memory::Mapping {
            client: root,
            memory: new,
            address,
            video: false,
            userd_cookie: 0,
        }));
        status::OK
    }

    /// `NV_ESC_RM_ALLOC_MEMORY` with class 0x71 (`RmAllocOsDescriptor`): user pages are
    /// pinned and become a memory object. Only the status goes back.
    fn alloc_os_descriptor(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        caller: &Caller,
        top: &[u8],
    ) -> NvStatus {
        let (root, parent, new, flags) = (word(top, 0), word(top, 4), word(top, 8), word(top, 16));
        let (address, limit) = (quad(top, 24), quad(top, 32));
        let request = match memory::os_descriptor(flags, address, limit) {
            Ok(request) => request,
            Err(status) => return status,
        };
        let lock = match os.lock_user_pages(address, request.pages, request.writable) {
            Ok(lock) => lock,
            Err(status::INVALID_ADDRESS) => {
                // Not pageable memory: an I/O mapping of the process, which this driver
                // does not turn into an object.
                let result = os.lookup_user_io(address, request.pages);
                return if result == status::OK {
                    status::NOT_SUPPORTED
                } else {
                    result
                };
            }
            Err(status) => return status,
        };
        // NV_OS_DESC_MEMORY_ALLOCATION_PARAMS as the original builds it, with the pinned
        // page array as the descriptor (type 1).
        let mut block = [0u8; memory::OS_DESCRIPTOR_PARAMS];
        let coherency = if flags >> 12 & 0xf == 0 { 0 } else { 5 };
        let physicality = if flags >> 4 & 0xf == 0 { 2 } else { 1 };
        set_word(&mut block, 4, 0xc000);
        set_word(
            &mut block,
            8,
            0x200_0000 | coherency << 29 | physicality << 27,
        );
        let read_only = if request.writable { 0 } else { 0xc0_0000 };
        set_word(
            &mut block,
            12,
            if request.gpu_cacheable { 4 } else { 8 }
                | read_only
                | if request.unprotected { 2 << 25 } else { 0 },
        );
        block[16..24].copy_from_slice(&lock.to_le_bytes());
        block[24..32].copy_from_slice(&limit.to_le_bytes());
        set_word(&mut block, 32, 1);
        let pinned = Caller {
            pinned: true,
            ..*caller
        };
        let mut alloc = Alloc {
            root,
            parent,
            new,
            class: memory::CLASS_OS_DESCRIPTOR,
            flags: 0,
        };
        let result = {
            let mut bound = Bound {
                classes: &mut self.classes,
                gpus: &mut self.gpus,
                os: &mut *os,
                engine,
                nested: &mut [],
            };
            self.server
                .alloc(&pinned, &mut alloc, true, &mut block, &mut bound)
        };
        if result != status::OK {
            os.unlock_user_pages(lock, request.pages, request.writable);
        }
        result
    }

    /// Runs the escape. `params` is the block [`Self::prepare`] asked for; `os` is the
    /// operating-system side of memory objects. No hardware side for channels exists
    /// ([`NoEngine`]): the channel classes answer NOT_SUPPORTED.
    pub fn execute_with(
        &mut self,
        os: &mut dyn OsMemory,
        call: &Call,
        top: &mut [u8],
        params: &mut [u8],
        writes: &mut UserWrites,
    ) -> i32 {
        self.execute_full(os, &mut NoEngine, call, top, params, &mut [], writes)
    }

    /// [`Self::execute`] with an explicit physical issuing file `file_owner` (distinct from
    /// `call.caller.owner` when `NV_ESC_REGISTER_FD` redirects RM handle checks).
    pub fn execute_with_file_owner(
        &mut self,
        call: &Call,
        file_owner: u64,
        top: &mut [u8],
        params: &mut [u8],
        writes: &mut UserWrites,
    ) -> i32 {
        self.execute_full_with_file_owner(
            &mut NoOs,
            &mut NoEngine,
            call,
            file_owner,
            top,
            params,
            &mut [],
            writes,
        )
    }

    /// [`Self::execute_with`] with the hardware side of the channel classes and the
    /// nested buffer [`Self::nested_plan`] asked for (empty when it asked for none).
    pub fn execute_full(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        call: &Call,
        top: &mut [u8],
        params: &mut [u8],
        nested: &mut [u8],
        writes: &mut UserWrites,
    ) -> i32 {
        self.execute_full_with_file_owner(
            os,
            engine,
            call,
            call.caller.owner,
            top,
            params,
            nested,
            writes,
        )
    }

    /// [`Self::execute_full`] using `file_owner` (the physical open file) for per-file
    /// version negotiation (`0xd2`) and build-version (`0x101`/`0x13e`) lookups while keeping
    /// `call.caller.owner` (which may be a `NV_ESC_REGISTER_FD` target) for RM handle checks.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_full_with_file_owner(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        call: &Call,
        file_owner: u64,
        top: &mut [u8],
        params: &mut [u8],
        nested: &mut [u8],
        writes: &mut UserWrites,
    ) -> i32 {
        let Call {
            caller,
            escape,
            control_node,
        } = *call;
        let caller = &caller;
        writes.count = 0;
        match escape {
            // nv.c: both are refused on a device node.
            system::ESC_CARD_INFO if control_node => {
                return inventory::card_info(top, &self.gpus);
            }
            system::ESC_ATTACH_GPUS_TO_FD if control_node => {
                return self.attach_gpus_to_fd(caller.owner, top);
            }
            system::ESC_SYS_PARAMS if control_node => {
                return system::sys_params(&mut self.memblock_size, top);
            }
            system::ESC_NUMA_INFO if !control_node => {
                return system::numa_info(self.memblock_size, top);
            }
            system::ESC_WAIT_OPEN_COMPLETE => {
                return system::wait_open_complete(top);
            }
            system::ESC_CHECK_VERSION_STR if control_node => {
                return self.check_version_str(file_owner, top);
            }
            system::ESC_CARD_INFO
            | system::ESC_ATTACH_GPUS_TO_FD
            | system::ESC_SYS_PARAMS
            | system::ESC_NUMA_INFO
            | system::ESC_CHECK_VERSION_STR => {
                return EINVAL;
            }
            // rm_ioctl handles the OS event escapes itself, on either node kind; the
            // record remembers the calling file. Enforce client ownership/same-PID/admin
            // so one process cannot hijack or destroy another process's OS events.
            event::ESC_ALLOC_OS_EVENT => {
                if top.len() != event::ESCAPE_BYTES {
                    return EINVAL;
                }
                let client = word(top, 0);
                if caller.pid != 0 && !caller.admin {
                    let allowed = self.server.client_owner(client) == Some(caller.owner)
                        || self.server.client_pid(client) == Some(caller.pid);
                    if !allowed {
                        set_word(top, 12, status::INVALID_CLIENT.0);
                        return 0;
                    }
                }
                return match self.classes.events.alloc_os_event(caller.owner, top) {
                    Ok(()) => 0,
                    Err(source) => {
                        crate::note::dropped("src/nvidia/src/rmapi/node.rs:1110", source);
                        EINVAL
                    }
                };
            }
            event::ESC_FREE_OS_EVENT => {
                if top.len() != event::ESCAPE_BYTES {
                    return EINVAL;
                }
                let client = word(top, 0);
                if caller.pid != 0 && !caller.admin {
                    let allowed = self.server.client_owner(client) == Some(caller.owner)
                        || self.server.client_pid(client) == Some(caller.pid);
                    if !allowed {
                        set_word(top, 12, status::INVALID_CLIENT.0);
                        return 0;
                    }
                }
                return match self
                    .classes
                    .events
                    .free_os_event(caller.owner, caller.admin, top)
                {
                    Ok(()) => 0,
                    Err(source) => {
                        crate::note::dropped("src/nvidia/src/rmapi/node.rs:1117", source);
                        EINVAL
                    }
                };
            }
            _ => {}
        }
        let class = if escape == escape::RM_ALLOC && top.len() >= 16 {
            word(top, 12)
        } else {
            0
        };
        let class = match escape::route(escape, top.len(), control_node, class) {
            // rm_ioctl's non-zero result becomes -EINVAL; the block is untouched.
            Route::Fail(_) => return EINVAL,
            Route::Accept { class, .. } => class,
        };
        let result: NvStatus = match escape {
            escape::RM_ALLOC => {
                let legacy = top.len() == 0x20;
                let mut request = Alloc {
                    root: word(top, 0),
                    parent: word(top, 4),
                    new: word(top, 8),
                    class,
                    flags: if legacy { 0 } else { word(top, 36) },
                };
                // rmapiFixupAllocParams: an Event-class request gets its source handle,
                // and possibly another class and parent, before the server sees it.
                let is_event = |class: u32| {
                    resources::lookup(class).is_some_and(|descriptor| {
                        descriptor.internal_class == event::EVENT_CLASS_ID
                    })
                };
                let fixed = if is_event(class) {
                    event::fixup(
                        request.root,
                        &mut request.parent,
                        &mut request.class,
                        params,
                        &is_event,
                    )
                } else {
                    status::OK
                };
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                let result = if fixed == status::OK {
                    self.server
                        .alloc(caller, &mut request, quad(top, 16) != 0, params, &mut bound)
                } else {
                    fixed
                };
                set_word(top, 8, request.new);
                set_word(top, 12, class);
                result
            }
            escape::RM_FREE => {
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                let client_h = word(top, 0);
                let obj_h = word(top, 8);
                let rm_group = bound
                    .classes
                    .channels
                    .channel(client_h, obj_h)
                    .map_or(0, |ch| ch.rm_group);
                let freed = self.server.free(caller, client_h, obj_h, &mut bound);
                if freed.status == status::OK {
                    self.gpu_nice.remove_object(client_h, obj_h);
                    if rm_group != 0 {
                        self.gpu_nice.remove_tsg(client_h, rm_group);
                    }
                    if !freed.client {
                        let server = &self.server;
                        self.gpu_nice
                            .prune_client_tsgs(client_h, |h| server.object(client_h, h).is_some());
                    }
                }
                // A freed client's OS events are purged (`_nv054153rm`).
                if freed.client && freed.status == status::OK {
                    self.gpu_nice.remove_client(client_h);
                    self.classes.events.purge_client(client_h);
                }
                freed.status
            }
            escape::RM_CONTROL
                if self
                    .cache_request(caller, &control_request(top))
                    .is_some_and(|(method, key)| {
                        params.len() == method.param_size as usize
                            && key.is_some_and(|key| {
                                self.cache.get(key, method, caller.admin, params)
                            })
                    }) =>
            {
                status::OK
            }
            escape::RM_CONTROL => {
                let request = control_request(top);
                let result = self.control(
                    os, engine, caller, file_owner, &request, params, nested, writes,
                );
                if result == status::OK {
                    // The key is taken after the handler, as the original stores at
                    // copy-out; an object without a GPU attribute stores nothing.
                    if let Some((method, Some(key))) = self.cache_request(caller, &request) {
                        self.cache.set(key, method, params);
                    }
                }
                result
            }
            // NV_ESC_STATUS_CODE (0xd1): the 12-byte block is its own request and reply
            // — domain/bus/slot at 0/4/5, the adapter state word at 8. The original
            // answers a PCI-address miss at the rm_ioctl level (`nv_get_adapter_state`
            // -> 0x1f, block untouched; oracle record), and the state word reads
            // NV_ERR_INVALID_STATE until the device node opens and NV_OK after it
            // (stock 580.159 recording: 0x40 before the open of /dev/nvidia0, 0x0
            // after — reports/vfio-guest-0000_29_00_0-stock.log).
            escape::STATUS_CODE => {
                let domain = word(top, 0);
                let Some(gpu) = self.gpus.find_by_pci(domain, top[4], top[5]) else {
                    return EINVAL;
                };
                if gpu.attached.is_some() {
                    status::OK
                } else {
                    status::INVALID_STATE
                }
            }
            escape::RM_DUP_OBJECT => self.dup_object(caller, top),
            escape::RM_SHARE => self.share_object(caller, top),
            escape::RM_MAP_MEMORY => self.map_memory(os, caller, top),
            escape::RM_UNMAP_MEMORY => self.unmap_memory(os, caller, top),
            0x57 => self.map_memory_dma(engine, caller, top),
            0x58 => self.unmap_memory_dma(caller, top),
            escape::RM_UPDATE_DEVICE_MAPPING_INFO => self.update_mapping(caller, top),
            escape::RM_ALLOC_MEMORY if word(top, 12) == memory::CLASS_OS_DESCRIPTOR => {
                self.alloc_os_descriptor(os, engine, caller, top)
            }
            escape::RM_ALLOC_MEMORY if word(top, 12) == 0x3f => {
                // NV01_MEMORY_LOCAL_PRIVILEGED (`_rmAllocMemoryLocalPrivileged`, 580.126.09):
                // requires NVOS02_FLAGS_ALLOC_NONE, sets limit = 0xffffffff, and allocates class 0x3f.
                let flags = word(top, 16);
                if ((flags >> 16) & 3) != 1 {
                    status::INVALID_FLAGS
                } else {
                    let mut alloc = Alloc {
                        root: word(top, 0),
                        parent: word(top, 4),
                        new: word(top, 8),
                        class: 0x3f,
                        flags: 0,
                    };
                    let mut bound = Bound {
                        classes: &mut self.classes,
                        gpus: &mut self.gpus,
                        os,
                        engine,
                        nested: &mut [],
                    };
                    let rc = self
                        .server
                        .alloc(caller, &mut alloc, false, &mut [], &mut bound);
                    if rc == status::OK {
                        set_word(top, 8, alloc.new);
                        top[32..40].copy_from_slice(&0xffff_ffffu64.to_le_bytes());
                    }
                    rc
                }
            }
            escape::RM_ALLOC_MEMORY if word(top, 12) == 0x70 => {
                // NV01_MEMORY_SYSTEM_DYNAMIC (`_rmAllocMemorySystemDynamic`, 580.126.09).
                let mut dyn_params = [0u8; 24];
                set_word(&mut dyn_params, 16, 0xffff_ffff);
                let mut alloc = Alloc {
                    root: word(top, 0),
                    parent: word(top, 4),
                    new: word(top, 8),
                    class: 0x70,
                    flags: 0,
                };
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                let rc = self
                    .server
                    .alloc(caller, &mut alloc, true, &mut dyn_params, &mut bound);
                if rc == status::OK {
                    set_word(top, 8, alloc.new);
                    top[32..40].copy_from_slice(&0xffff_ffff_ffff_ffffu64.to_le_bytes());
                }
                rc
            }
            escape::RM_ALLOC_MEMORY
                if matches!(word(top, 12), memory::CLASS_SYSTEM | memory::CLASS_VIDEO) =>
            {
                self.alloc_legacy_memory(os, engine, caller, top)
            }
            escape::RM_ALLOC_MEMORY => status::INVALID_CLASS,
            // 0x28 NV_ESC_RM_ALLOC_OBJECT (`_nv000637rm`): NVOS05_PARAMETERS { hRoot, hParent, hNew, hClass, status }.
            escape::RM_ALLOC_OBJECT => {
                let mut req = Alloc {
                    root: word(top, 0),
                    parent: word(top, 4),
                    new: word(top, 8),
                    class: word(top, 12),
                    flags: 0,
                };
                let mut bound = Bound {
                    classes: &mut self.classes,
                    gpus: &mut self.gpus,
                    os,
                    engine,
                    nested: &mut [],
                };
                let rc = self
                    .server
                    .alloc(caller, &mut req, false, &mut [], &mut bound);
                set_word(top, 8, req.new);
                rc
            }
            // 0x4a NV_ESC_RM_VID_HEAP_CONTROL (`RmDeprecatedVidHeapControl`): NVOS32_PARAMETERS (0xb8 B, status at +0x14).
            escape::RM_VID_HEAP_CONTROL => self.vid_heap_control(os, engine, caller, top),
            // 0x4d NV_ESC_RM_ACCESS_REGISTRY (`_nv054151rm`): NVOS38_PARAMETERS (0x48 B, status at +0x40).
            escape::RM_ACCESS_REGISTRY => {
                let h_client = word(top, 0);
                if self.server.client_owner(h_client) != Some(caller.owner) {
                    status::INVALID_CLIENT
                } else {
                    status::OBJECT_NOT_FOUND
                }
            }
            // 0x41 NV_ESC_RM_IDLE_CHANNELS (`_nv000657rm`): NVOS30_PARAMETERS (0x38 B, status at +0x30).
            escape::RM_IDLE_CHANNELS => {
                let h_client = word(top, 0);
                if self.server.client_owner(h_client) != Some(caller.owner) {
                    status::INVALID_CLIENT
                } else {
                    status::OK
                }
            }
            // 0x54 NV_ESC_RM_ALLOC_CONTEXT_DMA2 (`RmDeprecatedAllocContextDma`): NVOS39_PARAMETERS (0x38 B, status at +0x30).
            // Layout: hObjectParent(=hClient) +0, hSubDevice +4, hObjectNew +8, hClass +12,
            // flags +16, selector +20, hMemory +24, pad +28, offset +32 (u64), limit +40 (u64), status +48.
            escape::RM_ALLOC_CONTEXT_DMA2 => {
                let h_client = word(top, 0);
                if self.server.client_owner(h_client) != Some(caller.owner) {
                    status::INVALID_CLIENT
                } else {
                    let h_subdevice = word(top, 4);
                    let h_object_new = word(top, 8);
                    let h_class = word(top, 12);
                    let flags = word(top, 16);
                    let h_memory = word(top, 24);
                    let offset = quad(top, 32);
                    let limit = quad(top, 40);
                    let Some(mem_obj) = self.server.object(h_client, h_memory) else {
                        return {
                            let offset_st = status_offset(escape, top.len())
                                .expect("routed escapes have a status");
                            set_word(top, offset_st, status::OBJECT_NOT_FOUND.0);
                            0
                        };
                    };
                    let parent = mem_obj.parent;
                    let mut bound = Bound {
                        classes: &mut self.classes,
                        gpus: &mut self.gpus,
                        os,
                        engine,
                        nested: &mut [],
                    };
                    if mem_obj.class == 0x70 {
                        // NV01_MEMORY_SYSTEM_DYNAMIC promoted to NV01_MEMORY_VIRTUAL (0x70).
                        let mut vparams = [0u8; 24];
                        set_quad(&mut vparams, 0, offset);
                        set_quad(&mut vparams, 8, limit);
                        // hVASpace = 0 (default VA space for this context)
                        let mut req = Alloc {
                            root: h_client,
                            parent,
                            new: h_object_new,
                            class: 0x70,
                            flags: 0,
                        };
                        let rc =
                            self.server
                                .alloc(caller, &mut req, true, &mut vparams, &mut bound);
                        set_word(top, 8, req.new);
                        rc
                    } else {
                        // NV_CONTEXT_DMA_ALLOCATION_PARAMS (32 B):
                        // hSubDevice +0, flags +4, hMemory +8, pad +12, offset +16 (u64), limit +24 (u64).
                        let mut cparams = [0u8; 32];
                        set_word(&mut cparams, 0, h_subdevice);
                        set_word(&mut cparams, 4, flags);
                        set_word(&mut cparams, 8, h_memory);
                        set_quad(&mut cparams, 16, offset);
                        set_quad(&mut cparams, 24, limit);
                        let mut req = Alloc {
                            root: h_client,
                            parent,
                            new: h_object_new,
                            class: h_class,
                            flags: 0,
                        };
                        let rc =
                            self.server
                                .alloc(caller, &mut req, true, &mut cparams, &mut bound);
                        set_word(top, 8, req.new);
                        rc
                    }
                }
            }
            // 0x59 NV_ESC_RM_BIND_CONTEXT_DMA (`RmDeprecatedBindContextDma`): NVOS49_PARAMETERS (0x10 B, status at +0x0c).
            // Matches 580 `rmapi_deprecated_misc.c:RmDeprecatedBindContextDma`: promoted
            // `NV01_MEMORY_SYSTEM_DYNAMIC` (0x70) binds silently with OK; `NV01_CONTEXT_DMA` (0x0002)
            // requires a valid `hChannel` (+0x04) and returns NOT_SUPPORTED while hardware display
            // hash-table bind is unavailable.
            escape::RM_BIND_CONTEXT_DMA => {
                let h_client = word(top, 0);
                let h_channel = word(top, 4);
                let h_ctx_dma = word(top, 8);
                if self.server.client_owner(h_client) != Some(caller.owner) {
                    status::INVALID_CLIENT
                } else {
                    match self.server.object(h_client, h_ctx_dma) {
                        Some(obj) if obj.class == 0x70 => status::OK,
                        Some(obj) if obj.class == 0x0002 => {
                            if self.classes.is_channel(h_client, h_channel) {
                                status::NOT_SUPPORTED
                            } else {
                                status::INVALID_OBJECT_HANDLE
                            }
                        }
                        Some(_) => status::NOT_SUPPORTED,
                        None => status::OBJECT_NOT_FOUND,
                    }
                }
            }
            // Legacy config / I2C escapes (`_nv000638rm`..`_nv000656rm`).
            escape::RM_CONFIG_GET
            | escape::RM_CONFIG_SET
            | escape::RM_CONFIG_GET_EX
            | escape::RM_CONFIG_SET_EX
            | escape::RM_I2C_ACCESS => {
                let h_client = word(top, 0);
                if self.server.client_owner(h_client) != Some(caller.owner) {
                    status::INVALID_CLIENT
                } else {
                    status::NOT_SUPPORTED
                }
            }
            // 0x5f NV_ESC_RM_LOCKLESS_DIAGNOSTIC (0x3c34 B, status at +0x04): admin-only.
            escape::LOCKLESS_DIAGNOSTIC => {
                if !caller.admin {
                    status::INSUFFICIENT_PERMISSIONS
                } else {
                    status::NOT_SUPPORTED
                }
            }
            _ => return EOPNOTSUPP,
        };
        let Some(offset) = status_offset(escape, top.len()) else {
            return EINVAL;
        };
        set_word(top, offset, result.0);
        0
    }

    /// `NV_ESC_RM_CONTROL` on its normal path.
    fn control(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        caller: &Caller,
        file_owner: u64,
        request: &Control,
        params: &mut [u8],
        nested: &mut [u8],
        writes: &mut UserWrites,
    ) -> NvStatus {
        let mut neg_buf = [0u8; 64];
        let neg_slice = if request.cmd == client::CMD_BUILD_VERSION
            || request.cmd == client::CMD_BUILD_VERSION_V2
        {
            // Select the negotiated version from `file_owner` (the physical issuing file)
            // rather than `caller.owner` (which may be a registered control file) or
            // `request.client`'s owner, while preserving `Server::control_with_version`'s
            // RM handle ownership check on `caller.owner`.
            let len = self.copy_negotiated_version(file_owner, &mut neg_buf);
            (len > 0).then_some(&neg_buf[..len])
        } else {
            None
        };
        #[cfg(test)]
        let store = self
            .test_version_store
            .as_ref()
            .unwrap_or(client::global_version_store());
        #[cfg(not(test))]
        let store = client::global_version_store();
        if request.object == request.client
            && request.cmd != memory::CMD_ADDR_SPACE_TYPE
            && request.cmd != 0x275
        {
            if matches!(
                request.cmd,
                CMD_OS_UNIX_EXPORT_OBJECT_TO_FD
                    | CMD_OS_UNIX_IMPORT_OBJECT_FROM_FD
                    | CMD_OS_UNIX_GET_EXPORT_OBJECT_INFO
                    | CMD_OS_UNIX_CREATE_EXPORT_OBJECT_FD
                    | CMD_OS_UNIX_EXPORT_OBJECTS_TO_FD
                    | CMD_OS_UNIX_IMPORT_OBJECTS_FROM_FD
            ) {
                return self.handle_os_unix_fd_control(os, caller, request, params);
            }
            // Commands of the client object read the GPU table and no object state.
            self.server.control_with_version(
                caller,
                request,
                params,
                &self.gpus,
                &mut NoObjects,
                writes,
                store,
                neg_slice,
            )
        } else if matches!(
            request.cmd,
            crate::rmapi::pid_info::CMD_GET_PIDS | crate::rmapi::pid_info::CMD_GET_PID_INFO
        ) {
            self.handle_pid_control(caller, request, params)
        } else {
            let mut bound = Bound {
                classes: &mut self.classes,
                gpus: &mut self.gpus,
                os,
                engine,
                nested,
            };
            self.server.control_with_version(
                caller, request, params, &NoSystem, &mut bound, writes, store, neg_slice,
            )
        }
    }

    /// `NV2080_CTRL_CMD_GPU_GET_PIDS` (`0x2080_018d`) and `NV2080_CTRL_CMD_GPU_GET_PID_INFO`
    /// (`0x2080_018e`) on Pre-GSP GPUs (`#354`): answers `nvidia-smi` / NVML process queries
    /// directly from `Server` client PIDs, `GpuClasses` entries, and `memory::Table::video_usage`.
    #[inline(never)]
    fn handle_pid_control(
        &mut self,
        caller: &Caller,
        request: &Control,
        params: &mut [u8],
    ) -> NvStatus {
        use crate::rmapi::pid_info as pi;
        use crate::rmapi::server::ControlPlan;

        match self.server.control_plan(caller, request) {
            ControlPlan::Done(st) => return st,
            ControlPlan::Copy(_) => {}
        }
        let Some(subdev) = self.classes.find(request.client, request.object) else {
            return status::INVALID_OBJECT_HANDLE;
        };
        if subdev.kind != Kind::Subdevice {
            return status::NOT_SUPPORTED;
        }
        let gpu = subdev.gpu_id;
        match request.cmd {
            pi::CMD_GET_PIDS => {
                let query = match pi::pid_query(params) {
                    Ok(q) => q,
                    Err(st) => return st,
                };
                let mut count = 0usize;
                for entry in self.classes.entries() {
                    if entry.gpu_id != gpu {
                        continue;
                    }
                    let holds = match query {
                        pi::PidQuery::Subdevice => entry.kind == Kind::Subdevice,
                        pi::PidQuery::ChannelObject(class) => {
                            entry.kind == Kind::EngineObject
                                && self
                                    .server
                                    .object(entry.client, entry.handle)
                                    .is_some_and(|obj| obj.class == class)
                        }
                        pi::PidQuery::Nothing => false,
                    };
                    if holds {
                        let pid = self.server.client_pid(entry.client).unwrap_or(0);
                        count = pi::pids_add(params, count, pid);
                        if count == pi::GET_PIDS_MAX {
                            break;
                        }
                    }
                }
                pi::pids_finish(params, count);
                status::OK
            }
            pi::CMD_GET_PID_INFO => {
                let count = match pi::pid_info_begin(params) {
                    Ok(n) => n,
                    Err(st) => return st,
                };
                let server = &self.server;
                match self
                    .classes
                    .memory
                    .video_usage(gpu, |client, bytes, share| {
                        let pid = server.client_pid(client).unwrap_or(0);
                        pi::pid_info_add(params, count, pid, bytes, share);
                    }) {
                    Ok(()) => status::OK,
                    Err(st) => st,
                }
            }
            _ => status::NOT_SUPPORTED,
        }
    }

    /// `NV_ESC_ATTACH_GPUS_TO_FD` (`nv.c:2525`): validates and attaches GPU IDs to a
    /// `/dev/nvidiactl` file descriptor (once per file).
    #[inline(never)]
    fn attach_gpus_to_fd(&mut self, owner: u64, top: &[u8]) -> i32 {
        if top.is_empty() || !top.len().is_multiple_of(4) || owner == 0 {
            return EINVAL;
        }
        if self
            .exports
            .attached_owners
            .iter()
            .flatten()
            .any(|&o| o == owner)
        {
            return EINVAL;
        }
        let mut offset = 0;
        while offset < top.len() {
            let gpu_id = word(top, offset);
            if gpu_id != 0 && self.gpus.instance_of(gpu_id).is_none() {
                return EINVAL;
            }
            offset += 4;
        }
        crate::discard::status(self.exports.attached_owners.insert(owner));
        0
    }

    /// Resolves `h_device` to a GPU `device_instance` for OS_UNIX export controls
    /// (`_nv013833rm`): `h_device == 0` yields `0x20` (`NV0080_MAX_DEVICES`).
    fn export_device_instance(&self, client: u32, h_device: u32) -> Result<u32, NvStatus> {
        if h_device == 0 {
            return Ok(0x20);
        }
        let Some(entry) = self.classes.find(client, h_device) else {
            return Err(status::OBJECT_NOT_FOUND);
        };
        if entry.kind != Kind::Device {
            return Err(status::INVALID_PARAMETER);
        }
        Ok(self
            .gpus
            .instance_of(entry.gpu_id)
            .unwrap_or(entry.instance))
    }

    /// Initializes an `ExportFd` record on `fd_owner` (`_nv013833rm`).
    #[inline(never)]
    fn init_export_fd(
        &mut self,
        fd_owner: u64,
        client: u32,
        h_device: u32,
        max_objects: u16,
        metadata: Option<&[u8]>,
    ) -> NvStatus {
        if self.exports.find_fd(fd_owner).is_some() {
            return status::STATE_IN_USE;
        }
        let device_instance = match self.export_device_instance(client, h_device) {
            Ok(inst) => inst,
            Err(st) => return st,
        };
        let Some(slot_idx) = self.exports.fds.alloc_slot() else {
            return status::INSUFFICIENT_RESOURCES;
        };
        self.exports.fds[slot_idx] = Some(ExportFd {
            owner: fd_owner,
            device_instance,
            gpu_instance_id: u32::MAX,
            max_objects,
            metadata: [0; 64],
        });
        if let (Some(src), Some(fd_rec)) = (metadata, self.exports.fds[slot_idx].as_mut()) {
            let mut i = 0;
            while i < 64 && i < src.len() {
                fd_rec.metadata[i] = src[i];
                i += 1;
            }
        }
        status::OK
    }

    /// Snapshots `(client, h_object)` into export slot `(fd_owner, index)` (`_nv000759rm`).
    #[inline(never)]
    fn export_slot(&mut self, fd_owner: u64, index: u16, client: u32, h_object: u32) -> NvStatus {
        let Some((class, internal_class, high_priority)) =
            self.server.resource_meta(client, h_object)
        else {
            return status::OBJECT_NOT_FOUND;
        };
        let Some(entry) = self.classes.find(client, h_object) else {
            return status::OBJECT_NOT_FOUND;
        };
        let mem = if entry.kind == Kind::Memory {
            self.classes.memory.find(client, h_object)
        } else {
            None
        };
        let slot_idx = if let Some(existing) = self.exports.find_slot(fd_owner, index) {
            existing
        } else if let Some(free) = self.exports.slots.alloc_slot() {
            free
        } else {
            return status::INSUFFICIENT_RESOURCES;
        };
        if let Some(mem_obj) = mem {
            if !self.classes.memory.pin_export(mem_obj.gpu, mem_obj.backing) {
                return status::INSUFFICIENT_RESOURCES;
            }
        }
        if let Some(old_exp) = self.exports.slots[slot_idx].take() {
            if let Some(old_mem) = old_exp.mem {
                self.classes
                    .memory
                    .unpin_export(old_mem.gpu, old_mem.backing);
                if !self
                    .classes
                    .memory
                    .has_backing_ref(old_mem.gpu, old_mem.backing)
                {
                    self.classes.memory.release_video_scatter(old_mem.backing);
                }
            }
        }
        self.exports.slots[slot_idx] = Some(ExportedObject {
            fd_owner,
            index,
            class,
            internal_class,
            high_priority,
            entry,
            mem,
        });
        status::OK
    }

    /// Imports exported slot `(fd_owner, index)` into `(client, h_parent, h_object)` (`_nv000783rm`).
    #[inline(never)]
    fn import_slot(
        &mut self,
        caller: &Caller,
        fd_owner: u64,
        index: u16,
        dst_client: u32,
        dst_parent: u32,
        dst_handle: &mut u32,
    ) -> Result<u8, NvStatus> {
        let Some(slot_idx) = self.exports.find_slot(fd_owner, index) else {
            return Err(status::INVALID_PARAMETER);
        };
        let Some(exp) = self.exports.slots[slot_idx] else {
            return Err(status::INVALID_PARAMETER);
        };
        let obj = self.server.import_resource(
            caller,
            dst_client,
            dst_parent,
            dst_handle,
            exp.class,
            exp.internal_class,
            exp.high_priority,
        )?;
        let mut obj_type = 1u8;
        if let Some(mut mem) = exp.mem {
            obj_type = match mem.backing {
                Backing::Video { .. } => 1,
                Backing::System { .. } | Backing::UserPages { .. } => 2,
                _ => 1,
            };
            mem.client = obj.client;
            mem.handle = obj.handle;
            mem.duped = true;
            if self.classes.memory.insert(mem).is_err() {
                return Err(status::INSUFFICIENT_RESOURCES);
            }
        }
        let mut dup_entry = exp.entry;
        dup_entry.client = obj.client;
        dup_entry.handle = obj.handle;
        dup_entry.parent = obj.parent;
        if self.classes.insert_entry(dup_entry).is_err() {
            return Err(status::INSUFFICIENT_RESOURCES);
        }
        Ok(obj_type)
    }

    /// `NV0000_CTRL_CMD_OS_UNIX_*_FD` controls (`0x3d05`, `0x3d06`, `0x3d08`, `0x3d0a`, `0x3d0b`, `0x3d0c`).
    #[inline(never)]
    fn handle_os_unix_fd_control(
        &mut self,
        os: &dyn OsMemory,
        caller: &Caller,
        request: &Control,
        params: &mut [u8],
    ) -> NvStatus {
        if self.server.client_owner(request.client) != Some(caller.owner) {
            return status::INVALID_CLIENT;
        }
        match request.cmd {
            CMD_OS_UNIX_EXPORT_OBJECT_TO_FD => {
                if params.len() != 24 {
                    return status::INVALID_PARAM_STRUCT;
                }
                let obj_type = word(params, 0);
                let h_device = word(params, 4);
                let h_object = word(params, 12);
                let fd = word(params, 16) as i32;
                let flags = word(params, 20);
                if (flags & 1) != 0 || obj_type != 1 || fd == -1 {
                    return status::INVALID_PARAMETER;
                }
                let Some(fd_owner) = os.ctl_fd_owner(fd) else {
                    return status::INVALID_PARAMETER;
                };
                let st = self.init_export_fd(fd_owner, request.client, h_device, 1, None);
                if st != status::OK {
                    return st;
                }
                let st = self.export_slot(fd_owner, 0, request.client, h_object);
                if st != status::OK {
                    self.exports.purge_owner(fd_owner);
                }
                st
            }
            CMD_OS_UNIX_IMPORT_OBJECT_FROM_FD => {
                if params.len() != 20 {
                    return status::INVALID_PARAM_STRUCT;
                }
                let fd = word(params, 0) as i32;
                let obj_type = word(params, 4);
                let h_parent = word(params, 12);
                let mut h_object = word(params, 16);
                if obj_type != 1 || fd == -1 {
                    return status::INVALID_PARAMETER;
                }
                let Some(fd_owner) = os.ctl_fd_owner(fd) else {
                    return status::INVALID_PARAMETER;
                };
                let Some(fd_idx) = self.exports.find_fd(fd_owner) else {
                    return status::INVALID_PARAMETER;
                };
                if self.exports.fds[fd_idx].is_none_or(|f| f.max_objects == 0) {
                    return status::INVALID_PARAMETER;
                }
                match self.import_slot(caller, fd_owner, 0, request.client, h_parent, &mut h_object)
                {
                    Ok(_) => {
                        set_word(params, 16, h_object);
                        status::OK
                    }
                    Err(st) => st,
                }
            }
            CMD_OS_UNIX_GET_EXPORT_OBJECT_INFO => {
                if params.len() != 80 {
                    return status::INVALID_PARAM_STRUCT;
                }
                let fd = word(params, 0) as i32;
                if fd < 0 {
                    return status::INVALID_PARAMETER;
                }
                let Some(fd_owner) = os.ctl_fd_owner(fd) else {
                    return status::INVALID_PARAMETER;
                };
                let Some(fd_idx) = self.exports.find_fd(fd_owner) else {
                    return status::INVALID_PARAMETER;
                };
                let Some(info) = self.exports.fds[fd_idx] else {
                    return status::INVALID_PARAMETER;
                };
                set_word(params, 4, info.device_instance);
                set_word(params, 8, info.gpu_instance_id);
                let max_bytes = info.max_objects.to_le_bytes();
                params[12] = max_bytes[0];
                params[13] = max_bytes[1];
                let mut i = 0;
                while i < 64 {
                    params[14 + i] = info.metadata[i];
                    i += 1;
                }
                status::OK
            }
            CMD_OS_UNIX_CREATE_EXPORT_OBJECT_FD => {
                if params.len() != 76 {
                    return status::INVALID_PARAM_STRUCT;
                }
                let h_device = word(params, 0);
                let max_objects = u16::from_le_bytes([params[4], params[5]]);
                let fd = word(params, 72) as i32;
                if max_objects == 0 {
                    return status::INVALID_PARAMETER;
                }
                let Some(fd_owner) = os.ctl_fd_owner(fd) else {
                    return status::INVALID_PARAMETER;
                };
                self.init_export_fd(
                    fd_owner,
                    request.client,
                    h_device,
                    max_objects,
                    Some(&params[6..70]),
                )
            }
            CMD_OS_UNIX_EXPORT_OBJECTS_TO_FD => {
                if params.len() != 2128 {
                    return status::INVALID_PARAM_STRUCT;
                }
                let fd = word(params, 0) as i32;
                let h_device = word(params, 4);
                let max_objects = u16::from_le_bytes([params[8], params[9]]);
                let num_objects = u16::from_le_bytes([params[0x84c], params[0x84d]]);
                let index = u16::from_le_bytes([params[0x84e], params[0x84f]]);
                let Some(fd_owner) = os.ctl_fd_owner(fd) else {
                    return status::INVALID_PARAMETER;
                };
                if self.exports.find_fd(fd_owner).is_none() {
                    if max_objects == 0 {
                        return status::INVALID_PARAMETER;
                    }
                    let st = self.init_export_fd(
                        fd_owner,
                        request.client,
                        h_device,
                        max_objects,
                        Some(&params[10..74]),
                    );
                    if st != status::OK {
                        return st;
                    }
                }
                if num_objects > 512 {
                    return status::INVALID_PARAMETER;
                }
                let Some(fd_idx) = self.exports.find_fd(fd_owner) else {
                    return status::INVALID_PARAMETER;
                };
                let fd_max = self.exports.fds[fd_idx].map_or(0, |f| f.max_objects);
                if u32::from(index) + u32::from(num_objects) > u32::from(fd_max) {
                    return status::OUT_OF_RANGE;
                }
                let mut i = 0u16;
                while i < num_objects {
                    let h_obj = word(params, 0x4c + 4 * usize::from(i));
                    if h_obj != 0 {
                        let st = self.export_slot(fd_owner, index + i, request.client, h_obj);
                        if st != status::OK {
                            return st;
                        }
                    }
                    i += 1;
                }
                status::OK
            }
            CMD_OS_UNIX_IMPORT_OBJECTS_FROM_FD => {
                if params.len() != 652 {
                    return status::INVALID_PARAM_STRUCT;
                }
                let fd = word(params, 0) as i32;
                let h_parent = word(params, 4);
                let num_objects = u16::from_le_bytes([params[0x288], params[0x289]]);
                let index = u16::from_le_bytes([params[0x28a], params[0x28b]]);
                let Some(fd_owner) = os.ctl_fd_owner(fd) else {
                    return status::INVALID_PARAMETER;
                };
                let Some(fd_idx) = self.exports.find_fd(fd_owner) else {
                    return status::INVALID_PARAMETER;
                };
                if num_objects > 128 {
                    return status::INVALID_PARAMETER;
                }
                let fd_max = self.exports.fds[fd_idx].map_or(0, |f| f.max_objects);
                if u32::from(index) + u32::from(num_objects) > u32::from(fd_max) {
                    return status::OUT_OF_RANGE;
                }
                let mut i = 0u16;
                while i < num_objects {
                    let slot_idx = index + i;
                    if self.exports.find_slot(fd_owner, slot_idx).is_none() {
                        params[0x208 + usize::from(i)] = 0;
                    } else {
                        let mut h_obj = word(params, 8 + 4 * usize::from(i));
                        match self.import_slot(
                            caller,
                            fd_owner,
                            slot_idx,
                            request.client,
                            h_parent,
                            &mut h_obj,
                        ) {
                            Ok(obj_type) => {
                                set_word(params, 8 + 4 * usize::from(i), h_obj);
                                params[0x208 + usize::from(i)] = obj_type;
                            }
                            Err(st) => return st,
                        }
                    }
                    i += 1;
                }
                status::OK
            }
            _ => status::NOT_SUPPORTED,
        }
    }

    /// The file `owner` (of either node kind) was closed: its clients are freed.
    pub fn close(&mut self, owner: u64) -> usize {
        self.close_with(&mut NoOs, owner)
    }

    /// [`Self::close`] with the operating-system side that releases the clients' memory.
    pub fn close_with(&mut self, os: &mut dyn OsMemory, owner: u64) -> usize {
        self.close_full(os, &mut NoEngine, owner)
    }

    /// [`Self::close_with`] with the hardware side of the channel classes. The OS event
    /// records made through the file and those of the clients it owned are purged
    /// (`free_os_events` of `rm_cleanup_file_private`, `rm_client_free_os_events`).
    pub fn close_full(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        owner: u64,
    ) -> usize {
        for index in 0..self.classes.events.os.len() {
            if self.classes.events.os[index]
                .is_some_and(|record| self.server.client_owner(record.client) == Some(owner))
            {
                self.classes.events.os[index] = None;
            }
        }
        self.classes.events.purge_file(owner);
        // Unpin any exported memory backings held by this closing FD owner; release any
        // orphaned backing whose source handle was already freed before import.
        for slot in self.exports.slots.iter_mut() {
            if slot.is_some_and(|s| s.fd_owner == owner) {
                if let Some(exp) = slot.take() {
                    if let Some(mem) = exp.mem {
                        self.classes.memory.unpin_export(mem.gpu, mem.backing);
                        if !self.classes.memory.has_backing_ref(mem.gpu, mem.backing) {
                            self.classes.memory.release_video_scatter(mem.backing);
                            memory::release(&mem, os);
                        }
                    }
                }
            }
        }
        self.exports.purge_owner(owner);
        for slot in self.negotiated_versions.iter_mut() {
            if slot.is_some_and(|entry| entry.owner == owner) {
                *slot = None;
            }
        }
        self.server.for_each_client_of_owner(owner, |client| {
            self.gpu_nice.remove_client(client);
        });
        let mut bound = Bound {
            classes: &mut self.classes,
            gpus: &mut self.gpus,
            os,
            engine,
            nested: &mut [],
        };
        self.server.close_owner(owner, &mut bound)
    }

    /// A file of the device node with this minor number was opened. The first open
    /// attaches the GPU; in the original that open has run the PreInit pass before any
    /// client can see the GPU, so the class database is the swept one from then on.
    pub fn gpu_open(&mut self, minor: u32) -> Result<(), i32> {
        self.gpus.open(minor)?;
        if let Some(facts) = self
            .gpus
            .gpu_id_of_minor(minor)
            .and_then(|gpu_id| self.gpus.facts_mut(gpu_id))
        {
            facts.swept = true;
            // The original's open has also run KernelCE StateLoad by now; without the
            // registers its outcome is unknown.
            if facts.ce == CeState::NotLoaded {
                facts.ce = CeState::Unknown;
            }
        }
        Ok(())
    }

    /// Whether the GPU's attach-time registers (`class_db::REGISTERS`) are still to be
    /// read: any pre-GSP GPU (Maxwell, Pascal, Volta) whose display fuse has not been read yet.
    pub fn gpu_needs_attach_registers(&mut self, minor: u32) -> bool {
        self.gpus
            .gpu_id_of_minor(minor)
            .and_then(|gpu_id| self.gpus.facts_mut(gpu_id))
            .is_some_and(|facts| facts.is_pre_gsp() && facts.display_fuse.is_none())
    }

    /// The values the adapter read from [`ATTACH_REGISTERS`], in that order.
    pub fn gpu_attach_registers(
        &mut self,
        minor: u32,
        values: &[u32; ATTACH_REGISTERS.len()],
    ) -> Result<(), i32> {
        let facts = self
            .gpus
            .gpu_id_of_minor(minor)
            .and_then(|gpu_id| self.gpus.facts_mut(gpu_id))
            .ok_or(system::ENOENT)?;
        facts.display_fuse = Some(DisplayFuse {
            jtag: values[0],
            fuse: values[1],
        });
        let mut words = [0u32; kernel_ce::REGISTERS.len()];
        words.copy_from_slice(&values[2..2 + kernel_ce::REGISTERS.len()]);
        let mut fs_words = [0u32; 9];
        fs_words.copy_from_slice(&values[13..22]);
        facts.gr_fs = Some(crate::rmapi::gpu::GrFloorsweeping::from_registers(
            &fs_words,
        ));
        facts.ecc_enabled = (values[22] >> 20) != 0xbad && (values[22] & 1) != 0;
        let mut active_nvlink_mask = 0u32;
        for (link, &val) in values[23..29].iter().enumerate() {
            if (val >> 20) != 0xbad && (val & 0xff) == 3 {
                active_nvlink_mask |= 1u32 << link;
            }
        }
        facts.active_nvlink_mask = active_nvlink_mask;
        let arch = facts.arch();
        let mapping = if facts.pci_device_id == 0x15f8_10de
            && arch[..2] == [0x130, 0]
            && active_nvlink_mask == 0
            && CeMapping::gp100_topology_unreadable(&words)
        {
            // PCIe P100 on stock 580.178.04 reports async CE0/CE1 and dedicated GRCE2.
            // Publish one mapping for the CE caps and engine/class enumeration.
            Some(CeMapping::from_present_mask(0x07, 0))
        } else {
            CeMapping::from_registers_for_arch(arch, &words)
        };
        facts.ce = match mapping {
            Some(mapping) => CeState::Loaded(mapping),
            None => CeState::Unknown,
        };
        // ATTACH_REGISTERS[29] is NV_THERM_I2CS_SENSOR_00 (0x20400): integer °C in bits [8:0].
        let tsense = values[29];
        if (tsense >> 20) != 0xbad && tsense != u32::MAX {
            let c = (tsense & 0x1ff) as i32;
            if (1..=125).contains(&c) {
                facts.temp_celsius = c;
            }
        }
        facts.gpu_initialized = true;
        Ok(())
    }

    /// A file of the device node was released. With the last one the GPU is detached and
    /// every device bound to it is freed, whichever client owns it (the public
    /// `RmShutdownAdapter` deletes the devices of all clients before detaching the GPU).
    /// Returns the number of devices freed.
    pub fn gpu_release(&mut self, minor: u32) -> usize {
        self.gpu_release_with(&mut NoOs, minor)
    }

    /// [`Self::gpu_release`] with the operating-system side of memory objects.
    pub fn gpu_release_with(&mut self, os: &mut dyn OsMemory, minor: u32) -> usize {
        self.gpu_release_full(os, &mut NoEngine, minor)
    }

    /// [`Self::gpu_release_with`] with the hardware side of the channel classes.
    pub fn gpu_release_full(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        minor: u32,
    ) -> usize {
        let instance = self
            .gpus
            .gpu_id_of_minor(minor)
            .and_then(|gpu_id| self.gpus.instance_of(gpu_id));
        let Some(gpu_id) = self.gpus.release(minor) else {
            return 0;
        };
        // The original's shutdown ends in gpuStateDestroy, which empties the control cache
        // of the GPU instance.
        if let Some(instance) = instance {
            self.cache.flush(instance as u8);
        }
        self.detach_full(os, engine, gpu_id)
    }

    /// Frees the devices bound to `gpu_id` (the GPU is going away).
    pub fn detach(&mut self, gpu_id: u32) -> usize {
        self.detach_with(&mut NoOs, gpu_id)
    }

    /// [`Self::detach`] with the operating-system side of memory objects.
    pub fn detach_with(&mut self, os: &mut dyn OsMemory, gpu_id: u32) -> usize {
        self.detach_full(os, &mut NoEngine, gpu_id)
    }

    /// [`Self::detach_with`] with the hardware side of the channel classes.
    pub fn detach_full(
        &mut self,
        os: &mut dyn OsMemory,
        engine: &mut dyn Engine,
        gpu_id: u32,
    ) -> usize {
        self.gpu_nice.remove_gpu(gpu_id);
        let mut freed = 0;
        while let Some(device) = self.classes.device_on(gpu_id) {
            let mut bound = Bound {
                classes: &mut self.classes,
                gpus: &mut self.gpus,
                os: &mut *os,
                engine: &mut *engine,
                nested: &mut [],
            };
            if !self
                .server
                .free_object(device.client, device.handle, &mut bound)
            {
                // Forwarded GSP-RM devices live in `self.classes` without `self.server` entries.
                let _ = self.classes.remove_entry(device.client, device.handle);
            }
            freed += 1;
        }
        self.classes.remove_gpu(gpu_id);
        self.classes.channels.recover_retired_channels_with_memory(
            engine,
            &mut self.classes.memory,
            os,
            gpu_id,
        );
        freed
    }
}

#[cfg(test)]
mod version_negotiation_tests {
    use super::*;
    use nv_rs_abi::{RmApiVersion, Wire};

    fn caller_for(owner: u64) -> Caller {
        Caller {
            owner,
            pid: 0,
            admin: false,
            gpu_access: 0,
            pinned: false,
        }
    }

    fn read_cstr(bytes: &[u8]) -> &[u8] {
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        &bytes[..len]
    }

    fn run_version_ioctl(
        node: &mut ControlNode<0, 0>,
        owner: u64,
        control_node: bool,
        cmd: u32,
        text: &[u8],
    ) -> (i32, RmApiVersion) {
        let mut version_string = [0u8; 64];
        let copy_len = text.len().min(64);
        version_string[..copy_len].copy_from_slice(&text[..copy_len]);
        let req = RmApiVersion {
            cmd,
            reply: 0,
            version_string,
        };
        let mut buf = [0u8; 72];
        req.encode(&mut buf).unwrap();
        let call = Call {
            caller: caller_for(owner),
            escape: system::ESC_CHECK_VERSION_STR,
            control_node,
        };
        let mut writes = UserWrites::default();
        let rc = node.execute(&call, &mut buf, &mut [], &mut writes);
        let decoded = RmApiVersion::decode(&buf).unwrap();
        (rc, decoded)
    }

    fn alloc_root(node: &mut ControlNode<0, 0>, owner: u64, client: u32) {
        let mut top = [0u8; 48];
        set_word(&mut top, 0, client);
        set_word(&mut top, 4, 0);
        set_word(&mut top, 8, client);
        set_word(&mut top, 12, 0x41);
        let call = Call {
            caller: caller_for(owner),
            escape: escape::RM_ALLOC,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(node.execute(&call, &mut top, &mut [], &mut writes), 0);
        assert_eq!(word(&top, 40), 0);
    }

    fn query_build_version_v2(node: &mut ControlNode<0, 0>, owner: u64, client: u32) -> [u8; 1032] {
        let mut top = [0u8; 32];
        set_word(&mut top, 0, client);
        set_word(&mut top, 4, client);
        set_word(&mut top, 8, client::CMD_BUILD_VERSION_V2);
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        set_word(&mut top, 24, 1032);
        let mut params = [0u8; 1032];
        let call = Call {
            caller: caller_for(owner),
            escape: escape::RM_CONTROL,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(node.execute(&call, &mut top, &mut params, &mut writes), 0);
        assert_eq!(word(&top, 28), 0);
        params
    }

    fn query_build_version_v1(node: &mut ControlNode<0, 0>, owner: u64, client: u32) -> [u8; 64] {
        let mut top = [0u8; 32];
        set_word(&mut top, 0, client);
        set_word(&mut top, 4, client);
        set_word(&mut top, 8, client::CMD_BUILD_VERSION);
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        set_word(&mut top, 24, 40);
        let mut params = [0u8; 40];
        set_word(&mut params, 0, 0x50);
        for index in 0..3 {
            params[8 + 8 * index..16 + 8 * index]
                .copy_from_slice(&(0x2000u64 * (index as u64 + 1)).to_le_bytes());
        }
        let call = Call {
            caller: caller_for(owner),
            escape: escape::RM_CONTROL,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(node.execute(&call, &mut top, &mut params, &mut writes), 0);
        assert_eq!(word(&top, 28), 0);
        assert_eq!(writes.count, 3);
        let mut out = [0u8; 64];
        let text = writes.text(0);
        let copy_len = text.len().min(64);
        out[..copy_len].copy_from_slice(&text[..copy_len]);
        out
    }

    #[test]
    fn mixed_concurrent_clients_negotiate_without_colliding() {
        let mut node: ControlNode<0, 0> = ControlNode::new();
        node.configure_version_for_test(false, true, b"620.73.04");

        let owner_580 = 0x1001u64;
        let owner_620 = 0x1002u64;
        let owner_570 = 0x1003u64;

        // 580.178.04 client negotiates first, then 620.73.04 client, then 570.124.06 client.
        let (rc, dec) = run_version_ioctl(&mut node, owner_580, true, 0, b"580.178.04");
        assert_eq!(rc, 0);
        assert_eq!(dec.reply, 1);
        assert_eq!(read_cstr(&dec.version_string), b"580.178.04");

        let (rc, dec) = run_version_ioctl(&mut node, owner_620, true, 0, b"620.73.04");
        assert_eq!(rc, 0);
        assert_eq!(dec.reply, 1);
        assert_eq!(read_cstr(&dec.version_string), b"620.73.04");

        let (rc, dec) =
            run_version_ioctl(&mut node, owner_570, true, u32::from(b'1'), b"570.124.06");
        assert_eq!(rc, 0);
        assert_eq!(dec.reply, 1);
        assert_eq!(read_cstr(&dec.version_string), b"570.124.06");

        // Auto fallback tracks the most recently negotiated valid version.
        let mut global_ver = [0u8; 64];
        let global_len = node.active_version_for_test(&mut global_ver);
        assert_eq!(&global_ver[..global_len], b"570.124.06");

        // Each concurrent client still sees its own negotiated version across 0xd2 cmd='2', 0x13e, and 0x101.
        alloc_root(&mut node, owner_580, 0xc100_0001);
        alloc_root(&mut node, owner_620, 0xc200_0001);
        alloc_root(&mut node, owner_570, 0xc300_0001);

        for (owner, client, expected) in [
            (owner_580, 0xc100_0001u32, &b"580.178.04"[..]),
            (owner_620, 0xc200_0001u32, &b"620.73.04"[..]),
            (owner_570, 0xc300_0001u32, &b"570.124.06"[..]),
        ] {
            let (rc, qdec) = run_version_ioctl(&mut node, owner, true, u32::from(b'2'), b"");
            assert_eq!(rc, 0);
            assert_eq!(qdec.reply, 1);
            assert_eq!(read_cstr(&qdec.version_string), expected);

            let v2 = query_build_version_v2(&mut node, owner, client);
            assert_eq!(read_cstr(&v2[..256]), expected);

            let v1 = query_build_version_v1(&mut node, owner, client);
            assert_eq!(read_cstr(&v1), expected);
        }

        // Device-node 0xd2 is still rejected with EINVAL.
        let (rc, _) = run_version_ioctl(&mut node, owner_580, false, 0, b"580.178.04");
        assert_eq!(rc, EINVAL);

        // Closing one file removes only its per-file state.
        node.close(owner_580);
        let (rc, qdec) = run_version_ioctl(&mut node, owner_580, true, u32::from(b'2'), b"");
        assert_eq!(rc, 0);
        assert_eq!(read_cstr(&qdec.version_string), b"570.124.06");
        let v2_620 = query_build_version_v2(&mut node, owner_620, 0xc200_0001);
        assert_eq!(read_cstr(&v2_620[..256]), b"620.73.04");
    }

    #[test]
    fn control_node_rejects_garbage_and_enforces_strict_mode() {
        let mut node: ControlNode<0, 0> = ControlNode::new();
        node.configure_version_for_test(false, true, b"620.73.04");
        let owner = 0x2001u64;

        for bad in [&b""[..], b"XXXX", b"bad\x01"] {
            let (rc, dec) = run_version_ioctl(&mut node, owner, true, 0, bad);
            assert_eq!(rc, EINVAL);
            assert_eq!(dec.reply, 1);
            assert_eq!(read_cstr(&dec.version_string), b"620.73.04");
        }

        node.configure_version_for_test(true, false, b"580.178.04");
        let (rc, dec) = run_version_ioctl(&mut node, owner, true, 0, b"620.73.04");
        assert_eq!(rc, EINVAL);
        assert_eq!(dec.reply, 1);
        assert_eq!(read_cstr(&dec.version_string), b"580.178.04");

        let (rc, dec) = run_version_ioctl(&mut node, owner, true, 0, b"580.178.04");
        assert_eq!(rc, 0);
        assert_eq!(dec.reply, 1);
    }

    #[test]
    fn cross_file_0x101_uses_caller_owner_negotiated_version() {
        let mut node: ControlNode<0, 0> = ControlNode::new();
        node.configure_version_for_test(false, false, b"550.54.14");

        let owner_a = 0x3001u64;
        let owner_b = 0x3002u64;
        let owner_c = 0x3003u64;
        let client_a = 0xc100_0001u32;

        let (rc, _) = run_version_ioctl(&mut node, owner_a, true, 0, b"580.178.04");
        assert_eq!(rc, 0);
        let (rc, _) = run_version_ioctl(&mut node, owner_b, true, 0, b"620.73.04");
        assert_eq!(rc, 0);
        alloc_root(&mut node, owner_a, client_a);

        // File B querying 0x101 with File A's live client handle receives B's negotiated version.
        let v1_b = query_build_version_v1(&mut node, owner_b, client_a);
        assert_eq!(read_cstr(&v1_b), b"620.73.04");

        // Unnegotiated File C querying 0x101 with File A's handle falls back to the store default.
        let v1_c = query_build_version_v1(&mut node, owner_c, client_a);
        assert_eq!(read_cstr(&v1_c), b"550.54.14");

        // Legacy converter's client-handle existence check still rejects unknown handles.
        let mut top = [0u8; 32];
        set_word(&mut top, 0, 0xdead_beef);
        set_word(&mut top, 4, 0xdead_beef);
        set_word(&mut top, 8, client::CMD_BUILD_VERSION);
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        set_word(&mut top, 24, 40);
        let mut params = [0u8; 40];
        set_word(&mut params, 0, 0x50);
        let call = Call {
            caller: caller_for(owner_b),
            escape: escape::RM_CONTROL,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(node.execute(&call, &mut top, &mut params, &mut writes), 0);
        assert_eq!(word(&top, 28), status::INVALID_CLIENT.0);
    }

    #[test]
    fn negotiated_version_slot_alloc_failure_returns_enomem() {
        extern crate std;
        use crate::rmapi::slab::{RmAlloc, SlotStorage};

        struct CappedSlots<T, const N: usize>(std::vec::Vec<Option<T>>);
        impl<T, const N: usize> SlotStorage<T> for CappedSlots<T, N> {
            const EMPTY: Self = Self(std::vec::Vec::new());
            fn as_slice(&self) -> &[Option<T>] {
                self.0.as_slice()
            }
            fn as_mut_slice(&mut self) -> &mut [Option<T>] {
                self.0.as_mut_slice()
            }
            fn push_none(&mut self) -> Option<usize> {
                if self.0.len() >= N {
                    return None;
                }
                let idx = self.0.len();
                self.0.push(None);
                Some(idx)
            }
        }
        struct CappedAlloc<const N: usize>;
        impl<const N: usize> RmAlloc for CappedAlloc<N> {
            type Slots<T> = CappedSlots<T, N>;
            type Vec<T> = std::vec::Vec<T>;
        }

        let make_req = |cmd: u32, text: &[u8]| {
            let mut version_string = [0u8; 64];
            version_string[..text.len()].copy_from_slice(text);
            let mut buf = [0u8; 72];
            RmApiVersion {
                cmd,
                reply: 0,
                version_string,
            }
            .encode(&mut buf)
            .unwrap();
            buf
        };

        let mut node: ControlNode<0, 0, CappedAlloc<2>> = ControlNode::new();
        node.configure_version_for_test(false, true, b"620.73.04");

        let mut req1 = make_req(0, b"580.178.04");
        assert_eq!(node.check_version_str(0x4001, &mut req1), 0);

        let mut req2 = make_req(0, b"620.73.04");
        assert_eq!(node.check_version_str(0x4002, &mut req2), 0);

        // Updating an existing owner when the table is full must not allocate and must succeed.
        let mut req1_upd = make_req(0, b"570.124.06");
        assert_eq!(node.check_version_str(0x4001, &mut req1_upd), 0);

        // A new owner when no slot can be allocated fails with -ENOMEM (-12) WITHOUT
        // publishing the rejected version to the global auto fallback or modifying the buffer.
        let mut req3 = make_req(0, b"550.54.14");
        let req3_before = req3;
        assert_eq!(node.check_version_str(0x4003, &mut req3), -12);
        assert_eq!(req3, req3_before);

        // Unnegotiated owner still observes the previous auto fallback (`570.124.06`), not `550.54.14`.
        let mut q_unneg = make_req(u32::from(b'2'), b"");
        assert_eq!(node.check_version_str(0x4099, &mut q_unneg), 0);
        assert_eq!(
            read_cstr(&RmApiVersion::decode(&q_unneg).unwrap().version_string),
            b"570.124.06"
        );

        // Freeing one owner allows the retry to succeed and publish `550.54.14` to the auto fallback.
        node.close(0x4002);
        let mut req3_retry = make_req(0, b"550.54.14");
        assert_eq!(node.check_version_str(0x4003, &mut req3_retry), 0);
        let mut q_after = make_req(u32::from(b'2'), b"");
        assert_eq!(node.check_version_str(0x4099, &mut q_after), 0);
        assert_eq!(
            read_cstr(&RmApiVersion::decode(&q_after).unwrap().version_string),
            b"550.54.14"
        );

        // Existing owner retained its version.
        let mut q1 = make_req(u32::from(b'2'), b"");
        assert_eq!(node.check_version_str(0x4001, &mut q1), 0);
        assert_eq!(
            read_cstr(&RmApiVersion::decode(&q1).unwrap().version_string),
            b"570.124.06"
        );
    }

    #[test]
    fn build_version_0x101_size_query_survives_auto_version_growth() {
        let mut node: ControlNode<0, 0> = ControlNode::new();
        node.configure_version_for_test(false, true, b"580.178.04");
        let owner_a = 0x5001u64;
        let owner_b = 0x5002u64;
        let client_a = 0xc100_0001u32;
        alloc_root(&mut node, owner_a, client_a);

        // Unnegotiated owner_a queries 0x101 buffer size in auto mode -> gets 64-byte upper bound.
        let mut top = [0u8; 32];
        set_word(&mut top, 0, client_a);
        set_word(&mut top, 4, client_a);
        set_word(&mut top, 8, client::CMD_BUILD_VERSION);
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        set_word(&mut top, 24, 40);
        let mut size_params = [0u8; 40];
        let call = Call {
            caller: caller_for(owner_a),
            escape: escape::RM_CONTROL,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(
            node.execute(&call, &mut top, &mut size_params, &mut writes),
            0
        );
        assert_eq!(word(&top, 28), status::OK.0);
        let reported_size = word(&size_params, 0);
        assert_eq!(reported_size, 64);

        // Another file negotiates a maximum-length 63-byte version string.
        let long_ver = b"620.73.04.12345678901234567890123456789012345678901234567890123";
        assert_eq!(long_ver.len(), 63);
        let (rc, _) = run_version_ioctl(&mut node, owner_b, true, 0, long_ver);
        assert_eq!(rc, 0);

        // owner_a's write call using `reported_size` succeeds with the new 63-byte auto fallback.
        let mut write_params = [0u8; 40];
        set_word(&mut write_params, 0, reported_size);
        for index in 0..3 {
            write_params[8 + 8 * index..16 + 8 * index]
                .copy_from_slice(&(0x1000u64 * (index as u64 + 1)).to_le_bytes());
        }
        assert_eq!(
            node.execute(&call, &mut top, &mut write_params, &mut writes),
            0
        );
        assert_eq!(word(&top, 28), status::OK.0);
        assert_eq!(read_cstr(writes.text(0)), long_ver);
    }

    #[test]
    fn build_version_0x101_size_query_survives_fixed_permissive_renegotiation() {
        let mut node: ControlNode<0, 0> = ControlNode::new();
        node.configure_version_for_test(false, false, b"580.178.04");
        let owner = 0x5101u64;
        let client = 0xc100_0001u32;
        alloc_root(&mut node, owner, client);

        // Negotiate short version first, then query 0x101 size in fixed-permissive mode.
        let (rc, _) = run_version_ioctl(&mut node, owner, true, 0, b"580.178.04");
        assert_eq!(rc, 0);

        let mut top = [0u8; 32];
        set_word(&mut top, 0, client);
        set_word(&mut top, 4, client);
        set_word(&mut top, 8, client::CMD_BUILD_VERSION);
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        set_word(&mut top, 24, 40);
        let mut size_params = [0u8; 40];
        let call = Call {
            caller: caller_for(owner),
            escape: escape::RM_CONTROL,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(
            node.execute(&call, &mut top, &mut size_params, &mut writes),
            0
        );
        assert_eq!(word(&top, 28), status::OK.0);
        let reported_size = word(&size_params, 0);
        assert_eq!(reported_size, 64);

        // Same file renegotiates to a 63-byte version; size from earlier query must still fit.
        let long_ver = b"580.178.04.1234567890123456789012345678901234567890123456789012";
        assert_eq!(long_ver.len(), 63);
        let (rc, _) = run_version_ioctl(&mut node, owner, true, 0, long_ver);
        assert_eq!(rc, 0);

        let mut write_params = [0u8; 40];
        set_word(&mut write_params, 0, reported_size);
        for index in 0..3 {
            write_params[8 + 8 * index..16 + 8 * index]
                .copy_from_slice(&(0x1000u64 * (index as u64 + 1)).to_le_bytes());
        }
        assert_eq!(
            node.execute(&call, &mut top, &mut write_params, &mut writes),
            0
        );
        assert_eq!(word(&top, 28), status::OK.0);
        assert_eq!(read_cstr(writes.text(0)), long_ver);
    }

    #[test]
    fn registered_file_negotiation_and_close_do_not_clobber_target() {
        let mut node: ControlNode<0, 0> = ControlNode::new();
        node.configure_version_for_test(false, false, b"550.54.14");

        let owner_a = 0x6001u64;
        let owner_b = 0x6002u64;
        let client_a = 0xc100_0001u32;

        // Control file A negotiates 580.178.04 and allocates client_a.
        let (rc, _) = run_version_ioctl(&mut node, owner_a, true, 0, b"580.178.04");
        assert_eq!(rc, 0);
        alloc_root(&mut node, owner_a, client_a);

        // Control file B registered to control file A (caller.owner = owner_a, file_owner = owner_b)
        // negotiates 620.73.04 via 0xd2.
        let mut ver_req = [0u8; 72];
        let mut version_string = [0u8; 64];
        version_string[..b"620.73.04".len()].copy_from_slice(b"620.73.04");
        RmApiVersion {
            cmd: 0,
            reply: 0,
            version_string,
        }
        .encode(&mut ver_req)
        .unwrap();
        let reg_ver_call = Call {
            caller: caller_for(owner_a),
            escape: system::ESC_CHECK_VERSION_STR,
            control_node: true,
        };
        let mut writes = UserWrites::default();
        assert_eq!(
            node.execute_with_file_owner(
                &reg_ver_call,
                owner_b,
                &mut ver_req,
                &mut [],
                &mut writes
            ),
            0
        );

        // File A still retains 580.178.04 across 0xd2 query, 0x13e, and 0x101.
        let (rc, q_a) = run_version_ioctl(&mut node, owner_a, true, u32::from(b'2'), b"");
        assert_eq!(rc, 0);
        assert_eq!(read_cstr(&q_a.version_string), b"580.178.04");
        assert_eq!(
            read_cstr(&query_build_version_v2(&mut node, owner_a, client_a)[..256]),
            b"580.178.04"
        );
        assert_eq!(
            read_cstr(&query_build_version_v1(&mut node, owner_a, client_a)),
            b"580.178.04"
        );

        // File B querying 0x13e on A's client handle (using registered owner_a for handle
        // ownership and physical owner_b for version lookup) sees B's 620.73.04.
        let mut top_v2 = [0u8; 32];
        set_word(&mut top_v2, 0, client_a);
        set_word(&mut top_v2, 4, client_a);
        set_word(&mut top_v2, 8, client::CMD_BUILD_VERSION_V2);
        top_v2[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        set_word(&mut top_v2, 24, 1032);
        let mut params_v2 = [0u8; 1032];
        let reg_ctrl_call = Call {
            caller: caller_for(owner_a),
            escape: escape::RM_CONTROL,
            control_node: true,
        };
        assert_eq!(
            node.execute_with_file_owner(
                &reg_ctrl_call,
                owner_b,
                &mut top_v2,
                &mut params_v2,
                &mut writes
            ),
            0
        );
        assert_eq!(word(&top_v2, 28), status::OK.0);
        assert_eq!(read_cstr(&params_v2[..256]), b"620.73.04");

        // Closing file B (physical owner_b) leaves file A's negotiated version and client intact.
        assert_eq!(node.close(owner_b), 0);
        let (rc, q_a_after) = run_version_ioctl(&mut node, owner_a, true, u32::from(b'2'), b"");
        assert_eq!(rc, 0);
        assert_eq!(read_cstr(&q_a_after.version_string), b"580.178.04");
        assert_eq!(
            read_cstr(&query_build_version_v2(&mut node, owner_a, client_a)[..256]),
            b"580.178.04"
        );
    }

    #[test]
    fn detach_gpu_zero_preserves_other_gpu_tsg_tracking() {
        let mut node = ControlNode::<16, 16>::new();
        let _ = node
            .gpu_nice
            .register_tsg(
                1001,
                10,
                1000,
                b"app0",
                false,
                0,
                0,
                0xc1d0_0001,
                0x10,
                0,
                1,
            )
            .unwrap();
        let _ = node
            .gpu_nice
            .register_tsg(
                1002,
                20,
                1000,
                b"app1",
                false,
                0,
                1,
                0xc1d0_0002,
                0x10,
                0,
                1,
            )
            .unwrap();
        assert_eq!(node.gpu_nice.active_tsg_count(), 2);

        let _ = node.detach(0);
        assert_eq!(node.gpu_nice.active_tsg_count(), 1);
        assert_eq!(node.gpu_nice.active_pid_count(), 1);
        assert_eq!(node.gpu_nice.pid_summary(0).unwrap().pid, 1002);
    }

    #[test]
    fn legacy_forwarded_device_routes_child_tsg_and_cleans_up_on_close() {
        let mut node = ControlNode::<0, 0>::new();
        let owner = 0x1000u64;
        let client = 0xc1d0_0001u32;
        let dev = 0x0080_0001u32;
        let tsg = 0xa06c_0001u32;
        let gpu_id = 0x0000_0100u32;
        alloc_root(&mut node, owner, client);

        node.classes
            .insert_entry(crate::rmapi::gpu::Entry {
                client,
                handle: dev,
                parent: client,
                kind: crate::rmapi::gpu::Kind::Device,
                gpu_id,
                instance: 0,
                cache_instance: None,
                watchdog: crate::rmapi::providers::kernel_rc::Requests::default(),
                va_mode: 0,
                va_plain: false,
                ctx_dma_offset: 0,
            })
            .unwrap();

        let mut top = [0u8; 48];
        set_word(&mut top, 0, client);
        set_word(&mut top, 4, dev);
        set_word(&mut top, 8, tsg);
        set_word(&mut top, 12, 0xa06c);
        assert_eq!(node.escape_target_gpu_id(0x2b, &top, &[]), Some(gpu_id));

        assert_eq!(node.close(owner), 1);
        assert!(node.classes.find(client, dev).is_none());
    }
}
