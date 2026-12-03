//! Full selected020153 constructor control/store program in checked Rust.
//! Image addresses are retained owner metadata, never native pointers. The
//! producer borrows actual preexisting object images and mandatory small
//! services. Completion is not a published/initialized GPU or a live pool.
use super::{
    clock_cache::PartitionQuery,
    clock_factory::Level,
    clock_inputs::{self, CacheServices},
    registers::RegisterIo,
};
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy)]
enum Expression {
    Const(u64),
    Var(usize),
    Read(usize, u8, bool),
    Cast(usize, u8, bool),
    Call(u8, &'static [usize]),
    Neg(usize, u8, bool),
    Add(usize, usize, u8, bool),
    Mul(usize, usize, u8, bool),
    And(usize, usize, u8, bool),
    Or(usize, usize, u8, bool),
    Shl(usize, usize, u8, bool),
    Eq(usize, usize, u8, bool),
    Ne(usize, usize, u8, bool),
    Lt(usize, usize, u8, bool),
    BoolOr(usize, usize, u8, bool),
}
#[derive(Clone, Copy)]
enum Operation {
    SetVar(usize, usize, u8, bool),
    Store(usize, u8, usize),
    ObjectHeader(usize, u8, usize),
    NodeHeader(usize, u8, usize),
    HeaderSlot18(usize, u8, usize),
    Eval(usize),
    Goto(usize),
    Branch(usize, usize, usize),
    Return,
}
include!("clock_level_program.rs");
const INVALID: NvStatus = NvStatus(0x40);
const SCRATCH: u64 = 0xff00000000000000;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Images {
    pub gpu: u64,
    pub clock: u64,
    pub level: u64,
    pub parent: Option<u64>,
    pub cache: u64,
}
pub trait Io: CacheServices + RegisterIo {
    /// Verify actual owner affinity, retained writable level/cache/ClockManager
    /// images and readable GPU/parent images before their first mutation.
    fn validate_images(&mut self, images: Images, level: Level) -> Result<(), NvStatus>;
    /// Width is8/16/32/64 bits. Must reject absent/out-of-range/unowned memory,
    /// retain alias identity and preserve partial writes. No zero-fill fallback.
    fn load(&mut self, address: u64, width: u8) -> Result<u64, NvStatus>;
    fn store(&mut self, address: u64, width: u8, value: u64) -> Result<(), NvStatus>;
    /// Existing concrete clock_inputs::Tables lookup on this actual clock owner;
    /// unknown nonnull tables must fail, not return an observed None.
    fn table_lookup_020418(&mut self, clock: u64, index: u32) -> Result<Option<u64>, NvStatus>;
    fn log_047869(&mut self, args: &[u64]) -> Result<(), NvStatus>;
    fn diagnostic_046745(&mut self, site: u32) -> Result<(), NvStatus>;
    fn clock_assert_020158(&mut self) -> Result<(), NvStatus>;
}
/// Only produced after the entire original body returns, including native
/// constructors and all diagnostics/providers. Private fields prevent callers
/// from substituting the earlier native helper subset as a completed level.
#[derive(Debug)]
pub struct ConstructedLevel {
    images: Images,
    level: Level,
    journal: Option<(usize, usize)>,
    nodes: Option<(usize, usize)>,
}
impl ConstructedLevel {
    pub fn images(&self) -> Images {
        self.images
    }
    pub fn node_range(&self) -> Option<(usize, usize)> {
        self.nodes
    }
    pub fn journal_range(&self) -> Option<(usize, usize)> {
        self.journal
    }
    pub fn level(&self) -> Level {
        self.level
    }
}
/// Actual executed header-construction event, not a candidate-offset inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConstructedObject {
    pub address: u64,
    pub header: u64,
}
pub struct Journal<'a> {
    slots: &'a mut [Option<ConstructedObject>],
    len: usize,
    nodes: Option<&'a mut [Option<ConstructedObject>]>,
    node_len: usize,
}
impl<'a> Journal<'a> {
    pub fn bind(slots: &'a mut [Option<ConstructedObject>]) -> Result<Self, NvStatus> {
        if slots.iter().any(Option::is_some) {
            return Err(INVALID);
        }
        Ok(Self {
            slots,
            len: 0,
            nodes: None,
            node_len: 0,
        })
    }
    pub fn with_nodes(
        slots: &'a mut [Option<ConstructedObject>],
        nodes: &'a mut [Option<ConstructedObject>],
    ) -> Result<Self, NvStatus> {
        if nodes.iter().any(Option::is_some) {
            return Err(INVALID);
        }
        let mut journal = Self::bind(slots)?;
        journal.nodes = Some(nodes);
        Ok(journal)
    }
    pub fn node_entries(&self) -> Option<impl Iterator<Item = ConstructedObject> + '_> {
        self.nodes
            .as_ref()
            .map(|nodes| nodes[..self.node_len].iter().filter_map(|entry| *entry))
    }
    fn record_node(&mut self, address: u64, header: u64) -> Result<(), NvStatus> {
        let Some(nodes) = self.nodes.as_mut() else {
            return Ok(());
        };
        if let Some(entry) = nodes[..self.node_len]
            .iter_mut()
            .find(|entry| entry.is_some_and(|entry| entry.address == address))
        {
            *entry = Some(ConstructedObject { address, header });
            return Ok(());
        }
        *nodes
            .get_mut(self.node_len)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)? = Some(ConstructedObject { address, header });
        self.node_len += 1;
        Ok(())
    }
    pub fn entries(&self) -> impl Iterator<Item = ConstructedObject> + '_ {
        self.slots[..self.len].iter().filter_map(|entry| *entry)
    }
    fn record(&mut self, address: u64, header: u64) -> Result<(), NvStatus> {
        if let Some(entry) = self.slots[..self.len]
            .iter_mut()
            .find(|entry| entry.is_some_and(|entry| entry.address == address))
        {
            *entry = Some(ConstructedObject { address, header });
            return Ok(());
        }
        let slot = self
            .slots
            .get_mut(self.len)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        *slot = Some(ConstructedObject { address, header });
        self.len += 1;
        Ok(())
    }
}
/// A failed producer remains quarantined; no retry can interpret a partial
/// object/header or temporary callback change as a completed constructor.
pub struct Producer<'a, 'storage, B: Io> {
    io: &'a mut B,
    failed: Option<NvStatus>,
    journal: Option<&'a mut Journal<'storage>>,
    next_level: u8,
    binding: Option<(u64, u64, u64)>,
}
impl<'a, 'storage, B: Io> Producer<'a, 'storage, B> {
    pub fn new(io: &'a mut B) -> Self {
        Self {
            io,
            failed: None,
            journal: None,
            next_level: 0,
            binding: None,
        }
    }
    pub fn with_journal(io: &'a mut B, journal: &'a mut Journal<'storage>) -> Self {
        Self {
            io,
            failed: None,
            journal: Some(journal),
            next_level: 0,
            binding: None,
        }
    }
    pub(crate) fn source(&mut self) -> &mut B {
        self.io
    }
    pub(crate) fn into_parts(self) -> Result<(&'a mut B, &'a mut Journal<'storage>), NvStatus> {
        if self.failed.is_some() || self.next_level != 8 {
            return Err(INVALID);
        }
        Ok((self.io, self.journal.ok_or(INVALID)?))
    }
    pub fn failed(&self) -> Option<NvStatus> {
        self.failed
    }
    pub fn construct(
        &mut self,
        images: Images,
        level: Level,
    ) -> Result<ConstructedLevel, NvStatus> {
        if self.failed.is_some() {
            return Err(INVALID);
        }
        let result = if level.index != self.next_level
            || self
                .binding
                .is_some_and(|binding| binding != (images.gpu, images.clock, images.cache))
        {
            Err(INVALID)
        } else {
            self.execute(images, level)
        };
        if let Err(cause) = result {
            self.failed = Some(cause);
        } else {
            self.next_level += 1;
            self.binding = Some((images.gpu, images.clock, images.cache));
        }
        result
    }
    fn execute(&mut self, images: Images, level: Level) -> Result<ConstructedLevel, NvStatus> {
        let parent = level
            .predecessor
            .map(|offset| images.cache.checked_add(offset as u64).ok_or(INVALID))
            .transpose()?;
        if level.index >= 8
            || level.offset != 0x910 + usize::from(level.index) * 0x5370
            || images.gpu == 0
            || images.clock == 0
            || images.level == 0
            || images.cache == 0
            || images.level
                != images
                    .cache
                    .checked_add(level.offset as u64)
                    .ok_or(INVALID)?
            || images.parent != parent
            || level.predecessor
                != if level.index == 0 {
                    None
                } else {
                    Some(level.offset - 0x5370)
                }
        {
            return Err(INVALID);
        }
        self.io.validate_images(images, level)?;
        let start = self.journal.as_ref().map(|journal| journal.len);
        let node_start = self
            .journal
            .as_ref()
            .and_then(|journal| journal.nodes.as_ref().map(|_| journal.node_len));
        let mut run = Run {
            io: self.io,
            locals: [None; LOCAL_COUNT],
            scratch: [None; 128],
            journal: self.journal.as_deref_mut(),
        };
        for (index, value) in [
            (VAR_PARAM_1, images.gpu),
            (VAR_PARAM_2, images.clock),
            (VAR_PARAM_3, images.level),
            (VAR_PARAM_4, images.parent.unwrap_or(0)),
            (VAR_PARAM_5, images.cache),
            (VAR_UNAFF_RBP, SCRATCH + 0x70),
        ] {
            run.locals[index] = Some(value);
        }
        run.execute()?;
        let journal = start.map(|start| {
            (
                start,
                run.journal.as_ref().map_or(start, |journal| journal.len),
            )
        });
        let nodes = node_start.map(|start| {
            (
                start,
                run.journal
                    .as_ref()
                    .map_or(start, |journal| journal.node_len),
            )
        });
        Ok(ConstructedLevel {
            images,
            level,
            journal,
            nodes,
        })
    }
}
struct Run<'a, 'journal, B: Io> {
    io: &'a mut B,
    locals: [Option<u64>; LOCAL_COUNT],
    scratch: [Option<u8>; 128],
    journal: Option<&'a mut Journal<'journal>>,
}
fn narrow(value: u64, width: u8, signed: bool) -> u64 {
    if width == 64 {
        return value;
    }
    let mask = (1_u64 << width) - 1;
    let value = value & mask;
    if signed && value & (1_u64 << (width - 1)) != 0 {
        value | !mask
    } else {
        value
    }
}
impl<B: Io> Run<'_, '_, B> {
    fn read(&mut self, address: u64, width: u8, signed: bool) -> Result<u64, NvStatus> {
        let value = if address >= SCRATCH {
            let offset = usize::try_from(address - SCRATCH).map_err(|source| {
                crate::note::mapped("src/nvidia/src/gpu/clock_level.rs:326", INVALID, source)
            })?;
            let cells = self
                .scratch
                .get(offset..offset.checked_add(usize::from(width / 8)).ok_or(INVALID)?)
                .ok_or(INVALID)?;
            let mut value = 0;
            for (i, byte) in cells.iter().enumerate() {
                value |= u64::from(byte.ok_or(INVALID)?) << (i * 8);
            }
            value
        } else {
            self.io.load(address, width)?
        };
        Ok(narrow(value, width, signed))
    }
    fn write(&mut self, address: u64, width: u8, value: u64) -> Result<(), NvStatus> {
        let value = narrow(value, width, false);
        if address >= SCRATCH {
            let offset = usize::try_from(address - SCRATCH).map_err(|source| {
                crate::note::mapped("src/nvidia/src/gpu/clock_level.rs:344", INVALID, source)
            })?;
            let cells = self
                .scratch
                .get_mut(offset..offset.checked_add(usize::from(width / 8)).ok_or(INVALID)?)
                .ok_or(INVALID)?;
            for (i, byte) in cells.iter_mut().enumerate() {
                *byte = Some((value >> (i * 8)) as u8);
            }
            Ok(())
        } else {
            self.io.store(address, width, value)
        }
    }
    fn expr(&mut self, index: usize) -> Result<u64, NvStatus> {
        let node = *EXPRESSIONS.get(index).ok_or(INVALID)?;
        match node {
            Expression::Const(value) => Ok(value),
            Expression::Var(i) => self.locals.get(i).and_then(|v| *v).ok_or(INVALID),
            Expression::Read(a, w, s) => {
                let address = self.expr(a)?;
                self.read(address, w, s)
            }
            Expression::Cast(a, w, s) => Ok(narrow(self.expr(a)?, w, s)),
            Expression::Call(call, args) => {
                let mut values = [0_u64; 5];
                if args.len() > values.len() {
                    return Err(INVALID);
                }
                for (i, arg) in args.iter().enumerate() {
                    values[i] = self.expr(*arg)?;
                }
                self.call(call, &values[..args.len()])
            }
            Expression::Neg(a, w, s) => Ok(narrow(self.expr(a)?.wrapping_neg(), w, s)),
            Expression::BoolOr(a, b, w, s) => {
                let value = self.expr(a)? != 0 || self.expr(b)? != 0;
                Ok(narrow(u64::from(value), w, s))
            }
            Expression::Add(a, b, w, s)
            | Expression::Mul(a, b, w, s)
            | Expression::And(a, b, w, s)
            | Expression::Or(a, b, w, s)
            | Expression::Shl(a, b, w, s)
            | Expression::Eq(a, b, w, s)
            | Expression::Ne(a, b, w, s)
            | Expression::Lt(a, b, w, s) => {
                let a = self.expr(a)?;
                let b = self.expr(b)?;
                let value = match node {
                    Expression::Add(..) => a.wrapping_add(b),
                    Expression::Mul(..) => a.wrapping_mul(b),
                    Expression::And(..) => a & b,
                    Expression::Or(..) => a | b,
                    Expression::Shl(..) => {
                        a.wrapping_shl((b & if w == 64 { 63 } else { 31 }) as u32)
                    }
                    Expression::Eq(..) => u64::from(a == b),
                    Expression::Ne(..) => u64::from(a != b),
                    Expression::Lt(..) => u64::from(a < b),
                    _ => return Err(INVALID),
                };
                Ok(narrow(value, w, s))
            }
        }
    }
    fn apply_header(&mut self, address: u64, template: u64) -> Result<(), NvStatus> {
        let header = PROGRAM_HEADERS
            .iter()
            .find(|(id, _)| *id == template)
            .map(|(_, header)| *header)
            .ok_or(INVALID)?;
        for (i, value) in header.into_iter().enumerate() {
            self.write(address + i as u64 * 8, 64, value)?;
        }
        if let Some(journal) = self.journal.as_mut() {
            journal.record(address, template)?;
        }
        Ok(())
    }
    fn call(&mut self, call: u8, args: &[u64]) -> Result<u64, NvStatus> {
        match call {
            0 => self.io.clock_assert_020158()?,
            1 => {
                let mask = self.io.memory_engine_mask_8c0()?;
                self.write(args[2], 64, mask)?;
            }
            2 => {
                let owners = self.io.capture_partition_owners()?;
                match clock_inputs::partition_mask(owners, self.io)? {
                    PartitionQuery::Value(value) => self.write(args[2], 32, u64::from(value))?,
                    PartitionQuery::ProviderFailure(status) => return Ok(u64::from(status.0)),
                }
            }
            3 => self.io.log_047869(args)?,
            4 => self.io.diagnostic_046745(args[0] as u32)?,
            5 => return self.read(args[0].checked_add(0x4384).ok_or(INVALID)?, 32, false),
            6 => {
                return Ok(self
                    .io
                    .table_lookup_020418(args[0], args[1] as u32)?
                    .unwrap_or(0))
            }
            7 => {
                let a = args[0];
                self.apply_header(a, TEMPLATE_021326)?;
                let parent = self.read(a + 0x40, 64, false)?;
                if parent == 0 {
                    self.write(a + 0x50, 64, 0xffffffff00000000)?;
                    self.write(a + 0x58, 32, 0)?;
                    let boot = self.io.read32(0x101000)?;
                    self.write(a + 0x50, 32, if boot & 64 == 0 { 27000 } else { 25000 })?;
                } else {
                    let word = self.read(parent + 0x50, 64, false)?;
                    self.write(a + 0x50, 64, word)?;
                    let word = self.read(parent + 0x58, 32, false)?;
                    self.write(a + 0x58, 32, word)?;
                }
            }
            8 => {
                let a = args[0];
                let parent = self.read(a + 0x40, 64, false)?;
                self.apply_header(
                    a,
                    if parent == 0 {
                        TEMPLATE_021357
                    } else {
                        TEMPLATE_021342
                    },
                )?;
                self.write(a + 0x50, 64, 0xffffffff00000000)?;
                self.write(a + 0x58, 32, 0)?;
            }
            _ => return Err(INVALID),
        }
        Ok(0)
    }
    fn execute(&mut self) -> Result<(), NvStatus> {
        let mut pc = 0;
        // Every supported original path is acyclic; this independent safety
        // ceiling bounds malformed generated state without pretending success.
        for _ in 0..20000 {
            let operation = *OPERATIONS.get(pc).ok_or(INVALID)?;
            pc += 1;
            match operation {
                Operation::SetVar(i, value, w, s) => {
                    let value = narrow(self.expr(value)?, w, s);
                    *self.locals.get_mut(i).ok_or(INVALID)? = Some(value);
                }
                Operation::NodeHeader(address, width, value) => {
                    let address = self.expr(address)?;
                    let header = self.expr(value)?;
                    self.write(address, width, header)?;
                    if let Some(journal) = self.journal.as_mut() {
                        journal.record_node(address, header)?;
                    }
                }
                Operation::ObjectHeader(address, width, value) => {
                    let address = self.expr(address)?;
                    let header = self.expr(value)?;
                    self.write(address, width, header)?;
                    if let Some(journal) = self.journal.as_mut() {
                        journal.record(address, header)?;
                    }
                }
                Operation::Store(address, width, value) => {
                    let address = self.expr(address)?;
                    let value = self.expr(value)?;
                    self.write(address, width, value)?;
                }
                Operation::HeaderSlot18(address, width, _source) => {
                    let address = self.expr(address)?;
                    let template = self.read(address.checked_sub(24).ok_or(INVALID)?, 64, false)?;
                    let value = PROGRAM_HEADERS
                        .iter()
                        .find(|(id, _)| *id == template)
                        .map(|(_, header)| header[3])
                        .ok_or(INVALID)?;
                    self.write(address, width, value)?;
                }
                Operation::Eval(value) => {
                    self.expr(value)?;
                }
                Operation::Goto(target) => pc = target,
                Operation::Branch(condition, yes, no) => {
                    pc = if self.expr(condition)? != 0 { yes } else { no }
                }
                Operation::Return => return Ok(()),
            }
        }
        Err(INVALID)
    }
}

