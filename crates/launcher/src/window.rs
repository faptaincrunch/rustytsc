//! mstsc's connection dialog: the computer and user name, Connect, and Show Options
//! for every setting of [`rdpfile::catalog`]: mstsc's tabs (General, Display, Local
//! Resources, Experience, Advanced) and the rest, listed down the side, with a search
//! over all of them and the advanced ones behind a switch. Settings are edited
//! straight into the `.rdp` file, which Save and Save As write back with everything the
//! dialog doesn't show.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use rdpfile::RdpFile;

use crate::app::Launcher;
use crate::devices::{self, Devices};
use crate::model::{self, Field, Kind, Value};
use rdpfile::catalog::{DeviceKind, Page, Widget};
use crate::spawn::Launch;
use crate::store::{self, Recent, Trust};

/// The settings being edited.
struct Doc {
    file: RdpFile,
    /// The file they came from (`None`: Default.rdp, another program's file, or a
    /// directory entry).
    path: Option<PathBuf>,
    /// They are Default.rdp's, which Connect saves them back to. Never another program's
    /// file: it has no path here either, and would take the place of the user's defaults.
    default: bool,
    /// Applied as written when connecting when trusted: Default.rdp or a file rustytsc
    /// saved, and nobody changed since, or settings the user trusted. Otherwise the
    /// session asks first, as for any file.
    trust: Trust,
}

impl Doc {
    /// Default.rdp's settings, or the ones to start with where there is none.
    fn default_rdp(file: RdpFile, trust: Trust) -> Self {
        Doc { file, path: None, default: true, trust }
    }

    /// Settings no file of ours is behind: another program's, or a directory entry's.
    fn apart(file: RdpFile, trust: Trust) -> Self {
        Doc { file, path: None, default: false, trust }
    }

    /// The settings of the connection file at `path`.
    fn of_file(file: RdpFile, path: PathBuf, trust: Trust) -> Self {
        Doc { file, path: Some(path), default: false, trust }
    }

    /// Where they are kept, for the General page.
    fn shown(&self) -> String {
        match &self.path {
            Some(p) => p.display().to_string(),
            None if self.default => "Default.rdp".into(),
            None => "Not saved to a file yet".into(),
        }
    }
}

/// A settings row and how to set it without echoing the change back.
enum Row {
    Switch(adw::SwitchRow),
    /// A drop-down on a plain row: adw::ComboRow cuts its value at 180 px.
    Combo(gtk::DropDown),
    Number(adw::SpinRow),
    /// An entry on a plain row, so the row has its description (adw::EntryRow has none).
    Entry(gtk::Entry),
}

/// A directory entry the dialog edits (instead of a file): its settings are what it
/// sets itself, and the rest it inherits from its groups.
pub struct Entry {
    pub node: directory::NodeId,
    pub group: bool,
    /// The settings without this entry's own: its parent's effective ones.
    pub base: RdpFile,
    /// The group each inherited setting comes from, by key.
    pub from: std::collections::HashMap<String, String>,
    /// The entry's own account, if it has one (else it inherits).
    pub own_account: Option<directory::Credentials>,
    /// The settings it set itself when the editor opened.
    pub own_settings: std::collections::BTreeMap<String, directory::Value>,
    pub password: adw::PasswordEntryRow,
    /// Shown in `password` while Save would keep the saved one.
    pub forget_button: gtk::Button,
    /// Set by Forget: the saved password goes on save.
    pub forget: Cell<bool>,
    /// What Save would write when the editor opened: anything else is a change.
    pub initial: EntryChanges,
    /// What the directory may have for the entry without anyone else having changed it: what
    /// it had when the editor opened (or last saved it), and what Save wrote since, though
    /// it couldn't be saved.
    pub seen: RefCell<Vec<EntryChanges>>,
}

impl Entry {
    /// What Save would write, with `file` the settings shown.
    fn changes(&self, file: &RdpFile) -> EntryChanges {
        // Read without an unwiped copy (`text()` makes one).
        let typed = crate::prompts::secret_text(&self.password);
        let (mut own, account) = entry_changes(file, &self.base, self.own_account.as_ref(), &typed, self.forget.get());
        keep_off(&mut own, &self.own_settings, file);
        (own, account)
    }

    /// Say in the password's row whether Save would keep the saved one, with `file` the
    /// settings shown: not for another user, nor after Forget.
    fn show_password_kept(&self, file: &RdpFile) {
        let account = directory::import::from_rdp(file).1.unwrap_or_default();
        let kept = kept_password(self.own_account.as_ref(), &account.user, &account.domain, self.forget.get()).is_some();
        self.password.set_title(if kept { "Password (saved; type to replace)" } else { "Password (asked when connecting if empty)" });
        self.forget_button.set_visible(kept);
    }
}

/// What an entry sets itself: its settings and its account (see [`entry_changes`]).
pub type EntryChanges = (std::collections::BTreeMap<String, directory::Value>, Option<directory::Credentials>);

/// A row on screen.
struct Shown {
    field: Field,
    row: Row,
    widget: gtk::Widget,
    /// Back to the default; shown while the value differs from it.
    reset: gtk::Button,
    /// A copy on the search page.
    search: bool,
    /// The row's tooltip (shown over the row, not its controls).
    tip: Rc<RefCell<String>>,
}

/// Whether `x`, `y` in `row` is over one of its controls: a switch, list, entry, number
/// or button (which have their own tooltip or none).
pub(crate) fn over_control(row: &gtk::Widget, x: i32, y: i32) -> bool {
    let mut w = row.pick(x as f64, y as f64, gtk::PickFlags::INSENSITIVE);
    while let Some(c) = w {
        if &c == row {
            return false;
        }
        if c.is::<gtk::Switch>() || c.is::<gtk::DropDown>() || c.is::<gtk::Entry>() || c.is::<gtk::SpinButton>() || c.is::<gtk::Button>() {
            return true;
        }
        w = c.parent();
    }
    false
}

/// The dialog.
pub struct Dialog {
    win: adw::ApplicationWindow,
    doc: RefCell<Doc>,
    rows: RefCell<Vec<Shown>>,
    /// Each group and its rows, to hide a group whose rows are all hidden.
    groups: RefCell<Vec<(adw::PreferencesGroup, Vec<gtk::Widget>)>>,
    /// Each page and its groups, likewise.
    pages: RefCell<Vec<(gtk::StackPage, Vec<adw::PreferencesGroup>)>>,
    /// The pages (with their list) or the search results.
    options: gtk::Stack,
    /// The pages themselves, one shown at a time.
    stack: gtk::Stack,
    /// The search over every setting.
    search_entry: gtk::SearchEntry,
    /// The advanced settings are shown.
    advanced: Cell<bool>,
    /// The protocol the rows were last shown for: once the file holds another (the
    /// Protocol row, an address that names one, a file opened), they are shown again.
    drawn: Cell<Option<rdpfile::catalog::Protocol>>,
    computer: adw::EntryRow,
    user: adw::EntryRow,
    file_row: adw::ActionRow,
    recent_list: gtk::ListBox,
    recent: RefCell<Recent>,
    /// Set while rows are filled from the file, so their change handlers stay quiet.
    loading: Cell<bool>,
    /// The user typed a user name (so picking a computer doesn't replace it).
    user_typed: Cell<bool>,
    /// Switches from the command line, for every connection made here.
    switches: Vec<String>,
    launcher: Weak<Launcher>,
    toasts: adw::ToastOverlay,
    /// Under the header bar while the settings are untrusted: why Connect asks, and a
    /// button to trust them (a toast's one line cut the sentence short).
    untrusted: adw::Banner,
    /// The options are shown (the window then fits them).
    options_open: Cell<bool>,
    /// The size `fit` last gave the window: a different one now means the user resized
    /// it, and switching advanced settings then leaves it alone.
    fitted: Cell<(i32, i32)>,
    /// Editing a directory entry rather than a file.
    entry: Option<Entry>,
    /// A refresh is due after text typed in a setting (see [`refresh_soon`](Self::refresh_soon)).
    refresh_due: Cell<bool>,
    /// Its next close asks nothing about changes that aren't saved: the user has said they
    /// may go, or another editor takes its place.
    pub closes_unasked: Cell<bool>,
}

/// While a text setting is typed in, its rows are filled again at most this often.
const TYPING_REFRESH: std::time::Duration = std::time::Duration::from_millis(150);

/// Whether `w`'s scrolled window asks for its content's full height (`on`: the window
/// fits it) or almost nothing (it scrolls in what the rest leaves). It also expands:
/// libadwaita 1.9's preferences page gives its scrolled window only the height it asks
/// for, so a page's settings showed as one heading over an empty pane (1.5 gave it all).
fn natural_height(w: &impl IsA<gtk::Widget>, on: bool) {
    fn find(w: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
        if let Some(s) = w.downcast_ref::<gtk::ScrolledWindow>() {
            return Some(s.clone());
        }
        let mut c = w.first_child();
        while let Some(x) = c {
            if let Some(s) = find(&x) {
                return Some(s);
            }
            c = x.next_sibling();
        }
        None
    }
    if let Some(s) = find(w.upcast_ref()) {
        s.set_propagate_natural_height(on);
        s.set_vexpand(true);
    }
}

/// What the toast says of another program's file just opened: first that it is a new
/// connection, then what of it didn't come over.
fn opened_foreign(name: &str, left_out: &[&str]) -> String {
    match left_out {
        [] => format!("Opened {name} as a new connection"),
        left => format!("Opened {name} as a new connection, without {}", left.join("; ")),
    }
}

/// The filter for Open: every file a connection can be read from, ours and other
/// programs' ([`rdpfile::foreign::EXTENSIONS`]).
pub fn open_filters() -> (gio::ListStore, gtk::FileFilter) {
    let f = gtk::FileFilter::new();
    f.set_name(Some(&format!("Connection files ({})", patterns(rdpfile::foreign::EXTENSIONS).join(", "))));
    for e in rdpfile::foreign::EXTENSIONS {
        f.add_suffix(e);
    }
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&f);
    filters.append(&all);
    (filters, f)
}

/// `*.ext` for each extension, as a filter's name lists them.
pub fn patterns(extensions: &[&str]) -> Vec<String> {
    extensions.iter().map(|e| format!("*.{e}")).collect()
}

/// The filter for file dialogs: connection files, mstsc's `.rdp` and our `.rustytsc`.
pub fn rdp_filters() -> (gio::ListStore, gtk::FileFilter) {
    let f = gtk::FileFilter::new();
    f.set_name(Some("Connection files (*.rdp, *.rustytsc)"));
    for pattern in ["*.rdp", "*.RDP", "*.rustytsc"] {
        f.add_pattern(pattern);
    }
    f.add_mime_type("application/x-rdp");
    f.add_mime_type("application/x-rustytsc");
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");
    let store = gio::ListStore::new::<gtk::FileFilter>();
    store.append(&f);
    store.append(&all);
    (store, f)
}

/// The footer: version, and the project's page. WSL has no browser of its own: there
/// Windows' default browser opens it.
pub fn footer() -> gtk::Box {
    const URL: &str = env!("CARGO_PKG_REPOSITORY");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_halign(gtk::Align::Center);
    let dim = |text: &str| {
        let l = gtk::Label::new(Some(text));
        l.add_css_class("caption");
        l.add_css_class("dim-label");
        l
    };
    row.append(&dim(concat!("rustytsc ", env!("CARGO_PKG_VERSION"))));
    row.append(&dim("·"));
    let name = URL.trim_start_matches("https://github.com/");
    let link = gtk::LinkButton::with_label(URL, &format!("{name} on GitHub"));
    link.add_css_class("caption");
    link.set_tooltip_text(Some(URL));
    // No padding of its own, so it sits against the globe without negative margins
    // (GTK warns when a margin takes a widget below its minimum size).
    link.add_css_class("footer-link");
    style_once(&link.display(), "button.footer-link { padding: 0; min-height: 0; }");
    link.connect_activate_link(|l| {
        crate::share::open_uri(l.uri().as_str(), l);
        l.set_visited(true);
        glib::Propagation::Stop
    });
    let site = gtk::Box::new(gtk::Orientation::Horizontal, 11);
    site.append(&globe());
    site.append(&link);
    row.append(&site);
    row.append(&dim("·"));
    row.append(&crate::share::buttons());
    row
}

