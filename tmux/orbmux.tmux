#!/usr/bin/env bash
set -eu

dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
option() { tmux show-option -gqv "$1"; }

if (( $# )); then
    # Hooks from an earlier install can still fire before tmux reloads.
    case $1 in register|sync-session|workspace-visit) exit 0 ;; esac
    bin=$(option @orbmux-bin)
    bin=${bin:-"$dir/../target/release/orbmux"}
    override=$(option @orbmux-config)
    config=${override:-${XDG_CONFIG_HOME:-$HOME/.config}/orbmux/orb.json}
    config=${config/#\~\//"$HOME"/}
    if [[ ! -r $config ]]; then
        [[ $1 == sync-window ]] && exit 0
        tmux display-message "Set @orbmux-config to your orb configuration"
        exit 1
    fi
    if [[ $1 == toggle ]]; then
        if error=$("$bin" -c "$config" tmux "$@" 2>&1); then exit 0; fi
        tmux display-message -c "$2" "Orbmux: ${error//#/##}"
        exit 1
    fi
    if [[ -z $override ]]; then "$bin" -c "$config" start; fi
    exec "$bin" -c "$config" tmux "$@"
fi

if [[ -z $(option @orbmux-bin) ]]; then
    cargo build --quiet --locked --release --manifest-path "$dir/../Cargo.toml" --target-dir "$dir/../target"
fi
tmux set-option -g @orbmux-script "$dir/orbmux.tmux"

# A reload may change any key. Restore the exact binding we wrapped only
# while it is still ours, so a user's newly sourced binding takes precedence.
for action in thread dashboard picker workspace; do
    old=$(option "@orbmux-bound-$action")
    if [[ -n $old && $(tmux list-keys -T prefix "$old" 2>/dev/null) == *'@orbmux-script'* ]]; then
        original=$(option "@orbmux-original-$action")
        if [[ -n $original ]]; then
            tmux source-file - <<< "$original"
        else
            tmux unbind-key -T prefix "$old"
        fi
    fi
done

# Retire only Orbmux's own indexed hooks, including those installed by previous versions.
for hook in 'after-new-session[812]' 'session-created[805]' 'client-session-changed[812]' 'client-detached[812]' 'session-renamed[805]' 'window-renamed[805]'; do
    if [[ $(tmux show-hooks -g "$hook" 2>/dev/null) == *'@orbmux-'* ]]; then
        tmux set-hook -gu "$hook"
    fi
done

dashboard=$(option @orbmux-key)
dashboard=${dashboard:-a}
# Import the effective prefix table after restoring any bindings we wrapped.
bindings=$(tmux list-keys -T prefix)
native_key() {
    awk -v action="$1" -v usual="$2" '
        { for (i=2; i+3<=NF; i++) if ($i == "-T" && $(i+1) == "prefix") {
            cmd=$(i+3)
            if (cmd == "choose-tree") {
                cmd="windows"
                for (j=i+4; j<=NF && $j ~ /^-[a-zA-Z]+$/; j++)
                    if ($j ~ /s/) { cmd="sessions"; break }
            }
            if (cmd == action) {
                candidate=$(i+2)
                if (candidate == usual) { key=usual; exit }
                if (!key) key=candidate
            }
        } }
        END { print key ? key : usual }' <<< "$bindings"
}
picker=$(option @orbmux-new-window-key)
picker=${picker:-$(native_key new-window c)}
workspace=$(option @orbmux-workspace-key)
workspace=${workspace:-$(native_key windows w)}
sessions=$(option @orbmux-session-key)
sessions=${sessions:-$(native_key sessions s)}
if [[ $workspace == "$sessions" || $picker == "$sessions" || $dashboard == "$sessions" || $picker == "$dashboard" || $workspace == "$picker" || $workspace == "$dashboard" ]]; then
    tmux display-message 'Choose distinct Orbmux switch, new-thread, workspace and session keys'
    exit 1
fi
thread=$(option @orbmux-thread-key)
if [[ $thread == "$dashboard" ]]; then
    tmux display-message 'Choose distinct Orbmux switch and thread tab keys'
    exit 1
fi
tmux set-option -g @orbmux-bound-picker "$picker"
tmux set-option -g @orbmux-bound-workspace "$workspace"
tmux set-option -g @orbmux-bound-sessions "$sessions"

viewer='#{q:client_name} #{q:session_id} #{q:pane_id}'
for action in dashboard thread; do
    key=${!action}
    tmux set-option -g "@orbmux-bound-$action" "$key"
    [[ -n $key ]] || continue
    binding=$(tmux list-keys -T prefix "$key" 2>/dev/null || :)
    tmux set-option -g "@orbmux-original-$action" "$binding"
    if [[ $action == dashboard ]]; then
        tmux bind-key -T prefix "$key" run-shell "bash #{q:@orbmux-script} toggle $viewer"
    else
        tmux bind-key -T prefix "$key" run-shell -b "bash #{q:@orbmux-script} choose $viewer"
        tmux set-hook -g 'window-renamed[805]' 'if-shell -F "#{@orbmux-thread}" { run-shell "bash #{q:@orbmux-script} sync-window #{q:hook_window}" }'
    fi
done
