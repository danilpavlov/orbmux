# Orbmux parallel implementation tasks

Four agents can start today in the same checkout. Give one agent each of **ORB-01a** (thread state), **ORB-02a** (Codex transport), **ORB-04a** (terminal views), and **ORB-13a** (Git worktrees). Each has its own files and test target. The first end-to-end result to demonstrate is a manual task that stays `Ready for review` across a restart until the user accepts it.

The execution orb owns thread state and the provider process. A feature session owns its membership, the viewing tmux client owns navigation, and A2A carries messages between orbs. Start from the existing Rust 2024 binary, Rust 1.89, Tokio, serde and the atomic JSON store. The product behavior and reference screens are in the [design](../specs/2026-11-27-orbmux-design.md), [feature backlog](../../tasks/first-agent-thread.md) and [tmux wireframes](../../wireframes/sessions-and-workspaces.html).

## Assignment queue

Each row is one assignment. Dependencies refer to a **finished, tested brief** in this table. Suffixes split a backlog item so an agent can begin before the whole feature is integrated. `default` uses the coding session’s usual reasoning effort. Set Codex effort to **`ultra`** for the five rows marked below. These settings apply to the implementers.

| Brief | Deliverable | Start after | Codex effort |
| --- | --- | --- | --- |
| [ORB-01a](#orb-01a) | Per-thread lifecycle and versioned result submissions | — | `default` |
| [ORB-02a](#orb-02a) | Codex App Server stdio transport | — | `default` |
| [ORB-04a](#orb-04a) | Dashboard rows and thread views from fixtures | — | `default` |
| [ORB-13a](#orb-13a) | Git checkout discovery, creation and revision verification | — | `default` |
| [ORB-14](#orb-14) | Accept an exact result through the CLI | ORB-01a | `default` |
| [ORB-01b](#orb-01b) | Migrate the single-thread store to a durable session and thread catalog | ORB-01a | `ultra` |
| [ORB-02b](#orb-02b) | Translate live Codex events and actions | ORB-01a, ORB-02a | `default` |
| [ORB-04b](#orb-04b) | Connect the interactive views to the owning orb | ORB-01b, ORB-02b, ORB-04a, ORB-14 | `default` |
| [ORB-03](#orb-03) | Supervise concurrent threads and recover interrupted runs | ORB-01b, ORB-02b | `ultra` |
| [ORB-16a](#orb-16a) | A2A transport and durable message receipts | ORB-01b | `default` |
| [ORB-13b](#orb-13b) | Bind feature threads to checkouts and hand off commits | ORB-03, ORB-13a | `default` |
| [ORB-05](#orb-05) | Native tmux session, thread picker and pane return | ORB-03, ORB-04b | `default` |
| [ORB-06](#orb-06) | Remote placement and parent dashboard summaries | ORB-03, ORB-04b | `default` |
| [ORB-11](#orb-11) | Bounded Autopilot controls and manual takeover | ORB-03, ORB-04b | `default` |
| [ORB-07](#orb-07) | First-thread acceptance on buildbox and devbox | ORB-05, ORB-06, ORB-13b | `default` |
| [ORB-08](#orb-08) | Archive and restore a whole session | ORB-06 | `default` |
| [ORB-12](#orb-12) | Per-client project workspace navigation | ORB-05, ORB-06 | `default` |
| [ORB-15](#orb-15) | Public reviewer plugin interface | ORB-04b, ORB-13b, ORB-14 | `default` |
| [ORB-10](#orb-10) | Explicit pairs and attributed questions and findings | ORB-06, ORB-16a | `default` |
| [ORB-09](#orb-09) | Coordinated session deletion and partial-failure recovery | ORB-05, ORB-08 | `ultra` |
| [ORB-16b](#orb-16b) | Automatic teammate status and reconnect | ORB-10, ORB-16a | `ultra` |
| [ORB-17](#orb-17) | Reproducible teammate test requests and reports | ORB-11, ORB-13b, ORB-16b | `default` |
| [ORB-18](#orb-18) | Bounded automatic repair and retest | ORB-17 | `ultra` |

**Copy into an agent session**, substituting any ready brief ID for ORB-01a.

> Implement ORB-01a from `docs/superpowers/plans/2026-12-03-parallel-agent-tasks.md`. Read the shared contracts and your brief. Use its assigned files and start with its failing test. Coordinate shared wiring with the integration owner. Return the changed paths, exact test command and result, and the interface the next agent can use.

## Working in parallel

- Use the current shared checkout. At planning time the Rust crate, examples and tests are present locally and untracked. A worktree created from the current committed HEAD alone would omit them. A coding agent on a second machine needs a common committed baseline containing those files.
- Name one integration owner when dispatching. The ORB-01a agent can do this alongside its brief. That owner edits the shared entry points `src/main.rs`, `src/server.rs`, `src/config.rs`, `Cargo.toml`, `Cargo.lock` and parent module declarations. They also coordinate subsequent changes to `src/model.rs`, including new `Control` variants. Each feature owner supplies the calls, routes or declarations their code needs. Queue those small edits individually, and close an integrated brief after its normal entry point passes. Later UI actions, provider adapters and host services go in the owning brief’s files.
- The crate has no `src/lib.rs`. The three standalone first-wave tests can import their real module directly, e.g. `#[path = "../src/provider/codex.rs"] mod codex;` in `tests/codex_protocol.rs`. This lets them run before main registers a module. Give every integration test its own temp directory, sockets, Git repos and private tmux server as applicable.
- For each brief, add the specified regression, observe the intended failure, implement, and rerun its verification. Commands below name prospective test targets. At handoff, also run `cargo test --locked`, including the existing `tests/two_hosts.rs`. Keep the feature checkbox open until all its briefs and the applicable user-facing checks in the backlog pass.

## Shared contracts

- A session key is the pair `(session_host, session_id)`. A thread key is `(execution_host, thread_id)`. Hosts and IDs are strings on the wire. Display names, native tmux handles, provider thread IDs, paths and branches are separate fields. Keep existing `orb/thread` addresses usable. A remote summary or action carries both the session and execution identity.
- ORB-01a owns the serializable thread summary. ORB-04a fixtures may use this example immediately. Times are Unix seconds. Context counts are tokens, and a supplied percentage is on a 0–100 scale. Missing readings use null. A pending decision has a `kind` of `question` or `approval`, its `turn_id`, its original JSON string or number `id`, and its `text`. A submitted result has its own UUID.

  ```json
  {"session_host":"buildbox","session_id":"s1","session_name":"oauth","execution_host":"devbox","thread_id":"t1","thread_name":"Callback","provider":"Codex","status":"working","activity":"Running callback tests","activity_at":42,"pending_request":null,"result_id":null,"model":null,"effort":null,"context_used":0,"context_limit":128000,"context_percent":null}
  ```

- The execution orb derives status from the current turn, outstanding human request and current result. A successful intermediate turn yields `Turn finished`. Explicit submission creates a durable result ID and yields `Ready for review` in manual and Autopilot modes. It stays there until the user accepts that version or requests further work. Reviewer findings, peer evidence and passing tests attach to a result or attempt by ID. Only the authenticated user can accept. Status reports never answer a human request or start a turn.
- Feature teammates on one execution host default to one worktree. Between hosts, code travels by repository, fetchable ref and exact commit. Test artifacts can travel by attachment or accessible versioned reference. A2A activity can arrive before code is committed. Background activity updates existing dashboard rows silently and leaves the user's focus in place.

| Stored status | Dashboard and thread label |
| --- | --- |
| `parked` | `Parked` |
| `working` | `working...` |
| `waiting_for_you` | `* Waiting for you` |
| `turn_finished` | `Turn finished` |
| `failed` | `Failed` |
| `interrupted` | `Interrupted` |
| `ready_for_review` | `Ready for review` |
| `done` | `Done` |

## Thread, provider, view and Git briefs

### ORB-01a

**Own** `src/model.rs`, new `src/model/lifecycle.rs` and its unit tests. Extend `State::finish` and keep the current worker report format. Expose `State::summary(&self) -> ThreadSummary` with the shared JSON shape for the client. Persist the identity fields above, turn ID, outstanding question/approval, latest activity, partial transcript, readings and submitted result. Correlate events with their turn. Replaying a submission returns the same result ID. A revised submission receives a new ID. A late event for a replaced goal stays in its turn history.

- [x] Add `lifecycle` cases for a parked unsent draft, deltas before and after an approval, input for a different request, intermediate success, interruption, provider failure with partial text, and manual `Outcome::Done` with Autopilot off.
- [x] Verify that a round trip through serde preserves the pending decision and the current result. Load a prototype state without the new fields. A late completion cannot replace a newer goal’s result. Run `cargo test --locked --bin orbmux lifecycle`.

### ORB-02a

**Own** new `src/provider/codex.rs`, `tests/codex_protocol.rs` and `tests/fixtures/codex_stdio.py`. Expose a stdio connection that starts a chosen executable in a supplied directory, sends requests, yields incoming notifications and server requests, and answers a request using its original ID. Use the installed `codex app-server generate-json-schema` output as the wire reference. ORB-02b owns domain event translation.

- [x] Drive initialize/initialized, thread start and resume, turn start, interleaved text and approval, follow-up, failed turn and process exit against a scripted child. Match responses by ID while notifications keep flowing.
- [x] Split a JSON line across reads, interleave two requests, and exit with an outstanding request. The caller gets the right responses and a terminal error without hanging. Run `cargo test --locked --test codex_protocol` without a live account.

### ORB-04a

**Own** new `src/ui/dashboard.rs`, `src/ui/thread.rs` and `tests/dashboard_rows.rs`. Render the shared projection and fixture transcripts at a supplied width, time and viewing-client theme. Keep UI input types local to these modules until ORB-04b supplies the adapter. Use the [harness examples](../../wireframes/agent-harness.html).

- [x] Render the eight literal status labels from the design in session and host rows. At wide and narrow widths keep the task and status legible. Show activity age, test failure during active work, pending input, review anchor and a partial failed reply.
- [x] Exercise monochrome and a second theme, expandable tool output, a scrolled transcript, inline reply/approval, two threads with different readings, zero usage and missing values. With 32,000 of 128,000 tokens show 25% and allow a lower post-compaction value. Run `cargo test --locked --test dashboard_rows`.

### ORB-13a

**Own** new `src/worktrees/git.rs` and `tests/git_worktrees.rs`. Expose checkout discovery from any subdirectory, reuse of an existing checkout, explicit creation with a chosen branch/base, and verification of a fetchable `(repository, ref, commit)`. Return `Checkout { root: PathBuf, branch: Option<String> }`, using `None` for detached HEAD. ORB-13b owns feature association and agent launch.

- [x] Use temporary Git repositories and a bare remote. Verify a path containing spaces, checkout reuse with dirty files, a new worktree at the chosen base, a conflicting branch, and a non-Git starting directory.
- [x] Stage a change, leave a later edit unstaged, then publish only the commit. Advance the ref and verify that the receiver still tests the announced commit if reachable. An unavailable commit produces a clear error and the receiver’s dirty checkout survives both cases. Run `cargo test --locked --test git_worktrees`.

## First working thread

### ORB-14

**Own** new `src/model/review.rs` and `tests/manual_review.rs`. Add `orbmux -c FILE accept RESULT_ID` via the existing authenticated `POST /control` with `{"action":"accept","result_id":"…"}`. The operation records which result was accepted. Repeating it for that same current result succeeds without another transition. A stale result ID leaves the current result untouched. The existing `status` command exposes the current result ID and state.

- [x] Through the binary, use a scripted worker with Autopilot off. Send a prompt, submit a result, restart the orb, observe `Ready for review`, accept that result, and restart again to see `Done`. Check that queued peer evidence leaves it reviewable. Exercise a revised result, stale and repeated accepts, and a peer credential attempting the action. Run `cargo test --locked --test manual_review`. ORB-04b adds the dashboard action and ORB-07 checks both hosts.

### ORB-01b

**Own** `src/store.rs`, new `src/catalog.rs` and `tests/catalog_migration.rs`. Introduce create, list, lookup and rename by the stable keys. Persist parked drafts and feature membership. A host can have an unpaired thread and multiple threads per session. Preserve the single configured thread as the default for old CLI commands and config files. Accept `--thread ORB/ID` when a client targets another thread.

- [x] Migrate a copy of the old `state.json` including the configured pair, inbox, undelivered outbox, seen IDs, Autopilot, history and a saved active turn. Open twice, simulate a failed write, then retry. Both the lock and the atomic write-before-acknowledgment guarantee must survive migration.
- [x] Prove equal display names on different hosts stay distinct and renaming either label preserves IDs and history. Run `cargo test --locked --test catalog_migration` and the original two-host test. **`ultra`** covers preserving durable messages, receipt IDs and pending work across a retryable migration.

### ORB-02b

**Own** new `src/provider/events.rs`, the provider interface in `src/provider/mod.rs`, and `tests/provider_events.rs`. Translate the transport into turn-scoped lifecycle events, request replies and follow-ups. Expose an explicit result-submission operation to Codex, for example a host-provided `orbmux_submit_result` tool. Keep ordinary final text available as an intermediate reply. Preserve the existing command worker as a selectable adapter.

- [x] Replay text, questions, approve/decline, success, failure, interruption and explicit submission. Persist a stable submission ID on duplicate delivery. Check provider-reported model, effective effort, zero/partial context, model changes and compaction. Clear readings invalidated by a model change and measure occupied context separately from cumulative token billing. Run `cargo test --locked --test provider_events`.

### ORB-04b

**Own** new `src/ui/client.rs` and `tests/thread_client.rs`. Wire `orbmux -c FILE dashboard` and a thread view addressed by execution host and thread ID to the real state and control APIs. Implement park/send, follow-up, correlated inline decisions and **Accept** through ORB-14. Prefer an open request, then a reviewable result, then the latest update when opening the reader.

- [x] With a scripted provider, compose and park without starting it, send, scroll back during a stream, decide a request once and accept a result. Close the dashboard, cause an approval, failure and submission on different threads, then reopen and read each row. Run `cargo test --locked --test thread_client`. ORB-05 and ORB-07 cover actual focus in tmux.

### ORB-03

**Own** new `src/runtime.rs`, existing `src/worker.rs` where worker launch changes, and `tests/provider_lifetime.rs`. Replace the single blocking turn loop with execution-host supervision keyed by thread ID. Claim one turn durably before launch. Release the store lock before provider I/O. Detach a client independently of stopping the provider, and persist the provider thread identity for resume.

- [x] Block thread A inside the fake provider and complete thread B. Race two starts for A, close and reopen both clients, and count processes and turns. Simulate a user stop, a provider crash and an orb restart mid-turn. Preserve partial output and distinguish each stop reason. Recovery must avoid automatically repeating the interrupted work. Run `cargo test --locked --test provider_lifetime`. **`ultra`** covers concurrent starts, partial external effects and crash recovery.

### ORB-13b

**Own** new `src/worktrees/feature.rs` and `tests/feature_checkouts.rs`. Save one default checkout per session key and execution host. Resolve the launch directory for both provider adapters. An explicit private checkout belongs to its thread. Expose host, branch and actual path on reopening. Supply the commit reference used by remote test requests.

- [x] Race two first launches from different panes. Both use one local worktree and see an uncommitted edit. A third thread explicitly uses another branch, and a fourth still gets the default. Test the non-Git fallback, reopen each thread, and verify that a second host obtains only the announced commit. Run `cargo test --locked --test feature_checkouts`.

## Dashboard, sessions and workspaces

### ORB-05

**Own** new `src/tmux.rs`, `tmux/orbmux.tmux` and `tests/tmux_roundtrip.rs`. Track native session/window creation and renames. Implement the configurable dashboard toggle and host picker, with explicit confirmation even for one host. Record the return pane per viewing client. Leave ordinary shells, native session switching and composer text entry on their configured bindings.

- [x] On a private tmux server, exercise `prefix : new`, session/window renames, chooser cancel, disconnect before confirmation, dashboard round trip from an editor pane and tab reuse after reopen. Drive the picker from a scripted host list while ORB-06 implements discovery. Exercise a custom prefix, `prefix s`, two clients and a plain shell window. Assert current pane and window count as well as labels. Run `cargo test --locked --test tmux_roundtrip`.

### ORB-06

**Own** new `src/hosts.rs` and `tests/host_tree.rs`. Route placement and user actions to the chosen execution orb. Return the same thread summary in the owning feature session and the execution-host panel. Cache last contact and status for an offline descendant. Enforce one parent and acyclic links.

- [x] Use three local orb processes in a chain. Verify picker scope at each level, same-named threads on different hosts, disconnect before creation, offline mid-turn, and refresh by ID on reconnect. A remote approval or **Accept** acts on the intended thread and version. Run `cargo test --locked --test host_tree`.

### ORB-07

**Own** new `tests/first_thread_e2e.rs` and the live acceptance record in the [first-thread milestone plan](2026-11-27-first-agent-thread.md#hands-on-acceptance). Combine the private tmux server, two orbs and scripted provider for CI. Use the actual buildbox/devbox and Codex for the live check when available.

- [x] Start in a buildbox editor pane. Choose devbox, park, rename, send, close mid-turn, reopen, reply and accept. Verify the same thread on both dashboards through an intermediate success, a pending approval, a failure and a result awaiting acceptance. Assert no focus change, tmux message or alert during background changes. Run `cargo test --locked --test first_thread_e2e`.
- [ ] Record the live hosts, observed transitions and pane return. If host access or credentials are missing, record the scripted result and leave the live checkbox open.

### ORB-08

**Own** new `src/sessions/archive.rs` and `tests/archive_session.rs`. Add archive/restore by session key through the dashboard, with the owner publishing membership and status changes to parents.

- [x] Archive a session with active local and remote threads, advance one while archived, restart the dashboard client, then restore. Assert identical thread IDs, the same running processes, intact transcripts and updated status. Run `cargo test --locked --test archive_session`.

### ORB-09

**Own** new `src/sessions/delete.rs` and `tests/delete_session.rs`. Snapshot the target session ID, thread IDs and affected hosts for explicit confirmation. Show the host, name, thread count and whole-window impact with Cancel selected. Track acknowledged deletion steps durably on the owner.

- [x] On private test servers, cancel once, confirm once, lose one execution host partway and restart the owner. Show outstanding work and require fresh confirmation on retry. Redelivery is idempotent. Reuse the original display name and prove its new session, panes and unrelated checkouts survive. The confirmed session's agents, history and native tmux session are removed. Run `cargo test --locked --test delete_session`. **`ultra`** covers destructive operations that can succeed on only some hosts.

### ORB-12

**Own** new `src/workspaces.rs` and `tests/workspace_chooser.rs`. Use stable session IDs for workspace membership and remember the active project per viewing client. Wire the configurable `prefix w` chooser through the integration owner. Preserve native `prefix s` on the attached server.

- [x] With two clients, create a named empty workspace, create and rename two native sessions, cancel a new workspace, restore the last active session/window, then pick another project's session natively. Check unassigned sessions and an ongoing remote turn. Run `cargo test --locked --test workspace_chooser`.

## Agent collaboration and independent review

### ORB-16a

**Own** new `src/a2a/transport.rs` and `tests/a2a_transport.rs`. Implement the A2A binding and advertised streaming capability for the pinned protocol. Provide task lookup, subscription and addressed message exchange to the other collaboration briefs. Reuse durable delivery IDs and retry state. Keep the configured prototype peer endpoint working during adoption. [A2A 1.0 specification](https://a2a-protocol.org/v1.0.0/specification/)

- [x] Use a scripted A2A peer to verify actual wire envelopes, task/context/message IDs, streaming status events and completed task lookup. Drop the acknowledgment, restart and redeliver. The receiver persists the message once before acknowledging it. Use separate peer and user credentials. Run `cargo test --locked --test a2a_transport`.

### ORB-10

**Own** new `src/a2a/pairs.rs` and `tests/pair_threads.rs`. Implement explicit pair/unpair from the dashboard by execution host and thread ID. Authorize directed questions and findings between pairs, including across features. Expose pair membership to ORB-16b. Attribute the sender in the transcript and retain undelivered messages.

- [x] Send a question with both views closed. Drop the link, replay the same delivery and receive one finding. Test an unrelated sender, unpair, peer-reply depth and a peer reply received during a human approval. Run `cargo test --locked --test pair_threads`.

### ORB-11

**Own** new `src/model/autopilot.rs` and `tests/autopilot_controls.rs`. Extend the current scheduler and expose its goal, directive, cadence, remaining turns and stop reason in the thread. Count each scheduled or peer-started turn once against the active goal. Keep manual takeover and user decisions effective during a running turn.

- [x] Advance a controlled clock, queue a peer reply during takeover, exhaust the allowance and replace a goal before a late reply arrives. Exercise repeated progress, provider failure and goal submission. Verify scheduled work stops at `Ready for review`. Run `cargo test --locked --test autopilot_controls`.

### ORB-15

**Own** new `src/plugins/review.rs` and `tests/reviewer_plugin.rs`. Expose public operations to list/read submitted results and attach a named finding by thread and result ID. Include the execution host and checkout context for testing. Render attached reports from the result detail. The user action in ORB-14 remains the sole acceptance path.

- [x] Use an independent fixture plugin through the public interface. Attach passing and failing findings, revise the result, and deliver a late finding for the old version. Check attribution and that the new version still awaits acceptance. Repeat manual review with the plugin absent. Run `cargo test --locked --test reviewer_plugin`.

### ORB-16b

**Own** new `src/a2a/status.rs` and `tests/teammate_status.rs`. Derive subscriptions from the union of stable feature membership and explicit pairs. Push the latest report to joining teammates and subsequent activity changes to their agent context, including during a running turn and while views are closed. Record the active task reference, sender, activity and report time. Refresh membership on reconnect and use `GetTask` if the task finished offline.

- [x] Run three threads on two hosts. Observe an unpaired thread's already-running scripted provider receive a teammate's activity. A joining agent gets the latest reports automatically. Check one update across overlapping grants, zero added turns or budget consumption and an intact pending human approval. Exercise task replacement, a terminal update during disconnection and revocation of the last grant while offline. An unrelated session receives nothing. Run `cargo test --locked --test teammate_status`. **`ultra`** covers overlapping authorization, replay ordering and delivery into a live turn.

### ORB-17

**Own** new `src/a2a/test_requests.rs` and `tests/teammate_tests.rs`. A feature teammate can request a test without a pair. Carry request and attempt IDs, revision or build, suite/command, setup, expected behavior and artifact attachments or accessible versioned references. Ask for missing inputs on the same request. Deliver an attributed report with tested revision, checks, outcome and relevant failure output.

- [x] Use two unpaired feature teammates. Withhold a fixture and verify zero test starts. Supply it, disconnect after delivery and replay. Verify one execution on the intended revision, normal approval and peer bounds, and one correlated report. Also cover a same-host dirty shared worktree and an unrelated thread requesting the same test. Run `cargo test --locked --test teammate_tests`.

### ORB-18

**Own** new `src/a2a/repair.rs` and `tests/repair_retest.rs`. A new failure for the current attempt queues one repair on the requesting orb. Reuse the original request, check and expectation, assign a new attempt, and publish the revised commit and artifacts for the tester. Persist the report, attempt transition and queued work consistently. Enforce peer bounds on both hosts and charge each participating thread’s turns against its active Autopilot allowance when present.

- [x] Fail revision A, automatically fix on buildbox, retest revision B on devbox, pass and submit the completed task for review. Replay A’s failure and B’s success across a restart and observe zero extra turns. Race duplicate failures against manual takeover. Cover exhausted budget, pending approval and no progress, retaining the last failure and stop reason on existing rows. Only accepting the submitted result shows `Done`. Run `cargo test --locked --test repair_retest`. **`ultra`** covers stale evidence, racing deliveries and bounded retries across both orbs.

## Review focus

| Condition to reproduce | Evidence to collect |
| --- | --- |
| A manual result is submitted twice, then superseded | ORB-01a and ORB-14 retain the right result ID through restart and reject a stale acceptance. |
| Two threads start while one provider is stalled | ORB-03 completes the second independently and observes only one active turn per thread. |
| A published ref moves while the receiver has a dirty checkout | ORB-13a verifies the announced commit or reports it unavailable and preserves local edits. |
| A peer finishes or loses membership while disconnected | ORB-16b refreshes permissions before replay and restores the authorized final status once. |
| The same failed attempt arrives after a passing retest | ORB-18 preserves the newer result and both agents' remaining turns. |
