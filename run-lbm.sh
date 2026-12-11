#!/usr/bin/env bash
#
# run-lbm.sh — Dev launcher for the in-progress LittleBigMouse build on Linux.
#
# Linux counterpart of run-lbm.ps1. Builds the Rust workspace (rust/) and relaunches
# the window, lbm-app. lbm-app starts the agent beside it (lbm-agent, same target
# directory) when none answers, and the agent starts the hook beside itself
# (lbm-hook): the three binaries cargo leaves in its target directory are already
# laid out the way the package installs them, so nothing is staged.
#
# No elevation is needed on Linux — but the evdev/uinput hook backend needs read
# access to /dev/input and write access to /dev/uinput (be in the `input` group, or
# install a udev rule); without it the hook falls back to the Wayland portal / X11
# backend, and the window says so.
#
# Relaunching restarts this user's agent and hook, whichever build or install they
# come from, since only one agent may hold the mice. The agent is asked to quit the
# way the tray's Quit does (SIGTERM: it tells the hook to quit and puts back the
# outputs it gapped); signals at the hook are only the fallback. An old Avalonia UI is
# stopped. An open Rust window is never closed behind your back: the launcher stops
# and asks you to close it, since it may hold edits that only a save keeps.
#
# Usage (from anywhere):
#   ./run-lbm.sh [options]
#
# Options:
#   -c, --config <Release|Debug>   build profile (default: Release)
#       --no-build                 skip compilation, just relaunch
#       --no-launch                build only: leave the running instance alone
#       --replace-window           relaunch even with a Rust window open: it hands
#                                  its layout draft to the new one (lbm-app
#                                  --replace); edits outside the layout (a wallpaper
#                                  not applied yet, options queued while
#                                  disconnected) are lost
#       --stop                     stop the agent and the hook, then exit (the end of
#                                  a real-hook test session); fails if either
#                                  survives. A Rust window stays open, disconnected:
#                                  the message says how to bring its agent back to
#                                  save
#   -h, --help                     show this help

set -uo pipefail

CONFIG="Release"
NO_BUILD=0
NO_LAUNCH=0
STOP_ONLY=0
REPLACE_WINDOW=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        -c|--config)   CONFIG="${2:-}"; shift 2 ;;
        --no-build)    NO_BUILD=1; shift ;;
        --no-launch)   NO_LAUNCH=1; shift ;;
        --stop)        STOP_ONLY=1; shift ;;
        --replace-window) REPLACE_WINDOW=1; shift ;;
        -h|--help)     sed -n '3,/^$/p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
done

if [[ "$CONFIG" != "Release" && "$CONFIG" != "Debug" ]]; then
    echo "Invalid --config '$CONFIG' (expected Release or Debug)" >&2
    exit 2
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MANIFEST="$ROOT/rust/Cargo.toml"
LOG="${TMPDIR:-/tmp}/lbm-app.log"

# Colours (skipped when not a TTY).
if [[ -t 1 ]]; then C='\033[36m'; D='\033[90m'; Y='\033[33m'; G='\033[32m'; R='\033[31m'; N='\033[0m'
else C=''; D=''; Y=''; G=''; R=''; N=''; fi
step() { echo -e "\n${C}==> $*${N}"; }
note() { echo -e "    ${D}$*${N}"; }
warn() { echo -e "${Y}!!  $*${N}"; }
die()  { echo -e "${R}$*${N}" >&2; exit 1; }

# --- this user's LittleBigMouse processes ------------------------------------------
#
# Recognised by the executable they run (/proc/<pid>/exe), not by their process name:
# a window opened through the package's /usr/bin/littlebigmouse symlink is named
# "littlebigmouse", an old UI run through `dotnet …dll` is named "dotnet". The kernel
# resolves the exe link, so both read as the real binary here. A rebuild leaves a
# running image as "<path> (deleted)".
pids_of() {  # pids_of window|rust-window|legacy-window|agent|hook
    local kind="$1" dir pid exe base
    for dir in /proc/[0-9]*; do
        pid="${dir#/proc/}"
        [[ -O "$dir" ]] || continue
        exe="$(readlink "$dir/exe" 2>/dev/null)" || continue
        base="${exe##*/}"; base="${base% (deleted)}"
        case "$kind:$base" in
            rust-window:lbm-app|window:lbm-app|agent:lbm-agent|hook:lbm-hook) echo "$pid" ;;
            legacy-window:LittleBigMouse.Ui.Avalonia|window:LittleBigMouse.Ui.Avalonia) echo "$pid" ;;
            legacy-window:dotnet*|window:dotnet*)
                tr '\0' '\n' <"$dir/cmdline" 2>/dev/null \
                    | grep -q 'LittleBigMouse\.Ui\.Avalonia\.dll$' && echo "$pid" ;;
        esac
    done
}

running() { [[ -n "$(pids_of "$1")" ]]; }

