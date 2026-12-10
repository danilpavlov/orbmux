# SSH hosts, harness setup and draft placement

Design for review · 10 December 2026

An operator writing a draft can add a machine over SSH, prepare it for agent work, and send the draft there. A parent agent deciding where to spawn a child can see the same machines, their available resources and their harnesses. Available RAM matters most for these workers. The parent knows what its child will run and makes the placement decision.

## Add a host from a draft

1. Open **F3 Host** beside **F2 Provider**. Pick a saved host or choose **Add host…**. Enter an existing SSH alias such as `buildbox`, or enter a destination such as `dev@build.example.com` and give it an alias. The new name should also work as `ssh buildbox` in an ordinary terminal.
2. Orbmux connects through OpenSSH, identifies the remote OS and architecture, and installs or starts a compatible orb under the SSH user. The local orb registers the remote as a child. The dashboard can show the machine and its measurements as soon as the child responds.
3. **On the first add, always offer the full list of named harnesses from F2 Provider.** Use the same catalog and labels. It currently contains Codex, Pi, Claude Code, OpenCode, Grok, Muse, DeepSeek Harness, Qwen Code, ZCode, Antigravity, Hermes Agent and MiMo Code. The operator can select several, including harnesses unrelated to the open draft. Show installed harnesses and explain any platform limitation on its row. The picker’s “execution host default” and user-configured command worker refer to host settings. [Orbmux project README](../../../README.md)
4. Install the selected harnesses and offer sign-in for each that needs it. For example, someone can install Codex and Pi on `buildbox`, authorize both, and keep Codex selected for the draft. Return to the draft with its prompt and model intact and the new host selected.

On later visits, selecting a configured host takes the operator straight back to the draft. Its host details offer the install picker again whenever the operator wants another harness.

### Sign in on the local machine

