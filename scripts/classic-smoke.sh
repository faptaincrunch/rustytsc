#!/usr/bin/env bash
# Smoke test for classic drawing and a picture that moves on its own, without a remote
# computer: rustytsc-session and the launcher against rt-server, our own test server on
# this machine (tests/smoke/rt-server.sh), started with --draw=planar: it draws the
# desktop in classic bitmap updates (planar or interleaved 64x64 tiles, no graphics
# pipeline), a pattern whose every pixel tells where it is and on which desktop size it
# was drawn, follows the client's layouts (Display Control) with a desktop resize, and on
# command animates a box of it as a video plays, with a frame counter in it
# (tests/testserver/rt-classic.c). Checked from the session's log, the server's log, and
# pictures of the output (grim; tests/smoke/grid.py finds the desktop's green frame,
# tests/smoke/classic.py compares the pattern pixel by pixel and reads the counter).
# These are the live cases (tests/live/cases.toml) and review checks it stands in for, in
# part:
#   D9   classic drawing with the graphics pipeline off ("rustytsc graphics pipeline:i:0",
#        as the case's session sets it): planar bitmaps at 32 bpp, interleaved at 24 and
#        16 bpp ("session bpp"); the session says it runs without the pipeline (its
#        connection speed line), and the picture is the desktop 1:1, every pixel, at the
#        start and after each resize (smaller, larger, an odd height, back to the whole
#        output), so no garbage, missing or stale region; the session's log has no
#        "graphics: GPU pipeline", no "decompress_planar failed", no other decoder failure
#        and no [ERROR]. Then the review's planar fix ("The planar decoder refuses
#        pictures past the desktop again", 673fc2a): a planar bitmap 64 pixels wider than
#        the desktop is refused, as FreeRDP's own decoder did (the update fails, the
#        connection with it: "Fastpath update Bitmap [1] failed"), the session lives on,
#        reconnects, and nothing of the bitmap shows. The controls: the server drawing
#        surface bits instead (the pattern check sees it isn't the pattern), a session
#        with the pipeline left on (no connection speed line), CLASSIC_BREAK=skip (the
#        server leaves out each drawing's last tile: the pixel checks fail there), and a
#        client built without the fix (the bitmap is taken and drawn: those checks fail);
#   R8   a hidden tab with video (2fb5c33, "a hidden tab's damage is bounded"): in the
#        manager, tab A on a connection whose server animates a 1024x640 box of the
#        desktop at 60 fps (R8_BOX, R8_FPS), tab B on another; B shown for SMOKE_SOAK
#        seconds (45); A shown again: its picture is current (the frame counter at the
#        server's frame of the click, or later) and moving within SWITCH_MS (1500 ms) of
#        the click, the app's memory (RSS) grew by RSS_MB (6 MB) at most while A was
#        hidden, and the app answered on D-Bus (its manager window's actions, a call its
#        main thread serves) within 1 s while A was hidden and right after the click. The
#        control: a client built without the fix (CARGO_TARGET_DIR=... of such a build)
#        fails the switch back (2.2 s, its main thread busy 1.6 s, against 0.55 s) and
#        the memory (11 MB more in 45 s, against none).
# What stays live: Windows' own classic drawing (its glyphs, orders and caches: the Start
# menu, Notepad, scrolling and dragging) and real video in a hidden tab (a player's frame
# rate, sound, and Windows honouring Suppress Output, which rt-server only logs).
#
# Usage: scripts/classic-smoke.sh [--keep]
#   CASES="D9 R8" runs only those. It runs itself inside tests/smoke/headless-env.sh (a
#   throwaway keyring for the launcher's connections directory). Build first:
#   scripts/cargo.sh build -p rustytsc-session -p rustytsc; rt-server builds itself
#   (scripts/test-server.sh --build-rt-server). Logs and pictures in /tmp/rt-classic
#   (SMOKE_DIR), the server on 127.0.0.1:33902 (RT_PORT). CLASSIC_BREAK=skip runs the
#   server broken (the control above). Interrupted (INT, TERM, a hangup), past 7 minutes
#   and the soak, or ended early by an error, it stops the app, the sessions, the server
#   and sway; killed outright (KILL), the server still ends a minute after the watchdog
#   would have fired.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
# Inside the headless environment; --keep keeps it too (its bus, folders and sway).
if [ -z "${RT_HEADLESS_DIR:-}" ]; then
    [ "${1:-}" = --keep ] && exec bash "$ROOT/tests/smoke/headless-env.sh" --keep bash "$0" "$@"
    exec bash "$ROOT/tests/smoke/headless-env.sh" bash "$0" "$@"
