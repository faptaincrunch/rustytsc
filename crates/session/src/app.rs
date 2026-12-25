//! The Wayland side: one xdg_toplevel showing the remote desktop through wl_shm buffers,
//! plus keyboard and pointer input forwarded to the session.
//!
//! Everything here runs on the main thread inside a calloop event loop. FreeRDP's
//! threads only touch [`Shared`] and send [`Event`]s.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use remote::{Backend, EndReason, InputEvent, MouseButton, Rect};
use std::time::{Duration, Instant};

use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::LoopHandle;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_simple, delegate_subcompositor, delegate_xdg_shell, delegate_xdg_window,
    subcompositor::SubcompositorState,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState, SimpleGlobal},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{
            CursorIcon, PointerData, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
        },
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};
use wayland_client::{
    globals::GlobalList,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

use crate::events::{Event, Shared};
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use crate::cursor::{CursorImage, CursorShape};
use crate::desktop::add_damage;
use crate::keymap;
use crate::render::{Gpu, Target};

mod clip;
mod compare;
mod bar;
mod frame;
mod host;
mod icons;
pub mod multi;
mod notice;
mod overlay;
mod rail;
mod resize;
mod caps;
mod relmouse;
mod shortcuts;
mod testpanel;

/// evdev codes used for local shortcuts and pointer buttons.
const KEY_ENTER: u32 = 28;
const KEY_F11: u32 = 87;
const KEY_F12: u32 = 88;
const KEY_M: u32 = 50;
const KEY_PAGEUP: u32 = 104;
const KEY_PAGEDOWN: u32 = 109;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

/// With `--debug=window`, log window configures and the
/// connection bar's comings and goings.
pub(super) fn debug_window(msg: impl FnOnce() -> String) {
    if crate::flags::debug("window") {
        eprintln!("window: {}", msg());
    }
}

/// shm buffers kept per window. Three cover the usual case (one shown, one queued, one
/// being filled); a fourth is made only if the compositor holds on to all of them.
const MAX_BUFFERS: usize = 4;

/// Longest a shown graphics frame waits for a swap before it is acknowledged anyway.
const ACK_AFTER: Duration = Duration::from_millis(50);

/// The picture isn't on screen once no window has drawn for this long (minimized,
/// hidden, on another workspace) or the app has held a tab's every buffer for it (a tab
/// not shown). Frames are then acknowledged one at a time, every [`ACK_HIDDEN_EVERY`]:
/// a server that waits for acknowledgements (Windows does) slows down to that pace
/// instead of drawing at full rate for no one, and nothing piles up to catch up on: the
/// frames still run as they come, and the first window or tab to draw again has the
/// rest acknowledged at once.
const HIDDEN_AFTER: Duration = Duration::from_millis(500);
/// How often a frame is acknowledged while the picture isn't on screen.
const ACK_HIDDEN_EVERY: Duration = Duration::from_millis(500);
/// Frames left unacknowledged at most while the picture isn't on screen: a server that
/// doesn't wait for acknowledgements has the rest acknowledged at once.
const ACK_HIDDEN_MAX: usize = 8;

/// Whether a window has stopped drawing: it waits for a frame callback the compositor
/// hasn't sent for [`HIDDEN_AFTER`] since it last drew.
fn stopped_drawing(frame_pending: bool, drawn_at: Option<Instant>, now: Instant) -> bool {
    frame_pending && drawn_at.is_some_and(|t| now.saturating_duration_since(t) >= HIDDEN_AFTER)
}

/// How many of `pending` frames to acknowledge on a turn while the picture isn't on
/// screen: one, and any past [`ACK_HIDDEN_MAX`].
fn hidden_acks(pending: usize) -> usize {
    pending.min(1).max(pending.saturating_sub(ACK_HIDDEN_MAX))
}

/// When the next frame may be acknowledged while the picture isn't on screen: one
/// [`ACK_HIDDEN_EVERY`] after the last (now, if none).
fn next_hidden_ack(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |t| (t + ACK_HIDDEN_EVERY).saturating_duration_since(now))
}

/// One shm buffer and the regions it is missing compared to the shared desktop.
struct Buf {
    buffer: Buffer,
    pending: Vec<Rect>,
}

impl Drop for Win {
    /// The objects that hang off its surface go with it (they don't by themselves).
    fn drop(&mut self) {
        self.gl = None;
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
        if let Some(f) = self.fractional.take() {
            f.destroy();
        }
    }
}

/// The session window and its presentation state.
struct Win {
    /// The window's EGL surface, when the GPU is used; dropped before the window.
    gl: Option<Target>,
    /// The title last given the window and its frame (set again only when it changes).
    title: String,
    /// Our own decorations, when the compositor doesn't draw them (dropped before the
    /// window, like the renderer).
    frame: Option<frame::Frame>,
    /// Creating the frame failed once; don't retry (or re-report) on every configure.
    frame_failed: bool,
    /// The frame was last told the window is maximized (see `frame_configure`).
    frame_maximized: bool,
    window: Window,
    viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    /// Preferred scale (fractional if the compositor supports it, else integer).
    scale: f64,
    /// Size the compositor asked for, if any (maximized, tiled, fullscreen).
    suggested: Option<(u32, u32)>,
    /// The size we last gave the window ourselves, with none suggested. A compositor may
    /// repeat it in each configure (sway does): nobody chose another then.
    chosen: Option<(u32, u32)>,
    /// The size the window takes where it is ours to choose, in desktop pixels, when
    /// that isn't its view's: a size asked for at the start that the desktop takes
    /// only later (the window has it first, and the desktop follows the window).
    natural: Option<(u32, u32)>,
    /// The last configure left the window floating: not maximized, tiled or full
    /// screen, so its size is ours to choose.
    floating: bool,
    /// Current surface size in logical (compositor) pixels.
    size: (u32, u32),
    configured: bool,
    fullscreen: bool,
    /// The compositor says the window is active (has focus); false while minimized.
    activated: bool,
    /// A frame callback is outstanding; wait for it before drawing again.
    frame_pending: bool,
    /// When the frame it waits for was drawn.
    drawn_at: Option<Instant>,
    bufs: Vec<Buf>,
    /// Desktop size the buffers were made for.
    buf_size: (u32, u32),
    /// A retry timer is armed because no shm buffer was free.
    retry_pending: bool,
    /// Frames committed so far (for the statistics overlay).
    presented: u64,
    /// The part of the desktop this window shows; `None` is all of it (a normal window).
    /// In multi-monitor fullscreen, each window shows its monitor's area.
    view: Option<Rect>,
    /// Desktop damage not drawn into this window yet.
    damage: Vec<Rect>,
    /// Regions to report with the next commit.
    commit_damage: Vec<Rect>,
}

pub struct App {
    qh: QueueHandle<App>,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: Arc<CompositorState>,
    xdg_shell: XdgShell,
    shm: Shm,
    viewporter: Option<SimpleGlobal<WpViewporter, 1>>,
    fractional: Option<SimpleGlobal<WpFractionalScaleManagerV1, 1>>,
    pool: SlotPool,
    loop_handle: LoopHandle<'static, App>,
    shared: Arc<Shared>,
    pub session: Option<Box<dyn Backend>>,
    /// Set once the session has ended; the main loop exits on it.
    pub ended: Option<EndReason>,
    pub title: String,
    pub start_fullscreen: bool,
    win: Option<Win>,
    /// Fullscreen windows on the other monitors (multi-monitor fullscreen).
    extras: Vec<Win>,
    /// RemoteApp: one window per remote window, instead of the desktop window.
    rail: Option<rail::Rail>,
    /// Logical size a window the compositor doesn't size may take: 85% of the screen.
    pub screen_max: Option<(u32, u32)>,
    /// The remote monitor a windowed multi-monitor session shows (`None`: the primary).
    shown_monitor: Option<u32>,
    /// The monitor layout, when the session spans several monitors.
    pub plan: Option<multi::Plan>,
    /// Connection bar, while fullscreen.
    bar: Option<bar::Bar>,
    /// `--debug=stats`: the counters at the last `perf:` line.
    perf: overlay::PerfMark,
    /// Show the bar in fullscreen (`displayconnectionbar`).
    /// Keep the remote desktop the window's size (`dynamic resolution`, no smart sizing),
    /// where the connection can and no layout of monitors fixes the sizes.
    pub dynamic_resolution: bool,
    /// What the settings ask of that (`dynamic resolution`, no smart sizing), whatever
    /// the connection can do just now: a server may say only later, or take it back.
    pub resize_wanted: bool,
    /// The desktop's size as the command line or the file asks, in pixels, for a
    /// connection that says only later whether its desktop takes one: asked of it once
    /// it does (the window takes the size first). `None`: the desktop keeps its own.
    pub start_size: Option<(u32, u32)>,
    /// What the connection can do (everything until its module says: see
    /// [`App::set_capabilities`]).
    pub caps: remote::Capabilities,
    /// Pending dynamic-resolution request (see `resize.rs`).
    resize_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    /// What was asked of the server, and what it answered.
    resize_asked: resize::Asked,
    /// Follow monitor changes in a multi-monitor session (see `multi.rs`). Also: several
    /// monitors were asked for, whether or not a layout is in force (`plan`) yet.
    pub hotplug: Option<multi::Hotplug>,
    /// The remote desktop's own screens, as its server reports them (`Event::Screens`).
    remote_screens: Vec<Rect>,
    /// Said once: why several monitors show the remote desktop in one window.
    one_window_said: bool,
    /// A layout of our monitors asked of a connection that says only during the session
    /// whether it takes one: in force (`plan`) once the desktop has its size.
    layout_asked: Option<multi::Plan>,
    /// Pending: what to do with several monitors when the server says nothing of a
    /// layout (see `multi.rs`).
    layout_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    /// Pending re-layout after a monitor change.
    hotplug_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    pub bar_enabled: bool,
    /// The bar stays put instead of hiding (`pinconnectionbar`; the pin button toggles it).
    pub bar_pinned: bool,
    /// Signed-in user, shown on the bar as "user @ host".
    user: Option<String>,
    /// Remote computer name, shown on the bar.
    pub host: String,
    /// Where the user dragged the bar (logical x of its left edge); `None` keeps it
    /// centred. Kept for the session, across fullscreen toggles.
    bar_x: Option<i32>,
    /// Statistics overlay, while shown.
    overlay: Option<overlay::Overlay>,
    /// For overlays; `None` if the compositor lacks wl_subcompositor.
    subcompositor: Option<Arc<SubcompositorState>>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<ThemedPointer<PointerData>>,
    mods: Modifiers,
    /// Scancodes currently held down on the server, released if focus is lost.
    pressed: HashSet<u32>,
    /// evdev keys consumed by a local shortcut, whose release mustn't reach the server.
    swallowed: HashSet<u32>,
    /// Scancodes still down on the server after keyboard focus left: released by
    /// `release_timer` unless focus comes back to one of our surfaces with them held.
    held_on_leave: HashSet<u32>,
    release_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    /// Send the lock-key state with the next modifiers event (after keyboard enter).
    sync_locks: bool,
    /// The lock state the server was last told (num, caps, scroll), while we have
    /// keyboard focus.
    locks_sent: Option<(bool, bool, bool)>,
    /// Scroll Lock as the server has it: toggled by each Scroll Lock press sent. The
    /// Wayland keyboard doesn't report it (many keymaps have no Scroll Lock modifier).
    scroll_lock: bool,
    conn: Connection,
    /// The shape the server wants; applied whenever the pointer enters the window.
    cursor: CursorShape,
    /// Serial of the last pointer enter on our window; `None` while the pointer is elsewhere.
    pointer_serial: Option<u32>,
    /// The pointer's last position sent, in desktop pixels.
    pointer_at: (i32, i32),
    /// Mouse buttons sent down and not yet up (each with whether it went as a relative
    /// one). A compositor grab (its overview, a screenshot tool) can take the pointer
    /// mid-drag and keep the release: they are released when the pointer leaves.
    buttons_down: Vec<(MouseButton, bool)>,
    /// Surface (and viewport) for server cursor images, made on first use.
    cursor_surface: Option<(wl_surface::WlSurface, Option<WpViewport>)>,
    /// What the cursor surface shows, as set: the pointer serial, the image (`None`:
    /// hidden) and the scale ratio. The same again needs no new buffer.
    cursor_shown: Option<(u32, Option<Arc<CursorImage>>, u64)>,
    /// Keeps the shown cursor's shm buffer alive.
    cursor_buf: Option<Buffer>,
    clip: clip::Clip,
    /// Shortcut capture (`keyboardhook`).
    shortcuts: shortcuts::Shortcuts,
    /// Window icons from pixels (RemoteApp: the remote program's).
    toplevel_icons: icons::ToplevelIcons,
    /// Relative mouse mode (Ctrl+Alt+M).
    rel: relmouse::RelMouse,
    /// Sends events to our own loop (clipboard helper threads use it).
    pub tx: Option<Sender<Event>>,
    /// Serial of the latest key press, button press or enter; needed to set the selection.
    last_serial: u32,
    /// The GPU (one EGL context for every window), unless shm is used (--renderer=shm,
    /// or EGL failed). Last, so it is dropped after every window's target.
    pub gpu: Option<Gpu>,
    /// The GPU was lost while the graphics pipeline needed it: the session is ending.
    gpu_lost: bool,
    /// Graphics frames run but not yet on screen, to acknowledge after the next swap.
    pub(super) pending_acks: Vec<u32>,
    /// How long pictures take from arriving to the screen, for the sound to wait as long.
    picture: PictureDelay,
    /// The live test runner's panel (inert unless the runner started us).
    test: testpanel::TestPanel,
    /// The session isn't encrypted: the title and the bar say so.
    unencrypted: bool,
    /// The session only looks (its module said so): the bar's title says it, as the
    /// window's does from the start.
    pub view_only: bool,
    /// Auto-reconnect is trying again: (attempt, of at most), shown by [`notice`].
    reconnecting: Option<(u32, u32)>,
    notice: Option<notice::Notice>,
    /// From a broken connection until the new one draws: graphics frames run but the
    /// screen keeps the last picture (the server deletes and recreates every surface,
    /// which would show black meanwhile).
    hold_frames: bool,
    /// The time limit of the current hold ([`HOLD_MAX`]): a new hold replaces it.
    hold_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    /// A picture of the session has reached the screen (a graphics reset before that
    /// has nothing to hold).
    shown_once: bool,
    /// `--debug=frames`: graphics frames still to describe after the sign-in, a reset or a
    /// reconnect.
    frames_to_log: u32,
    /// Pixels the new connection has drawn since it came back (see [`drawn_area`]).
    held_area: u64,
    /// Live tests: break the connection once it is up (see [`crate::testdrop`]).
    pub test_drop: Option<crate::testdrop::Plan>,
    /// `--stats`: open the statistics overlay once the window exists.
    pub stats_at_start: bool,
    /// "signed in" was printed (once per session).
    signed_in_said: bool,
    /// Fallback for [`pending_acks`](Self::pending_acks) when no window draws.
    ack_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    /// The picture isn't on screen: the last frame acknowledged one at a time
    /// ([`HIDDEN_AFTER`]), None once a window or tab draws again.
    hidden_ack: Option<Instant>,
    /// The server was told the picture isn't on screen (Suppress Output).
    output_hidden: bool,
    /// `--debug=compare`: the two ways of decoding, taking turns.
    compare: Option<compare::Compare>,
    /// Checks again once a window or tab could have stopped drawing ([`HIDDEN_AFTER`]).
    shown_timer: Option<smithay_client_toolkit::reexports::calloop::RegistrationToken>,
    /// Shown in a tab of the rustytsc app (`--host-fd`) instead of a window of our own.
    hosted: Option<host::Hosted>,
}