/// Style `display` with `css`, once: the app is one long-lived instance, and a provider
/// added for every footer built (each dialog, entry editor and manager) would pile up,
/// identical ones that every style lookup in every window then checks.
pub fn style_once(display: &gdk::Display, css: &'static str) {
    thread_local! {
        static ADDED: RefCell<Vec<(glib::WeakRef<gdk::Display>, &'static str)>> = const { RefCell::new(Vec::new()) };
    }
    ADDED.with_borrow_mut(|added| {
        added.retain(|(d, _)| d.upgrade().is_some());
        if added.iter().any(|(d, c)| *c == css && d.upgrade().as_ref() == Some(display)) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(css);
        gtk::style_context_add_provider_for_display(display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        added.push((display.downgrade(), css));
    });
}

/// A globe, drawn in the text's colour (the icon themes have none: Adwaita's
/// `web-browser-symbolic` is a pointer).
fn globe() -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_content_width(15);
    a.set_content_height(15);
    a.set_valign(gtk::Align::Center);
    a.add_css_class("dim-label");
    a.set_draw_func(|a, cr, w, h| {
        let c = a.color();
        cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
        cr.set_line_width(1.0);
        let (x, y) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
        let r = x.min(y) - 0.5;
        cr.arc(x, y, r, 0.0, std::f64::consts::TAU);
        // The equator and two parallels.
        cr.move_to(x - r, y);
        cr.line_to(x + r, y);
        for dy in [-r * 0.5, r * 0.5] {
            let half = (r * r - dy * dy).sqrt();
            cr.move_to(x - half, y + dy);
            cr.line_to(x + half, y + dy);
        }
        let _ = cr.stroke();
        // A meridian, as an ellipse.
        cr.save().ok();
        cr.translate(x, y);
        cr.scale(0.45, 1.0);
        cr.arc(0.0, 0.0, r, 0.0, std::f64::consts::TAU);
        cr.restore().ok();
        let _ = cr.stroke();
    });
    a
}

/// The app's icon, built in.
pub fn app_icon() -> gdk::Texture {
    let png = include_bytes!("../../../data/icons/hicolor/64x64/apps/io.github.hlalumiere.rustytsc.png");
    gdk::Texture::from_bytes(&glib::Bytes::from_static(png)).expect("the built-in icon is a PNG")
}

/// Under WSLg, it matches a window to its desktop entry by the entry's last name part only
/// (see `promptproto::app_id`), so the window says `rustytsc` there. Set when it maps:
/// GtkApplication sets the full id while the window realizes, after a realize handler
/// (a Wayland trace showed only `io.github.hlalumiere.rustytsc`, so no taskbar icon).
pub fn fix_app_id(win: &gtk::Window) {
    if !promptproto::is_wslg() {
        return;
    }
    win.connect_map(|w| {
        if let Some(t) = w.surface().and_then(|s| s.downcast::<gdk_wayland::WaylandToplevel>().ok()) {
            t.set_application_id(promptproto::app_id());
        }
    });
}

impl Dialog {
    /// Build the dialog for `file` (else Default.rdp).
    pub fn new(launcher: &Rc<Launcher>, file: Option<PathBuf>, switches: Vec<String>) -> Rc<Self> {
        let d = Self::create(launcher, switches, None);
        match file {
            Some(p) => d.open(&p),
            None => d.load_default(),
        }
        d
    }

    /// The dialog for directory entry `node`: its effective settings, saved back as what
    /// it sets itself. `None` if it isn't in the open directory.
    pub fn for_entry(launcher: &Rc<Launcher>, node: directory::NodeId) -> Option<Rc<Self>> {
        use directory::{resolve, Account, Kind as NodeKind};
        let (file, entry, name) = {
            let store = launcher.store();
            let s = store.as_ref()?;
            let n = s.dir.get(node)?;
            // With what its groups set for other protocols too: choosing one of those
            // here then shows what the entry would get.
            let file = resolve::editable(&s.dir, node);
            let (base, from) = match n.parent {
                Some(p) => {
                    let base = resolve::inherited(&s.dir, node);
                    let mut from = std::collections::HashMap::new();
                    // (A setting the entry doesn't get from them has no group to name.)
                    for (k, (_, o)) in resolve::settings(&s.dir, p).into_iter().filter(|(k, _)| base.get(k).is_some()) {
                        if let resolve::Origin::Here | resolve::Origin::From(_) = o {
                            let g = if let resolve::Origin::From(g) = o { g } else { p };
                            let gname = if g == s.dir.root { "the directory's defaults".to_string() } else { s.dir.get(g).map(|g| format!("“{}”", g.name)).unwrap_or_default() };
                            from.insert(k, gname);
                        }
                    }
                    // (As the entry would get it: a connection, only from a group of its protocol.)
                    if let Some((_, o)) = resolve::credentials_above(&s.dir, node, Account::Server) {
                        let g = if let resolve::Origin::From(g) = o { g } else { p };
                        let gname = if g == s.dir.root { "the directory's defaults".to_string() } else { s.dir.get(g).map(|g| format!("“{}”", g.name)).unwrap_or_default() };
                        from.insert("username".into(), gname);
                    }
                    (base, from)
                }
                None => (RdpFile::new(), Default::default()),
            };
            let password = adw::PasswordEntryRow::new();
            let forget_button = gtk::Button::builder().label("Forget").valign(gtk::Align::Center).tooltip_text("Remove the saved password (it will be asked for)").css_classes(["flat"]).build();
            let mut entry = Entry {
                node,
                group: n.kind == NodeKind::Group,
                base,
                from,
                own_account: n.server.clone(),
                own_settings: n.settings.clone(),
                password,
                forget_button,
                forget: Cell::new(false),
                initial: Default::default(),
                seen: RefCell::new(vec![(n.settings.clone(), n.server.clone())]),
            };
            entry.initial = entry.changes(&file);
            entry.show_password_kept(&file);
            let name = if n.parent.is_none() { "Directory defaults".to_string() } else { n.name.clone() };
            (file, entry, name)
        };
        let d = Self::create(launcher, Vec::new(), Some(entry));
        d.win.set_title(Some(&format!("rustytsc - {name}")));
        *d.doc.borrow_mut() = Doc::apart(file, Trust::Own);
        d.user_typed.set(true);
        d.refresh();
        Some(d)
    }

    /// The directory entry it edits, if any.
    pub fn node(&self) -> Option<directory::NodeId> {
        self.entry.as_ref().map(|e| e.node)
    }

    /// Whether the directory entry it edits has changes Save would write.
    pub fn has_changes(&self) -> bool {
        let Some(e) = &self.entry else { return false };
        e.changes(&self.doc.borrow().file) != e.initial
    }

    fn create(launcher: &Rc<Launcher>, switches: Vec<String>, entry: Option<Entry>) -> Rc<Self> {
        let win = adw::ApplicationWindow::builder().application(&launcher.app).title("rustytsc - Remote Desktop Connection").default_width(COMPACT_WIDTH).resizable(true).build();
        fix_app_id(win.upcast_ref());
        let toasts = adw::ToastOverlay::new();
        let computer = adw::EntryRow::builder().title("Computer").build();
        computer.set_activates_default(true);
        let user = adw::EntryRow::builder().title("User name").build();
        user.set_activates_default(true);
        let recent_list = gtk::ListBox::new();
        recent_list.set_selection_mode(gtk::SelectionMode::None);
        recent_list.add_css_class("navigation-sidebar");
        let file_row = adw::ActionRow::builder().title("Connection settings").build();
        let d = Rc::new(Self {
            win,
            doc: RefCell::new(Doc::default_rdp(RdpFile::new(), Trust::Own)),
            rows: RefCell::new(Vec::new()),
            groups: RefCell::new(Vec::new()),
            pages: RefCell::new(Vec::new()),
            options: gtk::Stack::new(),
            stack: gtk::Stack::new(),
            search_entry: gtk::SearchEntry::builder().placeholder_text("Search all settings").hexpand(true).build(),
            advanced: Cell::new(false),
            drawn: Cell::new(None),
            computer,
            user,
            file_row,
            recent_list,
            recent: RefCell::new(Recent::load()),
            loading: Cell::new(false),
            user_typed: Cell::new(false),
            switches,
            launcher: Rc::downgrade(launcher),
            toasts,
            untrusted: untrusted_banner(),
            options_open: Cell::new(false),
            fitted: Cell::new((0, 0)),
            entry,
            refresh_due: Cell::new(false),
            closes_unasked: Cell::new(false),
        });
        d.build();
        d.fill_recent();
        d
    }

    pub fn window(&self) -> gtk::Window {
        self.win.clone().upcast()
    }

    pub fn app_window(&self) -> adw::ApplicationWindow {
        self.win.clone()
    }

    /// The file it edits (None: Default.rdp).
    pub fn path(&self) -> Option<PathBuf> {
        self.doc.borrow().path.clone()
    }

    /// The switches it was opened with, passed to its sessions.
    pub fn switches(&self) -> &[String] {
        &self.switches
    }

    /// Show `text` in a toast, as plain text.
    pub fn toast(&self, text: &str) {
        self.toasts.add_toast(crate::prompts::toast(text));
    }

    fn build(self: &Rc<Self>) {
        let header = adw::HeaderBar::new();
        // Minimize beside close, as mstsc's dialog has.
        let layout = gtk::Settings::default().and_then(|s| s.gtk_decoration_layout()).map(|l| l.to_string()).unwrap_or_default();
        header.set_decoration_layout(Some(&crate::manager::with_minimize(&layout)));
        // The menu: Open, Save, Save As.
        let menu = gio::Menu::new();
        if self.entry.is_none() {
            menu.append(Some("_Open…"), Some("win.open"));
            menu.append(Some("_Save"), Some("win.save"));
            menu.append(Some("Save _As…"), Some("win.save-as"));
            menu.append(Some("Save to _Directory"), Some("win.save-directory"));
            menu.append(Some("_Trust These Settings…"), Some("win.trust"));
            menu.append(Some("Connection _Manager"), Some("win.manager"));
        } else {
            menu.append(Some("Save as a _File…"), Some("win.save-as"));
        }
        menu.append_submenu(Some("A_ppearance"), &crate::appearance::menu());
        menu.append(Some("_Preferences…"), Some("win.preferences"));
        // Our icon where Windows puts a window's (built in: shown before any install).
        let icon = gtk::Image::from_paintable(Some(&app_icon()));
        icon.set_pixel_size(20);
        icon.set_margin_start(4);
        header.pack_start(&icon);
        let menu_button = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).tooltip_text("Connection settings").build();
        header.pack_end(&menu_button);
        for (name, f) in [("open", Self::ask_open as fn(&Rc<Self>)), ("save", Self::save), ("save-as", Self::ask_save_as), ("save-directory", Self::save_to_directory), ("trust", Self::trust_settings), ("manager", Self::manager), ("preferences", Self::preferences)] {
            let a = gio::SimpleAction::new(name, None);
            let me = Rc::downgrade(self);
            a.connect_activate(move |_, _| {
                if let Some(d) = me.upgrade() {
                    f(&d);
                }
            });
            self.win.add_action(&a);
        }

        // The compact part: computer (with the recent ones) and user name.
        let recent_button = gtk::MenuButton::builder().icon_name("document-open-recent-symbolic").tooltip_text("Recent computers").valign(gtk::Align::Center).build();
        recent_button.add_css_class("flat");
        let pop = gtk::Popover::new();
        pop.set_child(Some(&self.recent_list));
        recent_button.set_popover(Some(&pop));
        self.computer.add_suffix(&recent_button);
        {
            let me = Rc::downgrade(self);
            let pop = pop.clone();
            self.recent_list.connect_row_activated(move |_, row| {
                if let (Some(d), Some(host)) = (me.upgrade(), row.widget_name().strip_prefix("recent:")) {
                    d.computer.set_text(host);
                    // Its protocol with it: an address that names none is RDP's.
                    d.edit(|f| model::pick_computer(f, host));
                    d.refresh();
                    pop.popdown();
                }
            });
        }
        // The protocol, directly left of the computer it reaches: a drop-down that is
        // filled and kept in step as the settings' rows are (it is one of `rows`).
        let protocol_choice = (!self.protocol_in_pages()).then(|| {
            let field = model::protocol_field();
            let choose = gtk::DropDown::builder().halign(gtk::Align::Start).build();
            choose.add_css_class("inline-choice");
            choose.update_property(&[gtk::accessible::Property::Label(field.setting.label)]);
            let me = Rc::downgrade(self);
            choose.connect_selected_notify(move |c| {
                let Some(d) = me.upgrade() else { return };
                if d.loading.get() {
                    return;
                }
                let v = Value::Index(c.selected() as usize);
                d.edit(|file| field.kind.set(file, &v));
                // The computer's text and the rows of the protocol chosen.
                d.refresh();
            });
            // (No way back to the default beside it: the list has it.)
            let reset = gtk::Button::builder().visible(false).build();
            self.rows.borrow_mut().push(Shown { field, row: Row::Combo(choose.clone()), widget: choose.clone().upcast(), reset, search: false, tip: Rc::new(RefCell::new(String::new())) });
            choose
        });
        let compact = adw::PreferencesGroup::new();
        compact.add(&self.computer);
        compact.add(&self.user);
        // The drop-down has a box of its own beside the computer's, not a place in it:
        // its name over the list, as "Computer" is over what is typed, as high as the
        // Computer row and level with it. Nothing under it, so the user name starts
        // where the computer does.
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        if let Some(choose) = &protocol_choice {
            let field = model::protocol_field();
            let name = gtk::Label::builder().label(field.setting.label).xalign(0.0).tooltip_text(field.tooltip()).build();
            // As the computer's own name over its text (an entry row's small title).
            name.add_css_class("subtitle");
            let inside = gtk::Box::new(gtk::Orientation::Vertical, 2);
            inside.set_valign(gtk::Align::Center);
            inside.set_margin_start(12);
            inside.set_margin_end(12);
            inside.append(&name);
            inside.append(choose);
            // A click anywhere in the box opens the list, as one anywhere in the
            // computer's box goes to its text. (The keyboard goes to the list itself.)
            let row = gtk::ListBoxRow::builder().activatable(true).focusable(false).child(&inside).build();
            let boxed = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).valign(gtk::Align::Start).build();
            boxed.add_css_class("boxed-list");
            boxed.append(&row);
            {
                let choose = choose.clone();
                boxed.connect_row_activated(move |_, _| {
                    choose.activate();
                });
            }
            // (The row, not its list: a list doesn't stretch its rows, and the name and
            // the list would sit at the box's top.)
            let level = gtk::SizeGroup::new(gtk::SizeGroupMode::Vertical);
            level.add_widget(&row);
            level.add_widget(&self.computer);
            top.append(&boxed);
        }
        compact.set_hexpand(true);
        top.append(&compact);
        if let Some(e) = &self.entry {
            // A group's computer would be every connection's in it: not offered.
            self.computer.set_visible(!e.group);
            recent_button.set_visible(false);
            let me = Rc::downgrade(self);
            e.forget_button.connect_clicked(move |_| {
                let Some(d) = me.upgrade() else { return };
                if let Some(e) = &d.entry {
                    e.forget.set(true);
                    e.password.set_text("");
                    e.show_password_kept(&d.doc.borrow().file);
                }
            });
            e.password.add_suffix(&e.forget_button);
            compact.add(&e.password);
        }
        {
            let me = Rc::downgrade(self);
            self.computer.connect_changed(move |e| {
                let Some(d) = me.upgrade() else { return };
                if d.loading.get() {
                    return;
                }
                let mut more = false;
                d.edit(|f| more = model::set_computer(f, &e.text()));
                if more {
                    // The advanced row that showed an alternate address follows, and the
                    // rows of the protocol the address names.
                    d.refresh();
                }
                // mstsc's username hint: the user last used for this computer.
                if !d.user_typed.get() {
                    let name = model::recent_name(&d.doc.borrow().file).unwrap_or_default();
                    if let Some(u) = d.recent.borrow().user_for(&name).map(str::to_string) {
                        d.loading.set(true);
                        d.user.set_text(&u);
                        d.loading.set(false);
                        d.edit(|f| model::user_field().kind.set(f, &Value::Text(u.clone())));
                    }
                }
            });
        }
        {
            let me = Rc::downgrade(self);
            self.user.connect_changed(move |e| {
                let Some(d) = me.upgrade() else { return };
                if d.loading.get() {
                    return;
                }
                d.user_typed.set(true);
                d.edit(|f| model::user_field().kind.set(f, &Value::Text(e.text().to_string())));
            });
        }

        // The pages, from the catalog: mstsc's five tabs first, then the rest.
        let stack = self.stack.clone();
        stack.set_vhomogeneous(true);
        for p in Page::ALL {
            let page = adw::PreferencesPage::new();
            let mut page_groups = Vec::new();
            for g in model::groups(p) {
                let group = adw::PreferencesGroup::builder().title(g.title).build();
                let widgets: Vec<gtk::Widget> = g.fields.iter().filter(|f| self.in_pages(f)).map(|f| self.row(f, false)).collect();
                for w in &widgets {
                    group.add(w);
                }
                page.add(&group);
                self.groups.borrow_mut().push((group.clone(), widgets));
                page_groups.push(group);
            }
            if p == Page::General && self.entry.is_none() {
                let group = adw::PreferencesGroup::builder().title("Connection settings").build();
                let bx = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                bx.set_valign(gtk::Align::Center);
                // Open's key is E, as in mstsc: O is the options button's, and two
                // buttons with one key only pass the focus between them.
                for (label, action) in [("_Save", "win.save"), ("Save _As…", "win.save-as"), ("Op_en…", "win.open")] {
                    let b = gtk::Button::with_mnemonic(label);
                    b.set_action_name(Some(action));
                    bx.append(&b);
                }
                self.file_row.add_suffix(&bx);
                group.add(&self.file_row);
                page.add(&group);
                page_groups.push(group);
            }
            // A page's settings scroll (libadwaita's pages ask for their full height).
            natural_height(&page, false);
            let sp = stack.add_titled(&page, Some(p.id()), p.title());
            sp.set_icon_name(p.icon());
            self.pages.borrow_mut().push((sp, page_groups));
        }
        let sidebar = gtk::StackSidebar::new();
        sidebar.set_stack(&stack);
        // The window fits the page list (see fit); a page's settings may scroll.
        natural_height(&sidebar, true);
        sidebar.set_size_request(170, -1);
        let paned = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        paned.append(&sidebar);
        paned.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        stack.set_hexpand(true);
        // Extra height when the window is made taller goes to the pages (and the list).
        stack.set_vexpand(true);
        paned.set_vexpand(true);
        paned.append(&stack);
        self.options.add_named(&paned, Some("pages"));
        // Search results scroll in what's there.
        self.options.set_vhomogeneous(false);
        self.options.set_size_request(-1, 240);

        // Search over every setting, and the advanced ones shown or not.
        let search = self.search_entry.clone();
        {
            let me = Rc::downgrade(self);
            search.connect_search_changed(move |e| {
                if let Some(d) = me.upgrade() {
                    d.search(&e.text());
                }
            });
        }
        let advanced = gtk::CheckButton::with_mnemonic("Show _advanced settings");
        {
            let me = Rc::downgrade(self);
            advanced.connect_toggled(move |b| {
                if let Some(d) = me.upgrade() {
                    d.show_advanced(b.is_active());
                    if !d.resized_by_hand() {
                        d.fit();
                    }
                }
            });
        }
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        tools.append(&search);
        tools.append(&advanced);
        let options = gtk::Box::new(gtk::Orientation::Vertical, 6);
        options.append(&tools);
        let frame = gtk::Frame::new(None);
        frame.set_vexpand(true);
        frame.set_child(Some(&self.options));
        options.append(&frame);
        self.show_advanced(false);
        // Compact to start with: a fixed size (see fit).
        self.win.set_resizable(false);
        options.set_visible(false);
        // The options come and go at once, with no slide: the window then takes its new
        // size in one step (see the handlers below).
        let revealer = gtk::Revealer::builder().child(&options).reveal_child(false).transition_type(gtk::RevealerTransitionType::None).build();

        // The buttons: Show Options, Connect.
        let show = gtk::ToggleButton::with_mnemonic("Show _Options");
        show.add_css_class("flat");
        {
            let revealer = revealer.clone();
            let me = Rc::downgrade(self);
            show.connect_toggled(move |b| {
                if let Some(d) = me.upgrade() {
                    d.options_open.set(b.is_active());
                }
                // Hidden while closed (see below), so shown before they are revealed.
                // Neither way slides. Closing, the options would roll up first and the
                // window shrink only after. Opening, the window grew twice, with the
                // slide and then to its fitted size, and a compositor that answers each
                // size with a configure of its own (sway) could answer the first after
                // the second was asked for: GTK then kept the first, the least width,
                // and the fitted size was lost. One step, one size, nothing to cross.
                if b.is_active() {
                    if let Some(me) = me.upgrade() {
                        me.win.set_resizable(true);
                    }
                    if let Some(c) = revealer.child() {
                        c.set_visible(true);
                    }
                }
                revealer.set_reveal_child(b.is_active());
                b.set_label(if b.is_active() { "Hide _Options" } else { "Show _Options" });
            });
        }
        {
            // Once the options are there or gone (at once: within the toggle's own
            // handler), fit the window to what shows.
            let me = Rc::downgrade(self);
            // Closed, the options are hidden too: a revealer keeps its child's width
            // otherwise, and the compact dialog would be as wide as the pages need.
            revealer.connect_child_revealed_notify(move |r| {
                if !r.is_child_revealed() {
                    if let Some(c) = r.child() {
                        c.set_visible(false);
                    }
                }
                if let Some(d) = me.upgrade() {
                    d.fit();
                }
            });
        }
        let group_entry = self.entry.as_ref().is_some_and(|e| e.group);
        let connect = gtk::Button::with_mnemonic(if group_entry { "_Save" } else { "Co_nnect" });
        connect.add_css_class("suggested-action");
        connect.add_css_class("pill");
        {
            let me = Rc::downgrade(self);
            connect.connect_clicked(move |_| {
                if let Some(d) = me.upgrade() {
                    if d.entry.as_ref().is_some_and(|e| e.group) {
                        d.save_entry(true);
                    } else {
                        d.connect();
                    }
                }
            });
        }
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        buttons.append(&show);
        // The saved connections: the manager, in this dialog's place until it closes.
        if self.entry.is_none() {
            let connections = gtk::Button::with_mnemonic("Connect_ions…");
            connections.add_css_class("flat");
            connections.set_tooltip_text(Some("Your saved connections, in groups: connect, edit and organize them (this dialog comes back when you close them)"));
            connections.set_action_name(Some("win.manager"));
            buttons.append(&connections);
        }
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        buttons.append(&spacer);
        if self.entry.is_some() && !group_entry {
            let save = gtk::Button::with_mnemonic("_Save");
            save.add_css_class("pill");
            let me = Rc::downgrade(self);
            save.connect_clicked(move |_| {
                if let Some(d) = me.upgrade() {
                    d.save_entry(true);
                }
            });
            buttons.append(&save);
        }
        buttons.append(&connect);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(12);
        content.set_margin_bottom(20);
        content.set_margin_start(18);
        content.set_margin_end(18);
        content.append(&top);
        content.append(&revealer);
        content.append(&buttons);
        let foot = footer();
        foot.set_margin_top(7);
        content.append(&foot);
        self.toasts.set_child(Some(&content));
        // The banner goes above the content, in a box with it, and not among the view's
        // top bars: a toolbar view takes its bars' height as it is at their natural
        // width, where the banner's sentence is one line. At the compact dialog's width
        // it is three, and the banner was drawn over the rows below it (the window too
        // was only one line higher). A box asks for the height at the width it gets.
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&self.untrusted);
        self.toasts.set_vexpand(true);
        body.append(&self.toasts);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&body));
        self.win.set_content(Some(&crate::resize::with_grips(self.win.upcast_ref(), &view)));
        self.win.set_default_widget(Some(&connect));
        crate::surfaces::fix_popups(self.win.upcast_ref());
        // An entry is edited with its settings in view.
        if self.entry.is_some() {
            show.set_active(true);
        }
        // The dialog starts in the Computer field, ready for a name to be typed: the
        // protocol's list comes before it in the row, and would have the focus otherwise.
        if self.computer.get_visible() {
            self.computer.grab_focus();
        }
    }

    /// The row for one setting, wired to the file. `search`: a copy on the search page,
    /// which says where the setting lives.
    fn row(self: &Rc<Self>, f: &Field, search: bool) -> gtk::Widget {
        let field = *f;
        let me = Rc::downgrade(self);
        let changed = move |v: Value| {
            let Some(d) = me.upgrade() else { return };
            if d.loading.get() {
                return;
            }
            let typed = matches!(v, Value::Text(_));
            d.edit(|file| field.kind.set(file, &v));
            // A speed preset sets other switches, a size may add a choice, and a copy on
            // the search page shows in its page too: fill every row again. Text comes a
            // key at a time: then once in a while, not for every key.
            if typed {
                d.refresh_soon();
            } else {
                d.refresh();
            }
        };
        let (row, widget): (Row, gtk::Widget) = match f.kind {
            Kind::Flag { .. } | Kind::Devices { .. } => {
                let r = adw::SwitchRow::builder().title(f.setting.label).build();
                r.connect_active_notify(move |r| changed(Value::Bool(r.is_active())));
                (Row::Switch(r.clone()), r.upcast())
            }
            Kind::Choice { .. } | Kind::Words { .. } | Kind::Size | Kind::Speed | Kind::Protocol => {
                let r = adw::ActionRow::builder().title(f.setting.label).build();
                let dd = gtk::DropDown::builder().valign(gtk::Align::Center).build();
                dd.connect_selected_notify(move |d| changed(Value::Index(d.selected() as usize)));
                r.add_suffix(&dd);
                r.set_activatable_widget(Some(&dd));
                (Row::Combo(dd), r.upcast())
            }
            Kind::Number { min, max, .. } => {
                let r = adw::SpinRow::with_range(min as f64, max as f64, 1.0);
                r.set_title(f.setting.label);
                r.set_numeric(true);
                r.connect_value_notify(move |r| changed(Value::Number(r.value().round() as i64)));
                (Row::Number(r.clone()), r.upcast())
            }
            Kind::Text { .. } => {
                let r = adw::ActionRow::builder().title(f.setting.label).build();
                let e = gtk::Entry::builder().valign(gtk::Align::Center).width_chars(22).build();
                e.connect_changed(move |e| changed(Value::Text(e.text().to_string())));
                r.add_suffix(&e);
                r.set_activatable_widget(Some(&e));
                (Row::Entry(e), r.upcast())
            }
        };
        let s = f.setting;
        let mut subtitle = s.help.to_string();
        if search {
            let place = format!("{} › {}", s.page.title(), s.section);
            subtitle = if subtitle.is_empty() { place } else { format!("{place} — {subtitle}") };
        }
        if let rdpfile::catalog::Applies::Ignored(_) = s.applies {
            subtitle = if subtitle.is_empty() { "No effect here".into() } else { format!("{subtitle} (no effect here)") };
        }
        if !subtitle.is_empty() {
            if let Some(r) = widget.downcast_ref::<adw::ActionRow>() {
                r.set_subtitle(&glib::markup_escape_text(&subtitle));
            }
        }
        // On the row and on its control (an entry or drop-down shows its own otherwise).
        // Over the row's title and description, not over its controls (a switch, list,
        // entry or number), which would cover what they show.
        let tip = Rc::new(RefCell::new(f.tooltip()));
        widget.set_has_tooltip(true);
        {
            let tip = tip.clone();
            widget.connect_query_tooltip(move |w, x, y, keyboard, t| {
                if !keyboard && over_control(w, x, y) {
                    return false;
                }
                t.set_text(Some(&tip.borrow()));
                true
            });
        }
        let holder = widget.downcast_ref::<adw::ActionRow>().expect("every setting row is an ActionRow").clone();
        // Back to the default, shown while the value differs from it.
        let reset_tip = if self.entry.as_ref().is_some_and(|e| self.node_has_parent(e)) { "Back to what it inherits" } else { "Back to the default" };
        let reset = gtk::Button::builder().icon_name("edit-undo-symbolic").tooltip_text(reset_tip).valign(gtk::Align::Center).visible(false).build();
        reset.add_css_class("flat");
        {
            let me = Rc::downgrade(self);
            reset.connect_clicked(move |_| {
                if let Some(d) = me.upgrade() {
                    let base = d.entry.as_ref().map(|e| e.base.clone());
                    d.edit(|file| {
                        field.kind.reset(file);
                        // An entry goes back to what its groups give.
                        if let Some(base) = &base {
                            for k in field.kind.keys() {
                                if let Some(v) = base.get(k).and_then(|e| e.value().ok()) {
                                    file.set(k, v);
                                }
                            }
                        }
                    });
                    d.refresh();
                }
            });
        }
        // Lists get a picker: drives and folders, USB devices, monitors.
        if matches!(s.widget, Widget::Devices(DeviceKind::Drives | DeviceKind::Usb) | Widget::Monitors) {
            let choose = gtk::Button::builder().label("Choose…").valign(gtk::Align::Center).build();
            let me = Rc::downgrade(self);
            choose.connect_clicked(move |_| {
                if let Some(d) = me.upgrade() {
                    d.pick(field);
                }
            });
            holder.add_suffix(&choose);
        }
        holder.add_suffix(&reset);
        // A setting with security implications: a warning sign; its tooltip says why.
        if let Some(risk) = rdpfile::tips::risk(s.key) {
            let sign = gtk::Image::builder().icon_name("dialog-warning-symbolic").tooltip_text(format!("Security: {risk}")).valign(gtk::Align::Center).build();
            sign.add_css_class("warning");
            holder.add_prefix(&sign);
        }
        self.rows.borrow_mut().push(Shown { field: *f, row, widget: widget.clone(), reset, search, tip });
        widget
    }

    /// The picker for a list setting (drives, USB devices, monitors).
    fn pick(self: &Rc<Self>, field: Field) {
        let key = field.setting.key;
        match field.setting.widget {
            Widget::Devices(DeviceKind::Drives) => self.pick_drives(key),
            Widget::Devices(DeviceKind::Usb) | Widget::Monitors => {
                // The session lists them (it reads USB and the display); off the main thread.
                let Some(binary) = self.launcher.upgrade().map(|l| l.session_binary().to_path_buf()) else { return };
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(Devices::list(&binary));
                });
                let me = Rc::downgrade(self);
                let widget = field.setting.widget;
                glib::spawn_future_local(async move {
                    let Ok(res) = rx.recv().await else { return };
                    let Some(d) = me.upgrade() else { return };
                    match res {
                        Ok(list) if widget == Widget::Monitors => d.pick_monitors(key, &list),
                        Ok(list) => d.pick_usb(key, &list),
                        Err(e) => d.toast(&format!("Couldn't list the devices: {e}")),
                    }
                });
            }
            _ => {}
        }
    }

    /// A choice dialog over the window: `body` holds the rows; Apply calls `apply`.
    fn choose(&self, heading: &str, body: &str, content: &gtk::Widget, apply: impl Fn() + 'static) -> adw::AlertDialog {
        let dialog = adw::AlertDialog::new(Some(heading), Some(body));
        dialog.add_responses(&[("cancel", "_Cancel"), ("apply", "_Apply")]);
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("apply"));
        dialog.set_close_response("cancel");
        let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).max_content_height(360).child(content).build();
        dialog.set_extra_child(Some(&scroll));
        dialog.connect_response(None, move |_, r| {
            if r == "apply" {
                apply();
            }
        });
        dialog.present(Some(&self.win));
        dialog
    }

    fn check_row(title: &str, subtitle: &str, active: bool) -> (adw::ActionRow, gtk::CheckButton) {
        let check = gtk::CheckButton::builder().active(active).valign(gtk::Align::Center).build();
        let row = adw::ActionRow::builder().title(glib::markup_escape_text(title).as_str()).activatable_widget(&check).build();
        if !subtitle.is_empty() {
            row.set_subtitle(&glib::markup_escape_text(subtitle));
        }
        row.add_prefix(&check);
        (row, check)
    }

    fn boxed_list() -> gtk::ListBox {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        list
    }

    fn pick_drives(self: &Rc<Self>, key: &'static str) {
        let current = devices::items(&self.doc.borrow().file, key);
        let list = Self::boxed_list();
        let (all_row, all) = Self::check_row("All drives", "Your home folder and removable media", current.iter().any(|i| i == "*"));
        let (later_row, later) = Self::check_row("Drives I connect later", "Removable media plugged in while connected", current.iter().any(|i| i.eq_ignore_ascii_case("DynamicDrives")));
        list.append(&all_row);
        list.append(&later_row);
        let folders: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(current.iter().filter(|i| *i != "*" && !i.eq_ignore_ascii_case("DynamicDrives")).cloned().collect()));
        let folder_list = Self::boxed_list();
        let fill: Rc<dyn Fn()> = {
            let folder_list = folder_list.clone();
            let folders = folders.clone();
            Rc::new(move || Self::fill_folders(&folder_list, &folders))
        };
        fill();
        let add = gtk::Button::with_mnemonic("Add _Folder…");
        {
            let folders = folders.clone();
            let fill = fill.clone();
            let win = self.win.clone();
            add.connect_clicked(move |_| {
                let fd = gtk::FileDialog::builder().title("Share a Folder").modal(true).build();
                let folders = folders.clone();
                let fill = fill.clone();
                let over = win.clone();
                fd.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
                    let Some(p) = res.ok().and_then(|f| f.path()) else { return };
                    match p.to_str().filter(|p| devices::can_hold(key, p)) {
                        Some(p) => {
                            folders.borrow_mut().push(p.to_string());
                            fill();
                        }
                        None => {
                            let body = format!("{}\n\nIts path has a semicolon, a line break or another character that a connection's list of folders can't hold. Rename the folder, or share the one above it.", p.display());
                            let d = adw::AlertDialog::new(Some("This folder can't be shared"), Some(&body));
                            d.set_body_use_markup(false);
                            d.add_response("close", "_Close");
                            d.present(Some(&over));
                        }
                    }
                });
            });
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&list);
        content.append(&folder_list);
        content.append(&add);
        let me = Rc::downgrade(self);
        self.choose("Drives", "What the remote computer can open here", content.upcast_ref(), move || {
            let Some(d) = me.upgrade() else { return };
            let mut items = Vec::new();
            if all.is_active() {
                items.push("*".to_string());
            }
            if later.is_active() {
                items.push("DynamicDrives".to_string());
            }
            items.extend(folders.borrow().iter().cloned());
            d.edit(|f| devices::set_items(f, key, &items));
            d.refresh();
        });
    }

    fn pick_usb(self: &Rc<Self>, key: &'static str, found: &Devices) {
        let current = devices::items(&self.doc.borrow().file, key);
        let list = Self::boxed_list();
        let (all_row, all) = Self::check_row("All USB devices", "Except keyboards, mice, storage, audio and smart cards, which have their own redirection", current.iter().any(|i| i == "*"));
        list.append(&all_row);
        let mut checks: Vec<(String, gtk::CheckButton)> = Vec::new();
        for u in &found.usb {
            let sub = if u.local { format!("{} · stays here unless chosen", u.id) } else { u.id.clone() };
            let (row, c) = Self::check_row(if u.name.is_empty() { &u.id } else { &u.name }, &sub, current.iter().any(|i| i.eq_ignore_ascii_case(&u.id)));
            list.append(&row);
            checks.push((u.id.clone(), c));
        }
        // Chosen before, not plugged in now: kept unless unticked.
        for i in current.iter().filter(|i| *i != "*" && !found.usb.iter().any(|u| u.id.eq_ignore_ascii_case(i))) {
            let (row, c) = Self::check_row(i, "Not plugged in", true);
            list.append(&row);
            checks.push((i.clone(), c));
        }
        if found.usb.is_empty() {
            list.append(&adw::ActionRow::builder().title("No USB devices found").build());
        }
        let me = Rc::downgrade(self);
        self.choose("USB Devices", "Devices the remote computer can use, taken from this one while connected", list.upcast_ref(), move || {
            let Some(d) = me.upgrade() else { return };
            let mut items: Vec<String> = Vec::new();
            if all.is_active() {
                items.push("*".into());
            }
            items.extend(checks.iter().filter(|(_, c)| c.is_active()).map(|(id, _)| id.clone()));
            d.edit(|f| devices::set_items(f, key, &items));
            d.refresh();
        });
    }

    fn pick_monitors(self: &Rc<Self>, key: &'static str, found: &Devices) {
        let current = devices::items(&self.doc.borrow().file, key);
        let list = Self::boxed_list();
        let mut checks: Vec<(u32, gtk::CheckButton)> = Vec::new();
        for m in &found.monitors {
            let title = format!("{}: {}{}", m.id, m.size, if m.primary { ", primary" } else { "" });
            let (row, c) = Self::check_row(&title, &m.name, current.iter().any(|i| i.parse() == Ok(m.id)));
            list.append(&row);
            checks.push((m.id, c));
        }
        if found.monitors.is_empty() {
            list.append(&adw::ActionRow::builder().title("No monitors found").build());
        }
        // Where the desktop doesn't say how they lie, the user can (and change it here).
        let arrange = found.arrangeable.then(|| {
            let row = adw::ActionRow::builder().title("Arrange Monitors…").subtitle("Which is the primary one, and where they are").activatable(true).build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            list.append(&row);
            row
        });
        let me = Rc::downgrade(self);
        let picker = self.choose("Monitors", "The monitors the remote desktop uses (none ticked: all of them)", list.upcast_ref(), move || {
            let Some(d) = me.upgrade() else { return };
            let items: Vec<String> = checks.iter().filter(|(_, c)| c.is_active()).map(|(id, _)| id.to_string()).collect();
            d.edit(|f| {
                devices::set_items(f, key, &items);
                // mstsc uses the chosen monitors only with "use all my monitors" on.
                if !items.is_empty() {
                    f.set_int("use multimon", 1);
                }
            });
            d.refresh();
        });
        if let Some(row) = arrange {
            let (me, picker) = (Rc::downgrade(self), picker.downgrade());
            row.connect_activated(move |_| {
                if let Some(p) = picker.upgrade() {
                    p.close();
                }
                let Some(d) = me.upgrade() else { return };
                if let Some(l) = d.launcher.upgrade() {
                    // The session reads the monitors, asks through us and keeps the answer.
                    let launch = Launch { file: None, trust: Trust::None, switches: vec!["--arrange".into()] };
                    l.start_session(launch, "monitors", None, Some(&d), false);
                }
            });
        }
    }

    /// The chosen folders, each with a button to drop it.
    fn fill_folders(list: &gtk::ListBox, folders: &Rc<RefCell<Vec<String>>>) {
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }
        for (i, p) in folders.borrow().iter().enumerate() {
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(p).as_str()).build();
            let remove = gtk::Button::builder().icon_name("list-remove-symbolic").tooltip_text("Don't share this folder").valign(gtk::Align::Center).build();
            remove.add_css_class("flat");
            // The list held weakly: it holds this button, and a strong hold would keep
            // both alive for good.
            let (list2, folders2) = (list.downgrade(), folders.clone());
            remove.connect_clicked(move |_| {
                let Some(list) = list2.upgrade() else { return };
                folders2.borrow_mut().remove(i);
                Self::fill_folders(&list, &folders2);
            });
            row.add_suffix(&remove);
            list.append(&row);
        }
    }

    /// Size the window to its content within the monitor: the compact dialog, or with the
    /// options the whole page list (the settings on a page may scroll).
    fn fit(&self) {
        let Some(content) = self.win.content() else { return };
        let (mon_w, mon_h) = self
            .win
            .surface()
            .and_then(|s| gtk::prelude::WidgetExt::display(&self.win).monitor_at_surface(&s))
            .map_or((1920, 1080), |m| (m.geometry().width(), m.geometry().height()));
        // Room for the compositor's own bars (a taskbar, a panel).
        let (max_w, max_h) = ((mon_w - 32).max(400), (mon_h - 96).max(300));
        let w = if self.options_open.get() {
            let (_, nat_w, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
            nat_w.max(860).min(max_w)
        } else {
            COMPACT_WIDTH.min(max_w)
        };
        self.hold_banner(w);
        let (min_h, nat_h, _, _) = content.measure(gtk::Orientation::Vertical, w);
        let h = nat_h.min(max_h).max(min_h);
        self.win.set_default_size(w, h);
        self.fitted.set((w, h));
        // The compact dialog has a fixed size, as mstsc's does (GTK can't fix only the
        // height: a window is resizable or not).
        self.win.set_resizable(self.options_open.get());
    }

    /// Keep the banner from getting narrower than the window is now, `width`, or than
    /// its sentence on one line if that is less: it then never takes more lines than it
    /// has at this width. An `adw::ApplicationWindow` gives its content no less than
    /// the height it needs at its least width (`AdwBreakpointBin`), however wide the
    /// window is. With a banner free to wrap, that least width is where its sentence
    /// takes three lines: beside the options, where it takes one, the content was laid
    /// out two lines higher than the window and the dialog's last line fell out of it.
    fn hold_banner(&self, width: i32) {
        self.untrusted.set_size_request(-1, -1);
        let (_, line, _, _) = self.untrusted.measure(gtk::Orientation::Horizontal, -1);
        self.untrusted.set_size_request(width.min(line), -1);
    }

    /// Whether the window has a size other than the one `fit` gave it (or is maximized).
    fn resized_by_hand(&self) -> bool {
        self.win.is_maximized() || (self.win.width(), self.win.height()) != self.fitted.get()
    }

    /// Show the rows that apply to the connection's protocol, the advanced ones only when
    /// `on`; then hide the groups and pages left empty (a page with nothing for the
    /// protocol goes with them).
    /// (`get_visible`, a widget's own flag: `is_visible` is false under a hidden parent,
    /// so groups hidden once never came back.)
    fn show_advanced(&self, on: bool) {
        self.advanced.set(on);
        self.show_rows();
    }

    /// [`show_advanced`](Self::show_advanced) as it was last asked, for the protocol
    /// the dialog holds now.
    fn show_rows(&self) {
        let (on, protocols) = (self.advanced.get(), self.protocols());
        for r in self.rows.borrow().iter().filter(|r| !r.search) {
            r.widget.set_visible(protocols.iter().any(|p| model::shown(r.field.setting, *p, on)));
        }
        for (group, rows) in self.groups.borrow().iter() {
            group.set_visible(rows.iter().any(|w| w.get_visible()));
        }
        let pages = self.pages.borrow();
        for (page, groups) in pages.iter() {
            page.set_visible(groups.iter().any(|g| g.get_visible()));
        }
        // The page that was open may have gone with its rows: the first one left, then.
        let open = self.stack.visible_child();
        if !pages.iter().any(|(page, _)| page.is_visible() && Some(page.child()) == open) {
            if let Some((page, _)) = pages.iter().find(|(page, _)| page.is_visible()) {
                self.stack.set_visible_child(&page.child());
            }
        }
        self.drawn.set(Some(self.protocol()));
    }

    /// Whether the protocol is a row of the pages: only in a group's editor, which has
    /// no computer to put it beside.
    fn protocol_in_pages(&self) -> bool {
        self.entry.as_ref().is_some_and(|e| e.group)
    }

    /// Whether a setting has a row in the pages and the search: all but the protocol,
    /// which is beside the computer where there is one.
    fn in_pages(&self, f: &Field) -> bool {
        f.kind != Kind::Protocol || self.protocol_in_pages()
    }

    /// The protocols whose settings are shown: the connection's own, or every one for a
    /// group of the directory, whose connections may be of any.
    fn protocols(&self) -> Vec<rdpfile::catalog::Protocol> {
        match &self.entry {
            Some(e) if e.group => rdpfile::catalog::Protocol::ALL.to_vec(),
            _ => vec![self.protocol()],
        }
    }

    /// The protocol of the connection the dialog holds: its settings are the ones shown.
    fn protocol(&self) -> rdpfile::catalog::Protocol {
        rdpfile::catalog::Protocol::of_file(&self.doc.borrow().file)
    }

    /// Fill the search page with every setting matching `query` that applies to the
    /// connection's protocol (advanced ones too), or go back to the pages when it is empty.
    fn search(self: &Rc<Self>, query: &str) {
        self.rows.borrow_mut().retain(|r| !r.search);
        let page = adw::PreferencesPage::new();
        let query = query.trim();
        if query.is_empty() {
            self.options.set_visible_child_name("pages");
            return;
        }
        let protocols = self.protocols();
        let hits: Vec<Field> = model::fields().into_iter().filter(|f| self.in_pages(f) && protocols.iter().any(|p| model::shown(f.setting, *p, true)) && f.matches(query)).collect();
        let group = adw::PreferencesGroup::builder()
            .title(match hits.len() {
                0 => "No settings match".to_string(),
                1 => "1 setting".to_string(),
                n => format!("{n} settings"),
            })
            .build();
        for f in &hits {
            group.add(&self.row(f, true));
        }
        page.add(&group);
        if let Some(old) = self.options.child_by_name("search") {
            self.options.remove(&old);
        }
        crate::surfaces::hook_popovers(page.upcast_ref());
        self.options.add_named(&page, Some("search"));
        self.options.set_visible_child_name("search");
        self.refresh();
    }

    /// Change the file through `f`. A signed file loses its signature once edited.
    fn edit(&self, f: impl FnOnce(&mut RdpFile)) {
        model::edit(&mut self.doc.borrow_mut().file, f);
        // (The user may have changed, here or in the options.)
        if let Some(e) = &self.entry {
            e.show_password_kept(&self.doc.borrow().file);
        }
    }

    /// [`refresh`](Self::refresh) shortly, once for all the keys typed meanwhile.
    fn refresh_soon(self: &Rc<Self>) {
        if self.refresh_due.replace(true) {
            return;
        }
        let me = Rc::downgrade(self);
        glib::timeout_add_local_once(TYPING_REFRESH, move || {
            if let Some(d) = me.upgrade() {
                // Not if a refresh came meanwhile.
                if d.refresh_due.get() {
                    d.refresh();
                }
            }
        });
    }

    /// Fill every row from the file. (The recent computers are filled apart: they
    /// change only when one is connected.)
    fn refresh(&self) {
        self.refresh_due.set(false);
        self.loading.set(true);
        let doc = self.doc.borrow();
        if let Some(a) = self.win.lookup_action("trust").and_downcast::<gio::SimpleAction>() {
            a.set_enabled(!doc.trust.trusted());
        }
        // A directory entry's editor has no trust to give: its settings are the entry's.
        let untrusted = self.entry.is_none() && !doc.trust.trusted();
        if self.untrusted.get_visible() != untrusted {
            self.untrusted.set_visible(untrusted);
            // The dialog's height follows, unless the user sized it by hand. Not shown
            // yet, it is compact and GTK gives it its first size.
            if !self.win.is_mapped() {
                self.hold_banner(COMPACT_WIDTH);
            } else if self.fitted.get() == (0, 0) || !self.resized_by_hand() {
                self.fit();
            } else {
                self.hold_banner(self.win.width());
            }
        }
        let f = &doc.file;
        for s in self.rows.borrow().iter() {
            match (&s.row, s.field.kind.get(f)) {
                (Row::Switch(r), Value::Bool(b)) => r.set_active(b),
                (Row::Combo(r), Value::Index(i)) => {
                    // Only sizes change their choices (the file's own size is one). The
                    // list is replaced only when it differs: replacing it from inside the
                    // drop-down's own change spun GTK forever.
                    let opts = s.field.kind.options(f);
                    let shown: Vec<String> = r
                        .model()
                        .and_downcast::<gtk::StringList>()
                        .map(|m| (0..m.n_items()).filter_map(|i| m.string(i)).map(String::from).collect())
                        .unwrap_or_default();
                    if shown != opts {
                        let refs: Vec<&str> = opts.iter().map(String::as_str).collect();
                        r.set_model(Some(&gtk::StringList::new(&refs)));
                    }
                    if r.selected() != i as u32 {
                        r.set_selected(i as u32);
                    }
                }
                (Row::Number(r), Value::Number(n)) if r.value().round() as i64 != n => r.set_value(n as f64),
                (Row::Entry(r), Value::Text(t)) if text_differs(&r.text(), &t) => r.set_text(&t),
                _ => {}
            }
            // Shown while it differs from the default, or for an entry from what it inherits.
            let own = match &self.entry {
                Some(e) => s.field.kind.get(f) != s.field.kind.get(&e.base),
                None => s.field.kind.changed(f),
            };
            s.reset.set_visible(own);
            // Greyed out while the settings it depends on leave it no effect, saying why.
            let setting = s.field.setting;
            let met = setting.needs_met(f);
            s.widget.set_sensitive(met);
            let mut tip = s.field.tooltip();
            if let Some(e) = &self.entry {
                let from = s.field.kind.keys().iter().find_map(|k| e.from.get(*k).cloned());
                tip = match (own, from) {
                    (true, Some(g)) => format!("{tip}\n\nSet here (instead of what {g} gives)."),
                    (true, None) => format!("{tip}\n\nSet here."),
                    (false, Some(g)) => format!("{tip}\n\nInherited from {g}."),
                    (false, None) => tip,
                };
            }
            if !met {
                let why: Vec<String> = setting.needs.iter().filter(|n| !n.holds(f)).map(|n| n.describe()).collect();
                tip = format!("{tip}
Only when {}", why.join(" and "));
            }
            *s.tip.borrow_mut() = tip;
            // A device list says what it holds.
            if let (Row::Switch(r), Widget::Devices(DeviceKind::Drives | DeviceKind::Usb)) = (&s.row, s.field.setting.widget) {
                let key = s.field.setting.key;
                r.set_subtitle(&glib::markup_escape_text(&devices::summary(key, &devices::items(f, key))));
            }
        }
        for (row, field) in [(&self.computer, model::computer_field()), (&self.user, model::user_field())] {
            if let Value::Text(t) = field.kind.get(f) {
                // As the text rows: a space being typed isn't taken back.
                if text_differs(&row.text(), &t) {
                    row.set_text(&t);
                }
            }
        }
        self.file_row.set_subtitle(&glib::markup_escape_text(&doc.shown()));
        drop(doc);
        self.loading.set(false);
        // Another protocol than the rows were shown for: its rows and pages, a search
        // started over (its results were the other protocol's), and the window's height.
        if self.drawn.get().is_some_and(|p| p != self.protocol()) {
            self.show_rows();
            if !self.search_entry.text().is_empty() {
                self.search_entry.set_text("");
            }
            if self.win.is_mapped() && self.options_open.get() && !self.resized_by_hand() {
                self.fit();
            }
        }
    }

    fn fill_recent(&self) {
        while let Some(c) = self.recent_list.first_child() {
            self.recent_list.remove(&c);
        }
        for (host, user) in &self.recent.borrow().0 {
            let l = gtk::Label::new(Some(&if user.is_empty() { host.clone() } else { format!("{host}  ({user})") }));
            l.set_xalign(0.0);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&l));
            row.set_widget_name(&format!("recent:{host}"));
            self.recent_list.append(&row);
        }
        if self.recent.borrow().0.is_empty() {
            let l = gtk::Label::new(Some("No recent computers"));
            l.add_css_class("dim-label");
            self.recent_list.append(&l);
        }
    }

    /// Start with Default.rdp (mstsc's last settings), or mstsc's defaults.
    fn load_default(&self) {
        let path = store::default_rdp();
        let doc = match path.as_ref().filter(|p| p.exists()) {
            Some(p) => match store::read_rdp(p) {
                Ok((file, trust)) => Doc::default_rdp(file, trust),
                Err(e) => {
                    eprintln!("rustytsc: {}: {e}; starting from mstsc's defaults", p.display());
                    Doc::default_rdp(RdpFile::new(), Trust::Own)
                }
            },
            None => Doc::default_rdp(RdpFile::new(), Trust::Own),
        };
        *self.doc.borrow_mut() = doc;
        self.user_typed.set(false);
        self.refresh();
    }

    /// Open a file into the dialog.
    pub fn open(&self, path: &std::path::Path) {
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if rdpfile::foreign::kind(&abs).is_some() {
            return self.open_foreign(&abs);
        }
        match store::read_rdp(&abs) {
            Ok((file, trust)) => {
                *self.doc.borrow_mut() = Doc::of_file(file, abs, trust);
                self.user_typed.set(true);
                self.refresh();
            }
            Err(e) => self.toast(&format!("Couldn't open {}: {e}", path.display())),
        }
    }

    /// Another program's connection file (a VNC viewer's, a Remmina profile): what it
    /// says, as a new connection. Someone else's settings, so Connect asks about what
    /// they share; and with no file of ours behind them, so saving never writes over
    /// theirs.
    fn open_foreign(&self, path: &std::path::Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match store::read_capped(path, store::RDP_MAX).map_err(|e| e.to_string()).and_then(|b| rdpfile::foreign::read(path, &b)) {
            Ok(read) => {
                *self.doc.borrow_mut() = Doc::apart(read.file, Trust::None);
                self.user_typed.set(true);
                self.refresh();
                self.toast(&opened_foreign(&name, &read.left_out));
            }
            Err(e) => self.toast(&format!("Couldn't open {name}: {e}")),
        }
    }

    fn ask_open(self: &Rc<Self>) {
        let (filters, rdp) = open_filters();
        let fd = gtk::FileDialog::builder().title("Open").modal(true).filters(&filters).default_filter(&rdp).build();
        let me = Rc::downgrade(self);
        fd.open(Some(&self.win), gio::Cancellable::NONE, move |res| {
            if let (Some(d), Ok(f)) = (me.upgrade(), res) {
                if let Some(p) = f.path() {
                    d.open(&p);
                }
            }
        });
    }

    /// Write the settings to `path`, remembered as one rustytsc saved when they are its
    /// own or the user trusted them (marked so). Settings from a file it didn't save stay
    /// untrusted: saving them doesn't answer the consent question their redirections need.
    fn save_to(&self, path: PathBuf) {
        if let Some(why) = model::save_refusal(&self.doc.borrow().file, &path) {
            self.toast(&why);
            return;
        }
        let (bytes, trust) = {
            let doc = self.doc.borrow();
            (doc.file.to_bytes(), doc.trust)
        };
        match store::save_rdp(&path, &bytes, trust) {
            Ok(()) => {
                let abs = std::fs::canonicalize(&path).unwrap_or(path);
                let mut doc = self.doc.borrow_mut();
                self.toast(&format!("Saved {}", abs.display()));
                doc.path = Some(abs);
                doc.default = false;
                drop(doc);
                self.refresh();
            }
            Err(e) => self.toast(&format!("Couldn't save: {e}")),
        }
    }

    fn save(self: &Rc<Self>) {
        let path = self.doc.borrow().path.clone();
        match path {
            Some(p) => self.save_to(p),
            None => self.ask_save_as(),
        }
    }

    fn ask_save_as(self: &Rc<Self>) {
        let (filters, rdp) = rdp_filters();
        let name = model::file_name(&self.doc.borrow().file);
        let fd = gtk::FileDialog::builder().title("Save As").modal(true).filters(&filters).default_filter(&rdp).initial_name(name).build();
        let me = Rc::downgrade(self);
        fd.save(Some(&self.win), gio::Cancellable::NONE, move |res| {
            if let (Some(d), Ok(f)) = (me.upgrade(), res) {
                if let Some(p) = f.path() {
                    d.save_to(p);
                }
            }
        });
    }

    /// Connect with the settings as they are: save them as Default.rdp (when that's where
    /// they came from), add the computer to the recent ones, start a session on a copy,
    /// and step aside. A directory entry is saved and connected as itself instead.
    fn connect(self: &Rc<Self>) {
        let Some(launcher) = self.launcher.upgrade() else { return };
        let (host, file, trust, from_default) = {
            let doc = self.doc.borrow();
            (model::computer(&doc.file), doc.file.clone(), doc.trust, doc.default)
        };
        let Some(host) = host else {
            self.toast("Enter the name of the remote computer.");
            self.computer.grab_focus();
            return;
        };
        if let Some(e) = &self.entry {
            // Saved first, then connected as the entry (with its saved accounts). Not
            // Default.rdp, the recent ones or a file of its own: those are for files.
            let node = e.node;
            let me = Rc::downgrade(self);
            self.save_then(move |ok| {
                let (true, Some(d)) = (ok, me.upgrade()) else { return };
                if let Some(l) = d.launcher.upgrade() {
                    l.connect_node(node, &[]);
                }
                d.win.close();
            });
            return;
        }
        let bytes = file.to_bytes();
        if from_default {
            // Recorded as rustytsc's own only when it is: a Default.rdp written by
            // something else stays untrusted, and its next start asks again, until the
            // user trusts it ("Trust These Settings…").
            if let Some(p) = store::default_rdp() {
                if let Err(e) = store::save_rdp(&p, &bytes, trust) {
                    eprintln!("rustytsc: couldn't save Default.rdp: {e}");
                }
            }
        }
        {
            // What the Computer field holds, as typed (with its protocol's name, where the
            // address alone doesn't say it): choosing it fills that field again.
            let typed = model::recent_name(&file);
            let r = Recent::add(typed.as_deref().unwrap_or(&host), Some(&self.user.text()));
            *self.recent.borrow_mut() = r;
        }
        let temp = match store::SessionFile::new("connect", &bytes) {
            Ok(t) => t,
            Err(e) => return self.toast(&format!("Couldn't write the connection file: {e}")),
        };
        let launch = Launch { file: Some(temp.path().to_path_buf()), trust, switches: self.switches.clone() };
        if launcher.start(launch, &file, &host, Some(temp), Some(self)).is_some() {
            self.win.set_visible(false);
        }
        self.fill_recent();
    }

    /// Keep these settings as a connection in the directory, and show it in the manager.
    /// Settings from a file rustytsc didn't save go in as the manager's Import takes
    /// such a file: what it asks for is asked here first. Settings the user trusted
    /// aren't asked about again, but still go in as someone else's.
    fn save_to_directory(self: &Rc<Self>) {
        let Some(l) = self.launcher.upgrade() else { return };
        let (file, trust) = {
            let doc = self.doc.borrow();
            (doc.file.clone(), doc.trust)
        };
        if model::computer(&file).is_none() {
            self.toast("Enter the name of the remote computer.");
            self.computer.grab_focus();
            return;
        }
        let wanted = if trust.trusted() { Vec::new() } else { rdpfile::trust::requested(&file) };
        if wanted.is_empty() {
            return l.add_to_directory(for_directory(&file, trust, &[]));
        }
        let names: Vec<&str> = wanted.iter().map(|r| r.label()).collect();
        let d = adw::AlertDialog::new(
            Some("Allow what this file asks for?"),
            Some(&format!("These settings ask for access to: {}.\n\nThey come from a file that wasn't saved by rustytsc. What you allow is kept with the connection.", names.join(", "))),
        );
        d.set_body_use_markup(false);
        d.add_responses(&[("cancel", "_Cancel"), ("deny", "_Don't Allow"), ("allow", "_Allow")]);
        d.set_close_response("cancel");
        let lw = Rc::downgrade(&l);
        d.connect_response(None, move |_, resp| {
            let allowed = match resp {
                "allow" => wanted.clone(),
                "deny" => Vec::new(),
                _ => return,
            };
            if let Some(l) = lw.upgrade() {
                l.add_to_directory(for_directory(&file, Trust::None, &allowed));
            }
        });
        d.present(Some(&self.win));
    }

    /// Trust settings from a file rustytsc didn't save: a Default.rdp, or the user's own
    /// file, whose record was lost (evicted, or the files restored under another home)
    /// would otherwise be asked about at every Connect, for good. Always asked first, with
    /// what trusting means. They then become what Save to Directory would keep (the
    /// redirections allowed, none of the settings only rustytsc's own files may have) and
    /// are trusted from then on: Default.rdp saved so at once, a file once the user saves
    /// it. Trusted by answer, not rustytsc's own: in the directory they still get accounts
    /// of their own, as when they are saved there untrusted.
    fn trust_settings(self: &Rc<Self>) {
        let (file, trust) = {
            let doc = self.doc.borrow();
            (doc.file.clone(), doc.trust)
        };
        if trust.trusted() {
            return;
        }
        let wanted = rdpfile::trust::requested(&file);
        let d = if wanted.is_empty() {
            let d = adw::AlertDialog::new(
                Some("Trust these settings?"),
                Some("These settings come from a file that wasn't saved by rustytsc. If you trust them, Connect uses them without asking first.\n\nTrust them only if you know where they come from. Saved to the directory, they still never sign in with the accounts saved there: they get accounts of their own."),
            );
            d.add_responses(&[("cancel", "_Cancel"), ("allow", "_Trust")]);
            d
        } else {
            let names: Vec<&str> = wanted.iter().map(|r| r.label()).collect();
            let d = adw::AlertDialog::new(
                Some("Trust these settings?"),
                Some(&format!("These settings come from a file that wasn't saved by rustytsc, and they ask for access to: {}. If you trust them, Connect uses them without asking first: what you allow stays on, and the rest is turned off.\n\nTrust them only if you know where they come from. Saved to the directory, they still never sign in with the accounts saved there: they get accounts of their own.", names.join(", "))),
            );
            d.add_responses(&[("cancel", "_Cancel"), ("deny", "Trust _Without Access"), ("allow", "Trust and _Allow")]);
            d
        };
        d.set_body_use_markup(false);
        d.set_close_response("cancel");
        let me = Rc::downgrade(self);
        d.connect_response(None, move |_, resp| {
            let allowed = match resp {
                "allow" => wanted.clone(),
                "deny" => Vec::new(),
                _ => return,
            };
            if let Some(d) = me.upgrade() {
                d.trust_as(&allowed);
            }
        });
        d.present(Some(&self.win));
    }

    /// [`trust_settings`](Self::trust_settings) once answered: `allowed`, the
    /// redirections that stay on.
    fn trust_as(&self, allowed: &[rdpfile::trust::Redirection]) {
        let (default, bytes) = {
            let mut doc = self.doc.borrow_mut();
            doc.file = trusted_settings(&doc.file, allowed);
            doc.trust = Trust::Answered;
            (doc.default, doc.file.to_bytes())
        };
        self.refresh();
        match store::default_rdp().filter(|_| default) {
            Some(p) => match store::save_rdp(&p, &bytes, Trust::Answered) {
                Ok(()) => self.toast("These settings are trusted now: Connect uses them as they are."),
                Err(e) => self.toast(&format!("Couldn't save Default.rdp: {e}")),
            },
            None => self.toast("These settings are trusted now. Save them to keep them so."),
        }
    }

    /// The manager in this dialog's place (it comes back when the manager closes).
    fn manager(self: &Rc<Self>) {
        if let Some(l) = self.launcher.upgrade() {
            l.show_manager_from(self);
        }
    }

    fn preferences(self: &Rc<Self>) {
        if let Some(l) = self.launcher.upgrade() {
            crate::prefs::show(&l, &self.win);
        }
    }

    fn node_has_parent(&self, e: &Entry) -> bool {
        self.launcher.upgrade().and_then(|l| l.store().as_ref().and_then(|s| s.dir.get(e.node).map(|n| n.parent.is_some()))).unwrap_or(false)
    }

    /// Save the entry's own settings and account into the directory; `close`: then close.
    fn save_entry(self: &Rc<Self>, close: bool) {
        let me = Rc::downgrade(self);
        self.save_then(move |ok| {
            if let (true, true, Some(d)) = (ok, close, me.upgrade()) {
                d.win.close();
            }
        });
    }

    /// Write the entry into the directory and save it, then `then(saved)`. Changed there by
    /// someone else since the editor opened, it is asked about first.
    fn save_then(self: &Rc<Self>, then: impl FnOnce(bool) + 'static) {
        let (Some(e), Some(l)) = (&self.entry, self.launcher.upgrade()) else { return then(false) };
        let new = e.changes(&self.doc.borrow().file);
        // `Err`: what someone else made of it.
        let written = l.store_mut().as_mut().and_then(|s| s.dir.get_mut(e.node)).map(|n| {
            let now = (n.settings.clone(), n.server.clone());
            if changed_elsewhere(&now, &e.seen.borrow(), &new) {
                return Err(now);
            }
            (n.settings, n.server) = new.clone();
            Ok(())
        });
        match written {
            Some(Ok(())) => e.seen.borrow_mut().push(new.clone()),
            Some(Err(theirs)) => return self.ask_changed(theirs, Box::new(then)),
            None => {
                self.toast(if l.is_locked() {
                    "The directory is locked: unlock it in the connection manager, then save again."
                } else if l.store().is_none() {
                    "The directory isn't open: open it in the connection manager, then save again."
                } else {
                    "This entry is no longer in the directory."
                });
                return then(false);
            }
        }
        let l2 = l.clone();
        let me = Rc::downgrade(self);
        l.save_directory(Some(&self.window()), move |ok| {
            l2.refresh_manager();
            let Some(d) = me.upgrade() else { return then(ok) };
            let Some(e) = d.entry.as_ref().filter(|_| ok) else { return then(false) };
            // Changed since: a question about the directory may show over another window,
            // and leave this one to go on in.
            let more = e.changes(&d.doc.borrow().file) != new;
            if more {
                d.toast("Saved, without what was changed here since.");
            }
            *e.seen.borrow_mut() = vec![new];
            then(!more);
        });
    }

    /// The entry is `theirs` in the directory now, which isn't what the editor opened with:
    /// ask whose version stays, then `then(saved)`.
    fn ask_changed(self: &Rc<Self>, theirs: EntryChanges, then: Box<dyn FnOnce(bool)>) {
        let what = match &self.entry {
            Some(e) if !self.node_has_parent(e) => "The directory's defaults",
            Some(e) if e.group => "This group",
            _ => "This entry",
        };
        let d = adw::AlertDialog::new(
            Some(&format!("{what} changed meanwhile")),
            Some("Another rustytsc, a sync or an import changed the settings in the directory since this editor opened. Reload the editor to see them (the changes made here are lost), or keep what it shows (the other version stays in the directory's newest backup)."),
        );
        d.add_responses(&[("cancel", "_Cancel"), ("reload", "_Reload"), ("keep", "_Keep Mine")]);
        d.set_response_appearance("keep", adw::ResponseAppearance::Destructive);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let me = Rc::downgrade(self);
        let answer = RefCell::new(Some((theirs, then)));
        d.connect_response(None, move |_, r| {
            let Some((theirs, then)) = answer.borrow_mut().take() else { return };
            let (me, r) = (me.clone(), r.to_string());
            // From the main loop: this window may be closed by it.
            glib::idle_add_local_once(move || {
                let Some((d, e)) = me.upgrade().and_then(|d| d.node().map(|n| (d, n))) else { return then(false) };
                match r.as_str() {
                    // (Looked at again: it may have changed once more.)
                    "keep" => {
                        if let Some(e) = &d.entry {
                            e.seen.borrow_mut().push(theirs);
                        }
                        d.save_then(then);
                    }
                    "reload" => {
                        then(false);
                        d.closes_unasked.set(true);
                        d.win.close();
                        if let Some(l) = d.launcher.upgrade() {
                            l.edit_node(e);
                        }
                    }
                    _ => {
                        d.toast(NOT_SAVED);
                        then(false);
                    }
                }
            });
        });
        d.present(Some(&self.win));
    }
}

