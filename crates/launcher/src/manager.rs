//! The connection manager (docs/PLAN.md, "The app" §4): the connections directory as a
//! tree on the left, with a search; the selected entry's details and the running
//! sessions on the right. Connections open in their own windows (tabs come in P5).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use directory::{resolve, Kind, NodeId};
use gtk::{gdk, gio, glib};

use crate::app::Launcher;

pub struct Manager {
    win: adw::ApplicationWindow,
    launcher: Weak<Launcher>,
    selection: gtk::SingleSelection,
    search: gtk::SearchEntry,
    /// The left side: the tree, or a page saying there is no directory yet.
    left: gtk::Stack,
    details: gtk::Box,
    sessions: gtk::ListBox,
    sessions_group: gtk::Box,
    toasts: adw::ToastOverlay,
    /// Groups expanded in the tree, kept across rebuilds.
    expanded: RefCell<HashSet<NodeId>>,
    /// Set while the tree is rebuilt, so selection changes stay quiet.
    rebuilding: Cell<bool>,
    /// The entries with a connected session: their rows show the green dot.
    connected: RefCell<HashSet<NodeId>>,
    /// Every row widget the tree made (bound to an entry or waiting to be), so a change
    /// in the sessions redraws only the dots, not the whole tree.
    rows: RefCell<Vec<glib::WeakRef<gtk::TreeExpander>>>,
    /// The right side: the selected entry's details, or the tabs once any is open.
    right: gtk::Stack,
    /// Sessions shown in tabs.
    tabs: adw::TabView,
    /// The tab buttons' scaling menu, and what the connection it was filled for can do:
    /// it follows the tab shown.
    tab_scaling: gio::Menu,
    tab_scaling_for: Cell<hostproto::Capabilities>,
    /// Closing with tabs open was answered: the window may close.
    close_answered: Cell<bool>,
    /// The user closes it although the directory has changes that couldn't be saved.
    unsaved_answered: Cell<bool>,
    me: Weak<Manager>,
}

/// A header bar for a main window (the manager, a session's window): minimize and
/// maximize, even where the desktop's layout leaves them out (GNOME's default, and so
/// WSLg's, is close alone).
pub fn header_bar() -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    let layout = gtk::Settings::default().and_then(|s| s.gtk_decoration_layout()).map(|l| l.to_string()).unwrap_or_default();
    header.set_decoration_layout(Some(&with_min_max(&layout)));
    header
}

/// A GTK decoration layout (`left:right`, buttons by name) with minimize and maximize
/// beside close, on the side close is on (the right if there is none).
fn with_min_max(layout: &str) -> String {
    with_buttons(layout, &["minimize", "maximize"])
}

/// As [`with_min_max`], with minimize only (as mstsc's) and no icon: the connection
/// dialog's.
pub fn with_minimize(layout: &str) -> String {
    without_icon(&with_buttons(layout, &["minimize"]))
}

