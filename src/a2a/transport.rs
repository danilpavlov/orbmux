//! A2A 1.0 JSON-RPC binding for the configured peer. Both wire formats commit
//! through the same inbox and outbox used by the provider.
use super::{
    status_remote::Grant,
    tasks::{self, ListOptions, Task},
};
use crate::{
    model::{Message, PeerGoals, PeerKind, State as Thread},
    runtime::Runtime,
    server::{HttpError, authenticate},
    store::Store,
};
use axum::{
    Json, Router,
    extract::{Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc};
use tokio::sync::broadcast;
use uuid::Uuid;

pub(super) const CARD: &str = "/.well-known/agent-card.json";
pub(super) const VERSION: &str = "1.0";
const RPC: &str = "/a2a";

pub(super) fn version_supported(version: &str) -> bool {
    version == VERSION
        || version
            .strip_prefix("1.0.")
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
}

pub fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route(CARD, get(card))
        .route(RPC, post(rpc))
        .route(super::status_remote::CURRENT_PATH, get(current_reference))
        .route("/peer/messages", post(prototype_receive))
}

async fn card(State(host): State<Arc<Runtime>>) -> Json<Value> {
    Json(json!({
        "name": host.config.thread, "description": "Orbmux peer messages and turn status",
        "version": env!("CARGO_PKG_VERSION"),
        "supportedInterfaces": [{"url":format!("http://{}{RPC}", host.config.listen),
            "protocolBinding":"JSONRPC", "protocolVersion":VERSION}],
        "capabilities":{"streaming":true, "extensions":[{"uri":super::status_remote::EXTENSION,
            "description":"Current teammate task references and ordered activity updates"}]},
        "securitySchemes":{"peer":{"httpAuthSecurityScheme":{"scheme":"Bearer"}}},
        "securityRequirements":[{"schemes":{"peer":{"list":[]}}}],
        "defaultInputModes":["text/plain"], "defaultOutputModes":["text/plain"],
        "skills":[{"id":"peer","name":"Paired thread","description":"Deliver text and follow a turn",
                   "tags":["messaging","status"]}]
    }))
}

#[derive(Clone)]
pub(super) struct PeerAccess {
    sender: String,
    grant: AccessGrant,
}

#[derive(Clone)]
enum AccessGrant {
    Configured,
    Pair(String, Uuid),
    Status(String, Grant),
    Feature(String, String, Option<Uuid>),
}

impl PeerAccess {
    pub(super) fn permits(&self, thread: &Thread) -> bool {
        match &self.grant {
            AccessGrant::Pair(target, token) => {
                thread.thread == *target
                    && thread
                        .pair_grants
                        .get(&self.sender)
                        .is_some_and(|g| g.token == Some(*token))
            }
            AccessGrant::Configured => thread.permits_peer_revision(&self.sender, None),
            AccessGrant::Status(target, grant) => {
                thread.thread == *target && grant.permits(thread, &self.sender)
            }
            AccessGrant::Feature(target, session, _) => {
                thread.thread == *target
                    && thread.feature_key() == *session
                    && thread.thread != self.sender
            }
        }
    }
}

fn peer_auth(host: &Runtime, headers: &HeaderMap) -> Result<PeerAccess, HttpError> {
    if let Some(peer) = &host.config.peer
        && authenticate(headers, &peer.token).is_ok()
    {
        return Ok(PeerAccess {
            sender: peer.thread.clone(),
            grant: AccessGrant::Configured,
        });
    }
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .and_then(|s| Uuid::parse_str(s).ok());
    let threads = host.lock();
    if let Some(token) = token {
        for thread in threads.store.data.threads.values() {
            if let Some((sender, _)) = thread
                .pair_grants
                .iter()
                .find(|(_, g)| g.token == Some(token))
            {
                return Ok(PeerAccess {
                    sender: sender.clone(),
                    grant: AccessGrant::Pair(thread.thread.clone(), token),
                });
            }
        }
    }
    if host.config.peer.is_none()
        && threads
            .store
            .data
            .threads
            .values()
            .all(|s| s.pair_grants.is_empty())
    {
        return Err((StatusCode::FORBIDDEN, "no paired agent configured".into()));
    }
    Err((StatusCode::UNAUTHORIZED, "invalid peer credential".into()))
}