/// Said when the user closes a question about changes made meanwhile without an answer.
pub const NOT_SAVED: &str = "Not saved. The next save asks again.";

/// Whether someone else changed an entry whose settings and account the directory has as
/// `now`: they are neither among those an editor has `seen` there, nor what it would write.
fn changed_elsewhere(now: &EntryChanges, seen: &[EntryChanges], new: &EntryChanges) -> bool {
    now != new && !seen.contains(now)
}

/// The compact dialog's width (with its options, `fit` gives it the width they need).
const COMPACT_WIDTH: i32 = 560;

/// Shown while the dialog holds settings it doesn't trust: otherwise nothing says why
/// Connect asks about them every time. Its button is "Trust These Settings…".
const UNTRUSTED: &str = "These settings come from a file rustytsc didn't save, so Connect asks before using what they share.";

/// The banner that says so ([`UNTRUSTED`]), hidden until the dialog holds such settings.
/// Shown and hidden rather than revealed: a reveal slides, and the dialog's height is
/// fitted at once.
fn untrusted_banner() -> adw::Banner {
    adw::Banner::builder().title(UNTRUSTED).use_markup(false).button_label("Trust…").action_name("win.trust").revealed(true).visible(false).build()
}

/// What "Trust These Settings…" makes of untrusted settings: what Save to Directory
/// would keep of them, with only the redirections in `allowed`.
fn trusted_settings(file: &RdpFile, allowed: &[rdpfile::trust::Redirection]) -> RdpFile {
    rdpfile::trust::restrict_for_import(file, allowed)
}

