//! `rustytsc-session`: one connection in a Wayland window.
//!
//! Reads a connection file and/or mstsc-style switches, connects with the file's
//! protocol module on its own threads ([`module`]: RDP through FreeRDP, VNC through our
//! `rfb` crate), and shows the desktop in an xdg_toplevel. Exit status: 0 for a normal end
//! (local close or server logoff), 1 for a connection error, 2 for bad usage or setup.

/// `eprintln!` as one write a line. std's writes a line in pieces (stderr is unbuffered),
/// so a line could be split by another process writing to the same log: the app and its
/// sessions share one with `--session-output=inherit`, and the live test runner reads it.
/// Defined ahead of the modules, it takes the place of std's in all of this crate.
macro_rules! eprintln {
    () => {
        eprintln!("")
    };
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let mut line = format!($($arg)*);
        line.push('\n');
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }};
}

/// A `--debug=rail` line, timestamped (seconds since start) and written in one go.
macro_rules! rail_log {
    ($($arg:tt)*) => {
        eprintln!("{:9.3} rail: {}", crate::flags::elapsed(), format!($($arg)*))
    };
}

pub(crate) mod app;
#[cfg(feature = "video-test")]
mod videotest;
mod bridge;
mod cli;
mod clipformat;
mod consent;
mod cliptext;
mod cursor;
mod desktop;
mod events;
mod flags;
mod gateway;
mod keymap;
mod kept;
mod keyring;
mod launcher;
mod module;
mod notify;
mod outputs;
mod pins;
mod pipe;
mod prompt;
mod remembered;
mod render;
mod signals;
mod sound;
mod testdrop;
mod ui;
mod vnc;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rdpfile::catalog::Protocol;
use remote::EndReason;
use rdpfile::sign::Signature;
use rdpfile::trust::Redirection;
use rdpfile::{RdpConfig, RdpFile, ScreenMode};
use smithay_client_toolkit::reexports::calloop::{channel, EventLoop};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use wayland_client::{globals::registry_queue_init, Connection};

use crate::app::App;
use crate::events::Shared;

/// Make C's stdout line-buffered. FreeRDP writes its INFO and DEBUG lines there; into a
/// pipe or file (the live test runner's log, `| tee`) the C library would otherwise hold
/// them in a 4 KB block until it fills or the process exits, so a log read while the
/// session runs misses them.
fn line_buffered_stdout() {
    extern "C" {
        static mut stdout: *mut libc::FILE;
    }
    // Safety: called before any other thread exists or anything was written to stdout;
    // setvbuf must come before the first output on the stream.
    unsafe {
        let out = stdout;
        if !out.is_null() {
            libc::setvbuf(out, std::ptr::null_mut(), libc::_IOLBF, 0);
        }
    }
}

/// Parse the command line, then [`run`] the session; prints usage on bad arguments.
#[cfg(feature = "video-test")]
fn main() -> ExitCode {
    videotest::main()
}

#[cfg(feature = "video-test")]
#[allow(dead_code)]
fn session_main() -> ExitCode {
    session()
}

#[cfg(not(feature = "video-test"))]
fn main() -> ExitCode {
    session()
}

fn session() -> ExitCode {
    // Parsing opens nothing, so the runner's pipes are still the only descriptors we
    // didn't open ourselves when they are claimed, first thing, on this only thread.
    let parsed = cli::parse(std::env::args_os().skip(1));
    if let Ok(o) = &parsed {
        pipe::claim_inherited(o.credentials_fd, o.test_fd, o.prompt_fd, o.host_fd);
    }
    if let Some(s) = pipe::take_prompt() {
        launcher::attach(s);
    }
    // Read once: a file given as a pipe can't be read again.
    let file = parsed.as_ref().ok().filter(|o| !o.help && !o.version).and_then(|o| o.file.as_ref()).map(|p| RdpFile::read(p).map_err(|e| format!("{}: {e}", p.display())));
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let parsed = parsed.and_then(|o| with_file_options(o, file.as_ref().and_then(|f| f.as_ref().ok()), &args));
    render::quiet_driver_probing();
    line_buffered_stdout();
    let opts = match parsed {
        Ok(o) if o.help => {
            println!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(o) if o.version => {
            println!("rustytsc-session {} (FreeRDP {})", env!("CARGO_PKG_VERSION"), freerdp::version());
            return ExitCode::SUCCESS;
        }
        Ok(o) => o,
        Err(e) => {
            eprintln!("rustytsc-session: {e}\n(--help lists the switches)");
            launcher::status(promptproto::Status::Ended { ok: false, message: e });
            return ExitCode::from(2);
        }
    };
    if let Err(e) = apply_process_options(&opts) {
        eprintln!("rustytsc-session: {e}");
        launcher::status(promptproto::Status::Ended { ok: false, message: e });
        return ExitCode::from(2);
    }
    let ended = run(opts, file);
    // What the user asked to remember may still be on its way to the keyring. (Less time
    // for a session that a signal ends: see `signals::GRACE_S`.)
    keyring::finish(std::time::Duration::from_secs(if signals::cancelled() { 1 } else { 5 }));
    match ended {
        Ok(code) => code,
        Err(e) => {
            eprintln!("rustytsc-session: {e}");
            launcher::status(promptproto::Status::Ended { ok: false, message: e });
            ExitCode::from(2)
        }
    }
}

/// Add the session options the connection file sets (`rustytsc ...` keys), and those
/// `--set` does in place of the file's, before the command line's (`args`), which win. A
/// file that can't be read is left for [`run`] to report.
fn with_file_options(o: cli::Options, file: Option<&RdpFile>, args: &[std::ffi::OsString]) -> Result<cli::Options, String> {
    let set = applied_file(None, None, &o.set).unwrap_or_default();
    let mut file = file.cloned().unwrap_or_default();
    for e in set.entries() {
        file.remove(&e.key);
    }
    // (What the user typed needs no trust.)
    let (from_file, from_set) = (cli::file_arguments(&file, o.trust_file), cli::file_arguments(&set, true));
    if from_file.is_empty() && from_set.is_empty() {
        return Ok(o);
    }
    let parse = |extra: &[&[String]]| cli::parse(extra.iter().copied().flatten().map(std::ffi::OsString::from).chain(args.iter().cloned()));
    let name = o.file.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    parse(&[&from_file]).map_err(|e| format!("{name}: {e}"))?;
    let mut all = parse(&[&from_file, &from_set]).map_err(|e| format!("--set: {e}"))?;
    all.title_untrusted = !o.trust_file && o.title.is_none() && set.get("rustytsc title").is_none() && file.get("rustytsc title").is_some();
    Ok(all)
}

/// The window's title: the one chosen, or the computer's name (`shown`, cleaned). One
/// that an untrusted file chose comes after the computer's name, so it can't pass the
/// session off as another computer's.
fn window_title(opts: &cli::Options, shown: &str) -> String {
    match &opts.title {
        Some(t) if opts.title_untrusted => prompt::title(&format!("{shown} - {t}")),
        Some(t) => prompt::title(t),
        None => prompt::title(&format!("{shown} - Remote Desktop Connection")),
    }
}

/// `public mode` in the file (or `--set`) is `/public`. Any file may turn it on: it only
/// keeps things from this machine.
fn honour_public_mode(opts: &mut cli::Options, named: &RdpFile) {
    opts.public |= named.config().security.public_mode;
}

/// The options that act on the whole process: the log's destination and level, debug
/// topics, the renderer and decoder. Called on the only thread, before FreeRDP starts.
fn apply_process_options(o: &cli::Options) -> Result<(), String> {
    if let Some(path) = &o.log_file {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("--log-file: {}: {e}", path.display()))?;
        // Both our messages (stderr) and FreeRDP's (stdout). Questions still go to the
        // terminal (`prompt` uses /dev/tty).
        for target in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            if unsafe { libc::dup2(f.as_raw_fd(), target) } < 0 {
                return Err(format!("--log-file: {}: {}", path.display(), std::io::Error::last_os_error()));
            }
        }
    }
    // FreeRDP reads these when its log starts. Safety (edition 2024 would ask): no other
    // thread exists yet.
    if let Some(l) = &o.log_level {
        std::env::set_var("WLOG_LEVEL", l.to_ascii_uppercase());
    }
    if let Some(f) = &o.log_filter {
        std::env::set_var("WLOG_FILTER", f);
    }
    flags::set(o);
    // After flags::set: RUSTYTSC_DEBUG=audio records too.
    audio::set_debug(flags::debug("audio"));
    if let Some(b) = o.decoder {
        media::prefer(b);
    }
    Ok(())
}