/// Whether a window still has to draw `damage` that falls in its `view`: it waits for
/// a frame callback to draw again. Not once that callback is [`ACK_AFTER`] late since
/// the frame was drawn (`drawn_at`): a hidden or minimized window may never get it. A
/// window not waiting has drawn what it could.
fn owes_draw(frame_pending: bool, drawn_at: Option<Instant>, damage: &[Rect], view: Rect, now: Instant) -> bool {
    frame_pending && drawn_at.is_some_and(|t| now.saturating_duration_since(t) < ACK_AFTER) && crate::desktop::touches(damage, view)
}

/// A desktop size in device pixels kept in the protocol's range (even width).
pub fn even_size(px: (u32, u32)) -> (u32, u32) {
    resize::even(px)
}

/// The GPU, unless `--renderer=shm` asks for shm or EGL can't be set up (then say why
/// once).
fn gpu(conn: &Connection) -> Option<Gpu> {
    if crate::flags::shm() {
        return None;
    }
    match Gpu::new(conn) {
        Ok(g) => {
            eprintln!("rendering with EGL/GLES on {}", g.renderer_name());
            Some(g)
        }
        Err(e) => {
            eprintln!("EGL unavailable ({e}); using shm buffers");
            None
        }
    }
}

/// How a window's title and the bar mark a session that isn't encrypted.
pub(crate) const NOT_ENCRYPTED: &str = "Not encrypted";

/// And one that only looks: nothing typed or clicked in it goes anywhere.
pub(crate) const VIEW_ONLY: &str = "View only";

impl App {
    /// Bind the globals this client needs. Fails if the compositor lacks wl_compositor,
    /// xdg_wm_base or wl_shm; viewporter and fractional scale are optional.
    pub fn new(
        conn: &Connection,
        globals: &GlobalList,
        qh: &QueueHandle<Self>,
        loop_handle: LoopHandle<'static, App>,
        shared: Arc<Shared>,
    ) -> Result<Self, String> {
        let compositor = CompositorState::bind(globals, qh).map_err(|e| format!("wl_compositor: {e}"))?;
        let xdg_shell = XdgShell::bind(globals, qh).map_err(|e| format!("xdg_wm_base: {e}"))?;
        let shm = Shm::bind(globals, qh).map_err(|e| format!("wl_shm: {e}"))?;
        let pool = SlotPool::new(1 << 22, &shm).map_err(|e| format!("shm pool: {e}"))?;
        let subcompositor = SubcompositorState::bind(compositor.wl_compositor().clone(), globals, qh).ok().map(Arc::new);
        let compositor = Arc::new(compositor);
        Ok(Self {
            qh: qh.clone(),
            registry_state: RegistryState::new(globals),
            seat_state: SeatState::new(globals, qh),
            output_state: OutputState::new(globals, qh),
            compositor,
            xdg_shell,
            shm,
            viewporter: SimpleGlobal::bind(globals, qh).ok(),
            fractional: SimpleGlobal::bind(globals, qh).ok(),
            pool,
            loop_handle,
            shared,
            session: None,
            ended: None,
            title: "Remote Desktop".into(),
            start_fullscreen: false,
            win: None,
            overlay: None,
            extras: Vec::new(),
            rail: None,
            plan: None,
            screen_max: None,
            shown_monitor: None,
            bar: None,
            perf: Default::default(),
            dynamic_resolution: true,
            resize_wanted: true,
            start_size: None,
            caps: remote::Capabilities::ALL,
            resize_timer: None,
            resize_asked: Default::default(),
            hotplug: None,
            hotplug_timer: None,
            remote_screens: Vec::new(),
            one_window_said: false,
            layout_asked: None,
            layout_timer: None,
            bar_enabled: true,
            bar_pinned: true,
            host: String::new(),
            user: None,
            bar_x: None,
            subcompositor,
            keyboard: None,
            pointer: None,
            mods: Modifiers::default(),
            pressed: HashSet::new(),
            swallowed: HashSet::new(),
            held_on_leave: HashSet::new(),
            release_timer: None,
            sync_locks: false,
            locks_sent: None,
            scroll_lock: false,
            conn: conn.clone(),
            cursor: CursorShape::Default,
            pointer_serial: None,
            pointer_at: (0, 0),
            buttons_down: Vec::new(),
            cursor_surface: None,
            cursor_shown: None,
            cursor_buf: None,
            clip: clip::Clip::new(DataDeviceManagerState::bind(globals, qh).ok()),
            shortcuts: shortcuts::Shortcuts::new(globals, qh),
            toplevel_icons: icons::ToplevelIcons::new(globals, qh),
            rel: relmouse::RelMouse::new(globals, qh),
            tx: None,
            last_serial: 0,
            gpu: gpu(conn),
            gpu_lost: false,
            pending_acks: Vec::new(),
            picture: PictureDelay::default(),
            ack_timer: None,
            hidden_ack: None,
            output_hidden: false,
            compare: None,
            shown_timer: None,
            test: testpanel::TestPanel::default(),
            unencrypted: false,
            view_only: false,
            reconnecting: None,
            notice: None,
            hold_frames: false,
            hold_timer: None,
            shown_once: false,
            frames_to_log: 0,
            held_area: 0,
            test_drop: None,
            stats_at_start: false,
            signed_in_said: false,
            hosted: None,
        })
    }

    /// The output a fullscreen start goes on, and is sized from: the primary one (at
    /// 0,0, else the first), so the size and the place agree.
    fn start_output(&self) -> Option<crate::outputs::LocalOutput> {
        let list = self.outputs();
        let id = crate::outputs::primary(&list);
        list.into_iter().find(|o| o.info.id == id)
    }

    /// The start output's size in device pixels (after its transform).
    pub fn output_pixels(&self) -> Option<(u32, u32)> {
        let o = self.start_output()?;
        Some((o.info.pixel_width.max(0) as u32, o.info.pixel_height.max(0) as u32))
    }

    /// Start the live test panel if the runner asked for it (`--test-fd`).
    pub fn start_test_panel(&mut self, tx: &Sender<Event>) {
        self.test = testpanel::TestPanel::start(tx);
    }

    /// Show RemoteApp windows instead of the desktop. Needs the GPU (the windows are
    /// drawn from the graphics pipeline's surfaces).
    pub fn enable_remote_app(&mut self) -> Result<(), String> {
        if self.gpu.is_none() {
            return Err("RemoteApp needs the GPU renderer for now (not --renderer=shm)".into());
        }
        self.rail = Some(Default::default());
        Ok(())
    }

    /// Whether the live test runner started this session.
    pub fn under_test(&self) -> bool {
        self.test.active()
    }

    /// Live tests: break the connection once, [`test_drop`](Self::test_drop)'s delay
    /// after it first came up.
    fn schedule_test_drop(&mut self) {
        use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
        let Some(plan) = self.test_drop.take() else { return };
        let _ = self.loop_handle.insert_source(Timer::from_duration(plan.after), move |_, _, _: &mut App| {
            let n = crate::testdrop::cut(&plan);
            // One write: unbuffered stderr writes each piece of a formatted line, and
            // FreeRDP's errors about the cut land in between.
            let line = format!("{}\n", plan.how.done(n));
            eprint!("{line}");
            TimeoutAction::Drop
        });
    }

    /// The queue handle, for code outside Wayland callbacks.
    pub fn qh(&self) -> QueueHandle<Self> {
        self.qh.clone()
    }

    /// The local outputs with their monitor IDs (see [`crate::outputs`]).
    pub fn outputs(&self) -> Vec<crate::outputs::LocalOutput> {
        crate::outputs::local_outputs(&self.output_state)
    }

    /// Handle a message from the session threads.
    pub fn on_event(&mut self, ev: Event, qh: &QueueHandle<Self>) {
        match ev {
            Event::Connected(w, h) => {
                // Authenticated and connected. The live test runner waits for this line.
                if !self.signed_in_said {
                    self.signed_in_said = true;
                    eprintln!("signed in to the remote computer");
                }
                self.start_perf_log();
                self.start_compare();
                self.shared.desktop().reset(w, h);
                // RemoteApp shows the remote windows instead, as they come; their frames
                // are logged all session (windows come and go, change size). A desktop's
                // first ones are, as after every reset.
                if crate::flags::debug("frames") {
                    self.frames_to_log = if self.rail.is_some() { u32::MAX } else { self.frames_to_log.max(FRAMES_TO_LOG) };
                }
                // Windowed and coming back to the app (several monitors): the app's
                // window shows it from the start, not one of ours.
                if self.rail.is_none() && !self.shown_by_app() && (self.start_fullscreen || !self.host_want_attach()) {
                    self.create_window(qh);
                }
                // The first frames can be a one-colour placeholder too (red at logon):
                // nothing shows until the server has drawn the desktop (2 s at most).
                if self.rail.is_none() && self.gpu.is_some() && !self.shown_once {
                    self.hold_picture("first picture");
                }
                // Several monitors, and a server that may never say it takes a layout.
                self.fixed_layout_soon();
                // In a tab, the desktop follows the tab (its size may have come before
                // there was a session to ask).
                if let Some(size) = self.host_size() {
                    self.follow_size(resize::even(size));
                }
                self.schedule_test_drop();
                if std::mem::take(&mut self.stats_at_start) {
                    self.toggle_overlay();
                }
            }
            Event::Reconnecting(attempt, max) => {
                // Frames of the old connection are void: nothing of it is acknowledged.
                self.pending_acks.clear();
                self.hold_frames = true;
                self.reconnecting = Some((attempt, max));
                self.update_notice();
            }
            Event::Reconnected => {
                self.pending_acks.clear();
                self.resize_asked.reconnected();
                self.reconnecting = None;
                self.update_notice();
                self.hold_picture("reconnected");
            }
            Event::SignedIn(user) => {
                self.user = Some(crate::prompt::clean(&user, false));
                self.draw_bar();
            }
            Event::Capabilities(caps) => self.set_capabilities(caps),
            Event::Screens(screens) => self.remote_screens_seen(screens),
            Event::LayoutAnswer(taken) => self.layout_answered(taken),
            Event::Unencrypted => {
                // Before the window is made: its title has the mark from the start, and
                // first, where a title cut short still shows it.
                if !std::mem::replace(&mut self.unencrypted, true) {
                    self.title = crate::prompt::title(&format!("{NOT_ENCRYPTED} - {}", self.title));
                    self.host_send_marks();
                    // A connection made again may be the first that isn't encrypted: the
                    // window there already, and its bar, say so too.
                    self.update_title();
                    self.draw_bar();
                }
            }
            Event::Gfx(frame) => {
                self.gfx_frame(&frame, qh);
                // Only now: while a frame that draws a great deal runs, no other is
                // queued behind it, so this returns to the window's own events after it.
                self.shared.gfx_cover.fetch_sub(frame.cover(), Ordering::AcqRel);
            }
            Event::Paint => self.present(qh),
            Event::Clip(c) => self.clip_event(c),
            Event::Cursor(shape) => {
                self.cursor = shape;
                self.apply_cursor(qh);
                self.host_cursor();
            }
            Event::Ended(reason) => self.ended = Some(reason),
            Event::Test(m) => self.test_message(m),
            // What only one protocol has: its glue's.
            other => self.module_event(other, qh),
        }
    }

