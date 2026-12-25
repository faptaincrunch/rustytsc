//! The app's own settings (☰ › Preferences…, in the dialog and the manager), kept in
//! `~/.config/rustytsc/app.toml`: what plain `rustytsc` opens, where connections opened
//! from a file or the command line show, how long the connections directory stays open
//! without use, and the directory's password.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use zeroize::Zeroizing;

use crate::app::Launcher;

/// What `rustytsc` opens when started with no file and no switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Start {
    #[default]
    Dialog,
    Manager,
}

/// Where a connection opened from a file, `/v:` or `--connect` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilesOpen {
    #[default]
    Window,
    Tab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Prefs {
    pub start: Start,
    pub files_open: FilesOpen,
    /// Lock the directory after this many minutes without use; 0: never.
    pub lock_minutes: u32,
    /// Minimizing the manager or a dialog hides it in the notification area.
    pub tray: bool,
    /// Keep the directory's key in a private file, so that opening it doesn't ask the
    /// desktop keyring ([`directory::keyfile`]).
    pub key_file: bool,
}

/// The idle times offered, in minutes (0: never).
pub const LOCK_CHOICES: [u32; 6] = [0, 5, 10, 15, 30, 60];

impl Prefs {
    /// From `app.toml`'s text. Anything missing or unknown keeps its default; a file
    /// that isn't TOML gives the defaults.
    pub fn parse(text: &str) -> Prefs {
        let mut p = Prefs::default();
        let Ok(t) = text.parse::<toml::Table>() else { return p };
        if let Some(s) = t.get("start").and_then(|v| v.as_str()) {
            p.start = if s == "manager" { Start::Manager } else { Start::Dialog };
        }
        if let Some(s) = t.get("files_open").and_then(|v| v.as_str()) {
            p.files_open = if s == "tab" { FilesOpen::Tab } else { FilesOpen::Window };
        }
        if let Some(n) = t.get("auto_lock_minutes").and_then(|v| v.as_integer()) {
            p.lock_minutes = u32::try_from(n.clamp(0, 24 * 60)).unwrap_or(0);
        }
        if let Some(b) = t.get("minimize_to_tray").and_then(|v| v.as_bool()) {
            p.tray = b;
        }
        if let Some(b) = t.get("open_without_keyring").and_then(|v| v.as_bool()) {
            p.key_file = b;
        }
        p
    }

    pub fn to_toml(self) -> String {
        let start = match self.start {
            Start::Dialog => "dialog",
            Start::Manager => "manager",
        };
        let files = match self.files_open {
            FilesOpen::Window => "window",
            FilesOpen::Tab => "tab",
        };
        format!(
            "# rustytsc's own settings (☰ › Preferences…).\n# What plain `rustytsc` opens: \"dialog\" or \"manager\".\nstart = \"{start}\"\n# Where connections from a file, /v: or --connect show: \"window\" or \"tab\".\nfiles_open = \"{files}\"\n# Lock the connections directory after this many idle minutes (0: never; only with a password).\nauto_lock_minutes = {}\n# Minimizing the manager or a connection dialog hides it in the notification area.\nminimize_to_tray = {}\n# Keep the directory's key in a file only you can read, so the desktop keyring isn't asked.\nopen_without_keyring = {}\n",
            self.lock_minutes, self.tray, self.key_file
        )
    }

    pub fn load() -> Prefs {
        crate::store::config_dir().and_then(|d| std::fs::read_to_string(d.join("app.toml")).ok()).map_or_else(Prefs::default, |t| Prefs::parse(&t))
    }

    /// Through a new file renamed over the old one: a partial `app.toml` would read as
    /// the defaults.
    pub fn save(self) -> std::io::Result<()> {
        let d = crate::store::config_dir().ok_or_else(|| std::io::Error::other("no home folder"))?;
        crate::store::write_setting(&d.join("app.toml"), self.to_toml().as_bytes()).map_err(std::io::Error::other)
    }
}

