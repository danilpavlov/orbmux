//! The feature owner and pair owner follow A2A tasks on behalf of their threads.
//! Their grants can overlap. The execution orb commits each new observation once.
use super::{
    pairs::ManagedPair,
    status_remote::{Grant, current_report, deliver, follow, retire},
};
pub use crate::model::TeammateReport;
use crate::{
    catalog::Catalog,
    hosts::HostPanel,
    model::{StatusReferences, ThreadSummary, lifecycle::Status},
    runtime::{Runtime, Threads},
};
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};

/// Both the launch snapshot and live channel belong to the same thread lock.
/// After a lost acknowledgment, the committed cursor suppresses a second steer.
pub(super) fn record(
    threads: &mut Threads,
    recipient: &str,
    report: &TeammateReport,
) -> Result<()> {
    let mut notify = true;
    if let Some(previous) = threads
        .store
        .data
        .thread(recipient)?
        .teammate_status
        .get(&report.sender)
    {
        if previous.turn_number == report.turn_number {
            ensure!(
                previous.task_id == report.task_id,
                "conflicting task identity"
            );
        }
        match (report.turn_number, report.revision).cmp(&(previous.turn_number, previous.revision))
        {
            std::cmp::Ordering::Less => return Ok(()),
            std::cmp::Ordering::Equal if previous.sender_session == report.sender_session => {
                return Ok(());
            }
            // A pair can survive a change of feature without a new activity.
            std::cmp::Ordering::Equal => notify = false,
            std::cmp::Ordering::Greater => {}
        }
    }
    threads.store.edit_thread(recipient, |s| {
        s.teammate_status
            .insert(report.sender.clone(), report.clone());
        Ok(())
    })?;
    if notify {
        threads.notify_teammate(recipient, report);
    }
    Ok(())
}

#[derive(Clone, Eq, PartialEq, Hash)]
struct Subscription {
    sender: String,
    recipient: String,
    grant: Grant,
}

impl Subscription {
    async fn forward_report(&self, host: &Runtime, report: TeammateReport) -> Result<()> {
        // A revocation commits on the pair owner before an offline endpoint
        // can acknowledge it. Fence even a stream opened before that commit.
        let authorized = {
            let threads = host.lock();
            let catalog = &threads.store.data;
            match &self.grant {
                Grant::Pair(rev) => catalog.managed_pairs.iter().any(|pair| {
                    pair.active_members().is_some_and(|(members, revision)| {
                        revision == *rev
                            && members.contains(&self.sender)
                            && members.contains(&self.recipient)
                    })
                }),
                Grant::Feature(key) => {
                    catalog.session(key).is_ok() && catalog.allow_placement(key).is_ok()
                }
            }
        };
        ensure!(authorized, "teammate grant expired");
        deliver(host, &self.recipient, &self.grant, &report).await
    }

    /// Establish a cursor at the live source before replaying anything. Host
    /// discovery can still have a pre-join or pre-disconnection snapshot.
    async fn join(&self, host: &Runtime, previous_open: Option<&str>) -> Result<Position> {
        let current = current_report(host, &self.sender, &self.recipient, &self.grant).await?;
        let Some(report) = current else {
            return Ok((0, 0));
        };
        if let Some(id) = previous_open
            && (report.task_id != id || report.terminal())
        {
            follow(
                host,
                &self.sender,
                &self.recipient,
                id,
                &self.grant,
                None,
                |prior| self.forward_report(host, prior),
            )
            .await?;
        }
        let position = (report.turn_number, report.revision);
        self.forward_report(host, report).await?;
        Ok(position)
    }
}

// The turn ordinal orders task replacements even when two turns start in the same second.
type Position = (u64, u64);

/// Join snapshots delivered synchronously during placement hand their starting
/// positions to the same subscriptions that will forward subsequent activity.
#[derive(Default)]
pub(crate) struct PlacementJoins(Mutex<HashMap<Subscription, Position>>);

#[derive(Clone, Eq, PartialEq, Hash)]
enum StatusWork {
    Join {
        subscription: Subscription,
        previous_open: Option<String>,
    },
    Follow {
        subscription: Subscription,
        task_id: String,
    },
    Retire {
        recipient: String,
        sender: String,
        feature: String,
        task_id: String,
        revision: u64,
    },
}

