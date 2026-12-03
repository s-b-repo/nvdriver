//! Selected GV100 PF PMC0 route table and bidirectional engine selection.
use super::stall;
use crate::gpu::registers::RegisterIo;
use crate::mmu::{
    engine_cache::Published,
    engine_discovery::{translate, Column, EngineRecord, Selector},
};
use nv_rs_abi::NvStatus;

/// MC_ENGINE_BITVECTOR width in closed 580.
const ENGINE_COUNT: u16 = 0xb3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Engine(u16);

impl Engine {
    pub fn new(index: u16) -> Result<Self, NvStatus> {
        if index >= ENGINE_COUNT {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(Self(index))
    }

    pub fn index(self) -> u16 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Engines([u64; 3]);

impl Engines {
    pub fn intersection(&self, other: &Self) -> Self {
        Self(core::array::from_fn(|index| self.0[index] & other.0[index]))
    }

    pub fn is_empty(&self) -> bool {
        self.0[0] | self.0[1] | self.0[2] == 0
    }

    pub fn insert(&mut self, engine: Engine) {
        let index = usize::from(engine.0);
        self.0[index / 64] |= 1 << (index % 64);
    }

    pub fn contains(&self, engine: Engine) -> bool {
        let index = usize::from(engine.0);
        (self.0[index / 64] & (1 << (index % 64))) != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route {
    pub engine: Engine,
    pub pmc: u32,
}

impl Route {
    /// The stall vector chosen for a device engine by its own interrupt HAL.
    /// The original invalid vector `u32::MAX` yields a zero mask.
    pub fn device(engine: Engine, stall_vector: u32, uses_leaf_tree: bool) -> Self {
        let pmc = if uses_leaf_tree || stall_vector == u32::MAX {
            0
        } else {
            1u32.rotate_left(stall_vector)
        };
        Self { engine, pmc }
    }
}

// _nv037647rm supplies these fifteen rows from closed .rodata+0x4d3bf60.
// Their order and zero-mask row are retained.
const FIXED: [Route; 15] = [
    Route {
        engine: Engine(0x04),
        pmc: 0x0000_0100,
    },
    Route {
        engine: Engine(0x03),
        pmc: 0x0000_2000,
    },
    Route {
        engine: Engine(0x01),
        pmc: 0x0010_0000,
    },
    Route {
        engine: Engine(0x08),
        pmc: 0x0020_0000,
    },
    Route {
        engine: Engine(0x0e),
        pmc: 0x0100_0000,
    },
    Route {
        engine: Engine(0x2b),
        pmc: 0x0200_0000,
    },
    Route {
        engine: Engine(0x02),
        pmc: 0x0400_0000,
    },
    Route {
        engine: Engine(0x07),
        pmc: 0x1000_0000,
    },
    Route {
        engine: Engine(0x0b),
        pmc: 0x2000_0000,
    },
    Route {
        engine: Engine(0x0d),
        pmc: 0x4000_0000,
    },
    Route {
        engine: Engine(0x2d),
        pmc: 0x0008_0000,
    },
    Route {
        engine: Engine(0x2e),
        pmc: 0x0000_0200,
    },
    Route {
        engine: Engine(0x31),
        pmc: 0x0040_0000,
    },
    Route {
        engine: Engine(0x9c),
        pmc: 0,
    },
    Route {
        engine: Engine(0x32),
        pmc: 0x0800_0000,
    },
];

/// A borrow of the initialized device-specific rows. The owner must retain the
/// actual rows from this GPU's engine discovery for the handler's lifetime.
pub struct StallRoutes<'a> {
    device: &'a [Route],
}

fn stall_vector(records: &[EngineRecord], descriptor: u32, bound: u32) -> Result<u32, NvStatus> {
    // The selected Graphics, OBJCE, OBJMSENC, OBJBSP and OBJSEC2
    // providers use bound descriptor column 7 plus the zero GV100 base.
    if !matches!(
        descriptor >> 8,
        0xd334df | 0x793ceb | 0xe97b6c | 0x8f99e1 | 0x28c408
    ) {
        return Err(NvStatus::NOT_SUPPORTED);
    }
    Ok(translate(
        records,
        Selector::Column(Column::DESCRIPTOR, bound),
        Column::INTERRUPT_BIT,
    )?
    .value)
}

impl<'a> StallRoutes<'a> {
    pub fn new(device: &'a [Route]) -> Self {
        Self { device }
    }

    /// Construct the dynamic suffix from the initialized GV100 FIFO cache.
    /// The caller resolves each descriptor against this GPU's engine graph,
    /// returning the requested object's actual bound FIFO descriptor. A
    /// confirmed missing interrupt interface returns None, matching the
    /// original zero-mask row. An unavailable graph returns an error.
    /// An error leaves the caller's private storage unpublished.
    pub fn from_fifo(
        cache: &'a Published<'_>,
        storage: &'a mut [Route],
        mut bound_engine: impl FnMut(u32) -> Result<Option<u32>, NvStatus>,
    ) -> Result<Self, NvStatus> {
        let records = cache.records();
        let count = cache.hardware_count();
        let slots = storage.get_mut(..count).ok_or(NvStatus(0x51))?;
        for (index, slot) in slots.iter_mut().enumerate() {
            let selector = Selector::Index(index as u32);
            let index = translate(records, selector, Column::MC_ENGINE)?.value;
            let id = u16::try_from(index).map_err(|source| {
                crate::note::mapped(
                    "src/nvidia/src/gpu/gv100_stall_routes.rs:181",
                    NvStatus::INVALID_ARGUMENT,
                    source,
                )
            })?;
            let engine = Engine::new(id)?;
            let descriptor = translate(records, selector, Column::DESCRIPTOR)?.value;
            let vector = match bound_engine(descriptor)? {
                Some(bound) => stall_vector(records, descriptor, bound)?,
                None => u32::MAX,
            };
            *slot = Route::device(engine, vector, false);
        }
        Ok(Self::new(slots))
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &Route> {
        FIXED.iter().chain(self.device)
    }

    /// _nv037524rm keeps every engine sharing an asserted PMC bit.
    pub fn decode(&self, pmc: u32) -> Engines {
        let mut engines = Engines::default();
        for route in self.rows() {
            if pmc & route.pmc != 0 {
                engines.insert(route.engine);
            }
        }
        engines
    }

    /// _nv037523rm ORs every row for each selected engine.
    pub fn encode(&self, engines: &Engines) -> u32 {
        self.rows()
            .filter(|route| engines.contains(route.engine))
            .fold(0, |mask, route| mask | route.pmc)
    }

    /// _nv037628rm samples PMC0 then translates it through this table.
    /// The outer IRQ path must qualify power and device liveness separately.
    pub fn pending(&self, io: &mut impl RegisterIo) -> Result<Engines, NvStatus> {
        Ok(self.decode(stall::read_pending(io)?))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn preserves_shared_bits_alias_rows_and_unmapped_engines() {
        let timer = Engine(4);
        let extra = Engine(178);
        let rows = [
            Route::device(timer, 3, false),
            Route::device(extra, 8, false),
            Route::device(Engine(10), 8, true),
            Route::device(Engine(11), u32::MAX, false),
        ];
        let table = StallRoutes::new(&rows);
        let selected = table.decode(0x9000_0100);
        for engine in [timer, extra, Engine(7)] {
            assert!(selected.contains(engine));
        }
        for engine in [Engine(10), Engine(11), Engine(0x9c)] {
            assert!(!selected.contains(engine));
        }
        assert_eq!(table.encode(&selected), 0x1000_0108);
        assert_eq!(table.decode(0x8000_0000), Engines::default());
        assert_eq!(Engine::new(179), Err(NvStatus::INVALID_ARGUMENT));
    }

    #[test]
    #[ignore = "requires the original ELF stall-routing oracle"]
    fn compare_original_route_conversion() {
        let path = std::env::var_os("NV_RS_GV100_ROUTE_ORACLE").expect("generate the oracle first");
        let fixture = std::fs::read_to_string(path).unwrap();
        let device_rows = [
            Route::device(Engine(4), 3, false),
            Route::device(Engine(178), 8, false),
            Route::device(Engine(10), 8, true),
            Route::device(Engine(11), u32::MAX, false),
            Route::device(Engine(12), 32, false),
        ];
        let profiles = [StallRoutes::new(&[]), StallRoutes::new(&device_rows)];
        let mut count = 0;
        for line in fixture.lines() {
            let values: std::vec::Vec<u64> = line
                .split_whitespace()
                .map(|word| u64::from_str_radix(word, 16).unwrap())
                .collect();
            let [profile, pending, e0, e1, e2, d0, d1, d2, encoded] = values.as_slice() else {
                panic!("malformed original route oracle");
            };
            let routes = &profiles[*profile as usize];
            assert_eq!(routes.decode(*pending as u32), Engines([*d0, *d1, *d2]));
            assert_eq!(routes.encode(&Engines([*e0, *e1, *e2])), *encoded as u32);
            count += 1;
        }
        assert_eq!(count, 432, "incomplete original route matrix");
    }

    #[test]
    #[ignore = "requires the original ELF stall-provider oracle"]
    fn compare_original_stall_providers() {
        let path =
            std::env::var_os("NV_RS_GV100_PROVIDER_ORACLE").expect("generate the oracle first");
        let fixture = std::fs::read_to_string(path).unwrap();
        let mut count = 0;
        for line in fixture.lines() {
            let values: std::vec::Vec<u32> = line
                .split_whitespace()
                .map(|word| u32::from_str_radix(word, 16).unwrap())
                .collect();
            let [descriptor, bound, query, first_bit, status, expected] = values.as_slice() else {
                panic!("malformed original provider oracle");
            };
            let mut row = [0; 100];
            row[..4].copy_from_slice(&bound.to_le_bytes());
            row[28..32].copy_from_slice(&first_bit.to_le_bytes());
            let first = EngineRecord::from_bytes(&row).unwrap();
            row[28..32].copy_from_slice(&(first_bit ^ 31).to_le_bytes());
            let second = EngineRecord::from_bytes(&row).unwrap();
            let actual = stall_vector(&[first, second], *descriptor, *query);
            let expected = if *status == 0 {
                Ok(*expected)
            } else {
                Err(NvStatus(*status))
            };
            assert_eq!(actual, expected, "{line}");
            count += 1;
        }
        assert_eq!(count, 320, "incomplete original provider matrix");
    }
}
