//! One RDP connection running on a dedicated thread.
//!
//! Layout of our context: FreeRDP allocates `ContextSize` bytes, and the client part
//! (`rdpClientContext`, which itself starts with `rdpContext`) must come first. We add
//! one pointer to Rust state after it, so any `rdpContext*` FreeRDP hands to a callback
//! can be cast to `*mut Ctx`.

use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use crate::ffi_util::{cstr_opt, cstr_static, replace_c_string, wide_to_string, wipe_c_string};
use crate::clipboard::ClipCommand;
use crate::handler::*;
use crate::settings::{Settings, SettingsRef};
use crate::sys;
use crate::Error;

pub use remote::{InputEvent, MouseButton};

pub(crate) const PIXEL_FORMAT_BGRA32: u32 = (32 << 24) | (4 << 16) | (8 << 12) | (8 << 8) | (8 << 4) | 8;

enum Command {
    /// An input event, and when it was queued.
    Input(InputEvent, std::time::Instant),
    Clip(ClipCommand),
    Resize(u32, u32),
    GfxAck(u32),
    /// Whether the server may send display updates (Suppress Output).
    Display(bool),
    Layout(layout::Layout),
    Rail(crate::RailCommand),
    Disconnect,
}

#[derive(Clone, Copy)]
struct Handle(*mut c_void);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

#[derive(Clone, Copy)]
struct CtxPtr(*mut sys::rdpContext);
unsafe impl Send for CtxPtr {}

struct Shared {
    /// Wakes the session loop when commands are queued.
    wake: Handle,
    /// Connection statistics, also reachable from the callbacks through `State`.
    stats: Arc<crate::stats::Counters>,
    /// Live context while the session thread owns one; used to abort a blocking connect.
    ctx: Mutex<Option<CtxPtr>>,
    /// Clipboard file copy (also reachable from the callbacks through `State`).
    files: Arc<crate::clipfiles::Files>,
    /// The local side ended the session (also `State::disconnect_requested`). Unlike the
    /// queued `Disconnect`, auto-reconnect sees it while it waits between attempts.
    stop: Arc<AtomicBool>,
    /// Input events waiting for the session thread to send them.
    input_wait: crate::Timing,
}

impl Drop for Shared {
    /// Closes the wake event once both the handle and the session thread are done with it.
    fn drop(&mut self) {
        unsafe { sys::CloseHandle(self.wake.0) };
    }
}