impl StatusWork {
    async fn run(self, host: Arc<Runtime>, after: Option<Position>) -> Result<Option<Position>> {
        match self {
            Self::Join {
                subscription,
                previous_open,
            } => {
                return subscription
                    .join(&host, previous_open.as_deref())
                    .await
                    .map(Some);
            }
            Self::Follow {
                subscription,
                task_id,
            } => {
                follow(
                    &host,
                    &subscription.sender,
                    &subscription.recipient,
                    &task_id,
                    &subscription.grant,
                    after,
                    |report| subscription.forward_report(&host, report),
                )
                .await
            }
            Self::Retire {
                recipient,
                sender,
                feature,
                task_id,
                revision,
            } => retire(&host, &recipient, &sender, &feature, &task_id, revision).await,
        }?;
        Ok(None)
    }
}

struct Member<'a> {
    address: String,
    session: String,
    refs: &'a StatusReferences,
}

#[derive(Default)]
struct Subscriptions {
    // First position visible under each continuous grant. Drop it when a
    // participant disconnects or the grant ends. A new join starts at latest.
    joined: HashMap<Subscription, Position>,
    jobs: HashMap<StatusWork, Option<Position>>,
}

impl Subscriptions {
    fn follow(&mut self, previous: &Self, sender: &Member, recipient: &Member, grant: Grant) {
        if sender.address == recipient.address {
            return;
        }
        let subscription = Subscription {
            sender: sender.address.clone(),
            recipient: recipient.address.clone(),
            grant,
        };
        let observed = recipient.refs.teammate_tasks.get(&sender.address);
        let Some(&baseline) = previous.joined.get(&subscription) else {
            self.jobs.insert(
                StatusWork::Join {
                    subscription,
                    previous_open: observed.filter(|t| !t.terminal).map(|t| t.task_id.clone()),
                },
                None,
            );
            return;
        };
        self.joined.insert(subscription.clone(), baseline);
        let Some(latest) = sender.refs.latest_task.as_ref() else {
            return;
        };
        if (latest.turn_number, latest.revision) < baseline {
            return;
        }
        if observed.is_some_and(|t| t == latest && t.terminal) {
            return;
        }
        // After an outage, finish the task this recipient last saw running before
        // following its replacement. Otherwise catch up to the live subscription.
        let task = observed.filter(|t| !t.terminal).unwrap_or(latest);
        let after = observed.map_or(baseline, |t| baseline.max((t.turn_number, t.revision)));
        self.jobs.insert(
            StatusWork::Follow {
                subscription,
                task_id: task.task_id.clone(),
            },
            Some(after),
        );
    }

    fn refresh(&self, owner: &str, panels: &[HostPanel], catalog: &Catalog) -> Self {
        let owned: HashSet<_> = catalog
            .sessions()
            .filter(|s| s.session_host == owner && catalog.allow_placement(&s.key()).is_ok())
            .map(|s| s.key())
            .collect();
        let mut rows = HashMap::new();
        let empty = StatusReferences::default();
        let mut online = HashSet::new();
        for panel in panels.iter().filter(|p| p.info.online) {
            online.insert(panel.info.host.as_str());
            for row in &panel.threads {
                let address = format!("{}/{}", row.execution_host, row.thread_id);
                let refs = panel.task_refs.get(&address).unwrap_or(&empty);
                rows.insert(
                    address.clone(),
                    Member {
                        address,
                        session: format!("{}/{}", row.session_host, row.session_id),
                        refs,
                    },
                );
            }
        }
        let mut features = HashMap::<&str, Vec<&Member>>::new();
        for member in rows.values().filter(|m| owned.contains(&m.session)) {
            features.entry(&member.session).or_default().push(member);
        }
        let mut next = Self::default();
        for (feature, members) in features {
            let grant = Grant::Feature(feature.into());
            for sender in &members {
                for recipient in &members {
                    next.follow(self, sender, recipient, grant.clone());
                }
            }
        }
        for (members, revision) in catalog
            .managed_pairs
            .iter()
            .filter_map(ManagedPair::active_members)
        {
            let (Some(a), Some(b)) = (rows.get(members[0].as_str()), rows.get(members[1].as_str()))
            else {
                continue;
            };
            if a.session == b.session && owned.contains(&a.session) {
                continue;
            }
            next.follow(self, a, b, Grant::Pair(revision));
            next.follow(self, b, a, Grant::Pair(revision));
        }
        for recipient in rows.values() {
            for (sender, cursor) in &recipient.refs.teammate_tasks {
                let Some((session_owner, _)) = cursor.session.split_once('/') else {
                    continue;
                };
                if session_owner != owner {
                    continue;
                }
                let sender_online = sender
                    .split_once('/')
                    .is_some_and(|(host, _)| online.contains(host));
                // Only a live host or a retired session can establish that a
                // sender left. Retain its last report through an ordinary outage.
                let sender_left = sender_online
                    && !rows
                        .get(sender.as_str())
                        .is_some_and(|s| s.session == cursor.session);
                if sender_left || !owned.contains(&cursor.session) {
                    next.jobs.insert(
                        StatusWork::Retire {
                            recipient: recipient.address.clone(),
                            sender: sender.clone(),
                            feature: cursor.session.clone(),
                            task_id: cursor.task_id.clone(),
                            revision: cursor.revision,
                        },
                        None,
                    );
                }
            }
        }
        next
    }
}