pub(crate) fn original_header(address: u64) -> Option<[u64; 8]> {
    PROGRAM_HEADERS
        .iter()
        .find(|(id, _)| *id == address)
        .map(|(_, header)| *header)
}
pub(crate) fn noop_address() -> u64 {
    0x0616f810 + 0x1d9d70
}
pub(crate) fn fixed_addresses() -> [u64; 3] {
    [
        0x0616f810 + 0x1d9cb0,
        0x0616f810 + 0x1fd7e0,
        0x0616f810 + 0x1d9b20,
    ]
}

pub(crate) fn known_node_header(address: u64) -> bool {
    NODE_HEADERS.contains(&address)
}

#[cfg(test)]
pub(crate) mod tests {
    extern crate std;
    use super::super::{
        clock_inputs::{ObjectOwner, PartitionIo, PartitionOwners},
        gv100::power::FusePolicy,
    };
    use super::*;
    use core::num::{NonZeroU32, NonZeroU64};
    use std::{vec, vec::Vec};
    pub(crate) const GPU: u64 = 0x24000000;
    pub(crate) const CLOCK: u64 = GPU + 0x10000;
    pub(crate) const MEMORY: u64 = GPU + 0x20000;
    pub(crate) const DISPLAY: u64 = GPU + 0x30000;
    pub(crate) const POOL: u64 = GPU + 0x40000;
    pub(crate) const TABLE: u64 = GPU + 0x80000;
    pub(crate) struct FactoryVector {
        pub(crate) word: u32,
        pub(crate) present: bool,
        pub(crate) failure: bool,
        pub(crate) seed: u32,
        pub(crate) pattern: u8,
        pub(crate) hashes: [u64; 8],
    }
    include!("clock_level_original_vectors.rs");
    pub(crate) struct Backend {
        pub(crate) memory: Vec<u8>,
        pub(crate) seed: u32,
        pub(crate) failure: bool,
        pub(crate) fail_store: Option<usize>,
        pub(crate) stores: usize,
        pub(crate) reads: Vec<u32>,
    }
    fn nz(v: u32) -> NonZeroU32 {
        NonZeroU32::new(v).unwrap()
    }
    fn owner(v: u64) -> ObjectOwner {
        ObjectOwner {
            gpu: nz(1),
            identity: NonZeroU64::new(v).unwrap(),
        }
    }
    impl PartitionIo for Backend {
        fn gpu_owner(&self) -> NonZeroU32 {
            nz(1)
        }
        fn fuse_query_118(&mut self, _fuse: ObjectOwner, key: u32) -> Result<FusePolicy, NvStatus> {
            assert_eq!(key, 0xff000035);
            Ok(if self.failure {
                FusePolicy::ProviderFailure(NvStatus(0x51))
            } else {
                FusePolicy::Value(0)
            })
        }
        fn bus_count_664(&mut self, _bus: ObjectOwner) -> Result<u32, NvStatus> {
            Ok(6)
        }
        fn query_failure_diagnostic(&mut self, _status: NvStatus) -> Result<(), NvStatus> {
            Ok(())
        }
        fn zero_count_diagnostic(&mut self) -> Result<(), NvStatus> {
            panic!("not part of scripted originalfactory vector")
        }
    }
    impl CacheServices for Backend {
        fn capture_partition_owners(&mut self) -> Result<PartitionOwners, NvStatus> {
            PartitionOwners::bind(nz(1), owner(10), owner(20))
        }
        fn memory_engine_mask_8c0(&mut self) -> Result<u64, NvStatus> {
            Ok(1_u64 << (self.seed % 64))
        }
        fn cache_query_failure_diagnostic(&mut self, _status: NvStatus) -> Result<(), NvStatus> {
            Ok(())
        }
    }
    impl RegisterIo for Backend {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            self.reads.push(offset);
            assert_eq!(offset, 0x101000);
            Ok(self.seed.wrapping_mul(0x9e3779b9))
        }
        fn write32(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
            panic!("factory never writes hardware")
        }
    }
    impl Io for Backend {
        fn validate_images(&mut self, images: Images, _level: Level) -> Result<(), NvStatus> {
            if images.gpu != GPU || images.clock != CLOCK || images.cache != POOL {
                return Err(INVALID);
            }
            Ok(())
        }
        fn load(&mut self, address: u64, width: u8) -> Result<u64, NvStatus> {
            let offset =
                usize::try_from(address.checked_sub(GPU).ok_or(INVALID)?).map_err(|source| {
                    crate::note::mapped("src/nvidia/src/gpu/clock_level.rs:652", INVALID, source)
                })?;
            let bytes = self
                .memory
                .get(offset..offset + usize::from(width / 8))
                .ok_or(INVALID)?;
            let mut result = 0;
            for (i, byte) in bytes.iter().enumerate() {
                result |= u64::from(*byte) << (i * 8);
            }
            Ok(result)
        }
        fn store(&mut self, address: u64, width: u8, value: u64) -> Result<(), NvStatus> {
            self.stores += 1;
            if self.fail_store == Some(self.stores) {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            let offset =
                usize::try_from(address.checked_sub(GPU).ok_or(INVALID)?).map_err(|source| {
                    crate::note::mapped("src/nvidia/src/gpu/clock_level.rs:669", INVALID, source)
                })?;
            let bytes = self
                .memory
                .get_mut(offset..offset + usize::from(width / 8))
                .ok_or(INVALID)?;
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = (value >> (i * 8)) as u8;
            }
            Ok(())
        }
        fn table_lookup_020418(&mut self, clock: u64, index: u32) -> Result<Option<u64>, NvStatus> {
            assert_eq!(clock, CLOCK);
            let value = self.load(clock + 0x810 + u64::from(index) * 8, 64)?;
            let value = if value == 0 {
                self.load(clock + 0x810, 64)?
            } else {
                value
            };
            if value == TABLE {
                Ok(Some(value))
            } else if value == 0 {
                Ok(None)
            } else {
                Err(NvStatus::NOT_SUPPORTED)
            }
        }
        fn log_047869(&mut self, _args: &[u64]) -> Result<(), NvStatus> {
            Ok(())
        }
        fn diagnostic_046745(&mut self, _site: u32) -> Result<(), NvStatus> {
            Ok(())
        }
        fn clock_assert_020158(&mut self) -> Result<(), NvStatus> {
            Ok(())
        }
    }
    pub(crate) fn backend(vector: &FactoryVector) -> Backend {
        let mut io = Backend {
            memory: vec![0; 0x100000],
            seed: vector.seed,
            failure: vector.failure,
            fail_store: None,
            stores: 0,
            reads: Vec::new(),
        };
        let begin = (POOL - GPU) as usize;
        io.memory[begin..begin + 0x2a490].fill(vector.pattern);
        for (address, value) in [
            (GPU + 0x1ec0, MEMORY),
            (GPU + 0x1f70, if vector.present { DISPLAY } else { 0 }),
            (CLOCK + 0x1300, 1),
            (MEMORY + 0x4384, u64::from(vector.word)),
        ] {
            io.store(address, 64, value).unwrap();
        }
        for index in 0..32 {
            io.store(CLOCK + 0x810 + index * 8, 64, TABLE).unwrap();
        }
        io.stores = 0;
        io
    }
    fn level(index: u8) -> (Images, Level) {
        let offset = 0x910 + usize::from(index) * 0x5370;
        let predecessor = if index == 0 {
            None
        } else {
            Some(offset - 0x5370)
        };
        (
            Images {
                gpu: GPU,
                clock: CLOCK,
                cache: POOL,
                level: POOL + offset as u64,
                parent: predecessor.map(|p| POOL + p as u64),
            },
            Level {
                index,
                offset,
                predecessor,
            },
        )
    }
    fn hash(bytes: &[u8]) -> u64 {
        bytes.iter().fold(14695981039346656037_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(1099511628211)
        })
    }
    #[test]
    fn whole_owned_factory_image_matches_256_original_instruction_executions() {
        for vector in FACTORY_VECTORS {
            let mut io = backend(vector);
            let mut producer = Producer::new(&mut io);
            for index in 0..8 {
                let (images, level) = level(index);
                let result = producer.construct(images, level).unwrap();
                assert_eq!(result.images(), images);
                assert_eq!(result.level(), level);
                let begin = (POOL - GPU) as usize;
                assert_eq!(
                    hash(&producer.io.memory[begin..begin + 0x2a490]),
                    vector.hashes[usize::from(index)],
                    "word={} present={} failure={} level={}",
                    vector.word,
                    vector.present,
                    vector.failure,
                    index
                );
            }
            assert_eq!(producer.io.reads, [0x101000]);
            assert_eq!(producer.failed(), None);
        }
    }
    impl super::super::clock_level_memory::Services for Backend {
        fn log_047869(&mut self, args: &[u64]) -> Result<(), NvStatus> {
            <Self as Io>::log_047869(self, args)
        }
        fn diagnostic_046745(&mut self, site: u32) -> Result<(), NvStatus> {
            <Self as Io>::diagnostic_046745(self, site)
        }
        fn clock_assert_020158(&mut self) -> Result<(), NvStatus> {
            <Self as Io>::clock_assert_020158(self)
        }
    }
    #[test]
    fn concrete_borrowed_region_backend_matches_all_original_factory_images() {
        use super::super::clock_level_memory::{Backend as OwnedBackend, Memory, Region, Role};
        for vector in FACTORY_VECTORS {
            let mut services = backend(vector);
            let mut bytes = core::mem::take(&mut services.memory);
            let (gpu, rest) = bytes.split_at_mut(0x10000);
            let (clock, rest) = rest.split_at_mut(0x10000);
            let (memory, rest) = rest.split_at_mut(0x10000);
            let (display, rest) = rest.split_at_mut(0x10000);
            let (pool, tables) = rest.split_at_mut(0x40000);
            let mut regions = [
                Region {
                    owner: nz(1),
                    address: NonZeroU64::new(GPU).unwrap(),
                    role: Role::Gpu,
                    writable: false,
                    bytes: gpu,
                },
                Region {
                    owner: nz(1),
                    address: NonZeroU64::new(CLOCK).unwrap(),
                    role: Role::ClockManager,
                    writable: false,
                    bytes: clock,
                },
                Region {
                    owner: nz(1),
                    address: NonZeroU64::new(MEMORY).unwrap(),
                    role: Role::MemorySystem,
                    writable: false,
                    bytes: memory,
                },
                Region {
                    owner: nz(1),
                    address: NonZeroU64::new(DISPLAY).unwrap(),
                    role: Role::Display,
                    writable: false,
                    bytes: display,
                },
                Region {
                    owner: nz(1),
                    address: NonZeroU64::new(POOL).unwrap(),
                    role: Role::Pool,
                    writable: true,
                    bytes: pool,
                },
                Region {
                    owner: nz(1),
                    address: NonZeroU64::new(TABLE).unwrap(),
                    role: Role::Table,
                    writable: false,
                    bytes: tables,
                },
            ];
            let memory = Memory::bind(nz(1), &mut regions).unwrap();
            let mut backend = OwnedBackend::bind(memory, &mut services).unwrap();
            let mut producer = Producer::new(&mut backend);
            for index in 0..8 {
                let (images, level) = level(index);
                producer.construct(images, level).unwrap();
                let mut hash = 14695981039346656037_u64;
                for offset in (0..0x2a490).step_by(8) {
                    for byte in producer
                        .io
                        .memory()
                        .load(POOL + offset, 64)
                        .unwrap()
                        .to_le_bytes()
                    {
                        hash = (hash ^ u64::from(byte)).wrapping_mul(1099511628211);
                    }
                }
                assert_eq!(hash, vector.hashes[usize::from(index)]);
            }
        }
    }
    #[test]
    fn executed_object_journal_records_actual_headers_and_quarantines_capacity_failure() {
        let mut io = backend(&FACTORY_VECTORS[0]);
        let mut slots = vec![None; 130];
        let mut journal = Journal::bind(&mut slots).unwrap();
        let mut producer = Producer::with_journal(&mut io, &mut journal);
        let (images, level) = level(0);
        let complete = producer.construct(images, level).unwrap();
        let (begin, end) = complete.journal_range().unwrap();
        assert_eq!(begin, 0);
        assert_eq!(
            end,
            if FACTORY_VECTORS[0].word.wrapping_sub(14) < 2 {
                129
            } else {
                128
            }
        );
        let entries: Vec<_> = producer.journal.as_ref().unwrap().entries().collect();
        for entry in &entries {
            assert!(entry.address >= images.level && entry.address < images.level + 0x5370);
            assert_eq!(producer.io.load(entry.address, 64).unwrap(), entry.header);
        }
        for offset in [0x4ef8, 0x3f58, 0xbc8, 0x3340, 0x2528, 0x1ab0] {
            assert!(entries
                .iter()
                .any(|entry| entry.address == images.level + offset));
        }
        let mut io = backend(&FACTORY_VECTORS[0]);
        let mut slots = [None; 1];
        let mut journal = Journal::bind(&mut slots).unwrap();
        let mut producer = Producer::with_journal(&mut io, &mut journal);
        assert!(matches!(
            producer.construct(images, level),
            Err(NvStatus::INSUFFICIENT_RESOURCES)
        ));
        let before = producer.io.memory.clone();
        assert!(matches!(producer.construct(images, level), Err(INVALID)));
        assert_eq!(producer.io.memory, before);
    }
    #[test]
    fn factory_level_order_and_pool_identity_cannot_be_reused() {
        let mut io = backend(&FACTORY_VECTORS[0]);
        let mut producer = Producer::new(&mut io);
        let (images, first) = level(0);
        producer.construct(images, first).unwrap();
        let before = producer.io.memory.clone();
        assert!(matches!(producer.construct(images, first), Err(INVALID)));
        assert_eq!(producer.io.memory, before);
        let mut io = backend(&FACTORY_VECTORS[0]);
        let mut producer = Producer::new(&mut io);
        let (images, second) = level(1);
        assert!(matches!(producer.construct(images, second), Err(INVALID)));
        assert_eq!(producer.io.stores, 0);
    }
    #[test]
    fn unavailable_partial_constructor_is_quarantined_before_any_retry() {
        let mut io = backend(&FACTORY_VECTORS[0]);
        io.fail_store = Some(20);
        let mut producer = Producer::new(&mut io);
        let (images, level) = level(0);
        assert!(matches!(
            producer.construct(images, level),
            Err(NvStatus::NOT_SUPPORTED)
        ));
        let before = producer.io.memory.clone();
        let writes = producer.io.stores;
        assert!(matches!(producer.construct(images, level), Err(INVALID)));
        assert_eq!(producer.io.memory, before);
        assert_eq!(producer.io.stores, writes);
        assert_eq!(producer.failed(), Some(NvStatus::NOT_SUPPORTED));
    }
}
