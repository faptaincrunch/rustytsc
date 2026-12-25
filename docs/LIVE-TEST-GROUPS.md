# Live test groups

The whole live test in run order: 120 groups, one connection each. Each group lists the cases that need you, by title: the runner shows what to check in each, with the steps where they aren't obvious. The other 61 cases are **automatic**: the runner judges them from the log. The setup of each group is in [`tests/live/cases.toml`](../tests/live/cases.toml); [LIVE-TESTS.md](LIVE-TESTS.md) has the design. A unit test fails when this guide and the catalogue disagree on the groups, their order, or which cases need you.

## How a group runs
- The runner prints `=== Group N/120: <name> ===` and connects once. The session's output goes to its log; only the certificate question and sign-in prompts show in the terminal.
- **The test panel**, at the top right of the session window, shows each case's checks, the steps (–) before what to see (→):
  1. go through them, then click **Done** (D5: **Sample CPU**);
  2. the automatic checks show: click **Pass**, **Fail**, **Skip** or **Retry**.
- Ctrl+Alt+Shift+F11 moves the panel to the bottom right, hides it, and brings it back.
- The terminal works too: Enter for Done, `p`, `f`, `s` or `r` for the verdict, then a note (Enter for none).
- *(terminal)* below: no panel; close the session as the steps say, and give the verdict in the terminal.
- **Retry** repeats the case, reconnecting if the session had ended.
- A session that ends too soon fails that case's "session still open" check; the runner reconnects for the rest.
- Groups marked *On the test server* connect to FreeRDP's Sample server, which the runner starts on 127.0.0.1:33890: any account signs in and its certificate is accepted ahead (except where a case asks about it). The runner answers the session's terminal questions where a case says so. A run of only these cases asks for no computer or account: `bash tests/live/run.sh --only …`.
- A case this machine can't do is skipped with the reason. On WSLg: B9, D8, E6, E5, K11, the multi-monitor groups with one monitor.

## Have ready
- For groups 90 to 105, a VNC server: its address, what it is (the runner lists the kinds), and its user name and password. Each of groups 100 to 105 runs only on its own kind of server; with no VNC server, Enter at the runner's question skips them all.
- Nothing for the test-server groups: the runner builds the server the first time (`scripts/test-server.sh --build-only`, a few minutes).
- The launcher, for groups 46 to 72, 82 to 88, 97 to 99 and 120: `bash scripts/cargo.sh build -p rustytsc`.
- rustytsc's desktop entry, for B10, and on GNOME for every full-screen case (without it GNOME asks about shortcuts for every window): `bash scripts/install-desktop.sh --user`; on WSL `sudo bash scripts/install-desktop.sh`, then `wsl --shutdown` once.
- For J1, a local printer: on WSL, `sudo apt-get install cups printer-driver-cups-pdf` (a `PDF` printer writing to `~/PDF`).
- For D10, a GPU that decodes H.264 (NVDEC or VA-API).
- For L1 a camera; for L3 a USB device your user can write to (on WSL through usbipd-win; see LIVE-TESTS.md, section L).
- For groups 36 to 40, a keyring service (on WSLg: `sudo apt install gnome-keyring`).
- On the remote: a YouTube video, music for 10 minutes, Word with a formatted table, two files in Explorer.
- Locally: a PNG, about 1 MB of text, and a file manager or `wl-copy` and `wl-paste`.

