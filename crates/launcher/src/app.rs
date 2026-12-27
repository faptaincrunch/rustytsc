//! The running launcher: one per user (a later `rustytsc` hands it its command line),
//! its connection dialogs, its sessions, their questions shown as dialogs, and what
//! happens when one ends (mstsc's error dialog, the connection dialog shown again).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};
use promptproto::{AuthKind, CertDecision, CredAnswer, LineReader, Privacy, Secret, Status, ToLauncher, ToSession};
use zeroize::Zeroizing;

use crate::args::Action;
use crate::spawn::{self, Launch};
use crate::viewport::Viewport;
use crate::window::{Dialog, NOT_SAVED};
use crate::{prompts, store};

/// What the user is told when a session is of another version than the app (it speaks
/// another prompt or host protocol): the package was updated while the app ran, and the
/// app starts the new session program.
const UPDATED: &str = "rustytsc was updated while it was open. Close all of its windows and start it again. Until then a connection may show in a window of its own, or end when it has something to ask you, such as a password.";

/// One running session.
struct Running {
    host: String,
    /// Our end of its socket, for answers.
    writer: UnixStream,
    log: Option<PathBuf>,
    /// A connection file written for it, removed as this goes.
    _temp: Option<store::SessionFile>,
    /// The dialog it was started from, which shows again if it fails.
    dialog: Option<Weak<Dialog>>,
    connected: bool,
    cancelled: bool,
    /// Ended by the launcher (Disconnect in the manager): nothing to report.
    stopped: bool,
    /// It is of another version than the app, and the user knows ([`UPDATED`]).
    other_version: bool,
    ended: Option<(bool, String)>,
    /// Its exit status, once it has gone: GLib has reaped it, and its process id may be
    /// another's. It is forgotten once its last messages are read too.
    exit: Option<i32>,
    /// Its socket has been read to the end.
    read_out: bool,
    /// Its open questions, closed if it goes away.
    dialogs: Vec<adw::AlertDialog>,
    /// Accounts from the connections directory, given when it first asks for each. Gone
    /// once it is connected, and when the directory is locked.
    provided: Vec<(AuthKind, String, Zeroizing<String>)>,
    /// The directory entry it connects, if any.
    node: Option<directory::NodeId>,
    pid: u32,
    /// The computer's name for the recent ones, noted once it is connected: from a file or
    /// a link the user may still decline.
    recent: Option<String>,
    /// The app's end of the host socket, until its viewport takes it.
    host_socket: Option<std::os::unix::net::UnixStream>,
    _hold: gio::ApplicationHoldGuard,
}

/// The launcher.
pub struct Launcher {
    pub app: adw::Application,
    binary: PathBuf,
    /// Sessions write to our stdout and stderr, not a log each (`--session-output=inherit`).
    inherit_output: bool,
    sessions: RefCell<HashMap<u32, Running>>,
    next: Cell<u32>,
    /// The connection dialogs: shown, or hidden while their session runs.
    dialogs: RefCell<Vec<Rc<Dialog>>>,
    /// The connections directory, once opened (decrypted only in this process).
    directory: RefCell<Option<directory::Store>>,
    /// The connection manager window, while open.
    manager: RefCell<Option<Rc<crate::manager::Manager>>>,
    /// The dialogs the manager was opened from, in the order they first hid, hidden
    /// meanwhile. A second dialog can open it while it stands in for a first one, so there
    /// can be more than one; the first comes back when the manager closes.
    manager_from: RefCell<Vec<Rc<Dialog>>>,
    /// Set while the manager is being built: it shows a missing directory itself.
    manager_opening: Cell<bool>,
    /// Each hosted session's viewport, wherever it shows (a tab, a window of ours, or
    /// nowhere while the session shows its own windows), with its directory entry.
    views: RefCell<HashMap<u32, (Viewport, Option<directory::NodeId>)>>,
    /// The app's own settings (☰ › Preferences…, `app.toml`).
    prefs: Cell<crate::prefs::Prefs>,
    /// The directory was locked: only its password opens it again (not the keyring).
    locked: Cell<bool>,
    /// While the directory is opened or created with a password off the main thread:
    /// the calls that came meanwhile, run again in order once that is done.
    opening: RefCell<Option<Vec<Waiting>>>,
    /// The question about a directory that changed on disk meanwhile, until it is settled.
    question: RefCell<Option<Question>>,
    questions: Cell<u32>,
    /// The open directory has changes that its file doesn't: a save failed, or waits for
    /// the question. They hold the auto-lock, and Lock Directory asks before losing them.
    unsaved: Cell<bool>,
    /// When one of our windows last had input, for the auto-lock ([`crate::prefs::since_boot`]).
    active: Cell<std::time::Duration>,
    /// The notification area's icon, while windows are hidden there.
    tray: RefCell<Option<crate::tray::Tray>>,
    me: Weak<Launcher>,
}

/// A call that needs the directory, made while it is being opened or created off the
/// main thread.
type Waiting = Box<dyn FnOnce(&Rc<Launcher>)>;

/// The directory changed on disk since it was read, so a save waits for what the user says.
struct Question {
    id: u32,
    /// Its dialog; `None` while an answer is being carried out.
    dialog: Option<adw::AlertDialog>,
    /// Told whether their changes were saved, once it is settled: the save that asked, and
    /// those made since, which the one answer is for too.
    waiting: Vec<Saved>,
}

/// What waits for a save of the directory, told whether it went through.
type Saved = Box<dyn FnOnce(bool)>;

/// Where a hosted session first shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A tab of the manager.
    Tab,
    /// A window of ours, sized for about this many device pixels of desktop.
    Window(Option<(u32, u32)>),
}

/// A running session, as the manager lists it.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: u32,
    pub host: String,
    pub connected: bool,
    pub node: Option<directory::NodeId>,
}

