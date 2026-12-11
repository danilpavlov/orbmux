//! A feature owner (or explicit pair owner) follows the sender's A2A task
//! and forwards reports over the existing authenticated host tree.
use super::{
    client::{discover, read_json},
    status::{TeammateReport, record},
    transport::VERSION,
};
use crate::{
    config::{Peer, address_parts},
    hosts::{self, BODY_LIMIT},
    model::{State as Thread, TaskCursor},
    runtime::Runtime,
    server::{HttpError, http_error},
};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json,
    extract::{Query, State},
    http::{Method, StatusCode, header},
};
use chrono::DateTime;
use reqwest::{RequestBuilder, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub const CURRENT_METHOD: &str = "orbmux/CurrentTeammateStatus";
pub const REPLAY_METHOD: &str = "orbmux/ReplayTeammateStatus";
pub const EXTENSION: &str = "urn:orbmux:a2a:teammate-status:1";
pub const CURRENT_PATH: &str = "/teammates/current";
pub const RPC_PATH: &str = "/teammates/a2a";
pub const REPORT_PATH: &str = "/teammates/report";
pub const RETIRE_PATH: &str = "/teammates/retire";
/// A healthy but idle stream can live across many ordinary HTTP timeouts.
/// Reopening after this lease also refreshes authorization and the task.
pub const STREAM_LEASE: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    Feature(String),
    Pair(u64),
}

impl Grant {
    pub(super) fn permits(&self, thread: &Thread, other: &str) -> bool {
        thread.thread != other
            && match self {
                Self::Feature(key) => key.split_once('/').is_some_and(|(host, id)| {
                    thread.context.session_host == host && thread.context.session_id == id
                }),
                Self::Pair(revision) => thread.permits_peer_revision(other, Some(*revision)),
            }
    }
}

async fn post(host: &Runtime, address: &str, path: &str) -> Result<RequestBuilder> {
    let (execution, id) = address_parts(address)?;
    if execution == host.config.host() {
        return Ok(host
            .hosts
            .client
            .post(format!("http://{}{path}", host.config.listen))
            .bearer_auth(&host.config.control_token)
            .query(&[("thread", address)]));
    }
    let (child, session) = host
        .route(execution, Some(id))
        .await
        .map_err(|(s, msg)| anyhow::anyhow!("{s}: {msg}"))?;
    Ok(host
        .hosts
        .request(&host.config, child, Method::POST, path)
        .query(&[
            ("thread", address),
            (
                "session",
                session.as_deref().context("missing routed session")?,
            ),
        ]))
}

pub(super) fn current_local(
    host: &Runtime,
    sender: &str,
    recipient: &str,
    grant: &Grant,
) -> Result<Option<TeammateReport>> {
    let threads = host.lock();
    let thread = threads.store.data.thread(sender)?;
    ensure!(
        grant.permits(thread, recipient),
        "sender's teammate grant has expired"
    );
    Ok(thread.turns.last().map(|turn| TeammateReport {
        sender: sender.into(),
        sender_session: format!(
            "{}/{}",
            thread.context.session_host, thread.context.session_id
        ),
        task_id: turn.id.clone(),
        turn_number: thread.turns.len() as u64,
        revision: turn.activity_revision,
        state: turn.task_state().into(),
        activity: turn.teammate_activity().into(),
        reported_at: turn.activity_at,
    }))
}

