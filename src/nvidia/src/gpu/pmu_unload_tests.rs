extern crate std;
use super::*;
use crate::gpu::pmu_fbq::{MSGQ_HEAD, MSGQ_TAIL};
use crate::gpu::pmu_irq_service::tests::{deliveries, field, number, oracle, Model};
use std::{format, vec::Vec};

#[test]
fn detach_request_bytes() {
    let request = detach_request();
    assert_eq!(request.len(), 0x14);
    assert_eq!(&request[..4], &[0, 0x0f, 1, 0]);
    assert!(request[4..].iter().all(|byte| *byte == 0));
}

#[test]
fn unload_refuses_a_state_it_does_not_know() {
    let (mut model, mut transport) = Model::started(1, 1);
    let inputs = Inputs {
        kernel_state: 3,
        pmu_9a2: false,
        buffer_mapped: true,
    };
    assert_eq!(
        unload(&mut model, &mut transport, &inputs),
        Err(NOT_SUPPORTED)
    );
    assert!(model.trace.is_empty());
}

/// Kind U of the service oracle: _nv052517rm executed.
#[test]
#[ignore = "needs NV_RS_PMU_SERVICE_ORACLE"]
fn compare_original_unload() {
    let rows = oracle("U|");
    for row in &rows {
        let label = row[1].as_str();
        let state = number(field(label, "sw").unwrap());
        let (mut model, mut transport) = if state == STATE_INIT_DONE {
            Model::started(1, 1)
        } else {
            (Model::new(0, 0), Transport::default())
        };
        model.deliveries = deliveries(field(label, "d"));
        model.checks =
            field(label, "checks").map_or(Vec::new(), |text| text.split(',').map(number).collect());
        let inputs = Inputs {
            kernel_state: state,
            pmu_9a2: field(label, "pmu") == Some("9a2=1"),
            buffer_mapped: true,
        };
        let outcome = unload(&mut model, &mut transport, &inputs).unwrap();
        assert_eq!(format!("{:x}", outcome.status.0), row[2], "{label}");
        assert_eq!(model.joined(), row[4], "{label}");
        let extra = row[3].as_str();
        assert_eq!(
            field(extra, "state").map(number),
            Some(outcome.kernel_state),
            "{label}"
        );
        assert_eq!(
            field(extra, "ready").map(number),
            Some(u32::from(transport.is_ready())),
            "{label}"
        );
        assert_eq!(
            field(extra, "f70").map(number),
            Some(u32::from(transport.detach_pending)),
            "{label}"
        );
        assert_eq!(
            field(extra, "tail").map(number),
            Some(model.register(MSGQ_TAIL))
        );
        assert_eq!(outcome.reset, row[4].contains(" rst "), "{label}");
        crate::discard::status(MSGQ_HEAD);
    }
    assert_eq!(rows.len(), 11);
}
