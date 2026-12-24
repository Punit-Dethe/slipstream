#!/usr/bin/env bash
set -euo pipefail

checkout=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
support_directory="$checkout/.slipstream-dev"
profile="$support_directory/profile"
binaries="$checkout/target/debug"
local_api=http://127.0.0.1:49887

umask 077
mkdir -p "$profile"
exec 9>"$profile/launch.lock"
stop_request="$profile/stop-request"

if [[ "${1:-}" == --stop ]]; then
    if flock -n 9; then
        printf 'Slipstream development session is already stopped.\n'
    else
        touch "$stop_request"
        if ! flock -w 20 9; then
            printf 'Slipstream has not stopped yet.\n' >&2
            exit 1
        fi
        printf 'Slipstream development session stopped.\n'
    fi
    exit 0
fi

if ! flock -n 9; then
    printf 'Slipstream development session is already running.\n'
    exit 0
fi
rm -f -- "$stop_request"

if [[ "${1:-}" == --build || ! -x "$binaries/cloudwind" || ! -x "$binaries/cloudwind-desktop" ]]; then
    export CARGO_HOME="$support_directory/toolchain/cargo"
    export RUSTUP_HOME="$support_directory/toolchain/rustup"
    export PATH="$CARGO_HOME/bin:$PATH"
    export CARGO_PROFILE_DEV_DEBUG=line-tables-only
    export CARGO_INCREMENTAL=0
    export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}"
    cd "$checkout"
    cargo build --locked -p cloudwind-agent --features shelf --bins
    cargo build --locked -p cloudwind-desktop
fi

export XDG_CONFIG_HOME="$profile/config"
export XDG_DATA_HOME="$profile/data"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$profile/receive"

if [[ ${XDG_SESSION_TYPE:-} == x11 ]]; then
    runtime_path="$profile/runtime-path"
    runtime_dir=$(cat "$runtime_path" 2>/dev/null || true)
    if [[ ! -d "$runtime_dir" ]]; then
        runtime_dir=$(mktemp -d /tmp/slipstream-dev.XXXXXXXX)
        printf '%s\n' "$runtime_dir" >"$runtime_path"
    fi
    export XDG_RUNTIME_DIR="$runtime_dir"
fi

config="$profile/config.json"
if [[ ! -e "$config" ]]; then
    "$binaries/cloudwind" --config "$config" init
    python3 - "$config" "$profile/receive" <<'PY'
import json
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
config = json.loads(path.read_text())
config.update(receive_dir=sys.argv[2], lan_port=49886, ui_port=49887)
path.write_text(json.dumps(config, indent=2) + "\n")
PY
fi

api_ready() {
    curl --noproxy '*' -fsS --max-time 1 "$local_api/api/status" >/dev/null 2>&1
}

agent_pid=
desktop_pid=
stop_children() {
    if [[ -n "$desktop_pid" ]]; then
        kill "$desktop_pid" 2>/dev/null || true
    fi
    if [[ -n "$agent_pid" ]]; then
        kill "$agent_pid" 2>/dev/null || true
    fi
    wait 2>/dev/null || true
}
trap stop_children EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if ! api_ready; then
    "$binaries/cloudwind" --config "$config" run --bind 127.0.0.1 \
        </dev/null >>"$profile/agent.log" 2>&1 9>&- &
    agent_pid=$!
    for attempt in {1..50}; do
        if api_ready; then
            break
        fi
        sleep 0.2
    done
    if ! api_ready; then
        printf 'Slipstream agent did not start. See %s\n' "$profile/agent.log" >&2
        exit 1
    fi
else
    printf 'Port 49887 is already serving Slipstream. Stop that instance first.\n' >&2
    exit 1
fi

"$binaries/cloudwind-desktop" --api "$local_api" --page library \
    </dev/null >>"$profile/desktop.log" 2>&1 9>&- &
desktop_pid=$!

printf 'Slipstream development session started. Press Ctrl+C to stop it.\n'
while kill -0 "$agent_pid" 2>/dev/null; do
    if [[ -e "$stop_request" ]]; then
        break
    fi
    sleep 0.25
done