/// The time since the computer started, asleep or awake. (`Instant` stands still while it
/// is suspended, so a night asleep wouldn't count as time without use.)
pub fn since_boot() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: it writes the timespec it is given. (It can't fail: Linux has this clock.)
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Whether to lock the directory now: an idle time is set, a password is needed to
/// open it again (with the keyring alone, locking would change nothing), nothing is
/// editing it, and the app went that long without use.
pub fn should_lock(minutes: u32, idle: Duration, has_password: bool, busy: bool) -> bool {
    minutes > 0 && has_password && !busy && idle >= Duration::from_secs(u64::from(minutes) * 60)
}

/// Count input in `win` (its tabs included) as use of the app, for the auto-lock.
pub fn watch(win: &impl IsA<gtk::Widget>, launcher: Weak<Launcher>) {
    let c = gtk::EventControllerLegacy::new();
    c.set_propagation_phase(gtk::PropagationPhase::Capture);
    c.connect_event(move |_, ev| {
        use gtk::gdk::EventType as E;
        if matches!(ev.event_type(), E::KeyPress | E::ButtonPress | E::Scroll | E::MotionNotify | E::TouchBegin) {
            if let Some(l) = launcher.upgrade() {
                l.touch();
            }
        }
        glib::Propagation::Proceed
    });
    win.add_controller(c);
}

/// `text` as `row`'s tooltip, over its title and subtitle only (not its controls). The
/// text returned can be changed later: a row gets one handler, as the first one that
/// answers wins.
fn tip(row: &impl IsA<gtk::Widget>, text: &str) -> Rc<RefCell<String>> {
    let text = Rc::new(RefCell::new(text.to_owned()));
    let shown = text.clone();
    row.set_has_tooltip(true);
    row.connect_query_tooltip(move |w, x, y, keyboard, t| {
        if !keyboard && crate::window::over_control(w.upcast_ref(), x, y) {
            return false;
        }
        t.set_text(Some(&shown.borrow()));
        true
    });
    text
}

fn lock_label(minutes: u32) -> String {
    match minutes {
        0 => "Never".into(),
        60 => "1 hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        1 => "1 minute".into(),
        m => format!("{m} minutes"),
    }
}

/// The idle times to offer: [`LOCK_CHOICES`], and `current` among them in its place when
/// it isn't one (a time typed in app.toml), so the list shows what the lock uses.
fn lock_choices(current: u32) -> Vec<u32> {
    let mut v = LOCK_CHOICES.to_vec();
    if !v.contains(&current) {
        v.push(current);
        v.sort_unstable();
    }
    v
}

/// The preferences dialog, over `parent`.
pub fn show(l: &Rc<Launcher>, parent: &impl IsA<gtk::Widget>) {
    let p = l.prefs();
    let d = adw::PreferencesDialog::builder().title("Preferences").search_enabled(false).build();
    let page = adw::PreferencesPage::new();

    let starting = adw::PreferencesGroup::builder().title("Starting").build();
    let start = adw::ComboRow::builder().title("Start with").subtitle("What rustytsc opens with no file or switches").model(&gtk::StringList::new(&["Connection dialog", "Connection manager"])).build();
    start.set_selected(if p.start == Start::Manager { 1 } else { 0 });
    tip(&start, "Connection dialog: mstsc's dialog, to type a computer and connect.\nConnection manager: your connections directory, its connections opening in tabs.");
    starting.add(&start);
    page.add(&starting);

    let connections = adw::PreferencesGroup::builder().title("Connections").build();
    let files = adw::ComboRow::builder().title("Open connections from files in").subtitle("A connection file you open, and rustytsc FILE, /v: or --connect").model(&gtk::StringList::new(&["Their own window", "A manager tab"])).build();
    files.set_selected(if p.files_open == FilesOpen::Tab { 1 } else { 0 });
    tip(&files, "Their own window: each connection in a window like the manager's, as mstsc.\nA manager tab: the manager opens, if it isn't open, with the connection in a tab.\nFull screen and RemoteApp connections show as before, in their own windows.");
    connections.add(&files);
    page.add(&connections);

    let windows = adw::PreferencesGroup::builder().title("Windows").build();
    let tray = adw::SwitchRow::builder().title("Minimize to the notification area").subtitle("The manager and connection dialogs; their icon there brings them back").active(p.tray).build();
    let tray_tip = "On: their minimize button hides them in the notification area, as an icon; click it to bring them back.\nOff: they minimize as other windows do.\nSession windows always minimize as other windows do.";
    if crate::tray::available() {
        tip(&tray, tray_tip);
    } else {
        tray.set_sensitive(false);
        tip(&tray, &format!("{tray_tip}\n\nOnly when the desktop has a notification area (StatusNotifierItem): this one has none (WSLg and GNOME without the AppIndicator extension don't)."));
    }
    windows.add(&tray);
    page.add(&windows);

    let directory = adw::PreferencesGroup::builder().title("Connections directory").build();
    let choices = lock_choices(p.lock_minutes);
    let labels: Vec<String> = choices.iter().map(|&m| lock_label(m)).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let lock = adw::ComboRow::builder().title("Lock it after").subtitle("This long without using rustytsc's windows").model(&gtk::StringList::new(&labels)).build();
    lock.set_selected(choices.iter().position(|&m| m == p.lock_minutes).unwrap_or(0) as u32);
    let password = adw::ActionRow::builder().title("Password").build();
    let set = gtk::Button::builder().valign(gtk::Align::Center).build();
    let remove = gtk::Button::builder().label("_Remove").use_underline(true).valign(gtk::Align::Center).tooltip_text("Only the keyring opens the directory").build();
    remove.add_css_class("destructive-action");
    password.add_suffix(&remove);
    password.add_suffix(&set);
    tip(&password, "Set: rustytsc asks for it when the desktop keyring can't open the directory, and after a lock.\nThe keyring keeps opening it at login, unless the directory was locked.");
    let key_file = adw::SwitchRow::builder().title("Open without the keyring").subtitle("No unlock prompt, but less protection for saved passwords").active(p.key_file).build();
    tip(&key_file, "On: the directory's key is also kept in a file only your account can read, so opening the directory doesn't ask the desktop keyring. It may ask once more, to get the key. Anyone who can read your files can then read the passwords saved in the directory.\nOff: the desktop keyring opens the directory, and the file is deleted.");
    directory.add(&key_file);
    directory.add(&lock);
    directory.add(&password);
    page.add(&directory);
    d.add(&page);

    let lock_tip = tip(&lock, "");
    // The rows that follow the directory: whether it exists, has a password, has a keyring slot.
    let refresh = {
        let (lock, password, set, remove, lw) = (lock.clone(), password.clone(), set.clone(), remove.clone(), Rc::downgrade(l));
        Rc::new(move || {
            let Some(l) = lw.upgrade() else { return };
            let exists = directory::default_path().exists();
            let (has_password, has_keyring) = l.store().as_ref().map_or((l.is_locked(), false), |s| (s.has_password(), s.has_keyring()));
            lock.set_sensitive(has_password);
            let text = "Never: it stays open while rustytsc runs.\nA time: after that long without a key or click in rustytsc's windows, the directory is forgotten until you type its password; connections stay connected.";
            *lock_tip.borrow_mut() = if has_password {
                text.to_string()
            } else {
                format!("{text}\n\nOnly when the directory has a password: the keyring would open it again without asking.")
            };
            password.set_sensitive(exists);
            password.set_subtitle(if !exists {
                "No connections directory yet"
            } else if l.store().is_none() && !l.is_locked() {
                "Not opened yet"
            } else if has_password {
                "Set"
            } else {
                "None: the desktop keyring opens it"
            });
            set.set_label(if has_password { "_Change…" } else { "_Set…" });
            set.set_use_underline(true);
            remove.set_visible(has_password && has_keyring);
        })
    };
    refresh();

    let save = {
        let lw = Rc::downgrade(l);
        move |f: &dyn Fn(&mut Prefs)| {
            if let Some(l) = lw.upgrade() {
                let mut p = l.prefs();
                f(&mut p);
                l.set_prefs(p);
            }
        }
    };
    {
        let save = save.clone();
        start.connect_selected_notify(move |r| save(&|p| p.start = if r.selected() == 1 { Start::Manager } else { Start::Dialog }));
    }
    {
        let save = save.clone();
        files.connect_selected_notify(move |r| save(&|p| p.files_open = if r.selected() == 1 { FilesOpen::Tab } else { FilesOpen::Window }));
    }
    {
        let save = save.clone();
        tray.connect_active_notify(move |r| save(&|p| p.tray = r.is_active()));
    }
    {
        let save = save.clone();
        key_file.connect_active_notify(move |r| {
            save(&|p| p.key_file = r.is_active());
            if let Err(e) = directory::keyfile::set(r.is_active()) {
                eprintln!("preferences: couldn't delete the directory's key file: {e}");
            }
        });
    }
    lock.connect_selected_notify(move |r| save(&|p| p.lock_minutes = choices.get(r.selected() as usize).copied().unwrap_or(0)));
    {
        let (lw, dw, refresh) = (Rc::downgrade(l), d.downgrade(), refresh.clone());
        set.connect_clicked(move |_| {
            let (Some(l), Some(d)) = (lw.upgrade(), dw.upgrade()) else { return };
            change_password(&l, &d, true, refresh.clone());
        });
    }
    {
        let (lw, dw, refresh) = (Rc::downgrade(l), d.downgrade(), refresh.clone());
        remove.connect_clicked(move |_| {
            let (Some(l), Some(d)) = (lw.upgrade(), dw.upgrade()) else { return };
            change_password(&l, &d, false, refresh.clone());
        });
    }
    d.present(Some(parent));
}

/// The keyring's answer for the directory's key, asked beforehand off the main thread:
/// what [`directory::Store::set_derived_password`] (or the copy only the keyring opens)
/// asks the keyring for, given to it on the main thread. It only reads.
pub(crate) struct Fetched(pub(crate) Result<Option<Zeroizing<[u8; directory::crypto::KEY_LEN]>>, String>);

impl directory::Secrets for Fetched {
    fn get(&self, _: &[u8; 16]) -> Result<Option<Zeroizing<[u8; directory::crypto::KEY_LEN]>>, String> {
        self.0.clone()
    }

    fn put(&self, _: &[u8; 16], _: &[u8; directory::crypto::KEY_LEN]) -> Result<(), String> {
        Err("the keyring isn't written while the password changes".into())
    }

    fn clear(&self, _: &[u8; 16]) -> Result<(), String> {
        Err("the keyring isn't written while the password changes".into())
    }
}

/// Whether changing or removing the password asks the keyring: a directory with a
/// password gets a new data key, which its keyring slot's key then wraps.
fn needs_keyring(has_password: bool, has_keyring: bool) -> bool {
    has_password && has_keyring
}

/// Set or change (`set`), or remove, the directory's password, opening the directory
/// first if need be; then save it and `done`.
fn change_password(l: &Rc<Launcher>, over: &adw::PreferencesDialog, set: bool, done: Rc<dyn Fn()>) {
    let (lw, ow) = (Rc::downgrade(l), over.downgrade());
    l.open_directory(
        None,
        Box::new(move |ok| {
            let (true, Some(l), Some(over)) = (ok, lw.upgrade(), ow.upgrade()) else { return };
            done();
            let apply = {
                let (lw, ow) = (Rc::downgrade(&l), over.downgrade());
                move |derived: Option<Result<directory::DerivedPassword, directory::Error>>, keyring: Fetched| {
                    let Some(l) = lw.upgrade() else { return };
                    let is_set = derived.is_some();
                    let r = match derived.transpose() {
                        Ok(derived) => l.store_mut().as_mut().map(|s| s.set_derived_password(derived, Some(&keyring))),
                        Err(e) => Some(Err(e)),
                    };
                    let toast = |text: &str| {
                        if let Some(o) = ow.upgrade() {
                            o.add_toast(crate::prompts::toast(text));
                        }
                    };
                    match r {
                        Some(Ok(())) => {
                            let line = format!("preferences: the directory's password {}\n", if is_set { "is set" } else { "is removed" });
                            eprint!("{line}");
                            l.directory_slots_changed();
                            let (done, ow) = (done.clone(), ow.clone());
                            let parent = ow.upgrade().and_then(|o| o.root()).and_downcast::<gtk::Window>();
                            l.save_directory(parent.as_ref(), move |_| done());
                        }
                        Some(Err(e)) => toast(&format!("Couldn't change the password: {e}")),
                        // Locked (or closed) while the password's key was being made.
                        None => {
                            eprintln!("preferences: the directory locked before its password was changed");
                            toast("The connections directory locked meanwhile, so its password wasn't changed.");
                        }
                    }
                }
            };
            // The slow parts, off the main thread, which draws the sessions shown in
            // tabs: the new password's key derivation (Argon2id, 64 MiB, a few hundred
            // milliseconds), and the keyring's key that changing the data key needs
            // (libsecret's lookup waits for its unlock prompt to be answered).
            let prepare = {
                let lw = Rc::downgrade(&l);
                move |pw: Option<Zeroizing<String>>| {
                    let Some(l) = lw.upgrade() else { return };
                    let id = l.store().as_ref().filter(|s| needs_keyring(s.has_password(), s.has_keyring())).map(|s| s.id());
                    let apply = apply.clone();
                    glib::spawn_future_local(async move {
                        let r = gio::spawn_blocking(move || {
                            let derived = pw.map(|pw| directory::DerivedPassword::new(&pw));
                            let keyring = match (&derived, id) {
                                (Some(Err(_)), _) | (_, None) => Fetched(Ok(None)),
                                (_, Some(id)) => Fetched(directory::Secrets::get(&directory::keyring::Keyring, &id)),
                            };
                            (derived, keyring)
                        })
                        .await;
                        match r {
                            Ok((derived, keyring)) => apply(derived, keyring),
                            Err(_) => apply(Some(Err(directory::Error::Invalid("it stopped unexpectedly".into()))), Fetched(Ok(None))),
                        }
                    });
                }
            };
            if set {
                let d = crate::prompts::new_password(
                    "Directory password",
                    "rustytsc asks for it when the desktop keyring can't open your connections directory, and after the directory locks. Type it twice.",
                    "_Set",
                    move |pw| {
                        if let Some(pw) = pw {
                            prepare(Some(pw));
                        }
                    },
                );
                d.present(Some(&over));
            } else {
                let d = adw::AlertDialog::new(Some("Remove the password?"), Some("Only the desktop keyring will open the connections directory, and it can't lock any more."));
                d.add_responses(&[("cancel", "_Cancel"), ("remove", "_Remove")]);
                d.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
                d.set_close_response("cancel");
                d.connect_response(None, move |_, r| {
                    if r == "remove" {
                        prepare(None);
                    }
                });
                d.present(Some(&over));
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_toml_reads_back_and_forgives() {
        let p = Prefs { start: Start::Manager, files_open: FilesOpen::Tab, lock_minutes: 15, tray: true, key_file: true };
        assert_eq!(Prefs::parse(&p.to_toml()), p);
        assert_eq!(Prefs::parse(""), Prefs::default());
        assert_eq!(Prefs::parse("not = [toml"), Prefs::default());
        // Unknown values and keys keep the defaults; times are kept within a day.
        let odd = Prefs::parse("start = \"tabs\"\nfiles_open = 3\nauto_lock_minutes = -5\ncolour = \"red\"\n");
        assert_eq!(odd, Prefs::default());
        assert_eq!(Prefs::parse("auto_lock_minutes = 100000").lock_minutes, 24 * 60);
        assert!(!Prefs::parse("minimize_to_tray = \"yes\"").tray);
        assert_eq!(Prefs::default(), Prefs { start: Start::Dialog, files_open: FilesOpen::Window, lock_minutes: 0, tray: false, key_file: false });
    }

    #[test]
    fn a_time_from_app_toml_is_offered_as_it_is() {
        assert_eq!(lock_choices(15), LOCK_CHOICES);
        assert_eq!(lock_choices(20), [0, 5, 10, 15, 20, 30, 60]);
        assert_eq!(lock_choices(24 * 60), [0, 5, 10, 15, 30, 60, 24 * 60]);
        assert_eq!(lock_label(20), "20 minutes");
        assert_eq!(lock_label(24 * 60), "24 hours");
        assert_eq!(lock_label(1), "1 minute");
        assert_eq!(lock_label(60), "1 hour");
    }

    #[test]
    fn it_locks_only_with_a_password_and_after_the_time() {
        let min = Duration::from_secs(60);
        assert!(should_lock(5, 5 * min, true, false));
        assert!(!should_lock(5, 5 * min - Duration::from_secs(1), true, false));
        assert!(!should_lock(0, 600 * min, true, false), "never");
        assert!(!should_lock(5, 600 * min, false, false), "the keyring alone");
        assert!(!should_lock(5, 600 * min, true, true), "an entry being edited");
    }

    #[test]
    fn time_asleep_counts_as_time_without_use() {
        // Review 2026-12-26 #17: `Instant`, which stands still while the computer sleeps.
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: as in `since_boot`.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
        let awake = Duration::new(t.tv_sec as u64, t.tv_nsec as u32);
        let first = since_boot();
        assert!(first >= awake, "{first:?} {awake:?}");
        assert!(since_boot() >= first);
    }

    #[test]
    fn a_password_change_takes_the_keyring_key_fetched_beforehand() {
        // Review 2026-12-20 #42 (fix review): the change asked the keyring (and its
        // unlock prompt) on the main thread. The key fetched off it does the same work.
        use directory::crypto::{Cost, KEY_LEN};
        struct Mem(RefCell<Option<Zeroizing<[u8; KEY_LEN]>>>);
        impl directory::Secrets for Mem {
            fn get(&self, _: &[u8; 16]) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, String> {
                Ok(self.0.borrow().clone())
            }
            fn put(&self, _: &[u8; 16], key: &[u8; KEY_LEN]) -> Result<(), String> {
                *self.0.borrow_mut() = Some(Zeroizing::new(*key));
                Ok(())
            }
            fn clear(&self, _: &[u8; 16]) -> Result<(), String> {
                *self.0.borrow_mut() = None;
                Ok(())
            }
        }
        let cheap = Cost { m_kib: 8, t: 1, p: 1 };
        let dir = std::env::temp_dir().join(format!("rustytsc-prefs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("connections.rtd");
        let mem = Mem(RefCell::new(None));
        let mut s = directory::Store::create_with_cost(&path, directory::Directory::new(), Some(&mem), Some("old"), cheap).unwrap();
        assert!(needs_keyring(s.has_password(), s.has_keyring()));
        assert!(!needs_keyring(false, true) && !needs_keyring(true, false));
        // Nothing fetched: the change fails rather than ask the keyring itself.
        let new = || Some(directory::DerivedPassword::with_cost("new", cheap).unwrap());
        assert!(matches!(s.set_derived_password(new(), Some(&Fetched(Ok(None)))), Err(directory::Error::Keyring(_))));
        // Fetched: the keyring slot wraps the new data key, and the new password opens it.
        let fetched = Fetched(directory::Secrets::get(&mem, &s.id()));
        s.set_derived_password(new(), Some(&fetched)).unwrap();
        s.save().unwrap();
        assert!(directory::Store::open(&path, Some(&mem), None).is_ok());
        assert!(directory::Store::open(&path, None, Some("new")).is_ok());
        assert!(matches!(directory::Store::open(&path, None, Some("old")), Err(directory::Error::WrongPassword)));
        // Removed the same way.
        let fetched = Fetched(directory::Secrets::get(&mem, &s.id()));
        s.set_derived_password(None, Some(&fetched)).unwrap();
        assert!(!s.has_password());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
