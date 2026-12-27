#!/usr/bin/env bash
# Smoke test for the app (rustytsc, the launcher): its dialogs, the manager and the
# questions sessions ask, without a remote computer. The real session runs against
# FreeRDP's Sample server on this machine (tests/smoke/sample-server.sh), or the fake one
# (crates/launcher/examples/fakesession.rs) where nothing has to connect. It drives a
# headless sway through a virtual keyboard (mnemonics: Alt and a label's underlined
# letter) and pointer, and the app's own actions over D-Bus (org.gtk.Actions, as its ☰
# menus do). It checks the app's log (the sessions' lines join it), sway's window tree,
# the files the app writes and pictures. These are the live cases (tests/live/cases.toml)
# it stands in for:
#   U13  --manager opens the manager alone; closing it ends the app;
#   U11  the footer's share logos: in the dialog each opens its share page (Mastodon
#        asks for the server, then remembers it); in Dark and in the manager they show,
#        and the manager's X opens its page; and U8's project link, once, and Dark kept
#        for the next start;
#   R21  the pointer goes onto a tooltip, which closes, and the window lays itself out
#        again: the app goes on (it crashed: U24 and U29, live, 2026-12-21);
#   R15  spaces typed in a text setting stay (Window title "My Server", in Default.rdp);
#   R16  an entry's editor's Connect leaves Default.rdp, recent and saved-files alone;
#   R22  the protocol's drop-down, beside "Computer" and not in the options: "VNC"
#        chosen there makes the connection VNC's, with no "vnc://" typed;
#   V1   (no live case yet: V5's) "vnc://…" typed in Computer makes the connection VNC's:
#        the options show VNC's pages, Save As refuses an .rdp name and writes a
#        .rustytsc file, Connect keeps the protocol in Default.rdp and the recent ones;
#   V2   (V5's too) a VNC connection in the directory: --import of a .rustytsc file,
#        --list says its protocol, the manager shows it (a picture), --connect hands the
#        session its protocol, and an RDP connection beside it stays RDP; other
#        programs' files (TigerVNC's .vnc, Remmina's .remmina) come in by --import, and
#        a .vnc file opens in the dialog as a new VNC connection;
#   V4   a VNC server on this machine (TigerVNC's Xvnc; skipped without it) from the
#        app: its password asked for in the app, the desktop in a tab, the tab's sign
#        for a connection that isn't encrypted; with the password saved in the
#        directory it is only used once the user agrees to a connection that isn't
#        encrypted, and its own window's title says "Not encrypted";
#   V3   (V5's too) the command line: rustytsc vnc://host:port, a .rustytsc file (as a
#        file:// link too), a viewer's .vnc file, and a file rustytsc can't use;
#   U5   a computer that can't be found: the error dialog, OK ends the app;
#   U4   Cancel in the consent dialog: nothing connects, nothing is remembered;
#   U24  the directory's password: set, lock, unlock with it (not the keyring), remove;
#   U2   the consent dialog: Clipboard on, "Don't ask me again", Connect; remembered;
#   U3   the same computer again (the answer seeded as U2 writes it): no question;
#   U1   the dialog: the banner of a file from elsewhere above its rows (not over
#        them), Show Options, Save As (trusted), Connect; the certificate and the
#        account asked in the session's window;
#   U9   the connections directory: --import, --connect, --list, --connect=Nope;
#   U18  questions show over the window showing the session: in the manager for a tab,
#        in its own window otherwise; Cancel there ends it, its window goes (within
#        10 s) and nothing else shows;
#   U20  two tabs on the same server, each its own desktop; closing one leaves the other;
#   FS   Connect (a double-click) on a connection set to full screen: full screen in the
#        session's own window, no tab; on one with no size set: a tab;
#   R7   two buttons held together in a manager's tab both reach the server, each
#        released, at one place; one wheel notch is one notch;
#   U17  Ctrl+Alt+Enter from a tab to full screen and back leaves no key down on the
#        server, and no Alt let go alone (Windows opens a menu for one);
#   U10  Connections… puts the manager in the dialog's place; a connection dragged onto a
#        group takes the group's account; Active sessions' Disconnect ends it; closing
#        the manager brings the dialog back;
#   U28  a second dialog, opened from the manager, opens Connections… too: closing the
#        manager brings the first back and closes the second;
#   U7   one rustytsc: later starts hand their command lines to the running one.
# R7, U17 and U10 read what reached the server from its debug log (tests/smoke/input.sh): the
# first of them starts the server again with the debug filter (server_debug_on), with a
# new certificate, before its case's folders are made.
# Each case has settings and data folders of its own ($W/ID), and starts only once the
# previous one's app and sessions are gone. The Sample takes any account; the server's
# certificate is put in the case's store ahead (but for U1), as the live test runner does.
#
# Usage: scripts/launcher-smoke.sh [--keep]
#   CASES="U2 U3" runs only those. It runs itself inside tests/smoke/headless-env.sh (a
#   private bus and a throwaway keyring: the directories' keys never reach yours). Build
#   first: scripts/cargo.sh build -p rustytsc --bins --examples -p rustytsc-session.
#   Logs and pictures in /tmp/rt-launcher. However it ends (interrupted, past 10
#   minutes, an early exit) it stops everything it started, but with --keep after the
#   last case. Clicks are at measured points of the dialogs and of the
#   1600x1000 output: a layout change needs them measured again (--keep, and the
#   pictures).
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
# Inside the headless environment; --keep keeps it too (its bus, folders and sway).
if [ -z "${RT_HEADLESS_DIR:-}" ]; then
    [ "${1:-}" = --keep ] && exec bash "$ROOT/tests/smoke/headless-env.sh" --keep bash "$0" "$@"
    exec bash "$ROOT/tests/smoke/headless-env.sh" bash "$0" "$@"
fi
KEEP=${1:-}
BIN=${CARGO_TARGET_DIR:-$HOME/.cache/rustytsc/target}/debug
FAKE=$BIN/examples/fakesession
W=${SMOKE_DIR:-/tmp/rt-launcher}
FAILED=0
source "$ROOT/tests/smoke/headless-sway.sh"
SAMPLE_PORT=${SAMPLE_PORT:-33903}
source "$ROOT/tests/smoke/sample-server.sh"

pass() { echo "PASS: $*"; }
fail() { echo "FAIL: $*"; FAILED=1; }
# V4's VNC server (TigerVNC's Xvnc on a display of its own), if it runs.
LVNC_DISPLAY=${LVNC_DISPLAY:-76}
stop_vnc() { smoke_end "${LVNC_PID:-}"; LVNC_PID=; }
for f in "$BIN/rustytsc" "$BIN/rustytsc-session" "$FAKE"; do
    [ -x "$f" ] || { echo "$f is missing: scripts/cargo.sh build -p rustytsc --bins --examples -p rustytsc-session"; exit 2; }
done

# This run's apps and sessions (see smoke_kill), the server and sway.
OURS="^($BIN/rustytsc|$BIN/rustytsc-session|$FAKE)( |$)"
# Once only: the end, a signal and the exit all call it, and a second pass would wait
# and kill again for nothing.
stop() {
    # Once, and whole: a signal (a second Ctrl+C, the watchdog) can't cut it short, and
    # the watchdog goes first, so it can't report a stop that a normal end is making.
    trap "" INT TERM HUP
    [ -n "${STOPPED:-}" ] && return 0; STOPPED=1
    kill "${WATCHDOG:-}" 2> /dev/null
    smoke_term "^$BIN/rustytsc( |$)"
    smoke_term "^($BIN/rustytsc-session|$FAKE) "
    smoke_kill KILL "$OURS"
    stop_vnc
    smoke_stop_server
    smoke_stop_sway
}
trap 'echo "interrupted: stopping the app, the sessions, the server and sway"; stop; exit 130' INT TERM HUP
# Any other way out (set -u on an unset name, an exit of a helper) stops them too.
trap stop EXIT

rm -rf "$W"
# Made afresh and ours alone: a folder of that name that someone else made first
# (rm can't remove it from /tmp) stops the run instead of being used.
mkdir -m 700 "$W" || { echo "can't make $W afresh (someone else's?): remove it or set SMOKE_DIR"; exit 2; }
smoke_build_helpers || exit 2
smoke_build_server || exit 2
smoke_start_sway < /dev/null || { stop; exit 2; }
smoke_start_server || { stop; exit 2; }
smoke_watchdog 600

# --- Helpers -----------------------------------------------------------------------------

# The windows: "CON_ID|PID|FOCUSED|X Y W H|NAME", one a line.
cat > "$W/tree.py" <<'PY'
import json, sys
def walk(n):
    if n.get("pid"):
        r, w = n["rect"], n["window_rect"]
        print("%s|%s|%d|%d %d %d %d|%s" % (n["id"], n["pid"], n.get("focused", False),
              r["x"] + w["x"], r["y"] + w["y"], w["width"], w["height"], n.get("name") or ""))
    for c in n.get("nodes", []) + n.get("floating_nodes", []):
        walk(c)
walk(json.load(sys.stdin))
PY
tree() { swaymsg -t get_tree | python3 "$W/tree.py"; }
titles() { tree | cut -d'|' -f5-; }
# app_windows: the app's own windows (its dialogs, the manager, its session windows).
app_windows() { tree | awk -F'|' -v p="$APP" '$2 == p'; }
# focused: the focused window's title.
focused() { tree | awk -F'|' '$3 == 1' | cut -d'|' -f5-; }
# rect_of ERE: "X Y W H" of the first window whose title matches.
rect_of() { tree | awk -F'|' -v t="$1" '$5 ~ t { print $4; exit }'; }
# wait_title ERE SECS: a window whose title matches.
wait_title() {
    local i
    for i in $(seq $(( $2 * 5 ))); do titles | grep -qE -- "$1" && return 0; sleep 0.2; done
    return 1
}
wait_gone() {
    local i
    for i in $(seq $(( $2 * 5 ))); do titles | grep -qE -- "$1" || return 0; sleep 0.2; done
    return 1
}
# wait_app_window SECS [N]: N windows of the app (1); a pop-up's title is libadwaita's.
wait_app_window() {
    local i
    for i in $(seq $(( $1 * 5 ))); do [ "$(app_windows | wc -l)" -ge "${2:-1}" ] && return 0; sleep 0.2; done
    return 1
}
# wait_line TEXT SECS [LOG]: the log has that text (fixed, not a pattern).
wait_line() {
    local i
    for i in $(seq $(( $2 * 5 ))); do grep -aqF -- "$1" "${3:-$LOG}" && return 0; sleep 0.2; done
    return 1
}
has() { grep -aqF -- "$1" "${2:-$LOG}"; }
want() { has "$1" && pass "$ID: '$1'" || fail "$ID: no '$1'"; }
never() { has "$1" && fail "$ID: '$1'" || pass "$ID: no '$1'"; }
# The log's ERROR lines, but for those a case allows and those every case allows (as the
# live test runner judges: certificate checks, retries, a transport ending).
errors() {
    grep -a "\[ERROR\]" "$LOG" | grep -avE "com\.freerdp\.crypto|BIO_should_retry|NLA begin failed|ERRCONNECT_CONNECT_TRANSPORT_FAILED${1:+|$1}"
}
clean_log() {
    local e
    has "panicked" && fail "$ID: a panic (see $LOG)"
    e=$(errors "${1:-}")
    [ -z "$e" ] && pass "$ID: no unexpected errors" || { fail "$ID: unexpected errors:"; echo "$e" | head -5; }
}
picture() { grim -s 0.5 "$W/$ID/$1.png" 2> /dev/null; }
# ppm NAME: a full-size picture for pix.py.
ppm() { grim -t ppm "$W/$ID/$1.ppm" 2> /dev/null; }
PIX="python3 $ROOT/tests/smoke/pix.py"
# libadwaita's minor version (1.x): its questions are laid out differently since some
# version after 1.5 (Ubuntu 24.04's, and CI's); the places below were measured in 1.5 and 1.9.
ADW=$(python3 -c 'import ctypes; print(ctypes.CDLL("libadwaita-1.so.0").adw_get_minor_version())' 2> /dev/null || echo 5)
check() {
    local what=$1 out
    shift
    if out=$("$@" 2>&1); then pass "$what${out:+ ($out)}"; else fail "$what${out:+ ($out)}"; fi
}
# ctrl CODE: Ctrl and that key.
ctrl() { timeout 10 "$W/vk" m0 s300 +29 m4 s100 "+$1" "-$1" m0 -29 s300; }

# The app's actions over D-Bus. bus_paths MARKER: "NAME PATH" of each of the app's windows
# that has that action (a dialog: save-directory; the manager: lock); bus_path: the first.
bus_paths() {
    local n p found=1
    for n in $(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.ListNames | grep -o "':[0-9.]*'" | tr -d "'"); do
        [ "$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.GetConnectionUnixProcessID "$n" 2> /dev/null)" = "(uint32 $APP,)" ] || continue
        for p in $(seq 1 30); do
            gdbus call --session --dest "$n" --object-path "/io/github/hlalumiere/rustytsc/window/$p" \
                --method org.gtk.Actions.List 2> /dev/null | grep -q "'$1'" && { echo "$n /io/github/hlalumiere/rustytsc/window/$p"; found=0; [ -n "${2:-}" ] && return 0; }
        done
    done
    return $found
}
bus_path() { bus_paths "$1" first; }
# act "NAME PATH" ACTION: run a window action, as its menu item does.
act() {
    gdbus call --session --dest "${1% *}" --object-path "${1#* }" --method org.gtk.Actions.Activate "$2" '@av []' '@a{sv} {}' > /dev/null
}
# enabled "NAME PATH" ACTION: the action can be used now.
enabled() {
    gdbus call --session --dest "${1% *}" --object-path "${1#* }" --method org.gtk.Actions.Describe "$2" | grep -q '^((true'
}

