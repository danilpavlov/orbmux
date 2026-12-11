use super::*;

fn state() -> State {
    State::new(
        "devbox/a".into(),
        Some("buildbox/b".into()),
        ThreadContext {
            session_host: "buildbox".into(),
            session_id: "s1".into(),
            session_name: "Feature".into(),
            thread_name: "A".into(),
            directory: "/work".into(),
        },
    )
}

fn incoming(state: &State, hops: u8) -> Message {
    Message {
        id: Uuid::new_v4().to_string(),
        from: state.peer.clone().unwrap(),
        to: state.thread.clone(),
        text: "The checkout test failed".into(),
        hops,
        kind: None,
        pair_revision: None,
        test: None,
        goals: PeerGoals::default(),
    }
}

fn enable(state: &mut State, turns: u32) {
    state
        .control(Control::Autopilot {
            goal: "Explain the failed test".into(),
            directive: String::new(),
            every_seconds: 10,
            turns,
        })
        .unwrap();
}

fn report(outcome: Outcome) -> Report {
    Report {
        outcome,
        text: "Test result".into(),
        peer_message: None,
    }
}

#[test]
fn human_decision_holds_a_retried_peer_message_until_a_person_answers() {
    let mut s = state();
    enable(&mut s, 5);
    s.begin();
    let msg = incoming(&s, 1);
    s.receive(msg.clone(), None);
    s.receive(msg, None);
    assert!(!s.ready(u64::MAX));
    s.finish(report(Outcome::NeedsHuman), 100).unwrap();
    s.control(Control::Resume).unwrap();
    enable(&mut s, 3);
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.inbox.len(), 1);
    s.control(Control::Say {
        text: "Keep the old fixture".into(),
    })
    .unwrap();
    assert!(matches!(s.begin().input.source, Source::User));
    s.finish(report(Outcome::Continue), 110).unwrap();
    assert!(matches!(s.begin().input.source, Source::Peer));
}

#[test]
fn takeover_during_a_turn_holds_peers_and_scheduled_turns_across_restart() {
    let mut s = state();
    enable(&mut s, 2);
    s.begin();
    s.control(Control::Pause).unwrap();
    s.finish(report(Outcome::Continue), 100).unwrap();
    s.receive(incoming(&s, 1), None);
    let mut restarted: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert!(!restarted.ready(u64::MAX));
    restarted.control(Control::Resume).unwrap();
    assert!(restarted.ready(100));
    assert!(matches!(restarted.begin().input.source, Source::Peer));
    restarted.finish(report(Outcome::Continue), 101).unwrap();
    assert_eq!(restarted.needs_you.unwrap().reason, "turn_limit");
    assert!(restarted.pilot.is_none());
}

#[test]
fn a_peer_wait_suspends_the_timer_and_a_reply_rearms_the_cadence() {
    let mut s = state();
    enable(&mut s, 4);
    s.begin();
    s.finish(report(Outcome::WaitForPeer), 10).unwrap();
    assert!(!s.ready(u64::MAX));
    s.receive(incoming(&s, 2), None);
    assert!(s.ready(11));
    s.begin();
    s.finish(report(Outcome::Continue), 12).unwrap();
    assert!(!s.ready(21));
    assert!(s.ready(22));
    s.begin();
    s.finish(report(Outcome::Done), 23).unwrap();
    s.receive(incoming(&s, 1), None);
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.needs_you.unwrap().reason, "goal_reported");
}

#[test]
fn an_old_completion_preserves_the_goal_that_replaced_it() {
    let mut s = state();
    enable(&mut s, 1);
    s.begin();
    enable(&mut s, 4);
    s.finish(report(Outcome::Done), 100).unwrap();
    assert!(s.needs_you.is_none());
    assert_eq!(s.pilot.unwrap().turns_left, 4);
}

#[test]
fn repeated_scheduled_reports_pause_for_a_person() {
    let mut s = state();
    enable(&mut s, 5);
    for at in [100, 110] {
        s.begin();
        s.finish(report(Outcome::Continue), at).unwrap();
    }
    s.receive(incoming(&s, 1), None);
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.needs_you.unwrap().reason, "no_progress");
}

