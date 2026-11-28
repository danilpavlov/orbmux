# Orbmux product design

Discussion draft · 27 November 2026

Orbmux is a terminal application for people who use tmux and Neovim to work with several coding agents. Each host runs an **orb**, a server that runs agents and reports their activity. The Rust client provides both the dashboard and the conversation UI for Codex, Claude Code, Pi, and other providers.

## A day in tmux

You create a session for a feature and open Neovim in one window. While editing, you think of a question for later. Press your tmux prefix, then `b`. A new window opens in the same session with the Orbmux composer focused. It inherits the host and working directory. Save the idea as a parked thread, or send the first prompt to start an agent on that host. A parked idea can wait until you are ready to choose a provider.

While another agent works, press your prefix, then `a`. The tmux plugin remembers the pane you came from and focuses the Orbmux dashboard. Browse the list and read an update. Press the same binding to return to that exact pane, even if you started in Neovim in another window. Both tmux bindings are configurable.

Use the user's tmux keymap as the reference for shortcuts. Existing tmux actions, such as selecting another pane or switching windows, keep their configured keys while Orbmux is focused. The dashboard and new-thread shortcuts use the same tmux prefix. Show their active sequences in help and key hints. For example, changing the prefix to `Ctrl+a` and binding the dashboard to `F2` should make its hint read `Ctrl+a F2`. The default letters `a` and `b` remain ordinary text in the composer. In-view actions such as `i` to reply remain configurable.

Selecting an existing thread opens its Orbmux conversation in a tmux window. Reuse the thread's window when it is already open in the session. Start in navigation mode at the latest update. Scroll to read, or press `i` to reply. Closing the window leaves the agent running on its orb. Reopening the thread reconnects to it. Stopping the agent is an explicit action.

## The agent conversation

Give the whole Orbmux pane to the conversation at every width. The user can read what happened, answer a question, and send the next message entirely in the thread. Neovim is one possible place to open Orbmux from and return to.

Keep each user prompt, the agent's activity, and its answer together in chronological order. Use speaker labels, line breaks, and wrapped paragraphs so the exchange is easy to scan. While the agent works, stream its answer and summarize consecutive tool actions in one collapsed row. Let the reader expand the row for details. Follow the current turn while the reader is at the bottom and preserve their place if they scroll back. If work stops or fails, keep the available text and show the outcome beside that turn.

Pressing `i` opens a reply field in the thread, with the latest answer still visible. When the provider asks a question or requests approval during work, show the request and its supported choices or text field inline. Return the response to that request's ID. After a completed turn, use the same conversation to send a follow-up.

## What the dashboard shows

Use the same visual vocabulary as a tmux chooser. Present threads as aligned text rows in the terminal's default foreground and background, with reverse video on the selected row. In a narrow split, keep the task name and status readable together. The reader shows plain conversation text with speaker labels. The composer places the cursor in the draft text. Show key hints as ordinary text. Let tmux draw its own pane boundaries and status line according to the user's configuration.

The default dashboard groups local threads by feature session and gives each immediate child orb a panel. Each thread shows its task, provider, and status. Use the same status text in its conversation and on every dashboard where the thread is visible.

| Status | What happened |
| --- | --- |
| `working...` | The agent is handling the current request. |
| `* Waiting for you` | The agent finished its turn or has an open question or approval. The asterisk marks a thread ready for user input. |
| `Failed` | The provider reported a failed turn or its process exited unexpectedly before the turn finished. Keep the partial transcript and show a readable reason in the conversation when available. |

Once the agent resumes after a reply, the status returns to `working...`. A deliberately interrupted turn shows `Interrupted`. An unsent idea shows `Parked`. If a child orb goes offline, its parent displays the last reported thread status with the host's last contact time until it reconnects.

The latest activity and timestamp can add detail. For example, `OAuth callback · Pi · * Waiting for you · 2m ago` is enough to decide whether to switch. Keep terminal previews out of the default dashboard. Open the thread to read the response, answer a question, or inspect a failure.

Make the feature session itself selectable. If the thing you were looking for was the session, return to its active window, even when that window contains Neovim. Sessions on descendant hosts should be discoverable from the same dashboard.

### Managing sessions

Open the sessions list from the dashboard. Select a feature session by name and owning orb. Archive moves the entire session from Active to Archived, together with its threads. Its tmux windows, agent runs, and history remain available. Later activity updates the archived entry. Restore returns the same session and threads to Active with their current statuses. Parent dashboards reflect the owning orb’s change.

From Active or Archived, the deletion prompt names the host and session, gives the thread count, and explains that the entire tmux session will close, including editors and shells in its panes. Cancel is the default. After explicit confirmation, the owning orb stops the session's managed agents, closes the tmux session, and permanently removes its Orbmux threads and history. The confirmation targets the original session by stable identity. If the owner is unreachable, keep the last known state visible. A later deletion requires a fresh confirmation. [Interactive session walkthrough](https://www.figma.com/proto/jAC3ynL7rzKsT4ekAJirZk/Orbmux?page-id=16-30&node-id=17-120&starting-point-node-id=17%3A120)

The host tree determines what each dashboard can see. Each child has exactly one parent. A root has none. Each dashboard shows its local orb and that orb’s descendants recursively. In the example below, `laptop → buildbox → devbox`, each arrow points from parent to child.

| Dashboard opened on | Visible work |
| --- | --- |
| Laptop | Laptop threads and a buildbox panel that also exposes devbox |
| Buildbox | Buildbox threads and a devbox panel showing devbox threads |
| Devbox | Devbox threads |

Pressing `prefix b` in a tmux session on devbox creates a thread on devbox, regardless of which dashboard panel has focus. The thread appears locally on devbox and inside the devbox scope on buildbox. When the user sends the first prompt, devbox runs the agent.

Links must preserve that tree. Reject a second parent and any link that creates a cycle. Moving a child to another parent is an explicit change. Show the originating host with remote work so identical session or thread names are distinguishable.

## Providers and plugins

The orb owns the agent process. A provider integration starts the agent, delivers user input, and translates the events the provider exposes into the Orbmux thread view. A local or remote user can read responses and act on supported requests from the same frontend. A provider-specific terminal is unnecessary for the ordinary conversation. The provider interface must be public so users can add their own.

Users can change keybindings, themes, and panel sizes, write actions, add panels, or replace the entire dashboard. The bundled dashboard should use the same public extension API as a personal plugin. Someone should be able to develop a “threads waiting for my input” panel locally, use it in a narrow split, and publish that same plugin to the community store. The help view should reflect the bindings that are actually active.

## Proposed defaults and open design work

- Ratatui is a candidate for cell rendering and redraws. The choice of rendering library is open. The default terminal layout and keyboard behavior apply whichever library the Rust client uses.
- Use Lua for config and plugins while keeping the client in Rust. UI settings belong to the client, and provider integrations run on the host executing the agent.
- Keep parked threads with their project so they survive closing a feature session. A live tmux window is a way to access a thread, and can be recreated.
- Use HTTP for orb-to-orb communication. Enrollment, authentication, and reconnect behavior need a technical design. A child that is unreachable should remain identifiable with its last contact time.
- Test the workflow with people who use a session per feature, a session per repository, and several development hosts. Ask them to find ongoing work, park an idea, and return to their editor using their own layout. Use those observations to inform the later wireframes and decide where a Neovim plugin would help.
