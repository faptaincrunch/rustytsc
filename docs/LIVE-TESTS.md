# Live test suite

A repeatable full live test of everything rustytsc supports, against a real Windows host. When you ask for "a full live test", Claude builds the client and starts a runner in a Terminal tab. The runner:
1. asks once for the **host and your credentials**, if a chosen case connects (the launcher's own cases, such as the share buttons, don't), and for a **VNC server**, if a chosen case is a VNC one;
2. probes what this machine can do;
3. asks which monitors to use, if a chosen case uses them;
4. runs the catalogue's 181 cases in **116 groups**, one connection each, named after what they test: a group is a shared session's cases, or a case alone ([LIVE-TEST-GROUPS.md](LIVE-TEST-GROUPS.md) walks through them in order);
5. writes each group's `.rdp` file (`.rustytsc` for a VNC group) from scratch and connects once for the whole group.

For each case it shows what to do and what counts as a pass, checks the session log automatically where it can, and asks you to approve each case. Cases that can't work here are marked **skipped, with the reason**, without launching anything. At the end Claude reads the results and reports, then files issues for failures if you want.

Status: **built** (2026-11-30): `crates/livetest` (generator, runner, sanitiser), `tests/live/cases.toml` (the catalogue) and `tests/live/run.sh`; the session has `--credentials-fd` and `--capabilities`. The runner is Rust rather than bash (hidden password input, the credentials pipe, logging while showing, CPU sampling); `run.sh` calls it. If you enter a gateway, every case connects through it. Cases that can share a setup share one connection (`[[session]]` in the catalogue).

## Design

### Pieces
| Piece | Where | What |
|---|---|---|
| Test catalogue | `tests/live/cases.toml` (in the repo) | One entry per case: id, title, area, the `.rdp` keys to write, extra switches, environment, `expect`, what to check in order, each check with the steps that show it (`do`) and what to do once it was seen (`then`) when they aren't obvious (short lines, 100 characters at most, a unit test checks; a command to copy starts with `$ ` and may be longer), automatic log checks, and `requires` (capabilities the case needs; see below) |
| Generator | `crates/livetest` (a small Rust binary using `rdpfile`) | Writes `local/livetest/<id>.rdp` for every case from scratch: the host you typed, the monitor choice, and the case's own keys. mstsc's format (UTF-16LE, BOM, CRLF), except cases that test other encodings. Generated files stay in `local/` (ignored), because they carry your host |
| Capability probe | `rustytsc-session --capabilities` | Prints what this machine offers, one `name: yes/no (reason)` line each (see below), without connecting |
| Runner | `tests/live/run.sh [--only IDS] [--area AREA] [--resume] [--force IDS]` | Interactive, in a Terminal tab: host and credentials, probe, monitor choice, generation, then each case in turn. `--unattended` runs only what needs no one (below) |
| Results | `local/livetest/` (full, with logs), plus a sanitised `docs/live-results/<YYYY-MM-DD_HHMMSS>.md` / `.json` that is committed | Per case: pass, fail or skipped (with the reason), automatic checks, your note, duration; see "Results" below |

### Host and credentials: typed once, never seen by Claude
- **The runner asks** in the Terminal tab:
  - the remote computer (`host` or `host:port`), unless every chosen case runs on the test server (below);
  - optionally an RD Gateway;
  - `DOMAIN\user` and the password (`read -s`).

  It keeps the answers in shell variables for the run only. Nothing is written to disk or to the log, except the host in the generated files under `local/`.
- **How each session gets them:** a new test-only switch, `--credentials-fd=3`. When it's set, the session's first authentication request reads `DOMAIN\user` and the password from that file descriptor instead of `/dev/tty`. A sign-in the remote computer refuses is asked for again before the next session (since 2026-12-25), and isn't the case's failure if saved credentials then signed in. Later requests, such as a wrong password, fall back to the normal terminal prompt. A session that signs in again by itself (after a reconnect) does it with what the keyring holds for it since the first sign-in.
- **How the runner passes them:** it feeds the descriptor through a pipe from a shell builtin (`3< <(printf '%s\n%s\n' "$user" "$pass")`), so they never appear in a command line, the environment or a temporary file.
- **Claude only starts the runner** and reads the results file. The credentials travel only inside the runner's shell and the session process, which the existing credential handling then zeroizes.
- **Certificate:** the first case asks the usual certificate question. Answer `a` (always) once and later cases connect without asking.

