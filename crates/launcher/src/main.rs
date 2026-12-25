//! `rustytsc`: mstsc's connection dialog, and the launcher that starts one
//! `rustytsc-session` per connection and shows its prompts as GTK dialogs (the session
//! itself has no GTK dependency; see crate `promptproto`).
//!
//! `rustytsc` opens the dialog; `rustytsc file.rdp` and `rustytsc /v:host` connect at
//! once; `rustytsc /edit file.rdp` opens the file in the dialog (see [`args`]).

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

mod app;
mod appearance;
mod clipboard;
mod cursor;
mod args;
mod devices;
mod dircli;
mod dmabuf;
mod manager;
mod session_window;
mod viewport;
mod share;
mod model;
mod prefs;
mod prompts;
mod ptrlock;
mod resize;
mod screens;
mod spawn;
mod tray;
mod store;
mod window;
mod surfaces;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::args::Action;
use crate::spawn::Launch;
use crate::store::{SavedFiles, Trust};

fn main() -> ExitCode {
    // As bytes: a file name needn't be UTF-8 (std::env::args() would panic on one).
    let a = match args::parse(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("rustytsc: {e}\n(--help lists the switches)");
            return ExitCode::from(2);
        }
    };
    if prefs::Prefs::load().key_file {
        let _ = directory::keyfile::set(true);
    }
    match a.action {
        Action::Help => return dircli::print(&format!("{}\n", args::USAGE)),
        Action::Version => return dircli::print(concat!("rustytsc ", env!("CARGO_PKG_VERSION"), "\n")),
        // The directory from the terminal, in this process.
        Action::List => return dircli::list(),
        Action::Import { paths, into } => {
            let cwd = std::env::current_dir().ok();
            let a = args::Args { action: Action::Import { paths, into }, ..a }.resolve(cwd.as_deref());
            let Action::Import { paths, into } = a.action else { unreachable!() };
            let allow = match dircli::allowed(&a.pass) {
                Ok(allow) => allow,
                Err(e) => {
                    eprintln!("rustytsc: {e}");
                    return ExitCode::FAILURE;
                }
            };
            return dircli::import(&paths, into.as_deref(), &allow);
        }
        Action::DirectoryPassword => return dircli::set_password(),
        _ => {}
    }
    quiet_driver_probing();
    prefer_gl();
    let binary = spawn::session_binary(a.session_binary.as_deref());
    // One app per user: a later start hands its command line (and folder) to this one,
    // which opens its dialog or connects; `--new-instance` runs apart.
    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    if a.new_instance {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = adw::Application::builder().application_id(promptproto::APP_ID).flags(flags).build();
    let launcher: Rc<RefCell<Option<Rc<app::Launcher>>>> = Default::default();
    {
        let launcher = launcher.clone();
        let inherit = a.inherit_output;
        app.connect_startup(move |app| {
            gtk::Window::set_default_icon_name(promptproto::APP_ID);
            appearance::install(app);
            surfaces::fit_shadows();
            *launcher.borrow_mut() = Some(app::Launcher::new(app.clone(), binary.clone(), inherit));
        });
    }
    app.connect_command_line(move |_, cl| {
        let Some(l) = launcher.borrow().clone() else { return glib::ExitCode::FAILURE };
        // Checked before handing it over, so it parses here too.
        let Ok(a) = args::parse(cl.arguments().into_iter().skip(1)) else { return glib::ExitCode::from(2) };
        let a = a.resolve(cl.cwd().as_deref());
        if cl.is_remote() {
            let what = match &a.action {
                Action::Dialog(Some(f)) => format!("the dialog for {}", f.display()),
                Action::Dialog(None) => "the dialog".into(),
                Action::Connect(Some(f)) => format!("connect with {}", f.display()),
                Action::Connect(None) => "connect".into(),
                Action::Link(l) => format!("connect to {l}"),
                Action::Entry(e) => format!("connect {e} from the directory"),
                Action::Manager => "the connection manager".into(),
                _ => "nothing".into(),
            };
            eprintln!("rustytsc: a later start handed over: {what}");
        }
        l.open(&a.action, &a.pass);
        glib::ExitCode::SUCCESS
    });
    if let Err(e) = app.register(gio::Cancellable::NONE) {
        eprintln!("rustytsc: couldn't start: {e}");
        return ExitCode::FAILURE;
    }
    if app.is_remote() && (a.session_binary.is_some() || a.inherit_output) {
        eprintln!("rustytsc: a rustytsc already runs and takes this over with its own session program and output; --new-instance runs apart");
    }
    // Our arguments as given (GApplication ignores unknown options when it handles the
    // command line and has none of its own: mstsc's switches aren't its).
    ExitCode::from(run_with_args_os(app.upcast_ref()))
}

