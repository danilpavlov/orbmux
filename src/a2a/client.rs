use super::transport::{CARD, Receipt, VERSION, text_part, version_supported};
use crate::{config::Peer, model::Message, runtime::Runtime};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use tokio::time::{MissedTickBehavior, interval, sleep};
use uuid::Uuid;

pub(super) async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T> {
    ensure!(
        response.status().is_success(),
        "peer returned HTTP {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= 128 * 1024 - bytes.len(),
            "oversized peer response"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) async fn discover(
    client: &Client,
    base: &Url,
    expected_name: &str,
) -> Result<Option<(Url, bool)>> {
    let response = client
        .get(base.join(CARD)?)
        .header("A2A-Version", VERSION)
        .send()
        .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let card: Value = read_json(response).await?;
    let interface = card["supportedInterfaces"]
        .as_array()
        .and_then(|interfaces| {
            interfaces.iter().find(|i| {
                i["protocolBinding"] == "JSONRPC"
                    && i["protocolVersion"].as_str().is_some_and(version_supported)
            })
        })
        .context("peer has no A2A 1.0 JSONRPC interface")?;
    let advertised = Url::parse(
        interface["url"]
            .as_str()
            .context("missing A2A interface URL")?,
    )?;
    ensure!(
        matches!(advertised.scheme(), "http" | "https") && advertised.host().is_some(),
        "invalid A2A HTTP interface"
    );
    // The configured loopback address is the local end of the SSH tunnel. An
    // advertised host or port can differ and must never receive the bearer token.
    let mut url = base.clone();
    url.set_path(advertised.path());
    url.set_query(advertised.query());
    let teammate_status = card["name"] == expected_name
        && card["capabilities"]["streaming"] == true
        && card["capabilities"]["extensions"]
            .as_array()
            .is_some_and(|extensions| {
                extensions
                    .iter()
                    .any(|extension| extension["uri"] == super::status_remote::EXTENSION)
            });
    Ok(Some((url, teammate_status)))
}

/// The outbox owns the message ID. Each network attempt has its own RPC ID.
async fn send(client: &Client, peer: &Peer, msg: &Message) -> Result<()> {
    ensure!(
        msg.to == peer.thread,
        "delivery is outside the configured pairing"
    );
    let base = Url::parse(&format!("http://{}", peer.address))?;
    let Some((url, _)) = discover(client, &base, &peer.thread).await? else {
        // Prototype receivers reject unknown fields and have no goal correlation.
        let mut legacy = serde_json::to_value(msg)?;
        let fields = legacy.as_object_mut().expect("message object");
        fields.remove("goals");
        fields.remove("kind");
        let response = client
            .post(base.join("/peer/messages")?)
            .bearer_auth(&peer.token)
            .json(&legacy)
            .send()
            .await?;
        let receipt: Receipt = read_json(response).await?;
        ensure!(
            receipt.id == Uuid::parse_str(&msg.id)? && receipt.recipient == msg.to,
            "peer returned a different receipt"
        );
        return Ok(());
    };
    send_rpc(client.post(url).bearer_auth(&peer.token), msg).await
}

pub(super) async fn send_rpc(request: RequestBuilder, msg: &Message) -> Result<()> {
    let rpc_id = Uuid::new_v4().to_string();
    let mut metadata = json!({"from":msg.from,"to":msg.to,"hops":msg.hops});
    if !msg.goals.is_empty() {
        metadata["goals"] = serde_json::to_value(msg.goals)?;
    }
    if let Some(kind) = msg.kind {
        metadata["kind"] = serde_json::to_value(kind)?;
    }
    if let Some(revision) = msg.pair_revision {
        metadata["pairRevision"] = revision.into();
    }
    let part = match &msg.test {
        Some(test) => json!({"data":test, "mediaType":super::test_requests::MEDIA_TYPE}),
        None => json!({"text":msg.text}),
    };
    let response = request
        .header("A2A-Version", VERSION)
        .json(&json!({
            "jsonrpc":"2.0","id":rpc_id,"method":"SendMessage",
            "params":{"message":{
                "messageId":msg.id, "contextId":msg.to, "role":"ROLE_USER",
                "parts":[part],
                "metadata":metadata
            },"configuration":{"returnImmediately":true}}
        }))
        .send()
        .await?;
    let reply: Value = read_json(response).await?;
    ensure!(
        reply["jsonrpc"] == "2.0" && reply["id"] == rpc_id,
        "mismatched A2A RPC response"
    );
    if let Some(error) = reply.get("error") {
        anyhow::bail!(
            "peer returned A2A error {}: {}",
            error["code"],
            error["message"]
        );
    }
    let result = &reply["result"];
    let receipt = &result["message"];
    let route = &receipt["metadata"];
    ensure!(
        result.as_object().is_some_and(|fields| fields.len() == 1)
            && receipt["role"] == "ROLE_AGENT"
            && receipt["messageId"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != msg.id)
            && receipt["parts"].as_array().is_some_and(
                |parts| !parts.is_empty() && parts.iter().all(|p| text_part(p).is_ok())
            )
            && receipt.get("taskId").is_none()
            && receipt["contextId"] == msg.to
            && route["receiptFor"] == msg.id
            && route["from"] == msg.to
            && route["to"] == msg.from,
        "peer returned a different A2A delivery receipt"
    );
    Ok(())
}

impl Runtime {
    async fn deliver_head(
        &self,
        client: &Client,
        peer: Option<&Peer>,
        key: String,
        msg: Message,
    ) -> String {
        let result = match peer {
            Some(peer) => send(client, peer, &msg).await,
            None => Err(anyhow::anyhow!(
                "no configured link for this thread pairing"
            )),
        };
        let failure = result.err().map(|err| err.to_string());
        let retry = failure.is_some();
        let saved = {
            let store = &mut self.lock().store;
            if let Some(thread) = store.data.threads.get(&key)
                && thread.outbox.iter().any(|m| m == &msg)
                && (failure.is_none() || thread.delivery_error != failure)
            {
                store.edit_thread(&key, |s| {
                    if failure.is_none() {
                        s.outbox.retain(|m| m.id != msg.id);
                        s.event("peer_delivered", format!("{} [{}]", msg.to, msg.id));
                    }
                    s.delivery_error = failure;
                    Ok(())
                })
            } else {
                Ok(())
            }
        };
        if let Err(err) = &saved {
            eprintln!("saving peer receipt: {err:#}");
        }
        if retry || saved.is_err() {
            sleep(Duration::from_secs(1)).await;
        }
        key
    }

    /// Each thread retries its own queue head in order. A stalled link releases
    /// the catalog lock and leaves other threads free to make progress.
    pub async fn deliver(&self, client: Client) {
        let mut active = HashSet::new();
        let mut sends = FuturesUnordered::new();
        let mut tick = interval(Duration::from_millis(150));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    for thread in self.lock().store.data.threads.values() {
                        if let Some(msg) = thread.outbox.iter().find(|m| m.test.is_none() && m.pair_revision.is_none()
                            && (!thread.pair_grants.contains_key(&m.to) || thread.permits_peer_revision(&m.to, None)))
                            && active.insert(thread.thread.clone())
                        {
                            let peer = self.config.peer.as_ref().filter(|p|
                                thread.peer.as_ref() == Some(&p.thread) && msg.from == thread.thread
                            );
                            sends.push(self.deliver_head(&client, peer, thread.thread.clone(), msg.clone()));
                        }
                    }
                }
                Some(key) = sends.next(), if !sends.is_empty() => { active.remove(&key); }
            }
        }
    }
}
