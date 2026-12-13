#!/usr/bin/env bash
#
# run-lbm.sh — Dev launcher for the in-progress LittleBigMouse build on Linux.
#
# Linux counterpart of run-lbm.ps1. Builds the Rust workspace (rust/), starts the
# agent (lbm-agent), which starts the hook beside itself (lbm-hook), then opens the
# window (lbm-app). The three binaries cargo leaves in its target directory are
# already laid out the way the package installs them, so nothing is staged.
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
# With LBM_AGENT_ENDPOINT set (connect-only, for isolated tests), no agent or hook is
# stopped or started: the launcher builds and opens the window against that socket.
#
# Usage (from anywhere):
#   ./run-lbm.sh [options]
#
# Options:
#   -c, --config <Release|Debug>   build profile (default: Release)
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
NO_LAUNCH=0
STOP_ONLY=0
REPLACE_WINDOW=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        -c|--config)   CONFIG="${2:-}"; shift 2 ;;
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
#
# scan: one `find` lists "<pid> <exe>" for every process this user owns — one process
# per scan, not one per PID. pids_of then filters a scan in the shell. That needs a find
# with -uid and -printf (GNU, not BusyBox): checked once, before any signal, since an
# empty listing from a find that refused would read as "nothing running". A build-only
# run (--no-launch) looks at no process and needs neither this nor the clock below.
if [[ "$NO_LAUNCH" -eq 0 || "$STOP_ONLY" -ne 0 ]]; then
    find /proc/self/exe -maxdepth 0 -uid "$UID" -printf '%h %l\n' 2>/dev/null | grep -q "^/proc/" \
        || die "this launcher needs GNU find (-uid, -printf) to see LittleBigMouse's processes"
fi
scan() {
    find /proc -mindepth 2 -maxdepth 2 -name exe -uid "$UID" -printf '%h %l\n' 2>/dev/null
}
pids_of() {  # pids_of window|rust-window|legacy-window|agent|hook [scan]
    local kind="$1" listing="${2-$(scan)}" dir exe base
    while read -r dir exe; do
        [[ -n "$dir" ]] || continue
        exe="${exe% (deleted)}"; base="${exe##*/}"
        case "$kind:$base" in
            rust-window:lbm-app|window:lbm-app|agent:lbm-agent|hook:lbm-hook) echo "${dir#/proc/}" ;;
            legacy-window:LittleBigMouse.Ui.Avalonia|window:LittleBigMouse.Ui.Avalonia) echo "${dir#/proc/}" ;;
            legacy-window:dotnet*|window:dotnet*)
                tr '\0' '\n' <"$dir/cmdline" 2>/dev/null \
                    | grep -q 'LittleBigMouse\.Ui\.Avalonia\.dll$' && echo "${dir#/proc/}" ;;
        esac
    done <<<"$listing"
}
exe_of() { local exe; exe="$(readlink "/proc/$1/exe" 2>/dev/null)" && echo "${exe% (deleted)}"; }

running() { [[ -n "$(pids_of "$1")" ]]; }
# Both residents from one scan.
residents() { local listing; listing="$(scan)"; echo $(pids_of agent "$listing") $(pids_of hook "$listing"); }

# Milliseconds since the epoch: without a fork on bash 5, from date on bash 4.4.
if [[ -n "${EPOCHREALTIME:-}" ]]; then
    now_ms() { local t="${EPOCHREALTIME/[.,]/}"; echo "${t:0:-3}"; }
else
    now_ms() { date +%s%3N; }
fi
if [[ "$NO_LAUNCH" -eq 0 || "$STOP_ONLY" -ne 0 ]]; then
    [[ "$(now_ms)" =~ ^[0-9]+$ ]] || die "no millisecond clock (bash 5, or GNU date)"
fi

# stop <label> <kind> <first signal>: signal, wait up to 5 s, then SIGTERM, then
# SIGKILL. A first signal of WAIT sends nothing: the process was told to leave already.
stop() {
    local label="$1" kind="$2" signal="$3" pids next deadline
    pids="$(pids_of "$kind")"
    if [[ -z "$pids" ]]; then note "no $label running"; return; fi
    for next in "$signal" TERM KILL; do
        # shellcheck disable=SC2086
        [[ "$next" == WAIT ]] || kill "-$next" $pids 2>/dev/null
        deadline=$(( $(now_ms) + 5000 ))
        while (( $(now_ms) < deadline )); do
            running "$kind" || { note "$label stopped"; return; }
            sleep 0.1
        done
        pids="$(pids_of "$kind")"
        [[ "$next" == KILL || "$next" == WAIT ]] || warn "$label still up 5s after SIG$next"
        [[ "$next" == WAIT ]] && warn "$label still up 5s after its Quit"
    done
}

