use super::thread::Entry;
use crate::model::lifecycle::{Submission, failure_message};
use crate::model::{Event, Input, Source, State, lifecycle::TurnOutcome};
use std::collections::{HashMap, HashSet};

fn peer_entry(state: &State, input: &Input, queued: bool) -> Entry {
    let source = input.from.as_ref().or(state.peer.as_ref());
    let label = input.kind.map_or("Message", |kind| kind.label());
    let label = source.map_or_else(|| "Peer turn".into(), |from| format!("{label} from {from}"));
    let label = if queued {
        format!("Queued · {label}")
    } else {
        label
    };
    Entry::Labeled(label, input.text.clone())
}

fn delivery(event: &Event, undelivered: &HashSet<&str>) -> Entry {
    let incoming = event.kind == "peer_received";
    let mut label = match &event.peer {
        Some(peer) => format!(
            "{} {} {}",
            peer.kind.map_or("Message", |k| k.label()),
            if incoming { "from" } else { "to" },
            peer.address
        ),
        None if incoming => "Peer delivery".into(),
        None => "Sent to peer".into(),
    };
    if !incoming
        && event
            .peer
            .as_ref()
            .is_some_and(|p| undelivered.contains(p.id.as_str()))
    {
        label.push_str(" · undelivered");
    }
    Entry::Labeled(label, event.text.clone())
}

/// Use the ordered event log for streaming text and activity, and the durable
/// turn records for submitted versions, original request IDs and older replies.
pub fn transcript(state: &State) -> Vec<Entry> {
    let mut events: HashMap<&str, Vec<&Event>> = HashMap::new();
    let undelivered = state.outbox.iter().map(|m| m.id.as_str()).collect();
    let inputs: HashSet<_> = state
        .inbox
        .iter()
        .chain(state.turns.iter().filter_map(|t| t.input.as_ref()))
        .filter_map(|i| i.message_id.as_deref())
        .collect();
    let mut unbound = Vec::new();
    for event in &state.history {
        if event.kind == "peer_received"
            && event
                .peer
                .as_ref()
                .is_some_and(|p| inputs.contains(p.id.as_str()))
        {
            continue;
        }
        if let Some(id) = event.turn_id.as_deref() {
            events.entry(id).or_default().push(event);
        } else if event.kind == "peer_received" && event.peer.is_some() {
            unbound.push(delivery(event, &undelivered));
        }
    }
    let mut legacy_inputs = state.history.iter().filter(|e| {
        e.turn_id.is_none()
            && matches!(
                e.kind.as_str(),
                "user_turn" | "peer_turn" | "scheduled_turn"
            )
    });
    let mut entries = Vec::new();
    for turn in &state.turns {
        if let Some(input) = &turn.input {
            entries.push(match input.source {
                Source::User => Entry::User(input.text.clone()),
                Source::Peer => peer_entry(state, input, false),
                Source::Autopilot => {
                    let goal = events
                        .get(turn.id.as_str())
                        .and_then(|events| events.iter().find(|e| e.kind == "scheduled_turn"))
                        .map_or(&input.text, |e| &e.text);
                    Entry::Labeled("Autopilot · scheduled turn".into(), goal.clone())
                }
            });
        } else if let Some(input) = legacy_inputs.next() {
            entries.push(match input.kind.as_str() {
                "peer_turn" => Entry::Labeled("Peer".into(), input.text.clone()),
                "scheduled_turn" => Entry::Labeled("Autopilot".into(), input.text.clone()),
                _ => Entry::User(input.text.clone()),
            });
        }
        let mut requests = turn.requests();
        let mut last_request = None;
        let mut submissions = turn.submissions.iter();
        let mut streamed = false;
        for event in events.get(turn.id.as_str()).into_iter().flatten() {
            match event.kind.as_str() {
                "peer_sent" | "peer_received" => entries.push(delivery(event, &undelivered)),
                "no_progress" | "turn_limit" | "waiting_for_peer" => {
                    entries.push(Entry::Labeled("Autopilot".into(), event.text.clone()));
                }
                "agent_delta" => {
                    if streamed && let Some(Entry::Agent(text)) = entries.last_mut() {
                        text.push_str(&event.text);
                    } else {
                        // Codex separates text items in the flat turn reply. An intervening
                        // activity or request already separates them in the reader.
                        let text = if streamed {
                            event.text.strip_prefix("\n\n").unwrap_or(&event.text)
                        } else {
                            &event.text
                        };
                        entries.push(Entry::Agent(text.to_owned()));
                    }
                    streamed = true;
                }
                "activity" => entries.push(Entry::Tool {
                    summary: event.text.clone(),
                    output: event.command.clone().unwrap_or_default(),
                }),
                "request" => {
                    if let Some(request) = requests.next() {
                        last_request = Some(&request.id);
                        entries.push(Entry::Request(request.clone()));
                    }
                }
                "question_answered" | "permission_allowed" | "permission_declined" => {
                    if let Some(id) = &event.request_id
                        && Some(id) != last_request
                        && let Some(request) = turn.requests().find(|r| &r.id == id)
                    {
                        entries.push(Entry::Labeled("In reply to".into(), request.text.clone()));
                    }
                    if event.kind == "question_answered" {
                        entries.push(Entry::User(event.text.clone()));
                    } else {
                        entries.push(Entry::Notice(event.text.clone()));
                    }
                }
                "result_submitted" => {
                    // Older stores have ordered versions but no event marking their position.
                    for submission in submissions.by_ref() {
                        entries.push(result_entry(submission));
                        if submission.id.to_string() == event.text {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        if !streamed && !turn.reply.is_empty() {
            entries.push(Entry::Agent(turn.reply.clone()));
        }
        entries.extend(requests.cloned().map(Entry::Request));
        entries.extend(submissions.map(result_entry));
        match &turn.outcome {
            Some(TurnOutcome::Failed { error }) => {
                entries.push(Entry::Failed(failure_message(error)))
            }
            Some(TurnOutcome::Interrupted { reason }) => entries.push(Entry::Interrupted(
                match reason.as_deref() {
                    Some("Stopped by user.") => "You interrupted this turn.",
                    other => other.unwrap_or_default(),
                }
                .into(),
            )),
            _ => {}
        }
    }
    entries.extend(unbound);
    entries.extend(state.inbox.iter().map(|input| match input.source {
        Source::Peer => peer_entry(state, input, true),
        _ => Entry::Labeled("Queued".into(), input.text.clone()),
    }));
    if let Some(draft) = &state.draft {
        entries.push(Entry::Draft(draft.clone()));
    }
    entries
}

fn result_entry(submission: &Submission) -> Entry {
    Entry::Result {
        id: submission.id,
        text: submission.text.clone(),
        findings: submission.findings.clone(),
    }
}
