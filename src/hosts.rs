//! Parent-to-child discovery and operator routing over configured loopback links.
use crate::{
    catalog::{ParkDraft, Session, SessionName},
    config::{Config, address_parts, valid_id},
    model::{StatusReferences, ThreadSummary, now},
    runtime::Runtime,
    server::{HttpError, authenticate, http_client, http_error},
    sessions::archive,
    store::write_snapshot,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::future::join_all;
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::ErrorKind,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

const PATH_HEADER: &str = "x-orbmux-host-path";
pub(crate) fn from_parent(headers: &HeaderMap) -> bool {
    headers.contains_key(PATH_HEADER)
}
pub const BODY_LIMIT: usize = 128 * 1024;
pub const DISCOVERY_TIME: Duration = Duration::from_millis(1600);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParentLink {
    /// Root through immediate parent, in that order.
    pub path: Vec<String>,
    pub token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildLink {
    pub host: String,
    pub address: SocketAddr,
    pub token: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<crate::model::Provider>,
    pub parent: Option<String>,
    pub online: bool,
    pub last_contact: Option<u64>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HostPanel {
    #[serde(flatten)]
    pub info: HostInfo,
    pub threads: Vec<ThreadSummary>,
    /// Discovery cursors are independent of the operator's thread summary.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub task_refs: BTreeMap<String, StatusReferences>,
    /// Only the session owner publishes its name and archive state.
    #[serde(default)]
    pub sessions: Vec<Session>,
}

impl HostPanel {
    fn unseen(host: &str, parent: Option<&str>) -> Self {
        Self {
            info: HostInfo {
                host: host.into(),
                default_provider: None,
                parent: parent.map(str::to_owned),
                online: false,
                last_contact: None,
            },
            threads: vec![],
            task_refs: BTreeMap::new(),
            sessions: vec![],
        }
    }
}

type Branches = BTreeMap<String, Vec<HostPanel>>;

pub struct HostTree {
    pub(crate) client: Client,
    // Serialize observations of each branch, including placement and reader replies.
    observing: BTreeMap<String, tokio::sync::Mutex<()>>,
    branches: Mutex<Branches>,
}

fn unavailable(host: &str) -> HttpError {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        format!("Execution host {host} is unavailable"),
    )
}

/// A parent must authenticate the exact configured path on every hop, including writes.
/// The target host is part of the path so a misdirected tunnel cannot place a local thread.
pub(crate) fn operator(config: &Config, headers: &HeaderMap) -> Result<(), HttpError> {
    let Some(path) = headers.get(PATH_HEADER) else {
        return authenticate(headers, &config.control_token);
    };
    let parent = config
        .parent
        .as_ref()
        .ok_or_else(|| (StatusCode::FORBIDDEN, "this orb has no parent".into()))?;
    authenticate(headers, &parent.token)?;
    if path.as_bytes() != config.host_path().join("/").as_bytes() {
        return Err((
            StatusCode::FORBIDDEN,
            "host link does not match the configured parent path".into(),
        ));
    }
    Ok(())
}

impl HostTree {
    /// Keep execution-local names and checkouts while reading the owner's last
    /// published archive decision, including when its branch goes offline.
    pub fn apply_archive_flags(&self, sessions: &mut [Session]) -> Result<(), HttpError> {
        let branches = self.branches.lock().expect("host cache poisoned");
        let mut owners = BTreeMap::new();
        for panel in branches.values().flatten() {
            if owners.insert(&panel.info.host, &panel.sessions).is_some() {
                return Err((
                    StatusCode::CONFLICT,
                    format!("multiple parent links to {}", panel.info.host),
                ));
            }
        }
        for session in sessions {
            if let Some(published) = owners
                .get(&session.session_host)
                .and_then(|owned| owned.iter().find(|s| s.session_id == session.session_id))
            {
                session.archived = published.archived;
            }
        }
        Ok(())
    }

    pub fn open(config: &Config) -> Result<Self> {
        let mut branches: Branches = match fs::read(config.directory.join("host-cache.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("reading cached host summaries")?,
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        let path = config.host_path().join("/");
        let mut configured = Branches::new();
        for child in &config.children {
            let key = format!("{path}/{}", child.host);
            let mut branch = branches
                .remove(&key)
                .unwrap_or_else(|| vec![HostPanel::unseen(&child.host, Some(config.host()))]);
            validate_branch(config, child, &branch)?;
            for panel in &mut branch {
                panel.info.online = false;
            }
            configured.insert(key, branch);
        }
        let observing = config
            .children
            .iter()
            .map(|c| (c.host.clone(), Default::default()))
            .collect();
        Ok(Self {
            client: http_client()?,
            observing,
            branches: Mutex::new(configured),
        })
    }

    pub(crate) fn request(
        &self,
        config: &Config,
        link: &ChildLink,
        method: Method,
        path: &str,
    ) -> RequestBuilder {
        self.client
            .request(method, format!("http://{}{path}", link.address))
            .bearer_auth(&link.token)
            .header(
                PATH_HEADER,
                format!("{}/{}", config.host_path().join("/"), link.host),
            )
    }

    async fn poll_child(
        &self,
        config: &Config,
        child: &ChildLink,
        wait: Duration,
        recursive: bool,
    ) -> Result<Vec<HostPanel>> {
        // Leave time for the child to return its own live panel if a grandchild times out.
        let child_budget = if recursive { wait.as_millis() / 2 } else { 0 };
        let mut branch: Vec<HostPanel> = self
            .request(config, child, Method::GET, "/hosts")
            .query(&[("wait_ms", child_budget as u64)])
            .timeout(wait)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        validate_branch(config, child, &branch)?;
        ensure!(
            branch[0].info.online,
            "child returned an offline local panel"
        );
        branch[0].info.last_contact = Some(now());
        Ok(branch)
    }

    async fn refresh_child(
        &self,
        config: &Config,
        child: &ChildLink,
        budget: Duration,
        recursive: bool,
    ) -> Result<()> {
        let deadline = Instant::now() + budget;
        let Ok(_poll) = timeout_at(deadline, self.observing[&child.host].lock()).await else {
            return Ok(());
        };
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait < Duration::from_millis(25) {
            return Ok(());
        }
        let reply = self.poll_child(config, child, wait, recursive).await;
        self.update_branch(config, child, |branch| {
            match reply {
                Ok(panels) => *branch = panels,
                Err(_) => branch.iter_mut().for_each(|p| p.info.online = false),
            }
            Ok(())
        })
    }

    async fn refresh(&self, config: &Config, budget: Duration, recursive: bool) -> Result<()> {
        if !budget.is_zero() {
            let polls = config
                .children
                .iter()
                .map(|c| self.refresh_child(config, c, budget, recursive));
            for result in join_all(polls).await {
                result?;
            }
        }
        Ok(())
    }

    fn update_branch(
        &self,
        config: &Config,
        child: &ChildLink,
        edit: impl FnOnce(&mut Vec<HostPanel>) -> Result<()>,
    ) -> Result<()> {
        let key = format!("{}/{}", config.host_path().join("/"), child.host);
        let mut branches = self.branches.lock().expect("host cache poisoned");
        let mut next = branches.clone();
        edit(next.get_mut(&key).expect("configured branch"))?;
        if *branches != next {
            write_snapshot(
                &config.directory.join("host-cache.json"),
                &File::open(&config.directory)?,
                &next,
            )?;
            *branches = next;
        }
        Ok(())
    }

    /// Order a confirmed change after any older in-flight poll of this branch.
    pub(crate) async fn record_observation(
        &self,
        config: &Config,
        child: &ChildLink,
        edit: impl FnOnce(&mut Vec<HostPanel>) -> Result<()>,
    ) -> Result<(), HttpError> {
        let _observation = self.observing[&child.host].lock().await;
        self.update_branch(config, child, edit).map_err(http_error)
    }

    fn remember(
        &self,
        config: &Config,
        child: &ChildLink,
        row: ThreadSummary,
    ) -> Result<(), HttpError> {
        self.update_branch(config, child, |branch| {
            let panel = branch
                .iter_mut()
                .find(|p| p.info.host == row.execution_host)
                .context("execution host disappeared during placement or read")?;
            panel.info.last_contact = Some(now());
            panel.info.online = true;
            if let Some(saved) = panel
                .threads
                .iter_mut()
                .find(|s| s.thread_id == row.thread_id)
            {
                *saved = row;
            } else {
                panel.threads.push(row);
            }
            Ok(())
        })
        .map_err(http_error)
    }
}

fn validate_branch(config: &Config, child: &ChildLink, branch: &[HostPanel]) -> Result<()> {
    ensure!(
        branch.first().is_some_and(
            |p| p.info.host == child.host && p.info.parent.as_deref() == Some(config.host())
        ),
        "wrong child identity"
    );
    let ancestors = config.host_path();
    let mut seen = HashSet::new();
    for (i, panel) in branch.iter().enumerate() {
        let host = panel.info.host.as_str();
        ensure!(
            valid_id(host) && !ancestors.contains(&host),
            "invalid descendant {host}"
        );
        ensure!(
            i == 0
                || panel
                    .info
                    .parent
                    .as_deref()
                    .is_some_and(|p| seen.contains(p)),
            "disconnected descendant {host}"
        );
        ensure!(seen.insert(host), "multiple links to {host}");
        let mut ids = HashSet::new();
        for session in &panel.sessions {
            ensure!(
                session.session_host == host
                    && valid_id(&session.session_id)
                    && ids.insert(&session.session_id),
                "invalid session from {host}"
            );
        }
        ids.clear();
        for row in &panel.threads {
            ensure!(
                row.execution_host == host
                    && valid_id(&row.thread_id)
                    && ids.insert(&row.thread_id)
                    && valid_id(&row.session_host)
                    && valid_id(&row.session_id),
                "invalid thread summary from {host}"
            );
        }
    }
    Ok(())
}

impl Runtime {
    pub async fn poll_hosts(&self) {
        loop {
            if let Err(e) = self
                .hosts
                .refresh(&self.config, DISCOVERY_TIME / 2, false)
                .await
            {
                eprintln!("saving host summaries: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    pub async fn host_panels(&self, budget: Duration) -> Result<Vec<HostPanel>, HttpError> {
        self.hosts
            .refresh(&self.config, budget, true)
            .await
            .map_err(http_error)?;
        let branches = self.hosts.branches.lock().expect("host cache poisoned");
        let mut local = HostPanel::unseen(
            self.config.host(),
            self.config
                .parent
                .as_ref()
                .and_then(|p| p.path.last())
                .map(String::as_str),
        );
        local.info.online = true;
        local.info.default_provider = Some(self.config.provider);
        local.info.last_contact = Some(now());
        let mut panels = vec![local];
        let mut seen = HashSet::from([self.config.host()]);
        for branch in branches.values() {
            for panel in branch {
                if !seen.insert(&panel.info.host) {
                    return Err((
                        StatusCode::CONFLICT,
                        format!("multiple parent links to {}", panel.info.host),
                    ));
                }
                panels.push(panel.clone());
            }
        }
        let mut threads = self.lock();
        let owner = self.config.host();
        archive::reconcile_members(&mut threads.store, owner, &panels[1..]).map_err(http_error)?;
        let catalog = &threads.store.data;
        panels[0].threads = catalog.threads.values().map(|t| t.summary()).collect();
        panels[0].task_refs = catalog
            .threads
            .iter()
            .map(|(address, thread)| (address.clone(), thread.status_references()))
            .collect();
        panels[0].sessions = catalog
            .sessions()
            .filter(|s| s.session_host == owner)
            .cloned()
            .collect();
        Ok(panels)
    }

    pub(crate) async fn route(
        &self,
        target: &str,
        thread: Option<&str>,
    ) -> Result<(&ChildLink, Option<String>), HttpError> {
        if !valid_id(target) {
            return Err((StatusCode::BAD_REQUEST, "invalid execution host".into()));
        }
        // A cached route is only a next hop. Every operation still needs a live reply
        // from the execution orb. Unrelated offline branches cannot delay a known route.
        for discover in [false, true] {
            if discover {
                self.hosts
                    .refresh(&self.config, DISCOVERY_TIME, true)
                    .await
                    .map_err(http_error)?;
            }
            let branches = self.hosts.branches.lock().expect("host cache poisoned");
            let mut matches = branches.values().filter_map(|branch| {
                branch
                    .iter()
                    .find(|p| p.info.host == target)
                    .map(|p| (&branch[0].info.host, p))
            });
            let Some((hop, panel)) = matches.next() else {
                continue;
            };
            if matches.next().is_some() {
                return Err((
                    StatusCode::CONFLICT,
                    format!("multiple parent links to {target}"),
                ));
            }
            if !panel.info.online {
                continue;
            }
            let child = self
                .config
                .children
                .iter()
                .find(|c| c.host == *hop)
                .expect("configured branch");
            let Some(id) = thread else {
                return Ok((child, None));
            };
            if let Some(row) = panel.threads.iter().find(|r| r.thread_id == id) {
                return Ok((
                    child,
                    Some(format!("{}/{}", row.session_host, row.session_id)),
                ));
            }
            if discover {
                return Err((
                    StatusCode::NOT_FOUND,
                    format!("unknown thread {target}/{id}"),
                ));
            }
        }
        Err(unavailable(target))
    }
}

#[derive(Default, Deserialize)]
pub struct HostQuery {
    wait_ms: Option<u64>,
    #[serde(default)]
    online_only: bool,
}

pub async fn panels(
    State(orb): State<Arc<Runtime>>,
    Query(query): Query<HostQuery>,
    headers: HeaderMap,
) -> Result<Json<Vec<HostPanel>>, HttpError> {
    operator(&orb.config, &headers)?;
    let budget = query
        .wait_ms
        .map(Duration::from_millis)
        .unwrap_or(DISCOVERY_TIME)
        .min(DISCOVERY_TIME);
    let mut panels = orb.host_panels(budget).await?;
    if query.online_only {
        panels.retain(|p| p.info.online);
    }
    Ok(Json(panels))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Placement {
    pub host: Option<String>,
    pub request_id: Option<Uuid>,
    pub empty_thread_id: Option<Uuid>,
}

impl Placement {
    pub fn validate(&self, config: &Config, headers: &HeaderMap) -> Result<(), HttpError> {
        operator(config, headers)?;
        if headers.contains_key(PATH_HEADER) && self.host.is_none() {
            return Err((
                StatusCode::BAD_REQUEST,
                "a forwarded placement needs its execution host".into(),
            ));
        }
        if self.request_id.is_some() && self.empty_thread_id.is_some() {
            return Err((StatusCode::BAD_REQUEST, "choose one placement ID".into()));
        }
        Ok(())
    }
}

pub(crate) async fn exchange(
    request: RequestBuilder,
    target: &str,
) -> Result<(StatusCode, axum::body::Bytes), HttpError> {
    let response = request.send().await.map_err(|_| unavailable(target))?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|_| unavailable(target))?;
    if !status.is_success() {
        return Err((status, String::from_utf8_lossy(&bytes).into_owned()));
    }
    Ok((status, bytes))
}

impl Runtime {
    pub async fn forward_archive(
        &self,
        owner: &str,
        change: &archive::Change,
    ) -> Result<Session, HttpError> {
        let (child, _) = self.route(owner, None).await?;
        let _observation = self.hosts.observing[&child.host].lock().await;
        let request = self
            .hosts
            .request(&self.config, child, Method::POST, archive::PATH)
            .json(change);
        let (_, bytes) = exchange(request, owner).await?;
        let session: Session = serde_json::from_slice(&bytes).map_err(|_| unavailable(owner))?;
        if session.key() != change.session || session.archived != change.archived {
            return Err((
                StatusCode::BAD_GATEWAY,
                "unexpected session archive reply".into(),
            ));
        }
        self.hosts
            .update_branch(&self.config, child, |branch| {
                let panel = branch
                    .iter_mut()
                    .find(|p| p.info.host == owner)
                    .context("session owner disappeared during archive update")?;
                panel.info.online = true;
                panel.info.last_contact = Some(now());
                if let Some(saved) = panel
                    .sessions
                    .iter_mut()
                    .find(|s| s.session_id == session.session_id)
                {
                    saved.clone_from(&session);
                } else {
                    panel.sessions.push(session.clone());
                }
                Ok(())
            })
            .map_err(http_error)?;
        Ok(session)
    }

    pub async fn place_remote(
        &self,
        target: &str,
        placement: &Placement,
        mut draft: ParkDraft,
    ) -> Result<Json<ThreadSummary>, HttpError> {
        let (child, _) = self.route(target, None).await?;
        let (owner, _) = address_parts(&draft.session).map_err(http_error)?;
        let owns_session = owner == self.config.host();
        if owns_session {
            self.lock()
                .store
                .data
                .allow_placement(&draft.session)
                .map_err(http_error)?;
        }
        if owns_session && let Ok(session) = self.lock().store.data.session(&draft.session) {
            draft.session_name = Some(session.session_name.clone());
        }
        let request = self
            .hosts
            .request(&self.config, child, Method::POST, "/threads")
            .query(placement)
            .json(&draft);
        let observation = self.hosts.observing[&child.host].lock().await;
        let (_, bytes) = exchange(request, target).await?;
        let row: ThreadSummary = serde_json::from_slice(&bytes).map_err(|_| unavailable(target))?;
        if row.execution_host != target
            || !valid_id(&row.thread_id)
            || format!("{}/{}", row.session_host, row.session_id) != draft.session
        {
            return Err((
                StatusCode::BAD_GATEWAY,
                "execution orb returned a different placement".into(),
            ));
        }
        if owns_session {
            let store = &mut self.lock().store;
            if store.data.session(&draft.session).is_err() {
                store
                    .edit(|c| {
                        c.create_session(SessionName {
                            session: draft.session,
                            name: row.session_name.clone(),
                        })
                    })
                    .map_err(http_error)?;
            }
        }
        self.hosts.remember(&self.config, child, row.clone())?;
        drop(observation);
        self.seed_teammate_status(&row).await;
        Ok(Json(row))
    }
}

#[derive(Deserialize)]
struct ThreadTarget {
    thread: Option<String>,
    session: Option<String>,
    #[serde(default)]
    command_menu: bool,
}

/// Mounted only on addressed operator routes. The execution orb runs its ordinary
/// handler, including the original turn, request and result version checks.
pub async fn route_thread(
    State(orb): State<Arc<Runtime>>,
    mut request: Request,
    next: Next,
) -> Result<Response, HttpError> {
    operator(&orb.config, request.headers())?;
    let Query(target) = Query::<ThreadTarget>::try_from_uri(request.uri())
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    if request.headers().contains_key(PATH_HEADER)
        && (target.thread.is_none() || target.session.is_none())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "a forwarded thread action needs its thread and session addresses".into(),
        ));
    }
    let key = target.thread.as_deref().unwrap_or(&orb.config.thread);
    let (execution, id) = address_parts(key).map_err(http_error)?;
    if execution == orb.config.host() {
        if let Some(session) = target.session {
            let threads = orb.lock();
            let ctx = &threads.store.data.thread(key).map_err(http_error)?.context;
            if session != format!("{}/{}", ctx.session_host, ctx.session_id) {
                return Err((
                    StatusCode::CONFLICT,
                    "thread belongs to a different feature session".into(),
                ));
            }
        }
        if request.uri().path() == crate::a2a::pairs::RPC_PATH {
            let bearer = request
                .headers_mut()
                .remove(crate::a2a::pairs::PEER_AUTH)
                .ok_or_else(|| (StatusCode::UNAUTHORIZED, "missing pair credential".into()))?;
            request.headers_mut().insert(header::AUTHORIZATION, bearer);
        }
        return Ok(next.run(request).await);
    }
    let (child, resolved) = orb
        .route(execution, target.session.is_none().then_some(id))
        .await?;
    let session = target
        .session
        .or(resolved)
        .expect("resolved session address");
    let path = request.uri().path();
    let reading = path == "/status";
    let mut forward = orb
        .hosts
        .request(&orb.config, child, request.method().clone(), path)
        .query(&[("thread", key), ("session", &session)]);
    if reading && target.command_menu {
        forward = forward.query(&[("command_menu", true)]);
    }
    if path == crate::a2a::pairs::RPC_PATH {
        for name in [crate::a2a::pairs::PEER_AUTH, "a2a-version"] {
            if let Some(value) = request.headers().get(name) {
                forward = forward.header(name, value);
            }
        }
    }
    let status_rpc = path == crate::a2a::status_remote::RPC_PATH;
    if status_rpc || path == crate::a2a::test_requests::RPC {
        if let Some(version) = request.headers().get("a2a-version") {
            forward = forward.header("a2a-version", version);
        }
        if status_rpc {
            forward = forward.timeout(crate::a2a::status_remote::STREAM_LEASE);
        }
    }
    if path == "/checkout" {
        forward = forward.timeout(Duration::from_secs(300));
    }
    if path == crate::provider::commands::PATH {
        forward = forward.timeout(crate::provider::commands::TIMEOUT + Duration::from_secs(5));
        if request.method() == Method::GET {
            for value in request.headers().get_all(header::CACHE_CONTROL) {
                forward = forward.header(header::CACHE_CONTROL, value);
            }
        }
    }
    if request.method() == Method::POST {
        let bytes = to_bytes(request.into_body(), BODY_LIMIT)
            .await
            .map_err(|_| {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body too large".into(),
                )
            })?;
        forward = forward
            .header(header::CONTENT_TYPE, "application/json")
            .body(bytes);
    }
    if status_rpc {
        // Keep the task stream live through intermediate hosts. Buffering the
        // entire response here would hide all activity until the turn exits.
        let response = tokio::time::timeout(Duration::from_secs(5), forward.send())
            .await
            .map_err(|_| unavailable(execution))?
            .map_err(|_| unavailable(execution))?;
        let status = response.status();
        let headers = response.headers().get(header::CONTENT_TYPE).cloned();
        let stream = futures_util::stream::try_unfold(response, |mut resp| async {
            Ok::<_, reqwest::Error>(resp.chunk().await?.map(|bytes| (bytes, resp)))
        });
        let mut reply = (status, Body::from_stream(stream)).into_response();
        if let Some(content_type) = headers {
            reply
                .headers_mut()
                .insert(header::CONTENT_TYPE, content_type);
        }
        return Ok(reply);
    }
    let _observation = if reading {
        Some(orb.hosts.observing[&child.host].lock().await)
    } else {
        None
    };
    let (status, bytes) = exchange(forward, execution).await?;
    if reading {
        #[derive(Deserialize)]
        struct Snapshot {
            summary: ThreadSummary,
        }
        let Snapshot { summary } = serde_json::from_slice(&bytes)
            .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid thread snapshot".into()))?;
        if summary.execution_host != execution
            || summary.thread_id != id
            || format!("{}/{}", summary.session_host, summary.session_id) != session
        {
            return Err((
                StatusCode::BAD_GATEWAY,
                "execution orb returned a different thread".into(),
            ));
        }
        orb.hosts.remember(&orb.config, child, summary)?;
    }
    Ok((
        status,
        [(header::CONTENT_TYPE, "application/json")],
        Body::from(bytes),
    )
        .into_response())
}