fi
KEEP=${1:-}
BIN=${CARGO_TARGET_DIR:-$HOME/.cache/rustytsc/target}/debug
W=${SMOKE_DIR:-/tmp/rt-classic}
FAILED=0
APP_ID=io.github.hlalumiere.rustytsc
source "$ROOT/tests/smoke/headless-sway.sh"
RT_PORT=${RT_PORT:-33902}
source "$ROOT/tests/smoke/rt-server.sh"
GRID="python3 $ROOT/tests/smoke/grid.py"
CLASSIC="python3 $ROOT/tests/smoke/classic.py"
SOAK=${SMOKE_SOAK:-45}
SWITCH_MS=${SWITCH_MS:-1500}
RSS_MB=${RSS_MB:-6}
R8_FPS=${R8_FPS:-60}
R8_BOX=${R8_BOX:-1024x640}

pass() { echo "PASS: $*"; }
fail() { echo "FAIL: $*"; FAILED=1; }
skip() { echo "SKIP: $*"; }
# want ID: the case is to run (all of them without CASES).
want() { [ -z "${CASES:-}" ] || [[ " $CASES " == *" $1 "* ]]; }

for b in rustytsc-session rustytsc; do
    [ -x "$BIN/$b" ] || { echo "$BIN/$b is missing: scripts/cargo.sh build -p rustytsc-session -p rustytsc"; exit 2; }
done
for tool in swaymsg python3 openssl gcc stdbuf grim gdbus; do
    command -v "$tool" > /dev/null || { echo "$tool is missing"; exit 2; }
done
case ${CLASSIC_BREAK:-} in
    '') SERVER_BREAK=() ;;
    skip) SERVER_BREAK=(--draw-break=skip); echo "CLASSIC_BREAK=skip: the server leaves out each drawing's last tile (the checks should fail)" ;;
    *) echo "CLASSIC_BREAK is skip, or unset"; exit 2 ;;
esac

# Only this run's app, sessions and helpers (see smoke_kill), the server and sway. Once:
# the signal traps run it, then the exit trap again.
stop() {
    # Once, and whole: a signal (a second Ctrl+C, the watchdog) can't cut it short, and
    # the watchdog goes first, so it can't report a stop that a normal end is making.
    trap "" INT TERM HUP
    [ -n "${STOPPED:-}" ] && return 0; STOPPED=1
    kill "${WATCHDOG:-}" 2> /dev/null
    smoke_term "^$BIN/rustytsc "
    smoke_term "^$BIN/rustytsc-session "
    smoke_kill KILL "^$BIN/rustytsc( |-session )"
    smoke_kill TERM "^(timeout [0-9]+ )?$W/v[kp] "
    rt_stop_server
    smoke_stop_sway
}
trap 'echo "interrupted: stopping the app, the sessions, the server and sway"; stop; exit 130' INT TERM HUP
# Any other end too (an error under set -u, an early exit): nothing outlives the run.
trap stop EXIT

rm -rf "$W"
# Made afresh and ours alone: a folder of that name that someone else made first
# (rm can't remove it from /tmp) stops the run instead of being used.
mkdir -m 700 "$W" || { echo "can't make $W afresh (someone else's?): remove it or set SMOKE_DIR"; exit 2; }
rt_build_server || exit 2
smoke_build_helpers || exit 2
# No borders: a floating window's content is its whole rect.
smoke_start_sway <<< 'default_floating_border none' || { stop; exit 2; }
source "$ROOT/tests/smoke/outputs.sh"
smoke_box
SECS=$(( 420 + SOAK ))
RT_LIFETIME=$(( SECS + 60 ))
[ "$KEEP" = --keep ] && RT_LIFETIME=3600
rt_start_server --draw=planar "${SERVER_BREAK[@]}" || { stop; exit 2; }
smoke_watchdog "$SECS"