impl Launcher {
    pub fn new(app: adw::Application, binary: PathBuf, inherit_output: bool) -> Rc<Self> {
        let l = Rc::new_cyclic(|me| Self {
            app,
            binary,
            inherit_output,
            sessions: Default::default(),
            next: Cell::new(1),
            dialogs: Default::default(),
            directory: Default::default(),
            manager: Default::default(),
            manager_from: Default::default(),
            manager_opening: Cell::new(false),
            views: Default::default(),
            prefs: Cell::new(crate::prefs::Prefs::load()),
            locked: Cell::new(false),
            opening: Default::default(),
            question: Default::default(),
            questions: Cell::new(0),
            unsaved: Cell::new(false),
            active: Cell::new(crate::prefs::since_boot()),
            tray: Default::default(),
            me: me.clone(),
        });
        store::sweep_session_files();
        // The auto-lock looks every 15 s.
        let me = Rc::downgrade(&l);
        glib::timeout_add_seconds_local(15, move || match me.upgrade() {
            Some(l) => {
                l.check_lock();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        l
    }

    pub fn prefs(&self) -> crate::prefs::Prefs {
        self.prefs.get()
    }

    /// Keep `p` (and save it to `app.toml`).
    pub fn set_prefs(&self, p: crate::prefs::Prefs) {
        self.prefs.set(p);
        let line = match p.save() {
            Ok(()) => format!("preferences: saved: {}\n", p.to_toml().lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join(", ")),
            Err(e) => format!("rustytsc: couldn't save the preferences: {e}\n"),
        };
        eprint!("{line}");
    }

    /// Input in one of our windows: the app is in use. Whether it was left too long is
    /// looked at first: after a night asleep, the first motion over a window would
    /// otherwise start the count again before the auto-lock's timer runs.
    pub fn touch(&self) {
        self.check_lock();
        self.active.set(crate::prefs::since_boot());
    }

    /// Whether the directory was locked (and not opened again since).
    pub fn is_locked(&self) -> bool {
        self.locked.get()
    }

    /// Lock the directory once the app went the preferences' time without use.
    fn check_lock(&self) {
        let has_password = self.directory.borrow().as_ref().is_some_and(|s| s.has_password());
        // An entry being edited keeps it open (also one hidden in the notification area).
        let busy = self.dialogs.borrow().iter().any(|d| d.node().is_some());
        let idle = crate::prefs::since_boot().saturating_sub(self.active.get());
        // So do changes that can't be saved: nobody is here to say what becomes of them.
        if crate::prefs::should_lock(self.prefs.get().lock_minutes, idle, has_password, busy) && self.all_saved() {
            self.lock_directory();
        }
    }

    /// Whether the open directory's file has all its changes. What couldn't be saved before
    /// is tried again, without a word: the disk may have room again, or the share be back.
    pub fn all_saved(&self) -> bool {
        // (While the question shows, its answer decides.)
        if self.unsaved.get() && !self.asking() && matches!(self.save_as(directory::Store::save), Some(Ok(()) | Err(directory::Error::BackupsNotRekeyed(_)))) {
            self.settle(true);
        }
        !self.unsaved.get()
    }

    /// Save the open directory by `how`, keeping count of whether changes are left unsaved.
    fn save_as(&self, how: fn(&mut directory::Store) -> Result<(), directory::Error>) -> Option<Result<(), directory::Error>> {
        let r = self.directory.borrow_mut().as_mut().map(how)?;
        // (Backups left with the old password: the directory itself is saved.)
        self.unsaved.set(!matches!(r, Ok(()) | Err(directory::Error::BackupsNotRekeyed(_))));
        Some(r)
    }

    /// ☰ › Lock Directory: lock it, closing the entry editors, after asking if one has
    /// changes that aren't saved, or the directory has some that couldn't be.
    pub fn request_lock(self: &Rc<Self>, parent: &gtk::Window) {
        let editing = self.dialogs.borrow().iter().any(|d| d.has_changes());
        let Some(lost) = lost_by_locking(editing, !self.all_saved()) else { return self.lock_directory() };
        let d = adw::AlertDialog::new(Some("Lock the directory?"), Some(lost));
        d.add_responses(&[("cancel", "_Cancel"), ("lock", "_Lock")]);
        d.set_response_appearance("lock", adw::ResponseAppearance::Destructive);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let me = self.me.clone();
        d.connect_response(None, move |_, resp| {
            if let (Some(l), "lock") = (me.upgrade(), resp) {
                l.lock_directory();
            }
        });
        prompts::present(&d, Some(parent));
    }

    /// Forget the open directory (it has a password, which opens it again); sessions
    /// stay connected. The entry editors close: what they show (settings, and a copy of
    /// a saved password) goes with it.
    pub fn lock_directory(&self) {
        if !self.directory.borrow().as_ref().is_some_and(|s| s.has_password()) {
            return;
        }
        // Not close(), as in `tidy`: one minimized to the notification area would stay.
        let editors: Vec<Rc<Dialog>> = {
            let mut v = self.dialogs.borrow_mut();
            let (editors, keep) = v.drain(..).partition(|d| d.node().is_some());
            *v = keep;
            editors
        };
        for d in editors {
            // Out of the notification area first: nothing would tell it that a window it
            // hides is gone, and with none left the icon would stay, bringing back nothing.
            let empty = self.tray.borrow().as_ref().is_some_and(|t| t.forget(&d.window()));
            if empty {
                let tray = self.tray.borrow_mut().take();
                drop(tray);
            }
            d.window().destroy();
        }
        // Its decrypted contents are wiped as it drops, and so are the accounts kept for
        // sessions that haven't asked for them: the user is asked instead.
        drop(self.directory.borrow_mut().take());
        self.unsaved.set(false);
        for r in self.sessions.borrow_mut().values_mut() {
            r.provided.clear();
        }
        self.locked.set(true);
        eprintln!("directory: locked");
        // Nothing is left to keep or to copy.
        self.settle(false);
        self.refresh_manager();
    }

    /// The directory's password came or went: the manager's tree and its Lock
    /// Directory follow (once nothing holds the directory).
    pub fn directory_slots_changed(&self) {
        let m = self.manager.borrow().clone();
        if let Some(m) = m {
            glib::idle_add_local_once(move || m.reload());
        }
    }

    /// Count input in `win` as use of the app (the auto-lock).
    fn watch(&self, win: &impl IsA<gtk::Widget>) {
        crate::prefs::watch(win, self.me.clone());
    }

    /// The manager's or a dialog's minimize button: into the notification area when the
    /// preferences say so and the desktop has one, else an ordinary minimize.
    fn minimizes_to_tray(&self, win: &adw::ApplicationWindow) {
        let a = gio::SimpleAction::new("minimize-to-tray", None);
        let (me, w) = (self.me.clone(), win.downgrade());
        a.connect_activate(move |_, _| {
            let (Some(l), Some(w)) = (me.upgrade(), w.upgrade()) else { return };
            l.minimize(w.upcast_ref());
        });
        win.add_action(&a);
        crate::tray::hook_minimize(win.upcast_ref());
    }

    fn minimize(&self, win: &gtk::Window) {
        if !self.prefs.get().tray || !crate::tray::available() {
            return win.minimize();
        }
        if self.tray.borrow().is_none() {
            let t = crate::tray::Tray::new(self.me.clone());
            *self.tray.borrow_mut() = t;
        }
        match self.tray.borrow().as_ref() {
            Some(t) => {
                t.hide(win);
                let line = format!("tray: {} hidden in the notification area\n", win.title().unwrap_or_default());
                eprint!("{line}");
            }
            None => win.minimize(),
        }
    }

    /// The notification area's icon was clicked: its windows come back, and it goes.
    pub fn show_from_tray(&self) {
        let t = self.tray.borrow_mut().take();
        let Some(t) = t else { return };
        for w in t.take_hidden() {
            w.present();
        }
        eprintln!("tray: windows shown again");
    }

    /// The session binary (it also lists the devices the pickers offer).
    pub fn session_binary(&self) -> &std::path::Path {
        &self.binary
    }

    /// Do what a command line asks (this start's, or one handed over by a later start).
    pub fn open(self: &Rc<Self>, action: &Action, pass: &[String]) {
        match action {
            // Plain `rustytsc`: what the preferences say.
            Action::Dialog(None) if pass.is_empty() && self.prefs.get().start == crate::prefs::Start::Manager => self.show_manager(),
            Action::Dialog(file) => self.dialog(file.clone(), pass.to_vec()),
            Action::Connect(file) => crate::connect_now(self, file.as_deref(), pass),
            Action::Link(link) => crate::connect_link(self, link, pass),
            Action::Entry(path) => self.connect_entry(path, pass),
            Action::Manager => self.show_manager(),
            // Run in the calling process (main), never handed over.
            Action::List | Action::Import { .. } | Action::DirectoryPassword | Action::Help | Action::Version => {}
        }
    }

    /// A connection dialog on Default.rdp, whatever "Start with" says (the manager's
    /// ☰ › New Connection Dialog).
    pub fn new_dialog(self: &Rc<Self>) {
        self.dialog(None, Vec::new());
    }

    /// Show a connection dialog for `file` (else Default.rdp): the one showing it already,
    /// else a new one. (A dialog hidden otherwise than in the notification area belongs to
    /// its session, and stays so.)
    fn dialog(self: &Rc<Self>, file: Option<PathBuf>, switches: Vec<String>) {
        let file = file.map(|f| std::fs::canonicalize(&f).unwrap_or(f));
        let open = self.dialogs.borrow().iter().find(|d| d.node().is_none() && (d.window().is_visible() || self.in_tray(d)) && same_dialog(d.path().as_deref(), d.switches(), file.as_deref(), &switches)).cloned();
        if let Some(d) = open {
            d.window().present();
            return;
        }
        let d = Dialog::new(self, file, switches);
        self.show_dialog(d);
    }

    /// Show the new dialog `d`, one of ours until the user closes it. That asks first if
    /// changes to the directory would go with the app's last window (the manager asks
    /// itself).
    fn show_dialog(&self, d: Rc<Dialog>) {
        let (me, dw) = (self.me.clone(), Rc::downgrade(&d));
        d.window().connect_close_request(move |_| {
            let (Some(l), Some(d)) = (me.upgrade(), dw.upgrade()) else { return glib::Propagation::Proceed };
            if !d.closes_unasked.replace(false) && l.is_last(&d) && !l.all_saved() {
                let dw = dw.clone();
                prompts::unsaved(&d.window(), move || {
                    if let Some(d) = dw.upgrade() {
                        d.closes_unasked.set(true);
                        d.window().close();
                    }
                });
                return glib::Propagation::Stop;
            }
            if let Ok(mut v) = l.dialogs.try_borrow_mut() {
                v.retain(|x| !Rc::ptr_eq(x, &d));
            }
            glib::Propagation::Proceed
        });
        self.watch(&d.window());
        self.minimizes_to_tray(&d.app_window());
        d.window().present();
        self.dialogs.borrow_mut().push(d);
    }

    /// No other window is left from which the directory could be saved: neither the manager
    /// nor another dialog. (One hidden for its session doesn't count: it may go with it.)
    fn is_last(&self, d: &Rc<Dialog>) -> bool {
        self.manager.borrow().is_none() && !self.dialogs.borrow().iter().any(|x| !Rc::ptr_eq(x, d) && (x.window().is_visible() || self.in_tray(x)))
    }

    /// `d` is hidden in the notification area: shown again, it leaves it.
    fn in_tray(&self, d: &Dialog) -> bool {
        self.tray.borrow().as_ref().is_some_and(|t| t.holds(&d.window()))
    }

    /// Where questions and errors go: over dialog `of` when that shows, else over any
    /// dialog showing, else over the manager.
    fn parent(&self, of: Option<&Weak<Dialog>>) -> Option<gtk::Window> {
        let own = of.and_then(Weak::upgrade).map(|d| d.window()).filter(|w| w.is_visible());
        own.or_else(|| self.dialogs.borrow().iter().map(|d| d.window()).find(|w| w.is_visible())).or_else(|| self.manager_window())
    }

    /// The manager's window, while it shows.
    fn manager_window(&self) -> Option<gtk::Window> {
        self.manager.borrow().as_ref().map(|m| m.window()).filter(|w| w.is_visible())
    }

    /// Where session `id`'s questions go: over the window showing it (a window of ours,
    /// or the manager for a tab), else over the dialog it came from, else, for a
    /// connection of the directory, over the manager, else as [`parent`](Self::parent).
    fn session_parent(&self, id: u32) -> Option<gtk::Window> {
        let shown = self.views.borrow().get(&id).and_then(|(v, _)| v.widget().root()).and_then(|r| r.downcast::<gtk::Window>().ok()).filter(|w| w.is_visible());
        if shown.is_some() {
            return shown;
        }
        let (of, from_directory) = {
            let sessions = self.sessions.borrow();
            let r = sessions.get(&id);
            (r.and_then(|r| r.dialog.clone()), r.is_some_and(|r| r.node.is_some()))
        };
        let own = of.as_ref().and_then(Weak::upgrade).map(|d| d.window()).filter(|w| w.is_visible());
        own.or_else(|| from_directory.then(|| self.manager_window()).flatten()).or_else(|| self.parent(of.as_ref()))
    }

    /// Start a session (from `dialog`, if it came from one). `host` names its log; `temp`
    /// is a file that goes when it ends, and `settings` what `launch`'s file holds. Errors are shown (over the dialog when it shows).
    /// It shows in a window of ours (or its own windows, for full screen, several
    /// monitors and RemoteApp).
    pub fn start(&self, launch: Launch, settings: &rdpfile::RdpFile, host: &str, temp: Option<store::SessionFile>, dialog: Option<&Rc<Dialog>>) -> Option<u32> {
        let size = windowed_size(&launch.switches, Some(settings));
        let id = self.start_session(launch, host, temp, dialog, true)?;
        self.host_view(id, host, None, Place::Window(size));
        Some(id)
    }

    /// As [`start`](Self::start), for a connection opened from a file or `/v:`: in a
    /// window or a tab of the manager, as the preferences say. `recent` is its computer
    /// for the recent ones: noted now if the user asked for it (their own file, or none),
    /// else once it is connected.
    pub fn start_opened(&self, mut launch: Launch, settings: Option<&rdpfile::RdpFile>, host: &str, recent: Option<String>, temp: Option<store::SessionFile>) -> Option<u32> {
        let own = launch.trust.trusted() || launch.file.is_none();
        let later = if own {
            if let Some(r) = &recent {
                store::Recent::note(r);
            }
            None
        } else {
            recent
        };
        let size = windowed_size(&launch.switches, settings);
        let tab = self.prefs.get().files_open == crate::prefs::FilesOpen::Tab && !own_windows(&launch.switches, settings);
        if tab {
            launch.switches.push("--host-tab".into());
        }
        let id = self.start_session(launch, host, temp, None, true)?;
        if let Some(r) = self.sessions.borrow_mut().get_mut(&id) {
            r.recent = later;
        }
        self.host_view(id, host, None, if tab { Place::Tab } else { Place::Window(size) });
        Some(id)
    }

    /// Show hosted session `id` (named `name`, for entry `node`) at `place`, once it has
    /// said it doesn't need windows of its own.
    pub fn host_view(&self, id: u32, name: &str, node: Option<directory::NodeId>, place: Place) {
        let Some(sock) = self.take_host(id) else { return };
        let v = Viewport::new(sock);
        v.set_name(name);
        if let Some(n) = node {
            v.widget().set_widget_name(&n.to_string());
        }
        {
            // The viewport keeps its callbacks: they hold it weakly, or it would never go.
            let (me, v2) = (self.me.clone(), v.downgrade());
            v.on_hello(move |own_window, _fullscreen| {
                let (Some(l), Some(v2)) = (me.upgrade(), v2.upgrade()) else { return };
                match (place, own_window) {
                    // It shows itself: its tab goes, the link stays.
                    (Place::Tab, true) => {
                        if let Some(m) = l.manager.borrow().clone() {
                            m.close_tab_of(v2.widget().upcast_ref(), true);
                        }
                    }
                    (Place::Window(size), false) if v2.widget().parent().is_none() => {
                        l.show_in_window(&v2, size);
                    }
                    _ => {}
                }
            });
        }
        {
            let me = self.me.clone();
            v.on_refused(move || {
                if let Some(l) = me.upgrade() {
                    l.other_version(id);
                }
            });
        }
        {
            let (me, w) = (self.me.clone(), v.widget().downgrade());
            v.on_picture(move || {
                if let (Some(l), Some(w)) = (me.upgrade(), w.upgrade()) {
                    if let Some(m) = l.manager.borrow().clone() {
                        m.tab_loaded(w.upcast_ref());
                    }
                }
            });
        }
        {
            // Back from its own full screen: its window again (made now if it started
            // in full screen), and it draws there.
            let (me, v2, place) = (self.me.clone(), v.downgrade(), place);
            v.on_want_attach(move || {
                let (Some(l), Some(v2)) = (me.upgrade(), v2.upgrade()) else { return };
                match crate::session_window::window_of(v2.widget().upcast_ref()) {
                    Some(w) => w.present(),
                    None if v2.widget().parent().is_none() => {
                        // With several remote monitors, one's size.
                        let size = match (v2.monitor(), place) {
                            (Some((_, _, w, h)), _) => Some((w, h)),
                            (None, Place::Window(size)) => size,
                            (None, Place::Tab) => None,
                        };
                        l.show_in_window(&v2, size);
                    }
                    // Back to its tab.
                    None => {
                        if let Some(m) = l.manager.borrow().clone() {
                            m.show_tab_of(v2.widget().upcast_ref());
                        }
                    }
                }
                v2.attach();
            });
        }
        {
            // Ctrl+Alt+Enter: the window's full screen, or from a tab the session's own
            // (it comes back to the tab).
            let (w, v2) = (v.widget().downgrade(), v.downgrade());
            v.on_fullscreen(move || {
                if let (Some(w), Some(v2)) = (w.upgrade(), v2.upgrade()) {
                    if !crate::session_window::toggle_fullscreen_of(w.upcast_ref()) {
                        v2.detach_fullscreen();
                    }
                }
            });
        }
        {
            // The session ended: its tab or window goes.
            let (me, w) = (self.me.clone(), v.widget().downgrade());
            v.on_closed(move || {
                let (Some(l), Some(w)) = (me.upgrade(), w.upgrade()) else { return };
                if let Some(win) = crate::session_window::window_of(w.upcast_ref()) {
                    win.destroy();
                } else if let Some(m) = l.manager.borrow().clone() {
                    m.close_tab_of(w.upcast_ref(), false);
                }
            });
        }
        self.views.borrow_mut().insert(id, (v.clone(), node));
        if place == Place::Tab {
            self.show_in_tab(&v);
        }
    }

    /// Show viewport `v` in a tab of the manager (opened if need be), in front.
    pub fn show_in_tab(&self, v: &Viewport) {
        let Some(me) = self.me.upgrade() else { return };
        me.show_manager();
        let m = self.manager.borrow().clone();
        match m {
            Some(m) => {
                m.add_tab(v);
                m.window().present();
            }
            // No manager (its directory wasn't opened): a window, rather than nowhere.
            None => {
                self.show_in_window(v, None);
            }
        }
    }

    /// Show viewport `v` in a window of ours.
    pub fn show_in_window(&self, v: &Viewport, size: Option<(u32, u32)>) -> adw::ApplicationWindow {
        let me = self.me.upgrade().expect("the launcher lives while its windows do");
        let win = crate::session_window::open(&me, v, size);
        self.watch(&win);
        win
    }

    /// The widget showing hosted session `id`, if it has one.
    pub fn view_widget(&self, id: u32) -> Option<gtk::Widget> {
        self.views.borrow().get(&id).map(|(v, _)| v.widget().clone().upcast())
    }

    /// Bring forward the window of ours showing entry `node`; false if none does.
    pub fn present_window_of(&self, node: directory::NodeId) -> bool {
        let views = self.views.borrow();
        let found = views.values().filter(|(_, n)| *n == Some(node)).find_map(|(v, _)| crate::session_window::window_of(v.widget().upcast_ref()));
        found.map(|w| w.present()).is_some()
    }

    /// As [`start`](Self::start); `hosted`: shown in a tab, its host socket kept for the
    /// tab to take ([`take_host`](Self::take_host)).
    pub fn start_session(&self, launch: Launch, host: &str, temp: Option<store::SessionFile>, dialog: Option<&Rc<Dialog>>, hosted: bool) -> Option<u32> {
        let dialog = dialog.map(Rc::downgrade);
        let id = self.next.get();
        self.next.set(id + 1);
        let log = store::log_dir().filter(|_| !self.inherit_output).and_then(|d| {
            store::own_folder(&d).ok()?;
            spawn::prune_logs(&d, 30);
            let stamp = glib::DateTime::now_local().ok()?.format("%Y%m%d-%H%M%S").ok()?;
            Some(d.join(spawn::log_name(&format!("{stamp}-{id}"), host)))
        });
        let started = match spawn::start(&self.binary, &launch, log.as_deref(), hosted) {
            Ok(s) => s,
            Err(e) => {
                self.show_error(&format!("Couldn't start {}: {e}", self.binary.display()), None, dialog.as_ref());
                return None;
            }
        };
        let pid = started.child.id();
        eprintln!("session {id}: started {} (pid {pid}){}", self.binary.display(), log.as_ref().map_or(String::new(), |l| format!(", log {}", l.display())));
        let Ok(reader) = started.socket.try_clone() else {
            // The session is already running, but without its socket nothing could answer
            // it or learn that it ended. Stop it and reap it here.
            let mut child = started.child;
            let _ = child.kill();
            let _ = child.wait();
            self.show_error("Couldn't set up the session's socket.", log, dialog.as_ref());
            return None;
        };
        self.sessions.borrow_mut().insert(
            id,
            Running {
                host: host.to_string(),
                writer: started.socket,
                log,
                _temp: temp,
                dialog,
                connected: false,
                cancelled: false,
                stopped: false,
                other_version: false,
                ended: None,
                exit: None,
                read_out: false,
                dialogs: Vec::new(),
                provided: Vec::new(),
                node: None,
                pid,
                recent: None,
                host_socket: started.host,
                _hold: self.app.hold(),
            },
        );
        // Lines from the session, read on a thread and handled here. (None: it is of
        // another version, and nothing more is read.)
        let (tx, rx) = async_channel::unbounded::<Option<ToLauncher>>();
        std::thread::spawn(move || {
            let mut r = LineReader::new(reader);
            loop {
                let line = match r.read_line() {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("session {id}: its socket stops here: {e}");
                        break;
                    }
                };
                match promptproto::from_session(&line) {
                    Ok(Some(m)) => {
                        if tx.send_blocking(Some(m)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("session {id}: {e}; its prompts are closed");
                        if promptproto::hello_version(&line).is_some() {
                            let _ = tx.send_blocking(None);
                        }
                        break;
                    }
                }
            }
            // Nothing more is read: the session's question would wait for good on a
            // socket the launcher still holds open. Shut down, it reads the end, cancels
            // and ends, which the child watch still sees.
            let _ = r.get_ref().shutdown(std::net::Shutdown::Both);
        });
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            while let Ok(m) = rx.recv().await {
                let Some(l) = me.upgrade() else { return };
                match m {
                    Some(m) => l.on_message(id, m),
                    None => l.other_version(id),
                }
            }
            if let Some(l) = me.upgrade() {
                l.on_read_out(id);
            }
        });
        // `started.child` isn't waited on: GLib reaps it and tells us here.
        let me = self.me.clone();
        glib::child_watch_add_local(glib::Pid(pid as i32), move |_, status| {
            if let Some(l) = me.upgrade() {
                l.on_exit(id, status);
            }
        });
        self.notify_manager();
        Some(id)
    }

    /// The manager in place of `dialog`: the dialog hides, and comes back when the
    /// manager closes, if it was the first to open it.
    pub fn show_manager_from(self: &Rc<Self>, dialog: &Rc<Dialog>) {
        self.show_manager();
        if self.manager.borrow().is_some() {
            crate::surfaces::hide(&dialog.window());
            stand_in_for(&mut self.manager_from.borrow_mut(), dialog, &self.dialogs.borrow());
        }
    }

    /// The connection manager: the one open, else a new one.
    pub fn show_manager(self: &Rc<Self>) {
        let open = self.manager.borrow().clone();
        match open {
            Some(m) => m.window().present(),
            None => {
                self.manager_opening.set(true);
                let m = crate::manager::Manager::new(self);
                self.manager_opening.set(false);
                let me = self.me.clone();
                m.window().connect_close_request(move |_| {
                    if let Some(l) = me.upgrade() {
                        // With tabs open, it asks first and closes again once answered.
                        let open = l.manager.borrow().clone();
                        if open.is_some_and(|m| !m.may_close()) {
                            return glib::Propagation::Stop;
                        }
                        // Its tabs go with it, and their sessions end. Taken out first: a tab
                        // whose session already went closes now, and looks for the manager.
                        let m = l.manager.borrow_mut().take();
                        if let Some(m) = m {
                            m.disconnect_tabs();
                        }
                        // Back to the first dialog it replaced; `tidy` closes the others.
                        let from = std::mem::take(&mut *l.manager_from.borrow_mut());
                        let back = first_open(&from, &l.dialogs.borrow());
                        if let Some(d) = back {
                            d.window().present();
                        }
                        glib::idle_add_local_once(move || l.tidy());
                    }
                    glib::Propagation::Proceed
                });
                self.watch(&m.window());
                self.minimizes_to_tray(&m.app_window());
                m.window().present();
                *self.manager.borrow_mut() = Some(m);
            }
        }
    }

    /// Edit directory entry `id` (its settings and account): the editor open for it, else
    /// a new one. (Also one hidden in the notification area: a second editor's changes
    /// would be lost to the first one's, or the first one's to the second's.)
    pub fn edit_node(self: &Rc<Self>, id: directory::NodeId) {
        let open = self.dialogs.borrow().iter().find(|d| d.node() == Some(id)).cloned();
        if let Some(d) = open {
            return d.window().present();
        }
        let Some(d) = Dialog::for_entry(self, id) else { return };
        self.show_dialog(d);
    }

    /// Add what was kept of a file as a connection at the top of the directory (opened, or
    /// created, first), named after its computer, then show it in the manager. Someone
    /// else's file gets accounts of its own, as Import gives it.
    pub fn add_to_directory(self: &Rc<Self>, kept: directory::import::Kept) {
        if self.directory.borrow().is_none() {
            let me = self.me.clone();
            self.ensure_directory(move |ok| {
                if let (true, Some(l)) = (ok, me.upgrade()) {
                    l.add_to_directory(kept);
                }
            });
            return;
        }
        let added = {
            let mut store = self.directory.borrow_mut();
            let Some(s) = store.as_mut() else { return };
            let (directory::import::Kept::Own(file) | directory::import::Kept::Foreign(file)) = &kept;
            let stem = crate::model::computer(file).unwrap_or_else(|| "Connection".into());
            let root = s.dir.root;
            directory::import::add_connection(&mut s.dir, root, &stem, &kept)
        };
        match added {
            Ok(id) => {
                let me = self.me.clone();
                self.save_directory(None, move |saved| {
                    let Some(l) = me.upgrade() else { return };
                    // Not saved: the error shows, over the dialog perhaps, or the user took
                    // the directory's other version.
                    if !saved {
                        return l.refresh_manager();
                    }
                    l.show_manager();
                    let m = l.manager.borrow().clone();
                    if let Some(m) = m {
                        m.reload();
                        m.show_node(id);
                        m.toast("Saved to the directory");
                    }
                });
            }
            Err(e) => self.show_error(&format!("Couldn't add it to the directory: {e}"), None, None),
        }
    }

    /// Show the directory again in the manager, if open.
    pub fn refresh_manager(&self) {
        let m = self.manager.borrow().clone();
        if let Some(m) = m {
            m.reload();
        }
    }

    /// Tell the manager, if open, that sessions changed.
    fn notify_manager(&self) {
        let m = self.manager.borrow().clone();
        if let Some(m) = m {
            glib::idle_add_local_once(move || m.refresh_sessions());
        }
    }

    /// The running sessions, oldest first.
    pub fn sessions(&self) -> Vec<SessionInfo> {
        let mut v: Vec<SessionInfo> = self.sessions.borrow().iter().map(|(id, r)| SessionInfo { id: *id, host: r.host.clone(), connected: r.connected, node: r.node }).collect();
        v.sort_by_key(|s| s.id);
        v
    }

    /// End session `id` (as closing its window does): asked over its host socket where it
    /// has one, so that it disconnects from the server and exits on its own; with a
    /// signal if it has none, or is still running [`DISCONNECT_GRACE`] later (#23).
    pub fn disconnect(&self, id: u32) {
        let view = self.views.borrow().get(&id).map(|(v, _)| v.clone()).filter(|v| !v.is_closed());
        let how = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(r) = sessions.get_mut(&id) else { return };
            let how = ending(r.stopped, view.is_some());
            r.stopped = true;
            how
        };
        match (how, view) {
            (Ending::Ask, Some(v)) => {
                v.disconnect();
                let me = self.me.clone();
                glib::timeout_add_local_once(DISCONNECT_GRACE, move || {
                    let Some(l) = me.upgrade() else { return };
                    if l.sessions.borrow().contains_key(&id) {
                        eprintln!("session {id}: still running {} s after Disconnect; ended with a signal", DISCONNECT_GRACE.as_secs());
                        l.terminate(id);
                    }
                });
            }
            (Ending::Ask, None) | (Ending::Signal, _) => self.terminate(id),
            (Ending::Already, _) => {}
        }
    }