pub async fn current_report(
    host: &Runtime,
    sender: &str,
    recipient: &str,
    grant: &Grant,
) -> Result<Option<TeammateReport>> {
    if address_parts(sender)?.0 == host.config.host() {
        return current_local(host, sender, recipient, grant);
    }
    let id = Uuid::new_v4().to_string();
    let request = post(host, sender, RPC_PATH)
        .await?
        .header("a2a-version", VERSION)
        .json(&json!({"jsonrpc":"2.0","method":CURRENT_METHOD,"id":id,
            "params":{"metadata":{"recipient":recipient,"grant":grant}}}));
    let response: Value = read_json(request.send().await?).await?;
    let result = reply(&response, &id)?
        .get("result")
        .context("current status lookup failed")?;
    let report: Option<TeammateReport> = serde_json::from_value(result.clone())?;
    if let Some(report) = &report {
        ensure!(
            report.sender == sender && !report.task_id.is_empty() && report.turn_number > 0,
            "unexpected current teammate report"
        );
        if let Grant::Feature(feature) = grant {
            ensure!(
                &report.sender_session == feature,
                "sender left this feature session"
            );
        }
    }
    Ok(report)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Delivery {
    grant: Grant,
    report: TeammateReport,
}

fn receive(host: &Runtime, recipient: &str, grant: &Grant, report: &TeammateReport) -> Result<()> {
    address_parts(&report.sender)?;
    address_parts(&report.sender_session)?;
    if let Grant::Feature(session) = grant {
        ensure!(
            session == &report.sender_session,
            "sender left this feature session"
        );
    }
    let mut threads = host.lock();
    let thread = threads.store.data.thread(recipient)?;
    ensure!(
        grant.permits(thread, &report.sender),
        "recipient's teammate grant has expired"
    );
    record(&mut threads, recipient, report)
}

#[derive(Deserialize)]
pub(crate) struct Selection {
    thread: String,
}

pub(crate) async fn report_endpoint(
    State(host): State<Arc<Runtime>>,
    Query(target): Query<Selection>,
    Json(delivery): Json<Delivery>,
) -> Result<StatusCode, HttpError> {
    receive(&host, &target.thread, &delivery.grant, &delivery.report).map_err(http_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn deliver(
    host: &Runtime,
    recipient: &str,
    grant: &Grant,
    report: &TeammateReport,
) -> Result<()> {
    if address_parts(recipient)?.0 == host.config.host() {
        return receive(host, recipient, grant, report);
    }
    let request = post(host, recipient, REPORT_PATH).await?.json(&Delivery {
        grant: grant.clone(),
        report: report.clone(),
    });
    hosts::exchange(request, recipient)
        .await
        .map_err(|(s, msg)| anyhow::anyhow!("{s}: {msg}"))?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Retirement {
    sender: String,
    feature: String,
    task_id: String,
    revision: u64,
}

fn retire_local(host: &Runtime, recipient: &str, request: &Retirement) -> Result<()> {
    address_parts(&request.sender)?;
    address_parts(&request.feature)?;
    let mut threads = host.lock();
    let thread = threads.store.data.thread(recipient)?;
    if thread.is_paired(&request.sender) {
        return Ok(());
    }
    if thread
        .teammate_status
        .get(&request.sender)
        .is_some_and(|report| {
            report.sender_session == request.feature
                && report.task_id == request.task_id
                && report.revision == request.revision
        })
    {
        threads.store.edit_thread(recipient, |thread| {
            thread.teammate_status.remove(&request.sender);
            Ok(())
        })?;
    }
    Ok(())
}

pub(crate) async fn retire_endpoint(
    State(host): State<Arc<Runtime>>,
    Query(target): Query<Selection>,
    Json(request): Json<Retirement>,
) -> Result<StatusCode, HttpError> {
    retire_local(&host, &target.thread, &request).map_err(http_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn retire(
    host: &Runtime,
    recipient: &str,
    sender: &str,
    feature: &str,
    task_id: &str,
    revision: u64,
) -> Result<()> {
    let request = Retirement {
        sender: sender.into(),
        feature: feature.into(),
        task_id: task_id.into(),
        revision,
    };
    if address_parts(recipient)?.0 == host.config.host() {
        return retire_local(host, recipient, &request);
    }
    let post = post(host, recipient, RETIRE_PATH).await?.json(&request);
    hosts::exchange(post, recipient)
        .await
        .map_err(|(s, msg)| anyhow::anyhow!("{s}: {msg}"))?;
    Ok(())
}

struct Subscription<'a> {
    request: RequestBuilder,
    sender: &'a str,
    task_id: &'a str,
    scope: Option<Value>,
}

impl Subscription<'_> {
    async fn rpc(&self, method: &str, mut params: Value) -> Result<(String, Response)> {
        let id = Uuid::new_v4().to_string();
        params["id"] = json!(self.task_id);
        if let Some(scope) = &self.scope {
            params["metadata"] = scope.clone();
        }
        let mut request = self
            .request
            .try_clone()
            .context("invalid subscription request")?
            .header("a2a-version", VERSION)
            .json(&json!({"jsonrpc":"2.0","method":method,"id":id,"params":params}));
        if method == "SubscribeToTask" {
            request = request.timeout(STREAM_LEASE);
        }
        let response = tokio::time::timeout(Duration::from_secs(5), request.send()).await??;
        Ok((id, response.error_for_status()?))
    }

    // The stream snapshot fixes the upper bound before fetching any history.
    // Reconcile only the gap on a link that remained authorized; joining and
    // reconnecting recipients go directly to their current snapshot.
    async fn replay<Fut: Future<Output = Result<()>> + Send>(
        &self,
        from: Option<(u64, u64)>,
        snapshot: &TeammateReport,
        on_report: &mut (impl FnMut(TeammateReport) -> Fut + Send),
    ) -> Result<()> {
        let Some(mut after) = from else { return Ok(()) };
        let through = (snapshot.turn_number, snapshot.revision);
        // Consecutive revisions already supply the entire gap, including during
        // steady streaming. A lagged broadcast may jump to a later revision.
        if after.0 == through.0 && after.1.saturating_add(1) == through.1 {
            return Ok(());
        }
        while after < through {
            let (id, response) = self.rpc(REPLAY_METHOD, json!({
                "contextId":self.sender, "session":snapshot.sender_session, "after":after, "through":through
            })).await?;
            let wire: Value = read_json(response).await?;
            let page: Vec<TeammateReport> =
                serde_json::from_value(reply(&wire, &id)?["result"].clone())
                    .context("invalid A2A status replay page")?;
            if page.is_empty() {
                break;
            }
            ensure!(page.len() <= 16, "oversized A2A status replay page");
            for report in page {
                let position = (report.turn_number, report.revision);
                ensure!(
                    report.sender == self.sender
                        && report.sender_session == snapshot.sender_session
                        && after < position
                        && position <= through
                        && (position.0 != through.0 || report.task_id == self.task_id),
                    "invalid A2A report in status replay"
                );
                // The caller delivers the actual snapshot immediately after the gap.
                if position < through {
                    on_report(report).await?;
                }
                after = position;
            }
        }
        Ok(())
    }

    fn decode(&self, value: &Value, task_field: &str) -> Result<TeammateReport> {
        ensure!(
            value[task_field] == self.task_id && value["contextId"] == self.sender,
            "wrong A2A task"
        );
        let status = &value["status"];
        let message = &status["message"];
        ensure!(
            message["taskId"] == self.task_id
                && message["contextId"] == self.sender
                && message["role"] == "ROLE_AGENT",
            "wrong A2A status message"
        );
        let meta = &message["metadata"];
        let timestamp = status["timestamp"]
            .as_str()
            .context("missing report timestamp")?;
        Ok(TeammateReport {
            sender: self.sender.into(),
            sender_session: format!(
                "{}/{}",
                meta["sessionHost"]
                    .as_str()
                    .context("missing session host")?,
                meta["sessionId"].as_str().context("missing session id")?
            ),
            task_id: self.task_id.into(),
            reported_at: DateTime::parse_from_rfc3339(timestamp)?
                .timestamp()
                .try_into()?,
            activity: message["parts"][0]["text"]
                .as_str()
                .context("missing reported activity")?
                .into(),
            state: status["state"]
                .as_str()
                .context("missing task state")?
                .into(),
            turn_number: meta["turnNumber"]
                .as_u64()
                .filter(|i| *i > 0)
                .context("missing turn number")?,
            revision: meta["revision"]
                .as_u64()
                .context("missing activity revision")?,
        })
    }
}

fn reply<'a>(wire: &'a Value, id: &str) -> Result<&'a Value> {
    ensure!(
        wire["id"] == id && wire["jsonrpc"] == "2.0",
        "mismatched A2A RPC response"
    );
    Ok(wire)
}

/// Decode SSE data fields across arbitrary HTTP chunk boundaries. Keep-alives
/// and other SSE fields do not form part of the JSON-RPC payload.
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
}

impl Sse {
    fn line(&mut self) -> Result<Option<Value>> {
        let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
        let value = if line.is_empty() && !self.data.is_empty() {
            let value = serde_json::from_slice(&self.data)?;
            self.data.clear();
            Some(value)
        } else {
            if let Some(value) = line.strip_prefix(b"data:") {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                ensure!(
                    self.data.len() + value.len() < BODY_LIMIT,
                    "oversized A2A status event"
                );
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
            }
            None
        };
        self.line.clear();
        Ok(value)
    }
}

/// Returns success only after the terminal report is acknowledged. Retrying
/// always requests a new authorized snapshot before processing more events.
pub async fn follow<Fut: Future<Output = Result<()>> + Send>(
    host: &Runtime,
    sender: &str,
    recipient: &str,
    task_id: &str,
    grant: &Grant,
    after: Option<(u64, u64)>,
    on_report: impl FnMut(TeammateReport) -> Fut + Send,
) -> Result<()> {
    let sub = Subscription {
        request: post(host, sender, RPC_PATH).await?,
        sender,
        task_id,
        scope: Some(json!({"recipient":recipient,"grant":grant})),
    };
    stream_reports(sub, after, on_report).await
}

async fn stream_reports<Fut: Future<Output = Result<()>> + Send>(
    sub: Subscription<'_>,
    mut after: Option<(u64, u64)>,
    mut on_report: impl FnMut(TeammateReport) -> Fut + Send,
) -> Result<()> {
    let (id, mut response) = sub.rpc("SubscribeToTask", json!({})).await?;
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next() == Some("text/event-stream"))
    {
        let fault: Value = read_json(response).await?;
        ensure!(
            reply(&fault, &id)?["error"]["code"] == -32004,
            "A2A subscription failed"
        );
        let (id, response) = sub.rpc("GetTask", json!({})).await?;
        let snapshot: Value = read_json(response).await?;
        let report = sub.decode(&reply(&snapshot, &id)?["result"], "id")?;
        ensure!(report.terminal(), "A2A task has not ended");
        sub.replay(after, &report, &mut on_report).await?;
        return on_report(report).await;
    }
    let mut sse = Sse::default();
    while let Some(chunk) = response.chunk().await? {
        for piece in chunk.split_inclusive(|&c| c == b'\n') {
            let line = piece.strip_suffix(b"\n");
            let bytes = line.unwrap_or(piece);
            ensure!(
                sse.line.len() + bytes.len() <= BODY_LIMIT,
                "oversized A2A status line"
            );
            sse.line.extend_from_slice(bytes);
            if line.is_some()
                && let Some(wire) = sse.line()?
            {
                let payload = &reply(&wire, &id)?["result"];
                let report = match payload.get("task") {
                    Some(task) => sub.decode(task, "id")?,
                    None => sub.decode(&payload["statusUpdate"], "taskId")?,
                };
                sub.replay(after, &report, &mut on_report).await?;
                after = Some((report.turn_number, report.revision));
                let done = report.terminal();
                on_report(report).await?;
                if done {
                    return Ok(());
                }
            }
        }
    }
    bail!("A2A subscription ended before the terminal report")
}