#[test]
fn answering_a_repair_question_resumes_its_attempt_and_spends_one_turn() {
    use serde_json::{from_value, json};

    for allowance in [1, 2] {
        let mut owner = state();
        let tester = owner.peer.clone().unwrap();
        enable(&mut owner, allowance);
        let request = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        owner
            .control(Control::Say {
                text: "Test A".into(),
            })
            .unwrap();
        owner.begin();
        let mut ask = report(Outcome::WaitForPeer);
        ask.peer_message = Some(
            from_value(json!({"to": tester, "test":{
                "request_id":request, "attempt_id":attempt, "action":"request", "check":"callback",
                "expected":"replacement", "revision":{"kind":"build","version":"A","artifact":"app"}
            }}))
            .unwrap(),
        );
        owner.finish(ask, 10).unwrap();

        let failure: Message = from_value(json!({
            "id":"failed-A", "from":tester,"to":owner.thread,"hops":2,"text":"A failed",
            "test":{"session":owner.feature_key(), "request_id":request, "attempt_id":attempt,
                "action":"report","outcome":"failed","tested":"A","checks":["callback"],"output":"expired"},
            "goals":{"recipient":owner.pilot.as_ref().unwrap().id}
        })).unwrap();
        let scoped = failure.test.as_ref().unwrap();
        let transition = scoped
            .transition(&owner, &tester, &owner.thread, failure.hops)
            .unwrap();
        repair::record_attempt(&mut owner, &failure, transition);
        let successor = owner.test_attempts[&attempt].repair_attempt_id.unwrap();
        owner.receive(failure, None);
        assert!(owner.ready(11));
        owner.begin();
        owner.finish(report(Outcome::NeedsHuman), 12).unwrap();
        let mut owner: State = from_value(serde_json::to_value(&owner).unwrap()).unwrap();
        let answer = || Control::Say {
            text: "Proceed".into(),
        };
        if allowance == 1 {
            let before = serde_json::to_value(&owner).unwrap();
            assert!(owner.control(answer()).is_err());
            assert_eq!(serde_json::to_value(&owner).unwrap(), before);
            enable(&mut owner, 1);
        }
        owner.control(answer()).unwrap();
        assert!(owner.ready(13));
        let turn = owner.begin();
        assert_eq!(turn.input.test_origin.as_deref(), Some("failed-A"));
        assert_eq!(owner.pilot.as_ref().unwrap().turns_left, 0);
        let mut retest = report(Outcome::WaitForPeer);
        retest.peer_message = Some(
            from_value(json!({"to":tester, "test":{
                "request_id":request, "attempt_id":successor, "action":"request",
                "revision":{"kind":"build","version":"B","artifact":"app"}
            }}))
            .unwrap(),
        );
        owner.finish(retest, 14).unwrap();
        assert_eq!(owner.current_test_attempts[&request], successor);
        assert_eq!(owner.outbox.back().unwrap().hops, 3);
        assert_eq!(owner.needs_you.as_ref().unwrap().reason, "turn_limit");
    }
}

#[test]
fn legacy_test_heads_follow_committed_requests_and_never_guess_uuid_order() {
    let mut tester = state();
    let request = Uuid::new_v4();
    let ids = [Uuid::from_u128(99), Uuid::from_u128(1)];
    for (index, id) in ids.iter().enumerate() {
        let mut message = incoming(&tester, index as u8 + 1);
        let scoped: teammate_test::ScopedTest = serde_json::from_value(serde_json::json!({
            "session":tester.feature_key(),"request_id":request,"attempt_id":id,
            "action":"request","check":"callback","expected":"replacement"
        }))
        .unwrap();
        let attempt = scoped
            .transition(&tester, &message.from, &message.to, message.hops)
            .unwrap();
        tester.test_attempts.insert(*id, attempt);
        message.text = scoped.summary();
        message.test = Some(scoped);
        tester.receive(message, None);
    }
    for attempt in tester.test_attempts.values_mut() {
        attempt.last_hops = 0;
    }
    let mut ambiguous = tester.clone();
    ambiguous.history.remove(0);
    ambiguous.migrate_test_attempts();
    assert!(!ambiguous.current_test_attempts.contains_key(&request));
    tester.migrate_test_attempts();
    assert_eq!(tester.current_test_attempts[&request], ids[1]);
    assert_eq!(tester.test_attempts[&ids[0]].last_hops, 1);
    assert_eq!(tester.test_attempts[&ids[1]].last_hops, 2);
    assert_eq!(tester.inbox.len(), 2);

    tester.history.clear();
    tester.test_attempts.remove(&ids[1]);
    tester.current_test_attempts.clear();
    tester.migrate_test_attempts();
    assert_eq!(tester.current_test_attempts[&request], ids[0]);
}

