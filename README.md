# <img src="assets/logo.svg" alt="" width="32" height="32" align="middle"> Orbmux

Orbmux pairs coding-agent threads on different machines. An **orb** owns a thread and runs its agent in a local workspace. A paired agent can ask a question, receive findings from the other machine, and use them in its next turn. **Autopilot** lets the owning orb start that next turn on a schedule toward a goal you set.

## Attach to Orbmux

Run `orbmux` from a terminal to attach to the local orb. The first client starts the daemon. The daemon owns the threads and keeps running when you close the client or stop tmux. From a checkout, use `target/release/orbmux` after `cargo build --locked --release`.

The orb stores its own sessions. Press `s` on the dashboard, then `n`, type a name, and press `Enter`. The new session opens with no threads. Press `n` there to start its first thread. Each session keeps its identity across renames and daemon restarts.

Press a bracketed digit to open that row immediately. For example, `s` then `2` opens session `[2]`, and pressing `1` there opens its thread `[1]`. In a thread reader, `prefix` then a digit switches threads using the numbers from the thread list. The standalone prefix is `Ctrl+b`. Numbering starts at `0` or at your tmux session’s `base-index`. Use the arrows and `Enter` for rows beyond `9`.

In a reader, press the prefix by itself to see the current session’s threads with your thread highlighted. Press a displayed digit, or use the arrows and `Enter`, to open a thread. Your unsent reply stays with its thread.

Press `prefix ,` to rename the open thread or the highlighted thread in a list. Edit the existing name, or press `Ctrl+u` to clear it. Press `Enter` to save or `Esc` to cancel.

