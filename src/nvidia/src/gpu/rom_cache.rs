//! Global image-cache policy `_nv059881rm` / `_nv059882rm` / `_nv059884rm`.
//! Caller serializes this owner. No image pointer escapes the storage lifetime.
use core::sync::atomic::{AtomicU64, Ordering};
use nv_rs_abi::NvStatus;
static NEXT_CACHE: AtomicU64 = AtomicU64::new(1);
pub const CAPACITY: usize = 32;
pub trait Storage {
    type Buffer: AsRef<[u8]> + AsMut<[u8]>;
    fn allocate(&mut self, bytes: usize) -> Result<Self::Buffer, NvStatus>;
    fn free(&mut self, buffer: Self::Buffer);
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    cache: u64,
    index: usize,
}
struct Entry<B> {
    buffer: B,
    checksum: u32,
    references: u32,
}
#[derive(Clone, Copy)]
struct Owner {
    key: u64,
    index: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub status: NvStatus,
    /// Some even on owner-table-full error: publication/refcount already changed.
    /// None means the caller's previous image pointer must remain untouched.
    pub published: Option<Handle>,
}
pub struct Cache<B: Storage> {
    storage: B,
    id: u64,
    entries: [Option<Entry<B::Buffer>>; CAPACITY],
    owners: [Option<Owner>; CAPACITY],
    count: usize,
    owner_count: usize,
}
impl<B: Storage> Cache<B> {
    pub fn new(storage: B) -> Self {
        Self {
            storage,
            id: NEXT_CACHE.fetch_add(1, Ordering::Relaxed),
            entries: core::array::from_fn(|_| None),
            owners: [None; CAPACITY],
            count: 0,
            owner_count: 0,
        }
    }
    /// Actual original constructor passes an additive dword sum, not a hash.
    /// Equal-length checksum collisions deliberately reuse and overwrite bytes.
    pub fn handoff(&mut self, image: &[u8], checksum: u32, owner: u64) -> Handoff {
        let fail = |status| Handoff {
            status: NvStatus(status),
            published: None,
        };
        if image.is_empty() || image.len() > u32::MAX as usize {
            return fail(0x1f);
        }
        // Original allocates even when it will reuse an existing cache image.
        let mut candidate = match self.storage.allocate(image.len()) {
            Ok(value) => value,
            Err(source) => {
                crate::note::dropped("src/nvidia/src/gpu/rom_cache.rs:66", source);
                return fail(0x51);
            }
        };
        if candidate.as_ref().len() != image.len() || candidate.as_mut().len() != image.len() {
            self.storage.free(candidate);
            return fail(0x40);
        }
        candidate.as_mut().copy_from_slice(image);
        let existing = self.entries[..self.count].iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|e| e.buffer.as_ref().len() == image.len() && e.checksum == checksum)
        });
        let index = if let Some(index) = existing {
            let Some(entry) = self.entries[index].as_mut() else {
                self.storage.free(candidate);
                return fail(0x40);
            };
            entry.references = entry.references.wrapping_add(1);
            entry.buffer.as_mut().copy_from_slice(image);
            self.storage.free(candidate);
            index
        } else {
            if self.count == CAPACITY {
                self.storage.free(candidate);
                return fail(0x1a);
            }
            let index = self.count;
            self.entries[index] = Some(Entry {
                buffer: candidate,
                checksum,
                references: 1,
            });
            self.count += 1;
            index
        };
        let handle = Handle {
            cache: self.id,
            index,
        };
        if owner != 0 {
            if let Some(slot) = self.owners[..self.owner_count]
                .iter_mut()
                .find(|entry| entry.is_some_and(|entry| entry.key == owner))
            {
                // Original logs disagreement but overwrites association without
                // releasing its previous image's reference.
                *slot = Some(Owner { key: owner, index });
            } else {
                if self.owner_count == CAPACITY {
                    return Handoff {
                        status: NvStatus(0x1a),
                        published: Some(handle),
                    };
                }
                self.owners[self.owner_count] = Some(Owner { key: owner, index });
                self.owner_count += 1;
            }
        }
        Handoff {
            status: NvStatus::OK,
            published: Some(handle),
        }
    }
    pub fn release(&mut self, handle: Handle) -> NvStatus {
        if handle.cache != self.id {
            return NvStatus(0x4a);
        }
        let Some(entry) = self.entries.get_mut(handle.index).and_then(Option::as_mut) else {
            return NvStatus(0x4a);
        };
        if entry.references == 0 {
            return NvStatus(0x40);
        }
        entry.references -= 1;
        NvStatus::OK
    }
    /// Original owner lookup does not acquire an additional image reference.
    pub fn lookup(&self, owner: u64) -> Result<(Handle, usize, u32), NvStatus> {
        if owner != 0 {
            if let Some(entry) = self.owners[..self.owner_count]
                .iter()
                .flatten()
                .find(|e| e.key == owner)
            {
                let Some(image) = self.entries[entry.index].as_ref() else {
                    return Err(NvStatus(0x57));
                };
                return Ok((
                    Handle {
                        cache: self.id,
                        index: entry.index,
                    },
                    image.buffer.as_ref().len(),
                    image.checksum,
                ));
            }
        }
        Err(NvStatus(0x57))
    }
    pub fn bytes(&self, handle: Handle) -> Result<&[u8], NvStatus> {
        if handle.cache != self.id {
            return Err(NvStatus(0x4a));
        }
        self.entries
            .get(handle.index)
            .and_then(Option::as_ref)
            .map(|e| e.buffer.as_ref())
            .ok_or(NvStatus(0x4a))
    }
    pub fn references(&self, handle: Handle) -> Result<u32, NvStatus> {
        if handle.cache != self.id {
            return Err(NvStatus(0x4a));
        }
        self.entries
            .get(handle.index)
            .and_then(Option::as_ref)
            .map(|e| e.references)
            .ok_or(NvStatus(0x4a))
    }
    pub const fn count(&self) -> usize {
        self.count
    }
    pub const fn owner_count(&self) -> usize {
        self.owner_count
    }
}
impl<B: Storage> Drop for Cache<B> {
    fn drop(&mut self) {
        // Original shutdown frees even referenced entries (with diagnostics).
        // Rust borrows cannot outlive self; owning module must drain external
        // users before dropping a cache exported through any future FFI.
        for entry in &mut self.entries {
            if let Some(entry) = entry.take() {
                self.storage.free(entry.buffer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use self::std::{cell::Cell, rc::Rc, vec, vec::Vec};
    use super::*;
    struct Memory {
        fail: Rc<Cell<bool>>,
        allocations: Rc<Cell<usize>>,
    }
    impl Storage for Memory {
        type Buffer = Vec<u8>;
        fn allocate(&mut self, bytes: usize) -> Result<Vec<u8>, NvStatus> {
            if self.fail.replace(false) {
                return Err(NvStatus(0x51));
            }
            self.allocations.set(self.allocations.get() + 1);
            Ok(vec![0; bytes])
        }
        fn free(&mut self, _: Vec<u8>) {
            self.allocations.set(self.allocations.get() - 1);
        }
    }
    struct Case {
        scenario: usize,
        op: [u32; 6],
        status: u32,
        published: i32,
        count: usize,
        owners: usize,
        entries: [[u32; 5]; 32],
        owner_rows: [[u32; 2]; 32],
    }
    include!("rom_cache_vectors.rs");
    #[test]
    fn original_cache_bytes_references_associations_and_failure_staging() {
        for scenario in 0..3 {
            let fail = Rc::new(Cell::new(false));
            let allocations = Rc::new(Cell::new(0));
            let mut cache = Cache::new(Memory {
                fail: fail.clone(),
                allocations: allocations.clone(),
            });
            for (case_index, case) in CACHE_CASES
                .iter()
                .enumerate()
                .filter(|(_, c)| c.scenario == scenario)
            {
                let [kind, size, checksum, payload, owner, allocation_failure] = case.op;
                fail.set(allocation_failure != 0);
                let (status, published) = match kind {
                    0 => {
                        let mut image = [0u8; 8];
                        image[..4].copy_from_slice(&payload.to_le_bytes());
                        image[4..].copy_from_slice(&checksum.wrapping_sub(payload).to_le_bytes());
                        let result =
                            cache.handoff(&image[..size as usize], checksum, u64::from(owner));
                        (result.status, result.published)
                    }
                    1 => (
                        cache.release(Handle {
                            cache: cache.id,
                            index: size as usize,
                        }),
                        None,
                    ),
                    2 => match cache.lookup(u64::from(owner)) {
                        Ok((handle, _, _)) => (NvStatus::OK, Some(handle)),
                        Err(status) => (status, None),
                    },
                    _ => unreachable!(),
                };
                assert_eq!(status.0, case.status, "case {case_index}");
                assert_eq!(
                    published.map_or(-1, |h| h.index as i32),
                    case.published,
                    "case {case_index}"
                );
                assert_eq!(
                    (cache.count(), cache.owner_count()),
                    (case.count, case.owners),
                    "case {case_index}"
                );
                assert_eq!(
                    allocations.get(),
                    cache.count(),
                    "candidate allocations freed: {case_index}"
                );
                for (i, expected) in case.entries[..case.count].iter().enumerate() {
                    let entry = cache.entries[i].as_ref().unwrap();
                    let bytes: &[u8] = entry.buffer.as_ref();
                    assert_eq!(
                        [
                            bytes.len() as u32,
                            entry.checksum,
                            entry.references,
                            crate::le::u32(bytes, 0),
                            crate::le::u32(bytes, 4)
                        ],
                        *expected,
                        "case {case_index} entry {i}"
                    );
                }
                for (i, expected) in case.owner_rows[..case.owners].iter().enumerate() {
                    let entry = cache.owners[i].unwrap();
                    assert_eq!(
                        [entry.key as u32, entry.index as u32],
                        *expected,
                        "case {case_index} owner {i}"
                    );
                }
            }
            drop(cache);
            assert_eq!(allocations.get(), 0);
        }
    }
    #[test]
    fn handles_are_bound_to_their_cache_owner() {
        let fail = Rc::new(Cell::new(false));
        let allocations = Rc::new(Cell::new(0));
        let mut a = Cache::new(Memory {
            fail: fail.clone(),
            allocations: allocations.clone(),
        });
        let mut b = Cache::new(Memory { fail, allocations });
        let handle = a.handoff(&[0; 8], 0, 1).published.unwrap();
        assert_eq!(b.release(handle), NvStatus(0x4a));
        assert_eq!(b.bytes(handle), Err(NvStatus(0x4a)));
    }
}