#[test]
fn version_five_manual_supplies_keep_their_wire_receipt_and_spend_the_actual_peer_depth() {
    use serde_json::{from_value, json};
    for request_hops in [1, 3] {
        let mut tester = state();
        let request = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let mut initial = incoming(&tester, request_hops);
        let scoped: teammate_test::ScopedTest = from_value(json!({
            "session":tester.feature_key(),"request_id":request,"attempt_id":attempt,
            "action":"request","check":"callback","expected":"replacement"
        }))
        .unwrap();
        let first = scoped
            .transition(&tester, &initial.from, &initial.to, initial.hops)
            .unwrap();
        initial.text = scoped.summary();
        initial.test = Some(scoped);
        repair::record_attempt(&mut tester, &initial, first);
        tester.receive(initial.clone(), None);
        tester.begin();
        let mut clarify = report(Outcome::WaitForPeer);
        clarify.peer_message = Some(
            from_value(json!({"to":initial.from,"test":{
                "action":"needs_input","request_id":request,"attempt_id":attempt,"missing":"fixture"
            }}))
            .unwrap(),
        );
        tester.finish(clarify, 10).unwrap();
        let mut supply = initial.clone();
        supply.id = "v5-supply".into();
        supply.hops = 1;
        supply.test.as_mut().unwrap().message.action = from_value(json!({"action":"supply",
            "artifacts":{"fixture":{"base64":"MQ=="}}}))
        .unwrap();
        supply.text = supply.test.as_ref().unwrap().summary();
        let test = supply.test.as_ref().unwrap();
        assert!(
            test.transition(&tester, &supply.from, &supply.to, supply.hops)
                .is_err()
        );
        tester.current_test_attempts.clear();
        tester.test_attempts.get_mut(&attempt).unwrap().last_hops = 0;
        tester.migrate_test_attempts();
        let delivery = repair::incoming(&tester, &supply).unwrap();
        let permitted = matches!(delivery, repair::Delivery::Work);
        assert_eq!(permitted, request_hops == 1);
        let saved = test
            .transition(&tester, &supply.from, &supply.to, supply.hops)
            .unwrap();
        repair::record_attempt(&mut tester, &supply, saved);
        tester.record_delivery(supply.clone(), None, delivery);
        assert_eq!(tester.peer_receipts[&supply.id].message.hops, 1);
        if permitted {
            assert_eq!(tester.begin().input.hops, 3);
        } else {
            assert!(!tester.ready(u64::MAX));
        }
    }
}

#[test]
fn a_fresh_answer_takes_precedence_over_text_queued_before_the_question() {
    let mut s = state();
    enable(&mut s, 4);
    s.begin();
    s.control(Control::Say {
        text: "Another task for later".into(),
    })
    .unwrap();
    s.finish(report(Outcome::NeedsHuman), 10).unwrap();
    assert!(!s.ready(u64::MAX));
    s.control(Control::Say {
        text: "My answer to the question".into(),
    })
    .unwrap();
    assert_eq!(s.begin().input.text, "My answer to the question");
    assert_eq!(s.inbox.front().unwrap().text, "Another task for later");
}

#[test]
fn peer_only_threads_bound_reply_chains_and_reject_other_pairs() {
    let mut s = state();
    let mut wrong = incoming(&s, 1);
    wrong.to = "other/thread".into();
    assert!(s.validate_message(&wrong).is_err());
    let msg = incoming(&s, MAX_PEER_HOPS);
    s.validate_message(&msg).unwrap();
    s.receive(msg, None);
    s.begin();
    let mut answer = report(Outcome::Continue);
    answer.peer_message = Some("one more question".into());
    s.finish(answer, 10).unwrap();
    assert!(s.outbox.is_empty());
    assert_eq!(s.needs_you.unwrap().reason, "reply_limit");
}

