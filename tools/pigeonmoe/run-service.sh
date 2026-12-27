#!/bin/sh
# Portable process-manager entry point for one unpacked server bundle.
set -eu
umask 077
root=$(CDPATH='' cd -P "$(dirname "$0")" && pwd)
instance=${HORIZON_SERVER_DIR:-"$root/instance"}
instance=$(CDPATH='' cd -P "$instance" && pwd)
cd "$instance"

read_secret() {
    file=$1
    if [ ! -f "$file" ] || [ -L "$file" ]; then
        echo "Expected a regular file for $file" >&2
        return 1
    fi
    case $(uname -s) in
        Darwin) identity=$(stat -f '%u:%Lp' "$file") ;;
        *) identity=$(stat -c '%u:%a' "$file") ;;
    esac
    case "$identity" in
        "$(id -u):600"|"$(id -u):400") ;;
        *) echo "$file must belong to this user and have mode 400 or 600" >&2; return 1 ;;
    esac
    cat "$file"
}

check_area() {
    # Slimefun-only instances keep the ordinary supervisor launch path.
    [ -f horizon-mods.txt ] || return 0
    grep -Eq '^[[:space:]]*mod\.purtmarsarea[[:space:]]*:[[:space:]]*true[[:space:]]*$' horizon-mods.txt ||
        { [ "$?" = 1 ] && return 0; return 1; }
    for py in python3 python3.12 python3.13 python3.14 python3.11; do
        if "$py" -IB -c 'import tomllib' 2>/dev/null; then
            "$py" -IB "$root/preflight_area.py" "$instance"
            return
        fi
    done
    echo "PurtmarsArea preflight requires Python 3.11 or newer" >&2
    return 1
}

if [ -z "${HORIZON_PIGEONAUTH_KEY:-}" ] && { [ -e .pigeonauth-key ] || [ -L .pigeonauth-key ]; }; then
    HORIZON_PIGEONAUTH_KEY=$(read_secret .pigeonauth-key)
    export HORIZON_PIGEONAUTH_KEY
fi
case "${1:-}" in
    auth)
        : "${HORIZON_PIGEONAUTH_KEY:?supply the shared authentication key}"
        unset HORIZON_PANEL_ACCESS_KEY
        export PIGEONAUTH_BIND="${PIGEONAUTH_BIND:-127.0.0.1:38721}"
        export PIGEONAUTH_DATABASE="${PIGEONAUTH_DATABASE:-$instance/pigeonauth.sqlite3}"
        exec "$root/auth/pigeon-auth"
        ;;
    server|preflight)
        check_area
        if [ -n "${HORIZON_PIGEONAUTH_KEY:-}" ]; then
            if [ -z "${HORIZON_PIGEONAUTH_OFFLINE_HOST:-}" ] && { [ -e .pigeonauth-host ] || [ -L .pigeonauth-host ]; }; then
                HORIZON_PIGEONAUTH_OFFLINE_HOST=$(read_secret .pigeonauth-host)
                export HORIZON_PIGEONAUTH_OFFLINE_HOST
            fi
            export HORIZON_PIGEONAUTH_URL="${HORIZON_PIGEONAUTH_URL:-http://${PIGEONAUTH_BIND:-127.0.0.1:38721}}"
        fi
        if [ -z "${HORIZON_PANEL_ACCESS_KEY:-}" ] && { [ -e .panel-access-key ] || [ -L .panel-access-key ]; }; then
            HORIZON_PANEL_ACCESS_KEY=$(read_secret .panel-access-key)
            export HORIZON_PANEL_ACCESS_KEY
        fi
        unset PIGEONAUTH_DATABASE PIGEONAUTH_PROFILE_PROXY PIGEONAUTH_BIND
        export HORIZON_NO_UPDATE_CHECK=1
        if [ "$1" = preflight ]; then
            exec "$root/runtime/horizon-server" --dir "$instance" preflight
        fi
        exec "$root/runtime/horizon-server" --dir "$instance" run
        ;;
    *) echo "Usage: $0 preflight|auth|server" >&2; exit 2 ;;
esac