# --- Helpers -----------------------------------------------------------------------------

now_ms() { echo $(( $(date +%s%N) / 1000000 )); }
mark() { wc -l < "$1"; }
since() { tail -n +"$(( $2 + 1 ))" "$1"; }
# The server's lines since the case's session started; those of its connection (CONN).
srv() { since "$W/rt-server.log" "$SERVER_MARK"; }
mine() { srv | grep -a "^rt-server: connection $CONN: " | sed "s/^rt-server: connection $CONN: //"; }
# srv_wait ERE SECS: one of the connection's lines matches (grep -E).
srv_wait() {
    local i
    for i in $(seq $(( $2 * 10 ))); do mine | grep -aqE -- "$1" && return 0; sleep 0.1; done
    mine | grep -aqE -- "$1"
}
has() { grep -aqF -- "$1" "$LOG"; }
# log_line MARK TEXT SECS: a line of the log after MARK has TEXT (whole: with -x).
log_line() {
    local i
    for i in $(seq $(( $3 * 5 ))); do since "$LOG" "$1" | grep -aqF -- "$2" && return 0; sleep 0.2; done
    return 1
}
# The desktop's size at the server now (its connection's last word on it), WxH.
desk() { mine | grep -aoE 'desktop=[0-9]+x[0-9]+ |resized to [0-9]+x[0-9]+$|already [0-9]+x[0-9]+$' | tail -1 | grep -oE '[0-9]+x[0-9]+'; }
# cmd LINE ANSWER: a command for the case's connection only, and its answer (grep -E,
# after "connection N: ").
cmd() { rt_command "@$CONN $1" "^rt-server: connection $CONN: $2" > /dev/null || { fail "$CASE: no answer to '$1'"; return 1; }; }
# The content rect of the first window whose title matches WIN ("X Y W H").
win_rect() { wins_out | T=$WIN awk -F'|' '$2 ~ ENVIRON["T"] { print $4; exit }'; }

# session ID [RDP LINE...]: a session on rt-server, the account on descriptor 9, in the
# background. Sets SPID, LOG, CASE, SERVER_MARK, and WIN (its window's title).
session() {
    CASE=$1
    LOG=$W/$1.log
    shift
    CONN=
    rt_rdp "$W/$CASE.rdp" "$@"
    SERVER_MARK=$(mark "$W/rt-server.log")
    WIN='^127\.0\.0\.1 - Remote Desktop Connection$'
    "$BIN/rustytsc-session" "$W/$CASE.rdp" --trust-file --cert-fingerprint="$RT_FP" \
        --credentials-fd=9 9< <(printf '%s\n%s\n' "$RT_USER" "$RT_PASSWORD") < /dev/null > "$LOG" 2>&1 &
    SPID=$!
}
# stop_session: a case's session that didn't come up, ended (one that signs in late would
# stand beside the next case's window). Its case has failed already.
stop_session() { smoke_end "$SPID"; CONN=; }
# connected: the session signs in (40 s at most) and shows its window; the server names
# its connection (CONN), and answers the client's first layout, if it sends one. One
# that doesn't sign in is stopped.
connected() { came_up || { stop_session; return 1; }; }
came_up() {
    if ! rt_wait "$LOG" "signed in to the remote computer|^Connection failed|panicked" 40 || ! has "signed in to the remote computer"; then
        fail "$CASE: no sign-in"; tail -5 "$LOG"; return 1
    fi
    wait_wins 1 . 10 "$APP_ID" || { fail "$CASE: windows: $(wins_out "$APP_ID" | tr '\n' ';')"; return 1; }
    named || return 1
    srv_wait "^display control: (open, |the client didn't)" 10
    srv_wait "^(resized to|already) [0-9]+x[0-9]+$" 3
    sleep 1
}
named() {
    CONN=$(srv | grep -aoE '^rt-server: connection [0-9]+: from ' | tail -1 | grep -oE '[0-9]+')
    [ -n "$CONN" ] || { fail "$CASE: no connection at the server"; return 1; }
}
# end_session: its window closed as its close button does; it ends (10 s), the server
# sees the connection end.
end_session() {
    local i
    swaymsg "[app_id=\"$APP_ID\"] kill" > /dev/null 2>&1
    for i in $(seq 50); do kill -0 "$SPID" 2> /dev/null || break; sleep 0.2; done
    if kill -0 "$SPID" 2> /dev/null; then
        fail "$CASE: still running 10 s after its window closed"
        smoke_kill TERM "^$BIN/rustytsc-session "; sleep 1; smoke_kill KILL "^$BIN/rustytsc-session "
    fi
    wait "$SPID" 2> /dev/null
    srv_wait "^ended " 10 || fail "$CASE: the server didn't see the connection end"
}
# clean_log WHAT: none of what D9 forbids in the case's log, and no FreeRDP [ERROR] line,
# no panic.
clean_log() {
    local bad
    bad=$(grep -aE 'graphics: GPU pipeline|decompress_planar failed|interleaved_decompress failed|\[ERROR\]|panicked' "$LOG" | head -3 | tr '\n' ';')
    [ -z "$bad" ] && pass "$1: no 'graphics: GPU pipeline', no decoder failure, no [ERROR] in the log" || fail "$1: $bad"
}

