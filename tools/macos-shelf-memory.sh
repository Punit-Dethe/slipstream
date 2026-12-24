#!/bin/bash
# Run in a logged-in macOS desktop session against an ad-hoc-signed app bundle.
set -euo pipefail

app=${1:?usage: macos-shelf-memory.sh APP_BINARY ARTIFACT_DIR}
out=${2:?expected artifact directory}
capture=${SLIPSTREAM_MEMORY_CAPTURE:-0}
scratch=$(mktemp -d "${TMPDIR:-/tmp}/slipstream-memory.XXXXXXXX")
pid=
cleanup() {
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -r "$scratch"
}
trap cleanup EXIT
mkdir -p "$out"
: > "$out/memory.txt"

cat > "$scratch/windows.swift" <<'SWIFT'
import CoreGraphics
import Foundation
let pid = Int(CommandLine.arguments[1])!
let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID)
    as? [[String: Any]] ?? []
let shelf = windows.first {
    ($0[kCGWindowOwnerPID as String] as? Int) == pid &&
    ($0[kCGWindowLayer as String] as? Int) == Int(CGWindowLevelForKey(.popUpMenuWindow)) &&
    (($0[kCGWindowBounds as String] as? [String: Double])?["Width"] ?? 0) > 200
}
guard let id = shelf?[kCGWindowNumber as String] as? Int else { exit(1) }
print(id)
SWIFT
xcrun swiftc "$scratch/windows.swift" -o "$scratch/shelf-visible"

wait_for_visibility() {
    local expected=$1
    for ((attempt=0; attempt<100; attempt++)); do
        kill -0 "$pid"
        if "$scratch/shelf-visible" "$pid" >/dev/null; then
            [[ "$expected" == open ]] && return 0
        else
            [[ "$expected" == closed ]] && return 0
        fi
        sleep 0.1
    done
    echo "Shelf never became $expected ($items items)" >&2
    return 1
}

sample() {
    local label="$items-$1"
    {
        echo "=== $label ==="
        ps -o pid,rss,vsz,comm -p "$pid"
        ps -M -p "$pid" | awk 'NR > 1 && NF { n++ } END {print "threads:", n}'
        vmmap -summary "$pid" > "$out/$label.vmmap.txt"
        awk '/^Physical footprint:/{print; found=1} END {exit !found}' "$out/$label.vmmap.txt"
    } | tee -a "$out/memory.txt"
}

toggle() {
    curl -fsS -H "X-Slipstream-Token: $(cat "$profile/api-token")" -X POST "$api/api/shelf/toggle" >/dev/null
    wait_for_visibility "$1"
}

for items in 0 500 5000; do
    profile="$scratch/$items"
    mkdir "$profile"
    cfg="$profile/config.json"
    target/release/cloudwind --config "$cfg" init
    target/release/examples/macos_memory_seed "$profile" "$items"
    python3 - "$cfg" "$capture" <<'PY'
import json, pathlib, sys
p = pathlib.Path(sys.argv[1])
d = json.loads(p.read_text())
d.update(receive_dir=str(p.parent / "receive"), lan_port=49986, ui_port=49987)
d["shelf"] = {
    "enabled": True, "clipboard_capture": sys.argv[2] == "1", "hover_open_enabled": False,
    "link_preview_opt_in": False, "retention": {"clipboard_max_items": 6000},
}
p.write_text(json.dumps(d))
PY
    api=http://127.0.0.1:49987
    SLINT_DESTROY_WINDOW_ON_HIDE=1 "$app" --config "$cfg" > "$out/$items-agent.log" 2>&1 &
    pid=$!
    for ((attempt=0; attempt<50; attempt++)); do
        kill -0 "$pid"
        if curl -fsS -H "X-Slipstream-Token: $(cat "$profile/api-token")" "$api/api/shelf/overview" > "$out/$items-overview.json" 2>/dev/null; then
            break
        fi
        sleep 0.2
    done
    python3 - "$out/$items-overview.json" "$items" <<'PY'
import json, pathlib, sys
d = json.loads(pathlib.Path(sys.argv[1]).read_text())
assert d["available"] and d["counts"]["history"] == int(sys.argv[2]), d
PY
    sleep 5
    wait_for_visibility closed
    sample never-opened
    toggle open
    sleep 1
    sample first-open
    screencapture -x "$out/$items-shelf.png"
    if [[ "$items" == 500 ]]; then
        shelf_window=$("$scratch/shelf-visible" "$pid")
        screencapture -x -o -l "$shelf_window" "$out/$items-shelf-window.png"
    fi
    toggle closed
    sleep 10
    sample closed-10s
    if [[ "$items" == 5000 ]]; then
        sleep 50
        sample closed-60s
        # The existing post-hide settle timer expires at 65 s. Sample after it.
        sleep 10
        top -l 2 -s 10 -c d -pid "$pid" -stats pid,threads,idlew,cpu > "$out/idle-wakeups.txt"
        for ((cycle=1; cycle<20; cycle++)); do
            toggle open
            sleep 0.35
            toggle closed
        done
        sleep 10
        sample closed-20-cycles
        screencapture -x "$out/closed-20-cycles.png"
        if [[ "$capture" == 1 ]]; then
            curl -fsS -H "X-Slipstream-Token: $(cat "$profile/api-token")" -H 'Content-Type: application/json' \
                -d '{"shelf":{"clipboard_capture":false}}' "$api/api/settings" >/dev/null
            sleep 70
            top -l 2 -s 10 -c d -pid "$pid" -stats pid,threads,idlew,cpu \
                > "$out/idle-wakeups-capture-off.txt"
        fi
    fi
    kill "$pid"
    wait "$pid" || true
    pid=
done
