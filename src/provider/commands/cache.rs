use super::{Command, CommandContext, Menu, models::Models, pi};
use crate::model::Provider;
use anyhow::{Result, anyhow};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

const LIFETIME: Duration = Duration::from_secs(5 * 60);
const CAPACITY: usize = 64;

#[derive(Clone, PartialEq)]
enum Scope {
    Codex(PathBuf),
    Pi(PathBuf, Option<String>),
}

enum Catalog {
    Codex(Models),
    Pi(Vec<Command>),
}

impl Scope {
    async fn discover(&self, argv: &[String], context: &CommandContext) -> Result<Catalog> {
        match self {
            Self::Codex(cwd) => Ok(Catalog::Codex(
                Models::load(argv, cwd, context.needs_codex_defaults()).await?,
            )),
            Self::Pi(cwd, model) => Ok(Catalog::Pi(
                pi::rpc::discover(argv, cwd, model.as_deref()).await?,
            )),
        }
    }
}

struct Cached {
    catalog: Catalog,
    expires: Instant,
}

impl Cached {
    fn remaining_ms(&self) -> u64 {
        self.expires
            .saturating_duration_since(Instant::now())
            .as_millis() as u64
    }
}

type Slot = Arc<OnceCell<Result<Arc<Cached>, String>>>;

struct Entry {
    scope: Scope,
    lookup: Slot,
    previous: Option<Arc<Cached>>,
}

impl Entry {
    fn loading(&self) -> bool {
        self.lookup.get().is_none() && Arc::strong_count(&self.lookup) > 1
    }
}

/// Each execution host owns a separate cache and a fixed set of worker executables.
#[derive(Default)]
pub(crate) struct CommandCache {
    slots: Mutex<VecDeque<Entry>>,
}

impl CommandCache {
    fn slot(&self, scope: &Scope, refresh: bool, now: Instant) -> Slot {
        let mut slots = self.slots.lock().expect("command cache lock poisoned");
        slots.retain(|entry| {
            entry.previous.is_some()
                || entry.lookup.get().is_some_and(Result::is_ok)
                || entry.loading()
        });
        if let Some(i) = slots.iter().position(|entry| &entry.scope == scope) {
            let mut entry = slots.remove(i).unwrap();
            if let Some(result) = entry.lookup.get() {
                match result {
                    Ok(cached) if !refresh && cached.expires > now => entry.previous = None,
                    result => {
                        if let Ok(cached) = result
                            && matches!(scope, Scope::Codex(_))
                        {
                            entry.previous = Some(cached.clone());
                        }
                        entry.lookup = Slot::default();
                    }
                }
            }
            let slot = entry.lookup.clone();
            slots.push_back(entry);
            return slot;
        }
        let slot = Slot::default();
        if slots.len() == CAPACITY {
            // A burst of distinct cold requests may bypass the cache, but must never evict a running lookup.
            let Some(i) = slots.iter().position(|entry| !entry.loading()) else {
                return slot;
            };
            slots.remove(i);
        }
        slots.push_back(Entry {
            scope: scope.clone(),
            lookup: slot.clone(),
            previous: None,
        });
        slot
    }

    /// A reader's opening snapshot can use the last catalog, even after expiry.
    /// Reading it must never start a provider or wait for another reader's lookup.
    pub(crate) fn codex_snapshot(&self, context: &CommandContext) -> Option<Menu> {
        if context.provider != Provider::Codex {
            return None;
        }
        let snapshot = self
            .slots
            .lock()
            .expect("command cache lock poisoned")
            .iter()
            .find(|entry| matches!(&entry.scope, Scope::Codex(cwd) if *cwd == context.directory))
            .and_then(|entry| match entry.lookup.get() {
                Some(Ok(cached)) => Some((cached.clone(), cached.remaining_ms())),
                _ => entry.previous.clone().map(|cached| (cached, 0)),
            });
        if let Some((cached, remaining)) = snapshot
            && let Catalog::Codex(models) = &cached.catalog
        {
            let mut menu = models.menu(context);
            if models.has_defaults_for(context) {
                menu.cache_for_ms = remaining;
            }
            return Some(menu);
        }
        context.codex_builtins()
    }

    pub(super) async fn menu(
        &self,
        context: &CommandContext,
        argv: &[String],
        refresh: bool,
    ) -> Result<Menu> {
        let scope = match context.provider {
            Provider::Codex => Scope::Codex(context.directory.clone()),
            Provider::Pi => Scope::Pi(context.directory.clone(), context.model.clone()),
            provider => {
                return Ok(Menu {
                    provider,
                    commands: vec![],
                    fast_tier: None,
                    cache_for_ms: 0,
                });
            }
        };
        let slot = self.slot(&scope, refresh, Instant::now());
        let result = slot
            .get_or_init(|| async {
                scope
                    .discover(argv, context)
                    .await
                    .map(|catalog| {
                        Arc::new(Cached {
                            catalog,
                            expires: Instant::now() + LIFETIME,
                        })
                    })
                    .map_err(|error| format!("{error:#}"))
            })
            .await;
        let cached = result.as_ref().map_err(|e| anyhow!("{e}"))?;
        let mut menu = match &cached.catalog {
            Catalog::Codex(models) => {
                models.load_defaults(context, argv).await?;
                models.menu(context)
            }
            Catalog::Pi(commands) => Menu {
                provider: Provider::Pi,
                commands: commands.clone(),
                fast_tier: None,
                cache_for_ms: 0,
            },
        };
        menu.cache_for_ms = cached.remaining_ms();
        Ok(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_lookups_share_a_slot_and_expiry_replaces_it() {
        let cache = CommandCache::default();
        let scope = Scope::Pi("/project".into(), None);
        let now = Instant::now();
        let first = cache.slot(&scope, false, now);
        assert!(Arc::ptr_eq(&first, &cache.slot(&scope, true, now)));
        assert!(
            first
                .set(Ok(Arc::new(Cached {
                    catalog: Catalog::Pi(vec![]),
                    expires: now + LIFETIME,
                })))
                .is_ok()
        );
        assert!(Arc::ptr_eq(&first, &cache.slot(&scope, false, now)));
        assert!(!Arc::ptr_eq(
            &first,
            &cache.slot(&scope, false, now + LIFETIME)
        ));
    }
}