#[test]
fn lifecycle_manual_submission_stops_for_review_across_reopen() {
    let mut s = state();
    s.control(Control::Say {
        text: "Check the fixture".into(),
    })
    .unwrap();
    s.begin();
    s.finish(report(Outcome::Done), 42).unwrap();
    let reopened: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(
        reopened.needs_you.as_ref().map(|stop| stop.reason.as_str()),
        Some("goal_reported")
    );
    assert!(!reopened.ready(u64::MAX));
    assert_eq!(reopened.summary().status.label(), "Ready for review");
    assert_eq!(reopened.result_id, s.result_id);
    assert!(reopened.result_id.is_some());
}

mod lifecycle {
    use super::*;
    use serde_json::{Value, json};

    fn apply(s: &mut State, turn: &str, event: Value) -> Result<Option<Uuid>> {
        s.apply(turn, serde_json::from_value(event)?)
    }

    fn round_trip(s: &State) -> State {
        serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap()
    }

    #[test]
    fn stop_only_closes_the_named_open_turn_and_retains_its_claim() {
        let mut s = state();
        let stop = |id: &str| Control::Stop { turn_id: id.into() };
        assert!(s.control(stop("missing")).is_err());
        let first = s.begin().id;
        s.finish(report(Outcome::Continue), 10).unwrap();
        let second = s.begin().id;
        apply(
            &mut s,
            &second,
            json!({"event":"text_delta","text":"Partial"}),
        )
        .unwrap();
        apply(
            &mut s,
            &second,
            json!({"event":"request","kind":"question","id":1,"text":"Which fixture?"}),
        )
        .unwrap();
        assert!(s.control(stop(&first)).is_err());
        assert!(s.summary().pending_request.is_some());
        s.control(stop(&second)).unwrap();
        assert!(s.summary().pending_request.is_none());
        assert_eq!(s.active.as_ref().unwrap().id, second);
        assert_eq!(s.turns.last().unwrap().reply, "Partial");
        let saved = serde_json::to_value(&s).unwrap();
        assert!(s.control(stop(&second)).is_err());
        assert_eq!(serde_json::to_value(&s).unwrap(), saved);
        s.control(Control::Say {
            text: "Check the effects".into(),
        })
        .unwrap();
        assert!(
            !s.ready(u64::MAX),
            "the stopped provider still owns the claim"
        );
        s.end_stream(None).unwrap();
        assert!(s.ready(u64::MAX));
        assert_eq!(s.begin().input.text, "Check the effects");
        assert!(s.control(stop(&second)).is_err());
    }

    #[test]
    fn failure_or_interruption_holds_a_replacement_goal_until_explicit_input() {
        for event in [
            json!({"event":"failed","error":"lost provider"}),
            json!({"event":"interrupted","reason":"Orb restarted"}),
        ] {
            let mut s = state();
            enable(&mut s, 2);
            let first = s.begin().id;
            enable(&mut s, 3);
            s.receive(incoming(&s, 1), None);
            s.end_stream(Some(serde_json::from_value(event).unwrap()))
                .unwrap();
            assert!(!s.ready(u64::MAX));
            assert!(s.active.is_none());
            assert_eq!(s.turns[0].id, first);
            assert_eq!(s.pilot.as_ref().unwrap().turns_left, 3);
            assert_eq!(s.inbox.len(), 1);
            s.control(Control::Say {
                text: "Start the new goal".into(),
            })
            .unwrap();
            assert_eq!(s.begin().input.text, "Start the new goal");
        }
    }

    #[test]
    fn worker_question_is_in_history_before_the_person_answers() {
        let mut s = state();
        let id = s.begin().id;
        s.finish(report(Outcome::NeedsHuman), 10).unwrap();
        let mut s = round_trip(&s);
        assert!(
            s.history
                .iter()
                .any(|e| e.kind == "agent" && e.text == "Test result")
        );
        let pending = s.summary().pending_request.unwrap();
        assert_eq!(pending.turn_id, id);
        s.control(Control::Say {
            text: "Use the fixture".into(),
        })
        .unwrap();
        assert!(s.summary().pending_request.is_none());
        assert_eq!(s.history.iter().filter(|e| e.kind == "agent").count(), 1);
    }