#[derive(Serialize)]
pub(super) struct Fault {
    code: i32,
    message: String,
}

impl Fault {
    fn new(code: i32, message: impl ToString) -> Self {
        Self {
            code,
            message: message.to_string(),
        }
    }

    fn invalid(detail: impl ToString) -> Self {
        Self::new(-32602, detail)
    }

    fn missing_task() -> Self {
        Self::new(-32001, "Task not found")
    }

    fn response(&self, id: &Value) -> Response {
        Json(json!({"jsonrpc":"2.0","id":id,"error":self})).into_response()
    }
}

fn result(id: &Value, value: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":value})
}

#[derive(Deserialize)]
struct Route {
    from: String,
    to: String,
    hops: u8,
    kind: Option<PeerKind>,
    #[serde(rename = "pairRevision")]
    pair_revision: Option<u64>,
    #[serde(default)]
    goals: PeerGoals,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Incoming {
    message_id: String,
    role: String,
    context_id: Option<String>,
    task_id: Option<String>,
    metadata: Route,
    parts: Vec<Value>,
}

fn plain_mime(mime: &str) -> bool {
    mime.split(';')
        .next()
        .is_some_and(|base| base.trim().eq_ignore_ascii_case("text/plain"))
}

pub(super) fn text_part(part: &Value) -> Result<&str, Fault> {
    if ["text", "raw", "url", "data"]
        .iter()
        .filter(|key| part.get(**key).is_some())
        .count()
        != 1
    {
        return Err(Fault::invalid("a part must have exactly one content field"));
    }
    if part.get("text").is_none()
        || part
            .get("mediaType")
            .is_some_and(|v| !v.as_str().is_some_and(plain_mime))
    {
        return Err(Fault::new(-32005, "only text/plain parts are supported"));
    }
    part["text"]
        .as_str()
        .ok_or_else(|| Fault::invalid("text part must contain a string"))
}

impl Incoming {
    fn delivery(self) -> Result<(Message, Option<String>), Fault> {
        if self.role != "ROLE_USER"
            || self
                .context_id
                .as_ref()
                .is_some_and(|id| id != &self.metadata.to)
        {
            return Err(Fault::invalid(
                "expected a client message in the recipient thread context",
            ));
        }
        let (text, test) = match self.parts.as_slice() {
            [part] if part["mediaType"] == super::test_requests::MEDIA_TYPE => {
                if ["text", "raw", "url"]
                    .iter()
                    .any(|key| part.get(*key).is_some())
                {
                    return Err(Fault::invalid("test part has multiple content fields"));
                }
                let test: crate::model::teammate_test::ScopedTest =
                    serde_json::from_value(part["data"].clone()).map_err(Fault::invalid)?;
                (test.summary(), Some(test))
            }
            parts => (
                parts
                    .iter()
                    .map(text_part)
                    .collect::<Result<Vec<_>, _>>()?
                    .join("\n"),
                None,
            ),
        };
        Ok((
            Message {
                id: self.message_id,
                from: self.metadata.from,
                to: self.metadata.to,
                text,
                test,
                hops: self.metadata.hops,
                kind: self.metadata.kind,
                pair_revision: self.metadata.pair_revision,
                goals: self.metadata.goals,
            },
            self.task_id,
        ))
    }
}

fn receive(
    host: &Runtime,
    peer: &PeerAccess,
    msg: &mut Message,
    task_id: Option<&str>,
) -> Result<(), Fault> {
    let mut threads = host.lock();
    let store = &mut threads.store;
    let thread = store
        .data
        .threads
        .get(&msg.to)
        .filter(|s| peer.permits(s) && msg.from == peer.sender)
        .ok_or_else(|| Fault::invalid("message is outside this thread pairing"))?;
    if matches!(peer.grant, AccessGrant::Pair(..)) && msg.pair_revision.is_none() {
        msg.pair_revision = thread.pair_revision(&peer.sender);
    }
    match (&peer.grant, &msg.test) {
        (AccessGrant::Feature(_, session, _), Some(test))
            if &test.session == session
                && task_id.is_none()
                && msg.pair_revision.is_none()
                && msg.kind.is_none() =>
        {
            store
                .data
                .allow_placement(session)
                .map_err(Fault::invalid)?;
            if crate::config::address_parts(&msg.from)
                .map_err(Fault::invalid)?
                .0
                == host.config.host()
                && !store
                    .data
                    .thread(&msg.from)
                    .is_ok_and(|s| s.feature_key() == *session)
            {
                return Err(Fault::invalid("sender is outside this feature"));
            }
            msg.validate_payload().map_err(Fault::invalid)?;
        }
        (AccessGrant::Feature(..), _) | (_, Some(_)) => {
            return Err(Fault::invalid("test requires a feature-scoped delivery"));
        }
        _ => thread.validate_message(msg).map_err(Fault::invalid)?,
    }
    if thread.seen.contains(&msg.id) {
        let matches = match thread.peer_receipts.get(&msg.id) {
            Some(saved) => &saved.message == msg && saved.task_id.as_deref() == task_id,
            None => matches!(peer.grant, AccessGrant::Configured) && task_id.is_none(), // The prototype stored only the ID.
        };
        if !matches {
            return Err(Fault::invalid(
                "message ID already belongs to a different delivery",
            ));
        }
        return Ok(());
    }
    if let Some(id) = task_id {
        let turn = thread
            .turns
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(Fault::missing_task)?;
        if turn.outcome.is_some() {
            return Err(Fault::new(-32004, "task is already terminal"));
        }
    }
    use crate::model::repair::{self, Delivery};
    // The authenticated source can recover a v5 predecessor from its send
    // history. Use it for the transition while keeping the raw receipt intact.
    let mut migrated;
    let effective = if let AccessGrant::Feature(_, _, Some(id)) = peer.grant {
        migrated = msg.clone();
        let test = migrated
            .test
            .as_mut()
            .ok_or_else(|| Fault::invalid("missing legacy test"))?;
        if test.supersedes.is_some() || test.retry_of.is_some() {
            return Err(Fault::invalid("conflicting legacy test predecessor"));
        }
        test.supersedes = Some(id);
        &migrated
    } else {
        &*msg
    };
    let delivery = repair::incoming(thread, effective).map_err(Fault::invalid)?;
    let attempt = if let Some(test) = &effective.test
        && !matches!(delivery, Delivery::Replay)
    {
        Some(
            test.transition(thread, &msg.from, &msg.to, msg.hops)
                .map_err(Fault::invalid)?,
        )
    } else {
        None
    };
    store
        .edit_thread(&msg.to, |s| {
            if let Some(attempt) = attempt {
                repair::record_attempt(s, effective, attempt);
            }
            let task = task_id.map(str::to_owned);
            if msg.test.is_some() {
                s.record_delivery(msg.clone(), task, delivery);
            } else {
                s.receive(msg.clone(), task);
            }
            Ok(())
        })
        .map_err(|err| {
            eprintln!("saving peer message: {err:#}");
            Fault::new(-32603, "could not save the peer message")
        })
}

fn replay_status(host: &Runtime, peer: &PeerAccess, params: &Value) -> Result<Value, Fault> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Replay {
        id: String,
        context_id: String,
        session: String,
        after: (u64, u64),
        through: (u64, u64),
    }
    let req: Replay = serde_json::from_value(params.clone()).map_err(Fault::invalid)?;
    let threads = host.lock();
    let thread = threads
        .store
        .data
        .threads
        .get(&req.context_id)
        .filter(|thread| match &peer.grant {
            AccessGrant::Status(_, _) => peer.permits(thread),
            AccessGrant::Configured => super::status_remote::configured_pair(thread, &peer.sender),
            AccessGrant::Pair(_, _) | AccessGrant::Feature(..) => false,
        })
        .ok_or_else(Fault::missing_task)?;
    let (session_host, session_id) =
        crate::config::address_parts(&req.session).map_err(Fault::invalid)?;
    if req.after >= req.through
        || thread.context.session_host != session_host
        || thread.context.session_id != session_id
    {
        return Err(Fault::invalid("invalid A2A status replay bounds"));
    }
    req.through
        .0
        .checked_sub(1)
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|index| thread.turns.get(index))
        .filter(|turn| turn.id == req.id && turn.activity_revision >= req.through.1)
        .ok_or_else(Fault::missing_task)?;
    Ok(json!(thread.teammate_replay(
        req.after,
        req.through,
        &req.session
    )))
}