# case_dirs ID [no-certificate]: a case's own folders and log; the server's certificate
# in its store.
case_dirs() {
    ID=$1
    mkdir -p "$W/$ID/config" "$W/$ID/data"
    LOG=$W/$ID/app.log
    : > "$LOG"
    [ "${2:-}" = no-certificate ] || smoke_trust_server "$W/$ID/config"
}
# in_case CMD...: a command with the case's folders, waited for (in the background $! would
# be a shell's, not the command's: start_app calls env itself). One that may ask the
# keyring goes through timeout: while the script waits on a command, the watchdog can't
# end it.
in_case() { env XDG_CONFIG_HOME="$W/$ID/config" XDG_DATA_HOME="$W/$ID/data" GDK_BACKEND=wayland "$@"; }
# start_app ARGS...: the app for the current case (the real session, or SESSION), its
# sessions' output in its log. With CREDENTIALS set, the account goes to the session on
# a pipe.
start_app() {
    if [ -n "${CREDENTIALS:-}" ]; then
        env XDG_CONFIG_HOME="$W/$ID/config" XDG_DATA_HOME="$W/$ID/data" GDK_BACKEND=wayland \
            setsid "$BIN/rustytsc" --new-instance --session-binary="$BIN/rustytsc-session" --session-output=inherit "$@" \
            --credentials-fd=3 3< <(printf '%s\n%s\n' "$SAMPLE_USER" "$SAMPLE_PASSWORD") >> "$LOG" 2>&1 < /dev/null &
    else
        env XDG_CONFIG_HOME="$W/$ID/config" XDG_DATA_HOME="$W/$ID/data" GDK_BACKEND=wayland ${GDK_DEBUG:+GDK_DEBUG=$GDK_DEBUG} \
            setsid "$BIN/rustytsc" --new-instance --session-binary="${SESSION:-$BIN/rustytsc-session}" --session-output=inherit "$@" \
            >> "$LOG" 2>&1 < /dev/null &
    fi
    APP=$!
}
# ends SECS [STATUS]: the app ends by itself within SECS, with that status (0).
ends() {
    local i rc
    for i in $(seq $(( $1 * 5 ))); do kill -0 "$APP" 2> /dev/null || break; sleep 0.2; done
    if kill -0 "$APP" 2> /dev/null; then
        fail "$ID: the app still runs ${1} s on ($(titles | tr '\n' ';'))"
        kill "$APP" 2> /dev/null; sleep 1
        return 1
    fi
    wait "$APP"; rc=$?
    [ "$rc" = "${2:-0}" ] && pass "$ID: the app ended (exit $rc)" || fail "$ID: the app ended with $rc, not ${2:-0}"
}
# settle: nothing of the last case left running (a case that failed may leave some).
settle() {
    local i
    for i in $(seq 25); do [ -z "$(smoke_mine "$OURS")" ] && return 0; sleep 0.2; done
    smoke_kill KILL "$OURS"; sleep 0.5
}
# rdp FILE LINE...: a connection file as the live test runner writes them (UTF-16, CRLF).
rdp() {
    local f=$1
    shift
    { printf '\xff\xfe'; printf '%s\r\n' "$@" | iconv -f UTF-8 -t UTF-16LE; } > "$f"
}
# decoded FILE: a connection file as UTF-8 without CRs, whatever its encoding.
decoded() {
    if [ "$(head -c 2 "$1" | od -An -tx1 | tr -d ' ')" = fffe ]; then iconv -f UTF-16 -t UTF-8 "$1"; else sed '1s/^\xef\xbb\xbf//' "$1"; fi | tr -d '\r'
}
# close_session: close the session's window ("NAME - rustytsc") as its button does.
close_session() { swaymsg '[title=" - rustytsc$"] kill' > /dev/null 2>&1; }
run() { [ -z "${CASES:-}" ] || [[ " $CASES " == *" $1 "* ]]; }

# Keys (evdev): Esc 1, Tab 15, Return 28, Space 57; mnemonics A 30, C 46, D 32, E 18,
# N 49, O 24, R 19, S 31, U 22, Y 21.

# --- Without a connection ----------------------------------------------------------------

case_U13() {
    case_dirs U13
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "U13: no manager"; return; fi
    sleep 1
    [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Connection Manager" ] && pass "U13: only the manager opens" \
        || fail "U13: windows: $(titles | tr '\n' ';')"
    picture manager
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    ends 10
    [ -z "$(titles)" ] && pass "U13: nothing else opens" || fail "U13: left: $(titles | tr '\n' ';')"
    never "error shown:"
    clean_log
}

# R21: a tooltip's surface is dropped once it closes (surfaces.rs), but not while the
# window still counts the pointer on it: GTK's next layout of the window asks for the
# motion of the surface under the pointer, and crashes on none. The pointer rests on the
# manager's first share logo until its tooltip shows, then goes onto the tooltip, which
# closes; the window is resized over and over meanwhile, as GTK forgets a closed tooltip
# after half a second. A few places, as where the tooltip opens is the compositor's
# choice. tests/smoke/noleave.c drops the leave sway sends for the surface that went: with
# it, GTK forgets the tooltip at once.
case_R21() {
    local x y a b c e cx cy d i=0 n vp shown=0
    case_dirs R21
    gcc -shared -fPIC -O1 -o "$W/noleave.so" "$ROOT/tests/smoke/noleave.c" $(pkg-config --cflags --libs wayland-client) -ldl \
        || { fail "R21: couldn't build noleave.c"; return; }
    LD_PRELOAD=$W/noleave.so start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "R21: no manager"; return; fi
    # (Asked as the window comes up, the size may lose to the window's own first one: seen
    # once, the manager 1600 wide and its footer off the screen. Asked until it holds.)
    for n in 1 2 3 4 5; do
        swaymsg '[title="^rustytsc - Connection Manager$"] floating enable, resize set 1000 640, move position 200 150' > /dev/null
        sleep 1
        read -r x y a b <<< "$(rect_of '^rustytsc - Connection Manager$')"
        [ "$a $b" = "1000 640" ] && break
    done
    [ "$a $b" = "1000 640" ] || { fail "R21: the manager is ${a}x$b at $x,$y, not 1000x640 at 200,150"; kill "$APP"; return; }
    u11_wait_footer r21 '^rustytsc - Connection Manager$' dark || { fail "R21: no footer in the manager"; kill "$APP"; return; }
    read -r a b c e _ <<< "$(head -1 <<< "$LOGOS")"
    cx=$(( (a + b) / 2 )); cy=$(( (c + e) / 2 ))
    for d in "0 16" "0 30" "50 30"; do
        read -r x y <<< "$d"
        i=$(( i + 1 ))
        # Away and back first, so that the tooltip is asked for again. The pointer stays
        # while the window is resized (vp gone, the seat has none).
        timeout 10 "$W/vp" "$SWAY_W" "$SWAY_H" "@$(( cx - 300 )),$(( cy - 200 ))" s200 "@$(( cx - 1 )),$cy" s50 "@$cx,$cy" s1400 \
            "@$(( cx + x )),$(( cy + y ))" s2000 > /dev/null &
        vp=$!
        sleep 1.3
        ppm "tooltip-$i"
        # The tooltip's black under the logo, over sway's grey.
        read -r x _ <<< "$($PIX "$W/R21/tooltip-$i.ppm" at $(( cx - 76 )) $(( cy + 30 )))"
        [ "${x:-255}" -lt 30 ] && shown=$(( shown + 1 ))
        for n in $(seq 15); do
            swaymsg "[title=\"^rustytsc - Connection Manager\$\"] resize set 1000 $(( 640 + (n % 2) * 20 ))" > /dev/null 2>&1
            sleep 0.1
        done
        if ! titles | grep -q '^rustytsc - Connection Manager$'; then
            wait "$APP"; fail "R21: the app died ($?) with the pointer at $d from the logo"; return
        fi
        swaymsg "[title=\"^rustytsc - Connection Manager\$\"] resize set 1000 640" > /dev/null
        wait "$vp"
    done
    [ "$shown" = "$i" ] && pass "R21: the tooltip showed each time" || fail "R21: the tooltip showed $shown times of $i (pictures in $W/R21)"
    pass "R21: the app goes on after the pointer went onto a tooltip, $i places tried"
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    ends 10
    clean_log
}

# U28: two dialogs behind the manager. A dialog's place on the bus (window/N) tells which
# one it is.
case_U28() {
    local dialog='^rustytsc - Remote Desktop Connection$' manager='^rustytsc - Connection Manager$' first m back
    case_dirs U28
    start_app
    if ! wait_title "$dialog" 15; then fail "U28: no dialog"; return; fi
    first=$(bus_path save-directory) || { fail "U28: the dialog's actions aren't on the bus"; kill "$APP"; return; }
    act "$first" manager
    if ! wait_title "$manager" 10 || ! wait_gone "$dialog" 5; then
        fail "U28: after Connections…: $(titles | tr '\n' ';')"; kill "$APP"; return
    fi
    m=$(bus_path lock) || { fail "U28: the manager's actions aren't on the bus"; kill "$APP"; return; }
    act "$m" dialog
    if ! wait_title "$dialog" 10; then fail "U28: no second dialog"; kill "$APP"; return; fi
    sleep 0.5
    # The first, hidden, is still on the bus: the second is the other one with the action.
    back=$(bus_paths save-directory | grep -vxF "$first")
    [ "$(wc -l <<< "$back")" = 1 ] && [ -n "$back" ] || { fail "U28: not one more dialog on the bus: '$back'"; kill "$APP"; return; }
    act "$back" manager
    wait_gone "$dialog" 5 && pass "U28: both dialogs hide behind the manager" || fail "U28: after the second's Connections…: $(titles | tr '\n' ';')"
    swaymsg "[title=\"$manager\"] kill" > /dev/null
    wait_title "$dialog" 10 && wait_gone "$manager" 5
    sleep 1
    [ "$(app_windows | wc -l)" = 1 ] && [ "$(bus_paths save-directory)" = "$first" ] \
        && pass "U28: closing the manager brings back the first dialog, and only it" \
        || fail "U28: back: $(titles | tr '\n' ';') on the bus: $(bus_paths save-directory | tr '\n' ';') first: $first"
    swaymsg "[title=\"$dialog\"] kill" > /dev/null
    ends 10
    never "error shown:"
    clean_log
}

# U11: the share logos end the dialog's footer and the manager's, in the text's colour,
# light and dark; each opens its network's share page with the text and the project's
# link; Mastodon asks for the server, then remembers it. (U8's project link too, from the
# same footer.) Nothing opens a browser. On WSL the app runs rundll32.exe first:
# tests/smoke/fake-uri-handler.sh stands in for it (and PATH loses Windows' folders).
# Elsewhere, and on WSL once rundll32.exe can't run, gtk::UriLauncher asks the desktop
# portal (GTK 4.14 does whenever the bus has one, GDK_DEBUG=no-portals or not), and
# tests/smoke/fake-uri-portal.py stands in for that. Both write each link down with the
# process that opened it. The handler is also the case's default browser for GIO, which a
# GTK without the portal would use.
# u11_footer NAME WINDOW-ERE: the footer of that window in picture NAME, as share.py
# finds it; LOGOS, its last five runs ("X0 X1 Y0 Y1 INK", left to right); LINK, the
# widest run; BG, the background's luma; CAPTION, the ink of its first runs (the
# "rustytsc 0.86.x" caption, dim-label) furthest from BG.
u11_footer() {
    local r x y w h out
    r=$(rect_of "$2"); read -r x y w h <<< "$r"
    ppm "$1"
    out=$(python3 "$ROOT/tests/smoke/share.py" footer "$W/$ID/$1.ppm" "$x" "$y" "$w" "$h") || { echo "  ($out)"; return 1; }
    echo "$out" > "$W/$ID/$1.runs"
    BG=$(head -1 <<< "$out" | cut -d' ' -f1)
    CAPTION=$(sed -n 2,3p <<< "$out" | awk -v bg="$BG" '{ d = $5 - bg; if (d < 0) d = -d; if (d > far) { far = d; c = $5 } } END { print c + 0 }')
    LOGOS=$(tail -n +2 <<< "$out" | tail -5)
    LINK=$(tail -n +2 <<< "$out" | awk '{ print $2 - $1, $0 }' | sort -n | tail -1 | cut -d' ' -f2-)
    [ "$(tail -n +2 <<< "$out" | wc -l)" -ge 6 ]
}
# u11_logos LABEL DARK: five logos, 8 to 16 px wide, evenly 16 to 30 px apart, dark ink on
# a light background (DARK: light on dark), within 10 of the caption's ink: the text's
# colour. (Only a fixed grey about halfway between the themes' dim inks, 140 on light and
# 156 on dark in libadwaita 1.5, would pass both pictures.)
u11_logos() {
    local why
    why=$(awk -v bg="$BG" -v dark="${2:-}" -v cap="$CAPTION" '
        { w = $2 - $1 + 1; c[NR] = ($1 + $2) / 2; ink[NR] = $5
          if (w < 8 || w > 16) bad = bad sprintf(" logo %d %d px wide;", NR, w)
          if (dark ? $5 < bg + 60 : $5 > bg - 60) bad = bad sprintf(" logo %d ink %d on %d;", NR, $5, bg)
          if ($5 - cap > 10 || cap - $5 > 10) bad = bad sprintf(" logo %d ink %d, caption %d;", NR, $5, cap) }
        END { if (NR != 5) { print " " NR " logos"; exit }
              if (dark ? bg > 60 : bg < 200) bad = bad " background " bg ";"
              for (i = 2; i <= 5; i++) { d = c[i] - c[i - 1]; if (d < 16 || d > 30) bad = bad sprintf(" %d px apart;", d)
                  if (i > 2 && (d - p > 2 || p - d > 2)) bad = bad sprintf(" uneven (%d, %d);", p, d); p = d }
              printf "%s", bad }' <<< "$LOGOS")
    [ -z "$why" ] && pass "$1 (background $BG, caption $CAPTION, ink $(cut -d' ' -f5 <<< "$LOGOS" | tr '\n' ' ' | sed 's/ $//'))" \
        || fail "$1:$why (runs in $W/U11)"
}
# u11_wait_footer NAME WINDOW-ERE [dark]: u11_footer, once the window's background is
# light (dark: dark), up to 5 s; then as it is.
u11_wait_footer() {
    local i
    for i in $(seq 10); do
        if u11_footer "$1" "$2" > /dev/null; then
            if [ -n "${3:-}" ]; then [ "$BG" -le 60 ] && return 0; else [ "$BG" -ge 200 ] && return 0; fi
        fi
        sleep 0.3
    done
    u11_footer "$1" "$2"
}
# u11_popover NAME [gone]: Mastodon's question shows (gone: is gone), up to 5 s. It opens
# under its logo, out of the dialog, over sway's background (taken left of the dialog).
u11_popover() {
    local x y w h a b cx bgc i
    read -r x y w h <<< "$(rect_of '^rustytsc - Remote Desktop Connection$')"
    read -r a b _ <<< "$(sed -n 5p <<< "$LOGOS")"
    cx=$(( (a + b) / 2 ))
    for i in $(seq 12); do
        ppm "$1"
        bgc=$($PIX "$W/U11/$1.ppm" at $(( x - 60 )) $(( y + h + 25 ))) || return 1
        if $PIX "$W/U11/$1.ppm" far $(( cx - 30 )) $(( y + h + 12 )) $(( cx + 30 )) $(( y + h + 36 )) $bgc 30 1000 > /dev/null; then
            [ -z "${2:-}" ] && return 0
        else
            [ -n "${2:-}" ] && return 0
        fi
        sleep 0.3
    done
    return 1
}
# u11_click RUN: click the middle of a run.
u11_click() { local a b c e; read -r a b c e _ <<< "$1"; click $(( (a + b) / 2 )) $(( (c + e) / 2 )); }
# u11_opened LABEL N NETWORK VIA: the stand-ins have exactly N links (it waits up to 5 s
# for the Nth, then a second for any more), the Nth that network's (share.py uri), opened
# by the app itself through VIA: rundll32 (url.dll,FileProtocolHandler LINK) or portal
# (from the app's window: PARENT LINK).
u11_opened() {
    local i n line v p a1 a2 more
    for i in $(seq 25); do [ "$(wc -l < "$W/U11/uris")" -ge "$2" ] && break; sleep 0.2; done
    sleep 1
    n=$(wc -l < "$W/U11/uris")
    [ "$n" = "$2" ] || { fail "$1: $n links opened, not $2 ($W/U11/uris)"; return 1; }
    line=$(sed -n "${2}p" "$W/U11/uris")
    IFS=$'\t' read -r v p a1 a2 more <<< "$line"
    if [ "$v" != "$4" ] || [ "$p" != "$APP" ]; then
        fail "$1: opened through $v by $p, not through $4 by the app ($APP)"; return 1
    fi
    case $v in
        rundll32) [ "$a1" = url.dll,FileProtocolHandler ] && [ -n "$a2" ] && [ -z "$more" ] ;;
        portal) [[ "$a1" == wayland:?* ]] && [ -n "$a2" ] && [ -z "$more" ] ;;
    esac || { fail "$1: $v given '${line#*$'\t'*$'\t'}'"; return 1; }
    check "$1" python3 "$ROOT/tests/smoke/share.py" uri "$REPO" "$3" "$line"
}
# u11_portal: the stand-in portal running (PORTAL), on the bus in the real one's place.
u11_portal() {
    local owner pid i
    python3 "$ROOT/tests/smoke/fake-uri-portal.py" "$W/U11/uris" > "$W/U11/portal.log" 2>&1 &
    PORTAL=$!
    # A case before may have started the real one (libadwaita asks it for the settings): it
    # is this run's, on this run's bus, so it goes; the stand-in has queued for its name.
    for i in $(seq 50); do
        grep -qx ready "$W/U11/portal.log" && return 0
        owner=$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.GetNameOwner org.freedesktop.portal.Desktop 2> /dev/null | grep -o ":[0-9.]*")
        pid=$([ -n "$owner" ] && gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.GetConnectionUnixProcessID "$owner" 2> /dev/null | grep -o '[0-9]*,' | tr -d ,)
        [ -n "$pid" ] && [ "$pid" != "$PORTAL" ] && [ "$(cat "/proc/$pid/comm" 2> /dev/null)" = xdg-desktop-por ] \
            && kill "$pid" && echo "  (stopped the bus's portal, pid $pid)"
        sleep 0.2
    done
    return 1
}
case_U11() {
    case_dirs U11 no-certificate
    local d=$W/U11 path via found dpath app i n
    # The bus's portal is stopped below: only ever the headless environment's own.
    if [ -z "${RT_HEADLESS_BUS:-}" ] || [ -z "${RT_HEADLESS_DIR:-}" ]; then
        fail "U11: not on the headless environment's private bus: not touching the portal"; return
    fi
    REPO=$(grep -m1 '^repository' "$ROOT/Cargo.toml" | cut -d'"' -f2)
    bash "$ROOT/tests/smoke/fake-uri-handler.sh" install "$d" || { fail "U11: couldn't set up the stand-in browser"; return; }
    if [ -x "$d/bin/rundll32.exe" ]; then via=rundll32; else via=portal; fi
    # Light to start: Follow the system would ask the desktop (the settings portal), or
    # Windows on WSL.
    mkdir -p "$d/config/rustytsc"; printf 'light\n' > "$d/config/rustytsc/appearance"
    path=$d/bin:$(printf %s "$PATH" | tr : '\n' | grep -v '^/mnt/' | paste -sd:)
    # Nothing clicked unless rundll32.exe is the stand-in (WSL) or nowhere: a real one
    # would open a real browser.
    found=$(env PATH="$path" sh -c 'command -v rundll32.exe')
    if [ "$found" != "$( [ $via = rundll32 ] && echo "$d/bin/rundll32.exe")" ]; then
        fail "U11: rundll32.exe is '$found' in the app's PATH: not clicking"; return
    fi
    if ! u11_portal; then
        fail "U11: the stand-in portal didn't get the bus name ($d/portal.log)"; kill "$PORTAL"; return
    fi
    PATH=$path SESSION=$FAKE start_app
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "U11: no dialog"; kill "$PORTAL"; return; fi
    if ! tr '\0' '\n' < "/proc/$APP/environ" | grep -qxF "PATH=$path"; then
        fail "U11: the app's PATH isn't the stand-in's: not clicking"; kill "$APP" "$PORTAL"; return
    fi
    sleep 1
    [ ! -s "$d/uris" ] && pass "U11: nothing opens by itself" || fail "U11: opened at the start: $(cat "$d/uris")"
    if ! u11_wait_footer 1-light '^rustytsc - Remote Desktop Connection$'; then
        fail "U11: no footer in the dialog (runs in $d)"; swaymsg '[title="^rustytsc - Remote Desktop Connection$"] kill' > /dev/null; ends 10
        kill "$PORTAL"; return
    fi
    u11_logos "U11: five logos end the footer, dark on light" ""
    # Each logo in turn, as NETWORKS orders them (share.rs).
    n=0
    for i in X Bluesky Reddit HackerNews; do
        n=$(( n + 1 ))
        u11_click "$(sed -n "${n}p" <<< "$LOGOS")"
        u11_opened "U11: $i opens its share page" "$n" "$i" "$via"
    done
    # Mastodon: the server typed in its question (with a scheme, a capital and a slash,
    # which go), then Share (Tab from the entry).
    u11_click "$(sed -n 5p <<< "$LOGOS")"
    if u11_popover 2-mastodon; then
        pass "U11: Mastodon asks for the server"
        type_text 'https://Smoke.invalid/'; key 15 57
        u11_opened "U11: Mastodon opens its share page there" 5 Mastodon:smoke.invalid "$via"
        u11_popover 2-shared gone && pass "U11: the question closes on Share" || fail "U11: the question stays after Share"
    else
        fail "U11: Mastodon doesn't ask for the server (picture $d/2-mastodon.ppm)"
    fi
    [ "$(cat "$d/config/rustytsc/mastodon-server" 2> /dev/null)" = smoke.invalid ] && [ "$(wc -c < "$d/config/rustytsc/mastodon-server")" = 13 ] \
        && pass "U11: the server is kept as 'smoke.invalid'" || fail "U11: mastodon-server has '$(cat "$d/config/rustytsc/mastodon-server" 2> /dev/null)'"
    # Again: Share at once, which only works with the server filled in.
    u11_click "$(sed -n 5p <<< "$LOGOS")"
    u11_popover 2-again || fail "U11: Mastodon doesn't ask the second time (picture $d/2-again.ppm)"
    key 15 57
    if u11_opened "U11: clicked again, Mastodon remembers the server" 6 Mastodon:smoke.invalid "$via"; then
        [ "$(sed -n 5p "$d/uris" | awk -F'\t' '{ print $NF }')" = "$(sed -n 6p "$d/uris" | awk -F'\t' '{ print $NF }')" ] \
            && pass "U11: the same page both times" || fail "U11: another page the second time ($d/uris)"
    fi
    # U8: the project's link, through the portal also on WSL: without the stand-in,
    # rundll32.exe can't run and open_uri falls back to gtk::UriLauncher.
    rm -f "$d/bin/rundll32.exe"
    found=$(env PATH="$path" sh -c 'command -v rundll32.exe')
    if [ -n "$found" ]; then
        fail "U8: rundll32.exe is '$found' in the app's PATH: not clicking"
    else
        u11_click "$LINK"
        u11_opened "U8: the project's link opens its page, once" 7 Link portal
    fi
    n=$(wc -l < "$d/uris")
    # Dark, through the app's action as ☰ › Appearance › Dark does.
    dpath=$(bus_path save-directory) || { fail "U11: the dialog's actions aren't on the bus"; kill "$APP" "$PORTAL"; return; }
    app="${dpath% *} /io/github/hlalumiere/rustytsc"
    gdbus call --session --dest "${app% *}" --object-path "${app#* }" --method org.gtk.Actions.Activate appearance "[<'dark'>]" '@a{sv} {}' > /dev/null
    for i in $(seq 25); do [ "$(cat "$d/config/rustytsc/appearance")" = dark ] && break; sleep 0.2; done
    [ "$(cat "$d/config/rustytsc/appearance")" = dark ] && pass "U11: Dark is saved" || fail "U11: the appearance file has '$(cat "$d/config/rustytsc/appearance")'"
    if u11_wait_footer 3-dark '^rustytsc - Remote Desktop Connection$' dark; then
        u11_logos "U11: in Dark, the logos are light on dark" dark
    else
        fail "U11: no footer in Dark (runs in $d)"
    fi
    # The manager's footer: the same logos, its X the same page.
    act "$dpath" manager
    if wait_title '^rustytsc - Connection Manager$' 10; then
        # The dialog goes while the manager stands in for it (so that it can come back).
        wait_gone '^rustytsc - Remote Desktop Connection$' 5 && pass "U11: the dialog gives way to the manager" \
            || fail "U11: the dialog stays with the manager ($(titles | tr '\n' ';'))"
        if u11_wait_footer 4-manager '^rustytsc - Connection Manager$' dark; then
            u11_logos "U11: the manager's footer has the logos" dark
            u11_click "$(head -1 <<< "$LOGOS")"
            u11_opened "U11: the manager's X opens its share page" $(( n + 1 )) X portal
        else
            fail "U11: no footer in the manager (runs in $d)"
        fi
        swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
        wait_title '^rustytsc - Remote Desktop Connection$' 10 && pass "U11: closing the manager brings the dialog back" \
            || fail "U11: no dialog after the manager (windows: $(titles | tr '\n' ';'))"
    else
        fail "U11: no manager (windows: $(titles | tr '\n' ';'))"
    fi
    n=$(wc -l < "$d/uris")
    swaymsg '[title="^rustytsc - Remote Desktop Connection$"] kill' > /dev/null
    ends 10
    # A link sent on the way out reaches the stand-in a little later: 2 s for one.
    for i in $(seq 10); do [ "$(wc -l < "$d/uris")" = "$n" ] || break; sleep 0.2; done
    [ "$(wc -l < "$d/uris")" = "$n" ] && pass "U11: nothing more opens on closing" || fail "U11: opened on closing: $(tail -1 "$d/uris")"
    # U8: Dark stays for the next start. The first start's Light was seeded; this one
    # reads what the app saved (Follow the system would be light here: the stand-in portal
    # has no settings, and Windows can't be asked without its folders in PATH).
    PATH=$path SESSION=$FAKE start_app
    if wait_title '^rustytsc - Remote Desktop Connection$' 15; then
        BG=
        if u11_wait_footer 5-restart '^rustytsc - Remote Desktop Connection$' dark && [ "$BG" -le 60 ]; then
            pass "U8: Dark stays for the next start (background $BG)"
        else
            fail "U8: not dark at the next start (background ${BG:-none}, picture $d/5-restart.ppm)"
        fi
        swaymsg '[title="^rustytsc - Remote Desktop Connection$"] kill' > /dev/null
        ends 10
    else
        fail "U8: no dialog at the next start"; kill "$APP"
    fi
    for i in $(seq 10); do [ "$(wc -l < "$d/uris")" = "$n" ] || break; sleep 0.2; done
    [ "$(wc -l < "$d/uris")" = "$n" ] && pass "U11: nothing opens at the next start, nor on its closing" || fail "U11: opened at the next start: $(tail -1 "$d/uris")"
    kill "$PORTAL"
    # Neither Tab and Space in the question nor its closing reached the dialog's Connect.
    never "session 1: started"
    never "error shown:"
    never "couldn't save the appearance"
    clean_log
}