    #[test]
    fn a_completed_stream_rearms_its_goal_and_a_stopped_stream_cannot_send_peer_work() {
        let mut s = state();
        enable(&mut s, 5);
        let id = s.begin().id;
        apply(&mut s, &id, json!({"event":"completed"})).unwrap();
        let before = now();
        s.end_stream(None).unwrap();
        assert!(!s.ready(before));
        let id = s.begin().id;
        apply(
            &mut s,
            &id,
            json!({"event":"interrupted","reason":"Stopped by user"}),
        )
        .unwrap();
        let mut trailing = report(Outcome::Done);
        trailing.peer_message = Some("Start more work".into());
        s.finish(trailing, before + 10).unwrap();
        assert!(s.outbox.is_empty());
        assert_eq!(s.summary().status.label(), "Interrupted");
    }

    #[test]
    fn requests_belong_to_the_original_turn_and_json_id_through_streaming() {
        let mut s = state();
        s.draft = Some("Later".into());
        let mut s = round_trip(&s);
        assert_eq!(s.summary().status.label(), "Parked");
        assert!(!s.ready(u64::MAX));
        s.control(Control::Send).unwrap();
        let t = s.begin().id;
        assert_eq!(s.summary().status.label(), "working...");
        apply(&mut s, &t, json!({"event":"text_delta","text":"Before "})).unwrap();
        apply(
            &mut s,
            &t,
            json!({"event":"request","kind":"approval","id":17,"text":"Allow?"}),
        )
        .unwrap();
        apply(
            &mut s,
            &t,
            json!({"event":"request","kind":"question","id":"17","text":"Which?"}),
        )
        .unwrap();
        apply(&mut s, &t, json!({"event":"text_delta","text":"after"})).unwrap();
        let mut s = round_trip(&s);
        let pending = serde_json::to_value(s.summary().pending_request).unwrap();
        assert_eq!(
            pending,
            json!({"kind":"approval","id":17,"turn_id":t,"text":"Allow?"})
        );
        s.control(Control::Say {
            text: "A follow-up".into(),
        })
        .unwrap();
        assert!(
            apply(
                &mut s,
                "another turn",
                json!({"event":"request_resolved","id":17})
            )
            .is_err()
        );
        assert!(apply(&mut s, &t, json!({"event":"request_resolved","id":18})).is_err());
        apply(&mut s, &t, json!({"event":"request_resolved","id":"17"})).unwrap();
        assert_eq!(s.summary().status.label(), "* Waiting for you");
        assert_eq!(
            serde_json::to_value(s.summary().pending_request).unwrap(),
            pending
        );
        apply(&mut s, &t, json!({"event":"request_resolved","id":17})).unwrap();
        assert_eq!(s.summary().status.label(), "working...");
        assert!(s.history.iter().all(|e| e.request_id.is_none()));
        apply(
            &mut s,
            &t,
            json!({"event":"activity","text":"One check failed"}),
        )
        .unwrap();
        assert_eq!(s.summary().status.label(), "working...");
        apply(&mut s, &t, json!({"event":"completed"})).unwrap();
        assert_eq!(s.summary().status.label(), "Turn finished");
        assert_eq!(s.turns[0].reply, "Before after");
    }

    #[test]
    fn provider_start_and_user_interruption_preserve_partial_text_and_reason() {
        let mut s = state();
        apply(
            &mut s,
            "provider-turn",
            json!({"event":"started","provider":"Codex"}),
        )
        .unwrap();
        assert_eq!(s.summary().status.label(), "working...");
        apply(
            &mut s,
            "provider-turn",
            json!({"event":"text_delta","text":"Partial"}),
        )
        .unwrap();
        apply(
            &mut s,
            "provider-turn",
            json!({"event":"interrupted","reason":"Stopped by user"}),
        )
        .unwrap();
        apply(
            &mut s,
            "provider-turn",
            json!({"event":"failed","error":"Process exited"}),
        )
        .unwrap();
        let s = round_trip(&s);
        assert_eq!(s.summary().status.label(), "Interrupted");
        assert_eq!(s.turns[0].reply, "Partial");
        assert_eq!(
            serde_json::to_value(&s.turns[0].outcome).unwrap(),
            json!({"kind":"interrupted","reason":"Stopped by user"})
        );
    }