/// A configured pair can connect two independent orbs with no parent link.
/// Legacy endpoints continue to use the existing message-only delivery path.
pub async fn watch_configured(host: &Runtime, peer: &Peer) {
    let mut after = None;
    loop {
        // A failed exchange ends continuity even when the peer returns with
        // exactly the same address, task, and credentials.
        after = sync_configured(host, peer, after).await.unwrap_or(None);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

// Once an explicit pair owner exists it coordinates both directions, including
// revocation while the endpoints still have a direct connection to each other.
pub(super) fn configured_pair(thread: &Thread, sender: &str) -> bool {
    thread.peer.as_deref() == Some(sender) && !thread.pair_grants.contains_key(sender)
}

fn record_configured(host: &Runtime, peer: &Peer, report: TeammateReport) -> Result<()> {
    let mut threads = host.lock();
    let recipient = &host.config.thread;
    ensure!(
        configured_pair(threads.store.data.thread(recipient)?, &peer.thread),
        "configured pair expired"
    );
    record(&mut threads, recipient, &report)
}

async fn sync_configured(
    host: &Runtime,
    peer: &Peer,
    after: Option<(u64, u64)>,
) -> Result<Option<(u64, u64)>> {
    let recipient = &host.config.thread;
    let previous = {
        let threads = host.lock();
        let thread = threads.store.data.thread(recipient)?;
        ensure!(
            configured_pair(thread, &peer.thread),
            "configured pair expired"
        );
        thread.teammate_status.get(&peer.thread).cloned()
    };
    let base = reqwest::Url::parse(&format!("http://{}", peer.address))?;
    let client = &host.hosts.client;
    let Some((url, true)) = discover(client, &base, &peer.thread).await? else {
        return Ok(None);
    };
    let reference = client
        .get(base.join(CURRENT_PATH)?)
        .bearer_auth(&peer.token)
        .send()
        .await?;
    let Some(latest) = read_json::<Option<TaskCursor>>(reference).await? else {
        return Ok(Some((0, 0)));
    };
    if let Some(prior) = &previous
        && prior.task_id == latest.task_id
        && prior.revision == latest.revision
        && prior.terminal()
    {
        return Ok(Some((prior.turn_number, prior.revision)));
    }
    let id = previous
        .as_ref()
        .filter(|p| !p.terminal())
        .map_or(&latest.task_id, |p| &p.task_id);
    let sub = Subscription {
        request: client.post(url).bearer_auth(&peer.token),
        sender: &peer.thread,
        task_id: id,
        scope: None,
    };
    stream_reports(sub, after, |report| {
        std::future::ready(record_configured(host, peer, report))
    })
    .await?;
    // Finishing a previously observed task on reconnect doesn't establish a
    // cursor for the interval before the currently announced task.
    if after.is_none() && id != &latest.task_id {
        return Ok(None);
    }
    let threads = host.lock();
    Ok(threads
        .store
        .data
        .thread(recipient)?
        .teammate_status
        .get(&peer.thread)
        .map(|report| (report.turn_number, report.revision)))
}