### The test server: no host or account for what only our side decides
Cases marked `test_server = true` (a session's setup, or a lone case) connect to FreeRDP's Sample server instead of the remote computer: 55 of the 178 (and V1, V26 and V27, VNC cases, to an Xvnc: see "VNC servers" below), listed as *On the test server* in [LIVE-TEST-GROUPS.md](LIVE-TEST-GROUPS.md) and marked "(test server)" in the results. A run of only those asks for no host or account.
- **What it is:** `vendor/FreeRDP/server/Sample`, built once into `~/.cache/rustytsc/test-server` (`scripts/test-server.sh --build-only`, which the runner calls at each start: one built from another FreeRDP than the checkout's is refused, with how to build it again). It takes any account, so what runs is a copy built beside it that listens on 127.0.0.1 only (the Sample itself listens on every interface); FreeRDP's sources are not changed. The runner starts it on 127.0.0.1:33890 with a certificate made for the run, and stops it at the end (it also dies with the runner). Its output goes to `local/livetest/test-server.log`.
- **What it offers:** TLS without NLA, so any account signs in (the runner uses `rustytsc-test`); RemoteFX or NSCodec drawing, not the graphics pipeline; sound and the microphone. No clipboard, drives, printers, USB, RemoteApp or Display Control: the client still loads what it shares, but nothing is registered. It does ask for UDP (the multitransport request), which the client then tries. Its desktop is a grey background with an icon that follows the pointer.
- **Which cases go there:** those whose every check means the same against it: file parsing and trust, consent, credentials and the keyring, options, the window and full screen, the launcher's dialogs. Not those about remote content (video, Notepad, the security screen) or a channel it lacks. A check that would pass for nothing there keeps its case on the remote computer, or is worded for what the client does alone: no drive is *registered* there (the Sample server never asks for devices), but the client still *loads* the drives and printers it shares (`Loading device service drive`), which A9 and A10 check.
- **Its certificate:** accepted ahead, so no question: `--cert-fingerprint` for a session the runner starts, and for the launcher's cases a copy in FreeRDP's store in the launcher's own config folder (`freerdp/server/127.0.0.1_33890.pem`), which its sessions and imported entries find. `certificate_question = true` leaves it out where a case is about the question (A5, U1).
- **Terminal answers:** `answers = [["Password:", "test-server"], …]` (part of a question's text, then the reply). The runner gives the session a terminal of its own, types each reply when its question shows (in whatever order they come, each once) and writes what the terminal showed to the log as `tty:` lines, so checks can read the questions. With an account that is no secret this makes the consent and credentials cases automatic (A3, A5, A18, A19, A25, A27, A33, A35). Only for the test server, never with your own account.
- **Its port:** `RUSTYTSC_LIVE_PORT=N` moves it off 33890, so two live runs can go on side by side (the smoke scripts have ports of their own, 33891 and up: `scripts/smoke.sh --check`) (a value that isn't a port stops the run: it never falls back to 33890); `{host}` in a test-server case's `require_log` or `forbid_log` is its address.
- **Settings of a case's own:** `config = "NAME"` gives the case's session (or launcher) the settings folder `local/livetest/config/NAME` as `XDG_CONFIG_HOME`, emptied at the start of each run (not of a resumed one: the cases done aren't run again) and shared by the cases naming it. What a case remembers there (a consent answer kept with "don't ask again", A33) reaches the cases after it that name the same folder (A34, A35) and no other, and never your own `~/.config/rustytsc/consent`, even in a live run outside the headless environment.

### VNC servers: asked for apart
Cases with `protocol = "vnc"` (a session's setup, or a lone case) connect to a VNC server, not to the remote computer: V1 to V33.
- **The runner asks** for it when a chosen case needs one, after the remote computer: its address (`host` or `host:port`; Enter for none, and its cases are skipped), what it is, a user name (Enter where the server asks for a password alone) and a password (Enter for none). They reach the session as the remote computer's do, through `--credentials-fd`.
- **What it is** keeps a case to the servers it is about. The runner lists the kinds: `apple` (macOS Screen Sharing), `realvnc`, `tightvnc`, `ultravnc`, `gnome` (GNOME Remote Desktop), `qemu` (QEMU's display, or a Proxmox console, which is QEMU's), `wayvnc` (or another server built on neatvnc), `tigervnc`; Enter for another. A case with `requires = ["vnc-apple"]` is skipped on any other, with the reason; a case that requires none runs on every VNC server.
- **Its file** is `local/livetest/<id>.rustytsc`: the address, `rustytsc protocol:s:vnc` and the case's own keys, as the app saves a VNC connection. No gateway line, and no signed file: those are RDP's.
- **A wrong password** (`credentials = "wrong-first"`) has its wrong part first: VNC's own sign-in reads a password's first eight characters.
- **In the results** the server's name and addresses are `<vnc-server>`, the user name `<vnc-user>`; a result holding the password is refused, as for the remote computer's.
- **Its test server:** a VNC case with `test_server = true` (V1) connects to an Xvnc the runner starts on 127.0.0.1:5975 (TigerVNC's, display `:75`; `RUSTYTSC_LIVE_VNC_PORT=N` moves it, to 5901 through 5999), with a password that is no secret (`xvnctest`) and an empty desktop. It isn't ours to build: where TigerVNC isn't installed the case is skipped, except with `SMOKE_REQUIRE_XVNC` set (CI's runner), where the run fails instead. It is there so the runner's own VNC path (the file, the credentials, the sign-in line, the end) is checked on every push; what the session does with a VNC server is `scripts/vnc-smoke.sh`'s to check.

### Unattended: the cases that need no one, as a smoke test
`scripts/live-smoke.sh` runs `livetest run --unattended` in `tests/smoke/headless-env.sh`, a desktop of its own: a private D-Bus bus, throwaway XDG folders (so remembered consent, saved certificates and credentials are the run's own), an unlocked throwaway keyring, PipeWire with a null sink and a virtual microphone where it's installed, and a headless sway. CI runs it in the `smoke` job, with the other smoke scripts ([SMOKE-PLAN.md](SMOKE-PLAN.md)).
- **Which cases:** the automatic ones that need no remote computer and no VNC server (a test server, or no connection) and no hands. `attended = true` marks an automatic case that still needs a click or a typed password (U2, U4, U5, A29); it is left out, with the cases that run after it (U3). `livetest check` counts them.
- **What changes:** nothing is asked and nothing reads the terminal: a session the runner types no answers to gets no terminal (and no stdin), so a question the case didn't expect fails it at once; progress goes to stdout; if the test server doesn't start, the run fails rather than skipping its cases. Monitors are all of them, or `RUSTYTSC_LIVE_MONITORS=0,1`.
- **Results:** `--results-dir DIR` (default `local/livetest`), never `docs/live-results`; logs in `local/livetest/logs`. It exits 1 if a case failed. It keeps no resume state, and leaves a stopped live run's `state.json` alone.
- **The other smoke scripts:** they drive the windows with a virtual keyboard and pointer, and read the session's log, the server's log, sway's window tree and pictures. Each runs itself in `headless-env.sh` and stands in for part of the live cases below, which stay in the catalogue for what only Windows or a real desktop shows (each case's comment in `cases.toml` says which part):

| Script | Cases |
|---|---|
| `scripts/session-smoke.sh` | A13, A23's screen, B3, B4, B6, B7, C1, D4 |
| `scripts/launcher-smoke.sh` | U1, U2, U3, U4, U5, U7, U9, U10, U11 (and U8's link), U13, U18, U20, U24, U28 (but the drag), R7, R15, R16, R21 (a tooltip closing under the pointer) |
| `scripts/tabs-smoke.sh`, `scripts/prefs-smoke.sh` | the manager's tabs (R17); the app's preferences: U24's start mode, files in a tab and the notification area (R18) |
| `scripts/shortcut-smoke.sh` | U19, E4, E5 |
| `scripts/input-smoke.sh` | E1, E2, E3, E6 (in a window, and in the app: U14), G6 (in part), B5, R5 |
| `scripts/outputs-smoke.sh` | B9, C2, C3, C4, C5, U16, U29 (which monitor is primary, and where they are, asked for), R6 |
| `scripts/rt-server-smoke.sh` | A2, A6, A7, A8, A14 |
| `scripts/clip-smoke.sh` | F1, F2, F3, F4, F5, F6, A11, U17 (in part); review findings 32 (R3) and 5, 8 (R4); with `CLIP_FLATPAK=1`, F6 and R4 on the installed Flatpak |
| `scripts/sound-smoke.sh` | G1, G3, G5, G4 (CI), R9 (CI: review findings 12 and 30); V31 against our own RFB test server, playing a tone as QEMU's display sends sound |
| `scripts/display-smoke.sh` | B2, C6, D7, E7, U14 and U15 (resize and pointer; the picture shared on the GPU, and falling back to copies) |
| `scripts/gfx-smoke.sh` | A1, D1, D3, D6, D12 and H4 (the graphics pipeline on our own test server: EGL, drawing compared with the server's picture, software H.264, frame pacing, a graphics message that can't be followed, the system build) |
| `scripts/classic-smoke.sh` | D9 (classic drawing at 32, 24 and 16 bpp, resizes, the planar fix), R8 (a hidden tab with video: the switch back, memory, the app answering) |
| `scripts/devices-smoke.sh` | I1, I2, L4, L5 (with a stand-in for the desktop's portal), and the server's half of A9 and A10 |
| `scripts/reconnect-smoke.sh` | A24 (sound, the clipboard both ways and the home drive, before the cut and on the connection that comes back) |
| `scripts/consent-smoke.sh` | U25 (R19: an .rtd from someone else, from the command line), A29 (on rt-server without NLA: saved only once the server says the user is signed in; the keyring unlocked through its prompt) |
| `scripts/vnc-smoke.sh`, `scripts/rfb-servers.sh` | V2 to V13 against TigerVNC's Xvnc (and x11vnc, for the crate): each way to sign in that Xvnc has, a wrong password, the picture by pixel, keys by what they type and by scancode, the clipboard, sizes, the pointer's shapes, view only, monitors, a server that goes away |
| `scripts/flatpak-smoke.sh` | R13, in CI's flatpak job: the bundle's notification-area icon registered by its unique bus name, which the Flatpak's bus proxy allows (locally: the debug build behind the same proxy rules) |

R3 to R9, R13 and R15 to R18 aren't cases of the catalogue: they check fixes from the code review of 2026-12-19 ([SMOKE-PLAN.md](SMOKE-PLAN.md) lists them). Nor is R21, the crash U24 and U29 met live on 2026-12-21. Two more are cases now: R19 (an `.rtd` from someone else comes in restricted, review finding 7) is U25, and R20 (a remembered consent answer holds only for the same KDC proxy, finding 11) is A33 to A35, which the unattended run covers whole.

- **Our own test server:** `tests/testserver/rt-server.c` (rt-server), for what the Sample can't do: it checks the password with NLA against a SAM file, can offer restricted admin and Remote Credential Guard, and logs a session off, disconnects it or ends it with an error on command. Its channel modules (`tests/testserver/rt-*.c`), each driven by its own smoke script:
  - **the clipboard** (`rt-clip.c`): logs every format list and piece of data the client sends, offers text, 1 MB of text, text past the 64 MiB limit, a picture as CF_DIB, CF_DIBV5 and PNG, HTML, RTF, files and huge files on command, and reads the client's files;
  - **sound** (`rt-sound.c`): plays 20 ms PCM blocks on command, all zeros unless `--sound-tone` allows a 440 Hz tone (only with the run's own PipeWire), and logs the client's confirms: their delay, and the blocks confirmed with none (dropped by the client, or no player); `tests/smoke/tone.py` finds the tone in a recording;
  - **the display** (`rt-display.c`): follows the client's monitor layouts (Display Control, its capabilities sent only once the client opened the channel) with a desktop resize, sends pointer shapes on command on the main channel and the mouse cursor channel, and with `--display-grid` draws known pixels that `tests/smoke/grid.py` checks 1:1;
  - **devices** (`rt-devices.c`): logs each device the client announces (rdpdr) and writes, reads and lists files on a drive on command; with `--location` it also opens the location channel and logs the positions it brings (`--location-no-ready` withholds Server Ready).

  `scripts/test-server.sh --build-rt-server` builds it in seconds once the test server's FreeRDP tree is built (the first time, minutes), against the test server's libraries and the FreeRDP headers of the same revision; `tests/smoke/rt-server.sh` starts it for `rt-server-smoke.sh`.

### Capabilities and skips
Before any case runs, the runner calls `rustytsc-session --capabilities` and checks the local build. Each capability is yes or no with a reason:

| Capability | Decided by | No on WSLg because |
|---|---|---|
| `gpu` | EGL context can be created (the same probe the session uses) | (yes on WSLg) |
| `decode-cuda`, `decode-vaapi` | `media::H264Decoder::open` for that backend | VA-API: the D3D12 VA driver fails to initialise |
| `shortcut-inhibit` | the compositor offers `zwp_keyboard_shortcuts_inhibit_manager_v1` | not offered |
| `pointer-lock` | the compositor offers pointer constraints and relative pointer, **and** isn't WSLg | WSLg accepts locks but never applies them |
| `fractional-scale` | `wp_fractional_scale_manager_v1`, and an output with a non-integer scale | WSLg outputs are integer-scaled |
| `multi-monitor` | two or more monitors chosen (see below) | (depends on your choice) |
| `system-freerdp` | `pkg-config freerdp3` finds FreeRDP 3 and the `--features system` build succeeds | (only if not installed) |
| `bare-metal` | not WSL (no `/dev/dxg`) | WSL |
| `toplevel-icon` | the compositor offers `xdg_toplevel_icon_manager_v1` (window icons from pixels) | not offered |
| `gnome` | the desktop is GNOME or built on its shell (`XDG_CURRENT_DESKTOP`) | another desktop: RemoteApp windows are held at the remote window's size there |
| `desktop-entry` | rustytsc's desktop entry is installed where the compositor reads it, and its program is there (`scripts/install-desktop.sh`, with `--user` on a desktop other than WSLg; without it GNOME asks about shortcuts for every window) | (until installed with sudo; WSLg reads only `/usr/share` and `/usr/local/share`) |
| `launcher` | the `rustytsc` launcher is built next to the debug session (`scripts/cargo.sh build -p rustytsc`) | (until built) |
| `printers` | `lpstat -e` lists at least one CUPS queue (the runner counts them; names stay out of the results) | (until CUPS and a printer are installed) |
| `camera` | a `/dev/video*` device | (until a camera is attached: `usbipd attach --wsl`) |
| `usb-device` | a USB device in `/sys/bus/usb/devices` that isn't a hub, keyboard, mouse, storage or smart card (on the device or any interface); the first one fills `{usb_device}` as `vid:pid` | (until a device is attached: `usbipd attach --wsl`) |

A case whose `requires` aren't met is recorded as **skipped** with the probe's reason, for example "skipped: needs pointer-lock (WSLg accepts locks but never applies them)". Nothing is launched and no verdict is asked. `run.sh --force <id>` runs it anyway. A `requires` that no capability is named, or an id in `--only` or `--force` that no case has, stops the run before its first case: it is a typing mistake, and the case would never run.

### Monitors
After the probe, the runner runs `rustytsc-session /l` and shows the list (id, size, position, scale, primary). It then asks which ids to use for the multi-monitor cases (for example `0,1`; Enter means all).
- **Two or more chosen:** they go into `selectedmonitors` for the C cases, and C3 uses a subset of them.
- **One chosen, or only one monitor exists:** every multi-monitor case is skipped with "skipped: one monitor selected".

### Results: committed without host or credentials
- **Working copy:** during a run, the full results and the session logs stay in `local/livetest/`. They contain your host, so they are never committed.
- **Committed copy:** at the end, the runner writes a sanitised copy to `docs/live-results/<YYYY-MM-DD_HHMMSS>.md` and `.json`, labelled with the date and time only. It contains:
  - each case's id, title, verdict, skip reason, automatic-check results, duration and your note;
  - the probe's capabilities;
  - the monitor layout (sizes and positions only);
  - the client's commit hash and build type.

  The sanitiser removes the host, port, gateway, domain and username (and the host's and the gateway's DNS names, short names and IP addresses, and a `user@realm` account's short domain, `CORP` of `corp.example`) from every field that can hold them, including your notes and any log excerpt. The IP addresses are those the names have at the start of the run and at its end; any other computer's address goes too, written `<address>`. A shared USB device's id goes as well. It also removes this machine's own names, which log lines and skip reasons carry: your home folder (written `~`), your login name and the machine's host name. It fails the write rather than commit something it can't clean, and it never writes results that hold the password (typed into a note, say): it stops instead, and the full results stay in `local/livetest/`. Unit tests feed it text seeded with those values.
- Claude commits and pushes the sanitised files after each full run.

### Groups
A `[[session]]` in the catalogue holds one setup (keys, switches, environment, credentials, build) and lists its cases in run order; those cases name no setup of their own. Every other case is a group of one, named by its `group` (for example `wrong-password`). The runner runs a group where its first case appears in the file. The sixteen shared sessions (*test server*: on the test server):

| Session | Setup | Cases |
|---|---|---|
| `windowed-desktop` | 1600×900 window, `--allow=clipboard,drives,microphone`, printer and drives `*;C:\;/tmp;/no/such/folder` asked for, odd lines, clipboard debug log | A1, H5, B2, B7, B9, D1, E1–E3, E6, E7, F1, F2, F4–F6, I1, I2, G1, D2, D6, D7, G6, G5, A14 |
| `test-server-window` | *test server*; as `windowed-desktop`, without the clipboard log | B8, B10, H2, G8, A10 |
| `fixed-size-utf8-file` | *test server*; UTF-8 file, its address unreachable and `/v:` the host, fixed 1280×720 with smart sizing | A4, H1, B1 |
| `untrusted-file` | every redirection asked for, none allowed, audio off | F3 |
| `untrusted-audio` | *test server*; the same | G7, G2, A9 |
| `fullscreen-with-bar` | *test server*; bar unpinned, keyboardhook 2 | B4, B5, A13 |
| `fullscreen-no-bar` | *test server*; fullscreen, no bar, keyboardhook 0 | E4, B6 |
| `multi-monitor` | the chosen monitors | C2, C5, C6 |
| `software-decoding` | software decoding, `--audio-latency=400`, printers allowed, `--stats` | D3, J1, G3 |
| `cpu-drawing` | shm renderer, FreeRDP's audio backend, `--tcp-only` | D4, G4 |
| `auto-reconnect` | clipboard and drives allowed, `--test-drop=tcp:45` | A15, A24 |
| `remember-credentials` | `/prompt`, the file names `someone-else`; you type the account and `y` to remember it (not the test server: credentials are saved only after NLA or the server's logon notice, and the Sample has neither) | A3, A25 |
| `public-computer` | *test server*; `/public`; the runner says `y` to the certificate question and types an account | A5, A27 |
| `remoteapp-notepad` | `--app=notepad` (terminal: a RemoteApp session has no test panel) | K10, K11, K2–K8, K12, K14, K15, K1 |
| `cameras-usb-location` | `camerastoredirect:s:*`, `usbdevicestoredirect:s:*`, `--allow=cameras,usb`, `--location=48.8584,2.2945,35` | L1, L4 |
| `classic-drawing` | the graphics pipeline off | D9 |

A case joins a session only if its checks hold in that setup, and only with cases that start the session as it does (`launcher`, `shared_instance`, `consent`, `before`: `livetest check` says so). `kill = "app"` or `"session"` has the runner kill that part (SIGKILL) once the app says the session connected, then check that the other one still runs when the case's lines have come (P6: the app and its sessions survive each other); after a killed app it ends the session left behind itself. A case that needs what an earlier one left (A26, A27 and A29 sign in with the credentials A25 saved) names it in `after`; picked without it, the runner adds it and says so. If it fails or is skipped, the cases after it are skipped, saying why (A35 would pass for nothing after an A33 that kept no answer); `--force` runs them all the same. A launcher case that gives a directory option (`--manager`, `--connect=`, `--import=`, `--list`, `--directory-password`) sets `no_connect = true`, as the launcher takes no file with one: `livetest check` says so. When a log check depends on the setup, it is worded for the shared one (I1 and I2 share one drive line).

**Automatic cases** (`auto = true`, 61 of the 182; 37 of them run unattended) are those the log decides alone: a sign-in, a log line, a backend that must or mustn't load, a skipped drive. The runner asks no verdict for them. It waits until the session signs in (its own `signed in to the remote computer` line, which shows whatever FreeRDP's log levels are) and the case's required lines appear, or the session ends, or 2 minutes pass, then judges from the checks. When the case is the group's last, it closes the session itself. They aren't in the group guide.

**Quiet console:** the session's output goes only to the log. The certificate question, its details, and the sign-in prompts write to the terminal directly, so they still show. When a session ends unexpectedly, the runner prints how it ended (exit code or signal) and its last non-INFO log lines.

**Test panel:** a case that needs you shows in the session window itself, so fullscreen and multi-monitor cases can be followed without the terminal. The runner passes `--test-fd=4,5` and talks to the session over those two pipes (messages in `crates/panelproto`). The session (`app/testpanel.rs`) shows a panel at the top right of its main window with:
- the case's checks in order: each one's steps (–) when they aren't obvious, then what to see (→), then what to close or put back, if anything; and a **Done** button (D5: **Sample CPU**);
- then the automatic checks and **Pass / Fail / Skip / Retry**.

Ctrl+Alt+Shift+F11 moves it to the bottom right or hides it. After the verdict on a group's last case, the runner asks the session to disconnect, so its exit status is still checked. The terminal keeps working alongside: Enter for Done, `p`/`f`/`s`/`r` for the verdict, then a note. `terminal = true` keeps a case out of the panel: A13, A14 and B6 (they test how the session closes), C1 (no window) and the RemoteApp cases K1 to K13 (no main window).

### Each group, as the runner runs it
1. **Check `requires`** for each case against the probe; skip with the reason if one is missing. If every case is skipped, nothing connects.
2. **Launch once:** `rustytsc-session local/livetest/<id>.rdp <switches>`, with the group's environment and the credentials pipe, output captured to `local/livetest/logs/session-<group>.log` (a case alone: `<id>.log`). If the session can't start (its file can't be written, a launcher case's `before` command fails, the program doesn't run), the case fails with the reason as its check "the session started", and the run goes on: the next case connects anew, and `--resume` doesn't stop at that case again.
3. **Each case in turn:** the runner shows its title, what you'll do and the pass criteria. You test, then:
   - **not the last case:** press Enter in the runner, with the session still open;
   - **the last case:** close the session (the bar's close button, the window's close, or Ctrl+C in the tab), or let it end itself (a server disconnect, an expected failure).
4. **Automatic checks:**
   - required and forbidden lines, against the whole log so far, e.g. `graphics: GPU pipeline`, no `Loaded pulse backend for rdpsnd`;
   - `panicked` and `ERROR` outside an allow-list, in the case's own part of the log (also saved as `logs/<id>.log`);
   - the exit status, for the group's last case; any earlier case fails "session still open" if the session ended during it.
5. **Your verdict:** `[p]ass / [f]ail / [s]kip (with a reason) / [r]etry`, plus a one-line note. A failed automatic check doesn't decide the case: the runner shows which check failed and the matching log lines first, then still asks you.
6. **Results** are written per case (with its `session`), then the next case starts. If the session ended before the group's last case, the runner connects again for the rest. `r` (retry) repeats the case in the same session, or reconnects.

You can stop and resume (`run.sh --resume`), or run chosen cases again (`run.sh --only A1,D2`). Host and credentials are asked again on each run, since they are never stored. A run started without `--resume` after one that was stopped asks whether to keep that run's verdicts in its report; the cases it runs again get new ones.

## Test catalogue

"Auto" lists log checks. The runner passes `--connect-untrusted` to every session except the consent cases (A18, A19, A31, A33 to A35, U2 to U4), so the others connect their file without the question (still restricted). Every case also requires: no panic, no `ERROR` outside its allow-list, and a clean exit. "Requires" lists capabilities beyond a working connection; a missing one makes the case skipped.

### A. Connection and sign-in
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| A1 basic | host only, windowed `/w:1600 /h:900` | Answer `a` at the certificate prompt | Desktop shows, title is "host - Remote Desktop Connection", no bar (windowed) | `rendering with EGL/GLES`, `graphics: GPU pipeline` | gpu |
| A2 wrong password | runner sends a wrong password first | Type the right one at the retry prompt | A second prompt appears, then the session connects; three bad tries end with a clear message | `logon` error line, then connect | |
| A3 `/prompt` | session `remember-credentials` | Type the account, and `y` to remember it | It asks even though the file has a username | `Username for the remote computer [someone-else]`, `Password:`, `signed in` (auto) | |
| A4 `/v:` override | session `fixed-size-utf8-file`: the file's address unreachable, `/v:<host>` | | Connects to the `/v:` host | `connecting to <host>` | |
| A5 `/public` | session `public-computer` (test server) | | No "always" option; nothing is saved to the known-hosts store | `Connect anyway? [y]es, [N]o:`, never `[a]lways` (auto) | |
| A6 `/admin` | `/admin` | | Connects to the console session, or the server refuses clearly | | |
| A7 `/restrictedAdmin` | `/restrictedAdmin` | | Connects, or fails with the server's reason (host policy); no crash | | |
| A8 `/remoteGuard` | `/remoteGuard` | | Connects, or fails with the server's reason (host policy); no crash | | |
| A9 untrusted file: redirections off | session `untrusted-audio` (test server): every redirection asked for, none allowed | | The trust summary lists them and says they're off; no drive service loads | `Requests access to:`, `redirections from this file are off`; never `Loading device service drive` (auto) | |
| A10 `--allow` keeps only what it names | session `test-server-window` (test server): `--allow=clipboard,drives,microphone`, a printer asked for | | The drives load; no printer does | `allowed from this file`, `Loading device service drive`; never `Loading device service printer` (auto) | |
| A11 `--trust-file` | `redirectclipboard:i:1`, `--trust-file` | Copy text both ways | The clipboard works without `--allow`; no "redirections are off" message | never `redirections from this file are off` | |
| A12 RD Gateway | the gateway you entered | | Connects through the gateway | `signed in to the remote computer` (auto) | gateway |
| A13 disconnect | | Close with the bar's × | Exits at once with status 0, no error | exit 0 | |
| A14 server ends session | | Sign out on the remote (Start → Sign out) | Exits, saying the remote session was logged off | `The remote session was logged off.` | |
| A15 auto-reconnect | session `auto-reconnect`: `--test-drop=tcp:45` (shuts the TCP socket 45 s in; honoured only under the runner) | Type in Notepad, wait | "Reconnecting… Attempt 1 of 20" over the desktop, then the session is back with no prompt, Notepad intact | `test: cut 1 TCP socket`, `reconnecting: attempt 1 of 20`, `reconnected` | |
| A16 reconnect after UDP breaks | `--test-drop=udp:20` | | The UDP tunnel's socket is cut; the session comes back | `tunnel ready`, `test: cut 1 UDP socket`, `reconnected` (auto) | UDP to the host |
| A17 reconnect off | `autoreconnection enabled:i:0`, `--test-drop=tcp:15` | | The session ends with an error, no retry | `Connection failed`; never `reconnecting:`; exit ≠ 0 (auto) | |
| A18 consent: no | `drivestoredirect:s:*`, no `--connect-untrusted` (test server; the runner answers Enter, then `n`) | | Doesn't connect; says the file wasn't accepted | `not connecting: the file wasn't accepted`; never `signed in`; exit ≠ 0 (auto) | |
| A19 consent: allow one | clipboard and drives asked for, no `--connect-untrusted` (test server; the runner answers `1`, `y`, then no at "Don't ask again") | | Connects with the clipboard only | `allowed from this file: [Clipboard]`, `signed in` (auto) | |
| A20 `--check` | `redirectclipboard:i:1`, `drivestoredirect:s:*`; `--check --allow=clipboard --set=audiomode:i:2` | | Prints the summary and exits without connecting | `Requests access to: Clipboard`, `Untrusted: allowed with --allow: Clipboard.`, `Set: audiomode:i:2`, no `signed in` (auto) |
| A21 `--set` | `--set="autoreconnection enabled:i:0"`, `--test-drop=tcp:15` | | As A17: the session ends with an error, no retry | `Connection failed`, no `reconnecting: attempt`, exit nonzero (auto) |
| A22 `--version` | no connection | | Prints both versions | `rustytsc-session `, ` (FreeRDP 3.` (auto) |
| A23 `--title`, `--stats` | `--title="rustytsc live test" --stats --debug=stats` (test server) | Nothing (automatic; session-smoke checks the screen) | The title reads "rustytsc live test"; the overlay is already open | `stats: Renderer` |
| A24 channels after a reconnect | session `auto-reconnect`, after A15 | Play sound before the cut; afterwards listen (reload the page if silent), copy both ways, open This PC | Sound plays again; clipboard both ways; the home drive is listed | `test: cut 1 TCP socket`, `reconnected` |
| A25 remember credentials | session `remember-credentials` (unattended in part: consent-smoke's A29, on rt-server) | Give the keyring a password if it asks (only the first time) | Connects; the credentials are saved | `signed in`, `keyring: saved the credentials for the remote computer` (auto) |
| A26 saved credentials | the runner sends none | Nothing (after A25) | Connects without asking | `with the saved credentials`, `signed in` (auto) |
| A27 `/public` | session `public-computer`, after A5 (test server; after a save: consent-smoke) | | Asks for an account; doesn't offer to remember | `keyring: not used (/public)`, `signed in`; never `with the saved credentials` or `keyring: saved` (auto) |
| A29 locked keyring | after A25 (added if left out); the runner sends none; lock the keyring first (`busctl --user call org.freedesktop.secrets /org/freedesktop/secrets org.freedesktop.Secret.Service Lock ao 1 /org/freedesktop/secrets/aliases/default`; WSL locks it whenever Linux restarts) | Give the keyring its password when it asks (after A25) | The keyring asks to be unlocked, then it connects with the saved credentials, without asking for them | `with the saved credentials`, `signed in` (auto) |
| A28 `--forget` | `--forget` with the file | | Says the saved credentials were removed | `Removed the saved credentials for the remote computer` (auto) |
| A30 auto-reconnect (test server) | `--test-drop=tcp:10` | | The session comes back by itself, with no prompt | `test: cut 1 TCP socket`, `reconnecting: attempt 1 of 20`, `reconnected` (auto) | |
| A31 consent names the alternate address | `full address:s:intranet.invalid`, `alternate full address` the test server, a drive asked for, no `--connect-untrusted` (the runner answers none, then `n`) | | The question names the alternate address as the computer, the full address as not used | `Remote computer: 127.0.0.1:33890 (the file's alternate address)`, `Full address, not used: intranet.invalid`, `Connect to 127.0.0.1?`; never `signed in`; exit ≠ 0 (auto) | |
| A32 `--check` names the alternate address | as A31, `--check` | | The summary names the alternate address, the full address as not used | the same two lines; never `signed in` (auto) | |
| A33 consent: don't ask again | clipboard and drives asked for, no `--connect-untrusted`, a settings folder of its own (`config = "consent-kdc"`, test server; the runner answers `1`, `y`, then `y` at "Don't ask again") | | Connects with the clipboard only, the answer kept | `allowed from this file: [Clipboard]`, `consent: won't ask again for 127.0.0.1:…`, `signed in`; never `consent: not asking` (auto) | |
| A34 consent remembered | as A33, after it, the same folder | | Connects without the question, the clipboard allowed | `consent: not asking: you said not to ask again for 127.0.0.1:…`, `allowed from this file: [Clipboard]`, `signed in`; never `Allow which?` or `drives: sharing` (auto) | |
| A35 consent asked again for a KDC proxy | as A33 plus `kdcproxyname:s:https://kdc.invalid/KdcProxy`, after it, the same folder (the runner answers none, then `n`) | | Asked again: the remembered answer was for no KDC proxy | `KDC proxy: https://kdc.invalid/KdcProxy`, `Allow which?`, `not connecting: the file wasn't accepted`; never `consent: not asking` or `signed in`; exit ≠ 0 (auto) | |
| A36 a wrong password through the gateway | as A12, a wrong password first | Type the account at the second prompt | The prompt says the gateway didn't accept the credentials; then it connects | `signed in to the remote computer` (auto) | gateway |

### B. Display and window
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| B1 file size | `desktopwidth:i:1280`, `desktopheight:i:720`, `screen mode id:i:1` | | Window and desktop are 1280×720 | | |
| B2 dynamic resolution | session `windowed-desktop` (dynamic resolution on, no smart sizing) | Resize, maximise, restore | The remote desktop follows the window each time (no stretching after about 0.3 s) | | |
| B3 smart sizing | a 1280×720 window, `smart sizing:i:1`, `dynamic resolution:i:0` (group `smart-sizing`) | Resize the window | The desktop scales, smooth and not blocky; the remote size doesn't change | | |
| B4 fullscreen | `screen mode id:i:2` | Ctrl+Alt+Enter twice | Fullscreen, then a window with decorations reachable, then fullscreen again; desktop never black | | |
| B5 connection bar | fullscreen, `displayconnectionbar:i:1`, `pinconnectionbar:i:0` | Wait, hover the top edge, drag the bar, use the pin, minimise, restore and close buttons | Hides after 1.5 s with a slide; reveals on hover; drags sideways; every button works; shows "user @ host" | | |
| B6 bar off | fullscreen, `displayconnectionbar:i:0` | | No bar in fullscreen | | |
| B7 overlay | | Ctrl+Alt+Shift+F12 | Every line filled (renderer, codec, decode, frames, updates, bitrate, network, desktop, window); hides again | | |
| B8 decorations | windowed | Move, resize from edges, use the title-bar buttons and menu | All work; title correct | | |
| B9 HiDPI | windowed and fullscreen on a fractional-scale output | | Sharp at 1:1, correct size, remote scale factor matches | | fractional-scale |
| B10 the application's icon | session `windowed-desktop` | Look at the taskbar and window switcher | rustytsc's icon, not a generic one (on WSLg, the penguin) | | desktop-entry |
| B11 full-screen start | test server; `screen mode id:i:2`, `dynamic resolution:i:0` | Point at the top edge; move the pointer | Full screen on the primary monitor, 1:1, no black bars | | multi-monitor |
| B12 a small desktop enlarged | an 800×600 desktop, `smart sizing:i:1`, `dynamic resolution:i:0` (group `enlarged-desktop`) | A window with text there; maximize; drag the corner slowly; make it smaller than 800×600 | Larger text with crisp edges, nothing smeared; lines of an even width at every size, no shimmer; smaller, smooth as before | | |

### C. Multi-monitor (with the monitors you chose)
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| C1 listing | the runner's `/l` step | Check the list against your screens | Ids, sizes, positions and scales match reality | `/l` exits 0 | |
| C2 multimon | `use multimon:i:1`, `selectedmonitors:s:<chosen>`, fullscreen | Drag a window across monitors, then a video on each | One fullscreen window per chosen monitor, a remote taskbar on each, the clock and tray on the primary one, seamless drag, smooth on each | `multi-monitor across N monitors` | multi-monitor |
| C3 subset | `selectedmonitors:s:<two of the chosen>` (only when three or more were chosen) | | Only those monitors are used | | 3 monitors chosen |
| C4 span | `span monitors:i:1`, `selectedmonitors:s:<chosen>` | | One remote monitor stretched over them; one taskbar | `spanning across` | multi-monitor |
| C5 windowed multimon | C2, then Ctrl+Alt+Enter, Ctrl+Alt+PgUp/PgDn | | The window shows one remote monitor; PgUp/PgDn switch, and the title says which; back to fullscreen restores all | | multi-monitor |
| C6 hotplug | C2 | Disconnect, then re-add one of the chosen monitors in your display settings | The layout follows: windows drop and come back, the remote desktop resizes | `monitors changed:` | multi-monitor |

### D. Graphics and video
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| D1 desktop codecs | windowed | Use the desktop normally: menus, text, dragging, scrolling | Correct, no garbage or stale regions (Progressive, Planar, ClearCodec, cache, copies) | `graphics: GPU pipeline` | gpu |
| D2 AVC444 video, GPU decode | windowed | Play YouTube fullscreen on the remote for 30 s | Smooth, correct colours; overlay Codec "H.264 AVC444v2" (needs the host's AVC444 policy) and Decode on the GPU | no `failed; decoding in software` | gpu, decode-cuda or decode-vaapi |
| D3 software decode | `--decoder=software` | Same video | Same picture; overlay Decode "software" | | gpu |
| D4 shm fallback | `--renderer=shm` | Desktop and video | Everything still correct (FreeRDP GDI path); overlay Renderer "shm (CPU copy)" | no `graphics: GPU pipeline` | |
| D5 performance | release build, D2 setup | Runner samples CPU for 15 s | ≤ 15% of one core here (baseline 11.5% on the dev machine); the figure is shown before your verdict | numeric | gpu |
| D6 frame pacing | D2 setup | Minimise for 5 s, restore (a tab not shown: U27) | Catches up at once; overlay Frames near 0 | | gpu |
| D7 hidden cursor | D2 setup | Stay idle until YouTube hides its UI | Cursor vanishes, no black square | | |
| D8 zero-copy | 1600×900 window, `--stats` (group `zero-copy`) | Play a YouTube video in a window and full screen; coloured small text beside it; drag Notepad over the video, scroll, maximize and restore the session | Overlay Decode "drawn from the decoder's memory"; right colours, sharp coloured text, nothing stale | `drawn from the decoder's memory`; no falling back to copies or software | gpu, gpu-decode, bare-metal |
| D9 classic drawing | 1600×900 window, `--set=rustytsc graphics pipeline:i:0` | Use the desktop; resize the window and use it again | Correct before and after the resize (classic bitmaps; the planar decoder grows with the pictures) | no `graphics: GPU pipeline`, no `decompress_planar failed` | |
| D10 decoder fallback | 1600×900 window, `--stats`, `--test-decoder-fail` (group `decoder-fallback`) | Notepad beside a YouTube video in a window; let it play a full minute; the GPU's decoder is made to fail once, some seconds in | The video goes on, with at most one stop of about 2 seconds (often nothing to see; the overlay may never say software), and the whole desktop is right, the still parts (Notepad, taskbar, wallpaper) too with nothing moved over them, and no reconnecting: Windows started the graphics pipeline anew when asked (review 2026-12-20 #74) | `H.264 GPU (`, `decoding in software`, `graphics: asking the server to start the graphics anew` | gpu, gpu-decode |
| D11 sharper colour in H.264 | 1600×900 window, `--set=rustytsc avc444:i:0`, `--set=rustytsc guided colour:i:1`, `--stats`, `--debug=frames` (group `guided-colour`) | A video in a window, with coloured captions or a logo; pause on coloured text on a coloured ground | Overlay Codec "H.264 AVC420"; the video's colours right, nothing shifted; coloured letters and thin lines keep their colour to the edge, no fringe | `with the brightness as a guide` | gpu |

### E. Input
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| E1 keyboard | windowed | Type in Notepad: letters, symbols, AltGr characters, dead keys, arrows, function keys | The server's layout produces the right characters; nothing sticks after switching focus | | |
| E2 lock keys | | Toggle Caps, Num and Scroll Lock locally, then click into the window (in a tab: U27) | Remote lock state matches | | |
| E3 mouse | | Left, right and middle click; vertical and horizontal wheel; back and forward buttons | All work in the remote (Explorer back and forward too) | | |
| E4 shortcuts local | `keyboardhook:i:0` | Alt+Tab | Goes to the local desktop | | |
| E5 shortcuts remote | `keyboardhook:i:1`, then `:2` in fullscreen | Alt+Tab, the Windows key | They reach the remote; with `:2` only in fullscreen | | shortcut-inhibit |
| E6 relative mouse | | Ctrl+Alt+M, move, click; a page that takes the mouse (mdn.github.io/dom-examples/pointer-lock), Esc; Ctrl+Alt+M | While Windows shows a pointer ours shows and clicks but can't leave the window; while the page hides it ours is locked and the ball follows the mouse; released again | `relative mouse on`, `relative mouse: locked, its motion goes as deltas` | pointer-lock |
| E7 cursor channel | windowed | Point at the desktop, text, a window edge, a link; open an app | Shapes as on Windows (arrow, I-beam, resize, hand, busy); no lag, never missing | `mouse cursor channel: open` | |

### F. Clipboard
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| F1 text both ways | `redirectclipboard:i:1`, `--allow=clipboard` | Copy local text to remote Notepad, and remote text to a local editor | Both arrive exactly (non-ASCII and emoji too) | | |
| F2 large text | F1 setup | Copy about 1 MB of text each way | Arrives or is refused cleanly at the size limit; no hang | | |
| F3 clipboard off | `redirectclipboard:i:1`, no `--allow` | Try to copy both ways | Nothing crosses | | |
| F4 images both ways | F1 setup, `--debug=clip` | Remote image to local (wl-paste -t image/png), local PNG into remote Paint | Both arrive whole, right colours and orientation | `remote Image data:`, `server pastes format 0xc0f1` | |
| F5 rich text both ways | F1 setup, `--debug=clip` | Word table to LibreOffice (RTF), local HTML into remote Word | Formatting survives (remote HTML only if the host policy allows HTML) | `remote Rtf data:`, `server pastes format 0xc0f0` | |
| F6 files both ways | F1 setup, `--debug=clip` | Remote Explorer files to a local file manager (or wl-paste uri-list + cp); a local file to the remote desktop | Both arrive whole with their names; large files stream (with no FUSE mount, as in the Flatpak, they are copied first: one notice pops up, then its progress shows in the list) | `remote Files data:`, `server pastes format 0xc0f3` | |

### G. Audio
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| G1 playback | no `audiomode` key (main) | Video with sound, overlay open | No crackle, in step with video; overlay Audio line: buffer down from 150 ms (to 40-100 ms on a steady network), 0 underruns | `Loaded rustytsc backend for rdpsnd`, `audio: `; no `Loaded pulse backend for rdpsnd` | |
| G2 audio off | `audiomode:i:2` | | No sound; no audio channel | no `Loaded ... backend for rdpsnd` | |
| G3 buffer size | `--audio-latency=400` | Video with sound, overlay open | Buffer up to 400 ms, coming down over the first minute on a steady network; no gaps | `buffer up to 400 ms` | |
| G4 FreeRDP backend | `--audio-backend=freerdp` | Play sound | Plays; overlay says not playing | `Loaded pulse backend for rdpsnd`, no `Loaded rustytsc backend for rdpsnd` | |
| G5 long playback | | 10 minutes of music, overlay open | No skips; 0 underruns; buffer down from 150 ms (to 40-100 ms on a steady network); drift within ±0.5% | `Loaded rustytsc backend for rdpsnd` | |
| G6 microphone | `audiocapturemode:i:1`, `--allow=microphone` | Speak, with Sound settings Input or Voice Recorder open | Remote Audio microphone listed, level moves | `Loaded pulse backend for audin` | |
| G7 microphone not allowed | `audiocapturemode:i:1`, no `--allow` | Sound settings Input | No Remote Audio microphone | no `Loaded pulse backend for audin` | |
| G8 audio by default | no `audiomode` key | Play sound | Plays locally (mstsc default) | `Loaded rustytsc backend for rdpsnd`; no `Loaded fake backend` | |

### I. Drives
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| I1 all drives | `drivestoredirect:s:*;C:\;/tmp;/no/such/folder`, `--allow=drives` (main) | This PC; copy a file to the home drive | Home and removable media (on WSL the /mnt drives too), never `/`; C:\ skipped; the file arrives | `drives: sharing your home folder, removable media`, `skipped C:\ (a Windows drive)` | |
| I2 folder by path | the same list | This PC: the _tmp drive | _tmp shows /tmp; the missing folder doesn't stop the connection | `removable media, /tmp;`, `/no/such/folder (no such folder)`, `_tmp (type` | |
| I3 drive names that are drives | `drivestoredirect:s:*(/tmp);/tmp(*);%(/tmp);DynamicDrives(/tmp);work(/tmp)`, `--allow=drives` (test server) | | Only `work(/tmp)` is shared: FreeRDP would share both sides of the others | `drives: sharing work(/tmp); skipped *(/tmp) (not a plain name)`, `Loading device service drive [work]`; never `[home]`, `[_tmp]`, `[*]` or `[gvfs]` (auto) | |

### J. Printers
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| J1 print | `redirectprinters:i:1`, `--allow=printers` (session `software-decoding`) | Print from remote Notepad to the redirected default printer | Local printers listed, the default marked; the page comes out locally (cups-pdf: `~/PDF`) | `registered [  printer]` | printers |

### L. Cameras, USB devices and location
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| L1 every camera | session `cameras-usb-location` | Settings, Privacy & security, Camera; then the Camera app | The local camera is listed, with a live preview (on WSL, the Camera app may stay black: USB/IP cuts frames from about 1280×720 up) | `cameras: sharing all`, `Loaded v4l HAL for ecam` | camera |
| L2 cameras stay local as USB | `camerastoredirect:s:*`, `usbdevicestoredirect:s:*`, `--allow=cameras,usb` (test server) | | USB `*` shares devices now and later, keeping input, sound, storage, hubs, smart cards, wireless adapters and cameras local | the hot-plug note naming cameras (auto) | |
| L3 one USB device by ID | `usbdevicestoredirect:s:{usb_device}` (never an input, storage, hub or smart-card device), `--allow=usb` | Device Manager on the remote | The device shows on the remote and works; back locally afterwards | `usb: sharing `; never `usb: can't open` | usb-device |
| L4 a fixed location | session `cameras-usb-location` (`--location=48.8584,2.2945,35`) | PowerShell's GeoCoordinateWatcher on the remote, or Maps | The remote reports the Eiffel Tower's position | `location: sent this computer's position` | |
| L5 where this computer is | `redirectlocation:i:1`, `--allow=location`, no `--location`; location on in this computer's privacy settings | PowerShell's GeoCoordinateWatcher on the remote | The remote reports a place near you (skip it if the host's location services are off by policy: the log's line is then the check); keep the coordinates out of the note | `location: sent this computer's position` | |

**USB devices need write access:** libusb opens `/dev/bus/usb/BBB/DDD`, which is root's by default. A udev rule gives it to your group, for example for the device `0bda:5856`, in `/etc/udev/rules.d/70-rustytsc-usb.rules`: `SUBSYSTEM=="usb", ENV{DEVTYPE}=="usb_device", ATTR{idVendor}=="0bda", ATTR{idProduct}=="5856", GROUP="plugdev", MODE="0664"`, then `sudo udevadm control --reload && sudo udevadm trigger` (or re-attach the device). The session says `usb: can't open ...` when it lacks access.

**On the host:** Windows blocks USB redirection by default: set the policy "Do not allow supported Plug and Play device redirection" (Remote Desktop Session Host, Device and Resource Redirection) to Disabled, or the server never opens the `URBDRC` channel.

**On WSL:** devices reach Linux through usbipd-win (`usbipd bind --busid X` once as administrator, then `usbipd attach --wsl --busid X`; Windows can't use the device meanwhile). Cameras need `uvcvideo` (`sudo modprobe uvcvideo` if `/dev/video0` doesn't show).

### H. Files and robustness
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| H1 UTF-8 file | A1's file written as UTF-8 without a BOM | | Same as A1 | | |
| H2 unknown keys | A1 plus unknown and odd keys, and a duplicate key | | Connects; unknown keys ignored | | |
| H3 hostile values | absurd sizes (`desktopwidth:i:99999`), negative and garbage values | | Clamped or rejected with a message; never a crash | | |
| H4 system FreeRDP | A1 with the `--features system` build | Short desktop use | Same as A1 and D1, and the log shows the system library | | system-freerdp |
| H5 reliable UDP | session `windowed-desktop`; the server offers UDP | | The reliable UDP tunnel comes up; the overlay's Transport line says TCP + reliable UDP | `transport: reliable UDP tunnel ready` | |
| H6 signed file | the case's file signed by the run's throwaway certificate | | The summary names the signer as untrusted ("Publisher: unknown (signed by rustytsc live test, ...)"); it connects | that line, `signed in to the remote computer` | |
| H7 tampered signed file | H6, then `drivestoredirect:s:*` added after signing | | "the file's signature is invalid"; it doesn't connect | that line, `drivestoredirect`; exit ≠ 0 | |
| H8 TCP only | `--tcp-only` (test server: the Sample server asks for UDP) | | Connects over TCP alone, without trying UDP | `transport: TCP only`, `signed in`; never `setting up a reliable UDP tunnel` or `tunnel ready` (auto) | |

### K. RemoteApp
| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| K2 menus show when clicked | session `remoteapp-notepad`: `--app=notepad` (terminal) | Click File, Edit and View several times each (pointer on the menu bar), Esc between; click into View > Zoom | Every menu shows at once above Notepad, with a thin grey border and no band at its bottom; the submenu stays open when clicked | | |
| K3 moving a window | session `remoteapp-notepad` (terminal) | Drag Notepad by its title bar (onto another screen too); click and type | Follows the pointer, picture whole; click and letters land where shown | | |
| K4 resizing | session `remoteapp-notepad` (terminal) | Drag each edge and the corner, bigger and smaller | Resize arrows; follows live, text rewraps; no band left after release | | |
| K5 maximize, minimize, restore | session `remoteapp-notepad` (terminal) | Maximize and restore by button and by double-click; minimize, restore from the taskbar | Each takes effect at once; maximized, it fits inside the desktop's bars; earlier size and place come back; nothing black | | |
| K6 a dialog | session `remoteapp-notepad` (terminal) | File > Save as, move it, type a name, Cancel, type | Own window above Notepad with the blue outline; typing goes to it, then back to Notepad | | |
| K7 a menu past its window's edge | session `remoteapp-notepad` (terminal) | Shrink Notepad to about 400×300, open Edit | The whole menu shows past the bottom edge; no white strip or area beside it | | |
| K8 focus to a local window and back | session `remoteapp-notepad` (terminal) | Type in a local window, click Notepad, type at once | Nothing reaches Notepad while away; its first letter shows on return | | |
| K1 last window logs off | session `remoteapp-notepad`, last (terminal) | Close Notepad with its ×, Don't save | Within about 2 s the session is logged off (by us or by the server) and the client exits; nothing else shows meanwhile | `The remote session was logged off.`; never `the server didn't log off` | |
| K9 RemoteApp at 200 % | `--app=notepad`, largest screen at 200 % (terminal) | Type; File > Recent; resize, maximize, restore; close | Sharp and local-sized; menus with one grey border, no black band; clicks on target; cursor local-sized (a little blocky on WSLg) | `The remote session was logged off.` | |
| K10 icons from the host | session `remoteapp-notepad` | | The server sends Notepad's icons | `remoteapp: the remote computer sends window icons` (auto) | |
| K11 RemoteApp window icons | session `remoteapp-notepad` (terminal) | Look at Notepad in the taskbar and window switcher | Notepad's own icon, from the host | | toplevel-icon |
| K12 two windows of the program | session `remoteapp-notepad` (terminal) | File › New window; overlap them and type in each; Ctrl held while clicking the other, then A; one on another screen; close it | Each shows its own text; Ctrl+A selects in the window clicked; menus and maximize right on the other screen; the first carries on | | |
| K13 maximized after a reconnect | `--app=notepad`, `--test-drop=tcp:60` (terminal) | Maximize Notepad within a minute; after the reconnect, type, restore, maximize; close | It ends above the taskbar before and after | `test: cut 1 TCP socket`, `reconnected` | |
| K14 menus without a flash, refused sizes | session `remoteapp-notepad` (terminal) | Open the menus several times; drag the corner to less than Notepad allows; click an edge without dragging, then maximize and restore it with its button (GNOME keeps Alt+Space for its own window menu); drag an edge slowly | No menu shows black first; Notepad comes back to its smallest size within about a second; maximize and restore fill and come back whole after the click; a slow drag still resizes | | |
| K15 GNOME's own maximize and tiling | session `remoteapp-notepad` (terminal) | Super+Up and Down; Super+Left and Right; drag it off the side, to the top edge and back; drag and click a corner | Windows takes each size GNOME gives: the picture fills the window, and Notepad's own maximize button follows | `command: 61488` (SC_MAXIMIZE), `the desktop sized it` | gnome |
| K16 a program that doesn't start | `--app=\|\|rustytsc-no-such-program` | | No window; the session ends, naming the program and the reason | `didn't start:` (auto) | |
| K17 the remote's own screens | `--app=notepad` (terminal) | Ctrl+Alt+End in Notepad, wait, Escape; then a menu and a dialog left open | A notification after about 5 s, gone with the screen; none for Notepad's own windows | `shows a screen that isn't the program's` | |

### U. The launcher and its dialogs
Every U case starts `rustytsc` (the launcher) with `--session-binary` and `--session-output=inherit`, so the session's output lands in the case's log, and with its own settings folder (`XDG_CONFIG_HOME=local/livetest/launcher-config`, emptied at the start of each run): FreeRDP's certificate store, the remembered consent answers, the recent computers, Default.rdp and the list of files rustytsc saved start empty, and your own `~/.config` is never touched. The runner's switches (`--test-fd`, `--credentials-fd`, `--connect-untrusted`) go through the launcher to the session.

| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| U1 the dialog | `rustytsc /prompt /edit <file>` (saved credentials ignored), 1600×900, the clipboard, an unknown line; you type the credentials | Show Options, look through the pages; Save As `/tmp/rustytsc-u1.rdp`; Connect; consent dialog: Connect; certificate dialog: "Don't ask me again", Yes; credentials dialog: OK | The pages show the file's settings; the dialog hides; the file from elsewhere is asked about (Save As doesn't make it rustytsc's own); both dialogs name the computer; connects; the saved file is applied as written | `asks before connecting an untrusted file`, `asks about a certificate`, `asks for credentials`, `session 1: connected`, `signed in` | launcher |
| U2 consent dialog | `rustytsc <file>`, clipboard and printers asked for, no `--connect-untrusted` | Clipboard on, "Don't ask me again", Connect | Connects with the clipboard only; the answer is kept | `asks before connecting an untrusted file`, `allowed from this file: [Clipboard]`, `consent: won't ask again`, `signed in` (auto) | launcher |
| U3 remembered | as U2, the clipboard alone asked for | | Connects without the dialog, clipboard allowed | `consent: not asking`, `allowed from this file: [Clipboard]`, `signed in`; never `asks before connecting` (auto) | launcher |
| U4 consent cancelled | drives and USB asked for | Cancel | Nothing connects; no error dialog | `asks before connecting`, `not connecting (the user declined)`; never `signed in` (auto) | launcher |
| U5 error dialog | `full address:s:unreachable.invalid` | OK in the error dialog | The dialog names the reason; rustytsc ends | `session 1: ended: Connection failed` (auto) | launcher |
| U6 every setting | `rustytsc /edit <file>`, statistics on and logged | Search `avc444`, switch it off; Show advanced settings; Monitors › Choose…, none, Apply; hover rows; make the window taller; resize by hand and toggle advanced settings; drag the compact dialog's edge; pick a drop-down value and move the dialog; Proxy HTTP, Span on; Hide and Show Options; Save As; Connect | The page list shows whole within the screen; the window shrinks back when the options close; no value cut; tooltips show; no closed list stays on screen; dependent rows grey out with their reason; search finds it with its page; advanced pages come and go; undo arrow on the changed row; the picker lists the monitors; the codec isn't AVC444 | `session 1: connected`, `signed in`, `stats: Codec`; never `H.264 AVC444` | launcher |
| U7 single instance | `rustytsc /edit <file>`, without `--new-instance` | Run `rustytsc /edit local/livetest/U7.rdp`, then `rustytsc`, from a terminal; Connect in the first dialog | Both commands end at once; the same file brings its dialog forward; a plain start opens a second dialog; it connects | `a later start handed over: the dialog for`, `session 1: connected` | launcher |
| U8 dialog look | `rustytsc /edit <file>` | Look at the title bar and the taskbar icon; ☰ › Appearance › Light, Dark, Follow the system; click the project link; Connect | Title "rustytsc - Remote Desktop Connection" with the icon; the appearance switches at once, the system one matching the desktop (Windows app mode on WSL); the link opens the project page; questions follow the appearance | `session 1: connected` | launcher |
| U9 directory | `rustytsc --import=<file>` then `rustytsc --connect=U9`, in a throwaway `XDG_DATA_HOME` | `rustytsc --list` in a terminal; `--connect=Nope` | The entry connects without the dialog; `--list` shows U9 and its computer, asking nothing; an unknown entry gives a clear error |
| U10 manager | `rustytsc --import=<file>` then a plain `rustytsc`, same throwaway `XDG_DATA_HOME` | Connections… in the dialog (it hides; back when the manager closes), new group Lab, drag U10 into it, Lab's size 1280 × 720, search, double-click, Disconnect | Inheritance shows in the editor's tooltip; the session opens 1280 × 720; Active sessions lists it and Disconnect ends it |
| U11 share | a plain `rustytsc` | Click each logo in the footer; Mastodon asks for your server; Light and Dark; Connections… | Each opens its share page with the text and link; the server is remembered; the logos follow the appearance; the manager has them too |
| U12 export | a plain `rustytsc`, throwaway `XDG_DATA_HOME` | Group Lab (1280 × 720) holding U12 with a saved password; export U12 and the whole directory; change U12's computer and Lab's size; with Lab selected, ☰ import `All.rtd` (wrong password, then right; Use Imported; Replace); right-click Lab › Import Files Here… `U12.rtd` (Keep Both); `All.rtd` again | ☰ imports at the top, Import Files Here… into the group; the wrong password refused; Lab's size difference listed, the imported one applied; U12 restored; U12 (2) kept beside; identical groups join without a question |
| U13 manager-cli | `rustytsc --manager`, throwaway `XDG_DATA_HOME` | Close the manager | Only the manager opened; closing it ends rustytsc, no connection dialog |
| U14 tabs | `rustytsc --manager`, the case's file (`screen mode id:i:1`) imported into a throwaway `XDG_DATA_HOME` | Double-click U14: it opens in a tab; mouse, keys (Notepad), wheel; resize the manager; double-click again; Connect in Own Window; ☰ › Move to Tab in that window; the tab bar's Move to its own window button; close the window; a new tab, closed with ×; the tab bar buttons: Statistics (with a video playing), each scaling, Full screen and back, Ctrl+Alt+Del; Ctrl+Alt+M, move, click, Ctrl+Alt+M; close a tab while pointing at it | The desktop fills the tab and follows resizing; input and cursor right; a second Connect brings the tab forward; Connect in Own Window moves the same session (no reconnect) to a window like the manager's and the tab closes; Move to Tab and Move to Own Window go back and forth; closing the window or tab ends the session, the manager stays |; the tab bar buttons work, each scaling as named; full screen comes back to the tab; the pointer stays after closing a tab; the statistics say the picture is shared on the GPU (copied where the driver can't) and it shows no tearing; the pointer locks and is let go
| U15 session window | `rustytsc --connect=U15`, the case's file imported into a throwaway `XDG_DATA_HOME` | Look at the title bar; mouse, keys, wheel; resize; a video or window drags; ☰ › Send Ctrl+Alt+Del (Cancel); ☰ › Statistics twice; ☰ › Full Screen, Restore on its connection bar; Ctrl+Alt+Enter both ways; ☰ › Move to Tab; another entry in the tree, then U15; the tab bar's Move to its own window; close the window, then the manager; ☰ › each scaling | The manager's title bar and ☰ menu, no strip; picture, input and resizing right and smooth; full screen is the session's own as before, and leaving it brings the same session back to the window; Move to Tab and back keep the session; the manager shows details or the tab by the selection; closing the window ends it; the ☰ scalings work and the menu marks the one chosen | |
| U16 monitors in a window | `rustytsc --connect=U16`, windowed with `use multimon` on your chosen monitors, imported into a throwaway `XDG_DATA_HOME` | Look at the title; ☰ › Next and Previous Monitor, Ctrl+Alt+PgDn and PgUp; click on another monitor; ☰ › Statistics, Ctrl+Alt+Shift+F12, ☰ › Statistics; resize; ☰ › Full Screen, Ctrl+Alt+Enter; ☰ › Move to Tab, the tab bar's Next and Previous remote monitor; Move to Own Window; close | One window showing one remote monitor, the title says which; menu and keys switch it, the pointer lands right; the statistics panel shows over the picture, its check follows, and it stays through full screen; full screen covers all monitors as before and comes back to the window; the monitor shown takes the window's or tab's size, sharp, and full screen gives the monitors their own sizes back; the tab bar's buttons switch monitors and its title says which | monitors2 |
| U17 the clipboard in a tab and a window | `rustytsc --manager` with the case's file (`screen mode id:i:1`) imported (`--allow=clipboard`) into a throwaway `XDG_DATA_HOME` | Copy locally, paste in the tab's remote Notepad; copy there, paste locally and in the manager's search field; a remote picture to a local app; the same in a window like the manager's; copy in the session's own full screen, paste locally after coming back; type after each switch | Text goes both ways in the tab and the window, the manager's own fields take the remote copy, a picture comes if tried, and full screen and back keep it working, with no Ctrl or Alt left held | |
| U18 questions over the connection's window | `rustytsc --manager` with the case's file (`screen mode id:i:1`, `prompt for credentials:i:1`) imported into a throwaway `XDG_DATA_HOME` | Connect in a tab; close it; Connect in Own Window, Cancel the question; again, sign in; close | The credentials (and certificate) questions show inside the manager for a tab and inside the session's window for a window; Cancel closes that window without an error | |
| U20 two tabs at once | test server; `rustytsc --manager` with the case's file (`screen mode id:i:1`) imported twice (U20, U20 (2)) into a throwaway `XDG_DATA_HOME` | Double-click both (any account, if asked); switch tabs, moving the pointer; close U20 | Two sessions at once, each in its own tab with its own picture; closing one leaves the other connected and drawing | |
| U21 the app dies | test server; the case's file opened with `rustytsc` (a window of the app); `kill = "app"` | | The session moves to a window of its own and stays connected | `runner: killed the app`, `host: the app went away; the session moves to a window of its own`; never `Connection failed`; the session still runs (auto) | |
| U22 a session crashes | test server; as U21; `kill = "session"` | | The app stays and shows "The connection to … ended unexpectedly." | `runner: killed session 1`, `session 1: exited (signal 9)`, `error shown: The connection to … ended unexpectedly`; the app still runs (auto) | |
| U23 closing the manager with tabs open | test server; `rustytsc --manager` with the case's file (`screen mode id:i:1`) imported twice (U23, U23 (2)) into a throwaway `XDG_DATA_HOME` | Double-click both; close the manager: Cancel; again: Move to Windows; ☰ › Move to Tab in U23's window; close the manager: Disconnect | It asks each time; Cancel keeps everything, Move to Windows keeps both sessions in windows, Disconnect ends only the tab's session | |
| U24 the app's preferences | test server; `rustytsc --manager` with the case's file imported into a throwaway `XDG_DATA_HOME` | ☰ › Preferences…; set the directory's password; ☰ › Lock Directory; Unlock…; remove the password; the dialog's title bar | The preferences show their rows (the notification area greyed where there is none); a password makes the lock possible; locked, only the password opens the directory; the dialog has minimize | |
| U25 an export from elsewhere | test server; `rustytsc --manager` with the case's file (`drivestoredirect:s:work(/tmp)`) imported, the drive allowed, into a throwaway `XDG_DATA_HOME` | Export U25 as `~/U25.rtd`; ☰ › Import Files… it (Keep Both); copy it to `~/U25-copy.rtd` and import that: Cancel Import, then Don't Allow (Keep Both); connect U25 (3) | Your own export comes back with no question, its drive kept; the copy asks "Allow what these connections ask for?" naming Drives; Cancel Import adds nothing; Don't Allow brings U25 (3) in without the drive, and it connects with none shared | `1 connection added.`, `session 1: connected` |
| U26 trust these settings | test server; `rustytsc /edit` with the case's file (`drivestoredirect:s:work(/tmp)`), a settings folder of its own (`config = "trust-settings"`) | The banner's Trust…: Cancel; ☰ › Trust These Settings…: Trust and Allow; Connect; ☰ › Save to Directory; ☰ › Save, then Open… the same file | A banner under the title says why Connect asks, with a Trust… button; the question names Drives and says saved to the directory the settings get accounts of their own; Cancel changes nothing; after Trust and Allow the banner goes, the menu item is greyed, and it connects with no question and the drive shared; in the manager its Account is asked when connecting; saved and opened again, no banner (review 2026-12-20 #23) | `session 1: connected`, `drives: sharing work(/tmp)`; never `asks before connecting an untrusted file` |
| U27 lock keys and a hidden tab | `rustytsc --manager` with the case's file (`screen mode id:i:1`) imported into a throwaway `XDG_DATA_HOME`, `RUSTYTSC_DEBUG=host,frames` | In the tab: each lock key twice, typing after each; a video, the tab hidden 10 s behind a group's details; the manager minimized 10 s | Each key turns its lock on, then off, on the remote too; shown again, the video goes on at once | `host: Locks`, `not on screen: display updates suppressed`, `on screen: display updates allowed` | launcher, gpu |
| U28 two dialogs | a plain `rustytsc`, throwaway `XDG_DATA_HOME` | A tooltip, then drag the dialog; a computer typed, Connections…; ☰ › New Connection Dialog, another computer, Connections…; close the manager | No tooltip left behind; only the first dialog comes back, as it was | | launcher |
| U29 password changed elsewhere | test server; `rustytsc --manager` with the case's file imported into a throwaway `XDG_DATA_HOME` | `rustytsc --directory-password` in another terminal; a new group in the manager; Save a Copy…; import the copy | It says the password changed and doesn't offer to keep this version; the copy opens with the keyring, no password asked | | launcher |
| U30 a cut network in a tab | `rustytsc --manager` with the case's file (`screen mode id:i:1`) imported into a throwaway `XDG_DATA_HOME` | Compare the pointer with full screen; turn the network off, then on again | The pointer is of the same size; "Reconnecting…" counts over the tab's picture and goes | `reconnecting: attempt 1 of 20`, `reconnected` | |
| U19 shortcuts in a tab and a window | `rustytsc --manager` with the case's file (`screen mode id:i:1`, `keyboardhook:i:1`) imported into a throwaway `XDG_DATA_HOME` | Alt+Tab and the Windows key with the tab focused, then with the manager's search field focused, then in a window like the manager's | They reach the remote while its desktop has focus, in the tab and the window, and stay local from the manager's own fields | shortcut-inhibit |

### S. Settings in the file (`rustytsc` keys)
The session's own options and FreeRDP settings with no `.rdp` key are `rustytsc ...` keys (docs/PLAN.md, "The app", 2.2). A file you wrote applies them all; an untrusted one loses those that could weaken security or touch local files (a proxy, protocols, TLS, Kerberos, accepted certificates, logging), while the rest (the renderer, the statistics overlay, codecs) still apply.

| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| S1 trusted file | `--trust-file`; `rustytsc renderer:s:shm`, statistics on, `rustytsc debug:s:stats` | | Draws on the CPU; the statistics are logged | `signed in`, `stats: `; never `rendering with EGL/GLES` or `EGL unavailable` (auto) | |
| S2 untrusted file | the same, plus a SOCKS proxy to 127.0.0.1:9 and TLS and NLA off | | Connects directly; the renderer applies, the debug logging doesn't | `signed in`; never `rendering with EGL/GLES`, `EGL unavailable` or `stats: ` (auto) | |

### V. VNC servers
`protocol = "vnc"` cases, for the VNC server you name (see "VNC servers: asked for apart" above). Xvnc and x11vnc are checked with nobody by `scripts/vnc-smoke.sh`, `scripts/rfb-servers.sh` and `scripts/launcher-smoke.sh`; these are for what other servers do. V2 to V7 share one connection (`vnc-desktop`: a 1280×800 window, `--allow=clipboard`, `--debug=vnc`). The cases from V17 on are one kind of server's each.

| Id | Setup | You do | Pass when | Auto | Requires |
|---|---|---|---|---|---|
| V1 the runner's own VNC case | the Xvnc the runner starts (`test_server`), 1024×768 | | It signs in with the test server's password | `vnc: reached` its address, `the server asks for a password (security type 2)`, `signed in`, `vnc: this session is not encrypted` (auto) | Xvnc installed |
| V2 sign-in and how safe | `vnc-desktop` | | The desktop shows whole; the title begins "Not encrypted" for a VNC password or Apple's sign-in, and with the address for TLS or RSA-AES | `vnc: reached`, `signed in` | |
| V3 the picture | `vnc-desktop` | Drag a window, scroll a page, play a video | No trails, sharp text, right colours, no falling behind | | |
| V4 pointer and keys | `vnc-desktop` | Click, double-click, right-click, the wheel; a line with Shift and AltGr; a dead key; Caps Lock; Ctrl+A, Ctrl+C | Each as here, in your layout | | |
| V5 text both ways | `vnc-desktop` | Copy a line each way, then one with accents and another script | As it was; other scripts too where the server has the wider clipboard, else "?" | | |
| V6 sizes | `vnc-desktop` | Drag an edge, maximize, restore; full screen and back | The desktop follows, or keeps its size and is scaled; nothing cut off | | |
| V7 pointer shapes | `vnc-desktop` | Move over text, an edge, a link | The server's shapes; one pointer only | | |
| V23 updates as they come | `vnc-desktop` | ☰ › Statistics while something moves; a video with typing and clicks; minimize ten seconds and back | A round trip in ms where the server has fences; nothing falls behind; back on screen, the desktop as it is now | | |
| V24 quality follows the connection | `vnc-desktop` | A video with ☰ › Statistics open, on a fast and on a slow connection; stop the video; read the log | The codec without JPEG on a fast link; "JPEG" and a number within seconds on a slow one, the video keeping up; better again once it stops; `vnc: picture quality` lines with their reasons | | |
| V28 back and forward | `vnc-desktop` | In a browser on the server, two pages; the mouse's "back", then "forward" | Back a page, forward again (TigerVNC before 1.15 takes neither button) | | |
| V25 the network drops | `vnc-desktop`, last | Cut the network between here and the server (Wi-Fi, the cable, the VPN); bring it back after twenty seconds | "Reconnecting to …" over the desktop within ten seconds or so; the desktop back by itself, no password asked; the mouse, the keyboard and the clipboard work again | `reconnecting: attempt 1 of 20`, `reconnected`; never `asking again` | |
| V8 wrong password | the runner sends a wrong one | | It ends without connecting, with the server's reason | `vnc: the server didn't accept the sign-in`; never `signed in`; exit nonzero (auto) | a server with a password |
| V9 password typed | `credentials = "prompt"` | A wrong password, then the right one | Asked again, then it connects | `the server didn't accept the sign-in`, `asking again`, `signed in` (auto) | a server with a password |
| V10 view only | `vnc view only:i:1`, `--allow=clipboard` | Click and type; change something on the server | Title "View only"; nothing arrives there; the picture still comes | `vnc: view only: …` | |
| V11 encryption required | `vnc security:i:1` | Close the window if one opened | Encrypted (no "Not encrypted"), or not connected: "no way to sign in that both sides accept" | never `vnc: this session is not encrypted` | |
| V12 the server ends it | | Stop the server, or disconnect this viewer there | The window closes by itself; nothing connects again | `vnc: ended: Server` | |
| V13 all monitors | full screen, `use multimon:i:1` | Click on each monitor | A screen for each monitor, or the server's own screens one a monitor, scaled; clicks land | | monitors2 |
| V14 a link in the app | `rustytsc vnc://…` (the launcher) | Switch the clipboard on, Connect, the password; copy each way | Asked first, clipboard off; the password's dialog warns; "Not encrypted" in the title | `asks before connecting an untrusted file`, `session 1: connected` | launcher |
| V15 another viewer's file | `rustytsc --manager`, no server | Import a `.vnc` file saved by RealVNC Viewer, TightVNC, UltraVNC or TigerVNC; open it in the dialog | A connection with a "VNC" label, the viewer's settings we have, no password, notes on what was left out | | launcher |
| V16 from the desktop | a plain `rustytsc`; the installed desktop entry | `xdg-open vnc://…`; save a `.rustytsc` file and double-click it | rustytsc asks and connects; the file is a rustytsc connection | `session 1: connected` | launcher, desktop-entry |
| V17 macOS Screen Sharing | 1440×900, `--allow=clipboard` | Super+A, C, V in TextEdit; é and ü | The Mac account signs in; "Not encrypted"; Super is Command; one pointer | `the server asks for a name and a password`, `signed in`, `vnc: this session is not encrypted` | vnc-apple |
| V18 RealVNC Server | `--allow=clipboard` | Accept the key | The key's size and fingerprints show; encrypted: no "Not encrypted" | `the server shows an RSA key of`, `signed in`; never `vnc: this session is not encrypted` | vnc-realvnc |
| V19 TightVNC Server | `vnc quality:i:6`, `--allow=clipboard` | A photo and a text window; Alt+Tab full screen | Sharp text, a soft but whole photo; Windows' size, scaled; shortcuts reach it | `(security type 2)`, `signed in`, `vnc: this session is not encrypted` | vnc-tightvnc |
| V20 UltraVNC Server | `--allow=clipboard` | | Its VNC password, or with MS-Logon a Windows account; "Not encrypted" | `signed in` | vnc-ultravnc |
| V21 GNOME Remote Desktop | `--allow=clipboard` | A line in an editor; Super full screen | GNOME's password signs in; with its TLS no "Not encrypted" | `signed in` | vnc-gnome |
| V22 QEMU or Proxmox console | `vnc allow none:i:1`, `--trust-file` | A line with capitals and symbols; Caps Lock; change the guest's resolution | Each key the one pressed, in the guest's layout; the picture takes the new size | `signed in` | vnc-qemu |
| V26 a silent connection is made again | the Xvnc the runner starts, `--test-drop=silent:5` (a socket on which nothing comes any more, put in the connection's place; honoured only under the runner) | | The session notices, says so, and is back by itself, signed in with the password the keyring held for it | `hear nothing more`, `vnc: nothing came from the server for 9 seconds, nor when it was asked`, `reconnecting: attempt 1 of 20`, `with the password held for this session`, `vnc: signed in again`, `reconnected`; never `attempt 2 of`, `asking for the password` (auto) | Xvnc installed |
| V27 reconnect off | the same, with `--set=autoreconnection enabled:i:0` | | The session ends with the reason, no retry | `hear nothing more`, `nothing came from the server for 9 seconds`; never `reconnecting: attempt`; exit nonzero (auto) | Xvnc installed |
| V29 a relative mouse | `vnc allow none:i:1`, `--trust-file`; a guest without a tablet | Move over the window; Ctrl+Alt+M, move and click; Ctrl+Alt+M | The guest's pointer moves as ours, not to the same place; locked, ours is gone and the guest's moves smoothly, clicks under it; released, ours is back | `signed in`, `vnc: the remote computer's mouse takes how far the pointer moved` | vnc-qemu |
| V30 H.264 | `vnc encoding:s:h264`; wayvnc with its GPU features on (`--gpu`) | ☰ › Statistics; a video for half a minute; stop it and scroll text; resize, full screen and back | "Codec" says H.264; the picture keeps up in the right colours; text whole once still; whole again after each size | `signed in`; never `couldn't be decoded` | vnc-wayvnc |
| V31 a QEMU guest's sound | `vnc allow none:i:1`, `--trust-file`; QEMU with a sound card for the guest and an audio backend for its display (`-audiodev`, `audiodev=ID` in `-vnc`) | Music or a video with sound in the guest; ☰ › Statistics; pause and play again | The guest's sound here at the right pitch and speed, no noise; "Audio" says 48.0 kHz stereo; it stops and starts with the guest's | `signed in`, `vnc: the server has sound: asked for it, at 48000 Hz in stereo` | vnc-qemu |
| V32 a QEMU machine's two screens | `vnc allow none:i:1`, `vnc heads:s:5901`, `--trust-file`; QEMU with two outputs (`-device virtio-vga,max_outputs=2`), one tablet, and a `-vnc` for each head, the second on port 5901 (`-vnc :1,head=1`); in the guest, the second screen right of the first | Move over both screens and across; click a small button on the second; drag a window across and back; type in a field on each | One window with both screens side by side; the guest's pointer under ours on both; clicks land; the window follows across, drawn whole; typing is in the window clicked | `signed in`, `vnc: 2 screens of one computer as one desktop` | vnc-qemu |
| V33 a still picture becomes exact | `vnc quality:i:2`, `--trust-file`, `--debug=vnc` | A page with photos and text, scrolled for a few seconds, then left alone; once more | JPEG's marks while it moves; within a second or two the picture clears from the top down and is as sharp as on the server | `a still picture: asked for`, `nothing on screen is as JPEG left it` | |

## Procedure for Claude ("full live test")
1. Check usage. A full run is long: 181 cases in 116 groups, more than an hour of your time (G5 alone is 10 minutes). Offer a subset (`--area`, `--only`) if the run won't fit.
2. Build:
   - `scripts/cargo.sh build -p rustytsc-session -p rustytsc` (the launcher, for the U cases) and `--release -p rustytsc-session` (D5);
   - the system build if it applies (`CARGO_TARGET_DIR=~/.cache/rustytsc/target-system scripts/cargo.sh build -p rustytsc-session --features system`, for H4);
   - `scripts/cargo.sh test -p livetest` (the catalogue still generates).
3. Give the user the command to start the runner in a new Terminal tab, from the repository:

   `bash tests/live/run.sh`

   Tell the user to switch to it and to follow [LIVE-TEST-GROUPS.md](LIVE-TEST-GROUPS.md) (the run order and what to have ready; the runner shows each case's steps). It asks there for the host, gateway, account, password and monitors (only those the chosen cases need); never ask for or handle these in chat.
4. When the user says it's finished:
   - read `docs/live-results/<stamp>.md` (sanitised) and, for failures, `local/livetest/logs/<id>.log` (the case's part of the log) or `logs/session-<group>.log` (the whole connection);
   - summarise passes, failures and skips with their reasons;
   - check the sanitised files hold no host or account (`grep` for what the logs show), then commit and push them;
   - update `docs/STATUS.md` ("Live test <date and time>");
   - offer issues for the failures.
5. Without the remote computer: `--only` with the test-server cases runs them alone (no host or account asked).
6. Interrupted: `bash tests/live/run.sh --resume` continues with the verdicts so far (it asks for the host and credentials again).

New features add their cases to `tests/live/cases.toml`, the catalogue above and [LIVE-TEST-GROUPS.md](LIVE-TEST-GROUPS.md), in the same change: into a shared session when its setup fits (a line per case that needs you, its id and title; the `livetest` tests check the guide against the catalogue).
