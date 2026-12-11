# First agent thread implementation plan

**Goal.** Create and name a session on buildbox, choose devbox for a Codex thread, rename the tab, and reopen it while the agent runs. See the same thread in the buildbox session and the devbox panel.

**Architecture.** A host process owns thread state and the provider connection. The Rust client reads that state and submits user actions. The dashboard on a parent reads the child's summaries. Every thread is addressed by its owning orb and thread ID.

**Tech stack.** The milestone uses Rust and tmux. Ratatui is a candidate for drawing the terminal grid. Choose the rendering library when implementing the views. SQLite is proposed for local state and Codex App Server over stdio for the first provider. The CLI, TUI, and host can be subcommands of one binary.

**Spec.** [Orbmux product design](../specs/2026-11-27-orbmux-design.md)

For parallel implementation, assign work from the [task briefs and effort estimates](2026-12-03-parallel-agent-tasks.md#assignment-queue). This milestone plan supplies the protocol references and hands-on acceptance scenario.

The session and workspace steps below record the original tmux-linked prototype. The current session lifecycle is described in the [Orbmux session design](../specs/2026-11-27-orbmux-design.md#orbmux-sessions-and-workspaces).

## Global constraints

The originating tmux session owns tab membership. The machine explicitly selected at thread creation owns the thread state and agent. Store the session host and stable session ID with the execution host and stable thread ID. Native session and window renames change display names. Closing a window detaches its view. The agent continues running until the user stops it or it exits. The default dashboard shows thread status and supports a round trip to the original tmux pane.

Codex is the proposed first adapter because the installed CLI exposes a structured protocol and the user already works with it daily. Claude Code and Pi are checks on the provider interface. Public plugin loading, dashboard replacement, the community store, and dynamic orb enrollment are subsequent milestones. Keep provider events separate from terminal rendering so this first adapter can be replaced.

## Provider evidence

| Provider | Work and completion | Input while work is underway |
| --- | --- | --- |
| Codex | `turn/started` begins work. Inspect the status in `turn/completed` to distinguish success, interruption, and failure. | Approval and user-input requests have request IDs. [Codex App Server](https://developers.openai.com/codex/app-server/) |
| Claude Code | Submitting a prompt starts work. A successful SDK result ends the turn. | The SDK's `canUseTool` callback can carry an approval or an `AskUserQuestion` request. [Agent loop](https://code.claude.com/docs/en/agent-sdk/agent-loop) · [User input](https://code.claude.com/docs/en/agent-sdk/user-input) |
| Pi | `agent_start` begins work. `agent_settled` marks the end of automatic work, including retries. Check cancellation and error details. | Blocking extension dialogs need a correlated response. Notifications can also arrive while work continues. [Pi 1.6.0 RPC](https://github.com/earendil-works/pi/blob/v1.6.0/packages/coding-agent/docs/rpc.md#run-lifecycle) · [Extension UI](https://github.com/earendil-works/pi/blob/v1.6.0/packages/coding-agent/docs/rpc-extension-ui.md) |

The installed Codex 0.171.0 schema confirms `turn/start`, `turn/started`, `turn/completed`, approval requests, and `item/tool/requestUserInput`. Evidence for this plan is protocol-level. A live agent run is an implementation acceptance step.

## Review focus

Test a parked idea with no provider process, an open approval while another provider event arrives, a provider exit with a request outstanding, a tmux client switching from a different window, and a child becoming unreachable after reporting a live thread.

## UX flows and UI wireframes

The [milestone backlog](../../tasks/first-agent-thread.md) tracks UX-01 and UX-02. These tasks can run alongside the thread lifecycle and Codex adapter work.

- [x] Map the keyboard paths between the editor, dashboard, thread reader, and composer. Record the focused pane and input mode after each action and include a remapped example. [Keyboard flows](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=5-36)
- [x] Wireframe the dashboard, reader, and composer in a narrow tmux split and a full window. Trace finding a waiting agent on devbox from buildbox, replying, parking a local idea, and returning to the starting pane. Use these wireframes for the terminal views in step 3. [Terminal wireframes](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=4-2)

## 1. Represent a thread independently of its window

**Files.** `Cargo.toml`, `src/main.rs`, `src/model.rs`, `src/model/lifecycle.rs`, `src/catalog.rs`, `src/store.rs`, `tests/thread_lifecycle.rs`, `tests/catalog_migration.rs`.

- [x] Test saving and reopening a parked idea with its selected orb, directory on that orb, originating session identity, title, and text. Rename the session and thread, then reopen by ID. Assert zero provider launches.
- [x] Apply provider events through `State::apply(turn_id, event)`. Map active work to `working...`, an open human request to `* Waiting for you`, a successful intermediate reply to `Turn finished`, a terminal provider failure to `Failed`, and a deliberate interruption to `Interrupted`. Keep the turn outcome, outstanding request IDs, and optional failure reason with the owning turn.
- [x] Persist task review on the owning orb. A submitted task result displays `Ready for review`. Verify that passing checks leave the result available for review and that the user’s **Accept** action on that result displays `Done` after reopening the thread.
- [x] Keep the current model name, effective effort, occupied context tokens, effective window limit, and any provider-reported percentage as independently optional readings for each provider thread. Cover two threads in the same session, including updates arriving for the background thread.
- [x] Test a successful turn, a mid-turn question, several pending requests, and a provider exit before completion. Streaming text preserves pending input. A failed turn closes its outstanding requests, retains its partial transcript, and reopens with its failure status and reason. Verify with `cargo test --test thread_lifecycle`.

## 2. Drive a conversation through the Codex adapter

**Files.** `src/provider/mod.rs`, `src/provider/codex.rs`, `src/provider/events.rs`, `src/server.rs`, `tests/codex_protocol.rs`, `tests/provider_events.rs`.

- [x] Test the adapter with a scripted stdio peer. It must initialize, start or resume a provider thread, start a turn, preserve the ordering of tool activity and streamed assistant text, and preserve the provider thread ID.
- [x] Map provider-reported model, effort, and current context occupancy into those readings. Distinguish cumulative token billing from occupied context. Test partial and unavailable reports, a model change with a different limit, and a smaller post-compaction reading. If the new occupancy or limit is unknown after a change, clear the invalidated figure until the provider reports it.
- [x] Route a new message after turn completion through `turn/start`. Route an answer to a pending request through its original request ID. Test that answering an approval sends no new turn and that declining sends the user's decision. Surface unsupported requests explicitly.
- [x] Hold the provider connection in the orb. Disconnect and reconnect a client during a turn and verify the new view receives the conversation and current status without launching a second process. Run `cargo test --locked --test codex_protocol --test provider_events`.

## 3. Exercise the interaction in tmux

**Files.** `src/ui/dashboard.rs`, `src/ui/thread.rs`, `src/tmux.rs`, `tmux/orbmux.tmux`, `tests/tmux_roundtrip.rs`.

- [ ] Render using the terminal foreground and background and reverse the selected row. At both widths, verify the exact text `working...`, `* Waiting for you`, `Turn finished`, `Failed`, `Ready for review`, and `Done`. Show a test failure during an active turn with its last activity time. Show key hints as plain text and leave the window list, pane borders, and status line to tmux.
- [x] Use a private tmux server for tests. From the native `prefix :` command prompt, run `new` and verify the empty session appears in Orbmux. Rename it with `prefix $` and check the label and stable identity. Bind `prefix a` to focus the dashboard and return to the saved pane for that client.
- [x] Use the configured tmux new-window shortcut (default `prefix c`) to choose an execution host in an Orbmux session. Require confirmation for local and remote choices, including a single available machine. Press `Esc` to return to the invoking pane without a thread or extra window. After success, open one tab in the originating session, with its composer focused and selected host visible. For a Git thread, reuse the feature’s shared worktree on that host by default. The initial directory comes from the invoking pane locally or the project directory remotely.
- [x] Rename the thread with native `prefix ,` from its window. Verify the title in the tmux window list, chat, dashboard, and a recreated tab. Create an ordinary shell window with `prefix :`, `new-window`, `Enter` and verify its rename affects only that window. Preserve the user’s accepted native names when synchronizing later updates.
- [x] With two sessions on the same tmux server, use native `prefix s`, select a session row, and press `Enter`. Check its active window and thread tabs. Switch back mid-turn and verify the same thread ID and provider process. Cancel the chooser with `q` and check the original pane. Exercise a customized chooser binding, sort order, and initial expansion.
- [x] Create a project workspace through `prefix w` and use `:new` to add two feature sessions. Switch to a second workspace and back during an agent turn. Check the last active session, the focused window, and the thread’s execution host. Rename one session and verify it stays in its project. From native `prefix s`, select a session in the other project and verify the active workspace follows. Check creation and cancellation on an empty list, a remapped shortcut, and ordinary tmux behavior outside Orbmux. [Workspace chooser tests](../../../tests/workspace_chooser.rs)
- [x] Repeat the dashboard round trip with prefix `Ctrl+a` and the dashboard action rebound to `F2`. Verify the help and inline hints show `Ctrl+a F2`, a configured tmux pane-navigation binding still selects the adjacent tmux pane, and typing `a` or `c` in the composer inserts text. Remap the new-window key and verify the picker follows that key inside Orbmux sessions and the original binding still runs outside them.
- [ ] Show the thread status beside its name. Selecting a local session returns to its active tmux window. Selecting a thread opens its pending question, approval, or submitted result in navigation mode. An ordinary thread opens at the latest update. Test reopening a failed thread into its existing window and recreating its view after that window closes. Show the last available messages and the provider's explanation when supplied.
- [ ] Exercise the standalone chat with a multi-turn conversation at full and narrow widths. Wrap the transcript, stream the current reply, and preserve the reader's position when they scroll back. Group consecutive tool actions into an expandable summary. An interrupted turn retains its partial reply and displays its outcome.
- [ ] Keep model, effort, and context beside the composer at both widths and in reader mode. Display each available count with its units. Derive percent used only from known occupied tokens and a positive limit, or display a percentage the provider explicitly reports. Switch threads and check each footer, including one whose provider omits effort and context.
- [ ] Read the effective tmux styles for the viewing session and pane. Use `pane-active-border-style` and `window-status-current-style` as restrained accents. Open the same thread under the reference grayscale tmux theme and an alternate theme with a colored active border. Check that the prompt follows each theme and that the speakers and thread status are legible in both.
- [ ] Press `i` to compose in place with the latest answer visible. Walk through a provider question and an approval using their supported choices or text field and verify the original request ID receives the response. Sending a follow-up after completion opens the next turn in the same chat.
- [ ] Run `cargo test --test tmux_roundtrip`. Acceptance includes starting from Neovim in a different window and returning to its exact pane.

## 4. Show the same thread on a parent

**Files.** `src/hosts.rs`, `src/server.rs`, `tests/host_tree.rs`, `tests/tmux_roundtrip.rs`.

- [x] Run independent orbs with separate state directories and loopback HTTP endpoints. Configure directed test links from laptop to buildbox and from buildbox to devbox.
- [ ] Use a preconfigured SSH tunnel for the two-machine trial in hands-on acceptance.
- [x] In a buildbox session, choose devbox and open one thread tab. Verify the same ID, execution host, and status in the session and devbox panel, including `Failed` when the provider reports a failure. Repeat with a local buildbox thread. On devbox the picker offers only devbox in this topology. Disconnect devbox while the picker is open and verify it cannot start work on a substitute host. Reconnect and retry creation without duplicating the thread or tab.
- [x] Disconnect devbox with a working thread and keep its last reported status and last contact time. Reconnect and refresh the same row.
- [x] Run `cargo test --locked --test host_tree`, followed by the full suite. The configured links enforce one parent and reject cycles. Editable enrollment and reparenting remain follow-up work.

## Session management follow-up

- [x] Persist archive state with the owning session ID. Archive and restore a session containing local and remote threads and reconnect both clients. Verify that event delivery continues and the active list, archived list, and running processes agree on each host.
- [ ] Test default cancel, then confirm deletion of one session containing an agent, editor, and shell on its owning host. Verify that the managed agent stops, the entire target tmux session closes, its Orbmux threads and history are deleted, and a second session remains usable. Interrupt and retry deletion by stable identity. Recreate a session with the same name before replaying a confirmation and verify that it survives. Stale dashboard snapshots must not revive deleted history.
- [ ] Include a remote member thread and a separate session with a thread on the same execution host. Confirm that only the member thread is stopped and deleted there. Exercise a missing execution host, partial completion, and a newly confirmed retry against the same IDs.

## Hands-on acceptance

On buildbox, use `Ctrl+b` then `:`, type `new`, and press `Enter`. Rename the session with `prefix $`. From its Neovim window, press `prefix c`, choose devbox, and park an idea. Rename the tab with `prefix ,`. Reopen it under the new title, send a prompt using Codex, and close the tab mid-turn. Verify that devbox keeps the agent running. Return through the buildbox dashboard, read the answer, press `i` to reply, and observe a second turn. Check that both the feature session and devbox panel show `Turn finished` after an intermediate reply, and `* Waiting for you` for a scripted approval. When the agent submits its task result, inspect it on buildbox, choose **Accept**, and verify the transition from `Ready for review` to `Done` on both dashboards. In the scripted failure case, verify `Failed` on both dashboards and open the conversation to read the partial answer and failure reason.

Use a scripted thread reporting 32,000 occupied tokens and a 128,000-token limit. Verify 25% used while composing, then report 16,000 occupied tokens after compaction and check that the percentage falls. Open a second thread that supplies only its model name. Verify its footer marks effort and context unavailable, then switch back and check the first thread’s updated reading in a narrow pane.

### ORB-07 acceptance record · 2026-12-04

- [x] **Scripted two-orb run on `archpc`.** `cargo test --locked --test first_thread_e2e` passed with separate buildbox and devbox processes on loopback, a private tmux server and a scripted Codex App Server. From Neovim in the renamed buildbox session `Callback work`, the operator chose devbox, parked the draft, renamed its tab `Callback check` and reopened it to send. Closing the tab during streaming and reopening it preserved the active turn and its single provider process on devbox’s `callback` branch.
- [x] **Observed on both dashboards.** The thread showed `Turn finished`, `* Waiting for you`, `Failed`, `Ready for review` and `Done` in the buildbox feature session and in the devbox host panel viewed from either orb. The failed turn reopened with its partial reply and failure reason. Accepting the displayed revision on buildbox recorded that result ID on devbox. Each background transition left the editor focused with no tmux message or alert. The final dashboard shortcut returned to the original pane ID and unsaved buffer.
- [x] **Context readings.** The composer showed 25% used at 32,000 of 128,000 tokens. After switching to a model-only thread with unavailable effort and context, the original reader showed 16,000 of 128,000 tokens and 12.5% used in a narrow split.
- [ ] **Live buildbox and devbox with authenticated Codex.** From `archpc`, noninteractive SSH to each host returned `Could not resolve hostname`. The configured local orb has no child hosts. The live transitions and pane return are pending.