    /// Create the toplevel (fullscreen if asked) and its viewport. It maps on the first
    /// configure, when the first buffer is attached.
    fn create_window(&mut self, qh: &QueueHandle<Self>) {
        if self.win.is_some() {
            return;
        }
        // In multi-monitor fullscreen the main window goes on the primary monitor;
        // otherwise on the output the desktop was sized from.
        let on = match &self.plan {
            Some(p) => p.output(p.primary).cloned(),
            None => self.start_output().map(|o| o.wl),
        };
        let mut win = self.new_win(qh, self.start_fullscreen.then_some(on.as_ref()));
        if self.start_fullscreen {
            win.view = self.plan.as_ref().and_then(|p| p.rect(p.primary));
        }
        self.win = Some(win);
    }

    /// A new toplevel with its viewport and fractional scale, fullscreen on the given
    /// output (`Some(None)`: wherever the compositor likes) or windowed (`None`).
    /// Committed; it maps on its first configure, when the first buffer is attached.
    fn new_win(&self, qh: &QueueHandle<Self>, fullscreen: Option<Option<&wl_output::WlOutput>>) -> Win {
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.as_ref().and_then(|v| v.get().ok()).map(|v| v.get_viewport(&surface, qh, ()));
        let fractional = self
            .fractional
            .as_ref()
            .and_then(|f| f.get().ok())
            .map(|f| f.get_fractional_scale(&surface, qh, surface.clone()));
        let window = self.xdg_shell.create_window(surface, WindowDecorations::RequestServer, qh);
        window.set_title(self.title.clone());
        window.set_app_id(caps::app_id());
        if let Some(output) = fullscreen {
            window.set_fullscreen(output);
        }
        window.commit();
        Win {
            gl: None,
            title: self.title.clone(),
            frame: None,
            frame_failed: false,
            frame_maximized: false,
            window,
            viewport,
            fractional,
            scale: 1.0,
            suggested: None,
            chosen: None,
            natural: None,
            floating: true,
            size: (0, 0),
            configured: false,
            fullscreen: fullscreen.is_some(),
            activated: false,
            frame_pending: false,
            drawn_at: None,
            bufs: Vec::new(),
            buf_size: (0, 0),
            commit_damage: Vec::new(),
            retry_pending: false,
            presented: 0,
            view: None,
            damage: Vec::new(),
        }
    }

    /// Recompute the surface size: the compositor's suggestion if it made one, else the
    /// desktop at 1:1 physical pixels. Without a viewport the surface can only be the
    /// buffer size. Doesn't commit.
    fn apply_size(&mut self) {
        let (dw, dh) = {
            let d = self.shared.desktop();
            (d.width, d.height)
        };
        // Only a window the compositor doesn't size is limited (fullscreen ones get a size).
        let max = self.screen_max;
        for win in self.win.iter_mut().chain(self.extras.iter_mut()) {
            size_win(win, dw, dh, max);
        }
    }

    /// The main window's size or scale changed without a configure: its frame and geometry
    /// follow with its next commit. (Before its first configure, that places them.)
    pub(super) fn place_configured(&mut self) {
        if self.win.as_ref().is_some_and(|w| w.configured) {
            self.frame_place();
        }
    }

