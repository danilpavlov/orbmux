//! The owner consumes a one-use confirmation before dispatch. Its journal
//! survives a lost response or restart. Execution orbs commit their own receipt
//! with the exact member removals, so an unacknowledged step can be redelivered.
use crate::{
    config::address_parts,
    hosts::{self, ChildLink, DISCOVERY_TIME, HostPanel},
    runtime::Runtime,
    server::{HttpError, http_error},
};
use anyhow::{Result, ensure};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

// Older owners can close a tmux session on confirmation. Send new requests only
// to the endpoint whose deletion ends at the Orbmux catalog.
pub const PATH: &str = "/sessions/delete/v2";
pub const STEP_PATH: &str = "/sessions/delete/members";

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Decision {
    Preview,
    Confirm { confirmation: Uuid },
    Cancel { confirmation: Uuid },
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub session: String,
    #[serde(flatten)]
    pub decision: Decision,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    session: String,
    name: String,
    // Include empty participants: a direct placement can race discovery even on
    // a host that previously reported zero members.
    members: BTreeMap<String, Vec<String>>,
    acknowledged: BTreeSet<String>,
    #[serde(alias = "native_done")]
    complete: bool,
    confirmations: BTreeSet<Uuid>,
}

pub type Prompts = BTreeMap<String, (Uuid, Journal)>;

#[derive(Serialize, Deserialize)]
pub struct Progress {
    pub session: String,
    pub name: String,
    pub members: BTreeMap<String, Vec<String>>,
    pub acknowledged: BTreeSet<String>,
    pub pending_hosts: Vec<String>,
    pub complete: bool,
    pub confirmation: Option<Uuid>,
    pub error: Option<String>,
    pub impact: String,
}

#[derive(Serialize)]
pub struct DeleteReply {
    #[serde(flatten)]
    progress: Progress,
    native_done: bool,
}

/// Keep the original API and CLI completion field alongside `complete`.
pub async fn endpoint(
    State(orb): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Result<Json<DeleteReply>, HttpError> {
    let progress = apply(orb, headers, req).await?;
    Ok(Json(DeleteReply {
        native_done: progress.complete,
        progress,
    }))
}

impl Journal {
    fn pending_hosts(&self) -> Vec<String> {
        self.members
            .keys()
            .filter(|h| !self.acknowledged.contains(*h))
            .cloned()
            .collect()
    }

    fn progress(&self, confirmation: Option<Uuid>, error: Option<String>) -> Progress {
        Progress {
            session: self.session.clone(),
            name: self.name.clone(),
            members: self.members.clone(),
            pending_hosts: self.pending_hosts(),
            acknowledged: self.acknowledged.clone(),
            complete: self.complete,
            confirmation,
            error,
            impact: "Remove the session from the Orbmux catalog.".into(),
        }
    }
}

fn conflict(message: &str) -> HttpError {
    (StatusCode::CONFLICT, message.into())
}

fn reported(panel: &HostPanel, owner: &str, id: &str) -> Vec<String> {
    let mut ids: Vec<_> = panel
        .threads
        .iter()
        .filter(|row| row.session_host == owner && row.session_id == id)
        .map(|row| format!("{}/{}", row.execution_host, row.thread_id))
        .collect();
    ids.sort();
    ids
}

async fn snapshot(
    orb: &Runtime,
    session: &str,
    previous: Option<&Journal>,
) -> Result<Journal, HttpError> {
    let (owner, id) = address_parts(session).map_err(http_error)?;
    let panels = orb.host_panels(DISCOVERY_TIME).await?;
    let name = orb
        .lock()
        .store
        .data
        .session(session)
        .map_err(http_error)?
        .session_name
        .clone();
    let mut members = previous.map(|j| j.members.clone()).unwrap_or_default();
    for panel in panels {
        let host = &panel.info.host;
        if previous.is_some_and(|j| j.acknowledged.contains(host)) {
            continue;
        }
        if !panel.info.online && panel.info.last_contact.is_none() && !members.contains_key(host) {
            return Err(conflict(&format!(
                "waiting for initial membership from {host}"
            )));
        }
        // An execution reply can be lost after the members were removed. Retain
        // their confirmed IDs for receipt matching on the next delivery.
        let ids = members.entry(host.clone()).or_default();
        ids.extend(reported(&panel, owner, id));
        ids.sort();
        ids.dedup();
    }
    Ok(Journal {
        session: session.into(),
        name,
        members,
        acknowledged: previous.map(|j| j.acknowledged.clone()).unwrap_or_default(),
        complete: false,
        confirmations: previous
            .map(|j| j.confirmations.clone())
            .unwrap_or_default(),
    })
}

async fn forward<'a, T: Serialize, R: DeserializeOwned>(
    orb: &'a Runtime,
    target: &str,
    path: &str,
    body: &T,
) -> Result<(&'a ChildLink, R), HttpError> {
    let (child, _) = orb.route(target, None).await?;
    let request = orb
        .hosts
        .request(&orb.config, child, Method::POST, path)
        .json(body)
        .timeout(Duration::from_secs(60));
    let (_, bytes) = hosts::exchange(request, target).await?;
    let reply = serde_json::from_slice(&bytes)
        .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid deletion reply".into()))?;
    Ok((child, reply))
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    session: String,
    host: String,
    threads: Vec<String>,
}

