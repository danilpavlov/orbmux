use crate::{
    hosts::{ChildLink, ParentLink},
    model::{ProviderSettings, review::check_review_name},
    provider::{Provider, zcode_app_server},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub thread: String,
    pub listen: SocketAddr,
    pub control_token: String,
    /// Reviewer display name to its dedicated bearer token on this execution orb.
    #[serde(default)]
    pub reviewers: BTreeMap<String, String>,
    pub peer: Option<Peer>,
    pub parent: Option<ParentLink>,
    #[serde(default)]
    pub children: Vec<ChildLink>,
    pub workspace: PathBuf,
    #[serde(default)]
    pub provider: Provider,
    #[serde(default)]
    pub worker: Vec<String>,
    #[serde(skip)]
    pub directory: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub thread: String,
    pub address: SocketAddr,
    pub token: String,
}

pub fn valid_id(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 100
        && part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

pub fn default_path() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .context("set --config or XDG_CONFIG_HOME to locate the orb configuration")?;
    Ok(dir.join("orbmux/orb.json"))
}

pub fn address_parts(address: &str) -> Result<(&str, &str)> {
    let (host, id) = address
        .split_once('/')
        .context("expected a host/id address")?;
    ensure!(valid_id(host) && valid_id(id), "expected a host/id address");
    Ok((host, id))
}

impl Config {
    pub fn thread_provider(&self, settings: ProviderSettings) -> Result<ProviderSettings> {
        let settings = settings.for_host(self.provider)?;
        if settings.provider == Some(Provider::ZCode) && settings.model.is_some() {
            ensure!(
                zcode_app_server(&self.worker_for(Provider::ZCode)?),
                "standalone ZCode uses its configured model. Leave the model blank or configure a zcode app-server --stdio worker on this host"
            );
        }
        Ok(settings)
    }

    /// A custom worker command belongs to its configured protocol.
    pub fn worker_for(&self, provider: Provider) -> Result<Vec<String>> {
        if provider == self.provider && !self.worker.is_empty() {
            return Ok(self.worker.clone());
        }
        let argv: &[&str] = match provider {
            Provider::Codex => &["codex", "app-server"],
            Provider::Pi => &["pi"],
            Provider::ClaudeCode => &["claude"],
            Provider::OpenCode => &["opencode", "acp"],
            Provider::Grok => &["grok", "agent", "stdio"],
            Provider::Muse => &["muse", "acp"],
            Provider::DeepseekHarness => &["dsh", "--profile", "acp"],
            Provider::QwenCode => &["qwen", "--acp"],
            Provider::ZCode => &["zcode"],
            Provider::Antigravity => &["agy", "acp"],
            Provider::HermesAgent => &["hermes", "acp"],
            Provider::MimoCode => &["mimo", "acp"],
            Provider::Command => {
                anyhow::bail!("command provider needs a configured worker executable")
            }
        };
        Ok(argv.iter().map(|arg| (*arg).to_owned()).collect())
    }

    /// Serialize workspace edits and native reader allocation across terminal clients.
    pub fn lock_navigation(&self) -> Result<fs::File> {
        let directory = fs::File::open(&self.directory)?;
        directory.lock()?;
        Ok(directory)
    }

    pub fn host(&self) -> &str {
        self.thread
            .split_once('/')
            .expect("validated thread address")
            .0
    }

    pub fn host_path(&self) -> Vec<&str> {
        let mut path: Vec<_> = self
            .parent
            .iter()
            .flat_map(|p| p.path.iter().map(String::as_str))
            .collect();
        path.push(self.host());
        path
    }

    pub fn load(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("locating orb config at {}", path.display()))?;
        let directory = path
            .parent()
            .context("config needs a directory")?
            .to_owned();
        let mut config: Self =
            serde_json::from_slice(&fs::read(&path)?).context("reading orb config")?;
        address_parts(&config.thread)?;
        let mut addresses = vec![config.listen];
        let mut tokens = vec![&config.control_token];
        if let Some(peer) = &config.peer {
            address_parts(&peer.thread)?;
            ensure!(
                config.thread != peer.thread,
                "a thread must be paired with another thread"
            );
            ensure!(
                config.control_token != peer.token,
                "use a separate token for local controls"
            );
            addresses.push(peer.address);
            tokens.push(&peer.token);
        }
        let mut lineage = HashSet::from([config.host()]);
        if let Some(parent) = &config.parent {
            ensure!(
                !parent.path.is_empty(),
                "a parent link needs its path from the root"
            );
            for ancestor in &parent.path {
                ensure!(valid_id(ancestor), "invalid ancestor host");
                ensure!(
                    lineage.insert(ancestor),
                    "cycle in parent path at {ancestor}"
                );
            }
            tokens.push(&parent.token);
        }
        let mut children = HashSet::new();
        for child in &config.children {
            ensure!(valid_id(&child.host), "invalid child host");
            ensure!(
                !lineage.contains(child.host.as_str()),
                "child {} creates a cycle",
                child.host
            );
            ensure!(
                children.insert(&child.host),
                "duplicate child {}",
                child.host
            );
            ensure!(
                child.address != config.listen,
                "child link points to this orb"
            );
            addresses.push(child.address);
            tokens.push(&child.token);
        }
        for (name, token) in &config.reviewers {
            check_review_name(name).context("invalid reviewer name")?;
            tokens.push(token);
        }
        ensure!(
            tokens.iter().collect::<HashSet<_>>().len() == tokens.len(),
            "use separate tokens for controls, peers, host links and each reviewer"
        );
        for address in addresses {
            ensure!(
                address.ip().is_loopback(),
                "use loopback addresses and an SSH tunnel between machines"
            );
            ensure!(address.port() != 0, "configure fixed, nonzero ports");
        }
        for token in tokens {
            ensure!(
                token.len() >= 16 && token.bytes().all(|c| c.is_ascii_graphic()),
                "use a token of at least 16 printable, non-space ASCII characters"
            );
        }
        config.worker = config.worker_for(config.provider)?;
        ensure!(
            config.worker.first().is_some_and(|s| !s.is_empty()),
            "worker must contain an executable"
        );
        config.workspace = directory
            .join(&config.workspace)
            .canonicalize()
            .context("locating worker workspace")?;
        ensure!(
            config.workspace.is_dir(),
            "worker workspace must be a directory"
        );
        config.directory = directory;
        Ok(config)
    }
}
