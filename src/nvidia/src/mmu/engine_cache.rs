//! Owned CPU engine cache built from a validated GV100 topology snapshot.
//! Publication means immutable software records, never GPU/channel readiness.
use super::engine_discovery::{self, EngineRecord, Topology};
use crate::gpu::{registers::RegisterIo, timeout::GpuId, RuntimeVariant};
use core::{
    num::NonZeroU32,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    identity: u64,
    gpu: GpuId,
}
impl Owner {
    pub const fn gpu(self) -> GpuId {
        self.gpu
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Empty = 0,
    Building,
    Failed,
    Published,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Owner,
    Capacity,
    NotPublished,
    State,
    NoHardware,
    Discovery(engine_discovery::Error),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildFailure {
    pub error: Error,
    pub retained_records: usize,
}
pub struct Published<'a> {
    owner: Owner,
    records: &'a [EngineRecord],
    software_source: u32,
}
impl<'a> Published<'a> {
    pub fn owner(&self) -> Owner {
        self.owner
    }
    pub fn records(&self) -> &[EngineRecord] {
        self.records
    }
    /// The records for the whole borrow of the cache.
    pub fn into_records(self) -> &'a [EngineRecord] {
        self.records
    }
    pub fn software_source(&self) -> u32 {
        self.software_source
    }
    pub fn hardware_count(&self) -> usize {
        self.records.len() - 1
    }
}
/// Caller supplies storage for this fixed-capacity owner, preferably directly in
/// its allocated GPU object. No second allocator or raw consumer pointer exists.
/// Safe borrowed publication prevents clear/rebuild while a consumer holds a view.
///
/// Plain integers, `State` and an optional non-zero word: the all-zero bit
/// pattern is a valid cache in state `Empty` with no owner identity, including
/// when a zeroing OS allocator supplies it. `adopt` then gives it an owner.
/// Keep that initialization contract when extending this type.
pub struct EngineCache<const N: usize> {
    owner: Owner,
    state: State,
    records: [EngineRecord; N],
    count: usize,
    software_source: Option<NonZeroU32>,
}
impl<const N: usize> EngineCache<N> {
    #[inline(always)]
    pub fn new(gpu: GpuId) -> Result<Self, Error> {
        if N == 0 {
            return Err(Error::Capacity);
        }
        let identity = NEXT_OWNER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|source| {
                crate::note::translated(
                    "src/nvidia/src/mmu/engine_cache.rs:88",
                    Error::Capacity,
                    source,
                )
            })?;
        Ok(Self {
            owner: Owner { identity, gpu },
            state: State::Empty,
            records: [EngineRecord::EMPTY; N],
            count: 0,
            software_source: None,
        })
    }
    /// Take ownership of an empty cache in place, with a new identity. A
    /// kernel caller cannot move a cache through its stack; it applies this to
    /// zeroed storage instead (see the type's contract).
    pub fn adopt(&mut self, gpu: GpuId) -> Result<Owner, Error> {
        if N == 0 {
            return Err(Error::Capacity);
        }
        if self.state != State::Empty || self.count != 0 || self.software_source.is_some() {
            return Err(Error::State);
        }
        let identity = NEXT_OWNER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|source| {
                crate::note::translated(
                    "src/nvidia/src/mmu/engine_cache.rs:109",
                    Error::Capacity,
                    source,
                )
            })?;
        self.owner = Owner { identity, gpu };
        Ok(self.owner)
    }
    pub fn owner(&self) -> Owner {
        self.owner
    }
    pub fn state(&self) -> State {
        self.state
    }
    fn verify(&self, owner: Owner) -> Result<(), Error> {
        if owner == self.owner {
            Ok(())
        } else {
            Err(Error::Owner)
        }
    }
    /// Run lazy GV100 discovery from the caller's same-device register owner.
    /// An MMIO error leaves the cache empty so the caller can retry. A failure
    /// after record construction begins retains the private staging as usual.
    pub fn discover(
        &mut self,
        owner: Owner,
        io: &mut impl RegisterIo,
        variant: RuntimeVariant,
        scratch: &mut Topology,
    ) -> Result<(), BuildFailure> {
        let error = |error| BuildFailure {
            error,
            retained_records: self.count,
        };
        self.verify(owner).map_err(error)?;
        if variant != RuntimeVariant::PfMonolithic {
            return Err(error(Error::Discovery(engine_discovery::Error::Runtime)));
        }
        match self.state {
            State::Published => return Ok(()),
            State::Empty => (),
            _ => return Err(error(Error::State)),
        }
        scratch
            .read_into(io, variant)
            .map_err(|e| error(Error::Discovery(e)))?;
        self.construct(owner, scratch)
    }

    /// Idempotent when published, like the original non-NULL cache fast path.
    /// Failed staging stays owned and hidden from consumers until discarded.
    pub fn construct(&mut self, owner: Owner, topology: &Topology) -> Result<(), BuildFailure> {
        let error = |error, count| BuildFailure {
            error,
            retained_records: count,
        };
        self.verify(owner).map_err(|e| error(e, self.count))?;
        if self.state == State::Published {
            return Ok(());
        }
        if self.state != State::Empty {
            return Err(error(Error::State, self.count));
        }
        self.state = State::Building;
        let built = (|| -> Result<(), Error> {
            let mut highest = None;
            let mut engines = topology.engines();
            for engine in engines.by_ref() {
                let engine = engine.map_err(Error::Discovery)?;
                if self.count + 1 >= N {
                    return Err(Error::Capacity);
                }
                let rank =
                    engine_discovery::metadata_rank(engine.descriptor).map_err(Error::Discovery)?;
                if highest.is_none_or(|(old, _)| rank > old) {
                    highest = Some((rank, engine.descriptor));
                }
                self.records[self.count] = EngineRecord::from_hardware(engine);
                self.count += 1;
            }
            let (_, descriptor) = highest.ok_or(Error::NoHardware)?;
            engine_discovery::normalize_copy_pbdmas(&mut self.records[..self.count])
                .map_err(Error::Discovery)?;
            let source = self.records[..self.count]
                .iter()
                .find(|row| row.descriptor() == descriptor)
                .ok_or(Error::NoHardware)?;
            self.records[self.count] =
                EngineRecord::software_from(source, engines.trailing_skipped());
            self.count += 1;
            self.software_source = NonZeroU32::new(descriptor);
            Ok(())
        })();
        match built {
            Ok(()) => {
                self.state = State::Published;
                Ok(())
            }
            Err(e) => {
                self.state = State::Failed;
                Err(error(e, self.count))
            }
        }
    }
    pub fn published(&self, owner: Owner) -> Result<Published<'_>, Error> {
        self.verify(owner)?;
        if self.state != State::Published {
            return Err(Error::NotPublished);
        }
        Ok(Published {
            owner,
            records: &self.records[..self.count],
            software_source: self.software_source.ok_or(Error::NotPublished)?.get(),
        })
    }
    /// Diagnostic access remains distinct from published cache consumption.
    pub fn unpublished_diagnostics(&self, owner: Owner) -> Result<&[EngineRecord], Error> {
        self.verify(owner)?;
        if self.state == State::Published {
            return Err(Error::State);
        }
        Ok(&self.records[..self.count])
    }
    /// Explicit cleanup of private staging after failure. It cannot clear a
    /// published cache and never frees an external GPU/channel resource.
    pub fn discard_unpublished(&mut self, owner: Owner) -> Result<(), Error> {
        self.verify(owner)?;
        if self.state == State::Published {
            return Err(Error::State);
        }
        self.erase();
        Ok(())
    }
    /// GPU owner calls this only after its engine-cache users have detached.
    /// Rust borrowing also prevents calling it while any published view is live.
    pub fn clear(&mut self, owner: Owner) -> Result<(), Error> {
        self.verify(owner)?;
        self.erase();
        Ok(())
    }
    fn erase(&mut self) {
        self.records.fill(EngineRecord::EMPTY);
        self.count = 0;
        self.software_source = None;
        self.state = State::Empty;
    }
}
const _: () = assert!(core::mem::size_of::<EngineRecord>() == 100);
#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;
    mod oracle {
        include!("engine_cache_vectors.rs");
    }
    fn topology(words: &[u32; 64]) -> Topology {
        let mut masks = [0; 16];
        masks[0] = (1 << 2) | (1 << 3) | (1 << 4);
        masks[1] = 1 << 3;
        Topology {
            pbdma_count: 2,
            fault_id_base: 0x20,
            runlist_masks: masks,
            device_words: *words,
            skip_unknown_devices: false,
        }
    }

    struct DiscoveryRegisters {
        topology: Topology,
        reads: usize,
        fail: bool,
    }

    impl RegisterIo for DiscoveryRegisters {
        fn read32(&mut self, offset: u32) -> Result<u32, nv_rs_abi::NvStatus> {
            self.reads += 1;
            match offset {
                0x2004 => Ok(u32::from(self.topology.pbdma_count)
                    | (u32::from(self.topology.fault_id_base) << 16)),
                0x2390..=0x2394 => Ok(self.topology.runlist_masks[(offset as usize - 0x2390) / 4]),
                0x22700 if self.fail => Err(nv_rs_abi::NvStatus::NOT_SUPPORTED),
                0x22700..=0x227fc => {
                    Ok(self.topology.device_words[(offset as usize - 0x22700) / 4])
                }
                _ => panic!("unexpected discovery register {offset:#x}"),
            }
        }

        fn write32(&mut self, _: u32, _: u32) -> Result<(), nv_rs_abi::NvStatus> {
            panic!("discovery must be read-only")
        }
    }

    #[test]
    fn discover_to_stall_routes_uses_original_cache_fields_and_retries_reads() {
        use crate::gpu::gv100::stall_routes::{Engine, Engines, Route, StallRoutes};
        use nv_rs_abi::NvStatus;

        let (words, expected, _) = oracle::VECTORS[0];
        let mut io = DiscoveryRegisters {
            topology: topology(words),
            reads: 0,
            fail: true,
        };
        let mut cache = EngineCache::<4>::new(GpuId(7)).unwrap();
        let owner = cache.owner();
        let mut scratch = Topology::EMPTY;
        assert!(cache
            .discover(owner, &mut io, RuntimeVariant::Vf, &mut scratch)
            .is_err());
        assert_eq!(io.reads, 0);
        assert_eq!(
            cache.discover(owner, &mut io, RuntimeVariant::PfMonolithic, &mut scratch),
            Err(BuildFailure {
                error: Error::Discovery(engine_discovery::Error::Backend(NvStatus::NOT_SUPPORTED)),
                retained_records: 0,
            })
        );
        assert_eq!(cache.state(), State::Empty);
        io.reads = 0;
        io.fail = false;
        for _ in 0..2 {
            cache
                .discover(owner, &mut io, RuntimeVariant::PfMonolithic, &mut scratch)
                .unwrap();
        }
        assert_eq!(io.reads, 68);

        let published = cache.published(owner).unwrap();
        let unused = Route::device(Engine::new(0).unwrap(), u32::MAX, false);
        let mut storage = [unused; 2];
        let mut visited = Vec::new();
        let routes = StallRoutes::from_fifo(&published, &mut storage, |descriptor| {
            visited.push(descriptor);
            Ok(Some(descriptor))
        })
        .unwrap();
        assert_eq!(visited, [0xd334df00, 0x793ceb02]);
        for row in expected[..200].as_chunks::<100>().0 {
            let vector = crate::le::u32(row, 28);
            let engine = Engine::new(crate::le::u16(row, 32)).unwrap();
            let mask = 1u32 << vector;
            assert!(routes.decode(mask).contains(engine));
            let mut engine_only = Engines::default();
            engine_only.insert(engine);
            assert_eq!(routes.encode(&engine_only), mask);
        }
        assert!(matches!(
            StallRoutes::from_fifo(&published, &mut storage, |_| Ok(Some(0))),
            Err(NvStatus(0x57))
        ));
        let routes = StallRoutes::from_fifo(&published, &mut storage, |descriptor| {
            Ok((descriptor == 0xd334df00).then_some(0x793ceb02))
        })
        .unwrap();
        let mapped = crate::le::u32(expected, 128);
        assert!(routes
            .decode(1 << mapped)
            .contains(Engine::new(0x54).unwrap()));
        assert!(!routes.decode(u32::MAX).contains(Engine::new(0x11).unwrap()));
    }
    #[test]
    fn original_constructor_count_valid_fields_and_software_source_match() {
        for &(words, expected, source) in oracle::VECTORS {
            let mut cache = EngineCache::<4>::new(GpuId(7)).unwrap();
            let owner = cache.owner();
            assert!(matches!(cache.published(owner), Err(Error::NotPublished)));
            cache.construct(owner, &topology(words)).unwrap();
            let view = cache.published(owner).unwrap();
            assert_eq!(view.software_source(), source);
            assert_eq!(view.owner(), owner);
            assert_eq!(view.hardware_count(), 2);
            let actual = view
                .records()
                .iter()
                .flat_map(|r| r.to_bytes())
                .collect::<Vec<_>>();
            // The original copies inactive scratch lanes even when count=1.
            // Compare every header/name byte plus only count-valid ID lanes;
            // inactive lane nondeterminism is audited in the evidence report.
            for (actual, expected) in actual
                .as_chunks::<100>()
                .0
                .iter()
                .zip(expected.as_chunks::<100>().0)
            {
                let count = crate::le::u32(expected, 80) as usize;
                assert_eq!(&actual[..64], &expected[..64]);
                assert_eq!(&actual[64..64 + count * 4], &expected[64..64 + count * 4]);
                assert_eq!(&actual[72..72 + count * 4], &expected[72..72 + count * 4]);
                assert_eq!(
                    &actual[80..],
                    &expected[80..],
                    "SOFTWARE source={source:#x}"
                );
            }
        }
    }
    #[test]
    fn capacity_failure_retains_staging_and_cleanup_enables_retry() {
        let words = oracle::VECTORS[0].0;
        let mut cache = EngineCache::<2>::new(GpuId(7)).unwrap();
        let owner = cache.owner();
        assert_eq!(
            cache.construct(owner, &topology(words)),
            Err(BuildFailure {
                error: Error::Capacity,
                retained_records: 1
            })
        );
        assert_eq!(cache.state(), State::Failed);
        assert_eq!(cache.unpublished_diagnostics(owner).unwrap().len(), 1);
        assert!(matches!(cache.published(owner), Err(Error::NotPublished)));
        assert_eq!(
            cache.construct(owner, &topology(words)),
            Err(BuildFailure {
                error: Error::State,
                retained_records: 1
            })
        );
        cache.discard_unpublished(owner).unwrap();
        assert_eq!(cache.state(), State::Empty);
        assert!(cache.unpublished_diagnostics(owner).unwrap().is_empty());
        let mut t = topology(words);
        t.device_words[3..].fill(0);
        cache.construct(owner, &t).unwrap();
        assert_eq!(cache.published(owner).unwrap().hardware_count(), 1);
    }
    #[test]
    fn malformed_partial_build_stays_unpublished_and_owned() {
        let mut t = topology(oracle::VECTORS[0].0);
        t.device_words[4] = 0x80000003 | (99 << 2);
        let mut cache = EngineCache::<4>::new(GpuId(7)).unwrap();
        let owner = cache.owner();
        assert_eq!(
            cache.construct(owner, &t),
            Err(BuildFailure {
                error: Error::Discovery(engine_discovery::Error::UnknownEngine),
                retained_records: 1
            })
        );
        assert_eq!(cache.state(), State::Failed);
        assert!(matches!(cache.published(owner), Err(Error::NotPublished)));
        cache.discard_unpublished(owner).unwrap();
        t.device_words.fill(0);
        assert_eq!(
            cache.construct(owner, &t),
            Err(BuildFailure {
                error: Error::NoHardware,
                retained_records: 0
            })
        );
        cache.clear(owner).unwrap();
        assert_eq!(cache.state(), State::Empty);
    }
    #[test]
    fn adopting_an_empty_cache_replaces_its_owner_and_a_built_one_refuses() {
        let mut cache = EngineCache::<4>::new(GpuId(7)).unwrap();
        let old = cache.owner();
        let owner = cache.adopt(GpuId(9)).unwrap();
        assert_eq!(owner.gpu(), GpuId(9));
        assert_ne!(owner, old);
        let topology = topology(oracle::VECTORS[0].0);
        assert_eq!(
            cache.construct(old, &topology).unwrap_err().error,
            Error::Owner
        );
        cache.construct(owner, &topology).unwrap();
        assert_eq!(cache.adopt(GpuId(9)), Err(Error::State));
        cache.clear(owner).unwrap();
        assert!(cache.adopt(GpuId(9)).is_ok());
    }
    #[test]
    fn publication_is_idempotent_and_foreign_owner_tokens_never_alias() {
        let mut cache = EngineCache::<4>::new(GpuId(7)).unwrap();
        let other = EngineCache::<4>::new(GpuId(7)).unwrap();
        let owner = cache.owner();
        let foreign = other.owner();
        let mut t = topology(oracle::VECTORS[0].0);
        assert_eq!(
            cache.construct(foreign, &t),
            Err(BuildFailure {
                error: Error::Owner,
                retained_records: 0
            })
        );
        cache.construct(owner, &t).unwrap();
        let bytes = cache
            .published(owner)
            .unwrap()
            .records()
            .iter()
            .flat_map(|r| r.to_bytes())
            .collect::<Vec<_>>();
        assert_eq!(cache.discard_unpublished(owner), Err(Error::State));
        assert!(matches!(cache.published(foreign), Err(Error::Owner)));
        assert_eq!(cache.clear(foreign), Err(Error::Owner));
        t.device_words.fill(0);
        cache.construct(owner, &t).unwrap();
        assert_eq!(
            cache
                .published(owner)
                .unwrap()
                .records()
                .iter()
                .flat_map(|r| r.to_bytes())
                .collect::<Vec<_>>(),
            bytes
        );
        cache.clear(owner).unwrap();
        assert!(matches!(cache.published(owner), Err(Error::NotPublished)));
    }

    /// The original constructor's table for a physical GV100 topology, read
    /// from 0000:b3:00.0 through a read-only BAR0 mapping. The table holds
    /// devices without engine metadata, which GV100 skips.
    #[test]
    fn physical_gv100_topology_matches_original_constructor() {
        let (cfg, masks, words, expected, source) = oracle::V100;
        let mut topology = Topology {
            pbdma_count: (cfg & 0xff) as u8,
            fault_id_base: ((cfg >> 16) & 0xff) as u8,
            runlist_masks: [0; 16],
            device_words: *words,
            skip_unknown_devices: true,
        };
        let count = usize::from(topology.pbdma_count);
        topology.runlist_masks[..count].copy_from_slice(&masks[..count]);
        let mut cache = EngineCache::<22>::new(GpuId(7)).unwrap();
        let owner = cache.owner();
        cache.construct(owner, &topology).unwrap();
        let view = cache.published(owner).unwrap();
        assert_eq!(view.software_source(), source);
        assert_eq!(view.records().len() * 100, expected.len());
        for (record, expected) in view.records().iter().zip(expected.as_chunks::<100>().0) {
            let actual = record.to_bytes();
            let count = crate::le::u32(expected, 80) as usize;
            assert_eq!(&actual[..64], &expected[..64]);
            assert_eq!(&actual[64..64 + count * 4], &expected[64..64 + count * 4]);
            assert_eq!(&actual[72..72 + count * 4], &expected[72..72 + count * 4]);
            assert_eq!(&actual[80..], &expected[80..]);
        }
        // Without the GV100 property the same table is rejected, as the
        // original does with 0x56.
        topology.skip_unknown_devices = false;
        let mut strict = EngineCache::<22>::new(GpuId(7)).unwrap();
        let owner = strict.owner();
        assert_eq!(
            strict.construct(owner, &topology).unwrap_err().error,
            Error::Discovery(engine_discovery::Error::UnknownEngine)
        );
    }
}