async fn update_cache(
    orb: &Runtime,
    child: &ChildLink,
    session: &str,
    acknowledged: impl Fn(&str) -> bool,
    progress: Option<&Progress>,
) -> Result<(), HttpError> {
    let (owner, id) = address_parts(session).map_err(http_error)?;
    orb.hosts
        .record_observation(&orb.config, child, |branch| {
            for panel in branch {
                if acknowledged(&panel.info.host) {
                    panel.threads.retain(|t| {
                        if t.session_host == owner && t.session_id == id {
                            panel
                                .task_refs
                                .remove(&format!("{}/{}", t.execution_host, t.thread_id));
                            false
                        } else {
                            true
                        }
                    });
                }
                if panel.info.host == owner
                    && let Some(p) = progress
                {
                    if p.complete {
                        panel.sessions.retain(|s| s.session_id != id);
                    } else if let Some(record) =
                        panel.sessions.iter_mut().find(|s| s.session_id == id)
                    {
                        record.deletion_pending = Some(p.pending_hosts.clone());
                    }
                }
            }
            Ok(())
        })
        .await
}

async fn forward_step(orb: &Runtime, step: &Step) -> Result<Step, HttpError> {
    let (child, ack): (_, Step) = forward(orb, &step.host, STEP_PATH, step).await?;
    if &ack != step {
        return Err(conflict("unexpected execution receipt"));
    }
    update_cache(orb, child, &step.session, |host| host == step.host, None).await?;
    Ok(ack)
}

pub async fn members(
    State(orb): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(step): Json<Step>,
) -> Result<Json<Step>, HttpError> {
    // Only a configured parent may relay a confirmed owner's execution step.
    let (owner, _) = address_parts(&step.session).map_err(http_error)?;
    hosts::operator(&orb.config, &headers)?;
    if !hosts::from_parent(&headers)
        || !orb
            .config
            .parent
            .as_ref()
            .is_some_and(|p| p.path.iter().any(|a| a == owner))
    {
        return Err((
            StatusCode::FORBIDDEN,
            "deletion step requires the owner's parent link".into(),
        ));
    }
    if step.host != orb.config.host() {
        return forward_step(&orb, &step).await.map(Json);
    }
    orb.delete_members(&step.session, &step.threads)
        .await
        .map_err(http_error)?;
    Ok(Json(step))
}

