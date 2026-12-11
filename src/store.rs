use crate::{a2a::tasks::Task, catalog::Catalog, config::Config, model::State};
use anyhow::{Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub struct Store {
    pub data: Catalog,
    path: PathBuf,
    directory: File,
    lock: File,
    task_updates: tokio::sync::broadcast::Sender<Task>,
}

impl Store {
    pub fn open(config: &Config) -> Result<Self> {
        let directory = File::open(&config.directory)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(config.directory.join("orb.lock"))?;
        lock.try_lock()
            .context("another orb may already own this state directory")?;
        let path = config.directory.join("state.json");
        let (data, changed) = match fs::read(&path) {
            Ok(bytes) => Catalog::load(&bytes, config).context("reading saved threads")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Catalog::new(config)?, true),
            Err(e) => return Err(e.into()),
        };
        let store = Self {
            data,
            path,
            directory,
            lock,
            task_updates: tokio::sync::broadcast::channel(128).0,
        };
        if changed {
            store.save(&store.data)?;
        } else {
            // A previous process could have died between rename and directory fsync.
            // Make the visible snapshot durable before returning any saved receipt.
            store.directory.sync_all()?;
        }
        Ok(store)
    }

    // Commit each change before acknowledging it or exposing it to another task.
    pub fn edit<T>(&mut self, change: impl FnOnce(&mut Catalog) -> Result<T>) -> Result<T> {
        let mut next = self.data.clone();
        let result = change(&mut next)?;
        self.save(&next)?;
        self.data = next;
        Ok(result)
    }

    pub fn edit_thread<T>(
        &mut self,
        key: &str,
        change: impl FnOnce(&mut State) -> Result<T>,
    ) -> Result<T> {
        let before = self.watched_task(key);
        let result = self.edit(|catalog| {
            let thread = catalog.thread_mut(key)?;
            let result = change(thread)?;
            thread.journal_teammate_activity();
            Ok(result)
        })?;
        if let Some(task) = self.watched_task(key)
            && before.as_ref() != Some(&task)
        {
            let _ = self.task_updates.send(task);
        }
        Ok(result)
    }

    fn watched_task(&self, key: &str) -> Option<Task> {
        if self.task_updates.receiver_count() == 0 {
            return None;
        }
        let thread = self.data.threads.get(key)?;
        Some(Task::from_turn(thread, thread.turns.last()?))
    }

    pub fn subscribe_tasks(&self) -> tokio::sync::broadcast::Receiver<Task> {
        self.task_updates.subscribe()
    }

    fn save(&self, next: &Catalog) -> Result<()> {
        write_snapshot(&self.path, &self.directory, next)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file description until exec.
        // Release the lock as soon as the owning store closes.
        let _ = self.lock.unlock();
    }
}

