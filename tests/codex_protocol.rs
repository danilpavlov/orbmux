#[path = "../src/provider/codex.rs"]
mod codex;
#[path = "../src/provider/process.rs"]
#[allow(
    dead_code,
    reason = "The Codex transport exercises only the process supervisor."
)]
mod process;

use anyhow::Result;
use codex::Connection;
use serde_json::json;
use std::{fs, time::Duration};
use uuid::Uuid;

#[tokio::test]
async fn routes_interleaved_frames_and_wakes_all_callers_on_exit() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("orbmux-stdio-{}", Uuid::new_v4()));
    fs::create_dir(&directory)?;
    let command = [
        "python3".to_owned(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex_stdio.py").into(),
        "transport".into(),
    ];
    let result = tokio::time::timeout(Duration::from_secs(6), async {
        let mut peer = Connection::spawn(&command, &directory)?;
        peer.initialize().await?;
        let first = peer
            .request("thread/start", json!({"cwd": directory}))
            .await?;
        let second = peer
            .request("thread/resume", json!({"threadId":"saved"}))
            .await?;
        let delta = peer.next().await?;
        assert_eq!(delta.method, "item/agentMessage/delta");
        assert_eq!(delta.params["delta"], "split ✓");
        let approval = peer.next().await?;
        assert_eq!(approval.method, "item/commandExecution/requestApproval");
        // The server can reuse a numeric client ID in the other direction.
        peer.respond(approval.id.as_ref().unwrap(), json!({"decision":"decline"}))
            .await?;
        assert_eq!(second.result().await?["thread"]["id"], "saved");
        assert_eq!(first.result().await?["thread"]["id"], "new");
        for (turn, status) in [("turn-one", "completed"), ("turn-two", "failed")] {
            let started = peer
                .call(
                    "turn/start",
                    json!({"threadId":"new","input":[{"type":"text","text":turn}]}),
                )
                .await?;
            assert_eq!(started["turn"]["id"], turn);
            if turn == "turn-one" {
                let unsupported = peer.next().await?;
                peer.reject(
                    unsupported.id.as_ref().unwrap(),
                    -32601,
                    "Unsupported request",
                )
                .await?;
            }
            let terminal = peer.next().await?;
            assert_eq!(terminal.method, "turn/completed");
            assert_eq!(terminal.params["turn"]["status"], status);
        }
        let bad = peer.request("bad", json!({})).await?;
        assert!(
            bad.result()
                .await
                .unwrap_err()
                .to_string()
                .contains("unknown method")
        );
        let a = peer.request("exit-a", json!({})).await?;
        let b = peer.request("exit-b", json!({})).await?;
        assert!(a.result().await.is_err());
        assert!(b.result().await.is_err());
        assert!(peer.next().await.is_err());
        peer.close_input();
        peer.wait_for_exit().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fs::remove_dir_all(directory)?;
    result?
}
