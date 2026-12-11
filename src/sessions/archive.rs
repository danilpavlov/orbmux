//! Archiving changes one durable record on the session owner. Membership and
//! provider turns continue to be reported through the ordinary host panels.
use crate::{
    catalog::{Session, SessionName},
    config::address_parts,
    hosts::{DISCOVERY_TIME, HostPanel, operator},
    runtime::Runtime,
    server::{HttpError, http_error},
    store::Store,
};
use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

pub const PATH: &str = "/sessions/archive";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub session: String,
    pub archived: bool,
}

/// Direct placement on an execution orb can predate registration on the owner.
/// Adopt those session keys once, preserving any owner name or archive decision.
pub fn reconcile_members(
    store: &mut Store,
    owner: &str,
    descendants: &[HostPanel],
) -> anyhow::Result<()> {
    let members = || descendants.iter().flat_map(|panel| &panel.threads);
    let mut missing = BTreeMap::new();
    for row in members().filter(|r| r.session_host == owner) {
        let key = format!("{owner}/{}", row.session_id);
        if store.data.session(&key).is_err() && store.data.allow_placement(&key).is_ok() {
            missing.entry(key).or_insert(&row.session_name);
        }
    }
    // A session with no local members can still own work on an offline descendant.
    let finish_import =
        !store.data.pending_tmux_imports.is_empty() && descendants.iter().all(|p| p.info.online);
    if missing.is_empty() && !finish_import {
        return Ok(());
    }
    store.edit(|catalog| {
        for (session, name) in missing {
            catalog.create_session(SessionName {
                session,
                name: name.clone(),
            })?;
        }
        if finish_import {
            catalog.archive_empty_tmux_imports(owner, members());
        }
        Ok(())
    })
}

pub async fn apply(
    State(orb): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Result<Json<Session>, HttpError> {
    operator(&orb.config, &headers)?;
    let (owner, _) = address_parts(&change.session).map_err(http_error)?;
    if owner != orb.config.host() {
        return orb.forward_archive(owner, &change).await.map(Json);
    }
    if orb.lock().store.data.session(&change.session).is_err() {
        orb.host_panels(DISCOVERY_TIME).await?;
    }
    let mut threads = orb.lock();
    let store = &mut threads.store;
    let current = store.data.session(&change.session).map_err(http_error)?;
    if current.archived == change.archived
        && !store.data.pending_tmux_imports.contains(&change.session)
    {
        return Ok(Json(current.clone()));
    }
    store
        .edit(|catalog| catalog.set_archived(&change.session, change.archived))
        .map(Json)
        .map_err(http_error)
}
