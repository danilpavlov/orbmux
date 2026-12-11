//! Line-delimited app-server RPC. Each direction has its own request IDs.
use super::process::{EXIT_GRACE, ProviderProcess};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

pub struct Message {
    pub method: String,
    pub params: Value,
    pub id: Option<Value>,
}

pub struct Response {
    provider: &'static str,
    method: String,
    receiver: oneshot::Receiver<Result<Value>>,
}

impl Response {
    pub async fn result(self) -> Result<Value> {
        self.receiver
            .await
            .with_context(|| format!("{} connection dropped", self.provider))?
            .map_err(|error| anyhow!("{} {}: {error}", self.provider, self.method))
    }
}

#[derive(Default)]
struct Routes {
    pending: HashMap<u64, oneshot::Sender<Result<Value>>>,
    closed: Option<String>,
}

async fn read_frames(
    provider: &str,
    output: ChildStdout,
    routes: &Mutex<Routes>,
    incoming: &mpsc::UnboundedSender<Result<Message>>,
) -> Result<()> {
    let mut lines = BufReader::new(output).lines();
    while let Some(line) = lines.next_line().await? {
        let mut frame: Value = serde_json::from_str(&line)
            .with_context(|| format!("invalid {provider} stdio frame"))?;
        if let Some(method) = frame["method"].as_str() {
            let id = frame.get("id").cloned();
            ensure!(
                id.as_ref().is_none_or(|v| v.is_number() || v.is_string()),
                "invalid {provider} request ID"
            );
            let message = Message {
                method: method.into(),
                params: frame["params"].take(),
                id,
            };
            if incoming.send(Ok(message)).is_err() {
                return Ok(());
            }
        } else {
            let id = frame["id"]
                .as_u64()
                .with_context(|| format!("invalid {provider} response ID"))?;
            let result = if let Some(error) = frame.get("error") {
                Err(anyhow!("{error}"))
            } else {
                Ok(frame
                    .get_mut("result")
                    .with_context(|| format!("missing {provider} response result"))?
                    .take())
            };
            if let Some(reply) = routes.lock().unwrap().pending.remove(&id) {
                let _ = reply.send(result);
            }
        }
    }
    bail!("{provider} app-server closed stdout")
}

pub struct Connection {
    provider: &'static str,
    child: ProviderProcess,
    input: Option<ChildStdin>,
    incoming: mpsc::UnboundedReceiver<Result<Message>>,
    routes: Arc<Mutex<Routes>>,
    reader: JoinHandle<()>,
    next_id: u64,
}

impl Connection {
    pub fn spawn(argv: &[String], directory: &Path) -> Result<Self> {
        Self::spawn_named("Codex", argv, directory)
    }

    pub(super) fn spawn_named(
        provider: &'static str,
        argv: &[String],
        directory: &Path,
    ) -> Result<Self> {
        let (program, args) = argv
            .split_first()
            .with_context(|| format!("missing {provider} executable"))?;
        let (child, (input, output)) = ProviderProcess::spawn(
            Command::new(program)
                .args(args)
                .current_dir(directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit()),
            |child| (child.stdin.take(), child.stdout.take()),
        )
        .with_context(|| format!("starting {provider} app-server ({program})"))?;
        let output = output.with_context(|| format!("opening {provider} stdout"))?;
        let routes = Arc::new(Mutex::new(Routes::default()));
        let reader_routes = routes.clone();
        let (tx, incoming) = mpsc::unbounded_channel();
        let exited = child.wait();
        let reader = tokio::spawn(async move {
            let drain = async {
                let _ = exited.await;
                tokio::time::sleep(EXIT_GRACE).await;
            };
            let result = tokio::select! {
                biased;
                () = drain => Err(anyhow!("{provider} app-server exited with stdout still open")),
                frames = read_frames(provider, output, &reader_routes, &tx) => frames,
            };
            let Err(error) = result else {
                return;
            };
            let reason = format!("{error:#}");
            let mut routes = reader_routes.lock().unwrap();
            routes.closed = Some(reason.clone());
            for (_, reply) in routes.pending.drain() {
                let _ = reply.send(Err(anyhow!("{reason}")));
            }
            let _ = tx.send(Err(error));
        });
        Ok(Self {
            provider,
            child,
            input,
            incoming,
            routes,
            reader,
            next_id: 1,
        })
    }

    async fn write(&mut self, frame: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        let provider = self.provider;
        let input = self
            .input
            .as_mut()
            .with_context(|| format!("{provider} input is closed"))?;
        tokio::select! {
            wrote = input.write_all(&bytes) => wrote.with_context(|| format!("writing {provider} stdio frame")),
            status = self.child.wait() => bail!("{provider} app-server exited while writing ({})", status?),
        }
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Response> {
        let id = self.next_id;
        self.next_id += 1;
        let (tx, receiver) = oneshot::channel();
        {
            let mut routes = self.routes.lock().unwrap();
            if let Some(reason) = &routes.closed {
                bail!("{reason}");
            }
            routes.pending.insert(id, tx);
        }
        if let Err(error) = self
            .write(json!({"method": method, "id": id, "params": params}))
            .await
        {
            self.routes.lock().unwrap().pending.remove(&id);
            return Err(error);
        }
        Ok(Response {
            provider: self.provider,
            method: method.into(),
            receiver,
        })
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let response = self.request(method, params).await?;
        tokio::time::timeout(Duration::from_secs(90), response.result())
            .await
            .with_context(|| format!("timed out waiting for {} {method}", self.provider))?
    }

    pub async fn initialize(&mut self) -> Result<()> {
        self.call("initialize", json!({
            "clientInfo": {"name": "orbmux", "title": "Orbmux", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true, "requiredHumanApproval": true}
        })).await?;
        self.write(json!({"method":"initialized"})).await
    }

    pub async fn next(&mut self) -> Result<Message> {
        match self
            .incoming
            .recv()
            .await
            .with_context(|| format!("{} connection closed", self.provider))?
        {
            Err(error) => match self.child.status() {
                Some(status) => Err(anyhow!("{error:#} ({status})")),
                None => Err(error),
            },
            message => message,
        }
    }

    pub async fn respond(&mut self, id: &impl Serialize, result: Value) -> Result<()> {
        self.write(json!({"id": id, "result": result})).await
    }

    pub async fn reject(&mut self, id: &Value, code: i32, message: &str) -> Result<()> {
        self.write(json!({"id": id, "error": {"code": code, "message": message}}))
            .await
    }

    pub fn close_input(&mut self) {
        self.input.take();
    }

    pub async fn wait_for_exit(&mut self) -> Result<()> {
        self.child.wait().await?;
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}