/// `layout` without the window's icon (KDE's has it), for a header bar that shows its own.
fn without_icon(layout: &str) -> String {
    layout.split(':').map(|s| s.split(',').filter(|b| *b != "icon").collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join(":")
}

fn with_buttons(layout: &str, buttons: &[&'static str]) -> String {
    let (left, right) = layout.split_once(':').unwrap_or((layout, ""));
    let mut sides: [Vec<&str>; 2] = [left, right].map(|s| s.split(',').filter(|b| !b.is_empty() && *b != "minimize" && *b != "maximize").collect());
    let side = if sides[0].contains(&"close") { 0 } else { 1 };
    let at = sides[side].iter().position(|b| *b == "close");
    let v = &mut sides[side];
    match at {
        // Close on the left: it stays outermost, the others after it.
        Some(i) if side == 0 => v.splice(i + 1..i + 1, buttons.iter().copied()).for_each(drop),
        Some(i) => v.splice(i..i, buttons.iter().copied()).for_each(drop),
        None => v.extend(buttons.iter().copied().chain(["close"])),
    }
    format!("{}:{}", sides[0].join(","), sides[1].join(","))
}

/// The id a tree item stands for.
fn item_id(obj: &glib::Object) -> Option<NodeId> {
    let o = obj.downcast_ref::<gtk::TreeListRow>().and_then(|r| r.item()).unwrap_or_else(|| obj.clone());
    NodeId::parse(&o.downcast_ref::<gtk::StringObject>()?.string())
}

fn ids_store(ids: impl IntoIterator<Item = NodeId>) -> gio::ListStore {
    let s = gio::ListStore::new::<gtk::StringObject>();
    for id in ids {
        s.append(&gtk::StringObject::new(&id.to_string()));
    }
    s
}

impl Manager {
    pub fn new(launcher: &Rc<Launcher>) -> Rc<Self> {
        let win = adw::ApplicationWindow::builder().application(&launcher.app).title("rustytsc - Connection Manager").default_width(960).default_height(640).build();
        let m = Rc::new_cyclic(|me| Manager {
            win,
            launcher: Rc::downgrade(launcher),
            selection: gtk::SingleSelection::new(None::<gio::ListModel>),
            search: gtk::SearchEntry::builder().placeholder_text("Search connections").build(),
            left: gtk::Stack::new(),
            details: gtk::Box::new(gtk::Orientation::Vertical, 12),
            sessions: gtk::ListBox::new(),
            sessions_group: gtk::Box::new(gtk::Orientation::Vertical, 6),
            toasts: adw::ToastOverlay::new(),
            expanded: Default::default(),
            rebuilding: Cell::new(false),
            connected: Default::default(),
            rows: Default::default(),
            right: gtk::Stack::new(),
            tabs: adw::TabView::new(),
            tab_scaling: crate::session_window::scaling_menu("win.tab-scaling", hostproto::Capabilities::ALL),
            tab_scaling_for: Cell::new(hostproto::Capabilities::ALL),
            close_answered: Cell::new(false),
            unsaved_answered: Cell::new(false),
            me: me.clone(),
        });
        m.build();
        crate::window::fix_app_id(m.win.upcast_ref());
        crate::surfaces::fix_popups(m.win.upcast_ref());
        // Open the directory (the keyring, else its password), then fill the tree. The
        // keyring is asked off the main thread: until it answers, the left side says so.
        let me = Rc::downgrade(&m);
        launcher.open_directory(
            None,
            Box::new(move |_| {
                if let Some(m) = me.upgrade() {
                    m.reload();
                }
            }),
        );
        m.refresh_sessions();
        // The left side's page (the tree, or locked, closed, empty), also while the
        // directory's password is being asked for.
        m.reload();
        m
    }

    pub fn window(&self) -> gtk::Window {
        self.win.clone().upcast()
    }

    pub fn app_window(&self) -> adw::ApplicationWindow {
        self.win.clone()
    }

    fn launcher(&self) -> Option<Rc<Launcher>> {
        self.launcher.upgrade()
    }

    /// Show `text` in a toast, as plain text.
    pub fn toast(&self, text: &str) {
        self.toasts.add_toast(crate::prompts::toast(text));
    }

    fn action(self: &Rc<Self>, name: &str, f: fn(&Rc<Self>)) {
        let a = gio::SimpleAction::new(name, None);
        let me = self.me.clone();
        a.connect_activate(move |_, _| {
            if let Some(m) = me.upgrade() {
                f(&m);
            }
        });
        self.win.add_action(&a);
    }

    fn build(self: &Rc<Self>) {
        let header = header_bar();
        // Its own icon on every desktop, also where rustytsc isn't installed.
        if let Some(layout) = header.decoration_layout() {
            header.set_decoration_layout(Some(&without_icon(&layout)));
        }
        let icon = gtk::Image::from_paintable(Some(&crate::window::app_icon()));
        icon.set_pixel_size(20);
        icon.set_margin_start(4);
        header.pack_start(&icon);
        let new_menu = gio::Menu::new();
        new_menu.append(Some("New _Connection"), Some("win.new-connection"));
        new_menu.append(Some("New _Group"), Some("win.new-group"));
        let new_button = gtk::MenuButton::builder().icon_name("list-add-symbolic").menu_model(&new_menu).tooltip_text("New connection or group").build();
        header.pack_start(&new_button);
        let menu = gio::Menu::new();
        menu.append(Some("_Import Files…"), Some("win.import"));
        menu.append(Some("Import a _Folder…"), Some("win.import-folder"));
        menu.append(Some("_Export Directory…"), Some("win.export-all"));
        menu.append(Some("Directory _Defaults…"), Some("win.defaults"));
        menu.append(Some("New Connection _Dialog"), Some("win.dialog"));
        menu.append(Some("_Lock Directory"), Some("win.lock"));
        menu.append_submenu(Some("A_ppearance"), &crate::appearance::menu());
        menu.append(Some("_Preferences…"), Some("win.preferences"));
        let menu_button = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).tooltip_text("Menu").build();
        header.pack_end(&menu_button);

        self.action("preferences", |m| {
            if let Some(l) = m.launcher() {
                crate::prefs::show(&l, &m.win);
            }
        });
        self.action("lock", |m| {
            if let Some(l) = m.launcher() {
                l.request_lock(&m.window());
            }
        });
        self.action("unlock", |m| {
            let Some(l) = m.launcher() else { return };
            let me = m.me.clone();
            l.open_directory(
                None,
                Box::new(move |_| {
                    if let Some(m) = me.upgrade() {
                        m.reload();
                    }
                }),
            );
            // Shows that it is being opened, while the keyring is asked.
            m.reload();
        });
        self.action("new-connection", |m| m.new_entry(Kind::Connection));
        self.action("new-group", |m| m.new_entry(Kind::Group));
        self.action("import", |m| m.import(false, false));
        self.action("import-here", |m| m.import(false, true));
        self.action("import-folder-here", |m| m.import(true, true));
        self.action("export-all", |m| m.export(None));
        self.action("export", |m| {
            if let Some(id) = m.selected() {
                m.export(Some(id));
            }
        });
        self.action("import-folder", |m| m.import(true, false));
        self.action("dialog", |m| {
            // Always a dialog: not `open`, which sends a plain start to the manager when
            // the preferences say so.
            if let Some(l) = m.launcher() {
                l.new_dialog();
            }
        });
        self.action("defaults", |m| {
            if let Some(l) = m.launcher() {
                let root = l.store().as_ref().map(|s| s.dir.root);
                match root {
                    Some(r) => l.edit_node(r),
                    // There, but not open: opened first.
                    None if directory::default_path().exists() => {
                        let me = m.me.clone();
                        l.ensure_directory(move |ok| {
                            let (Some(m), true) = (me.upgrade(), ok) else { return };
                            m.reload();
                            let Some(l) = m.launcher() else { return };
                            let root = l.store().as_ref().map(|s| s.dir.root);
                            if let Some(r) = root {
                                l.edit_node(r);
                            }
                        });
                    }
                    None => m.toast("There is no directory yet: add a connection first."),
                }
            }
        });
        self.action("connect", |m| m.connect_selected(true));
        self.action("connect-window", |m| m.connect_selected(false));
        self.action("tab-to-window", |m| {
            if let Some(p) = m.tabs.selected_page() {
                m.move_tab_to_window(&p.child());
            }
        });
        self.action("tab-next-monitor", |m| m.tab_switch_monitor(true));
        self.action("tab-previous-monitor", |m| m.tab_switch_monitor(false));
        self.action("tab-fullscreen", |m| {
            if let Some(v) = m.shown_viewport() {
                v.detach_fullscreen();
            }
        });
        self.action("tab-ctrl-alt-del", |m| {
            if let Some(v) = m.shown_viewport() {
                v.ctrl_alt_del();
            }
        });
        {
            let stats = gio::SimpleAction::new_stateful("tab-statistics", None, &false.to_variant());
            let me = self.me.clone();
            stats.connect_activate(move |a, _| {
                let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                a.set_state(&on.to_variant());
                if let Some(v) = me.upgrade().and_then(|m| m.shown_viewport()) {
                    v.set_stats(on);
                }
            });
            self.win.add_action(&stats);
            let scaling = gio::SimpleAction::new_stateful("tab-scaling", Some(glib::VariantTy::STRING), &"resize".to_variant());
            let me = self.me.clone();
            scaling.connect_activate(move |a, target| {
                let Some(t) = target.and_then(|t| t.get::<String>()) else { return };
                let Some(s) = crate::session_window::scaling_of(&t) else { return };
                a.set_state(&t.to_variant());
                if let Some(v) = me.upgrade().and_then(|m| m.shown_viewport()) {
                    v.set_scaling(s);
                }
            });
            self.win.add_action(&scaling);
        }
        self.action("edit", |m| m.edit_selected());
        self.action("rename", |m| m.rename_selected());
        self.action("duplicate", |m| m.duplicate_selected());
        self.action("delete", |m| m.delete_selected());
        self.action("save-rdp", |m| m.save_rdp_selected());

        // The tree.
        let factory = gtk::SignalListItemFactory::new();
        {
            let me = self.me.clone();
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
                let Some(m) = me.upgrade() else { return };
                item.set_child(Some(&m.row_widget(item)));
            });
        }
        {
            let me = self.me.clone();
            factory.connect_bind(move |_, item| {
                let (Some(item), Some(m)) = (item.downcast_ref::<gtk::ListItem>(), me.upgrade()) else { return };
                m.bind_row(item);
            });
        }
        let list = gtk::ListView::new(Some(self.selection.clone()), Some(factory));
        list.add_css_class("navigation-sidebar");
        {
            let me = self.me.clone();
            list.connect_activate(move |_, pos| {
                let Some(m) = me.upgrade() else { return };
                m.selection.set_selected(pos);
                m.connect_selected(true);
            });
        }
        {
            let me = self.me.clone();
            self.selection.connect_selected_notify(move |_| {
                if let Some(m) = me.upgrade().filter(|m| !m.rebuilding.get()) {
                    m.show_details();
                    m.show_right();
                }
            });
        }
        let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
        {
            let me = self.me.clone();
            self.search.connect_search_changed(move |_| {
                if let Some(m) = me.upgrade() {
                    m.reload();
                }
            });
        }
        let tree_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        self.search.set_margin_start(6);
        self.search.set_margin_end(6);
        self.search.set_margin_top(6);
        tree_box.append(&self.search);
        tree_box.append(&scroll);
        self.left.add_named(&tree_box, Some("tree"));
        let empty = adw::StatusPage::builder().icon_name("folder-remote-symbolic").title("No connections yet").description("Your connections are kept in an encrypted directory, opened by your desktop keyring. Add some to start it.").build();
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 12);
        bx.set_halign(gtk::Align::Center);
        for (label, action) in [("_New Connection", "win.new-connection"), ("_Import Files…", "win.import"), ("Import a _Folder…", "win.import-folder")] {
            let b = gtk::Button::with_mnemonic(label);
            b.add_css_class("pill");
            b.set_action_name(Some(action));
            bx.append(&b);
        }
        empty.set_child(Some(&bx));
        self.left.add_named(&empty, Some("empty"));
        let locked = adw::StatusPage::builder().icon_name("system-lock-screen-symbolic").title("Directory locked").description("Your connections directory was locked. Its password opens it again; connected sessions stay connected.").build();
        let unlock = gtk::Button::with_mnemonic("_Unlock…");
        unlock.add_css_class("pill");
        unlock.add_css_class("suggested-action");
        unlock.set_halign(gtk::Align::Center);
        unlock.set_action_name(Some("win.unlock"));
        locked.set_child(Some(&unlock));
        self.left.add_named(&locked, Some("locked"));
        // There, but not opened (its password prompt was cancelled, or failed).
        let closed = adw::StatusPage::builder().icon_name("folder-remote-symbolic").title("Directory not open").description("Your connections directory isn't open yet. Open it to see your connections: the desktop keyring, or its password, opens it.").build();
        let open = gtk::Button::with_mnemonic("_Open…");
        open.add_css_class("pill");
        open.add_css_class("suggested-action");
        open.set_halign(gtk::Align::Center);
        open.set_action_name(Some("win.unlock"));
        closed.set_child(Some(&open));
        self.left.add_named(&closed, Some("closed"));
        // Being opened off the main thread (the keyring may be showing its unlock prompt).
        let opening = adw::StatusPage::builder().icon_name("folder-remote-symbolic").title("Opening the directory").description("Your connections directory is being opened. If your desktop keyring asks to be unlocked, answer it there.").build();
        let spinner = gtk::Spinner::new();
        spinner.set_spinning(true);
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk::Align::Center);
        opening.set_child(Some(&spinner));
        self.left.add_named(&opening, Some("opening"));
        self.left.set_size_request(300, -1);

        // The right side: running sessions, then the selected entry.
        let sessions_title = gtk::Label::builder().label("Active sessions").xalign(0.0).build();
        sessions_title.add_css_class("heading");
        self.sessions.add_css_class("boxed-list");
        self.sessions.set_selection_mode(gtk::SelectionMode::None);
        self.sessions_group.append(&sessions_title);
        self.sessions_group.append(&self.sessions);
        let right = gtk::Box::new(gtk::Orientation::Vertical, 24);
        right.set_margin_top(18);
        right.set_margin_bottom(18);
        right.set_margin_start(24);
        right.set_margin_end(24);
        right.append(&self.sessions_group);
        right.append(&self.details);
        let right_scroll = gtk::ScrolledWindow::builder().child(&right).hexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();

        // Tabs: a session each. Closing one disconnects it; with none left, the details
        // come back.
        let tab_bar = adw::TabBar::builder().view(&self.tabs).autohide(false).build();
        // Each tab has its own close button (it disconnects that tab's session).
        let tabs_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        tabs_box.append(&tab_bar);
        tabs_box.append(&self.tabs);
        self.right.add_named(&right_scroll, Some("details"));
        self.right.add_named(&tabs_box, Some("tabs"));
        self.right.set_visible_child_name("details");
        {
            let me = self.me.clone();
            let launcher = self.launcher.clone();
            self.tabs.connect_close_page(move |view, page| {
                // SAFETY: set in `add_tab` with this type, never changed. Closing the
                // tab ends its session, unless the session is moving elsewhere.
                if let Some(v) = unsafe { page.child().steal_data::<crate::viewport::Viewport>("viewport") } {
                    if !v.take_moving() {
                        match launcher.upgrade() {
                            Some(l) => l.disconnect_view(&v),
                            None => v.disconnect(),
                        }
                    }
                    v.reset_cursor();
                }
                // The viewport is free to show elsewhere.
                if let Ok(holder) = page.child().downcast::<adw::Bin>() {
                    holder.set_child(None::<&gtk::Widget>);
                }
                view.close_page_finish(page, true);
                glib::Propagation::Stop
            });
            // Buttons at the end of the tab bar for the tab shown (no right-click menu).
            tab_bar.set_end_action_widget(Some(&self.tab_buttons()));
            // While tabs show, they stay: the one in front now may have no entry in the
            // tree (opened from a file, or its entry gone), and nothing would bring it back.
            self.tabs.connect_n_pages_notify(move |t| {
                let Some(m) = me.upgrade() else { return };
                if t.n_pages() == 0 || m.right.visible_child_name().as_deref() != Some("tabs") {
                    m.show_right();
                }
                // Which sessions have a tab to show.
                glib::idle_add_local_once(move || m.refresh_sessions());
            });
            // A tab chosen: its connection is selected in the tree (which shows the tab).
            let me4 = self.me.clone();
            self.tabs.connect_selected_page_notify(move |view| {
                let (Some(m), Some(page)) = (me4.upgrade(), view.selected_page()) else { return };
                m.refresh_tab_buttons();
                let name = page.child().widget_name();
                if m.selected().is_some_and(|id| id.to_string() == name.as_str()) {
                    return;
                }
                let Some(tree) = m.selection.model().and_downcast::<gtk::TreeListModel>() else { return };
                for i in 0..tree.n_items() {
                    if tree.row(i).and_then(|r| item_id(r.upcast_ref())).is_some_and(|id| id.to_string() == name.as_str()) {
                        m.selection.set_selected(i);
                        return;
                    }
                }
            });
        }

        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_start_child(Some(&self.left));
        paned.set_end_child(Some(&self.right));
        paned.set_resize_start_child(false);
        paned.set_shrink_start_child(false);
        paned.set_position(320);
        paned.set_vexpand(true);
        // The version and the project's page, as under the dialog.
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&paned);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let foot = crate::window::footer();
        foot.set_margin_top(7);
        foot.set_margin_bottom(8);
        body.append(&foot);
        self.toasts.set_child(Some(&body));
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&self.toasts));
        self.win.set_content(Some(&crate::resize::with_grips(self.win.upcast_ref(), &view)));
    }

    /// One tree row: expander, icon, name, protocol, computer; a menu on right-click;
    /// dragged to move, dropped on to take in.
    fn row_widget(self: &Rc<Self>, item: &gtk::ListItem) -> gtk::TreeExpander {
        let expander = gtk::TreeExpander::new();
        let bx = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let icon = gtk::Image::new();
        let name = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        // The connection's protocol, as a small label beside its name.
        let protocol = gtk::Label::builder().valign(gtk::Align::Center).build();
        protocol.add_css_class("protocol-tag");
        protocol.add_css_class("dim-label");
        let host = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
        host.add_css_class("dim-label");
        host.add_css_class("caption");
        let state = gtk::Image::from_icon_name("media-record-symbolic");
        state.add_css_class("success");
        state.set_pixel_size(10);
        state.set_tooltip_text(Some("Connected"));
        bx.append(&icon);
        bx.append(&name);
        bx.append(&protocol);
        bx.append(&host);
        bx.append(&state);
        expander.set_child(Some(&bx));
        // Right-click: select the row, then the menu.
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        {
            let me = self.me.clone();
            let item = item.downgrade();
            let exp = expander.downgrade();
            click.connect_pressed(move |g, _, x, y| {
                let (Some(m), Some(item), Some(exp)) = (me.upgrade(), item.upgrade(), exp.upgrade()) else { return };
                g.set_state(gtk::EventSequenceState::Claimed);
                m.selection.set_selected(item.position());
                m.context_menu(&exp, x, y);
            });
        }
        expander.add_controller(click);
        // Drag to move.
        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        {
            let exp = expander.downgrade();
            drag.connect_prepare(move |_, _, _| {
                let id = exp.upgrade()?.widget_name().to_string();
                (!id.is_empty()).then(|| gdk::ContentProvider::for_value(&id.to_value()))
            });
        }
        {
            // A picture of the row, not the id the drag carries (GTK draws its text).
            let exp = expander.downgrade();
            drag.connect_drag_begin(move |src, _| {
                if let Some(exp) = exp.upgrade() {
                    // A still picture: a live one follows the row, which the drop replaces.
                    let still = gtk::WidgetPaintable::new(Some(&exp)).current_image();
                    src.set_icon(Some(&still), 0, 0);
                }
            });
        }
        expander.add_controller(drag);
        let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        {
            let me = self.me.clone();
            let exp = expander.downgrade();
            drop.connect_drop(move |_, value, _, _| {
                let (Some(m), Some(exp)) = (me.upgrade(), exp.upgrade()) else { return false };
                let (Ok(dragged), Some(onto)) = (value.get::<String>(), NodeId::parse(&exp.widget_name())) else { return false };
                let Some(dragged) = NodeId::parse(&dragged) else { return false };
                // After the drag has finished: the move rebuilds the tree, and the rows
                // the drag started from and ends on must outlive it.
                glib::idle_add_local_once(move || m.dropped(dragged, onto));
                true
            });
        }
        expander.add_controller(drop);
        let mut rows = self.rows.borrow_mut();
        rows.retain(|r| r.upgrade().is_some());
        rows.push(expander.downgrade());
        expander
    }

    /// The entries whose session is connected now.
    fn connected_nodes(running: &[crate::app::SessionInfo]) -> HashSet<NodeId> {
        running.iter().filter(|r| r.connected).filter_map(|r| r.node).collect()
    }

    /// Show or hide the green dots of the rows there are, as `connected` says. A row
    /// waiting to be bound again keeps its last entry's name; binding sets its dot anew.
    fn redraw_dots(&self) {
        let connected = self.connected.borrow();
        for exp in self.rows.borrow().iter().filter_map(|r| r.upgrade()) {
            let (Some(id), Some(dot)) = (NodeId::parse(&exp.widget_name()), exp.child().and_then(|b| b.last_child())) else { continue };
            dot.set_visible(connected.contains(&id));
        }
    }

    fn bind_row(&self, item: &gtk::ListItem) {
        let Some(row) = item.item().and_downcast::<gtk::TreeListRow>() else { return };
        let Some(expander) = item.child().and_downcast::<gtk::TreeExpander>() else { return };
        expander.set_list_row(Some(&row));
        let Some(id) = item_id(row.upcast_ref()) else { return };
        expander.set_widget_name(&id.to_string());
        let Some(bx) = expander.child() else { return };
        let mut kids = Vec::new();
        let mut c = bx.first_child();
        while let Some(w) = c {
            c = w.next_sibling();
            kids.push(w);
        }
        let [icon, name, protocol, host, state] = kids.as_slice() else { return };
        let Some(l) = self.launcher() else { return };
        let store = l.store();
        let Some(s) = store.as_ref() else { return };
        let Some(n) = s.dir.get(id) else { return };
        let searching = !self.search.text().is_empty();
        if let Some(i) = icon.downcast_ref::<gtk::Image>() {
            i.set_icon_name(Some(if n.kind == Kind::Group { "folder-symbolic" } else { "computer-symbolic" }));
        }
        if let Some(t) = name.downcast_ref::<gtk::Label>() {
            t.set_text(&n.name);
        }
        let detail = match n.kind {
            Kind::Connection => computer(&s.dir, id),
            Kind::Group => String::new(),
        };
        if let Some(t) = protocol.downcast_ref::<gtk::Label>() {
            let p = crate::model::entry_protocol(&s.dir, id);
            t.set_text(p.label());
            t.set_tooltip_text(Some(&format!("A {} connection", p.label())));
            t.set_visible(n.kind == Kind::Connection);
        }
        // While searching, the list is flat: show where each one lives.
        let detail = if searching {
            let path = s.dir.path(id);
            let parent = path.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
            [detail, parent].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
        } else {
            detail
        };
        if let Some(t) = host.downcast_ref::<gtk::Label>() {
            t.set_text(&detail);
        }
        drop(store);
        state.set_visible(self.connected.borrow().contains(&id));
    }

    /// Rebuild the tree from the directory (keeping what was expanded and selected).
    pub fn reload(self: &Rc<Self>) {
        let Some(l) = self.launcher() else { return };
        // The rows bound below show the sessions as they are now.
        *self.connected.borrow_mut() = Self::connected_nodes(&l.sessions());
        let selected = self.selected();
        // Remember what is expanded now.
        if let Some(tree) = self.selection.model().and_downcast::<gtk::TreeListModel>() {
            let mut ex = self.expanded.borrow_mut();
            for i in 0..tree.n_items() {
                if let Some(row) = tree.row(i) {
                    if let Some(id) = item_id(row.upcast_ref()) {
                        if row.is_expanded() {
                            ex.insert(id);
                        } else {
                            ex.remove(&id);
                        }
                    }
                }
            }
        }
        let store = l.store();
        // Lock Directory only when its password would open it again.
        if let Some(a) = self.win.lookup_action("lock").and_downcast::<gio::SimpleAction>() {
            a.set_enabled(store.as_ref().is_some_and(|s| s.has_password()));
        }
        let Some(s) = store.as_ref() else {
            drop(store);
            let page = if l.is_opening() {
                "opening"
            } else if l.is_locked() {
                "locked"
            } else if directory::default_path().exists() {
                "closed"
            } else {
                "empty"
            };
            self.left.set_visible_child_name(page);
            self.selection.set_model(None::<&gio::ListModel>);
            self.show_details();
            return;
        };
        let query = self.search.text().to_lowercase();
        let tree = if query.is_empty() {
            let root = ids_store(s.dir.children(s.dir.root).iter().map(|n| n.id));
            let lw = self.launcher.clone();
            gtk::TreeListModel::new(root, false, false, move |obj| {
                let id = item_id(obj)?;
                let l = lw.upgrade()?;
                let store = l.store();
                let s = store.as_ref()?;
                (s.dir.get(id)?.kind == Kind::Group).then(|| ids_store(s.dir.children(id).iter().map(|n| n.id)).upcast())
            })
        } else {
            let hits = s.dir.nodes().filter(|n| n.kind == Kind::Connection && matches(&s.dir, n.id, &query)).map(|n| n.id).collect::<Vec<_>>();
            let mut hits = hits;
            hits.sort_by_cached_key(|id| s.dir.path(*id).to_lowercase());
            gtk::TreeListModel::new(ids_store(hits), false, false, |_| None)
        };
        let empty = s.dir.children(s.dir.root).is_empty();
        drop(store);
        self.rebuilding.set(true);
        self.selection.set_model(Some(&tree));
        // Expand again what was expanded (rows appear as their groups open).
        let mut i = 0;
        while i < tree.n_items() {
            if let Some(row) = tree.row(i) {
                if item_id(row.upcast_ref()).is_some_and(|id| self.expanded.borrow().contains(&id)) {
                    row.set_expanded(true);
                }
            }
            i += 1;
        }
        self.select(selected);
        self.rebuilding.set(false);
        self.left.set_visible_child_name(if empty && query.is_empty() { "empty" } else { "tree" });
        self.show_details();
    }

    /// Select entry `id` (opening its groups).
    pub fn show_node(&self, id: NodeId) {
        self.select(Some(id));
    }

    /// The selected entry.
    fn selected(&self) -> Option<NodeId> {
        self.selection.selected_item().and_then(|o| item_id(&o))
    }

    /// Select `id`, opening the groups above it.
    fn select(&self, id: Option<NodeId>) {
        let Some(id) = id else { return };
        let Some(tree) = self.selection.model().and_downcast::<gtk::TreeListModel>() else { return };
        // Open its groups first.
        let chain: Vec<NodeId> = self.launcher().and_then(|l| l.store().as_ref().map(|s| s.dir.chain(id).iter().map(|n| n.id).collect())).unwrap_or_default();
        let mut i = 0;
        while i < tree.n_items() {
            if let Some(row) = tree.row(i) {
                if let Some(rid) = item_id(row.upcast_ref()) {
                    if rid == id {
                        self.selection.set_selected(i);
                        return;
                    }
                    if chain.contains(&rid) && !row.is_expanded() {
                        row.set_expanded(true);
                        self.expanded.borrow_mut().insert(rid);
                    }
                }
            }
            i += 1;
        }
    }

    /// The right side for the selected entry.
    fn show_details(&self) {
        while let Some(c) = self.details.first_child() {
            self.details.remove(&c);
        }
        let Some(l) = self.launcher() else { return };
        let store = l.store();
        let (Some(s), Some(id)) = (store.as_ref(), self.selected()) else {
            if store.is_some() {
                let p = adw::StatusPage::builder().icon_name("computer-symbolic").title("Pick a connection").description("Double-click a connection to connect. Right-click for more: edit, rename, duplicate, delete. Drag entries between groups: they take on the group's settings.").build();
                p.set_vexpand(true);
                self.details.append(&p);
            }
            return;
        };
        let Some(n) = s.dir.get(id) else { return };
        let title = gtk::Label::builder().label(&n.name).xalign(0.0).wrap(true).build();
        title.add_css_class("title-1");
        self.details.append(&title);
        let path = s.dir.path(id);
        if let Some((parent, _)) = path.rsplit_once('/') {
            let p = gtk::Label::builder().label(format!("In {parent}")).xalign(0.0).build();
            p.add_css_class("dim-label");
            self.details.append(&p);
        }
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let row = |title: &str, value: &str, from: Option<String>| {
            let r = adw::ActionRow::builder().title(glib::markup_escape_text(title).as_str()).subtitle(glib::markup_escape_text(value).as_str()).build();
            r.add_css_class("property");
            if let Some(f) = from {
                let lbl = gtk::Label::new(Some(&f));
                lbl.add_css_class("dim-label");
                lbl.add_css_class("caption");
                r.add_suffix(&lbl);
            }
            list.append(&r);
        };
        let origin = |o: resolve::Origin| match o {
            resolve::Origin::From(g) if g == s.dir.root => Some("from the directory's defaults".to_string()),
            resolve::Origin::From(g) => s.dir.get(g).map(|g| format!("from {}", g.name)),
            _ => None,
        };
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        match n.kind {
            Kind::Connection => {
                let c = computer(&s.dir, id);
                row("Computer", if c.is_empty() { "(not set)" } else { &c }, resolve::setting(&s.dir, id, "full address").and_then(|(_, o)| origin(o)));
                row("Protocol", crate::model::entry_protocol(&s.dir, id).label(), None);
                if let Some((acc, o)) = resolve::credentials(&s.dir, id, directory::Account::Server) {
                    let who = if acc.domain.is_empty() || acc.user.contains(['\\', '@']) { acc.user.clone() } else { format!("{}\\{}", acc.domain, acc.user) };
                    // (A password alone, as for a server that has no accounts: no name to say.)
                    let text = match (who.is_empty(), acc.password.is_empty()) {
                        (true, true) => "Asked when connecting".to_string(),
                        (true, false) => "Password saved".to_string(),
                        (false, true) => format!("{who} (asked when connecting)"),
                        (false, false) => format!("{who} (password saved)"),
                    };
                    row("Account", &text, origin(o));
                }
                if let Some((directory::Value::Str(g), o)) = resolve::setting(&s.dir, id, "gatewayhostname").filter(|(v, _)| matches!(v, directory::Value::Str(g) if !g.is_empty())) {
                    row("RD Gateway", &g, origin(o));
                }
                let own = n.settings.len();
                let inherited = resolve::settings(&s.dir, id).len() - own;
                row("Settings", &format!("{own} set here, {inherited} inherited"), None);
                let connect = gtk::Button::with_mnemonic("Co_nnect");
                connect.add_css_class("suggested-action");
                connect.add_css_class("pill");
                connect.set_action_name(Some("win.connect"));
                buttons.append(&connect);
            }
            Kind::Group => {
                // The connections below it, found in one pass over the tree.
                let under = s.dir.under(id);
                let conns = s.dir.nodes().filter(|x| x.kind == Kind::Connection && x.id != id && under.contains(&x.id)).count();
                row("Connections", &conns.to_string(), None);
                row("Settings", &format!("{} set here, for everything in it", n.settings.len()), None);
            }
        }
        if !n.notes.is_empty() {
            row("Notes", &n.notes, None);
        }
        self.details.append(&list);
        let edit = gtk::Button::with_mnemonic(if n.kind == Kind::Group { "_Edit Group Settings…" } else { "_Edit…" });
        edit.add_css_class("pill");
        edit.set_action_name(Some("win.edit"));
        buttons.append(&edit);
        self.details.append(&buttons);
    }

    /// The running sessions, with a Disconnect each, and a Show for those in a tab.
    pub fn refresh_sessions(self: &Rc<Self>) {
        while let Some(c) = self.sessions.first_child() {
            self.sessions.remove(&c);
        }
        let Some(l) = self.launcher() else { return };
        let running = l.sessions();
        self.sessions_group.set_visible(!running.is_empty());
        let store = l.store();
        for r in &running {
            let name = r.node.and_then(|n| store.as_ref().and_then(|s| s.dir.get(n).map(|x| s.dir.path(x.id))));
            let title = name.clone().unwrap_or_else(|| r.host.clone());
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&title).as_str()).subtitle(glib::markup_escape_text(&format!("{} · {}", r.host, if r.connected { "connected" } else { "connecting" })).as_str()).build();
            if let Some(w) = l.view_widget(r.id).filter(|w| self.page_of(w).is_some()) {
                let b = gtk::Button::builder().label("Show").valign(gtk::Align::Center).build();
                let (me, w) = (self.me.clone(), w.downgrade());
                b.connect_clicked(move |_| {
                    if let (Some(m), Some(w)) = (me.upgrade(), w.upgrade()) {
                        m.show_tab_of(&w);
                    }
                });
                row.add_suffix(&b);
            }
            let b = gtk::Button::builder().label("Disconnect").valign(gtk::Align::Center).build();
            let id = r.id;
            let lw = self.launcher.clone();
            b.connect_clicked(move |_| {
                if let Some(l) = lw.upgrade() {
                    l.disconnect(id);
                }
            });
            row.add_suffix(&b);
            self.sessions.append(&row);
        }
        drop(store);
        // The tree's connected marks: only the dots change, so the tree keeps its
        // scroll position, keyboard focus and details pane.
        *self.connected.borrow_mut() = Self::connected_nodes(&running);
        self.redraw_dots();
    }

    fn context_menu(self: &Rc<Self>, at: &gtk::TreeExpander, x: f64, y: f64) {
        let Some(id) = self.selected() else { return };
        let is_group = self.launcher().and_then(|l| l.store().as_ref().and_then(|s| s.dir.get(id).map(|n| n.kind == Kind::Group))).unwrap_or(false);
        let menu = gio::Menu::new();
        let top = gio::Menu::new();
        if !is_group {
            top.append(Some("_Connect"), Some("win.connect"));
            top.append(Some("Connect in Own _Window"), Some("win.connect-window"));
        }
        top.append(Some("_Edit…"), Some("win.edit"));
        menu.append_section(None, &top);
        let new = gio::Menu::new();
        new.append(Some("New _Connection Here"), Some("win.new-connection"));
        new.append(Some("New _Group Here"), Some("win.new-group"));
        if is_group {
            new.append(Some("_Import Files Here…"), Some("win.import-here"));
            new.append(Some("Import a _Folder Here…"), Some("win.import-folder-here"));
        }
        menu.append_section(None, &new);
        let more = gio::Menu::new();
        more.append(Some("_Rename…"), Some("win.rename"));
        more.append(Some("D_uplicate"), Some("win.duplicate"));
        if !is_group {
            more.append(Some("Save as a _File…"), Some("win.save-rdp"));
        }
        more.append(Some("E_xport with a Password…"), Some("win.export"));
        more.append(Some("_Delete…"), Some("win.delete"));
        menu.append_section(None, &more);
        let pop = gtk::PopoverMenu::from_model(Some(&menu));
        pop.set_parent(at);
        pop.set_has_arrow(false);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        pop.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        crate::surfaces::hook_popovers(pop.upcast_ref());
        pop.popup();
    }

    /// Change the directory, save it, and show the result.
    fn change(self: &Rc<Self>, f: impl FnOnce(&mut directory::Directory) -> Result<Option<NodeId>, directory::Error>) {
        self.change_then(f, |_, _| ());
    }

    /// [`change`](Self::change), then `then` with whether the change was saved. Not called
    /// when it couldn't be made: the error has been shown.
    fn change_then(self: &Rc<Self>, f: impl FnOnce(&mut directory::Directory) -> Result<Option<NodeId>, directory::Error>, then: impl FnOnce(&Rc<Self>, bool) + 'static) {
        let Some(l) = self.launcher() else { return };
        let r = l.store_mut().as_mut().map(|s| f(&mut s.dir));
        match r {
            Some(Ok(select)) => {
                let me = self.me.clone();
                l.save_directory(Some(&self.window()), move |saved| {
                    if let Some(m) = me.upgrade() {
                        m.reload();
                        m.select(select);
                        then(&m, saved);
                    }
                });
            }
            Some(Err(e)) => self.toast(&e.to_string()),
            // Locked while its dialog was up.
            None => self.toast("The directory was locked meanwhile: nothing was changed."),
        }
    }

    /// The group new entries go in: the selected group, or the selected connection's.
    fn target_group(&self) -> Option<NodeId> {
        let l = self.launcher()?;
        let store = l.store();
        let s = store.as_ref()?;
        Some(match self.selected().and_then(|id| s.dir.get(id)) {
            Some(n) if n.kind == Kind::Group => n.id,
            Some(n) => n.parent.unwrap_or(s.dir.root),
            None => s.dir.root,
        })
    }

    fn new_entry(self: &Rc<Self>, kind: Kind) {
        let Some(l) = self.launcher() else { return };
        if l.store().is_none() {
            // Opened (or created) first, then asked again.
            let me = self.me.clone();
            l.ensure_directory(move |ok| {
                if let (true, Some(m)) = (ok, me.upgrade()) {
                    m.reload();
                    m.new_entry(kind);
                }
            });
            return;
        }
        let what = if kind == Kind::Group { "group" } else { "connection" };
        let me = self.me.clone();
        ask_name(&self.window(), &format!("New {what}"), "", move |name| {
            let Some(m) = me.upgrade() else { return };
            // (Locked while the name was typed: `change_then` says so.)
            let parent = m.target_group().unwrap_or_default();
            let made = Rc::new(Cell::new(None));
            let new = made.clone();
            // (A connection starts as the protocol its group gives its new ones.)
            let add = move |d: &mut directory::Directory| {
                let id = d.add_new(parent, kind, &name)?;
                made.set(Some(id));
                Ok(Some(id))
            };
            m.change_then(add, move |m, _| {
                // Straight to its settings, if it is still there (Reload takes it away). By
                // its id, not as the entry selected: with a search it may not be among the
                // rows shown, and another one stays selected.
                if let (Kind::Connection, Some(id)) = (kind, new.get()) {
                    let m = m.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(l) = m.launcher() {
                            l.edit_node(id);
                        }
                    });
                }
            });
        });
    }

    fn rename_selected(self: &Rc<Self>) {
        let Some(id) = self.selected() else { return };
        let Some(l) = self.launcher() else { return };
        let old = l.store().as_ref().and_then(|s| s.dir.get(id).map(|n| n.name.clone())).unwrap_or_default();
        let me = self.me.clone();
        ask_name(&self.window(), "Rename", &old, move |name| {
            if let Some(m) = me.upgrade() {
                m.change(|d| d.rename(id, &name).map(|_| Some(id)));
            }
        });
    }

    fn duplicate_selected(self: &Rc<Self>) {
        let Some(id) = self.selected() else { return };
        self.change(|d| {
            let copy = d.duplicate(id)?;
            let name = d.get(copy).map(|n| format!("{} (copy)", n.name)).unwrap_or_default();
            d.rename(copy, &name)?;
            Ok(Some(copy))
        });
    }

    fn delete_selected(self: &Rc<Self>) {
        let Some(id) = self.selected() else { return };
        let Some(l) = self.launcher() else { return };
        let (name, inside) = {
            let store = l.store();
            let Some(s) = store.as_ref() else { return };
            let Some(n) = s.dir.get(id) else { return };
            let under = s.dir.under(id);
            (n.name.clone(), s.dir.nodes().filter(|x| x.id != id && under.contains(&x.id)).count())
        };
        let body = if inside > 0 { format!("“{name}” and the {inside} entries in it will be deleted, with their saved passwords. The directory's backups keep the last five versions.") } else { format!("“{name}” will be deleted, with its saved password. The directory's backups keep the last five versions.") };
        let d = adw::AlertDialog::new(Some("Delete?"), Some(&body));
        d.add_responses(&[("cancel", "_Cancel"), ("delete", "_Delete")]);
        d.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        d.set_close_response("cancel");
        let me = self.me.clone();
        d.connect_response(None, move |_, r| {
            if let (Some(m), "delete") = (me.upgrade(), r) {
                m.change(|d| d.remove(id).map(|_| None));
            }
        });
        d.present(Some(&self.win));
    }

    fn dropped(self: &Rc<Self>, dragged: NodeId, onto: NodeId) {
        if dragged == onto {
            return;
        }
        let Some(l) = self.launcher() else { return };
        let (parent, index) = {
            let store = l.store();
            let Some(s) = store.as_ref() else { return };
            let Some(n) = s.dir.get(onto) else { return };
            match n.kind {
                // Onto a group: into it, at the end.
                Kind::Group => (onto, usize::MAX),
                // Onto a connection: beside it, before it.
                Kind::Connection => {
                    let parent = n.parent.unwrap_or(s.dir.root);
                    (parent, s.dir.children(parent).iter().filter(|c| c.id != dragged).position(|c| c.id == onto).unwrap_or(usize::MAX))
                }
            }
        };
        let before = l.store().as_ref().and_then(|s| s.dir.get(dragged).and_then(|n| n.parent));
        // A refused move (a group onto its own subgroup, say) has shown its error: it
        // mustn't also say where the entry now takes its settings from. Nor does one that
        // wasn't saved, which Reload may have undone.
        let moved = move |d: &mut directory::Directory| d.move_to(dragged, parent, index).map(|_| Some(dragged));
        self.change_then(moved, move |m, saved| {
            let text = m.launcher().filter(|_| saved).and_then(|l| l.store().as_ref().and_then(|s| new_parent_text(&s.dir, dragged, before)));
            if let Some(t) = text {
                m.toast(&t);
            }
        });
    }

    /// The tab showing entry `id`, if one does: the tab in front if that does (an entry
    /// opened twice from the command line has two).
    fn tab_of(&self, id: NodeId) -> Option<adw::TabPage> {
        let name = id.to_string();
        let front = self.tabs.selected_page().filter(|p| p.child().widget_name() == name.as_str());
        front.or_else(|| (0..self.tabs.n_pages()).map(|i| self.tabs.nth_page(i)).find(|p| p.child().widget_name() == name.as_str()))
    }

    /// The tab showing `widget` (a viewport's, or the tab's own holder of it), if one does.
    fn page_of(&self, widget: &gtk::Widget) -> Option<adw::TabPage> {
        (0..self.tabs.n_pages()).map(|i| self.tabs.nth_page(i)).find(|p| &p.child() == widget || p.child().first_child().as_ref() == Some(widget))
    }

    /// Connect the selected connection: in a tab, or in a window of its own. Already
    /// shown: its tab or window comes forward, or its tab becomes a window. One set to
    /// full screen starts there, not in a tab.
    fn connect_selected(self: &Rc<Self>, in_tab: bool) {
        let Some(id) = self.selected() else { return };
        let Some(l) = self.launcher() else { return };
        let name = l.store().as_ref().and_then(|s| s.dir.get(id).filter(|n| n.kind == Kind::Connection).map(|n| n.name.clone()));
        let Some(name) = name else { return };
        if let Some(page) = self.tab_of(id) {
            if in_tab {
                self.tabs.set_selected_page(&page);
                if let Some(w) = page.child().first_child() {
                    w.grab_focus();
                }
            } else {
                self.move_tab_to_window(&page.child());
            }
            return;
        }
        if l.present_window_of(id) {
            return;
        }
        // In windows of its own (full screen), or about to show: not a second session,
        // which would sign the first one out.
        if l.is_open(id) {
            self.toast(&format!("{name} is already open."));
            return;
        }
        if !in_tab || l.is_full_screen(id) {
            l.connect_node(id, &[]);
            self.toast("Connecting…");
            return;
        }
        // Windowed in the tab, on one monitor.
        let Some(session) = l.connect_node_hosted(id, &["--host-tab".to_string()], true) else { return };
        l.host_view(session, &name, Some(id), crate::app::Place::Tab);
    }

    /// The right side: the selected connection's tab if it has one, else the details.
    /// With nothing selected (the directory locked or closed), the tabs while there are any.
    fn show_right(&self) {
        match self.selected() {
            Some(id) => match self.tab_of(id) {
                Some(page) => {
                    self.tabs.set_selected_page(&page);
                    self.right.set_visible_child_name("tabs");
                }
                None => self.right.set_visible_child_name("details"),
            },
            None if self.tabs.n_pages() > 0 => self.right.set_visible_child_name("tabs"),
            None => self.right.set_visible_child_name("details"),
        }
    }

    /// Show viewport `v` in a new tab, in front.
    pub fn add_tab(&self, v: &crate::viewport::Viewport) {
        // The viewport goes in a holder of ours, which it leaves when the tab closes (a
        // tab keeps its child inside its own container even after it closed).
        let holder = adw::Bin::new();
        holder.set_widget_name(&v.widget().widget_name());
        holder.set_child(Some(v.widget()));
        let page = self.tabs.append(&holder);
        page.set_title(&crate::session_window::label(&v.name(), v.monitor(), v.marks()));
        crate::session_window::mark_tab(&page, v.marks());
        // With several remote monitors, the title says which one shows.
        // The viewport keeps this callback, so it holds the viewport weakly.
        let (weak, v2) = (page.downgrade(), v.downgrade());
        let me = self.me.clone();
        v.on_monitor(move |_, _| {
            if let (Some(p), Some(v2)) = (weak.upgrade(), v2.upgrade()) {
                p.set_title(&crate::session_window::label(&v2.name(), v2.monitor(), v2.marks()));
                crate::session_window::mark_tab(&p, v2.marks());
            }
            if let Some(m) = me.upgrade() {
                m.refresh_tab_buttons();
            }
        });
        let me = self.me.clone();
        v.on_stats(move |_| {
            if let Some(m) = me.upgrade() {
                m.refresh_tab_buttons();
            }
        });
        let me = self.me.clone();
        v.on_scaling(move |_| {
            if let Some(m) = me.upgrade() {
                m.refresh_tab_buttons();
            }
        });
        let me = self.me.clone();
        v.on_capabilities(move |_| {
            if let Some(m) = me.upgrade() {
                m.refresh_tab_buttons();
            }
        });
        page.set_loading(!v.has_picture());
        // SAFETY: read back in the close handler with the same type.
        unsafe { holder.set_data("viewport", v.clone()) };
        self.tabs.set_selected_page(&page);
        // Its connection selected, so the tab shows (also when it came from a window).
        self.right.set_visible_child_name("tabs");
        v.grab_focus();
        self.refresh_tab_buttons();
    }

    /// Bring the manager forward with the tab showing `widget` in front.
    pub fn show_tab_of(&self, widget: &gtk::Widget) {
        if let Some(p) = self.page_of(widget) {
            self.tabs.set_selected_page(&p);
            self.right.set_visible_child_name("tabs");
            self.win.present();
            // SAFETY: as in the close handler.
            if let Some(v) = unsafe { p.child().data::<crate::viewport::Viewport>("viewport") } {
                unsafe { v.as_ref() }.grab_focus();
            }
        }
    }

    /// The session's picture came: its tab stops showing it is loading.
    pub fn tab_loaded(&self, widget: &gtk::Widget) {
        if let Some(p) = self.page_of(widget) {
            p.set_loading(false);
        }
    }

    /// Close the tab showing `widget`, if one does; `moving`: the session goes on
    /// elsewhere (a window, or its own windows), else it is disconnected. True if there
    /// was one.
    pub fn close_tab_of(&self, widget: &gtk::Widget, moving: bool) -> bool {
        let Some(page) = self.page_of(widget) else { return false };
        if moving {
            // SAFETY: as in the close handler.
            if let Some(v) = unsafe { page.child().data::<crate::viewport::Viewport>("viewport") } {
                unsafe { v.as_ref() }.set_moving();
            }
        }
        self.tabs.close_page(&page);
        true
    }

    /// Move the session in the tab showing `widget` to a window of its own; the window.
    pub fn move_tab_to_window(self: &Rc<Self>, widget: &gtk::Widget) -> Option<adw::ApplicationWindow> {
        let page = self.page_of(widget)?;
        // SAFETY: as in the close handler.
        let v = unsafe { page.child().data::<crate::viewport::Viewport>("viewport") }.map(|v| unsafe { v.as_ref() }.clone())?;
        // The window starts with the tab's size: the tab view's, which a tab never
        // shown hasn't been given yet.
        let scale = self.tabs.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
        let size = ((f64::from(self.tabs.width()) * scale) as u32, (f64::from(self.tabs.height()) * scale) as u32);
        let size = Some(size).filter(|&(w, h)| w > 0 && h > 0);
        self.close_tab_of(widget, true);
        let l = self.launcher()?;
        Some(l.show_in_window(&v, size))
    }

    /// Whether the window may close now. With tabs open it asks first (disconnect
    /// them, move them to windows of their own, or cancel), and closes again once
    /// answered.
    pub fn may_close(self: &Rc<Self>) -> bool {
        if self.close_answered.get() {
            return true;
        }
        if !self.unsaved_answered.replace(false) && self.launcher().is_some_and(|l| !l.all_saved()) {
            let me = self.me.clone();
            crate::prompts::unsaved(&self.win, move || {
                if let Some(m) = me.upgrade() {
                    m.unsaved_answered.set(true);
                    m.win.close();
                }
            });
            return false;
        }
        let n = self.tabs.n_pages();
        if n == 0 {
            return true;
        }
        // One write each: the sessions may share this log (--session-output=inherit).
        let line = format!("manager: closing with {n} tab(s) open asks first\n");
        eprint!("{line}");
        let body = if n == 1 {
            "A connection is open in a tab. Disconnect ends its session; Move to Windows keeps it going in a window of its own.".to_owned()
        } else {
            format!("{n} connections are open in tabs. Disconnect ends their sessions; Move to Windows keeps them going in windows of their own.")
        };
        let d = adw::AlertDialog::new(Some("Close the Connection Manager?"), Some(&body));
        d.add_responses(&[("cancel", "_Cancel"), ("disconnect", "_Disconnect"), ("windows", "_Move to Windows")]);
        d.set_response_appearance("disconnect", adw::ResponseAppearance::Destructive);
        d.set_response_appearance("windows", adw::ResponseAppearance::Suggested);
        d.set_default_response(Some("windows"));
        d.set_close_response("cancel");
        let me = self.me.clone();
        d.connect_response(None, move |_, r| {
            let Some(m) = me.upgrade() else { return };
            let line = format!("manager: closing answered: {r}\n");
            eprint!("{line}");
            match r {
                "windows" => {
                    let pages: Vec<gtk::Widget> = (0..m.tabs.n_pages()).map(|i| m.tabs.nth_page(i).child()).collect();
                    for w in pages {
                        m.move_tab_to_window(&w);
                    }
                }
                "disconnect" => {}
                _ => return,
            }
            m.close_answered.set(true);
            m.win.close();
        });
        d.present(Some(&self.win));
        false
    }

    /// Show the next (`true`) or previous remote monitor in the tab the menu is for.
    fn tab_switch_monitor(&self, next: bool) {
        if let Some(v) = self.shown_viewport() {
            v.switch_monitor(next);
        }
    }

    /// The viewport of the tab shown.
    fn shown_viewport(&self) -> Option<crate::viewport::Viewport> {
        self.tabs.selected_page().as_ref().and_then(viewport_in)
    }

    /// The buttons at the end of the tab bar, for the tab shown.
    fn tab_buttons(&self) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        row.set_margin_end(4);
        let button = |icon: &str, tip: &str, action: &str| {
            let b = gtk::Button::builder().icon_name(icon).tooltip_text(tip).action_name(action).build();
            b.add_css_class("flat");
            b
        };
        // In the order the user set.
        row.append(&button("window-new-symbolic", "Move to its own window", "win.tab-to-window"));
        let scaling = gtk::MenuButton::builder()
            .icon_name("zoom-fit-best-symbolic")
            .tooltip_text("How the remote desktop fits the tab")
            .menu_model(&self.tab_scaling)
            .build();
        scaling.add_css_class("flat");
        crate::surfaces::hook_popovers(scaling.upcast_ref());
        row.append(&scaling);
        row.append(&button("view-fullscreen-symbolic", "Full screen (Ctrl+Alt+Enter)", "win.tab-fullscreen"));
        row.append(&button("go-previous-symbolic", "Previous remote monitor (Ctrl+Alt+PgUp)", "win.tab-previous-monitor"));
        row.append(&button("go-next-symbolic", "Next remote monitor (Ctrl+Alt+PgDn)", "win.tab-next-monitor"));
        row.append(&button("input-keyboard-symbolic", "Send Ctrl+Alt+Del", "win.tab-ctrl-alt-del"));
        let stats = gtk::ToggleButton::builder().child(&statistics_icon()).tooltip_text("Statistics (Ctrl+Alt+Shift+F12)").action_name("win.tab-statistics").build();
        stats.add_css_class("flat");
        stats.add_css_class("image-button");
        row.append(&stats);
        row
    }

    /// The tab buttons' state for the tab shown: monitors only with several, the
    /// statistics and scaling as they are.
    fn refresh_tab_buttons(&self) {
        let v = self.shown_viewport();
        let several = v.as_ref().is_some_and(|v| v.monitor().is_some());
        for name in ["win.tab-next-monitor", "win.tab-previous-monitor"] {
            self.win.action_set_enabled(name, several);
        }
        let Some(v) = v else { return };
        // The scaling choices are the shown tab's connection's.
        let caps = v.capabilities();
        if self.tab_scaling_for.replace(caps) != caps {
            crate::session_window::fill_scaling_menu(&self.tab_scaling, "win.tab-scaling", caps);
        }
        if let Some(a) = self.win.lookup_action("tab-statistics").and_downcast::<gio::SimpleAction>() {
            a.set_state(&v.stats_shown().to_variant());
        }
        if let Some(a) = self.win.lookup_action("tab-scaling").and_downcast::<gio::SimpleAction>() {
            a.set_state(&crate::session_window::scaling_name(v.scaling()).to_variant());
        }
    }

    /// Disconnect every session shown in a tab (the manager is closing).
    pub fn disconnect_tabs(&self) {
        let Some(l) = self.launcher() else { return };
        for i in 0..self.tabs.n_pages() {
            // SAFETY: as in the close handler.
            if let Some(v) = unsafe { self.tabs.nth_page(i).child().data::<crate::viewport::Viewport>("viewport") } {
                l.disconnect_view(unsafe { v.as_ref() });
            }
        }
    }

    fn edit_selected(self: &Rc<Self>) {
        let Some(id) = self.selected() else { return };
        if let Some(l) = self.launcher() {
            l.edit_node(id);
        }
    }

    fn save_rdp_selected(self: &Rc<Self>) {
        let Some(id) = self.selected() else { return };
        let Some(l) = self.launcher() else { return };
        let Some((name, file, trust)) = l.store().as_ref().and_then(|s| s.dir.get(id).map(|n| (n.name.clone(), directory::import::to_rdp_file(&s.dir, id), crate::app::trust_of(&s.dir, id)))) else { return };
        // An .rdp file for an RDP connection, a .rustytsc file for another's.
        let extension = crate::model::entry_protocol_of(&file).extension();
        let (filters, filter) = crate::window::rdp_filters();
        let fd = gtk::FileDialog::builder().title("Save as a File").initial_name(format!("{name}.{extension}")).filters(&filters).default_filter(&filter).build();
        let me = self.me.clone();
        fd.save(Some(&self.win), gio::Cancellable::NONE, move |r| {
            let (Ok(f), Some(m)) = (r, me.upgrade()) else { return };
            let Some(path) = f.path() else { return };
            if let Some(why) = crate::model::save_refusal(&file, &path) {
                return m.toast(&why);
            }
            match crate::store::save_rdp(&path, &file.to_bytes(), trust) {
                Ok(()) => {
                    m.toast(&format!("Saved as {} (without the password)", path.display()));
                }
                Err(e) => m.toast(&format!("Couldn't save: {e}")),
            }
        });
    }

    /// Whether an import has to stop, the directory locked while its dialogs were up (its
    /// passwords have gone with it): said, as nothing of it came in.
    fn import_locked_out(&self) -> bool {
        let locked = self.launcher().is_none_or(|l| l.store().is_none());
        if locked {
            self.toast("The directory was locked meanwhile: nothing was imported.");
        }
        locked
    }

    /// Import connection files or a folder: at the top of the directory, or (`here`, from a
    /// group's right-click menu) into the selected group, asking first about what each file
    /// rustytsc didn't save wants to reach here.
    fn import(self: &Rc<Self>, folder: bool, here: bool) {
        let Some(l) = self.launcher() else { return };
        if l.store().is_none() {
            // Opened (or created) first, then asked again.
            let me = self.me.clone();
            l.ensure_directory(move |ok| {
                if let (true, Some(m)) = (ok, me.upgrade()) {
                    m.reload();
                    m.import(folder, here);
                }
            });
            return;
        }
        // Where they go, fixed now: the selection may change while the dialogs are up.
        let into = if here { self.target_group() } else { l.store().as_ref().map(|s| s.dir.root) };
        let Some(into) = into else { return };
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let Some(m) = me.upgrade() else { return };
            let fd = gtk::FileDialog::builder().title(if folder { "Import a Folder of Connection Files" } else { "Import Connection Files or Exported Directories" }).build();
            let paths: Vec<std::path::PathBuf> = if folder {
                match fd.select_folder_future(Some(&m.win)).await {
                    Ok(f) => f.path().into_iter().collect(),
                    Err(_) => return,
                }
            } else {
                let (store, filter) = import_filters();
                fd.set_filters(Some(&store));
                fd.set_default_filter(Some(&filter));
                match fd.open_multiple_future(Some(&m.win)).await {
                    Ok(list) => (0..list.n_items()).filter_map(|i| list.item(i).and_downcast::<gio::File>().and_then(|f| f.path())).collect(),
                    Err(_) => return,
                }
            };
            if m.import_locked_out() {
                return;
            }
            // Exported directories: opened with their password, each becomes a group.
            let (exported, paths): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| is_rtd(p));
            let mut opened = Vec::new();
            for p in &exported {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // One read: whether it is an export of ours is decided on the bytes
                // opened, not on a second read that may find another file. The keyring
                // first: a copy saved when the password changed elsewhere opens only by
                // it. It opens no one else's file (a keyring slot must unwrap under the
                // key this user's keyring keeps), and an export has no keyring slot, so
                // the keyring isn't asked for one.
                let path = p.clone();
                let first = gio::spawn_blocking(move || {
                    let (bytes, trust) = crate::store::read_trusted(&path, crate::store::RTD_MAX).map_err(|e| directory::Error::Io(path.clone(), e))?;
                    let trusted = trust == crate::store::Trust::Own;
                    match directory::Store::open_bytes(&path, &bytes, Some(&directory::keyring::Keyring), None) {
                        Ok(s) => Ok(Ok((s.dir, trusted))),
                        Err(directory::Error::NeedPassword) => Ok(Err((std::sync::Arc::new(bytes), trusted))),
                        Err(e) => Err(e),
                    }
                })
                .await;
                let (bytes, trusted) = match first {
                    Ok(Ok(Ok((dir, trusted)))) => {
                        opened.push((p.clone(), dir, trusted));
                        continue;
                    }
                    Ok(Ok(Err(needs_password))) => needs_password,
                    Ok(Err(e)) => {
                        m.toast(&format!("Couldn't open {name}: {e}"));
                        continue;
                    }
                    Err(_) => continue,
                };
                let mut wrong = false;
                loop {
                    let (d, row) = crate::prompts::file_password(&name, wrong);
                    let answer = d.choose_future(Some(&m.win)).await;
                    let pw = crate::prompts::secret_text(&row);
                    row.set_text("");
                    if m.import_locked_out() {
                        return;
                    }
                    if answer != "ok" {
                        break;
                    }
                    let (path, bytes) = (p.clone(), bytes.clone());
                    let r = gio::spawn_blocking(move || directory::Store::open_bytes(&path, &bytes, None, Some(&pw)).map(|s| s.dir)).await;
                    match r {
                        Ok(Ok(dir)) => {
                            opened.push((p.clone(), dir, trusted));
                            break;
                        }
                        Ok(Err(directory::Error::WrongPassword)) => wrong = true,
                        Ok(Err(e)) => {
                            m.toast(&format!("Couldn't open {name}: {e}"));
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
            // The user's own first: a group of theirs is then here when someone else's of the
            // same name comes, and doesn't join that one, its gateway included.
            opened.sort_by_key(|(_, _, trusted)| !trusted);
            // Each file merges into the directory: entries already there are replaced or
            // kept beside, as the user says (asked once per file that has any).
            let mut merging: Vec<(std::path::PathBuf, directory::Directory, directory::import::OnConflict, directory::import::GroupSettings)> = Vec::new();
            'files: for (p, other, trusted) in opened {
                let Some(l) = m.launcher() else { return };
                let parent = into;
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // A file not exported here is someone else's: its connections bring in only
                // what the user allows, as an .rdp file from elsewhere does.
                let other = if trusted {
                    other
                } else {
                    let wanted = directory::import::requested(&other);
                    let mut allowed = Vec::new();
                    if !wanted.is_empty() {
                        let names: Vec<&str> = wanted.iter().map(|r| r.label()).collect();
                        let d = adw::AlertDialog::new(
                            Some("Allow what these connections ask for?"),
                            Some(&format!("The connections in {name} ask for access to: {}.\n\nThis file wasn't exported by rustytsc here. What you allow is kept with the connections.", names.join(", "))),
                        );
                        d.set_body_use_markup(false);
                        d.add_responses(&[("cancel", "_Cancel Import"), ("deny", "_Don't Allow"), ("allow", "_Allow")]);
                        d.set_close_response("cancel");
                        let answer = d.choose_future(Some(&m.win)).await;
                        if m.import_locked_out() {
                            return;
                        }
                        match answer.as_str() {
                            "allow" => allowed = wanted,
                            "deny" => {}
                            _ => continue 'files,
                        }
                    }
                    match directory::import::restrict(&other, &allowed) {
                        Ok(d) => d,
                        Err(e) => {
                            m.toast(&format!("Couldn't import {name}: {e}"));
                            continue 'files;
                        }
                    }
                };
                // Groups of the same name join; asked only when their own settings differ.
                let diffs = l.store().as_ref().map(|s| directory::import::group_differences(&s.dir, parent, &other)).unwrap_or_default();
                let groups = if diffs.is_empty() {
                    directory::import::GroupSettings::Mine
                } else {
                    let only_mine = !trusted && crate::dircli::too_many_to_judge(&diffs);
                    let note = match (trusted, only_mine) {
                        (true, _) => String::new(),
                        (_, true) => format!(" {}", crate::dircli::TOO_MANY),
                        _ => format!(" {}", crate::dircli::FOREIGN_GROUPS),
                    };
                    let body = format!(
                        "Groups in {name} have other settings than the same groups in your directory (yours → the file's):\n{}\n\nKeep your groups' settings, or use the imported ones? Either way the groups join.{}",
                        crate::dircli::describe_group_differences(&diffs, 10).iter().map(|l| format!("• {l}")).collect::<Vec<_>>().join("\n"),
                        note
                    );
                    let d = adw::AlertDialog::new(Some("Groups with other settings"), Some(&body));
                    d.set_body_use_markup(false);
                    d.add_responses(&[("cancel", "_Don't Import"), ("theirs", "_Use Imported"), ("mine", "_Keep Mine")]);
                    d.set_response_enabled("theirs", !only_mine);
                    d.set_response_appearance("mine", adw::ResponseAppearance::Suggested);
                    d.set_default_response(Some("mine"));
                    d.set_close_response("cancel");
                    let answer = d.choose_future(Some(&m.win)).await;
                    if m.import_locked_out() {
                        return;
                    }
                    match answer.as_str() {
                        "mine" => directory::import::GroupSettings::Mine,
                        "theirs" => directory::import::GroupSettings::Theirs,
                        _ => continue 'files,
                    }
                };
                let clash = l.store().as_ref().map(|s| directory::import::conflicts(&s.dir, parent, &other)).unwrap_or_default();
                if clash.is_empty() {
                    // Nothing taken now; another file of this import may still clash: keep both.
                    merging.push((p, other, directory::import::OnConflict::KeepBoth, groups));
                    continue;
                }
                let mut list: Vec<String> = clash.iter().take(8).map(|c| format!("• {c}")).collect();
                if clash.len() > 8 {
                    list.push(format!("… and {} more", clash.len() - 8));
                }
                let body = format!(
                    "{} {} in {name} {} already in your directory:\n{}\n\nReplace them with the imported ones, or keep both (the imported ones get a number)?",
                    clash.len(),
                    if clash.len() == 1 { "entry" } else { "entries" },
                    if clash.len() == 1 { "is" } else { "are" },
                    list.join("\n")
                );
                let d = adw::AlertDialog::new(Some("Some entries are already there"), Some(&body));
                d.set_body_use_markup(false);
                d.add_responses(&[("cancel", "_Don't Import"), ("keep", "_Keep Both"), ("replace", "_Replace")]);
                d.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
                d.set_default_response(Some("keep"));
                d.set_close_response("cancel");
                let answer = d.choose_future(Some(&m.win)).await;
                if m.import_locked_out() {
                    return;
                }
                let on = match answer.as_str() {
                    "replace" => directory::import::OnConflict::Replace,
                    "keep" => directory::import::OnConflict::KeepBoth,
                    _ => continue,
                };
                merging.push((p, other, on, groups));
            }
            // Every file that will come in, then a question for each untrusted one that
            // asks for something, or one answer for all that are left.
            let mut files = Vec::new();
            for p in &paths {
                if p.is_dir() {
                    collect_files(p, &mut files, 0);
                } else {
                    files.push(p.clone());
                }
            }
            let mut answers: HashMap<std::path::PathBuf, Vec<rdpfile::trust::Redirection>> = HashMap::new();
            // The trusted ones, as read here: a file still reading the same at import
            // comes in as its trust says, without a second look at the disk.
            let mut trusted: HashMap<std::path::PathBuf, (String, crate::store::Trust)> = HashMap::new();
            let saved = crate::store::SavedFiles::load();
            let mut asking = Vec::new();
            for f in &files {
                // One read, opened without blocking and only of a regular file: these
                // folders may be someone else's, and this is the main thread.
                let Ok((bytes, trust)) = crate::store::read_trusted_by(&saved, f, crate::store::RDP_MAX) else { continue };
                // (Another program's file as the connection it gives: what is asked about
                // and what comes in are that.)
                let Ok(file) = rdpfile::foreign::read(f, &bytes).map(|r| r.file) else { continue };
                if trust.trusted() {
                    trusted.insert(f.clone(), (file.to_text(), trust));
                    continue;
                }
                let wanted = rdpfile::trust::requested(&file);
                if wanted.is_empty() {
                    answers.insert(f.clone(), wanted);
                } else {
                    asking.push((f.clone(), wanted));
                }
            }
            let mut asking = std::collections::VecDeque::from(asking);
            while let Some((f, wanted)) = asking.pop_front() {
                let names: Vec<&str> = wanted.iter().map(|r| r.label()).collect();
                let d = adw::AlertDialog::new(
                    Some("Allow what this file asks for?"),
                    Some(&format!("{}\nasks for access to: {}.\n\nThis file wasn't saved by rustytsc. What you allow is kept with the connection.", f.display(), names.join(", "))),
                );
                d.set_body_use_markup(false);
                d.add_responses(&[("cancel", "_Cancel Import"), ("deny", "_Don't Allow"), ("allow", "_Allow")]);
                d.set_close_response("cancel");
                let all = gtk::CheckButton::new();
                if !asking.is_empty() {
                    let l = gtk::Label::builder().label(same_for_the_rest(asking.iter().map(|(_, w)| w.as_slice()))).wrap(true).xalign(0.0).build();
                    all.set_child(Some(&l));
                    d.set_extra_child(Some(&all));
                }
                let answer = d.choose_future(Some(&m.win)).await;
                if m.import_locked_out() {
                    return;
                }
                let allow = match answer.as_str() {
                    "allow" => true,
                    "deny" => false,
                    _ => return m.toast("The import was cancelled: nothing was imported."),
                };
                let rest = if all.is_active() { std::mem::take(&mut asking) } else { Default::default() };
                for (f, wanted) in std::iter::once((f, wanted)).chain(rest) {
                    answers.insert(f, if allow { wanted } else { Vec::new() });
                }
            }
            // Fails closed: a file nobody answered for (one that came in after the
            // questions, or was unreadable then) comes in as it is only if it reads as
            // the trusted file read above, else restricted. Settings the user trusted
            // come in as someone else's (accounts of their own).
            let filter = move |p: &std::path::Path, file: &rdpfile::RdpFile| {
                let restricted = |allowed: &[rdpfile::trust::Redirection]| directory::import::Kept::Foreign(rdpfile::trust::restrict_for_import(file, allowed));
                if let Some(allowed) = answers.get(p) {
                    return restricted(allowed);
                }
                let trust = trusted.get(p).filter(|(text, _)| *text == file.to_text()).map_or(crate::store::Trust::None, |(_, trust)| *trust);
                crate::store::kept(trust, file).unwrap_or_else(|| restricted(&[]))
            };
            let Some(l) = m.launcher() else { return };
            // The group may have gone while the dialogs were up: then the top.
            let parent = match l.store().as_ref() {
                Some(s) if s.dir.get(into).is_some() => into,
                Some(s) => s.dir.root,
                None => {
                    m.import_locked_out();
                    return;
                }
            };
            let mut count = 0;
            let mut changed = false;
            let mut errors = Vec::new();
            let mut last = None;
            let (mut replaced, mut renamed) = (0, 0);
            let mut too_large = None;
            if let Some(s) = l.store_mut().as_mut() {
                let was = s.dir.clone();
                // (A merge may join groups without adding one.)
                changed = !merging.is_empty();
                let before = s.dir.nodes().count();
                for (p, other, on, groups) in &merging {
                    match directory::import::merge(&mut s.dir, parent, other, *on, *groups) {
                        Ok(r) => {
                            count += r.connections;
                            replaced += r.replaced;
                            renamed += r.renamed;
                        }
                        Err(e) => errors.push(format!("{}: {e}", p.display())),
                    }
                }
                for p in &paths {
                    let r = if p.is_dir() { directory::import::import_folder(&mut s.dir, parent, p, &filter) } else { directory::import::import_rdp(&mut s.dir, parent, p, &filter).map(|c| (c, 1, Vec::new())) };
                    match r {
                        Ok((id, n, skipped)) => {
                            count += n;
                            last = Some(id);
                            errors.extend(skipped);
                        }
                        Err(e) => errors.push(e.to_string()),
                    }
                }
                changed |= s.dir.nodes().count() != before;
                // Kept, it would fail this save and every later one.
                too_large = s.check_size().err().filter(|_| changed);
                if too_large.is_some() {
                    s.dir = was;
                }
            }
            if let Some(e) = too_large {
                return m.toast(&format!("Nothing was imported: {e}"));
            }
            for e in &errors {
                eprintln!("import: {e}");
            }
            let skipped = errors.len();
            if !changed {
                // Not saved: it would only push a version out of the backups.
                return m.toast(&if skipped > 0 { format!("Nothing was imported ({skipped} skipped)") } else { "Nothing was imported".to_string() });
            }
            let me2 = m.me.clone();
            l.save_directory(Some(&m.window()), move |saved| {
                if let Some(m) = me2.upgrade() {
                    m.reload();
                    m.select(last);
                    if !saved {
                        return;
                    }
                    let mut how = Vec::new();
                    if replaced > 0 {
                        how.push(format!("{replaced} replaced"));
                    }
                    if renamed > 0 {
                        how.push(format!("{renamed} kept beside"));
                    }
                    if skipped > 0 {
                        how.push(format!("{skipped} skipped"));
                    }
                    let how = if how.is_empty() { String::new() } else { format!(" ({})", how.join(", ")) };
                    m.toast(&format!("{count} connection{} imported{how}", if count == 1 { "" } else { "s" }));
                }
            });
        });
    }
}