impl Runtime {
    pub async fn run_teammate_status(self: &Arc<Self>) {
        let mut subscriptions = Subscriptions::default();
        let mut tests = super::test_requests::Relays::default();
        let mut active = HashMap::<StatusWork, JoinHandle<Result<Option<Position>>>>::new();
        let mut tick = interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let completed: Vec<_> = active
                .iter()
                .filter(|(_, job)| job.is_finished())
                .map(|(work, _)| work.clone())
                .collect();
            for work in completed {
                let result = active.remove(&work).expect("finished status job").await;
                match (work, result) {
                    (StatusWork::Join { subscription, .. }, Ok(Ok(Some(position)))) => {
                        subscriptions.joined.insert(subscription, position);
                    }
                    (StatusWork::Follow { subscription, .. }, Err(_) | Ok(Err(_))) => {
                        // Even a link break shorter than a discovery interval
                        // requires a fresh scoped snapshot before replay.
                        subscriptions.joined.remove(&subscription);
                    }
                    _ => {}
                }
            }
            // Host discovery already refreshes the branch cache independently.
            // Never start a subscription from an offline panel.
            let panels = self.host_panels(Duration::ZERO).await;
            if let Ok(panels) = &panels {
                tests.refresh(self, panels);
            }
            for (sub, position) in self
                .placement_joins
                .0
                .lock()
                .expect("placement status lock poisoned")
                .drain()
            {
                subscriptions.joined.entry(sub).or_insert(position);
            }
            subscriptions = panels
                .map(|panels| {
                    subscriptions.refresh(self.config.host(), &panels, &self.lock().store.data)
                })
                .unwrap_or_default();
            active.retain(|sub, job| {
                if !subscriptions.jobs.contains_key(sub) {
                    job.abort();
                    return false;
                }
                true
            });
            for (sub, after) in std::mem::take(&mut subscriptions.jobs) {
                active
                    .entry(sub.clone())
                    .or_insert_with(|| tokio::spawn(sub.run(self.clone(), after)));
            }
        }
    }
}

impl Runtime {
    /// Populate a parked thread before a caller can send its draft immediately
    /// after placement. The regular subscription loop covers offline hosts.
    pub async fn seed_teammate_status(&self, row: &ThreadSummary) {
        if row.session_host != self.config.host() || row.status != Status::Parked {
            return;
        }
        let recipient = format!("{}/{}", row.execution_host, row.thread_id);
        let grant = Grant::Feature(format!("{}/{}", row.session_host, row.session_id));
        let Ok(panels) = self.host_panels(Duration::ZERO).await else {
            return;
        };
        let peers = panels
            .into_iter()
            .filter(|panel| panel.info.online)
            .flat_map(|panel| panel.threads)
            .filter(|peer| {
                peer.session_host == row.session_host && peer.session_id == row.session_id
            })
            .map(|peer| format!("{}/{}", peer.execution_host, peer.thread_id))
            .filter(|sender| *sender != recipient);
        let reads = peers.map(|sender| {
            let sub = Subscription {
                sender,
                recipient: recipient.clone(),
                grant: grant.clone(),
            };
            async move {
                if let Ok(position) = sub.join(self, None).await {
                    self.placement_joins
                        .0
                        .lock()
                        .expect("placement status lock poisoned")
                        .entry(sub)
                        .or_insert(position);
                }
            }
        });
        // A previously online host may already have disappeared. A slow
        // context probe cannot turn a committed placement into a failure.
        let _ = tokio::time::timeout(
            Duration::from_millis(200),
            futures_util::future::join_all(reads),
        )
        .await;
    }
}
