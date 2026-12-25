//! What each setting's choices do, in plain words: the editor's tooltips. A setting's
//! one-line `help` says what it is (the row shows it); its tip says what happens with
//! each choice: a line starting `On:` or `Off:` for a switch, or a choice's name for a
//! list, only for the choices whose name doesn't already say it all.

/// The tip for `key` (in any case), if it has one.
pub fn tip(key: &str) -> Option<&'static str> {
    TIPS.iter().find(|(k, _)| k.eq_ignore_ascii_case(key.trim())).map(|(_, t)| *t)
}

const TIPS: &[(&str, &str)] = &[
    // General.
    ("rustytsc protocol", "RDP: Remote Desktop, as Windows computers and xrdp have it.\nVNC: the screen sharing of most other systems, virtual machines and many devices; it has fewer features, and how well it is protected depends on the server.\nThe pages show the settings the chosen protocol has. For a group of the Connection Manager: the protocol its new connections start with."),
    ("full address", "Type the name or address of the computer you want to use, such as pc.example.com or 192.168.1.20.\nAdd :port at the end only if that computer listens somewhere other than the usual port (3389 for RDP, 5900 for VNC).\nAn address that begins with vnc:// picks VNC."),
    ("vnc view only", "On: you only watch. Nothing you type, click or copy here reaches the remote computer; what it copies still comes here.\nOff: the keyboard, the mouse and the clipboard work as usual."),
    ("vnc shared", "On: others who are looking at the same desktop stay connected.\nOff: you ask to be the only one. The server then ends its other viewers' connections or refuses yours, as it is set up."),
    ("username", "The account you sign in with on the remote computer.\nWrite it as DOMAIN\\name or name@domain for a work account, or just the name for an account on that computer."),
    ("domain", "Only needed when the user name doesn't say which domain it belongs to.\nLeave it empty if you write DOMAIN\\name or name@domain above."),
    ("prompt for credentials", "On: you are asked for your password every time, even if one is saved.\nOff: a saved password is used without asking."),
    ("alternate full address", "Connects to this address instead of the one above, and checks the certificate against this address.\nUseful when the computer is reached through a different address, such as a port forward. Leave empty to connect directly."),
    ("server port", "The port number to connect to, from older connection files.\nIt replaces a port written in the computer's address (name:port)."),
    ("loadbalanceinfo", "Only for computers behind an RD Connection Broker: the routing information your administrator gives you.\nLeave empty otherwise."),
    ("administrative session", "On: you join the computer's console session, the one shown on its own screen, as administrators do for maintenance.\nOff: you get a normal remote session of your own."),
    ("connect to console", "On: join the computer's console session (the older way to write it)."),
    ("alternate shell", "Runs this program instead of showing the remote desktop; closing it ends the session.\nLeave empty to get the full desktop."),
    ("shell working directory", "The folder on the remote computer the program above starts in.\nLeave empty to use the program's usual folder."),
    ("rustytsc title", "Text shown in the session window's title bar.\nLeave empty to show the computer's name."),
    // Display.
    ("screen mode id", "Full screen: the remote desktop covers your whole screen.\nA size: the remote desktop opens in a window of that size."),
    ("desktop size id", "A size from very old connection files: 0 is 640×480, 1 is 800×600, 2 is 1024×768, 3 is 1280×1024, 4 is 1600×1200.\nThe size chosen above takes priority."),
    ("use multimon", "On: in full screen, the remote desktop uses all your monitors, each as its own monitor there.\nOff: it uses only one monitor."),
    ("selectedmonitors", "Choose which of your monitors the remote desktop uses when it uses several.\nNone chosen means all of them."),
    ("span monitors", "On: your monitors are joined into one wide remote screen, as one big monitor.\nOff: each monitor stays separate (with all monitors on) or only one is used."),
    ("dynamic resolution", "On: when you resize the window, the remote desktop changes its own resolution to fit, so text stays sharp.\nOff: the remote desktop keeps the size it started with."),
    ("smart sizing", "On: a remote desktop larger than the window is shrunk to fit, so you see all of it.\nOff: it stays full size and you scroll to see the rest."),
    ("desktopscalefactor", "How large text and icons look on the remote desktop, in percent (100 is normal, 200 is twice as big).\n0 follows this computer's display scaling."),
    ("devicescalefactor", "A second scale some programs use: 100, 140 or 180.\n0 picks it from this computer's display scaling."),
    ("maximizetocurrentdisplays", "On: maximizing the window fills only the monitors it is on.\nOff: maximizing goes to full screen on the monitors chosen above."),
    ("singlemoninwindowedmode", "On: leaving full screen shrinks a multi-monitor session to one monitor's worth.\nOff: the window keeps showing all the monitors."),
    ("session bpp", "High Color (15 bit): fewest colours, for very slow connections; colours look banded.\nHigh Color (16 bit): slightly more colours, still light on bandwidth.\nTrue Color (24 bit): true colours.\nHighest Quality (32 bit): true colours with transparency; needed for the modern, smoother graphics."),
    ("displayconnectionbar", "On: in full screen, a bar at the top shows the computer's name with buttons to minimize, restore and close.\nOff: no bar; use the keyboard shortcuts to leave full screen."),
    ("pinconnectionbar", "On: the connection bar always stays visible.\nOff: it slides away and comes back when the pointer reaches the top of the screen."),
    ("rustytsc statistics", "On: the session opens with its statistics overlay (frame rate, bandwidth, codec) shown.\nOff: it opens without; Ctrl+Alt+Shift+F12 shows it at any time."),
    // Local Resources.
    ("audiomode", "Play on this computer: you hear the remote computer's sound here.\nPlay on remote computer: sound plays on the remote computer's own speakers.\nA VNC connection has sound only where its server sends it: a virtual machine's display (QEMU, Proxmox)."),
    ("audiocapturemode", "Record from this computer: programs there hear your microphone, for calls and dictation."),
    ("audioqualitymode", "Adjust to the connection: better sound on fast connections, lighter on slow ones.\nHigh: always the best quality, using more bandwidth."),
    ("audiooutputdevice", "The speakers or headset here that play the remote sound.\nLeave empty for this computer's default output."),
    ("audioinputdevice", "The microphone here the remote computer hears.\nLeave empty for this computer's default microphone."),
    ("rustytsc audio latency", "The most the sound is held back, so short network hiccups don't cut it.\nWhile the network is steady it holds less; raise it if sound crackles or drops."),
    ("rustytsc audio delay", "Windows sends the sound before the video it goes with, and doesn't wait for it.\nIf the sound comes before people's lips move, raise this until they match."),
    ("rustytsc audio backend", "rustytsc's player: rustytsc plays the sound itself, keeping it in step with the picture.\nFreeRDP's PulseAudio output: FreeRDP's own player; try it if sound misbehaves."),
    ("keyboardhook", "On this computer: shortcuts such as Alt+Tab and the Windows key act here.\nOn the remote computer: they go to the remote computer.\nOnly when using the full screen: they go to the remote computer in full screen, and act here in a window."),
    ("disable ctrl+alt+del", "On: the remote sign-in screen comes up without pressing Ctrl+Alt+Del first.\nOff: you press Ctrl+Alt+Del (Ctrl+Alt+End in a session) when the remote computer asks."),
    ("rustytsc keyboard layout", "Tells the remote computer which keyboard layout you type on, such as 0x409 for US English or 0x40C for French.\n0 keeps whatever the remote account is set to use."),
    ("rustytsc keyboard type", "IBM enhanced (101/102 keys): an ordinary keyboard; almost everyone wants this."),
    ("rustytsc keyboard subtype", "A number some special keyboards need; 0 for almost all keyboards.\nOnly change it if your keyboard's maker says so."),
    ("rustytsc keyboard function keys", "How many function keys (F1, F2, ...) your keyboard has; usually 12.\nRarely matters."),
    ("rustytsc unicode input", "On: characters that no key makes, such as from an emoji picker or input method, reach the remote computer.\nOff: only real key presses are sent."),
    ("redirectprinters", "On: your printers here appear on the remote computer, so its programs can print to them.\nOff: the remote computer only sees its own printers."),
    ("disableprinterredirection", "On: printers are never shared, whatever the Printers switch says.\nOff: the Printers switch decides."),
    ("redirectclipboard", "On: copy on one computer and paste on the other, both ways: text, pictures and files.\nOff: each computer keeps its own clipboard."),
    ("disableclipboardredirection", "On: the clipboard is never shared, whatever the Clipboard switch says.\nOff: the Clipboard switch decides."),
    ("redirectsmartcards", "On: a smart card in a reader here can be used to sign in and sign things on the remote computer."),
    ("redirectwebauthn", "On: websites and programs on the remote computer can use your security key or passkey here to sign you in."),
    ("drivestoredirect", "Pick folders or drives here that the remote computer can open, shown there under This PC.\nNone chosen: nothing is shared. All drives: everything you can reach here."),
    ("redirectdrives", "On: every drive is shared (from older connection files).\nOff: only the drives chosen above are shared."),
    ("camerastoredirect", "Pick cameras here that programs on the remote computer can use, for video calls.\nNone chosen: the remote computer sees no camera from here."),
    ("usbdevicestoredirect", "Pick USB devices here to hand over to the remote computer, which then uses them as if plugged into it.\nWhile handed over, this computer can't use them."),
    ("devicestoredirect", "Pick media players, phones and similar devices the remote computer can use.\nNone chosen: none are shared."),
    ("redirectcomports", "On: serial (COM) ports here are usable from the remote computer, for older devices and adapters."),
    ("redirectposdevices", "On: barcode scanners, receipt printers and cash drawers here are usable from the remote computer."),
    ("redirectlocation", "On: the remote computer learns where you are, for maps and other location-aware programs."),
    ("rustytsc location", "The position to report when Location is on, as latitude,longitude (and altitude if you like), such as 45.5,-73.6.\nLeave empty to report none."),
    ("redirectdirectx", "On: the remote computer may hand some DirectX graphics work to this computer.\nOff: it does all its graphics itself."),
    ("encode redirected video capture", "On: camera video is compressed before it is sent, which uses much less bandwidth.\nOff: it is sent uncompressed, sharper but very heavy."),
    ("redirected video capture encoding quality", "High compression: the lightest video, softer picture.\nHigh quality: the sharpest video, using the most bandwidth."),
    // Experience.
    ("connection type", "Detect connection quality automatically: the visual effects follow how fast the connection turns out to be.\nModem (56 kbps): almost all effects off, for the slowest links.\nLow-speed broadband (256 kbps - 2 Mbps): most effects off.\nSatellite (2 Mbps - 16 Mbps with high latency): fewer effects, tuned for slow round trips.\nHigh-speed broadband (2 Mbps - 10 Mbps): most effects on.\nWAN (10 Mbps or higher with high latency): all effects on, tuned for slow round trips.\nLAN (10 Mbps or higher): all effects on."),
    ("disable wallpaper", "On: you see the remote desktop's background picture.\nOff: a plain colour instead, which redraws faster on slow connections."),
    ("allow font smoothing", "On: text on the remote computer has smooth edges.\nOff: text edges look jagged, but use a little less bandwidth."),
    ("allow desktop composition", "On: transparent windows, shadows and other effects on the remote computer.\nOff: a plainer look that is lighter on the connection."),
    ("disable full window drag", "On: windows show their contents while you move or resize them.\nOff: only an outline moves until you let go, lighter on slow connections."),
    ("disable menu anims", "On: menus and windows fade and slide as they open and close.\nOff: they appear at once, which feels quicker on slow connections."),
    ("disable themes", "On: windows and buttons look as they normally do on the remote computer.\nOff: a plain classic look that redraws faster."),
    ("disable cursor setting", "On: the remote pointer has its shadow and the text cursor blinks.\nOff: no shadow and a steady text cursor, slightly lighter on the connection."),
    ("bitmapcachepersistenable", "On: pictures the remote computer sent are kept on this computer, so later sessions redraw faster.\nOff: nothing is kept between sessions."),
    ("bitmapcachesize", "How much memory may hold pictures the remote computer already sent, in kilobytes.\nMore can redraw faster; the default suits almost everyone."),
    ("networkautodetect", "On: the connection is measured and the visual effects adjust to it.\nOff: the connection speed chosen above is used as given."),
    ("bandwidthautodetect", "On: bandwidth is measured while connecting, which helps the remote computer pick its picture quality."),
    ("compression", "Off: data is sent as is, which can be quicker on fast networks.\nOn: data is compressed, using less bandwidth on slow ones."),
    ("videoplaybackmode", "On: videos playing on the remote computer are sent as video, which is smoother and lighter.\nOff: they are sent as a stream of redrawn pictures."),
    ("autoreconnection enabled", "On: if the network drops briefly, the session tries to reconnect by itself and you carry on where you were.\nOff: the session ends when the connection drops."),
    ("autoreconnect max retries", "How many times to try reconnecting after a drop before giving up.\nEach try takes a few seconds."),
    ("enableworkspacereconnect", "On: reconnecting brings back all the RemoteApp programs from the same workspace together.\nOff: each reconnects on its own."),
    // Advanced.
    ("authentication level", "Connect and don't warn me: connects even if the computer's identity can't be checked (risky).\nWarn me: asks you first, showing the certificate.\nDo not connect: refuses unless the identity checks out."),
    ("rustytsc certificate fingerprints", "Certificates listed here are accepted without asking, such as a computer's self-signed one you have checked.\nWrite each as sha256: followed by its fingerprint, separated by commas."),
    ("kdcproxyname", "If your network signs you in with Kerberos and the sign-in server isn't reachable from here, give the HTTPS proxy your administrator provides.\nLeave empty otherwise."),
    ("rustytsc kerberos realm", "The Kerberos realm your account belongs to, usually your domain in capitals, such as EXAMPLE.COM.\nLeave empty to use this computer's Kerberos settings."),
    ("rustytsc kerberos kdc", "The Kerberos sign-in server to ask, such as https://kdc.example.com/KdcProxy.\nLeave empty to use this computer's Kerberos settings."),
    ("rustytsc kerberos cache", "Where the Kerberos tickets are kept, such as FILE:/tmp/krb5cc_1000, if you signed in with kinit.\nLeave empty for this computer's usual place."),
    ("rustytsc kerberos keytab", "A keytab file that signs you in without typing a password, as services do.\nLeave empty to sign in with a password."),
    ("rustytsc kerberos armor", "A ticket cache that protects the Kerberos sign-in itself (FAST), if your domain requires it.\nLeave empty otherwise."),
    ("rustytsc kerberos lifetime", "How long a new Kerberos ticket lasts, such as 10h.\nLeave empty for the domain's usual length."),
    ("rustytsc kerberos start time", "When a new Kerberos ticket starts being valid, if not right away.\nLeave empty for now."),
    ("rustytsc kerberos renewable lifetime", "How long a Kerberos ticket can keep being renewed without signing in again, such as 7d.\nLeave empty for the domain's usual length."),
    // RD Gateway.
    ("gatewayusagemethod", "Don't use an RD Gateway server: connect straight to the computer.\nAlways use this RD Gateway server: always go through the gateway below, as needed from outside a company network.\nUse it if a direct connection fails: try directly first, then the gateway. Choose this to reach computers on your own network without it.\nDetect the settings automatically: use the gateway your company's settings name.\nDon't use an RD Gateway server (bypass for local addresses): connect straight to the computer too. Windows writes this when no gateway is used and its box for local addresses is ticked."),
    ("gatewayhostname", "The name of the RD Gateway server your company gives you, such as gateway.example.com.\nAll the connection's traffic passes through it."),
    ("gatewaycredentialssource", "Allow me to select later: you are asked when connecting.\nAsk for password (NTLM): sign in to the gateway with a user name and password.\nUse my local credentials: use the account you are signed in with here.\nBasic: a user name and password sent in the simplest way; only over encrypted links.\nCookie: a token your company's sign-in page provides."),
    ("gatewayprofileusagemethod", "Use the default settings: the gateway settings your company provides.\nUse these settings: the gateway settings on this page."),
    ("promptcredentialonce", "On: the password you give the gateway also signs you in to the computer, so you type it once.\nOff: you sign in to each separately."),
    ("use redirection server name", "On: when a connection broker sends you to another computer, connect to it by name.\nOff: connect by the address the broker gives."),
    ("rdgiskdcproxy", "On: Kerberos sign-ins go through the gateway too, when the sign-in server isn't reachable directly.\nOff: they don't."),
    ("rustytsc gateway http", "On: reach the gateway over HTTPS, as almost all gateways expect."),
    ("rustytsc gateway websocket", "On: reach the gateway through a WebSocket, which some gateways and proxies prefer."),
    ("rustytsc gateway rpc", "On: reach very old gateways (Windows Server 2008 era) their way.\nOff: don't; newer gateways don't need it."),
    ("rustytsc gateway udp", "On: use the faster UDP path through the gateway when it offers one. This is new and hasn't been tried with a real gateway yet.\nOff: everything goes over the regular connection."),
    ("gatewaybrokeringtype", "On: the gateway's broker picks which computer you land on.\nOff: you connect to the computer named on the General page. Leave it as your connection file has it."),
    // RemoteApp.
    ("remoteapplicationmode", "On: only one program runs, in its own windows on your desktop, as if it were installed here.\nOff: the whole remote desktop is shown."),
    ("remoteapplicationprogram", "The program to run, as published on the server (||name) or its full path there.\nYour administrator can tell you which."),
    ("remoteapplicationcmdline", "Extra words passed to the program when it starts, such as a file name or an option.\nLeave empty for none."),
    ("remoteapplicationname", "A friendly name shown while the program starts.\nIt doesn't change which program runs."),
    ("remoteapplicationfile", "A file on the remote computer the program opens as it starts.\nLeave empty to just start the program."),
    ("remoteapplicationexpandcmdline", "On: %VARIABLES% in the arguments are filled in on the remote computer, such as %USERPROFILE% becoming your folder there.\nOff: they are filled in here, or not at all."),
    ("remoteapplicationexpandworkingdir", "On: %VARIABLES% in the working folder are filled in on the remote computer.\nOff: they are filled in here, or not at all."),
    ("remoteapplicationguid", "The published program's ID, from your company's RemoteApp list.\nUsually filled in for you."),
    ("disableremoteappcapscheck", "On: start the program even if the remote computer doesn't say it can run single programs.\nOff: refuse if it doesn't say so."),
    ("remoteappmousemoveinject", "On: moving the pointer over a program's windows is sent as real mouse moves, which some programs need for hover effects.\nOff: the usual way."),
    // Security.
    ("enablecredsspsupport", "On: you sign in before the remote session starts, which is safer and what most computers require.\nOff: you sign in on the remote computer's own sign-in screen."),
    ("negotiate security layer", "Negotiate: agree with the remote computer on the safest protection both support.\nDon't negotiate: start straight away with the strongest protection turned on under Protocols, for computers that mishandle the negotiation."),
    ("enablerdsaadauth", "On: sign in with your Microsoft Entra ID (work or school) account, through Microsoft's sign-in page.\nOff: sign in with a user name and password the usual way."),
    ("targetisaadjoined", "On: the remote computer is joined to Microsoft Entra ID, so it is named and signed in to that way."),
    ("restricted administrative mode", "On: your password stays here; you sign in as an administrator without the remote computer receiving it. Things that need your password there (network shares) won't work.\nOff: you sign in normally."),
    ("redirectedauthentication", "On: your password stays here, but the remote computer can still reach network resources as you (Remote Credential Guard).\nOff: you sign in normally."),
    ("public mode", "On: nothing is remembered on this computer: no passwords, no certificate answers, no recent computers. For shared or public computers.\nOff: this computer remembers them."),
    ("disableconnectionsharing", "On: this connection always runs on its own, apart from others to the same computer.\nOff: it may share with another connection to the same computer."),
    ("rustytsc authentication packages", "Which sign-in methods may be used, such as kerberos, or !ntlm to refuse the older NTLM.\nLeave empty to allow the usual ones."),
    ("rustytsc nla", "On: you may sign in before the session starts (Network Level Authentication), which is safer."),
    ("rustytsc tls", "On: the connection may be encrypted with TLS, the usual protection."),
    ("rustytsc rdp security", "On: the old RDP encryption may be used, for very old computers that have nothing better; it is easy to break, and someone in between could force it.\nOff: it isn't offered, so connections use TLS or NLA."),
    ("rustytsc extended nla", "On: the remote computer can say right away whether you may sign in, before the session starts."),
    ("rustytsc rdstls", "On: a connection broker can sign you in with credentials it provides."),
    ("rustytsc tls min version", "TLS 1.0: accept even very old encryption, for old computers.\nTLS 1.2: accept only modern encryption, as most computers have.\nTLS 1.3: accept only the newest encryption."),
    ("rustytsc tls max version", "The newest both sides have: use the best encryption both computers support.\nTLS 1.1: go no newer than TLS 1.1, for a computer that fails with newer ones."),
    ("rustytsc tls security level", "How strict to be about encryption keys and methods: 0 accepts anything, 1 or 2 refuse weak ones, higher refuses more.\nLower it only to reach an old computer that fails otherwise."),
    // Network.
    ("rustytsc tcp only", "On: everything goes over the regular connection.\nOff: the faster UDP path is used when the remote computer offers it; turn this on if a firewall blocks UDP."),
    ("rustytsc udp input", "On: the keyboard and mouse use the UDP path too, with Windows 11 or Windows Server 2022 (23H2) and later. This is experimental: where the network loses packets, as Wi-Fi can, typing may lag more than with this off.\nOff: they go over the regular connection."),
    ("rustytsc connect timeout", "How long to wait for the remote computer to answer before giving up, in milliseconds.\nRaise it for slow or far away networks."),
    ("rustytsc ack timeout", "How long data may go unanswered before the connection counts as lost, in milliseconds.\nRaise it on networks with long pauses."),
    ("rustytsc keepalive", "On: an idle connection is checked now and then, so a dead one is noticed and kept alive through routers."),
    ("rustytsc keepalive delay", "How long the connection may sit idle before the first check, in seconds.\nShorter keeps it alive through routers that drop quiet connections."),
    ("rustytsc keepalive interval", "Time between checks once they have started, in seconds."),
    ("rustytsc keepalive retries", "How many checks may go unanswered before the connection counts as lost.\nMore rides out longer network hiccups."),
    ("rustytsc proxy type", "HTTP: go through a web proxy, as some company networks require.\nSOCKS5: go through a SOCKS proxy, such as an SSH tunnel."),
    ("rustytsc proxy host", "The proxy's name or address, such as proxy.example.com.\nYour network's settings or administrator give it."),
    ("rustytsc proxy port", "The proxy's port, such as 3128 for a web proxy or 1080 for SOCKS."),
    ("rustytsc proxy user", "Your user name for the proxy, if it asks you to sign in.\nLeave empty if it doesn't."),
    ("rustytsc client name", "The name the remote computer sees for this computer, such as in its session list and for printers (15 characters at most).\nLeave empty to use this computer's own name."),
    // Graphics.
    ("rustytsc renderer", "GPU (EGL/GLES), CPU if that fails: draw with the graphics card, smoother and lighter on the processor.\nCPU (shared memory): draw with the processor; try it if the picture flickers or shows wrong colours."),
    ("rustytsc decoder", "VA-API: decode video on Intel or AMD graphics.\nSoftware: decode with the processor, slowest but always works."),
    ("rustytsc graphics pipeline", "On: the remote computer can use its modern, smoother ways of sending the picture, such as video compression.\nOff: only the older picture formats, for computers that misbehave with the new ones."),
    ("rustytsc guided colour", "On: where H.264 video carries one colour for every four pixels, each pixel takes its colour from the neighbours that are as bright as it is, so coloured text and thin lines keep their own colour. A little more work for the graphics card. Video with full colour is left as it is.\nOff: the colours are spread over their pixels the plain way, which leaves a fringe around coloured text."),
    ("rustytsc gpu video", "On: video the graphics card has decoded is shown from its own memory, which takes less work and time for each picture. This is experimental: if the picture looks wrong, turn it off. Where the driver can't, pictures are copied as with this off.\nOff: each picture is copied to memory and back."),
    ("rustytsc h264", "On: the remote computer may send the screen as video, which is smooth and light on bandwidth.\nOff: it sends pictures instead."),
    ("rustytsc avc444", "On: video keeps full colour detail, so small and coloured text stays crisp.\nOff: lighter video, with slightly softer colour edges."),
    ("rustytsc avc444v2", "On: the newer, more efficient form of full-colour video may be used."),
    ("rustytsc progressive", "On: pictures come blurry first and sharpen as more arrives, so slow connections feel quicker.\nOff: pictures come complete."),
    ("rustytsc progressive v2", "On: the newer form of progressive pictures may be used."),
    ("rustytsc remotefx", "On: the older RemoteFX picture format may be used, mainly when the graphics pipeline is off; some old computers look better with it."),
    ("rustytsc planar", "On: a format for exact, lossless pictures with few colours (text, icons) may be used."),
    ("rustytsc nscodec", "On: an older picture format may be used when the modern graphics are off."),
    ("rustytsc small cache", "On: fewer pictures are kept for redrawing (about 64 MB here at most), for computers short of memory; more is sent again.\nOff: up to about 100 MB of pictures are kept, so less is sent again and redrawing is quicker."),
    ("rustytsc thin client", "On: the remote computer is asked to send the simplest pictures, sparing this computer's processor.\nOff: the usual pictures."),
    ("rustytsc frame acknowledge", "How many screen updates the remote computer may send before this computer has shown them.\nLower keeps the picture more up to date on slow computers; 0 means no limit."),
    ("rustytsc suppress output", "On: while the window is minimized or hidden, or its tab isn't shown, the remote computer stops sending the picture, saving bandwidth."),
    // Diagnostics.
    ("rustytsc debug", "Extra detail written to the session's log, for reporting problems: clip, audio, stats, window, frames, rail, host, cursor or vnc, separated by commas.\nLeave empty for normal logging."),
    ("rustytsc log level", "FreeRDP's default: warnings and errors.\nTrace: everything, very large logs."),
    ("rustytsc log filter", "Turns up the detail for chosen parts of FreeRDP only, such as com.freerdp.channels.rdpsnd.*:DEBUG for sound.\nLeave empty for none."),
    // VNC's picture and sign-in.
    ("vnc quality", "Automatic: exact while the picture arrives in time. On a slow connection, photos and video come as JPEG, of a lower quality the slower it is, and exact again once there is time for it.\nExact: every pixel is the remote computer's own; text stays sharp. Best on a local network.\nJPEG: photos and video are sent as JPEG pictures, which takes much less bandwidth and blurs fine detail, more so the lower the quality. Text and plain areas usually stay exact.\nOnly servers that have the Tight encoding do this; with others the picture stays exact."),
    ("vnc repair", "On: when the picture stands still, the parts that came as JPEG are asked for again and shown as the remote computer has them, a part at a time.\nOff: what came as JPEG stays as it came until that part of the desktop changes, which uses less data on a metered connection."),
    ("vnc local cursor", "On: this computer draws the pointer, in the shape the remote computer gives it, so it moves without delay.\nOff: the remote computer draws its pointer into the picture; it lags a little, and you see it move when someone else moves it."),
    ("vnc compression", "The server's own: the server decides.\n0 (none): the least work for the server and the most bandwidth.\n9 (the smallest): the least bandwidth and the most work for the server.\nServers that have no such setting ignore it."),
    ("vnc encoding", "Automatic: Tight first, then ZRLE, Hextile and the others, which suits nearly every server.\nTight, ZRLE, Hextile, Raw: that one is asked for first; a server that doesn't have it uses another. Raw sends every pixel as it is: only for a very fast network and a slow server.\nH.264: video's way of packing a picture, from a server that has it (wayvnc, for one). Far less bandwidth for a picture that moves; text and lines are less sharp than with the others."),
    ("vnc security", "Use it when the server has it: connects to any server. When the session isn't encrypted, or the server doesn't show who it is, you are told before you type a password.\nRequire it: a server that would leave the session unencrypted isn't connected to.\nRequire it, with a server that shows who it is: also needs a certificate or a server key, which you are asked about the first time when nothing vouches for it."),
    ("vnc allow none", "On: a server that asks for no password at all is connected to.\nOff: such a server is refused, so a missing password is noticed."),
    ("vnc heads", "For a virtual machine that shows each of its screens on a port of its own, as QEMU does: type the ports of the screens after the first, from left to right, such as 5901, 5902.\nThe screens then show as one desktop, side by side, with one pointer and one keyboard; with all monitors on, each screen fills a monitor.\nLeave empty for a computer with one port."),
    ("vnc heads tablets", "Only matters with ports of other screens above.\nOff: the machine has one pointer device for all its screens, as most do. The pointer then moves in steps of as many pixels as there are screens.\nOn: the machine has a tablet for each screen, and its system keeps each tablet to its screen. The pointer is exact."),
    ("rustytsc log file", "Write the log to this file instead of the session's usual log.\nLeave empty for the usual place."),
];

