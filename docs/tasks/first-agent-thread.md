# First agent thread

The milestone is complete when a named thread in a buildbox session runs on the chosen machine, devbox, survives closing its tab, and shows its status in both the session and the devbox panel. The [implementation plan](../superpowers/plans/2026-11-27-first-agent-thread.md) includes the protocol references and test commands.

For coding-agent assignments, use the [parallel task queue](../superpowers/plans/2026-12-03-parallel-agent-tasks.md#assignment-queue). It splits the features below into independently testable briefs, lists their prerequisites and marks the ones that need `ultra` Codex effort.

- [x] **UX-01 · Map the keyboard flows from Neovim through Orbmux and back**
  The original wireframes depict tmux-linked sessions. The dashboard now creates and browses sessions in the orb catalog. Each new thread opens a machine picker before its tab opens. F4 to park and F5 to send are proposed bindings. Edit the existing session-flow frame in place for future revisions. [Local session and thread flow](../wireframes/sessions-and-workspaces.html#sessions) · [Session and thread flow in Figma](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=53-14) · [Earlier dashboard, parking and reply flows](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=5-36)
- [x] **UX-02 · Create low-fidelity UI wireframes for the dashboard, thread reader, and composer**
  Six editable screens cover full windows and narrow panes. The chat walkthrough shows a standalone transcript, inline replies, expandable activity, and permission decisions. [Wireframes](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=4-2) · [Scripted chat prototype](https://www.figma.com/proto/jAC3ynL7rzKsT4ekAJirZk/Orbmux?page-id=13-74&node-id=13-75&starting-point-node-id=13%3A75)
  The revised harness shows the active model, effort, and context beside the prompt. Compare the same conversation under two tmux themes, then check a narrow pane and a provider with partial readings. [Current tmux theme](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=41-14) · [Color example](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=43-14) · [All five views in HTML](../wireframes/agent-harness.html)
- [x] **ORB-01 · Persist threads and model whose turn it is**
  Reopen a parked idea with its original context and verify it launched no agent. Derive `working...`, `* Waiting for you`, `Turn finished`, and `Failed` from provider events. Keep partial replies, provider error details, and the distinction between failure and user interruption.
  Store the session’s host and ID, the thread’s execution host and ID, and their display names. Renaming either preserves the thread, history, and latest model, effort, and context readings.
- [x] **ORB-02 · Connect Codex through the provider interface**
  The transport can start now. Event translation uses ORB-01a. Verify start, resume, and streamed text with a scripted stdio peer. A follow-up starts a new turn. An answer, approval, or decline resolves its original request ID. Streamed text leaves outstanding requests intact.
  Exercise the adapter with provider-reported model, effective effort, and current context occupancy, including partial reports and a decrease after compaction.
- [x] **ORB-03 · Keep the agent running when its view closes**
  Depends on ORB-02. The orb owns the Codex process. A client can detach mid-turn and reconnect to the same thread, transcript, and status with one provider process. An explicit stop or unexpected exit is visible to the user.
- [ ] **ORB-04 · Build the terminal dashboard and thread views**
  The fixture-driven views can start from the completed UX-02 wireframes. ORB-04b connects them to the orb. Show the turn status and latest activity on the dashboard. Park new drafts. Open a thread at the question, approval, or task result that needs attention, or at the latest update. Implement standalone chat with streaming replies, expandable tool summaries, `i` to compose in place, and inline questions and approvals.
  With the dashboard closed and Neovim focused, have one agent request approval, another fail, and a third submit work for review. Verify the pane keeps focus and Orbmux emits no tmux messages, desktop alerts, or sounds. Reopen the dashboard and confirm each row shows its current state and selecting the blocked thread opens the pending approval.
  Keep model, effort, and context used/limit and percentage visible at both widths. Switch between threads with different metadata, verify unavailable fields, and compare prompt accents and label readability across two viewing tmux themes.
- [x] **ORB-05 · Wire the views to configurable tmux bindings**
  Depends on ORB-03 and ORB-04. Create and rename a session in Orbmux. From tmux, use the optional thread-tab shortcut to choose that session and the execution host. Confirm to open a reader in the invoking tmux session, or cancel to return to the invoking pane. Use `prefix ,` to rename that tab and verify the title across tmux, chat, dashboard, and reopen. Repeat with a custom prefix and remapped actions. Verify key hints, native pane navigation, and exact-pane return.
  Use native `prefix s` to switch between sessions on the attached tmux server. Check `Enter` on a session row and `q` to cancel. Each session keeps its tabs while its agents continue running.
- [x] **ORB-06 · Show devbox threads on the buildbox dashboard**
  Depends on ORB-03 and ORB-04. In a buildbox session choose devbox for one thread and buildbox for another. Verify that the remote tab and devbox panel reference the same thread. On devbox the picker offers only its subtree. Test a disconnect before confirming the selection and a disconnect mid-turn. On reconnect, refresh by ID.
- [ ] **ORB-07 · Run the live two-host acceptance test**
  Depends on ORB-05, ORB-06 and ORB-13b. From Neovim in a newly named buildbox session, choose devbox, park an idea, rename the tab, and send it to Codex. Close its window mid-turn, reopen it, and reply. Confirm both status transitions from buildbox and return to the original pane. [Scripted run and live host status](../superpowers/plans/2026-11-27-first-agent-thread.md#hands-on-acceptance)

## Session management

- [x] **ORB-08 · Archive and restore a feature session**
  Depends on ORB-01, ORB-04, and ORB-06. Archive a session with local and remote member threads, find it in Archived, and restore it. The same session and thread IDs retain their transcripts, current statuses, and running processes throughout.
- [x] **ORB-09 · Delete a session on its owning orb**
  Depends on ORB-08. Default to Cancel. On confirmation, stop the member agents and delete their threads and history on each execution host, then remove the Orbmux session from its owner’s catalog. Verify removal on both dashboards, an unreachable execution host, and safe retries that preserve other sessions and any new session reusing the name. [Session prototype](https://www.figma.com/proto/jAC3ynL7rzKsT4ekAJirZk/Orbmux?page-id=16-30&node-id=17-120&starting-point-node-id=17%3A120)

## Workspaces

- [x] **ORB-12 · Create and switch named workspaces**
  Open the project chooser with `prefix w`. Select **New workspace…**, name it, and create the `oauth` and `sync` Orbmux sessions inside it. Verify each client can select its own workspace and browse its member sessions with `prefix s`. Check cancellation and a background agent running on another machine. [Local workspace chooser](../wireframes/sessions-and-workspaces.html#workspaces) · [Workspace chooser in Figma](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=61-6)

- [ ] **ORB-13 · Share a feature’s Git worktree across agent threads**
  In one feature session, start two agents on the same host from different tmux panes. Edit a file with the first and verify the second sees the uncommitted change in the same worktree. Explicitly start a third thread in a separate worktree and check that the next default thread uses the feature’s shared checkout. Reopen each thread in its original checkout. [Git worktree design](../superpowers/specs/2026-11-27-orbmux-design.md#git-worktrees)
  On devbox, stage a fix and make a further unstaged edit. Check that buildbox can read devbox’s activity report while its own checkout still shows the original file. Commit the staged fix, make the ref available, and have buildbox verify the fix at the announced commit ID while the later edit stays on devbox.

## Task review

- [ ] **ORB-14 · Accept a submitted task result**
  Submit a result with passing tests. Verify the thread and both dashboards show `Ready for review` until the user chooses **Accept**, then show `Done` after reconnecting. Exercise the full flow without a reviewer installed. [Task review design](../superpowers/specs/2026-11-27-orbmux-design.md#accepting-a-task-result)
- [x] **ORB-15 · Expose task results to independent reviewer plugins**
  Let a reviewer use the public plugin API to find a result and attach a named test report. Exercise passing and failing reports, including a late report for an earlier result. Only the user’s acceptance closes the task. [Reviewer plugin API](../../README.md#reviewer-plugin-api)

## Agent collaboration

- [x] **Run the paired-thread prototype**
  Two independent orbs exchange a question and a local test result. The sender restarts with the peer offline, the recipient queues the question during a manual pause, and Autopilot returns the finding for review. [Run the demo or configure two machines](../../README.md#try-the-two-host-prototype)
- [x] **ORB-10 · Pair threads across orbs in the dashboard**
  Select two threads by host and stable ID. Have one agent ask the other for a finding, close both views, and read the attributed exchange on return. Exercise a disconnected link, a duplicate delivery, and a human decision waiting while a peer replies.
- [x] **ORB-16 · Automatically share teammate status over Agent2Agent**
  Start unpaired agents on devbox and buildbox in one feature session, then close their views. Have both report what they are working on. Join a third agent and verify it receives both current reports immediately and all three receive subsequent teammate updates. Check that an unrelated session on the same host receives none by default.
  Explicitly pair two teammates and verify each update arrives once. Exercise a pending approval, a thread leaving the feature, and a disconnect during which a teammate finishes. Check the final status on reconnect and verify that status updates alone launched zero turns. [A2A peer status design](../superpowers/specs/2026-11-27-orbmux-design.md#live-peer-status-over-a2a)
- [x] **ORB-17 · Ask a teammate to run a reproducible test**
  From buildbox, request a test from a devbox teammate in the same feature session without pairing them. Give a fetchable commit, suite, expected outcome, and a reference to an unavailable fixture. Verify devbox asks for the fixture before running the test. Supply it on the same request and redeliver that message after reconnect. Verify one run and a report to buildbox that identifies the tested revision, outcome, and any failing check. [Teammate test design](../superpowers/specs/2026-11-27-orbmux-design.md#asking-a-teammate-to-run-a-test)
- [x] **ORB-18 · Repair and retest a teammate-reported failure automatically**
  Have devbox report a failed check on buildbox’s first commit. Verify buildbox fixes it without a user prompt and devbox reruns the same check on the new commit. With Neovim focused, verify the failure, repair, and retest update the dashboard without a tmux alert or focus change. Replay the first failure after a passing retest and verify no further repair starts. Check that the completed task is `Ready for review`. In a second run, exhaust the turn allowance with the check still failing and show the last failure and stop reason. [Automatic repair design](../superpowers/specs/2026-11-27-orbmux-design.md#fixing-a-failed-teammate-test)
- [x] **ORB-11 · Control Autopilot from a thread**
  Set a goal, cadence, standing instructions, and a turn limit. Trace scheduled turns and peer replies in the conversation. Verify manual takeover, completion review, and that a peer message cannot resolve a provider approval. [Autopilot regression tests](../../tests/autopilot_controls.rs)