/// `Application::run_with_args` with the arguments as bytes (gio's takes `str` only, and a
/// file name needn't be UTF-8): GApplication hands them on as given.
fn run_with_args_os(app: &gio::Application) -> u8 {
    use gtk::glib::translate::ToGlibPtr;
    use std::os::unix::ffi::OsStringExt;
    // Arguments never hold a NUL.
    let argv: Vec<std::ffi::CString> = std::env::args_os().map(|a| std::ffi::CString::new(a.into_vec()).unwrap_or_default()).collect();
    let mut ptrs: Vec<*mut std::ffi::c_char> = argv.iter().map(|a| a.as_ptr().cast_mut()).collect();
    ptrs.push(std::ptr::null_mut());
    let code = unsafe { gio::ffi::g_application_run(app.to_glib_none().0, argv.len() as i32, ptrs.as_mut_ptr()) };
    code.clamp(0, 255) as u8
}

/// GTK draws with OpenGL: as the session does, keep Mesa's harmless driver-probing
/// warnings quiet and, on WSL, go straight to the D3D12 driver (each only if unset).
/// Called before any thread exists; the sessions inherit the same values.
fn quiet_driver_probing() {
    if std::env::var_os("EGL_LOG_LEVEL").is_none() {
        std::env::set_var("EGL_LOG_LEVEL", "fatal");
    }
    if std::env::var_os("GALLIUM_DRIVER").is_none() && promptproto::has_dxg() {
        std::env::set_var("GALLIUM_DRIVER", "d3d12");
    }
}

/// GTK draws its windows with OpenGL here, unless `GSK_RENDERER` says otherwise. A tab's
/// picture is drawn with GL (GtkGLArea), and GTK's own choice, Vulkan where the GPU has
/// it, takes each one over from GL: about 4 ms of CPU a frame with NVIDIA's driver, six
/// times what the rest of a tab costs. Where there is no GL, GTK goes on to its other
/// renderers. GTK before 4.16 doesn't choose Vulkan, and is left to its own choice (Ubuntu
/// 24.04 has 4.14). Called before any thread exists.
fn prefer_gl() {
    let gtk = (gtk::major_version(), gtk::minor_version());
    if gtk >= (4, 16) && std::env::var_os("GSK_RENDERER").is_none() {
        // GTK 4.18 has the one GL renderer, "gl"; before, that was the old one's name.
        let gl = if gtk >= (4, 18) { "gl" } else { "ngl" };
        std::env::set_var("GSK_RENDERER", gl);
    }
}

/// `rustytsc file.rdp` or `rustytsc /v:host`: connect without the dialog, as mstsc. A
/// file rustytsc saved is applied as written; any other asks first (in the session's
/// consent dialog). With `/v:` and no file, the dialog's last settings (Default.rdp)
/// come along when they are rustytsc's own. Another program's file (a VNC viewer's, a
/// Remmina profile) connects with what rustytsc reads of it, asking first too.
pub(crate) fn connect_now(launcher: &Rc<app::Launcher>, file: Option<&Path>, pass: &[String]) {
    let server = pass.iter().rev().find_map(|s| {
        let l = s.to_ascii_lowercase();
        (l.starts_with("/v:") || l.starts_with("-v:")).then(|| s[3..].to_string())
    });
    // Each file is read once: how far it is trusted is decided on these bytes, and the
    // session gets a private copy of them, not a path it would read again.
    let (settings, trust, bytes) = match file {
        Some(f) => {
            let abs: PathBuf = std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
            match read_opened(&SavedFiles::load(), &abs) {
                Ok(r) => r,
                Err(e) => return launcher.show_error(&format!("{} can't be used: {e}.", abs.display()), None, None),
            }
        }
        None => {
            let own = store::default_rdp().and_then(|p| read_opened(&SavedFiles::load(), &p).ok()).filter(|(_, trust, _)| trust.trusted());
            own.unwrap_or_else(|| (rdpfile::RdpFile::new(), Trust::None, Vec::new()))
        }
    };
    let temp = match (file.is_some() || trust.trusted()).then(|| private_copy(&bytes)).transpose() {
        Ok(t) => t,
        Err(e) => return launcher.show_error(&format!("Couldn't connect: {e}."), None, None),
    };
    let launch = Launch { file: temp.as_ref().map(|t| t.path().to_path_buf()), trust, switches: pass.to_vec() };
    // (Default.rdp's own computer isn't the one meant: `/v:` says which.)
    let (host, recent) = named(file.map(|_| settings.clone()), server.as_deref());
    launcher.start_opened(launch, Some(&settings), &host, recent, temp);
}

/// `rustytsc vnc://host:5901`: connect to the computer a link names. A link may come
/// from a web page or a document, so it is taken as a connection file from elsewhere
/// that says where to connect and nothing more: the session asks before it connects,
/// with the clipboard off unless the user allows it, and none of the dialog's last
/// settings come along (they may allow what only the user's own connections may).
pub(crate) fn connect_link(launcher: &Rc<app::Launcher>, link: &str, pass: &[String]) {
    let mut settings = rdpfile::RdpFile::new();
    model::set_computer(&mut settings, link);
    let copy = match private_copy(&settings.to_bytes()) {
        Ok(c) => c,
        Err(e) => return launcher.show_error(&format!("{link} can't be opened: {e}."), None, None),
    };
    let (host, recent) = named(Some(settings.clone()), None);
    launcher.start_opened(Launch { file: Some(copy.path().to_path_buf()), trust: Trust::None, switches: pass.to_vec() }, Some(&settings), &host, recent, Some(copy));
}