/// What Save to Directory keeps of `file`: all of it when it is trusted ([`store::kept`]:
/// as someone else's unless it is rustytsc's own), else, as an imported file, only the
/// redirections in `allowed`. Someone else's entry gets accounts of its own.
fn for_directory(file: &RdpFile, trust: Trust, allowed: &[rdpfile::trust::Redirection]) -> directory::import::Kept {
    store::kept(trust, file).unwrap_or_else(|| directory::import::Kept::Foreign(rdpfile::trust::restrict_for_import(file, allowed)))
}

/// Whether a text row shows another value than the one stored. The stored one has no
/// spaces around it, so the space being typed after a word isn't taken back.
fn text_differs(shown: &str, stored: &str) -> bool {
    shown.trim() != stored.trim()
}

/// What an entry sets itself, from the settings shown (`file`) and what it inherits
/// (`base`): the settings that differ, and its account. A setting its groups give but the
/// entry took away (back to the catalog's default) is kept as that default. The account
/// is its own when it names someone else than the inherited one, has a password typed or
/// kept, or the entry had one of its own that still names the same user or no user;
/// a saved password stays unless `forget` or a new one is typed. The last rule keeps the
/// empty account Import gives a file from someone else, which stops it inheriting a
/// group's saved one (when nothing above has an account yet, after Forget, or with the
/// user name cleared). Naming the inherited user (when there is one) inherits again.
pub fn entry_changes(file: &RdpFile, base: &RdpFile, own: Option<&directory::Credentials>, typed: &str, forget: bool) -> EntryChanges {
    use directory::import::from_rdp;
    let (mine, account) = from_rdp(file);
    let (inherited, base_account) = from_rdp(base);
    let mut out: std::collections::BTreeMap<String, directory::Value> = mine.iter().filter(|(k, v)| inherited.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect();
    for k in inherited.keys().filter(|k| !mine.contains_key(*k)) {
        if let Some(d) = rdpfile::catalog::find(k) {
            out.insert(
                k.clone(),
                match d.default {
                    rdpfile::catalog::Default::Int(i) => directory::Value::Int(i),
                    rdpfile::catalog::Default::Str(s) => directory::Value::Str(s.into()),
                },
            );
        }
    }
    let who = |c: Option<&directory::Credentials>| c.map(|c| (c.user.clone(), c.domain.clone())).unwrap_or_default();
    let (user, domain) = who(account.as_ref());
    let same = |c: &&directory::Credentials| (c.user.as_str(), c.domain.as_str()) == (user.as_str(), domain.as_str());
    // Forget takes only the password: the account stays the entry's own, so it is asked
    // for. A user name cleared leaves an empty account of its own too.
    let still_own = own.filter(|c| same(c) || (user.is_empty() && domain.is_empty()));
    let kept = kept_password(own, &user, &domain, forget).cloned().unwrap_or_default();
    let password = if typed.is_empty() { kept } else { zeroize::Zeroizing::new(typed.to_string()) };
    let account = if still_own.is_some() || (user.clone(), domain.clone()) != who(base_account.as_ref()) || !password.is_empty() { Some(directory::Credentials { user, domain, password }) } else { None };
    (out, account)
}

/// The password saved in an entry's `own` account, if a save keeps it: it doesn't follow to
/// another user, nor stay after Forget.
fn kept_password<'a>(own: Option<&'a directory::Credentials>, user: &str, domain: &str, forget: bool) -> Option<&'a zeroize::Zeroizing<String>> {
    own.filter(|c| !forget && !c.password.is_empty() && (c.user.as_str(), c.domain.as_str()) == (user, domain)).map(|c| &c.password)
}

