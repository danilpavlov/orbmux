# Orbmux product design

Discussion draft · revised 7 December 2026

Orbmux is a terminal application for people who use tmux and Neovim to work with several coding agents. Each host runs an **orb**, a server that runs agents and reports their activity. The Rust client provides both the dashboard and the conversation UI for Codex, Claude Code, Pi, and other providers.

## Switching between tmux and Orbmux

Each machine runs a standalone orb daemon. Orbmux and tmux have separate terminal clients. In tmux, `prefix a` hands the invoking terminal to Orbmux. Its dashboard and conversations fill the terminal. Pressing the same keys in Orbmux returns to the tmux session, window and pane that client left. A later switch resumes the reader and any unsent text. Each terminal has its own position.

The client reads the viewing session’s prefix, supported action bindings and theme. Native tmux navigation applies while tmux has the terminal. Inside Orbmux, the new-window shortcut starts a thread, the session shortcut browses orb sessions and the workspace shortcut opens projects. The standalone client also starts directly from the shell.

### Orbmux sessions and workspaces

An orb stores each session under a stable host/ID. In Orbmux, press `prefix s` to browse sessions, then `n` to name a new one. Select a session and press `Enter` to see its threads. A session can be empty, span execution hosts and outlive every terminal viewing it. Rename it on its orb with `rename-session`.

A workspace groups Orbmux session IDs. Inside Orbmux, `prefix w` opens the workspace chooser. Select **New workspace…** to create a project. New sessions created there join that workspace. To add an existing session, select it in Orbmux, open the workspace chooser, highlight a project and press `m`. Each terminal has its own workspace selection. In tmux, the native choosers navigate tmux windows and sessions.

### Optional thread tabs in tmux

Set `@orbmux-thread-key` to a prefix-table key to open a thread reader in a tmux window. The picker asks for an active session from the local orb’s catalog, then offers the local machine and its reachable descendants as execution hosts. Confirm the host to open the composer in the invoking tmux session. Cancel either choice to return to the original pane. If the selected host disconnects, the picker shows the error and allows a retry.

The chosen Orbmux session owns the thread’s membership. The execution host owns the conversation and agent process. For the first checkout or a project outside Git, use the starting pane’s directory locally or the project directory on a remote machine. Park an idea to save it on that machine, or send its first prompt to start the agent there.

With a thread tab active, `prefix ,` renames the reader window and its thread. Closing the window releases that view. The session, thread, and running agent are accessible through the Orbmux dashboard.

### Git worktrees

Agents working on the same feature share one Git worktree on an execution host by default. The first Git thread uses the checkout containing its starting directory, or the user can select an existing checkout or create a worktree from a chosen base revision for the feature. Later threads in that feature session open the same worktree even when launched from another tmux pane. For example, a second agent can test the first agent’s uncommitted OAuth callback changes.

Save the shared worktree with the feature session’s stable ID and execution host. For an independent attempt, the user can explicitly give one thread a separate worktree and branch. Show each thread’s actual host, branch, and checkout path. Reopening its window returns to that checkout.

Across hosts, each machine has its own checkout. Staged, unstaged, and untracked changes stay on the machine where they were made. Agents share code across machines through Git commits. For example, devbox can tell buildbox it is editing the OAuth callback immediately. Once the fix is committed and available from a Git ref that buildbox can fetch, devbox can name the repository, ref, and commit ID so buildbox can test that exact revision.

## The agent conversation

Give the whole Orbmux pane to the conversation at every width. The user can read what happened, answer a question, and send the next message entirely in the thread. Neovim is one possible place to open Orbmux from and return to.

Keep each user prompt, the agent's activity, and its answer together in chronological order. Use speaker labels, line breaks, and wrapped paragraphs so the exchange is easy to scan. While the agent works, stream its answer and summarize consecutive tool actions in one collapsed row. Let the reader expand the row for details. Follow the current turn while the reader is at the bottom and preserve their place if they scroll back. If work stops or fails, keep the available text and show the outcome beside that turn.

Pressing `i` opens a reply field in the thread, with the latest answer still visible. When the provider asks a question or requests approval during work, show the request and its supported choices or text field inline. Return the response to that request's ID. After a completed turn, use the same conversation to send a follow-up.