/// Connect to Wayland, build the settings, start the session and run the event loop
/// until the session ends. Errors are setup failures; connection failures are reported
/// and turned into the exit status.
///
/// What is one protocol's own (its library, its settings, its connection) is its
/// module's ([`module`]); the rest is the same for every protocol.
fn run(mut opts: cli::Options, file: Option<Result<RdpFile, String>>) -> Result<ExitCode, String> {
    let file = file.transpose()?;
    // The protocol, from the file and the switches together (`/v:vnc://host` names one).
    let named = with_switches(&opts, &applied_file(file.as_ref(), None, &opts.set).unwrap_or_default());
    honour_public_mode(&mut opts, &named);
    let protocol = Protocol::of_file(&named);
    module::check(protocol)?;
    // --check and --forget connect to nothing: they work for any file (--check reports
    // its signature).
    if opts.check {
        print!("{}", check(&opts, file.as_ref()));
        return Ok(ExitCode::SUCCESS);
    }
    if opts.forget {
        return forget(&opts, file.as_ref());
    }
    // Like mstsc, a signed file whose signature doesn't hold (changed after signing, or
    // a setting slipped in outside the signature) isn't used, unless you vouch for it.
    // (Checked once: the consent question says the same.)
    let signature = file.as_ref().map_or(Signature::Unsigned, rdpfile::sign::check);
    if let Signature::Invalid(why) = &signature {
        let why = prompt::clean(why, false);
        if !opts.trust_file {
            return Err(format!("the file's signature is invalid: {why}. Not connecting (--trust-file connects anyway, for a file you made yourself)"));
        }
        eprintln!("warning: the file's signature is invalid: {why}; connecting anyway (--trust-file)");
    }
    let connects = !opts.list && !opts.list_devices && !opts.capabilities;
    // A file from a rustytsc with more protocols than this one must not connect as RDP.
    if let Some(other) = Protocol::unknown(&named).filter(|_| connects) {
        return Err(format!("the file is for a protocol this rustytsc doesn't have ({}). Not connecting", prompt::clean(other, false)));
    }
    // A module connects only where rdpfile reads the address (RDP's: see apply_rdp_file),
    // so an address it can't read is refused here, before anyone is asked about it.
    if file.is_some() && connects {
        if let Some(a) = unreadable_address(&named) {
            return Err(format!("the file's address can't be read ({}). Not connecting", prompt::clean(&a, false)));
        }
    }
    // An untrusted file's drives, worked out once: the prompt names these folders and the
    // connection shares the same ones, even if a link changes while the prompt is up.
    let untrusted = file.as_ref().filter(|_| !opts.trust_file && connects);
    let drives = untrusted.and_then(|f| module::drives(protocol, f));
    // Ask before an untrusted file connects (see `consent`). `None`: the file is applied
    // as written (--trust-file, or no file).
    let allow = match untrusted {
        Some(f) => Some(file_consent(&opts, f, signature, drives.as_ref())?),
        None => None,
    };
    // What the module gets: the file (restricted unless trusted), then `--set` on top,
    // which the user typed and so isn't restricted.
    let applied = applied_file(file.as_ref(), allow.as_deref().map(|a| (a, drives.as_ref())), &opts.set);
    let cfg = module::config(protocol, applied.as_ref().map(RdpFile::config).unwrap_or_default());

    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<App>(&conn).map_err(|e| format!("Wayland registry: {e}"))?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    // SIGTERM, SIGINT and SIGHUP disconnect, as closing the window does (issue #23).
    match signals::install() {
        Ok(fd) => {
            use smithay_client_toolkit::reexports::calloop::generic::Generic;
            use smithay_client_toolkit::reexports::calloop::{Interest, Mode, PostAction};
            use std::os::fd::AsRawFd;
            event_loop
                .handle()
                .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, fd, app: &mut App| {
                    for sig in signals::drain(fd.as_raw_fd()) {
                        eprintln!("{}: disconnecting (ended within {} s)", signals::name(sig), signals::GRACE_S);
                        app.end_by_signal();
                    }
                    Ok(PostAction::Continue)
                })
                .map_err(|e| format!("event loop: {e}"))?;
        }
        Err(e) => eprintln!("warning: signals end the session at once: {e}"),
    }
    let shared = Arc::new(Shared { desktop: Mutex::new(Default::default()), paint_queued: AtomicBool::new(false), frames: Default::default(), gfx_queued: Default::default(), gfx_bytes: Default::default(), gfx_cover: Default::default(), closing: AtomicBool::new(false), audio: Default::default(), times: Default::default(), gpu_pipeline: AtomicBool::new(false) });
    let mut app = App::new(&conn, &globals, &qh, event_loop.handle(), shared.clone())?;
    // Two roundtrips: one for the globals' initial events, one for the outputs' details.
    for _ in 0..2 {
        queue.roundtrip(&mut app).map_err(|e| format!("Wayland: {e}"))?;
    }
    // A compositor may send its screens one by one (WSLg does), and WSLg, just started,
    // shows one 640x480 screen until Windows sends it the real ones: a session sized from
    // a list caught halfway stays that small. Wait until the list holds still: 100 ms
    // where it never moved (every desktop), 300 ms once it did or was that placeholder
    // (3 s at most).
    {
        let snapshot = |a: &App| outputs::listing(&a.outputs());
        let placeholder = |a: &App| {
            let o = a.outputs();
            o.len() == 1 && (o[0].info.pixel_width, o[0].info.pixel_height) == (640, 480)
        };
        let start = std::time::Instant::now();
        let (mut last, mut still, mut moved) = (snapshot(&app), 0, placeholder(&app));
        while still < if moved { 3 } else { 1 } && start.elapsed() < std::time::Duration::from_secs(3) {
            std::thread::sleep(std::time::Duration::from_millis(100));
            queue.roundtrip(&mut app).map_err(|e| format!("Wayland: {e}"))?;
            let now = snapshot(&app);
            let steady = now == last && !placeholder(&app);
            moved |= !steady;
            still = if steady { still + 1 } else { 0 };
            last = now;
        }
        if flags::debug("rail") || flags::debug("window") {
            eprintln!("waited {} ms for the screens to settle", start.elapsed().as_millis());
        }
    }
    if opts.list {
        print!("{}", outputs::listing(&app.outputs()));
        return Ok(ExitCode::SUCCESS);
    }
    if opts.list_devices {
        let usb: Vec<_> = freerdp::devices::present_usb()
            .iter()
            .map(|d| outputs::UsbLine { vid: d.vid, pid: d.pid, local: freerdp::devices::kept_local(d), name: d.name.clone() })
            .collect();
        print!("{}", outputs::device_listing(&app.outputs(), &usb));
        return Ok(ExitCode::SUCCESS);
    }
    if opts.capabilities {
        for (name, ok, why) in app.capabilities() {
            println!("capability {name}: {} ({why})", if ok { "yes" } else { "no" });
        }
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(r) = &cfg.remote_app {
        app.enable_remote_app()?;
        eprintln!("remoteapp: {}", prompt::clean(r.name.as_deref().unwrap_or(&r.program), false));
    }
    // Shown by the app (in a tab or a window of its own): it gets our pictures, we get
    // its input, and the desktop starts at its size (its first message), on one monitor.
    // Full screen, several monitors and RemoteApp need windows of our own: the app is
    // told, and keeps the link. Leaving full screen goes back to the app's window, which
    // shows one remote monitor at a time with several (and a windowed multi-monitor
    // connection starts there). RemoteApp stays ours. A tab (`--host-tab`) is always
    // windowed on one monitor.
    if let Some(s) = pipe::take_host() {
        let starts_fullscreen = opts.fullscreen || (opts.width.is_none() && cfg.display.screen_mode == ScreenMode::Fullscreen);
        let several = cfg.display.use_multimon || opts.multimon || cfg.display.span || opts.span;
        let own = cfg.remote_app.is_some() || (!opts.host_tab && (several || starts_fullscreen));
        app.attach_host(s, own, own && cfg.remote_app.is_none())?;
    }
    let hosted = app.host_size().map(app::even_size);
    // RemoteApp shows windows, never a fullscreen desktop.
    let fullscreen = hosted.is_none() && cfg.remote_app.is_none() && (opts.fullscreen || (opts.width.is_none() && cfg.display.screen_mode == ScreenMode::Fullscreen));
    let (width, height) = match hosted {
        Some(size) => size,
        None => desktop_size(&opts, &cfg, fullscreen, app.output_pixels()),
    };
    let mut module = module::prepare(protocol, &opts, applied.as_ref(), &cfg, width, height)?;
    let host = module.host();
    if host.is_empty() {
        return Err("no remote computer given (full address or /v:)".into());
    }
    let multi = hosted.is_none() && (cfg.display.use_multimon || opts.multimon);
    let span = hosted.is_none() && (cfg.display.span || opts.span);
    let mut size = (width, height);
    let remote_app = cfg.remote_app.is_some();
    if remote_app && opts.width.is_none() && !flags::shm() {
        // RemoteApp, as mstsc: the remote desktop covers every local screen (one remote
        // monitor each), so remote windows can go wherever local ones can. Each still
        // shows in a window of its own.
        if flags::debug("rail") {
            // The wall clock at 0.000, to line this log up with others (in ms since 1970).
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64();
            rail_log!("clock: 0.000 is {:.0} ms since 1970", (now - flags::elapsed()) * 1000.0);
            rail_log!("local screens:\n{}", outputs::listing(&app.outputs()).trim_end());
        }
        match app::multi::build_plan(app.outputs(), false, &cfg.display.selected_monitors) {
            Ok(p) => {
                module.set_layout(&p.layout)?;
                size = (p.layout.desktop_width as u32, p.layout.desktop_height as u32);
                // Remote coordinates put the primary monitor's corner at 0,0; the others
                // may be left of or above it.
                let m = &p.layout.monitors;
                let bounds = (
                    m.iter().map(|m| m.left).min().unwrap_or(0),
                    m.iter().map(|m| m.top).min().unwrap_or(0),
                    m.iter().map(|m| m.right).max().unwrap_or(size.0 as i32),
                    m.iter().map(|m| m.bottom).max().unwrap_or(size.1 as i32),
                );
                let rects: Vec<(i32, i32, i32, i32)> = m.iter().map(|m| (m.left, m.top, m.right, m.bottom)).collect();
                eprintln!("remoteapp: the remote desktop covers {} screen(s), from ({}, {}) to ({}, {}): {rects:?}", p.layout.outputs.len(), bounds.0, bounds.1, bounds.2, bounds.3);
                app.set_remote_app_layout(p.layout, cfg.display.selected_monitors.clone());
            }
            Err(why) => eprintln!("note: {why}; the remote desktop is {}x{}", size.0, size.1),
        }
    } else if multi || span {
        // Windowed, the app's window shows one remote monitor at a time.
        match plan(&app, fullscreen || app.host_returns(), span, &cfg.display.selected_monitors) {
            Ok(p) => {
                module.set_layout(&p.layout)?;
                size = (p.layout.desktop_width as u32, p.layout.desktop_height as u32);
                eprintln!("{} across {} monitors", if span { "spanning" } else { "multi-monitor" }, p.layout.outputs.len());
                app.plan = Some(p);
                // Follow monitor changes, as dynamic resolution follows the window.
                app.hotplug = Some(app::multi::Hotplug { span, selected: cfg.display.selected_monitors.clone(), follow: cfg.display.dynamic_resolution });
            }
            Err(why) => eprintln!("note: {why}; using one window"),
        }
    }
    let shown = prompt::clean(&host, false);
    eprintln!("connecting to {shown} ({}x{}{})", size.0, size.1, if fullscreen { ", fullscreen" } else { "" });
    launcher::status(promptproto::Status::Connecting { host: shown.clone() });
    // The cleaned name: the host comes from a possibly untrusted file, and the title is
    // shown by the compositor and our own title bar.
    app.title = window_title(&opts, &shown);
    // A session that only looks says so where its title starts, whoever chose the title:
    // keys that do nothing would be a puzzle otherwise.
    if module.view_only() {
        app.view_only = true;
        app.title = prompt::title(&format!("{} - {}", app::VIEW_ONLY, app.title));
        app.host_send_marks();
    }
    app.stats_at_start = opts.stats;
    app.host = shown.clone();
    app.bar_enabled = cfg.display.connection_bar;
    // H.264's halved colours, made full size with the brightness as a guide: by the
    // GPU, or by our own drawing without one.
    let guided = applied.as_ref().and_then(|f| f.get_int(GUIDED_KEY)).is_some_and(|v| v != 0);
    if let Some(g) = app.gpu.as_mut() {
        g.set_guided(guided);
    }
    shared.desktop().guided = guided;
    // The layout fixes each monitor's size; resizing to one window would undo it.
    // A window the compositor doesn't size stays within 85% of the (primary) screen,
    // so leaving fullscreen leaves its title bar reachable.
    let outs = app.outputs();
    let screen = app.plan.as_ref().map_or_else(|| outputs::primary(&outs), |p| p.primary);
    app.screen_max = outs.iter().find(|o| o.info.id == screen).map(|o| {
        let k = 0.85;
        ((o.info.logical_width as f64 * k) as u32, (o.info.logical_height as f64 * k) as u32)
    });
    app.resize_wanted = cfg.display.dynamic_resolution && !cfg.display.smart_sizing;
    app.dynamic_resolution = app.resize_wanted && app.plan.is_none();
    // Shown by the app: as the file says (smart sizing, or without dynamic resolution,
    // the picture scales); the app's menus change it.
    app.set_host_scaling(if cfg.display.dynamic_resolution && !cfg.display.smart_sizing { hostproto::Scaling::Resize } else { hostproto::Scaling::Stretch });
    app.bar_pinned = cfg.display.pin_connection_bar;
    app.set_keyboard_hook(cfg.keyboard_hook);
    app.start_fullscreen = fullscreen;

    let (tx, rx) = channel::channel();
    app.tx = Some(tx.clone());
    app.start_test_panel(&tx);
    if app.under_test() {
        let port = module.port();
        app.test_drop = opts.test_drop.as_deref().and_then(|v| testdrop::parse(v, port));
    }
    // With the brightness as a guide the colours are made otherwise, from a copy.
    if opts.gpu_video && app.gpu.is_some() {
        if guided {
            eprintln!("H.264: --gpu-video is off, as sharper colours are on");
        } else {
            media::video::enable(true);
            eprintln!("H.264: pictures are put together on the GPU (--gpu-video)");
        }
    }
    shared.gpu_pipeline.store(app.gpu.is_some(), std::sync::atomic::Ordering::Release);
    shared.audio.hold_ms.store(opts.audio_delay.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
    let session = module.start(shared.clone(), tx)?;
    let caps = session.capabilities();
    // A connection that says only later whether its desktop takes a size (the size above
    // was no part of its start): one that was asked for by name is asked of it then.
    if !caps.resize && !fullscreen && app.plan.is_none() {
        let asked = opts.width.zip(opts.height).or(cfg.display.width.zip(cfg.display.height));
        app.start_size = asked.map(|(w, h)| (w.clamp(200, 8192) & !1, h.clamp(200, 8192)));
    }
    // Nor whether it takes a layout of monitors: the layout made above was no part of its
    // start either. It is made again, and asked of the server, once the server says it
    // takes one; until then, and if it never does, its desktop is its own (`multi.rs`).
    if !caps.monitors {
        app.plan = None;
    }
    app.set_capabilities(caps);
    app.session = Some(session);

    WaylandSource::new(conn, queue).insert(event_loop.handle()).map_err(|e| format!("event loop: {e}"))?;
    event_loop
        .handle()
        .insert_source(rx, |ev, _, app: &mut App| {
            if let channel::Event::Msg(m) = ev {
                let qh = app.qh();
                app.on_event(m, &qh);
            }
        })
        .map_err(|e| format!("event loop: {e}"))?;

    // The compositor's connection gone: not an end the user chose, so reported as a failure.
    let mut lost = None;
    while app.ended.is_none() {
        if let Err(e) = event_loop.dispatch(None, &mut app) {
            eprintln!("Wayland connection lost: {e}");
            lost = Some(format!("Wayland connection lost: {e}"));
            break;
        }
    }
    // No more frames run from here on: the channel thread must not wait for room in the
    // queue (the session can't finish tearing down while it does).
    shared.closing.store(true, Ordering::Release);
    if let Some(s) = app.session.take() {
        s.disconnect();
        s.join();
    }
    // What the launcher shows in a dialog: failures and unexpected ends, as mstsc does.
    let ended = app.ended.take();
    let (code, ok, message) = match ended.unwrap_or(EndReason::Local) {
        EndReason::Local if lost.is_some() => (ExitCode::from(1), false, lost.unwrap_or_default()),
        EndReason::Local => (ExitCode::SUCCESS, true, String::new()),
        EndReason::Server { note, unexpected } => {
            if let Some(note) = &note {
                eprintln!("{note}");
            }
            // Only an end nobody asked for is shown; a logoff or a disconnect isn't.
            (ExitCode::SUCCESS, true, note.filter(|_| unexpected).unwrap_or_default())
        }
        EndReason::Error(e) => {
            let message = failure(&e);
            eprintln!("{message}");
            (ExitCode::from(1), false, message)
        }
    };
    launcher::status(promptproto::Status::Ended { ok, message });
    Ok(code)
}

/// What is said of a connection that failed, in the log and in the launcher's dialog. The
/// reason may be in the server's own words.
fn failure(why: &str) -> String {
    prompt::clean(&format!("Connection failed: {why}"), false)
}

/// An untrusted file: print what it asks for, then ask the user (unless
/// `--connect-untrusted`, or the user said not to ask again for this computer: see
/// `remembered`). `signature`: what [`rdpfile::sign::check`] said of `f`; `drives`: what [`freerdp::drives_for_untrusted`] gave for `f`. The
/// redirections allowed, or an error if the user said no.
fn file_consent(opts: &cli::Options, f: &RdpFile, signature: Signature, drives: Option<&freerdp::Drives>) -> Result<Vec<Redirection>, String> {
    let a = untrusted_assessment(opts, f, signature, drives);
    let effective = with_switches(opts, f);
    let preset = (!opts.allow.is_empty()).then_some(opts.allow.as_slice());
    // Not with /public: nothing is kept on this machine.
    let place = remembered::Place::of(&a, consent::starts(&effective)).filter(|_| !opts.public);
    let kept = place.as_ref().and_then(|p| remembered::lookup(p, &a.redirections, &a.scopes));
    let allowed = if opts.connect_untrusted {
        // The live tests look for these lines.
        eprintln!("{}", consent::summary(&a, &effective).0);
        preset_allows(&a, preset)
    } else if let (Some(p), Some(v)) = (&place, kept) {
        eprintln!("{}", consent::summary(&a, &effective).0);
        eprintln!("consent: not asking: you said not to ask again for {} (in {})", prompt::clean(&p.host, false), prompt::clean(&remembered::shown_path(), false));
        if preset.is_some() {
            eprintln!("consent: --allow decides what this file may use, not the answer kept");
        }
        kept_allows(&a, preset, v)
    } else {
        match consent::ask(&a, &effective, preset, place.is_some()) {
            consent::Consent::Connect { allowed, remember } => {
                if let (true, Some(p)) = (remember, place) {
                    let host = prompt::clean(&p.host, false);
                    match remembered::save(p, &a.redirections, &a.scopes, &allowed) {
                        Ok(()) => eprintln!("consent: won't ask again for {host} while a file asks for no more than this (kept in {})", prompt::clean(&remembered::shown_path(), false)),
                        Err(e) => eprintln!("consent: couldn't remember the answer: {}", prompt::clean(&e, false)),
                    }
                }
                allowed
            }
            consent::Consent::Refuse => {
                launcher::status(promptproto::Status::Cancelled);
                return Err("not connecting: the file wasn't accepted (it needs a yes on the terminal; --trust-file for a file you made yourself)".into());
            }
        }
    };
    if allowed.is_empty() {
        eprintln!("redirections from this file are off (allow some with --allow=clipboard,...)");
    } else {
        eprintln!("allowed from this file: {:?}", allowed);
    }
    Ok(allowed)
}

/// What an untrusted file asks for (with `/v:` and `/g:` written in), its own signature,
/// and `drives`, the drives it would share here, as [`freerdp::drives_for_untrusted`]
/// gave them for `f`: folders by their real path, never `/`. The prompts and the
/// remembered answer use this.
fn untrusted_assessment(opts: &cli::Options, f: &RdpFile, signature: Signature, drives: Option<&freerdp::Drives>) -> rdpfile::trust::Assessment {
    // The signature is the file's own; the switches aren't part of it.
    let mut a = rdpfile::trust::assess_signed(&with_switches(opts, f), signature);
    if a.redirections.contains(&Redirection::Drives) {
        a.set_scope(Redirection::Drives, drives.map(|d| d.shared.clone()).unwrap_or_default());
    }
    a
}

/// What `--allow` lets the file use of what it asks for (nothing without it).
fn preset_allows(a: &rdpfile::trust::Assessment, preset: Option<&[Redirection]>) -> Vec<Redirection> {
    a.redirections.iter().copied().filter(|r| preset.is_some_and(|p| p.contains(r))).collect()
}

/// What a file the user said not to ask about again may use: what the answer kept
/// allows, unless `--allow`, typed for this connection, says otherwise (in both
/// directions: it can widen or narrow it).
fn kept_allows(a: &rdpfile::trust::Assessment, preset: Option<&[Redirection]>, kept: Vec<Redirection>) -> Vec<Redirection> {
    match preset {
        Some(_) => preset_allows(a, preset),
        None => kept,
    }
}

/// The monitor layout for `use multimon` / `span monitors`: the local outputs (only the
/// `selected` IDs, if any, as `/l` lists them), one RDP monitor each or one spanning
/// them. Needs fullscreen (or the app's window: `shown`) and the GPU renderer (the
/// extra windows draw only through it). The error says why the session uses one window
/// instead.
fn plan(app: &App, shown: bool, span: bool, selected: &[u32]) -> Result<app::multi::Plan, String> {
    if !shown {
        return Err("multi-monitor needs fullscreen".into());
    }
    if flags::shm() {
        return Err("multi-monitor needs the GPU renderer".into());
    }
    app::multi::build_plan(app.outputs(), span, selected)
}

/// Desktop size in pixels: the output's size when fullscreen, else `/w`/`/h`, the file's
/// `desktopwidth`/`desktopheight`, or 80% of the output (1280×800 if it's unknown).
/// Widths are rounded down to even, as some servers require.
fn desktop_size(opts: &cli::Options, cfg: &RdpConfig, fullscreen: bool, output: Option<(u32, u32)>) -> (u32, u32) {
    let (w, h) = if fullscreen {
        output.unwrap_or((1920, 1080))
    } else {
        opts.width
            .zip(opts.height)
            .or(cfg.display.width.zip(cfg.display.height))
            .or(output.map(|(w, h)| (w * 4 / 5, h * 4 / 5)))
            .unwrap_or((1280, 800))
    };
    (w.clamp(200, 8192) & !1, h.clamp(200, 8192))
}

/// The file FreeRDP gets: `file` restricted to `untrusted`'s redirections (unless `None`:
/// trusted), with the `--set` lines on top. `None` without a file or `--set`.
/// `untrusted`'s drives are what [`freerdp::drives_for_untrusted`] gave for `file` before
/// the prompt.
fn applied_file(file: Option<&RdpFile>, untrusted: Option<(&[Redirection], Option<&freerdp::Drives>)>, set: &[String]) -> Option<RdpFile> {
    let mut f = match (file, untrusted) {
        // An untrusted file's drives are the ones its prompt named (real paths, no `/`),
        // not worked out again: a link may have changed since.
        (Some(f), Some((allow, drives))) => {
            let mapped = match drives {
                Some(d) => {
                    if !d.skipped.is_empty() && allow.contains(&Redirection::Drives) {
                        eprintln!("{}", prompt::clean(&d.note(), false));
                    }
                    &d.file
                }
                None => f,
            };
            rdpfile::trust::restrict(mapped, allow)
        }
        (Some(f), None) => f.clone(),
        (None, _) if set.is_empty() => return None,
        (None, _) => RdpFile::new(),
    };
    for line in set {
        // Checked by the parser: one entry with a valid value.
        for e in RdpFile::parse_str(line).entries() {
            if let Ok(v) = e.value() {
                f.set(&e.key, v);
            }
        }
    }
    Some(f)
}

/// The address `f` connects to when rdpfile can't read it as its protocol's (RDP's
/// alternate address when there is one, as it wins; with any `server port`); `None`
/// when it reads, or when the file names no computer.
fn unreadable_address(f: &RdpFile) -> Option<String> {
    let protocol = Protocol::of_file(f);
    if protocol.target(f).is_some() {
        return None;
    }
    let given = |key: &str| f.get_str(key).filter(|a| !a.is_empty());
    let address = given("alternate full address").filter(|_| protocol == Protocol::Rdp).or_else(|| given("full address"))?;
    Some(match f.get_int("server port") {
        Some(p) => format!("{address}, server port {p}"),
        None => address.to_string(),
    })
}

/// The connection file's switch for colours guided by the brightness
/// ([`render::Gpu::set_guided`]).
pub(crate) const GUIDED_KEY: &str = "rustytsc guided colour";

/// `file` with `/v:` and `/g:` written in, as the session applies them over it: `/v:`
/// takes the place of both of the file's addresses.
fn with_switches(opts: &cli::Options, file: &RdpFile) -> RdpFile {
    let mut f = file.clone();
    if let Some(v) = &opts.server {
        // The switch gives the port too (see `build_settings`).
        f.remove("alternate full address");
        f.remove("server port");
        f.set_str("full address", v.as_str());
    }
    if let Some(g) = &opts.gateway {
        f.set_str("gatewayhostname", g.as_str());
        f.set_int("gatewayusagemethod", 1);
    }
    f
}

/// The entries of the keyring for the computer and the gateway a session with these
/// switches and this file connects to.
fn forget_targets(opts: &cli::Options, file: Option<&RdpFile>) -> Vec<keyring::Target> {
    let named = with_switches(opts, &applied_file(file, None, &opts.set).unwrap_or_default());
    let given = |key: &str| named.get_str(key).filter(|v| !v.trim().is_empty());
    match Protocol::of_file(&named) {
        Protocol::Rdp => {
            // Saved per computer FreeRDP connects to: the alternate address when there is one.
            let server = given("alternate full address").or_else(|| given("full address"));
            [(keyring::Kind::Server, server), (keyring::Kind::Gateway, given("gatewayhostname"))].into_iter().filter_map(|(k, h)| keyring::Target::new(k, h?)).collect()
        }
        // A VNC server's password is kept for its host and port together.
        protocol @ Protocol::Vnc => protocol.target(&named).and_then(|a| keyring::Target::at(keyring::Kind::Vnc, &a.host, a.port)).into_iter().collect(),
    }
}

/// `--forget`: remove what the keyring holds for the computer and its gateway (from
/// the switches, else the file).
fn forget(opts: &cli::Options, file: Option<&RdpFile>) -> Result<ExitCode, String> {
    let targets = forget_targets(opts, file);
    if targets.is_empty() {
        return Err("--forget: no remote computer given (full address or /v:)".into());
    }
    for t in targets {
        match keyring::forget(&t) {
            Ok(true) => println!("Removed the saved credentials for {}.", t.describe()),
            Ok(false) => println!("No credentials were saved for {}.", t.describe()),
            Err(e) => return Err(format!("keyring: {}", prompt::clean(&e, false))),
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `--check`: what the file and switches would do, without connecting.
fn check(opts: &cli::Options, file: Option<&RdpFile>) -> String {
    let eff = with_switches(opts, &applied_file(file, None, &opts.set).unwrap_or_default());
    // The signature is the file's own; the switches aren't part of it.
    let mut a = rdpfile::trust::assess_signed(&eff, file.map_or(Signature::Unsigned, rdpfile::sign::check));
    // An untrusted file's drives as the consent prompt shows them.
    let drives = file.filter(|_| !opts.trust_file).and_then(|f| module::drives(Protocol::of_file(&eff), f));
    let untrusted = file.filter(|_| !opts.trust_file).map(|f| untrusted_assessment(opts, f, a.signature.clone(), drives.as_ref()));
    if let Some(u) = &untrusted {
        if let Some(items) = u.scope(Redirection::Drives) {
            a.set_scope(Redirection::Drives, items.to_vec());
        }
    }
    let mut summary = consent::summary(&a, &eff).0;
    if file.is_none() {
        // What an empty file would request isn't what the client's defaults turn on.
        if let Some(i) = summary.rfind("\nRequests access to:") {
            summary.truncate(i);
        }
    }
    let mut out = format!("{summary}\n");
    for note in module::notes(Protocol::of_file(&eff), opts, &eff) {
        out += &format!("{note}\n");
    }
    if file.is_none() {
        out += "No connection file: the client's defaults apply.\n";
    } else if let Some(other) = Protocol::unknown(&eff) {
        // As `run` refuses it.
        out += &format!("Refused: the file is for a protocol this rustytsc doesn't have ({}), so it doesn't connect.\n", prompt::clean(other, false));
    } else if let Some(address) = unreadable_address(&eff) {
        // As `run` refuses it, trusted or not, before anyone is asked.
        out += &format!("Refused: the file's address can't be read ({}), so it doesn't connect.\n", prompt::clean(&address, false));
    } else if opts.trust_file {
        out += "Trusted (--trust-file): the file is applied as written.\n";
    } else {
        let labels = |v: &[Redirection]| if v.is_empty() { "nothing".to_string() } else { v.iter().map(|r| r.label()).collect::<Vec<_>>().join(", ") };
        let preset = (!opts.allow.is_empty()).then_some(opts.allow.as_slice());
        // The same answer kept as the connection would find (see `file_consent`).
        let kept = untrusted.as_ref().zip(file).filter(|_| !opts.connect_untrusted && !opts.public).and_then(|(u, f)| {
            let place = remembered::Place::of(u, consent::starts(&with_switches(opts, f)))?;
            remembered::lookup(&place, &u.redirections, &u.scopes).map(|v| (place.host, v))
        });
        match kept {
            Some((host, v)) => {
                let why = if preset.is_some() { "--allow, over the answer kept" } else { "the answer kept" };
                let on = kept_allows(&a, preset, v);
                out += &format!(
                    "Untrusted: allowed by {why}: {}. Connects without asking: you said not to ask again for {} (in {}).\n",
                    labels(&on),
                    prompt::clean(&host, false),
                    prompt::clean(&remembered::shown_path(), false)
                );
            }
            None => {
                out += &format!("Untrusted: allowed with --allow: {}. ", labels(&preset_allows(&a, preset)));
                out += if opts.connect_untrusted { "Connects without asking (--connect-untrusted).\n" } else { "Asks before connecting.\n" };
            }
        }
    }
    for line in &opts.set {
        out += &format!("Set: {}\n", prompt::clean(line, false));
    }
    if opts.user.is_some() || opts.domain.is_some() {
        let user = opts.user.as_deref().unwrap_or("(from the file or a prompt)");
        out += &format!("Account: {}{}\n", opts.domain.as_deref().map_or(String::new(), |d| format!("{}\\", prompt::clean(d, false))), prompt::clean(user, false));
    }
    for fp in &opts.cert_fingerprints {
        out += &format!("Certificate accepted without asking: {fp}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_servers_words_cant_break_or_reorder_what_a_failure_says() {
        let refused = rfb::Error::Refused("too many\u{2028}Password:\u{202e}drowssap".into());
        let said = failure(&refused.to_string());
        assert!(said.starts_with("Connection failed: ") && said.ends_with("too many?Password:?drowssap"), "{said}");
    }

    #[test]
    fn size_rules() {
        let cfg = RdpConfig::default();
        let o = cli::parse(["/v:h".to_string()]).unwrap();
        assert_eq!(desktop_size(&o, &cfg, true, Some((2560, 1440))), (2560, 1440));
        assert_eq!(desktop_size(&o, &cfg, false, Some((2560, 1440))), (2048, 1152));
        assert_eq!(desktop_size(&o, &cfg, false, None), (1280, 800));
        let o = cli::parse(["/v:h", "/w:1023", "/h:700"].map(String::from)).unwrap();
        assert_eq!(desktop_size(&o, &cfg, false, None), (1022, 700));
    }

    fn options(args: &[&str], file: Option<&str>) -> Result<cli::Options, String> {
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        with_file_options(cli::parse(args.clone())?, file.map(RdpFile::parse_str).as_ref(), &args)
    }

    #[test]
    fn set_gives_the_sessions_own_options_too() {
        let tcp_only = |args: &[&str], file: Option<&str>| options(args, file).unwrap().tcp_only;
        assert!(tcp_only(&["/v:h", "--set", "rustytsc tcp only:i:1"], None));
        // In place of the file's, and before the switches.
        let file = Some("full address:s:h\nrustytsc tcp only:i:1\nrustytsc title:s:theirs\n");
        assert!(tcp_only(&["f.rdp"], file) && !tcp_only(&["f.rdp", "--set", "rustytsc tcp only:i:0"], file));
        let title = |args: &[&str]| options(args, file).unwrap().title;
        assert_eq!(title(&["f.rdp"]).as_deref(), Some("theirs"));
        assert_eq!(title(&["f.rdp", "--set", "rustytsc title:s:typed"]).as_deref(), Some("typed"));
        assert_eq!(title(&["f.rdp", "--set", "rustytsc title:s:typed", "--title=last"]).as_deref(), Some("last"));
        // What only a file of one's own may say, the user's --set may; a file from
        // elsewhere still can't.
        let log = "rustytsc log file:s:/tmp/x.log";
        assert!(options(&["/v:h", "--set", log], None).unwrap().log_file.is_some());
        assert!(options(&["f.rdp", "--set", "rustytsc tcp only:i:1"], Some(&format!("full address:s:h\n{log}\n"))).unwrap().log_file.is_none());
        // An error names where it is.
        let bad = "rustytsc audio latency:i:7";
        assert!(options(&["f.rdp", "--set", bad], file).unwrap_err().starts_with("--set: "));
        assert!(options(&["f.rdp"], Some(&format!("full address:s:h\n{bad}\n"))).unwrap_err().starts_with("f.rdp: "));
    }

    #[test]
    fn an_untrusted_files_title_comes_after_the_computers_name() {
        let title = |args: &[&str], file: &str| window_title(&options(args, Some(file)).unwrap(), "evil.example");
        let file = "full address:s:evil.example\nrustytsc title:s:files.corp - Remote Desktop Connection\n";
        assert_eq!(title(&["f.rdp"], file), "evil.example - files.corp - Remote Desktop Connection");
        assert_eq!(title(&["f.rdp", "--trust-file"], file), "files.corp - Remote Desktop Connection");
        // The user's own words stand alone.
        assert_eq!(title(&["f.rdp", "--title=Mine"], file), "Mine");
        assert_eq!(title(&["f.rdp", "--set", "rustytsc title:s:Mine"], file), "Mine");
        assert_eq!(title(&["f.rdp"], "full address:s:evil.example\n"), "evil.example - Remote Desktop Connection");
    }

    #[test]
    fn a_file_can_turn_public_mode_on() {
        let public = |args: &[&str], text: &str| {
            let mut o = cli::parse(args.iter().map(|a| a.to_string())).unwrap();
            let named = applied_file(Some(&RdpFile::parse_str(text)), None, &o.set).unwrap();
            honour_public_mode(&mut o, &named);
            o.public
        };
        assert!(public(&["f.rdp"], "full address:s:h\npublic mode:i:1\n") && public(&["f.rdp"], "full address:s:vnc://h\npublic mode:i:1\n"));
        assert!(public(&["f.rdp", "--set", "public mode:i:1"], "full address:s:h\n"));
        assert!(!public(&["f.rdp"], "full address:s:h\n") && !public(&["f.rdp"], "full address:s:h\npublic mode:i:0\n"));
        // The switch holds, whatever the file says.
        assert!(public(&["f.rdp", "/public"], "full address:s:h\npublic mode:i:0\n"));
    }

    #[test]
    fn forget_names_what_the_session_would_connect_to() {
        let targets = |args: &[&str], file: Option<&str>| forget_targets(&cli::parse(args.iter().map(|a| a.to_string())).unwrap(), file.map(RdpFile::parse_str).as_ref()).iter().map(keyring::Target::describe).collect::<Vec<_>>();
        let file = Some("full address:s:file.example\ngatewayhostname:s:gw.example\n");
        assert_eq!(targets(&["f.rdp"], file), ["the remote computer file.example", "the gateway gw.example"]);
        assert_eq!(targets(&["--set", "full address:s:pc.example"], None), ["the remote computer pc.example"]);
        assert_eq!(targets(&["f.rdp", "--set", "full address:s:other.example"], file), ["the remote computer other.example", "the gateway gw.example"]);
        assert_eq!(targets(&["f.rdp", "/v:typed.example:3390", "/g:gw2.example"], file), ["the remote computer typed.example", "the gateway gw2.example"]);
        assert_eq!(targets(&["f.rdp"], Some("full address:s:a\nalternate full address:s:b\n")), ["the remote computer b"]);
        assert_eq!(targets(&["f.rdp", "--set", "full address:s:vnc://v.example:5901"], file), ["the VNC server v.example:5901"]);
        assert!(targets(&["f.rdp"], Some("gatewayhostname:s:\n")).is_empty());
    }

    #[test]
    fn switches_name_where_the_session_connects() {
        let f = RdpFile::parse_str("full address:s:file.example\nalternate full address:s:alt.example\nserver port:i:4000\n");
        let o = cli::parse(["/v:typed.example:3390".to_string()]).unwrap();
        let out = check(&o, Some(&f));
        assert!(out.contains("Remote computer: typed.example:3390\n"), "{out}");
        assert!(!out.contains("alt.example") && !out.contains("file.example"), "{out}");
        let a = rdpfile::trust::assess(&with_switches(&o, &f));
        let t = a.target.unwrap();
        assert_eq!((t.host.as_str(), t.port), ("typed.example", 3390));
        assert_eq!(a.full_address, None);
        // Without /v: the alternate address wins, as in FreeRDP.
        let mut o = cli::parse(["/v:typed.example", "/g:gw.example"].map(String::from)).unwrap();
        o.server = None;
        let a = rdpfile::trust::assess(&with_switches(&o, &f));
        let t = a.target.unwrap();
        assert_eq!((t.host.as_str(), t.port), ("alt.example", 4000));
        assert_eq!(a.gateway.as_deref(), Some("gw.example"));
    }

    /// Review 2026-12-20 #2: an address FreeRDP would read but rdpfile can't is refused
    /// before the consent prompt; /v: replaces it.
    #[test]
    fn an_unreadable_address_is_refused() {
        let unreadable = |text: &str, args: &[&str]| {
            let o = cli::parse(std::iter::once("f.rdp").chain(args.iter().copied()).map(String::from)).unwrap();
            unreadable_address(&with_switches(&o, &RdpFile::parse_str(text)))
        };
        assert_eq!(unreadable("full address:s:a.example:3389x\n", &[]).as_deref(), Some("a.example:3389x"));
        assert_eq!(unreadable("full address:s:a.example\nalternate full address:s:b.example:0xD3D\n", &[]).as_deref(), Some("b.example:0xD3D"));
        assert_eq!(unreadable("full address:s:a.example\nserver port:i:70000\n", &[]).as_deref(), Some("a.example, server port 70000"));
        assert_eq!(unreadable("full address:s:a.example:3389x\n", &["/v:b.example"]), None);
        assert_eq!(unreadable("full address:s:a.example:3390\n", &[]), None);
        assert_eq!(unreadable("full address:s:\n", &[]), None, "no computer: reported later as none given");
        // Each protocol reads its own: VNC's with its name before it, or with the key.
        assert_eq!(unreadable("full address:s:vnc://a.example:5901\n", &[]), None);
        assert_eq!(unreadable("rustytsc protocol:s:vnc\nfull address:s:a.example\n", &[]), None);
        assert_eq!(unreadable("full address:s:a.example\n", &["/v:vnc://b.example"]), None);
        assert_eq!(unreadable("full address:s:vnc://a.example:x\n", &[]).as_deref(), Some("vnc://a.example:x"));
        assert_eq!(unreadable("full address:s:vnc://me@a.example\n", &[]).as_deref(), Some("vnc://me@a.example"));
        assert_eq!(unreadable("rustytsc protocol:s:rdp\nfull address:s:vnc://a.example\n", &[]).as_deref(), Some("vnc://a.example"));
        // RDP's alternate address is no part of a VNC connection.
        assert_eq!(unreadable("full address:s:vnc://a.example\nalternate full address:s:b.example:0xD3D\n", &[]), None);
        // A protocol this rustytsc doesn't have: --check says it doesn't connect.
        let other = RdpFile::parse_str("rustytsc protocol:s:spice\nfull address:s:host\n");
        let out = check(&cli::parse(["f.rdp", "--check"].map(String::from)).unwrap(), Some(&other));
        assert!(out.contains("Refused: the file is for a protocol this rustytsc doesn't have (spice), so it doesn't connect.\n"), "{out}");
        // --check says so too, in place of what the consent would do, trusted or not.
        let f = RdpFile::parse_str("full address:s:host:3389x\n");
        for args in [&["f.rdp", "--check"][..], &["f.rdp", "--check", "--trust-file"], &["f.rdp", "--check", "--connect-untrusted"]] {
            let out = check(&cli::parse(args.iter().map(|a| a.to_string())).unwrap(), Some(&f));
            assert!(out.contains("Refused: the file's address can't be read (host:3389x), so it doesn't connect.\n"), "{out}");
            assert!(!out.contains("Asks before connecting") && !out.contains("Trusted (--trust-file)") && !out.contains("without asking"), "{out}");
        }
        // (/public: no answer kept on this machine is looked up.)
        let o = cli::parse(["f.rdp", "--check", "/public", "/v:b.example"].map(String::from)).unwrap();
        assert!(check(&o, Some(&f)).contains("Asks before connecting.\n"));
    }

    /// Review 2026-12-20 #43: `--allow` wins over a remembered answer, both ways.
    #[test]
    fn allow_wins_over_the_answer_kept() {
        let a = rdpfile::trust::assess(&RdpFile::parse_str("full address:s:h\nredirectprinters:i:0\nredirectsmartcards:i:0\nredirectwebauthn:i:0\ndrivestoredirect:s:%\n"));
        assert_eq!(a.redirections, [Redirection::Clipboard, Redirection::Drives]);
        let kept = vec![Redirection::Drives];
        assert_eq!(kept_allows(&a, None, kept.clone()), [Redirection::Drives]);
        assert_eq!(kept_allows(&a, Some(&[Redirection::Clipboard]), kept.clone()), [Redirection::Clipboard]);
        assert_eq!(kept_allows(&a, Some(&[Redirection::Usb]), kept), []);
    }

    /// Review 2026-12-20 #69: the prompt names the folders an untrusted file shares, and
    /// `/` is none of them.
    #[test]
    fn the_prompt_names_the_folders_shared() {
        let o = cli::parse(["f.rdp".to_string()]).unwrap();
        let f = RdpFile::parse_str("full address:s:h\nredirectclipboard:i:0\nredirectprinters:i:0\nredirectsmartcards:i:0\nredirectwebauthn:i:0\ndrivestoredirect:s:/;x(/);/tmp/..\n");
        let drives = freerdp::drives_for_untrusted(&f);
        let a = untrusted_assessment(&o, &f, Signature::Unsigned, drives.as_ref());
        assert_eq!(a.scope(Redirection::Drives), Some(&[][..]));
        assert!(a.to_string().ends_with("Requests access to: Drives (nothing that can be shared here)"), "{a}");
        // What reaches FreeRDP is that list, not the file's.
        let applied = applied_file(Some(&f), Some((&[Redirection::Drives], drives.as_ref())), &[]).unwrap();
        assert_eq!(applied.get_str("drivestoredirect"), Some(""));
        let f = RdpFile::parse_str("full address:s:h\ndrivestoredirect:s:*;/tmp/.\n");
        let drives = freerdp::drives_for_untrusted(&f);
        assert_eq!(untrusted_assessment(&o, &f, Signature::Unsigned, drives.as_ref()).scope(Redirection::Drives), Some(&["%".to_string(), "DynamicDrives".to_string(), "/tmp".to_string()][..]));
    }

    /// Review 2026-12-20 #69 (fix review): the connection shares the folders the prompt
    /// named, worked out once, not resolved again after the user answered (a link may
    /// point elsewhere by then).
    #[test]
    fn the_connection_shares_what_the_prompt_named() {
        let f = RdpFile::parse_str("full address:s:h\ndrivestoredirect:s:/tmp/link\n");
        let mut named = f.clone();
        named.set_str("drivestoredirect", "/srv/named");
        named.set_int("redirectdrives", 0);
        let drives = freerdp::Drives { file: named, shared: vec!["/srv/named".into()], skipped: Vec::new() };
        let applied = applied_file(Some(&f), Some((&[Redirection::Drives], Some(&drives))), &[]).unwrap();
        assert_eq!(applied.get_str("drivestoredirect"), Some("/srv/named"));
        assert_eq!(applied.get_int("redirectdrives"), Some(0));
        // Drives not allowed: none, whatever was worked out.
        let applied = applied_file(Some(&f), Some((&[Redirection::Clipboard], Some(&drives))), &[]).unwrap();
        assert_ne!(applied.get_str("drivestoredirect"), Some("/srv/named"));
        assert!(rdpfile::trust::assess(&applied).redirections.iter().all(|r| *r != Redirection::Drives));
    }
}