/// Keep in `own` (what an entry sets itself) each redirection the entry had turned off
/// itself (`had`) and that `file` still has off, though its groups have it off too.
/// Import writes them so for a file from someone else, and left out here, turning the
/// clipboard or the drives on for the group later would turn them on for that connection.
/// (One turned on and off again isn't told apart from one left alone.)
fn keep_off(own: &mut std::collections::BTreeMap<String, directory::Value>, had: &std::collections::BTreeMap<String, directory::Value>, file: &RdpFile) {
    use rdpfile::{catalog, trust};
    let off = |k: &str, v: &rdpfile::Value| trust::Redirection::says(k, v) == Some(trust::NEVER_REDIRECT.iter().any(|(never, _)| *never == k));
    for k in trust::Redirection::keys() {
        let Some(v) = had.get(k) else { continue };
        let was = match v {
            directory::Value::Int(i) => rdpfile::Value::Int(*i),
            directory::Value::Str(s) => rdpfile::Value::Str(s.clone()),
        };
        // No line for it: as the catalog says (off for a list the picker emptied).
        let shown = file.get_int(k).map(rdpfile::Value::Int).or_else(|| file.get_str(k).map(|s| rdpfile::Value::Str(s.into())));
        let is = shown.or_else(|| {
            catalog::find(k).map(|s| match s.default {
                catalog::Default::Int(i) => rdpfile::Value::Int(i),
                catalog::Default::Str(s) => rdpfile::Value::Str(s.into()),
            })
        });
        if off(k, &was) && is.is_some_and(|is| off(k, &is)) {
            own.insert(k.into(), v.clone());
        }
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;

    fn rdp(text: &str) -> RdpFile {
        RdpFile::parse_str(text)
    }

    #[test]
    fn only_default_rdps_own_settings_are_saved_back_to_it() {
        // Review 2026-12-24 R106: Connect on a .vnc file opened in the dialog took it for
        // Default.rdp (neither has a path) and wrote it over the user's defaults.
        let file = || rdp("full address:s:wall\n");
        let d = Doc::default_rdp(file(), Trust::Own);
        assert!(d.default);
        assert_eq!(d.shown(), "Default.rdp");
        let other = Doc::apart(file(), Trust::None);
        assert!(!other.default && other.path.is_none(), "no file to save to, theirs or ours");
        assert_eq!(other.shown(), "Not saved to a file yet");
        let own = Doc::of_file(file(), "/home/me/pc.rdp".into(), Trust::Own);
        assert!(!own.default);
        assert_eq!(own.shown(), "/home/me/pc.rdp");
    }

    #[test]
    fn untrusted_settings_reach_the_directory_restricted() {
        // Review 2026-12-20 #23: Save to Directory took a mailed file's redirections
        // without the question the manager's Import asks.
        use rdpfile::trust::Redirection;
        let file = rdp("full address:s:pc\r\ndrivestoredirect:s:*\r\nredirectclipboard:i:1\r\n");
        let wanted = rdpfile::trust::requested(&file);
        assert!(wanted.contains(&Redirection::Drives) && wanted.contains(&Redirection::Clipboard));
        let kept = |k: directory::import::Kept| match k {
            directory::import::Kept::Own(f) | directory::import::Kept::Foreign(f) => f,
        };
        assert!(rdpfile::trust::assess(&kept(for_directory(&file, Trust::None, &[]))).redirections.is_empty());
        let some = kept(for_directory(&file, Trust::None, &[Redirection::Clipboard]));
        assert_eq!(rdpfile::trust::assess(&some).redirections, [Redirection::Clipboard]);
        assert_eq!(kept(for_directory(&file, Trust::Own, &[])).to_text(), file.to_text());
        // Trusted by answer: what the trust question allowed is not asked again.
        assert_eq!(kept(for_directory(&file, Trust::Answered, &[])).to_text(), file.to_text());
    }

    #[test]
    fn trusted_settings_keep_only_what_was_allowed() {
        // Review 2026-12-20 #23 (fix review): a Default.rdp whose record was lost could
        // never be trusted again. Trusting it keeps what the question allowed, never the
        // settings only rustytsc's own files may have, as Save to Directory would.
        use rdpfile::trust::Redirection;
        let file = rdp("full address:s:pc\r\ndrivestoredirect:s:*\r\nredirectclipboard:i:1\r\nauthentication level:i:0\r\n");
        let t = trusted_settings(&file, &[Redirection::Clipboard]);
        let a = rdpfile::trust::assess(&t);
        assert_eq!(a.redirections, [Redirection::Clipboard]);
        assert!(!a.disables_certificate_check);
        assert!(rdpfile::trust::assess(&trusted_settings(&file, &[])).redirections.is_empty());
        assert_eq!(model::computer(&t).as_deref(), Some("pc"));
    }

    #[test]
    fn untrusted_settings_never_sign_in_with_the_directory_defaults() {
        // Review 2026-12-20 #22/#23 (fix review): Save to Directory of a mailed file gave
        // its entry the Directory defaults' saved server and gateway accounts.
        use directory::{resolve, Account, Credentials};
        let saved = |u: &str| Credentials { user: u.into(), domain: "CORP".into(), password: zeroize::Zeroizing::new("secret".into()) };
        let mut d = directory::Directory::new();
        let root = d.root;
        d.get_mut(root).unwrap().server = Some(saved("admin"));
        d.get_mut(root).unwrap().gateway = Some(saved("gw"));
        // Untrusted, or trusted by the user's answer ("Trust These Settings…", fix
        // review 2): someone else's either way.
        let texts = ["full address:s:attacker.example\r\ngatewayhostname:s:evil-gw\r\n", "full address:s:attacker.example\r\nusername:s:bob\r\n"];
        for (text, trust) in texts.iter().flat_map(|t| [(t, Trust::None), (t, Trust::Answered)]) {
            let id = directory::import::add_connection(&mut d, root, "attacker.example", &for_directory(&rdp(text), trust, &[])).unwrap();
            for which in [Account::Server, Account::Gateway] {
                let (c, origin) = resolve::credentials(&d, id, which).unwrap();
                assert_eq!((c.password.as_str(), origin), ("", resolve::Origin::Here), "{which:?} {trust:?} {text}");
            }
        }
        // The user's own settings still sign in as the defaults do.
        let own = directory::import::add_connection(&mut d, root, "pc", &for_directory(&rdp("full address:s:pc\r\n"), Trust::Own, &[])).unwrap();
        assert_eq!(resolve::credentials(&d, own, Account::Server).unwrap().0.user, "admin");
        assert_eq!(resolve::credentials(&d, own, Account::Gateway).unwrap().0.user, "gw");
    }

    #[test]
    fn another_programs_file_opened_says_what_it_left() {
        assert_eq!(opened_foreign("wall.vnc", &[]), "Opened wall.vnc as a new connection");
        assert_eq!(opened_foreign("pc.remmina", &["its saved password", "its SSH tunnel"]), "Opened pc.remmina as a new connection, without its saved password; its SSH tunnel");
        assert_eq!(patterns(&["rdp", "vnc"]), ["*.rdp", "*.vnc"]);
    }

    #[test]
    fn the_computer_typed_is_where_connect_goes() {
        // Review 2026-12-20 #79: a hidden alternate full address took Connect elsewhere.
        let mut f = rdp("full address:s:old-host\r\nalternate full address:s:old-host\r\n");
        assert!(model::set_computer(&mut f, "new-host"));
        assert_eq!(model::computer(&f).as_deref(), Some("new-host"));
        assert!(f.get("alternate full address").is_none());
        assert!(!model::set_computer(&mut f, "new-host2"));
        assert_eq!(model::computer(&f).as_deref(), Some("new-host2"));
    }

    #[test]
    fn an_entry_changed_by_someone_else_is_told_from_the_editors_own_changes() {
        // Review 2026-12-26 #3: after a reload, Save wrote the editor's version over
        // another one, a new password included.
        let version = |user: &str, pw: &str| -> EntryChanges {
            let settings = [("full address".to_string(), directory::Value::Str("web01".into()))].into();
            (settings, Some(directory::Credentials { user: user.into(), domain: String::new(), password: zeroize::Zeroizing::new(pw.into()) }))
        };
        let (opened, mine, theirs) = (version("alice", "old"), version("bob", "old"), version("alice", "new"));
        let seen = [opened.clone(), mine.clone()];
        assert!(changed_elsewhere(&theirs, &seen[..1], &mine));
        assert!(changed_elsewhere(&theirs, &seen, &version("carol", "")));
        // As it was, or as an earlier Save that failed left it; or the same change.
        assert!(!changed_elsewhere(&opened, &seen[..1], &mine));
        assert!(!changed_elsewhere(&mine, &seen, &version("carol", "")));
        assert!(!changed_elsewhere(&theirs, &seen[..1], &theirs));
        // A setting of its own counts too.
        let mut other = opened.clone();
        other.0.insert("audiomode".into(), directory::Value::Int(2));
        assert!(changed_elsewhere(&other, &seen, &mine));
    }

    #[test]
    fn an_entry_unchanged_has_no_changes() {
        // Review 2026-12-20 #77: Lock Directory asks before closing an editor only when
        // Save would write something.
        let base = rdp("username:s:alice\r\naudiomode:i:2\r\n");
        let file = rdp("username:s:alice\r\naudiomode:i:2\r\nfull address:s:web01\r\n");
        let saved = directory::Credentials { user: "alice".into(), domain: String::new(), password: zeroize::Zeroizing::new("old".into()) };
        let initial = entry_changes(&file, &base, Some(&saved), "", false);
        assert_eq!(entry_changes(&file, &base, Some(&saved), "", false), initial);
        assert_ne!(entry_changes(&file, &base, Some(&saved), "new", false), initial);
        assert_ne!(entry_changes(&file, &base, Some(&saved), "", true), initial);
        let moved = rdp("username:s:alice\r\naudiomode:i:2\r\nfull address:s:web02\r\n");
        assert_ne!(entry_changes(&moved, &base, Some(&saved), "", false), initial);
    }

    #[test]
    fn spaces_being_typed_stay() {
        assert!(!text_differs("C:\\Program ", "C:\\Program"));
        assert!(!text_differs(" My", "My"));
        assert!(text_differs("My Server", "MyServer"));
        assert!(text_differs("", "host"));
    }

    #[test]
    fn an_entry_keeps_only_what_differs_from_its_groups() {
        let base = rdp("use multimon:i:1\r\naudiomode:i:2\r\nusername:s:alice\r\n");
        let file = rdp("use multimon:i:1\r\nfull address:s:web01\r\nusername:s:alice\r\n");
        let (own, account) = entry_changes(&file, &base, None, "", false);
        // Its computer, and the sound its group sets taken back to the default.
        assert_eq!(own.get("full address"), Some(&directory::Value::Str("web01".into())));
        assert_eq!(own.get("audiomode"), Some(&directory::Value::Int(0)));
        assert!(!own.contains_key("use multimon"));
        // Same user as the group's, no password: inherited.
        assert!(account.is_none());
    }

    /// Full screen is the default, and chosen all the same it is the entry's own: Connect
    /// goes by that (app.rs, is_full_screen).
    #[test]
    fn full_screen_chosen_is_kept_with_the_entry() {
        let size = crate::model::Kind::Size;
        let full = |f: &RdpFile| size.options(f).len() - 1;
        let mut f = rdp("full address:s:web01\r\n");
        assert_eq!(size.get(&f), Value::Index(full(&f)), "shown before anything is chosen");
        let own = |f: &RdpFile| entry_changes(f, &rdp(""), None, "", false).0.get("screen mode id").cloned();
        assert_eq!(own(&f), None);
        size.set(&mut f, &Value::Index(0));
        assert_eq!(own(&f), Some(directory::Value::Int(1)));
        let last = full(&f);
        size.set(&mut f, &Value::Index(last));
        assert_eq!(own(&f), Some(directory::Value::Int(2)));
    }

    #[test]
    fn a_redirection_an_entry_had_off_stays_off_whatever_its_group_does_later() {
        // Review 2026-12-26 #18: Save dropped an imported file's "off" when its group had
        // it off too, and turning it on for the group then shared it with that computer.
        use directory::{import, resolve, Directory, Kind, Value};
        use rdpfile::trust::{assess, restrict_for_import, Redirection};
        let mut d = Directory::new();
        let g = d.add(d.root, Kind::Group, "Lab").unwrap();
        let group = |d: &mut Directory, clipboard, drives: &str| {
            let s = &mut d.get_mut(g).unwrap().settings;
            s.insert("redirectclipboard".into(), Value::Int(clipboard));
            s.insert("drivestoredirect".into(), Value::Str(drives.into()));
        };
        group(&mut d, 0, "");
        let theirs = restrict_for_import(&rdp("full address:s:pc\r\ndrivestoredirect:s:*\r\n"), &[]);
        let id = import::add_connection(&mut d, g, "pc", &import::Kept::Foreign(theirs)).unwrap();
        let save = |d: &mut Directory, edit: &dyn Fn(&mut RdpFile)| {
            let had = d.get(id).unwrap().settings.clone();
            let (mut file, base) = (resolve::editable(d, id), resolve::inherited(d, id));
            edit(&mut file);
            let mut own = entry_changes(&file, &base, None, "", false).0;
            keep_off(&mut own, &had, &file);
            d.get_mut(id).unwrap().settings = own;
        };
        let asked = |d: &Directory| assess(&import::to_rdp_file(d, id)).redirections;
        save(&mut d, &|_| ());
        group(&mut d, 1, "*");
        assert_eq!(asked(&d), []);
        // The picker takes the line of an empty list away (and the group has none): still off.
        d.get_mut(g).unwrap().settings.clear();
        save(&mut d, &|f| assert_eq!(f.remove("drivestoredirect"), 1));
        group(&mut d, 1, "*");
        assert_eq!(asked(&d), []);
        // Turned on in the entry, it is on; and only what the entry had itself is kept.
        save(&mut d, &|f| f.set_int("redirectclipboard", 1));
        assert_eq!(asked(&d), [Redirection::Clipboard]);
        let mut own = Default::default();
        keep_off(&mut own, &Default::default(), &rdp("redirectclipboard:i:0\r\n"));
        assert!(own.is_empty());
    }

    #[test]
    fn an_entry_account_is_its_own_when_it_differs_or_has_a_password() {
        let base = rdp("username:s:alice\r\n");
        let bob = rdp("username:s:bob\r\n");
        assert_eq!(entry_changes(&bob, &base, None, "", false).1.map(|c| c.user), Some("bob".into()));
        let alice = rdp("username:s:alice\r\n");
        let c = entry_changes(&alice, &base, None, "pw", false).1.unwrap();
        assert_eq!((c.user.as_str(), c.password.as_str()), ("alice", "pw"));
        // A saved password stays, unless forgotten: then it is asked for, not inherited
        // (review 2026-12-20 #41, fix review 2).
        let saved = directory::Credentials { user: "alice".into(), domain: String::new(), password: zeroize::Zeroizing::new("old".into()) };
        assert_eq!(entry_changes(&alice, &base, Some(&saved), "", false).1.map(|c| c.password.to_string()), Some("old".into()));
        let forgot = entry_changes(&alice, &base, Some(&saved), "", true).1.unwrap();
        assert_eq!((forgot.user.as_str(), forgot.password.as_str()), ("alice", ""));
        // Another user: the old password doesn't follow.
        assert_eq!(entry_changes(&bob, &base, Some(&saved), "", false).1.map(|c| c.password.to_string()), Some(String::new()));
        // And the editor's row says "saved" only while it does (found in the review of
        // 2026-12-26): back with the first user, it is kept again.
        let says_saved = |own, user, forget| kept_password(own, user, "", forget).is_some();
        assert!(says_saved(Some(&saved), "alice", false));
        assert!(!says_saved(Some(&saved), "bob", false));
        assert!(!says_saved(Some(&saved), "", false));
        assert!(!says_saved(Some(&saved), "alice", true));
        let without = directory::Credentials { user: "alice".into(), ..Default::default() };
        assert!(!says_saved(Some(&without), "alice", false));
        assert!(!says_saved(None, "alice", false));
    }

    #[test]
    fn an_entry_keeps_the_account_that_stops_inheritance() {
        // Review 2026-12-20 #41 (fix review): a foreign entry's empty account went at the
        // first save when nothing above had an account, and the entry then inherited the
        // one a group got later.
        let none = RdpFile::new();
        let file = rdp("full address:s:db01\r\n");
        let marker = directory::Credentials::default();
        assert_eq!(entry_changes(&file, &none, Some(&marker), "", false).1, Some(marker.clone()));
        // The same with a user its group names too.
        let base = rdp("username:s:bob\r\n");
        let bob = rdp("full address:s:db01\r\nusername:s:bob\r\n");
        let own = directory::Credentials { user: "bob".into(), ..Default::default() };
        assert_eq!(entry_changes(&bob, &base, Some(&own), "", false).1, Some(own.clone()));
        // An entry without one still inherits, and one whose user is changed to the
        // group's goes back to inheriting.
        assert!(entry_changes(&file, &none, None, "", false).1.is_none());
        let carol = directory::Credentials { user: "carol".into(), ..Default::default() };
        assert!(entry_changes(&bob, &base, Some(&carol), "", false).1.is_none());
        // Fix review 2: Forget kept no account when the user was the group's, so the
        // entry signed in with the group's saved password.
        let typed = directory::Credentials { user: "bob".into(), password: zeroize::Zeroizing::new("typed".into()), ..Default::default() };
        assert_eq!(entry_changes(&bob, &base, Some(&typed), "", true).1, Some(own.clone()));
        // Nor when the user name is cleared with nothing above to inherit: a group's
        // account, given later, would then be used.
        let carol_pw = directory::Credentials { user: "carol".into(), password: zeroize::Zeroizing::new("pw".into()), ..Default::default() };
        assert_eq!(entry_changes(&file, &none, Some(&carol_pw), "", false).1, Some(marker.clone()));
        assert_eq!(entry_changes(&file, &none, Some(&carol_pw), "", true).1, Some(marker));
    }
}

