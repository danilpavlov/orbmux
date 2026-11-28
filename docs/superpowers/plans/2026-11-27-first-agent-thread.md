# First agent thread implementation plan

**Goal.** Run a Codex conversation on devbox, show whose turn it is in Orbmux, close and reopen its tmux window, and see the same thread under devbox on its parent, buildbox.

**Architecture.** A host process owns thread state and the provider connection. The Rust client reads that state and submits user actions. The dashboard on a parent reads the child's summaries. Every thread is addressed by its owning orb and thread ID.

**Tech stack.** The milestone uses Rust and tmux. Ratatui is a candidate for drawing the terminal grid. Choose the rendering library when implementing the views. SQLite is proposed for local state and Codex App Server over stdio for the first provider. The CLI, TUI, and host can be subcommands of one binary.

**Spec.** [Orbmux product design](../specs/2026-11-27-orbmux-design.md)

## Global constraints

Thread creation belongs to the host where the user presses `prefix b`. A window closing detaches its view. The agent continues running until the user stops it or it exits. The default dashboard shows thread status and supports a round trip to the original tmux pane.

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

**Files.** `Cargo.toml`, `src/main.rs`, `src/thread.rs`, `src/store.rs`, `tests/thread_lifecycle.rs`.

- [ ] Test saving and reopening a parked idea with its owning orb, directory, feature session, and text. Assert zero provider launches.
- [ ] Define `Thread::apply(event: ProviderEvent)`. Map active work to `working...`, open input or a successful completion to `* Waiting for you`, a terminal provider failure to `Failed`, and a deliberate interruption to `Interrupted`. Keep the turn outcome, outstanding request IDs, and optional failure reason with the owning turn.
- [ ] Test a successful turn, a mid-turn question, several pending requests, and a provider exit before completion. Streaming text preserves pending input. A failed turn closes its outstanding requests, retains its partial transcript, and reopens with its failure status and reason. Verify with `cargo test --test thread_lifecycle`.

## 2. Drive a conversation through the Codex adapter

**Files.** `src/provider/mod.rs`, `src/provider/codex.rs`, `src/orb.rs`, `tests/codex_protocol.rs`.

- [ ] Test the adapter with a scripted stdio peer. It must initialize, start or resume a provider thread, start a turn, preserve the ordering of tool activity and streamed assistant text, and preserve the provider thread ID.
- [ ] Route a new message after turn completion through `turn/start`. Route an answer to a pending request through its original request ID. Test that answering an approval sends no new turn and that declining sends the user's decision. Surface unsupported requests explicitly.
- [ ] Hold the provider connection in the orb. Disconnect and reconnect a client during a turn and verify the new view receives the conversation and current status without launching a second process. Run `cargo test --test codex_protocol`.

## 3. Exercise the interaction in tmux

**Files.** `src/ui/dashboard.rs`, `src/ui/thread.rs`, `src/tmux.rs`, `tmux/orbmux.tmux`, `tests/tmux_roundtrip.rs`.

- [ ] Render using the terminal foreground and background and reverse the selected row. At both widths, verify the exact text `working...`, `* Waiting for you`, and `Failed`, including the three literal periods and leading asterisk. Show key hints as plain text and leave the window list, pane borders, and status line to tmux.
- [ ] Use a private tmux server for tests. Bind `prefix b` to create a composer in the originating session and directory. Bind `prefix a` to focus the dashboard and return to the saved pane for that client.
- [ ] Repeat the dashboard round trip with prefix `Ctrl+a` and the dashboard action rebound to `F2`. Verify the help and inline hints show `Ctrl+a F2`, a configured tmux pane-navigation binding still selects the adjacent tmux pane, and typing `a` or `b` in the composer inserts text.
- [ ] Show the thread status beside its name. Selecting a local session returns to its active tmux window. Selecting an existing conversation opens it at the latest update in navigation mode. Test reopening a failed thread into its existing window and recreating its view after that window closes. Show the last available messages and the provider's explanation when supplied.
- [ ] Exercise the standalone chat with a multi-turn conversation at full and narrow widths. Wrap the transcript, stream the current reply, and preserve the reader's position when they scroll back. Group consecutive tool actions into an expandable summary. An interrupted turn retains its partial reply and displays its outcome.
- [ ] Press `i` to compose in place with the latest answer visible. Walk through a provider question and an approval using their supported choices or text field and verify the original request ID receives the response. Sending a follow-up after completion opens the next turn in the same chat.
- [ ] Run `cargo test --test tmux_roundtrip`. Acceptance includes starting from Neovim in a different window and returning to its exact pane.

## 4. Show the same thread on a parent

**Files.** `src/orb/http.rs`, `src/orb/children.rs`, `tests/parent_visibility.rs`.

- [ ] Run two independent orbs with separate state directories and loopback HTTP endpoints. Configure one directed test link, buildbox to devbox. Use a preconfigured SSH tunnel for a two-machine trial.
- [ ] Start a thread on devbox. Assert buildbox shows the same thread ID, owner, and status inside the devbox panel, including `Failed` when devbox reports a provider failure. Verify devbox shows only its own subtree. Disconnect a child with a working thread and keep its last reported status with the child's last contact time. Reconnect and refresh the same row.
- [ ] Run `cargo test --test parent_visibility`, followed by the full suite. Treat this fixed two-orb test as the first cross-host milestone. General tree enrollment, reparenting, and cycle checks require a separate design before offering editable links.

## Session management follow-up

- [ ] Persist archive state with the owning session ID. Archive and restore from the parent and reconnect both clients. Verify that event delivery continues and the active list, archived list, and running processes agree on each host.
- [ ] Test default cancel, then confirm deletion of one session containing an agent, editor, and shell on its owning host. Verify that the managed agent stops, the entire target tmux session closes, its Orbmux threads and history are deleted, and a second session remains usable. Interrupt and retry deletion by stable identity. Recreate a session with the same name before replaying a confirmation and verify that it survives. Stale dashboard snapshots must not revive deleted history.

## Hands-on acceptance

On devbox, create a thread from a feature session and park an idea. Reopen it, send a prompt using Codex, close its window while it works, and return through the dashboard. Read the answer, press `i` to reply, and observe a second turn. On buildbox, verify the same thread changes from `working...` to `* Waiting for you` inside devbox's panel. In the scripted failure case, verify `Failed` on both dashboards and open the conversation to read the partial answer and failure reason. Compare the workflow with the wireframes and record any unexpected focus change or pane switch.