/// Why a setting matters for security, for the warning icon beside it and its tooltip:
/// what someone could do, or what is exposed, with the risky choice.
pub fn risk(key: &str) -> Option<&'static str> {
    RISKS.iter().find(|(k, _)| k.eq_ignore_ascii_case(key.trim())).map(|(_, t)| *t)
}

const RISKS: &[(&str, &str)] = &[
    // Who you are talking to.
    ("authentication level", "\"Connect and don't warn me\" connects to whatever answers, even an impostor that then receives your password and sees everything you do."),
    ("rustytsc certificate fingerprints", "A certificate listed here is trusted without asking. List only fingerprints you have checked with the computer's owner."),
    ("negotiate security layer", "\"Don't negotiate\" skips the check that both sides agree on the protection, for old computers only."),
    ("enablecredsspsupport", "Off: you sign in on the remote screen, so the computer shows its sign-in screen to anyone who connects, and its identity is checked less."),
    ("rustytsc nla", "Off: you sign in on the remote screen, so the computer shows its sign-in screen to anyone who connects, and its identity is checked less."),
    ("rustytsc tls", "Off: the usual encryption isn't offered, leaving only weaker kinds."),
    ("rustytsc rdp security", "On: the old RDP encryption can be broken, and someone between you and the computer could force the connection down to it."),
    ("rustytsc tls min version", "TLS 1.0 and 1.1 have known weaknesses; accept them only for an old computer that has nothing newer."),
    ("rustytsc tls security level", "0 accepts weak keys and methods that someone between you and the computer could break."),
    ("rustytsc authentication packages", "Allowing NTLM lets an impostor capture a form of your password it can try to crack; \"!ntlm\" refuses it."),
    ("vnc security", "\"Use it when the server has it\": with a server that has no encryption, anyone on the network between you and it can see the screen and what you type, and change it; with some servers a weak password can be worked out from the sign-in."),
    ("vnc heads", "The password that signs you in to the first screen is also offered to these ports of the same computer."),
    ("vnc allow none", "On: nothing checks who connects, so anyone who can reach the server can use it, and nothing is encrypted unless the server uses TLS. Only for a server on a network you trust."),
    // Your password.
    ("prompt for credentials", "Off: a saved password signs in by itself, so anyone using this computer as you can open the session."),
    ("gatewaycredentialssource", "\"Basic\" sends the gateway your password in a simple form; safe only over the encrypted connection to a gateway you trust."),
    ("promptcredentialonce", "On: the gateway's password is also sent to the computer, so both must be trusted with it."),
    ("rustytsc kerberos keytab", "A keytab signs in without a password: anyone who can read the file can sign in as you. Keep it private."),
    ("public mode", "Off: passwords and certificate decisions are kept on this computer; turn it on when others use this computer."),
    // What the remote computer reaches here.
    ("redirectclipboard", "On: programs on the remote computer can read whatever you copy here, passwords included, and put text and files on your clipboard."),
    ("drivestoredirect", "Programs on the remote computer, and anyone else signed in to it as an administrator, can read, change and delete files in the shared folders."),
    ("redirectdrives", "On: programs on the remote computer can read, change and delete files on every drive here."),
    ("usbdevicestoredirect", "A device handed over is fully under the remote computer's control, which could, for example, read a USB stick's files or type with a keyboard."),
    ("redirectsmartcards", "On: the remote computer can use your smart card to sign as you while it is in the reader and unlocked."),
    ("redirectwebauthn", "On: the remote computer can ask your security key or passkey to sign you in to sites; check what you approve."),
    ("camerastoredirect", "Programs on the remote computer can turn on and watch the chosen cameras."),
    ("audiocapturemode", "\"Record from this computer\": programs on the remote computer can listen to your microphone."),
    ("redirectlocation", "On: programs on the remote computer learn where you are."),
    ("rustytsc log level", "Trace and Debug logs can hold details of your session, such as clipboard contents; delete them after sharing."),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Widget, SETTINGS};

    /// Every setting the editor shows has a tip of its own (not its one-line help), and
    /// a switch's or list's says what at least one choice does.
    #[test]
    fn every_shown_setting_explains_its_choices() {
        let mut problems = Vec::new();
        for s in SETTINGS.iter().filter(|s| !matches!(s.widget, Widget::Hidden | Widget::Part)) {
            let Some(t) = tip(s.key) else {
                problems.push(format!("{}: no tip", s.key));
                continue;
            };
            if t.trim() == s.help.trim() {
                problems.push(format!("{}: the tip repeats the help", s.key));
            }
            // A line per choice only where it says more than the choice's name, but at
            // least one, and each names a real choice.
            let names: Vec<&str> = match s.widget {
                Widget::Switch | Widget::ShownSwitch => vec!["On", "Off"],
                Widget::Choice(opts) => opts.iter().map(|(_, l)| *l).collect(),
                Widget::Words(opts) => opts.iter().map(|(_, l)| *l).collect(),
                Widget::Protocol => crate::catalog::Protocol::ALL.iter().map(|p| p.label()).collect(),
                _ => continue,
            };
            let named = t.lines().filter(|l| names.iter().any(|n| l.starts_with(&format!("{n}:")))).count();
            if named == 0 {
                problems.push(format!("{}: says what no choice does", s.key));
            }
        }
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn every_tip_is_for_a_setting() {
        for (k, _) in TIPS {
            assert!(crate::catalog::find(k).is_some(), "a tip for {k}, which isn't in the catalog");
        }
    }

    #[test]
    fn every_risk_is_for_a_shown_setting() {
        use crate::catalog::{Widget, find};
        for (k, _) in RISKS {
            let s = find(k).unwrap_or_else(|| panic!("a risk for {k}, which isn't in the catalog"));
            assert!(!matches!(s.widget, Widget::Hidden | Widget::Part), "{k} isn't shown");
        }
    }
}