# stop <label> <kind> <first signal>: signal, wait up to 5 s, then SIGTERM, then
# SIGKILL. A first signal of WAIT sends nothing: the process was told to leave already.
stop() {
    local label="$1" kind="$2" signal="$3" pids tries next
    pids="$(pids_of "$kind")"
    if [[ -z "$pids" ]]; then note "no $label running"; return; fi
    for next in "$signal" TERM KILL; do
        # shellcheck disable=SC2086
        [[ "$next" == WAIT ]] || kill "-$next" $pids 2>/dev/null
        tries=50
        while (( tries-- > 0 )); do
            running "$kind" || { note "$label stopped"; return; }
            sleep 0.1
        done
        pids="$(pids_of "$kind")"
        [[ "$next" == KILL || "$next" == WAIT ]] || warn "$label still up 5s after SIG$next"
        [[ "$next" == WAIT ]] && warn "$label still up 5s after its Quit"
    done
    warn "$label survived SIGKILL (pid $(echo $pids))"
}

# The agent, then the hook. SIGTERM is the agent's ordered way out, the same as the
# tray's Quit: it tells the hook to quit — which releases the grabbed devices and any
# held button — and puts back the outputs the engine gapped (Plasma, portal fallback).
# The hook is then given the time to leave on its own; signals at it are the fallback
# for a hook the agent could not reach. An agent older than that way out dies on the
# signal; the next agent's start puts the outputs back (recover_stale).
#
# A window that has talked to an agent never starts another one, but a window still
# starting does, once, on its first attempt to connect: the stop is repeated until
# nothing comes back for SETTLE seconds. Returns 1 if an agent or a hook survives.
SETTLE=3
stop_resident() {
    local round hook_first ticks
    for round in 1 2 3; do
        hook_first=TERM
        running agent && hook_first=WAIT  # an agent there tells its hook to quit
        stop "agent" agent TERM
        stop "hook" hook "$hook_first"
        ticks=$((SETTLE * 10))
        while (( ticks-- > 0 )); do
            if running agent || running hook; then break; fi
            sleep 0.1
        done
        if ! running agent && ! running hook; then return 0; fi
        warn "an agent or hook came back (pid $(echo $(pids_of agent) $(pids_of hook))) — a starting window launched it; stopping again"
    done
    warn "an agent or hook is still running (pid $(echo $(pids_of agent) $(pids_of hook))) — it may hold the mice"
    return 1
}

# An open Rust window may hold edits that only a save keeps: closing it is the user's
# call. --replace hands over the layout draft and nothing else.
window_note() {
    warn "a LittleBigMouse window is open (pid $(echo $(pids_of rust-window)))"
    note "Save or cancel your edits and close it, then run this again — or pass"
    note "--replace-window to carry its layout draft over (other unsaved edits are lost)."
}

if [[ "$STOP_ONLY" -ne 0 ]]; then
    step "Stopping LittleBigMouse"
    # The agent this window would need to save: named before it goes.
    AGENT_EXE="$(for pid in $(pids_of agent); do readlink "/proc/$pid/exe"; done | head -1)"
    AGENT_EXE="${AGENT_EXE% (deleted)}"
    stop "old Avalonia UI" legacy-window TERM
    stop_resident; STOPPED=$?
    if running rust-window; then
        # Releasing the mice comes first, so the window is left as it is: only the
        # agent writes, so its edits can be saved once an agent is back, and it
        # reconnects to one by itself.
        warn "the window stays open, disconnected: it cannot save until an agent runs again"
        if [[ -n "$AGENT_EXE" ]]; then
            note "To save its edits, start the agent again (it starts the hook):  $AGENT_EXE &"
        fi
        note "then save or cancel in the window, close it, and run --stop again."
    fi
    [[ "$STOPPED" -eq 0 ]] || die "LittleBigMouse is not fully stopped"
    echo -e "\n${G}Done.${N}"
    exit 0
fi

