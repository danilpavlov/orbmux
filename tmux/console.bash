# Bash reads this on the terminal handed over by the tmux client.
orbmux() {
    "$ORBMUX_BIN" --config "$ORBMUX_CONFIG" "$@"
}

PS1='orbmux \w $ '
HISTFILE=/dev/null
# Readline accepts the same prefix chord to leave this optional shell.
_orbmux_readline_key() {
    local key=$1 capability
    case $key in
        C-Space) printf '\\C-@' ;;
        C-?) printf '\\C-%s' "${key#C-}" ;;
        M-*) printf '\\e'; _orbmux_readline_key "${key#M-}" ;;
        Space) printf '\\x20' ;;
        Escape) printf '\\e' ;;
        Enter) printf '\\r' ;;
        Tab) printf '\\t' ;;
        ?|F[0-9]|F[0-9][0-9]|Up|Down|Left|Right|Home|End|BSpace)
            case $key in
                ?) printf '%s' "$key" ;;
                *) case $key in
                       F*) capability=kf${key#F} ;;
                       Up) capability=kcuu1 ;; Down) capability=kcud1 ;;
                       Left) capability=kcub1 ;; Right) capability=kcuf1 ;;
                       Home) capability=khome ;; End) capability=kend ;;
                       BSpace) capability=kbs ;;
                   esac
                   tput "$capability" ;;
            esac | od -An -tx1 | awk '{for (i=1; i<=NF; i++) printf "\\x%s", $i}'
            ;;
        *) return 1 ;;
    esac
}
for _prefix in "$ORBMUX_PREFIX" "$ORBMUX_PREFIX2"; do
    if _p=$(_orbmux_readline_key "$_prefix") && _k=$(_orbmux_readline_key "$ORBMUX_KEY") && [[ -n $_p && -n $_k ]]; then
        bind -x "\"${_p}${_k}\":exit"
    fi
done
printf 'Run orbmux for the dashboard, or exit to return to tmux.\n'
