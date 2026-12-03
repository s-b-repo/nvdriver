extern crate std;
use super::*;
use std::{vec, vec::Vec};
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Validate,
    Use(u32, bool, u8),
    Submit(u32, u16, u8, Completion),
    Begin,
    Check,
    Process,
    Yield,
    Write(u32, u32),
    Binding(u32, Binding),
}
struct Io {
    events: Vec<Event>,
    fail_write: bool,
    fail_binding: bool,
    wait_status: NvStatus,
    reply: Option<u32>,
    fail_submit: u8,
    executed_submit: u8,
    binding_status: NvStatus,
    group_status: NvStatus,
}
impl Default for Io {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            fail_write: false,
            fail_binding: false,
            wait_status: NvStatus::OK,
            reply: Some(3),
            fail_submit: 0,
            executed_submit: 0,
            binding_status: NvStatus::OK,
            group_status: NvStatus::OK,
        }
    }
}
impl RegisterIo for Io {
    fn read32(&mut self, _: u32) -> Result<u32, NvStatus> {
        panic!("unexpected read")
    }
    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.events.push(Event::Write(offset, value));
        if self.fail_write {
            Err(NvStatus(0x55))
        } else {
            Ok(())
        }
    }
}
impl Services<u32, u32, u32> for Io {
    fn validate_context(
        &mut self,
        _: GpuId,
        _: &mut u32,
        _: &mut u32,
        _: Id,
    ) -> Result<(), NvStatus> {
        self.events.push(Event::Validate);
        Ok(())
    }
    fn set_group_use(
        &mut self,
        g: &mut u32,
        in_use: bool,
        flags: u8,
    ) -> Result<NvStatus, NvStatus> {
        self.events.push(Event::Use(*g, in_use, flags));
        Ok(self.group_status)
    }
    fn submit(&mut self, g: &mut u32, message: &Message) -> Result<NvStatus, NvStatus> {
        self.events.push(Event::Submit(
            *g,
            crate::le::u16(&message.bytes, 0),
            message.bytes[4],
            message.completion,
        ));
        if self.fail_submit == message.bytes[4] {
            Err(NvStatus(0x55))
        } else {
            Ok(if self.executed_submit == message.bytes[4] {
                NvStatus(0x55)
            } else {
                NvStatus::OK
            })
        }
    }
    fn begin_wait(&mut self, _: &mut u32) -> Result<(), NvStatus> {
        self.events.push(Event::Begin);
        Ok(())
    }
    fn check_wait(&mut self) -> Result<NvStatus, NvStatus> {
        self.events.push(Event::Check);
        Ok(self.wait_status)
    }
    fn process_events(&mut self, _: &mut u32) -> Result<Option<u32>, NvStatus> {
        self.events.push(Event::Process);
        Ok(self.reply)
    }
    fn yield_cpu(&mut self) -> Result<(), NvStatus> {
        self.events.push(Event::Yield);
        Ok(())
    }
    fn rewrite_binding(&mut self, c: &mut u32, saved: Binding) -> Result<NvStatus, NvStatus> {
        self.events.push(Event::Binding(*c, saved));
        if self.fail_binding {
            Err(NvStatus(0x55))
        } else {
            Ok(self.binding_status)
        }
    }
}
fn policy() -> Policy {
    Policy {
        gpu: GpuId(7),
        byte917: 0,
        word918: 0,
        byte926: 0,
        byte52f3: 1,
        byte52f2: 0,
        byte4ddf: 0,
        rc289: 1,
    }
}
fn identity() -> Identity {
    Identity {
        id: 2,
        runlist: 3,
        engine_type: 4,
        context: 5,
        flags: 6,
    }
}
fn channel(id: u32) -> ChannelMetadata {
    ChannelMetadata {
        id: Id::new(id).unwrap(),
        engine_type: 1,
        mode: 2,
        ramfc_address: 0x12345000,
        userd_address: 0x23456000,
        ramfc_aperture: 2,
        userd_aperture: 3,
        word3a4: 7,
        word3a8: 8,
    }
}
type Owner = Runtime<u32, u32, u32, 2, 3, 2>;
fn owner(managed: bool) -> (Owner, GroupKey) {
    let mut r = Owner::new(policy()).unwrap();
    let g = r
        .add_group(
            identity(),
            Some((3, u8::from(managed))),
            Scheduling {
                references: 0,
                state: 1,
            },
            10,
        )
        .unwrap();
    for id in [7, 9] {
        r.add_member(
            g,
            channel(id),
            Binding {
                saved_context: 100 + u64::from(id),
                subdevice_mask: 1,
            },
            0x13,
            2,
            id,
        )
        .unwrap();
    }
    r.add_user(false, 11).unwrap();
    r.add_user(true, 12).unwrap();
    (r, g)
}
#[test]
fn direct_sibling_recovery_writes_selected_ccsr_and_preserves_owned_partial_state() {
    let (mut r, _) = owner(false);
    let mut io = Io::default();
    r.recover(
        &mut io,
        Id::new(7).unwrap(),
        RuntimeVariant::PfMonolithic,
        2,
    )
    .unwrap();
    assert_eq!(
        io.events,
        vec![
            Event::Validate,
            Event::Use(10, false, 1),
            Event::Write(0x800038, 0),
            Event::Binding(
                7,
                Binding {
                    saved_context: 107,
                    subdevice_mask: 1
                }
            ),
            Event::Write(0x800048, 0),
            Event::Binding(
                9,
                Binding {
                    saved_context: 109,
                    subdevice_mask: 1
                }
            ),
            Event::Use(10, true, 0)
        ]
    );
    assert_eq!(r.member_state(0), Some((0x12, 1)));
    assert_eq!(r.user_state(0), Some(true));
    assert_eq!(r.progress().phase, Phase::Issued);
    assert_eq!(
        r.recover(
            &mut io,
            Id::new(7).unwrap(),
            RuntimeVariant::PfMonolithic,
            2
        ),
        Err(Error::Busy)
    );
    for binding_failure in [false, true] {
        let (mut r, _) = owner(false);
        let mut io = Io {
            fail_write: !binding_failure,
            fail_binding: binding_failure,
            ..Io::default()
        };
        assert_eq!(
            r.recover(
                &mut io,
                Id::new(7).unwrap(),
                RuntimeVariant::PfMonolithic,
                2
            ),
            Err(Error::Backend(NvStatus(0x55)))
        );
        assert_eq!(
            r.member_state(0),
            Some(if binding_failure {
                (0x12, 1)
            } else {
                (0x13, 2)
            })
        );
        assert_eq!(r.progress().phase, Phase::Failed);
        assert!(r.progress().operation_attempted);
        assert_eq!(r.user_state(0), Some(true));
        assert_eq!(r.member_state(1), Some((0x13, 2)));
    }
}
#[test]
fn scheduler_pause_preempt_resume_uses_real_reply_and_clear_wins_expiry() {
    let (mut r, g) = owner(true);
    let mut io = Io {
        wait_status: NvStatus(0x65),
        ..Io::default()
    };
    r.recover(
        &mut io,
        Id::new(7).unwrap(),
        RuntimeVariant::PfMonolithic,
        2,
    )
    .unwrap();
    assert_eq!(
        r.scheduler(g),
        Ok(Scheduling {
            references: 0,
            state: 1
        })
    );
    assert!(io
        .events
        .contains(&Event::Submit(10, 0xa04, 10, Completion::GroupTransition)));
    assert!(io
        .events
        .contains(&Event::Submit(10, 0x2c04, 4, Completion::None)));
    assert!(io
        .events
        .contains(&Event::Submit(10, 0xa04, 12, Completion::None)));
    assert!(!io.events.contains(&Event::Yield));
    for status in [NvStatus(0x65), NvStatus(0x40)] {
        let (mut r, g) = owner(true);
        let mut io = Io {
            wait_status: status,
            reply: None,
            ..Io::default()
        };
        r.recover(
            &mut io,
            Id::new(7).unwrap(),
            RuntimeVariant::PfMonolithic,
            2,
        )
        .unwrap();
        assert_eq!(r.statuses().initial, Some(status));
        assert_eq!(r.statuses().resume, Some(NvStatus(0x40)));
        assert_eq!(
            r.scheduler(g),
            Ok(Scheduling {
                references: 1,
                state: 2
            })
        );
        assert_eq!(r.progress().phase, Phase::Issued);
    }
    let (mut r, g) = owner(true);
    let mut io = Io {
        reply: None,
        ..Io::default()
    };
    assert_eq!(
        r.recover(
            &mut io,
            Id::new(7).unwrap(),
            RuntimeVariant::PfMonolithic,
            2
        ),
        Err(Error::PollBudget)
    );
    assert_eq!(
        r.scheduler(g),
        Ok(Scheduling {
            references: 1,
            state: 2
        })
    );
    assert_eq!(r.progress().failed_at, Some(Phase::Wait));
}
#[test]
fn failed_scheduler_resume_retains_zero_reference_transition_and_actual_owners() {
    let (mut r, g) = owner(true);
    let mut io = Io {
        fail_submit: 12,
        ..Io::default()
    };
    assert_eq!(
        r.recover(
            &mut io,
            Id::new(7).unwrap(),
            RuntimeVariant::PfMonolithic,
            2
        ),
        Err(Error::Backend(NvStatus(0x55)))
    );
    assert_eq!(
        r.scheduler(g),
        Ok(Scheduling {
            references: 0,
            state: 4
        })
    );
    assert_eq!(r.progress().failed_at, Some(Phase::ResumeGroup));
    assert_eq!(r.groups[g.index].as_ref().unwrap().resources, 10);
    assert_eq!(r.members[0].as_ref().unwrap().resources, 7);
}
#[test]
fn original_policy_guards_and_skip_branch_are_not_assumed_empty_drain() {
    let p = policy();
    assert_eq!(p.engine_managed(3, Some((3, 1))), Ok(true));
    assert_eq!(p.engine_managed(3, None), Ok(false));
    assert_eq!(p.engine_managed(3, Some((4, 1))), Err(Error::Invalid));
    assert_eq!(
        Policy { byte917: 1, ..p }.engine_managed(3, Some((4, 1))),
        Ok(false)
    );
    let (mut r, _) = owner(false);
    r.policy.byte4ddf = 1;
    r.policy.rc289 = 0;
    let mut io = Io::default();
    r.recover(
        &mut io,
        Id::new(7).unwrap(),
        RuntimeVariant::PfMonolithic,
        2,
    )
    .unwrap();
    assert_eq!(r.progress().mmio_issued, 0);
    assert_eq!(r.member_state(0), Some((0x13, 2)));
    assert_eq!(r.user_state(0), Some(true));
    assert_eq!(io.events, vec![Event::Validate, Event::Use(10, false, 1)]);
    let (mut r, _) = owner(false);
    let mut io = Io::default();
    assert_eq!(
        r.recover(
            &mut io,
            Id::new(8).unwrap(),
            RuntimeVariant::PfMonolithic,
            2
        ),
        Err(Error::Missing)
    );
    assert!(io.events.is_empty());
}
#[path = "group_recovery_vectors.rs"]
mod original;
#[test]
fn whole_original_group_route_order_fields_and_counter_vectors_match() {
    for &(failure, managed, skip, timeout, strict_error, states, schedulers, events) in
        original::VECTORS
    {
        let mut p = policy();
        p.byte4ddf = u8::from(skip);
        p.rc289 = u8::from(!skip);
        let mut r = Owner::new(p).unwrap();
        let mut keys = Vec::new();
        for (i, managed) in managed.iter().enumerate() {
            let identity = Identity {
                id: 2 + i as u32,
                runlist: 3 + i as u32,
                engine_type: 4 + i as u32,
                context: 5 + i as u32,
                flags: 6 + i as u32,
            };
            keys.push(
                r.add_group(
                    identity,
                    Some((identity.runlist, u8::from(*managed))),
                    Scheduling {
                        references: 0,
                        state: 1,
                    },
                    i as u32,
                )
                .unwrap(),
            );
        }
        for (i, &key) in keys.iter().enumerate() {
            r.add_member(
                key,
                channel(7 + i as u32 * 2),
                Binding {
                    saved_context: 107 + i as u64 * 2,
                    subdevice_mask: 1,
                },
                0x13,
                2,
                i as u32,
            )
            .unwrap();
        }
        r.add_user(false, 0).unwrap();
        r.add_user(false, 1).unwrap();
        let mut io = Io {
            wait_status: NvStatus(timeout),
            executed_submit: match failure {
                3 => 10,
                4 => 4,
                5 => 12,
                _ => 0,
            },
            binding_status: if failure == 2 {
                NvStatus(0x55)
            } else {
                NvStatus::OK
            },
            group_status: if failure == 1 {
                NvStatus(0x55)
            } else {
                NvStatus::OK
            },
            ..Io::default()
        };
        let result = r.recover(
            &mut io,
            Id::new(7).unwrap(),
            RuntimeVariant::PfMonolithic,
            2,
        );
        assert!(result.is_ok());
        if strict_error {
            assert_eq!(r.statuses().resume, Some(NvStatus(0x40)));
        }
        for i in 0..2 {
            assert_eq!(r.member_state(i), Some(states[i]));
            assert_eq!(
                r.scheduler(keys[i]),
                Ok(Scheduling {
                    references: schedulers[i].0,
                    state: schedulers[i].1
                })
            );
            assert_eq!(r.user_state(i), Some(true));
        }
        let actual = io
            .events
            .iter()
            .filter_map(|e| match *e {
                Event::Validate => None,
                Event::Use(g, enabled, flags) => {
                    Some((0, u64::from(g), u64::from(enabled), u64::from(flags)))
                }
                Event::Write(offset, value) => Some((1, u64::from(offset), u64::from(value), 0)),
                Event::Binding(member, binding) => Some((
                    2,
                    u64::from(member),
                    binding.saved_context,
                    u64::from(binding.subdevice_mask),
                )),
                Event::Submit(_, header, op, _) => Some((3, u64::from(header), u64::from(op), 0)),
                Event::Begin => Some((4, 0, 0, 0)),
                Event::Check => Some((5, 0, 0, 0)),
                Event::Process => Some((6, 0, 0, 0)),
                Event::Yield => Some((7, 0, 0, 0)),
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, events);
    }
}
#[test]
fn original_scheduler_message_defined_bytes_and_completion_kind_match() {
    let last = Identity {
        id: 3,
        runlist: 4,
        engine_type: 5,
        context: 6,
        flags: 7,
    };
    let actual = [
        group_message(identity(), 10),
        channel_message(last, channel(9)),
        group_message(identity(), 12),
    ];
    for &(bytes, has_completion) in original::MESSAGES {
        assert!(actual
            .iter()
            .any(|m| m.bytes == bytes
                && (m.completion == Completion::GroupTransition) == has_completion));
    }
    assert_eq!(actual.len(), original::MESSAGES.len());
}
#[test]
fn executed_errors_are_retained_and_ignored_separately_from_unavailability() {
    let (mut r, _) = owner(false);
    let mut io = Io {
        group_status: NvStatus(0x55),
        binding_status: NvStatus(0x40),
        ..Io::default()
    };
    r.recover(
        &mut io,
        Id::new(7).unwrap(),
        RuntimeVariant::PfMonolithic,
        2,
    )
    .unwrap();
    assert_eq!(r.statuses().initial, Some(NvStatus(0x55)));
    assert_eq!(r.statuses().enable, Some(NvStatus(0x55)));
    assert_eq!(r.binding_status(0), Some(NvStatus(0x40)));
    assert_eq!(r.binding_status(1), Some(NvStatus(0x40)));
    assert_eq!(r.progress().mmio_issued, 2);
    assert_eq!(r.progress().bindings_rewritten, 0);
    assert_eq!(r.progress().phase, Phase::Issued);
    for operation in [4, 10, 12] {
        let (mut r, _) = owner(true);
        let mut io = Io {
            executed_submit: operation,
            ..Io::default()
        };
        r.recover(
            &mut io,
            Id::new(7).unwrap(),
            RuntimeVariant::PfMonolithic,
            2,
        )
        .unwrap();
        let observed = r.statuses();
        assert!(
            observed.initial == Some(NvStatus(0x55))
                || observed.preempt == Some(NvStatus(0x55))
                || observed.resume == Some(NvStatus(0x55))
        );
        assert_eq!(r.progress().phase, Phase::Issued);
    }
}
