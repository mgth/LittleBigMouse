#!/usr/bin/env bash
#
# run-lbm.sh — Dev launcher for the in-progress LittleBigMouse build on Linux.
#
# Linux counterpart of run-lbm.ps1. Builds the Rust workspace (rust/) and relaunches
# the window, lbm-app. lbm-app starts the agent beside it (lbm-agent, same target
# directory) when none answers, and the agent starts the hook beside itself
# (lbm-hook): the three binaries cargo leaves in rust/target/<profile> are already
# laid out the way the package installs them, so nothing is staged.
#
# No elevation is needed on Linux — but the evdev/uinput hook backend needs read
# access to /dev/input and write access to /dev/uinput (be in the `input` group, or
# install a udev rule); without it the hook falls back to the Wayland portal / X11
# backend, and the window says so.
#
# Relaunching stops every running LittleBigMouse of this user first — this build's,
# an installed one, or the old Avalonia UI — since only one agent may hold the mice.
#
# Usage (from anywhere):
#   ./run-lbm.sh [options]
#
# Options:
#   -c, --config <Release|Debug>   build profile (default: Release)
#       --no-build                 skip compilation, just relaunch
#       --no-launch                build only: leave the running instance alone
#   -h, --help                     show this help

set -uo pipefail

CONFIG="Release"
NO_BUILD=0
NO_LAUNCH=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        -c|--config)   CONFIG="${2:-}"; shift 2 ;;
        --no-build)    NO_BUILD=1; shift ;;
        --no-launch)   NO_LAUNCH=1; shift ;;
        -h|--help)     sed -n '3,/^$/p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
done

if [[ "$CONFIG" != "Release" && "$CONFIG" != "Debug" ]]; then
    echo "Invalid --config '$CONFIG' (expected Release or Debug)" >&2
    exit 2
fi

# --- paths --------------------------------------------------------------------
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUST_DIR="$ROOT/rust"
if [[ "$CONFIG" == "Release" ]]; then PROFILE_DIR="release"; else PROFILE_DIR="debug"; fi
# Honour CARGO_TARGET_DIR the way cargo does, or the launch would look in the wrong tree.
TARGET_DIR="${CARGO_TARGET_DIR:-$RUST_DIR/target}"
[[ "$TARGET_DIR" == /* ]] || TARGET_DIR="$RUST_DIR/$TARGET_DIR"
BIN_DIR="$TARGET_DIR/$PROFILE_DIR"
APP="$BIN_DIR/lbm-app"
LOG="${TMPDIR:-/tmp}/lbm-app.log"

# Colours (skipped when not a TTY).
if [[ -t 1 ]]; then C='\033[36m'; D='\033[90m'; Y='\033[33m'; G='\033[32m'; R='\033[31m'; N='\033[0m'
else C=''; D=''; Y=''; G=''; R=''; N=''; fi
step() { echo -e "\n${C}==> $*${N}"; }
note() { echo -e "    ${D}$*${N}"; }
warn() { echo -e "${Y}!!  $*${N}"; }

# 1. build. lbm-app, lbm-agent and lbm-hook are three packages of one workspace, so a
#    plain `cargo build` builds them in one go, with the same profile — which is what
#    lets lbm-app find the agent it starts (it only looks beside itself).
if [[ "$NO_BUILD" -eq 0 ]]; then
    step "Building the Rust workspace  (cargo build, $CONFIG)"
    command -v cargo >/dev/null 2>&1 || { echo -e "${R}cargo not available${N}"; exit 1; }
    CARGO_ARGS=(build --manifest-path "$RUST_DIR/Cargo.toml" --bin lbm-app --bin lbm-agent --bin lbm-hook)
    [[ "$CONFIG" == "Release" ]] && CARGO_ARGS+=(--release)
    cargo "${CARGO_ARGS[@]}" || { echo -e "${R}cargo build failed${N}"; exit 1; }
fi

for bin in lbm-app lbm-agent lbm-hook; do
    [[ -x "$BIN_DIR/$bin" ]] || { echo -e "${R}missing $BIN_DIR/$bin${N}"; exit 1; }
done

if [[ "$NO_LAUNCH" -ne 0 ]]; then
    note "built in $BIN_DIR — not launched"
    echo -e "\n${G}Done.${N}"
    exit 0
fi

# 2. stop running instance(s), window first, then the agent, then the hook.
#
#    ORDER AND WAITING BOTH MATTER. A window that finds no agent starts one, and an
#    agent supervises its hook: take the agent while a window is still up and a
#    replacement can appear, still holding the mice, with a different PID — it reads
#    as a kill that failed rather than a spawn that should not have happened. pkill
#    only delivers the signal, so each step waits for its processes to be gone.
#
#    Exact process names (pgrep -x): this catches any user's-own instance whatever
#    its directory — this tree, another worktree, ~/.local/lib or /usr/lib. The old
#    Avalonia UI is matched too, for a machine coming from a 5.x build: it relaunches
#    its daemon as long as it lives. EVIOCGRAB releases on process exit, so killing
#    the hook also frees any grabbed mice.
step "Stopping running instance(s)"

running() {  # running <name>...
    local name
    for name in "$@"; do pgrep -u "$UID" -x "$name" >/dev/null 2>&1 && return 0; done
    return 1
}

stop() {  # stop <label> <name>...
    local label="$1"; shift
    if ! running "$@"; then note "no $label running"; return; fi
    local name tries=50
    for name in "$@"; do pkill -u "$UID" -x "$name" 2>/dev/null; done
    while (( tries-- > 0 )); do running "$@" || { note "$label stopped"; return; }; sleep 0.1; done
    warn "$label still up 5s after SIGTERM — forcing"
    for name in "$@"; do pkill -9 -u "$UID" -x "$name" 2>/dev/null; done
    tries=20
    while (( tries-- > 0 )); do running "$@" || return; sleep 0.1; done
    warn "$label survived SIGKILL"
}

# pgrep -x compares the kernel's 15-character comm: "LittleBigMouse.Ui.Avalonia"
# shows up as "LittleBigMouse." there.
stop "window" lbm-app "LittleBigMouse."
stop "agent" lbm-agent
stop "hook" lbm-hook

# A hook back from the dead means something outside this script relaunched it. Say
# so loudly: it is holding the mice, and launching on top of it is how you end up
# debugging the previous build's grab.
sleep 0.5
if running lbm-hook; then
    warn "a hook reappeared after the kill (pid $(pgrep -u "$UID" -x lbm-hook | tr '\n' ' ')) — it holds the mice"
fi

# 3. launch (detached; logs to $LOG so the terminal stays free). The agent the window
#    starts writes its own rotating log; the window's stderr lands here.
step "Launching LittleBigMouse  ($APP)"
nohup "$APP" >"$LOG" 2>&1 &
disown
note "pid $! — window log: $LOG"

echo -e "\n${G}Done.${N}"