In the new thread composer or a parked draft, press **F2** to choose a provider. Use **Tab** to enter a model ID, or leave it blank to use that agent’s default. **Enter** saves the settings. In the composer, **Enter** sends the prompt and **F5** saves a draft. The draft keeps its selection when you reopen it, including in a tmux thread tab. [Supported providers](#choose-the-agent-for-a-thread)

The default config is `${XDG_CONFIG_HOME:-~/.config}/orbmux/orb.json`. Use `orbmux -c /path/to/orb.json` for another orb, `orbmux start` to start the daemon in the background, or `orbmux serve` to run it in the foreground. Background startup writes to `orb.log` beside the config. [Orb configuration](#run-a-thread-with-codex)

## Use Orbmux with the tmux Plugin Manager

Add this line above the TPM `run` line in your tmux configuration.

```tmux
set -g @plugin 'danilpavlov/orbmux'
```

To install from your working tree, link it into TPM’s plugins directory before installing. For example, run this from the checkout if your tmux config is under `~/.config/tmux`.

```sh
ln -s "$PWD" ~/.config/tmux/plugins/orbmux
```

Reload your tmux config and press your prefix, then `I` (capital i).

The plugin builds the client with Cargo. It requires Rust 1.89+ and tmux with `detach-client -E` support. Set `@orbmux-bin` to use a prebuilt binary or `@orbmux-config` to select another config.

1. In tmux, press **`prefix a`**. The terminal switches to the standalone Orbmux client. Tmux keeps its sessions, windows and panes.
2. In Orbmux, select a thread and press `Enter` to read it. Press `i` to reply, `prefix c` to compose a new thread, `prefix s` to browse sessions, or `prefix w` to choose a workspace.
3. Use **`prefix a`** to return to the tmux pane you left. Switching back to Orbmux restores that terminal’s reader, scroll position and unsent text. `Esc` backs out one screen and stays in Orbmux when you reach the dashboard.

Press `F5` to keep a follow-up draft in the current client until you close it. Press `i` to resume editing or `Enter` to send it.

Press `Ctrl+G` to write a new prompt or reply in `$EDITOR`. It opens with your current draft. For a reply, the previous agent message and any question you’re answering appear above a divider. Save and close the editor to review your draft in Orbmux before sending. If `$EDITOR` is unset, Orbmux tries `$VISUAL`, then `vi`. Editor commands can include arguments such as `code --wait`.

Orbmux takes the prefix, new-window shortcut, current-window style and active-pane border style from the tmux session where you switch. Set `@orbmux-key` to remap the switch, `@orbmux-new-window-key` for new threads, `@orbmux-workspace-key` for workspaces, and `@orbmux-reply-key` for replies. Set options before TPM loads. For example, prefix `C-a` and switch key `F2` give you `Ctrl+a F2` in both views. Press `?` in Orbmux for the active keys. Set `@orbmux-view` to `shell` for an Orbmux command shell on the terminal.

If detaching would destroy the source session through `destroy-unattached` or stop the server through `exit-unattached`, the switch keeps the client in tmux and reports the setting.

### Optional thread tabs in tmux

Add `set -g @orbmux-thread-key T` to your tmux configuration before TPM loads to enable `prefix T`. Press a session’s displayed digit or select it with the arrows and `Enter`, then confirm the machine that will run its thread. The reader opens in a window in your current tmux session. Use `prefix` and the tmux window number to return to that tab, or `prefix ,` to rename it.

When upgrading from `@orbmux-native-sessions on`, reload the plugin and restart the orb daemon with the updated binary. The upgrade moves empty sessions with a saved tmux registration to **Archived**. It preserves sessions with threads or checkouts and waits for offline descendants before checking their membership. You can restore an archived session with `r`. In catalogs that already discarded the registration, select any unwanted entry in **Sessions** and press `a` to archive it.

## Try one thread from draft to accepted result

From the checkout, run this in a terminal. It opens the same dashboard as the tmux shortcut, with a temporary orb, a sample test report, and a scripted Codex App Server. Quitting removes the demo data.

```sh
python3 examples/dashboard_demo.py
```

1. Select **OAuth callback** and press `Enter`. Read the parked prompt, then press `Enter` to send it.
2. At **Permission requested**, press `1` to allow the report read. The thread changes to **Ready for review** and shows the four-test result.
3. Press `Enter` on **[Accept]**. The status changes to **Done**. Press `Esc` to see it on the dashboard.
4. To try your own draft, press `n`, type a prompt, and press `F5`. Reopen the parked row with `Enter`. Press `q` in the reader or dashboard to quit.

Against an existing orb, run `orbmux -c orb.json dashboard` or open a specific reader with `orbmux -c orb.json --thread HOST/ID dashboard`. The reader opens at a pending request, then a result awaiting review, or the latest update. If you scroll away, pressing the decision key brings its request or result back into view before you act.

Run `cargo test --locked` for the automated checks. Each feature also has a focused command.

| Feature | Focused test |
| --- | --- |
| ORB-01a · Thread lifecycle and submitted versions | `cargo test --locked --bin orbmux lifecycle` |
| ORB-02a · Codex stdio transport | `cargo test --locked --test codex_protocol` |
| ORB-04a · Dashboard and thread layouts | `cargo test --locked --test dashboard_rows` |
| ORB-13a · Worktree creation and revision verification in temporary Git repositories | `cargo test --locked --test git_worktrees` |
| ORB-13b · Shared and private checkouts, provider reopen and cross-host commit handoff | `cargo test --locked --test feature_checkouts` |
| ORB-14 · Accept the exact submitted result | `cargo test --locked --test manual_review` |
| ORB-15 · Independent reviewer reports on submitted versions | `cargo test --locked --test reviewer_plugin` |
| ORB-01b · Migrate and reopen a durable catalog | `cargo test --locked --test catalog_migration` |
| ORB-16a · A2A wire protocol, task streams and durable receipts | `cargo test --locked --test a2a_transport` |
| ORB-16b · Automatic teammate status and reconnect | `cargo test --locked --test teammate_status` |
| ORB-17 · Reproducible teammate test requests and reports | `cargo test --locked --test teammate_tests` |
| ORB-18 · Automatic repair and retest across orbs | `cargo test --locked --test repair_retest` |
| ORB-03 · Concurrent providers, client detach, stop and restart recovery | `cargo test --locked --test provider_lifetime` |
| ORB-04b · Interactive dashboard and thread controls in a private tmux server | `cargo test --locked --test thread_client` |
| Standalone daemon and terminal handoff with per-client drafts | `cargo test --locked --test terminal_switch` |
| ORB-05 · Native keybindings, host confirmation, thread tabs and per-client pane return | `cargo test --locked --test tmux_roundtrip` |
| ORB-06 · Remote placement, dashboard summaries and offline recovery | `cargo test --locked --test host_tree` |
| ORB-10 · Dashboard pairing and attributed peer questions and findings | `cargo test --locked --test pair_threads` |
| ORB-07 · First thread from a buildbox editor to an accepted devbox result | `cargo test --locked --test first_thread_e2e` |
| ORB-08 · Archive and restore a session with live local and remote threads | `cargo test --locked --test archive_session` |
| ORB-09 · Confirm session deletion and resume outstanding host cleanup | `cargo test --locked --test delete_session` |
| ORB-11 · Autopilot cadence, turn limits, takeover and late peer replies | `cargo test --locked --test autopilot_controls` |
| ORB-12 · Per-client workspaces and Orbmux session membership | `cargo test --locked --test workspace_chooser` |

## Try the two-host prototype

On Linux or macOS with Rust 1.89+ and Python 3, run this from the checkout.

```sh
python3 examples/two_hosts.py
```

The demo builds Orbmux and starts two independent orb processes on loopback with separate workspaces and state directories. The devbox agent asks which test failed while buildbox is offline. Its question survives a devbox restart. Buildbox then reads its own test report and replies. On the next scheduled turn, devbox presents the finding for review. The demo uses scripted workers and temporary directories.

## Run on two machines

Build the binary in the Orbmux checkout on both machines with `cargo build --locked`. The example below uses SSH from devbox to a host named `buildbox`. Run these commands on devbox to prepare a pair with real Codex workers and copy the buildbox half to its host.

```sh
python3 examples/two_hosts.py --prepare ~/orb-pair --codex
scp -r ~/orb-pair/buildbox buildbox:~/orb-buildbox
ssh -NT -o ExitOnForwardFailure=yes \
    -L 127.0.0.1:7442:127.0.0.1:7442 \
    -R 127.0.0.1:7441:127.0.0.1:7441 buildbox
```

The SSH process carries messages in both directions. Each orb listens on loopback. The pair shares a link token, and each host has its own operator token. Keep the generated config directories private. For a run with scripted agents, omit `--codex` when preparing the pair.

Start each orb in the background from its own checkout.

```sh
# On buildbox
target/debug/orbmux -c ~/orb-buildbox/orb.json start

# On devbox
target/debug/orbmux -c ~/orb-pair/devbox/orb.json start
```

From another shell on devbox, give its agent a goal.

```sh
target/debug/orbmux -c ~/orb-pair/devbox/orb.json autopilot \
    'Ask the buildbox agent to read test-report.txt and explain the failing test.' \
    --every 15 --turns 6 --directive 'Use the existing test report.'
target/debug/orbmux -c ~/orb-pair/devbox/orb.json status
```

In a thread reader, press `a` to inspect Autopilot and `g` to set a goal, standing instructions, cadence and turn limit. The panel shows the remaining allowance, the next check or the reason work stopped. Press `p` to take control during a turn and `r` to resume. The CLI equivalents are `pause` and `resume`.

During takeover the current turn can finish, peer messages queue, and you can still reply or decide an approval. Scheduled turns, peer-started turns and continuations of a teammate test after a worker question consume the active goal’s allowance. Two consecutive scheduled turns reporting the same progress pause the goal. Once the allowance runs out, start a new goal to grant more automatic turns. Submission stops the goal immediately at `Ready for review`. **Accept** marks that result `Done`.

Paired orbs carry goal IDs on A2A messages. A delayed reply for a replaced goal stays in its conversation history. Older peers that omit goal IDs deliver ordinary peer input.

## Place a thread on a descendant

Each dashboard shows its local orb and the descendants reachable through its configured children. For a buildbox root with a devbox child, add this field to the buildbox config. The address is the loopback endpoint for devbox, typically the local end of an SSH forward.

```json
{
  "children": [{"host": "devbox", "address": "127.0.0.1:7442", "token": "shared-buildbox-devbox-link-token"}]
}
```

Add the matching field to the devbox config. Use a fresh secret for each host link, separate from the local control and A2A peer tokens. The host name is the part before the slash in the configured thread address.

```json
{
  "parent": {"path": ["buildbox"], "token": "shared-buildbox-devbox-link-token"}
}
```

For a laptop → buildbox → devbox chain, give buildbox a parent path of `["laptop"]` and devbox a parent path of `["laptop", "buildbox"]`. Configure each parent's direct child and restart the orbs. From buildbox, list the available machines and park a draft on devbox.

```sh
orbmux -c buildbox.json hosts
orbmux -c buildbox.json park 'Check callback retries' --host devbox \
    --session buildbox/s1 --session-name OAuth --name Callback
```

Use the returned execution host and thread ID with `--thread devbox/ID` to open, send, approve or accept from buildbox. For a retryable creation, pass the same UUID with `--request-id` on each attempt. In the dashboard, `Tab` switches between session and host panels. Both show the same thread. An offline host retains its last contact and reported status, also available through `hosts --all`. Reconnecting refreshes the existing row.

## Archive and restore a thread

In a thread list, press `a` to archive the selected thread. Press `A` (Shift+a) to switch between active and archived threads in that view. In the archive, press `Enter` to read a thread or `r` to restore it. To find a thread inside an archived session, open that session first, then press `A`.

In a reader, press `F6` outside the composer to archive or restore the current thread. Archiving from a dedicated tmux tab closes that reader. Archiving preserves the thread’s history and saved prompt, leaves the session and other threads alone, and lets running work continue.

The CLI keeps archived threads in `list` with `archived` set to `true`. Use the execution host and thread ID to address a thread.

```sh
orbmux -c orb.json --thread buildbox/t1 archive-thread
orbmux -c orb.json --thread buildbox/t1 restore-thread
```

## Archive and restore a session

Press `s` in the dashboard to open **Sessions**. Select a session by name and owning orb, then press `a` to archive it. Press `Tab` to switch between **Active** and **Archived**. In either list, `Enter` opens the member threads and their current statuses. Press `r` in Archived to restore the session. The Active list opens with that session selected.

The session owner saves the change. Parent dashboards pick it up on refresh, and execution-host panels keep showing their running threads. The same tmux windows and providers stay open throughout. From the CLI, use the stable session address for either action.

```sh
orbmux -c orb.json archive-session buildbox/s1
orbmux -c orb.json restore-session buildbox/s1
```

Both commands return the owning orb’s session record. API clients can send `{"session":"buildbox/s1","archived":true}` to the authenticated `POST /sessions/archive` endpoint. Use `false` to restore. Repeating either request leaves the session in the requested list.

## Delete a session

In **Sessions**, press `d` on an active or archived session. Review the owning host, stable session address, thread count and execution hosts. **Cancel** is selected. Press the right arrow and then Enter to stop its agents and delete their threads, history and Orbmux session. Git checkouts, local edits and tmux panes survive.

The owner removes the session from its catalog after each execution host acknowledges deletion. Each descendant checks its local membership, including an empty set, because it can accept direct placements. If a host disconnects, the session list shows which hosts still have work pending. Open the prompt again to review and confirm the retry. Previously acknowledged steps survive an owner restart.

From the CLI, preview with `orbmux -c orb.json delete-session buildbox/s1`. Pass the returned UUID to `--confirm UUID` or `--cancel UUID` on the same command. Replaying a consumed confirmation returns the saved progress. A new preview supplies the confirmation required to resume.

The CLI uses `POST /sessions/delete/v2` for catalog-only deletion. For a remote session, upgrade the owner and any intermediate orbs on the route so they recognize this endpoint.

## Park and reopen a thread

On the execution orb, `park` saves an unsent prompt, its directory and its originating session. For example, run this on devbox for a session owned by buildbox.

```sh
orbmux -c orb.json park 'Investigate the callback retry' \
    --session buildbox/s1 --session-name OAuth --name Callback
orbmux -c orb.json list
```

To create a session before it has any threads, give it a stable host/ID and a display name. `list-sessions` shows active sessions, including empty ones. Use `list-sessions --all` to include archived entries or `session` to look one up by its address.

```sh
orbmux -c orb.json create-session buildbox/s2 'Checkout tests'
orbmux -c orb.json session buildbox/s2
orbmux -c orb.json list-sessions
```

Use the execution host and thread ID printed by `park` or `list`. With `thread` set to that address, the following commands reopen the draft, rename it, and send it. Parking and reopening launch zero workers.

```sh
orbmux -c orb.json --thread "$thread" status
orbmux -c orb.json --thread "$thread" rename-thread 'Callback retry'
orbmux -c orb.json rename-session buildbox/s1 'OAuth callbacks'
orbmux -c orb.json --thread "$thread" send
```

`status` includes the thread summary, display label, turn transcript, outstanding requests, and latest provider readings. Older commands still target the configured thread by default. On first open, the orb migrates a prototype `state.json` under its existing lock. If the file predates saved session context, the configured thread address becomes its initial session address and the configured workspace becomes its thread directory. Existing catalogs acquire session records from their threads. Renaming a session updates its member threads on that orb.

## Share a feature checkout

The first shared Git thread in a session on an execution host saves its worktree root. Later threads there share the same files, including uncommitted edits. The local tmux popup takes its starting directory from the invoking pane. For the CLI, `park --directory PATH` selects a starting directory on the execution host and defaults to its configured workspace. Before a session has a shared checkout, each non-Git thread keeps its own starting directory across restarts. The reader shows the execution host in its header. Press `?` for the current branch and full checkout path. Both are also available in `status`.

To use a separate worktree for one attempt, pass its path to `--private-checkout`. To create that worktree first, select a thread in the source repository and give the new branch a base.

```sh
private_tree=/path/to/retry
orbmux -c orb.json --thread "$thread" create-worktree "$private_tree" --branch retry --base HEAD
orbmux -c orb.json park 'Try a different fix' --session buildbox/s1 --name Retry \
    --private-checkout "$private_tree"
```

For a teammate on another host, commit and push the changes to a ref they can fetch. Run `handoff` on the coding thread. It checks that the published ref contains the thread’s current commit and prints the repository, ref and full commit ID.

```sh
orbmux -c dev.json --thread "$coding_thread" handoff origin refs/heads/review
orbmux -c build.json --thread "$testing_thread" verify-revision "$repository" "$ref" "$commit" ../review
```

The receiver creates a detached worktree at that commit and prints its path. It can verify the same commit after the ref advances. A deleted ref or a force-push that removes the commit’s history produces an error. Both hosts keep their staged, unstaged and untracked files.

## Choose the agent for a thread

The execution orb saves each new draft with its configured provider unless you choose another. From the CLI, use `park --provider` when creating a draft or `configure-provider` on an existing draft. Both accept `--model`.

```sh
orbmux -c orb.json park 'Inspect the failing tests' --session local/main --name Tests --provider pi
orbmux -c orb.json --thread "$thread" configure-provider --provider codex --model "$model"
orbmux -c orb.json --thread "$thread" send
```

Set `thread` to the execution address returned by `park` and `model` to an ID available to the selected agent. Install the agent on the execution host, put its executable on the orb’s `PATH`, and configure its credentials there. Use the same provider ID in the CLI and in `orb.json`. For example, `"provider": "claude-code"` makes Claude Code the default. Omit `worker` to use the built-in launcher. An explicit `worker` array overrides the launcher for the orb’s configured provider.

| Provider ID | Launcher | Provider documentation |
| --- | --- | --- |
| `codex` | `codex app-server` | [Codex App Server](https://developers.openai.com/codex/app-server/) |
| `claude-code` | `claude` in streaming JSON mode | [Claude Code CLI](https://code.claude.com/docs/en/cli-reference) |
| `pi` | `pi` in JSON mode, or RPC for slash commands | [Pi CLI](https://docs.pi.dev/latest/cli) |
| `opencode` | `opencode acp` | [OpenCode ACP](https://opencode.ai/docs/cli/acp/) |
| `grok` | `grok agent stdio` | [Grok CLI](https://docs.grok.com/build/cli/reference) |
| `muse` | `muse acp` with `MUSE_EXPERIMENTAL_ACP=on` | [Muse Code ACP](https://meta-models.github.io/muse-code-sdk/next/guides/editors-acp/) |
| `deepseek-harness` | `dsh --profile acp` | [DeepSeek Harness ACP](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/acp/acp/README.md) |
| `qwen-code` | `qwen --acp` | [Qwen Code ACP](https://qwenlm.github.io/qwen-code-docs/en/developers/daemon/03-acp-bridge/) |
| `zcode` | `zcode` in streaming JSON mode | [ZCode CLI](https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/02-cli-reference.md) |
| `antigravity` | `agy acp` | [Antigravity CLI](https://antigravity.google/docs/cli/acp/) |
| `hermes-agent` | `hermes acp` with the `hermes-agent[acp]` extra installed | [Hermes Agent ACP](https://hermesagent.com/docs/user-guide/features/acp) |
| `mimo-code` | `mimo acp` | [MiMo Code ACP](https://github.com/XiaomiMiMo/MiMo-Code/blob/main/packages/cli/src/acp/README.md) |

Each agent starts in its thread’s directory. Orbmux saves the session ID for follow-ups, including after an orb restart. For Agent Client Protocol (ACP) servers that offer neither resume nor load, Orbmux starts a fresh session with recent conversation history. The reader shows the agent’s replies, tool activity and supported approval requests. For Pi, a `provider/model` ID selects a specific backend.

Orbmux runs standalone ZCode in `build` mode with its configured login and model. To select a ZCode model per thread and answer tool approvals in the reader, configure an API-key provider in ZCode and set `"provider": "zcode", "worker": ["zcode", "app-server", "--stdio"]` on its execution orb. [ZCode agent server](https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/design/v2/zcode-protocol-agent-server.md)

### Use slash commands in a thread

Press `/` in a thread, or type `/commands` in its reply field. Type to filter the menu and use the arrow keys to select a row. `Tab` completes a name so you can add arguments. `Enter` chooses a setting or runs a command. `Esc` closes the menu. To choose effort before sending a new draft, park it with `F5`, reopen it, set the effort and press `Enter` to send.

Codex shows its built-in commands as soon as you press `/`. A newly opened reader gets any cached model and effort choices with the thread. On the first lookup those choices fill in as Codex responds. During a refresh the last choices stay visible.

Each execution orb shares command catalogs across threads in the same working directory and treats them as fresh for five minutes. Pi catalogs also follow the selected model. Press `Ctrl+R` in the menu to refresh immediately, for example after installing a Pi extension.

- **Codex** supports these actions in the reader. Its native terminal also has commands for its own interface, including `/keymap` and `/theme`. After the first turn, `/native` shows how to reopen this same Codex session on the execution host. [Codex CLI commands](https://developers.openai.com/codex/cli/slash-commands/) · [Codex App Server](https://developers.openai.com/codex/app-server/)
  - Set `/model`, `/effort high`, or `/fast on` for subsequent turns. Available effort levels and Fast support come from the selected model. Use `/plan` to enable plan mode, `/plan <task>` to start planning, and `/plan off` to return to the default mode. These settings survive an orb restart.
  - Run `/review` on uncommitted changes, `/review base main`, `/review commit <sha>`, or `/review <instructions>`. Use `/compact` to free context in the current conversation and `/init` to have Codex prepare project instructions in `AGENTS.md`.
  - Inspect the thread with `/status`, the checkout with `/diff`, and the working directory with `/pwd` or `/cwd`. Use `/rename <name>` to change the title shown in Orbmux.
  - Browse `/skills`, `/mcp`, `/plugins`, and `/apps` from the execution host. Use `/skills <name> <task>` to invoke a skill and `/mcp verbose` to see tool names. Scroll long output with the arrow or page keys and press `Esc` to return.
- **Pi** offers `/compact` and the extensions, prompt templates and skills that Pi discovers in the thread’s workspace on its execution host. Commands run in order with the thread’s other turns. When an extension asks a question or requests confirmation, answer it in the reader. Interactive-only screens such as `/settings` require Pi’s own terminal. [Pi RPC commands](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc-commands.md#discoverable-commands)

## Run a thread with Codex

The native provider runs the signed-in `codex app-server` in the thread’s saved directory. Set `"provider": "codex"` in the execution orb’s config and omit `worker` to use the installed executable. Save this example as `orb.json` in a private state directory, point `workspace` at your checkout, and supply your own control token.

```json
{
  "thread": "local/main",
  "listen": "127.0.0.1:7441",
  "control_token": "replace-with-a-private-random-token",
  "workspace": "/path/to/your/checkout",
  "provider": "codex"
}
```

Start the orb with `orbmux -c orb.json serve`. From another shell, use `orbmux -c orb.json say 'your prompt'` and `orbmux -c orb.json status`. Each follow-up resumes the saved Codex thread and starts a new turn. The transcript, effective model and effort, and latest occupied context are available in `status`. A completed reply shows `Turn finished`. Codex can call `orbmux_submit_result` to put an explicit result into `Ready for review`.

For an open question or approval, use the `turn_id` and `id` in `summary.pending_request` with one of these commands.

```sh
orbmux -c orb.json answer TURN_ID REQUEST_ID 'your answer'
orbmux -c orb.json approve TURN_ID REQUEST_ID
orbmux -c orb.json decline TURN_ID REQUEST_ID
```

Pass a numeric request ID as `7` and a string containing that number as `'"7"'`. If a request groups multiple questions, pass a JSON object such as `'{"branch":"main","suite":"unit"}'` as the answer. To repeat the two-turn check with your own Codex account, run `cargo test --locked --test provider_events live_installed_codex -- --ignored --nocapture`.

## Detach or stop a turn

Closing a reader leaves its provider running on the execution orb. Reopen the same thread to see its partial reply and answer any outstanding request. The transcript keeps your answers and permission decisions in the order you sent them. Each turn runs in a private process group so a stop or an orb exit can also terminate child commands that stay in the group.

To interrupt a turn, copy `active.id` from its status and run `orbmux -c orb.json --thread HOST/ID stop TURN_ID`. A stale ID cannot stop a subsequent turn. The transcript retains the partial reply and records who stopped it. If the provider exits unexpectedly, the transcript records the failure. If the orb restarts mid-turn, it records the interruption and holds queued work for review. Check any external effects, then use `say` to start a follow-up.

## Accept a submitted result

When `status` shows `Ready for review`, read the submitted result and copy its `result_id`. Run `orbmux -c orb.json accept RESULT_ID` with that UUID to mark it `Done`. For another thread, use the same `--thread ORB/ID` on both commands. The orb records the accepted UUID in `accepted_result_id` and in turn history. Retrying the same acceptance is safe. A revised result gets its own UUID and needs a new acceptance.

### Reviewer plugin API

To register an independent reviewer, add a `reviewers` field to the execution orb’s config and restart the orb. Each entry maps a display name to a dedicated token of at least 16 printable, non-space ASCII characters. Give the plugin its token and the orb’s base URL. Manual review also works with this field omitted.

```json
{"reviewers": {"Callback QA": "replace-with-a-unique-reviewer-secret"}}
```

Send `Authorization: Bearer <reviewer token>` with each request. The paths below are relative to `/plugins/review/v1`.

| Request | Response |
| --- | --- |
| `GET /results` | All submitted versions on this execution host. Each row gives the session, execution host, thread, turn and result IDs, a `current` flag and the thread’s current `thread_status`. Add `?thread=HOST/ID` to filter the list. |
| `GET /results/RESULT_ID?thread=HOST/ID` | The selected version’s text and findings, its thread’s absolute `directory` and the live Git `checkout` with its root and branch. A plain directory has a null checkout. An unavailable checkout includes `checkout_error`. |
| `POST /results/RESULT_ID/findings?thread=HOST/ID` | The saved finding, including the reviewer name from its token and the orb’s Unix timestamp in `attached_at`. An unknown thread and result combination returns HTTP 404. |

Keep the result ID when starting a test. Run the check in the returned directory on the execution host, then post the report to that ID even if a revision arrives. The checkout can include uncommitted edits. For example, send this JSON with `Content-Type: application/json`.

```json
{"id":"77babd2b-4824-45e4-8c9a-5accd740e312","name":"Callback tests","outcome":"failed","text":"Three passed. The expired link still returned 200."}
```

Generate a UUID per finding and use `passed` or `failed` for the outcome. Report names are single-line and the text accepts up to 16,384 bytes. The first write returns HTTP 201. Replaying the same report with the same reviewer and result returns HTTP 200. Reusing that finding ID with different content returns HTTP 409. The thread reader displays each report under its submitted version. Only the user’s **Accept** action closes the task. [Standalone reviewer fixture](tests/fixtures/reviewer_plugin.py)

## Worker and delivery behavior

Threads in the same feature session automatically share their latest activity, including while their views are closed. Explicit pairs also share status across sessions. Run `orbmux -c orb.json --thread HOST/ID status` to see the latest report and its reporting time under `teammate_status`. The last report stays visible while its sender is offline. On reconnect, the orb checks membership and uses A2A `GetTask` to recover a missed completion before following the replacement task.

Select a thread in the dashboard and press **p**. Choose the other thread by its execution host and stable ID. **Enter** pairs the two threads and **u** unpairs them. Threads can have several peers across feature sessions. The nearest common host relays their A2A messages through the configured dashboard links while the readers are closed.

Command workers receive the current `peers` and can address a question with `"peer_message":{"to":"devbox/main","kind":"question","text":"Which test failed?"}`. Use `"finding"` to return evidence to the sender in `input.from`. New Codex conversations have an `orbmux_send_peer` tool with the same three arguments. Older Codex conversations receive a turn-specific message format when they resume, so they can send from the same conversation. The reader shows the sending address on each incoming question and finding. Messages wait through a human approval and survive a disconnected link. Unpairing revokes delivery and retains outstanding messages for inspection. Pairing the threads again starts a new exchange.

The operator can read the current peer addresses with `GET /pairs/members?thread=HOST/ID` or in the `peers` field of `status`. The dashboard saves membership through `POST /pairs` with `first`, `second`, and a `paired` boolean. Both addresses are stable execution thread keys.

### Ask a feature teammate to run a test

Address the tester by its execution host and thread ID. Threads in the same feature can exchange test requests without pairing. Codex uses `orbmux_teammate_test`. A command worker can return the same arguments in its report’s `peer_message` field.

```json
{
  "to": "devbox/callback",
  "test": {
    "action": "request",
    "request_id": "50b56d62-f870-4ff4-a3fa-7d50118c355c",
    "attempt_id": "31203c60-e456-42fd-be85-ce6ad3aecf8e",
    "revision": {"kind": "git", "repository": "ssh://git@example.org/oauth.git", "ref": "refs/heads/review", "commit": "d8f88961decc44ef387f1c0577a1e17e30a2a80a"},
    "check": "cargo test expired_callback",
    "setup": "Use the expired-link fixture",
    "expected": "An expired link offers a replacement",
    "artifacts": {"expired": {"path": "fixtures/expired.json"}}
  }
}
```

Use `handoff` on the requesting thread to obtain the published Git fields. The tester fetches the exact commit into a temporary detached checkout. Teammates using the same local worktree can specify `{"kind":"shared"}` to test its current edits. To test a build, use `{"kind":"build","version":"build-42","artifact":"release"}` and supply the named artifact.

Each artifact can be a path in the tested checkout, a base64 attachment such as `{"base64":"NDI="}`, or a path with its own `revision` containing `repository`, `ref` and `commit`. Use a pinned reference for larger files. A test message can carry up to 96 KiB of encoded test data.

| Action | What happens on the same request and attempt IDs |
| --- | --- |
| `needs_input` | The tester identifies a missing fixture or instruction in `missing`. The requester receives the current `test_spec`. |
| `supply` | The requester sends the missing fields or named artifacts. The tester checks access before starting the provider. |
| `report` | The tester returns `tested`, a list of `checks`, an `outcome` of `passed` or `failed`, and relevant failure `output`. |

Command workers receive the requester, prepared target, check, setup, expectation and local artifact paths in `test_run`. Send the report to `test_run.requester` and copy its `tested` value. The test uses the tester’s ordinary peer-turn and approval controls. An operator answer to a worker’s `needs_human` question continues the same attempt. The reader shows who sent each message, and `orbmux -c FILE --thread HOST/ID status` exposes the evidence under `test_attempts[attempt_id]`. Reconnecting retries the same delivery ID.

A failure on the current attempt queues a repair on the requesting thread. Its worker receives the failed `teammate_test`, the saved `test_spec` and a reserved `repair_attempt_id`. After publishing the fix, send the original tester a `request` with the same `request_id`, the reserved ID as `attempt_id`, the revised Git or build identity and any updated artifacts. The orb carries forward the check, setup, expectation and remaining artifacts. Each participating peer turn consumes that thread’s active Autopilot allowance. On a passing retest, the requester can submit the completed task for review. **Accept** marks that result **Done**.

### Worker turns

Each execution orb runs one provider turn per thread. Other threads can run while a provider is busy or waiting for approval. The orb’s configured default thread can have a `peer`. Newly parked threads are unpaired. The `worker` array names the executable and arguments, and the worker starts in the thread's saved directory. Give worker scripts an absolute path when using multiple directories. The sample Codex worker requires an authenticated Codex CLI on each host. It runs a fresh read-only `codex exec` for each turn with the goal, standing instructions, current input and up to 24 recent conversation events. The adapter also accepts `--sandbox workspace-write` for a workspace where you want it to edit files. [Codex worker](examples/codex_worker.py)

A worker reads one JSON request on stdin and writes one JSON report on stdout. The report’s `outcome` is `continue`, `wait_for_peer`, `needs_human`, or `done`. Its `text` explains the result. A plain string `peer_message` replies to the incoming sender or starts an exchange with the thread’s sole peer. Peer replies and scheduled turns both consume the active goal's allowance. After four consecutive peer messages, a further reply asks the user to take over. [Scripted worker example](examples/report_worker.py)

The request’s `teammate_status` array contains the latest report from each reporting teammate. To receive changes during the same turn, command workers can read one JSON report per line from the inherited file descriptor named by `ORBMUX_TEAMMATE_STATUS_FD`. Each report carries the sender’s `host/thread` address in `sender`, its stable feature key in `sender_session`, the `task_id`, A2A `state`, `activity`, Unix time in seconds in `reported_at`, `turn_number` and `revision`. Codex receives these reports as untrusted `additionalContext` at turn start and as tool output through `thread/inject_items` during the turn. They stay out of operator messages. Status updates leave the turn allowance and pending operator decisions intact.

Workers can also stream one JSON event per line before their final report, or finish the stream with a `completed`, `failed`, or `interrupted` event. A worker that emits a `started` event with a `provider_thread_id` receives that ID on its next turn. The orb associates stdout with the worker's claimed turn. For example, `{"event":"text_delta","text":"Checking the fixture"}` appends to its reply. A `request` carries its original string or numeric ID until a matching `request_resolved` or terminal event. A `readings` event can report any of `model`, `effort`, `context_used`, `context_limit` and `context_percent`. Omitted fields retain valid readings and an explicit null clears a field. Provider failures retain their structured error and partial reply. [Event types](src/model/lifecycle.rs) · [Streaming worker example](tests/fixtures/lifecycle_worker.py)

Each orb persists its inbox, outbox, goal and history beside its config. A sender retries undelivered messages. The recipient records the message ID before returning a receipt, so a retry produces one peer turn. If an orb restarts during a worker turn, it marks the interruption for human review before running more work. The `status` command shows these records, the current turn, the next scheduled check and outstanding human stops.

### A2A peer interface

The public agent card at `GET /.well-known/agent-card.json` advertises the A2A 1.0 JSON-RPC endpoint, `POST /a2a`, and streaming support. Send requests with `Content-Type: application/json`, `A2A-Version: 1.0`, and the configured peer bearer token. The operator token is for local controls. Orbmux uses the advertised RPC path through the configured SSH tunnel. A 404 on card discovery selects the prototype `POST /peer/messages` endpoint. [A2A 1.0 specification](https://a2a-protocol.org/v1.0.0/specification/)

- `SendMessage` delivers text to the thread named in `message.metadata.to`. Set `metadata.from` to the sender and `metadata.hops` to the reply depth. The message carries a stable `messageId`, the role `ROLE_USER`, and one or more text parts. The receiving thread address is its `contextId`. The orb returns a direct agent message whose `metadata.receiptFor` identifies the committed delivery. `SendStreamingMessage` returns that receipt in one server-sent event and closes.
- `ListTasks` lists turns visible to the authenticated peer. `GetTask` takes `params.id`, the owning orb’s persisted turn ID. `SubscribeToTask` takes the same ID and streams the current task followed by `statusUpdate` events through its terminal state. An open human decision appears as `TASK_STATE_INPUT_REQUIRED`. Each turn keeps its own task ID and remains available for lookup after restart.

The multi-host dashboard and tmux integration are tracked in the [product design](docs/superpowers/specs/2026-11-27-orbmux-design.md) and [milestone backlog](docs/tasks/first-agent-thread.md).

Open the [session and workspace wireframes](docs/wireframes/sessions-and-workspaces.html) or the [agent conversation wireframes](docs/wireframes/agent-harness.html) in a browser to review the terminal UX offline.
