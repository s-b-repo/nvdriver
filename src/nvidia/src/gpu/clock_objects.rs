//! Actual original clock-object base/composite/single and prefix deactivation.
//! Header templates, live links and original method identities must resolve
//! through the same owned registry as clock_pool::Io. Unknown methods remain
//! mandatory external dispatch, never empty objects or successful defaults.
use super::clock_pool::{Io as PoolIo, MethodId, ObjectId};
use core::num::NonZeroU32;
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TemplateId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListLayout {
    At90Count98,
    At68Count70,
    At70Count78,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordLink {
    At68,
    At70,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixedMethod {
    Nv020586,
    Nv020592,
    Nv021059,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub template_0: Option<TemplateId>,
    pub method_8: Option<MethodId>,
    pub methods_10_38: [Option<MethodId>; 6],
}
pub struct BaseState {
    pub template_0: Option<TemplateId>,
    /// Method8 lives only in clock_pool::Object, so aliases/nested dispatch
    /// observe the same mutable method rather than a duplicated snapshot.
    pub methods_10_38: [Option<MethodId>; 6],
    pub word_50: u64,
    pub word_58: u32,
    pub byte_5c: u8,
}
/// Original021095's unaligned field95 is separate from untouched byte94.
/// This view is for divider objects; composite objects use90 as a list pointer.
pub struct DividerState {
    pub word_88: u64,
    pub word_90: u32,
    pub byte_94: u8,
    pub word_95: u16,
}
pub struct WideDividerState {
    pub word_10c: u32,
    pub word_110: u16,
    pub word_d4: u32,
    pub word_e0: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginalMethod {
    Nv021082,
    Nv021087,
    Nv021096,
    Nv021084,
    Nv021089,
    Nv021090,
    Nv021095,
    Nv021080,
    Nv021094,
    Nv021085,
    Nv021088,
    Nv021079,
    Nv021081,
    Nv021083,
    Nv021086,
    Nv021091,
    Nv021092,
    Nv021093,
    /// Known identity for091's header assignment; the body is not implemented.
    Nv020586,
    Nv020592,
    Nv021059,
    External,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Backend(NvStatus),
    MissingTemplate(ObjectId),
    MissingChild(ObjectId),
    MissingList(ObjectId),
    MissingMethod(ObjectId),
    WrongNoopBinding(MethodId),
    MissingRecord(ObjectId, RecordLink),
    WrongFixedBinding(FixedMethod, MethodId),
}
impl Error {
    pub fn status(self) -> NvStatus {
        match self {
            Self::Backend(s) => s,
            _ => NvStatus(0x40),
        }
    }
}
/// Every lookup returns actual retained state; no default empty template/list.
/// The owner keeps object, template and list tokens alive across nested calls.
/// Snapshot methods must read live fields under the same serialization as pool
/// reset. In particular children90 is reloaded for each descending list index.
pub trait Io: PoolIo {
    fn original_method(&mut self, method: MethodId) -> Result<OriginalMethod, NvStatus>;
    fn base_state(&mut self, object: ObjectId) -> Result<&mut BaseState, NvStatus>;
    fn template(&mut self, template: TemplateId) -> Result<Header, NvStatus>;
    fn noop_method(&mut self) -> Result<MethodId, NvStatus>;
    fn child_60(&mut self, object: ObjectId) -> Result<Option<ObjectId>, NvStatus>;
    fn list_count(&mut self, object: ObjectId, layout: ListLayout) -> Result<u8, NvStatus>;
    fn child_list(
        &mut self,
        object: ObjectId,
        layout: ListLayout,
    ) -> Result<Option<ListId>, NvStatus>;
    fn list_child(&mut self, list: ListId, index: u8) -> Result<Option<ObjectId>, NvStatus>;
    fn word_74(&mut self, object: ObjectId) -> Result<&mut u16, NvStatus>;
    fn word_40(&mut self, object: ObjectId) -> Result<u64, NvStatus>;
    fn record_link(
        &mut self,
        object: ObjectId,
        link: RecordLink,
    ) -> Result<Option<RecordId>, NvStatus>;
    /// Return the same retained cache record used by pool state and aliases;
    /// never a copied snapshot whose dirty byte would be lost after this call.
    fn record(&mut self, record: RecordId) -> Result<&mut super::clock_pool::Record, NvStatus>;
    fn fixed_method(&mut self, method: FixedMethod) -> Result<MethodId, NvStatus>;
    /// Execute actual020158 clock assertion service including global error /
    /// debug-break policy. It is required on081's zero-lowword branch, never a
    /// successful logging/no-op default. Err is unavailable/backend failure.
    fn clock_assert(&mut self, object: ObjectId) -> Result<(), NvStatus>;
    fn byte_80(&mut self, object: ObjectId) -> Result<&mut u8, NvStatus>;
    fn divider_state(&mut self, object: ObjectId) -> Result<&mut DividerState, NvStatus>;
    fn word_68(&mut self, object: ObjectId) -> Result<&mut u64, NvStatus>;
    fn word_a8(&mut self, object: ObjectId) -> Result<&mut u16, NvStatus>;
    fn word_bc(&mut self, object: ObjectId) -> Result<&mut u16, NvStatus>;
    fn wide_divider_state(&mut self, object: ObjectId) -> Result<&mut WideDividerState, NvStatus>;
    /// Required real body for any binding not yet translated here. Original
    /// void callback results are ignored; Err means missing/backend failure.
    fn external_deactivate(&mut self, object: ObjectId, method: MethodId) -> Result<(), NvStatus>;
}
fn reset_header<B: Io>(io: &mut B, object: ObjectId, reset_scalars: bool) -> Result<(), Error> {
    let template = io
        .base_state(object)
        .map_err(Error::Backend)?
        .template_0
        .ok_or(Error::MissingTemplate(object))?;
    let header = io.template(template).map_err(Error::Backend)?;
    {
        let s = io.base_state(object).map_err(Error::Backend)?;
        s.byte_5c = 0;
        if reset_scalars {
            s.word_50 = 0xffffffff00000000;
            s.word_58 = 0xffff02;
        }
        s.template_0 = header.template_0;
    }
    io.object(object).map_err(Error::Backend)?.method_8 = header.method_8;
    io.base_state(object).map_err(Error::Backend)?.methods_10_38 = header.methods_10_38;
    Ok(())
}
pub fn reset_base<B: Io>(io: &mut B, object: ObjectId) -> Result<(), Error> {
    reset_header(io, object, true)
}
fn child<B: Io>(io: &mut B, object: ObjectId) -> Result<(), Error> {
    let method = io
        .object(object)
        .map_err(Error::Backend)?
        .method_8
        .ok_or(Error::MissingMethod(object))?;
    // Uses the owner's standard dispatcher so dynamically replaced methods,
    // aliases to the parent and unresolved external methods stay observable.
    io.deactivate(object, method).map_err(Error::Backend)
}
fn noop<B: Io>(io: &mut B) -> Result<MethodId, Error> {
    let method = io.noop_method().map_err(Error::Backend)?;
    if io.original_method(method).map_err(Error::Backend)? != OriginalMethod::Nv021089 {
        return Err(Error::WrongNoopBinding(method));
    }
    Ok(method)
}
fn single<B: Io>(io: &mut B, object: ObjectId) -> Result<(), Error> {
    let saved = io.object(object).map_err(Error::Backend)?.method_8;
    // Original asserts on null before reset and later dereferences it. Stop at
    // that safety boundary rather than executing reset against malformed state.
    io.child_60(object)
        .map_err(Error::Backend)?
        .ok_or(Error::MissingChild(object))?;
    reset_base(io, object)?;
    let noop = noop(io)?;
    io.object(object).map_err(Error::Backend)?.method_8 = Some(noop);
    let nested = io
        .child_60(object)
        .map_err(Error::Backend)?
        .ok_or(Error::MissingChild(object))?;
    child(io, nested)?;
    io.object(object).map_err(Error::Backend)?.method_8 = saved;
    Ok(())
}
fn divider<B: Io>(io: &mut B, object: ObjectId) -> Result<(), Error> {
    let s = io.divider_state(object).map_err(Error::Backend)?;
    s.word_90 = 0;
    s.word_95 = 0;
    s.word_88 = 0;
    single(io, object)
}
fn reverse_children<B: Io>(io: &mut B, object: ObjectId, layout: ListLayout) -> Result<(), Error> {
    let saved = io.object(object).map_err(Error::Backend)?.method_8;
    reset_base(io, object)?;
    let count = io.list_count(object, layout).map_err(Error::Backend)?;
    let noop = noop(io)?;
    io.object(object).map_err(Error::Backend)?.method_8 = Some(noop);
    for index in (0..count).rev() {
        let list = io
            .child_list(object, layout)
            .map_err(Error::Backend)?
            .ok_or(Error::MissingList(object))?;
        if let Some(nested) = io.list_child(list, index).map_err(Error::Backend)? {
            child(io, nested)?;
        }
    }
    io.object(object).map_err(Error::Backend)?.method_8 = saved;
    Ok(())
}
fn forward_children<B: Io>(io: &mut B, object: ObjectId) -> Result<(), Error> {
    let saved = io.object(object).map_err(Error::Backend)?.method_8;
    single(io, object)?;
    let count = io
        .list_count(object, ListLayout::At68Count70)
        .map_err(Error::Backend)?;
    let noop = noop(io)?;
    io.object(object).map_err(Error::Backend)?.method_8 = Some(noop);
    if count != 0 {
        let mut index = 0_u8;
        loop {
            let list = io
                .child_list(object, ListLayout::At68Count70)
                .map_err(Error::Backend)?
                .ok_or(Error::MissingList(object))?;
            if let Some(nested) = io.list_child(list, index).map_err(Error::Backend)? {
                child(io, nested)?;
            }
            index = index.wrapping_add(1);
            if index
                >= io
                    .list_count(object, ListLayout::At68Count70)
                    .map_err(Error::Backend)?
            {
                break;
            }
        }
    }
    io.object(object).map_err(Error::Backend)?.method_8 = saved;
    Ok(())
}
fn mark_record<B: Io>(io: &mut B, object: ObjectId, link: RecordLink) -> Result<(), Error> {
    let record = io
        .record_link(object, link)
        .map_err(Error::Backend)?
        .ok_or(Error::MissingRecord(object, link))?;
    let r = io.record(record).map_err(Error::Backend)?;
    // Unconditional byte assignment, even if original record.valid is zero.
    r.flags_c = (r.flags_c & !0xff) | 1;
    Ok(())
}
fn conditional_header<B: Io>(io: &mut B, object: ObjectId) -> Result<(), Error> {
    reset_header(io, object, false)?;
    if io.base_state(object).map_err(Error::Backend)?.word_50 as u32 != 0
        && io.word_40(object).map_err(Error::Backend)? == 0
        && (io.base_state(object).map_err(Error::Backend)?.word_50 >> 32) & 15 != 0
    {
        for (slot, (fixed, expected)) in [
            (FixedMethod::Nv020586, OriginalMethod::Nv020586),
            (FixedMethod::Nv020592, OriginalMethod::Nv020592),
            (FixedMethod::Nv021059, OriginalMethod::Nv021059),
        ]
        .into_iter()
        .enumerate()
        {
            let binding = io.fixed_method(fixed).map_err(Error::Backend)?;
            if io.original_method(binding).map_err(Error::Backend)? != expected {
                return Err(Error::WrongFixedBinding(fixed, binding));
            }
            io.base_state(object).map_err(Error::Backend)?.methods_10_38[slot] = Some(binding);
        }
    }
    Ok(())
}
/// Backends can use this directly as clock_pool::Io::deactivate. Known bodies
/// perform concrete state changes; every external/nested operation is required.
/// Safety/backend failure preserves prior writes, including temporary method8;
/// it is not an executed return from the original void callback.
pub fn deactivate<B: Io>(io: &mut B, object: ObjectId, method: MethodId) -> Result<(), Error> {
    match io.original_method(method).map_err(Error::Backend)? {
        OriginalMethod::Nv021082 => reset_base(io, object),
        OriginalMethod::Nv021087 => reverse_children(io, object, ListLayout::At90Count98),
        OriginalMethod::Nv021096 => single(io, object),
        OriginalMethod::Nv021084 => {
            single(io, object)?;
            *io.word_74(object).map_err(Error::Backend)? = 0;
            Ok(())
        }
        OriginalMethod::Nv021090 => {
            *io.byte_80(object).map_err(Error::Backend)? = 0;
            single(io, object)
        }
        OriginalMethod::Nv021095 => divider(io, object),
        OriginalMethod::Nv021080 => {
            *io.word_bc(object).map_err(Error::Backend)? = 0;
            divider(io, object)
        }
        OriginalMethod::Nv021094 => {
            *io.word_a8(object).map_err(Error::Backend)? = 0;
            divider(io, object)
        }
        OriginalMethod::Nv021085 => {
            *io.word_68(object).map_err(Error::Backend)? = 0;
            single(io, object)
        }
        OriginalMethod::Nv021088 => {
            let s = io.wide_divider_state(object).map_err(Error::Backend)?;
            s.word_10c = 0;
            s.word_110 = 0;
            s.word_d4 = 0;
            s.word_e0 = 0;
            divider(io, object)
        }
        OriginalMethod::Nv021079 => {
            io.base_state(object).map_err(Error::Backend)?.word_50 &= 0xffffffff00000000;
            reset_base(io, object)
        }
        OriginalMethod::Nv021081 => {
            if io.base_state(object).map_err(Error::Backend)?.word_50 as u32 == 0 {
                io.clock_assert(object).map_err(Error::Backend)?;
            }
            io.base_state(object).map_err(Error::Backend)?.byte_5c = 0;
            Ok(())
        }
        OriginalMethod::Nv021083 => {
            mark_record(io, object, RecordLink::At68)?;
            mark_record(io, object, RecordLink::At70)?;
            single(io, object)
        }
        OriginalMethod::Nv021092 => {
            mark_record(io, object, RecordLink::At68)?;
            single(io, object)
        }
        OriginalMethod::Nv021086 => forward_children(io, object),
        OriginalMethod::Nv021093 => reverse_children(io, object, ListLayout::At70Count78),
        OriginalMethod::Nv021091 => conditional_header(io, object),
        OriginalMethod::Nv021089 => Ok(()), // Original exact ENDBR64;RET.
        OriginalMethod::External
        | OriginalMethod::Nv020586
        | OriginalMethod::Nv020592
        | OriginalMethod::Nv021059 => io
            .external_deactivate(object, method)
            .map_err(Error::Backend),
    }
}
impl BaseState {
    pub fn decode_original_layout(
        raw: &[u8],
        mut template: impl FnMut(u64) -> Result<TemplateId, NvStatus>,
        mut method: impl FnMut(u64) -> Result<MethodId, NvStatus>,
    ) -> Result<Self, NvStatus> {
        let byte_5c = *raw.get(0x5c).ok_or(NvStatus::INVALID_ARGUMENT)?;
        let qword = |o| crate::le::u64(raw, o);
        let p = qword(0);
        let template_0 = if p == 0 { None } else { Some(template(p)?) };
        let mut methods_10_38 = [None; 6];
        for (i, slot) in methods_10_38.iter_mut().enumerate() {
            let p = qword(0x10 + i * 8);
            if p != 0 {
                *slot = Some(method(p)?);
            }
        }
        Ok(Self {
            template_0,
            methods_10_38,
            word_50: qword(0x50),
            word_58: u32::from_le_bytes(raw[0x58..0x5c].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:389",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?),
            byte_5c,
        })
    }
}

impl Header {
    /// Decode an actual original64-byte template. The first qword is another
    /// retained template token (usually self); seven remaining slots are method
    /// bindings, preserving genuine null slots without inventing methods.
    pub fn decode_original_layout(
        raw: &[u8],
        mut template: impl FnMut(u64) -> Result<TemplateId, NvStatus>,
        mut method: impl FnMut(u64) -> Result<MethodId, NvStatus>,
    ) -> Result<Self, NvStatus> {
        let raw = raw.get(..64).ok_or(NvStatus::INVALID_ARGUMENT)?;
        let q = |i| crate::le::u64(raw, i);
        let p = q(0);
        let template_0 = if p == 0 { None } else { Some(template(p)?) };
        let mut methods = [None; 7];
        for (i, slot) in methods.iter_mut().enumerate() {
            let p = q(8 + i * 8);
            if p != 0 {
                *slot = Some(method(p)?);
            }
        }
        Ok(Self {
            template_0,
            method_8: methods[0],
            methods_10_38: methods[1..].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:421",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?,
        })
    }
}
/// Decode base fields and live+8 from the same actual object snapshot.
pub fn decode_object(
    raw: &[u8],
    template: impl FnMut(u64) -> Result<TemplateId, NvStatus>,
    mut method: impl FnMut(u64) -> Result<MethodId, NvStatus>,
) -> Result<(super::clock_pool::Object, BaseState), NvStatus> {
    let state = BaseState::decode_original_layout(raw, template, &mut method)?;
    let object = super::clock_pool::Object::decode_original_layout(raw, method)?;
    Ok((object, state))
}
impl DividerState {
    pub fn decode_original_layout(raw: &[u8]) -> Result<Self, NvStatus> {
        let raw = raw.get(..0x97).ok_or(NvStatus::INVALID_ARGUMENT)?;
        Ok(Self {
            word_88: u64::from_le_bytes(raw[0x88..0x90].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:442",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?),
            word_90: u32::from_le_bytes(raw[0x90..0x94].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:447",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?),
            byte_94: raw[0x94],
            word_95: u16::from_le_bytes(raw[0x95..0x97].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:453",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?),
        })
    }
}
impl WideDividerState {
    pub fn decode_original_layout(raw: &[u8]) -> Result<Self, NvStatus> {
        let raw = raw.get(..0x112).ok_or(NvStatus::INVALID_ARGUMENT)?;
        let d = |o| crate::le::u32(raw, o);
        Ok(Self {
            word_10c: d(0x10c),
            word_110: u16::from_le_bytes(raw[0x110..0x112].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:467",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?),
            word_d4: d(0xd4),
            word_e0: u64::from_le_bytes(raw[0xe0..0xe8].try_into().map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/clock_objects.rs:473",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?),
        })
    }
}
include!("clock_object_methods.rs");

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::gpu::clock_pool::{
        self, Node, NodeId, Object, Pool, PoolId, Record, LEVELS, RECORDS, SLOTS,
    };
    use std::{vec, vec::Vec};
    include!("clock_objects_oracle.rs");
    fn nz(v: u32) -> NonZeroU32 {
        NonZeroU32::new(v).unwrap()
    }
    fn object(v: u32) -> ObjectId {
        ObjectId(nz(v))
    }
    fn method(v: u32) -> MethodId {
        MethodId(nz(v))
    }
    struct Store {
        objects: Vec<Object>,
        base: BaseState,
        template: Header,
        child: Option<ObjectId>,
        lists: [[Option<ObjectId>; 255]; 2],
        current_list: Option<ListId>,
        count: u8,
        word74: u16,
        mutation: bool,
        fail: bool,
        trace: Vec<u32>,
        kind: u32,
        byte80: u8,
        divider: DividerState,
        word68: u64,
        worda8: u16,
        wordbc: u16,
        wide: WideDividerState,
        word40: u64,
        list68: Option<ListId>,
        count70: u8,
        list70: Option<ListId>,
        count78: u8,
        record_links: [Option<RecordId>; 2],
        records: [Record; 2],
        assertions: u32,
        diagnostic_available: bool,
        fixed_fail: Option<FixedMethod>,
        list_visits: Vec<(u32, u8)>,
        pool: Option<Pool>,
        node: Option<Node>,
    }
    impl PoolIo for Store {
        fn current_pool(&mut self) -> Result<Option<PoolId>, NvStatus> {
            Ok(self.pool.as_ref().map(|_| PoolId(nz(1))))
        }
        fn pool(&mut self, id: PoolId) -> Result<&mut Pool, NvStatus> {
            assert_eq!(id.0.get(), 1);
            self.pool.as_mut().ok_or(NvStatus::NOT_SUPPORTED)
        }
        fn node(&mut self, id: NodeId) -> Result<&mut Node, NvStatus> {
            assert_eq!(id.0.get(), 1);
            self.node.as_mut().ok_or(NvStatus::NOT_SUPPORTED)
        }
        fn object(&mut self, id: ObjectId) -> Result<&mut Object, NvStatus> {
            self.objects
                .get_mut(id.0.get() as usize - 1)
                .ok_or(NvStatus::NOT_SUPPORTED)
        }
        fn deactivate(&mut self, id: ObjectId, m: MethodId) -> Result<(), NvStatus> {
            deactivate(self, id, m).map_err(Error::status)
        }
    }
    impl Io for Store {
        fn original_method(&mut self, m: MethodId) -> Result<OriginalMethod, NvStatus> {
            Ok(match m.0.get() {
                1 => OriginalMethod::Nv021089,
                2 => OriginalMethod::Nv021082,
                3 => OriginalMethod::Nv021087,
                4 => OriginalMethod::Nv021096,
                5 => OriginalMethod::Nv021084,
                6 => OriginalMethod::External,
                7 => OriginalMethod::Nv021090,
                8 => OriginalMethod::Nv021095,
                9 => OriginalMethod::Nv021080,
                10 => OriginalMethod::Nv021094,
                11 => OriginalMethod::Nv021085,
                12 => OriginalMethod::Nv021088,
                13 => OriginalMethod::Nv021079,
                14 => OriginalMethod::Nv021081,
                15 => OriginalMethod::Nv021083,
                16 => OriginalMethod::Nv021086,
                17 => OriginalMethod::Nv021091,
                18 => OriginalMethod::Nv021092,
                19 => OriginalMethod::Nv021093,
                0x401 => OriginalMethod::Nv020586,
                0x402 => OriginalMethod::Nv020592,
                0x403 => OriginalMethod::Nv021059,
                _ => return Err(NvStatus::NOT_SUPPORTED),
            })
        }
        fn base_state(&mut self, id: ObjectId) -> Result<&mut BaseState, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.base)
        }
        fn template(&mut self, id: TemplateId) -> Result<Header, NvStatus> {
            assert_eq!(id.0.get(), 1);
            Ok(self.template)
        }
        fn noop_method(&mut self) -> Result<MethodId, NvStatus> {
            Ok(method(1))
        }
        fn child_60(&mut self, id: ObjectId) -> Result<Option<ObjectId>, NvStatus> {
            assert_eq!(id, object(1));
            Ok(self.child)
        }
        fn list_count(&mut self, id: ObjectId, layout: ListLayout) -> Result<u8, NvStatus> {
            assert_eq!(id, object(1));
            Ok(match layout {
                ListLayout::At90Count98 => self.count,
                ListLayout::At68Count70 => self.count70,
                ListLayout::At70Count78 => self.count78,
            })
        }
        fn child_list(
            &mut self,
            id: ObjectId,
            layout: ListLayout,
        ) -> Result<Option<ListId>, NvStatus> {
            assert_eq!(id, object(1));
            Ok(match layout {
                ListLayout::At90Count98 => self.current_list,
                ListLayout::At68Count70 => self.list68,
                ListLayout::At70Count78 => self.list70,
            })
        }
        fn list_child(&mut self, list: ListId, index: u8) -> Result<Option<ObjectId>, NvStatus> {
            self.list_visits.push((list.0.get(), index));
            self.lists
                .get(list.0.get() as usize - 1)
                .and_then(|l| l.get(usize::from(index)))
                .copied()
                .ok_or(NvStatus::NOT_SUPPORTED)
        }
        fn word_74(&mut self, id: ObjectId) -> Result<&mut u16, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.word74)
        }
        fn byte_80(&mut self, id: ObjectId) -> Result<&mut u8, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.byte80)
        }
        fn divider_state(&mut self, id: ObjectId) -> Result<&mut DividerState, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.divider)
        }
        fn word_68(&mut self, id: ObjectId) -> Result<&mut u64, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.word68)
        }
        fn word_a8(&mut self, id: ObjectId) -> Result<&mut u16, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.worda8)
        }
        fn word_bc(&mut self, id: ObjectId) -> Result<&mut u16, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.wordbc)
        }
        fn wide_divider_state(&mut self, id: ObjectId) -> Result<&mut WideDividerState, NvStatus> {
            assert_eq!(id, object(1));
            Ok(&mut self.wide)
        }
        fn word_40(&mut self, id: ObjectId) -> Result<u64, NvStatus> {
            assert_eq!(id, object(1));
            Ok(self.word40)
        }
        fn record_link(
            &mut self,
            id: ObjectId,
            link: RecordLink,
        ) -> Result<Option<RecordId>, NvStatus> {
            assert_eq!(id, object(1));
            Ok(self.record_links[match link {
                RecordLink::At68 => 0,
                RecordLink::At70 => 1,
            }])
        }
        fn record(&mut self, id: RecordId) -> Result<&mut Record, NvStatus> {
            self.records
                .get_mut(id.0.get() as usize - 1)
                .ok_or(NvStatus::NOT_SUPPORTED)
        }
        fn fixed_method(&mut self, m: FixedMethod) -> Result<MethodId, NvStatus> {
            if self.fixed_fail == Some(m) {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            Ok(method(match m {
                FixedMethod::Nv020586 => 0x401,
                FixedMethod::Nv020592 => 0x402,
                FixedMethod::Nv021059 => 0x403,
            }))
        }
        fn clock_assert(&mut self, id: ObjectId) -> Result<(), NvStatus> {
            assert_eq!(id, object(1));
            if !self.diagnostic_available {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            self.assertions += 1;
            Ok(())
        }
        fn external_deactivate(&mut self, id: ObjectId, m: MethodId) -> Result<(), NvStatus> {
            if m != method(6) {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            if self.fail {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            assert_eq!(self.objects[0].method_8, Some(method(1)));
            if self.mutation {
                if self.kind < 4 && self.trace.is_empty() {
                    self.current_list = Some(ListId(nz(2)));
                    self.count = 0;
                } else if (4..11).contains(&self.kind) && self.trace.is_empty() {
                    self.byte80 = 0x71;
                    self.divider.word_88 = 0xfedcba9876543210;
                    self.divider.word_90 = 0x89876543;
                    self.divider.byte_94 = 0x59;
                    self.divider.word_95 = 0x1234;
                    if self.kind >= 6 {
                        self.word68 = 0x1111222233334444;
                        self.worda8 = 0x4321;
                        self.wordbc = 0x8765;
                        self.wide.word_10c = 0x12344321;
                        self.wide.word_110 = 0xabcd;
                        self.wide.word_d4 = 0x65433210;
                        self.wide.word_e0 = 0x5555666677778888;
                    }
                } else if [12, 15].contains(&self.kind) && self.trace.is_empty() {
                    self.records[0].flags_c = 0x55ccaa77;
                    self.records[1].flags_c = 0x9988aa66;
                } else if self.kind == 13 {
                    if self.trace.is_empty() {
                        self.list68 = Some(ListId(nz(2)));
                        self.count70 = (self.count70 + 2) % 8;
                    } else if self.trace.len() == 1 {
                        self.list68 = Some(ListId(nz(1)));
                        self.count70 = self.count70.saturating_sub(1);
                    }
                } else if self.kind == 16 && self.trace.is_empty() {
                    self.list70 = Some(ListId(nz(2)));
                    self.count78 = 0;
                }
            }
            self.trace.push(16 + id.0.get() - 2);
            PoolIo::deactivate(self, object(1), method(1))?; // Actual reentry sees temporary noop.
            Ok(())
        }
    }
    fn store(kind: u32, count: u8, mutation: bool, seed: u32) -> Store {
        let mut objects = vec![
            Object {
                method_8: Some(method(6))
            };
            9
        ];
        objects[0].method_8 = Some(method(if kind < 4 { kind + 2 } else { kind + 3 }));
        Store {
            objects,
            base: BaseState {
                template_0: Some(TemplateId(nz(1))),
                methods_10_38: core::array::from_fn(|i| Some(method(0x302 + i as u32))),
                word_50: if [11, 14].contains(&kind) {
                    ((0xaabbcc00_u64 | if seed & 4 != 0 { 0 } else { 7 }) << 32)
                        | if seed & 1 != 0 { 0 } else { 0x89abcdef }
                } else {
                    0x123456789abcdef0 ^ u64::from(seed)
                },
                word_58: 0xaabbccdd ^ seed,
                byte_5c: 0xff,
            },
            template: Header {
                template_0: Some(TemplateId(nz(1))),
                method_8: Some(method(1)),
                methods_10_38: core::array::from_fn(|i| Some(method(0x202 + i as u32))),
            },
            child: Some(if seed.is_multiple_of(4) {
                object(1)
            } else {
                object(2 + seed % 8)
            }),
            lists: core::array::from_fn(|p| {
                core::array::from_fn(|i| {
                    if i >= 8 {
                        None
                    } else if (seed + i as u32).is_multiple_of(7) {
                        Some(object(1))
                    } else if (seed + i as u32).is_multiple_of(if p == 0 { 5 } else { 3 }) {
                        None
                    } else {
                        Some(object(2 + if p == 0 { i } else { 7 - i } as u32))
                    }
                })
            }),
            current_list: Some(ListId(nz(1))),
            count,
            word74: 0xbeef ^ seed as u16,
            mutation,
            fail: false,
            trace: Vec::new(),
            kind,
            byte80: 0xc0 ^ seed as u8,
            divider: DividerState {
                word_88: 0x1234567890abcdef ^ u64::from(seed),
                word_90: 0x12345678 ^ seed,
                byte_94: 0x81 ^ seed as u8,
                word_95: 0xbeef ^ seed as u16,
            },
            word68: 0x1020304050607080 ^ u64::from(seed),
            worda8: 0x1234 ^ seed as u16,
            wordbc: 0x5678 ^ seed as u16,
            wide: WideDividerState {
                word_10c: 0x12345678 ^ seed,
                word_110: 0x9abc ^ seed as u16,
                word_d4: 0x89abcdef ^ seed,
                word_e0: 0xfedcba9876543210 ^ u64::from(seed),
            },
            word40: if seed & 2 != 0 { 0 } else { 0x3344556677889900 },
            list68: Some(ListId(nz(1))),
            count70: count,
            list70: Some(ListId(nz(1))),
            count78: count,
            record_links: [
                Some(RecordId(nz(1))),
                Some(RecordId(nz(if seed & 1 != 0 { 1 } else { 2 }))),
            ],
            records: core::array::from_fn(|i| Record {
                valid: if (seed + i as u32) & 1 != 0 {
                    0
                } else {
                    0x12345678
                },
                word_4: 0x23456789 + i as u32,
                word_8: 0x87654321 ^ i as u32,
                flags_c: 0x87654320 ^ (seed << 8) ^ i as u32,
            }),
            assertions: 0,
            diagnostic_available: true,
            fixed_fail: None,
            list_visits: Vec::new(),
            pool: None,
            node: None,
        }
    }
    fn mix(hash: &mut u64, value: u32) {
        for b in value.to_le_bytes() {
            *hash = (*hash ^ u64::from(b)).wrapping_mul(1099511628211);
        }
    }
    #[test]
    fn original_c_8704_cases_with_alias_reentry_and_live_field_mutation() {
        let mut hash = 14695981039346656037_u64;
        let mut cases = 0;
        for kind in 0..17 {
            for count in 0..8 {
                for mutation in [false, true] {
                    for seed in 0..32 {
                        let mut io = store(kind, count, mutation, seed);
                        PoolIo::deactivate(
                            &mut io,
                            object(1),
                            method(if kind < 4 { kind + 2 } else { kind + 3 }),
                        )
                        .unwrap();
                        for id in &io.trace {
                            mix(&mut hash, *id);
                        }
                        mix(&mut hash, io.trace.len() as u32);
                        mix(&mut hash, io.base.template_0.unwrap().0.get());
                        let m = io.objects[0].method_8.unwrap().0.get();
                        mix(&mut hash, if m >= 7 { m - 1 } else { m });
                        for m in io.base.methods_10_38 {
                            mix(&mut hash, m.unwrap().0.get());
                        }
                        mix(&mut hash, io.base.word_50 as u32);
                        mix(&mut hash, (io.base.word_50 >> 32) as u32);
                        mix(&mut hash, io.base.word_58);
                        mix(&mut hash, u32::from(io.base.byte_5c));
                        mix(
                            &mut hash,
                            if [12, 15, 16].contains(&kind) {
                                0
                            } else {
                                u32::from(io.word74)
                            },
                        );
                        mix(&mut hash, u32::from(io.count));
                        mix(&mut hash, io.current_list.unwrap().0.get());
                        if kind >= 4 {
                            mix(&mut hash, u32::from(io.byte80));
                            mix(&mut hash, io.divider.word_88 as u32);
                            mix(&mut hash, (io.divider.word_88 >> 32) as u32);
                            mix(&mut hash, io.divider.word_90);
                            mix(&mut hash, u32::from(io.divider.byte_94));
                            mix(&mut hash, u32::from(io.divider.word_95));
                        }
                        if (6..11).contains(&kind) {
                            mix(&mut hash, io.word68 as u32);
                            mix(&mut hash, (io.word68 >> 32) as u32);
                            mix(&mut hash, u32::from(io.worda8));
                            mix(&mut hash, u32::from(io.wordbc));
                            mix(&mut hash, io.wide.word_10c);
                            mix(&mut hash, u32::from(io.wide.word_110));
                            mix(&mut hash, io.wide.word_d4);
                            mix(&mut hash, io.wide.word_e0 as u32);
                            mix(&mut hash, (io.wide.word_e0 >> 32) as u32);
                        }
                        if kind >= 11 {
                            mix(&mut hash, io.assertions);
                            mix(&mut hash, io.word40 as u32);
                            mix(&mut hash, (io.word40 >> 32) as u32);
                            for r in &io.records {
                                for v in [r.valid, r.word_4, r.word_8, r.flags_c] {
                                    mix(&mut hash, v);
                                }
                            }
                            if [12, 15].contains(&kind) {
                                for link in io.record_links {
                                    mix(&mut hash, link.unwrap().0.get());
                                }
                            } else {
                                mix(&mut hash, 0);
                                mix(&mut hash, 0);
                            }
                            if kind == 13 {
                                mix(&mut hash, u32::from(io.count70));
                                mix(&mut hash, io.list68.unwrap().0.get());
                            } else if kind == 16 {
                                mix(&mut hash, u32::from(io.count78));
                                mix(&mut hash, io.list70.unwrap().0.get());
                            } else {
                                mix(&mut hash, 0);
                                mix(&mut hash, 0);
                            }
                        }
                        cases += 1;
                    }
                }
            }
        }
        assert_eq!(cases, ORIGINAL_CASES);
        assert_eq!(hash, ORIGINAL_HASH);
    }
    #[test]
    fn populated_pool_executes_actual_known_object_bodies_before_clearing_node() {
        let mut io = store(3, 0, false, 1);
        io.pool = Some(Pool {
            records: [Record {
                valid: 1,
                word_4: 2,
                word_8: 3,
                flags_c: 0xffffffff,
            }; RECORDS],
            slots: {
                let mut s = [[None; SLOTS]; LEVELS];
                s[0][0] = Some(NodeId(nz(1)));
                s
            },
            depth: 1,
            word_820: 17,
            word_828: 19,
        });
        io.node = Some(Node {
            object: Some(object(1)),
            flags_28: 0xff,
        });
        clock_pool::reset_present(&mut io).unwrap();
        assert_eq!(io.word74, 0);
        assert_eq!(io.base.word_50, 0xffffffff00000000);
        assert_eq!(io.objects[0].method_8, Some(method(5)));
        assert_eq!(io.trace, [17]);
        assert_eq!(io.node.as_ref().unwrap().flags_28, 0xfe);
        assert_eq!(io.pool.as_ref().unwrap().word_820, 0);
    }
    #[test]
    fn unavailable_nested_method_retains_temporary_binding_and_prior_writes() {
        let mut io = store(3, 0, false, 1);
        io.fail = true;
        assert_eq!(
            PoolIo::deactivate(&mut io, object(1), method(5)),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.base.byte_5c, 0);
        assert_eq!(io.base.word_58, 0xffff02);
        assert_eq!(io.objects[0].method_8, Some(method(1)));
        assert_eq!(io.word74, 0xbeee);
        io.child = None;
        assert_eq!(
            deactivate(&mut io, object(1), method(4)),
            Err(Error::MissingChild(object(1)))
        );
    }
    #[test]
    fn missing_template_or_list_never_uses_an_empty_fallback() {
        let mut io = store(1, 2, false, 1);
        io.base.template_0 = None;
        assert_eq!(
            deactivate(&mut io, object(1), method(3)),
            Err(Error::MissingTemplate(object(1)))
        );
        assert_eq!(io.base.byte_5c, 0xff);
        io.base.template_0 = Some(TemplateId(nz(1)));
        io.current_list = None;
        assert_eq!(
            deactivate(&mut io, object(1), method(3)),
            Err(Error::MissingList(object(1)))
        );
        assert_eq!(io.objects[0].method_8, Some(method(1)));
        assert_eq!(
            PoolIo::deactivate(&mut io, object(1), method(999)),
            Err(NvStatus::NOT_SUPPORTED)
        );
    }
    #[test]
    fn bounded_object_and_template_decode_requires_real_bindings() {
        let mut raw = [0; 0x5d];
        raw[..8].copy_from_slice(&0x1000_u64.to_le_bytes());
        raw[8..16].copy_from_slice(&0x2000_u64.to_le_bytes());
        raw[0x10..0x18].copy_from_slice(&0x3000_u64.to_le_bytes());
        raw[0x50..0x58].copy_from_slice(&0xabcdef1234567890_u64.to_le_bytes());
        raw[0x58..0x5c].copy_from_slice(&0xabcdef01_u32.to_le_bytes());
        raw[0x5c] = 0x80;
        let (live, base) = decode_object(
            &raw,
            |p| {
                assert_eq!(p, 0x1000);
                Ok(TemplateId(nz(1)))
            },
            |p| match p {
                0x2000 => Ok(method(2)),
                0x3000 => Ok(method(3)),
                _ => Err(NvStatus::NOT_SUPPORTED),
            },
        )
        .unwrap();
        assert_eq!(live.method_8, Some(method(2)));
        assert_eq!(base.methods_10_38[0], Some(method(3)));
        assert_eq!(base.methods_10_38[1..], [None; 5]);
        assert_eq!(base.byte_5c, 0x80);
        assert_eq!(base.word_50, 0xabcdef1234567890);
        assert!(decode_object(
            &raw[..0x5c],
            |_| panic!("truncated"),
            |_| panic!("truncated")
        )
        .is_err());
        assert!(decode_object(
            &raw,
            |_| Err(NvStatus::NOT_SUPPORTED),
            |_| panic!("unavailable template")
        )
        .is_err());
        let h = Header::decode_original_layout(
            &raw[..64],
            |_| Ok(TemplateId(nz(1))),
            |p| Ok(method((p / 0x1000) as u32)),
        )
        .unwrap();
        assert_eq!(h.method_8, Some(method(2)));
        assert_eq!(h.methods_10_38[0], Some(method(3)));
        assert!(Header::decode_original_layout(
            &raw[..63],
            |_| panic!("truncated"),
            |_| panic!("truncated")
        )
        .is_err());
    }
    #[test]
    fn wrapper_prefix_writes_survive_missing_nested_body() {
        for (kind, token) in [(4, 7), (5, 8)] {
            let mut io = store(kind, 0, false, 1);
            io.fail = true;
            assert_eq!(
                PoolIo::deactivate(&mut io, object(1), method(token)),
                Err(NvStatus::NOT_SUPPORTED)
            );
            assert_eq!(io.objects[0].method_8, Some(method(1)));
            assert_eq!(io.base.word_50, 0xffffffff00000000);
            if kind == 4 {
                assert_eq!(io.byte80, 0);
                assert_eq!(io.divider.word_90, 0x12345679);
            } else {
                assert_eq!(io.byte80, 0xc1);
                assert_eq!(io.divider.word_90, 0);
                assert_eq!(io.divider.word_95, 0);
                assert_eq!(io.divider.word_88, 0);
                assert_eq!(io.divider.byte_94, 0x80);
            }
        }
    }
    #[test]
    fn divider_decode_preserves_the_unmodified_gap_byte() {
        let mut raw = [0x5a; 0x97];
        raw[0x88..0x90].copy_from_slice(&0x123456789abcdef0_u64.to_le_bytes());
        raw[0x90..0x94].copy_from_slice(&0x87654321_u32.to_le_bytes());
        raw[0x95..0x97].copy_from_slice(&0xbeef_u16.to_le_bytes());
        let s = DividerState::decode_original_layout(&raw).unwrap();
        assert_eq!(s.word_88, 0x123456789abcdef0);
        assert_eq!(s.word_90, 0x87654321);
        assert_eq!(s.byte_94, 0x5a);
        assert_eq!(s.word_95, 0xbeef);
        assert!(DividerState::decode_original_layout(&raw[..0x96]).is_err());
    }
    #[test]
    fn dependent_prefixes_commit_before_unavailable_child_and_keep_other_fields() {
        for (kind, token) in [(6, 9), (7, 10), (8, 11), (9, 12)] {
            let mut io = store(kind, 0, false, 1);
            io.fail = true;
            assert_eq!(
                PoolIo::deactivate(&mut io, object(1), method(token)),
                Err(NvStatus::NOT_SUPPORTED)
            );
            assert_eq!(io.objects[0].method_8, Some(method(1)));
            match kind {
                6 => {
                    assert_eq!(io.wordbc, 0);
                    assert_eq!(io.worda8, 0x1235);
                }
                7 => {
                    assert_eq!(io.worda8, 0);
                    assert_eq!(io.wordbc, 0x5679);
                }
                8 => {
                    assert_eq!(io.word68, 0);
                    assert_eq!(io.divider.word_90, 0x12345679);
                }
                9 => {
                    assert_eq!(io.wide.word_10c, 0);
                    assert_eq!(io.wide.word_110, 0);
                    assert_eq!(io.wide.word_d4, 0);
                    assert_eq!(io.wide.word_e0, 0);
                }
                _ => unreachable!(),
            }
        }
        let mut io = store(10, 0, false, 1);
        io.base.template_0 = None;
        assert_eq!(
            deactivate(&mut io, object(1), method(13)),
            Err(Error::MissingTemplate(object(1)))
        );
        assert_eq!(io.base.word_50, 0x1234567800000000);
        assert_eq!(io.base.byte_5c, 0xff);
        assert_eq!(io.objects[0].method_8, Some(method(13)));
    }
    #[test]
    fn wide_divider_decode_requires_all_real_prefix_field_bytes() {
        let mut raw = [0x5a; 0x112];
        raw[0xd4..0xd8].copy_from_slice(&0x12345678_u32.to_le_bytes());
        raw[0xe0..0xe8].copy_from_slice(&0x123456789abcdef0_u64.to_le_bytes());
        raw[0x10c..0x110].copy_from_slice(&0x87654321_u32.to_le_bytes());
        raw[0x110..0x112].copy_from_slice(&0xbeef_u16.to_le_bytes());
        let s = WideDividerState::decode_original_layout(&raw).unwrap();
        assert_eq!(s.word_d4, 0x12345678);
        assert_eq!(s.word_e0, 0x123456789abcdef0);
        assert_eq!(s.word_10c, 0x87654321);
        assert_eq!(s.word_110, 0xbeef);
        assert!(WideDividerState::decode_original_layout(&raw[..0x111]).is_err());
    }
    #[test]
    fn shared_record_marks_are_unconditional_and_stop_at_missing_second_pointer() {
        let mut io = store(12, 0, false, 1);
        assert_eq!(io.records[0].valid, 0);
        io.record_links[1] = None;
        assert_eq!(
            deactivate(&mut io, object(1), method(15)),
            Err(Error::MissingRecord(object(1), RecordLink::At70))
        );
        assert_eq!(io.records[0].flags_c, 0x87654201);
        assert_eq!(io.records[1].flags_c, 0x87654221);
        assert_eq!(io.base.byte_5c, 0xff);
        assert_eq!(io.objects[0].method_8, Some(method(15)));
        io.record_links[1] = io.record_links[0];
        io.fail = true;
        assert_eq!(
            PoolIo::deactivate(&mut io, object(1), method(15)),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.records[0].flags_c, 0x87654201);
        assert_eq!(io.objects[0].method_8, Some(method(1)));
    }
    #[test]
    fn zero_value_assertion_requires_real_service_before_flag_clear() {
        let mut io = store(11, 0, false, 1);
        io.diagnostic_available = false;
        assert_eq!(
            PoolIo::deactivate(&mut io, object(1), method(14)),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.assertions, 0);
        assert_eq!(io.base.byte_5c, 0xff);
        io.diagnostic_available = true;
        PoolIo::deactivate(&mut io, object(1), method(14)).unwrap();
        assert_eq!(io.assertions, 1);
        assert_eq!(io.base.byte_5c, 0);
        assert_eq!(io.objects[0].method_8, Some(method(14)));
        assert_eq!(io.base.methods_10_38[0], Some(method(0x302)));
    }
    #[test]
    fn conditional_header_retains_scalars_and_partial_fixed_binding_failure() {
        let mut io = store(14, 0, false, 2);
        let value = io.base.word_50;
        let auxiliary = io.base.word_58;
        io.fixed_fail = Some(FixedMethod::Nv020592);
        assert_eq!(
            PoolIo::deactivate(&mut io, object(1), method(17)),
            Err(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(io.base.word_50, value);
        assert_eq!(io.base.word_58, auxiliary);
        assert_eq!(
            io.base.methods_10_38[..3],
            [
                Some(method(0x401)),
                Some(method(0x203)),
                Some(method(0x204))
            ]
        );
        assert_eq!(io.base.byte_5c, 0);
        assert_eq!(io.objects[0].method_8, Some(method(1)));
        assert_eq!(
            PoolIo::deactivate(&mut io, object(1), method(0x401)),
            Err(NvStatus::NOT_SUPPORTED)
        );
    }
    #[test]
    fn full_u8_list_extent_has_exact_forward_and_reverse_limits() {
        let mut io = store(13, 0, false, 0);
        io.lists = [[None; 255]; 2];
        io.count70 = 255;
        PoolIo::deactivate(&mut io, object(1), method(16)).unwrap();
        assert_eq!(io.list_visits.len(), 255);
        assert_eq!(io.list_visits.first(), Some(&(1, 0)));
        assert_eq!(io.list_visits.last(), Some(&(1, 254)));
        assert_eq!(io.objects[0].method_8, Some(method(16)));
        let mut io = store(16, 0, false, 0);
        io.lists = [[None; 255]; 2];
        io.count78 = 255;
        PoolIo::deactivate(&mut io, object(1), method(19)).unwrap();
        assert_eq!(io.list_visits.len(), 255);
        assert_eq!(io.list_visits.first(), Some(&(1, 254)));
        assert_eq!(io.list_visits.last(), Some(&(1, 0)));
        assert_eq!(io.objects[0].method_8, Some(method(19)));
    }
}