    /// The tab or window showing `v` was closed: its session ends, as with
    /// [`disconnect`](Self::disconnect). Nothing if it has ended already: how it did is
    /// still to be said.
    pub fn disconnect_view(&self, v: &Viewport) {
        if v.is_closed() {
            return;
        }
        let id = self.views.borrow().iter().find(|(_, (x, _))| x.same(v)).map(|(id, _)| *id);
        match id {
            Some(id) => self.disconnect(id),
            None => v.disconnect(),
        }
    }

    /// Send session `id` SIGTERM, while it runs.
    fn terminate(&self, id: u32) {
        if let Some(r) = self.sessions.borrow().get(&id) {
            if r.exit.is_none() {
                // SAFETY: a signal to our own child, which GLib hasn't reaped yet (its
                // exit hasn't been told).
                unsafe { libc::kill(r.pid as i32, libc::SIGTERM) };
            }
        }
    }

    /// The open directory, if any.
    pub fn store(&self) -> std::cell::Ref<'_, Option<directory::Store>> {
        self.directory.borrow()
    }

    pub fn store_mut(&self) -> std::cell::RefMut<'_, Option<directory::Store>> {
        self.directory.borrow_mut()
    }

    /// Save the open directory. If it changed on disk meanwhile, ask: reload it (losing
    /// this change), keep this version, or save this one as a copy. `done`, called once
    /// that is settled, gets whether the change is on disk now: `false` when it couldn't
    /// be saved (the user was told why), or the user took the other version or closed the
    /// question.
    pub fn save_directory(self: &Rc<Self>, parent: Option<&gtk::Window>, done: impl FnOnce(bool) + 'static) {
        // Not borrowed while `done` runs: it may read the directory.
        let Some(r) = self.save_as(directory::Store::save) else { return done(false) };
        match r {
            Ok(()) => {
                // (What was asked about, too, if the file is as it was read again.)
                self.settle(true);
                done(true)
            }
            Err(e @ (directory::Error::ChangedOnDisk | directory::Error::KeysChangedOnDisk)) => {
                let keys = matches!(e, directory::Error::KeysChangedOnDisk);
                self.ask_changed(keys, parent, Box::new(done));
                // What was changed shows behind the question.
                self.refresh_manager();
            }
            // The directory itself was saved: what is on disk is what is shown, and only
            // its older backups wait for the next save.
            Err(e @ directory::Error::BackupsNotRekeyed(_)) => {
                self.show_error(&format!("Couldn't finish saving the connections directory: {e}"), None, None);
                self.settle(true);
                done(true)
            }
            Err(e) => {
                self.couldnt_save(&e);
                done(false)
            }
        }
    }

    fn couldnt_save(&self, e: &directory::Error) {
        self.show_error(&format!("Couldn't save the connections directory: {e}\n\nThe changes stay open here until rustytsc closes, and are saved with the next ones."), None, None);
    }

    /// Ask what to do about a directory that changed on disk, for `done`'s save. One
    /// question at a time, for every save it holds up: asked already, it comes forward.
    fn ask_changed(self: &Rc<Self>, keys: bool, parent: Option<&gtk::Window>, done: Saved) {
        if !self.asking() {
            let mut waiting = self.take_waiting();
            waiting.push(done);
            return self.question_changed(keys, None, parent, waiting);
        }
        let shown = self.question.borrow_mut().as_mut().and_then(|q| {
            q.waiting.push(done);
            q.dialog.clone()
        });
        if let Some(w) = shown.and_then(|d| d.root()).and_downcast::<gtk::Window>() {
            w.present();
        }
    }

    /// The question itself; `waiting` for its answer. `trouble`: what became of the last one.
    fn question_changed(self: &Rc<Self>, keys: bool, trouble: Option<&str>, parent: Option<&gtk::Window>, waiting: Vec<Saved>) {
        // The password may have been changed because it leaked: the copy is then opened by
        // the keyring alone, under a key of its own. Without a keyring slot, only the
        // password from before can open it, and the dialog says so.
        let keyring_copy = keys && self.directory.borrow().as_ref().is_some_and(|s| s.has_keyring());
        let (title, body) = if keyring_copy {
            (
                "The directory's password changed meanwhile",
                "Another rustytsc changed the connections directory's password since it was opened here. Reload it to see that version (it opens with the new password), or save this one as a copy, which only your desktop keyring opens.",
            )
        } else if keys {
            (
                "The directory's password changed meanwhile",
                "Another rustytsc changed the connections directory's password since it was opened here. Reload it to see that version (it opens with the new password), or save this one as a copy. The copy opens with the password the directory had before, not with the new one.",
            )
        } else {
            (
                "The directory changed meanwhile",
                "Another rustytsc (or a sync) changed the connections directory since it was opened here. Reload it to see that version, keep this one (the other becomes the newest backup), or save this one as a copy.",
            )
        };
        let body = trouble.map_or_else(|| body.to_string(), |t| format!("{t}\n\n{body}"));
        let d = adw::AlertDialog::new(Some(title), Some(&body));
        d.set_body_use_markup(false);
        // A password changed elsewhere: keeping this version would bring the old password
        // back, so it is not offered.
        if keys {
            d.add_responses(&[("copy", "Save a _Copy…"), ("reload", "_Reload")]);
            d.set_response_appearance("reload", adw::ResponseAppearance::Suggested);
            d.set_default_response(Some(if trouble.is_some() { "copy" } else { "reload" }));
        } else {
            d.add_responses(&[("copy", "Save a _Copy…"), ("reload", "_Reload"), ("keep", "_Keep Mine")]);
            d.set_response_appearance("keep", adw::ResponseAppearance::Suggested);
            d.set_default_response(Some("keep"));
        }
        let id = self.questions.get().wrapping_add(1);
        self.questions.set(id);
        *self.question.borrow_mut() = Some(Question { id, dialog: None, waiting });
        let over = parent.cloned();
        self.put_question(&d, parent, move |l, answer| match answer {
            "keep" => l.keep_mine(over.as_ref()),
            "copy" if keyring_copy => l.save_keyring_copy(id, over.clone()),
            "copy" => l.save_copy_then_reload(if keys { CopyKeys::OldPassword } else { CopyKeys::Same }, over.as_ref()),
            "reload" => l.reload_directory(),
            // Closed (as its window's close button does too): not an answer. Reload would
            // lose the change, so it stays here, and the next save asks again.
            _ => l.leave_unsaved(over.as_ref()),
        });
    }

    /// The question was closed without an answer: said over `over`, where it showed.
    fn leave_unsaved(&self, over: Option<&gtk::Window>) {
        let shown: Vec<Rc<Dialog>> = self.dialogs.borrow().iter().filter(|d| d.window().is_visible()).cloned().collect();
        let manager = self.manager.borrow().clone();
        match (shown.iter().find(|d| Some(&d.window()) == over), manager) {
            (Some(d), _) => d.toast(NOT_SAVED),
            (None, Some(m)) => m.toast(NOT_SAVED),
            (None, None) => shown.iter().for_each(|d| d.toast(NOT_SAVED)),
        }
        self.settle(false);
    }

    /// Show `d` as the question's dialog, and `then` carry out its answer: from the main
    /// loop, as the dialog's own window may be closed by it.
    fn put_question(self: &Rc<Self>, d: &adw::AlertDialog, parent: Option<&gtk::Window>, then: impl Fn(&Rc<Self>, &str) + 'static) {
        d.set_close_response("close");
        if let Some(q) = self.question.borrow_mut().as_mut() {
            q.dialog = Some(d.clone());
        }
        let me = self.me.clone();
        let then = Rc::new(then);
        d.connect_response(None, move |d, answer| {
            let Some(l) = me.upgrade() else { return };
            // Settled without it (`settle` closes the dialog).
            let id = match l.question.borrow_mut().as_mut() {
                Some(q) if q.dialog.as_ref() == Some(d) => {
                    q.dialog = None;
                    q.id
                }
                _ => return,
            };
            let (then, answer) = (then.clone(), answer.to_string());
            glib::idle_add_local_once(move || {
                if l.asks(id) {
                    then(&l, &answer);
                }
            });
        });
        prompts::present(d, parent);
    }

    /// Whether the question shows, or its answer is being carried out. (Its dialog has no
    /// window any more when that went with the question in it.)
    fn asking(&self) -> bool {
        self.question.borrow().as_ref().is_some_and(|q| q.dialog.as_ref().is_none_or(|d| d.root().is_some()))
    }

    /// Whether question `id` is still to be settled.
    fn asks(&self, id: u32) -> bool {
        self.question.borrow().as_ref().is_some_and(|q| q.id == id)
    }

    /// The question goes, and what waits for it with it: asked in another way, or answered.
    fn take_waiting(&self) -> Vec<Saved> {
        self.question.borrow_mut().take().map(|q| q.waiting).unwrap_or_default()
    }

    /// The question is settled, if there is one: what waits for it learns whether it was
    /// `saved`.
    fn settle(&self, saved: bool) {
        let q = self.question.borrow_mut().take();
        let Some(q) = q else { return };
        if let Some(d) = q.dialog.filter(|d| d.root().is_some()) {
            d.force_close();
        }
        for w in q.waiting {
            w(saved);
        }
    }

    /// "Keep Mine": this version over the one on disk.
    fn keep_mine(self: &Rc<Self>, parent: Option<&gtk::Window>) {
        match self.save_as(directory::Store::save_anyway) {
            Some(Ok(())) => self.settle(true),
            // Saved, as in `save_directory`: only its older backups wait.
            Some(Err(e @ directory::Error::BackupsNotRekeyed(_))) => {
                self.show_error(&format!("Couldn't finish saving the connections directory: {e}"), None, None);
                self.settle(true)
            }
            // Its password changed too, since the question.
            Some(Err(directory::Error::KeysChangedOnDisk)) => {
                let waiting = self.take_waiting();
                self.question_changed(true, None, parent, waiting)
            }
            Some(Err(e)) => {
                self.couldnt_save(&e);
                self.settle(false)
            }
            None => self.settle(false),
        }
    }

    /// The copy "Save a Copy…" makes when the directory's password changed elsewhere and
    /// it has a keyring slot: one only the keyring opens. The keyring's key is asked off
    /// the main thread (unlocking it may wait for the user), then the copy is saved and
    /// the directory reloaded. When the keyring can't give it, the user may still keep
    /// the changes in a copy that the password from before opens. For question `question`.
    fn save_keyring_copy(self: &Rc<Self>, question: u32, parent: Option<gtk::Window>) {
        let Some(id) = self.directory.borrow().as_ref().map(|s| s.id()) else {
            return self.save_copy_then_reload(CopyKeys::OldPassword, parent.as_ref());
        };
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let fetched = gio::spawn_blocking(move || directory::Secrets::get(&directory::keyring::Keyring, &id)).await.unwrap_or_else(|_| Err("it stopped unexpectedly".into()));
            // (Settled meanwhile: the directory was locked.)
            let Some(l) = me.upgrade().filter(|l| l.asks(question)) else { return };
            let why = match fetched {
                Ok(Some(key)) => return l.save_copy_then_reload(CopyKeys::KeyringOnly(id, crate::prefs::Fetched(Ok(Some(key)))), parent.as_ref()),
                Ok(None) => "the keyring doesn't have this directory's key".to_string(),
                Err(e) => e,
            };
            let d = adw::AlertDialog::new(
                Some("The keyring can't open a copy"),
                Some(&format!("Couldn't get the connections directory's key from the desktop keyring ({why}), so no copy only the keyring opens can be saved.\n\nSave this version as a copy that opens with the password the directory had before, or reload the directory and lose the changes made here.")),
            );
            d.set_body_use_markup(false);
            d.add_responses(&[("reload", "_Reload"), ("copy", "Save a _Copy")]);
            d.set_default_response(Some("copy"));
            let over = parent.clone();
            l.put_question(&d, parent.as_ref(), move |l, answer| match answer {
                "copy" => l.save_copy_then_reload(CopyKeys::OldPassword, over.as_ref()),
                "reload" => l.reload_directory(),
                _ => l.leave_unsaved(over.as_ref()),
            });
        });
    }

    /// Save the open directory as a copy beside it, say where, and reload the directory.
    /// Without the copy it isn't reloaded, which would lose the changes: the question comes
    /// back, saying why.
    fn save_copy_then_reload(self: &Rc<Self>, copy: CopyKeys, parent: Option<&gtk::Window>) {
        let path = directory::default_path().with_extension(format!("copy-{}.rtd", glib::DateTime::now_local().ok().and_then(|t| t.format("%Y%m%d-%H%M%S").ok()).unwrap_or_default()));
        let r = self.directory.borrow().as_ref().map(|s| match &copy {
            // Another directory open meanwhile: its key would wrap this one's.
            CopyKeys::KeyringOnly(id, _) if *id != s.id() => Err(directory::Error::Invalid("another connections directory is open now".into())),
            CopyKeys::KeyringOnly(_, key) => s.save_copy_keyring_only(&path, key),
            CopyKeys::OldPassword | CopyKeys::Same => s.save_copy(&path),
        });
        match r {
            Some(Err(e)) => {
                let waiting = self.take_waiting();
                let keys = !matches!(copy, CopyKeys::Same);
                return self.question_changed(keys, Some(&format!("Couldn't save a copy: {e}")), parent, waiting);
            }
            Some(Ok(written)) => {
                // Imported again, unchanged, it is the user's own.
                if let Err(e) = crate::store::record_saved(&path, &written) {
                    eprintln!("rustytsc: couldn't record the copy as trusted: {e}");
                }
                let text = match copy {
                    CopyKeys::KeyringOnly(..) => format!("This version was saved as {}, which only your desktop keyring opens. The directory shows the other version now.", path.display()),
                    CopyKeys::OldPassword => format!("This version was saved as {}, which opens with the password the directory had before. The directory shows the other version now.", path.display()),
                    CopyKeys::Same => format!("This version was saved as {}. The directory shows the other version now.", path.display()),
                };
                self.show_error(&text, None, None)
            }
            // (Locked: that settled the question.)
            None => return self.settle(false),
        }
        self.reload_directory();
    }

    /// Read the directory again from disk (it was opened, so the keyring or the password
    /// opened it; asked again if needed). What waits for the question learns that it wasn't
    /// saved, once the other version is there (or couldn't be opened).
    fn reload_directory(self: &Rc<Self>) {
        // No longer asked: its dialog for the password may stay unanswered.
        let waiting = self.take_waiting();
        self.directory.borrow_mut().take();
        self.unsaved.set(false);
        let me = self.me.clone();
        self.open_directory(
            None,
            Box::new(move |_| {
                if let Some(l) = me.upgrade() {
                    l.refresh_manager();
                }
                for w in waiting {
                    w(false);
                }
            }),
        );
        self.refresh_manager();
    }

    /// The directory, open: opened if it exists (asking for its password if need be),
    /// else created. `then(true)` once it is open; `then(false)` if it wasn't (the user
    /// cancelled, or was told why).
    pub fn ensure_directory(self: &Rc<Self>, then: impl FnOnce(bool) + 'static) {
        if self.opening.borrow().is_some() {
            return self.after_opening(Box::new(move |l| l.ensure_directory(then)));
        }
        if self.directory.borrow().is_some() {
            then(true);
        } else if directory::default_path().exists() {
            self.open_directory(None, Box::new(then));
        } else {
            self.create_directory(then);
        }
    }

    /// A new, empty directory: opened by the keyring, else by a password asked for here.
    /// The keyring is asked off the main thread (see [`open_directory`](Self::open_directory)).
    pub fn create_directory(self: &Rc<Self>, then: impl FnOnce(bool) + 'static) {
        if self.opening.borrow().is_some() {
            return self.after_opening(Box::new(move |l| l.ensure_directory(then)));
        }
        let path = directory::default_path();
        let work = {
            let path = path.clone();
            move || {
                let mut s = directory::Store::create(&path, directory::Directory::new(), Some(&directory::keyring::Keyring), None)?;
                match s.save() {
                    Ok(()) => Ok(s),
                    Err(e) => {
                        // Its key goes with it: nothing would ever use it.
                        let _ = directory::Secrets::clear(&directory::keyring::Keyring, &s.id());
                        Err(e)
                    }
                }
            }
        };
        self.off_main(work, move |l, r| match r {
            Ok(s) => {
                *l.directory.borrow_mut() = Some(s);
                then(true)
            }
            Err(directory::Error::Keyring(why)) => {
                // As in [`opened`](Self::opened): the manager stops saying the keyring
                // is being asked.
                l.refresh_manager();
                let me = l.me.clone();
                let d = prompts::new_directory_password(&why, move |pw| {
                    let Some(l) = me.upgrade() else { return };
                    let Some(pw) = pw else { return then(false) };
                    l.create_with_password(path, pw, Box::new(then));
                });
                prompts::present(&d, l.parent(None).as_ref());
            }
            Err(e) => {
                l.show_error(&format!("Couldn't create the connections directory: {e}"), None, None);
                then(false)
            }
        });
    }

    /// `--connect=Group/Name`: open the directory (asking for its password if the
    /// keyring can't), then connect that entry.
    pub fn connect_entry(self: &Rc<Self>, path: &str, pass: &[String]) {
        let hold = self.app.hold();
        let me = self.me.clone();
        let (path, pass) = (path.to_string(), pass.to_vec());
        self.open_directory(
            None,
            Box::new(move |ok| {
                let _ = &hold;
                if let (true, Some(l)) = (ok, me.upgrade()) {
                    l.connect_opened(&path, &pass);
                }
            }),
        );
    }

    /// Make sure the directory is open, then `then(true)`; `then(false)` if it can't be
    /// (the user was told why, or cancelled). With no directory yet, `then(false)`
    /// without a word (the manager offers to create one).
    pub fn open_directory(self: &Rc<Self>, password: Option<Zeroizing<String>>, then: Box<dyn FnOnce(bool)>) {
        if self.opening.borrow().is_some() {
            return self.after_opening(Box::new(move |l| l.open_directory(password, then)));
        }
        if self.directory.borrow().is_some() {
            return then(true);
        }
        let path = directory::default_path();
        if !path.exists() {
            if self.manager.borrow().is_none() && !self.manager_opening.get() {
                self.show_error("There is no connections directory yet. Create one in the connection manager (rustytsc --manager), or in a terminal with\nrustytsc --import=FILE.rdp (or a folder of them).", None, None);
            }
            return then(false);
        }
        // Once locked, only its password opens it again; the keyring if it has none any
        // more (removed meanwhile by `rustytsc --directory-password`).
        let locked = self.locked.get() && !opens_without_password(&path);
        let open = move |password: Option<&str>| {
            let keyring = (!locked).then_some(&directory::keyring::Keyring as &dyn directory::Secrets);
            directory::Store::open(&path, keyring, password)
        };
        match password {
            // A password typed: its key derivation runs off the main thread.
            Some(pw) => self.off_main(move || open(Some(pw.as_str())), move |l, r| l.opened(r, locked, then)),
            // Locked: the keyring isn't asked, so the answer (its password is needed)
            // comes at once.
            None if locked => self.opened(open(None), locked, then),
            // The keyring, off the main thread too: libsecret's calls return only once
            // an unlock prompt it shows is answered, and the main loop draws the
            // sessions shown here meanwhile.
            None => self.off_main(move || open(None), move |l, r| l.opened(r, locked, then)),
        }
    }

    /// Whether the directory is being opened or created off the main thread.
    pub fn is_opening(&self) -> bool {
        self.opening.borrow().is_some()
    }

    /// While the directory is being opened or created off the main thread, keep `call`
    /// to run once that is done.
    fn after_opening(&self, call: Waiting) {
        if let Some(waiting) = self.opening.borrow_mut().as_mut() {
            waiting.push(call);
        }
    }

    /// Run `work` (opening or creating the directory: the keyring, which may wait for
    /// its unlock prompt, or a password's Argon2id, 64 MiB, a few hundred milliseconds)
    /// off the main thread, which draws the sessions shown in tabs and windows, then
    /// `done` with its result here. Calls that need the directory
    /// meanwhile wait, and run in order after `done`, as they would have run after a
    /// main loop blocked for that long.
    fn off_main<T: Send + 'static>(self: &Rc<Self>, work: impl FnOnce() -> Result<T, directory::Error> + Send + 'static, done: impl FnOnce(&Rc<Self>, Result<T, directory::Error>) + 'static) {
        *self.opening.borrow_mut() = Some(Vec::new());
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let r = gio::spawn_blocking(work).await.unwrap_or_else(|_| Err(directory::Error::Invalid("it stopped unexpectedly".into())));
            let Some(l) = me.upgrade() else { return };
            let waiting = l.opening.borrow_mut().take().unwrap_or_default();
            done(&l, r);
            for call in waiting {
                call(&l);
            }
        });
    }

    /// A new directory opened by `password` only (the keyring can't keep its key),
    /// created and first saved off the main thread.
    fn create_with_password(self: &Rc<Self>, path: PathBuf, password: Zeroizing<String>, then: Box<dyn FnOnce(bool)>) {
        if self.opening.borrow().is_some() {
            return self.after_opening(Box::new(move |l| l.create_with_password(path, password, then)));
        }
        let work = move || directory::Store::create(&path, directory::Directory::new(), None, Some(&password)).and_then(|mut s| s.save().map(|_| s));
        self.off_main(work, move |l, r| match r {
            Ok(s) => {
                *l.directory.borrow_mut() = Some(s);
                then(true)
            }
            Err(e) => {
                l.show_error(&format!("Couldn't create the connections directory: {e}"), None, None);
                then(false)
            }
        });
    }

    /// What opening the directory came to: open it, ask for its password, or say why
    /// it can't be opened.
    fn opened(self: &Rc<Self>, r: Result<directory::Store, directory::Error>, locked: bool, then: Box<dyn FnOnce(bool)>) {
        match r {
            Ok(s) => {
                *self.directory.borrow_mut() = Some(s);
                if self.locked.replace(false) {
                    eprintln!("directory: unlocked");
                }
                // Counted from now. (Not `touch`: the time before was the lock's own.)
                self.active.set(crate::prefs::since_boot());
                then(true)
            }
            Err(e @ (directory::Error::NeedPassword | directory::Error::WrongPassword)) => {
                // The manager's left side no longer says the keyring is being asked:
                // closed, or locked, while the password is.
                self.refresh_manager();
                let me = self.me.clone();
                let d = prompts::directory_password(matches!(e, directory::Error::WrongPassword), locked, move |pw| match (pw, me.upgrade()) {
                    (Some(pw), Some(l)) => l.open_directory(Some(pw), then),
                    _ => then(false),
                });
                prompts::present(&d, self.parent(None).as_ref());
            }
            Err(e) => {
                self.show_error(&format!("Couldn't open the connections directory: {e}"), None, None);
                then(false)
            }
        }
    }

    /// Connect the entry at `path` of the open directory.
    fn connect_opened(self: &Rc<Self>, path: &str, pass: &[String]) {
        let found = self.directory.borrow().as_ref().map(|s| s.dir.find(path));
        match found {
            // In a tab when the preferences say so (as the manager's Connect).
            Some(Ok(id)) if self.prefs.get().files_open == crate::prefs::FilesOpen::Tab && !self.is_full_screen(id) => {
                let mut pass = pass.to_vec();
                pass.push("--host-tab".into());
                let Some(session) = self.connect_node_hosted(id, &pass, true) else { return };
                let name = self.directory.borrow().as_ref().and_then(|s| s.dir.get(id).map(|n| n.name.clone())).unwrap_or_default();
                self.host_view(session, &name, Some(id), Place::Tab);
            }
            Some(Ok(id)) => self.connect_node(id, pass),
            Some(Err(e)) => self.show_error(&format!("{e}."), None, None),
            None => {}
        }
    }

    /// Whether entry `node` is set to full screen, itself or by a group above it. One with
    /// no size set isn't, though full screen is the default: it opens in a tab.
    pub fn is_full_screen(&self, node: directory::NodeId) -> bool {
        self.directory.borrow().as_ref().is_some_and(|s| full_screen(&directory::resolve::to_rdp(&s.dir, node)))
    }

    /// Whether a session of entry `node` runs that hasn't been told to end. Not for a
    /// RemoteApp entry: starting its program again is no second desktop.
    pub fn is_open(&self, node: directory::NodeId) -> bool {
        let program = self.directory.borrow().as_ref().is_some_and(|s| directory::resolve::to_rdp(&s.dir, node).get_int("remoteapplicationmode") == Some(1));
        !program && self.sessions.borrow().values().any(|r| r.node == Some(node) && r.exit.is_none() && r.ended.is_none() && !r.stopped)
    }

    /// Connect entry `id` of the open directory: its effective settings in a private
    /// runtime file, its accounts kept to answer the session's questions.
    /// In a window of ours (or its own windows: full screen, several monitors, RemoteApp).
    pub fn connect_node(self: &Rc<Self>, node: directory::NodeId, pass: &[String]) {
        let Some(id) = self.connect_node_hosted(node, pass, true) else { return };
        let (name, size) = {
            let guard = self.directory.borrow();
            let Some(s) = guard.as_ref() else { return };
            let name = s.dir.get(node).map(|n| n.name.clone()).unwrap_or_default();
            (name, file_size(&directory::resolve::to_rdp(&s.dir, node)))
        };
        self.host_view(id, &name, Some(node), Place::Window(size));
    }

    /// The host socket of session `id` (started for a tab), once.
    pub fn take_host(&self, id: u32) -> Option<std::os::unix::net::UnixStream> {
        self.sessions.borrow_mut().get_mut(&id).and_then(|r| r.host_socket.take())
    }

    /// Connect entry `node`; `hosted`: shown in a tab (take its socket with
    /// [`take_host`](Self::take_host)). The session's id.
    pub fn connect_node_hosted(self: &Rc<Self>, node: directory::NodeId, pass: &[String], hosted: bool) -> Option<u32> {
        use directory::{resolve, Account, Kind};
        let found = {
            let guard = self.directory.borrow();
            let s = guard.as_ref()?;
            match s.dir.get(node) {
                Some(n) if n.kind == Kind::Connection => {
                    let file = resolve::to_rdp(&s.dir, node);
                    let host = crate::model::computer(&file).unwrap_or_default();
                    // "Always ask for credentials" (the file's key or `/prompt`): the computer's
                    // account is asked for, as mstsc does, not given from the directory.
                    let ask = always_asks(&file, pass);
                    let mut provided = Vec::new();
                    for (account, kind) in [(Account::Server, AuthKind::Server), (Account::Gateway, AuthKind::Gateway)] {
                        if ask && kind == AuthKind::Server {
                            continue;
                        }
                        if let Some((c, _)) = resolve::credentials(&s.dir, node, account).filter(|(c, _)| !c.password.is_empty()) {
                            provided.push((kind, account_name(c), c.password.clone()));
                        }
                    }
                    Ok((file, host, provided, trust_of(&s.dir, node)))
                }
                Some(_) => Err(format!("{} is a group; only a connection can be connected.", s.dir.path(node))),
                None => Err("That entry is no longer in the directory.".to_string()),
            }
        };
        let (file, host, provided, trust) = match found {
            Ok(f) => f,
            Err(e) => {
                self.show_error(&e, None, None);
                return None;
            }
        };
        let temp = match store::SessionFile::new("entry", &file.to_bytes()) {
            Ok(t) => t,
            Err(e) => {
                self.show_error(&format!("Couldn't write the connection's settings: {e}"), None, None);
                return None;
            }
        };
        let launch = Launch { file: Some(temp.path().to_path_buf()), trust, switches: pass.to_vec() };
        let id = self.start_session(launch, &host, Some(temp), None, hosted)?;
        if let Some(r) = self.sessions.borrow_mut().get_mut(&id) {
            r.provided = provided;
            r.node = Some(node);
        }
        self.notify_manager();
        Some(id)
    }

    /// Write an answer to session `id`.
    fn answer(&self, id: u32, a: &ToSession) {
        if let Some(s) = self.sessions.borrow_mut().get_mut(&id) {
            let line = a.encode();
            if let Err(e) = s.writer.write_all(line.as_bytes()) {
                eprintln!("session {id}: couldn't answer: {e}");
            }
        }
    }

    /// Answer session `id`'s question `q` with the directory's account. `always`: the user
    /// isn't to be asked again about what the connection to this server lacks.
    fn give_account(&self, id: u32, q: u32, user: String, password: Zeroizing<String>, always: bool) {
        eprintln!("session {id}: signs in with the directory's account");
        self.answer(id, &ToSession::Credentials { id: q, answer: Some(CredAnswer { user, password: Secret(password), remember: false, always }) });
    }

    fn on_message(&self, id: u32, m: ToLauncher) {
        let me = self.me.clone();
        let reply = move |a: ToSession| {
            if let Some(l) = me.upgrade() {
                l.answer(id, &a);
            }
        };
        // Nobody is left to take the answer to a question.
        let gone = self.sessions.borrow().get(&id).is_none_or(|r| r.exit.is_some());
        if gone && !matches!(m, ToLauncher::Status(_)) {
            return eprintln!("session {id}: it has ended; its last question isn't shown");
        }
        let dialog = match m {
            ToLauncher::Status(s) => {
                let mut sessions = self.sessions.borrow_mut();
                let Some(r) = sessions.get_mut(&id) else { return };
                match s {
                    Status::Connecting { host } => eprintln!("session {id}: connecting to {host}"),
                    Status::Connected => {
                        r.connected = true;
                        // Signed in: an account it never asked for (a gateway it didn't
                        // go through) isn't kept for the days it may run.
                        r.provided.clear();
                        if let Some(host) = r.recent.take() {
                            store::Recent::note(&host);
                        }
                        eprintln!("session {id}: connected");
                        drop(sessions);
                        self.notify_manager();
                        return;
                    }
                    Status::Reconnecting { attempt, max } => eprintln!("session {id}: reconnecting ({attempt} of {max})"),
                    Status::Cancelled => {
                        r.cancelled = true;
                        eprintln!("session {id}: not connecting (the user declined)");
                    }
                    Status::Ended { ok, message } => {
                        eprintln!("session {id}: ended{}", if message.is_empty() { String::new() } else { format!(": {message}") });
                        r.ended = Some((ok, message));
                    }
                }
                return;
            }
            ToLauncher::Credentials { id: q, kind, host, user, retry, remember, privacy, redirected, accepted, allow_always, also_for } => {
                // The directory's account, the first time each is asked for; asked again
                // (refused), the dialog shows. It is for the computer the user chose, not
                // for one a server redirected to.
                let given = self.sessions.borrow_mut().get_mut(&id).filter(|_| redirected.is_none()).map_or(Given::None, |r| directory_account(&mut r.provided, kind, retry, privacy, accepted));
                match given {
                    Given::Now(user, password) => return self.give_account(id, q, user, password, false),
                    Given::Asked => {
                        eprintln!("session {id}: asks before the directory's account is used ({})", if privacy == Privacy::Plain { "not encrypted" } else { "the server isn't checked" });
                        let me = self.me.clone();
                        prompts::saved_account(kind, &host.clone(), privacy, allow_always, move |decision| {
                            let Some(l) = me.upgrade() else { return };
                            if decision == CertDecision::Reject {
                                return l.answer(id, &ToSession::Credentials { id: q, answer: None });
                            }
                            // Taken now, not kept in the dialog: the directory may have
                            // been locked meanwhile, and then the user is asked for it.
                            let taken = l.sessions.borrow_mut().get_mut(&id).map_or(Given::None, |r| directory_account(&mut r.provided, kind, false, privacy, true));
                            match taken {
                                Given::Now(user, password) => l.give_account(id, q, user, password, decision == CertDecision::Always),
                                _ => l.on_message(id, ToLauncher::Credentials { id: q, kind, host: host.clone(), user: user.clone(), retry, remember, privacy, redirected: None, accepted, allow_always, also_for: also_for.clone() }),
                            }
                        })
                    }
                    Given::None => {
                        eprintln!("session {id}: asks for credentials ({})", if kind.is_pin() { "a PIN" } else if kind.has_user() { "an account" } else { "a password" });
                        prompts::credentials(q, kind, &host, also_for.as_deref(), &user, retry, remember, privacy, redirected.as_ref(), reply)
                    }
                }
            }
            ToLauncher::Key { id: q, host, port, bits, sha1, sha256, previous, changed, allow_always } => {
                eprintln!("session {id}: asks about a remote computer's key");
                prompts::key(q, &host, port, bits, &sha1, &sha256, &previous, changed, allow_always, reply)
            }
            ToLauncher::Unprotected { id: q, host, port, privacy, before, password, allow_always } => {
                eprintln!("session {id}: asks about a connection that isn't protected");
                prompts::unprotected(q, &host, port, privacy, before, password, allow_always, reply)
            }
            ToLauncher::Certificate { id: q, host, port, gateway, subject, issuer, fingerprint, previous, changed, mismatch, allow_always } => {
                eprintln!("session {id}: asks about a certificate");
                prompts::certificate(q, &host, port, gateway, &subject, &issuer, &fingerprint, &previous, changed, mismatch, allow_always, reply)
            }
            ToLauncher::Consent { id: q, heading, summary, host, requested, preset, remember } => {
                eprintln!("session {id}: asks before connecting an untrusted file");
                prompts::consent(q, &heading, &summary, &host, &requested, &preset, remember, reply)
            }
            ToLauncher::Gateway { id: q, consent, text, ask } => {
                eprintln!("session {id}: shows the RD Gateway's {}", if consent { "terms of use" } else { "message" });
                prompts::gateway(q, consent, &text, ask, reply)
            }
            ToLauncher::Screens { id: q, places, choose, remember, primary, screens } => {
                eprintln!("session {id}: asks {}", if places { "where the monitors are" } else { "which monitor is the primary one" });
                crate::screens::ask(q, places, choose, remember, primary, screens, reply)
            }
        };
        let parent = self.session_parent(id);
        prompts::present(&dialog, parent.as_ref());
        // Only open dialogs are kept, to be closed if the session ends first: one closed
        // already must not be closed again (libadwaita 1.5 then calls gtk_window_close on
        // its freed window; the launcher crashed so after U2 and U7). Answered, it goes
        // from the list; `closed` never fires here (probe, 2026-12-09) and `is_visible`
        // stays true, so `finish` also checks that it's still in a window.
        {
            let me = self.me.clone();
            dialog.connect_response(None, move |d, _| {
                let Some(l) = me.upgrade() else { return };
                if let Ok(mut sessions) = l.sessions.try_borrow_mut() {
                    if let Some(r) = sessions.get_mut(&id) {
                        r.dialogs.retain(|x| x != d);
                    }
                };
            });
        }
        if let Some(r) = self.sessions.borrow_mut().get_mut(&id) {
            r.dialogs.push(dialog);
        }
    }

    /// Session `id` is of another version: the user is told, once for each session,
    /// whichever of its two sockets says so first.
    fn other_version(&self, id: u32) {
        let told = match self.sessions.borrow_mut().get_mut(&id) {
            Some(r) => std::mem::replace(&mut r.other_version, true) || r.stopped,
            None => true,
        };
        if !told {
            self.show_error(UPDATED, None, None);
        }
    }

    /// Session `id` has exited. What it said last (why it ended) may still be on its way
    /// here, from the thread that reads its socket: it is finished once that is read.
    fn on_exit(&self, id: u32, status: i32) {
        let read_out = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(r) = sessions.get_mut(&id) else { return };
            r.exit = Some(status);
            r.read_out
        };
        if read_out {
            return self.finish(id, status);
        }
        // A program it started may still hold its end of the socket open.
        let me = self.me.clone();
        glib::timeout_add_local_once(LAST_WORDS, move || {
            if let Some(l) = me.upgrade() {
                l.finish(id, status);
            }
        });
    }

    /// Session `id` says nothing more: finished, if it has exited.
    fn on_read_out(&self, id: u32) {
        let exit = self.sessions.borrow_mut().get_mut(&id).and_then(|r| {
            r.read_out = true;
            r.exit
        });
        if let Some(status) = exit {
            self.finish(id, status);
        }
    }

    /// Session `id` is over: its views and questions go, and why it ended is shown, unless
    /// the user ended it.
    fn finish(&self, id: u32, status: i32) {
        if !self.sessions.borrow().contains_key(&id) {
            return;
        }
        // Taken while it is still known: a failure shows where its questions would.
        // Not over its own window, which goes with it.
        let over = self.session_parent(id).filter(|w| !crate::session_window::is_session_window(w));
        let view = self.views.borrow_mut().remove(&id);
        // Its window of ours goes with it. The viewport closes it too once it reads the
        // end of the session's socket, but this was the viewport's last hold (a tab's is
        // the manager's): when the exit comes first, it is gone before that is read, and
        // the window would stay, empty, for good (#25).
        if let Some(win) = view.and_then(|(v, _)| crate::session_window::window_of(v.widget().upcast_ref())) {
            win.destroy();
        }
        let Some(r) = self.sessions.borrow_mut().remove(&id) else { return };
        self.notify_manager();
        for d in r.dialogs.iter().filter(|d| d.root().is_some()) {
            d.force_close();
        }
        let code = libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
        eprintln!("session {id}: exited ({})", code.map_or_else(|| format!("signal {}", libc::WTERMSIG(status)), |c| format!("status {c}")));
        // The user knows why it couldn't ask its question.
        let known = r.other_version && code == Some(promptproto::UNASKED.into());
        let message = match (&r.ended, r.cancelled || r.stopped || known) {
            (_, true) => None,
            (Some((_, m)), _) if !m.is_empty() => Some(m.clone()),
            (Some(_), _) => None,
            (None, _) if code == Some(0) => None,
            (None, _) => {
                let tail = r.log.as_ref().and_then(|l| log_end(l, LOG_END)).map(|t| spawn::tail(&t, 4)).unwrap_or_default();
                Some(if tail.is_empty() {
                    format!("The connection to {} ended unexpectedly.", r.host)
                } else {
                    format!("The connection to {} ended unexpectedly:\n\n{tail}", r.host)
                })
            }
        };
        // A failure before connecting goes back to the dialog it came from.
        let back = r.dialog.as_ref().filter(|_| !r.connected);
        match message {
            Some(m) => self.show_error_over(&m, r.log.clone(), back, over),
            // Declined, or ended before connecting: back to the dialog.
            None => match back.and_then(Weak::upgrade) {
                Some(d) => d.window().present(),
                None => self.tidy(),
            },
        }
    }

    /// Show an error; with `back_to`, over that dialog, shown again.
    pub fn show_error(&self, message: &str, log: Option<PathBuf>, back_to: Option<&Weak<Dialog>>) {
        self.show_error_over(message, log, back_to, None);
    }

    /// As [`show_error`](Self::show_error); without `back_to`, over `over` if it shows.
    fn show_error_over(&self, message: &str, log: Option<PathBuf>, back_to: Option<&Weak<Dialog>>, over: Option<gtk::Window>) {
        // Its first line in the log too, which otherwise wouldn't show the user saw one.
        eprintln!("error shown: {}", message.lines().next().unwrap_or_default());
        let back = back_to.and_then(Weak::upgrade);
        if let Some(d) = &back {
            d.window().present();
        }
        let hold = self.app.hold();
        let me = self.me.clone();
        let d = prompts::error(message, log, move || {
            let _ = &hold;
            if let Some(l) = me.upgrade() {
                // Released after this runs, so the app may end once the dialog is gone.
                glib::idle_add_local_once(move || l.tidy());
            }
        });
        let parent = back.map(|d| d.window()).or_else(|| over.filter(|w| w.is_visible())).or_else(|| self.parent(None));
        prompts::present(&d, parent.as_ref());
    }

    /// Close the dialogs hidden for a session that has gone (as mstsc's process ends with
    /// its connection), not those minimized to the notification area. With no window,
    /// session or open error left, the app ends.
    fn tidy(&self) {
        let mut used: Vec<Weak<Dialog>> = self.sessions.borrow().values().filter_map(|r| r.dialog.clone()).collect();
        // Hidden while the manager stands in for them.
        used.extend(self.manager_from.borrow().iter().map(Rc::downgrade));
        let gone: Vec<Rc<Dialog>> = {
            let mut v = self.dialogs.borrow_mut();
            let (gone, keep) = v.drain(..).partition(|d| !d.window().is_visible() && !self.in_tray(d) && !used.iter().any(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(d))));
            *v = keep;
            gone
        };
        // Not close(): GTK ignores it on a window without a surface, as surfaces::hide leaves
        // one. Out of `dialogs` already, all a close would still do.
        for d in gone {
            d.window().destroy();
        }
    }
}

