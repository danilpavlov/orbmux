use super::*;
use crate::model::Event;
use std::{fs, future::ready, path::Path};
use tokio::sync::oneshot;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_stdio.py");

fn request(dir: &Path) -> Request {
    Request {
        provider: Provider::OpenCode,
        model: None,
        codex_effort: None,
        codex_plan_mode: None,
        codex_service_tier: None,
        thread: "host/thread".into(),
        turn_id: Uuid::new_v4().to_string(),
        peer: None,
        peers: vec![],
        explicit_pairs: false,
        legacy_peer_reply: false,
        legacy_test_reply: false,
        directory: dir.to_owned(),
        checkout_root: None,
        provider_thread_id: None,
        input: serde_json::from_value(json!({"text":"unused", "source":"user", "hops":0})).unwrap(),
        teammate_test: None,
        test_spec: None,
        repair_attempt_id: None,
        test_run: None,
        autopilot: None,
        recent_events: vec![],
        teammate_status: vec![],
    }
}

fn argv(mode: &str) -> Vec<String> {
    ["python3", "-B", FIXTURE, mode].map(str::to_owned).into()
}

async fn record(mode: &str, request: &Request, prompt: &str) -> (Result<()>, Vec<ProviderEvent>) {
    let (_sender, replies) = mpsc::channel(1);
    let mut events = Vec::new();
    let result = timeout(
        Duration::from_secs(8),
        run(&argv(mode), request, replies, prompt.into(), |event| {
            events.push(event);
            ready(Ok(None))
        }),
    )
    .await
    .expect("ACP fixture stalled");
    (result, events)
}

fn started(events: &[ProviderEvent]) -> &str {
    events
        .iter()
        .find_map(|event| match event {
            ProviderEvent::Started {
                provider_thread_id, ..
            } => provider_thread_id.as_deref(),
            _ => None,
        })
        .unwrap()
}

fn reply_text(events: &[ProviderEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn methods(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("acp-in.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|v| v["method"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn durable_session_identity_precedes_any_prompt_effect() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let req = request(dir.path());
    let (_sender, replies) = mpsc::channel(1);
    let error = run(&argv("resume"), &req, replies, "must not run".into(), |e| {
        assert!(matches!(e, ProviderEvent::Started { .. }));
        ready(Err(anyhow::anyhow!("could not save session identity")))
    })
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("could not save session identity"));
    assert_eq!(methods(dir.path()), ["initialize", "session/new"]);
    Ok(())
}

#[tokio::test]
async fn opens_and_restores_the_original_session_and_drops_replayed_history() -> Result<()> {
    for mode in ["load", "resume", "stateless"] {
        let dir = tempfile::tempdir()?;
        let mut req = request(dir.path());
        let (first, events) = record(mode, &req, "original prompt").await;
        first?;
        let original_id = started(&events);
        assert_eq!(reply_text(&events), "original prompt");
        req.provider_thread_id = Some(original_id.into());
        req.recent_events
            .push(serde_json::from_value::<Event>(json!({
                "at":0, "kind":"agent", "text":"remembered prior answer"
            }))?);
        let (second, events) = record(mode, &req, "follow up").await;
        second?;
        assert!(matches!(events.last(), Some(ProviderEvent::Completed)));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ProviderEvent::Request { .. }))
        );
        let calls = methods(dir.path());
        let second_method = match mode {
            "load" => "session/load",
            "resume" => "session/resume",
            _ => "session/new",
        };
        assert_eq!(
            calls,
            [
                "initialize",
                "session/new",
                "session/prompt",
                "initialize",
                second_method,
                "session/prompt"
            ]
        );
        if mode == "stateless" {
            assert_ne!(started(&events), original_id);
            assert!(reply_text(&events).contains("remembered prior answer"));
            assert!(reply_text(&events).ends_with("follow up"));
        } else {
            assert_eq!(started(&events), original_id);
            assert_eq!(reply_text(&events), "follow up");
        }
    }
    Ok(())
}

#[tokio::test]
async fn never_replaces_a_saved_session_after_a_failed_resume() -> Result<()> {
    for (mode, detail) in [
        ("wrong-id", "different"),
        ("resume-error", "saved session is unavailable"),
    ] {
        let dir = tempfile::tempdir()?;
        let mut req = request(dir.path());
        req.provider_thread_id = Some("old-session".into());
        let (result, events) = record(mode, &req, "mutating prompt").await;
        assert!(format!("{:#}", result.unwrap_err()).contains(detail));
        assert!(events.is_empty());
        assert_eq!(methods(dir.path()), ["initialize", "session/resume"]);
    }
    Ok(())
}

#[tokio::test]
async fn sends_model_changes_before_prompting_and_reports_the_effective_model() -> Result<()> {
    for (mode, setter) in [
        ("model", "session/set_config_option"),
        ("legacy-model", "session/set_model"),
    ] {
        let dir = tempfile::tempdir()?;
        let mut req = request(dir.path());
        req.model = Some("selected".into());
        let (result, events) = record(mode, &req, "send").await;
        result?;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProviderEvent::Readings(reading)
            if reading.model.as_ref().and_then(|v| v.as_deref()) == Some("selected")))
        );
        assert_eq!(
            methods(dir.path()),
            ["initialize", "session/new", setter, "session/prompt"]
        );
    }
    for (mode, model) in [
        ("model", "unlisted"),
        ("wrong-model", "selected"),
        ("resume", "selected"),
    ] {
        let dir = tempfile::tempdir()?;
        let mut req = request(dir.path());
        req.model = Some(model.into());
        assert!(record(mode, &req, "must not run").await.0.is_err());
        assert!(!methods(dir.path()).iter().any(|m| m == "session/prompt"));
    }
    Ok(())
}

