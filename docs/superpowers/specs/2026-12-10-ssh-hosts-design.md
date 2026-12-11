# SSH hosts, harness setup and draft placement

Design for review · revised 11 December 2026

An operator writing a draft can add a machine over SSH, prepare it for agent work, and send the draft there. A parent agent deciding where to spawn a child can see the same machines, their available resources and their harnesses. Available RAM matters most for these workers. The parent knows what its child will run and makes the placement decision.

Live registration and resource reporting ship first. For cross-host sends, the orb holding the draft records the first-send decision, and the session owner polls worker outboxes to route requests between siblings. Operator sends ship once the two-reader recovery test passes. Agent spawning then uses that same operation and charges it to the originating goal.

## Stage 1 — Register hosts while the orb is running

1. Open **F3 Host** beside **F2 Provider**. Pick a saved host or choose **Add host…**. Enter an existing SSH alias such as `buildbox`, or enter a destination such as `dev@build.example.com` and give it an alias. The new name should also work as `ssh buildbox` in an ordinary terminal.
2. Orbmux connects through OpenSSH, identifies the remote OS and architecture, and installs or starts a compatible orb under the SSH user. The running parent registers the child. A fresh worker immediately reports its resources and shows **no harness configured**.
3. **On the first add, always offer the full list of named harnesses from F2 Provider.** Use the same catalog and labels. It currently contains Codex, Pi, Claude Code, OpenCode, Grok, Muse, DeepSeek Harness, Qwen Code, ZCode, Antigravity, Hermes Agent and MiMo Code. The operator can select several, including harnesses unrelated to the open draft. Show installed harnesses and explain any platform limitation on its row. The picker’s “execution host default” and user-configured command worker refer to host settings. [Orbmux project README](../../../README.md)
4. Install the selected harnesses and offer sign-in for each that needs it. For example, someone can install Codex and Pi on `buildbox`, authorize both, and keep Codex selected for the draft. Return to the draft with its prompt and model intact and the new host selected.

On later visits, selecting a configured host takes the operator straight back to the draft. Its host details offer the install picker again whenever the operator wants another harness.

Today `Runtime::open` constructs the host tree from the startup configuration. Registration must update the running daemon. Persist the verified child identity, link credentials and endpoint, then publish the same registration to discovery, routing and the tunnel supervisor. A retry or restart restores one registration for that child. Keep SSH negotiation and tunnel reconnects outside the thread execution lock so other turns can continue.

Make a host with zero harnesses a valid runtime configuration. Current `Config::load` resolves a default worker and requires a nonempty worker command. A fresh monitoring-only orb must be able to open its catalog, answer discovery and expose an empty harness inventory. Installation and successful sign-in refresh that inventory and make the harness runnable in the same daemon session. Existing configured command workers keep their launch settings.

### Sign in on the local machine