    /// Copy what changed into a free shm buffer and commit it. Paced by frame callbacks:
    /// while one is outstanding this only records damage, and the callback draws again.
    /// If every buffer is still held by the compositor, a short timer retries.
    fn present(&mut self, qh: &QueueHandle<Self>) {
        self.shared.paint_queued.store(false, Ordering::Release);
        if let Some(t) = self.shared.times.paint_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            self.shared.times.to_draw.add(t.elapsed());
        }
        // Every window needs the new damage; each draws it when its frame is due.
        let (fresh, size) = {
            let mut d = self.shared.desktop();
            (d.take_damage(), (d.width, d.height))
        };
        for win in self.win.iter_mut().chain(self.extras.iter_mut()) {
            for r in &fresh {
                add_damage(&mut win.damage, *r);
            }
        }
        // The GPU copy of the desktop is shared by every window: update it once.
        if let Some(g) = self.gpu.as_mut() {
            let desk = self.shared.desktop();
            let started = Instant::now();
            let uploaded = g.upload(&desk, &fresh);
            self.shared.times.upload.add(started.elapsed());
            if let Err(e) = uploaded {
                drop(desk);
                self.lose_gpu(&e);
            }
        }
        if self.hosted.is_some() {
            self.host_damage(&fresh);
            self.host_present();
        }
        let shown = self.win.as_ref().map_or(0, |w| w.presented);
        self.present_main(qh);
        let swapped = self.win.as_ref().map_or(0, |w| w.presented) != shown;
        if swapped {
            self.picture.committed();
        }
        for i in 0..self.extras.len() {
            self.present_extra(i, qh);
        }
        self.ack_drawn();
        self.check_shown();
        // A classic (not graphics pipeline) desktop changes size with its frames.
        if size.0 > 0 && size.1 > 0 {
            let before = self.win.as_ref().map(|w| w.size);
            self.desktop_size_seen(size);
            // The window took the desktop's new size: this picture, drawn already, shows
            // at it from now on.
            if let Some(win) = self.win.as_ref().filter(|w| w.configured && Some(w.size) != before) {
                win.window.commit();
            }
        }
    }

    /// Tell the server when the picture stops or starts again reaching the screen
    /// ([`HIDDEN_AFTER`]): with Suppress Output, it stops sending display updates (or the
    /// slow acknowledgements slow it down, if it doesn't support that or the setting is
    /// off). Keeps a timer going while a window or tab waits to draw, to notice the
    /// wait outlasting [`HIDDEN_AFTER`].
    pub(super) fn check_shown(&mut self) {
        let now = Instant::now();
        let hidden = self.not_shown(now);
        if hidden != self.output_hidden {
            self.output_hidden = hidden;
            if hidden {
                self.compare_hidden();
            }
            if crate::flags::debug("frames") {
                eprintln!("frames: {}", if hidden { "not on screen: display updates suppressed" } else { "on screen: display updates allowed" });
            }
            if let Some(s) = &self.session {
                s.show_output(!hidden);
            }
        }
        if hidden || self.shown_timer.is_some() || !self.waiting_to_draw() {
            return;
        }
        self.shown_timer = self
            .loop_handle
            .insert_source(Timer::from_duration(HIDDEN_AFTER), |_, _, app: &mut App| {
                app.shown_timer = None;
                app.check_shown();
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Whether a window waits for a frame callback, or a tab for the app to draw what
    /// it was sent: either may turn out not to be on screen.
    fn waiting_to_draw(&self) -> bool {
        if let Some(h) = self.hosted.as_ref().filter(|h| !h.detached()) {
            return h.waiting();
        }
        self.win.iter().chain(self.extras.iter()).any(|w| w.frame_pending)
    }

    /// Acknowledge the frames run once every window has drawn what they changed of its
    /// part of the desktop (or can't draw it: see [`owes_draw`]).
    pub(super) fn ack_drawn(&mut self) {
        if self.win.is_none() || self.pending_acks.is_empty() {
            return;
        }
        let full = {
            let d = self.shared.desktop();
            Rect { x: 0, y: 0, width: d.width as i32, height: d.height as i32 }
        };
        let now = Instant::now();
        let owed = self.win.iter().chain(self.extras.iter()).any(|w| owes_draw(w.frame_pending, w.drawn_at, &w.damage, w.view.unwrap_or(full), now));
        // Not on screen: the timer acknowledges them one at a time (see HIDDEN_AFTER).
        if !owed && !self.not_shown(now) {
            self.flush_acks();
        }
    }

    /// Whether the picture has stopped reaching the screen ([`HIDDEN_AFTER`]): every
    /// window of ours has stopped drawing, or the app holds every buffer of the tab.
    /// RemoteApp windows, and a session with no window yet, are taken as shown.
    fn not_shown(&self, now: Instant) -> bool {
        if self.rail.is_some() {
            return false;
        }
        if let Some(h) = self.hosted.as_ref().filter(|h| !h.detached()) {
            return h.stalled(now, HIDDEN_AFTER);
        }
        let mut wins = self.win.iter().chain(self.extras.iter()).peekable();
        wins.peek().is_some() && wins.all(|w| stopped_drawing(w.frame_pending, w.drawn_at, now))
    }

    /// The fallback timer for frames no window drew: acknowledge them all, or while the
    /// picture isn't on screen one at a time ([`HIDDEN_AFTER`]), coming back for the
    /// rest.
    fn ack_late(&mut self) {
        self.ack_timer = None;
        let now = Instant::now();
        if self.pending_acks.is_empty() {
            return;
        }
        if !self.not_shown(now) {
            self.flush_acks();
            return;
        }
        let wait = next_hidden_ack(self.hidden_ack, now);
        if wait.is_zero() {
            if self.hidden_ack.is_none() && crate::flags::debug("frames") {
                eprintln!("frames: not on screen: acknowledging one every {} ms", ACK_HIDDEN_EVERY.as_millis());
            }
            self.hidden_ack = Some(now);
            let n = hidden_acks(self.pending_acks.len());
            if let Some(s) = &self.session {
                for id in self.pending_acks.drain(..n) {
                    s.ack_frame(id);
                }
            } else {
                self.pending_acks.clear();
            }
        }
        self.arm_ack_timer();
    }

    /// Start the fallback timer for the frames not yet acknowledged, if it isn't going:
    /// [`ACK_AFTER`], or while the picture isn't on screen until the next frame's turn.
    fn arm_ack_timer(&mut self) {
        if self.pending_acks.is_empty() || self.ack_timer.is_some() {
            return;
        }
        let now = Instant::now();
        let wait = if self.not_shown(now) { next_hidden_ack(self.hidden_ack, now) } else { ACK_AFTER };
        self.ack_timer = self
            .loop_handle
            .insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
                app.ack_late();
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Keep the last picture on screen while the server redraws everything (after a
    /// reconnect, or a graphics reset when the desktop size changes, which deletes and
    /// recreates every surface): until about the whole desktop is drawn again, or for
    /// [`HOLD_MAX`] at most.
    fn hold_picture(&mut self, why: &str) {
        self.hold_frames = true;
        self.held_area = 0;
        if crate::flags::debug("frames") {
            self.frames_to_log = FRAMES_TO_LOG;
            eprintln!("frames: holding the picture ({why})");
        }
        // Only this hold's limit counts: an earlier one's would release it early.
        if let Some(t) = self.hold_timer.take() {
            self.loop_handle.remove(t);
        }
        self.hold_timer = self.loop_handle.insert_source(Timer::from_duration(HOLD_MAX), |_, _, app: &mut App| {
            app.hold_timer = None;
            if app.hold_frames && app.reconnecting.is_none() {
                app.hold_frames = false;
                if crate::flags::debug("frames") {
                    eprintln!("frames: hold released after {} ms (time limit)", HOLD_MAX.as_millis());
                }
                let qh = app.qh();
                app.present(&qh);
            }
            TimeoutAction::Drop
        }).ok();
    }

    /// One frame of the graphics pipeline: run it on the GPU, then redraw what changed
    /// in every window.
    fn gfx_frame(&mut self, frame: &remote::GfxFrame, qh: &QueueHandle<Self>) {
        for op in &frame.ops {
            if let remote::GfxOp::Reset { width, height } = op {
                self.shared.desktop().set_size(*width, *height);
                self.desktop_size_seen((*width, *height));
                // A resize (fullscreen and back, a dynamic resolution change) resets
                // the pipeline: the desktop would show black until it is redrawn.
                if self.shown_once && !self.hold_frames {
                    self.hold_picture(&format!("graphics reset to {width}x{height}"));
                }
            }
        }
        if self.frames_to_log > 0 {
            self.frames_to_log -= 1;
            let line = format!("{:9.3} frames: {}{}\n", crate::flags::elapsed(), describe_frame(frame), if self.hold_frames { " (held)" } else { "" });
            eprint!("{line}");
        }
        self.shared.gfx_queued.fetch_sub(1, Ordering::AcqRel);
        self.shared.gfx_bytes.fetch_sub(frame.bytes(), Ordering::AcqRel);
        if let Some(id) = frame.frame_id {
            self.pending_acks.push(id);
        }
        let Some(g) = self.gpu.as_mut() else {
            // Without the GPU: a plain desktop's steps are drawn on the shared desktop's
            // pixels (`desktop.rs`), and shown as any picture is then.
            let drawn = self.shared.desktop().draw(frame);
            match drawn {
                Ok(()) => {
                    self.picture.drawn(frame.started);
                    self.frame_drawn(frame, qh);
                    self.arm_ack_timer();
                }
                Err(_) => {
                    self.flush_acks();
                    // A channel set up for the GPU before it was lost: nothing can show it.
                    if self.shared.desktop().gpu_only() {
                        self.end_without_gpu("graphics pipeline frames without the GPU");
                    }
                }
            }
            return;
        };
        match g.run_gfx(frame) {
            Ok(_) if self.rail.is_some() => self.rail_frame_drawn(qh),
            Ok(damage) => {
                self.picture.drawn(frame.started);
                for win in self.win.iter_mut().chain(self.extras.iter_mut()) {
                    for r in &damage {
                        add_damage(&mut win.damage, *r);
                    }
                }
                self.host_damage(&damage);
                self.frame_drawn(frame, qh);
            }
            Err(e) => self.lose_gpu(&format!("graphics pipeline: {e}")),
        }
        // Normally the frame is acknowledged once every window has drawn it; a hidden or
        // minimized window may not draw, so don't let the server wait longer than this
        // (or, the picture not on screen, have it slow down: see HIDDEN_AFTER).
        self.arm_ack_timer();
    }

    /// A frame's steps are drawn: show the picture, unless the last one is held until
    /// about the whole desktop is drawn again (see [`hold_picture`](Self::hold_picture)).
    fn frame_drawn(&mut self, frame: &remote::GfxFrame, qh: &QueueHandle<Self>) {
        if self.hold_frames && self.reconnecting.is_none() {
            // Released once the new connection has drawn about the whole desktop,
            // not on its first small fill, which flashed.
            let desk = {
                let d = self.shared.desktop();
                u64::from(d.width) * u64::from(d.height)
            };
            self.held_area += drawn_area(frame, desk);
            // (A frame that says it is the whole desktop is, a plain colour or not.)
            if frame.whole {
                self.hold_frames = false;
                if self.frames_to_log > 0 {
                    eprintln!("frames: hold released, the whole desktop drawn anew");
                }
            } else if self.held_area * 10 >= desk * 9 {
                self.hold_frames = false;
                if self.frames_to_log > 0 {
                    eprintln!("frames: hold released, {} of {desk} pixels drawn", self.held_area);
                }
            }
        }
        if !self.hold_frames {
            self.shown_once = true;
            self.present(qh);
        }
    }

    /// Acknowledge the frames shown since the last call (they are on screen now).
    fn flush_acks(&mut self) {
        if let Some(t) = self.ack_timer.take() {
            self.loop_handle.remove(t);
        }
        if self.hidden_ack.take().is_some() && crate::flags::debug("frames") {
            eprintln!("frames: on screen again: {} frame(s) acknowledged at once", self.pending_acks.len());
        }
        if let Some(s) = &self.session {
            for id in self.pending_acks.drain(..) {
                s.ack_frame(id);
            }
        } else {
            self.pending_acks.clear();
        }
    }

    /// The GPU failed: say why, drop every window's target and then the context, and
    /// draw with shm from now on (everything again). Once the graphics pipeline has the
    /// desktop there are no CPU pixels to fall back to, so the session ends instead.
    fn lose_gpu(&mut self, why: &str) {
        if self.gpu.as_ref().is_some_and(|g| g.pipeline_active()) || self.shared.desktop().gpu_only() {
            self.end_without_gpu(why);
            return;
        }
        eprintln!("{why}; switching to shm buffers");
        // A graphics channel that opens from now on draws on the CPU.
        self.shared.gpu_pipeline.store(false, Ordering::Release);
        let d = self.shared.desktop();
        let full = Rect { x: 0, y: 0, width: d.width as i32, height: d.height as i32 };
        drop(d);
        for win in self.win.iter_mut().chain(self.extras.iter_mut()) {
            win.gl = None;
            win.damage = vec![full];
        }
        self.gpu = None;
    }

    /// End the session (once) because the graphics pipeline needs the GPU: drop every
    /// window's target, the context, and the damage nothing can draw any more.
    fn end_without_gpu(&mut self, why: &str) {
        if !self.gpu_lost {
            self.gpu_lost = true;
            eprintln!("{why}; the session can't go on without the GPU");
            if let Some(s) = &self.session {
                s.disconnect();
            }
        }
        for win in self.win.iter_mut().chain(self.extras.iter_mut()) {
            win.gl = None;
            win.damage.clear();
            win.commit_damage.clear();
            for b in &mut win.bufs {
                b.pending.clear();
            }
        }
        self.gpu = None;
    }

    /// Draw the main window: its damage, scaled from its view to its size.
    fn present_main(&mut self, qh: &QueueHandle<Self>) {
        let Self { win, pool, shared, gpu, loop_handle, compositor, .. } = self;
        let Some(win) = win.as_mut() else { return };
        if !win.configured || win.frame_pending {
            return;
        }
        // The size only: the GPU draws without the desktop's lock (`present` uploaded
        // its pixels under their own), so the session thread isn't kept waiting.
        let (w, h) = {
            let d = shared.desktop();
            (d.width, d.height)
        };
        if w == 0 || h == 0 {
            return;
        }
        let full = Rect { x: 0, y: 0, width: w as i32, height: h as i32 };
        let mut damage = std::mem::take(&mut win.damage);
        if win.buf_size != (w, h) {
            win.bufs.clear();
            win.buf_size = (w, h);
            damage = vec![full];
        }

        // GPU path: upload the damage and swap (which commits). Falls back to shm for
        // good if EGL can't be set up or a swap fails.
        let mut gpu_failed = None;
        if let Some(g) = gpu.as_mut() {
            // Drawn at the window's device-pixel size, so the GPU does any scaling (the
            // viewport then maps it 1:1, or by the fractional scale). Without a viewport
            // the surface can only be the desktop's size.
            let out = match win.viewport {
                Some(_) if win.size.0 > 0 && win.size.1 > 0 => (
                    ((win.size.0 as f64 * win.scale).round() as u32).max(1),
                    ((win.size.1 as f64 * win.scale).round() as u32).max(1),
                ),
                _ => (w, h),
            };
            if win.gl.is_none() {
                match g.target(win.window.wl_surface(), out.0, out.1) {
                    Ok(t) => win.gl = Some(t),
                    Err(e) => gpu_failed = Some(e),
                }
            }
            if let Some(t) = win.gl.as_mut() {
                // A new window size needs a new frame even if the desktop didn't change;
                // changes outside the part it shows (another monitor's) need none.
                if !crate::desktop::touches(&damage, win.view.unwrap_or(full)) && t.output_size() == out {
                    return;
                }
                let surface = win.window.wl_surface();
                // The desktop is drawn opaque over the whole surface.
                mark_opaque(compositor, surface, t, Some(win.size));
                surface.frame(qh, surface.clone());
                let started = Instant::now();
                let src = win.view.unwrap_or(full);
                // Only that part of the window goes to the compositor again.
                t.set_damage(&damage);
                let drawn = if parity_only((src.width as u32, src.height as u32), out) {
                    g.draw_unscaled(t, src, out)
                } else {
                    g.draw(t, src, out)
                };
                shared.times.swap.add(started.elapsed());
                match drawn {
                    Ok(()) => {
                        win.frame_pending = true;
                        win.drawn_at = Some(Instant::now());
                        win.presented += 1;
                        return;
                    }
                    Err(e) => gpu_failed = Some(e),
                }
            }
        }
        if let Some(e) = gpu_failed {
            self.lose_gpu(&e);
            self.present_main(qh);
            return;
        }
        // The shm copy reads the desktop: the lock again. Resized meanwhile, it isn't
        // the size the buffers were checked for; the next paint sees the new one.
        let desk = shared.desktop();
        if (desk.width, desk.height) != (w, h) {
            return;
        }
        // Without the GPU, a desktop the graphics pipeline has can't be shown.
        if !desk.has_pixels() {
            return;
        }
        for b in &mut win.bufs {
            for r in &damage {
                add_damage(&mut b.pending, *r);
            }
        }
        for r in &damage {
            add_damage(&mut win.commit_damage, *r);
        }
        if win.commit_damage.is_empty() {
            return;
        }
        let idx = match win.bufs.iter().position(|b| b.buffer.canvas(pool).is_some()) {
            Some(i) => i,
            None if win.bufs.len() < MAX_BUFFERS => {
                match pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888) {
                    Ok((buffer, _)) => win.bufs.push(Buf { buffer, pending: vec![full] }),
                    Err(e) => {
                        eprintln!("shm buffer: {e}");
                        return;
                    }
                }
                win.bufs.len() - 1
            }
            None => {
                // The compositor holds every buffer. The damage is recorded, so try
                // again shortly instead of waiting for the next paint, which may not come.
                if !win.retry_pending {
                    win.retry_pending = true;
                    let timer = Timer::from_duration(Duration::from_millis(4));
                    let _ = loop_handle.insert_source(timer, |_, _, app: &mut App| {
                        if let Some(w) = app.win.as_mut() {
                            w.retry_pending = false;
                        }
                        let qh = app.qh();
                        app.present(&qh);
                        TimeoutAction::Drop
                    });
                }
                return;
            }
        };
        let b = &mut win.bufs[idx];
        let Some(canvas) = b.buffer.canvas(pool) else { return };
        for r in b.pending.drain(..) {
            desk.copy_to(canvas, w as usize * 4, r);
        }
        drop(desk);
        let surface = win.window.wl_surface();
        for r in win.commit_damage.drain(..) {
            surface.damage_buffer(r.x, r.y, r.width, r.height);
        }
        surface.frame(qh, surface.clone());
        if let Err(e) = b.buffer.attach_to(surface) {
            eprintln!("attach: {e}");
            return;
        }
        win.window.commit();
        win.frame_pending = true;
        win.drawn_at = Some(Instant::now());
        win.presented += 1;
    }

    /// Show the server's current pointer shape, if the pointer is over our window. Images
    /// are drawn at the desktop's scale (a 32 px remote cursor covers 32 desktop pixels),
    /// via the cursor surface's viewport; without one they show at buffer size.
    fn apply_cursor(&mut self, qh: &QueueHandle<Self>) {
        let (Some(serial), Some(p)) = (self.pointer_serial, &self.pointer) else { return };
        if let Some(icon) = self.rail_edge_cursor() {
            let _ = p.set_cursor(&self.conn, icon);
            self.cursor_shown = None;
            return;
        }
        // Relative mouse mode hides the local cursor while the pointer is locked.
        let shape = if self.rel.locked { CursorShape::Hidden } else { self.cursor.clone() };
        let img = match &shape {
            CursorShape::Default => {
                let _ = p.set_cursor(&self.conn, CursorIcon::Default);
                self.cursor_shown = None;
                return;
            }
            // A single transparent pixel, on every compositor: WSLg ignores "no cursor"
            // (the last one stays) and shows a bigger transparent one as a black square.
            CursorShape::Hidden => Arc::new(CursorImage {
                width: 1,
                height: 1,
                hotspot_x: 0,
                hotspot_y: 0,
                argb: vec![0; 4],
            }),
            CursorShape::Image(img) => img.clone(),
        };
        // Logical pixels per desktop pixel, in the window under the pointer: in full screen
        // on several monitors each shows its own monitor's area. RemoteApp: Windows draws
        // the cursor at the remote scale, as its windows (see `Rail::scale`).
        let under = self.rel.focus.as_ref().and_then(|f| self.win.iter().chain(self.extras.iter()).find(|w| w.window.wl_surface() == f));
        let ratio = match (self.rail_scale(), under.or(self.win.as_ref())) {
            (Some(s), _) => 1.0 / s,
            (None, Some(w)) => {
                let d = self.shared.desktop();
                let shown = w.view.map_or(d.width, |v| v.width.max(0) as u32);
                logical_per_pixel(w.size.0, shown)
            }
            (None, None) => 1.0,
        };
        // WSLg sends Windows the cursor buffer's own size times the screen's scale (the
        // viewport doesn't count), and the hotspot as given: a RemoteApp cursor drawn at
        // 200 % goes in halved, with its hotspot in screen pixels: the full-size image's
        // hotspot, not the halved one's doubled again (which loses its odd pixel).
        let shown = (serial, matches!(shape, CursorShape::Image(_)).then(|| img.clone()), ratio.to_bits());
        let same = |a: &(u32, Option<Arc<CursorImage>>, u64)| {
            a.0 == shown.0 && a.2 == shown.2 && match (&a.1, &shown.1) {
                (Some(x), Some(y)) => Arc::ptr_eq(x, y),
                (None, None) => true,
                _ => false,
            }
        };
        if self.cursor_shown.as_ref().is_some_and(same) {
            return;
        }
        let hotspot = (img.hotspot_x, img.hotspot_y);
        let (img, ratio) = match (self.rail_scale(), caps::is_wslg()) {
            (Some(s), true) if s.round() >= 2.0 => (Arc::new(img.shrunk(s.round() as u32)), 1.0),
            _ => (img, ratio),
        };
        let (w, h) = (img.width as i32, img.height as i32);
        let buffer = match self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) {
            // The pool rounds slots up (to 64 bytes), so the canvas can be longer than
            // the image; fill only the front.
            Ok((buffer, canvas)) if canvas.len() >= img.argb.len() => {
                canvas[..img.argb.len()].copy_from_slice(&img.argb);
                buffer
            }
            Ok(_) => return,
            Err(e) => {
                eprintln!("cursor buffer: {e}");
                return;
            }
        };
        let (surface, viewport) = self.cursor_surface.get_or_insert_with(|| {
            let s = self.compositor.create_surface(qh);
            let vp = self.viewporter.as_ref().and_then(|v| v.get().ok()).map(|v| v.get_viewport(&s, qh, ()));
            (s, vp)
        });
        let scale = if viewport.is_some() { ratio } else { 1.0 };
        let px = |v: u32| ((v as f64 * scale).round() as i32).max(1);
        if let Some(vp) = viewport {
            vp.set_destination(px(img.width), px(img.height));
        }
        if buffer.attach_to(surface).is_err() {
            return;
        }
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        let hx = (hotspot.0 as f64 * scale).round() as i32;
        let hy = (hotspot.1 as f64 * scale).round() as i32;
        p.pointer().set_cursor(serial, Some(surface), hx, hy);
        self.cursor_buf = Some(buffer);
        self.cursor_shown = Some(shown);
    }

    /// Surface-local logical coordinates to framebuffer pixels (the surface may be
    /// scaled), clamped to the desktop.
    fn to_desktop(&self, surface: &wl_surface::WlSurface, (x, y): (f64, f64)) -> (i32, i32) {
        if let Some(p) = self.rail_point(surface, (x, y)) {
            return p;
        }
        let d = self.shared.desktop();
        let (dw, dh) = (d.width as f64, d.height as f64);
        let win = self.win.iter().chain(self.extras.iter()).find(|w| w.window.wl_surface() == surface);
        let Some(win) = win.or(self.win.as_ref()) else { return (0, 0) };
        // The window shows its view (all of the desktop, or one monitor's area) scaled to
        // its size.
        let v = win.view.unwrap_or(Rect { x: 0, y: 0, width: dw as i32, height: dh as i32 });
        let (mut sw, mut sh) = (win.size.0.max(1) as f64, win.size.1.max(1) as f64);
        // Only a parity pixel wider: drawn 1:1 (on the GPU path), so mapped 1:1.
        if self.gpu.is_some() && win.gl.is_some() && parity_only((v.width as u32, v.height as u32), device_size(win)) {
            (sw, sh) = (v.width as f64 / win.scale, v.height as f64 / win.scale);
        }
        let cx = (v.x as f64 + x * v.width as f64 / sw).floor().clamp(0.0, (dw - 1.0).max(0.0));
        let cy = (v.y as f64 + y * v.height as f64 / sh).floor().clamp(0.0, (dh - 1.0).max(0.0));
        (cx as i32, cy as i32)
    }

    /// `--debug window`: which window the pointer entered, and how its position maps.
    fn trace_enter(&self, surface: &wl_surface::WlSurface, at: (f64, f64), to: (i32, i32)) {
        let d = self.shared.desktop();
        let (dw, dh) = (d.width, d.height);
        drop(d);
        let found = self.win.iter().map(|w| ("main", w)).chain(self.extras.iter().map(|w| ("monitor", w))).find(|(_, w)| w.window.wl_surface() == surface);
        match found {
            Some((which, w)) => eprintln!(
                "pointer: into the {which} window ({}x{} logical, scale {:.2}, fullscreen {}) showing {:?} of {dw}x{dh}: {:.0},{:.0} to {},{}",
                w.size.0, w.size.1, w.scale, w.fullscreen, w.view, at.0, at.1, to.0, to.1
            ),
            None => eprintln!("pointer: into a surface not ours at {:.0},{:.0}", at.0, at.1),
        }
    }

    /// Queue input for the session (dropped if it has ended).
    fn send(&self, ev: InputEvent) {
        if let Some(s) = &self.session {
            s.send(ev);
        }
    }

    /// One key press, release or repeat (evdev code). Ctrl+Alt+Enter toggles fullscreen
    /// locally, as in mstsc. Pause without Ctrl uses FreeRDP's pause sequence. A key with no
    /// scancode that still produced `text` (keyboard-specific symbol keys) is sent as Unicode.
    ///
    /// Keys go to the server as physical positions, so the remote session's own keyboard
    /// layout and IME turn them into characters; the local layout and any local IME
    /// (this client doesn't use text-input) play no part. `keysym` goes with each: what
    /// the key types in the local layout as it is now (its level, its group; a dead key
    /// as the dead key it is, uncomposed), or 0 where nobody knows. A protocol that names
    /// keys by what they type goes by that, and the server makes characters of dead keys.
    fn key(&mut self, evdev: u32, keysym: u32, text: Option<&str>, down: bool, repeat: bool) {
        if down && !repeat && evdev == KEY_ENTER && self.mods.ctrl && self.mods.alt {
            self.swallowed.insert(evdev);
            self.toggle_fullscreen();
            return;
        }
        if down && !repeat && evdev == KEY_M && self.mods.ctrl && self.mods.alt {
            self.swallowed.insert(evdev);
            let qh = self.qh();
            self.toggle_relative_mouse(&qh);
            return;
        }
        // Ctrl+Alt+Shift: Ctrl+Alt+F1 to F12 switch virtual terminals on a Linux desktop.
        if down && !repeat && evdev == KEY_F12 && self.mods.ctrl && self.mods.alt && self.mods.shift {
            self.swallowed.insert(evdev);
            self.toggle_overlay();
            self.draw_bar(); // its statistics button shows whether the overlay is open
            return;
        }
        if down && !repeat && evdev == KEY_F11 && self.mods.ctrl && self.mods.alt && self.mods.shift && self.test.active() {
            self.swallowed.insert(evdev);
            self.cycle_test_panel();
            return;
        }
        if down && self.mods.ctrl && self.mods.alt && (evdev == KEY_PAGEUP || evdev == KEY_PAGEDOWN) && self.plan.is_some() {
            // Windowed multi-monitor: step through the remote monitors.
            self.swallowed.insert(evdev);
            let step = if evdev == KEY_PAGEDOWN { 1 } else { -1 };
            if !self.host_switch_monitor(step) {
                let qh = self.qh();
                self.switch_monitor(step, &qh);
            }
            return;
        }
        if self.swallowed.contains(&evdev) {
            if !down {
                self.swallowed.remove(&evdev);
            }
            return;
        }
        let Some(sc) = keymap::scancode(evdev) else {
            if let (true, Some(t)) = (down, text) {
                for code in t.encode_utf16() {
                    self.send(InputEvent::Unicode { code, down: true });
                    self.send(InputEvent::Unicode { code, down: false });
                }
            }
            return;
        };
        if keymap::is_pause(sc) && !keymap::pause_as_key(down, self.mods.ctrl, self.pressed.contains(&sc)) {
            if down && !repeat {
                self.send(InputEvent::Pause);
            }
            return;
        }
        if down {
            self.pressed.insert(sc);
        } else {
            self.pressed.remove(&sc);
        }
        self.send(InputEvent::Key { scancode: sc, down, repeat, keysym });
        // The press toggled the server's Scroll Lock. Telling the session loop too keeps
        // it on when the server asks for the lock state again (reconnect, reactivation).
        // One count serves the tab and our window; the tab's other lock keys are the
        // app's, so its press is told with those.
        if down && !repeat && sc == keymap::SCROLL_LOCK {
            if self.shown_by_app() {
                self.host_scroll_lock_pressed();
            } else {
                self.scroll_lock = !self.scroll_lock;
                self.send_locks(false);
            }
        }
    }

    /// Send the lock state when keyboard focus came in (`enter`), or when it differs
    /// from what the server was told (see [`lock_sync`]).
    fn send_locks(&mut self, enter: bool) {
        let locks = (self.mods.num_lock, self.mods.caps_lock, self.scroll_lock);
        let events = lock_sync(enter, locks, self.locks_sent, &self.pressed);
        if !events.is_empty() {
            self.locks_sent = Some(locks);
        }
        for ev in events {
            self.send(ev);
        }
    }

    /// Ctrl+Alt+Del: left Ctrl, left Alt, Delete (evdev), pressed then released.
    fn send_ctrl_alt_del(&mut self) {
        // Each with its name, where the server goes by names: Control_L, Alt_L, Delete.
        let keys = [(29u32, 0xffe3), (56, 0xffe9), (111, 0xffff)];
        for (k, keysym) in keys {
            self.key(k, keysym, None, true, false);
        }
        for (k, _) in keys.iter().rev() {
            self.key(*k, 0, None, false, false);
        }
    }

    /// Switch between fullscreen and windowed.
    fn toggle_fullscreen(&mut self) {
        if let Some(win) = &self.win {
            if win.fullscreen {
                self.leave_fullscreen();
            } else {
                // In multi-monitor mode, fullscreen starts on the primary monitor.
                let on = self.plan.as_ref().and_then(|p| p.output(p.primary));
                win.window.set_fullscreen(on);
            }
        }
    }

    /// Leave fullscreen by replacing the window with a new windowed one. Wayland clients
    /// can't position windows, and a window that just leaves fullscreen keeps the
    /// fullscreen spot (on WSLg its title bar ends up off-screen), while a new window is
    /// placed by the compositor's own rules (centred on GNOME and sway, for example).
    /// Everything hanging off the old window goes with it: the overlay, the bar, the
    /// extra monitor windows; the new one gets its own on its first configure.
    pub(super) fn leave_fullscreen(&mut self) {
        if !self.win.as_ref().is_some_and(|w| w.fullscreen) {
            return;
        }
        // Full screen for the app: back into its window (it sends Attach).
        if self.host_want_attach() {
            return;
        }
        if self.overlay.is_some() {
            self.toggle_overlay();
        }
        if let Some(win) = self.win.as_mut() {
            win.fullscreen = false;
        }
        self.update_bar(); // not fullscreen: removes the bar
        self.extras.clear();
        self.shortcuts.release(); // its surface is going away
        if self.rel.active() {
            self.release_pointer();
        }
        self.rel.focus = None;
        self.shortcuts.focus = None;
        self.drop_test_panel();
        self.drop_notice();
        // The surface with the keyboard and the pointer goes: no leave or release may
        // come from it.
        self.keys_left();
        self.release_buttons();
        self.win = None; // renderer, frame and toplevel, in that order
        self.pointer_serial = None;
        let qh = self.qh();
        let mut win = self.new_win(&qh, None);
        win.view = self.plan.as_ref().and_then(|p| p.windowed_view(self.shown_monitor));
        let d = self.shared.desktop();
        win.damage = vec![Rect { x: 0, y: 0, width: d.width as i32, height: d.height as i32 }];
        drop(d);
        self.win = Some(win);
    }
}

/// How long the desktop's pictures take from arriving (their StartFrame, before
/// decoding) to the screen (the compositor's frame callback after the swap that showed
/// them): the median of the last [`PictureDelay::KEPT`] frames shown. Only our part: the
/// server's StartFrame time stamp would give the rest, but Windows doesn't stamp it from
/// its clock (a server synchronized to within a second stamped frames 5 min 28.6 s
/// ahead, 2026-12-19), so it says nothing about how old a frame is.
#[derive(Default)]
struct PictureDelay {
    /// The newest frame drawn but not yet swapped.
    drawn: Option<Instant>,
    /// The newest frame in the swap waiting for its frame callback.
    swapped: Option<Instant>,
    recent: std::collections::VecDeque<u32>,
}

impl PictureDelay {
    const KEPT: usize = 48;

    /// A frame that began to arrive at `started` was drawn.
    fn drawn(&mut self, started: Option<Instant>) {
        if let Some(t) = started {
            self.drawn = Some(self.drawn.map_or(t, |d| d.max(t)));
        }
    }

    /// The main window swapped: what was drawn is on its way to the screen.
    fn committed(&mut self) {
        if let Some(t) = self.drawn.take() {
            self.swapped = Some(t);
        }
    }

    /// The main window's frame callback: the swap is on screen. The median delay, once
    /// there is a new one.
    fn shown(&mut self) -> Option<u32> {
        self.shown_at(Instant::now())
    }

    fn shown_at(&mut self, now: Instant) -> Option<u32> {
        let t = self.swapped.take()?;
        if self.recent.len() == Self::KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(now.saturating_duration_since(t).as_millis().min(10_000) as u32);
        let mut v: Vec<u32> = self.recent.iter().copied().collect();
        v.sort_unstable();
        Some(v[v.len() / 2])
    }
}

impl CompositorHandler for App {
    /// Integer scale; used only when fractional scale isn't available.
    fn scale_factor_changed(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        // A monitor's window of a multi-monitor full screen: drawn again at its scale.
        if let (None, Some(i)) = (&self.fractional, self.extras.iter().position(|w| w.window.wl_surface() == surface)) {
            let full = {
                let d = self.shared.desktop();
                Rect { x: 0, y: 0, width: d.width as i32, height: d.height as i32 }
            };
            let win = &mut self.extras[i];
            win.scale = factor.max(1) as f64;
            forget_floating_size(win);
            win.damage = vec![win.view.unwrap_or(full)];
            self.apply_size();
            self.present_extra(i, qh);
            return;
        }
        let ours = self.win.as_ref().is_some_and(|w| w.window.wl_surface() == surface);
        if ours && self.fractional.is_none() {
            if let Some(win) = self.win.as_mut() {
                win.scale = factor.max(1) as f64;
                forget_floating_size(win);
            }
            self.apply_size();
            self.place_configured();
            // A window the compositor sizes (maximized, full screen) keeps its logical
            // size: its device pixels change, so the desktop follows, as with a
            // fractional scale.
            self.follow_window_size();
            if let Some(win) = &self.win {
                win.window.commit();
            }
        }
    }

    /// Output rotation: the compositor transforms our surface itself; nothing to do.
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    /// The compositor showed the last frame: draw again if more damage arrived meanwhile.
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if self.rail_frame_done(surface) {
            self.rail_present(qh);
            return;
        }
        if self.win.as_ref().is_some_and(|w| w.window.wl_surface() == surface) {
            if let Some(ms) = self.picture.shown() {
                self.shared.audio.picture_ms.store(ms, Ordering::Relaxed);
            }
        }
        let win = self.win.iter_mut().chain(self.extras.iter_mut()).find(|w| w.window.wl_surface() == surface);
        if let Some(win) = win {
            win.frame_pending = false;
        }
        self.present(qh);
    }

    /// Which screen a RemoteApp window is on decides its remote monitor; the desktop
    /// windows don't need to know.
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        self.rail_surface_output(surface, output, true);
    }
    /// See `surface_enter`.
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        self.rail_surface_output(surface, output, false);
    }
}