Anchor the bottom of the conversation with a distinct prompt and a compact status area. Keep the active thread’s model name, effective reasoning effort, and context usage visible while reading, typing, and streaming. For example, a thread might show `gpt-5.4 | high effort | 32k / 128k (25% used)`. Give the transcript the remaining rows. In a narrow split, wrap the status area so each value stays beside its label.

Context usage describes the space occupied in the current model window. Show used tokens, the effective window limit, and the percentage used when the provider supplies enough information. For a partial report, show the available figures with their units. Mark missing values as unavailable, including effort on providers that do not expose it. A provider-reported zero is a valid reading. Update the display when the model or effort changes and when compaction changes the occupied space. Each thread has its own readings, including threads sharing a tmux session.

Use the viewing tmux client's effective styles for a few accents. The active pane border can supply the prompt accent, and the current window style can emphasize the active label. Keep ordinary messages in the terminal’s foreground and background. Speaker labels, spacing, and the literal thread status carry the same information in a monochrome theme. Opening a devbox thread from buildbox shows devbox’s agent readings in buildbox’s local theme. A user theme can override these defaults.

## What the dashboard shows

Use the same visual vocabulary as a tmux chooser. Present threads as aligned text rows in the terminal's default foreground and background, with reverse video on the selected row. In a narrow split, keep the task name and status readable together. The reader shows plain conversation text with speaker labels. The composer places the cursor in the draft text. Show key hints as ordinary text. In linked tmux tabs, let tmux draw the pane boundaries and status line according to the user's configuration.

The default dashboard lists each feature session on its owning orb. Opening the session shows all its thread tabs with their execution hosts. Each immediate child orb has a panel showing work running there, including threads started from a session on its parent. The session view and host panel refer to the same thread ID. Each thread shows its task, provider, and status. Use the same status text in its conversation and on every dashboard where the thread is visible.

Dashboard rows are the only way Orbmux calls the user’s attention to background agent activity. Show questions, approvals, failures, exhausted turn limits, and results ready for review silently on the thread’s existing rows in its feature session and host panel. The bundled dashboard omits the cross-host `Needs attention` filter. Keep focus in the user’s current pane. When the user opens the dashboard again, show why a thread stopped and any decision still waiting for them.

| Status | What happened |
| --- | --- |
| `working...` | The turn is running. Show the latest reported activity and how long ago it happened. |
| `* Waiting for you` | A question or approval needs a human response. State which kind and take the user to the pending request when they open the thread. |
| `Turn finished` | The provider ended the turn successfully after an intermediate reply. Opening the thread shows the update. |
| `Failed` | The provider reported a failed turn or its process exited unexpectedly mid-turn. Show a short reason on the row when available and preserve the partial transcript. |
| `Ready for review` | The agent submitted a result as completing the task. Open the result and any reviewer findings. |
| `Done` | The user explicitly accepted the submitted result. |

Once the agent resumes after a reply, the status returns to `working...`. A deliberately interrupted turn shows `Interrupted`. An unsent idea shows `Parked`. If a child orb goes offline, its parent marks the host offline and displays the last reported thread status with the host's last contact time until it reconnects.

A test failure can be part of an active turn. For example, `OAuth callback | Pi | working... | Callback test failed | 12s ago` tells the user the latest check failed while the agent is still working. A quiet turn keeps its last reported activity and timestamp. Between Autopilot turns, show the pending peer, next check, or reported goal result as appropriate. Keep terminal previews out of the default dashboard.

Selecting a feature session opens its member threads in Orbmux. Sessions on descendant hosts should be discoverable from the same dashboard.

### Accepting a task result

When an agent reports that the requested work is complete, its orb saves the result as `Ready for review`. Open it from the dashboard to read the agent’s answer and any test results. The task shows `Ready for review` until the user chooses **Accept**. The owning orb records which result the user accepted and shows `Done` on every dashboard, including after reconnecting.

The user can review a result directly or use an independently installed reviewer agent plugin. Through the public plugin API, the reviewer can find a submitted result, run tests in the thread’s checkout on its execution host, and attach its findings to that result under its own name. For example, the reviewer might report that three callback tests passed and the expired-link test failed. The user can then accept the result or reply to the coding agent asking for a fix. A revised result gets its own review.

