# First agent thread

The milestone is complete when a thread created on devbox survives closing its tmux window and its status appears under devbox on its parent, buildbox. The [implementation plan](../superpowers/plans/2026-11-27-first-agent-thread.md) includes the protocol references and test commands.

- [x] **UX-01 · Map the keyboard flows from Neovim through Orbmux and back**
  Mapped the dashboard round trip, parking and reopening an idea, and replying to a thread. The flows show the active key, destination, and mode. F4 to park and F5 to send are proposed bindings. [Keyboard flows in Figma](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=5-36)
- [x] **UX-02 · Create low-fidelity UI wireframes for the dashboard, thread reader, and composer**
  Six editable screens cover full windows and narrow panes. The chat walkthrough shows a standalone transcript, inline replies, expandable activity, and permission decisions. [Wireframes](https://www.figma.com/design/jAC3ynL7rzKsT4ekAJirZk?node-id=4-2) · [Scripted chat prototype](https://www.figma.com/proto/jAC3ynL7rzKsT4ekAJirZk/Orbmux?page-id=13-74&node-id=13-75&starting-point-node-id=13%3A75)
- [ ] **ORB-01 · Persist threads and model whose turn it is**
  Ready to start. Reopen a parked idea with its original context and verify it launched no agent. Derive `working...`, `* Waiting for you`, and `Failed` from provider events. Keep partial replies, provider error details, and the distinction between failure and user interruption.
- [ ] **ORB-02 · Connect Codex through the provider interface**
  Depends on ORB-01. Verify start, resume, and streamed text with a scripted stdio peer. A follow-up starts a new turn. An answer, approval, or decline resolves its original request ID. Streamed text leaves outstanding requests intact.
- [ ] **ORB-03 · Keep the agent running when its view closes**
  Depends on ORB-02. The orb owns the Codex process. A client can detach mid-turn and reconnect to the same thread, transcript, and status with one provider process. An explicit stop or unexpected exit is visible to the user.
- [ ] **ORB-04 · Build the terminal dashboard and thread views**
  Depends on UX-02 and ORB-01. Show whose turn it is on the dashboard. Park new drafts and reopen existing threads at the latest update. Implement standalone chat with streaming replies, expandable tool summaries, `i` to compose in place, and inline questions and approvals.
- [ ] **ORB-05 · Wire the views to configurable tmux bindings**
  Depends on ORB-03 and ORB-04. Test host, session, and directory inheritance, exact-pane return, and session and thread window selection. Repeat with a custom tmux prefix and remapped actions. Verify help shows keys that work and native pane navigation still works from Orbmux.
- [ ] **ORB-06 · Show devbox threads on the buildbox dashboard**
  Depends on ORB-03 and ORB-04. With two independent orbs, verify a devbox thread appears under devbox on buildbox with the same ID and status. On disconnect show last contact, then refresh the same row on reconnect. Devbox sees only its subtree.
- [ ] **ORB-07 · Run the live two-host acceptance test**
  Depends on ORB-05 and ORB-06. From Neovim on devbox, park an idea, send it to Codex, close its window mid-turn, reopen it, and reply. Confirm both status transitions from buildbox, return to the original pane, and record any step that required an unexpected switch.

## Session management

- [ ] **ORB-08 · Archive and restore a feature session**
  Depends on ORB-01, ORB-04, and ORB-06. Archive a devbox session from buildbox, find it in Archived, and restore it. The same session and thread IDs retain their transcripts, current statuses, and running processes throughout.
- [ ] **ORB-09 · Delete a session on its owning orb**
  Depends on ORB-08. Default to Cancel. On confirmation, stop the target session's managed agents, close the entire tmux session on its owning host, and delete its Orbmux threads and history. Verify removal on both dashboards, owner unavailability, and safe retries that preserve other sessions and any new session reusing the name. [Session prototype](https://www.figma.com/proto/jAC3ynL7rzKsT4ekAJirZk/Orbmux?page-id=16-30&node-id=17-120&starting-point-node-id=17%3A120)