# R15: the dialog's search finds the (advanced) Window title; "My Server" typed key by key.
R15_SEARCH_X=220 R15_SEARCH_Y=194 R15_ENTRY_CX=150 R15_ENTRY_Y=317 R15_OPTIONS_X=86 R15_OPTIONS_UP=80
case_R15() {
    case_dirs R15
    mkdir -p "$W/R15/config/rustytsc"
    printf 'full address:s:alpha.invalid\r\nscreen mode id:i:1\r\n' > "$W/R15/config/rustytsc/Default.rdp"
    # Recorded as rustytsc records a Default.rdp it wrote: a hand-written one is not
    # trusted (review 2026-12-20 #23), and the dialog's banner would move the rows below.
    printf '%s\t%s\n' "$(sha256sum < "$W/R15/config/rustytsc/Default.rdp" | cut -d' ' -f1)" \
        "$(realpath "$W/R15/config/rustytsc/Default.rdp")" > "$W/R15/config/rustytsc/saved-files"
    SESSION=$FAKE start_app
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "R15: no dialog"; return; fi
    sleep 1
    alt 24
    sleep 1.5
    local r x y w h
    r=$(rect_of '^rustytsc - Remote Desktop Connection$'); read -r x y w h <<< "$r"
    echo "  (the dialog with its options: $r)"
    picture 1-options
    # The size the dialog fits itself to (window.rs, fit): at least 860 wide, and as high
    # as its whole page list. It used to stay at its least width, 654, with the list cut
    # short, where the compositor's answer to the size during the slide came after the
    # fitted size was asked for. Hidden and shown again: the same sizes each time.
    # Hidden with Alt+O, which was also "Open…"'s on the General page and so did
    # nothing there; shown again with the button, at the dialog's bottom left.
    local w0=$w h0=$h cw ch
    [ "$w" -ge 860 ] && pass "R15: the dialog with its options has its fitted width (${w})" || fail "R15: the dialog with its options is $w wide, not 860 or more"
    alt 24; sleep 1
    read -r _ _ cw ch <<< "$(rect_of '^rustytsc - Remote Desktop Connection$')"
    [ "$cw" = 560 ] && pass "R15: Alt+O hides them, and the dialog is 560 wide again" || fail "R15: after Alt+O with its options the dialog is $cw wide, not 560"
    click $(( x + R15_OPTIONS_X )) $(( y + ch - R15_OPTIONS_UP )); sleep 1.5
    r=$(rect_of '^rustytsc - Remote Desktop Connection$'); read -r x y w h <<< "$r"
    [ "$w $h" = "$w0 $h0" ] && pass "R15: and with them again, the same size" || fail "R15: shown again the dialog is ${w}x$h, not ${w0}x$h0"
    # The search entry: in the tools row under the tabs, at its left.
    click $(( x + R15_SEARCH_X )) $(( y + R15_SEARCH_Y )); sleep 0.3
    type_text title; sleep 1
    picture 2-found
    # The one setting found: Window title, its entry at the row's right. Counted from the
    # dialog's middle: the row is held to a width there, whatever the dialog's.
    click $(( x + w / 2 + R15_ENTRY_CX )) $(( y + R15_ENTRY_Y )); sleep 0.3
    type_text "My Server"; sleep 0.5
    picture 3-typed
    alt 49
    if wait_line "fake alpha.invalid: connected" 15; then
        pass "R15: Connect starts the session"
        local d=$W/R15/config/rustytsc/Default.rdp
        decoded "$d" | grep -qx "rustytsc title:s:My Server" && pass "R15: Default.rdp has 'rustytsc title:s:My Server'" \
            || fail "R15: Default.rdp has $(decoded "$d" | grep "rustytsc title" || echo 'no title')"
        decoded "$d" | grep -qx "full address:s:alpha.invalid" && pass "R15: and its computer" || fail "R15: Default.rdp lost its computer"
        wait_title '^alpha\.invalid - rustytsc$' 10 && pass "R15: the session's window" || fail "R15: windows: $(titles | tr '\n' ';')"
        close_session
        ends 15
    else
        fail "R15: Connect didn't start the session"; tail -5 "$LOG"
    fi
    clean_log
}