impl App {
    /// A signal asked the session to end (`signals`): disconnect, as closing the window
    /// does, or end at once before there is a session.
    pub fn end_by_signal(&mut self) {
        match &self.session {
            Some(s) => s.disconnect(),
            None => self.ended = Some(EndReason::Local),
        }
    }
}

impl WindowHandler for App {
    /// Closing the window disconnects; the loop exits when the session reports it ended.
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self.rail_close(window) {
            return;
        }
        match &self.session {
            Some(s) => s.disconnect(),
            None => self.ended = Some(EndReason::Local),
        }
    }

    /// Track fullscreen state and size, then draw (the first configure maps the window).
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, window: &Window, c: WindowConfigure, _: u32) {
        if self.rail_configure(window, &c, qh) {
            return;
        }
        if let Some(i) = self.extras.iter().position(|w| w.window.wl_surface() == window.wl_surface()) {
            self.extra_configure(i, &c, qh);
            return;
        }
        // Shows or hides our own decorations; the suggestion is then for the content.
        let suggested = self.frame_configure(&c);
        let Some(win) = self.win.as_mut() else { return };
        debug_window(|| format!("configure fullscreen={} state={:?} size={:?} (was fullscreen={}, {:?})", c.is_fullscreen(), c.state, c.new_size, win.fullscreen, win.size));
        win.fullscreen = c.is_fullscreen();
        let activated = c.is_activated();
        // Coming back (restored after a minimize, or focused again) in fullscreen.
        let came_back = activated && !win.activated && win.configured && win.fullscreen;
        win.activated = activated;
        win.suggested = suggested;
        win.floating = floating(&c);
        let first = !win.configured;
        // A configure (for example leaving fullscreen) can come with the compositor dropping
        // the frame callback we wait for; never stay blocked on it.
        win.frame_pending = false;
        win.configured = true;
        self.apply_size();
        self.frame_place();
        let Some(win) = self.win.as_mut() else { return };
        if first {
            // The first commit must carry a buffer; present() makes a full one.
            self.present(qh);
        } else {
            // Applies the new viewport size; the buffer stays attached.
            win.window.commit();
            // On the GPU path the picture is drawn at the window's size: redraw it (or
            // the pending frame callback will, as the size no longer matches).
            if win.gl.is_some() {
                self.present(qh);
            }
        }
        // Fullscreen state or width may have changed.
        self.update_bar();
        if came_back {
            self.bar_on_return();
        }
        self.update_test_panel();
        self.update_notice();
        // And the desktop follows the window, once it settles.
        self.follow_window_size();
        // Multi-monitor: one window per monitor while fullscreen, one window otherwise.
        self.sync_extras(qh);
        self.update_shortcuts();
    }
}

