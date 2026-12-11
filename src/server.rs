use crate::{
    a2a::{pairs, status_remote, test_requests, transport},
    catalog::{ParkDraft, Session, SessionName},
    config::Config,
    hosts::{self, Placement},
    model::{Control, State as ThreadState, ThreadSummary},
    provider::{Decision, OperatorReply, RequestReply, commands},
    runtime::{Runtime, storage_error},
    sessions::{archive, delete},
    worktrees::{
        feature::{Binding, CheckoutCommand, saved_checkout},
        git::{self, Checkout},
    },
};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::oneshot;

pub(crate) type HttpError = (StatusCode, String);

pub fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?)
}

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

pub(crate) fn authenticate(headers: &HeaderMap, token: &str) -> std::result::Result<(), HttpError> {
    if bearer_token(headers) == Some(token) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "invalid bearer token".into()))
    }
}

pub(crate) fn http_error(error: anyhow::Error) -> HttpError {
    if storage_error(&error) {
        eprintln!("saving thread: {error:#}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save the thread".into(),
        )
    } else {
        (StatusCode::BAD_REQUEST, error.to_string())
    }
}

#[derive(Deserialize)]
struct Selection {
    thread: Option<String>,
}

#[derive(Deserialize)]
struct StatusQuery {
    thread: Option<String>,
    #[serde(default)]
    command_menu: bool,
}

#[derive(Serialize)]
struct ThreadView {
    #[serde(flatten)]
    thread: ThreadState,
    peers: Vec<String>,
    summary: ThreadSummary,
    default_provider: crate::model::Provider,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_menu: Option<commands::Menu>,
    status_label: &'static str,
    #[serde(flatten)]
    location: CheckoutContext,
}