/// How long a session asked to disconnect over its host socket has to end before it is
/// sent a signal: a disconnect from the server takes a moment, a session still connecting
/// (or stuck) may not end at all.
const DISCONNECT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long an exited session's last messages are waited for, if its socket stays open.
const LAST_WORDS: std::time::Duration = std::time::Duration::from_secs(1);

/// What opens a copy "Save a Copy…" saves when the directory changed on disk meanwhile.
enum CopyKeys {
    /// What opens the directory: nothing about its keys changed.
    Same,
    /// The password the directory had before it changed elsewhere.
    OldPassword,
    /// Only the keyring, by its key for the directory with this id, fetched beforehand.
    KeyringOnly([u8; 16], crate::prefs::Fetched),
}

/// What Lock Directory loses, for its question (`None`: nothing, it isn't asked): changes in
/// an editor (`editing`), or some in the directory that couldn't be saved (`unsaved`).
fn lost_by_locking(editing: bool, unsaved: bool) -> Option<&'static str> {
    match (editing, unsaved) {
        (false, false) => None,
        (true, false) => Some("An entry being edited has changes that aren't saved. Locking closes its editor, and those changes are lost."),
        (false, true) => Some("The directory has changes that couldn't be saved. Locking it loses them."),
        (true, true) => Some("The directory has changes that couldn't be saved, and so has an entry being edited. Locking closes its editor, and all those changes are lost."),
    }
}