impl SeatHandler for App {
    /// Seat bookkeeping for the toolkit.
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    /// Devices are bound in `new_capability` instead.
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    /// Bind the keyboard (with client-side repeat, sent as RDP repeats) and a themed pointer.
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.clip.device.is_none() {
            self.clip.device = self.clip.manager.as_ref().map(|m| m.get_data_device(qh, &seat));
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.shortcuts.seat = Some(seat.clone());
            let kb = self.seat_state.get_keyboard_with_repeat(
                qh,
                &seat,
                None,
                self.loop_handle.clone(),
                Box::new(|app: &mut App, _, ev: KeyEvent| app.key(ev.raw_code, ev.keysym.raw(), ev.utf8.as_deref(), true, true)),
            );
            match kb {
                Ok(kb) => self.keyboard = Some(kb),
                Err(e) => eprintln!("keyboard: {e}"),
            }
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            match self.seat_state.get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), surface, ThemeSpec::default()) {
                Ok(p) => self.pointer = Some(p),
                Err(e) => eprintln!("pointer: {e}"),
            }
        }
    }

    /// Drop the device when the seat loses it.
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        // A device that goes sends no leave: what it held down is released here.
        if cap == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
            self.keys_left();
        }
        if cap == Capability::Pointer {
            self.release_buttons();
            self.forget_pointer();
            if let Some(p) = self.pointer.take() {
                p.pointer().release();
            }
        }
    }

    /// Devices are released in `remove_capability`.
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    /// Focus gained: the lock-key state goes out with the modifiers event that follows.
    /// Coming from another of our surfaces, keys still held aren't released, and the
    /// modifiers among them are pressed again after that focus-in (see [`lock_sync`]).
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, serial: u32, keys: &[u32], _: &[Keysym]) {
        self.last_serial = serial;
        if let Some(t) = self.release_timer.take() {
            self.loop_handle.remove(t);
        }
        // (Those `pressed`: down when a surface of ours went without a leave.)
        let mut held = std::mem::take(&mut self.held_on_leave);
        held.extend(std::mem::take(&mut self.pressed));
        let (kept, released) = still_held(held, keys);
        for sc in released {
            self.send(InputEvent::Key { scancode: sc, down: false, repeat: false, keysym: 0 });
        }
        self.pressed = kept;
        self.swallowed.retain(|k| keys.contains(k));
        self.sync_locks = true;
        self.rail_focus(Some(surface));
        self.shortcuts.focus = Some(surface.clone());
        self.update_shortcuts();
    }

    /// Focus lost: release every key the server thinks is down, so none stays stuck. That
    /// waits a moment: Wayland sends leave before enter, and focus may only be moving to
    /// another of our surfaces with the keys still held (Ctrl-click into another window).
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.keys_left();
        self.locks_sent = None;
        // A grab that took the keyboard and the pointer.
        if self.pointer_serial.is_none() {
            self.release_buttons();
        }
        self.rail_focus(None);
        // Relative mode needs the keyboard too (Ctrl+Alt+M is how it ends).
        if self.rel.active() {
            self.release_pointer();
        }
        self.shortcuts.focus = None;
        self.update_shortcuts();
    }

    /// Key down: remember the serial (needed to set the selection), then forward.
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, ev: KeyEvent) {
        self.last_serial = serial;
        self.key(ev.raw_code, ev.keysym.raw(), ev.utf8.as_deref(), true, false);
    }

    /// Key up: forward.
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        self.key(ev.raw_code, 0, None, false, false);
    }

    /// Remember modifiers for shortcuts, and keep the server's Num/Caps Lock in step
    /// (Scroll Lock with them, as tracked from its key presses):
    /// sent with the focus-in after keyboard enter, and again whenever the local state
    /// changes while focused. A compositor may learn the real lock state only after
    /// focus comes back (WSLg: Windows handles the lock keys while another app has
    /// focus, then corrects the compositor), and the first modifiers event after enter
    /// then carries a stale state.
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: u32) {
        self.mods = m;
        let enter = std::mem::take(&mut self.sync_locks);
        self.send_locks(enter);
    }
}

/// What to send for a modifiers event with lock state `locks` (num, caps, scroll): a focus-in
/// after keyboard enter, a synchronize when the locks differ from those `sent`, else
/// nothing. Both carry a Synchronize, which sets every key up on the server
/// (MS-RDPBCGR 2.2.8.1.1.3.1.1.5), so the modifiers still `pressed` follow as key-downs.
/// Other held keys aren't: a key-down would type them again, and their later key-up
/// does nothing there.
fn lock_sync(enter: bool, locks: (bool, bool, bool), sent: Option<(bool, bool, bool)>, pressed: &HashSet<u32>) -> Vec<InputEvent> {
    // TS_SYNC_SCROLL_LOCK 1, TS_SYNC_NUM_LOCK 2, TS_SYNC_CAPS_LOCK 4.
    let toggle_states = locks.2 as u16 | (locks.0 as u16) << 1 | (locks.1 as u16) << 2;
    let sync = if enter {
        InputEvent::FocusIn { toggle_states }
    } else if sent.is_some_and(|s| s != locks) {
        InputEvent::SyncLocks { toggle_states }
    } else {
        return Vec::new();
    };
    let mut held: Vec<u32> = pressed.iter().copied().filter(|&sc| keymap::is_modifier(sc)).collect();
    held.sort_unstable();
    let mut events = vec![sync];
    events.extend(held.into_iter().map(|scancode| InputEvent::Key { scancode, down: true, repeat: false, keysym: 0 }));
    events
}

impl App {
    /// The keyboard left our surface, or the surface went with it: the keys down on the
    /// server go up there in a moment ([`RELEASE_AFTER`]), unless another surface of ours
    /// has the keyboard by then with them still held.
    pub(super) fn keys_left(&mut self) {
        self.held_on_leave.extend(std::mem::take(&mut self.pressed));
        if let Some(t) = self.release_timer.take() {
            self.loop_handle.remove(t);
        }
        let timer = Timer::from_duration(RELEASE_AFTER);
        let token = self.loop_handle.insert_source(timer, |_, _, app: &mut App| {
            app.release_timer = None;
            app.release_held_on_leave();
            TimeoutAction::Drop
        });
        match token {
            Ok(t) => self.release_timer = Some(t),
            Err(_) => self.release_held_on_leave(),
        }
    }

    /// Release the keys held when focus left (it didn't come back to us).
    pub(super) fn release_held_on_leave(&mut self) {
        for sc in std::mem::take(&mut self.held_on_leave) {
            self.send(InputEvent::Key { scancode: sc, down: false, repeat: false, keysym: 0 });
        }
        self.swallowed.clear();
    }
}

/// Record in `held` a mouse button sent `down` (or up), and whether it went as a
/// `relative` one.
fn note_button(held: &mut Vec<(MouseButton, bool)>, button: MouseButton, down: bool, relative: bool) {
    held.retain(|&(b, _)| b != button);
    if down {
        held.push((button, relative));
    }
}

impl App {
    /// Release on the server the mouse buttons still down there, where the pointer
    /// last was.
    pub(super) fn release_buttons(&mut self) {
        let (x, y) = self.pointer_at;
        for (button, relative) in std::mem::take(&mut self.buttons_down) {
            if relative {
                self.send(InputEvent::RelButton { button, down: false });
            } else {
                self.send(InputEvent::MouseButton { button, down: false, x, y });
            }
        }
    }
}

/// How long keys stay down on the server after keyboard focus leaves our surfaces.
const RELEASE_AFTER: Duration = Duration::from_millis(100);

/// Split the scancodes down on the server when focus left into those the keyboard still
/// holds at enter (`keys`, evdev codes) and those to release.
fn still_held(held: HashSet<u32>, keys: &[u32]) -> (HashSet<u32>, HashSet<u32>) {
    let now: HashSet<u32> = keys.iter().filter_map(|&k| keymap::scancode(k)).collect();
    held.into_iter().partition(|sc| now.contains(sc))
}

impl PointerHandler for App {
    /// Motion, buttons and wheel, in desktop pixels. The local cursor stays the default
    /// arrow until server pointer shapes are wired up.
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            let taken = if self.bar_pointer(e) {
                Some("bar")
            } else if self.test_pointer(e) {
                Some("test")
            } else if self.frame_pointer(e) {
                Some("frame")
            } else if self.rail_pointer(e) {
                Some("edge")
            } else {
                None
            };
            self.rail_trace(e, taken);
            if taken.is_some() {
                continue;
            }
            if matches!(e.kind, PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. }) {
                self.bar_reveal_check(e);
            }
            let (x, y) = self.to_desktop(&e.surface, e.position);
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    if crate::flags::debug("window") {
                        self.trace_enter(&e.surface, e.position, (x, y));
                    }
                    self.pointer_serial = Some(serial);
                    self.last_serial = serial;
                    self.rel.focus = Some(e.surface.clone());
                    self.apply_cursor(qh);
                    // Locked, the remote pointer belongs to the program, not to us.
                    if !self.rel.locked {
                        self.pointer_at = (x, y);
                        self.send(InputEvent::MouseMove { x, y });
                    }
                }
                PointerEventKind::Leave { .. } => {
                    // With a button still down, a compositor grab took the pointer (an
                    // implicit grab would have kept it here): the release went elsewhere.
                    self.release_buttons();
                    self.pointer_serial = None;
                    self.rel.focus = None;
                }
                PointerEventKind::Motion { .. } if self.rel.locked => {}
                PointerEventKind::Motion { .. } => {
                    self.pointer_at = (x, y);
                    self.send(InputEvent::MouseMove { x, y });
                }
                PointerEventKind::Press { button, .. } | PointerEventKind::Release { button, .. } => {
                    if let PointerEventKind::Press { serial, .. } = e.kind {
                        self.last_serial = serial;
                    }
                    let down = matches!(e.kind, PointerEventKind::Press { .. });
                    let button = match button {
                        BTN_LEFT => MouseButton::Left,
                        BTN_RIGHT => MouseButton::Right,
                        BTN_MIDDLE => MouseButton::Middle,
                        BTN_SIDE => MouseButton::X1,
                        BTN_EXTRA => MouseButton::X2,
                        _ => continue,
                    };
                    note_button(&mut self.buttons_down, button, down, self.rel.locked);
                    if self.rel.locked {
                        self.relative_button(button, down);
                    } else {
                        if down {
                            self.rail_press(&e.surface);
                        }
                        if self.rail.is_some() && crate::flags::debug("rail") {
                            rail_log!("button {button:?} {} at {x},{y}", if down { "down" } else { "up" });
                        }
                        self.pointer_at = (x, y);
                        self.send(InputEvent::MouseButton { button, down, x, y });
                    }
                }
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    // Wayland: positive = down/right. RDP: positive = up/right. Without
                    // discrete steps (touchpads), 15 px of scrolling count as one notch.
                    let steps = |a: &smithay_client_toolkit::seat::pointer::AxisScroll| -> i32 {
                        if a.discrete != 0 {
                            a.discrete * 120
                        } else {
                            (a.absolute * 8.0).round() as i32
                        }
                    };
                    let v = -steps(&vertical);
                    let h = steps(&horizontal);
                    if v != 0 {
                        self.send(InputEvent::Wheel { delta: v.clamp(-32768, 32767) as i16, horizontal: false });
                    }
                    if h != 0 {
                        self.send(InputEvent::Wheel { delta: h.clamp(-32768, 32767) as i16, horizontal: true });
                    }
                }
            }
        }
    }
}