    #[test]
    fn partial_readings_track_compaction_and_invalidate_a_replaced_model() {
        let mut s = state();
        let t = s.begin().id;
        for patch in [
            json!({"event":"readings","model":"A","effort":"high","context_used":32000,"context_percent":25}),
            json!({"event":"readings","context_limit":128000,"context_percent":25}),
            json!({"event":"readings","context_used":8000}),
        ] {
            apply(&mut s, &t, patch).unwrap();
        }
        let v = serde_json::to_value(s.summary()).unwrap();
        assert_eq!(v["context_used"], 8000);
        assert_eq!(v["context_limit"], 128000);
        assert_eq!(v["effort"], "high");
        assert!(v["context_percent"].is_null());
        apply(
            &mut s,
            &t,
            json!({"event":"readings","model":"B","context_used":0}),
        )
        .unwrap();
        let v = serde_json::to_value(s.summary()).unwrap();
        assert_eq!(v["model"], "B");
        assert_eq!(v["context_used"], 0);
        assert!(v["effort"].is_null() && v["context_limit"].is_null());
        apply(&mut s, &t, json!({"event":"readings","context_used":null})).unwrap();
        assert!(s.summary().readings.context_used.is_none());
        apply(&mut s, &t, json!({"event":"completed"})).unwrap();
        s.end_stream(None).unwrap();
        apply(&mut s, &t, json!({"event":"readings","context_used":512})).unwrap();
        assert_eq!(s.summary().readings.context_used, Some(512));
        let next = s.begin().id;
        apply(
            &mut s,
            &next,
            json!({"event":"readings","context_used":600}),
        )
        .unwrap();
        apply(&mut s, &t, json!({"event":"readings","context_used":42})).unwrap();
        assert_eq!(s.summary().readings.context_used, Some(600));
    }

    #[test]
    fn provider_can_report_a_failed_turn_without_an_explanation() {
        let mut s = state();
        let id = s.begin().id;
        apply(&mut s, &id, json!({"event":"failed"})).unwrap();
        assert_eq!(s.summary().status.label(), "Failed");
        assert!(serde_json::to_value(&s.turns[0].outcome).unwrap()["error"].is_null());
    }

    #[test]
    fn interruption_without_a_provider_reason_still_keeps_the_partial_reply() {
        let mut s = state();
        let id = s.begin().id;
        apply(&mut s, &id, json!({"event":"text_delta","text":"Checking"})).unwrap();
        apply(&mut s, &id, json!({"event":"interrupted"})).unwrap();
        assert_eq!(s.summary().status.label(), "Interrupted");
        assert_eq!(s.turns[0].reply, "Checking");
    }

    #[test]
    fn late_submissions_remain_in_their_own_turn_and_never_replace_a_newer_result() {
        let mut s = state();
        enable(&mut s, 3);
        let old = s.begin().id;
        enable(&mut s, 4);
        s.finish(report(Outcome::Done), 40).unwrap();
        assert!(s.result_id.is_none());
        let current = s.begin().id;
        let submitted = json!({"event":"submitted","key":"first","text":"Initial result"});
        let first = apply(&mut s, &current, submitted.clone()).unwrap().unwrap();
        let revision = apply(
            &mut s,
            &current,
            json!({"event":"submitted","key":"rev2","text":"Revised result"}),
        )
        .unwrap()
        .unwrap();
        assert_ne!(first, revision);
        assert_eq!(apply(&mut s, &current, submitted).unwrap(), Some(first));
        assert_eq!(s.result_id, Some(revision));
        apply(&mut s, &current, json!({"event":"completed"})).unwrap();
        let late = json!({"event":"submitted","key":"delayed","text":"Finding for the old goal"});
        let historical = apply(&mut s, &old, late.clone())
            .unwrap()
            .expect("save late result on its own turn");
        let mut s = round_trip(&s);
        assert_eq!(apply(&mut s, &old, late).unwrap(), Some(historical));
        assert_eq!(s.result_id, Some(revision));
        assert_eq!(s.summary().status.label(), "Ready for review");
    }
}