# --- build ---------------------------------------------------------------------------
#
# The binaries are taken where cargo says it put them, never from a guessed path: a
# CARGO_TARGET_DIR (relative to the caller's directory), a configured build.target-dir
# or an explicit build target all move them. lbm-app, lbm-agent and lbm-hook are
# packages of one workspace built in one go with one profile, so they land in one
# directory — which is what lets lbm-app find the agent it starts.
#
# --no-build reuses the directory the last build reported, recorded in cargo's own
# target directory (one record per profile): cargo has no stable way to say where a
# build would go without building, and a guessed path picks a stale binary. The record
# carries a fingerprint of the configuration that decides the layout (the CARGO_*
# variables and every cargo config file cargo reads from here), and is refused once
# that changed: a build.target added or removed since moves the binaries.
command -v cargo >/dev/null 2>&1 || die "cargo not available"
CARGO_ARGS=(--manifest-path "$MANIFEST" --bin lbm-app --bin lbm-agent --bin lbm-hook)
[[ "$CONFIG" == "Release" ]] && CARGO_ARGS+=(--release)
TARGET_DIR="$(cargo metadata --manifest-path "$MANIFEST" --format-version 1 --no-deps 2>/dev/null \
    | grep -o '"target_directory":"[^"]*"' | sed 's/^"target_directory":"//; s/"$//')"
[[ -n "$TARGET_DIR" ]] || die "cargo metadata failed"
RECORD="$TARGET_DIR/run-lbm-$CONFIG.path"

cargo_config_fingerprint() {
    {
        env | grep -E '^CARGO_(BUILD_TARGET|BUILD_TARGET_DIR|TARGET_DIR)=' | sort
        # Config discovery as cargo does it: the current directory and each parent,
        # then CARGO_HOME.
        local dir="$PWD" file
        while :; do
            for file in "$dir/.cargo/config.toml" "$dir/.cargo/config"; do
                [[ -f "$file" ]] && { echo "== $file"; cat "$file"; }
            done
            [[ "$dir" == / ]] && break
            dir="${dir%/*}"; [[ -n "$dir" ]] || dir=/
        done
        for file in "${CARGO_HOME:-$HOME/.cargo}/config.toml" "${CARGO_HOME:-$HOME/.cargo}/config"; do
            [[ -f "$file" ]] && { echo "== $file"; cat "$file"; }
        done
    } | sha256sum | cut -d' ' -f1
}
FINGERPRINT="$(cargo_config_fingerprint)"

# Refuse before building or stopping anything: nothing is lost by asking first.
if [[ "$NO_LAUNCH" -eq 0 && "$REPLACE_WINDOW" -eq 0 ]] && running rust-window; then
    window_note
    exit 1
fi

if [[ "$NO_BUILD" -eq 0 ]]; then
    # Dev version stamp for the About window: v5.6.0 + 12 commits -> 5.6.0.12 (tags
    # v* up to 5.x, lbm-* from 6.0.0). Left to Directory.Build.props when git or the
    # tags are unavailable, or when LBM_VERSION is already set.
    if [[ -z "${LBM_VERSION:-}" ]]; then
        LBM_VERSION="$(git -C "$ROOT" describe --tags --long --match 'v[0-9]*' --match 'lbm-[0-9]*' 2>/dev/null \
            | sed -E 's/^(v|lbm-)//; s/-([0-9]+)-g[0-9a-f]+$/.\1/')"
        export LBM_VERSION
    fi
    step "Building the Rust workspace  (cargo build, $CONFIG${LBM_VERSION:+, v$LBM_VERSION})"
    # JSON on stdout for the executables' paths, diagnostics rendered on stderr as usual.
    EXECUTABLES="$(cargo build "${CARGO_ARGS[@]}" --message-format=json-render-diagnostics \
        | grep -o '"executable":"[^"]*"' | sed 's/^"executable":"//; s/"$//')"
    [[ "${PIPESTATUS[0]}" -eq 0 ]] || die "cargo build failed"
    APP="$(grep '/lbm-app$' <<<"$EXECUTABLES")"
    [[ -n "$APP" ]] || die "cargo reported no lbm-app executable"
    printf '%s\n%s\n' "$APP" "$FINGERPRINT" >"$RECORD" || warn "could not record the build in $RECORD"
else
    [[ -f "$RECORD" ]] || die "no $CONFIG build recorded by run-lbm.sh in $TARGET_DIR: run it once without --no-build"
    { IFS= read -r APP; IFS= read -r RECORDED; } <"$RECORD"
    [[ "${RECORDED:-}" == "$FINGERPRINT" ]] \
        || die "the cargo configuration changed since the last $CONFIG build ($RECORD): run it once without --no-build"
fi

BIN_DIR="${APP%/*}"
for bin in lbm-app lbm-agent lbm-hook; do
    [[ -x "$BIN_DIR/$bin" ]] || die "missing $BIN_DIR/$bin"
done

if [[ "$NO_LAUNCH" -ne 0 ]]; then
    note "built in $BIN_DIR — not launched"
    echo -e "\n${G}Done.${N}"
    exit 0
fi

# --- relaunch ------------------------------------------------------------------------
# Again, now that the build is over: a window may have been opened meanwhile (from the
# tray, a launcher), and nothing has been stopped yet.
if [[ "$REPLACE_WINDOW" -eq 0 ]] && running rust-window; then
    window_note
    exit 1
fi

step "Stopping the running agent and hook"
# The old Avalonia UI relaunches its daemon as long as it lives: it goes first.
stop "old Avalonia UI" legacy-window TERM
stop_resident || die "LittleBigMouse is not fully stopped: not launching on top of it"

# --replace only when asked: the open window hands its layout draft to the new one
# and closes. Without it, a window opened in the last instant is activated rather than
# replaced, and the new one exits, so nothing is lost. The new window finds no agent
# and starts the one beside it.
LAUNCH=("$APP")
if [[ "$REPLACE_WINDOW" -ne 0 ]]; then
    LAUNCH+=(--replace)
    if running rust-window; then step "Replacing the open window  ($APP)"; else step "Launching LittleBigMouse  ($APP)"; fi
else
    step "Launching LittleBigMouse  ($APP)"
fi
nohup "${LAUNCH[@]}" >"$LOG" 2>&1 &
disown
note "pid $! — window log: $LOG"

echo -e "\n${G}Done.${N}"