/// Whether the directory at `path` has no password: only the keyring opens it. One that
/// can't be read counts as having one (opening it says what is wrong).
fn opens_without_password(path: &std::path::Path) -> bool {
    let bytes = directory::read_capped(path, directory::store::MAX_FILE, "a connections directory").ok();
    bytes.and_then(|b| directory::format::parse_header(&b).ok()).is_some_and(|(h, _)| h.password_slot().is_none())
}

/// How Disconnect in the manager ends a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// Asked over its host socket, as closing its tab or window does; a signal only if
    /// it is still running [`DISCONNECT_GRACE`] later.
    Ask,
    /// SIGTERM at once: it has no host socket open to ask over.
    Signal,
    /// A Disconnect before already ends it (its signal, if needed, is on the way).
    Already,
}

/// How to end a session: `stopped`, Disconnect was already clicked for it; `socket`, its
/// host socket is open.
fn ending(stopped: bool, socket: bool) -> Ending {
    match (stopped, socket) {
        (true, _) => Ending::Already,
        (false, true) => Ending::Ask,
        (false, false) => Ending::Signal,
    }
}

/// "Always ask for credentials": the file's `prompt for credentials:i:1`, unless a `--set=`
/// among the switches says otherwise, or `/prompt` (or `-prompt`) there, as the session
/// takes them.
fn always_asks(file: &rdpfile::RdpFile, switches: &[String]) -> bool {
    let asked = |f: &rdpfile::RdpFile| f.get_int("prompt for credentials");
    let set = switches.iter().rev().filter_map(|a| a.strip_prefix("--set=")).find_map(|v| asked(&rdpfile::RdpFile::parse_str(v)));
    set.or_else(|| asked(file)) == Some(1) || switches.iter().any(|a| a.strip_prefix(['/', '-']).is_some_and(|k| k.eq_ignore_ascii_case("prompt")))
}

