use super::super::{
    engine_cache::EngineCache,
    engine_discovery::Topology,
    fault_decode::{AddressPolicy, OorArchitecture},
    fault_ring::Packet,
};
use super::*;
mod engine_original {
    include!("engine_cache_vectors.rs");
}
#[path = "fault_channel_lookup_vectors.rs"]
mod original;
fn fault(aperture: u32, address: u64, gfid: u32) -> Parsed {
    let mut parsed = Parsed::decode(
        &Packet([0, 0, 0, 0, 0, 0, 7, 0x80000000]),
        AddressPolicy::new(OorArchitecture::X86_64, 48, 1 << 49).unwrap(),
        RuntimeVariant::PfMonolithic,
    )
    .unwrap();
    parsed.instance_aperture = aperture;
    parsed.instance_address = address;
    parsed.gfid = gfid;
    parsed
}
fn cache(gpu: GpuId) -> EngineCache<4> {
    let mut masks = [0; 16];
    masks[0] = (1 << 2) | (1 << 3) | (1 << 4);
    masks[1] = 1 << 3;
    let topology = Topology {
        pbdma_count: 2,
        fault_id_base: 0x20,
        runlist_masks: masks,
        device_words: *engine_original::VECTORS[0].0,
        skip_unknown_devices: false,
    };
    let mut cache = EngineCache::new(gpu).unwrap();
    cache.construct(cache.owner(), &topology).unwrap();
    cache
}
#[test]
fn original_lookup_normalizes_sysmem_but_preserves_video_address_and_gfid() {
    for &(aperture, address, gfid, records, status, index) in original::VECTORS {
        let mut registry = Channels::<usize, 3>::new(GpuId(7)).unwrap();
        for (i, &(ap, addr, gf, present)) in records.iter().enumerate() {
            if present {
                registry
                    .insert(
                        Instance {
                            address: addr,
                            aperture: Aperture::from_fault(ap).unwrap(),
                            gfid: gf,
                        },
                        2,
                        i,
                    )
                    .unwrap();
            }
        }
        match registry.lookup(&fault(aperture, address, gfid)) {
            Ok(token) => {
                assert_eq!(status, 0);
                assert_eq!(
                    registry.channel_mut(token).unwrap().resources,
                    index as usize
                );
            }
            Err(Error::Original(error)) => assert_eq!(error.0, status),
            Err(error) => panic!("unexpected {error:?}"),
        }
    }
}
#[test]
fn foreign_and_reused_tokens_cannot_remove_owned_channel_resources() {
    let mut a = Channels::<usize, 1>::new(GpuId(7)).unwrap();
    let mut b = Channels::<usize, 1>::new(GpuId(7)).unwrap();
    let instance = Instance {
        address: 0x12345000,
        aperture: Aperture::Coherent,
        gfid: 0,
    };
    let first = a.insert(instance, 2, 10).unwrap();
    assert_eq!(b.remove(first), Err(Error::Token));
    assert_eq!(
        a.insert(
            Instance {
                aperture: Aperture::Noncoherent,
                ..instance
            },
            2,
            11
        ),
        Err((Error::Duplicate, 11))
    );
    assert_eq!(a.remove(first), Ok(10));
    let second = a.insert(instance, 2, 12).unwrap();
    assert_ne!(first, second);
    assert_eq!(a.remove(first), Err(Error::Token));
    assert_eq!(a.remove(second), Ok(12));
}
#[test]
fn actual_resource_owner_and_exception_remain_retained_after_prepared_failure() {
    let gpu = GpuId(7);
    let cache = cache(gpu);
    let view = cache.published(cache.owner()).unwrap();
    let runlist = engine_discovery::translate(view.records(), Selector::Index(0), Column::RUNLIST)
        .unwrap()
        .value;
    let mut registry = Channels::<usize, 1>::new(gpu).unwrap();
    let instance = Instance {
        address: 0x12345000,
        aperture: Aperture::Coherent,
        gfid: 0,
    };
    let token = registry.insert(instance, runlist, 10).unwrap();
    let parsed = fault(3, instance.address, 0);
    {
        let mut recovery = registry
            .prepare(
                parsed,
                &view,
                FaultMask::from_rc_hal(gpu, parsed.engine, 1 << 22).unwrap(),
                RuntimeVariant::PfMonolithic,
            )
            .unwrap();
        let prepared = *recovery.prepared().expect("pending recovery");
        assert_ne!(prepared.mask & (1 << 6), 0);
        assert_ne!(prepared.mask & (1 << 22), 0);
        assert_ne!(prepared.mask & (1 << prepared.rc_engine), 0);
        assert_eq!(prepared.exception, parsed.exception());
        *recovery.resources() = 11;
        recovery.fail(NvStatus(0x65));
    }
    assert_eq!(registry.remove(token), Err(Error::Busy));
    assert_eq!(
        registry.recovery(token).unwrap().unwrap().state,
        RecoveryState::Failed(NvStatus(0x65))
    );
    assert!(matches!(
        registry.prepare(
            parsed,
            &view,
            FaultMask::from_rc_hal(gpu, parsed.engine, 0).unwrap(),
            RuntimeVariant::PfMonolithic
        ),
        Err(Error::Busy)
    ));
    assert_eq!(registry.channel_mut(token).unwrap().resources, 11);
}
#[test]
fn wrong_gpu_mask_or_unresolved_engine_does_not_start_recovery() {
    let gpu = GpuId(7);
    let cache = cache(gpu);
    let view = cache.published(cache.owner()).unwrap();
    let mut registry = Channels::<usize, 1>::new(gpu).unwrap();
    let parsed = fault(2, 0x12345000, 0);
    let token = registry
        .insert(
            Instance {
                address: parsed.instance_address,
                aperture: Aperture::Coherent,
                gfid: 0,
            },
            99,
            10,
        )
        .unwrap();
    assert!(matches!(
        registry.prepare(
            parsed,
            &view,
            FaultMask::from_rc_hal(GpuId(8), 7, 0).unwrap(),
            RuntimeVariant::PfMonolithic
        ),
        Err(Error::Gpu)
    ));
    assert!(matches!(
        registry.prepare(
            parsed,
            &view,
            FaultMask::from_rc_hal(gpu, 8, 0).unwrap(),
            RuntimeVariant::PfMonolithic
        ),
        Err(Error::InvalidMask)
    ));
    assert!(matches!(
        registry.prepare(
            parsed,
            &view,
            FaultMask::from_rc_hal(gpu, 7, 0).unwrap(),
            RuntimeVariant::PfMonolithic
        ),
        Err(Error::Original(NvStatus(0x57)))
    ));
    assert!(registry.recovery(token).unwrap().is_none());
    assert_eq!(registry.remove(token), Ok(10));
    assert_eq!(
        FaultMask::from_rc_hal(gpu, 7, 1 << 61),
        Err(Error::InvalidMask)
    );
}
#[path = "fault_rc_prepare_vectors.rs"]
mod rc_original;
#[test]
fn original_rc_preparation_prefix_mask_assembly_matches() {
    for &(rc_engine, fault_bits, expected) in rc_original::VECTORS {
        assert_eq!(
            FaultMask::from_rc_hal(GpuId(7), 7, fault_bits)
                .unwrap()
                .merge_channel(rc_engine),
            Ok(expected)
        );
    }
}
#[test]
fn owned_gr_recording_stage_is_exactly_once_and_does_not_complete_reset() {
    use super::super::gr_fault::{Context, Disposition, History, Runtime};
    let gpu = GpuId(7);
    let cache = cache(gpu);
    let view = cache.published(cache.owner()).unwrap();
    let runlist = engine_discovery::translate(view.records(), Selector::Index(0), Column::RUNLIST)
        .unwrap()
        .value;
    let mut registry = Channels::<Runtime<usize, usize>, 1>::new(gpu).unwrap();
    let runtime = Runtime {
        channel: 11,
        gr: Some(Context::new(gpu, 22, History::default())),
    };
    let instance = Instance {
        address: 0x12345000,
        aperture: Aperture::Coherent,
        gfid: 0,
    };
    let token = match registry.insert(instance, runlist, runtime) {
        Ok(t) => t,
        Err(_) => panic!("valid owner"),
    };
    let parsed = fault(2, instance.address, 0);
    {
        let mut recovery = registry
            .prepare(
                parsed,
                &view,
                FaultMask::from_rc_hal(gpu, parsed.engine, 0).unwrap(),
                RuntimeVariant::PfMonolithic,
            )
            .unwrap();
        assert_eq!(recovery.record_gr_context(), Ok(Disposition::Recorded));
        assert_eq!(recovery.record_gr_context(), Err(Error::Busy));
        assert_eq!(recovery.resources().gr.as_ref().unwrap().history().len(), 1);
        assert_eq!(
            recovery
                .resources()
                .gr
                .as_ref()
                .unwrap()
                .history()
                .entry(0)
                .unwrap()
                .fault_type,
            parsed.fault_type
        );
        assert!(recovery.prepared().expect("pending recovery").gr_recorded);
        assert_eq!(
            recovery.prepared().expect("pending recovery").state,
            RecoveryState::Prepared
        );
    }
    assert!(matches!(registry.remove(token), Err(Error::Busy)));
}
#[test]
fn missing_or_foreign_unicast_context_fails_with_owned_channel_still_retained() {
    use super::super::gr_fault::{Context, History, Runtime};
    let gpu = GpuId(7);
    let cache = cache(gpu);
    let view = cache.published(cache.owner()).unwrap();
    let runlist = engine_discovery::translate(view.records(), Selector::Index(0), Column::RUNLIST)
        .unwrap()
        .value;
    for foreign in [false, true] {
        let mut registry = Channels::<Runtime<usize, usize>, 1>::new(gpu).unwrap();
        let instance = Instance {
            address: 0x12345000,
            aperture: Aperture::Coherent,
            gfid: 0,
        };
        let runtime = Runtime {
            channel: 11,
            gr: foreign.then(|| Context::new(GpuId(8), 22, History::default())),
        };
        let token = match registry.insert(instance, runlist, runtime) {
            Ok(t) => t,
            Err(_) => panic!("valid owner"),
        };
        let parsed = fault(2, instance.address, 0);
        {
            let mut recovery = registry
                .prepare(
                    parsed,
                    &view,
                    FaultMask::from_rc_hal(gpu, parsed.engine, 0).unwrap(),
                    RuntimeVariant::PfMonolithic,
                )
                .unwrap();
            assert_eq!(
                recovery.record_gr_context(),
                Err(if foreign {
                    Error::Gpu
                } else {
                    Error::Original(NvStatus(0x57))
                })
            );
            assert!(!recovery.prepared().expect("pending recovery").gr_recorded);
            assert!(matches!(
                recovery.prepared().unwrap().state,
                RecoveryState::Failed(_)
            ));
            assert_eq!(recovery.resources().channel, 11);
        }
        assert!(matches!(registry.remove(token), Err(Error::Busy)));
    }
}
