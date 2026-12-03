//! Original ClockManager021074 ->021109/021101 reset. Owned stable tokens
//! replace foreign pointers; actual object+8 dispatch remains mandatory.
//! Callbacks can replace the current pool. No callback is a default success.
use core::num::NonZeroU32;
use nv_rs_abi::NvStatus;

pub const RECORDS: usize = 130;
pub const LEVELS: usize = 8;
pub const SLOTS: usize = 37;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MethodId(pub NonZeroU32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub valid: u32,
    pub word_4: u32,
    pub word_8: u32,
    pub flags_c: u32,
}
pub struct Pool {
    pub records: [Record; RECORDS],
    pub slots: [[Option<NodeId>; SLOTS]; LEVELS],
    pub depth: u8,
    pub word_820: u64,
    pub word_828: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Object {
    pub method_8: Option<MethodId>,
}
pub struct Node {
    pub object: Option<ObjectId>,
    pub flags_28: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Backend(NvStatus),
    MissingPool,
    MissingObject(NodeId),
    MissingMethod(ObjectId),
    InvalidDepth(u8),
}
impl Error {
    /// Outer safety/backend failure, never a status returned by original void
    /// callbacks. Malformed original pointers would assert and may then fault;
    /// Rust deliberately stops rather than inventing an executed RM status.
    pub fn status(self) -> NvStatus {
        match self {
            Self::Backend(s) => s,
            _ => NvStatus(0x40),
        }
    }
}
/// The owner serializes this entire operation with construction/removal and
/// retains both old nodes and callback objects until the callback returns and
/// the original node flag is cleared. Pool/node IDs must resist stale reuse.
/// An actual original object+8 method binding is required, including its object
/// state and nested calls. Unknown/unavailable methods return outer Err.
pub trait Io {
    fn current_pool(&mut self) -> Result<Option<PoolId>, NvStatus>;
    fn pool(&mut self, id: PoolId) -> Result<&mut Pool, NvStatus>;
    fn node(&mut self, id: NodeId) -> Result<&mut Node, NvStatus>;
    fn object(&mut self, id: ObjectId) -> Result<&mut Object, NvStatus>;
    /// Original RDI=object; void return ignored. May mutate/replace owned pool.
    fn deactivate(&mut self, object: ObjectId, method: MethodId) -> Result<(), NvStatus>;
}
fn current<B: Io>(io: &mut B) -> Result<PoolId, Error> {
    io.current_pool()
        .map_err(Error::Backend)?
        .ok_or(Error::MissingPool)
}
/// Caller has observed a real nonnull ClockManager+8a0. A missing provider or
/// missing current pool is an error, not an empty-pool shortcut. Initial depth
/// is bounded by the original eight-level constructor020155 before callbacks.
pub fn reset_present<B: Io>(io: &mut B) -> Result<(), Error> {
    let mut pool = current(io)?;
    let depth = {
        let p = io.pool(pool).map_err(Error::Backend)?;
        if usize::from(p.depth) > LEVELS {
            return Err(Error::InvalidDepth(p.depth));
        }
        // 021109 writes byte+c=1, not OR bit0. Other bytes are preserved.
        for r in &mut p.records {
            if r.valid != 0 {
                r.flags_c = (r.flags_c & !0xff) | 1;
            }
        }
        p.depth
    };
    // 021074 passes target0 to021101. Descending levels, ascending slots.
    for level in (0..usize::from(depth)).rev() {
        for slot in 0..SLOTS {
            let node = io.pool(pool).map_err(Error::Backend)?.slots[level][slot];
            let Some(id) = node else { continue };
            let object = io
                .node(id)
                .map_err(Error::Backend)?
                .object
                .ok_or(Error::MissingObject(id))?;
            let method = io
                .object(object)
                .map_err(Error::Backend)?
                .method_8
                .ok_or(Error::MissingMethod(object))?;
            io.deactivate(object, method).map_err(Error::Backend)?;
            // Use the original node even if callback replaced the current pool.
            io.node(id).map_err(Error::Backend)?.flags_28 &= !1;
            pool = current(io)?;
        }
    }
    if depth != 0 {
        io.pool(pool).map_err(Error::Backend)?.depth = 0;
        pool = current(io)?;
    }
    if io.pool(pool).map_err(Error::Backend)?.depth == 0 {
        io.pool(pool).map_err(Error::Backend)?.depth = 1;
        pool = current(io)?;
    }
    io.pool(pool).map_err(Error::Backend)?.word_820 = 0;
    pool = current(io)?;
    io.pool(pool).map_err(Error::Backend)?.word_828 = 0;
    Ok(())
}
impl Pool {
    /// Resolve each actual nonnull pointer through the existing owned node
    /// registry. No raw pointer is followed and no absent node is fabricated.
    pub fn decode_original_layout(
        raw: &[u8],
        mut resolve: impl FnMut(u64) -> Result<NodeId, NvStatus>,
    ) -> Result<Self, NvStatus> {
        fn qword(raw: &[u8], offset: usize) -> Result<u64, NvStatus> {
            Ok(u64::from_le_bytes(
                raw.get(offset..offset + 8)
                    .ok_or(NvStatus::INVALID_ARGUMENT)?
                    .try_into()
                    .map_err(|source| {
                        crate::note::mapped(
                            "src/nvidia/src/gpu/clock_pool.rs:141",
                            NvStatus::INVALID_ARGUMENT,
                            source,
                        )
                    })?,
            ))
        }
        let depth = *raw.get(0x2a490).ok_or(NvStatus::INVALID_ARGUMENT)?;
        if usize::from(depth) > LEVELS {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let records = core::array::from_fn(|i| {
            let word = |j| crate::le::u32(raw, i * 16 + j);
            Record {
                valid: word(0),
                word_4: word(4),
                word_8: word(8),
                flags_c: word(12),
            }
        });
        let mut slots = [[None; SLOTS]; LEVELS];
        for (level, row) in slots.iter_mut().enumerate() {
            for (slot, node) in row.iter_mut().enumerate() {
                let pointer = qword(raw, 0x5b58 + level * 0x5370 + slot * 8)?;
                if pointer != 0 {
                    *node = Some(resolve(pointer)?);
                }
            }
        }
        Ok(Self {
            records,
            slots,
            depth,
            word_820: qword(raw, 0x820)?,
            word_828: qword(raw, 0x828)?,
        })
    }
}
impl Node {
    pub fn decode_original_layout(
        raw: &[u8],
        mut resolve: impl FnMut(u64) -> Result<ObjectId, NvStatus>,
    ) -> Result<Self, NvStatus> {
        let flags_28 = *raw.get(0x28).ok_or(NvStatus::INVALID_ARGUMENT)?;
        let pointer = u64::from_le_bytes(raw[8..16].try_into().map_err(|source| {
            crate::note::mapped(
                "src/nvidia/src/gpu/clock_pool.rs:184",
                NvStatus::INVALID_ARGUMENT,
                source,
            )
        })?);
        Ok(Self {
            object: if pointer == 0 {
                None
            } else {
                Some(resolve(pointer)?)
            },
            flags_28,
        })
    }
}
impl Object {
    /// Dynamic object method binding is separate from node identity: original
    /// callbacks021087/021096 temporarily replace +8 during nested dispatch.
    pub fn decode_original_layout(
        raw: &[u8],
        mut resolve: impl FnMut(u64) -> Result<MethodId, NvStatus>,
    ) -> Result<Self, NvStatus> {
        let pointer = u64::from_le_bytes(
            raw.get(8..16)
                .ok_or(NvStatus::INVALID_ARGUMENT)?
                .try_into()
                .map_err(|source| {
                    crate::note::mapped(
                        "src/nvidia/src/gpu/clock_pool.rs:207",
                        NvStatus::INVALID_ARGUMENT,
                        source,
                    )
                })?,
        );
        Ok(Self {
            method_8: if pointer == 0 {
                None
            } else {
                Some(resolve(pointer)?)
            },
        })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};
    include!("clock_pool_oracle.rs");
    fn nonzero(v: usize) -> NonZeroU32 {
        NonZeroU32::new(v as u32).unwrap()
    }
    struct Store {
        pools: [Pool; 2],
        nodes: Vec<Node>,
        objects: Vec<Object>,
        current: Option<PoolId>,
        trace: Vec<u32>,
        replace: bool,
        fail_at: Option<usize>,
    }
    impl Io for Store {
        fn current_pool(&mut self) -> Result<Option<PoolId>, NvStatus> {
            Ok(self.current)
        }
        fn pool(&mut self, id: PoolId) -> Result<&mut Pool, NvStatus> {
            self.pools
                .get_mut(id.0.get() as usize - 1)
                .ok_or(NvStatus(0x40))
        }
        fn node(&mut self, id: NodeId) -> Result<&mut Node, NvStatus> {
            self.nodes
                .get_mut(id.0.get() as usize - 1)
                .ok_or(NvStatus(0x40))
        }
        fn object(&mut self, id: ObjectId) -> Result<&mut Object, NvStatus> {
            self.objects
                .get_mut(id.0.get() as usize - 1)
                .ok_or(NvStatus(0x40))
        }
        fn deactivate(&mut self, object: ObjectId, method: MethodId) -> Result<(), NvStatus> {
            assert_eq!(method.0.get(), 1);
            if self.fail_at == Some(self.trace.len()) {
                return Err(NvStatus::NOT_SUPPORTED);
            }
            if self.trace.is_empty() && self.replace {
                self.current = Some(PoolId(nonzero(2)));
            }
            self.trace.push(object.0.get());
            Ok(())
        }
    }
    fn store(seed: u32, depth: u8, replace: bool) -> Store {
        let pools = core::array::from_fn(|p| Pool {
            records: core::array::from_fn(|i| Record {
                valid: if i % 4 == (seed & 3) as usize {
                    0
                } else {
                    0x10203040 + i as u32
                },
                word_4: 0x23456789 + i as u32,
                word_8: 0x87654321 ^ i as u32,
                flags_c: 0x89abcdef ^ (seed << 8) ^ i as u32,
            }),
            slots: core::array::from_fn(|level| {
                core::array::from_fn(|slot| {
                    let i = level * SLOTS + slot;
                    if seed == 0 || (i * 13 + seed as usize * 7 + p) % 5 < 2 {
                        Some(NodeId(nonzero(p * LEVELS * SLOTS + i + 1)))
                    } else {
                        None
                    }
                })
            }),
            depth: if p == 0 { depth } else { (depth + 3) % 9 },
            word_820: 0x1122334400000000 | (u64::from(seed) * 2 + p as u64),
            word_828: 0xaabbccdd00000000 | (u64::from(seed) * 2 + p as u64),
        });
        Store {
            pools,
            nodes: (0..2 * LEVELS * SLOTS)
                .map(|i| Node {
                    object: Some(ObjectId(nonzero(i + 1))),
                    flags_28: 0xa5 ^ (i * 3 + seed as usize) as u8,
                })
                .collect(),
            objects: (0..2 * LEVELS * SLOTS)
                .map(|_| Object {
                    method_8: Some(MethodId(nonzero(1))),
                })
                .collect(),
            current: Some(PoolId(nonzero(1))),
            trace: Vec::new(),
            replace,
            fail_at: None,
        }
    }
    fn mix(hash: &mut u64, value: u32) {
        for b in value.to_le_bytes() {
            *hash = (*hash ^ u64::from(b)).wrapping_mul(1099511628211);
        }
    }
    #[test]
    fn original_c_oracle_576_dense_sparse_replacement_cases() {
        let mut hash = 14695981039346656037_u64;
        let mut count = 0;
        for replace in [false, true] {
            for depth in 0..9 {
                for seed in 0..32 {
                    let mut io = store(seed, depth, replace);
                    reset_present(&mut io).unwrap();
                    for id in &io.trace {
                        mix(&mut hash, *id);
                    }
                    mix(&mut hash, io.trace.len() as u32);
                    mix(&mut hash, io.current.unwrap().0.get());
                    for p in &io.pools {
                        mix(&mut hash, u32::from(p.depth));
                        for r in &p.records {
                            for v in [r.valid, r.word_4, r.word_8, r.flags_c] {
                                mix(&mut hash, v);
                            }
                        }
                        for v in [p.word_820, p.word_828] {
                            mix(&mut hash, v as u32);
                            mix(&mut hash, (v >> 32) as u32);
                        }
                    }
                    for n in &io.nodes {
                        mix(&mut hash, u32::from(n.flags_28));
                    }
                    count += 1;
                }
            }
        }
        assert_eq!(count, ORIGINAL_CASES);
        assert_eq!(hash, ORIGINAL_HASH);
    }
    #[test]
    fn unavailable_callback_preserves_partial_dirty_and_node_state() {
        let mut io = store(0, 2, false);
        io.fail_at = Some(1);
        let original_first = io.nodes[37].flags_28;
        let original_second = io.nodes[38].flags_28;
        assert_eq!(
            reset_present(&mut io),
            Err(Error::Backend(NvStatus::NOT_SUPPORTED))
        );
        assert_eq!(io.trace, [38]); // Level1 slot0 before level0.
        assert_eq!(io.nodes[37].flags_28, original_first & !1);
        assert_eq!(io.nodes[38].flags_28, original_second);
        assert_eq!(io.pools[0].depth, 2);
        assert_eq!(io.pools[0].records[1].flags_c, 0x89abcd01);
        assert_eq!(io.pools[0].records[0].flags_c, 0x89abcdef); // Invalid record untouched.
        assert_ne!(io.pools[0].word_820, 0);
    }
    #[test]
    fn malformed_or_missing_owned_state_never_becomes_empty_success() {
        let mut io = store(0, 1, false);
        io.current = None;
        assert_eq!(reset_present(&mut io), Err(Error::MissingPool));
        io.current = Some(PoolId(nonzero(1)));
        io.pools[0].depth = 9;
        assert_eq!(reset_present(&mut io), Err(Error::InvalidDepth(9)));
        assert_eq!(io.pools[0].records[1].flags_c, 0x89abcdee);
        io.pools[0].depth = 1;
        io.nodes[0].object = None;
        assert_eq!(
            reset_present(&mut io),
            Err(Error::MissingObject(NodeId(nonzero(1))))
        );
        assert!(io.trace.is_empty());
        io.nodes[0].object = Some(ObjectId(nonzero(1)));
        io.objects[0].method_8 = None;
        assert_eq!(
            reset_present(&mut io),
            Err(Error::MissingMethod(ObjectId(nonzero(1))))
        );
        assert_ne!(io.nodes[0].flags_28 & 1, 0);
    }
    #[test]
    fn bounded_decode_resolves_every_actual_node_pointer() {
        let mut raw = vec![0; 0x2a491];
        raw[0x2a490] = 8;
        raw[0x5b58..0x5b60].copy_from_slice(&0x12345678_u64.to_le_bytes());
        let mut seen = Vec::new();
        let p = Pool::decode_original_layout(&raw, |pointer| {
            seen.push(pointer);
            Ok(NodeId(nonzero(9)))
        })
        .unwrap();
        assert_eq!(seen, [0x12345678]);
        assert_eq!(p.slots[0][0], Some(NodeId(nonzero(9))));
        assert!(Pool::decode_original_layout(&raw[..0x2a490], |_| panic!("truncated")).is_err());
        assert_eq!(
            Pool::decode_original_layout(&raw, |_| Err(NvStatus::NOT_SUPPORTED)).err(),
            Some(NvStatus::NOT_SUPPORTED)
        );
        let mut node = [0; 0x29];
        node[8..16].copy_from_slice(&17_u64.to_le_bytes());
        let n = Node::decode_original_layout(&node, |v| {
            assert_eq!(v, 17);
            Ok(ObjectId(nonzero(3)))
        })
        .unwrap();
        assert_eq!(n.object, Some(ObjectId(nonzero(3))));
        assert!(Node::decode_original_layout(&node[..0x28], |_| panic!("truncated")).is_err());
        let mut object = [0; 16];
        object[8..16].copy_from_slice(&41_u64.to_le_bytes());
        assert_eq!(
            Object::decode_original_layout(&object, |v| {
                assert_eq!(v, 41);
                Ok(MethodId(nonzero(2)))
            })
            .unwrap()
            .method_8,
            Some(MethodId(nonzero(2)))
        );
    }
}