## 1. `windowed-desktop`: a 1600×900 window with the everyday redirections
- Setup: a 1600×900 window, `--allow=clipboard,drives,microphone`; the file also asks for a printer and the drives `*;C:\;/tmp;/no/such/folder`, and has odd lines.
- About 40 minutes (G5 plays 10 minutes of music).
- Automatic: H5 (fails if UDP 3389 doesn't get through), I2.
- Without anyone, in part: scripts/input-smoke.sh: E1's scancodes, E2's Num and Caps Lock, E3's buttons and wheels, E6's deltas, G6 up to the device opening; scripts/outputs-smoke.sh: B9 at 125 % in full screen; scripts/rt-server-smoke.sh: A14's three ends; scripts/session-smoke.sh: B7's statistics; on our own test server: scripts/clip-smoke.sh: F1, F2, F4, F5 and F6 (text, 1 MB and the 64 MiB limit, pictures as DIB, DIBV5 and PNG, HTML and RTF, files through FUSE and copied without it); scripts/sound-smoke.sh: G1's backend, player, buffer and the server's Close, G5's 90 s against a drifting server clock; scripts/display-smoke.sh: B2's resizes, E7's mouse cursor channel and shapes, D7's hidden pointer; scripts/devices-smoke.sh: I1's and I2's drives (the home folder, /tmp as _tmp and the removable media announced; a file written onto the home drive, one read from _tmp); scripts/gfx-smoke.sh, on our own test server: A1's EGL and GPU pipeline, the title and no bar, D1's drawing in steps compared pixel for pixel, D6's frames acknowledged, the window hidden 5 s (Suppress Output, then the slow acknowledgements with a server that ignores it) and back.
- Needs you, in order:
  1. **A1** Basic connection
  2. **B2** Dynamic resolution follows the window
  3. **B7** Statistics overlay
  4. **B9** HiDPI / fractional scale
  5. **D1** Desktop drawing
  6. **E1** Keyboard
  7. **E2** Lock keys
  8. **E3** Mouse
  9. **E6** Relative mouse mode
  10. **E7** Cursor shapes on their own channel
  11. **F1** Text both ways
  12. **F2** Large text
  13. **F4** Images both ways
  14. **F5** Rich text both ways
  15. **F6** Files both ways
  16. **I1** All drives, mstsc style
  17. **G1** Audio playback quality
  18. **D2** AVC444 video, GPU decoding
  19. **D6** Frame pacing
  20. **D7** Hidden cursor over idle video
  21. **G6** Microphone
  22. **G5** Long playback stays steady
  23. **A14** The server ends the session *(terminal)*

## 2. `wrong-password`: a wrong password, then the right one
- Automatic; you sign in at the second prompt (the runner sends a wrong password first).
- Without anyone, in part: scripts/rt-server-smoke.sh, on our own test server: a refusal, then the sign-in; three wrong ones end it.

## 3. `fixed-size-utf8-file`: UTF-8 file, fixed 1280×720 desktop, address from /v:
- On the test server: no remote computer or account needed.
- Setup: a UTF-8 file naming `unreachable.invalid`, `/v:` giving the test server; a fixed 1280×720 desktop.
- Automatic: A4, H1, B1.

## 4. `admin-console`: /admin
- Automatic.
- Without anyone, in part: scripts/rt-server-smoke.sh: our own test server sees the console session asked for.

## 5. `restricted-admin`: /restrictedAdmin
- Automatic.
- Without anyone, in part: scripts/rt-server-smoke.sh: signs in with no password sent; refused, exit 1.

## 6. `remote-guard`: /remoteGuard
- Automatic.
- Without anyone, in part: scripts/rt-server-smoke.sh: no password asked for or sent; with no Kerberos it gives up.

## 7. `untrusted-file`: untrusted file, nothing allowed
- Setup: the file asks for every drive, a printer, the clipboard and the microphone, audio off; no `--allow`.
- Without anyone, in part: scripts/clip-smoke.sh: F3's clipboard channel not joined and nothing crossing, and the control with --allow=clipboard.
- Needs you, in order:
  1. **F3** Clipboard off without --allow

## 8. `trust-file`: --trust-file
- Setup: `--trust-file`.
- Without anyone, in part: scripts/clip-smoke.sh: A11's clipboard working without --allow.
- Needs you, in order:
  1. **A11** --trust-file applies the file as written

## 9. `rd-gateway`: through the RD Gateway
- Automatic. Needs a gateway entered at the start.

## 10. `fullscreen-with-bar`: fullscreen with the connection bar
- On the test server: no remote computer or account needed.
- Setup: full screen, bar unpinned, shortcuts to the remote in full screen (keyboardhook 2).
- Without anyone, in part: scripts/session-smoke.sh: B4 both ways, A13's bar and its Close; scripts/input-smoke.sh: B5's hiding, hover, Pin, drag and Restore, none of its clicks (the drag's press and release included) reaching the server.
- Needs you, in order:
  1. **B4** Fullscreen and back
  2. **B5** Connection bar
  3. **A13** Disconnect from the connection bar *(terminal)*

## 11. `smart-sizing`: a fixed 1280×720 desktop scaled to the window
- Setup: a 1280×720 desktop with smart sizing, in a window.
- Without anyone, in part: scripts/session-smoke.sh: B3 at three sizes, the pointer mapped.
- Needs you: **B3** Smart sizing scales the desktop

## 12. `fullscreen-no-bar`: fullscreen without the bar, shortcuts stay local
- On the test server: no remote computer or account needed.
- Setup: full screen, no connection bar, keyboardhook 0.
- Without anyone, in part: scripts/session-smoke.sh: B6; scripts/shortcut-smoke.sh: E4, on the Sample.
- Needs you, in order:
  1. **E4** Shortcuts stay local (keyboardhook 0)
  2. **B6** No connection bar when the file says so *(terminal)*

## 13. `test-server-window`: a 1600×900 window, odd lines in the file, sound by default
- On the test server: no remote computer or account needed.
- Setup: as `windowed-desktop`: a 1600×900 window, the same redirections and odd lines.
- Automatic: H2, G8, A10.
- Without anyone, in part: scripts/devices-smoke.sh: A10's drives reach our own test server (without the microphone), and no printer service loads.
- Needs you, in order:
  1. **B8** Window decorations
  2. **B10** The application's icon

## 14. `monitor-list`: /l
- Setup: `/l` (no session).
- Without anyone, in part: scripts/session-smoke.sh: C1 against sway's outputs.
- Needs you, in order:
  1. **C1** Monitor list (/l) *(terminal)*

## 15. `multi-monitor`: fullscreen on the chosen monitors
- Setup: the monitors you chose (two or more).
- Without anyone, in part: scripts/outputs-smoke.sh on sway outputs: C2's windows and pointer, C5's one monitor in a window and its switches; scripts/display-smoke.sh: C6's sway output unplugged and back.
- Needs you, in order:
  1. **C2** Multi-monitor fullscreen
  2. **C5** Windowed multi-monitor
  3. **C6** Monitor hotplug

## 16. `monitor-subset`: selectedmonitors with some of the monitors
- Automatic. Needs three monitors.
- Without anyone, in part: scripts/outputs-smoke.sh: two of three sway outputs.

## 17. `span-monitors`: one desktop stretched over the monitors
- Setup: `--debug=stats`. Needs two monitors.
- Without anyone, in part: scripts/outputs-smoke.sh: one remote monitor over two sway outputs; scripts/gfx-smoke.sh: a desktop 9600 pixels wide over two, pixel by pixel.
- Needs you:
  1. **C4** Span

## 18. `software-decoding`: software H.264, a 400 ms audio buffer, a printer
- Setup: `--decoder=software`, `--audio-latency=400`, a printer with `--allow=printers`, `--stats`.
- Without anyone, in part: scripts/sound-smoke.sh: G3's 400 ms buffer coming down; scripts/gfx-smoke.sh: D3's AVC420 frames in the right colours, the statistics saying "Decode: H.264 software (libavcodec)".
- Needs you, in order:
  1. **D3** Software H.264 decoding
  2. **J1** Print to a local printer
  3. **G3** Audio buffer size

## 19. `cpu-drawing`: drawn on the CPU (shm), FreeRDP's audio backend, TCP only
- Setup: `--renderer=shm`, `--audio-backend=freerdp`, `--tcp-only`.
- Without anyone, in part: scripts/session-smoke.sh: D4's drawing and repaint; scripts/sound-smoke.sh (CI only): G4's backend playing to the run's own sink.
- Needs you, in order:
  1. **D4** shm fallback (no GPU)
  2. **G4** FreeRDP's own audio backend

## 20. `video-cpu-use`: CPU use with fullscreen video (release build)
- Setup: the release build.
- Needs you, in order:
  1. **D5** CPU use with fullscreen video

## 21. `shortcuts-to-remote`: full screen, shortcuts to the remote
- Setup: full screen with the connection bar, `keyboardhook:i:2`.
- Without anyone, in part: scripts/shortcut-smoke.sh: E5, on the Sample.
- Needs you: **E5** Shortcuts go to the remote (keyboardhook 1 and 2)

## 22. `untrusted-audio`: untrusted file, audio and microphone off
- On the test server: no remote computer or account needed.
- Setup: as `untrusted-file`: every redirection asked for, audio off; no `--allow`.
- Automatic: G7, G2, A9.
- Without anyone, in part: scripts/devices-smoke.sh: A9's server half, no device reaches our own test server.

## 23. `hostile-file`: hostile values in the file
- On the test server: no remote computer or account needed.
- Automatic.

## 24. `system-freerdp`: built against the system's FreeRDP
- Automatic. Needs the system build.
- Without anyone, in part: scripts/gfx-smoke.sh (not on CI): H4's ldd and A1's and D1's checks with the system build, on our own test server.

## 25. `signed-file`: a signed file
- On the test server: no remote computer or account needed.
- Automatic. The runner signs the file with a throwaway certificate.

## 26. `tampered-signed-file`: a signed file changed after signing
- On the test server: no remote computer or account needed.
- Automatic. Refused before connecting.

## 27. `auto-reconnect`: the connection cut, then everything comes back
- Setup: clipboard and drives allowed; `--test-drop=tcp:45` cuts the connection 45 s after it's up.
- Needs you, in order:
  1. **A15** Auto-reconnect after the connection breaks
  2. **A24** Sound, clipboard and drives after a reconnect
- Without anyone, in part: scripts/reconnect-smoke.sh, on our own test server: A24's sound played, text both ways and the home drive listed before the cut (`--test-drop=tcp:20`) and again on the new connection, where the text copied before the cut pastes too; the same session process all along.

## 28. `udp-tunnel-break`: auto-reconnect after the UDP tunnel breaks
- Automatic. Cuts the UDP tunnel 20 s in; needs UDP 3389 to the host, as H5.

## 29. `reconnect-off-in-file`: auto-reconnect turned off
- On the test server: no remote computer or account needed.
- Automatic. `autoreconnection enabled:i:0`, then the connection is cut.

## 30. `consent-no`: an untrusted file, and you say no
- On the test server: no remote computer or account needed.
- Automatic; the runner answers in the session's terminal: none at "Allow which?", then `n`.

## 31. `consent-allow-clipboard`: an untrusted file, the clipboard allowed
- On the test server: no remote computer or account needed.
- Automatic; the runner answers in the session's terminal: `1`, `y`, then no at "Don't ask again".

## 32. `check-only`: --check
- On the test server: no remote computer or account needed.
- Automatic. No session opens.

## 33. `set-overrides-file`: --set turns auto-reconnect off
- On the test server: no remote computer or account needed.
- Automatic. As group `reconnect-off-in-file`, from `--set`.

## 34. `version`: --version
- Automatic. No session opens.

## 35. `title-and-stats`: --title and --stats
- On the test server: no remote computer or account needed.
- Setup: a 1600×900 window, a title of our own, the statistics open.
- Automatic: the statistics' lines in the log. scripts/session-smoke.sh checks the title and the overlay on screen.

## 36. `remember-credentials`: /prompt, then the credentials are saved
- On the remote computer, not the test server: credentials are saved only once the sign-in is known to work (NLA, or the server's logon notice), and the Sample server has neither. Without anyone, in part: scripts/consent-smoke.sh: A29, on rt-server.
- Automatic; you type the account at `/prompt` (the file names `someone-else`), then `y` to remember it.
- The first time, the keyring asks for a password of its own.

## 37. `saved-credentials`: signing in with the saved credentials
- On the remote computer, as group `remember-credentials`.
- Automatic. Signs in with what group `remember-credentials` saved.

## 38. `public-computer`: /public
- On the test server: no remote computer or account needed.
- Setup: `/public`.
- Automatic: A5, A27. The runner says yes once to the certificate question (it offers no "always") and types an account.

## 39. `locked-keyring`: saved credentials from a locked keyring
- On the remote computer, as group `remember-credentials`.
- Automatic; you unlock the keyring when it asks.
- Without anyone, in part: scripts/consent-smoke.sh: A29, the prompt typed into on a headless desktop.
- Lock it just before, in another terminal (WSL also locks it whenever Linux restarts):
- `busctl --user call org.freedesktop.secrets /org/freedesktop/secrets org.freedesktop.Secret.Service Lock ao 1 /org/freedesktop/secrets/aliases/default`

## 40. `forget-credentials`: --forget
- On the remote computer's name, as group `remember-credentials`. Without anyone: scripts/consent-smoke.sh (A28, after A29's save).
- Automatic. No session opens; removes what group `remember-credentials` saved.

## 41. `remoteapp-notepad`: RemoteApp, Notepad in windows of its own
- Setup: `--app=notepad`, with its window log. Judged in the terminal (no test panel in RemoteApp).
- Automatic: K10.
- Needs you, in order:
  1. **K11** RemoteApp windows show their program's icon *(terminal)*
  2. **K2** Menus show when clicked *(terminal)*
  3. **K3** Moving a window *(terminal)*
  4. **K4** Resizing from edges and corners *(terminal)*
  5. **K5** Maximize, minimize, restore *(terminal)*
  6. **K6** A dialog in its own window *(terminal)*
  7. **K7** A menu past its window's edge *(terminal)*
  8. **K8** Keyboard focus to a local window and back *(terminal)*
  9. **K12** Two windows of the program *(terminal)*
  10. **K14** Menus without a flash, and sizes the program refuses *(terminal)*
  11. **K15** GNOME's own maximize and tiling *(terminal)*
  12. **K1** Closing the last window logs off *(terminal)*

## 42. `remoteapp-200-percent`: RemoteApp on a screen at 200 %
- Setup: `--app=notepad`; set the largest screen to 200 % before (Skip if you can't), back after. Judged in the terminal.
- Needs you, in order:
  1. **K9** RemoteApp on a screen at 200 % *(terminal)*

## 43. `cameras-usb-location`: every camera and USB device, mstsc style, and a fixed location
- Setup: a 1600×900 window, every camera and USB device (`--allow=cameras,usb`), `--location` at the Eiffel Tower. Needs a camera.
- Without anyone, in part: scripts/devices-smoke.sh: L4's position reaches our own test server (48.8584, 2.2945, 35 m, after the client's ready), and nothing goes without --location or before the server is ready.
- Needs you, in order:
  1. **L1** Every camera, mstsc style
  2. **L4** A fixed location

## 44. `one-usb-device`: one USB device by its ID
- Setup: the first suitable USB device here, `--allow=usb`. Needs write access to it (a udev rule).
- Needs you, in order:
  1. **L3** One USB device by its ID

## 45. `own-location`: where this computer is
- Setup: a 1600×900 window, `redirectlocation:i:1`, `--allow=location`, no `--location`. Location has to be on in this computer's privacy settings.
- Without anyone, in part: scripts/devices-smoke.sh: a position from a stand-in for the desktop's portal reaches our own test server, and the next as it changes.
- Needs you, in order:
  1. **L5** Where this computer is

## 46. `dialog-connect`: the connection dialog, Save As, and its certificate and credentials dialogs
- On the test server: no remote computer or account needed.
- Setup: `rustytsc /prompt /edit <file>` with its own settings folder, so the certificate store starts empty.
- Without anyone, in part: scripts/launcher-smoke.sh: U1 on the Sample.
- Needs you, in order:
  1. **U1** The connection dialog: Save As, Connect, certificate and credentials dialogs

## 47. `launcher-consent`: an untrusted file opened with rustytsc, the clipboard allowed
- On the test server: no remote computer or account needed.
- Automatic; in the consent dialog you switch Clipboard on, tick "Don't ask me again…", Connect.
- Without anyone, in part: scripts/launcher-smoke.sh: U2, the clicks included.

## 48. `launcher-consent-remembered`: the same computer again, no question
- On the test server: no remote computer or account needed.
- Automatic. Uses group `launcher-consent`'s answer.
- Without anyone, in part: scripts/launcher-smoke.sh: U3.

## 49. `launcher-consent-cancel`: Cancel in the consent dialog
- On the test server: no remote computer or account needed.
- Automatic; you click Cancel in the consent dialog.
- Without anyone, in part: scripts/launcher-smoke.sh: U4, the click included.

## 50. `launcher-error`: a computer that can't be found
- Automatic; you click OK in the error dialog.
- Without anyone, in part: scripts/launcher-smoke.sh: U5, the click included.

## 51. `dialog-settings`: every setting in the dialog, search, advanced settings, the monitor picker
- Setup: `rustytsc /edit <file>`, the statistics overlay on and logged.
- Needs you, in order:
  1. **U6** Every setting in the dialog: search, advanced settings, undo, the monitor picker

## 52. `file-session-options`: a file you wrote sets the session's own options
- On the test server: no remote computer or account needed.
- Automatic. `--trust-file` with rustytsc's own keys: the CPU renderer and logged statistics.

## 53. `file-untrusted-options`: an untrusted file can't set a proxy, protocols or logging
- On the test server: no remote computer or account needed.
- Automatic. The same keys plus a proxy to nowhere and TLS and NLA off, from an untrusted file.

## 54. `single-instance`: a later rustytsc hands its command line to the running one
- On the test server: no remote computer or account needed.
- Setup: close every other rustytsc window first; `rustytsc /edit <file>` started as a user would.
- Without anyone, in part: scripts/launcher-smoke.sh: U7.
- Needs you, in order:
  1. **U7** One rustytsc: a later start hands its command line to the running one

## 55. `dialog-look`: the dialog's title, icon, light and dark, the project link
- Setup: `rustytsc /edit <file>`.
- Without anyone, in part: scripts/launcher-smoke.sh: the project link, and Dark kept for the next start.
- Needs you, in order:
  1. **U8** The dialog's look: title, icon, light and dark, the project link

## 56. `directory`: the connections directory from the command line
- On the test server: no remote computer or account needed.
- Setup: the file imported into a throwaway directory, then `rustytsc --connect=U9`.
- Without anyone, in part: scripts/launcher-smoke.sh: U9.
- Needs you, in order:
  1. **U9** The connections directory: import, list, connect an entry

## 57. `manager`: the connection manager
- On the test server: no remote computer or account needed.
- Setup: the file imported into the throwaway directory, then a plain `rustytsc`.
- Without anyone, in part: scripts/launcher-smoke.sh: U10 on the Sample (Connections…, a group's account, Disconnect, the dialog's return).
- Needs you, in order:
  1. **U10** The connection manager: tree, groups, inheritance, connect, disconnect

## 58. `share`: share buttons in the footer
- Setup: a plain `rustytsc`.
- Without anyone, in part: scripts/launcher-smoke.sh: each logo's share page from the dialog; the logos in Dark and in the manager, and the manager's X.
- Needs you, in order:
  1. **U11** Share buttons in the footer: X, Bluesky, Reddit, Hacker News, Mastodon

## 59. `export`: export the directory with a password, merge it back
- Setup: a plain `rustytsc` on an empty throwaway directory.
- Needs you, in order:
  1. **U12** Export the directory with a password, and merge it back (groups, clashes)

## 60. `manager-cli`: the manager from the command line
- Setup: `rustytsc --manager` on an empty throwaway directory.
- Without anyone, in part: scripts/launcher-smoke.sh: U13.
- Needs you, in order:
  1. **U13** The manager started from the command line closes alone

## 61. `tabs`: connections in tabs of the manager
- Setup: `rustytsc --manager`, the file (windowed) imported into the throwaway directory.
- Without anyone, in part: scripts/display-smoke.sh: U14's tab at its size, its resize and the pointer, on our own test server; scripts/input-smoke.sh: the pointer locked in the app.
- Needs you, in order:
  1. **U14** A connection in a tab of the manager

## 62. `windows`: a connection in a window like the manager's
- Setup: `rustytsc --connect=U15`, the file imported into the throwaway directory.
- Without anyone, in part: scripts/display-smoke.sh: U15 filling its window and its resize, on our own test server.
- Needs you, in order:
  1. **U15** A connection in a window like the manager's

## 63. `monitor-windows`: several monitors in a window like the manager's
- Setup: `rustytsc --connect=U16`, windowed on your chosen monitors. Skipped with one monitor.
- Without anyone, in part: scripts/outputs-smoke.sh: U16 on sway outputs at mixed scales.
- Needs you, in order:
  1. **U16** Several monitors in a window like the manager's

## 64. `tab-clipboard`: the clipboard in a tab and a window like the manager's
- Setup: `rustytsc --manager`, the file (windowed) imported with `--allow=clipboard`.
- Without anyone, in part: scripts/clip-smoke.sh: text both ways in the manager's tab and, after Move to Windows, in the session's own window; and between a session of its own and the tab (review finding 32).
- Needs you, in order:
  1. **U17** The clipboard in a tab and a window like the manager's

## 65. `classic-drawing`: classic drawing, without the graphics pipeline
- Setup: a 1600×900 window, `--set=rustytsc graphics pipeline:i:0`.
- Without anyone, in part: scripts/classic-smoke.sh, on our own test server: D9's planar and interleaved drawing, every pixel, through four resizes; a planar bitmap past the desktop refused.
- Needs you, in order:
  1. **D9** Classic drawing, without the graphics pipeline

## 66. `questions`: questions over the window showing the connection
- On the test server: no remote computer or account needed.
- Setup: `rustytsc --manager`, the file (windowed, always ask for credentials) imported.
- Without anyone, in part: scripts/launcher-smoke.sh: U18 (a window that stays after its session is issue #25).
- Needs you, in order:
  1. **U18** Questions over the window showing the connection

## 67. `two-tabs`: two connections at once, in two tabs
- On the test server: no remote computer or account needed.
- Setup: `rustytsc --manager`, the file (windowed) imported twice (U20 and U20 (2)).
- Without anyone, in part: scripts/launcher-smoke.sh: U20.
- Needs you, in order:
  1. **U20** Two connections at once, in two tabs

## 68. `app-dies`: the app dies, its session carries on
- On the test server: no remote computer or account needed.
- Automatic. The runner kills the app once the connection shows in its window, then ends the session left.

## 69. `session-crashes`: a session crashes, the app carries on
- On the test server: no remote computer or account needed.
- Automatic. The runner kills the session; the app shows its error, and the runner closes it.

## 70. `manager-close`: closing the manager with tabs open asks first
- On the test server: no remote computer or account needed.
- Setup: `rustytsc --manager`, the file (windowed) imported twice (U23 and U23 (2)).
- Needs you, in order:
  1. **U23** Closing the manager with tabs open asks first

## 71. `preferences`: the app's preferences, the directory's password and lock
- On the test server: no remote computer or account needed.
- Setup: `rustytsc --manager`, the file imported.
- Without anyone, in part: scripts/launcher-smoke.sh: U24's password, lock and unlock; scripts/prefs-smoke.sh: start mode, files in a tab and the notification area; scripts/flatpak-smoke.sh (CI's flatpak job): the Flatpak's notification-area icon registered by its unique name (R13).
- Needs you, in order:
  1. **U24** The app's preferences: the directory's password and lock

## 72. `tab-shortcuts`: shortcuts to the remote in a tab and a window like the manager's
- Setup: `rustytsc --manager`, the file (windowed, `keyboardhook:i:1`) imported. Skipped where the compositor can't pass shortcuts on.
- Without anyone, in part: scripts/shortcut-smoke.sh: U19, on the Sample.
- Needs you, in order:
  1. **U19** Shortcuts to the remote in a tab and a window like the manager's (keyboardhook 1)

## 73. `tcp-only`: --tcp-only declines the UDP tunnel
- On the test server: no remote computer or account needed.
- Automatic. The Sample server asks for UDP; the session mustn't even try.

## 74. `usb-keeps-cameras-local`: with cameras shared, USB keeps them local
- On the test server: no remote computer or account needed.
- Automatic. Every camera and USB device asked for and allowed; checks what stays local.

## 75. `auto-reconnect-test-server`: the connection cut, the session comes back
- On the test server: no remote computer or account needed.
- Automatic. The runner cuts the connection 10 s in.

## 76. `consent-alternate-address`: the consent question names the alternate address
- On the test server: no remote computer or account needed.
- Automatic; the file's alternate address is the test server; the runner answers none, then `n`.

## 77. `check-alternate-address`: --check names the alternate address
- On the test server: no remote computer or account needed.
- Automatic. No session opens.

## 78. `drive-names`: a drive's name can't be a drive itself
- On the test server: no remote computer or account needed.
- Automatic. `*(/tmp)`, `/tmp(*)`, `%(/tmp)`, `DynamicDrives(/tmp)` and `work(/tmp)`, drives allowed.

## 79. `consent-remember`: allow the clipboard and don't ask again
- On the test server: no remote computer or account needed.
- Automatic; the runner answers `1`, `y`, then `y` at "Don't ask again". The answer is kept in a settings folder of these three groups' own (`local/livetest/config/consent-kdc`, emptied each run), never in yours.

## 80. `consent-remembered`: the same file again, no question
- On the test server: no remote computer or account needed.
- Automatic; after group 79 (picked alone, the runner adds it). Nothing to answer.

## 81. `consent-kdc-proxy`: the same file with a KDC proxy, asked again
- On the test server: no remote computer or account needed.
- Automatic; after group 79. The runner answers none, then `n`.

## 82. `export-from-elsewhere`: your own export comes back whole, someone else's is asked about
- On the test server: no remote computer or account needed.
- Setup: `rustytsc --manager`, the file (a drive, `work(/tmp)`) imported with the drive allowed.
- Without anyone, in part: scripts/consent-smoke.sh: U25 from the command line, in the home that exported it and in others.
- Needs you, in order:
  1. **U25** Your own export comes back whole; a copy, someone else's, is asked about

## 83. `trust-settings`: settings from a file rustytsc didn't save, trusted after a question
- On the test server: no remote computer or account needed.
- Setup: `rustytsc /edit` with the file (a drive, `work(/tmp)`), in a settings folder of its own, so nothing trusts the file beforehand.
- Needs you, in order:
  1. **U26** Trust These Settings…: settings from a file rustytsc didn't save, trusted after a question

## 84. `tab-locks-and-video`: lock keys in a tab, and a tab not shown while a video plays
- Setup: `rustytsc --manager`, the file (windowed) imported, `RUSTYTSC_DEBUG=host,frames`. A video on the remote.
- Without anyone, in part: scripts/classic-smoke.sh and scripts/gfx-smoke.sh, on our own test server: a hidden tab or window with video, and back (R8, D6).
- Needs you, in order:
  1. **U27** Lock keys in a tab, and a tab not shown while a video plays

## 85. `remoteapp-reconnect`: a maximized RemoteApp window after a reconnect
- Setup: `--app=notepad`, the connection cut 60 s in. Judged in the terminal.
- Needs you, in order:
  1. **K13** A maximized RemoteApp window after a reconnect *(terminal)*

## 86. `fullscreen-primary`: a full-screen start on the primary monitor
- On the test server: no remote computer or account needed.
- Setup: full screen, dynamic resolution off. Needs two monitors.
- Needs you, in order:
  1. **B11** A full-screen start on the primary monitor, at its size

## 87. `two-dialogs`: two dialogs behind the manager, and tooltips
- Setup: a plain `rustytsc`; nothing connects.
- Without anyone, in part: scripts/launcher-smoke.sh: U28's dialogs.
- Needs you, in order:
  1. **U28** Two dialogs behind the manager, and tooltips

## 88. `password-changed-elsewhere`: Save a Copy when the directory's password changed
- On the test server: no remote computer or account needed.
- Setup: `rustytsc --manager`, the file imported; you change the directory's password from another terminal.
- Needs you, in order:
  1. **U29** The directory's password changed elsewhere: Save a Copy, and its import

## 89. `vnc-test-server`: the runner's own VNC case, on an Xvnc it starts
- On the test server: TigerVNC's Xvnc, which the runner starts on 127.0.0.1:5975. No VNC server or account needed; skipped where TigerVNC isn't installed.
- Automatic.
- Without anyone: scripts/live-smoke.sh runs it.

## 90. `vnc-desktop`: a VNC desktop in a 1280×800 window
- On the VNC server you named. Setup: a 1280×800 window, `--allow=clipboard`, `--debug=vnc`.
- About 15 minutes.
- Without anyone, against Xvnc: scripts/vnc-smoke.sh: the picture by pixel, the pointer and keys, text both ways, sizes, the pointer's shapes, the quality going down through a slowed connection, and the session back by itself after Xvnc stood still (stopped, then let go on); scripts/rfb-servers.sh: updates that come with no request, held to what is shown, the quality down and up again as a relay's speed changes, and a stopped Xvnc given up and found again.
- Needs you, in order:
  1. **V2** A VNC server signs in, and the window says how safe the session is
  2. **V3** The picture keeps up and stays exact
  3. **V4** The pointer and the keys arrive as they are here
  4. **V5** Text copies both ways
  5. **V6** The window's size: the desktop follows, or is scaled
  6. **V7** The pointer takes the server's shapes
  7. **V23** Updates as the server has them, and the trip there and back measured
  8. **V24** The picture's quality follows the connection
  9. **V28** The mouse's back and forward buttons
  10. **V25** The network drops, and the VNC session comes back by itself

## 91. `vnc-wrong-password`: a wrong VNC password
- On the VNC server you named, which must ask for a password.
- Automatic: the runner sends a wrong password, and the session ends with the server's reason.

## 92. `vnc-password-typed`: a VNC password typed, wrong and then right
- On the VNC server you named, which must ask for a password.
- Automatic; you type at the prompts: a wrong password, then the right one (n to remembering them).

## 93. `vnc-view-only`: looking only
- On the VNC server you named. Setup: `vnc view only:i:1`, a 1280×800 window.
- Needs you, in order:
  1. **V10** View only: nothing of yours is sent

## 94. `vnc-encryption-required`: an encrypted session, or none
- On the VNC server you named. Setup: `vnc security:i:1`.
- Needs you, in order:
  1. **V11** Encryption required: an encrypted session, or none *(terminal)*

## 95. `vnc-server-ends`: the VNC server ends the session
- On the VNC server you named: you stop it, or disconnect this viewer there.
- Needs you, in order:
  1. **V12** The VNC server ends the session *(terminal)*

## 96. `vnc-all-monitors`: a VNC desktop on all your monitors
- On the VNC server you named. Setup: full screen, `use multimon:i:1`. Needs two monitors.
- Needs you, in order:
  1. **V13** A VNC desktop on all your monitors

## 97. `vnc-link-in-the-app`: a vnc:// link, in the app
- On the VNC server you named. Setup: `rustytsc vnc://` and its address, as a link starts it; you type the password in the app.
- Without anyone, in part: scripts/launcher-smoke.sh: V3 (a link asks first), V4 (a tab and a window against Xvnc).
- Needs you, in order:
  1. **V14** A vnc:// link in the app: asked first, then a session window

## 98. `vnc-viewer-file`: another viewer's .vnc file
- Setup: `rustytsc --manager`; nothing connects, so no server is needed. Have a `.vnc` file saved by RealVNC Viewer, TightVNC, UltraVNC or TigerVNC.
- Needs you, in order:
  1. **V15** Another viewer's .vnc file: opened, and imported

## 99. `vnc-from-the-desktop`: a link and a file opened from the desktop
- On the VNC server you named. Setup: a plain `rustytsc`; needs rustytsc's desktop entry installed and `rustytsc` on PATH.
- Needs you, in order:
  1. **V16** A vnc:// link and a .rustytsc file opened from the desktop

## 100. `vnc-macos`: macOS Screen Sharing
- Only when the VNC server is macOS Screen Sharing (`apple`): sign in with the Mac's account.
- Needs you, in order:
  1. **V17** macOS Screen Sharing: the Mac's account signs in

## 101. `vnc-realvnc`: RealVNC Server
- Only when the VNC server is RealVNC Server (`realvnc`), with its encryption on.
- Needs you, in order:
  1. **V18** RealVNC Server: its key is shown, and the session is encrypted

## 102. `vnc-tightvnc`: TightVNC Server
- Only when the VNC server is TightVNC Server (`tightvnc`). Setup: `vnc quality:i:6`.
- Needs you, in order:
  1. **V19** TightVNC Server on Windows: its password, its picture

## 103. `vnc-ultravnc`: UltraVNC Server
- Only when the VNC server is UltraVNC Server (`ultravnc`).
- Needs you, in order:
  1. **V20** UltraVNC Server: a VNC password, or a Windows account

## 104. `vnc-gnome`: GNOME Remote Desktop
- Only when the VNC server is GNOME Remote Desktop's (`gnome`).
- Needs you, in order:
  1. **V21** GNOME Remote Desktop over VNC

## 105. `vnc-qemu`: a QEMU or Proxmox console
- Only when the VNC server is QEMU's (`qemu`). Setup: `vnc allow none:i:1` and `--trust-file`, for a display without a password.
- Needs you, in order:
  1. **V22** A QEMU or Proxmox console: keys by scancode, the guest's sizes

## 106. `vnc-reconnect`: a VNC connection that goes silent, and comes back
- On the test server: the runner's own Xvnc. Setup: `--debug=vnc`, `--test-drop=silent:5` (five seconds in, nothing comes from the server any more).
- Automatic: the session gives the connection up after nine seconds of nothing, and is back at the first attempt.
- Without anyone: scripts/live-smoke.sh runs it.

## 107. `vnc-reconnect-off`: reconnecting turned off for a VNC connection
- On the test server: the runner's own Xvnc. Setup: as above, with `--set=autoreconnection enabled:i:0`.
- Automatic: the session ends with the reason, and nothing is tried again.
- Without anyone: scripts/live-smoke.sh runs it.

## 108. `vnc-qemu-relative-mouse`: a QEMU guest with a relative mouse
- Only when the VNC server is QEMU's (`qemu`), with a guest that has no tablet device. Setup: `vnc allow none:i:1` and `--trust-file`, `--debug=vnc`.
- Needs you, in order:
  1. **V29** A QEMU guest with a relative mouse: the pointer locked

## 109. `enlarged-desktop`: a fixed 800×600 desktop, enlarged
- Setup: an 800×600 desktop with smart sizing, in a window.
- Without anyone, in part: scripts/vnc-smoke.sh: a desktop at 1.5 and 2 times its size, every pixel the mean of the desktop's pixels under it.
- Needs you: **B12** A small desktop enlarged keeps its pixels' edges

## 110. `vnc-h264`: H.264 from a server that has it
- Only when the VNC server is wayvnc, or another built on neatvnc (`wayvnc`), with its GPU features on. Setup: `vnc encoding:s:h264`, `--debug=vnc`.
- Without anyone, against our own test server: scripts/vnc-smoke.sh: a film in H.264, held against the colours its planes mean.
- Needs you, in order:
  1. **V30** H.264 from a server that has it

## 111. `vnc-qemu-sound`: a QEMU guest's sound
- Only when the VNC server is QEMU's (`qemu`), with a sound card for the guest and an audio backend for its display. Setup: `vnc allow none:i:1` and `--trust-file`, `--debug=vnc`.
- Without anyone, against our own test server: scripts/sound-smoke.sh: a tone sent as QEMU's display sends sound, heard steady at CI's sink.
- Needs you, in order:
  1. **V31** A QEMU guest's sound, played here

## 112. `vnc-qemu-heads`: a QEMU machine's two screens as one desktop
- Only when the VNC server is QEMU's (`qemu`), with two outputs, one tablet and a `-vnc` for each head, the second on port 5901. Setup: `vnc allow none:i:1`, `vnc heads:s:5901` and `--trust-file`, a 1600×600 window, `--debug=vnc`.
- Without anyone, in part: scripts/vnc-smoke.sh (two Xvnc servers as a machine's screens) and scripts/qemu-heads.sh (a real QEMU, down to the device its guest reads).
- Needs you, in order:
  1. **V32** A QEMU machine's two screens as one desktop

## 113. `vnc-still-exact`: a still picture becomes exact
- On the VNC server you named. Setup: `vnc quality:i:2` (a low JPEG quality, so that its marks show) and `--trust-file`, a 1280×800 window, `--debug=vnc`.
- Without anyone, against Xvnc and x11vnc: scripts/rfb-servers.sh (the picture is then the screen's to the bit) and scripts/compare-vnc.sh --still (the picture on the screen beside the server's, for us and three other viewers).
- Needs you, in order:
  1. **V33** A picture that stands still becomes exact

## 114. `guided-colour`: sharper colour in H.264 video
- Setup: a 1600×900 window, `--set=rustytsc avc444:i:0` (so that the H.264 is AVC420, one colour for every four pixels), `--set=rustytsc guided colour:i:1`, `--stats`, `--debug=frames`.
- Without anyone: scripts/compare-guided.sh, on our own test server and a VNC server of ours: the window's picture against the picture sent, the setting off and on, and the shader's picture against the processor's. Windows' own encoder and the eye stay live.
- Needs you, in order:
  1. **D11** Sharper colour in H.264 video

## 115. `decoder-fallback`: the hardware decoder fails mid-stream
- Setup: a 1600×900 window, `--stats`; `--test-decoder-fail` has the GPU's decoder fail once, some seconds into a video. Needs a GPU that decodes H.264.
- Needs you, in order:
  1. **D10** The picture recovers when the hardware decoder fails

## 116. `zero-copy`: H.264 drawn from the decoder's memory
- Setup: a 1600×900 window, `--stats`. Needs a GPU that decodes H.264 and draws too (not WSLg).
- Without anyone: `crates/session/src/render/video.rs`'s tests hold the shaders to FreeRDP's own combine, and each picture drawn in place to its copy. Windows' encoder and the eye stay live.
- Needs you, in order:
  1. **D8** Zero-copy H.264 (issue #2)

## 117. `rd-gateway-wrong-password`: a mistyped password through the gateway
- Setup: a 1600×900 window through the RD Gateway you entered; the runner gives a wrong password first.
- Automatic: once you have typed the account at the second prompt, the log decides. Skipped without a gateway.

## 118. `remoteapp-not-started`: a program that isn't there
- Setup: `--app=||rustytsc-no-such-program`, `--debug=rail`.
- Automatic: the session ends by itself, and its message names the program and the reason.

## 119. `remoteapp-other-screen`: the remote's security screen behind a program
- Setup: `--app=notepad`, `--debug=rail`.
- Needs you, in order:
  1. **K17** The remote computer's own screens are told of while a program is open *(terminal)*

## 120. `tab-reconnect`: the network cut with the session in a tab
- Setup: `rustytsc --manager`, the case's file (windowed) imported into a throwaway directory.
- Without anyone: scripts/reconnect-smoke.sh has the reconnecting itself, in the session's own window.
- Needs you, in order:
  1. **U30** A cut network, seen from a tab