# win_cmd ACTION: a sway command for the case's window (WIN), then until the server
# answers the layout it brings (resized, already, held), 5 s at most. GOT: the
# connection's lines since, ";"-separated.
win_cmd() {
    local m i
    m=$(mark "$W/rt-server.log")
    swaymsg "[title=\"$WIN\"] $1" > /dev/null
    for i in $(seq 100); do
        since "$W/rt-server.log" "$m" | grep -aqE "^rt-server: connection $CONN: (resized to|already|held: not resized|not resized|resizing)" && break
        sleep 0.05
    done
    GOT=$(since "$W/rt-server.log" "$m" | grep -a "^rt-server: connection $CONN: " | sed "s/^rt-server: connection $CONN: //" | tr '\n' ';')
}

# look NAME: a picture of the output, the desktop's green frame found in it (BX BY BW BH),
# the desktop's size (D).
look() {
    grim -t ppm "$W/$CASE-$1.ppm"
    BOX=$($GRID "$W/$CASE-$1.ppm" find 0 0 "$SWAY_W" "$SWAY_H")
    D=$(desk)
    read -r BX BY BW BH <<< "$BOX"
}
# exact WHAT NAME TOL [MODE]: within 3 s, a picture whose frame is the desktop's size, in
# the window's content rect, and every pixel the pattern within TOL (classic.py). MODE
# "control": passes when the pixels were compared and aren't the pattern (within 3 s). Its
# picture has no green frame to be found by: it is looked at where the window is.
exact() {
    local t0 rc=2 rect done=0
    [ "${4:-}" = control ] && done=1
    t0=$(now_ms)
    while :; do
        look "$2"
        rect=$(win_rect)
        [ "${4:-}" != control ] || { BOX=${rect:-none}; read -r BX BY BW BH <<< "$BOX"; }
        if [ "$BOX" != none ] && [ -n "$D" ] && [ "${BW}x${BH}" = "$D" ] && [ "$BOX" = "$rect" ]; then
            OUT=$($CLASSIC "$W/$CASE-$2.ppm" check "$BX" "$BY" "$BW" "$BH" "${D%x*}" "${D#*x}" "$3"); rc=$?
            # What ends the wait: the pattern, or for the control another picture (the
            # pattern may still be on the screen when it first looks).
            [ $rc = "$done" ] && break
        else
            rc=2 OUT="the frame at ${BOX}, the window's content at ${rect:-?}, the desktop ${D:-?}"
        fi
        [ $(( $(now_ms) - t0 )) -ge 3000 ] && break
        sleep 0.25
    done
    if [ "${4:-}" = control ]; then
        case $rc in
            1) pass "$1: not the pattern, and the check sees it ($OUT)" ;;
            0) fail "$1: the pattern seen ($OUT)" ;;
            *) fail "$1: nothing was compared ($OUT)" ;;
        esac
    else
        [ $rc = 0 ] && pass "$1: the ${D} desktop 1:1, every pixel ($OUT)" || fail "$1: $OUT"
    fi
}
# resized WHAT ACTION WxH TOL: the window changed; the server resizes to WxH and draws the
# whole desktop again classic; then the picture is exact.
resized() {
    local m
    m=$(mark "$W/rt-server.log")
    win_cmd "$2"
    if [[ ";$GOT" == *";resized to $3;"* ]]; then
        srv_wait "^draw (planar|interleaved): $3, " 3 && pass "$1: resized to $3, drawn again: $(mine | grep -aE "^draw [a-z]+: $3, " | tail -1)" \
            || fail "$1: no classic drawing at $3: $(mine | tail -2 | tr '\n' ';')"
        exact "$1" "$3" "$4"
    else
        fail "$1: wanted 'resized to $3', got: ${GOT:-nothing}"
    fi
}