impl Manager {
    /// Export the whole directory (`None`) or entry `id` with what it inherits, into a
    /// file protected by a password asked for here; saved passwords go with it.
    fn export(self: &Rc<Self>, id: Option<NodeId>) {
        let Some(l) = self.launcher() else { return };
        // Only counted here. What goes into the file is taken from the directory at the
        // end: held by the dialogs, it would outlast a lock, for whoever is at the
        // keyboard then to export under a password of their own.
        let counted = {
            let store = l.store();
            let Some(s) = store.as_ref() else {
                drop(store);
                return self.toast("There is no directory yet: add a connection first.");
            };
            to_export(&s.dir, id).map(|d| {
                let conns = d.nodes().filter(|n| n.kind == Kind::Connection).count();
                let saved = d.nodes().filter(|n| [&n.server, &n.gateway].iter().any(|c| c.as_ref().is_some_and(|c| !c.password.is_empty()))).count();
                (conns, saved, id.and_then(|i| s.dir.get(i).map(|n| n.name.clone())).unwrap_or_else(|| "Connections".into()))
            })
        };
        let (conns, saved, name) = match counted {
            Ok(c) => c,
            Err(e) => return self.toast(&e.to_string()),
        };
        let what = if id.is_none() { format!("All your connections ({conns})") } else { format!("“{name}” ({conns} connection{})", if conns == 1 { "" } else { "s" }) };
        let pw_note = match saved {
            0 => String::new(),
            1 => " The one saved password goes with them.".into(),
            n => format!(" The {n} saved passwords go with them."),
        };
        let body = format!("{what} go into one file, encrypted with this password.{pw_note} You will need the password to import it; nobody can open the file without it.");
        let me = self.me.clone();
        let d = crate::prompts::new_password("Export with a password", &body, "_Next", move |pw| {
            let (Some(pw), Some(m)) = (pw, me.upgrade()) else { return };
            let file = gtk::FileDialog::builder().title("Export Connections").initial_name(format!("{}.rtd", name.replace(['/', '\\'], "_"))).build();
            let (store, filter) = rtd_filters();
            file.set_filters(Some(&store));
            file.set_default_filter(Some(&filter));
            let me = m.me.clone();
            file.save(Some(&m.win), gio::Cancellable::NONE, move |r| {
                let (Ok(f), Some(m)) = (r, me.upgrade()) else { return };
                let Some(path) = f.path() else { return };
                if same_file(&path, &directory::default_path()) {
                    return m.toast("That is your connections directory itself: pick another file.");
                }
                let dir = m.launcher().and_then(|l| l.store().as_ref().map(|s| to_export(&s.dir, id)));
                let dir = match dir {
                    Some(Ok(dir)) => dir,
                    Some(Err(e)) => return m.toast(&format!("Couldn't export: {e}")),
                    None => return m.toast("The directory was locked meanwhile: nothing was exported."),
                };
                let me = m.me.clone();
                glib::spawn_future_local(async move {
                    let target = path.clone();
                    // The file dialog asked before replacing it. The export writes a new
                    // file and renames it over the old one, which stays if it fails.
                    let r = gio::spawn_blocking(move || directory::Store::export(&target, dir, &pw)).await;
                    let Some(m) = me.upgrade() else { return };
                    match r {
                        Ok(Ok(written)) => {
                            // Imported again from there, unchanged, it is the user's own.
                            if let Err(e) = crate::store::record_saved(&path, &written) {
                                eprintln!("rustytsc: couldn't record the export as trusted: {e}");
                            }
                            m.toast(&format!("Exported to {}", path.display()))
                        }
                        Ok(Err(e)) => m.toast(&format!("Couldn't export: {e}")),
                        Err(_) => m.toast("Couldn't export."),
                    }
                });
            });
        });
        d.present(Some(&self.win));
    }
}