/// Whether a dialog showing `open` (opened with `open_switches`) is the one a start for
/// `file` with `switches` asks for: the same file, and no switches of its own that differ
/// (a plain `rustytsc /edit pc.rdp` brings forward the dialog opened with `/f`).
fn same_dialog(open: Option<&std::path::Path>, open_switches: &[String], file: Option<&std::path::Path>, switches: &[String]) -> bool {
    open == file && (switches.is_empty() || switches == open_switches)
}

/// Add `dialog` to those the manager stands in for (`from`), once: one hidden before
/// keeps its place, and those no longer `open` go. A second dialog that opens the manager
/// must not leave the first one hidden with nothing to bring it back.
fn stand_in_for<T>(from: &mut Vec<Rc<T>>, dialog: &Rc<T>, open: &[Rc<T>]) {
    from.retain(|d| open.iter().any(|o| Rc::ptr_eq(o, d)));
    if !from.iter().any(|d| Rc::ptr_eq(d, dialog)) {
        from.push(dialog.clone());
    }
}

/// The dialog to show again when the manager closes: the first it stood in for that is
/// still `open`. Only that one (the user, 2026-12-21): a dialog opened from the manager
/// closes with it, as its own close button would.
fn first_open<T>(from: &[Rc<T>], open: &[Rc<T>]) -> Option<Rc<T>> {
    from.iter().find(|d| open.iter().any(|o| Rc::ptr_eq(o, d))).cloned()
}