/// Control a running session from any thread. Dropping it disconnects and joins.
pub struct SessionHandle {
    tx: Sender<Command>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl SessionHandle {
    /// Queue an input event. Returns false if the session has ended.
    pub fn send(&self, ev: InputEvent) -> bool {
        let ok = self.tx.send(Command::Input(ev, std::time::Instant::now())).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// Queue a clipboard message; dropped if the channel isn't up. Returns false if the
    /// session has ended.
    fn clip(&self, c: ClipCommand) -> bool {
        let ok = self.tx.send(Command::Clip(c)).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// The local clipboard changed: offer these formats to the server (empty clears it).
    pub fn clipboard_offer(&self, formats: Vec<ClipFormat>) -> bool {
        self.clip(ClipCommand::Offer(formats))
    }

    /// Ask for the remote clipboard in `format`. The answer comes as
    /// [`ClipboardEvent::RemoteData`]. One request at a time.
    pub fn clipboard_request(&self, format: u32) -> bool {
        self.clip(ClipCommand::Request(format))
    }

    /// Clipboard file copy, for converting file lists on any thread.
    pub fn clipboard_files(&self) -> crate::ClipFiles {
        crate::ClipFiles(self.shared.files.clone())
    }

    /// Answer the server's [`ClipboardEvent::DataRequest`] (`None` reports failure).
    pub fn clipboard_respond(&self, data: Option<Vec<u8>>) -> bool {
        self.clip(ClipCommand::Respond(data))
    }

    /// Ask the server to resize the desktop to `width`×`height` pixels (dynamic
    /// resolution). Sent once the Display Control channel is ready; a newer request
    /// replaces one not sent yet. Sizes are kept in the protocol's range (200..=8192, even
    /// width). The desktop then changes size like any server-side resize. Returns false
    /// if the session has ended.
    pub fn resize_desktop(&self, width: u32, height: u32) -> bool {
        let ok = self.tx.send(Command::Resize(width, height)).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// Acknowledge graphics frame `frame_id` (see [`GfxFrame`](crate::GfxFrame)): call
    /// once the frame is on screen. The server sends no further ahead than its
    /// unacknowledged-frame limit, so this paces it to what we show. Returns false if the
    /// session has ended.
    pub fn ack_gfx_frame(&self, frame_id: u32) -> bool {
        let ok = self.tx.send(Command::GfxAck(frame_id)).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// Tell the server whether the picture is on screen (Suppress Output, MS-RDPBCGR
    /// 2.2.11.3): off, it stops sending display updates until it is on again, then
    /// redraws the desktop. Only sent when the state changes, and only if the server
    /// supports it and the `rustytsc suppress output` setting is on (FreeRDP's
    /// `SuppressOutput`). Returns false if the session has ended.
    pub fn show_output(&self, shown: bool) -> bool {
        let ok = self.tx.send(Command::Display(shown)).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// Send a new monitor layout (monitors were added, removed or changed). Sent once
    /// the Display Control channel is ready, like [`resize_desktop`](Self::resize_desktop);
    /// the server then resizes the desktop. Returns false if the session has ended.
    pub fn send_layout(&self, layout: &layout::Layout) -> bool {
        let ok = self.tx.send(Command::Layout(layout.clone())).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// Send a RemoteApp message (dropped if the rail channel isn't up). Returns false if
    /// the session has ended.
    pub fn rail(&self, c: crate::RailCommand) -> bool {
        let ok = self.tx.send(Command::Rail(c)).is_ok();
        if ok {
            unsafe { sys::SetEvent(self.shared.wake.0) };
        }
        ok
    }

    /// Current connection statistics. Cheap; meant to be read about once a second.
    pub fn stats(&self) -> crate::Stats {
        self.shared.stats.snapshot()
    }

    /// How long input waited for the session thread since the last call
    /// ([`crate::Timing::take`]).
    pub fn input_wait(&self) -> String {
        self.shared.input_wait.take()
    }

    /// Ask the session to end (also interrupts a connect in progress). Doesn't wait.
    pub fn disconnect(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Command::Disconnect);
        unsafe { sys::SetEvent(self.shared.wake.0) };
        if let Some(CtxPtr(ctx)) = *self.shared.ctx.lock().unwrap() {
            // Interrupts a connect, an auto-reconnect attempt's included; between attempts
            // the reconnect sees `stop`. (Not freerdp_abort_connect_context: it logs every
            // ordinary close as an error.)
            unsafe { sys::SetEvent(sys::freerdp_abort_event(ctx)) };
        }
    }

    /// True once the session thread has exited (after `Handler::disconnected`). Doesn't block.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Wait for the session thread to end. `Handler::disconnected` has run by then.
    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// RDP as a protocol module: the session's shared code controls the connection through
/// this. What only RDP has (RemoteApp's commands) stays on the handle itself, reached
/// through [`as_any`](remote::Backend::as_any).
impl remote::Backend for SessionHandle {
    fn capabilities(&self) -> remote::Capabilities {
        remote::Capabilities::ALL
    }

    fn send(&self, ev: InputEvent) -> bool {
        SessionHandle::send(self, ev)
    }

    fn clipboard_offer(&self, formats: Vec<ClipFormat>) -> bool {
        SessionHandle::clipboard_offer(self, formats)
    }

    fn clipboard_request(&self, format: u32) -> bool {
        SessionHandle::clipboard_request(self, format)
    }

    fn clipboard_respond(&self, data: Option<Vec<u8>>) -> bool {
        SessionHandle::clipboard_respond(self, data)
    }

    fn resize_desktop(&self, width: u32, height: u32) -> bool {
        SessionHandle::resize_desktop(self, width, height)
    }

    fn send_layout(&self, layout: &layout::Layout) -> bool {
        SessionHandle::send_layout(self, layout)
    }

    fn ack_frame(&self, frame_id: u32) -> bool {
        self.ack_gfx_frame(frame_id)
    }

    fn show_output(&self, shown: bool) -> bool {
        SessionHandle::show_output(self, shown)
    }

    fn file_copy(&self) -> Option<Box<dyn remote::FileCopy>> {
        Some(Box::new(self.clipboard_files()))
    }

    fn stats(&self) -> remote::Stats {
        SessionHandle::stats(self).shared()
    }

    fn input_wait(&self) -> String {
        SessionHandle::input_wait(self)
    }

    fn disconnect(&self) {
        SessionHandle::disconnect(self)
    }

    fn join(self: Box<Self>) {
        SessionHandle::join(*self)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for SessionHandle {
    /// Disconnects and waits for the thread. Must not run inside a `Handler` callback
    /// (the thread would wait for itself).
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            self.disconnect();
            let _ = t.join();
        }
    }
}

/// Entry point for starting connections (see [`Session::start`]).
pub struct Session;

impl Session {
    /// Start connecting on a new thread. `settings` must at least have a server set.
    /// Returns at once. Errors only if the wake event or the thread can't be created;
    /// connection failures arrive later through `Handler::disconnected`.
    pub fn start<H: Handler>(settings: Settings, handler: H) -> Result<SessionHandle, Error> {
        // Manual reset: WinPR doesn't implement auto-reset events (it logs an error and
        // creates a manual-reset one anyway). The loop resets it before draining the queue.
        let wake = unsafe { sys::CreateEventA(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
        if wake.is_null() {
            return Err(Error::Context);
        }
        let shared = Arc::new(Shared { wake: Handle(wake), stats: Arc::new(crate::stats::Counters::new()), ctx: Mutex::new(None), files: Default::default(), stop: Default::default(), input_wait: Default::default() });
        let (tx, rx) = mpsc::channel();
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("rdp-session".into())
            .spawn(move || run(settings, Box::new(handler), rx, thread_shared))
            .map_err(|e| Error::Thread(e.to_string()))?;
        Ok(SessionHandle { tx, shared, thread: Some(thread) })
    }
}

/// Rust state reachable from every callback. FreeRDP calls back from more than one
/// thread (the session thread and the dynamic-channel thread that runs the graphics
/// pipeline), so callbacks only ever get `&State`, and everything mutable is behind a
/// lock or atomic.
pub(crate) struct State {
    handler: Mutex<Box<dyn Handler>>,
    damage: Mutex<Vec<Rect>>,
    /// The clipboard channel, while connected.
    pub(crate) cliprdr: crate::clipboard::Channel,
    /// The RemoteApp channel, while connected.
    pub(crate) rail: crate::rail::Channel,
    disconnect_requested: Arc<AtomicBool>,
    /// Dynamic resolution (Display Control channel).
    pub(crate) display: crate::display::Display,
    /// Location redirection (its channel while it runs).
    pub(crate) location: Arc<crate::location::Channel>,
    /// Connection statistics (shared with the handle).
    pub(crate) stats: Arc<crate::stats::Counters>,
    /// Our graphics pipeline's batching state (when the handler asks for it).
    pub(crate) gfx: Mutex<crate::gfx::Pipeline>,
    /// Frame acknowledgements (their own lock, see `gfx::Acks`).
    pub(crate) gfx_acks: Mutex<crate::gfx::Acks>,
    /// The size of the classic planar decoder (see [`crate::planar`]).
    pub(crate) planar: Mutex<crate::planar::Fit>,
    /// When the paint batch being decoded began (Begin/EndPaint, under the update lock).
    paint_began: Mutex<Option<std::time::Instant>>,
    /// Clipboard file copy (FreeRDP's file helper, while the channel is up).
    pub(crate) files: Arc<crate::clipfiles::Files>,
    /// The previous attempt's sign-in was rejected; the next credentials prompt says so.
    logon_retry: AtomicBool,
    /// The handler gave up asking for credentials after too many rejected sign-ins
    /// ([`Handler::gave_up`]): the session ends as an authentication failure.
    auth_gave_up: AtomicBool,
    /// The connection got as far as post-connect at least once.
    connected_once: AtomicBool,
    /// The remote computer the settings named at the start: what a sign-in is told of a
    /// server redirection to another ([`AuthRequest::redirected`]).
    chosen_host: Option<String>,
    redirections: Redirections,
    /// The server's Close of a sound stream, noted as channel data comes in (see
    /// [`crate::sndclose`]).
    pub(crate) sound_close: crate::sndclose::Watch,
    /// FreeRDP's own handler of incoming channel data, which [`receive_channel_data`]
    /// passes everything on to.
    receive_next: Mutex<sys::pReceiveChannelData>,
    /// A graphics decoder lost its reference pictures: the session loop asks the server
    /// to draw the desktop afresh ([`State::request_refresh`]).
    refresh: AtomicBool,
    /// The session loop's command event, to wake it for that.
    wake: Handle,
}

impl State {
    /// Have the session thread ask the server to draw the whole desktop afresh (from any
    /// thread; see [`refresh`]).
    pub(crate) fn request_refresh(&self) {
        self.refresh.store(true, Ordering::SeqCst);
        unsafe { sys::SetEvent(self.wake.0) };
    }

    /// Lock the handler. A panic in an earlier callback must not wedge the session.
    pub(crate) fn handler(&self) -> MutexGuard<'_, Box<dyn Handler>> {
        self.handler.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Note that the local side ended the session (so it isn't reported as an error).
    fn request_disconnect(&self) {
        self.disconnect_requested.store(true, Ordering::SeqCst);
    }

    /// Whether [`request_disconnect`](Self::request_disconnect) was called.
    fn disconnect_requested(&self) -> bool {
        self.disconnect_requested.load(Ordering::SeqCst)
    }
}

#[repr(C)]
struct Ctx {
    common: sys::rdpClientContext,
    state: *const State,
}

/// The Rust state behind a FreeRDP context.
///
/// # Safety
/// `ctx` must be a context created by [`run_inner`] whose state pointer is set, and the
/// returned reference must not outlive it (it lives until the context is freed).
pub(crate) unsafe fn state<'a>(ctx: *mut sys::rdpContext) -> &'a State {
    &*(*(ctx as *mut Ctx)).state
}

/// [`state`] for callbacks that receive the instance instead of the context.
///
/// # Safety
/// As for [`state`]; `instance` must belong to such a context.
unsafe fn state_of<'a>(instance: *mut sys::freerdp) -> &'a State {
    state((*instance).context)
}

/// Sign-in attempts before a rejected password ends the session (mstsc allows retries
/// too; three keeps a typo from locking an account with a strict lockout policy).
const MAX_LOGON_ATTEMPTS: u32 = 3;

/// Session thread body: owns the state, runs the connection, then reports the reason to
/// `Handler::disconnected` exactly once.
fn run(settings: Settings, handler: Box<dyn Handler>, rx: Receiver<Command>, shared: Arc<Shared>) {
    let state = Box::into_raw(Box::new(State {
        handler: Mutex::new(handler),
        damage: Mutex::new(Vec::new()),
        cliprdr: crate::clipboard::Channel::new(),
        rail: crate::rail::Channel::new(),
        disconnect_requested: shared.stop.clone(),
        display: crate::display::Display::new(shared.wake.0),
        location: Default::default(),
        gfx: crate::gfx::new_pipeline(),
        gfx_acks: Mutex::new(Default::default()),
        planar: Mutex::new(Default::default()),
        paint_began: Mutex::new(None),
        stats: shared.stats.clone(),
        files: shared.files.clone(),
        logon_retry: AtomicBool::new(false),
        auth_gave_up: AtomicBool::new(false),
        connected_once: AtomicBool::new(false),
        chosen_host: settings.server_hostname(),
        redirections: Default::default(),
        sound_close: Default::default(),
        receive_next: Mutex::new(None),
        refresh: AtomicBool::new(false),
        wake: Handle(shared.wake.0),
    }));
    // A rejected sign-in tries again with a fresh context, the password cleared so FreeRDP
    // asks for credentials, as mstsc does (up to MAX_LOGON_ATTEMPTS in all). A fresh
    // context, because pre-connect (channels, the audio device) runs once per context.
    // run_inner carries the typed account and a certificate accepted for this session
    // into `next` (see carry_to_retry), as the context's own settings are freed with it.
    let mut settings = settings;
    let mut attempt = 1;
    let reason = loop {
        unsafe { &*state }.redirections.begin();
        let mut next = if attempt < MAX_LOGON_ATTEMPTS { settings.try_clone().ok() } else { None };
        let reason = unsafe { run_inner(settings, state, &rx, &shared, next.as_deref_mut()) };
        let st = unsafe { &*state };
        let retry = matches!(&reason, DisconnectReason::Error(e) if e.is_auth_failure())
            && !st.disconnect_requested()
            && !st.connected_once.load(Ordering::SeqCst);
        match next {
            Some(s) if retry => {
                st.logon_retry.store(true, Ordering::SeqCst);
                settings = s;
                attempt += 1;
            }
            _ => break reason,
        }
    };
    // The context and every FreeRDP thread are gone, so the state is ours alone again.
    let state = unsafe { Box::from_raw(state) };
    let mut handler = state.handler.into_inner().unwrap_or_else(PoisonError::into_inner);
    handler.disconnected(reason);
}

/// Create the context (taking ownership of `settings`), run [`session_loop`], then
/// disconnect and free everything. `shared.ctx` is set only while the context is alive.
/// `next`, the settings for a sign-in retry if there may be one, gets what this attempt
/// learned before the context's settings are freed (see [`carry_to_retry`]).
///
/// # Safety
/// `state` must stay valid until this returns; nothing else may free it meanwhile.
unsafe fn run_inner(
    settings: Settings,
    state: *const State,
    rx: &Receiver<Command>,
    shared: &Shared,
    next: Option<&mut SettingsRef>,
) -> DisconnectReason {
    let mut ep = sys::RDP_CLIENT_ENTRY_POINTS {
        Size: std::mem::size_of::<sys::RDP_CLIENT_ENTRY_POINTS>() as u32,
        Version: 1, // RDP_CLIENT_INTERFACE_VERSION
        ContextSize: std::mem::size_of::<Ctx>() as u32,
        ..Default::default()
    };
    // Ownership of the settings passes to the context.
    ep.settings = settings.into_raw();
    let ctx = sys::freerdp_client_context_new(&ep);
    if ctx.is_null() {
        return DisconnectReason::Error(Error::Context);
    }
    (*(ctx as *mut Ctx)).state = state;
    let instance = (*ctx).instance;
    install_callbacks(ctx, instance);
    *shared.ctx.lock().unwrap() = Some(CtxPtr(ctx));

    let reason = caught(|| session_loop(ctx, instance, rx, shared));

    *shared.ctx.lock().unwrap() = None;
    sys::freerdp_disconnect(instance);
    if let Some(next) = next {
        if let Err(e) = carry_to_retry(&SettingsRef::from_raw((*ctx).settings), next) {
            eprintln!("logon retry: the typed account or an accepted certificate may not carry over ({e})");
        }
    }
    sys::freerdp_client_context_free(ctx);
    reason
}

/// What `session` ended with. A panic in it (in the handler, or in our own code between
/// FreeRDP's callbacks) ends the session as an error: the connection is still taken down
/// after it, and the handler still told.
fn caught(session: impl FnOnce() -> DisconnectReason) -> DisconnectReason {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(session)).unwrap_or_else(|_| DisconnectReason::Error(Error::Thread("it panicked".into())))
}

/// Make `next` the settings for another sign-in attempt after `attempt`'s: the account
/// typed into the credentials prompt (FreeRDP writes it into the context's settings) and
/// a server, gateway or redirection certificate accepted for this session only (FreeRDP
/// keeps it there too) carry over, so the retry neither asks about the certificate again
/// nor prefills the file's account instead of the one typed. The password is cleared
/// first, so FreeRDP asks for credentials again even if a later step fails.
///
/// The RD Gateway's own credentials carry over too, since a retry follows only the remote
/// computer's rejection (the gateway let the connection through): FreeRDP would ask for
/// them again otherwise. Not when the gateway uses the computer's credentials
/// (`promptcredentialonce`): those are the ones just rejected, and carrying them would
/// sign in with them again without asking.
fn carry_to_retry(attempt: &SettingsRef, next: &mut SettingsRef) -> Result<(), Error> {
    use sys::FreeRDP_Settings_Keys_Bool as B;
    use sys::FreeRDP_Settings_Keys_String as S;
    use sys::FreeRDP_Settings_Keys_UInt32 as U;
    next.set_string(S::FreeRDP_Password, None)?;
    for key in [S::FreeRDP_Username, S::FreeRDP_Domain] {
        next.set_string(key, attempt.get_string(key).as_deref())?;
    }
    if !attempt.get_bool(B::FreeRDP_GatewayUseSameCredentials) {
        for key in [S::FreeRDP_GatewayUsername, S::FreeRDP_GatewayDomain, S::FreeRDP_GatewayPassword] {
            // (One is a password: our copy is wiped.)
            let value = attempt.get_string(key).map(zeroize::Zeroizing::new);
            next.set_string(key, value.as_ref().map(|v| v.as_str()))?;
        }
    }
    for (cert, len) in [
        (S::FreeRDP_AcceptedCert, U::FreeRDP_AcceptedCertLength),
        (S::FreeRDP_GatewayAcceptedCert, U::FreeRDP_GatewayAcceptedCertLength),
        (S::FreeRDP_RedirectionAcceptedCert, U::FreeRDP_RedirectionAcceptedCertLength),
    ] {
        // The certificate is PEM text, so it reads back whole as a string.
        let pem = attempt.get_string(cert).filter(|p| p.len() == attempt.get_u32(len) as usize);
        next.set_string(cert, pem.as_deref())?;
        next.set_u32(len, pem.as_ref().map_or(0, |p| p.len() as u32))?;
    }
    Ok(())
}

/// The context's last FreeRDP error plus the server's ERRINFO code.
///
/// # Safety
/// `ctx` must be a live context.
unsafe fn last_error(ctx: *mut sys::rdpContext) -> Error {
    let code = sys::freerdp_get_last_error(ctx);
    Error::from_code(code, sys::freerdp_error_info((*ctx).instance))
}

/// Connect (blocking), then pump FreeRDP's event handles and our command queue until
/// the session ends. Returns `Local` for our own disconnects, `Server` for a clean
/// server-side end, otherwise `Error`. Tries FreeRDP's auto-reconnect when the
/// connection breaks.
///
/// # Safety
/// `ctx`/`instance` must be a live context and its instance, used only on this thread.
unsafe fn session_loop(
    ctx: *mut sys::rdpContext,
    instance: *mut sys::freerdp,
    rx: &Receiver<Command>,
    shared: &Shared,
) -> DisconnectReason {
    if sys::freerdp_connect(instance) == 0 {
        return ended_here(state(ctx)).unwrap_or_else(|| DisconnectReason::Error(last_error(ctx)));
    }
    forget_passwords(ctx);

    let mut handles = [std::ptr::null_mut::<c_void>(); sys::MAXIMUM_WAIT_OBJECTS as usize];
    // The lock keys the handle last asked for. FreeRDP wants a focus-in after every
    // activation (reconnects and server reactivations too), which sets them on the server.
    let mut locks = 0u16;
    // The picture isn't on screen (Suppress Output sent).
    let mut hidden = false;
    loop {
        if sys::freerdp_shall_disconnect_context(ctx) != 0 {
            break;
        }
        if sys::freerdp_focus_required(instance) != 0 {
            sys::freerdp_input_send_focus_in_event((*ctx).input, locks);
        }
        let n = sys::freerdp_get_event_handles(ctx, handles.as_mut_ptr(), (handles.len() - 1) as u32);
        if n == 0 {
            return DisconnectReason::Error(last_error(ctx));
        }
        handles[n as usize] = shared.wake.0;
        if sys::WaitForMultipleObjects(n + 1, handles.as_ptr(), 0, sys::INFINITE) == sys::WAIT_FAILED {
            return DisconnectReason::Error(last_error(ctx));
        }

        // Reset first, then drain: a command sent after the reset sets the event again.
        sys::ResetEvent(shared.wake.0);
        loop {
            match rx.try_recv() {
                Ok(Command::Input(ev, queued)) => {
                    shared.input_wait.add(queued.elapsed());
                    locks = ev.toggle_states().unwrap_or(locks);
                    send_input(ctx, ev)
                }
                Ok(Command::Clip(c)) => crate::clipboard::send(ctx, c),
                Ok(Command::Resize(w, h)) => state(ctx).display.request(w, h, crate::display::Scale::of(&SettingsRef::from_raw((*ctx).settings))),
                Ok(Command::GfxAck(id)) => crate::gfx::ack(&state(ctx).gfx_acks, id),
                Ok(Command::Display(on)) => {
                    if on == hidden {
                        hidden = !on;
                        suppress_output(ctx, hidden);
                    }
                }
                Ok(Command::Layout(l)) => state(ctx).display.request_layout(&l),
                Ok(Command::Rail(c)) => crate::rail::send(ctx, c),
                Ok(Command::Disconnect) | Err(TryRecvError::Disconnected) => {
                    state(ctx).request_disconnect();
                    return DisconnectReason::Local;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if state(ctx).refresh.swap(false, Ordering::SeqCst) && !redrawn_when_shown(hidden, suppresses_output(ctx)) {
            refresh(ctx);
        }

        state(ctx).redirections.begin();
        if sys::freerdp_check_event_handles(ctx) == 0 {
            // FreeRDP tries again only after a network break with auto-reconnect on (the
            // file's `autoreconnection enabled`), calling `retry_dialog` before each try.
            // Reconnect with the monitors there are now, not those at the start.
            if let Some(l) = state(ctx).display.latest_layout() {
                if let Err(e) = SettingsRef::from_raw((*ctx).settings).set_layout(&l) {
                    eprintln!("reconnect: keeping the old monitor layout ({e})");
                }
            }
            if ended_here(state(ctx)).is_some() || sys::client_auto_reconnect(instance) == 0 {
                break;
            }
            eprintln!("reconnected");
            forget_passwords(ctx);
            match drop_stale_commands(ctx, rx, &mut locks, &mut hidden) {
                Some(reason) => return reason,
                None => guard((), || state(ctx).handler().reconnected()),
            }
            // A new connection starts with display updates on.
            if hidden {
                suppress_output(ctx, true);
            }
            continue;
        }
        if state(ctx).redirections.any() {
            // The server sent the running session to another computer, and that connection
            // is up: as after the first, FreeRDP keeps no password.
            forget_passwords(ctx);
            guard((), || state(ctx).handler().redirected());
        }
        state(ctx).stats.sample(ctx);
        state(ctx).display.flush();
    }

    if let Some(reason) = ended_here(state(ctx)) {
        return reason;
    }
    let code = sys::freerdp_get_last_error(ctx);
    let info = sys::freerdp_error_info(instance);
    if code == 0 || ended_on_purpose(info) {
        DisconnectReason::Server { error_info: info }
    } else {
        DisconnectReason::Error(last_error(ctx))
    }
}

/// Why the session ended, if we ended it, whatever FreeRDP's last error says (it takes
/// some of these for the user cancelling).
fn ended_here(st: &State) -> Option<DisconnectReason> {
    if st.disconnect_requested() {
        Some(DisconnectReason::Local)
    } else if st.auth_gave_up.load(Ordering::SeqCst) {
        Some(DisconnectReason::Error(Error::TooManyAttempts))
    } else if st.redirections.too_many() {
        Some(DisconnectReason::Error(Error::TooManyRedirections))
    } else {
        None
    }
}

/// How often the server (or the one it redirected to, and so on) may redirect one
/// connection before it is up. A farm does so once, through a broker perhaps twice;
/// FreeRDP follows any number, each a call deeper than the last.
const MAX_REDIRECTIONS: u32 = 5;

/// The server redirections of the connection being made.
#[derive(Default)]
struct Redirections {
    count: AtomicU32,
    /// One more came than [`MAX_REDIRECTIONS`]: the session ends.
    too_many: AtomicBool,
}

impl Redirections {
    /// Another connection is about to be made (or the running one carries on).
    fn begin(&self) {
        self.count.store(0, Ordering::SeqCst);
    }

    /// The server redirects: whether to follow.
    fn follow(&self) -> bool {
        if self.count.fetch_add(1, Ordering::SeqCst) >= MAX_REDIRECTIONS {
            self.too_many.store(true, Ordering::SeqCst);
        }
        !self.too_many()
    }

    /// Whether there was a redirection since [`begin`](Self::begin).
    fn any(&self) -> bool {
        self.count.load(Ordering::SeqCst) > 0
    }

    fn too_many(&self) -> bool {
        self.too_many.load(Ordering::SeqCst)
    }
}

/// FreeRDP's `Redirect` (session thread), called with the settings already changed and
/// before it connects to where the server sent us: 0 ends the connection there. A
/// disconnect asked for meanwhile counts too, since FreeRDP has just reset its own sign
/// of it.
unsafe extern "C" fn redirect(instance: *mut sys::freerdp) -> sys::BOOL {
    guard(0, || {
        let st = state_of(instance);
        i32::from(!st.disconnect_requested() && st.redirections.follow())
    })
}

/// An ERRINFO code for a session someone ended on purpose: logged off, or disconnected by
/// the user or an administrator. FreeRDP records it as the last error too, but the
/// session ended cleanly.
pub fn ended_on_purpose(error_info: u32) -> bool {
    const RPC_INITIATED_DISCONNECT: u32 = 0x1;
    const RPC_INITIATED_LOGOFF: u32 = 0x2;
    const RPC_INITIATED_DISCONNECT_BY_USER: u32 = 0xB;
    const LOGOFF_BY_USER: u32 = 0xC;
    matches!(error_info, RPC_INITIATED_DISCONNECT | RPC_INITIATED_LOGOFF | RPC_INITIATED_DISCONNECT_BY_USER | LOGOFF_BY_USER)
}

/// ERRINFO says the session was logged off (rather than disconnected).
pub fn logged_off(error_info: u32) -> bool {
    matches!(error_info, 0x2 | 0xC)
}

/// The connection is up: FreeRDP's settings hold the passwords no longer, neither the
/// set it works with nor the one it goes back to for a reconnect (FreeRDP wipes a
/// string it frees). A reconnect then asks the handler for them again, as a first
/// connection does ([`Handler::authenticate`]), where it took them from here before.
///
/// Not reached: what FreeRDP's own sign-in made of them (its NLA object keeps the
/// identity it signed in with until the connection is taken down), and a system
/// FreeRDP before 3.12, which has no way to the second set: there the settings keep
/// the passwords, and a reconnect uses them unasked.
///
/// # Safety
/// `ctx` must be a live context, used only on this thread.
unsafe fn forget_passwords(ctx: *mut sys::rdpContext) {
    #[cfg(freerdp_3_12)]
    {
        use sys::FreeRDP_Settings_Keys_String as S;
        let mut settings = SettingsRef::from_raw((*ctx).settings);
        for key in [S::FreeRDP_Password, S::FreeRDP_GatewayPassword] {
            if let Err(e) = settings.set_string(key, None) {
                eprintln!("sign-in: a password stays in FreeRDP's settings ({e})");
            }
        }
        if sys::freerdp_persist_credentials(ctx) == 0 {
            eprintln!("sign-in: a password stays in the settings FreeRDP keeps for a reconnect");
        }
    }
    #[cfg(not(freerdp_3_12))]
    let _ = ctx;
}

/// After a reconnect: drop what was queued for the old connection. Input typed while
/// the session was away isn't replayed into the new one (mstsc drops it too), frame
/// acknowledgements and clipboard replies answer the old channels. The latest desktop
/// size and layout still apply, and so do the lock keys (kept in `locks` for the
/// focus-in the new connection gets). `Some` if the local side ended the session meanwhile.
///
/// # Safety
/// `ctx` must be the live context, on the session thread.
unsafe fn drop_stale_commands(ctx: *mut sys::rdpContext, rx: &Receiver<Command>, locks: &mut u16, hidden: &mut bool) -> Option<DisconnectReason> {
    loop {
        match rx.try_recv() {
            Ok(Command::Input(ev, _)) => *locks = ev.toggle_states().unwrap_or(*locks),
            Ok(Command::Clip(_) | Command::GfxAck(_) | Command::Rail(_)) => {}
            Ok(Command::Display(on)) => *hidden = !on,
            Ok(Command::Resize(w, h)) => state(ctx).display.request(w, h, crate::display::Scale::of(&SettingsRef::from_raw((*ctx).settings))),
            Ok(Command::Layout(l)) => state(ctx).display.request_layout(&l),
            Ok(Command::Disconnect) | Err(TryRecvError::Disconnected) => {
                state(ctx).request_disconnect();
                return Some(DisconnectReason::Local);
            }
            Err(TryRecvError::Empty) => return None,
        }
    }
}

/// Send Suppress Output: display updates off (`hidden`), or on again for the whole
/// desktop. FreeRDP sends nothing when the server doesn't support it or the setting is off.
///
/// # Safety
/// `ctx` must be the live, connected context, on the session thread.
unsafe fn suppress_output(ctx: *mut sys::rdpContext, hidden: bool) {
    let update = &*(*ctx).update;
    let Some(send) = update.SuppressOutput else { return };
    let area = desktop_area(ctx);
    if send(ctx, u8::from(!hidden), if hidden { std::ptr::null() } else { &area }) == 0 {
        eprintln!("suppress output: not sent");
    }
}

/// Whether FreeRDP sends Suppress Output: the setting is on and the server takes it.
///
/// # Safety
/// `ctx` must be a live context, on the session thread.
unsafe fn suppresses_output(ctx: *mut sys::rdpContext) -> bool {
    SettingsRef::from_raw((*ctx).settings).get_bool(sys::FreeRDP_Settings_Keys_Bool::FreeRDP_SuppressOutput)
}

/// Whether the desktop needs no drawing afresh now, for it is drawn when the picture is
/// shown again: only while `hidden`, and only if the server was told so (`suppresses`).
fn redrawn_when_shown(hidden: bool, suppresses: bool) -> bool {
    hidden && suppresses
}

/// The whole desktop, as an inclusive rectangle.
///
/// # Safety
/// As for [`suppress_output`].
unsafe fn desktop_area(ctx: *mut sys::rdpContext) -> sys::RECTANGLE_16 {
    let s = SettingsRef::from_raw((*ctx).settings);
    let (w, h) = (s.get_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopWidth), s.get_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopHeight));
    sys::RECTANGLE_16 { left: 0, top: 0, right: w.saturating_sub(1).min(u16::MAX as u32) as u16, bottom: h.saturating_sub(1).min(u16::MAX as u32) as u16 }
}

/// Ask the server to draw the whole desktop afresh, for a graphics decoder that lost its
/// reference pictures (an H.264 stream whose hardware decoder failed, see
/// `media::H264Decoder::take_keyframe_request`): display updates off and on again, as
/// when the picture comes back on screen, or a Refresh Rect where the server or the
/// settings leave Suppress Output out.
///
/// # Safety
/// As for [`suppress_output`].
unsafe fn refresh(ctx: *mut sys::rdpContext) {
    eprintln!("graphics: asking the server to draw the desktop afresh");
    if suppresses_output(ctx) {
        suppress_output(ctx, true);
        suppress_output(ctx, false);
        return;
    }
    let update = &*(*ctx).update;
    let Some(send) = update.RefreshRect else { return };
    let area = desktop_area(ctx);
    if send(ctx, 1, &area) == 0 {
        eprintln!("refresh rect: not sent");
    }
}

/// Pause between reconnect attempts (the first one goes at once).
const RECONNECT_PAUSE: std::time::Duration = std::time::Duration::from_secs(3);

/// FreeRDP's `RetryDialog`, called before each reconnect attempt (`what` "connection",
/// `current` from 0) and while an Azure VM starts (`what` "arm-transport", left to
/// FreeRDP's own). Tells the handler, waits [`RECONNECT_PAUSE`] before every attempt but
/// the first, and returns the pause FreeRDP adds after a failed attempt (none: we wait
/// here, where a local disconnect can cut the wait short). -1 stops reconnecting.
unsafe extern "C" fn retry_dialog(
    instance: *mut sys::freerdp,
    what: *const c_char,
    current: usize,
    userarg: *mut c_void,
) -> sys::SSIZE_T {
    guard(-1, || {
        if what.is_null() || std::ffi::CStr::from_ptr(what).to_bytes() != b"connection" {
            return sys::client_common_retry_dialog(instance, what, current, userarg);
        }
        let ctx = (*instance).context;
        let st = state(ctx);
        let max = SettingsRef::from_raw((*ctx).settings).get_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_AutoReconnectMaxRetries);
        if current > 0 {
            let until = std::time::Instant::now() + RECONNECT_PAUSE;
            while std::time::Instant::now() < until && !st.disconnect_requested() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        if ended_here(st).is_some() {
            return -1;
        }
        st.redirections.begin();
        let attempt = u32::try_from(current).unwrap_or(u32::MAX).saturating_add(1);
        // The live tests look for this line.
        // One write, so FreeRDP's output can't split the line (stderr writes each piece).
        let line = format!("reconnecting: attempt {attempt} of {max}\n");
        eprint!("{line}");
        st.handler().reconnecting(attempt, max);
        0
    })
}

/// Translate one [`InputEvent`] into FreeRDP input calls. Coordinates are clamped to
/// 0..=65535; wheel deltas beyond ±255 are split into several events. Send failures are
/// ignored (the connection error surfaces through the event loop).
///
/// # Safety
/// `ctx` must be a live, connected context, used on the session thread.
unsafe fn send_input(ctx: *mut sys::rdpContext, ev: InputEvent) {
    let cctx = ctx as *mut sys::rdpClientContext;
    let input = (*ctx).input;
    let clamp = |v: i32| v.clamp(0, u16::MAX as i32);
    match ev {
        InputEvent::Key { scancode, down, repeat, .. } => {
            sys::freerdp_input_send_keyboard_event_ex(input, down as i32, repeat as i32, scancode);
        }
        InputEvent::Pause => {
            sys::freerdp_input_send_keyboard_pause_event(input);
        }
        InputEvent::Unicode { code, down } => {
            let flags = if down { 0 } else { sys::KBD_FLAGS_RELEASE as u16 };
            sys::freerdp_input_send_unicode_keyboard_event(input, flags, code);
        }
        InputEvent::MouseMove { x, y } => {
            sys::freerdp_client_send_button_event(cctx, 0, sys::PTR_FLAGS_MOVE as u16, clamp(x), clamp(y));
        }
        InputEvent::MouseButton { button, down, x, y } => {
            let (x, y) = (clamp(x), clamp(y));
            match button {
                MouseButton::Left | MouseButton::Right | MouseButton::Middle => {
                    let mut f = match button {
                        MouseButton::Left => sys::PTR_FLAGS_BUTTON1,
                        MouseButton::Right => sys::PTR_FLAGS_BUTTON2,
                        _ => sys::PTR_FLAGS_BUTTON3,
                    };
                    if down {
                        f |= sys::PTR_FLAGS_DOWN;
                    }
                    sys::freerdp_client_send_button_event(cctx, 0, f as u16, x, y);
                }
                MouseButton::X1 | MouseButton::X2 => {
                    let mut f = if button == MouseButton::X1 {
                        sys::PTR_XFLAGS_BUTTON1
                    } else {
                        sys::PTR_XFLAGS_BUTTON2
                    };
                    if down {
                        f |= sys::PTR_XFLAGS_DOWN;
                    }
                    sys::freerdp_client_send_extended_button_event(cctx, 0, f as u16, x, y);
                }
            }
        }
        InputEvent::RelMove { dx, dy } => {
            use sys::FreeRDP_Settings_Keys_Bool as B;
            use sys::FreeRDP_Settings_Keys_UInt32 as U;
            let s = (*ctx).settings;
            if sys::freerdp_settings_get_bool(s, B::FreeRDP_HasRelativeMouseEvent) != 0 {
                let d = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32);
                sys::freerdp_client_send_button_event(cctx, 1, sys::PTR_FLAGS_MOVE as u16, d(dx), d(dy));
            } else {
                // Absolute fallback: FreeRDP's own logs a warning per event.
                let w = sys::freerdp_settings_get_uint32(s, U::FreeRDP_DesktopWidth).max(1) as i32;
                let h = sys::freerdp_settings_get_uint32(s, U::FreeRDP_DesktopHeight).max(1) as i32;
                let x = ((*cctx).lastX + dx).clamp(0, w - 1);
                let y = ((*cctx).lastY + dy).clamp(0, h - 1);
                sys::freerdp_client_send_button_event(cctx, 0, sys::PTR_FLAGS_MOVE as u16, x, y);
            }
        }
        InputEvent::RelButton { button, down } => {
            use sys::FreeRDP_Settings_Keys_Bool as B;
            let rel = sys::freerdp_settings_get_bool((*ctx).settings, B::FreeRDP_HasRelativeMouseEvent) != 0;
            // Relative: no motion; absolute: at the last position.
            let (r, x, y) = if rel { (1, 0, 0) } else { (0, (*cctx).lastX, (*cctx).lastY) };
            match button {
                MouseButton::Left | MouseButton::Right | MouseButton::Middle => {
                    let mut f = match button {
                        MouseButton::Left => sys::PTR_FLAGS_BUTTON1,
                        MouseButton::Right => sys::PTR_FLAGS_BUTTON2,
                        _ => sys::PTR_FLAGS_BUTTON3,
                    };
                    if down {
                        f |= sys::PTR_FLAGS_DOWN;
                    }
                    sys::freerdp_client_send_button_event(cctx, r, f as u16, x, y);
                }
                MouseButton::X1 | MouseButton::X2 => {
                    let mut f = if button == MouseButton::X1 { sys::PTR_XFLAGS_BUTTON1 } else { sys::PTR_XFLAGS_BUTTON2 };
                    if down {
                        f |= sys::PTR_XFLAGS_DOWN;
                    }
                    sys::freerdp_client_send_extended_button_event(cctx, r, f as u16, x, y);
                }
            }
        }
        InputEvent::Wheel { delta, horizontal } => {
            // RDP carries a 9-bit two's-complement rotation; positive is up/right. Large
            // deltas go out as several events.
            let mut remaining = delta as i32;
            while remaining != 0 {
                let step = remaining.clamp(-255, 255);
                remaining -= step;
                let mut f = if horizontal { sys::PTR_FLAGS_HWHEEL } else { sys::PTR_FLAGS_WHEEL };
                if step < 0 {
                    f |= sys::PTR_FLAGS_WHEEL_NEGATIVE | ((step + 0x200) as u32 & sys::WheelRotationMask);
                } else {
                    f |= step as u32 & sys::WheelRotationMask;
                }
                sys::freerdp_client_send_wheel_event(cctx, f as u16);
            }
        }
        InputEvent::FocusIn { toggle_states } => {
            sys::freerdp_input_send_focus_in_event(input, toggle_states);
        }
        InputEvent::SyncLocks { toggle_states } => {
            sys::freerdp_input_send_synchronize_event(input, u32::from(toggle_states));
        }
    }
}

// ---------------------------------------------------------------------------
// Callbacks

/// Point FreeRDP's callbacks at ours. Must run right after the context is created,
/// before `freerdp_connect`.
///
/// # Safety
/// `ctx` must be a fresh client context (an `rdpClientContext`) and `instance` its instance.
unsafe fn install_callbacks(ctx: *mut sys::rdpContext, instance: *mut sys::freerdp) {
    let i = &mut *instance;
    // Since 3.33, FreeRDP's client layer puts its own wrappers in instance->PreConnect/
    // PostConnect/PostDisconnect (for /kbd:pipe) and calls the client's versions from
    // rdpClientContext, so ours go there. Older 3.x calls the instance's directly.
    #[cfg(freerdp_3_33)]
    {
        let cctx = &mut *(ctx as *mut sys::rdpClientContext);
        cctx.PreConnect = Some(pre_connect);
        cctx.PostConnect = Some(post_connect);
        cctx.PostDisconnect = Some(post_disconnect);
    }
    #[cfg(not(freerdp_3_33))]
    {
        let _ = ctx;
        i.PreConnect = Some(pre_connect);
        i.PostConnect = Some(post_connect);
        i.PostDisconnect = Some(post_disconnect);
    }

    i.LoadChannels = Some(load_channels);

    // Incoming channel data passes us first, for the server's Close of a sound stream,
    // which FreeRDP's rdpsnd doesn't pass on to its device (issue #26).
    let st = state(ctx);
    st.sound_close.reset();
    // (Each attempt has a fresh instance; one already ours mustn't chain to itself.)
    if i.ReceiveChannelData.map(|f| f as *const ()) != Some(receive_channel_data as *const ()) {
        *st.receive_next.lock().unwrap_or_else(PoisonError::into_inner) = i.ReceiveChannelData;
        i.ReceiveChannelData = Some(receive_channel_data);
    }

    // Replace every interactive default. FreeRDP's are terminal prompts on stdin, which
    // would bypass the Handler.
    i.AuthenticateEx = Some(authenticate_ex);
    i.VerifyCertificateEx = Some(verify_certificate_ex);
    i.VerifyChangedCertificateEx = Some(verify_changed_certificate_ex);
    i.PresentGatewayMessage = Some(present_gateway_message);
    i.ChooseSmartcard = Some(choose_smartcard);
    i.LogonErrorInfo = Some(logon_error_info);
    i.RetryDialog = Some(retry_dialog);
    i.Redirect = Some(redirect);
    // The token callback is variadic, which stable Rust can't define, and both of
    // FreeRDP's versions fall back to a stdin prompt. Leaving it unset makes Entra ID
    // (AAD) sign-in fail cleanly until the browser flow exists (milestone M5).
    i.GetAccessToken = None;
}

/// The instance's `LoadChannels`: FreeRDP's own, less the core input channel (MS-RDPECI)
/// unless `Settings::udp_input` asked for it. FreeRDP adds that one whenever UDP is on.
unsafe extern "C" fn load_channels(instance: *mut sys::freerdp) -> sys::BOOL {
    let loaded = sys::freerdp_client_load_channels(instance);
    let settings = (*(*instance).context).settings;
    let flags = sys::freerdp_settings_get_uint32(settings, sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_MultitransportFlags);
    if loaded != 0 && flags & sys::SOFTSYNC_TCP_TO_UDP == 0 {
        // False when it wasn't there, which is as good.
        let _ = sys::freerdp_dynamic_channel_collection_del(settings, c"rdpeci".as_ptr());
    }
    loaded
}

/// The instance's `ReceiveChannelData` (transport thread): note a sound stream's Close
/// (see [`crate::sndclose`]), then hand the chunk to FreeRDP's own handler.
unsafe extern "C" fn receive_channel_data(instance: *mut sys::freerdp, channel: u16, data: *const u8, size: usize, flags: u32, total: usize) -> sys::BOOL {
    let st = state_of(instance);
    guard((), || {
        if data.is_null() {
            return;
        }
        let name = sys::freerdp_channels_get_name_by_id(instance, channel);
        if !name.is_null() {
            st.sound_close.chunk(std::ffi::CStr::from_ptr(name).to_bytes(), std::slice::from_raw_parts(data, size), flags, total);
        }
    });
    let next = *st.receive_next.lock().unwrap_or_else(PoisonError::into_inner);
    match next {
        Some(f) => f(instance, channel, data, size, flags, total),
        None => 0,
    }
}

/// Panics must not unwind into C.
pub(crate) fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// PubSub `ChannelConnected`: hand the channel to FreeRDP's common client handler.
/// Runs on whichever thread opens the channel.
unsafe extern "C" fn on_channel_connected(context: *mut c_void, e: *const sys::ChannelConnectedEventArgs) {
    // FreeRDP's common handler wires rdpgfx/video/geometry to GDI, plus rdpei/ainput/encomsp.
    sys::freerdp_client_OnChannelConnectedEventHandler(context, e);
    // A panic in our part (or in the front end's gpu_pipeline) leaves only this channel
    // without our hooks; unwinding into C would abort the whole process.
    guard((), || channel_connected(context, e));
}

/// Our part of [`on_channel_connected`], after FreeRDP's.
unsafe fn channel_connected(context: *mut c_void, e: *const sys::ChannelConnectedEventArgs) {
    if is_cliprdr(e) {
        crate::clipboard::connected(context as *mut sys::rdpContext, (*e).pInterface as *mut _);
    } else if is_channel(e, sys::RAIL_SVC_CHANNEL_NAME) {
        crate::rail::connected(context as *mut sys::rdpContext, (*e).pInterface as *mut sys::RailClientContext);
    } else if is_channel(e, sys::LOCATION_DVC_CHANNEL_NAME) {
        crate::location::connected(context as *mut sys::rdpContext, (*e).pInterface as *mut sys::LocationClientContext);
    } else if is_channel(e, sys::DISP_DVC_CHANNEL_NAME) {
        let ctx = context as *mut sys::rdpContext;
        crate::display::connected(&state(ctx).display, (*e).pInterface as *mut sys::DispClientContext);
    } else if is_channel(e, sys::RDPGFX_DVC_CHANNEL_NAME) {
        // GDI has just set its SurfaceCommand; count commands in front of it.
        let ctx = context as *mut sys::rdpContext;
        // GDI has set the channel up; on the GPU path our callbacks replace its drawing.
        if state(ctx).handler().gpu_pipeline() {
            crate::gfx::install((*e).pInterface as *mut sys::RdpgfxClientContext);
        }
        crate::stats::hook_gfx(&state(ctx).stats, (*e).pInterface as *mut sys::RdpgfxClientContext);
    }
}

/// PubSub `ChannelDisconnected`: counterpart of [`on_channel_connected`].
unsafe extern "C" fn on_channel_disconnected(context: *mut c_void, e: *const sys::ChannelDisconnectedEventArgs) {
    // FreeRDP's handler still runs if our part panics, so the channel is torn down.
    guard((), || channel_disconnected(context, e));
    sys::freerdp_client_OnChannelDisconnectedEventHandler(context, e);
}

/// Our part of [`on_channel_disconnected`], before FreeRDP's.
unsafe fn channel_disconnected(context: *mut c_void, e: *const sys::ChannelDisconnectedEventArgs) {
    if is_cliprdr(e as *const sys::ChannelConnectedEventArgs) {
        crate::clipboard::disconnected(context as *mut sys::rdpContext, (*e).pInterface as *mut _);
    } else if is_channel(e as *const sys::ChannelConnectedEventArgs, sys::RAIL_SVC_CHANNEL_NAME) {
        crate::rail::disconnected(context as *mut sys::rdpContext, (*e).pInterface as *mut sys::RailClientContext);
    } else if is_channel(e as *const sys::ChannelConnectedEventArgs, sys::DISP_DVC_CHANNEL_NAME) {
        crate::display::disconnected(&state(context as *mut sys::rdpContext).display);
    } else if is_channel(e as *const sys::ChannelConnectedEventArgs, sys::RDPGFX_DVC_CHANNEL_NAME) {
        let st = state(context as *mut sys::rdpContext);
        crate::gfx::disconnected(&st.gfx, &st.gfx_acks);
    }
}

/// True if a channel event is for cliprdr with an interface attached. Both event
/// structs start with the same `e`, `name`, `pInterface` fields.
unsafe fn is_cliprdr(e: *const sys::ChannelConnectedEventArgs) -> bool {
    is_channel(e, sys::CLIPRDR_SVC_CHANNEL_NAME)
}

/// True if a channel event is for the channel `name` (NUL-terminated, as bindgen gives
/// channel-name constants) and has an interface attached.
unsafe fn is_channel(e: *const sys::ChannelConnectedEventArgs, name: &[u8]) -> bool {
    let e = &*e;
    !e.name.is_null() && !e.pInterface.is_null() && std::ffi::CStr::from_ptr(e.name).to_bytes_with_nul() == name
}

/// Certificates accepted under FreeRDP's old file names, for the computer and the gateway.
fn carry_over_certificates(s: &SettingsRef) {
    use sys::FreeRDP_Settings_Keys_String as S;
    use sys::FreeRDP_Settings_Keys_UInt32 as U;
    let Some(config) = s.get_string(S::FreeRDP_ConfigPath) else { return };
    // FreeRDP looks the computer up under the certificate's name, if one is set.
    let computer = s.get_string(S::FreeRDP_CertificateName).or_else(|| s.server_hostname());
    for (host, port) in [(computer, U::FreeRDP_ServerPort), (s.get_string(S::FreeRDP_GatewayHostname), U::FreeRDP_GatewayPort)] {
        if let Some(host) = host {
            crate::certstore::carry_over(config.as_ref(), &host, s.get_u32(port));
        }
    }
}

/// Before connecting (session thread): subscribe to channel events and adjust settings.
/// Returning 0 (also after a panic) aborts the connection.
unsafe extern "C" fn pre_connect(instance: *mut sys::freerdp) -> sys::BOOL {
    guard(0, || {
        let ctx = (*instance).context;
        // Ended before this connect got going (the abort event is reset when it starts,
        // and isn't set before the context is known): stop here, before any prompt. The
        // session loop takes the failed connect for a local end.
        if state(ctx).disconnect_requested() {
            return 0;
        }
        let ps = (*ctx).pubSub;
        let connected: sys::pChannelConnectedEventHandler = Some(on_channel_connected);
        let disconnected: sys::pChannelDisconnectedEventHandler = Some(on_channel_disconnected);
        if sys::PubSub_Subscribe(ps, c"ChannelConnected".as_ptr(), connected) < 0
            || sys::PubSub_Subscribe(ps, c"ChannelDisconnected".as_ptr(), disconnected) < 0
        {
            return 0;
        }
        let mut s = SettingsRef::from_raw((*ctx).settings);
        if s.set_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_OsMajorType, sys::OSMAJORTYPE_UNIX).is_err() {
            return 0;
        }
        // H.264 off means AVC444 off, whichever source of settings came last (issue #32).
        if s.no_avc444_without_h264().is_err() {
            return 0;
        }
        carry_over_certificates(&s);
        // Like Windows: Kerberos needs a host name for the TERMSRV/<host> SPN, so for an IP
        // literal Negotiate goes straight to NTLM. Otherwise every attempt waits out KDC
        // discovery (around 30 s) before falling back.
        use sys::FreeRDP_Settings_Keys_String as S;
        if s.get_string(S::FreeRDP_AuthenticationPackageList).is_none()
            && s.server_hostname().is_some_and(|h| is_ip_literal(&h))
            && s.set_string(S::FreeRDP_AuthenticationPackageList, Some("!kerberos,!u2u")).is_err()
        {
            return 0;
        }
        // Before 3.33 the geometry channel takes one instance only, but the server opens
        // one per redirected video, so the second video fails (and logs errors). Without
        // video redirection, video stays in the desktop's own graphics stream.
        #[cfg(not(freerdp_3_33))]
        {
            use sys::FreeRDP_Settings_Keys_Bool as B;
            if s.set_bool(B::FreeRDP_SupportGeometryTracking, false).is_err()
                || s.set_bool(B::FreeRDP_SupportVideoOptimized, false).is_err()
            {
                return 0;
            }
        }
        // Video redirection draws through GDI, which our GPU pipeline replaces; video
        // then comes in the desktop's own graphics stream.
        if state(ctx).handler().gpu_pipeline() {
            use sys::FreeRDP_Settings_Keys_Bool as B;
            if s.set_bool(B::FreeRDP_SupportGeometryTracking, false).is_err()
                || s.set_bool(B::FreeRDP_SupportVideoOptimized, false).is_err()
            {
                return 0;
            }
        }
        // Remote audio through the handler's player (jitter buffer) instead of FreeRDP's
        // PulseAudio backend, when it has one.
        let target = state(ctx).handler().audio_target_ms();
        if let Some(ms) = target {
            let quality = state(ctx).handler().audio_quality();
            if !crate::audio::install((*ctx).settings, ms, quality) {
                return 0;
            }
        }
        // Pointer shapes and positions on a channel of their own (MS-RDPEMSC), when the
        // server offers it.
        if !crate::mousecursor::install((*ctx).settings) {
            return 0;
        }
        quiet_certificate_banners();
        1
    })
}

/// For a certificate that isn't stored yet, FreeRDP logs "CERTIFICATE NAME MISMATCH" and
/// "REMOTE HOST IDENTIFICATION HAS CHANGED" banners (the latter even when nothing was
/// stored) before asking. The certificate callback, and so the user's prompt, gets all
/// of it, so FreeRDP's certificate logging is cut to fatal messages. A connection that
/// fails over TLS still ends with its own error. Left alone when the user set
/// `WLOG_LEVEL` or `WLOG_FILTER`.
fn quiet_certificate_banners() {
    if std::env::var_os("WLOG_LEVEL").is_some() || std::env::var_os("WLOG_FILTER").is_some() {
        return;
    }
    unsafe {
        let log = sys::WLog_Get(c"com.freerdp.crypto".as_ptr());
        if !log.is_null() {
            sys::WLog_SetLogLevel(log, sys::wLogLevel::WLOG_FATAL);
        }
    }
}

/// True for an IPv4 or IPv6 literal, with or without brackets (no port).
fn is_ip_literal(host: &str) -> bool {
    host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok()
}

/// After the connection is up (session thread): create the BGRA32 GDI surface, hook the
/// paint callbacks and tell the handler. Returning 0 disconnects.
unsafe extern "C" fn post_connect(instance: *mut sys::freerdp) -> sys::BOOL {
    guard(0, || {
        let ctx = (*instance).context;
        if sys::gdi_init(instance, PIXEL_FORMAT_BGRA32) == 0 {
            return 0;
        }
        let update = &mut *(*ctx).update;
        update.BeginPaint = Some(begin_paint);
        update.EndPaint = Some(end_paint);
        update.DesktopResize = Some(desktop_resize);
        update.SetKeyboardIndicators = Some(keyboard_indicators);
        update.SaveSessionInfo = Some(save_session_info);
        crate::pointer::register(ctx);
        crate::planar::hook_bitmaps(ctx);
        let gdi = &*(*ctx).gdi;
        let user = SettingsRef::from_raw((*ctx).settings)
            .get_string(sys::FreeRDP_Settings_Keys_String::FreeRDP_Username)
            .filter(|u| !u.is_empty());
        state(ctx).connected_once.store(true, Ordering::SeqCst);
        let mut h = state(ctx).handler();
        if let Some(u) = user {
            h.signed_in(&u);
        }
        // With NLA the server checked the credentials before letting us in.
        let protocol = sys::freerdp_settings_get_uint32((*ctx).settings, sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_SelectedProtocol);
        if checked_by_nla(protocol) {
            h.logged_on();
        }
        h.connected(gdi.width as u32, gdi.height as u32);
        1
    })
}

/// After disconnecting (session thread): free the GDI surface if one was created.
unsafe extern "C" fn post_disconnect(instance: *mut sys::freerdp) {
    guard((), || {
        let ctx = (*instance).context;
        if !ctx.is_null() && !(*ctx).gdi.is_null() {
            sys::gdi_free(instance);
        }
    })
}

/// The primary surface's invalid-region tracker, or `None` before `gdi_init` or after free.
///
/// # Safety
/// `ctx` must be a live context; call only while holding FreeRDP's update lock (inside
/// Begin/EndPaint).
unsafe fn invalid_region(ctx: *mut sys::rdpContext) -> Option<*mut sys::GDI_WND> {
    let gdi = (*ctx).gdi;
    if gdi.is_null() || (*gdi).primary.is_null() {
        return None;
    }
    let hdc = (*(*gdi).primary).hdc;
    if hdc.is_null() || (*hdc).hwnd.is_null() || (*(*hdc).hwnd).invalid.is_null() {
        return None;
    }
    Some((*hdc).hwnd)
}

/// Start of a paint batch (update lock held; session or channel thread): clear damage.
unsafe extern "C" fn begin_paint(ctx: *mut sys::rdpContext) -> sys::BOOL {
    guard(0, || {
        if let Some(hwnd) = invalid_region(ctx) {
            (*(*hwnd).invalid).null = 1;
            (*hwnd).ninvalid = 0;
        }
        *state(ctx).paint_began.lock().unwrap_or_else(PoisonError::into_inner) = Some(std::time::Instant::now());
        1
    })
}

/// End of a paint batch (update lock held; session or channel thread): pass the frame and
/// its damage rectangles to the handler. Skipped when nothing changed or output is suppressed.
unsafe extern "C" fn end_paint(ctx: *mut sys::rdpContext) -> sys::BOOL {
    guard(0, || {
        let Some(hwnd) = invalid_region(ctx) else { return 1 };
        let gdi = &*(*ctx).gdi;
        if gdi.suppressOutput != 0 || (*(*hwnd).invalid).null != 0 || (*hwnd).ninvalid < 1 {
            return 1;
        }
        let st = state(ctx);
        let decode = st.paint_began.lock().unwrap_or_else(PoisonError::into_inner).take().map(|t| t.elapsed());
        // Lock order is always damage, then handler.
        let mut damage = st.damage.lock().unwrap_or_else(PoisonError::into_inner);
        damage.clear();
        let rects = std::slice::from_raw_parts((*hwnd).cinvalid, (*hwnd).ninvalid as usize);
        damage.extend(rects.iter().map(|r| Rect { x: r.x, y: r.y, width: r.w, height: r.h }));
        let len = gdi.stride as usize * gdi.height as usize;
        let frame = Frame {
            data: std::slice::from_raw_parts(gdi.primary_buffer, len),
            stride: gdi.stride as usize,
            width: gdi.width as u32,
            height: gdi.height as u32,
            damage: &damage,
            decode,
        };
        st.handler().frame(&frame);
        1
    })
}

/// The server changed the desktop size (update lock held): resize the GDI surface to the
/// new settings and tell the handler. Returning 0 ends the session.
unsafe extern "C" fn desktop_resize(ctx: *mut sys::rdpContext) -> sys::BOOL {
    guard(0, || {
        let s = SettingsRef::from_raw((*ctx).settings);
        let w = s.get_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopWidth);
        let h = s.get_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopHeight);
        if sys::gdi_resize((*ctx).gdi, w, h) == 0 {
            return 0;
        }
        // FreeRDP sizes the classic codecs to the new desktop once this returns.
        state(ctx).planar.lock().unwrap_or_else(PoisonError::into_inner).forget();
        state(ctx).handler().desktop_resized(w, h);
        1
    })
}

/// Keyboard LED state from the server (session thread, no update lock).
unsafe extern "C" fn keyboard_indicators(ctx: *mut sys::rdpContext, flags: u16) -> sys::BOOL {
    guard(0, || {
        state(ctx).handler().keyboard_indicators(flags);
        1
    })
}

/// RD Gateway consent or service message (session thread). Returns 1 to continue, 0 to
/// refuse; a panic refuses.
unsafe extern "C" fn present_gateway_message(
    instance: *mut sys::freerdp,
    kind: u32,
    display_mandatory: sys::BOOL,
    consent_mandatory: sys::BOOL,
    length: usize,
    message: *const sys::WCHAR,
) -> sys::BOOL {
    // Fail closed: a panic or bad data never counts as consent.
    guard(0, || {
        // `length` is in bytes. The text may start at an odd address (it follows a string
        // of the gateway's chosen length), so it is read as bytes, never as a &[u16].
        let text = if message.is_null() {
            String::new()
        } else {
            crate::ffi_util::utf16le_lossy(std::slice::from_raw_parts(message as *const u8, length))
        };
        let msg = GatewayMessage {
            is_consent: kind == sys::GATEWAY_MESSAGE_CONSENT,
            text: text.trim_end_matches('\0').to_string(),
            display_mandatory: display_mandatory != 0,
            consent_mandatory: consent_mandatory != 0,
        };
        let st = state_of(instance);
        gateway_answer(&mut **st.handler(), &st.disconnect_requested, &msg) as sys::BOOL
    })
}

/// The handler's answer to a gateway message. A refusal ends the session: the gateway
/// sends its terms again with every tunnel, so auto-reconnect would ask again before each
/// attempt.
fn gateway_answer(handler: &mut dyn Handler, stop: &AtomicBool, msg: &GatewayMessage) -> bool {
    let ok = handler.gateway_message(msg);
    if !ok {
        stop.store(true, Ordering::SeqCst);
    }
    ok
}

/// Pick a smart card certificate (session thread). Writes `*choice` and returns 1, or
/// returns 0 to cancel (also for an out-of-range index or a panic).
unsafe extern "C" fn choose_smartcard(
    instance: *mut sys::freerdp,
    cert_list: *mut *mut sys::SmartcardCertInfo,
    count: u32,
    choice: *mut u32,
    gateway: sys::BOOL,
) -> sys::BOOL {
    guard(0, || {
        if cert_list.is_null() || choice.is_null() {
            return 0;
        }
        let certs: Vec<SmartcardCert> = std::slice::from_raw_parts(cert_list, count as usize)
            .iter()
            .map(|&c| {
                if c.is_null() {
                    return SmartcardCert { reader: String::new(), subject: String::new(), issuer: String::new(), upn: String::new() };
                }
                let c = &*c;
                SmartcardCert {
                    reader: wide_to_string(c.reader),
                    subject: cstr_opt(c.subject).unwrap_or_default(),
                    issuer: cstr_opt(c.issuer).unwrap_or_default(),
                    upn: cstr_opt(c.upn).unwrap_or_default(),
                }
            })
            .collect();
        match state_of(instance).handler().choose_smartcard(&certs, gateway != 0) {
            Some(i) if i < certs.len() => {
                *choice = i as u32;
                1
            }
            _ => 0,
        }
    })
}

/// Whether the negotiated security protocol checked the credentials before the
/// connection: CredSSP (`PROTOCOL_HYBRID`, `PROTOCOL_HYBRID_EX`).
fn checked_by_nla(selected_protocol: u32) -> bool {
    const PROTOCOL_HYBRID: u32 = 0x2;
    const PROTOCOL_HYBRID_EX: u32 = 0x8;
    selected_protocol & (PROTOCOL_HYBRID | PROTOCOL_HYBRID_EX) != 0
}

/// Save Session Info (session thread): a logon notice says the user is signed in
/// (`INFO_TYPE_LOGON`, `_LONG`, `_PLAIN_NOTIFY`); the auto-reconnect cookie and logon
/// errors (`INFO_TYPE_LOGON_EXTENDED_INF`) are FreeRDP's to keep. Always returns TRUE.
unsafe extern "C" fn save_session_info(ctx: *mut sys::rdpContext, kind: u32, _data: *const c_void) -> sys::BOOL {
    guard(1, || {
        if kind <= 2 {
            state(ctx).handler().logged_on();
        }
        1
    })
}

/// Logon notification (session thread). Informational only; always returns 1.
unsafe extern "C" fn logon_error_info(instance: *mut sys::freerdp, data: u32, kind: u32) -> c_int {
    guard(1, || {
        let err = LogonError {
            data,
            kind,
            data_name: cstr_static(sys::freerdp_get_logon_error_info_data(data)).to_string(),
            kind_name: cstr_static(sys::freerdp_get_logon_error_info_type(kind)).to_string(),
        };
        state_of(instance).handler().logon_error(&err);
        1
    })
}

/// Map FreeRDP's auth reason; unknown values are kept as `Other`.
fn auth_reason(r: sys::rdp_auth_reason::Type) -> AuthReason {
    use sys::rdp_auth_reason::*;
    match r {
        AUTH_NLA => AuthReason::Nla,
        AUTH_TLS => AuthReason::Tls,
        AUTH_RDP => AuthReason::Rdp,
        GW_AUTH_HTTP | GW_AUTH_RDG | GW_AUTH_RPC => AuthReason::Gateway,
        AUTH_SMARTCARD_PIN => AuthReason::SmartcardPin,
        AUTH_RDSTLS => AuthReason::Rdstls,
        AUTH_FIDO_PIN => AuthReason::FidoPin,
        other => AuthReason::Other(other),
    }
}

/// The server redirection that led from the host the user `chose` to the one connected
/// to `now`, if they differ (a farm may also send the client back to the same name).
fn redirection(chose: Option<&str>, now: Option<&str>) -> Option<Redirection> {
    let (from, to) = (chose?, now?);
    (!from.eq_ignore_ascii_case(to)).then(|| Redirection { from: from.into(), to: to.into() })
}

/// Credentials request (session thread). Replaces FreeRDP's malloc'ed strings with the
/// handler's answer (the old password is wiped first) and returns 1. Returns 0 to cancel
/// when the handler says no or panics.
unsafe extern "C" fn authenticate_ex(
    instance: *mut sys::freerdp,
    username: *mut *mut c_char,
    password: *mut *mut c_char,
    domain: *mut *mut c_char,
    reason: sys::rdp_auth_reason::Type,
) -> sys::BOOL {
    guard(0, || {
        let read = |p: *mut *mut c_char| if p.is_null() { None } else { cstr_opt(*p) };
        let reason = auth_reason(reason);
        use sys::FreeRDP_Settings_Keys_String as S;
        let settings = SettingsRef::from_raw((*(*instance).context).settings);
        let host = settings
            .get_string(if reason == AuthReason::Gateway { S::FreeRDP_GatewayHostname } else { S::FreeRDP_ServerHostname })
            .filter(|h| !h.is_empty());
        // A retry follows a rejection by the remote computer, so the request it labels is
        // the computer's, not the gateway's that comes first in each attempt, unless the
        // gateway uses the computer's credentials (then it is the only request).
        let for_server = reason != AuthReason::Gateway
            || settings.get_bool(sys::FreeRDP_Settings_Keys_Bool::FreeRDP_GatewayUseSameCredentials);
        let redirected = redirection(state_of(instance).chosen_host.as_deref(), settings.server_hostname().as_deref()).filter(|_| for_server);
        let req = AuthRequest {
            reason,
            redirected,
            host,
            username: read(username),
            domain: read(domain),
            has_password: !password.is_null() && !(*password).is_null(),
            retry: for_server && state_of(instance).logon_retry.swap(false, Ordering::SeqCst),
        };
        let st = state_of(instance);
        let mut handler = st.handler();
        let answer = handler.authenticate(&req);
        let gave_up = answer.is_none() && handler.gave_up();
        drop(handler);
        match answer {
            Some(c) => {
                if !password.is_null() {
                    wipe_c_string(*password);
                }
                replace_c_string(username, c.username.as_deref());
                replace_c_string(domain, c.domain.as_deref());
                replace_c_string(password, c.password.as_deref());
                1
            }
            // Giving up after rejected sign-ins is an authentication failure; any other
            // `None` is the user cancelling, a local end.
            None if gave_up => {
                st.auth_gave_up.store(true, Ordering::SeqCst);
                0
            }
            None => {
                st.request_disconnect();
                0
            }
        }
    })
}

/// FreeRDP's certificate answer codes: 0 reject, 1 accept and store, 2 accept once.
fn decision_code(d: CertificateDecision) -> u32 {
    match d {
        CertificateDecision::Reject => 0,
        CertificateDecision::AcceptPermanently => 1,
        CertificateDecision::AcceptThisSession => 2,
    }
}

/// The `VERIFY_CERT_FLAG_*` of the certificate callbacks. Named here, since the header has
/// them as an enum from 3.34 on and as macros before, which bindgen gives different names.
mod cert_flag {
    pub const REDIRECT: u32 = 0x10;
    pub const GATEWAY: u32 = 0x20;
    pub const CHANGED: u32 = 0x40;
    pub const MISMATCH: u32 = 0x80;
    pub const FP_IS_PEM: u32 = 0x200;
}

/// Collect certificate callback arguments into a [`CertificateInfo`]; null strings become "".
///
/// # Safety
/// Each pointer must be null or a valid NUL-terminated string.
#[allow(clippy::too_many_arguments)]
unsafe fn cert_info(
    host: *const c_char,
    port: u16,
    common_name: *const c_char,
    subject: *const c_char,
    issuer: *const c_char,
    fingerprint: *const c_char,
    flags: u32,
) -> CertificateInfo {
    let s = |p| cstr_opt(p).unwrap_or_default();
    CertificateInfo {
        host: s(host),
        port,
        common_name: s(common_name),
        subject: s(subject),
        issuer: s(issuer),
        fingerprint: s(fingerprint),
        fingerprint_is_pem: flags & cert_flag::FP_IS_PEM != 0,
        changed: flags & cert_flag::CHANGED != 0,
        old_subject: None,
        old_issuer: None,
        old_fingerprint: None,
        mismatch: flags & cert_flag::MISMATCH != 0,
        gateway: flags & cert_flag::GATEWAY != 0,
        redirect: flags & cert_flag::REDIRECT != 0,
    }
}

/// Unknown server or gateway certificate (session thread). Returns a [`decision_code`];
/// a panic rejects.
unsafe extern "C" fn verify_certificate_ex(
    instance: *mut sys::freerdp,
    host: *const c_char,
    port: u16,
    common_name: *const c_char,
    subject: *const c_char,
    issuer: *const c_char,
    fingerprint: *const c_char,
    flags: u32,
) -> u32 {
    guard(0, || {
        let info = cert_info(host, port, common_name, subject, issuer, fingerprint, flags);
        decision_code(state_of(instance).handler().verify_certificate(&info))
    })
}

/// Certificate differs from the stored one for this host (session thread). Same contract
/// as [`verify_certificate_ex`], with the old certificate's details filled in.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn verify_changed_certificate_ex(
    instance: *mut sys::freerdp,
    host: *const c_char,
    port: u16,
    common_name: *const c_char,
    subject: *const c_char,
    issuer: *const c_char,
    new_fingerprint: *const c_char,
    old_subject: *const c_char,
    old_issuer: *const c_char,
    old_fingerprint: *const c_char,
    flags: u32,
) -> u32 {
    guard(0, || {
        let mut info = cert_info(host, port, common_name, subject, issuer, new_fingerprint, flags);
        info.changed = true;
        info.old_subject = cstr_opt(old_subject);
        info.old_issuer = cstr_opt(old_issuer);
        info.old_fingerprint = cstr_opt(old_fingerprint);
        decision_code(state_of(instance).handler().verify_certificate(&info))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    struct Recorder(Sender<DisconnectReason>);
    impl Handler for Recorder {
        fn disconnected(&mut self, reason: DisconnectReason) {
            let _ = self.0.send(reason);
        }
    }

    fn settings_for(host: &str, port: u16) -> Settings {
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        s.set_server(host, port).unwrap();
        s.set_u32(sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_TcpConnectTimeout, 2000).unwrap();
        s
    }

    #[test]
    fn refused_connection_reports_error() {
        // Port 1 on loopback is closed, so the connection is refused at once.
        let (tx, rx) = channel();
        let h = Session::start(settings_for("127.0.0.1", 1), Recorder(tx)).unwrap();
        let reason = rx.recv_timeout(Duration::from_secs(20)).expect("no disconnect callback");
        assert!(matches!(reason, DisconnectReason::Error(Error::FreeRdp { .. })), "{reason:?}");
        h.join();
    }

    #[test]
    fn the_handle_is_rdps_backend() {
        // The session's shared code holds the handle as a protocol-free Backend; RDP's
        // glue gets the handle back from it for what only RDP has.
        let (tx, rx) = channel();
        let b: Box<dyn remote::Backend> = Box::new(Session::start(settings_for("127.0.0.1", 1), Recorder(tx)).unwrap());
        assert!(b.as_any().downcast_ref::<SessionHandle>().is_some());
        assert_eq!(b.capabilities(), remote::Capabilities::ALL);
        // File copy and the statistics come through the trait, in RDP's words.
        assert!(b.file_copy().is_some_and(|f| !f.available()));
        assert_eq!(b.stats().codec, "legacy bitmaps (no graphics pipeline)");
        // Calls through the trait reach the handle: a disconnect ends the session (here
        // the refused connection may end it first), and join waits for its thread.
        b.disconnect();
        rx.recv_timeout(Duration::from_secs(20)).expect("no disconnect callback");
        b.join();
    }

    #[test]
    fn disconnect_interrupts_connect() {
        // A TCP listener that accepts and then says nothing: freerdp_connect blocks in
        // negotiation until it's aborted.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _accept = std::thread::spawn(move || {
            let conn = listener.accept();
            std::thread::sleep(Duration::from_secs(30));
            drop(conn);
        });
        let (tx, rx) = channel();
        let h = Session::start(settings_for("127.0.0.1", port), Recorder(tx)).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        h.disconnect();
        let reason = rx.recv_timeout(Duration::from_secs(10)).expect("abort did not end the session");
        assert!(
            matches!(reason, DisconnectReason::Local | DisconnectReason::Error(_)),
            "{reason:?}"
        );
        h.join();
    }

    #[test]
    fn refused_gateway_terms_end_the_session() {
        struct Answer(bool);
        impl Handler for Answer {
            fn gateway_message(&mut self, _: &GatewayMessage) -> bool {
                self.0
            }
        }
        let msg = GatewayMessage { is_consent: true, text: "Terms".into(), display_mandatory: true, consent_mandatory: true };
        let stop = AtomicBool::new(false);
        assert!(gateway_answer(&mut Answer(true), &stop, &msg));
        assert!(!stop.load(Ordering::SeqCst));
        assert!(!gateway_answer(&mut Answer(false), &stop, &msg));
        assert!(stop.load(Ordering::SeqCst), "a refusal must stop auto-reconnect");
    }

    #[test]
    fn redirections_are_followed_a_few_times_for_each_connection() {
        let r = Redirections::default();
        for _ in 0..3 {
            r.begin();
            assert!(!r.any());
            assert!((0..MAX_REDIRECTIONS).all(|_| r.follow()));
            assert!(r.any() && !r.too_many());
        }
        // One too many ends the session for good, not only this attempt.
        assert!(!r.follow() && r.too_many());
        r.begin();
        assert!(!r.follow() && r.too_many());
    }

    #[test]
    fn a_redirection_is_to_a_host_other_than_the_one_chosen() {
        let to = |now| redirection(Some("farm.example"), Some(now));
        assert_eq!(to("host7.example"), Some(Redirection { from: "farm.example".into(), to: "host7.example".into() }));
        assert_eq!(to("FARM.example"), None);
        assert_eq!(redirection(None, Some("x")), None);
    }

    #[test]
    fn a_panic_ends_the_session_as_an_error() {
        assert_eq!(caught(|| DisconnectReason::Local), DisconnectReason::Local);
        let quiet = || std::panic::resume_unwind(Box::new(()));
        assert!(matches!(caught(quiet), DisconnectReason::Error(Error::Thread(_))));
    }

    /// Hidden, a server that wasn't told so (Suppress Output off) draws nothing afresh
    /// when the picture comes back: it is asked at once.
    #[test]
    fn a_hidden_picture_waits_only_if_the_server_draws_it_when_shown() {
        assert!(redrawn_when_shown(true, true));
        assert!(!redrawn_when_shown(true, false) && !redrawn_when_shown(false, true));
    }

    #[test]
    fn retry_keeps_the_typed_account_and_accepted_certificates() {
        use sys::FreeRDP_Settings_Keys_String as S;
        use sys::FreeRDP_Settings_Keys_UInt32 as U;
        // Before attempt 1: the file's account and password, nothing accepted yet.
        let mut next = settings_for("192.0.2.1", 3389);
        next.set_string(S::FreeRDP_Username, Some("alice")).unwrap();
        next.set_string(S::FreeRDP_Domain, Some("FILE")).unwrap();
        next.set_string(S::FreeRDP_Password, Some("from the file")).unwrap();
        // During attempt 1: another account typed, the certificates accepted for this session.
        let mut attempt = next.try_clone().unwrap();
        attempt.set_string(S::FreeRDP_Username, Some("bob")).unwrap();
        attempt.set_string(S::FreeRDP_Domain, Some("CORP")).unwrap();
        attempt.set_string(S::FreeRDP_Password, Some("mistyped")).unwrap();
        let pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
        attempt.set_string(S::FreeRDP_AcceptedCert, Some(pem)).unwrap();
        attempt.set_u32(U::FreeRDP_AcceptedCertLength, pem.len() as u32).unwrap();
        attempt.set_string(S::FreeRDP_GatewayAcceptedCert, Some(pem)).unwrap();
        attempt.set_u32(U::FreeRDP_GatewayAcceptedCertLength, pem.len() as u32).unwrap();

        carry_to_retry(&attempt, &mut next).unwrap();
        assert_eq!(next.get_string(S::FreeRDP_Username).as_deref(), Some("bob"));
        assert_eq!(next.get_string(S::FreeRDP_Domain).as_deref(), Some("CORP"));
        assert_eq!(next.get_string(S::FreeRDP_Password), None, "the password is asked again");
        for (cert, len) in [
            (S::FreeRDP_AcceptedCert, U::FreeRDP_AcceptedCertLength),
            (S::FreeRDP_GatewayAcceptedCert, U::FreeRDP_GatewayAcceptedCertLength),
        ] {
            assert_eq!(next.get_string(cert).as_deref(), Some(pem));
            assert_eq!(next.get_u32(len) as usize, pem.len());
        }
        // The rest stays as it was before attempt 1.
        assert_eq!(next.server_hostname().as_deref(), Some("192.0.2.1"));
        assert_eq!(next.get_string(S::FreeRDP_GatewayPassword), None, "no gateway credentials were given");

        // Nothing accepted (or a length that doesn't match): nothing carried over.
        let mut attempt = settings_for("192.0.2.1", 3389);
        attempt.set_string(S::FreeRDP_GatewayAcceptedCert, Some(pem)).unwrap();
        attempt.set_u32(U::FreeRDP_GatewayAcceptedCertLength, 3).unwrap();
        carry_to_retry(&attempt, &mut next).unwrap();
        assert_eq!((next.get_string(S::FreeRDP_AcceptedCert), next.get_u32(U::FreeRDP_AcceptedCertLength)), (None, 0));
        assert_eq!((next.get_string(S::FreeRDP_GatewayAcceptedCert), next.get_u32(U::FreeRDP_GatewayAcceptedCertLength)), (None, 0));
    }

    /// Review 2026-12-20 #8, #19: the gateway's own credentials, accepted in attempt 1,
    /// carry over (FreeRDP would ask for them again); when the gateway uses the computer's
    /// credentials, they are the rejected ones and don't.
    #[test]
    fn retry_keeps_the_gateway_credentials_unless_they_are_the_servers() {
        use sys::FreeRDP_Settings_Keys_Bool as B;
        use sys::FreeRDP_Settings_Keys_String as S;
        for same in [false, true] {
            let mut next = settings_for("192.0.2.1", 3389);
            next.set_bool(B::FreeRDP_GatewayUseSameCredentials, same).unwrap();
            let mut attempt = next.try_clone().unwrap();
            attempt.set_string(S::FreeRDP_GatewayUsername, Some("gwuser")).unwrap();
            attempt.set_string(S::FreeRDP_GatewayDomain, Some("GW")).unwrap();
            attempt.set_string(S::FreeRDP_GatewayPassword, Some("gateway secret")).unwrap();
            attempt.set_string(S::FreeRDP_Password, Some("mistyped")).unwrap();
            carry_to_retry(&attempt, &mut next).unwrap();
            let carried = (next.get_string(S::FreeRDP_GatewayUsername), next.get_string(S::FreeRDP_GatewayDomain), next.get_string(S::FreeRDP_GatewayPassword));
            if same {
                assert_eq!(carried, (None, None, None));
            } else {
                assert_eq!(carried, (Some("gwuser".into()), Some("GW".into()), Some("gateway secret".into())));
            }
            assert_eq!(next.get_string(S::FreeRDP_Password), None);
        }
    }

    #[test]
    fn wake_event_stays_set_until_reset() {
        // The session loop depends on this: manual-reset, so a wait doesn't clear it.
        unsafe {
            let ev = sys::CreateEventA(std::ptr::null_mut(), 1, 0, std::ptr::null());
            assert!(!ev.is_null());
            assert_eq!(sys::WaitForMultipleObjects(1, &ev, 0, 0), sys::WAIT_TIMEOUT);
            sys::SetEvent(ev);
            assert_eq!(sys::WaitForMultipleObjects(1, &ev, 0, 0), sys::WAIT_OBJECT_0);
            assert_eq!(sys::WaitForMultipleObjects(1, &ev, 0, 0), sys::WAIT_OBJECT_0);
            sys::ResetEvent(ev);
            assert_eq!(sys::WaitForMultipleObjects(1, &ev, 0, 0), sys::WAIT_TIMEOUT);
            sys::CloseHandle(ev);
        }
    }

    #[test]
    fn only_credssp_counts_as_checked_credentials() {
        // PROTOCOL_RDP, _SSL, _HYBRID, _RDSTLS, _HYBRID_EX, _RDSAAD.
        assert!(!checked_by_nla(0) && !checked_by_nla(0x1) && !checked_by_nla(0x4) && !checked_by_nla(0x10));
        assert!(checked_by_nla(0x2) && checked_by_nla(0x8) && checked_by_nla(0x1 | 0x8));
    }

    #[test]
    fn ip_literals_skip_kerberos() {
        assert!(is_ip_literal("192.0.2.10"));
        assert!(is_ip_literal("[fe80::1]"));
        assert!(is_ip_literal("::1"));
        assert!(!is_ip_literal("dev-pc.corp.com"));
        assert!(!is_ip_literal("dev-pc"));
    }

    #[test]
    fn wheel_encoding() {
        // Mirrors the encoding in send_input: -120 is NEGATIVE | (0x200 - 120).
        let step = -120i32;
        let f = sys::PTR_FLAGS_WHEEL | sys::PTR_FLAGS_WHEEL_NEGATIVE | ((step + 0x200) as u32 & sys::WheelRotationMask);
        assert_eq!(f & sys::WheelRotationMask, 0x188);
    }

    #[test]
    fn stale_commands_keep_the_lock_state() {
        // drop_stale_commands only touches the context for Resize/Layout/Disconnect.
        let (tx, rx) = channel();
        let now = std::time::Instant::now();
        tx.send(Command::Input(InputEvent::FocusIn { toggle_states: 0x2 }, now)).unwrap();
        tx.send(Command::Input(InputEvent::Key { scancode: 0x1e, down: true, repeat: false, keysym: 0 }, now)).unwrap();
        tx.send(Command::Input(InputEvent::SyncLocks { toggle_states: 0x6 }, now)).unwrap();
        tx.send(Command::GfxAck(3)).unwrap();
        let mut locks = 0;
        let mut hidden = false;
        assert!(unsafe { drop_stale_commands(std::ptr::null_mut(), &rx, &mut locks, &mut hidden) }.is_none());
        assert_eq!(locks, 0x6);
        assert!(rx.try_recv().is_err());
    }
}