### Managing sessions

Open the sessions list from the dashboard. Select a feature session by name and owning orb. Archive moves the entire session from Active to Archived, together with its threads. Its agent runs and history remain available. Later activity updates the archived entry. Restore returns the same session and threads to Active with their current statuses. Parent dashboards reflect the owning orb’s change.

From Active or Archived, the deletion prompt names the host and session, gives the thread count, and describes the history that will be deleted. Show the execution hosts affected by deletion. Cancel is the default. After explicit confirmation, the session owner coordinates stopping the member agents and deleting their threads and history on each execution host. The owner removes the session record after all execution hosts acknowledge deletion. Target session and member threads by stable identity. If an owner is unreachable, show the outstanding work and require fresh confirmation before retrying deletion. [Interactive session walkthrough](https://www.figma.com/proto/jAC3ynL7rzKsT4ekAJirZk/Orbmux?page-id=16-30&node-id=17-120&starting-point-node-id=17%3A120)

The host tree determines what each dashboard can see. Each child has exactly one parent. A root has none. Each dashboard shows its local orb and that orb’s descendants recursively. In the example below, `laptop → buildbox → devbox`, each arrow points from parent to child.

| Dashboard opened on | Visible work |
| --- | --- |
| Laptop | Laptop threads and a buildbox panel that also exposes devbox |
| Buildbox | Buildbox threads and a devbox panel showing devbox threads |
| Devbox | Devbox threads |

From a session on buildbox, `prefix c` offers buildbox and devbox. Selecting devbox places the thread in the chosen Orbmux session and runs its agent on devbox when the first prompt is sent. Devbox shows that thread locally. From a session on devbox, the picker offers devbox alone in this tree. The active dashboard panel never substitutes for the machine choice.

Links must preserve that tree. Reject a second parent and any link that creates a cycle. Moving a child to another parent is an explicit change. Show the originating host with remote work so identical session or thread names are distinguishable.

## Messages between agents

A user can pair two threads on linked orbs. For example, the agent investigating a build on devbox can ask the buildbox agent which test failed. The buildbox agent reads the report on its own machine and sends its findings back. Both agents can do this while their tmux windows are closed.

Address the recipient by its owning orb and thread ID. Show the sending thread and host in the conversation. Feature membership authorizes an Agent2Agent (A2A) test request and the clarifications and results for that request. Explicit pairing also lets two threads exchange direct questions and findings and follow each other’s status across feature sessions. Dashboard visibility follows the host tree. The receiving orb saves each addressed message once, queues it until the current turn finishes, and delivers it as input from a peer. A pending human decision stays with the user.

Keep undelivered requests and replies visible while a link is down and retry them with the same message ID after reconnect. Bound consecutive agent replies so two unattended agents eventually give the conversation back to the user.

### Asking a teammate to run a test

Any agent in a feature session can ask a teammate to run a test. The requester supplies all the artifacts the tester needs and explains what to verify, how to run the check, what result to expect, and any test-specific setup. For example, buildbox can give devbox the repository, fetchable ref, and exact commit for an OAuth fix, name the expired-link fixture in that commit, and ask it to run the callback suite and verify that an expired link offers a replacement.

On the same host the shared worktree can supply the code and fixtures. Across hosts, identify code by its committed revision. If the test also needs a particular build or test dataset, attach it to the A2A request or give a versioned reference the testing host can read. [A2A message format](https://a2a-protocol.org/v1.0.0/specification/)

If devbox cannot access a fixture or needs more context, it asks buildbox for the missing item on the same request. Once it has the inputs, it runs the check under its normal peer-turn limits and approval rules. It returns what it tested, which checks ran, their outcome, and relevant output for any failure. Associate that report with the original request and tested revision or build. The report supplies evidence for the user’s review.

### Fixing a failed teammate test

When devbox reports that a requested check failed, buildbox automatically uses the failure output to fix the code in its own checkout. Its dashboard row can read `working... | Fixing the expired-link test failure`.

For a cross-host retest, buildbox gives devbox the new fetchable commit and any updated artifacts. Devbox reruns the check against the original expected behavior and reports what happened. Link each attempt to the original request and record the revision or build tested. Only a new failure report for the current attempt can start a repair.

Continue within the existing peer-reply limits and each thread’s remaining turn allowance. If work pauses for a human decision, manual takeover, lack of progress, or an exhausted limit, show the latest failure and why the agents stopped. A passing retest ends the repair cycle. When the feature task is complete, buildbox submits the verified result as `Ready for review`. The user’s **Accept** action marks it `Done`.

### Live peer status over A2A

Every agent in a feature session automatically receives its teammates’ status, including from agents running on other hosts. The session’s owning orb identifies teammates by the session’s stable ID. A joining agent gets the latest report from each teammate, and its own reports reach the others as soon as it starts work. Closing a thread’s tmux window keeps its subscription active. Leaving the feature ends the access granted by membership.

An agent reports its current activity when it changes, including when it needs input, fails, or submits work for review. For example, devbox can report “Editing the OAuth callback” and then “Running callback tests” while its task is still working. Include the host, thread, task, and reporting time. The receiving agent can read the latest status during its current turn and when it next runs. Status notifications update the agent’s context without launching a worker turn, consuming an Autopilot turn, or resolving a human decision.

Each orb speaks A2A on its agent’s behalf. Share active task references when a thread joins the feature, forms an explicit pair, or starts a new task. Deliver each change once per receiving thread, including when two teammates are also paired. Orbs advertise streaming and use `SubscribeToTask` to receive the current task and subsequent `TaskStatusUpdateEvent` updates. While a peer is offline, show its last report and time. On reconnect, refresh membership and subscriptions, using `GetTask` for a task that finished while disconnected. [A2A protocol specification](https://a2a-protocol.org/v1.0.0/specification/)

## Autopilot

Autopilot is optional for each thread. The user supplies a goal, a cadence for checking back, and a turn limit. They can add standing instructions. The owning orb starts the next turn when it is due and the agent is idle, including while the dashboard is closed. For example, an agent can ask buildbox for a test result, wait for its reply, and use the next turn to explain the failure.

Show the user why each turn started, what the agent reported, and whether it is working, waiting for a peer, scheduled to check back, or waiting for a person. Routine choices within the goal can advance automatically. Both scheduled turns and turns started by a peer count toward the active goal's limit. An approval, an unresolved question for the user, repeated reports of the same progress, a provider failure, or exhaustion of the turn limit pauses automatic work. When the agent reports that the goal is met, stop scheduling turns for that goal and show its result as `Ready for review`. The user can take manual control during a turn. That turn may finish. Further peer messages stay queued while the user has control or a human decision is outstanding.

## Providers and plugins

The orb owns the agent process. A provider integration starts the agent, delivers user input, and translates the events the provider exposes into the Orbmux thread view. A local or remote user can read responses and act on supported requests from the same frontend. A provider-specific terminal is unnecessary for the ordinary conversation. The provider interface must be public so users can add their own.

Users can change keybindings, themes, and panel sizes, write actions, add panels, or replace the entire dashboard. The bundled dashboard should use the same public extension API as a personal plugin. Someone should be able to develop a “threads waiting for my input” panel locally, use it in a narrow split, and publish that same plugin to the community store. The help view should reflect the bindings that are actually active.

## Proposed defaults and open design work

- Ratatui is a candidate for cell rendering and redraws. The choice of rendering library is open. The default terminal layout and keyboard behavior apply whichever library the Rust client uses.
- Use Lua for config and plugins while keeping the client in Rust. UI settings belong to the client, and provider integrations run on the host executing the agent.
- Keep parked threads with their project so they survive closing a feature session. A live tmux window is a way to access a thread, and can be recreated.
- Use HTTP for orb-to-orb communication, with A2A for teammate status, directed test requests and their replies, and messages between paired agents. Enrollment, authentication, and connection recovery need a technical design. A child that is unreachable should remain identifiable with its last contact time.
- Test the workflow with people who use a session per feature, a session per repository, and several development hosts. Ask them to find ongoing work, park an idea, and return to their editor using their own layout. Use those observations to inform the later wireframes and decide where a Neovim plugin would help.