impl OutputHandler for App {
    /// Output bookkeeping for the toolkit.
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    /// A monitor was plugged in: a multi-monitor session re-lays itself out.
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.outputs_changed();
    }
    /// A monitor changed (mode, scale, position): as for `new_output`.
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.outputs_changed();
    }
    /// A monitor went away: as for `new_output`.
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.outputs_changed();
    }
}

impl ShmHandler for App {
    /// wl_shm for the toolkit's buffer pools.
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    /// Registry bookkeeping for the toolkit.
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

impl AsMut<SimpleGlobal<WpViewporter, 1>> for App {
    /// Required by `delegate_simple!`; the global is always bound when this is called.
    fn as_mut(&mut self) -> &mut SimpleGlobal<WpViewporter, 1> {
        self.viewporter.as_mut().expect("viewporter bound")
    }
}

impl AsMut<SimpleGlobal<WpFractionalScaleManagerV1, 1>> for App {
    /// Required by `delegate_simple!`; the global is always bound when this is called.
    fn as_mut(&mut self) -> &mut SimpleGlobal<WpFractionalScaleManagerV1, 1> {
        self.fractional.as_mut().expect("fractional scale bound")
    }
}

impl Dispatch<WpViewport, ()> for App {
    /// wp_viewport has no events.
    fn event(_: &mut Self, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpFractionalScaleV1, wl_surface::WlSurface> for App {
    /// The preferred scale (in 120ths) changed: resize a window that isn't sized by the
    /// compositor so the desktop stays 1:1 with physical pixels.
    fn event(
        app: &mut Self,
        _: &WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        surface: &wl_surface::WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            let win = app.win.iter_mut().chain(app.extras.iter_mut()).find(|w| w.window.wl_surface() == surface);
            if let Some(win) = win {
                win.scale = scale.max(1) as f64 / 120.0;
                forget_floating_size(win);
            }
            app.apply_size();
            app.place_configured();
            app.follow_window_size();
            if let Some(win) = &app.win {
                if win.configured {
                    win.window.commit();
                }
            }
        }
    }
}

delegate_compositor!(App);
delegate_subcompositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);
delegate_simple!(App, WpViewporter, 1);
delegate_simple!(App, WpFractionalScaleManagerV1, 1);

/// Size one window: the compositor's suggestion if it made one, else its view of the
/// desktop (all of it, `dw`×`dh`, unless it shows one monitor's area) at 1:1 device
/// pixels, shrunk (keeping its shape) to fit `max` (logical) if given, so a window that
/// leaves fullscreen keeps its title bar on screen. Without a viewport the surface can
/// only be the buffer size.
/// The window is only the parity pixel wider than the picture it shows (`view`), in
/// device pixels: MS-RDPEDISP wants an even desktop width, so an odd-width window gets a
/// desktop one pixel narrower. That is drawn 1:1 with a black column, not stretched by a
/// pixel, which blurs every column (issue #28).
fn parity_only(view: (u32, u32), out: (u32, u32)) -> bool {
    view.0.is_multiple_of(2) && out.0 == view.0 + 1 && out.1 == view.1
}

/// The window's size in device pixels, as the GPU path draws it.
fn device_size(win: &Win) -> (u32, u32) {
    (((win.size.0 as f64 * win.scale).round() as u32).max(1), ((win.size.1 as f64 * win.scale).round() as u32).max(1))
}

/// The configure leaves the window floating: not maximized, tiled or full screen, so its
/// size is ours to choose.
pub(super) fn floating(c: &WindowConfigure) -> bool {
    !(c.is_fullscreen() || c.is_maximized() || c.is_tiled_left() || c.is_tiled_right() || c.is_tiled_top() || c.is_tiled_bottom())
}

/// A new scale: a floating window's last configured size was for the old one (sway
/// keeps repeating the size it first mapped at), so the desktop's size over the new
/// scale takes its place, 1:1 (issue #22). A window the compositor sizes keeps its size.
fn forget_floating_size(win: &mut Win) {
    if win.floating && !win.fullscreen {
        win.suggested = None;
    }
}

fn size_win(win: &mut Win, dw: u32, dh: u32, max: Option<(u32, u32)>) {
    let (vw, vh) = match (win.natural, win.view) {
        (Some(natural), _) => natural,
        (None, Some(v)) => (v.width.max(1) as u32, v.height.max(1) as u32),
        (None, None) => (dw, dh),
    };
    match &win.viewport {
        Some(vp) => {
            let natural = fit(((vw as f64 / win.scale).round() as u32, (vh as f64 / win.scale).round() as u32), max);
            win.size = win.suggested.unwrap_or(natural);
            if win.suggested.is_none() {
                win.chosen = Some(natural);
            }
            if win.size.0 > 0 && win.size.1 > 0 {
                vp.set_destination(win.size.0 as i32, win.size.1 as i32);
            }
        }
        None => win.size = (dw, dh),
    }
}

/// Tell the compositor `surface` is opaque over `size` logical pixels from its corner
/// (`None`: not known to be), if that changed since `target` last did. It then needn't
/// blend it over what is below, nor draw that. (The EGL surface has alpha, for RemoteApp
/// windows that need it.) Applies with the next commit: the swap.
pub(crate) fn mark_opaque(compositor: &CompositorState, surface: &wl_surface::WlSurface, target: &mut Target, size: Option<(u32, u32)>) {
    if target.opaque() == size {
        return;
    }
    match size {
        Some((w, h)) => {
            let Ok(region) = Region::new(compositor) else { return };
            region.add(0, 0, w as i32, h as i32);
            surface.set_opaque_region(Some(region.wl_region()));
        }
        None => surface.set_opaque_region(None),
    }
    target.set_opaque(size);
}

/// Logical pixels per desktop pixel in a window `width` logical pixels wide that shows
/// `shown` desktop pixels across; 1 until both are known.
fn logical_per_pixel(width: u32, shown: u32) -> f64 {
    if width > 0 && shown > 0 { width as f64 / shown as f64 } else { 1.0 }
}

/// `size` scaled down, keeping its shape, to fit within `max`; unchanged if it fits or
/// there is no limit.
fn fit(size: (u32, u32), max: Option<(u32, u32)>) -> (u32, u32) {
    let Some((mw, mh)) = max.filter(|&(w, h)| w > 0 && h > 0) else { return size };
    let (w, h) = (size.0.max(1) as f64, size.1.max(1) as f64);
    let k = (mw as f64 / w).min(mh as f64 / h);
    if k >= 1.0 {
        return size;
    }
    (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1))
}

/// How long the last picture stays at most after a reconnect or a graphics reset, if
/// the server doesn't redraw the whole desktop.
const HOLD_MAX: Duration = Duration::from_secs(2);

/// `--debug=frames`: how many frames to describe after the sign-in, a reset or a reconnect.
const FRAMES_TO_LOG: u32 = 40;

/// Is `data` (`parts` interleaved channels, or for YUV 3 planes one after the other) one
/// colour? Sampled: every 61st pixel, each channel within ±3 of the first sample's.
fn uniform(data: &[u8], parts: usize) -> bool {
    const STEP: usize = 61;
    let near = |a: u8, b: u8| a.abs_diff(b) <= 3;
    if parts == 3 {
        let plane = data.len() / 3;
        if plane == 0 {
            return false;
        }
        (0..3).all(|k| {
            let p = &data[k * plane..(k + 1) * plane];
            p.iter().step_by(STEP).all(|&v| near(v, p[0]))
        })
    } else {
        let first = match data.get(..parts) {
            Some(f) => f.to_vec(),
            None => return false,
        };
        data.chunks_exact(parts).step_by(STEP).all(|px| px.iter().zip(&first).all(|(&a, &b)| near(a, b)))
    }
}

/// `--debug=frames`: one line per graphics frame, each op with its surface, size and
/// colour (a fill's, or an upload's average), to see what the server draws when.
fn describe_frame(frame: &remote::GfxFrame) -> String {
    use remote::GfxOp as O;
    let r = |r: &remote::Rect| format!("{}x{}+{}+{}", r.width, r.height, r.x, r.y);
    // Every 16th sample of a plane (or of one BGRA channel), averaged.
    let mean = |v: &[u8], start: usize, step: usize| -> u32 {
        let (mut sum, mut n) = (0u64, 0u64);
        let mut i = start;
        while i < v.len() {
            sum += u64::from(v[i]);
            n += 1;
            i += step * 16;
        }
        sum.checked_div(n).unwrap_or(0) as u32
    };
    let ops: Vec<String> = frame
        .ops
        .iter()
        .map(|op| match op {
            O::Reset { width, height } => format!("reset {width}x{height}"),
            O::Create { id, width, height, alpha } => format!("create #{id} {width}x{height}{}", if *alpha { " argb" } else { "" }),
            O::Delete { id } => format!("delete #{id}"),
            O::Map { id, x, y, .. } => format!("map #{id} at {x},{y}"),
            O::MapWindow { id, window, width, height, .. } => format!("map #{id} to window {window:x} ({width}x{height})"),
            O::Upload { id, rect, bgra } => {
                format!("upload #{id} {} rgb~{},{},{}", r(rect), mean(bgra, 2, 4), mean(bgra, 1, 4), mean(bgra, 0, 4))
            }
            O::UploadYuv { id, rect, yuv, .. } => {
                let plane = yuv.len() / 3;
                let p = |k: usize| mean(&yuv[k * plane..(k + 1) * plane], 0, 1);
                format!("yuv #{id} {} yuv~{},{},{}{}", r(rect), p(0), p(1), p(2), if uniform(yuv, 3) { " uniform" } else { "" })
            }
            O::UploadPlanes { id, rect, yuv, planes } => {
                let luma = (rect.width.max(0) as usize * rect.height.max(0) as usize).min(yuv.len());
                format!("planes #{id} {} colours 1:{}x{} y~{}", r(rect), planes.across, planes.down, mean(&yuv[..luma], 0, 1))
            }
            O::Video { id, steps, rects, .. } => {
                let steps: Vec<String> = steps.iter().map(|s| format!("{:?} {:?} in {}{}", s.part, s.picture.0, s.rects.len(), if s.uniform() { " uniform" } else { "" })).collect();
                format!("video #{id} {} rect(s) from {}", rects.len(), steps.join(", "))
            }
            O::Fill { id, rects, bgra } => {
                let alpha = if bgra[3] == 255 { String::new() } else { format!(" alpha {}", bgra[3]) };
                format!("fill #{id} {} rect(s) rgb {},{},{}{alpha}", rects.len(), bgra[2], bgra[1], bgra[0])
            }
            O::UploadAlpha { id, rect, .. } => format!("alpha #{id} {}x{} at {},{}", rect.width, rect.height, rect.x, rect.y),
            O::Copy { src, dst, to, .. } => format!("copy #{src}->#{dst} x{}", to.len()),
            O::ToCache { id, slot, .. } => format!("to-cache #{id} slot {slot}"),
            O::FromCache { slot, id, to, .. } => format!("from-cache slot {slot} -> #{id} x{}", to.len()),
            O::Evict { slot } => format!("evict {slot}"),
        })
        .collect();
    format!("frame {:?}: {}", frame.frame_id, if ops.is_empty() { "(empty)".into() } else { ops.join("; ") })
}