/// The check button that answers for the other files of an import too, `rest` being what
/// each of them asks for: how many, and all they would get.
fn same_for_the_rest<'a>(rest: impl Iterator<Item = &'a [rdpfile::trust::Redirection]>) -> String {
    let mut names: Vec<&str> = Vec::new();
    let mut n = 0;
    for wanted in rest {
        n += 1;
        for r in wanted {
            if !names.contains(&r.label()) {
                names.push(r.label());
            }
        }
    }
    let files = if n == 1 { "the other file that asks".to_string() } else { format!("the other {n} files that ask") };
    format!("Do the same for {files} (for access to: {})", names.join(", "))
}

/// What an export of entry `id` holds, with what it inherits (`None`: the whole directory).
fn to_export(dir: &directory::Directory, id: Option<NodeId>) -> Result<directory::Directory, directory::Error> {
    match id {
        None => Ok(dir.clone()),
        Some(id) => directory::import::subtree(dir, id),
    }
}

/// Whether `a` and `b` name the same file: the same text, the same path once symbolic
/// links are resolved, or (both existing) the same device and inode, which also catches a
/// hard link.
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if a == b || a.canonicalize().ok().zip(b.canonicalize().ok()).is_some_and(|(x, y)| x == y) {
        return true;
    }
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// Whether `p` is an exported directory (`.rtd`).
fn is_rtd(p: &std::path::Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("rtd"))
}