/// What a connection started from the command line is called, from its file's
/// `settings` and `/v:`, which wins: the computer for its window, and for the recent
/// computers (said with its protocol where the address alone doesn't: `vnc://host`).
fn named(settings: Option<rdpfile::RdpFile>, server: Option<&str>) -> (String, Option<String>) {
    let mut f = settings.unwrap_or_default();
    if let Some(s) = server {
        f.remove("server port");
        model::set_computer(&mut f, s);
    }
    (model::computer(&f).unwrap_or_default(), model::recent_name(&f))
}

/// The connection file at `path`: its settings, how far they are trusted (by the list
/// `saved`), and the bytes the session gets. Another program's file is never trusted, and
/// its bytes are of what rustytsc reads of it.
fn read_opened(saved: &SavedFiles, path: &Path) -> Result<(rdpfile::RdpFile, Trust, Vec<u8>), String> {
    let (bytes, trust) = store::read_trusted_by(saved, path, store::RDP_MAX).map_err(|e| e.to_string())?;
    if rdpfile::foreign::kind(path).is_some() {
        let file = rdpfile::foreign::read(path, &bytes)?.file;
        let bytes = file.to_bytes();
        return Ok((file, Trust::None, bytes));
    }
    let file = rdpfile::RdpFile::parse_bytes(&bytes).map_err(|e| e.to_string())?;
    Ok((file, trust, bytes))
}

/// A private connection file for a session holding `bytes`.
fn private_copy(bytes: &[u8]) -> Result<store::SessionFile, String> {
    store::SessionFile::new("connect", bytes).map_err(|e| format!("its settings couldn't be written ({e})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_opened_file_is_read_once_and_only_if_it_is_one() {
        // Review 2026-12-24 R267: a FIFO named as a connection file hung the launcher, and
        // every session in it.
        let dir = std::env::temp_dir().join(format!("rustytsc-opened-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("invoice.rdp");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid path; mkfifo only creates the file.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mut saved = SavedFiles::default();
        assert!(read_opened(&saved, &fifo).is_err());
        assert!(store::read_rdp(&fifo).is_err());
        assert!(read_opened(&saved, &dir.join("missing.rdp")).is_err());
        // Someone else's file: its very bytes (a signature is over them), and not trusted.
        let text = b"full address:s:pc.example\n\n; as written\n";
        std::fs::write(dir.join("pc.rdp"), text).unwrap();
        let pc = dir.join("pc.rdp").canonicalize().unwrap();
        let (file, trust, bytes) = read_opened(&saved, &pc).unwrap();
        assert_eq!((file.get_str("full address"), trust, &bytes[..]), (Some("pc.example"), Trust::None, &text[..]));
        // Saved here, as the user's own or trusted by their answer: the session is told
        // which (review 2026-12-26 #6, second round).
        for trust in [Trust::Own, Trust::Answered] {
            saved.note(&pc, text, trust);
            assert_eq!(read_opened(&saved, &pc).unwrap().1, trust);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_connection_from_the_command_line_is_named_by_its_computer() {
        let file = |t: &str| Some(rdpfile::RdpFile::parse_str(t));
        let both = |s: &str| (s.to_string(), Some(s.to_string()));
        assert_eq!(named(file("full address:s:pc.example:3390\n"), None), both("pc.example:3390"));
        assert_eq!(named(None, Some("pc.example")), both("pc.example"));
        assert_eq!(named(None, None), (String::new(), None));
        // /v: takes the place of all the file says of where it connects.
        assert_eq!(named(file("full address:s:old\nalternate full address:s:alt\nserver port:i:4000\n"), Some("new:3391")), both("new:3391"));
        // Another protocol's: the window has the computer, the recent ones its link.
        let other = rdpfile::catalog::Protocol::ALL[1];
        let (scheme, port) = (other.name(), other.default_port() + 1);
        assert_eq!(named(None, Some(&format!("{scheme}://wall.example:{port}"))), (format!("wall.example:{port}"), Some(format!("{scheme}://wall.example:{port}"))));
        let settings = format!("{}:s:{scheme}\nfull address:s:wall.example\n", rdpfile::catalog::PROTOCOL_KEY);
        assert_eq!(named(file(&settings), None), ("wall.example".to_string(), Some(format!("{scheme}://wall.example"))));
        // And a link over such a file's own address.
        assert_eq!(named(file(&settings), Some(&format!("{scheme}://other"))), ("other".to_string(), Some(format!("{scheme}://other"))));
    }
}