# --- the agent's endpoint and the stop marker ----------------------------------------
#
# Where the agent listens and the window looks for it (lbm-ipc agent_socket_path):
# $XDG_RUNTIME_DIR, else the LittleBigMouse data directory. Beside it, the stop marker
# (lbm-app session::stop_marker): a window opened before the marker was touched does
# not start an agent, so a window still starting — its one launch not spent yet —
# cannot bring the agent back behind a stop. A window opened afterwards starts its
# agent as usual.
if [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
    ENDPOINT="$XDG_RUNTIME_DIR/lbm-agent.sock"
else
    ENDPOINT="${XDG_DATA_HOME:-$HOME/.local/share}/LittleBigMouse/lbm-agent.sock"
fi
MARKER="$ENDPOINT.stopped"

# The agent, then the hook. SIGTERM is the agent's ordered way out, the same as the
# tray's Quit: it tells the hook to quit — which releases the grabbed devices and any
# held button — and puts back the outputs the engine gapped (Plasma, portal fallback).
# The hook is then given the time to leave on its own; signals at it are the fallback
# for a hook the agent could not reach. An agent older than that way out dies on the
# signal; the next agent's start puts the outputs back (recover_stale).
#
# The marker goes first. A window that launched its agent just before it is caught by
# the quiet check: nothing may come back for SETTLE seconds. Returns 1 if an agent or
# a hook survives.
SETTLE=1
stop_resident() {
    local round hook_first deadline
    # The data directory may not exist yet on a first run without XDG_RUNTIME_DIR.
    mkdir -p "${MARKER%/*}" 2>/dev/null
    : >"$MARKER" || warn "could not write the stop marker $MARKER"
    for round in 1 2 3; do
        hook_first=TERM
        running agent && hook_first=WAIT  # an agent there tells its hook to quit
        stop "agent" agent TERM
        stop "hook" hook "$hook_first"
        deadline=$(( $(now_ms) + SETTLE * 1000 ))
        while (( $(now_ms) < deadline )) && [[ -z "$(residents)" ]]; do
            sleep 0.1
        done
        [[ -n "$(residents)" ]] || return 0
        warn "an agent or hook came back (pid $(residents)); stopping again"
    done
    warn "an agent or hook is still running (pid $(residents)) — it may hold the mice"
    return 1
}

# An open Rust window may hold edits that only a save keeps: closing it is the user's
# call. --replace hands over the layout draft and nothing else.
window_note() {
    warn "a LittleBigMouse window is open (pid $(echo $(pids_of rust-window)))"
    note "Save or cancel your edits and close it, then run this again — or pass"
    note "--replace-window to carry its layout draft over (other unsaved edits are lost)."
}

CONNECT_ONLY=0
[[ -n "${LBM_AGENT_ENDPOINT:-}" ]] && CONNECT_ONLY=1

if [[ "$STOP_ONLY" -ne 0 ]]; then
    [[ "$CONNECT_ONLY" -eq 0 ]] \
        || die "LBM_AGENT_ENDPOINT is set (connect-only): this launcher stops no agent in that mode"
    step "Stopping LittleBigMouse"
    # The agent this window would need to save: the running one, named before it
    # goes, else the one beside the window.
    AGENT_EXE=""
    for pid in $(pids_of agent); do AGENT_EXE="$(exe_of "$pid")"; [[ -n "$AGENT_EXE" ]] && break; done
    stop "old Avalonia UI" legacy-window TERM
    stop_resident; STOPPED=$?
    WINDOWS="$(pids_of rust-window)"
    if [[ -n "$WINDOWS" ]]; then
        if [[ -z "$AGENT_EXE" ]]; then
            for pid in $WINDOWS; do
                exe="$(exe_of "$pid")" && [[ -x "${exe%/*}/lbm-agent" ]] && { AGENT_EXE="${exe%/*}/lbm-agent"; break; }
            done
        fi
        # Releasing the mice comes first, so the window is left as it is: only the
        # agent writes, so its edits can be saved once an agent is back, and it
        # reconnects to one by itself.
        warn "the window stays open, disconnected: it cannot save until an agent runs again"
        if [[ -n "$AGENT_EXE" ]]; then
            note "To save its edits, start the agent again (it starts the hook):"
            note "  $(printf '%q' "$AGENT_EXE") &"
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
# directory — which is what lets the agent find the hook it starts. A build with
# nothing to recompile takes a second, so there is no way to skip it: a path kept
# from an earlier build could name a stale binary.
command -v cargo >/dev/null 2>&1 || die "cargo not available"
CARGO_ARGS=(--manifest-path "$MANIFEST" --bin lbm-app --bin lbm-agent --bin lbm-hook)
[[ "$CONFIG" == "Release" ]] && CARGO_ARGS+=(--release)

# Refuse before building or stopping anything: nothing is lost by asking first.
if [[ "$NO_LAUNCH" -eq 0 && "$REPLACE_WINDOW" -eq 0 ]] && running rust-window; then
    window_note
    exit 1
fi

# Dev version stamp for the About window: v5.6.0 + 12 commits -> 5.6.0.12 (tags v* up
# to 5.x, lbm-* from 6.0.0). Left to Directory.Build.props when git or the tags are
# unavailable, or when LBM_VERSION is already set.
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

# The window's log: a file of this run's own (mktemp, 0600), not a fixed path. On a
# shared machine a fixed name may be another account's file, which this one cannot
# truncate; within one account, the next launch would truncate the log of the window
# it leaves open. Created before anything is stopped, so a failure costs nothing.
LOG="$(mktemp "${TMPDIR:-/tmp}/lbm-app-log.XXXXXX")" || die "could not create the window's log file"
note "window log: $LOG"

if [[ "$CONNECT_ONLY" -ne 0 ]]; then
    # The window connects to the given socket and never starts an agent: neither does
    # this launcher, and nothing running is stopped.
    note "connect-only: LBM_AGENT_ENDPOINT=$LBM_AGENT_ENDPOINT — no agent stopped or started"
    AGENT_PID=""
else
    step "Stopping the running agent and hook"
    # The old Avalonia UI relaunches its daemon as long as it lives: it goes first.
    stop "old Avalonia UI" legacy-window TERM
    stop_resident || die "LittleBigMouse is not fully stopped: not launching on top of it"

    # The agent of this build, started here rather than left to the window: a window
    # opened meanwhile (from the desktop, while the stop ran) has spent its one launch
    # on the agent just stopped, and only connects. It finds this one by itself, as
    # does the new window below. The agent is ready once its socket is newer than the
    # marker.
    step "Starting the agent  ($BIN_DIR/lbm-agent)"
    ( cd "$BIN_DIR" && exec nohup ./lbm-agent --ui "$APP" </dev/null >/dev/null 2>&1 ) &
    disown
    AGENT_PID=$!
    deadline=$(( $(now_ms) + 10000 ))
    until [[ -S "$ENDPOINT" && "$ENDPOINT" -nt "$MARKER" ]]; do
        kill -0 "$AGENT_PID" 2>/dev/null || die "the agent exited at once: see its log"
        if (( $(now_ms) >= deadline )); then
            warn "the agent is not listening at $ENDPOINT after 10 s: stopping it"
            stop "agent" agent TERM
            die "the agent did not start: see its log"
        fi
        sleep 0.1
    done
    note "pid $AGENT_PID — listening at $ENDPOINT"
    rm -f "$MARKER"
fi

# --replace only when asked: the open window hands its layout draft to the new one
# and closes. The draft is kept on disk until a window adopts it, so a new build that
# fails to open loses nothing: the next window restores it. Without --replace, a window
# opened in the last instant is activated rather than replaced, and the new one exits.
LAUNCH=("$APP")
if [[ "$REPLACE_WINDOW" -ne 0 ]]; then
    LAUNCH+=(--replace)
    if running rust-window; then step "Replacing the open window  ($APP)"; else step "Launching LittleBigMouse  ($APP)"; fi
else
    step "Launching LittleBigMouse  ($APP)"
fi
# The window says when it is up: LBM_STARTUP_ACK names a file it writes "opened" to
# once its native window exists, "activated" once the session's open editor answered,
# or "refused" when that editor would not be replaced (it holds edits it cannot hand
# over) and stays open. Exiting without writing is a failed start, whatever the timing.
ACK="$(mktemp "${TMPDIR:-/tmp}/lbm-app-ack.XXXXXX")" || die "could not create the startup acknowledgement file"
LBM_STARTUP_ACK="$ACK" nohup "${LAUNCH[@]}" >"$LOG" 2>&1 &
WINDOW_PID=$!
deadline=$(( $(now_ms) + 60000 ))
until [[ -s "$ACK" ]] || ! kill -0 "$WINDOW_PID" 2>/dev/null; do
    if (( $(now_ms) >= deadline )); then ACKED=pending; break; fi
    sleep 0.1
done
# Left in place while pending: the window may still write to it.
[[ "${ACKED:-}" == pending ]] || { ACKED="$(<"$ACK")"; rm -f "$ACK"; }
case "$ACKED" in
    pending)
        disown "$WINDOW_PID" 2>/dev/null
        warn "the window (pid $WINDOW_PID) has not opened after 60 s: still starting? log: $LOG" ;;
    opened)
        disown "$WINDOW_PID" 2>/dev/null
        note "pid $WINDOW_PID — window log: $LOG" ;;
    activated)
        wait "$WINDOW_PID" 2>/dev/null
        note "the open window took the request (pid $(echo $(pids_of rust-window)))" ;;
    refused)
        # The open window stays, with edits it would have lost: it keeps the agent and
        # the hook it needs to save them.
        wait "$WINDOW_PID" 2>/dev/null
        warn "the open window refused to be replaced — the new window's log ($LOG) ends with:"
        tail -n 3 "$LOG" | sed 's/^/      /'
        # The reason is instance::Refused's, as the new window logged it. A draft the
        # open window could not write refuses it edited or not: saving or discarding
        # changes nothing there, the drafts directory (or the disk) is what to fix.
        # The directory is the one the new window logged (the open editor's too, both
        # name it from the session), never a guess: a shared $TMPDIR holds other
        # accounts' and sessions' drafts. Shown shell-quoted.
        if grep -qF 'could not keep its draft for the handover' "$LOG"; then
            warn "the open window could not write the layout draft it would hand over"
            DRAFTS_DIR="$(sed -n 's/^\[lbm-app\] editor drafts: //p' "$LOG" | tail -n 1)"
            if [[ -z "$DRAFTS_DIR" ]]; then
                note "its drafts directory (lbm-editor-<session>.drafts beside the editor's lock) must be"
            elif [[ -L "$DRAFTS_DIR" ]]; then
                note "its drafts directory $(printf '%q' "$DRAFTS_DIR") is a symlink; it must be"
            elif [[ -e "$DRAFTS_DIR" ]]; then
                note "its drafts directory $(printf '%q' "$DRAFTS_DIR") is $(LC_ALL=C stat -c '%F, mode %a, owner %U' -- "$DRAFTS_DIR" 2>/dev/null); it must be"
            else
                note "its drafts directory $(printf '%q' "$DRAFTS_DIR") is missing (its parent may refuse it); it must be"
            fi
            note "a real directory (not a symlink) owned by you, mode 700."
            echo -e "${R}Fix that directory (or free the disk), or save and close the open window, then run again${N}" >&2
        else
            echo -e "${R}Save or discard the edits in the open window, then run again${N}" >&2
        fi
        exit 1 ;;
    *)
        wait "$WINDOW_PID"; STATUS=$?
        warn "the window did not open (exit status $STATUS) — its log ($LOG) ends with:"
        tail -n 5 "$LOG" | sed 's/^/      /'
        # The agent and hook started for it would hold the mice with no window.
        if [[ -n "$AGENT_PID" ]]; then
            step "Stopping the agent and hook started for it"
            stop_resident || warn "an agent or hook is still running"
        fi
        echo -e "${R}LittleBigMouse did not start${N}" >&2
        exit "$(( STATUS == 0 ? 1 : STATUS ))" ;;
esac

echo -e "\n${G}Done.${N}"