async fn execute(orb: &Runtime, mut journal: Journal) -> Result<Progress, HttpError> {
    let owner = orb.config.host();
    let mut hosts: Vec<_> = journal.members.keys().cloned().collect();
    hosts.sort_by_key(|h| h != owner);
    let mut errors = Vec::new();
    for host in hosts {
        if journal.acknowledged.contains(&host) {
            continue;
        }
        let ids = &journal.members[&host];
        let result = if host == owner {
            orb.delete_members(&journal.session, ids)
                .await
                .map_err(http_error)
        } else {
            let step = Step {
                session: journal.session.clone(),
                host: host.clone(),
                threads: ids.clone(),
            };
            forward_step(orb, &step).await.map(|_| ())
        };
        if let Err((_, message)) = result {
            errors.push(format!("{host}: {message}"));
            continue;
        }
        journal.acknowledged.insert(host);
        save(orb, &journal)?;
    }
    if errors.is_empty() {
        journal.complete = true;
        save(orb, &journal)?;
    }
    let error = (!errors.is_empty()).then(|| errors.join(" · "));
    Ok(journal.progress(None, error))
}

fn save(orb: &Runtime, journal: &Journal) -> Result<(), HttpError> {
    orb.lock()
        .store
        .edit(|c| {
            let starting = c
                .deletions
                .get(&journal.session)
                .is_none_or(|saved| saved.confirmations != journal.confirmations);
            if starting {
                ensure!(
                    c.session(&journal.session)?.session_name == journal.name,
                    "session changed; review a fresh deletion snapshot"
                );
            }
            if journal.complete {
                c.remove_session(&journal.session);
            } else {
                c.mark_deleting(&journal.session, journal.pending_hosts())?;
            }
            c.deletions.insert(journal.session.clone(), journal.clone());
            Ok(())
        })
        .map_err(http_error)
}

async fn apply(orb: Arc<Runtime>, headers: HeaderMap, req: Request) -> Result<Progress, HttpError> {
    hosts::operator(&orb.config, &headers)?;
    let (owner, _) = address_parts(&req.session).map_err(http_error)?;
    if owner != orb.config.host() {
        let (child, progress): (_, Progress) = forward(&orb, owner, PATH, &req).await?;
        if progress.session != req.session {
            return Err(conflict("unexpected session in deletion reply"));
        }
        if progress.complete || !progress.acknowledged.is_empty() {
            update_cache(
                &orb,
                child,
                &req.session,
                |host| progress.acknowledged.contains(host),
                Some(&progress),
            )
            .await?;
        }
        return Ok(progress);
    }
    // Serialize attempts and invalidate every unused confirmation on owner restart.
    let mut prompts = orb.deletion_prompts.lock().await;
    let saved = orb.lock().store.data.deletions.get(&req.session).cloned();
    let progress = match req.decision {
        Decision::Preview => {
            if let Some(j) = &saved
                && j.complete
            {
                return Ok(j.progress(None, None));
            }
            let j = snapshot(&orb, &req.session, saved.as_ref()).await?;
            let token = Uuid::new_v4();
            let progress = j.progress(Some(token), None);
            prompts.insert(req.session, (token, j));
            progress
        }
        Decision::Cancel { confirmation } | Decision::Confirm { confirmation } => {
            let confirmed = matches!(req.decision, Decision::Confirm { .. });
            if confirmed
                && let Some(j) = &saved
                && j.confirmations.contains(&confirmation)
            {
                // A duplicate confirm is a status read. It never resumes pending work.
                return Ok(j.progress(None, None));
            }
            if prompts
                .get(&req.session)
                .is_none_or(|(token, _)| *token != confirmation)
            {
                return Err(conflict(
                    "confirmation expired; review a fresh deletion snapshot",
                ));
            }
            let (_, mut j) = prompts.remove(&req.session).expect("checked confirmation");
            if !confirmed {
                return Ok(j.progress(None, None));
            }
            // Offline participants can only act on an exact local membership match.
            // Validate against the latest live observations before the first removal.
            let latest = snapshot(&orb, &req.session, saved.as_ref()).await?;
            if latest != j {
                return Err(conflict(
                    "session changed; review a fresh deletion snapshot",
                ));
            }
            j.confirmations.insert(confirmation);
            save(&orb, &j)?;
            execute(&orb, j).await?
        }
    };
    Ok(progress)
}