pub(crate) fn write_snapshot(
    path: &Path,
    directory: &File,
    next: &impl serde::Serialize,
) -> Result<()> {
    let temp = path.with_extension("json.tmp");
    // The directory lock makes a leftover scratch entry ours to discard. A fresh
    // inode keeps old contents and permissions out of the new snapshot.
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let mut writer = BufWriter::new(&file);
    serde_json::to_writer(&mut writer, next)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    file.sync_all()?;
    fs::rename(&temp, path)?;
    directory.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Control, Message, ProviderEvent};
    use std::os::{fd::OwnedFd, unix::fs::PermissionsExt};

    fn fixture() -> Result<Config> {
        let root = std::env::temp_dir().join(format!("orbmux-store-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "thread": "dev/default", "listen": "127.0.0.1:8080", "control_token": "unused",
            "workspace": &root
        }))?;
        config.directory = root;
        Ok(config)
    }

    #[test]
    fn replay_pages_committed_activity_and_fences_a_previous_feature_after_restart() -> Result<()> {
        let config = fixture()?;
        let mut store = Store::open(&config)?;
        let key = &config.thread;
        let context = &store.data.thread(key)?.context;
        let original = format!("{}/{}", context.session_host, context.session_id);
        let started = || ProviderEvent::Started {
            provider: None,
            provider_thread_id: None,
        };
        store.edit_thread(key, |s| s.apply("first", started()))?;
        for index in 1..=19 {
            store.edit_thread(key, |s| {
                s.apply(
                    "first",
                    ProviderEvent::Activity {
                        text: format!("Activity {index}"),
                    },
                )
            })?;
        }
        store.edit_thread(key, |s| s.apply("first", ProviderEvent::Completed))?;
        store.edit(|catalog| {
            let new = catalog.create_session(crate::catalog::SessionName {
                session: "dev/new-feature".into(),
                name: "New feature".into(),
            })?;
            let thread = catalog.thread_mut(key)?;
            thread.context.session_id = new.session_id;
            thread.context.session_name = new.session_name;
            Ok(())
        })?;
        store.edit_thread(key, |s| s.apply("second", started()))?;
        // The provider dies without a final event. Recovery must journal the
        // terminal state in the same snapshot as the interrupted turn itself.
        drop(store);
        let store = Store::open(&config)?;
        let state = store.data.thread(key)?;
        let end = (u64::MAX, u64::MAX);
        let first = state.teammate_replay((0, 0), end, &original);
        assert_eq!(first.len(), 16);
        assert_eq!(first[0].activity, "Turn started");
        assert_eq!(first[15].activity, "Activity 15");
        let rest = state.teammate_replay((1, 15), end, &original);
        assert_eq!(rest.len(), 5);
        assert!(rest.last().unwrap().terminal());
        assert!(rest.iter().all(|r| r.task_id == "first"));
        let current = state.teammate_replay((0, 0), end, "dev/new-feature");
        assert_eq!(current.len(), 2);
        assert_eq!(current[0].task_id, "second");
        assert_eq!(current[1].state, "TASK_STATE_CANCELED");
        drop(store);
        fs::remove_dir_all(config.directory)?;
        Ok(())
    }

    #[test]
    fn a_clean_close_releases_the_store_while_a_forked_child_still_has_its_descriptor() -> Result<()>
    {
        let config = fixture()?;
        let store = Store::open(&config)?;
        // A fork shares the open file description until the child execs Git.
        let inherited = store.lock.try_clone()?;
        drop(store);
        let reopened = Store::open(&config)?;
        drop(inherited);
        drop(reopened);
        fs::remove_dir_all(&config.directory)?;
        Ok(())
    }

    #[test]
    fn commit_replaces_stale_scratch_with_a_private_snapshot() -> Result<()> {
        let config = fixture()?;
        let scratch = config.directory.join("state.json.tmp");
        let previous = config.directory.join("previous-scratch");
        fs::write(&previous, b"{\"version\":")?;
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o644))?;
        fs::hard_link(&previous, &scratch)?;

        let store = Store::open(&config)?;
        assert_eq!(fs::read(&previous)?, b"{\"version\":");
        assert_eq!(
            fs::metadata(&store.path)?.permissions().mode() & 0o777,
            0o600
        );
        assert!(!scratch.exists());
        drop(store);
        let reopened = Store::open(&config)?;
        assert_eq!(reopened.data.thread(&config.thread)?.thread, config.thread);
        drop(reopened);
        fs::remove_dir_all(config.directory)?;
        Ok(())
    }

    #[test]
    fn a_claim_and_a_stop_are_returned_only_after_the_snapshot_commits() -> Result<()> {
        let config = fixture()?;
        let mut store = Store::open(&config)?;
        let key = &config.thread;
        store.edit_thread(key, |s| {
            s.control(Control::Say {
                text: "Run once".into(),
            })
        })?;
        let scratch = config.directory.join("state.json.tmp");
        fs::create_dir(&scratch)?;
        assert!(store.edit_thread(key, |s| Ok(s.begin())).is_err());
        let thread = store.data.thread(key)?;
        assert!(thread.active.is_none() && thread.turns.is_empty());
        assert_eq!(thread.inbox.front().unwrap().text, "Run once");
        fs::remove_dir(&scratch)?;
        let id = store.edit_thread(key, |s| Ok(s.begin().id))?;
        assert!(!store.data.thread(key)?.ready(u64::MAX));

        let stop = |s: &mut State| {
            s.control(Control::Stop {
                turn_id: id.clone(),
            })
        };
        fs::create_dir(&scratch)?;
        assert!(store.edit_thread(key, stop).is_err());
        assert_eq!(
            store.data.thread(key)?.summary().status.label(),
            "working..."
        );
        fs::remove_dir(&scratch)?;
        store.edit_thread(key, stop)?;
        // A crash after the stop commits but before provider cleanup preserves the stop.
        drop(store);
        let store = Store::open(&config)?;
        let thread = store.data.thread(key)?;
        assert!(thread.active.is_none() && !thread.ready(u64::MAX));
        assert_eq!(thread.needs_you.as_ref().unwrap().text, "Stopped by user.");
        assert_eq!(
            thread
                .history
                .iter()
                .filter(|e| e.kind == "interrupted")
                .count(),
            1
        );
        drop(store);
        fs::remove_dir_all(config.directory)?;
        Ok(())
    }

    #[test]
    fn reopening_a_terminal_claim_preserves_the_observed_outcome_and_closes_it_once() -> Result<()>
    {
        for (terminal, expected) in [
            (ProviderEvent::Completed, "Turn finished"),
            (
                ProviderEvent::Failed {
                    error: "lost provider".into(),
                },
                "Failed",
            ),
        ] {
            let config = fixture()?;
            let mut store = Store::open(&config)?;
            let key = &config.thread;
            store.edit_thread(key, |s| {
                s.control(Control::Say {
                    text: "Run once".into(),
                })?;
                let id = s.begin().id;
                s.apply(
                    &id,
                    ProviderEvent::TextDelta {
                        text: "Recorded reply".into(),
                    },
                )?;
                s.apply(&id, terminal)?;
                Ok(())
            })?;
            drop(store);
            let reopened = Store::open(&config)?;
            let thread = reopened.data.thread(key)?;
            assert_eq!(thread.summary().status.label(), expected);
            assert!(thread.active.is_none() && !thread.ready(u64::MAX));
            assert_eq!(thread.turns.len(), 1);
            assert_eq!(thread.turns[0].reply, "Recorded reply");
            assert!(thread.history.iter().all(|e| e.kind != "interrupted"));
            let snapshot = fs::read(&reopened.path)?;
            drop(reopened);
            let reopened = Store::open(&config)?;
            assert_eq!(fs::read(&reopened.path)?, snapshot);
            drop(reopened);
            fs::remove_dir_all(config.directory)?;
        }
        Ok(())
    }

    #[test]
    fn receipt_retries_once_even_if_directory_sync_failed_after_rename() -> Result<()> {
        for restart in [false, true] {
            let config = fixture()?;
            let mut store = Store::open(&config)?;
            let message = Message {
                id: uuid::Uuid::new_v4().to_string(),
                from: "build/peer".into(),
                to: config.thread.clone(),
                text: "Keep this input".into(),
                hops: 1,
                kind: None,
                pair_revision: None,
                test: None,
                goals: Default::default(),
            };
            let receive = |thread: &mut State| {
                thread.receive(message.clone(), None);
                Ok(())
            };
            // fsync on a pipe fails, after the snapshot itself has been replaced.
            let (pipe, _writer) = std::io::pipe()?;
            let original = std::mem::replace(&mut store.directory, OwnedFd::from(pipe).into());
            assert!(store.edit_thread(&config.thread, receive).is_err());
            assert!(
                !store
                    .data
                    .thread(&config.thread)?
                    .seen
                    .contains(&message.id)
            );
            let (visible, _) = Catalog::load(&fs::read(&store.path)?, &config)?;
            assert!(visible.thread(&config.thread)?.seen.contains(&message.id));

            if restart {
                drop(store);
                store = Store::open(&config)?;
            } else {
                store.directory = original;
            }
            store.edit_thread(&config.thread, receive)?;
            drop(store);
            let reopened = Store::open(&config)?;
            let thread = reopened.data.thread(&config.thread)?;
            assert_eq!(thread.seen.len(), 1);
            assert!(thread.seen.contains(&message.id));
            assert_eq!(thread.inbox.len(), 1);
            assert_eq!(thread.inbox[0].text, message.text);
            assert_eq!(
                thread
                    .history
                    .iter()
                    .filter(|e| e.kind == "peer_received")
                    .count(),
                1
            );
            drop(reopened);
            fs::remove_dir_all(config.directory)?;
        }
        Ok(())
    }
}