#[derive(Serialize)]
pub(crate) struct CheckoutContext {
    checkout: Option<Checkout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkout_error: Option<String>,
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, HttpError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub(crate) async fn checkout_context(
    directory: PathBuf,
    root: Option<PathBuf>,
) -> Result<CheckoutContext, HttpError> {
    let location = blocking(move || match root {
        Some(root) => saved_checkout(&directory, &root).map(Some),
        None => git::discover(&directory),
    })
    .await?;
    let (checkout, checkout_error) = match location {
        Ok(checkout) => (checkout, None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    Ok(CheckoutContext {
        checkout,
        checkout_error,
    })
}

async fn status(
    State(host): State<Arc<Runtime>>,
    Query(selection): Query<StatusQuery>,
) -> std::result::Result<Json<ThreadView>, HttpError> {
    let key = selection.thread.as_ref().unwrap_or(&host.config.thread);
    let (mut thread, root) = {
        let threads = host.lock();
        let catalog = &threads.store.data;
        (
            catalog.thread(key).map_err(http_error)?.clone(),
            catalog.checkout_root(key).cloned(),
        )
    };
    let summary = thread.summary();
    let peers = thread.peers();
    thread.pair_grants.clear(); // Credentials stay in the execution orb's private store.
    thread.clear_replay_journal();
    let status_label = summary.status.label();
    let location = checkout_context(thread.context.directory.clone(), root).await?;
    let command_menu = if selection.command_menu && location.checkout_error.is_none() {
        host.command_cache
            .codex_snapshot(&commands::CommandContext::new(
                &thread,
                host.config.provider,
            ))
    } else {
        None
    };
    Ok(Json(ThreadView {
        thread,
        peers,
        summary,
        default_provider: host.config.provider,
        command_menu,
        status_label,
        location,
    }))
}

async fn control(
    State(host): State<Arc<Runtime>>,
    Query(selection): Query<Selection>,
    Json(mut action): Json<Control>,
) -> std::result::Result<StatusCode, HttpError> {
    let key = selection.thread.as_ref().unwrap_or(&host.config.thread);
    if let Control::ConfigureProvider { settings } = &mut action {
        *settings = host
            .config
            .thread_provider(std::mem::take(settings))
            .map_err(http_error)?;
    }
    let stop = host.lock().control(key, action).map_err(http_error)?;
    if let Some(stop) = stop {
        stop.closed().await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn commands(
    State(host): State<Arc<Runtime>>,
    Query(selection): Query<Selection>,
    headers: HeaderMap,
) -> Result<Json<commands::Menu>, HttpError> {
    let key = selection.thread.as_ref().unwrap_or(&host.config.thread);
    let refresh = headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim().eq_ignore_ascii_case("no-cache"));
    host.list_commands(key, refresh)
        .await
        .map(Json)
        .map_err(http_error)
}

async fn invoke_command(
    State(host): State<Arc<Runtime>>,
    Query(selection): Query<Selection>,
    Json(invocation): Json<commands::Invocation>,
) -> Result<Json<String>, HttpError> {
    let key = selection.thread.as_ref().unwrap_or(&host.config.thread);
    host.invoke_command(key, invocation)
        .await
        .map(Json)
        .map_err(http_error)
}

async fn respond(
    State(host): State<Arc<Runtime>>,
    Query(selection): Query<Selection>,
    Json(reply): Json<RequestReply>,
) -> std::result::Result<StatusCode, HttpError> {
    let key = selection.thread.as_ref().unwrap_or(&host.config.thread);
    let closed = || {
        (
            StatusCode::CONFLICT,
            "this provider turn is no longer active".into(),
        )
    };
    let replies = {
        let mut threads = host.lock();
        let thread = threads.store.data.thread(key).map_err(http_error)?;
        let turn = thread
            .turns
            .last()
            .filter(|t| t.id == reply.turn_id)
            .ok_or_else(closed)?;
        if !turn.has_open_request(&reply.id) {
            if thread.active.is_none()
                && thread.reported_question().is_some_and(|q| q.id == reply.id)
                && let Decision::Answer { text } = reply.decision
            {
                // Validate and consume the reported question under the same store lock.
                threads
                    .control(key, Control::Say { text })
                    .map_err(http_error)?;
                return Ok(StatusCode::NO_CONTENT);
            }
            return Err((StatusCode::CONFLICT, "no open request with this ID".into()));
        }
        threads.replies(key, &reply.turn_id).ok_or_else(closed)?
    };
    let (ack, saved) = oneshot::channel();
    replies
        .send(OperatorReply { reply, ack })
        .await
        .map_err(|_| closed())?;
    saved
        .await
        .map_err(|_| closed())?
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> std::result::Result<Json<Vec<ThreadSummary>>, HttpError> {
    authenticate(&headers, &host.config.control_token)?;
    Ok(Json(
        host.host_panels(hosts::DISCOVERY_TIME)
            .await?
            .into_iter()
            .flat_map(|p| p.threads)
            .collect(),
    ))
}

async fn park(
    State(host): State<Arc<Runtime>>,
    Query(mut placement): Query<Placement>,
    headers: HeaderMap,
    Json(draft): Json<ParkDraft>,
) -> std::result::Result<Json<ThreadSummary>, HttpError> {
    placement.validate(&host.config, &headers)?;
    if let Some(target) = &placement.host
        && target != host.config.host()
    {
        if placement.empty_thread_id.is_none() {
            placement.request_id.get_or_insert_with(uuid::Uuid::new_v4);
        }
        return host.place_remote(target, &placement, draft).await;
    }
    let existing = host
        .lock()
        .store
        .data
        .placed(placement.request_id.or(placement.empty_thread_id), &draft)
        .map_err(http_error)?;
    let row = if let Some(row) = existing {
        row
    } else {
        let shared = host
            .lock()
            .store
            .data
            .session(&draft.session)
            .ok()
            .and_then(|s| s.checkouts.get(host.config.host()).cloned());
        let execution = host.clone();
        blocking(move || {
            let candidate =
                Binding::for_draft(&execution.config.workspace, &draft, shared.as_deref())
                    .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
            execution
                .lock()
                .store
                .edit(|catalog| {
                    catalog.park_request(&execution.config, draft, candidate, &placement)
                })
                .map_err(http_error)
        })
        .await??
    };
    host.seed_teammate_status(&row).await;
    Ok(Json(row))
}

async fn checkout(
    State(host): State<Arc<Runtime>>,
    Query(selection): Query<Selection>,
    Json(command): Json<CheckoutCommand>,
) -> Result<Json<serde_json::Value>, HttpError> {
    let key = selection.thread.as_ref().unwrap_or(&host.config.thread);
    let (directory, root) = {
        let threads = host.lock();
        let catalog = &threads.store.data;
        (
            catalog
                .thread(key)
                .map_err(http_error)?
                .context
                .directory
                .clone(),
            catalog.checkout_root(key).cloned(),
        )
    };
    blocking(move || {
        match root {
            Some(root) => saved_checkout(&directory, &root)?,
            None => git::reuse(&directory)?,
        };
        command.run(&directory)
    })
    .await?
    .map(Json)
    .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))
}

async fn list_sessions(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> std::result::Result<Json<Vec<Session>>, HttpError> {
    authenticate(&headers, &host.config.control_token)?;
    if !host.lock().store.data.pending_tmux_imports.is_empty() {
        host.host_panels(hosts::DISCOVERY_TIME).await?;
    }
    let mut sessions: Vec<_> = host.lock().store.data.sessions().cloned().collect();
    host.hosts.apply_archive_flags(&mut sessions)?;
    Ok(Json(sessions))
}

#[derive(Deserialize)]
struct SessionKey {
    session: String,
}

async fn lookup_session(
    State(host): State<Arc<Runtime>>,
    Query(key): Query<SessionKey>,
    headers: HeaderMap,
) -> std::result::Result<Json<Session>, HttpError> {
    authenticate(&headers, &host.config.control_token)?;
    let mut session = host
        .lock()
        .store
        .data
        .session(&key.session)
        .map_err(http_error)?
        .clone();
    host.hosts
        .apply_archive_flags(std::slice::from_mut(&mut session))?;
    Ok(Json(session))
}

async fn create_session(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(session): Json<SessionName>,
) -> std::result::Result<Json<Session>, HttpError> {
    authenticate(&headers, &host.config.control_token)?;
    let session = host
        .lock()
        .store
        .edit(|catalog| catalog.create_session(session))
        .map_err(http_error)?;
    Ok(Json(session))
}

async fn rename_session(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(rename): Json<SessionName>,
) -> std::result::Result<StatusCode, HttpError> {
    authenticate(&headers, &host.config.control_token)?;
    host.lock()
        .store
        .edit(|catalog| catalog.rename_session(&rename.session, &rename.name))
        .map_err(http_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn serve(config: Config) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .context("listening for orb traffic")?;
    let client = http_client()?;
    let host = Arc::new(Runtime::open(config)?);
    eprintln!(
        "{} listening on {} (pid {})",
        host.config.thread,
        host.config.listen,
        std::process::id()
    );
    let app = Router::new()
        .route("/status", get(status))
        .route(commands::PATH, get(commands).post(invoke_command))
        .route("/control", post(control))
        .route("/control/respond", post(respond))
        .route("/checkout", post(checkout))
        .route("/pairs/members", get(pairs::members))
        .route(pairs::ENDPOINT_PATH, post(pairs::endpoint))
        .route(pairs::RPC_PATH, post(transport::rpc))
        .route(test_requests::MAILBOX, post(test_requests::mailbox))
        .route(test_requests::RPC, post(transport::test_rpc))
        .route(status_remote::RPC_PATH, post(transport::status_rpc))
        .route(
            status_remote::REPORT_PATH,
            post(status_remote::report_endpoint),
        )
        .route(
            status_remote::RETIRE_PATH,
            post(status_remote::retire_endpoint),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            host.clone(),
            hosts::route_thread,
        ))
        .route("/threads", get(list).post(park))
        .route("/pairs", post(pairs::change))
        .route("/hosts", get(hosts::panels))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/lookup", get(lookup_session))
        .route("/sessions/rename", post(rename_session))
        .route(archive::PATH, post(archive::apply))
        .route("/sessions/delete", post(delete::endpoint))
        .route(delete::PATH, post(delete::endpoint))
        .route(delete::STEP_PATH, post(delete::members))
        .merge(transport::routes())
        .nest(
            "/plugins/review/v1",
            crate::plugins::review::routes(host.clone()),
        )
        .layer(DefaultBodyLimit::max(hosts::BODY_LIMIT))
        .with_state(host.clone());
    tokio::select! {
        served = axum::serve(listener, app).into_future() => served?,
        result = host.clone().run_turns() => result?,
        () = host.poll_hosts(), if !host.config.children.is_empty() => anyhow::bail!("host discovery stopped"),
        () = host.deliver(client) => anyhow::bail!("peer delivery stopped"),
        () = async {
            if let Some(peer) = &host.config.peer {
                status_remote::watch_configured(&host, peer).await;
            }
        }, if host.config.peer.is_some() => anyhow::bail!("configured teammate status stopped"),
        () = host.run_teammate_status() => anyhow::bail!("teammate status stopped"),
        () = host.relay_pairs() => anyhow::bail!("pair delivery stopped"),
    }
    Ok(())
}