/// The import dialog's filters: connection files (ours and other programs') and
/// exported `.rtd` directories, or all.
fn import_filters() -> (gio::ListStore, gtk::FileFilter) {
    let f = gtk::FileFilter::new();
    let extensions: Vec<&str> = rdpfile::foreign::EXTENSIONS.iter().copied().chain(["rtd"]).collect();
    f.set_name(Some(&format!("Connections ({})", crate::window::patterns(&extensions).join(", "))));
    for e in &extensions {
        f.add_suffix(e);
    }
    f.add_mime_type("application/x-rdp");
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");
    let store = gio::ListStore::new::<gtk::FileFilter>();
    store.append(&f);
    store.append(&all);
    (store, f)
}

fn rtd_filters() -> (gio::ListStore, gtk::FileFilter) {
    let f = gtk::FileFilter::new();
    f.set_name(Some("Exported connections (*.rtd)"));
    f.add_pattern("*.rtd");
    let store = gio::ListStore::new::<gtk::FileFilter>();
    store.append(&f);
    (store, f)
}

/// The connection files under `dir`, as an import of it takes them (no links, at most
/// 32 levels).
fn collect_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>, depth: usize) {
    if depth > 32 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.filter_map(Result::ok) {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() {
            collect_files(&p, out, depth + 1);
        } else if meta.is_file() && rdpfile::foreign::named_as_connection(&p) {
            out.push(p);
        }
    }
}