# R22: the protocol's drop-down beside "Computer" (the fake session). Its place is
# counted from the dialog's top left: it is the first thing there, left of the box.
R22_CHOICE_X=56 R22_CHOICE_Y=84
case_R22() {
    case_dirs R22
    SESSION=$FAKE start_app
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "R22: no dialog"; return; fi
    sleep 1
    local x y
    read -r x y _ <<< "$(rect_of '^rustytsc - Remote Desktop Connection$')"
    picture 1-dialog
    click $(( x + R22_CHOICE_X )) $(( y + R22_CHOICE_Y )); sleep 0.5
    picture 2-list
    # Down and Enter: the second of the list. Then Tab, on to Computer.
    key 108 28; sleep 0.5
    key 15
    type_text "mu.invalid:5901"; sleep 0.5
    picture 3-chosen
    alt 49
    if wait_line "fake mu.invalid:5901: connected" 15; then
        pass "R22: Connect starts the session"
        want "fake mu.invalid:5901: its protocol is vnc"
        wait_title '^mu\.invalid:5901 - rustytsc$' 10 && pass "R22: the session's window" || fail "R22: windows: $(titles | tr '\n' ';')"
        close_session
        ends 15
    else
        fail "R22: Connect didn't start the session"; tail -5 "$LOG"
    fi
    clean_log
}

# V1: the dialog by protocol, with nothing to connect to (the fake session).
case_V1() {
    case_dirs V1
    # (Without the portal: Save As is then a window of the app's own, as in U1.)
    SESSION=$FAKE GDK_DEBUG=no-portals start_app
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "V1: no dialog"; return; fi
    sleep 1
    # A new dialog starts in the Computer field.
    type_text "vnc://beta.invalid:5901"; sleep 0.5
    alt 24; sleep 1.5
    picture 1-vnc-options
    local d f=$W/V1/saved
    d=$(bus_path save-directory) || { fail "V1: the dialog's actions aren't on the bus"; return; }
    # An .rdp file is mstsc's: a VNC connection isn't written into one.
    act "$d" save-as
    if ! wait_title '^Save As$' 10; then fail "V1: no Save As (windows: $(titles | tr '\n' ';'))"; return; fi
    sleep 1; picture 2-save-as
    ctrl 30; type_text "$f.rdp"; key 28
    wait_gone '^Save As$' 10 || fail "V1: Save As stays"
    sleep 0.5; picture 3-refused
    [ ! -e "$f.rdp" ] && pass "V1: a VNC connection isn't saved as an .rdp file" || fail "V1: saved.rdp was written: $(decoded "$f.rdp" | tr '\n' ';')"
    act "$d" save-as
    if ! wait_title '^Save As$' 10; then fail "V1: no second Save As"; return; fi
    sleep 1
    ctrl 30; type_text "$f.rustytsc"; key 28
    wait_gone '^Save As$' 10 || fail "V1: the second Save As stays"
    sleep 0.5
    if [ -f "$f.rustytsc" ]; then
        decoded "$f.rustytsc" | grep -qx "rustytsc protocol:s:vnc" && decoded "$f.rustytsc" | grep -qx "full address:s:vnc://beta.invalid:5901" \
            && pass "V1: Save As writes a .rustytsc file that names VNC and its address" || fail "V1: saved.rustytsc has $(decoded "$f.rustytsc" | tr '\n' ';')"
        grep -qF "$f.rustytsc" "$W/V1/config/rustytsc/saved-files" && pass "V1: recorded as one rustytsc saved" || fail "V1: saved-files has no line for it"
    else
        fail "V1: no saved.rustytsc"
    fi
    swaymsg '[title="^rustytsc - Remote Desktop Connection$"] focus' > /dev/null; sleep 0.5
    alt 49
    if wait_line "fake vnc://beta.invalid:5901: connected" 15; then
        pass "V1: Connect starts the session with the VNC address"
        want "fake vnc://beta.invalid:5901: its protocol is vnc"
        wait_title '^beta\.invalid:5901 - rustytsc$' 10 && pass "V1: the session's window is named for the computer and its port" || fail "V1: windows: $(titles | tr '\n' ';')"
        cut -f1 "$W/V1/config/rustytsc/recent" 2> /dev/null | grep -qx "vnc://beta.invalid:5901" && pass "V1: the recent computers keep it with its protocol" \
            || fail "V1: recent has $(tr '\n\t' ';|' < "$W/V1/config/rustytsc/recent" 2> /dev/null)"
        close_session
        ends 15
    else
        fail "V1: Connect didn't start the session"; tail -5 "$LOG"
    fi
    clean_log
}

# V2: connections of two protocols in one directory, with nothing to connect to.
case_V2() {
    case_dirs V2
    printf 'rustytsc protocol:s:vnc\r\nfull address:s:gamma.invalid:5901\r\nscreen mode id:i:1\r\n' > "$W/V2/wall.rustytsc"
    printf 'full address:s:delta.invalid\r\nscreen mode id:i:1\r\n' > "$W/V2/pc.rdp"
    local f rc
    for f in wall.rustytsc pc.rdp; do
        in_case timeout 20 "$BIN/rustytsc" --import="$W/V2/$f" < /dev/null > "$W/V2/import-$f.log" 2>&1
        rc=$?
        [ $rc = 0 ] && grep -aq "1 connection added." "$W/V2/import-$f.log" && pass "V2: --import adds $f" || { fail "V2: the import of $f (exit $rc):"; cat "$W/V2/import-$f.log"; }
    done
    in_case timeout 10 "$BIN/rustytsc" --list < /dev/null > "$W/V2/list.out" 2> "$W/V2/list.err"
    rc=$?
    [ $rc = 0 ] && grep -qxF "wall  (vnc://gamma.invalid:5901)" "$W/V2/list.out" && grep -qxF "pc  (delta.invalid)" "$W/V2/list.out" \
        && pass "V2: --list says which one is VNC, in its address" || { fail "V2: --list (exit $rc):"; cat "$W/V2/list.out" "$W/V2/list.err"; }
    # Other programs' files: a viewer's display number becomes a port, a Remmina profile
    # goes where it was grouped, and one rustytsc has no protocol for is refused whole.
    printf 'TigerVNC Configuration file Version 1.0\n\nServerName=epsilon.invalid:3\nViewOnly=1\n' > "$W/V2/tiger.vnc"
    printf '[remmina]\nname=Shop\ngroup=Work\nprotocol=RDP\nserver=zeta.invalid:3390\npassword=.\n' > "$W/V2/shop.remmina"
    printf '[remmina]\nname=Shell\nprotocol=SSH\nserver=eta.invalid\n' > "$W/V2/shell.remmina"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/V2/tiger.vnc" --import="$W/V2/shop.remmina" < /dev/null > "$W/V2/import-foreign.log" 2>&1
    rc=$?
    [ $rc = 0 ] && grep -aq "2 connections added." "$W/V2/import-foreign.log" && pass "V2: --import adds a TigerVNC file and a Remmina profile" \
        || { fail "V2: the import of other programs' files (exit $rc):"; cat "$W/V2/import-foreign.log"; }
    in_case timeout 20 "$BIN/rustytsc" --import="$W/V2/shell.remmina" < /dev/null > "$W/V2/import-ssh.log" 2>&1
    rc=$?
    [ $rc != 0 ] && grep -aq "for SSH, which rustytsc doesn't have" "$W/V2/import-ssh.log" && pass "V2: a Remmina profile for SSH is refused, saying why" \
        || { fail "V2: the SSH profile (exit $rc):"; cat "$W/V2/import-ssh.log"; }
    in_case timeout 10 "$BIN/rustytsc" --list < /dev/null > "$W/V2/list2.out" 2> "$W/V2/list2.err"
    grep -qxF "tiger  (vnc://epsilon.invalid:5903)" "$W/V2/list2.out" && grep -qxF "Work/" "$W/V2/list2.out" && grep -qxF "  Shop  (zeta.invalid:3390)" "$W/V2/list2.out" && ! grep -q "Shell" "$W/V2/list2.out" \
        && pass "V2: --list shows them: display 3 as port 5903, Shop in its group" || { fail "V2: --list after them:"; cat "$W/V2/list2.out" "$W/V2/list2.err"; }
    # The dialog opens a viewer's file as a new connection (not as the file itself).
    SESSION=$FAKE start_app "$W/V2/tiger.vnc" /edit
    if wait_title '^rustytsc - Remote Desktop Connection$' 15; then
        sleep 1; alt 24; sleep 1.5; picture 0-opened-vnc
        alt 49
        if wait_line "fake epsilon.invalid:5903: connected" 20; then
            pass "V2: a .vnc file opened in the dialog connects to display 3 as port 5903"
            want "fake epsilon.invalid:5903: its protocol is vnc"
        else
            fail "V2: Connect on the opened .vnc file started nothing"; tail -5 "$LOG"
        fi
        cmp -s <(printf 'TigerVNC Configuration file Version 1.0\n\nServerName=epsilon.invalid:3\nViewOnly=1\n') "$W/V2/tiger.vnc" && pass "V2: and the viewer's file is as it was" || fail "V2: tiger.vnc was written to"
        close_session
        ends 15
    else
        fail "V2: no dialog for the .vnc file (windows: $(titles | tr '\n' ';'))"
    fi
    clean_log
    SESSION=$FAKE start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "V2: no manager"; return; fi
    sleep 1.5; picture 1-manager
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    ends 10
    SESSION=$FAKE start_app --connect=wall
    if wait_line "fake gamma.invalid:5901: connected" 15; then
        pass "V2: --connect=wall starts its session"
        want "fake gamma.invalid:5901: its protocol is vnc"
        wait_title '^wall - rustytsc$' 10 && pass "V2: in its window, with the entry's name" || fail "V2: windows: $(titles | tr '\n' ';')"
        close_session
        ends 15
    else
        fail "V2: --connect=wall didn't start a session"; tail -5 "$LOG"
    fi
    SESSION=$FAKE start_app --connect=pc
    if wait_line "fake delta.invalid: connected" 15; then
        pass "V2: --connect=pc starts its session"
        never "fake delta.invalid: its protocol is"
        wait_title '^pc - rustytsc$' 10 || fail "V2: windows: $(titles | tr '\n' ';')"
        close_session
        ends 15
    else
        fail "V2: --connect=pc didn't start a session"; tail -5 "$LOG"
    fi
    never "error shown:"
    clean_log
}

# V3: connections of another protocol started from the command line (the fake session).
# v3_run LABEL LINE TITLE ARG: the app started with ARG logs LINE and shows TITLE. A log
# of its own each time: two runs have the same lines to log.
V3_RUNS=0
v3_run() {
    V3_RUNS=$(( V3_RUNS + 1 ))
    LOG=$W/V3/run-$V3_RUNS.log
    : > "$LOG"
    SESSION=$FAKE start_app "$4"
    if wait_line "$2: connected" 15; then
        pass "V3: $1 starts its session"
        want "$2: its protocol is vnc"
        wait_title "$3" 10 && pass "V3: $1: its window is named for the computer" || fail "V3: $1: windows: $(titles | tr '\n' ';')"
        titles | grep -qx "rustytsc - Remote Desktop Connection" && fail "V3: $1: the connection dialog showed" || pass "V3: $1: no connection dialog"
        close_session
        ends 15
    else
        fail "V3: $1 didn't start a session"; tail -5 "$LOG"
        kill "$APP" 2> /dev/null; ends 10
    fi
    clean_log
}
case_V3() {
    case_dirs V3
    printf 'rustytsc protocol:s:vnc\r\nfull address:s:iota.invalid:5901\r\nscreen mode id:i:1\r\n' > "$W/V3/wall one.rustytsc"
    printf 'TigerVNC Configuration file Version 1.0\n\nServerName=kappa.invalid:4\n' > "$W/V3/tiger.vnc"
    printf '[remmina]\nname=Shell\nprotocol=SSH\nserver=lambda.invalid\n' > "$W/V3/shell.remmina"
    # A link may come from anywhere: it is a connection file of one line, from elsewhere.
    # With the real session it asks before it connects, and Cancel ends it there.
    start_app "vnc://theta.invalid:5902"
    if wait_line "session 1: asks before connecting an untrusted file" 20 && wait_app_window 10; then
        pass "V3: a link asks before it connects"
        sleep 1; picture 1-link-asks
        alt 46                          # _Cancel
        wait_line "session 1: not connecting (the user declined)" 10 && pass "V3: Cancel declines, and nothing connects" || fail "V3: after Cancel: $(tail -2 "$LOG" | tr '\n' ';')"
        never "session 1: connected"
        ends 15
    else
        fail "V3: a link didn't ask first"; tail -5 "$LOG"; kill "$APP" 2> /dev/null; ends 10
    fi
    clean_log
    v3_run "vnc://theta.invalid:5902" "fake vnc://theta.invalid:5902" '^theta\.invalid:5902 - rustytsc$' "vnc://theta.invalid:5902"
    want "fake vnc://theta.invalid:5902: its settings are not the user's own"
    cut -f1 "$W/V3/config/rustytsc/recent" 2> /dev/null | grep -qx "vnc://theta.invalid:5902" && pass "V3: the link is among the recent computers, with its protocol" \
        || fail "V3: recent has $(tr '\n\t' ';|' < "$W/V3/config/rustytsc/recent" 2> /dev/null)"
    v3_run "a .rustytsc file" "fake iota.invalid:5901" '^iota\.invalid:5901 - rustytsc$' "$W/V3/wall one.rustytsc"
    v3_run "a file:// link to it" "fake iota.invalid:5901" '^iota\.invalid:5901 - rustytsc$' "file://$W/V3/wall%20one.rustytsc"
    v3_run "a viewer's .vnc file" "fake kappa.invalid:5904" '^kappa\.invalid:5904 - rustytsc$' "$W/V3/tiger.vnc"
    # A profile for a protocol rustytsc doesn't have: said, and nothing starts.
    SESSION=$FAKE start_app "$W/V3/shell.remmina"
    if wait_line "error shown: $W/V3/shell.remmina can't be used: it is a Remmina profile for SSH" 15 && wait_app_window 10; then
        pass "V3: a Remmina profile for SSH says why it can't be used"
        never "lambda.invalid: connected"
        key 28
        ends 10
    else
        fail "V3: no error for the SSH profile"; tail -5 "$LOG"; kill "$APP" 2> /dev/null; ends 10
    fi
    clean_log
}