The harness starts its login on the worker. The operator completes the interactive steps in the local Orbmux terminal or browser. Show the host and harness together, for example **Sign in to Codex on buildbox**. Codex can supply a device code when that method is enabled, or use its SSH-forwarded browser callback. Pi can prompt for a provider and accept the returned code or redirect URL through the local terminal. Each harness uses its supported sign-in method and credential store under the remote user. [Codex headless sign-in](https://learn.chatgpt.com/docs/auth#login-on-headless-devices) · [Pi provider login](https://docs.pi.dev/latest/providers#authenticate-interactively)

The orb reports installation and readiness separately. An executable can be present while a login is pending. A harness with several backends reports which backend was checked when that affects readiness. An unverified setup is shown as unknown. Agents receive the status. Credentials and interactive login data stay in the harness’s authentication flow.

### See load in the dashboard and host picker

The **Hosts** dashboard includes every configured machine, including the local orb. **F3 Host** uses the same columns and measurements.

| Host | OS | Available RAM | Free SSD | CPU usage |
|---|---|---:|---:|---:|
| devbox | Ubuntu 24.04 | 2 GiB | 180 GiB | 12% |
| buildbox | Debian 12 | 12 GiB | 64 GiB | 48% |

Each orb samples its OS name and version, the OS estimate of available physical memory, space available to the worker on the workspace filesystem, and recent CPU usage across the whole machine. Use the session’s checkout volume when it is known. Report the measured path with the disk figure. Show the age of an offline host’s last sample and use a dash for a missing reading.

Extend the operator’s `GET /hosts` and `orbmux hosts` results with these observations. Keep the stable host ID, online state, sample time, RAM and disk in bytes, CPU percentage and harness readiness available as structured fields. Stage 3 uses those fields for an agent’s session-scoped view.

**Stage 1 integration check.** Hold an unrelated provider turn open on the parent. Add a worker with zero harnesses and observe its resource reading and **no harness configured**. Disconnect and reconnect its SSH tunnel, then install and authorize a harness. Verify that both daemon processes retain their identities, the new harness accepts work, and the original turn completes under its original turn ID.

## Stage 2 — Make the operator’s first send safe to retry

Today `Catalog::park_request` deduplicates creation on one execution host. The composer then issues `Control::Send` as a separate write. Two independently valid worker receipts cannot settle competing sends for the same draft. The decision must be durable at one orb before either target can queue work.

### One coordinator per draft

For a parked draft or empty tmux thread, the orb holding its original `host/thread` address coordinates its first send for the lifetime of that address. For a new composer, the proposed default is to materialize one draft at the session owner on **F4** or **F5**, using the composer’s stable creation ID. **F3 Host** changes the reader’s intended target while the draft is editable. **F4** saves that choice with the unsent prompt. **F5** submits the reader’s choice to the coordinator. Preserve the session, model and explicit harness. Resolve a host-default choice on the chosen worker. For a legacy parked draft with unknown selection history, preserve its stored provider.

| Durable decision | What a reader sees | What the coordinator can do |
|---|---|---|
| Editable | The draft and intended target | Save edits and target changes. Accept the first matching draft revision submitted for send. |
| Send pending | **Confirming send to testbox** | Recover or replay the recorded request to its chosen worker. Concurrent sends and opens return this same decision. |
| Accepted | The thread at its execution address | Return that address from the original draft address, including to a stale reader or tmux pane. |
| Definitively rejected | The editable draft and the worker’s reason | Retain the rejected attempt’s receipt. After correcting the draft or worker setup, an explicit send starts a fresh attempt. |

1. On **F5**, the coordinator serializes by original draft address. In one catalog transaction it records the chosen host, a coordinator-issued request ID and the frozen draft revision and launch inputs. It commits before dispatch. Readers may propose different targets and have different client request IDs. Once one send is pending, every reader joins it. A stale edit cannot change its target.
2. The dashboard composer, parked reader, tmux `FirstPrompt` with send enabled, CLI `send`, forwarded controls and calls to the old address all use this decision. A first input submitted through `Say` or another control must honor it at the daemon, including when targeting the local machine. Later user messages continue through normal thread controls.
3. The worker checks for a receipt keyed by coordinator, draft and attempt before performing work. A matching replay returns the original outcome. Conflicting inputs for the same attempt are rejected. After checkout and harness validation, **one target `Store::edit`** creates or reuses the thread, binds the validated directory, durably queues its first input, and saves the receipt with the canonical execution address and first-input identity. The runtime can claim that input after commit. When coordinator and worker coincide, the same catalog can commit both sides together.
4. The coordinator persists the accepted address and resolves its original draft and readers to it. A timeout, broken tunnel, missing reply or inconclusive receipt lookup leaves the send pending. On restart, read the durable decision and query or replay the identical attempt. The worker durably records a definitive rejection before replying so a delayed duplicate will repeat that rejection. Only a terminal rejection matching the frozen attempt can reopen the draft after dispatch. The coordinator advances the draft generation when it reopens, so a delayed losing reader cannot start the next attempt. A provider failure after acceptance belongs to the resulting thread.

Before recording a cross-host send, verify protocol support on the coordinator, the target, and the session owner and intermediate orbs that must process a relayed attempt. If a required participant cannot perform its part, show which host needs an upgrade and leave the draft editable. After dispatch, recover the recorded decision even if a link drops. Older clients reaching an upgraded coordinator through the original address still use the same decision.

### Authenticated owner relay

A child’s `ParentLink` has an ancestor path and token. It supplies no parent endpoint. Use the existing teammate mailbox pattern in `a2a::test_requests` whenever the coordinator needs the session owner to route a send, including between siblings. The coordinator durably publishes its chosen attempt in an outbox. The owner polls through authenticated parent-to-child links, checks that the draft belongs to its session and that the target belongs to its tree, and forwards that exact attempt. It delivers the worker’s receipt back to the coordinator on the authenticated link. Acknowledge and retire an outbox item after its outcome has been durably recorded. Lost acknowledgments reuse the original attempt.

The session owner relays the coordinator’s frozen target and request ID. It can durably reject an attempt before forwarding if it records that outcome and can prove the request was never issued. Record forwarding intent before contacting the worker. From then on, recover the original worker’s receipt even if the owner restarts. For example, a draft held on `buildbox` can select sibling `testbox` through the laptop that owns the session.

### Check the working directory before accepting

Keep the draft’s workspace requirement at the coordinator when parking and carry it in the frozen launch inputs. For Git-backed work, record a repository identity and any specified ref and full commit. Use the fetchable repository identity carried by Git handoff or an explicit source-to-checkout association. If the identity is unknown, the operator can identify the intended checkout. On the target, verify the repository and the checked-out revision when pinned. Recheck the selected binding at acceptance if another placement has established a session default in the meantime. Write the target binding only in the successful first-send transaction.

If the checkout is missing, belongs to another repository, or has the wrong revision, return the reason and keep the draft editable. Offer the existing Git handoff and revision verification, or let the operator explicitly choose another directory. Check that choice against the draft’s requirement. An intentional change of repository or revision is an edit for a new attempt.

A verified, explicitly selected alternative takes precedence for this thread, including when a different session checkout already exists. Bind it to this thread on acceptance and preserve the session’s existing root. Verify that case with two distinct repositories in the checkout tests. A plain-directory task can use the configured workspace as a directory for that draft, even when it happens to sit inside another repository. Today `Binding::for_draft` can fall back to that workspace and `Binding::bind` can either promote the discovered Git root or substitute an existing shared root. Both paths must honor the validated choice.

### Release gate for cross-host sends

Use one deterministic integration test with real orb catalogs and two independent readers.

1. Park one draft with `buildbox` as its intended target on `buildbox`. Open its original address in two readers. Race the old-address send targeting `buildbox` against **F3 testbox → F5** from the second reader. At a barrier before the coordinator commits, assert that the contenders requested different targets. Let the `testbox` decision win, then release the competing send while the outcome is pending.
2. Let `testbox` commit the first input and receipt. Drop the winning reply **after that commit and before the relay receives it**, then hold reconciliation traffic. Both readers must see **Confirming send to testbox**, including the reader that chose the old address.
3. Crash the coordinator before it saves the outcome. Restart it with the same state directory, restore the link, and reopen the original address from both readers. Retry the old send as well.
4. Both readers must resolve to the same `testbox/thread`. Inspect the two workers’ durable state for this draft. Exactly one first turn was queued across them, with the winning receipt, and `buildbox` queued zero. Hold provider consumption at a test barrier or trace the first-input ID through claim so an empty inbox cannot hide a duplicate.

The existing host-tree retry test exercises repeated parking on one chosen worker. This release gate must pass before cross-host sends ship.

## Stage 3 — Let agents spawn through the session owner

An agent on `buildbox` can discover a sibling `testbox`, compare available RAM and ready harnesses, and request a child there in the same session. The session owner durably maps the originating goal and spawn ID to one child draft and its first-send attempt. Use the Stage 2 send operation for that child’s first turn.

**Bind the caller at the worker.** When a running harness requests discovery or a spawn, its orb attaches the actual thread and turn from the provider invocation, derives the session and originating goal from its catalog, and writes the request to that thread’s durable outbox. The session owner polls the worker, checks the authenticated host path, thread membership, and eligibility of the selected target. It returns the result to that thread through the same relay. A request supplied by model text cannot choose the caller’s identity, session or goal.

**Return host observations only.** The operator’s `GET /hosts` includes other sessions, thread summaries and task references. Construct a distinct response for the calling agent with eligible host IDs, OS, sample times, availability, RAM, free disk, CPU and relevant harness readiness. Filter to the session owner’s permitted, reachable execution hosts and requested harness. An ordinary provider turn can read those observations without an Autopilot goal. The agent judges capacity for its workload. Bind its chosen host to its spawn ID when admitting the send.

**Charge the originating goal.** Persist the spawning thread and turn, root goal ID, stable spawn ID, chosen host and eventual child address. A spawn requires an attributable, active goal. The orb holding that goal’s turn counter serializes reservations with pause and the ordinary Autopilot turn claims. The session owner obtains a durable reservation before dispatch. Each distinct spawn reserves one remaining turn for the child’s first turn. A matching replay uses that reservation and the same first-send ID. Reusing the ID with different inputs returns a conflict. The worker records an agent-originated first input with the reservation ID. Claiming that input spends no second turn. Ordinary `Control::Send` records human input, which would bypass this accounting.

Descendants inherit the same goal. Every subsequent autonomous turn and nested spawn needs a grant from its single allowance. A parent already running on its last charged turn has no spare turn to delegate. The goal authority orders pause, reservation and authorization to dispatch. If pause wins, hold any reservation awaiting dispatch until resume. If authorization wins, the owner can reconcile that issued attempt, including after a restart. An exhausted, paused or superseded goal cannot admit a new spawn. The proposed refund rule releases a reservation once on durable rejection before queueing. An ambiguous send keeps its reservation, and an accepted first turn consumes it even if the provider later fails.

**Stage 3 integration checks.** Put another session with a known thread name on the same worker. Exercise discovery and a sibling spawn through the owner-polled outbox. Check the actual discovery response for the caller’s eligible host observations and for the absence of the unrelated session and thread. Verify that fabricated caller or session fields cannot grant access and that replay returns the same child. Race two descendants for one remaining turn, then pause or restart the goal authority and replay the requests. At most one distinct spawn consumes the last turn, and pause blocks fresh spawns.

## Proposed implementation defaults

- **SSH config.** Store new OpenSSH `Host` entries in `~/.config/orbmux/ssh-hosts` by default, respecting `XDG_CONFIG_HOME`. Add one top-level `Include` for the file to the user’s SSH config when creating the first alias. Reuse existing effective aliases and preserve user-authored rules, keys and jump hosts. Store the alias reference and orb link settings with the active orb configuration. Use private, atomic config updates so concurrent adds and retries converge on one entry.
- **Connection and recovery.** Target the project's Linux and macOS workers on x86-64 and arm64. Let OpenSSH handle host-key, passphrase and MFA prompts on the operator's terminal. The parent daemon maintains the authenticated loopback tunnel. If reconnect requires interaction, mark the host offline and offer **Reconnect** locally. Reuse a compatible child linked to this parent and keep manual parent/child configurations usable. Surface conflicting identities or parentage before changing registration. Setup can resume after a partial install.
- **First-run choices.** Preselect the draft’s explicit harness if it needs installing. Allow an empty selection or a retry of an individual login. A fresh orb with no configured harness starts in a monitoring-only state. Prefer the draft’s harness for its initial default if ready, otherwise the first ready selection in picker order. Preserve existing orb defaults. Derive install and sign-in actions from each named harness’s supported mechanisms on the target platform.
- **Metrics.** Start with a five-second sampling interval. Keep the picker selection stable across refreshes and keep the original timestamp when forwarding a descendant’s reading.

The implementation plan can choose remote binary packaging, per-platform collectors, vendor install commands, and the on-disk representation of first-send decisions, receipts and goal reservations.