The harness starts its login on the worker. The operator completes the interactive steps in the local Orbmux terminal or browser. Show the host and harness together, for example **Sign in to Codex on buildbox**. Codex can supply a device code when that method is enabled, or use its SSH-forwarded browser callback. Pi can prompt for a provider and accept the returned code or redirect URL through the local terminal. Each harness uses its supported sign-in method and credential store under the remote user. [Codex headless sign-in](https://learn.chatgpt.com/docs/auth#login-on-headless-devices) · [Pi provider login](https://docs.pi.dev/latest/providers#authenticate-interactively)

The orb reports installation and readiness separately. An executable can be present while a login is pending. A harness with several backends reports which backend was checked when that affects readiness. An unverified setup is shown as unknown. Agents receive the status. Credentials and interactive login data stay in the harness’s authentication flow.

## See load and choose a machine

The **Hosts** dashboard includes every configured machine, including the local orb. **F3 Host** uses the same columns and measurements.

| Host | OS | Available RAM | Free SSD | CPU usage |
|---|---|---:|---:|---:|
| devbox | Ubuntu 24.04 | 2 GiB | 180 GiB | 12% |
| buildbox | Debian 12 | 12 GiB | 64 GiB | 48% |

Each orb samples its OS name and version, the OS estimate of available physical memory, space available to the worker on the workspace filesystem, and recent CPU usage across the whole machine. Use the session’s checkout volume when it is known. Report the measured path with the disk figure. Show the age of an offline host’s last sample and use a dash for a missing reading.

Extend the existing `GET /hosts` and `orbmux hosts` results and make the observations available through a session-scoped query for spawning agents. Include the stable host ID, online state, sample time, RAM and disk in bytes, CPU percentage and harness readiness. The parent can ask for hosts with Pi, compare RAM, then pass its chosen host ID to the child placement operation. The execution orb acknowledges the queued turn and reports any subsequent launch error on the child thread. The measurements describe current conditions, and each spawning agent judges them against its own workload.

### Start a child on a sibling worker

The spawning agent sees hosts from the session owner's point of view. If a laptop owns a session and manages both `buildbox` and `testbox`, an agent on `buildbox` can see that `testbox` has the required harness and more available RAM, then choose it for a child.

The agent sends its choice through its local orb to the session owner. The owner verifies the calling thread's membership and routes the request over its configured links to the selected worker. The worker queues the child's first turn in the same session and returns its `host/thread` address through the owner. If a reply is lost, the caller retries with the same placement request ID. If the owner or selected worker is unreachable, the caller receives an availability error.

## Switch hosts inside a draft

**F3** changes the target for a new prompt, an empty tmux thread tab or a reopened parked draft while its first turn is still unqueued. Show the selected host in the composer. **F4** parks the draft with that selection. **F5** sends it to the selected host directly. Choosing a host keeps the session, text, explicit harness and model. A draft using the host default resolves it on the target. An unavailable target or harness leaves the draft recoverable and shows the reason.

A parked draft already has a `host/thread` address, and a tmux reader can already point to it. Switching that draft must produce one runnable thread even if two clients send at once or a reply is lost. Preserve the reader, session membership and ability to resolve the old address to the eventual execution address. For older drafts whose original provider choice is unknown, keep the saved provider. New drafts retain whether the operator picked a specific harness or the host default.

On **F5**, the target checks its workspace and harness prerequisites. A known missing login or executable leaves the draft editable. For a harness whose readiness probe is inconclusive, allow an explicit send. The durable acknowledgment of the first queued turn commits the execution host. If that reply is lost, resolve the saved placement request before offering a retry or another host. A later provider error is visible on the resulting thread.

## Proposed implementation defaults

- **SSH config.** Store new OpenSSH `Host` entries in `~/.config/orbmux/ssh-hosts` by default, respecting `XDG_CONFIG_HOME`. Add one top-level `Include` for the file to the user’s SSH config when creating the first alias. Reuse existing effective aliases and preserve user-authored rules, keys and jump hosts. Store the alias reference and orb link settings with the active orb configuration. Use private, atomic config updates so concurrent adds and retries converge on one entry.
- **Connection and recovery.** Target the project's Linux and macOS workers on x86-64 and arm64. Let OpenSSH handle host-key, passphrase and MFA prompts on the operator's terminal. The parent daemon maintains the authenticated loopback tunnel. If reconnect requires interaction, mark the host offline and offer **Reconnect** locally. Reuse a compatible child linked to this parent and keep manual parent/child configurations usable. Surface conflicting identities or parentage before changing registration. Setup can resume after a partial install.
- **First-run choices.** Preselect the draft’s explicit harness if it needs installing. Allow an empty selection or a retry of an individual login. A fresh orb with no configured harness starts in a monitoring-only state. Prefer the draft’s harness for its initial default if ready, otherwise the first ready selection in picker order. Preserve existing orb defaults. Derive install and sign-in actions from each named harness’s supported mechanisms on the target platform.
- **Metrics and placement.** Start with a five-second sampling interval. Keep the picker selection stable across refreshes and keep the original timestamp when forwarding a descendant’s reading. Extend the existing routed placement operation and its request ID for safe retries. Give agent callers the host observations and placement access for their session, with operator credentials held by the orb.
- **Working directory.** Reuse the session’s checkout on the target when present. Otherwise use the target orb’s configured workspace, matching existing placement. Show the target directory before sending. Moving a draft transfers its prompt and settings. Existing cross-host Git handoff handles published revisions.

The implementation plan can choose the remote binary packaging, per-platform metric collectors, specific vendor install commands, and durable representation of draft redirects. An end-to-end check should add a host from a partly written draft, select multiple harnesses from the full picker, complete sign-in locally, and use the alias in regular SSH. For sibling placement, use a laptop-owned session and have a parent on `buildbox` discover and choose `testbox` from the same measurements shown in the TUI. Retry after a lost reply and verify that both attempts resolve to one child on `testbox` with one queued first turn.
