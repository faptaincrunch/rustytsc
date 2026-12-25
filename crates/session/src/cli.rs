//! The command line: mstsc's switches in mstsc's style, ours in GNU style.
//!
//! - **mstsc's switches** (`/v:host`, `/f`, `/w:1600`, ...) are written as mstsc takes
//!   them: a `/` (or `-`), a name in any case, and a value after a colon.
//! - **Ours** (`--tcp-only`, `--allow=clipboard`, ...) are GNU long options: `--name`,
//!   `--name=value` or `--name value`, names in lower case.
//! - Anything else is the connection file. So is an argument that starts with `/` but is
//!   a path (its name part has a `/` or `.`, which no switch has), and everything after
//!   `--`.
//!
//! These replace the environment variables earlier builds read (`RUSTYTSC_RENDERER`,
//! ...): a setting a stray shell variable could change is now always on the command
//! line. One stays: `RUSTYTSC_DEBUG` adds `--debug` topics (see `crate::flags`), for
//! sessions the launcher starts, which take no switches of the user's; it only adds log
//! lines, and the session logs which topics came from it.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use rdpfile::trust::Redirection;

/// `--debug` topics.
pub const DEBUG_TOPICS: [&str; 11] = ["compare", "original-decode", "clip", "audio", "stats", "window", "frames", "rail", "host", "cursor", "vnc"];

/// FreeRDP's log levels, for `--log-level`.
const LOG_LEVELS: [&str; 7] = ["trace", "debug", "info", "warn", "error", "fatal", "off"];

/// `--renderer`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Renderer {
    /// EGL/GLES, falling back to shm if it can't be set up.
    #[default]
    Gpu,
    /// The picture drawn on the CPU, into shm buffers: FreeRDP's own drawing, or a
    /// module's steps run on our copy of the desktop (`desktop.rs`).
    Shm,
}

/// `--audio-backend`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioBackend {
    /// Our player (`crates/audio`).
    #[default]
    Native,
    /// FreeRDP's own PulseAudio backend, to compare.
    Freerdp,
}

/// What the command line asked for. Every field is "not given" by default, so the
/// `.rdp` file (or mstsc's defaults) decide.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options {
    pub file: Option<PathBuf>,
    // mstsc's switches.
    /// `/v:` target, overrides the file's `full address`.
    pub server: Option<String>,
    pub gateway: Option<String>,
    pub admin: bool,
    pub fullscreen: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Don't store credentials or certificate decisions on this machine.
    pub public: bool,
    pub span: bool,
    pub multimon: bool,
    /// Always ask for credentials, even if some are saved.
    pub prompt: bool,
    pub restricted_admin: bool,
    pub remote_guard: bool,
    /// `/l`: list the local monitors and their IDs, then exit.
    pub list: bool,
    pub help: bool,

    // Ours: the file and trust.
    pub trust_file: bool,
    /// Shown in a tab of the app (with `--host-fd`): windowed on one monitor whatever
    /// the file says (not full screen, not several monitors).
    pub host_tab: bool,
    /// Don't ask before connecting an untrusted file (it stays restricted).
    pub connect_untrusted: bool,
    /// Redirections to keep from an untrusted file (`--allow=clipboard,drives`).
    pub allow: Vec<Redirection>,
    /// `--set`: `.rdp` lines that override the file (or make one), in order.
    pub set: Vec<String>,
    /// `--location=LAT,LON[,ALT]`: send this position when the remote asks (location
    /// redirection on): degrees, and metres above sea level.
    pub location: Option<(f64, f64, i32)>,
    /// `--check`: show what the file and switches would do, then exit.
    pub check: bool,
    /// `--forget`: remove the saved credentials for the target (and its gateway), then exit.
    pub forget: bool,
    // Ours: sign-in.
    pub user: Option<String>,
    pub domain: Option<String>,
    /// `--cert-fingerprint`: certificates to accept without asking, `sha256:aa:bb:...`.
    pub cert_fingerprints: Vec<String>,
    /// The window's title is a file's own that isn't trusted (`rustytsc title`): it is
    /// shown after the computer's name, not in its place.
    pub title_untrusted: bool,
    // Ours: connection and media.
    /// `--tcp-only`: decline the server's reliable UDP tunnel.
    pub tcp_only: bool,
    /// `--udp-input`: keyboard and mouse over the UDP tunnel too (not with `--tcp-only`).
    pub udp_input: bool,
    /// `--gpu-video`: put H.264 pictures together on the GPU, decoded ones left there.
    pub gpu_video: bool,
    /// `--audio-latency=<ms>`: the most the remote audio jitter buffer holds (20..=1000; it
    /// adapts below that).
    pub audio_latency: Option<u32>,
    /// `--audio-delay=<ms>`: the least time from the sound arriving to it being heard
    /// (0..=1000), to line it up with pictures that come later (Windows doesn't).
    pub audio_delay: Option<u32>,
    pub audio_backend: AudioBackend,
    pub renderer: Renderer,
    /// `--decoder`: `None` tries NVDEC, VA-API, then software.
    pub decoder: Option<media::Backend>,
    // Ours: the window.
    pub title: Option<String>,
    /// `--app`: start this RemoteApp program instead of a desktop, with `--app-args`.
    pub app: Option<String>,
    pub app_args: Option<String>,
    /// `--stats`: open the statistics overlay once connected.
    pub stats: bool,
    // Ours: diagnostics.
    /// `--debug` topics, from [`DEBUG_TOPICS`].
    pub debug: Vec<String>,
    pub log_level: Option<String>,
    pub log_filter: Option<String>,
    pub log_file: Option<PathBuf>,
    pub version: bool,
    /// `--capabilities`: print what this machine offers (for the live test runner) and exit.
    pub capabilities: bool,
    /// `--list-devices`: print the monitors and USB devices the dialog's pickers offer, one
    /// per line, tab-separated, and exit.
    pub list_devices: bool,
    // Ours: the live test runner's (not in the usage text).
    pub credentials_fd: Option<i32>,
    /// `--prompt-fd`: the launcher's socket (crate `promptproto`); prompts go there
    /// instead of the terminal.
    pub prompt_fd: Option<i32>,
    /// `--host-fd`: the rustytsc app shows the session in a tab, over this socket
    /// (crate `hostproto`); no window of our own.
    pub host_fd: Option<i32>,
    pub test_fd: Option<(i32, i32)>,
    /// `--test-drop=tcp:20`, checked by [`crate::testdrop`].
    pub test_drop: Option<String>,
}

