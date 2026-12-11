//! The lowest common host in the dashboard tree owns a pair. It can reach both
//! endpoints through the existing parent-to-child tunnels, including siblings.
//! Only a receipt from the receiving A2A endpoint removes the sender's message.
use super::client::send_rpc;
use crate::{
    api,
    config::address_parts,
    hosts::{self, ChildLink},
    model::{Message, PairGrant},
    runtime::Runtime,
    server::{HttpError, http_error},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, Method, StatusCode},
};
use futures_util::{StreamExt, future::join_all, stream::FuturesUnordered};
use reqwest::RequestBuilder;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::{MissedTickBehavior, interval};
use uuid::Uuid;

pub const RPC_PATH: &str = "/pairs/a2a";
pub const PEER_AUTH: &str = "x-orbmux-peer-authorization";
pub const ENDPOINT_PATH: &str = "/pairs/endpoint";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub first: String,
    pub second: String,
    pub paired: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ManagedPair {
    // Lexical order gives changes made from either dashboard row the same identity.
    members: [String; 2],
    revision: u64,
    tokens: Option<[Uuid; 2]>,
    // Retain the last revision after both endpoints acknowledge a revocation.
    settled: bool,
}

impl ManagedPair {
    pub(super) fn active_members(&self) -> Option<(&[String; 2], u64)> {
        self.tokens.as_ref().map(|_| (&self.members, self.revision))
    }

    fn grant(&self, side: usize) -> PairGrant {
        PairGrant {
            revision: self.revision,
            token: self.tokens.map(|tokens| tokens[side]),
        }
    }
}

#[derive(Deserialize)]
pub struct Selection {
    thread: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    peer: String,
    grant: PairGrant,
    receipt: Option<String>,
}

impl Runtime {
    fn pair_mailbox(&self, key: &str, exchange: &Exchange) -> Result<Option<Message>> {
        address_parts(&exchange.peer)?;
        ensure!(key != exchange.peer, "a pair needs two different threads");
        let mut threads = self.lock();
        let store = &mut threads.store;
        let thread = store.data.thread(key)?;
        let current = thread.pair_grants.get(&exchange.peer);
        let install = current != Some(&exchange.grant);
        ensure!(
            !install || current.is_none_or(|g| g.revision < exchange.grant.revision),
            "this pairing was changed by a newer request"
        );
        let pending = |msg: &Message| {
            msg.from == key
                && msg.to == exchange.peer
                && msg.pair_revision == Some(exchange.grant.revision)
        };
        let acknowledgment = exchange
            .receipt
            .as_deref()
            .and_then(|id| thread.outbox.iter().position(|m| m.id == id && pending(m)));
        if install || acknowledgment.is_some() {
            store.edit_thread(key, |s| {
                if install {
                    s.pair_grants.insert(exchange.peer.clone(), exchange.grant);
                    if exchange.grant.token.is_none() {
                        s.prune_teammate_status();
                    }
                }
                if let Some(index) = acknowledgment {
                    let msg = s.outbox.remove(index).expect("locked delivery");
                    s.event("peer_delivered", format!("{} [{}]", msg.to, msg.id));
                }
                Ok(())
            })?;
        }
        if exchange.grant.token.is_none() {
            return Ok(None);
        }
        Ok(store
            .data
            .thread(key)?
            .outbox
            .iter()
            .find(|m| pending(m))
            .cloned())
    }

    async fn pair_post(&self, key: &str, path: &str) -> Result<RequestBuilder, HttpError> {
        let (host, id) = address_parts(key).map_err(http_error)?;
        let (child, session) = self.route(host, Some(id)).await?;
        Ok(self
            .hosts
            .request(&self.config, child, Method::POST, path)
            .query(&[
                ("thread", key),
                ("session", session.as_deref().expect("resolved thread")),
            ]))
    }