async fn answer(
    sender: &mpsc::Sender<OperatorReply>,
    turn: &str,
    id: &RequestId,
    decision: Decision,
) -> Result<()> {
    let (ack, response) = oneshot::channel();
    sender
        .send(OperatorReply {
            reply: RequestReply {
                id: id.clone(),
                turn_id: turn.into(),
                decision,
            },
            ack,
        })
        .await
        .map_err(|_| anyhow::anyhow!("adapter dropped operator channel"))?;
    response.await?
}

#[tokio::test]
async fn permissions_are_scoped_one_time_and_cancelable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let req = request(dir.path());
    let (sender, replies) = mpsc::channel(4);
    let (publish, mut events) = mpsc::unbounded_channel();
    let cmd = argv("permissions");
    let adapter = run(&cmd, &req, replies, "interactions".into(), move |event| {
        publish.send(event).unwrap();
        ready(Ok(None))
    });
    let operator = async {
        let mut observed = vec![];
        while let Some(event) = events.recv().await {
            if let ProviderEvent::Request {
                id,
                text,
                approval_choices,
                ..
            } = &event
            {
                assert!(text.contains("Read fixture.txt"));
                assert!(text.contains("docs/fixture.txt"));
                match id {
                    RequestId::Number(_) => {
                        assert!(approval_choices.allow && approval_choices.decline);
                        assert!(
                            answer(&sender, "stale-turn", id, Decision::Approve)
                                .await
                                .is_err()
                        );
                        assert!(
                            answer(
                                &sender,
                                &req.turn_id,
                                id,
                                Decision::Answer { text: "yes".into() }
                            )
                            .await
                            .is_err()
                        );
                        answer(&sender, &req.turn_id, id, Decision::Approve).await?;
                    }
                    RequestId::Text(s) if s == "withdrawn" => {}
                    RequestId::Text(s) => {
                        if s == "remember-only" {
                            assert!(!approval_choices.allow);
                            assert!(
                                answer(&sender, &req.turn_id, id, Decision::Approve)
                                    .await
                                    .is_err()
                            );
                        }
                        answer(&sender, &req.turn_id, id, Decision::Decline).await?;
                    }
                }
            }
            observed.push(event);
        }
        Ok::<_, anyhow::Error>(observed)
    };
    let (result, events) = timeout(Duration::from_secs(6), async {
        tokio::join!(adapter, operator)
    })
    .await?;
    result?;
    let events = events?;
    assert_eq!(reply_text(&events), "Beginning and end ✓");
    assert!(matches!(events.last(), Some(ProviderEvent::Completed)));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, ProviderEvent::RequestResolved { .. }))
            .count(),
        4
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ProviderEvent::RequestResolved { reply: None, .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        ProviderEvent::RequestResolved {
            reply: Some(Decision::Approve),
            ..
        }
    )));
    assert!(events.iter().any(
        |e| matches!(e, ProviderEvent::Activity { text } if text == "Read fixture.txt (completed)")
    ));
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::Readings(r)
        if r.context_used == Some(Some(24)) && r.context_limit == Some(Some(100)))));
    Ok(())
}

#[tokio::test]
async fn preserves_partial_output_and_surfaces_protocol_and_process_failures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let req = request(dir.path());
    let (result, events) = record("rpc-error", &req, "go").await;
    result?;
    assert_eq!(reply_text(&events), "partial output");
    assert!(
        matches!(events.last(), Some(ProviderEvent::Failed {error}) if error["code"] == -32000 && error["data"]["agent"] == "fixture")
    );
    let (result, events) = record("crash", &req, "go").await;
    assert_eq!(reply_text(&events), "partial output");
    assert!(format!("{:#}", result.unwrap_err()).contains("fixture crashed during prompt"));
    let (result, _) = record("version", &req, "must not run").await;
    assert!(format!("{:#}", result.unwrap_err()).contains("version 1"));
    for reason in ["cancelled", "refusal", "max_tokens", "max_turn_requests"] {
        let (result, events) = record("stop-reason", &req, reason).await;
        result?;
        if reason == "cancelled" {
            assert!(matches!(
                events.last(),
                Some(ProviderEvent::Interrupted { .. })
            ));
        } else {
            assert!(
                matches!(events.last(), Some(ProviderEvent::Failed {error}) if error.to_string().contains(reason))
            );
        }
    }
    let (result, events) = record("cancel-error", &req, "cancel").await;
    result?;
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::Interrupted { .. })
    ));
    let (result, events) = record("cancel-pending", &req, "cancel").await;
    result?;
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::Interrupted { .. })
    ));
    assert!(
        fs::read_to_string(dir.path().join("acp-in.jsonl"))?
            .lines()
            .any(|line| {
                let frame: Value = serde_json::from_str(line).unwrap();
                frame["id"] == "pending" && frame["result"]["outcome"]["outcome"] == "cancelled"
            })
    );
    Ok(())
}

#[tokio::test]
async fn handles_native_agent_startup_and_late_mimo_reply_chunks() -> Result<()> {
    for (provider, mode) in [
        (Provider::Muse, "muse"),
        (Provider::Grok, "grok"),
        (Provider::MimoCode, "mimo"),
    ] {
        let dir = tempfile::tempdir()?;
        let mut req = request(dir.path());
        req.provider = provider;
        let (result, events) = record(mode, &req, "response").await;
        result?;
        let expected = if mode == "mimo" {
            "response late suffix"
        } else {
            "response"
        };
        assert_eq!(reply_text(&events), expected);
    }
    Ok(())
}