# V4: a VNC connection from the app, on a real server here.
case_V4() {
    local tool i port=$(( 5900 + LVNC_DISPLAY ))
    for tool in Xtigervnc vncpasswd xsetroot; do
        command -v "$tool" > /dev/null && continue
        if [ -n "${SMOKE_REQUIRE_XVNC:-}" ]; then fail "V4: no $tool, where SMOKE_REQUIRE_XVNC requires it"; else echo "SKIP: V4: no $tool (tigervnc-standalone-server, tigervnc-tools, x11-xserver-utils): a VNC connection from the app isn't checked"; fi
        return
    done
    case_dirs V4 no-certificate
    printf 'smoke123\n' | vncpasswd -f > "$W/V4/passwd" 2> /dev/null
    chmod 600 "$W/V4/passwd"
    env -u WAYLAND_DISPLAY Xtigervnc ":$LVNC_DISPLAY" -rfbport "$port" -localhost=1 -geometry 800x600 -depth 24 -desktop "smoke desktop" -noreset \
        -SecurityTypes VncAuth -PasswordFile "$W/V4/passwd" > "$W/V4/xvnc.log" 2>&1 &
    LVNC_PID=$!
    # By its own word, then its desktop painted; each try with its end (vnc-smoke.sh's
    # server_up says why).
    local up=
    for i in $(seq 100); do
        kill -0 "$LVNC_PID" 2> /dev/null || break
        grep -aq "Listening for VNC connections" "$W/V4/xvnc.log" \
            && timeout 2 env -u WAYLAND_DISPLAY DISPLAY=":$LVNC_DISPLAY" xsetroot -solid '#205080' 2> /dev/null && { up=1; break; }
        sleep 0.1
    done
    if [ -n "$up" ]; then
        v4_from_the_app "$port"
    else
        fail "V4: Xvnc didn't start: $(tail -2 "$W/V4/xvnc.log" | tr '\n' ';')"
    fi
    stop_vnc
}
v4_from_the_app() {
    local m
    printf 'rustytsc protocol:s:vnc\r\nfull address:s:127.0.0.1:%s\r\nscreen mode id:i:1\r\n' "$1" > "$W/V4/wall.rustytsc"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/V4/wall.rustytsc" < /dev/null > "$W/V4/import.log" 2>&1
    grep -aq "1 connection added." "$W/V4/import.log" || { fail "V4: the import:"; cat "$W/V4/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "V4: no manager"; return; fi
    sleep 1
    m=$(bus_path lock) || { fail "V4: the manager's actions aren't on the bus"; return; }
    # In a tab (the row's double click): the server has no accounts, so its password
    # alone is asked for, in the app.
    click 100 114 2
    if ! wait_line "session 1: asks for credentials (a password)" 30; then fail "V4: session 1 doesn't ask for a password"; tail -5 "$LOG"; picture 1-not-asked; return; fi
    pass "V4: in a tab, the server's password is asked for in the app, and no user name"
    sleep 1; picture 1-asked
    type_text smoke123; key 28
    wait_line "session 1: connected" 30 && pass "V4: answered, it signs in" || { fail "V4: session 1 didn't connect"; tail -5 "$LOG"; picture 2-not-connected; return; }
    sleep 2
    ppm 2-tab; picture 2-tab
    check "V4: the server's desktop shows in the tab" $PIX "$W/V4/2-tab.ppm" near 700 300 1300 800 32 80 128 6 0.95
    [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Connection Manager" ] && pass "V4: in the manager's window" || fail "V4: windows: $(titles | tr '\n' ';')"
    click 1320 68
    wait_line "session 1: exited (status 0)" 15 && pass "V4: the tab's ✕ ends it (exit 0)" || { fail "V4: the tab's ✕ didn't end session 1: $(grep -a "^session 1: \(exited\|still\)" "$LOG" | tr '\n' ';')"; picture 3-close-missed; return; }
    # The password saved with the entry (its editor opens on the computer; the
    # password is two rows on).
    act "$m" edit
    wait_title '^rustytsc - wall$' 10 || { fail "V4: wall's editor didn't open"; return; }
    sleep 1; picture 3-editor
    key 15 15; type_text smoke123; sleep 0.3
    picture 4-typed
    alt 31                              # _Save
    wait_gone '^rustytsc - wall$' 10 || { fail "V4: wall's editor didn't close on Save"; picture 5-not-saved; return; }
    sleep 1
    # In a window of its own: the saved password isn't asked for, but it isn't sent
    # either until the user agrees; and the title says what the tab's sign did.
    act "$m" connect-window
    if wait_line "session 2: asks before the directory's account is used (not encrypted)" 30; then
        sleep 1; picture 5-saved-asked
        never "session 2: signs in with the directory's account"
        alt 31                          # _Sign In
    else
        fail "V4: session 2 used the saved password without a word"
    fi
    if wait_line "session 2: connected" 30; then
        want "session 2: signs in with the directory's account"
        never "session 2: asks for credentials"
        wait_title '^Not encrypted - wall - rustytsc$' 10 && pass "V4: its own window's title says it isn't encrypted" || fail "V4: windows: $(titles | tr '\n' ';')"
        sleep 1; ppm 6-window; picture 6-window
        check "V4: the server's desktop shows in it" $PIX "$W/V4/6-window.ppm" near 900 200 1500 900 32 80 128 6 0.95
        close_session
        wait_line "session 2: exited (status 0)" 15 && pass "V4: closing the window ends it (exit 0)" || fail "V4: session 2: $(grep -a "^session 2: \(exited\|still\)" "$LOG" | tr '\n' ';')"
    else
        fail "V4: session 2 didn't connect"; tail -5 "$LOG"; picture 6-not-connected
    fi
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    ends 15
    never "error shown:"
    clean_log
}

# R16: Connect in an entry's editor leaves Default.rdp, recent and saved-files alone.
case_R16() {
    case_dirs R16
    local c=$W/R16/config/rustytsc
    mkdir -p "$c"
    printf 'full address:s:alpha.invalid\r\nrustytsc title:s:My Server\r\nscreen mode id:i:1\r\n' > "$c/Default.rdp"
    printf 'alpha.invalid\t\n' > "$c/recent"
    printf 'full address:s:bravo.invalid\r\nscreen mode id:i:1\r\n' > "$W/R16/Bravo.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/R16/Bravo.rdp" < /dev/null > "$W/R16/import.log" 2>&1
    grep -aq "1 connection added." "$W/R16/import.log" || { fail "R16: the import:"; cat "$W/R16/import.log"; return; }
    ( cd "$c" && sha256sum Default.rdp recent saved-files 2>&1 ) > "$W/R16/before"
    SESSION=$FAKE start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "R16: no manager"; return; fi
    sleep 1
    click 100 114; sleep 0.5
    alt 18
    if ! wait_title '^rustytsc - Bravo$' 10; then fail "R16: no editor (windows: $(titles | tr '\n' ';'))"; picture no-editor; return; fi
    sleep 1; picture editor
    alt 49
    if wait_line "fake bravo.invalid: connected" 15; then
        pass "R16: the editor's Connect connects"
        wait_gone '^rustytsc - Bravo$' 10 && pass "R16: the editor closes" || fail "R16: the editor stays"
        ( cd "$c" && sha256sum Default.rdp recent saved-files 2>&1 ) > "$W/R16/after"
        if cmp -s "$W/R16/before" "$W/R16/after"; then
            pass "R16: Default.rdp, recent and saved-files unchanged"
        else
            fail "R16: changed: $(diff "$W/R16/before" "$W/R16/after" | grep '^>' | tr '\n' ' ')"
            decoded "$c/Default.rdp" | grep -q bravo && echo "  (Default.rdp now has bravo.invalid: the bug that was fixed)"
        fi
        want "session 1: started"
        swaymsg '[title="^Bravo - rustytsc$"] kill' > /dev/null
        sleep 1
        swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
        ends 15
    else
        fail "R16: the editor's Connect didn't connect"; tail -5 "$LOG"
    fi
    clean_log
}

# U5: a computer that can't be found.
case_U5() {
    case_dirs U5
    rdp "$W/U5/U5.rdp" "full address:s:unreachable.invalid"
    start_app "$W/U5/U5.rdp" --connect-untrusted
    if ! { wait_line "session 1: ended: Connection failed" 60 && wait_line "error shown: Connection failed" 5; }; then
        fail "U5: no 'session 1: ended: Connection failed' and 'error shown:'"; tail -5 "$LOG"; return
    fi
    pass "U5: the connection fails, and the app says so"
    if wait_app_window 10; then
        [ "$(app_windows | cut -d'|' -f5-)" = "Remote Desktop Connection" ] && pass "U5: in the error dialog" \
            || fail "U5: the error's window is '$(app_windows | cut -d'|' -f5-)'"
        picture error
        alt 24
        ends 15
    else
        fail "U5: no error window"
    fi
    want "session 1: exited (status 1)"
    never "asks before connecting an untrusted file"
    never "signed in to the remote computer"
    clean_log "getaddrinfo|freerdp_tcp|transport_connect|nego_connect|DNS|ConnectLayer|ERRCONNECT"
}

# U4: Cancel in the consent dialog.
case_U4() {
    case_dirs U4
    rdp "$W/U4/U4.rdp" "full address:s:$SAMPLE_HOST" "drivestoredirect:s:*" "redirectclipboard:i:0" "redirectprinters:i:0" \
        "redirectsmartcards:i:0" "redirectwebauthn:i:0" "usbdevicestoredirect:s:*"
    CREDENTIALS=1 start_app "$W/U4/U4.rdp"
    if ! { wait_line "session 1: asks before connecting an untrusted file" 15 && wait_app_window 10; }; then
        fail "U4: no consent question"; return
    fi
    [ "$(app_windows | cut -d'|' -f5-)" = "Connect to 127.0.0.1?" ] && pass "U4: in the consent dialog" \
        || fail "U4: the consent window is '$(app_windows | cut -d'|' -f5-)'"
    sleep 0.5; picture consent
    alt 46
    ends 15
    want "session 1: not connecting (the user declined)"
    want "session 1: ended: not connecting: the file wasn't accepted"
    want "session 1: exited (status 2)"
    never "signed in to the remote computer"
    never "error shown:"
    [ -z "$(titles)" ] && pass "U4: no window left" || fail "U4: left: $(titles | tr '\n' ';')"
    [ -e "$W/U4/config/rustytsc/consent" ] && fail "U4: an answer was remembered" || pass "U4: nothing remembered"
    clean_log
}

# U24: the directory's password, from the manager's preferences.
U24_REMOVE_DX=94 U24_REMOVE_DY=68
case_U24() {
    case_dirs U24
    printf 'full address:s:%s\r\n' "$SAMPLE_HOST" > "$W/U24/U24.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/U24/U24.rdp" < /dev/null > "$W/U24/import.log" 2>&1
    grep -aq "1 connection added." "$W/U24/import.log" || { fail "U24: the import:"; cat "$W/U24/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "U24: no manager"; return; fi
    sleep 1
    local m
    m=$(bus_path lock) || { fail "U24: the manager's actions aren't on the bus"; return; }
    enabled "$m" lock && fail "U24: Lock Directory without a password" || pass "U24: Lock Directory greyed without a password"
    act "$m" preferences; sleep 1.5
    picture 1-preferences
    alt 31
    sleep 1; picture 2-new-password
    # Password, its peek button, Again.
    type_text abcd; key 15 15; type_text abcd; key 28
    if ! wait_line "preferences: the directory's password is set" 30; then fail "U24: no password set"; picture 3-not-set; return; fi
    pass "U24: the password is set"
    sleep 1
    enabled "$m" lock && pass "U24: Lock Directory can be used now" || fail "U24: Lock Directory still greyed"
    key 1; sleep 0.5
    act "$m" lock
    wait_line "directory: locked" 5 && pass "U24: Lock Directory locks it" || fail "U24: not locked"
    sleep 0.5
    enabled "$m" lock && fail "U24: Lock Directory still usable when locked" || pass "U24: greyed while locked"
    picture 4-locked
    alt 22; sleep 2
    has "directory: unlocked" && fail "U24: unlocked without the password (the keyring?)" || pass "U24: Unlock asks for the password"
    picture 5-asked
    type_text zzzz; key 28
    sleep 8
    has "directory: unlocked" && fail "U24: a wrong password unlocked it" || pass "U24: a wrong password doesn't"
    type_text abcd; key 28
    wait_line "directory: unlocked" 30 && pass "U24: the right one does" || { fail "U24: not unlocked"; picture 6-not-unlocked; }
    sleep 1
    enabled "$m" lock && pass "U24: Lock Directory usable again" || fail "U24: Lock Directory greyed after unlocking"
    act "$m" preferences; sleep 1.5
    alt 19; sleep 1
    picture 7-remove-asked
    # "Remove the password?" has no default, and its _Remove shares R with the button
    # behind it: clicked, in the manager (the question is centred in it).
    local mx my mw mh
    read -r mx my mw mh <<< "$(rect_of '^rustytsc - Connection Manager$')"
    click $(( mx + mw / 2 + U24_REMOVE_DX )) $(( my + mh / 2 + U24_REMOVE_DY ))
    if ! wait_line "preferences: the directory's password is removed" 5; then
        picture 8-not-removed
        fail "U24: 'Remove the password?' not answered"
    else
        pass "U24: the password is removed"
    fi
    sleep 1
    enabled "$m" lock && fail "U24: Lock Directory usable without a password" || pass "U24: Lock Directory greyed again"
    key 1; sleep 0.5
    act "$m" dialog
    wait_title '^rustytsc - Remote Desktop Connection$' 10 && pass "U24: New Connection Dialog opens the dialog" || fail "U24: no dialog"
    picture 9-dialog
    swaymsg '[title="^rustytsc - Remote Desktop Connection$"] kill' > /dev/null; sleep 0.5
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    ends 15
    never "error shown:"
    clean_log
}

# --- On the server -----------------------------------------------------------------------

# U2: the consent dialog, Clipboard allowed, don't ask again.
if [ "$ADW" -gt 5 ]; then
    U2_SWITCH_X=361 U2_CLIPBOARD_Y=292 U2_BOX_X=38 U2_BOX_Y=400
else
    U2_SWITCH_X=412 U2_CLIPBOARD_Y=262 U2_BOX_X=42 U2_BOX_Y=370
fi
case_U2() {
    case_dirs U2
    rdp "$W/U2/U2.rdp" "full address:s:$SAMPLE_HOST" "desktopheight:i:900" "desktopwidth:i:1600" "redirectclipboard:i:1" \
        "redirectprinters:i:1" "redirectsmartcards:i:0" "redirectwebauthn:i:0" "screen mode id:i:1"
    CREDENTIALS=1 start_app "$W/U2/U2.rdp"
    if ! { wait_line "session 1: asks before connecting an untrusted file" 15 && wait_app_window 10; }; then
        fail "U2: no consent question"; return
    fi
    sleep 0.5
    local x y w h
    read -r x y w h <<< "$(app_windows | head -1 | cut -d'|' -f4)"
    echo "  (the consent dialog: $x $y $w $h)"
    ppm 0-asked
    # Clipboard's switch, then "Don't ask me again…": clicked (the keyboard's way through
    # the dialog depends on where libadwaita puts the first focus). A picture checks them
    # before Connect: the switch's track and the box take the accent colour.
    # (The desktop's font moves the switch some 17 pixels: Kubuntu's Noto Sans, for one.)
    click $(( x + U2_SWITCH_X )) $(( y + U2_CLIPBOARD_Y )); sleep 0.3
    click $(( x + U2_BOX_X )) $(( y + U2_BOX_Y )); sleep 0.5
    ppm 1-chosen; picture 1-chosen
    check "U2: Clipboard switched on" $PIX "$W/U2/1-chosen.ppm" vivid $(( x + U2_SWITCH_X - 20 )) $(( y + U2_CLIPBOARD_Y - 6 )) \
        $(( x + U2_SWITCH_X + 20 )) $(( y + U2_CLIPBOARD_Y + 6 )) 80 0.3
    alt 24
    if wait_line "signed in to the remote computer" 60 && wait_line "session 1: connected" 10; then
        pass "U2: Connect connects"
        want "allowed from this file: [Clipboard]"
        has "consent: won't ask again for $SAMPLE_HOST while a file asks for no more than this" \
            && pass "U2: it won't ask again" || fail "U2: no 'consent: won't ask again for $SAMPLE_HOST …'"
        # host, gateway, asked for, allowed, KDC proxy, then the list redirections' scopes
        # (none here): remembered.rs.
        printf '%s\t\tclipboard,printers\tclipboard\t\tscope\n' "$SAMPLE_HOST" | cmp -s - "$W/U2/config/rustytsc/consent" \
            && pass "U2: the answer is remembered" || fail "U2: the consent file: $(cat -A "$W/U2/config/rustytsc/consent" 2> /dev/null)"
        [ "$(stat -c %a "$W/U2/config/rustytsc/consent" 2> /dev/null)" = 600 ] && pass "U2: only you can read it" || fail "U2: the consent file isn't 600"
        sleep 1; picture connected
        close_session
        ends 20
    else
        fail "U2: no sign-in"; tail -5 "$LOG"
    fi
    never "error shown:"
    clean_log
}

# U3: the answer remembered (seeded as U2 writes it): no question.
case_U3() {
    case_dirs U3
    mkdir -p "$W/U3/config/rustytsc"
    printf '%s\t\tclipboard,printers\tclipboard\n' "$SAMPLE_HOST" > "$W/U3/config/rustytsc/consent"
    chmod 600 "$W/U3/config/rustytsc/consent"
    cp "$W/U3/config/rustytsc/consent" "$W/U3/consent.seed"
    rdp "$W/U3/U3.rdp" "full address:s:$SAMPLE_HOST" "desktopheight:i:900" "desktopwidth:i:1600" "redirectclipboard:i:1" \
        "redirectprinters:i:0" "redirectsmartcards:i:0" "redirectwebauthn:i:0" "screen mode id:i:1"
    CREDENTIALS=1 start_app "$W/U3/U3.rdp"
    if wait_line "signed in to the remote computer" 60 && wait_line "session 1: connected" 10; then
        pass "U3: it connects without a question"
        want "Requests access to: Clipboard"
        has "consent: not asking: you said not to ask again for $SAMPLE_HOST" && pass "U3: the remembered answer" \
            || fail "U3: no 'consent: not asking: … $SAMPLE_HOST'"
        want "allowed from this file: [Clipboard]"
        never "asks before connecting an untrusted file"
        cmp -s "$W/U3/consent.seed" "$W/U3/config/rustytsc/consent" && pass "U3: the answer is unchanged" || fail "U3: the consent file changed"
        close_session
        ends 20
    else
        fail "U3: no sign-in"
        has "asks before connecting an untrusted file" && { fail "U3: it asked"; alt 46; }
        tail -5 "$LOG"
    fi
    clean_log
}

# U1: the dialog, Save As, Connect; the file's clipboard (Save As keeps a file from
# elsewhere untrusted), the certificate and the account asked in the window.
# The box's place from the question's middle (no line on a name that doesn't match: the
# certificate names 127.0.0.1).
if [ "$ADW" -gt 5 ]; then U1_BOX_DX=-168 U1_BOX_DY=84; else U1_BOX_DX=-232 U1_BOX_DY=54; fi
# banner_above NAME: the banner of U1's dialog ends above its rows, in a full-size
# picture NAME of the output. The banner's band is looked for in the dialog's left edge,
# which nothing else of it reaches (its content keeps 18 px off, the header's icon 10):
# the rows under the header bar in one colour that isn't the content's (blue in
# libadwaita 1.5, grey in 1.9). The strip right under the band is the content's top margin: the window's background from side to
# side. With the banner drawn over the rows (it took three lines and was given the room
# of one) the "Protocol" and "Computer" boxes lay in that strip.
banner_above() {
    local x y w h by0 by1 bg
    read -r x y w h <<< "$(rect_of '^rustytsc - Remote Desktop Connection$')"
    ppm "$1"
    read -r by0 by1 <<< "$($PIX "$W/$ID/$1.ppm" band $(( x + 3 )) $(( y + 70 )))"
    if [ -z "$by1" ] || [ "$by1" -ge $(( y + h * 3 / 4 )) ]; then fail "$ID: $1: no banner in the ${w}x$h dialog at $x,$y"; return; fi
    echo "  ($1: the dialog is ${w}x$h, its banner $(( by1 - by0 + 1 )) high from $(( by0 - y )))"
    bg=$($PIX "$W/$ID/$1.ppm" at $(( x + 3 )) $(( by1 + 5 )))
    # shellcheck disable=SC2086
    check "$ID: $1: the banner ends above the dialog's rows" \
        $PIX "$W/$ID/$1.ppm" near $(( x + 12 )) $(( by1 + 3 )) $(( x + w - 12 )) $(( by1 + 9 )) $bg 2 0.99
}
# footer_whole NAME: the dialog's last line (the version and the links) is in the window
# with its margin under it, in a full-size picture NAME: something is drawn in the band
# where it stands, and the band under it, the content's bottom margin, is the window's
# background. With the content laid out higher than the window (as it was beside the
# banner once that had its place in it: at the height of the banner's three lines, where
# it took one) the line stood in its own margin or fell out of the window.
footer_whole() {
    local x y w h bg
    read -r x y w h <<< "$(rect_of '^rustytsc - Remote Desktop Connection$')"
    ppm "$1"
    bg=$($PIX "$W/$ID/$1.ppm" at $(( x + 8 )) $(( y + h / 2 )))
    # shellcheck disable=SC2086
    check "$ID: $1: the dialog's last line is in the window" \
        $PIX "$W/$ID/$1.ppm" far $(( x + w / 4 )) $(( y + h - 38 )) $(( x + 3 * w / 4 )) $(( y + h - 16 )) $bg 40 100
    # shellcheck disable=SC2086
    check "$ID: $1: with its margin under it" \
        $PIX "$W/$ID/$1.ppm" near $(( x + w / 4 )) $(( y + h - 14 )) $(( x + 3 * w / 4 )) $(( y + h - 4 )) $bg 2 0.99
}
case_U1() {
    case_dirs U1 no-certificate
    # No user name: the account question starts in User name.
    rdp "$W/U1/U1.rdp" "full address:s:$SAMPLE_HOST" "desktopheight:i:900" "desktopwidth:i:1600" "redirectclipboard:i:1" \
        "screen mode id:i:1" "some future key:s:kept"
    GDK_DEBUG=no-portals start_app "$W/U1/U1.rdp" /prompt /edit
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "U1: no dialog"; return; fi
    sleep 1; picture 1-dialog
    # The file is from elsewhere, so the dialog says so in a banner, which wraps at the
    # compact dialog's width: the window has the banner's whole height at once (from
    # GTK's first size), and again when the options go (from fit, window.rs).
    local first again
    first=$(rect_of '^rustytsc - Remote Desktop Connection$')
    banner_above 1-dialog
    alt 24; sleep 1.5
    picture 2-options
    # Beside the options the banner is one line, and the content is as high as the window.
    footer_whole 2-options
    alt 24; sleep 1
    again=$(rect_of '^rustytsc - Remote Desktop Connection$')
    [ "${again#* * }" = "${first#* * }" ] && pass "U1: the options shown and hidden, the dialog has its first size (${first#* * })" \
        || fail "U1: after its options the dialog is ${again#* * }, not ${first#* * }"
    banner_above 2-compact-again
    alt 24; sleep 1.5
    local d
    d=$(bus_path save-directory) || { fail "U1: the dialog's actions aren't on the bus"; return; }
    act "$d" save-as
    if ! wait_title '^Save As$' 10; then fail "U1: no Save As (windows: $(titles | tr '\n' ';'))"; return; fi
    sleep 1; picture 3-save-as
    ctrl 30
    type_text "$W/U1/saved.rdp"; key 28
    wait_gone '^Save As$' 10 || fail "U1: Save As stays"
    sleep 0.5
    [ -f "$W/U1/saved.rdp" ] && pass "U1: Save As writes the file" || fail "U1: no saved.rdp"
    decoded "$W/U1/saved.rdp" | grep -qx "some future key:s:kept" && pass "U1: it keeps the line it doesn't know" || fail "U1: the unknown line is lost"
    # The file came from elsewhere: Save As doesn't make its settings rustytsc's own
    # (review 2026-12-20 #23), so saved-files has no line for it and Connect asks first.
    grep -qF "$W/U1/saved.rdp" "$W/U1/config/rustytsc/saved-files" 2> /dev/null \
        && fail "U1: Save As recorded a file rustytsc didn't make as trusted: $(cat "$W/U1/config/rustytsc/saved-files")" \
        || pass "U1: and doesn't record it as yours (it came from elsewhere)"
    swaymsg '[title="^rustytsc - Remote Desktop Connection$"] focus' > /dev/null; sleep 0.5
    alt 49
    wait_line "session 1: started" 10 || { fail "U1: Connect didn't start a session"; return; }
    local i consent= cert= cred=
    for i in $(seq 150); do
        if [ -z "$consent" ] && has "session 1: asks before connecting an untrusted file"; then
            # Its Connect, as it opens (U2 is the one about the question's switches).
            consent=1; sleep 1; picture 4-consent
            alt 24
        fi
        if [ -z "$cert" ] && has "session 1: asks about a certificate"; then
            cert=1; sleep 1
            # "Don't ask me again…", clicked (the question is centred in the window).
            local sx sy sw sh
            read -r sx sy sw sh <<< "$(rect_of " - rustytsc\$")"
            click $(( sx + sw / 2 + U1_BOX_DX )) $(( sy + sh / 2 + U1_BOX_DY )); sleep 0.5
            picture 5-certificate
            alt 21
        fi
        if [ -z "$cred" ] && has "session 1: asks for credentials (an account)"; then
            cred=1; sleep 1; picture 6-account
            type_text "$SAMPLE_USER"; key 15; type_text "$SAMPLE_PASSWORD"; alt 24
        fi
        has "session 1: connected" && break
        has "session 1: ended" && break
        sleep 0.4
    done
    [ -n "$consent" ] && pass "U1: the file's clipboard is asked about" || fail "U1: no consent question"
    [ -n "$cert" ] && pass "U1: the certificate is asked about" || fail "U1: no certificate question"
    [ -n "$cred" ] && pass "U1: the account is asked for" || fail "U1: no account question"
    if wait_line "session 1: connected" 5; then
        pass "U1: it connects"
        sleep 1; picture 7-connected
        grep -aqE "connecting to 127\.0\.0\.1 \([0-9]+x[0-9]+\)" "$LOG" && pass "U1: the session connects to the file's computer" \
            || fail "U1: no 'connecting to 127.0.0.1 (…)'"
        titles | grep -qx "rustytsc - Remote Desktop Connection" && fail "U1: the dialog stays shown" || pass "U1: the dialog hides"
        wait_title "^$SAMPLE_HOST - rustytsc\$" 5 && pass "U1: the session's window" || fail "U1: windows: $(titles | tr '\n' ';')"
        local pem=$W/U1/config/freerdp/server/127.0.0.1_$SAMPLE_PORT.pem
        [ -f "$pem" ] && [ "$(openssl x509 -noout -fingerprint -sha256 -in "$pem")" = "$(openssl x509 -noout -fingerprint -sha256 -in "$W/server.crt")" ] \
            && pass "U1: 'Don't ask me again' stored the certificate" || fail "U1: no stored certificate"
        [ -e "$W/U1/config/rustytsc/Default.rdp" ] && fail "U1: Default.rdp written" || pass "U1: Default.rdp left alone"
        grep -qx "$SAMPLE_HOST	" "$W/U1/config/rustytsc/recent" 2> /dev/null && pass "U1: in recent" \
            || fail "U1: recent: $(cat "$W/U1/config/rustytsc/recent" 2> /dev/null)"
        never "keyring: saved the credentials"
        close_session
        ends 20
        want "session 1: exited (status 0)"
    else
        fail "U1: no connection"; tail -5 "$LOG"
    fi
    never "error shown:"
    clean_log
}

# U9: the connections directory from the command line.
case_U9() {
    case_dirs U9
    printf 'full address:s:%s\r\nscreen mode id:i:1\r\n' "$SAMPLE_HOST" > "$W/U9/U9.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/U9/U9.rdp" < /dev/null > "$W/U9/import.log" 2>&1
    local rc=$?
    [ $rc = 0 ] && grep -aq "1 connection added." "$W/U9/import.log" && grep -aq "opened by your desktop keyring" "$W/U9/import.log" \
        && pass "U9: --import makes the directory (the keyring opens it) and adds U9" || { fail "U9: the import (exit $rc):"; cat "$W/U9/import.log"; }
    CREDENTIALS=1 start_app --connect=U9
    if ! wait_line "session 1: connected" 40; then fail "U9: --connect=U9 didn't connect"; tail -5 "$LOG"; return; fi
    pass "U9: --connect=U9 connects"
    wait_title '^U9 - rustytsc$' 10 && pass "U9: in its window, with the entry's name" || fail "U9: windows: $(titles | tr '\n' ';')"
    titles | grep -qx "rustytsc - Remote Desktop Connection" && fail "U9: the connection dialog showed" || pass "U9: no connection dialog"
    never "asks for credentials"
    in_case timeout 10 "$BIN/rustytsc" --list < /dev/null > "$W/U9/list.out" 2> "$W/U9/list.err"
    rc=$?
    [ $rc = 0 ] && grep -qxF "U9  ($SAMPLE_HOST)" "$W/U9/list.out" && pass "U9: --list shows U9 and its computer, without a password" \
        || { fail "U9: --list (exit $rc):"; cat "$W/U9/list.out" "$W/U9/list.err"; }
    # A second app, as from a terminal, for a name that isn't there.
    local first=$APP
    env XDG_CONFIG_HOME="$W/$ID/config" XDG_DATA_HOME="$W/$ID/data" GDK_BACKEND=wayland setsid "$BIN/rustytsc" --new-instance --session-output=inherit --connect=Nope > "$W/U9/nope.log" 2>&1 < /dev/null &
    APP=$!
    if wait_line 'error shown: nothing in the directory is called "Nope".' 15 "$W/U9/nope.log" && wait_app_window 10; then
        pass "U9: --connect=Nope says so"
        key 28
        ends 10
    else
        fail "U9: no error for --connect=Nope"; cat "$W/U9/nope.log"; kill "$APP" 2> /dev/null
    fi
    APP=$first
    close_session
    ends 20
    never "error shown:"
    clean_log
}

# U18: the questions show over the window that shows the session.
case_U18() {
    case_dirs U18
    # Windowed: in full screen the session takes windows of its own once connected, so
    # until then its questions can only show in the manager.
    printf 'full address:s:%s\r\nprompt for credentials:i:1\r\nscreen mode id:i:1\r\nusername:s:%s\r\n' "$SAMPLE_HOST" "$SAMPLE_USER" > "$W/U18/U18.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/U18/U18.rdp" < /dev/null > "$W/U18/import.log" 2>&1
    grep -aq "1 connection added." "$W/U18/import.log" || { fail "U18: the import:"; cat "$W/U18/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "U18: no manager"; return; fi
    sleep 1
    local m
    m=$(bus_path lock) || { fail "U18: the manager's actions aren't on the bus"; return; }
    click 100 114 2
    if ! wait_line "session 1: asks for credentials (an account)" 30; then fail "U18: session 1 doesn't ask"; return; fi
    sleep 1
    [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Connection Manager" ] && pass "U18: a tab's question is in the manager" \
        || fail "U18: windows while session 1 asks: $(titles | tr '\n' ';')"
    picture 1-asked-in-tab
    type_text pw; key 28
    wait_line "session 1: connected" 30 && pass "U18: answered there, it connects" || { fail "U18: session 1 didn't connect"; return; }
    sleep 1; picture 2-tab
    click 1320 68
    wait_line "session 1: exited" 15 && pass "U18: the tab's ✕ ends it" || { fail "U18: the tab's ✕ didn't end session 1"; picture 3-close-missed; return; }
    act "$m" connect-window
    if ! { wait_line "session 2: asks for credentials (an account)" 30 && wait_title '^U18 - rustytsc$' 10; }; then
        fail "U18: session 2 doesn't ask in its window (windows: $(titles | tr '\n' ';'))"; picture 4-asked-where; return
    fi
    sleep 1
    [ "$(focused)" = "U18 - rustytsc" ] && pass "U18: Connect in Own Window asks in that window" || fail "U18: focused: '$(focused)'"
    picture 4-asked-in-window
    local mark
    mark=$(wc -l < "$LOG")
    alt 46
    wait_line "session 2: exited (status 0)" 15 && pass "U18: Cancel there ends it" || fail "U18: Cancel didn't end session 2"
    # Its window goes when the app reads the end of the session's host socket or reaps
    # the process, whichever comes first (app.rs on_exit closes it too): polled, as a
    # loaded machine (CI) is slow to show it. A window still there after 10 s is a FAIL;
    # it is closed then, so that session 3 below is judged on a window of its own.
    if wait_gone '^U18 - rustytsc$' 10; then
        # A moment for anything else the exit would open (an error, the dialog).
        sleep 1
        [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Connection Manager" ] && pass "U18: nothing else opens" \
            || fail "U18: windows after Cancel: $(titles | tr '\n' ';')"
    else
        fail "U18: its window outlived the session by 10 s: $(titles | tr '\n' ';')"
        picture 5-window-left
        swaymsg '[title="^U18 - rustytsc$"] kill' > /dev/null
        wait_gone '^U18 - rustytsc$' 5 || { fail "U18: the window left over doesn't close"; return; }
    fi
    tail -n +"$mark" "$LOG" | grep -aqF "error shown:" && fail "U18: an error after Cancel" || pass "U18: no error after Cancel"
    act "$m" connect-window
    if wait_line "session 3: asks for credentials (an account)" 30 && wait_title '^U18 - rustytsc$' 10; then
        sleep 1
        [ "$(focused)" = "U18 - rustytsc" ] && pass "U18: again in its window" || fail "U18: focused: '$(focused)'"
        type_text pw; key 28
        wait_line "session 3: connected" 30 && pass "U18: answered there, it connects" || fail "U18: session 3 didn't connect"
    else
        fail "U18: session 3 doesn't ask in its window"
    fi
    swaymsg '[title="^U18 - rustytsc$"] kill' > /dev/null
    wait_line "session 3: exited" 15
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    ends 15
    clean_log "ERRCONNECT_CONNECT_CANCELLED"
}

# U20: two tabs on the same server, each its own desktop (the Sample's icon at its pointer).
case_U20() {
    case_dirs U20
    printf 'full address:s:%s\r\nusername:s:%s\r\n' "$SAMPLE_HOST" "$SAMPLE_USER" > "$W/U20/U20.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/U20/U20.rdp" --import="$W/U20/U20.rdp" < /dev/null > "$W/U20/import.log" 2>&1
    grep -aq "2 connections added." "$W/U20/import.log" || { fail "U20: the import:"; cat "$W/U20/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "U20: no manager"; return; fi
    sleep 1
    local n
    for n in 1 2; do
        click 100 $(( n == 1 ? 114 : 152 )) 2
        if ! wait_line "session $n: asks for credentials (an account)" 30; then fail "U20: session $n doesn't ask"; return; fi
        sleep 0.5; type_text pw; key 28
        wait_line "session $n: connected" 30 || { fail "U20: session $n didn't connect"; return; }
        sleep 2
        # The pointer in the tab: the Sample draws its icon there, in that session only.
        if [ $n = 1 ]; then timeout 10 "$W/vp" 1600 1000 450 200 272 0; else timeout 10 "$W/vp" 1600 1000 800 400 272 0; fi
        sleep 1.5
    done
    pass "U20: two sessions on the same server"
    [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Connection Manager" ] && pass "U20: both in tabs" || fail "U20: windows: $(titles | tr '\n' ';')"
    ppm 1-tab2; picture 1-tab2
    click 576 68; sleep 1.5
    ppm 2-tab1; picture 2-tab1
    check "U20: U20 (2)'s tab: its icon where its pointer was" $PIX "$W/U20/1-tab2.ppm" far 800 390 870 480 160 160 160 12 200
    check "U20: U20 (2)'s tab: not U20's" bash -c "$PIX '$W/U20/1-tab2.ppm' far 450 190 520 280 160 160 160 12 200; [ \$? = 1 ]"
    check "U20: U20's tab: its icon where its pointer was" $PIX "$W/U20/2-tab1.ppm" far 450 190 520 280 160 160 160 12 200
    check "U20: U20's tab: not U20 (2)'s" bash -c "$PIX '$W/U20/2-tab1.ppm' far 800 390 870 480 160 160 160 12 200; [ \$? = 1 ]"
    click 813 68
    wait_line "session 1: exited" 15 && pass "U20: U20's ✕ ends session 1" || { fail "U20: U20's ✕ didn't end session 1"; picture 3-close-missed; }
    sleep 1
    has "session 2: ended" && fail "U20: session 2 ended too" || pass "U20: session 2 goes on"
    n=$(smoke_mine "^$BIN/rustytsc-session " | wc -l)
    [ "$n" = 1 ] && pass "U20: one session left" || fail "U20: $n sessions"
    timeout 10 "$W/vp" 1600 1000 600 300 272 0; sleep 1.5
    ppm 3-left; picture 3-left
    check "U20: U20 (2) still draws" $PIX "$W/U20/3-left.ppm" far 600 290 670 380 160 160 160 12 200
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    if wait_line "manager: closing with 1 tab(s) open asks first" 5; then
        sleep 0.5; alt 32
        wait_line "session 2: exited" 15
    fi
    ends 15
    never "error shown:"
    clean_log
}

# FS: a connection set to full screen opens so, and one that says no size in a tab (though
# full screen is the default).
case_FS() {
    case_dirs FS
    printf 'full address:s:%s\r\nusername:s:%s\r\nscreen mode id:i:2\r\n' "$SAMPLE_HOST" "$SAMPLE_USER" > "$W/FS/Full.rdp"
    printf 'full address:s:%s\r\nusername:s:%s\r\n' "$SAMPLE_HOST" "$SAMPLE_USER" > "$W/FS/Unset.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/FS/Full.rdp" --import="$W/FS/Unset.rdp" < /dev/null > "$W/FS/import.log" 2>&1
    grep -aq "2 connections added." "$W/FS/import.log" || { fail "FS: the import:"; cat "$W/FS/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "FS: no manager"; return; fi
    sleep 1
    # The windows of others than the app: the session's own.
    session_windows() { tree | awk -F'|' -v p="$APP" '$2 != p { print $4 }'; }
    click 100 152 2
    if ! wait_line "session 1: asks for credentials (an account)" 30; then fail "FS: Unset's session doesn't ask"; return; fi
    sleep 0.5; type_text pw; key 28
    wait_line "session 1: connected" 30 || { fail "FS: Unset's session didn't connect"; return; }
    sleep 1.5; picture 1-unset
    [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Connection Manager" ] && [ -z "$(session_windows)" ] \
        && pass "FS: no size set: a tab" || fail "FS: no size set: windows: $(titles | tr '\n' ';')"
    click 1320 68
    wait_line "session 1: exited" 15 || { fail "FS: the tab's ✕ didn't end session 1"; picture 2-close-missed; return; }
    sleep 1
    click 100 114 2
    if ! wait_line "session 2: asks for credentials (an account)" 30; then fail "FS: Full's session doesn't ask"; return; fi
    sleep 0.5; type_text pw; key 28
    wait_line "session 2: connected" 30 || { fail "FS: Full's session didn't connect"; return; }
    sleep 1.5; picture 3-full
    [ "$(session_windows)" = "0 0 1600 1000" ] && pass "FS: set to full screen: the session's own window, the whole screen" \
        || fail "FS: set to full screen: '$(session_windows)' (windows: $(titles | tr '\n' ';'))"
    # Connect again, as its menu item (the full screen covers the manager): no second session.
    local m
    m=$(bus_path lock) || { fail "FS: the manager's actions aren't on the bus"; return; }
    act "$m" connect; act "$m" connect-window
    wait_line "session 3: started" 3 && fail "FS: connecting again started a second session" || pass "FS: connecting again starts no second session"
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    wait_line "manager: closing with" 2 && fail "FS: the manager has a tab for it" || pass "FS: no tab for it"
    smoke_term "^$BIN/rustytsc-session "
    wait_line "session 2: exited" 15 || fail "FS: session 2 didn't end"
    ends 15
    never "error shown:"
    clean_log
}

# U7: one rustytsc (no --new-instance: the only case that takes the app's name on the bus).
case_U7() {
    case_dirs U7
    printf 'full address:s:%s\r\nscreen mode id:i:1\r\n' "$SAMPLE_HOST" > "$W/U7/U7.rdp"
    local owner
    owner=$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
        --method org.freedesktop.DBus.NameHasOwner io.github.hlalumiere.rustytsc 2> /dev/null)
    [ "$owner" = "(false,)" ] || { fail "U7: something already has the app's name on the bus ($owner)"; return; }
    env XDG_CONFIG_HOME="$W/$ID/config" XDG_DATA_HOME="$W/$ID/data" GDK_BACKEND=wayland setsid "$BIN/rustytsc" --session-binary="$BIN/rustytsc-session" --session-output=inherit \
        "$W/U7/U7.rdp" /edit --connect-untrusted --credentials-fd=3 3< <(printf '%s\n%s\n' "$SAMPLE_USER" "$SAMPLE_PASSWORD") \
        >> "$LOG" 2>&1 < /dev/null &
    APP=$!
    dialogs() { titles | grep -cx "rustytsc - Remote Desktop Connection"; }
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "U7: no dialog"; return; fi
    local first second rc t0
    first=$(app_windows | cut -d'|' -f1)
    t0=$(date +%s)
    in_case timeout 10 "$BIN/rustytsc" /edit "$W/U7/U7.rdp" < /dev/null > "$W/U7/second.log" 2>&1
    rc=$?
    [ $rc = 0 ] && [ $(( $(date +%s) - t0 )) -le 5 ] && pass "U7: a second start ends at once" || fail "U7: the second start: exit $rc, $(( $(date +%s) - t0 )) s"
    wait_line "rustytsc: a later start handed over: the dialog for " 10 && pass "U7: it handed its command line over" || fail "U7: no hand-over"
    grep -a "a later start handed over: the dialog for " "$LOG" | grep -q "U7.rdp$" && pass "U7: for the same file" || fail "U7: not for U7.rdp"
    sleep 1
    [ "$(dialogs)" = 1 ] && pass "U7: the same dialog comes forward, no second" || fail "U7: $(dialogs) dialogs"
    in_case timeout 10 "$BIN/rustytsc" < /dev/null > "$W/U7/third.log" 2>&1
    rc=$?
    [ $rc = 0 ] && pass "U7: a plain start ends at once" || fail "U7: the plain start: exit $rc"
    for _ in $(seq 25); do [ "$(dialogs)" = 2 ] && break; sleep 0.2; done
    grep -aqx "rustytsc: a later start handed over: the dialog" "$LOG" && [ "$(dialogs)" = 2 ] \
        && pass "U7: a plain start opens a second dialog" || fail "U7: $(dialogs) dialogs after a plain start"
    second=$(app_windows | cut -d'|' -f1 | grep -vx "$first" | head -1)
    [ -n "$second" ] && swaymsg "[con_id=$second] kill" > /dev/null
    for _ in $(seq 25); do [ "$(dialogs)" = 1 ] && break; sleep 0.2; done
    swaymsg "[con_id=$first] focus" > /dev/null; sleep 0.5
    alt 49
    if wait_line "session 1: connected" 30; then
        pass "U7: Connect in the first dialog connects"
        wait_title ' - rustytsc$' 10 && [ "$(dialogs)" = 0 ] && pass "U7: the session's window, the dialog hidden" || fail "U7: windows: $(titles | tr '\n' ';')"
        close_session
        ends 20
    else
        fail "U7: Connect didn't connect"; tail -5 "$LOG"
    fi
    local l
    for l in "asks for credentials" "asks about a certificate" "asks before connecting an untrusted file" "error shown:"; do never "$l"; done
    clean_log
}

# R7: two buttons held together in a manager's tab, and a wheel notch. The tab took one
# button at a time: the second press was lost, and with it the first's release (the
# left button stuck down). The server's own log says what it got (tests/smoke/input.sh).
case_R7() {
    source "$ROOT/tests/smoke/input.sh"
    server_debug_on || { fail "R7: the server didn't start again"; return; }
    case_dirs R7
    printf 'full address:s:%s\r\nusername:s:%s\r\n' "$SAMPLE_HOST" "$SAMPLE_USER" > "$W/R7/R7.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/R7/R7.rdp" < /dev/null > "$W/R7/import.log" 2>&1
    grep -aq "1 connection added." "$W/R7/import.log" || { fail "R7: the import:"; cat "$W/R7/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "R7: no manager"; return; fi
    sleep 1
    click 100 114 2
    if ! wait_line "session 1: asks for credentials (an account)" 30; then fail "R7: the session doesn't ask"; return; fi
    sleep 0.5; type_text pw; key 28
    wait_line "session 1: connected" 30 || { fail "R7: the session didn't connect"; return; }
    sleep 2
    local m
    m=$(server_mark)
    # Left down, right down and up, left up; middle down, left down, middle up, left up;
    # a notch of the wheel; all at one place in the tab.
    timeout 30 "$W/vp" 1600 1000 @800,500 s300 d272 s150 d273 s150 u273 s150 u272 s300 \
        d274 s150 d272 s150 u274 s150 u272 s300 v1 s300
    cat > "$W/R7/check.py" <<'PY'
import sys
ev = [l.split() for l in open(sys.argv[1]).read().splitlines()]
buttons = [e for e in ev if e[0] == "mouse" and e[1] not in ("0388", "0288") and not (int(e[1], 16) & 0x0200)]
want = ["9000", "A000", "2000", "1000", "C000", "9000", "4000", "1000"]
at = {tuple(e[2:]) for e in buttons}
print("buttons", "PASS" if [e[1] for e in buttons] == want and len(at) == 1 else "FAIL", " ".join(e[1] for e in buttons), "at", " ".join(",".join(a) for a in sorted(at)))
wheel = [e for e in ev if e[0] == "mouse" and int(e[1], 16) & 0x0200]
print("wheel", "PASS" if [e[1] for e in wheel] == ["0388"] else "FAIL", " ".join(e[1] for e in wheel) or "none")
PY
    # Once the notch is there (or 5 s): the app and the session may still be passing the
    # last of it on. Half a second more for anything after it.
    r7_read() {
        sevents "$m" mouse ext > "$W/R7/got"
        python3 "$W/R7/check.py" "$W/R7/got" > "$W/R7/out"
        ! grep -q " FAIL" "$W/R7/out"
    }
    settled 5 r7_read; sleep 0.5; r7_read
    grep -q "^buttons PASS" "$W/R7/out" && pass "R7: two buttons held together in a tab both reach the server, each released, at one place ($(grep "^buttons" "$W/R7/out" | cut -d' ' -f3-))" \
        || fail "R7: the buttons in the tab: $(grep "^buttons" "$W/R7/out" | cut -d' ' -f2-) (want 9000 A000 2000 1000 C000 9000 4000 1000 at one place)"
    grep -q "^wheel PASS" "$W/R7/out" && pass "R7: one notch of the wheel in a tab is one notch at the server (0388)" \
        || fail "R7: the wheel in the tab: $(grep "^wheel" "$W/R7/out" | cut -d' ' -f2-) (want 0388 once)"
    local held
    held=$(sheld "$m") && pass "R7: no button left down in the tab" || fail "R7: still down at the server: $held"
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    if wait_line "manager: closing with 1 tab(s) open asks first" 5; then
        sleep 0.5; alt 32
        wait_line "session 1: exited" 15
    fi
    ends 15
    never "error shown:"
    clean_log
}

# U10: the manager in the dialog's place; U10 dragged onto the group Lab, then connected
# with Lab's settings (its account: Lab's user name, which U10 hasn't, reaches the server
# as the automatic sign-in's); the Active sessions row's Disconnect; closing the manager
# brings the dialog back. Not here: the note the move shows, the size row's "inherited"
# tooltip and the search (none is logged), and 1280 x 720 (a window's desktop takes the
# window's size under sway).
case_U10() {
    source "$ROOT/tests/smoke/input.sh"
    server_debug_on || { fail "U10: the server didn't start again"; return; }
    case_dirs U10
    # Lab (an empty folder: a group) above U10, which has no account of its own; windowed,
    # so the manager stays beside it.
    mkdir -p "$W/U10/Lab"
    printf 'full address:s:%s\r\nscreen mode id:i:1\r\n' "$SAMPLE_HOST" > "$W/U10/U10.rdp"
    # The user's own file (saved-files has it, as rustytsc records a file it wrote): only
    # then does a connection with no account sign in as its group does. A file from
    # elsewhere gets an account of its own, asked when connecting (review 2026-12-20 #41).
    mkdir -p "$W/U10/config/rustytsc"
    printf '%s\t%s\n' "$(sha256sum < "$W/U10/U10.rdp" | cut -d' ' -f1)" "$(realpath "$W/U10/U10.rdp")" >> "$W/U10/config/rustytsc/saved-files"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/U10/Lab" --import="$W/U10/U10.rdp" < /dev/null > "$W/U10/import.log" 2>&1
    in_case timeout 20 "$BIN/rustytsc" --list < /dev/null > "$W/U10/list1" 2>&1
    printf 'Lab/\nU10  (%s)\n' "$SAMPLE_HOST" > "$W/U10/want1"
    diff -q "$W/U10/want1" "$W/U10/list1" > /dev/null || { fail "U10: the directory to start with: $(tr '\n' ';' < "$W/U10/list1")"; return; }
    start_app
    if ! wait_title '^rustytsc - Remote Desktop Connection$' 15; then fail "U10: no dialog"; return; fi
    sleep 1
    [ "$(app_windows | cut -d'|' -f5-)" = "rustytsc - Remote Desktop Connection" ] && pass "U10: the dialog opens, not the manager" \
        || fail "U10: windows: $(titles | tr '\n' ';')"
    alt 23                              # Connect_ions…
    if wait_title '^rustytsc - Connection Manager$' 10 && wait_gone '^rustytsc - Remote Desktop Connection$' 5; then
        pass "U10: Connections… puts the manager in the dialog's place"
    else
        fail "U10: after Connections…: $(titles | tr '\n' ';')"; return
    fi
    sleep 1
    # Lab's account: its editor (the selected row's Edit) opens on the user name.
    click 100 114
    local m sm
    m=$(bus_path lock) || { fail "U10: the manager's actions aren't on the bus"; return; }
    act "$m" edit
    wait_title '^rustytsc - Lab$' 10 || { fail "U10: Lab's editor didn't open"; return; }
    sleep 1
    type_text lab-user; sleep 0.3
    alt 31                              # _Save
    wait_gone '^rustytsc - Lab$' 10 || { fail "U10: Lab's editor didn't close on Save"; return; }
    sleep 1
    # U10 (the second row) dragged up onto Lab (the first): past GTK's threshold first.
    timeout 30 "$W/vp" 1600 1000 @100,152 s300 d272 s150 ~100,140,4,30 s400 ~100,116,8,30 s400 u272 s1000
    picture 1-dropped
    in_case timeout 20 "$BIN/rustytsc" --list < /dev/null > "$W/U10/list2" 2>&1
    printf 'Lab/\n  U10  (%s)\n' "$SAMPLE_HOST" > "$W/U10/want2"
    diff -q "$W/U10/want2" "$W/U10/list2" > /dev/null && pass "U10: dragged onto Lab, U10 is in Lab (--list)" \
        || { fail "U10: after the drag: $(tr '\n' ';' < "$W/U10/list2")"; return; }
    # Connected (the move selected it), it has Lab's account: the server is asked to sign
    # in lab-user, a name only Lab has.
    sm=$(server_mark)
    act "$m" connect-window
    wait_line "session 1: asks for credentials (an account)" 30 || { fail "U10: the session doesn't ask"; return; }
    sleep 0.5; type_text pw; key 28
    wait_line "session 1: connected" 30 || { fail "U10: the session didn't connect"; return; }
    sleep 1.5
    tail -n +"$(( sm + 1 ))" "$W/server.log" | grep -aq ' and wants to login automatically as \\lab-user$' \
        && pass "U10: it takes Lab's settings (the server is asked to sign in lab-user)" \
        || fail "U10: not Lab's account at the server: $(tail -n +"$(( sm + 1 ))" "$W/server.log" | grep -a "login automatically" | sed 's/.*\]: //' || echo none)"
    # Active sessions lists it (its Disconnect), and the tree marks it (a green dot).
    ppm 2-connected; picture 2-connected
    # Its row's Disconnect button where the list goes (above the details, right of the
    # pane's middle): a box unlike the pane's background (taken right of the heading
    # under it), with its label inside. Layout-bound; what shows the row is there is
    # the click on it below ending the session.
    local bg
    bg=$($PIX "$W/U10/2-connected.ppm" at 600 180)
    check "U10: a button where Active sessions' row goes" $PIX "$W/U10/2-connected.ppm" far 640 100 760 128 $bg 6 3000
    check "U10: with a label in it" $PIX "$W/U10/2-connected.ppm" far 650 104 750 126 $($PIX "$W/U10/2-connected.ppm" at 643 115) 60 40
    # The dot is libadwaita's success green: which one depends on the style (dark or
    # light), libadwaita's version and the desktop's theme (Ubuntu has its own).
    check "U10: the tree marks U10 connected (green)" $PIX "$W/U10/2-connected.ppm" green 298 151 304 157 40 0.9
    click 698 114                       # its Disconnect
    if wait_line "session 1: exited" 15; then
        # The app asks the session over its host socket, as closing its tab does
        # (Launcher::disconnect): it disconnects from the server and exits 0. A signal
        # comes only if it is still running 5 s later, which the app logs.
        grep -aqx "session 1: exited (status 0)" "$LOG" && ! grep -aq "^session 1: still running" "$LOG" && pass "U10: Active sessions lists it: its Disconnect ends it ($(grep -a "^session 1: exited" "$LOG"))" \
            || fail "U10: $(grep -a "^session 1: \(exited\|still running\)" "$LOG" | tr '\n' ';')"
    else
        fail "U10: Disconnect didn't end it"
    fi
    sleep 1
    ppm 3-disconnected; picture 3-disconnected
    # The manager alone again, full width. A row left in the list would span the right
    # pane at the top (from 344; "In Lab" is under 400): the band right of that is the
    # background, as below the details (1500,440 is background with or without a row).
    check "U10: and empties the list" $PIX "$W/U10/3-disconnected.ppm" near 420 96 1560 132 $($PIX "$W/U10/3-disconnected.ppm" at 1500 440) 4 0.98
    check "U10: U10 isn't marked any more" bash -c "$PIX '$W/U10/3-disconnected.ppm' green 298 151 304 157 40 0.9; [ \$? = 1 ]"
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    wait_title '^rustytsc - Remote Desktop Connection$' 10 && wait_gone '^rustytsc - Connection Manager$' 5 \
        && pass "U10: closing the manager brings the dialog back" || fail "U10: after closing the manager: $(titles | tr '\n' ';')"
    swaymsg '[title="^rustytsc - Remote Desktop Connection$"] kill' > /dev/null
    ends 15
    never "error shown:"
    clean_log
}


# U17: Ctrl+Alt+Enter from a manager's tab to full screen and back, the keys let go one
# after the other once the picture has moved, as by hand. What the server got must leave
# no key down, and no Alt pressed and let go alone (Windows opens a program's menu then).
case_U17() {
    source "$ROOT/tests/smoke/input.sh"
    server_debug_on || { fail "U17: the server didn't start again"; return; }
    case_dirs U17
    printf 'full address:s:%s\r\nusername:s:%s\r\n' "$SAMPLE_HOST" "$SAMPLE_USER" > "$W/U17/U17.rdp"
    in_case timeout 20 "$BIN/rustytsc" --import="$W/U17/U17.rdp" < /dev/null > "$W/U17/import.log" 2>&1
    grep -aq "1 connection added." "$W/U17/import.log" || { fail "U17: the import:"; cat "$W/U17/import.log"; return; }
    start_app --manager
    if ! wait_title '^rustytsc - Connection Manager$' 15; then fail "U17: no manager"; return; fi
    sleep 1
    click 100 114 2
    if ! wait_line "session 1: asks for credentials (an account)" 30; then fail "U17: the session doesn't ask"; return; fi
    sleep 0.5; type_text pw; key 28
    wait_line "session 1: connected" 30 || { fail "U17: the session didn't connect"; return; }
    sleep 1
    kb_start || { fail "U17: no keyboard"; return; }
    keep_pointer
    click 800 500 1
    kb s500
    cat > "$W/U17/check.py" <<'PY'
import sys
down, bad = [], []
for l in open(sys.argv[1]):
    kind, *f = l.split()
    if kind == "sync":
        down = []
        continue
    up, k = int(f[0], 16) & 0x8000, f[1]
    if not up:
        down.append(k)
    elif k not in down:
        bad.append(f"{k} let go without a press")
    else:
        down.remove(k)
        if k == "0038" and "001D" not in down:
            bad.append("Alt let go alone")
if down:
    bad.append("still down: " + " ".join(down))
typed = [l for l in open(sys.argv[1]) if l.split()[-1] == "0030"]
if len(typed) != 2:
    bad.append(f"b: {len(typed)} events, not 2")
print("; ".join(bad))
sys.exit(1 if bad else 0)
PY
    local m way order up n=0
    for order in "-29 m8 s60 -56 m0" "-56 m4 s60 -29 m0"; do
        for way in "moved to a full screen of its own" "back in the app"; do
            n=$((n + 1))
            m=$(server_mark)
            up=$(grep -ac "host: $way" "$LOG")
            kb +29 m4 s60 +56 m12 s60 +28 s80 -28
            for _ in $(seq 50); do [ "$(grep -ac "host: $way" "$LOG")" -gt "$up" ] && break; sleep 0.1; done
            [ "$(grep -ac "host: $way" "$LOG")" -gt "$up" ] || { fail "U17: not $way"; kb_stop; return; }
            kb s400 $order s400 +48 s50 -48 s300
            sevents "$m" key sync > "$W/U17/got$n"
            python3 "$W/U17/check.py" "$W/U17/got$n" > "$W/U17/out" \
                && pass "U17: $way, keys let go ($order): no key left, no Alt let go alone, b as typed" \
                || fail "U17: $way, keys let go ($order): $(cat "$W/U17/out"): $(tr '\n' ';' < "$W/U17/got$n")"
        done
    done
    kb_stop
    drop_pointer
    swaymsg '[title="^rustytsc - Connection Manager$"] kill' > /dev/null
    if wait_line "manager: closing with 1 tab(s) open asks first" 5; then
        sleep 0.5; alt 32
        wait_line "session 1: exited" 15
    fi
    ends 15
    never "error shown:"
    clean_log
}

for c in U13 R21 U28 U11 R15 R22 V1 V2 V3 R16 U5 U4 U24 U2 U3 U1 U9 U18 U20 FS R7 U17 U10 V4 U7; do
    run $c || continue
    echo "--- $c"
    APP= LOG=/dev/null
    "case_$c"
    settle
done

if [ "$KEEP" = --keep ]; then
    trap - EXIT
    echo "left running: WAYLAND_DISPLAY=$WAYLAND_DISPLAY, the server on $SAMPLE_HOST; logs and pictures in $W"
else
    stop
fi
kill "$WATCHDOG" 2> /dev/null
[ $FAILED = 0 ] && echo "all passed (logs and pictures in $W)" || echo "some failed (logs and pictures in $W)"
exit $FAILED