    async fn exchange_pair(
        &self,
        pair: &ManagedPair,
        side: usize,
        receipt: Option<String>,
    ) -> Result<Option<Message>, HttpError> {
        let key = &pair.members[side];
        let exchange = Exchange {
            peer: pair.members[1 - side].clone(),
            grant: pair.grant(side),
            receipt,
        };
        if address_parts(key).map_err(http_error)?.0 == self.config.host() {
            return self.pair_mailbox(key, &exchange).map_err(http_error);
        }
        let request = self.pair_post(key, ENDPOINT_PATH).await?;
        api::json(request.json(&exchange))
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))
    }

    async fn relay(&self, pair: &ManagedPair, side: usize, msg: Message) -> Result<(), HttpError> {
        let to = &pair.members[1 - side];
        let token = pair.grant(1 - side).token.expect("active pair");
        if msg.from != pair.members[side]
            || msg.to != *to
            || msg.pair_revision != Some(pair.revision)
        {
            return Err((
                StatusCode::BAD_GATEWAY,
                "sending orb returned a different pair or revision".into(),
            ));
        }
        let request = if address_parts(to).map_err(http_error)?.0 == self.config.host() {
            self.hosts
                .client
                .post(format!("http://{}/a2a", self.config.listen))
                .bearer_auth(token)
        } else {
            self.pair_post(to, RPC_PATH)
                .await?
                .header(PEER_AUTH, format!("Bearer {token}"))
        };
        send_rpc(request, &msg)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        self.exchange_pair(pair, side, Some(msg.id)).await?;
        Ok(())
    }

    async fn sync_pair(&self, pair: &ManagedPair, deliver: bool) -> Result<(), HttpError> {
        let (first, second) = tokio::join!(
            self.exchange_pair(pair, 0, None),
            self.exchange_pair(pair, 1, None)
        );
        let messages = [first?, second?];
        if !pair.settled {
            let mut threads = self.lock();
            let store = &mut threads.store;
            if let Some(i) = store.data.managed_pairs.iter().position(|p| {
                p.members == pair.members && p.revision == pair.revision && !p.settled
            }) {
                store
                    .edit(|c| {
                        c.managed_pairs[i].settled = true;
                        Ok(())
                    })
                    .map_err(http_error)?;
            }
        }
        if deliver && pair.tokens.is_some() {
            let sends = messages
                .into_iter()
                .enumerate()
                .filter_map(|(side, msg)| msg.map(|msg| self.relay(pair, side, msg)));
            for result in join_all(sends).await {
                result?;
            }
        }
        Ok(())
    }

    async fn member_branch(&self, key: &str) -> Result<Option<&ChildLink>, HttpError> {
        let (host, id) = address_parts(key).map_err(http_error)?;
        if host == self.config.host() {
            self.lock().store.data.thread(key).map_err(http_error)?;
            return Ok(None);
        }
        Ok(Some(self.route(host, Some(id)).await?.0))
    }

    pub async fn relay_pairs(&self) {
        let mut tick = interval(Duration::from_millis(350));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut active = HashSet::new();
        let mut syncs = FuturesUnordered::new();
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    for pair in &self.lock().store.data.managed_pairs {
                        if (pair.tokens.is_some() || !pair.settled) && active.insert(pair.members.clone()) {
                            let pair = pair.clone();
                            syncs.push(async move {
                                // Both outboxes and pending membership changes remain durable on failure.
                                let _ = self.sync_pair(&pair, true).await;
                                pair.members
                            });
                        }
                    }
                }
                Some(members) = syncs.next(), if !syncs.is_empty() => { active.remove(&members); }
            }
        }
    }
}

pub async fn endpoint(
    State(host): State<Arc<Runtime>>,
    Query(target): Query<Selection>,
    Json(exchange): Json<Exchange>,
) -> Result<Json<Option<Message>>, HttpError> {
    host.pair_mailbox(&target.thread, &exchange)
        .map(Json)
        .map_err(http_error)
}

pub async fn members(
    State(host): State<Arc<Runtime>>,
    Query(target): Query<Selection>,
) -> Result<Json<Vec<String>>, HttpError> {
    Ok(Json(
        host.lock()
            .store
            .data
            .thread(&target.thread)
            .map_err(http_error)?
            .peers(),
    ))
}

pub async fn change(
    State(host): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Result<StatusCode, HttpError> {
    hosts::operator(&host.config, &headers)?;
    address_parts(&change.first).map_err(http_error)?;
    address_parts(&change.second).map_err(http_error)?;
    if change.first == change.second {
        return Err((
            StatusCode::BAD_REQUEST,
            "a pair needs two different threads".into(),
        ));
    }
    let mut members = [change.first.clone(), change.second.clone()];
    members.sort();
    let known = host
        .lock()
        .store
        .data
        .managed_pairs
        .iter()
        .any(|p| p.members == members);
    if !known {
        let (a, b) = tokio::join!(
            host.member_branch(&members[0]),
            host.member_branch(&members[1])
        );
        if let (Some(a), Some(b)) = (a?, b?)
            && a.host == b.host
        {
            let response = host
                .hosts
                .request(&host.config, a, Method::POST, "/pairs")
                .json(&change)
                .send()
                .await
                .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
            let status = response.status();
            if !status.is_success() {
                return Err((status, response.text().await.unwrap_or_default()));
            }
            return Ok(StatusCode::NO_CONTENT);
        }
    }
    let pair = {
        let mut threads = host.lock();
        let store = &mut threads.store;
        let old = store
            .data
            .managed_pairs
            .iter()
            .position(|p| p.members == members);
        if let Some(i) = old
            && store.data.managed_pairs[i].tokens.is_some() == change.paired
        {
            store.data.managed_pairs[i].clone()
        } else {
            store
                .edit(|catalog| {
                    let revision = old
                        .map_or(0, |i| catalog.managed_pairs[i].revision)
                        .checked_add(1)
                        .context("pair revision exhausted")?;
                    let pair = ManagedPair {
                        members,
                        revision,
                        settled: false,
                        tokens: change.paired.then(|| [Uuid::new_v4(), Uuid::new_v4()]),
                    };
                    if let Some(i) = old {
                        catalog.managed_pairs[i] = pair.clone();
                    } else {
                        catalog.managed_pairs.push(pair.clone());
                    }
                    Ok(pair)
                })
                .map_err(http_error)?
        }
    };
    host.sync_pair(&pair, false)
        .await
        .map_err(|(status, reason)| {
            (
                status,
                format!("Pair change saved. Waiting for both orbs ({reason})"),
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}