# past: the review's planar fix (673fc2a): a planar bitmap 64 pixels wider than the desktop
# (8 rows of red at the top) is refused. The client refuses the whole update as FreeRDP's
# own desktop-sized decoder did: the update fails ("Fastpath update Bitmap [1] failed"),
# the connection with it, and the session reconnects ("reconnected"), unharmed; the
# server draws the desktop again on the new connection, and nothing of the bitmap shows.
# Without the fix the bitmap is drawn (clipped) and stays: no failure, no reconnection,
# and the picture check sees red at the top.
past() {
    local lm m old=$CONN
    lm=$(mark "$LOG")
    m=$(mark "$W/rt-server.log")
    cmd "draw past" "draw past: a [0-9]+x8 planar bitmap at 0,0 sent" || return 1
    echo "  $(since "$W/rt-server.log" "$m" | grep -a "connection $CONN: draw past" | sed 's/^rt-server: //')"
    if log_line "$lm" "Fastpath update Bitmap [1] failed" 5; then
        pass "$1: past the desktop: the update refused ('Fastpath update Bitmap [1] failed')"
    else
        fail "$1: past the desktop: no 'Fastpath update Bitmap [1] failed' in 5 s: the bitmap was taken"
    fi
    if kill -0 "$SPID" 2> /dev/null && ! has panicked; then
        pass "$1: past the desktop: the session lives on"
    else
        fail "$1: past the desktop: the session ended ($(tail -2 "$LOG" | tr '\n' ';'))"; return 1
    fi
    # A refusal costs the connection (FreeRDP's), and the session reconnects.
    if log_line "$lm" "reconnected" 20; then
        SERVER_MARK=$m
        named
        pass "$1: past the desktop: reconnected (connection $old, then $CONN)"
        srv_wait "^draw planar: [0-9]+x[0-9]+, " 5 || fail "$1: no classic drawing on the new connection"
    else
        # (The picture proves nothing then: the window still has the one from before.)
        fail "$1: past the desktop: no reconnection in 20 s"; return 1
    fi
    exact "$1: past the desktop: nothing of it shows" past 0
}

