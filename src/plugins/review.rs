//! Reviewer operations are local to the execution orb that owns the submissions.
use crate::{
    catalog::Catalog,
    model::{
        State as ThreadState, ThreadSummary, TurnRecord, check_text,
        lifecycle::Status,
        now,
        review::{Finding, FindingReport, check_review_name},
    },
    runtime::Runtime,
    server::{CheckoutContext, HttpError, bearer_token, checkout_context, http_error},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

pub fn routes(host: Arc<Runtime>) -> Router<Arc<Runtime>> {
    Router::new()
        .route("/results", get(list))
        .route("/results/:id", get(read))
        .route("/results/:id/findings", post(attach))
        .route_layer(middleware::from_fn_with_state(host, authenticate_reviewer))
}

#[derive(Clone)]
struct Reviewer(String);

async fn authenticate_reviewer(
    State(host): State<Arc<Runtime>>,
    mut request: Request,
    next: Next,
) -> Result<Response, HttpError> {
    let reviewer = bearer_token(request.headers())
        .and_then(|supplied| {
            host.config
                .reviewers
                .iter()
                .find_map(|(name, token)| (token == supplied).then(|| Reviewer(name.clone())))
        })
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "invalid reviewer token".into()))?;
    request.extensions_mut().insert(reviewer);
    Ok(next.run(request).await)
}

#[derive(Serialize)]
struct ResultSummary {
    session_host: String,
    session_id: String,
    execution_host: String,
    thread_id: String,
    turn_id: String,
    result_id: Uuid,
    current: bool,
    thread_status: Status,
}

impl ResultSummary {
    fn new(thread: &ThreadSummary, turn: &TurnRecord, result_id: Uuid) -> Self {
        Self {
            session_host: thread.session_host.clone(),
            session_id: thread.session_id.clone(),
            execution_host: thread.execution_host.clone(),
            thread_id: thread.thread_id.clone(),
            turn_id: turn.id.clone(),
            result_id,
            current: thread.result_id == Some(result_id),
            thread_status: thread.status,
        }
    }
}

#[derive(Deserialize)]
struct ListFilter {
    thread: Option<String>,
}

async fn list(
    State(host): State<Arc<Runtime>>,
    Query(filter): Query<ListFilter>,
) -> Json<Vec<ResultSummary>> {
    let threads = host.lock();
    let mut results = Vec::new();
    for thread in threads
        .store
        .data
        .threads
        .values()
        .filter(|t| filter.thread.as_ref().is_none_or(|key| key == &t.thread))
    {
        let summary = thread.summary();
        for turn in thread.turns.iter().rev() {
            results.extend(
                turn.submissions()
                    .rev()
                    .map(|(id, _)| ResultSummary::new(&summary, turn, id)),
            );
        }
    }
    Json(results)
}

#[derive(Deserialize)]
struct Target {
    thread: String,
}

/// The caller holds the store lock, so the indices also identify the submission in the copy being committed.
fn lookup<'a>(
    catalog: &'a Catalog,
    key: &str,
    id: Uuid,
) -> Result<(&'a ThreadState, usize, usize), HttpError> {
    let missing = || {
        (
            StatusCode::NOT_FOUND,
            format!("no submitted result {id} for thread {key}"),
        )
    };
    let thread = catalog.threads.get(key).ok_or_else(missing)?;
    for (turn_index, turn) in thread.turns.iter().enumerate().rev() {
        if let Some(version) = turn.submissions.iter().position(|s| s.id == id) {
            return Ok((thread, turn_index, version));
        }
    }
    Err(missing())
}

#[derive(Serialize)]
struct ResultDetail {
    #[serde(flatten)]
    summary: ResultSummary,
    text: String,
    findings: Vec<Finding>,
    directory: PathBuf,
    #[serde(flatten)]
    location: CheckoutContext,
}

async fn read(
    State(host): State<Arc<Runtime>>,
    Path(id): Path<Uuid>,
    Query(target): Query<Target>,
) -> Result<Json<ResultDetail>, HttpError> {
    let (summary, result, directory, root) = {
        let threads = host.lock();
        let catalog = &threads.store.data;
        let (thread, turn, version) = lookup(catalog, &target.thread, id)?;
        let turn = &thread.turns[turn];
        (
            ResultSummary::new(&thread.summary(), turn, id),
            turn.submissions[version].clone(),
            thread.context.directory.clone(),
            catalog.checkout_root(&target.thread).cloned(),
        )
    };
    let location = checkout_context(directory.clone(), root).await?;
    Ok(Json(ResultDetail {
        summary,
        text: result.text,
        findings: result.findings,
        directory,
        location,
    }))
}

async fn attach(
    State(host): State<Arc<Runtime>>,
    Extension(Reviewer(reviewer)): Extension<Reviewer>,
    Path(id): Path<Uuid>,
    Query(target): Query<Target>,
    Json(report): Json<FindingReport>,
) -> Result<(StatusCode, Json<Finding>), HttpError> {
    check_review_name(&report.name).map_err(http_error)?;
    check_text(&report.text).map_err(http_error)?;
    let mut threads = host.lock();
    let store = &mut threads.store;
    let (thread, turn, version) = lookup(&store.data, &target.thread, id)?;
    let findings = &thread.turns[turn].submissions[version].findings;
    if let Some(saved) = findings
        .iter()
        .find(|f| f.reviewer == reviewer && f.report.id == report.id)
    {
        if saved.report == report {
            return Ok((StatusCode::OK, Json(saved.clone())));
        }
        return Err((
            StatusCode::CONFLICT,
            "finding ID already has a different report".into(),
        ));
    }
    let finding = Finding {
        reviewer,
        attached_at: now(),
        report,
    };
    store
        .edit_thread(&target.thread, |thread| {
            thread.turns[turn].submissions[version]
                .findings
                .push(finding.clone());
            Ok(())
        })
        .map_err(http_error)?;
    Ok((StatusCode::CREATED, Json(finding)))
}