/// Pixels a graphics frame draws on surfaces that count as the server redrawing the
/// desktop (overlaps counted twice; creating, mapping and caching draw nothing). A
/// one-colour update covering half of `desk` pixels or more doesn't count: after a reset
/// or reconnect the server first sends such a placeholder, black, or once red just
/// after a reconnect, then deletes the surface and draws the real picture.
fn drawn_area(frame: &remote::GfxFrame, desk: u64) -> u64 {
    use remote::GfxOp as O;
    let area = |w: i64, h: i64| (w.max(0) * h.max(0)) as u64;
    let rect = |r: &remote::Rect| area(i64::from(r.width), i64::from(r.height));
    let placeholder = |a: u64, uniform: bool| a * 2 >= desk && uniform;
    frame
        .ops
        .iter()
        .map(|op| match op {
            O::Upload { rect: r, bgra, .. } if placeholder(rect(r), uniform(bgra, 4)) => 0,
            O::UploadYuv { rect: r, yuv, .. } if placeholder(rect(r), uniform(yuv, 3)) => 0,
            O::Video { steps, rects, .. } if placeholder(rects.iter().map(rect).sum(), steps.iter().filter(|s| s.part == remote::VideoPart::Luma).all(remote::VideoStep::uniform)) => 0,
            O::Fill { rects, .. } if placeholder(rects.iter().map(rect).sum(), true) => 0,
            O::Upload { rect: r, .. } | O::UploadYuv { rect: r, .. } | O::UploadPlanes { rect: r, .. } => rect(r),
            O::Fill { rects, .. } | O::Video { rects, .. } => rects.iter().map(rect).sum(),
            O::Copy { rect: r, to, .. } => rect(r) * to.len() as u64,
            O::FromCache { width, height, to, .. } => area(i64::from(*width), i64::from(*height)) * to.len() as u64,
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {

    #[test]
    fn only_the_parity_pixel_is_drawn_one_to_one() {
        use super::parity_only;
        // B2: a 1001x701 window, a 1000x701 desktop.
        assert!(parity_only((1000, 701), (1001, 701)));
        // Same size, or really different: scaled as before.
        assert!(!parity_only((1000, 700), (1000, 700)));
        assert!(!parity_only((1000, 700), (1002, 700)));
        assert!(!parity_only((1000, 700), (1001, 701)));
        // An odd desktop (not one we asked for) one narrower isn't the parity pixel.
        assert!(!parity_only((999, 700), (1000, 700)));
    }

    #[test]
    fn frames_wait_only_for_windows_that_will_draw_them() {
        use super::{owes_draw, Rect, ACK_AFTER};
        let at = std::time::Instant::now();
        let r = |x, width| Rect { x, y: 0, width, height: 100 };
        let (left, right) = (r(0, 100), r(100, 100));
        // A window waiting to draw again owes damage on its part only.
        assert!(owes_draw(true, Some(at), &[r(150, 10)], right, at));
        assert!(!owes_draw(true, Some(at), &[r(150, 10)], left, at));
        // One not waiting has drawn (or can't draw), so owes nothing.
        assert!(!owes_draw(false, Some(at), &[r(150, 10)], right, at));
        assert!(!owes_draw(false, None, &[r(150, 10)], right, at));
        // One whose frame callback is late (hidden) doesn't hold the frames back.
        assert!(owes_draw(true, Some(at), &[r(150, 10)], right, at + ACK_AFTER / 2));
        assert!(!owes_draw(true, Some(at), &[r(150, 10)], right, at + ACK_AFTER));
    }

    #[test]
    fn a_window_stops_drawing_once_its_frame_callback_is_long_late() {
        use super::{stopped_drawing, ACK_AFTER, HIDDEN_AFTER};
        let at = std::time::Instant::now();
        // Late enough to stop holding frames back is not yet "not on screen".
        assert!(!stopped_drawing(true, Some(at), at + ACK_AFTER));
        assert!(!stopped_drawing(true, Some(at), at + HIDDEN_AFTER / 2));
        assert!(stopped_drawing(true, Some(at), at + HIDDEN_AFTER));
        // Not waiting for a callback (drawn, or nothing to draw) is on screen.
        assert!(!stopped_drawing(false, Some(at), at + HIDDEN_AFTER * 4));
        assert!(!stopped_drawing(true, None, at + HIDDEN_AFTER * 4));
    }

    #[test]
    fn frames_not_on_screen_are_acknowledged_one_at_a_time() {
        use super::{hidden_acks, next_hidden_ack, ACK_HIDDEN_EVERY, ACK_HIDDEN_MAX};
        use std::time::Duration;
        assert_eq!(hidden_acks(0), 0);
        assert_eq!(hidden_acks(1), 1);
        assert_eq!(hidden_acks(ACK_HIDDEN_MAX), 1);
        // A server that doesn't wait for them has the rest acknowledged at once.
        assert_eq!(hidden_acks(ACK_HIDDEN_MAX + 5), 5);
        let at = std::time::Instant::now();
        assert_eq!(next_hidden_ack(None, at), Duration::ZERO);
        assert_eq!(next_hidden_ack(Some(at), at), ACK_HIDDEN_EVERY);
        assert_eq!(next_hidden_ack(Some(at), at + ACK_HIDDEN_EVERY / 5), ACK_HIDDEN_EVERY * 4 / 5);
        assert_eq!(next_hidden_ack(Some(at), at + ACK_HIDDEN_EVERY * 2), Duration::ZERO);
    }

    #[test]
    fn keys_still_held_at_enter_stay_down() {
        use std::collections::HashSet;
        // Left Ctrl and A held when focus left; Ctrl still held at enter.
        let held: HashSet<u32> = [0x1d, 0x1e].into();
        let (kept, released) = super::still_held(held.clone(), &[29]);
        assert_eq!(kept, [0x1d].into());
        assert_eq!(released, [0x1e].into());
        // Nothing held at enter: all released.
        let (kept, released) = super::still_held(held, &[]);
        assert!(kept.is_empty());
        assert_eq!(released.len(), 2);
        // Keys held at enter that weren't down on the server aren't pressed.
        let (kept, released) = super::still_held(HashSet::new(), &[29, 56]);
        assert!(kept.is_empty() && released.is_empty());
    }

    #[test]
    fn buttons_down_are_tracked() {
        use remote::MouseButton::{Left, Right};
        let mut held = Vec::new();
        super::note_button(&mut held, Left, true, false);
        super::note_button(&mut held, Right, true, true);
        assert_eq!(held, [(Left, false), (Right, true)]);
        super::note_button(&mut held, Left, false, false);
        assert_eq!(held, [(Right, true)]);
        // A repeated press is kept once; a release of a button not down changes nothing.
        super::note_button(&mut held, Right, true, true);
        super::note_button(&mut held, Left, false, false);
        assert_eq!(held, [(Right, true)]);
    }

    #[test]
    fn keys_held_are_pressed_again_after_a_sync() {
        use remote::InputEvent::{FocusIn, Key, SyncLocks};
        use std::collections::HashSet;
        let down = |scancode| Key { scancode, down: true, repeat: false, keysym: 0 };
        // Ctrl kept at enter into another of our windows: down again after the focus-in.
        let ctrl: HashSet<u32> = [0x1d].into();
        assert_eq!(super::lock_sync(true, (true, false, false), None, &ctrl), [FocusIn { toggle_states: 0x2 }, down(0x1d)]);
        // Focus from another app: nothing held, the focus-in alone.
        assert_eq!(super::lock_sync(true, (false, true, false), Some((false, false, false)), &HashSet::new()), [FocusIn { toggle_states: 0x4 }]);
        // Caps Lock pressed with Shift, Win and A held: Shift and Win again, not Caps Lock
        // (that would toggle it) nor A (that would type it again).
        let held: HashSet<u32> = [0x3a, 0x1e, 0x2a, 0x15b].into();
        let ev = super::lock_sync(false, (false, true, false), Some((false, false, false)), &held);
        assert_eq!(ev, [SyncLocks { toggle_states: 0x4 }, down(0x2a), down(0x15b)]);
        // Locks unchanged, or not focused yet: nothing.
        assert!(super::lock_sync(false, (false, true, false), Some((false, true, false)), &held).is_empty());
        assert!(super::lock_sync(false, (false, true, false), None, &held).is_empty());
    }

    /// Scroll Lock, once on, stays on through focus-ins and the other locks' changes.
    #[test]
    fn scroll_lock_is_kept() {
        use remote::InputEvent::{FocusIn, SyncLocks};
        use std::collections::HashSet;
        let none = HashSet::new();
        assert_eq!(super::lock_sync(true, (true, false, true), None, &none), [FocusIn { toggle_states: 0x3 }]);
        // Turned on by its key while focused: the session loop is told.
        assert_eq!(super::lock_sync(false, (true, false, true), Some((true, false, false)), &none), [SyncLocks { toggle_states: 0x3 }]);
        // Caps Lock changes: Scroll Lock stays on.
        assert_eq!(super::lock_sync(false, (true, true, true), Some((true, false, true)), &none), [SyncLocks { toggle_states: 0x7 }]);
    }

    #[test]
    fn cursor_scale_follows_the_monitor_shown() {
        // U16 live, 125 % beside 100 %: the primary's window, 2048 logical across, shows
        // its 2560 pixels; the other's 1920 shows 1920. Not 2048 over the 4480 desktop.
        assert_eq!(super::logical_per_pixel(2048, 2560), 0.8);
        assert_eq!(super::logical_per_pixel(1920, 1920), 1.0);
        assert_eq!(super::logical_per_pixel(0, 1920), 1.0);
        assert_eq!(super::logical_per_pixel(1920, 0), 1.0);
    }

    #[test]
    fn the_picture_delay_is_the_median_from_arrival_to_the_frame_callback() {
        use std::time::{Duration, Instant};
        let mut p = super::PictureDelay::default();
        let t0 = Instant::now();
        // Nothing swapped: no figure.
        assert_eq!(p.shown_at(t0), None);
        // Two frames drawn into one swap: the newer one counts.
        p.drawn(Some(t0));
        p.drawn(Some(t0 + Duration::from_millis(10)));
        p.drawn(None);
        p.committed();
        assert_eq!(p.shown_at(t0 + Duration::from_millis(50)), Some(40));
        // A slow one doesn't move the median far.
        for ms in [30, 500, 35] {
            p.drawn(Some(t0));
            p.committed();
            p.shown_at(t0 + Duration::from_millis(ms));
        }
        p.drawn(Some(t0));
        p.committed();
        assert_eq!(p.shown_at(t0 + Duration::from_millis(38)), Some(38));
    }

    #[test]
    fn drawn_area_counts_pixels_drawn() {
        use remote::{GfxOp as O, Rect};
        let r = Rect { x: 0, y: 0, width: 10, height: 20 };
        let frame = remote::GfxFrame {
            ops: vec![
                O::Create { id: 1, width: 100, height: 100, alpha: false },
                O::Upload { id: 1, rect: r, bgra: vec![] },
                O::Fill { id: 1, rects: vec![r, r], bgra: [0, 0, 0, 255] },
                O::Copy { src: 1, dst: 1, rect: r, to: vec![(0, 0); 3] },
                O::FromCache { slot: 0, id: 1, width: 5, height: 4, to: vec![(0, 0)] },
            ],
            frame_id: None,
            started: None,
            whole: false,
        };
        assert_eq!(drawn_area(&frame, 1_000_000), 200 + 400 + 600 + 20);
    }

    #[test]
    fn one_colour_placeholders_dont_count() {
        use remote::{GfxOp as O, Rect};
        let r = Rect { x: 0, y: 0, width: 100, height: 100 };
        let n = 100 * 100;
        let red: Vec<u8> = [vec![52u8; n], vec![99u8; n], vec![254u8; n]].concat();
        let mut picture = red.clone();
        picture[5 * 61] = 200; // a sampled pixel of another colour
        let frame = |yuv: Vec<u8>| remote::GfxFrame { ops: vec![O::UploadYuv { id: 0, rect: r, yuv, filter: false }], frame_id: None, started: None, whole: false };
        // A one-colour update of the whole desktop is a placeholder; a picture counts.
        assert_eq!(drawn_area(&frame(red.clone()), n as u64), 0);
        assert_eq!(drawn_area(&frame(picture), n as u64), n as u64);
        // On a desktop twice as large it's a quarter of it: counted, plain or not.
        assert_eq!(drawn_area(&frame(red), 4 * n as u64), n as u64);
        let fill = remote::GfxFrame { ops: vec![O::Fill { id: 0, rects: vec![r], bgra: [0, 0, 0, 255] }], frame_id: None, started: None, whole: false };
        assert_eq!(drawn_area(&fill, n as u64), 0);
        assert!(uniform(&[1, 2, 3, 255].repeat(500), 4));
        assert!(!uniform(&[[1u8, 2, 3, 255].repeat(500), [9, 9, 9, 255].repeat(500)].concat(), 4));
    }
    use super::{describe_frame, drawn_area, fit, uniform};

    #[test]
    fn frame_descriptions_show_colours() {
        use remote::{GfxOp as O, Rect};
        let r = Rect { x: 0, y: 0, width: 4, height: 4 };
        // 16 red BGRA pixels, and Y/U/V planes of 16 samples each.
        let red: Vec<u8> = [0u8, 0, 255, 255].repeat(16);
        let yuv: Vec<u8> = [vec![80u8; 16], vec![90u8; 16], vec![240u8; 16]].concat();
        let frame = remote::GfxFrame {
            ops: vec![
                O::Reset { width: 1920, height: 1080 },
                O::Fill { id: 1, rects: vec![r], bgra: [255, 0, 0, 255] },
                O::Upload { id: 1, rect: r, bgra: red },
                O::UploadYuv { id: 1, rect: r, yuv, filter: false },
            ],
            frame_id: Some(7),
            started: None,
            whole: false,
        };
        assert_eq!(
            describe_frame(&frame),
            "frame Some(7): reset 1920x1080; fill #1 1 rect(s) rgb 0,0,255; upload #1 4x4+0+0 rgb~255,0,0; yuv #1 4x4+0+0 yuv~80,90,240 uniform"
        );
    }

    #[test]
    fn windows_fit_the_screen() {
        assert_eq!(fit((1600, 900), Some((2176, 1224))), (1600, 900));
        assert_eq!(fit((2560, 1440), Some((2176, 1224))), (2176, 1224));
        assert_eq!(fit((4480, 1440), Some((2176, 1224))), (2176, 699));
        assert_eq!(fit((4480, 1440), None), (4480, 1440));
    }
}