# --- D9: classic drawing, without the graphics pipeline -----------------------------------
# d9 ID KIND BPP TOL [RDP LINE...]: a session drawn KIND (planar, interleaved) at BPP, its
# pictures checked within TOL, at the start and after resizes. The case's own session
# (cases.toml) turns the graphics pipeline off: the session says so with its connection
# speed line (no auto-detect without it).
NO_GFX="connection speed: LAN, since auto-detect makes the server send few updates without the graphics pipeline"
d9() {
    local id=$1 kind=$2 bpp=$3 tol=$4
    shift 4
    session "$id" "screen mode id:i:1" "rustytsc graphics pipeline:i:0" "$@"
    connected || return 1
    has "$NO_GFX" && pass "$id: the session runs without the graphics pipeline ('$NO_GFX')" \
        || fail "$id: no '$NO_GFX': is the pipeline still on?"
    if [ "$kind" != planar ]; then cmd "draw $kind" "draw $kind: " || { stop_session; return 1; }; fi
    if srv_wait "^draw $kind: [0-9x]+, [0-9]+ tiles in [0-9]+ updates, [0-9]+ bytes, $bpp bpp$" 3; then
        pass "$id: drawn classic: $(mine | grep -a "^draw $kind: " | tail -1)"
    else
        fail "$id: no classic drawing at $bpp bpp: $(mine | grep -a '^draw ' | tail -2 | tr '\n' ';')"
    fi
    exact "$id: at the start" start "$tol"
    resized "$id: smaller" "floating enable, resize set 1200 800" 1200x800 "$tol"
    resized "$id: larger" "resize set 1400 900" 1400x900 "$tol"
    resized "$id: an odd height" "resize set 1000 701" 1000x701 "$tol"
    resized "$id: the whole output again" "floating disable" 1600x1000 "$tol"
}
if want D9; then
    if d9 D9 planar 32 0; then
        # The control: surface bits (grey) instead; the same check sees they aren't the
        # pattern. Then classic again, drawn whole.
        cmd "draw surface" "draw surface$" && exact "D9 (control): surface bits instead" surface 0 control
        cmd "draw planar" "draw planar: " && exact "D9: planar again" again 0
        clean_log D9
        past D9
        end_session
    fi
    d9 D9i24 interleaved 24 0 "session bpp:i:24" && { clean_log D9i24; end_session; }
    d9 D9i16 interleaved 16 8 "session bpp:i:16" && { clean_log D9i16; end_session; }
    # The control for the pipeline line: the same session with the pipeline left on (the
    # server offers none, so nothing else changes) doesn't say it.
    session D9gfx "screen mode id:i:1"
    if connected; then
        has "$NO_GFX" && fail "D9gfx (control): '$NO_GFX' with the pipeline on" \
            || pass "D9gfx (control): with the pipeline on, no connection speed line"
        has "graphics: GPU pipeline" && fail "D9gfx: 'graphics: GPU pipeline' without rdpgfx at the server" \
            || pass "D9gfx: no 'graphics: GPU pipeline' (rt-server offers no rdpgfx)"
        end_session
    fi
fi