/// Share the current task reference only after validating the configured peer
/// credential and the sender's current pairing.
async fn current_reference(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> Result<Json<Option<crate::model::TaskCursor>>, HttpError> {
    let peer = peer_auth(&host, &headers)?;
    let threads = host.lock();
    let thread = threads
        .store
        .data
        .threads
        .get(&host.config.thread)
        .filter(|thread| {
            matches!(peer.grant, AccessGrant::Configured)
                && super::status_remote::configured_pair(thread, &peer.sender)
        })
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                "no active pairing for this thread".into(),
            )
        })?;
    Ok(Json(thread.latest_task()))
}

#[derive(Deserialize, Serialize)]
pub(super) struct Receipt {
    pub id: Uuid,
    pub recipient: String,
}

async fn prototype_receive(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(mut msg): Json<Message>,
) -> Result<Json<Receipt>, HttpError> {
    let peer = peer_auth(&host, &headers)?;
    let id = Uuid::parse_str(&msg.id)
        .map_err(|_| (StatusCode::UNPROCESSABLE_ENTITY, "expected a UUID".into()))?;
    msg.id = id.to_string();
    receive(&host, &peer, &mut msg, None).map_err(|err| {
        let status = if err.code == -32603 {
            StatusCode::INTERNAL_SERVER_ERROR
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, err.message)
    })?;
    Ok(Json(Receipt {
        id,
        recipient: msg.to,
    }))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendConfiguration {
    accepted_output_modes: Option<Vec<String>>,
    task_push_notification_config: Option<Value>,
    // A direct receipt has no task history or background processing to wait for.
    #[serde(rename = "historyLength")]
    _history_length: Option<u32>,
    #[serde(rename = "returnImmediately")]
    _return_immediately: Option<bool>,
}

fn send_message(host: &Runtime, peer: &PeerAccess, params: &Value) -> Result<Value, Fault> {
    #[derive(Deserialize)]
    struct Params {
        message: Incoming,
        configuration: Option<SendConfiguration>,
    }
    let params: Params = serde_json::from_value(params.clone()).map_err(Fault::invalid)?;
    let config = params.configuration.unwrap_or_default();
    if config.task_push_notification_config.is_some() {
        return Err(Fault::new(-32003, "push notifications are unavailable"));
    }
    if let Some(modes) = config.accepted_output_modes
        && !modes.is_empty()
        && !modes
            .iter()
            .any(|m| plain_mime(m) || m == "*/*" || m.eq_ignore_ascii_case("text/*"))
    {
        return Err(Fault::new(
            -32005,
            "peer receipts require text/plain output",
        ));
    }
    let (mut msg, task_id) = params.message.delivery()?;
    receive(host, peer, &mut msg, task_id.as_deref())?;
    let mut receipt = json!({
        "role":"ROLE_AGENT", "messageId":format!("receipt/{}/{}", msg.to, msg.id),
        "contextId":msg.to, "parts":[{"text":"Received"}],
        "metadata":{"receiptFor":msg.id, "from":msg.to, "to":msg.from}
    });
    if let Some(id) = task_id {
        receipt["taskId"] = id.into();
    }
    Ok(json!({"message":receipt}))
}

fn lookup(store: &Store, peer: &PeerAccess, id: &str) -> Result<Task, Fault> {
    tasks::lookup(&store.data, peer, id).ok_or_else(Fault::missing_task)
}

fn event(id: &Value, payload: Value) -> Result<Event, Infallible> {
    Ok(Event::default().data(result(id, payload).to_string()))
}

struct Subscription {
    host: Arc<Runtime>,
    peer: PeerAccess,
    id: Value,
    last: Task,
    updates: broadcast::Receiver<Task>,
}

impl Subscription {
    async fn next(mut self) -> Option<(Result<Event, Infallible>, Self)> {
        if self.last.terminal() {
            return None;
        }
        loop {
            let next = match self.updates.recv().await {
                Ok(task) => task,
                Err(broadcast::error::RecvError::Closed) => return None,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Discard the stale backlog and resume at a new atomic snapshot.
                    let threads = self.host.lock();
                    self.updates = threads.store.subscribe_tasks();
                    lookup(&threads.store, &self.peer, &self.last.id).ok()?
                }
            };
            if next.id == self.last.id
                && next.context_id == self.last.context_id
                && next != self.last
            {
                if !self
                    .peer
                    .permits(self.host.lock().store.data.thread(&next.context_id).ok()?)
                {
                    return None;
                }
                self.last = next;
                return Some((event(&self.id, self.last.update()), self));
            }
        }
    }
}