/// How an account is written for the session: `DOMAIN\user` when the domain is apart.
fn account_name(c: &directory::Credentials) -> String {
    if c.domain.is_empty() || c.user.contains(['\\', '@']) {
        c.user.clone()
    } else {
        format!("{}\\{}", c.domain, c.user)
    }
}

/// The desktop size a windowed connection asks for: `/w:` and `/h:` among its `switches`,
/// else its file's `desktopwidth` and `desktopheight` (in windowed mode).
fn windowed_size(switches: &[String], file: Option<&rdpfile::RdpFile>) -> Option<(u32, u32)> {
    let switch = |name: &str| {
        switches.iter().rev().find_map(|s| {
            let (k, v) = s.strip_prefix('/').or_else(|| s.strip_prefix('-'))?.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.parse::<u32>().ok()).flatten()
        })
    };
    if let (Some(w), Some(h)) = (switch("w"), switch("h")) {
        return Some((w, h));
    }
    file_size(file?)
}

/// Whether a connection shows in its own windows from the start (full screen, or
/// RemoteApp), whatever the app would place it in.
fn own_windows(switches: &[String], file: Option<&rdpfile::RdpFile>) -> bool {
    let switch = |names: &[&str]| switches.iter().any(|s| s.strip_prefix('/').or_else(|| s.strip_prefix('-')).is_some_and(|k| names.iter().any(|n| k.eq_ignore_ascii_case(n) || k.to_ascii_lowercase().starts_with(&format!("{n}:")))));
    if switch(&["f", "app"]) || switches.iter().any(|s| s.starts_with("--app=")) {
        return true;
    }
    file.is_some_and(|f| full_screen(f) || f.get_int("remoteapplicationmode") == Some(1))
}

/// Whether `file` itself says full screen.
fn full_screen(file: &rdpfile::RdpFile) -> bool {
    file.get_int("screen mode id") == Some(2)
}

/// How much of a session's log the error dialog reads for its last lines.
const LOG_END: u64 = 16 * 1024;

/// The last `max` bytes of the log at `path`, from the first whole line in them, as
/// text (bytes that aren't UTF-8 shown as U+FFFD). Read on the main thread, so only the
/// end: a long `--debug` session's log can be large.
fn log_end(path: &std::path::Path, max: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let from = len.saturating_sub(max);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::with_capacity((len - from) as usize);
    f.take(max).read_to_end(&mut bytes).ok()?;
    // Started inside a line: that part of it goes.
    let start = if from == 0 { 0 } else { bytes.iter().position(|&b| b == b'\n').map_or(bytes.len(), |i| i + 1) };
    Some(String::from_utf8_lossy(&bytes[start..]).into_owned())
}