/// The computer a connection reaches (see [`model::entry_computer`](crate::model::entry_computer)).
fn computer(dir: &directory::Directory, id: NodeId) -> String {
    crate::model::entry_computer(dir, id).unwrap_or_default()
}

/// After a move, what entry `id` now takes its settings from, if its parent is no longer
/// `before`. Read from where the entry is, not where it was dropped, so a move that
/// didn't happen says nothing.
fn new_parent_text(dir: &directory::Directory, id: NodeId, before: Option<NodeId>) -> Option<String> {
    let n = dir.get(id)?;
    let parent = n.parent?;
    if Some(parent) == before {
        return None;
    }
    Some(if parent == dir.root { format!("“{}” now takes the directory's defaults", n.name) } else { format!("“{}” now takes the settings of “{}”", n.name, dir.get(parent)?.name) })
}

/// Whether a connection matches a search (lower case): its name, computer, protocol,
/// notes or path.
fn matches(dir: &directory::Directory, id: NodeId, query: &str) -> bool {
    let Some(n) = dir.get(id) else { return false };
    let hay = format!("{} {} {} {} {}", n.name, computer(dir, id), crate::model::entry_protocol(dir, id).label(), n.notes, dir.path(id)).to_lowercase();
    query.split_whitespace().all(|w| hay.contains(w))
}