fn task_request(
    host: &Arc<Runtime>,
    peer: &PeerAccess,
    id: &Value,
    method: &str,
    params: &Value,
) -> Result<Response, Fault> {
    let task_id = params["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Fault::invalid("missing task ID"))?;
    if params
        .get("historyLength")
        .is_some_and(|v| v.as_u64().is_none())
    {
        return Err(Fault::invalid(
            "historyLength must be a nonnegative integer",
        ));
    }
    let threads = host.lock();
    let task = lookup(&threads.store, peer, task_id)?;
    if method == "GetTask" {
        return Ok(Json(result(id, task.snapshot())).into_response());
    }
    if method == "CancelTask" {
        return Err(Fault::new(-32002, "only the operator can stop a turn"));
    }
    if task.terminal() {
        return Err(Fault::new(-32004, "task is already terminal"));
    }
    // Subscribe while holding the same lock used to read and publish committed turns.
    let first = event(id, json!({"task":task.snapshot()}));
    let sub = Subscription {
        host: host.clone(),
        peer: peer.clone(),
        id: id.clone(),
        last: task,
        updates: threads.store.subscribe_tasks(),
    };
    let stream = stream::iter([first]).chain(stream::unfold(sub, Subscription::next));
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

#[derive(Deserialize)]
pub(crate) struct VersionQuery {
    #[serde(rename = "A2A-Version")]
    version: Option<String>,
    thread: Option<String>,
    session: Option<String>,
    legacy_predecessor: Option<Uuid>,
}

/// The authenticated feature owner relays only the contents of the sender's scoped mailbox.
pub async fn test_rpc(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<VersionQuery>,
    Json(request): Json<Value>,
) -> Result<Response, HttpError> {
    let id = &request["id"];
    let (Some(target), Some(session), Some(sender)) = (
        &query.thread,
        &query.session,
        request["params"]["message"]["metadata"]["from"].as_str(),
    ) else {
        return Ok(Fault::invalid("missing feature delivery addresses").response(id));
    };
    if request["method"] != "SendMessage" {
        return Ok(Fault::new(-32601, "method not found").response(id));
    }
    let peer = PeerAccess {
        sender: sender.into(),
        grant: AccessGrant::Feature(target.clone(), session.clone(), query.legacy_predecessor),
    };
    Ok(dispatch(&host, &headers, &query, Ok(Json(request)), &peer))
}

pub(crate) async fn rpc(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<VersionQuery>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Response, HttpError> {
    let peer = peer_auth(&host, &headers)?;
    if let Some(target) = &query.thread
        && !matches!(&peer.grant, AccessGrant::Pair(thread, _) if thread == target)
    {
        return Err((
            StatusCode::FORBIDDEN,
            "pair credential belongs to a different thread".into(),
        ));
    }
    Ok(dispatch(&host, &headers, &query, payload, &peer))
}

/// Mounted only behind route_thread's authenticated host-link middleware. The
/// session or pair authority subscribes on behalf of one addressed recipient.
pub(crate) async fn status_rpc(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<VersionQuery>,
    Json(request): Json<Value>,
) -> Result<Response, HttpError> {
    #[derive(Deserialize)]
    struct SubscriptionScope {
        recipient: String,
        grant: Grant,
    }
    let id = &request["id"];
    let Some(target) = &query.thread else {
        return Ok(Fault::invalid("missing sender address").response(id));
    };
    if !matches!(
        request["method"].as_str(),
        Some(
            "GetTask"
                | "SubscribeToTask"
                | super::status_remote::REPLAY_METHOD
                | super::status_remote::CURRENT_METHOD
        )
    ) {
        return Ok(Fault::new(-32601, "method not found").response(id));
    }
    let scope =
        match serde_json::from_value::<SubscriptionScope>(request["params"]["metadata"].clone()) {
            Ok(scope) => scope,
            Err(err) => return Ok(Fault::invalid(err).response(id)),
        };
    if crate::config::address_parts(&scope.recipient).is_err() || &scope.recipient == target {
        return Ok(Fault::invalid("invalid teammate address").response(id));
    }
    let peer = PeerAccess {
        sender: scope.recipient,
        grant: AccessGrant::Status(target.clone(), scope.grant),
    };
    Ok(dispatch(&host, &headers, &query, Ok(Json(request)), &peer))
}

fn dispatch(
    host: &Arc<Runtime>,
    headers: &HeaderMap,
    query: &VersionQuery,
    payload: Result<Json<Value>, JsonRejection>,
    peer: &PeerAccess,
) -> Response {
    let request = match payload {
        Ok(Json(value)) => value,
        Err(JsonRejection::JsonSyntaxError(_)) => {
            return Fault::new(-32700, "invalid JSON payload").response(&Value::Null);
        }
        Err(rejection) => return rejection.into_response(),
    };
    let id = &request["id"];
    if !id.is_string() && !id.is_number() {
        return Fault::new(-32600, "invalid request ID").response(&Value::Null);
    }
    let Some(method) = request["method"]
        .as_str()
        .filter(|_| request["jsonrpc"] == "2.0")
    else {
        return Fault::new(-32600, "invalid JSON-RPC request").response(id);
    };
    let version = headers
        .get("A2A-Version")
        .map(|v| v.to_str().unwrap_or(""))
        .or(query.version.as_deref());
    if !version.is_some_and(version_supported) {
        return Fault::new(-32009, "supported A2A version is 1.0").response(id);
    }
    let params = &request["params"];
    let response = match method {
        "SendMessage" | "SendStreamingMessage" => send_message(host, peer, params).map(|receipt| {
            if method == "SendStreamingMessage" {
                Sse::new(stream::iter([event(id, receipt)])).into_response()
            } else {
                Json(result(id, receipt)).into_response()
            }
        }),
        super::status_remote::CURRENT_METHOD => match &peer.grant {
            AccessGrant::Status(sender, grant) => {
                super::status_remote::current_local(host, sender, &peer.sender, grant)
                    .map_err(Fault::invalid)
                    .map(|report| Json(result(id, json!(report))).into_response())
            }
            _ => Err(Fault::new(-32601, "method not found")),
        },
        super::status_remote::REPLAY_METHOD => replay_status(host, peer, params)
            .map(|reports| Json(result(id, reports)).into_response()),
        "GetTask" | "SubscribeToTask" | "CancelTask" => {
            task_request(host, peer, id, method, params)
        }
        "CreateTaskPushNotificationConfig"
        | "GetTaskPushNotificationConfig"
        | "ListTaskPushNotificationConfigs"
        | "DeleteTaskPushNotificationConfig" => {
            Err(Fault::new(-32003, "push notifications are unavailable"))
        }
        "ListTasks" => {
            let options = if params.is_null() {
                Ok(ListOptions::default())
            } else {
                serde_json::from_value(params.clone()).map_err(Fault::invalid)
            };
            options
                .and_then(|opts| {
                    opts.list(&host.lock().store.data, peer)
                        .map_err(Fault::invalid)
                })
                .map(|list| Json(result(id, list)).into_response())
        }
        "GetExtendedAgentCard" => Err(Fault::new(-32004, "unsupported operation")),
        _ => Err(Fault::new(-32601, "method not found")),
    };
    response.unwrap_or_else(|err| err.response(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, model::ProviderEvent};
    use std::{fs, time::Duration};

    #[tokio::test]
    async fn a_lagging_subscriber_resumes_at_the_committed_terminal_state() -> anyhow::Result<()> {
        let directory = std::env::temp_dir().join(format!("orbmux-a2a-lag-{}", Uuid::new_v4()));
        fs::create_dir(&directory)?;
        let mut config: Config = serde_json::from_value(json!({
            "thread":"dev/one", "listen":"127.0.0.1:7070", "control_token":"local-test-token",
            "peer":{"thread":"build/two","address":"127.0.0.1:7071","token":"paired-test-token"},
            "workspace":directory, "worker":["true"]
        }))?;
        config.directory = directory.clone();
        let host = Arc::new(Runtime::open(config)?);
        let key = &host.config.thread;
        let mut sub = {
            let mut threads = host.lock();
            let store = &mut threads.store;
            let task = store.edit_thread(key, |s| {
                s.apply(
                    "busy-turn",
                    ProviderEvent::Started {
                        provider: None,
                        provider_thread_id: None,
                    },
                )?;
                Ok(Task::from_turn(s, s.turns.last().unwrap()))
            })?;
            Subscription {
                host: host.clone(),
                peer: PeerAccess {
                    sender: "build/two".into(),
                    grant: AccessGrant::Configured,
                },
                id: json!(42),
                last: task,
                updates: store.subscribe_tasks(),
            }
        };
        {
            let mut threads = host.lock();
            let store = &mut threads.store;
            let scratch = directory.join("state.json.tmp");
            fs::create_dir(&scratch)?;
            assert!(
                store
                    .edit_thread(key, |s| s.apply("busy-turn", ProviderEvent::Completed))
                    .is_err()
            );
            assert!(matches!(
                sub.updates.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ));
            fs::remove_dir(scratch)?;
            for step in 0..140 {
                store.edit_thread(key, |s| {
                    s.apply(
                        "busy-turn",
                        ProviderEvent::Activity {
                            text: step.to_string(),
                        },
                    )
                })?;
            }
            store.edit_thread(key, |s| s.apply("busy-turn", ProviderEvent::Completed))?;
        }
        let (_, sub) = tokio::time::timeout(Duration::from_secs(1), sub.next())
            .await?
            .unwrap();
        assert!(sub.last.terminal());
        assert!(sub.next().await.is_none());
        drop(host);
        fs::remove_dir_all(directory)?;
        Ok(())
    }
}