# --- R8: a hidden tab with video ----------------------------------------------------------
# The app's case: its own folders (the certificate trusted), two connections to rt-server,
# its sessions' output in its log.
r8_dirs() {
    CASE=R8
    mkdir -p "$W/R8/config/freerdp/server" "$W/R8/data"
    cp "$W/rt.crt" "$W/R8/config/freerdp/server/127.0.0.1_$RT_PORT.pem"
    LOG=$W/R8/app.log
    : > "$LOG"
    local n
    for n in A B; do
        printf 'full address:s:%s\r\nusername:s:%s\r\nscreen mode id:i:1\r\n' "$RT_HOST" "$RT_USER" > "$W/R8/R8$n.rdp"
    done
    env XDG_CONFIG_HOME="$W/R8/config" XDG_DATA_HOME="$W/R8/data" timeout 20 "$BIN/rustytsc" --import="$W/R8/R8A.rdp" \
        --import="$W/R8/R8B.rdp" < /dev/null > "$W/R8/import.log" 2>&1
    grep -aq "2 connections added." "$W/R8/import.log" || { fail "R8: the import:"; cat "$W/R8/import.log"; return 1; }
}
wait_line() {
    local i
    for i in $(seq $(( $2 * 5 ))); do grep -aqF -- "$1" "$LOG" && return 0; sleep 0.2; done
    return 1
}
# The manager's window on the bus ("NAME PATH"), as launcher-smoke.sh finds it: the app's
# connection whose window object has the action "lock".
bus_path() {
    local n p
    for n in $(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.ListNames | grep -o "':[0-9.]*'" | tr -d "'"); do
        [ "$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.GetConnectionUnixProcessID "$n" 2> /dev/null)" = "(uint32 $APP,)" ] || continue
        for p in $(seq 1 30); do
            gdbus call --session --dest "$n" --object-path "/io/github/hlalumiere/rustytsc/window/$p" \
                --method org.gtk.Actions.List 2> /dev/null | grep -q "'lock'" && { echo "$n /io/github/hlalumiere/rustytsc/window/$p"; return 0; }
        done
    done
    return 1
}
# answers: ms for the manager's window to list its actions over D-Bus (its main thread
# serves the call), or 99999 with no answer in 10 s.
answers() {
    local t0
    t0=$(now_ms)
    timeout 10 gdbus call --session --dest "${BUS% *}" --object-path "${BUS#* }" --method org.gtk.Actions.List > /dev/null 2>&1 \
        || { echo 99999; return; }
    echo $(( $(now_ms) - t0 ))
}
rss_mb() { awk '/^VmRSS:/ { print int($2 / 1024) }' "/proc/$APP/status" 2> /dev/null; }
# counter NAME: the frame number A's counter shows now (a picture of its 512x32 strip),
# or "none".
counter() {
    grim -t ppm -g "$(( BX + 64 )),$(( BY + 64 )) 512x32" "$W/R8/$1.ppm" 2> /dev/null || { echo none; return; }
    $CLASSIC "$W/R8/$1.ppm" counter -64 -64
}
# open_entry N Y: a double click on the list's entry at Y in the manager (its Nth
# connection, as U20 in launcher-smoke.sh), the password typed where the session asks.
open_entry() {
    SERVER_MARK=$(mark "$W/rt-server.log")
    click $(( MX + 100 )) $(( MY + $2 )) 2
    if wait_line "session $1: asks for credentials (an account)" 20; then
        sleep 0.5; type_text "$RT_PASSWORD"; key 28
    else
        fail "R8: a double click at $(( MX + 100 )),$(( MY + $2 )) started no connection $1: has the list moved?"; return 1
    fi
    wait_line "session $1: connected" 40 || { fail "R8: session $1 didn't connect"; tail -5 "$LOG"; return 1; }
    CONN=$(since "$W/rt-server.log" "$SERVER_MARK" | grep -aoE '^rt-server: connection [0-9]+: from ' | tail -1 | grep -oE '[0-9]+')
    # Its layout (the tab's size) followed, and drawn.
    srv_wait "^draw planar: " 10
    sleep 2
}
if want R8 && r8_dirs; then
    SERVER_MARK=$(mark "$W/rt-server.log")
    env XDG_CONFIG_HOME="$W/R8/config" XDG_DATA_HOME="$W/R8/data" GDK_BACKEND=wayland \
        setsid "$BIN/rustytsc" --new-instance --session-binary="$BIN/rustytsc-session" --session-output=inherit --manager \
        --credentials-fd=3 3< <(printf '%s\n%s\n' "$RT_USER" "$RT_PASSWORD") >> "$LOG" 2>&1 < /dev/null &
    APP=$!
    WIN='^rustytsc - Connection Manager$'
    for i in $(seq 75); do win_rect | grep -q . && break; sleep 0.2; done
    sleep 1
    read -r MX MY _ <<< "$(win_rect)"
    MX=${MX:-0} MY=${MY:-0}
    if open_entry 1 114; then
        A=$CONN
        cmd "animate on $R8_FPS $R8_BOX" "animate on: $R8_FPS fps, $R8_BOX$"
        sleep 1
        look a-shown
        c1=$(counter a1); sleep 0.5; c2=$(counter a2)
        if [ "$BOX" != none ] && [[ "$c1" =~ ^[0-9]+$ ]] && [[ "$c2" =~ ^[0-9]+$ ]] && [ "$c2" -gt "$c1" ]; then
            pass "R8: tab A animates (its counter at $c1, then $c2 half a second later; A's desktop at $BX,$BY ${BW}x$BH)"
        else
            fail "R8: tab A's counter: $c1, then $c2 (the desktop's frame at $BOX)"
        fi
        if open_entry 2 152; then
            B=$CONN
            c3=$(counter b-shown)
            [ "$c3" = none ] && pass "R8: tab B shown, A hidden (no counter where A's was)" || fail "R8: A's counter still shows ($c3) with B's tab open"
            BUS=$(bus_path) || fail "R8: the manager's window isn't on the bus"
            # The soak: B shown, A hidden and animating. The app's memory and answers.
            CONN=$A
            rss0=$(rss_mb) rssmax=0 slow=0 calls=0 t_end=$(( $(date +%s) + SOAK ))
            while [ "$(date +%s)" -lt "$t_end" ]; do
                r=$(rss_mb); [ -n "$r" ] && [ "$r" -gt "$rssmax" ] && rssmax=$r
                if [ -n "${BUS:-}" ]; then ms=$(answers); calls=$(( calls + 1 )); [ "$ms" -gt "$slow" ] && slow=$ms; fi
                sleep 5
            done
            rss1=$(rss_mb)
            cmd "animate status" "animate: frame [0-9]+, on$"
            F0=$(mine | grep -aoE '^animate: frame [0-9]+, on$' | tail -1 | grep -oE '[0-9]+')
            echo "  after ${SOAK} s hidden: the server at frame $F0; the app's RSS ${rss0} MB at first, ${rss1} MB now, ${rssmax} MB at most"
            if [ -n "$rss0" ] && [ -n "$rss1" ] && [ $(( rssmax - rss0 )) -le "$RSS_MB" ]; then
                pass "R8: the app's memory while A was hidden: $rss0 MB, at most $rssmax MB, $rss1 MB at the end (under $RSS_MB MB more)"
            else
                fail "R8: the app's memory grew from ${rss0:-?} MB to ${rssmax} MB (${rss1:-?} MB at the end) while A was hidden"
            fi
            [ "$calls" -gt 0 ] && [ "$slow" -le 1000 ] && pass "R8: the app answered on D-Bus $calls times while A was hidden, $slow ms at most" \
                || fail "R8: the app's answers on D-Bus while A was hidden: $calls, the slowest $slow ms"
            # Back to A (its tab, the first: as U20 clicks it), the time until its picture
            # is current (the counter at the server's frame then, or later) and moving.
            t0=$(now_ms)
            timeout 20 "$W/vp" "$SWAY_W" "$SWAY_H" 576 68 272 1
            ( ms=$(answers); echo "$ms" > "$W/R8/answer-after-click" ) &
            ASK=$!
            fresh= moving= last=
            while [ $(( $(now_ms) - t0 )) -lt 20000 ]; do
                c=$(counter back)
                if [[ "$c" =~ ^[0-9]+$ ]]; then
                    [ -z "$fresh" ] && [ -n "$F0" ] && [ "$c" -ge "$F0" ] && { fresh=$(( $(now_ms) - t0 )); last=$c; continue; }
                    [ -n "$fresh" ] && [ "$c" -gt "$last" ] && { moving=$(( $(now_ms) - t0 )); break; }
                fi
                sleep 0.05
            done
            wait "$ASK"
            after=$(cat "$W/R8/answer-after-click" 2> /dev/null)
            echo "  back to A: current after ${fresh:-never} ms, moving after ${moving:-never} ms; the app answered on D-Bus ${after:-?} ms after the click"
            if [ -n "$moving" ] && [ "$moving" -le "$SWITCH_MS" ]; then
                pass "R8: A's picture current $fresh ms and moving $moving ms after the click (within $SWITCH_MS ms)"
            else
                fail "R8: A's picture current after ${fresh:-never} ms, moving after ${moving:-never} ms (wanted within $SWITCH_MS ms)"
            fi
            [ -n "$after" ] && [ "$after" -le 1000 ] && pass "R8: the app answered on D-Bus $after ms after the click" \
                || fail "R8: the app answered on D-Bus ${after:-never} ms after the click"
            cmd "animate off" "animate off after [0-9]+ frames"
            echo "  $(mine | grep -a '^animate off' | tail -1)"
        fi
    fi
    # The app and its sessions go (closing the manager with tabs open asks first: signalled
    # instead).
    smoke_kill TERM "^$BIN/rustytsc " && sleep 1
    smoke_kill TERM "^$BIN/rustytsc-session " && sleep 1
    smoke_kill KILL "^$BIN/rustytsc( |-session )"
    wait "$APP" 2> /dev/null
    grep -aq panicked "$LOG" && fail "R8: a panic ($(grep -a -m1 panicked "$LOG"))"
    grep -aq '\[ERROR\]' "$LOG" && fail "R8: an error in its log: $(grep -a -m2 '\[ERROR\]' "$LOG" | tr '\n' ';')"
fi

if [ "$KEEP" = --keep ]; then
    # Left running on purpose: not stopped at the exit.
    trap - EXIT
    echo "left running: WAYLAND_DISPLAY=$WAYLAND_DISPLAY, rt-server on $RT_HOST, logs in $W"
    kill "$WATCHDOG" 2> /dev/null
else
    stop
fi
[ $FAILED = 0 ] && echo "all passed (logs in $W)" || echo "some failed (logs in $W)"
exit $FAILED