/// Ask for a name (new or renamed entry).
fn ask_name(parent: &gtk::Window, heading: &str, current: &str, done: impl Fn(String) + 'static) {
    let d = adw::AlertDialog::new(Some(heading), None);
    d.add_responses(&[("cancel", "_Cancel"), ("ok", "_OK")]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.set_close_response("cancel");
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let e = adw::EntryRow::builder().title("Name").text(current).build();
    e.set_activates_default(true);
    list.append(&e);
    d.set_extra_child(Some(&list));
    d.set_focus(Some(&e));
    // The dialog held weakly: the entry (inside it) holds this, and a strong hold would
    // keep both alive for good.
    let check = {
        let d = d.downgrade();
        move |t: &str| {
            if let Some(d) = d.upgrade() {
                d.set_response_enabled("ok", !t.trim().is_empty() && !t.contains('/'));
            }
        }
    };
    check(current);
    e.connect_changed(move |e| check(&e.text()));
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            done(e.text().trim().to_string());
        }
    });
    d.present(Some(parent));
}

/// The viewport tab `page` shows.
fn viewport_in(page: &adw::TabPage) -> Option<crate::viewport::Viewport> {
    // SAFETY: set in `add_tab` with the same type.
    unsafe { page.child().data::<crate::viewport::Viewport>("viewport") }.map(|v| unsafe { v.as_ref() }.clone())
}