impl Options {
    /// Is this `--debug` topic on?
    pub fn debug(&self, topic: &str) -> bool {
        self.debug.iter().any(|t| t == topic)
    }

    /// Prints something and exits without needing a target.
    pub fn exits_early(&self) -> bool {
        self.help || self.version || self.list || self.list_devices || self.capabilities
    }
}

/// Usage text printed for `/?`, `--help` or a bad command line.
pub const USAGE: &str = "\
usage: rustytsc-session [file.rdp] [/v:host[:port]] [switches]

mstsc's switches:
  /v:host[:port]       the remote computer (overrides the file's address)
  /g:gateway[:port]    connect through this RD Gateway
  /f                   start fullscreen
  /w:width /h:height   window and desktop size, both together, 200 to 8192
  /multimon            one remote monitor per local one (fullscreen)
  /span                one remote desktop across all the monitors (fullscreen)
  /l                   list the local monitors and their IDs, then exit
  /admin               connect to the console session
  /public              don't save credentials or certificate decisions
  /prompt              ask for credentials even if the file names a user
  /restrictedAdmin     Restricted Admin mode
  /remoteGuard         Remote Credential Guard
  /?                   this help

The connection file:
  --trust-file             apply the file as written (only for files you made yourself)
  --allow=LIST             redirections to keep from an untrusted file: clipboard, printers,
                           drives, smartcards, webauthn, ports, pos, pnp, usb, cameras,
                           microphone, location
  --connect-untrusted      connect an untrusted file without asking first
  --set=KEY:TYPE:VALUE     override one of the file's settings, as an .rdp line
                           (\"audiomode:i:2\"); repeatable
                           A file can set this program's own options too, as
                           rustytsc keys (\"rustytsc renderer:s:shm\"); these win
  --check                  show what would be used and what the file asks for, then exit
  --location=LAT,LON[,ALT] share this position with the remote (location redirection):
                           degrees, and metres above sea level (\"45.50,-73.57,30\")

Sign-in:
  --user=NAME              the account (DOMAIN\\NAME and NAME@DOMAIN work too)
  --domain=DOMAIN          the account's domain
  --forget                 remove the credentials saved in the keyring for the computer
                           (and its gateway), then exit
  --cert-fingerprint=sha256:HEX
                           accept this server certificate without asking; with it, any
                           other certificate that would need a question is refused,
                           and so is a VNC server that shows neither a certificate
                           nor a key

Connection, sound and picture:
  --fullscreen             start fullscreen (as /f)
  --tcp-only               decline the server's reliable UDP tunnel
  --udp-input              send keyboard and mouse over UDP too, where the server
                           allows it (experimental)
  --gpu-video              keep decoded H.264 on the graphics card instead of copying
                           it through memory (experimental)
  --audio-latency=MS       most remote audio held back, 20 to 1000 (default 150)
  --audio-delay=MS         hold remote sound at least this long, to line it up with
                           the pictures, 0 to 1000 (default 0)
  --audio-backend=native|freerdp
  --renderer=gpu|shm       draw with the GPU (default) or on the CPU
  --decoder=auto|cuda|vaapi|software
                           H.264 decoder (auto: NVDEC, then VA-API, then software)

Window:
  --title=TEXT             the window title
  --app=PROGRAM            start this program as a RemoteApp (a path, or ||alias for a
                           published one) instead of the desktop
  --app-args=TEXT          its command line
  --stats                  open the statistics overlay (Ctrl+Alt+Shift+F12) once connected

Diagnostics:
  --debug=TOPICS           log details: clip, audio, stats, window, frames, rail, host, cursor,
                           vnc (comma-separated); the RUSTYTSC_DEBUG environment
                           variable adds topics the same way
  --log-level=LEVEL        FreeRDP's log level: trace, debug, info, warn, error, fatal, off
  --log-filter=FILTER      FreeRDP's log filter (com.freerdp.channels.rdpsnd:DEBUG,...)
  --log-file=PATH          write the log to this file instead of the terminal
  --list-devices           list the monitors and USB devices to choose from, and exit
  --version                print the version and exit
  --help                   this help";

/// An option of ours, by whether it takes a value.
fn takes_value(name: &str) -> Option<bool> {
    Some(match name {
        "trust-file" | "connect-untrusted" | "check" | "forget" | "fullscreen" | "tcp-only" | "udp-input" | "gpu-video" | "stats" | "version" | "help"
        | "capabilities" | "list-devices" | "host-tab" => false,
        "allow" | "set" | "location" | "user" | "domain" | "cert-fingerprint" | "audio-latency" | "audio-delay" | "audio-backend" | "renderer"
        | "decoder" | "title" | "app" | "app-args" | "debug" | "log-level" | "log-filter" | "log-file" | "credentials-fd" | "test-fd"
        | "test-drop" | "prompt-fd" | "host-fd" => true,
        _ => return None,
    })
}

/// Parse arguments (without the program name). Errors name the bad argument. Needs a
/// file or `/v:` unless it only prints something; `/w` and `/h` must come together and be
/// in 200..=8192 like mstsc's limits.
/// The session's own options a connection file sets (its `rustytsc ...` keys, see
/// [`rdpfile::catalog`]), as arguments to put before the real ones, so the command line
/// wins. The keys only a file you wrote may set (a log file, accepted certificates, a
/// position) are left out unless `trusted`. Empty values and switches set to 0 give
/// nothing.
pub fn file_arguments(file: &rdpfile::RdpFile, trusted: bool) -> Vec<String> {
    use rdpfile::catalog::{Applies, Trust, Widget, PREFIX, SETTINGS};
    let mut out = Vec::new();
    for s in SETTINGS {
        let (Applies::Rustytsc, Some(option), true) = (s.applies, s.option, s.key.starts_with(PREFIX)) else { continue };
        if s.trust == Trust::Trusted && !trusted {
            continue;
        }
        let Some(e) = file.get(s.key) else { continue };
        match s.widget {
            Widget::Switch => {
                if e.int_value().is_some_and(|v| v != 0) {
                    out.push(option.to_string());
                }
            }
            _ if s.ty == rdpfile::ValueType::Int => {
                if let Some(v) = e.int_value() {
                    out.push(format!("{option}={v}"));
                }
            }
            // Lists are comma-separated in the file, one option each on the command line.
            _ if option == "--cert-fingerprint" => {
                out.extend(e.str_value().split(',').map(str::trim).filter(|v| !v.is_empty()).map(|v| format!("{option}={v}")));
            }
            _ => {
                let v = e.str_value().trim();
                if !v.is_empty() {
                    out.push(format!("{option}={v}"));
                }
            }
        }
    }
    out
}

/// Parse the arguments (without the program's name). They needn't be valid UTF-8 (they
/// come from `args_os`): the connection file's name may be anything a path can be, while
/// a switch or its value that isn't valid text is a usage error.
pub fn parse<A: Into<OsString>, I: IntoIterator<Item = A>>(args: I) -> Result<Options, String> {
    let mut o = Options::default();
    let mut args = args.into_iter().map(Into::into);
    let mut only_files = false;
    while let Some(raw) = args.next() {
        let arg = match raw.into_string() {
            Ok(a) => a,
            Err(raw) if only_files || !is_switch(raw.as_bytes()) => {
                file(&mut o, raw)?;
                continue;
            }
            Err(raw) => return Err(format!("an option that isn't valid text: {}", raw.to_string_lossy())),
        };
        if only_files {
            file(&mut o, arg.into())?;
        } else if arg == "--" {
            only_files = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            match takes_value(name) {
                None => return Err(format!("unknown option: --{name}")),
                Some(false) if inline.is_some() => return Err(format!("--{name} takes no value")),
                Some(false) => ours_flag(&mut o, name),
                Some(true) => {
                    let value = match inline {
                        Some(v) => v,
                        None => args
                            .next()
                            .ok_or_else(|| format!("--{name} needs a value"))?
                            .into_string()
                            .map_err(|v| format!("--{name}: the value isn't valid text: {}", v.to_string_lossy()))?,
                    };
                    if value.is_empty() {
                        return Err(format!("--{name} needs a value"));
                    }
                    ours_value(&mut o, name, &value)?;
                }
            }
        } else if let Some(switch) = arg.strip_prefix('/').or_else(|| arg.strip_prefix('-')) {
            let (name, value) = match switch.split_once(':') {
                Some((n, v)) => (n, Some(v)),
                None => (switch, None),
            };
            if !is_switch(arg.as_bytes()) {
                file(&mut o, arg.into())?; // an absolute path, not a switch
            } else {
                mstsc(&mut o, &arg, &name.to_ascii_lowercase(), value)?;
            }
        } else {
            file(&mut o, arg.into())?;
        }
    }
    if o.exits_early() {
        return Ok(o);
    }
    if o.width.is_some() != o.height.is_some() {
        return Err("/w and /h must be given together".into());
    }
    if o.app_args.is_some() && o.app.is_none() {
        return Err("--app-args needs --app".into());
    }
    // --location turns location redirection on; the user's own --set still wins.
    if o.location.is_some() {
        o.set.insert(0, "redirectlocation:i:1".to_string());
    }
    // A RemoteApp is the file's RemoteApp settings; the user's own --set still wins.
    if let Some(app) = &o.app {
        let mut lines = vec!["remoteapplicationmode:i:1".to_string(), format!("remoteapplicationprogram:s:{app}")];
        lines.extend(o.app_args.as_ref().map(|a| format!("remoteapplicationcmdline:s:{a}")));
        lines.append(&mut o.set);
        o.set = lines;
    }
    if o.file.is_none() && o.server.is_none() && !o.set.iter().any(|l| l.to_ascii_lowercase().starts_with("full address:")) {
        return Err("give a .rdp file or /v:host".into());
    }
    Ok(o)
}

/// `LAT,LON[,ALT]` in range.
fn position(v: &str) -> Option<(f64, f64, i32)> {
    let parts: Vec<&str> = v.split(',').map(str::trim).collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let lat: f64 = parts[0].parse().ok()?;
    let lon: f64 = parts[1].parse().ok()?;
    let alt: i32 = match parts.get(2) {
        Some(a) => a.parse().ok()?,
        None => 0,
    };
    freerdp::Position { latitude: lat, longitude: lon, altitude: alt }.is_valid().then_some((lat, lon, alt))
}

/// Whether an argument (before `--`) is a switch rather than the connection file: it
/// starts with `-`, or with `/` and its name part (up to a `:`) has no `/` or `.`, which
/// a path's has and no switch's does.
fn is_switch(arg: &[u8]) -> bool {
    match arg.first() {
        Some(b'-') => true,
        Some(b'/') => !arg[1..].split(|&b| b == b':').next().unwrap_or_default().iter().any(|&b| b == b'/' || b == b'.'),
        _ => false,
    }
}

fn file(o: &mut Options, arg: OsString) -> Result<(), String> {
    if o.file.is_some() {
        return Err(format!("more than one connection file: {}", arg.to_string_lossy()));
    }
    o.file = Some(PathBuf::from(arg));
    Ok(())
}

/// One of mstsc's switches; `arg` is as typed, for messages.
fn mstsc(o: &mut Options, arg: &str, name: &str, value: Option<&str>) -> Result<(), String> {
    let need = || match value {
        Some(v) if !v.is_empty() => Ok(v.to_string()),
        _ if name == "h" => Err(format!("{arg} needs a value (for help: --help or /?)")),
        _ => Err(format!("{arg} needs a value")),
    };
    let size = || -> Result<u32, String> {
        let n: u32 = need()?.parse().map_err(|_| format!("{arg}: not a number"))?;
        if (200..=8192).contains(&n) {
            Ok(n)
        } else {
            Err(format!("{arg}: must be between 200 and 8192"))
        }
    };
    let flag = |f: &mut bool| -> Result<(), String> {
        if value.is_some() {
            return Err(format!("{arg} takes no value"));
        }
        *f = true;
        Ok(())
    };
    match name {
        "v" => o.server = Some(need()?),
        "g" => {
            let gateway = need()?;
            if rdpfile::Address::parse(&gateway, crate::bridge::GATEWAY_PORT).is_none() {
                return Err(format!("{arg}: not a gateway's name, with or without a port"));
            }
            o.gateway = Some(gateway);
        }
        "w" => o.width = Some(size()?),
        "h" => o.height = Some(size()?),
        "admin" => flag(&mut o.admin)?,
        "f" => flag(&mut o.fullscreen)?,
        "public" => flag(&mut o.public)?,
        "span" => flag(&mut o.span)?,
        "multimon" => flag(&mut o.multimon)?,
        "prompt" => flag(&mut o.prompt)?,
        "restrictedadmin" => flag(&mut o.restricted_admin)?,
        "remoteguard" => flag(&mut o.remote_guard)?,
        "l" => flag(&mut o.list)?,
        "?" => flag(&mut o.help)?,
        "shadow" | "control" | "noconsentprompt" => {
            return Err(format!("{arg}: shadowing another session isn't supported (FreeRDP has no client for it)"))
        }
        "edit" | "migrate" => return Err(format!("{arg} isn't supported")),
        _ => {
            let hint = takes_value(name).map_or(String::new(), |_| format!(" (did you mean --{name}?)"));
            return Err(format!("unknown option: {arg}{hint}"));
        }
    }
    Ok(())
}

/// One of our options that takes no value.
fn ours_flag(o: &mut Options, name: &str) {
    *match name {
        "trust-file" => &mut o.trust_file,
        "connect-untrusted" => &mut o.connect_untrusted,
        "check" => &mut o.check,
        "forget" => &mut o.forget,
        "fullscreen" => &mut o.fullscreen,
        "tcp-only" => &mut o.tcp_only,
        "udp-input" => &mut o.udp_input,
        "gpu-video" => &mut o.gpu_video,
        "stats" => &mut o.stats,
        "version" => &mut o.version,
        "help" => &mut o.help,
        "capabilities" => &mut o.capabilities,
        "list-devices" => &mut o.list_devices,
        "host-tab" => &mut o.host_tab,
        _ => unreachable!("takes_value lists {name} as a flag"),
    } = true;
}

/// One of our options with its (non-empty) value.
fn ours_value(o: &mut Options, name: &str, v: &str) -> Result<(), String> {
    let bad = |what: &str| format!("--{name}={v}: {what}");
    let fd = |s: &str| -> Result<i32, String> {
        s.trim().parse::<i32>().ok().filter(|n| *n >= 3).ok_or_else(|| bad("not a descriptor number (3 or more)"))
    };
    match name {
        "allow" => {
            for name in v.split(',') {
                let name = name.trim().to_ascii_lowercase();
                let r = Redirection::from_name(&name);
                o.allow.push(r.ok_or_else(|| format!("--allow: unknown redirection {name}"))?);
            }
        }
        "set" => o.set.push(rdp_line(v).map_err(|e| bad(&e))?),
        "location" => o.location = Some(position(v).ok_or_else(|| bad("expected LAT,LON or LAT,LON,ALT: latitude -90 to 90, longitude -180 to 180, altitude in whole metres"))?),
        "user" => o.user = Some(v.to_string()),
        "domain" => o.domain = Some(v.to_string()),
        "cert-fingerprint" => o.cert_fingerprints.push(fingerprint(v).ok_or_else(|| bad("expected sha256: and 64 hex digits"))?),
        "audio-latency" => {
            let ms: u32 = v.parse().map_err(|_| bad("not a number"))?;
            if !(20..=1000).contains(&ms) {
                return Err(bad("must be between 20 and 1000"));
            }
            o.audio_latency = Some(ms);
        }
        "audio-delay" => {
            let ms: u32 = v.parse().map_err(|_| bad("not a number"))?;
            if ms > 1000 {
                return Err(bad("must be between 0 and 1000"));
            }
            o.audio_delay = Some(ms);
        }
        "audio-backend" => {
            o.audio_backend = match v {
                "native" => AudioBackend::Native,
                "freerdp" => AudioBackend::Freerdp,
                _ => return Err(bad("native or freerdp")),
            }
        }
        "renderer" => {
            o.renderer = match v {
                "gpu" => Renderer::Gpu,
                "shm" => Renderer::Shm,
                _ => return Err(bad("gpu or shm")),
            }
        }
        "decoder" => {
            o.decoder = match v {
                "auto" => None,
                "cuda" => Some(media::Backend::Cuda),
                "vaapi" => Some(media::Backend::Vaapi),
                "software" => Some(media::Backend::Software),
                _ => return Err(bad("auto, cuda, vaapi or software")),
            }
        }
        "title" => o.title = Some(v.to_string()),
        "app" | "app-args" if v.chars().any(char::is_control) => return Err(bad("control characters")),
        "app" => o.app = Some(v.to_string()),
        "app-args" => o.app_args = Some(v.to_string()),
        "debug" => {
            for t in v.split(',').map(str::trim) {
                if !DEBUG_TOPICS.contains(&t) {
                    return Err(bad(&format!("unknown topic {t} ({})", DEBUG_TOPICS.join(", "))));
                }
                if !o.debug(t) {
                    o.debug.push(t.to_string());
                }
            }
        }
        "log-level" => {
            let l = v.to_ascii_lowercase();
            if !LOG_LEVELS.contains(&l.as_str()) {
                return Err(bad(&LOG_LEVELS.join(", ")));
            }
            o.log_level = Some(l);
        }
        "log-filter" => o.log_filter = Some(v.to_string()),
        "log-file" => o.log_file = Some(PathBuf::from(v)),
        "credentials-fd" => o.credentials_fd = Some(fd(v)?),
        "prompt-fd" => o.prompt_fd = Some(fd(v)?),
        "host-fd" => o.host_fd = Some(fd(v)?),
        "test-fd" => {
            let (a, b) = v.split_once(',').ok_or_else(|| bad("two descriptors, A,B"))?;
            let (a, b) = (fd(a)?, fd(b)?);
            if a == b {
                return Err(bad("two different descriptors"));
            }
            o.test_fd = Some((a, b));
        }
        "test-drop" => {
            if crate::testdrop::parse(v, 0).is_none() {
                return Err(bad("tcp:SECONDS, udp:SECONDS or silent:SECONDS, 1 to 3600"));
            }
            o.test_drop = Some(v.to_string());
        }
        _ => unreachable!("takes_value lists {name} with a value"),
    }
    Ok(())
}

/// A `--set` value: one well-formed `.rdp` line, returned as written.
fn rdp_line(v: &str) -> Result<String, String> {
    let f = rdpfile::RdpFile::parse_str(v);
    let mut entries = f.entries();
    match (entries.next(), entries.next()) {
        (Some(e), None) => e.value().map(|_| v.to_string()),
        _ => Err("expected one setting as KEY:TYPE:VALUE (s, i or b)".into()),
    }
}

/// A SHA-256 fingerprint as FreeRDP compares them, `sha256:aa:bb:...`, from 64 hex digits
/// with or without the prefix and colons.
fn fingerprint(v: &str) -> Option<String> {
    let hex = v.strip_prefix("sha256:").or_else(|| v.strip_prefix("SHA256:")).unwrap_or(v);
    let digits: String = hex.chars().filter(|c| *c != ':').collect();
    if digits.len() != 64 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let pairs: Vec<String> = digits.to_ascii_lowercase().as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).into_owned()).collect();
    Some(format!("sha256:{}", pairs.join(":")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 2026-12-20 #45 (fix review): every `--` option's text starts in the same
    /// column, as do mstsc's switches' in theirs.
    #[test]
    fn the_help_columns_line_up() {
        for line in USAGE.lines() {
            let (prefix, column) = match line {
                l if l.starts_with("  --") => ("  --", 27),
                l if l.starts_with("  /") => ("  /", 23),
                _ => continue,
            };
            // The text follows two spaces or more (one after an option that fills its
            // column, as `--location`'s); `/w:width /h:height` holds one in its name.
            let gap = line[prefix.len()..].find("  ").or_else(|| line[prefix.len()..].find(' ')).map(|i| i + prefix.len());
            if let Some(gap) = gap {
                let text = line[gap..].trim_start();
                assert_eq!(line.len() - text.len(), column, "{line}");
            }
        }
    }

    #[test]
    fn file_options_come_before_the_command_line() {
        let f = rdpfile::RdpFile::parse_str(
            "rustytsc renderer:s:shm\nrustytsc audio latency:i:300\nrustytsc tcp only:i:1\nrustytsc statistics:i:0\n\
rustytsc title:s:Build box\nrustytsc debug:s:clip,audio\nrustytsc log file:s:/tmp/x.log\n\
rustytsc certificate fingerprints:s:sha256:aa, sha256:bb\nrustytsc decoder:s:\n",
        );
        let untrusted = file_arguments(&f, false);
        assert_eq!(untrusted, ["--title=Build box", "--audio-latency=300", "--tcp-only", "--renderer=shm"]);
        let trusted = file_arguments(&f, true);
        for a in ["--debug=clip,audio", "--log-file=/tmp/x.log", "--cert-fingerprint=sha256:aa", "--cert-fingerprint=sha256:bb"] {
            assert!(trusted.iter().any(|t| t == a), "{a} in {trusted:?}");
        }
        // The command line wins over the file.
        let o = parse(untrusted.into_iter().chain(["--renderer=gpu".to_string(), "/v:h".to_string()])).unwrap();
        assert_eq!((o.renderer, o.audio_latency, o.tcp_only, o.title.as_deref()), (Renderer::Gpu, Some(300), true, Some("Build box")));
    }

    /// Review 2026-12-20 #44: a file name needn't be valid UTF-8; a switch or a value
    /// that isn't is a usage error, not a panic.
    #[test]
    fn arguments_that_arent_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let bad = |b: &[u8]| OsString::from_vec(b.to_vec());
        let o = parse([bad(b"caf\xE9.rdp"), "/f".into()]).unwrap();
        assert_eq!(o.file, Some(PathBuf::from(bad(b"caf\xE9.rdp"))));
        assert_eq!(parse([bad(b"/home/caf\xE9/w.rdp")]).unwrap().file, Some(PathBuf::from(bad(b"/home/caf\xE9/w.rdp"))));
        assert_eq!(parse([OsString::from("--"), bad(b"-caf\xE9.rdp")]).unwrap().file, Some(PathBuf::from(bad(b"-caf\xE9.rdp"))));
        assert!(parse([bad(b"/v:caf\xE9")]).unwrap_err().contains("isn't valid text"));
        assert!(parse([bad(b"--title=caf\xE9"), "/v:h".into()]).unwrap_err().contains("isn't valid text"));
        assert!(parse(["--title".into(), bad(b"caf\xE9"), OsString::from("/v:h")]).unwrap_err().contains("isn't valid text"));
    }

    /// Every session option a file can set is one this parser takes.
    #[test]
    fn every_catalog_option_is_a_session_option() {
        for s in rdpfile::catalog::SETTINGS {
            if let (rdpfile::catalog::Applies::Rustytsc, Some(o)) = (s.applies, s.option) {
                assert!(takes_value(o.trim_start_matches("--")).is_some(), "{o}");
            }
        }
    }

    /// Parse a space-separated command line.
    fn p(s: &str) -> Result<Options, String> {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn mstsc_switches() {
        let o = p("work.rdp /V:host.example:3390 /f /Admin /prompt -public").unwrap();
        assert_eq!(o.file, Some(PathBuf::from("work.rdp")));
        assert_eq!(o.server.as_deref(), Some("host.example:3390"));
        assert!(o.fullscreen && o.admin && o.prompt && o.public);
        assert!(!o.multimon && !o.span && !o.trust_file);
        let o = p("a.rdp /SPAN /multimon /remoteGuard /restrictedAdmin").unwrap();
        assert!(o.multimon && o.span && o.remote_guard && o.restricted_admin);
    }

    #[test]
    fn size_needs_both_and_a_sane_range() {
        let o = p("/v:h /w:1920 /h:1080").unwrap();
        assert_eq!((o.width, o.height), (Some(1920), Some(1080)));
        assert!(p("/v:h /w:1920").is_err());
        assert!(p("/v:h /w:100 /h:100").is_err());
        assert!(p("/v:h /w:abc /h:1080").is_err());
        assert!(p("/v:h -h").unwrap_err().contains("--help"));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(p("").is_err(), "no target");
        assert!(p("/v:").is_err(), "empty value");
        assert!(p("/v:h /bogus").is_err());
        assert!(p("/v:h /admin:yes").is_err(), "flag with a value");
        assert!(p("/v:h --tcp-only=yes").is_err(), "flag with a value");
        assert!(p("a.rdp b.rdp").is_err());
        assert!(p("/v:h --Tcp-Only").is_err(), "our names are lower case");
        assert!(p("/v:h /shadow:3").unwrap_err().contains("shadowing"));
    }

    #[test]
    fn old_spellings_point_to_the_new_ones() {
        assert!(p("/v:h /allow:clipboard").unwrap_err().contains("--allow"));
        assert!(p("/v:h /audio-latency:200").unwrap_err().contains("--audio-latency"));
        assert!(p("/v:h /fullscreen").unwrap_err().contains("--fullscreen"));
        assert!(p("/v:h /help").unwrap_err().contains("--help"));
    }

    #[test]
    fn only_printing_needs_no_target() {
        for s in ["/?", "--help", "--version", "/l", "--capabilities"] {
            assert!(p(s).unwrap().exits_early(), "{s}");
        }
        assert!(p("--check").is_err(), "--check needs something to check");
        assert!(p("a.rdp --check").unwrap().check);
        assert!(p("--forget").is_err(), "--forget needs a computer");
        assert!(p("/v:h --forget").unwrap().forget);
        let o = p("/v:h --app=notepad --app-args=a.txt --set=remoteapplicationmode:i:0").unwrap();
        assert_eq!(o.set, ["remoteapplicationmode:i:1", "remoteapplicationprogram:s:notepad", "remoteapplicationcmdline:s:a.txt", "remoteapplicationmode:i:0"]);
        assert!(p("/v:h --app-args=x").is_err());
    }

    #[test]
    fn paths_and_double_dash() {
        assert_eq!(p("/home/u/work.rdp").unwrap().file, Some(PathBuf::from("/home/u/work.rdp")));
        assert_eq!(p("/tmp/a.rdp /f").unwrap().file, Some(PathBuf::from("/tmp/a.rdp")));
        assert_eq!(p("-- --odd.rdp").unwrap().file, Some(PathBuf::from("--odd.rdp")));
    }

    #[test]
    fn gnu_values_inline_or_next() {
        let o = p("/v:h --audio-latency=250 --title Work --renderer=shm --decoder software").unwrap();
        assert_eq!(o.audio_latency, Some(250));
        assert_eq!(o.title.as_deref(), Some("Work"));
        assert_eq!(o.renderer, Renderer::Shm);
        assert_eq!(o.decoder, Some(media::Backend::Software));
        assert!(p("/v:h --audio-latency=5").is_err());
        assert!(p("/v:h --audio-latency=5000").is_err());
        assert!(p("/v:h --audio-latency").is_err(), "no value left");
        assert!(p("/v:h --audio-latency=").is_err());
        assert_eq!(p("/v:h --audio-delay=350").unwrap().audio_delay, Some(350));
        assert!(p("/v:h --audio-delay=1001").is_err());
        assert!(p("/v:h --renderer=vulkan").is_err());
        assert_eq!(p("/v:h --decoder=auto").unwrap().decoder, None);
        assert_eq!(p("/v:h --audio-backend=freerdp").unwrap().audio_backend, AudioBackend::Freerdp);
    }

    #[test]
    fn flags() {
        let o = p("a.rdp --trust-file --connect-untrusted --tcp-only --stats --fullscreen").unwrap();
        assert!(o.trust_file && o.connect_untrusted && o.tcp_only && o.stats && o.fullscreen);
        assert!(!p("/v:h").unwrap().tcp_only);
        assert!(p("/v:h --gpu-video").unwrap().gpu_video && !p("/v:h").unwrap().gpu_video);
        assert!(p("/v:h --udp-input").unwrap().udp_input && !p("/v:h").unwrap().udp_input);
    }

    #[test]
    fn allow_list() {
        let o = p("a.rdp --allow=Clipboard,drives").unwrap();
        assert_eq!(o.allow, vec![Redirection::Clipboard, Redirection::Drives]);
        assert!(p("a.rdp --allow=clipboard,teleport").is_err());
        assert!(p("a.rdp --allow=").is_err());
    }

    #[test]
    fn diagnostics() {
        let o = p("/v:h --debug=clip,stats --debug=clip --log-level=DEBUG --log-filter=com.freerdp:WARN --log-file=/tmp/x.log").unwrap();
        assert_eq!(o.debug, ["clip", "stats"]);
        assert!(o.debug("stats") && !o.debug("audio"));
        assert_eq!(o.log_level.as_deref(), Some("debug"));
        assert_eq!(o.log_file, Some(PathBuf::from("/tmp/x.log")));
        assert!(p("/v:h --debug=everything").is_err());
        assert!(p("/v:h --log-level=loud").is_err());
    }

    #[test]
    fn runner_options() {
        assert_eq!(p("/v:h --prompt-fd=7").unwrap().prompt_fd, Some(7));
        assert!(p("/v:h --prompt-fd=1").is_err());
        assert_eq!(p("/v:h --host-fd=9").unwrap().host_fd, Some(9));
        assert!(p("/v:h --host-tab").unwrap().host_tab);
        let o = p("/v:h --credentials-fd=3 --test-fd=4,5 --test-drop=udp:20").unwrap();
        assert_eq!((o.credentials_fd, o.test_fd, o.test_drop.as_deref()), (Some(3), Some((4, 5)), Some("udp:20")));
        assert!(p("/v:h --credentials-fd=1").is_err(), "stdio isn't a pipe of the runner's");
        assert!(p("/v:h --test-fd=4,4").is_err());
        assert!(p("/v:h --test-fd=4").is_err());
        assert!(p("/v:h --test-drop=tcp:0").is_err());
        assert!(p("/v:h --test-drop=silent:9").is_ok());
    }

    #[test]
    fn set_takes_rdp_lines() {
        let o = p("/v:h --location=45.5,-73.57,30 --set=redirectlocation:i:0").unwrap();
        assert_eq!(o.location, Some((45.5, -73.57, 30)));
        assert_eq!(o.set, ["redirectlocation:i:1", "redirectlocation:i:0"], "turns it on; the user's --set still wins");
        assert_eq!(p("/v:h --location=-33.9,151.2").unwrap().location, Some((-33.9, 151.2, 0)));
        for bad in ["91,0", "0,181", "45.5", "a,b", "1,2,3,4", "1,2,3.5"] {
            assert!(p(&format!("/v:h --location={bad}")).is_err(), "{bad}");
        }
        let o = p("a.rdp --set=audiomode:i:2 --set=desktopwidth:i:1600").unwrap();
        assert_eq!(o.set, ["audiomode:i:2", "desktopwidth:i:1600"]);
        assert!(p("a.rdp --set=audiomode:i:loud").is_err());
        assert!(p("a.rdp --set=audiomode").is_err());
        // A full address in --set is a target.
        assert!(p("--set=full\u{20}address:s:h").is_err(), "split on the space by the test helper");
        assert!(parse(["--set", "full address:s:h"]).is_ok());
    }

    #[test]
    fn sign_in() {
        let o = p("/v:h --user=alice --domain=CORP").unwrap();
        assert_eq!((o.user.as_deref(), o.domain.as_deref()), (Some("alice"), Some("CORP")));
        let hex = "AB".repeat(32);
        let o = p(&format!("/v:h --cert-fingerprint=sha256:{hex}")).unwrap();
        assert_eq!(o.cert_fingerprints, [format!("sha256:{}", ["ab"; 32].join(":"))]);
        let colons = ["0f"; 32].join(":");
        assert_eq!(fingerprint(&colons), Some(format!("sha256:{colons}")));
        assert!(p("/v:h --cert-fingerprint=sha256:abcd").is_err());
        assert!(p(&format!("/v:h --cert-fingerprint=sha1:{hex}")).is_err());
    }
}