/// A connection file's windowed desktop size.
fn file_size(file: &rdpfile::RdpFile) -> Option<(u32, u32)> {
    if full_screen(file) {
        return None;
    }
    let w = u32::try_from(file.get_int("desktopwidth")?).ok()?;
    let h = u32::try_from(file.get_int("desktopheight")?).ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// What the directory has for a session's question about credentials.
#[derive(Debug, PartialEq, Eq)]
enum Given {
    /// This account, given without a word.
    Now(String, Zeroizing<String>),
    /// An account, but others on the network could read what is sent, or take the
    /// server's place: the user is told, and has to agree, before it is given.
    Asked,
    /// Nothing: the user types it.
    None,
}

/// How far entry `node`'s settings are trusted, to connect it or to save it as a file: as
/// they are (what it asks for was asked about when it came in), but as someone else's if it
/// came from someone else's file or directory. The import gives such a connection a gateway
/// account of its own, empty when it had none. (So may the user, or folding their own groups
/// together, rarely: then the session asks once more than it must.) The session then doesn't
/// give the computer it names a gateway password saved in the keyring without asking.
pub(crate) fn trust_of(dir: &directory::Directory, node: directory::NodeId) -> store::Trust {
    if dir.get(node).is_some_and(|n| n.gateway.is_some()) { store::Trust::Answered } else { store::Trust::Own }
}

/// The directory's account for a question of `kind`, out of `provided`: given the first
/// time one it answers is asked for, once the user agreed where `privacy` says that the
/// connection isn't safe: just now, or for this server before (`accepted`, which is the
/// session's to say). Asked again (it was refused), it is gone, and the user is asked.
fn directory_account(provided: &mut Vec<(AuthKind, String, Zeroizing<String>)>, kind: AuthKind, retry: bool, privacy: Privacy, accepted: bool) -> Given {
    let Some(i) = provided.iter().position(|(k, ..)| k.answers(kind)) else { return Given::None };
    if !retry && !accepted && privacy != Privacy::Private {
        return Given::Asked;
    }
    let (_, user, password) = provided.remove(i);
    if retry {
        Given::None
    } else {
        Given::Now(user, password)
    }
}

#[cfg(test)]
mod tests {
    use super::{always_asks, directory_account, ending, first_open, full_screen, log_end, lost_by_locking, opens_without_password, own_windows, same_dialog, stand_in_for, windowed_size, Ending, Given, DISCONNECT_GRACE};
    use promptproto::{AuthKind, Privacy};
    use zeroize::Zeroizing;

    #[test]
    fn the_directorys_account_answers_once() {
        let saved = || vec![(AuthKind::Server, "admin".to_string(), Zeroizing::new("s".to_string())), (AuthKind::Gateway, "gw".to_string(), Zeroizing::new("g".to_string()))];
        let user = |a: Given| if let Given::Now(u, p) = a { Some((u, p.to_string())) } else { None };
        let directory_account = |p: &mut Vec<_>, kind, retry| directory_account(p, kind, retry, Privacy::Private, false);
        // Each account for its own question, once; a second time, the user is asked.
        let mut p = saved();
        assert_eq!(user(directory_account(&mut p, AuthKind::Gateway, false)), Some(("gw".into(), "g".into())));
        assert_eq!(user(directory_account(&mut p, AuthKind::Server, false)), Some(("admin".into(), "s".into())));
        assert_eq!(user(directory_account(&mut p, AuthKind::Server, false)), None);
        // A sign-in with a password alone (no accounts) takes the computer's account's.
        let mut p = saved();
        assert_eq!(user(directory_account(&mut p, AuthKind::Password, false)), Some(("admin".into(), "s".into())));
        assert_eq!(p.len(), 1);
        assert_eq!(user(directory_account(&mut p, AuthKind::Password, false)), None, "never the gateway's");
        // Refused before it was given (the session's own first try): not given, and gone.
        let mut p = saved();
        assert_eq!(user(directory_account(&mut p, AuthKind::Password, true)), None);
        assert_eq!(user(directory_account(&mut p, AuthKind::Password, false)), None);
        // A PIN is nobody's account.
        assert_eq!(user(directory_account(&mut saved(), AuthKind::SmartcardPin, false)), None);
    }

    /// Review 2026-12-26 #6: the session is told which entries came from someone else, and
    /// so is the record of a file one is saved to.
    #[test]
    fn an_imported_entry_stays_someone_elses() {
        use super::trust_of;
        use crate::store::Trust;
        use directory::import::{add_connection, merge, restrict, subtree, GroupSettings, Kept, OnConflict};
        let file = rdpfile::RdpFile::parse_str("full address:s:pc\ngatewayhostname:s:gw\n");
        let mut d = directory::Directory::new();
        let root = d.root;
        d.get_mut(root).unwrap().gateway = Some(directory::Credentials { user: "gw".into(), domain: String::new(), password: Zeroizing::new("g".into()) });
        let own = add_connection(&mut d, root, "own", &Kept::Own(file.clone())).unwrap();
        let theirs = add_connection(&mut d, root, "theirs", &Kept::Foreign(file)).unwrap();
        assert_eq!((trust_of(&d, own), trust_of(&d, theirs)), (Trust::Own, Trust::Answered));
        // Every connection of a directory someone else exported.
        assert_eq!(trust_of(&restrict(&d, &[]).unwrap(), own), Trust::Answered);
        // The user's own export of it, imported again.
        let mut back = directory::Directory::new();
        let top = back.root;
        merge(&mut back, top, &d, OnConflict::KeepBoth, GroupSettings::Theirs).unwrap();
        let theirs = back.nodes().find(|n| n.name == "theirs").unwrap().id;
        assert_eq!(trust_of(&back, theirs), Trust::Answered);
        let one = subtree(&d, d.nodes().find(|n| n.name == "theirs").unwrap().id).unwrap();
        assert_eq!(trust_of(&one, one.nodes().find(|n| n.name == "theirs").unwrap().id), Trust::Answered);
    }

    #[test]
    fn where_a_connection_shows_follows_its_settings_and_switches() {
        let file = |t: &str| rdpfile::RdpFile::parse_str(t);
        let s = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let f = file("screen mode id:i:1\ndesktopwidth:i:1600\ndesktopheight:i:900\n");
        assert_eq!(windowed_size(&[], Some(&f)), Some((1600, 900)));
        assert_eq!(windowed_size(&s(&["/w:800", "-H:600"]), Some(&f)), Some((800, 600)));
        assert_eq!(windowed_size(&s(&["/w:800"]), None), None);
        assert!(!own_windows(&[], Some(&f)) && !own_windows(&[], None));
        assert!(own_windows(&s(&["/f"]), None) && own_windows(&s(&["--app=calc"]), Some(&f)));
        let full = file("screen mode id:i:2\ndesktopwidth:i:1600\ndesktopheight:i:900\n");
        assert!(own_windows(&[], Some(&full)) && windowed_size(&[], Some(&full)).is_none());
        assert!(own_windows(&[], Some(&file("remoteapplicationmode:i:1\n"))));
    }

    #[test]
    fn an_entry_is_full_screen_only_where_that_is_set() {
        use directory::{resolve::to_rdp, Directory, Kind, Value};
        let mut d = Directory::new();
        let g = { let root = d.root; d.add_new(root, Kind::Group, "Work").unwrap() };
        let pc = d.add(g, Kind::Connection, "PC").unwrap();
        let set = |d: &mut Directory, id, v| drop(d.get_mut(id).unwrap().settings.insert("screen mode id".into(), Value::Int(v)));
        assert!(!full_screen(&to_rdp(&d, pc)), "no size set, though full screen is the default");
        set(&mut d, g, 2);
        assert!(full_screen(&to_rdp(&d, pc)), "the group's");
        set(&mut d, g, 1);
        assert!(!full_screen(&to_rdp(&d, pc)));
        set(&mut d, pc, 2);
        assert!(full_screen(&to_rdp(&d, pc)));
        set(&mut d, pc, 1);
        assert!(!full_screen(&to_rdp(&d, pc)));
    }

    #[test]
    fn every_way_to_ask_for_credentials_is_heeded() {
        // Review 2026-12-24 R84: the session took these, and the directory's password
        // answered its question all the same.
        let file = |t: &str| rdpfile::RdpFile::parse_str(t);
        let asks = |f: &str, s: &[&str]| always_asks(&file(f), &s.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let on = "prompt for credentials:i:1\n";
        assert!(asks("", &["-prompt"]) && asks("", &["/f", "-Prompt"]) && asks("", &["/PROMPT"]));
        assert!(asks("", &["--set=prompt for credentials:i:1"]));
        assert!(!asks("", &["--set=prompt for credentials:i:0"]) && !asks("", &["--set=audiomode:i:1", "/f"]));
        // The last --set wins, over the file too; not over /prompt.
        assert!(!asks("", &["--set=prompt for credentials:i:1", "--set=prompt for credentials:i:0"]));
        assert!(!asks(on, &["--set=prompt for credentials:i:0"]));
        assert!(asks(on, &["--set=audiomode:i:1"]));
        assert!(asks("", &["/prompt", "--set=prompt for credentials:i:0"]));
    }

    #[test]
    fn a_sign_in_that_isnt_safe_gets_the_directorys_account_only_once_agreed_to() {
        // Review 2026-12-24 R286: the saved password went out over a sign-in the session
        // said was unencrypted, or with a server nobody checked, and nothing was shown.
        let saved = || vec![(AuthKind::Server, "admin".to_string(), Zeroizing::new("s".to_string()))];
        for privacy in [Privacy::Plain, Privacy::Unchecked] {
            for kind in [AuthKind::Server, AuthKind::Password] {
                let mut p = saved();
                assert_eq!(directory_account(&mut p, kind, false, privacy, false), Given::Asked);
                // Still there for the answer, which takes it.
                assert_eq!(directory_account(&mut p, kind, false, privacy, true), Given::Now("admin".into(), Zeroizing::new("s".into())));
                assert_eq!(directory_account(&mut p, kind, false, privacy, false), Given::None);
            }
            // Refused before, or none saved: the user is asked for one, as ever.
            assert_eq!(directory_account(&mut saved(), AuthKind::Password, true, privacy, true), Given::None);
            assert_eq!(directory_account(&mut Vec::new(), AuthKind::Password, false, privacy, true), Given::None);
        }
    }
    use std::path::Path;
    use std::rc::Rc;

    #[test]
    fn the_error_dialog_reads_only_the_logs_end() {
        // Review 2026-12-20 #81/#95: the whole log was read as UTF-8, and one byte that
        // isn't lost the tail.
        let dir = std::env::temp_dir().join(format!("rustytsc-log-end-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("s.log");
        let mut data = b"first \xff line\n".to_vec();
        for i in 0..2000 {
            data.extend_from_slice(format!("debug line {i}\n").as_bytes());
        }
        data.extend_from_slice(b"error: \xc3 the server went away\n\n");
        std::fs::write(&log, &data).unwrap();
        let end = log_end(&log, 256).unwrap();
        assert!(end.len() <= 256 * 3, "{}", end.len());
        // From a whole line, not the middle of one.
        assert!(end.starts_with("debug line "), "{end}");
        assert_eq!(crate::spawn::tail(&end, 2), "debug line 1999\nerror: \u{fffd} the server went away");
        // A short log is read whole, its first line included.
        std::fs::write(&log, b"only \xff line\n").unwrap();
        assert_eq!(log_end(&log, 256).unwrap(), "only \u{fffd} line\n");
        assert!(log_end(&dir.join("missing.log"), 256).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_manager_brings_back_the_first_dialog_it_stood_in_for() {
        let (a, b, c) = (Rc::new("A"), Rc::new("B"), Rc::new("C"));
        let mut open = vec![a.clone(), b.clone(), c.clone()];
        let mut from = Vec::new();
        let names = |v: &[Rc<&'static str>]| v.iter().map(|d| **d).collect::<Vec<_>>();
        assert!(first_open(&from, &open).is_none());
        // A opens the manager, then B (from the manager's New Connection Dialog) does too.
        stand_in_for(&mut from, &a, &open);
        stand_in_for(&mut from, &b, &open);
        assert_eq!(names(&from), ["A", "B"]);
        assert_eq!(first_open(&from, &open).as_deref(), Some(&"A"));
        // A again: once, and still the first.
        stand_in_for(&mut from, &a, &open);
        assert_eq!(names(&from), ["A", "B"]);
        // A closed meanwhile: B comes back instead.
        open.retain(|d| !Rc::ptr_eq(d, &a));
        assert_eq!(first_open(&from, &open).as_deref(), Some(&"B"));
        // A closed dialog is dropped when another hides.
        stand_in_for(&mut from, &c, &open);
        assert_eq!(names(&from), ["B", "C"]);
    }

    #[test]
    fn always_ask_comes_from_the_file_or_the_switch() {
        let asks = rdpfile::RdpFile::parse_str("full address:s:pc
prompt for credentials:i:1
");
        let plain = rdpfile::RdpFile::parse_str("full address:s:pc
prompt for credentials:i:0
");
        assert!(always_asks(&asks, &[]));
        assert!(!always_asks(&plain, &[]));
        assert!(always_asks(&plain, &["/PROMPT".to_string()]));
        assert!(!always_asks(&plain, &["/f".to_string()]));
    }

    #[test]
    fn the_same_file_brings_its_dialog_forward() {
        let pc = Some(Path::new("/home/me/pc.rdp"));
        let f = ["/f".to_string()];
        assert!(same_dialog(pc, &[], pc, &[]));
        // Opened with switches (as the live test runner does); a plain start finds it.
        assert!(same_dialog(pc, &f, pc, &[]));
        assert!(same_dialog(pc, &f, pc, &f));
        // Switches of its own that differ: a dialog of its own.
        assert!(!same_dialog(pc, &[], pc, &f));
        assert!(!same_dialog(pc, &[], Some(Path::new("/home/me/other.rdp")), &[]));
        assert!(!same_dialog(None, &[], pc, &[]));
        assert!(same_dialog(None, &[], None, &[]));
    }

    #[test]
    fn lock_directory_says_what_it_would_lose() {
        // Review 2026-12-26 #5: only an editor's changes were asked about.
        assert_eq!(lost_by_locking(false, false), None);
        let (editor, directory, both) = (lost_by_locking(true, false).unwrap(), lost_by_locking(false, true).unwrap(), lost_by_locking(true, true).unwrap());
        assert!(editor.contains("editor") && !directory.contains("editor") && both.contains("editor"));
        assert!(!editor.contains("couldn't be saved") && directory.contains("couldn't be saved") && both.contains("couldn't be saved"));
    }

    #[test]
    fn a_lock_needs_the_password_only_while_there_is_one() {
        // Review 2026-12-26 #49: with its password removed elsewhere, a locked directory
        // couldn't be opened again: the keyring wasn't asked.
        use directory::crypto::{Cost, KEY_LEN};
        struct Any;
        impl directory::Secrets for Any {
            fn get(&self, _: &[u8; 16]) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, String> {
                Ok(Some(Zeroizing::new([7; KEY_LEN])))
            }
            fn put(&self, _: &[u8; 16], _: &[u8; KEY_LEN]) -> Result<(), String> {
                Ok(())
            }
            fn clear(&self, _: &[u8; 16]) -> Result<(), String> {
                Ok(())
            }
        }
        let dir = std::env::temp_dir().join(format!("rustytsc-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cheap = Cost { m_kib: 8, t: 1, p: 1 };
        for (name, password, without) in [("keyring", None, true), ("both", Some("pw"), false)] {
            let path = dir.join(name);
            directory::Store::create_with_cost(&path, directory::Directory::new(), Some(&Any), password, cheap).unwrap().save().unwrap();
            assert_eq!(opens_without_password(&path), without, "{name}");
        }
        // One that can't be read stays locked.
        std::fs::write(dir.join("damaged"), b"RTSCDIR").unwrap();
        assert!(!opens_without_password(&dir.join("damaged")) && !opens_without_password(&dir.join("missing")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn disconnect_asks_first_and_signals_only_without_a_socket() {
        assert_eq!(ending(false, true), Ending::Ask);
        assert_eq!(ending(false, false), Ending::Signal);
        // A second click while the first one's grace runs: nothing more.
        assert_eq!(ending(true, true), Ending::Already);
        assert_eq!(ending(true, false), Ending::Already);
        assert!((2..=10).contains(&DISCONNECT_GRACE.as_secs()));
    }
}