/// The statistics icon of the session's connection bar (`ui::bar_panel` in the
/// session): three rising bars, at 1.5 times the bar's size to match the icons beside
/// it, snapped to device pixels so it stays sharp at any scale. Drawn in the theme's
/// text colour, so it follows the button's state and light or dark.
fn statistics_icon() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder().content_width(16).content_height(16).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    area.set_draw_func(|area, cr, w, h| {
        let c = area.color();
        cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
        let s = area.scale_factor().max(1) as f64;
        // In device pixels.
        cr.scale(1.0 / s, 1.0 / s);
        let px = |v: f64| (v * s).round();
        let (bar, step) = (px(3.0), px(4.5));
        let x0 = ((w as f64 * s - (2.0 * step + bar)) / 2.0).round();
        let bottom = ((h as f64 * s + px(15.0)) / 2.0).round();
        for (i, tall) in [6.0, 10.5, 15.0].into_iter().enumerate() {
            let tall = px(tall);
            cr.rectangle(x0 + step * i as f64, bottom - tall, bar, tall);
        }
        let _ = cr.fill();
    });
    // Hover, pressed, checked and backdrop change the colour.
    area.connect_state_flags_changed(|a, _| a.queue_draw());
    area
}

#[cfg(test)]
mod tests {

    #[test]
    fn minimize_and_maximize_beside_close() {
        assert_eq!(with_min_max("appmenu:close"), "appmenu:minimize,maximize,close");
        assert_eq!(with_min_max("close,minimize:icon"), "close,minimize,maximize:icon");
        assert_eq!(with_min_max("menu:minimize,maximize,close"), "menu:minimize,maximize,close");
        assert_eq!(with_min_max(""), ":minimize,maximize,close");
        assert_eq!(with_minimize("appmenu:close"), "appmenu:minimize,close");
        assert_eq!(with_minimize("close:"), "close,minimize:");
        assert_eq!(with_minimize("menu:minimize,maximize,close"), "menu:minimize,close");
        // KDE's, for a window with an icon of its own.
        assert_eq!(with_minimize("icon:minimize,maximize,close"), ":minimize,close");
        assert_eq!(without_icon("menu,icon:minimize,maximize,close"), "menu:minimize,maximize,close");
    }
    use super::*;

    #[test]
    fn exported_files_are_told_apart() {
        assert!(is_rtd(std::path::Path::new("/x/Work.rtd")));
        assert!(is_rtd(std::path::Path::new("/x/WORK.RTD")));
        assert!(!is_rtd(std::path::Path::new("/x/web01.rdp")));
        assert!(!is_rtd(std::path::Path::new("/x/rtd")));
    }

    #[test]
    fn one_answer_for_the_rest_says_all_it_allows() {
        use rdpfile::trust::Redirection::{Clipboard, Drives};
        let (c, d) = (Clipboard.label(), Drives.label());
        assert_eq!(super::same_for_the_rest([&[Clipboard][..]].into_iter()), format!("Do the same for the other file that asks (for access to: {c})"));
        assert_eq!(super::same_for_the_rest([&[Clipboard][..], &[Drives, Clipboard]].into_iter()), format!("Do the same for the other 2 files that ask (for access to: {c}, {d})"));
    }

    #[test]
    fn search_matches_name_computer_notes_and_path() {
        let mut d = directory::Directory::new();
        let g = d.add(d.root, Kind::Group, "Production").unwrap();
        let c = d.add(g, Kind::Connection, "web01").unwrap();
        let n = d.get_mut(c).unwrap();
        n.settings.insert("full address".into(), directory::Value::Str("web01.example.com".into()));
        n.notes = "the shop's front end".into();
        assert!(matches(&d, c, "web01"));
        assert!(matches(&d, c, "example.com"));
        assert!(matches(&d, c, "front end"));
        assert!(matches(&d, c, "production web"));
        assert!(!matches(&d, c, "database"));
        // By its protocol too, as its label says it.
        let (first, other) = (crate::model::entry_protocol(&d, c), crate::model::entry_protocol_of(&rdpfile::RdpFile::parse_str("full address:s:vnc://x\n")));
        assert_ne!(first, other);
        assert!(matches(&d, c, &first.label().to_lowercase()) && !matches(&d, c, &other.label().to_lowercase()));
        d.get_mut(c).unwrap().settings.insert(rdpfile::catalog::PROTOCOL_KEY.into(), directory::Value::Str(other.name().into()));
        assert!(matches(&d, c, &format!("{} web01", other.label().to_lowercase())) && !matches(&d, c, &first.label().to_lowercase()));
    }

    #[test]
    fn the_directory_file_is_recognised_by_any_path() {
        // Review 81: a symlinked folder, another spelling or a hard link still name the
        // directory file, which an export must not replace.
        let dir = std::env::temp_dir().join(format!("rustytsc-samefile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let real = dir.join("data/connections.rtd");
        std::fs::write(&real, b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("data"), dir.join("link")).unwrap();
        std::fs::hard_link(&real, dir.join("hard.rtd")).unwrap();
        std::fs::write(dir.join("other.rtd"), b"x").unwrap();
        assert!(same_file(&real, &real));
        assert!(same_file(&dir.join("link/connections.rtd"), &real));
        assert!(same_file(&dir.join("data/./../data//connections.rtd"), &real));
        assert!(same_file(&dir.join("hard.rtd"), &real));
        assert!(!same_file(&dir.join("other.rtd"), &real));
        assert!(!same_file(&dir.join("new.rtd"), &real));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_move_says_nothing_about_settings() {
        // Review 80: a group dropped onto its own subgroup stays where it was.
        let mut d = directory::Directory::new();
        let g = d.add(d.root, Kind::Group, "R&D").unwrap();
        let sub = d.add(g, Kind::Group, "Lab").unwrap();
        let before = d.get(g).unwrap().parent;
        assert!(d.move_to(g, sub, usize::MAX).is_err());
        assert_eq!(new_parent_text(&d, g, before), None);
        // A real move says where the settings now come from.
        let c = d.add(d.root, Kind::Connection, "web01").unwrap();
        let before = d.get(c).unwrap().parent;
        d.move_to(c, g, usize::MAX).unwrap();
        assert_eq!(new_parent_text(&d, c, before).as_deref(), Some("“web01” now takes the settings of “R&D”"));
        let before = d.get(c).unwrap().parent;
        d.move_to(c, d.root, usize::MAX).unwrap();
        assert_eq!(new_parent_text(&d, c, before).as_deref(), Some("“web01” now takes the directory's defaults"));
        // A move within the same group says nothing.
        let before = d.get(c).unwrap().parent;
        d.move_to(c, d.root, 0).unwrap();
        assert_eq!(new_parent_text(&d, c, before), None);
    }
}
