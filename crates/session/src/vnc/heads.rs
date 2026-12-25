//! Several screens of one machine as one session: a virtual machine that shows each of
//! its screens on a port of its own (QEMU's `-vnc …,head=N`) gets a connection for
//! each, and the session shows them as one desktop, side by side in the order they
//! were named, with one pointer and one keyboard.
//!
//! What QEMU does with what a screen's connection sends was looked at before this was
//! written (docs/PROTOCOLS-PLAN.md has the probe): the pointer's place goes, as a part
//! of that screen's own picture, to the tablet bound to that screen, or else to the
//! one tablet that is bound to none, whichever screen it came from. Keys reach the
//! machine's keyboard from any of them. So there are two ways to send the pointer
//! (`vnc heads tablets`): through the screen it is over, in that screen's own
//! pixels, for a machine with a tablet for each screen; or through the first screen
//! as a place in the whole desktop, for a machine with one tablet, which its system
//! spreads over all of its screens.
//!
//! [`Desk`] is the arithmetic: where each screen is, a screen's drawing steps moved to
//! its place, input sent where it belongs, frames acknowledged to the connection they
//! came from. [`Joint`] is what the screens' handlers ([`super::Glue`]) share, and
//! [`Heads`] the session's one connection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use remote::{Capabilities, ClipFormat, EndReason, GfxFrame, GfxOp, InputEvent, MouseButton, Rect, Stats};
use smithay_client_toolkit::reexports::calloop::channel::Sender;

use crate::cursor::CursorShape;
use crate::events::{Event, Shared};

/// The most screens one session joins (QEMU's graphics cards have up to 16 outputs).
pub const MOST: usize = 16;

/// The one surface the joined desktop is drawn on.
const SURFACE: u16 = 0;

/// Frames that may wait to be acknowledged before the oldest are forgotten (each
/// connection lets only a few of its own wait).
const MOST_WAITING: usize = 4096;

/// One screen's place in the desktop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Place {
    /// Its left edge.
    x: i32,
    /// Its picture's size; none before its connection has signed in.
    width: u32,
    height: u32,
}

/// Where input goes, and what it means for the pointer's shape.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Routed {
    /// Up to two events, each for one screen's connection.
    pub to: Vec<(usize, InputEvent)>,
    /// The pointer is over this screen now, and was over another: its shape is the
    /// one to show.
    pub over: Option<usize>,
}

/// The joined desktop: the screens left to right, their tops level.
#[derive(Debug)]
pub struct Desk {
    places: Vec<Place>,
    /// Each screen has a pointer device of its own in the machine; else one device is
    /// spread over all of them.
    own_tablets: bool,
    /// Every screen has signed in and the desktop's surface is made: frames are passed on.
    live: bool,
    /// The screen the pointer is over.
    pointer: usize,
    /// The buttons held, and the screen each was pressed on.
    buttons: Vec<(MouseButton, usize)>,
    /// The keys held, by scancode, and the screen each was pressed on.
    keys: HashMap<u32, usize>,
    /// Frames passed on and not acknowledged yet: our number, the screen, its number.
    waiting: VecDeque<(u32, usize, u32)>,
    next: u32,
}

/// Whether a desktop of this size can be shown: the limit each connection holds its
/// server to, for all of them together (each screen may fit, and the row of them not).
fn fits(width: u32, height: u32) -> Result<(), String> {
    if width <= rfb::MAX_SIDE && height <= rfb::MAX_SIDE && u64::from(width) * u64::from(height) <= rfb::MAX_PIXELS {
        return Ok(());
    }
    Err(format!("the computer's screens side by side make a desktop of {width}x{height}, which is too large to show (at most {} on a side, and {} pixels)", rfb::MAX_SIDE, rfb::MAX_PIXELS))
}

impl Desk {
    pub fn new(screens: usize, own_tablets: bool) -> Self {
        Self { places: vec![Place::default(); screens], own_tablets, live: false, pointer: 0, buttons: Vec::new(), keys: HashMap::new(), waiting: VecDeque::new(), next: 1 }
    }

    pub fn live(&self) -> bool {
        self.live
    }

    /// The screen the pointer is over.
    pub fn pointer(&self) -> usize {
        self.pointer
    }

    /// The whole desktop's size: as wide as all the screens, as high as the highest.
    pub fn size(&self) -> (u32, u32) {
        (self.places.iter().map(|p| p.width).sum(), self.places.iter().map(|p| p.height).max().unwrap_or(0))
    }

    /// Each screen's part of the desktop, in order.
    pub fn screens(&self) -> Vec<Rect> {
        self.places.iter().map(|p| Rect { x: p.x, y: 0, width: p.width as i32, height: p.height as i32 }).collect()
    }

    fn lay(&mut self) {
        let mut x = 0;
        for p in &mut self.places {
            p.x = x;
            x += p.width as i32;
        }
    }

    /// Screen `head` has signed in, with a picture of this size. True once every
    /// screen has.
    pub fn signed_in(&mut self, head: usize, width: u32, height: u32) -> bool {
        (self.places[head].width, self.places[head].height) = (width, height);
        self.lay();
        self.places.iter().all(|p| p.width > 0 && p.height > 0)
    }

    /// What lies under the screens that are lower than the highest: no screen's part.
    pub fn gaps(&self) -> Vec<Rect> {
        let high = self.size().1;
        self.places.iter().filter(|p| p.width > 0 && p.height < high).map(|p| Rect { x: p.x, y: p.height as i32, width: p.width as i32, height: (high - p.height) as i32 }).collect()
    }

    /// The step that draws what is no screen's part, black, if there is any. (A step
    /// of its own: the window counts what was drawn anew after a desktop was made or
    /// a connection came back, and shows the picture once that is about all of it.)
    pub fn blanks(&self) -> Option<GfxOp> {
        Some(self.gaps()).filter(|gaps| !gaps.is_empty()).map(|rects| GfxOp::Fill { id: SURFACE, rects, bgra: [0, 0, 0, 0xff] })
    }

    /// The steps that make the desktop's one surface at its size now, black: from
    /// here on frames are passed on.
    pub fn made(&mut self) -> Vec<GfxOp> {
        self.live = true;
        let (width, height) = self.size();
        let mut ops = vec![
            GfxOp::Reset { width, height },
            GfxOp::Create { id: SURFACE, width, height, alpha: false },
            GfxOp::Map { id: SURFACE, x: 0, y: 0, width, height, target: (width, height) },
            GfxOp::Fill { id: SURFACE, rects: vec![Rect { x: 0, y: 0, width: width as i32, height: height as i32 }], bgra: [0, 0, 0, 0xff] },
        ];
        ops.extend(self.blanks());
        ops
    }

    /// A frame of screen `head`, as a frame of the desktop: its steps moved to the
    /// screen's place, its number one of ours. None before every screen has signed in
    /// (nothing is drawn until then; all of each picture is asked for again after).
    /// True with it: the screen has a new size, so the desktop was made anew and
    /// every other screen's picture is gone from it.
    pub fn frame(&mut self, head: usize, frame: GfxFrame) -> (Option<GfxFrame>, bool) {
        let mut ops = Vec::with_capacity(frame.ops.len() + 4);
        let mut anew = false;
        for op in frame.ops {
            match op {
                GfxOp::Reset { width, height } => {
                    let p = self.places[head];
                    if (p.width, p.height) != (width, height) {
                        (self.places[head].width, self.places[head].height) = (width, height);
                        self.lay();
                        if self.live {
                            ops.extend(self.made());
                            anew = true;
                        }
                    } else {
                        // A new surface of the same size (a connection made again):
                        // the screen's part starts over.
                        ops.push(GfxOp::Fill { id: SURFACE, rects: vec![Rect { x: p.x, y: 0, width: p.width as i32, height: p.height as i32 }], bgra: [0, 0, 0, 0xff] });
                    }
                }
                other => ops.extend(moved(other, self.places[head].x)),
            }
        }
        if !self.live {
            return (None, false);
        }
        let frame_id = frame.frame_id.map(|theirs| {
            let ours = self.next;
            self.next = self.next.wrapping_add(1);
            if self.waiting.len() >= MOST_WAITING {
                self.waiting.pop_front();
            }
            self.waiting.push_back((ours, head, theirs));
            ours
        });
        // (Never the whole desktop: one screen's part of it.)
        (Some(GfxFrame { ops, frame_id, started: frame.started, whole: false }), anew)
    }

    /// Our frame `id` is on screen, and those before it with it: the last frame of
    /// each screen among them, to acknowledge to its connection.
    pub fn shown(&mut self, id: u32) -> Vec<(usize, u32)> {
        let mut last: Vec<(usize, u32)> = Vec::new();
        while let Some(&(ours, head, theirs)) = self.waiting.front() {
            if id.wrapping_sub(ours) >= 1 << 31 {
                break;
            }
            self.waiting.pop_front();
            match last.iter_mut().find(|(h, _)| *h == head) {
                Some(entry) => entry.1 = theirs,
                None => last.push((head, theirs)),
            }
        }
        last
    }

    /// Screen `head`'s connection is gone: no frame of it is to be acknowledged.
    pub fn gone(&mut self, head: usize) {
        self.waiting.retain(|(_, h, _)| *h != head);
    }

    /// The screen whose columns hold `x`: the first left of them all, the last right
    /// of them all. (Below a screen that is lower than the others is still that screen.)
    fn under(&self, x: i32) -> usize {
        let shown = |p: &Place| p.width > 0;
        let last = self.places.iter().rposition(shown).unwrap_or(0);
        self.places.iter().position(|p| shown(p) && x < p.x + p.width as i32).unwrap_or(last)
    }

    /// The desktop's (`x`, `y`) as the connection that takes it wants it: inside the
    /// screen it is over, or (one tablet for all) the same part of the first screen's
    /// picture as it is of the whole desktop, which is how the machine's system reads
    /// a tablet that is spread over all its screens.
    fn place(&self, head: usize, x: i32, y: i32) -> (usize, i32, i32) {
        if self.own_tablets {
            return (head, x - self.places[head].x, y);
        }
        let (width, height) = self.size();
        let first = self.places[0];
        let part = |at: i32, of: u32, whole: u32| if whole == 0 { 0 } else { (i64::from(at.max(0)) * i64::from(of) / i64::from(whole)) as i32 };
        (0, part(x, first.width, width), part(y, first.height, height))
    }

    /// Where `ev` goes. The pointer's place goes to the screen it is over (or the
    /// first: see [`place`](Self::place)); a button's release to the screen that has
    /// its press; keys, the wheel and the rest to the screen the pointer is over,
    /// a key's release to the screen that has its press.
    pub fn route(&mut self, ev: InputEvent) -> Routed {
        let was = self.pointer;
        // Where what has no place of its own goes.
        let here = if self.own_tablets { self.pointer } else { 0 };
        let mut to = Vec::with_capacity(2);
        match ev {
            InputEvent::MouseMove { x, y } => {
                self.pointer = self.under(x);
                let (head, x, y) = self.place(self.pointer, x, y);
                to.push((head, InputEvent::MouseMove { x, y }));
            }
            InputEvent::MouseButton { button, down, x, y } => {
                self.pointer = self.under(x);
                let (head, x, y) = self.place(self.pointer, x, y);
                let held = self.buttons.iter().position(|(b, _)| *b == button).map(|at| self.buttons.swap_remove(at).1);
                if down {
                    self.buttons.push((button, head));
                }
                match held {
                    // Let go over another screen than it was pressed on: that one
                    // hears of the release, where its pointer was; this one of the
                    // pointer's place.
                    Some(other) if !down && other != head => {
                        to.push((other, InputEvent::RelButton { button, down }));
                        to.push((head, InputEvent::MouseMove { x, y }));
                    }
                    _ => to.push((head, InputEvent::MouseButton { button, down, x, y })),
                }
            }
            InputEvent::RelButton { button, down } => {
                let held = self.buttons.iter().position(|(b, _)| *b == button).map(|at| self.buttons.swap_remove(at).1);
                if down {
                    self.buttons.push((button, here));
                }
                to.push((held.filter(|_| !down).unwrap_or(here), ev));
            }
            InputEvent::Key { scancode, down: true, .. } => to.push((*self.keys.entry(scancode).or_insert(here), ev)),
            InputEvent::Key { scancode, down: false, .. } => to.push((self.keys.remove(&scancode).unwrap_or(here), ev)),
            // The window has the keyboard again: what was held before isn't any more.
            InputEvent::FocusIn { .. } => {
                self.keys.clear();
                to.push((here, ev));
            }
            InputEvent::Pause | InputEvent::Unicode { .. } | InputEvent::RelMove { .. } | InputEvent::Wheel { .. } | InputEvent::SyncLocks { .. } => to.push((here, ev)),
        }
        Routed { to, over: Some(self.pointer).filter(|now| *now != was) }
    }
}

/// A screen's drawing step, `dx` to the right on the desktop's surface. The steps that
/// make a screen's own surface have none here: the desktop's is made by [`Desk::made`].
fn moved(op: GfxOp, dx: i32) -> Option<GfxOp> {
    let at = |r: Rect| Rect { x: r.x + dx, ..r };
    Some(match op {
        GfxOp::Upload { rect, bgra, .. } => GfxOp::Upload { id: SURFACE, rect: at(rect), bgra },
        GfxOp::UploadYuv { rect, yuv, filter, .. } => GfxOp::UploadYuv { id: SURFACE, rect: at(rect), yuv, filter },
        GfxOp::UploadPlanes { rect, yuv, planes, .. } => GfxOp::UploadPlanes { id: SURFACE, rect: at(rect), yuv, planes },
        GfxOp::UploadAlpha { rect, alpha, .. } => GfxOp::UploadAlpha { id: SURFACE, rect: at(rect), alpha },
        GfxOp::Fill { rects, bgra, .. } => GfxOp::Fill { id: SURFACE, rects: rects.into_iter().map(at).collect(), bgra },
        GfxOp::Copy { rect, to, .. } => GfxOp::Copy { src: SURFACE, dst: SURFACE, rect: at(rect), to: to.into_iter().map(|(x, y)| (x + dx, y)).collect() },
        // A screen's own surface, and what our connections never send (a cache, a
        // window of its own, video in steps).
        GfxOp::Video { .. } | GfxOp::Reset { .. } | GfxOp::Create { .. } | GfxOp::Delete { .. } | GfxOp::Map { .. } | GfxOp::MapWindow { .. } | GfxOp::ToCache { .. } | GfxOp::FromCache { .. } | GfxOp::Evict { .. } => return None,
    })
}

/// A screen's connection, started when the one before it has signed in.
pub type Start = Box<dyn FnOnce() -> std::io::Result<rfb::SessionHandle> + Send>;

struct State {
    desk: Desk,
    sessions: Vec<Option<rfb::SessionHandle>>,
    /// The connections not started yet, in order: one signs in at a time, so one
    /// question is asked at a time.
    waiting: VecDeque<Start>,
    /// Each screen's pointer shape, as its connection last gave it.
    shapes: Vec<Option<CursorShape>>,
    /// The screens whose connection broke and is being made again.
    away: Vec<bool>,
    /// What the first screen's connection can do: the session's sound and clipboard are its.
    caps: Capabilities,
    /// Whether the picture is on screen, for the connections started later.
    shown: bool,
    /// The session's end was said.
    ended: bool,
    /// The session is ending: no further connection is started.
    closing: bool,
}

/// What the screens' handlers and the session's connection share.
pub struct Joint {
    shared: Arc<Shared>,
    tx: Sender<Event>,
    /// One screen at a time makes a frame and queues it, so that frames reach the
    /// window in the order they were laid out for. (Never held by the Wayland thread,
    /// which a full queue waits for.)
    order: Mutex<()>,
    /// One screen at a time asks the user something.
    asking: Mutex<()>,
    state: Mutex<State>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Joint {
    pub fn new(shared: Arc<Shared>, tx: Sender<Event>, screens: usize, own_tablets: bool) -> Arc<Self> {
        let state = State {
            desk: Desk::new(screens, own_tablets),
            sessions: (0..screens).map(|_| None).collect(),
            waiting: VecDeque::new(),
            shapes: vec![None; screens],
            away: vec![false; screens],
            caps: Capabilities::NONE,
            shown: true,
            ended: false,
            closing: false,
        };
        Arc::new(Self { shared, tx, order: Mutex::new(()), asking: Mutex::new(()), state: Mutex::new(state) })
    }

    /// Screen `index`'s side of this, for its handler.
    pub fn head(self: &Arc<Self>, index: usize) -> Head {
        Head { joint: self.clone(), index }
    }

    /// Start the first screen's connection. (Its handler waits for this to be done
    /// before it says anything.)
    pub fn first(&self, start: Start) -> std::io::Result<()> {
        let mut s = locked(&self.state);
        s.sessions[0] = Some(start()?);
        Ok(())
    }

    /// The next screen's connection, to start once the one before it has signed in.
    pub fn then(&self, start: Start) {
        locked(&self.state).waiting.push_back(start);
    }

    /// End every connection: the session is over, for `reason` if nothing said why yet.
    fn end(&self, reason: EndReason) {
        let dropped = {
            let mut s = locked(&self.state);
            s.closing = true;
            if !std::mem::replace(&mut s.ended, true) {
                let _ = self.tx.send(Event::Ended(reason));
            }
            for session in s.sessions.iter().flatten() {
                remote::Backend::disconnect(session);
            }
            std::mem::take(&mut s.waiting)
        };
        // (Outside the lock: a connection never started lets go of what it held.)
        drop(dropped);
    }
}

/// One screen's side of the joined desktop: what its handler tells it.
pub struct Head {
    joint: Arc<Joint>,
    index: usize,
}

impl Head {
    /// The screen's number, from 1, for the log.
    pub fn number(&self) -> usize {
        self.index + 1
    }

    /// Held while this screen's connection asks the user something.
    pub fn asking(&self) -> MutexGuard<'_, ()> {
        locked(&self.joint.asking)
    }

    /// Signed in, with a picture of this size: the next screen's connection starts,
    /// or, with the last, the session is connected and the desktop made.
    pub fn connected(&self, width: u32, height: u32) {
        let j = &self.joint;
        let _order = locked(&j.order);
        let mut s = locked(&j.state);
        let all = s.desk.signed_in(self.index, width, height);
        if s.closing {
            return;
        }
        if let Some(start) = s.waiting.pop_front() {
            match start() {
                Ok(session) => {
                    if !s.shown {
                        remote::Backend::show_output(&session, false);
                    }
                    let next = self.index + 1;
                    s.sessions[next] = Some(session);
                }
                Err(e) => {
                    drop(s);
                    j.end(EndReason::Error(format!("screen {}: {e}", self.number() + 1)));
                }
            }
            return;
        }
        if !all {
            return;
        }
        let (width, height) = s.desk.size();
        if let Err(why) = fits(width, height) {
            drop(s);
            return j.end(EndReason::Error(why));
        }
        eprintln!("vnc: {} screens of one computer as one desktop of {width}x{height}", s.sessions.len());
        crate::launcher::status(promptproto::Status::Connected);
        let _ = j.tx.send(Event::Connected(width, height));
        let _ = j.tx.send(Event::Capabilities(s.caps));
        let _ = j.tx.send(Event::Screens(s.desk.screens()));
        let made = GfxFrame { ops: s.desk.made(), frame_id: None, started: None, whole: false };
        // What the screens drew while the others signed in was dropped: all again.
        for session in s.sessions.iter().flatten() {
            session.redraw();
        }
        drop(s);
        j.shared.queue_frame(&j.tx, made);
    }

    /// What this screen's connection can do. The first's is the session's, but for the
    /// desktop's size and layout, which are the machine's.
    pub fn capabilities(&self, caps: Capabilities) {
        if self.index != 0 {
            return;
        }
        let mut s = locked(&self.joint.state);
        s.caps = Capabilities { resize: false, monitors: false, ..caps };
        if s.desk.live() {
            let _ = self.joint.tx.send(Event::Capabilities(s.caps));
        }
    }

    /// A frame of this screen's picture.
    pub fn frame(&self, frame: GfxFrame) {
        let j = &self.joint;
        let _order = locked(&j.order);
        let frame = {
            let mut s = locked(&j.state);
            let (frame, anew) = s.desk.frame(self.index, frame);
            if anew {
                let (width, height) = s.desk.size();
                if let Err(why) = fits(width, height) {
                    drop(s);
                    return j.end(EndReason::Error(why));
                }
                eprintln!("vnc: screen {} has a new size: the desktop is now {width}x{height}", self.number());
                let _ = j.tx.send(Event::Screens(s.desk.screens()));
                for (i, session) in s.sessions.iter().enumerate() {
                    if let Some(session) = session.as_ref().filter(|_| i != self.index) {
                        session.redraw();
                    }
                }
            }
            frame
        };
        if let Some(frame) = frame {
            j.shared.queue_frame(&j.tx, frame);
        }
    }

    /// This screen's pointer shape: shown while the pointer is over it.
    pub fn cursor(&self, shape: CursorShape) {
        let mut s = locked(&self.joint.state);
        s.shapes[self.index] = Some(shape.clone());
        if s.desk.pointer() == self.index {
            let _ = self.joint.tx.send(Event::Cursor(shape));
        }
    }

    /// This screen's connection broke and is being made again.
    pub fn reconnecting(&self, attempt: u32, most: u32) {
        let mut s = locked(&self.joint.state);
        s.away[self.index] = true;
        s.desk.gone(self.index);
        if s.desk.live() {
            crate::launcher::status(promptproto::Status::Reconnecting { attempt, max: most });
            let _ = self.joint.tx.send(Event::Reconnecting(attempt, most));
        }
    }

    /// This screen's connection is back. Once all are, the session is: every screen
    /// draws all of its picture again, and what is no screen's part is drawn again
    /// too, which is what the window waits for.
    pub fn reconnected(&self) {
        let j = &self.joint;
        let _order = locked(&j.order);
        let blanks = {
            let mut s = locked(&j.state);
            s.away[self.index] = false;
            if !s.desk.live() || s.away.iter().any(|away| *away) {
                return;
            }
            eprintln!("reconnected");
            crate::launcher::status(promptproto::Status::Connected);
            let _ = j.tx.send(Event::Reconnected);
            for (i, session) in s.sessions.iter().enumerate() {
                if let Some(session) = session.as_ref().filter(|_| i != self.index) {
                    session.redraw();
                }
            }
            s.desk.blanks()
        };
        if let Some(blanks) = blanks {
            j.shared.queue_frame(&j.tx, GfxFrame { ops: vec![blanks], frame_id: None, started: None, whole: false });
        }
    }

    /// This screen's connection has ended, and the session with it.
    pub fn ended(&self, reason: EndReason) {
        self.joint.end(reason);
    }
}

/// The session's one connection: every screen's.
pub struct Heads {
    joint: Arc<Joint>,
}

impl Heads {
    pub fn new(joint: Arc<Joint>) -> Self {
        Self { joint }
    }

    /// Take every connection out, started or not: the session is over.
    fn take(&self) -> (Vec<rfb::SessionHandle>, VecDeque<Start>) {
        let mut s = locked(&self.joint.state);
        s.closing = true;
        (s.sessions.iter_mut().filter_map(Option::take).collect(), std::mem::take(&mut s.waiting))
    }

    /// Something for the first screen's connection, whose the clipboard is.
    fn first(&self, ask: impl FnOnce(&rfb::SessionHandle) -> bool) -> bool {
        let s = locked(&self.joint.state);
        !s.ended && s.sessions[0].as_ref().is_none_or(ask)
    }
}

impl remote::Backend for Heads {
    fn capabilities(&self) -> Capabilities {
        locked(&self.joint.state).caps
    }

    fn send(&self, ev: InputEvent) -> bool {
        let mut s = locked(&self.joint.state);
        let routed = s.desk.route(ev);
        if let Some(over) = routed.over {
            let _ = self.joint.tx.send(Event::Cursor(s.shapes[over].clone().unwrap_or_default()));
        }
        for (head, ev) in routed.to {
            if let Some(session) = &s.sessions[head] {
                session.send(ev);
            }
        }
        !s.ended
    }

    fn clipboard_offer(&self, formats: Vec<ClipFormat>) -> bool {
        self.first(|s| s.clipboard_offer(formats))
    }

    fn clipboard_request(&self, format: u32) -> bool {
        self.first(|s| s.clipboard_request(format))
    }

    fn clipboard_respond(&self, data: Option<Vec<u8>>) -> bool {
        self.first(|s| s.clipboard_respond(data))
    }

    /// The machine's screens are the size its system gives them.
    fn resize_desktop(&self, _: u32, _: u32) -> bool {
        !locked(&self.joint.state).ended
    }

    fn send_layout(&self, _: &layout::Layout) -> bool {
        !locked(&self.joint.state).ended
    }

    fn ack_frame(&self, frame_id: u32) -> bool {
        let mut s = locked(&self.joint.state);
        for (head, theirs) in s.desk.shown(frame_id) {
            if let Some(session) = &s.sessions[head] {
                session.ack_frame(theirs);
            }
        }
        !s.ended
    }

    fn show_output(&self, shown: bool) -> bool {
        let mut s = locked(&self.joint.state);
        s.shown = shown;
        for session in s.sessions.iter().flatten() {
            session.show_output(shown);
        }
        !s.ended
    }

    /// The first screen's words for the picture and the connection, with every
    /// screen's bytes.
    fn stats(&self) -> Stats {
        let s = locked(&self.joint.state);
        let mut all = s.sessions.iter().flatten().map(remote::Backend::stats);
        let Some(first) = all.next() else { return Stats::default() };
        all.fold(first, |sum, more| Stats { bytes_in: sum.bytes_in + more.bytes_in, gfx_commands: sum.gfx_commands + more.gfx_commands, gfx_bytes: sum.gfx_bytes + more.gfx_bytes, ..sum })
    }

    fn disconnect(&self) {
        self.joint.end(EndReason::Local);
    }

    fn join(self: Box<Self>) {
        let (sessions, waiting) = self.take();
        drop(waiting);
        for session in sessions {
            Box::new(session).join();
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for Heads {
    /// Ends every connection and waits for its thread (not to be run on one of them).
    fn drop(&mut self) {
        drop(self.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ops: Vec<GfxOp>, id: Option<u32>) -> GfxFrame {
        GfxFrame { ops, frame_id: id, started: None, whole: true }
    }

    /// A screen's own first steps, as our connections send them.
    fn surface(width: u32, height: u32) -> Vec<GfxOp> {
        vec![GfxOp::Reset { width, height }, GfxOp::Create { id: 0, width, height, alpha: false }, GfxOp::Map { id: 0, x: 0, y: 0, width, height, target: (width, height) }]
    }

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect { x, y, width, height }
    }

    fn black(r: Rect) -> GfxOp {
        GfxOp::Fill { id: 0, rects: vec![r], bgra: [0, 0, 0, 0xff] }
    }

    /// Two screens signed in, 720×400 and 640×480, and the desktop made.
    fn two(own_tablets: bool) -> Desk {
        let mut d = Desk::new(2, own_tablets);
        assert!(!d.signed_in(0, 720, 400));
        assert!(d.signed_in(1, 640, 480));
        d.made();
        d
    }

    #[test]
    fn the_screens_stand_side_by_side_in_their_order() {
        let mut d = Desk::new(3, true);
        assert_eq!((d.size(), d.live()), ((0, 0), false));
        // The second signs in first: alone, it is at the left.
        assert!(!d.signed_in(1, 640, 480));
        assert_eq!(d.screens(), [rect(0, 0, 0, 0), rect(0, 0, 640, 480), rect(640, 0, 0, 0)]);
        assert!(!d.signed_in(0, 720, 400));
        assert!(d.signed_in(2, 800, 600));
        assert_eq!(d.size(), (2160, 600));
        assert_eq!(d.screens(), [rect(0, 0, 720, 400), rect(720, 0, 640, 480), rect(1360, 0, 800, 600)]);
        // One surface for all, black, and what is under the lower screens drawn again
        // by a step of its own.
        let under = GfxOp::Fill { id: 0, rects: vec![rect(0, 400, 720, 200), rect(720, 480, 640, 120)], bgra: [0, 0, 0, 0xff] };
        assert_eq!(d.made(), [surface(2160, 600), vec![black(rect(0, 0, 2160, 600)), under.clone()]].concat());
        assert_eq!((d.live(), d.blanks()), (true, Some(under)));
        // Screens of one height leave nothing to draw.
        let mut level = Desk::new(2, true);
        level.signed_in(0, 800, 600);
        level.signed_in(1, 1024, 600);
        assert_eq!((level.gaps(), level.blanks(), level.made().len()), (vec![], None, 4));
    }

    #[test]
    fn a_desktop_too_large_to_show_ends_the_session() {
        let _g = crate::launcher::tests::alone();
        assert!(fits(16384, 4096).is_ok() && fits(8192, 8192).is_ok());
        assert!(fits(5 * 3840, 2160).unwrap_err().contains("19200x2160"));
        assert!(fits(8193, 8192).is_err() && fits(100, 16385).is_err());
        // Each screen fits, the two together don't: at the sign-in, and when one grows.
        for grows in [false, true] {
            let (tx, rx) = smithay_client_toolkit::reexports::calloop::channel::channel();
            let joint = Joint::new(Shared::for_tests(), tx, 2, true);
            let (first, second) = (joint.head(0), joint.head(1));
            first.connected(16000, 100);
            second.connected(if grows { 100 } else { 16000 }, 100);
            if grows {
                second.frame(frame(surface(16000, 100), None));
            }
            let mut told = Vec::new();
            while let Ok(event) = rx.try_recv() {
                told.push(event);
            }
            assert!(matches!(told.last(), Some(Event::Ended(EndReason::Error(why))) if why.contains("32000x100")), "{grows}");
            // No surface of that size was asked for.
            assert!(!told.iter().any(|e| matches!(e, Event::Gfx(f) if f.ops.iter().any(|op| matches!(op, GfxOp::Create { width, .. } if *width > 16100)))));
        }
    }

    #[test]
    fn nothing_is_drawn_before_every_screen_has_signed_in() {
        let mut d = Desk::new(2, true);
        d.signed_in(0, 720, 400);
        assert_eq!(d.frame(0, frame(surface(720, 400), None)).0.map(|f| f.ops), None);
        assert_eq!(d.frame(0, frame(vec![black(rect(0, 0, 10, 10))], Some(1))).0.map(|f| f.ops), None);
        // A size that changes in the meantime is the one the desktop is made with.
        assert!(matches!(d.frame(0, frame(surface(800, 600), None)), (None, false)));
        d.signed_in(1, 640, 480);
        assert_eq!(d.screens(), [rect(0, 0, 800, 600), rect(800, 0, 640, 480)]);
        // And no frame dropped waits to be acknowledged.
        d.made();
        assert_eq!(d.shown(u32::MAX / 2), []);
    }

    #[test]
    fn a_screens_steps_are_moved_to_its_place() {
        let mut d = two(true);
        let pixels = vec![7u8; 4 * 2 * 4];
        let planes = remote::Planes { across: 2, down: 2, colours: remote::Colours::Jpeg };
        let steps = |x: i32| {
            vec![
                GfxOp::Upload { id: 0, rect: rect(x + 3, 5, 4, 2), bgra: pixels.clone() },
                GfxOp::Fill { id: 0, rects: vec![rect(x, 0, 8, 8), rect(x + 600, 300, 40, 100)], bgra: [1, 2, 3, 0xff] },
                GfxOp::Copy { src: 0, dst: 0, rect: rect(x + 10, 20, 30, 40), to: vec![(x + 50, 60), (x, 0)] },
                GfxOp::UploadPlanes { id: 0, rect: rect(x + 8, 8, 16, 16), yuv: vec![9; 16 * 16 + 2 * 64], planes },
                GfxOp::UploadYuv { id: 0, rect: rect(x + 8, 8, 2, 2), yuv: vec![9; 12], filter: false },
            ]
        };
        // The first screen's stay where they are; the second's go 720 to the right.
        let (first, anew) = d.frame(0, frame(steps(0), Some(5)));
        assert_eq!((first.as_ref().map(|f| &f.ops), anew), (Some(&steps(0)), false));
        let (second, anew) = d.frame(1, frame(steps(0), Some(5)));
        let second = second.unwrap();
        assert_eq!((&second.ops, anew), (&steps(720), false));
        // One screen's picture is never the whole desktop's.
        assert!(!second.whole && !first.unwrap().whole);
        // A screen's own surface isn't made: of the same size, its part starts over.
        let (again, anew) = d.frame(1, frame([surface(640, 480), vec![black(rect(0, 0, 1, 1))]].concat(), None));
        assert_eq!((again.unwrap().ops, anew), (vec![black(rect(720, 0, 640, 480)), black(rect(720, 0, 1, 1))], false));
    }

    #[test]
    fn a_screen_of_a_new_size_makes_the_desktop_anew() {
        let mut d = two(true);
        let (f, anew) = d.frame(0, frame([surface(1024, 768), vec![black(rect(1000, 700, 24, 68))]].concat(), Some(1)));
        assert!(anew);
        assert_eq!(d.size(), (1664, 768));
        assert_eq!(d.screens(), [rect(0, 0, 1024, 768), rect(1024, 0, 640, 480)]);
        assert_eq!(f.unwrap().ops, [surface(1664, 768), vec![black(rect(0, 0, 1664, 768)), black(rect(1024, 480, 640, 288)), black(rect(1000, 700, 24, 68))]].concat());
        // The other screen's steps go to its new place.
        let (f, anew) = d.frame(1, frame(vec![black(rect(0, 0, 640, 480))], Some(1)));
        assert_eq!((f.unwrap().ops, anew), (vec![black(rect(1024, 0, 640, 480))], false));
    }

    #[test]
    fn frames_are_acknowledged_to_the_screen_they_came_from() {
        let mut d = two(true);
        let draw = |d: &mut Desk, head, id| d.frame(head, frame(vec![black(rect(0, 0, 1, 1))], id)).0.unwrap().frame_id;
        assert_eq!(draw(&mut d, 0, Some(7)), Some(1));
        assert_eq!(draw(&mut d, 1, Some(3)), Some(2));
        assert_eq!(draw(&mut d, 1, None), None);
        assert_eq!(draw(&mut d, 0, Some(8)), Some(3));
        assert_eq!(draw(&mut d, 1, Some(4)), Some(4));
        // One on screen, and those before it with it: each screen's last among them.
        assert_eq!(d.shown(1), [(0, 7)]);
        assert_eq!(d.shown(1), []);
        assert_eq!(d.shown(3), [(1, 3), (0, 8)]);
        // A connection that is gone has nothing to acknowledge.
        assert_eq!(draw(&mut d, 0, Some(9)), Some(5));
        d.gone(1);
        assert_eq!(d.shown(5), [(0, 9)]);
        assert_eq!(d.shown(9), []);
    }

    #[test]
    fn with_a_tablet_for_each_screen_the_pointer_goes_to_the_screen_it_is_over() {
        use InputEvent::{Key, MouseButton as Button, MouseMove, RelButton, Wheel};
        use MouseButton::Left;
        let mut d = two(true);
        let to = |d: &mut Desk, ev| d.route(ev);
        // In the first screen's pixels, then in the second's; the shape to show
        // changes with the screen.
        assert_eq!(to(&mut d, MouseMove { x: 719, y: 399 }), Routed { to: vec![(0, MouseMove { x: 719, y: 399 })], over: None });
        assert_eq!(to(&mut d, MouseMove { x: 720, y: 450 }), Routed { to: vec![(1, MouseMove { x: 0, y: 450 })], over: Some(1) });
        assert_eq!(to(&mut d, MouseMove { x: 1359, y: 0 }), Routed { to: vec![(1, MouseMove { x: 639, y: 0 })], over: None });
        // Past the edges: the first screen, the last.
        assert_eq!(to(&mut d, MouseMove { x: 5000, y: 10 }).to, [(1, MouseMove { x: 4280, y: 10 })]);
        assert_eq!(to(&mut d, MouseMove { x: -4, y: 10 }), Routed { to: vec![(0, MouseMove { x: -4, y: 10 })], over: Some(0) });
        // Keys and the wheel go where the pointer is; a key is let go where it was pressed.
        let key = |down| Key { scancode: 0x1e, down, repeat: false, keysym: 0x61 };
        let wheel = Wheel { delta: 120, horizontal: false };
        assert_eq!(to(&mut d, key(true)).to, [(0, key(true))]);
        assert_eq!(to(&mut d, MouseMove { x: 800, y: 10 }).over, Some(1));
        assert_eq!(to(&mut d, wheel).to, [(1, wheel)]);
        assert_eq!(to(&mut d, key(false)).to, [(0, key(false))]);
        assert_eq!(to(&mut d, key(true)).to, [(1, key(true))]);
        assert_eq!(to(&mut d, key(false)).to, [(1, key(false))]);
        // A button pressed on one screen and let go on the other: the first hears of
        // the release, the other of where the pointer is.
        assert_eq!(to(&mut d, Button { button: Left, down: true, x: 730, y: 20 }).to, [(1, Button { button: Left, down: true, x: 10, y: 20 })]);
        assert_eq!(to(&mut d, MouseMove { x: 100, y: 20 }), Routed { to: vec![(0, MouseMove { x: 100, y: 20 })], over: Some(0) });
        assert_eq!(to(&mut d, Button { button: Left, down: false, x: 100, y: 20 }).to, [(1, RelButton { button: Left, down: false }), (0, MouseMove { x: 100, y: 20 })]);
        // Pressed and let go on the same screen: as it is.
        assert_eq!(to(&mut d, Button { button: Left, down: true, x: 100, y: 20 }).to, [(0, Button { button: Left, down: true, x: 100, y: 20 })]);
        assert_eq!(to(&mut d, Button { button: Left, down: false, x: 101, y: 20 }).to, [(0, Button { button: Left, down: false, x: 101, y: 20 })]);
        // The window has the keyboard again: a key held before isn't remembered.
        assert_eq!(to(&mut d, key(true)).to, [(0, key(true))]);
        assert_eq!(to(&mut d, MouseMove { x: 800, y: 10 }).over, Some(1));
        let focus = InputEvent::FocusIn { toggle_states: 2 };
        assert_eq!(to(&mut d, focus).to, [(1, focus)]);
        assert_eq!(to(&mut d, key(false)).to, [(1, key(false))]);
    }

    /// Two test servers, each one screen's, as one session: the desktop is theirs side
    /// by side to the pixel, drawn by steps that stay inside its one surface, and what
    /// the mouse and the keyboard do reaches the server it is for.
    #[test]
    fn two_servers_are_one_desktop() {
        use remote::Backend;
        use rfb::testserver::{Canvas, Draw, Message, Server, Step};
        use smithay_client_toolkit::reexports::calloop::channel;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        // (Connected, it tells the launcher, which may be another test's.)
        let _g = crate::launcher::tests::alone();
        for own_tablets in [true, false] {
            let update = |seed| Step::Update(vec![Draw::Raw { x: 3, y: 2, width: 20, height: 10, seed }]);
            let copy = |x, y| Step::Update(vec![Draw::Copy { x, y, width: 20, height: 10, from: (3, 2) }]);
            // The servers draw once they have the input meant for them, and last one pixel:
            // when both are here, everything is.
            let (to_left, to_right) = if own_tablets { (1, 3) } else { (4, 0) };
            let last = || Step::Update(vec![Draw::Raw { x: 0, y: 0, width: 1, height: 1, seed: 3 }]);
            let (left, served_left) = Server { script: vec![Step::UntilInput(to_left), update(7), copy(30, 20), last()], seed: 1, ..Server::default() }.spawn();
            let (right, served_right) = Server { width: 40, height: 60, script: vec![Step::UntilInput(to_right), update(9), copy(12, 45), last()], seed: 2, ..Server::default() }.spawn();
            let (tx, rx) = channel::channel();
            let shared = Shared::for_tests();
            let joint = Joint::new(shared.clone(), tx.clone(), 2, own_tablets);
            let all = Heads::new(joint.clone());
            let glue = |i| super::super::Glue { shared: shared.clone(), tx: tx.clone(), shapes: Default::default(), sign_in: Default::default(), sound: None, head: Some(joint.head(i)) };
            let options = rfb::Options { allow_none: true, ..rfb::Options::default() };
            let (second, its) = (glue(1), options.clone());
            joint.then(Box::new(move || rfb::Session::start(right, its, second)));
            let first = glue(0);
            joint.first(Box::new(move || rfb::Session::start(left, options, first))).unwrap();

            // What the window would be told, until the servers have drawn it all.
            let mut canvas = Canvas::default();
            let (mut connected, mut screens, mut frames) = (None, Vec::new(), 0);
            let mut lasts = vec![rect(0, 0, 1, 1), rect(64, 0, 1, 1)];
            let begun = Instant::now();
            while !lasts.is_empty() {
                assert!(begun.elapsed() < Duration::from_secs(20), "the servers' last pixels never came: {lasts:?}");
                let Ok(event) = rx.try_recv() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                match event {
                    Event::Connected(width, height) => {
                        connected = Some((width, height));
                        // The pointer on the second screen, a key there, and the pointer back.
                        assert!(all.send(InputEvent::MouseMove { x: 64 + 5, y: 7 }));
                        assert!(all.send(InputEvent::Key { scancode: 0x1e, down: true, repeat: false, keysym: 0x61 }));
                        assert!(all.send(InputEvent::Key { scancode: 0x1e, down: false, repeat: false, keysym: 0x61 }));
                        assert!(all.send(InputEvent::MouseMove { x: 3, y: 4 }));
                    }
                    Event::Screens(s) => screens = s,
                    Event::Gfx(frame) => {
                        assert!(connected.is_some(), "a frame before the session was connected");
                        shared.gfx_queued.fetch_sub(1, Ordering::AcqRel);
                        shared.gfx_bytes.fetch_sub(frame.bytes(), Ordering::AcqRel);
                        shared.gfx_cover.fetch_sub(frame.cover(), Ordering::AcqRel);
                        canvas.apply(&frame).unwrap();
                        frames += 1;
                        lasts.retain(|last| !frame.ops.iter().any(|op| matches!(op, GfxOp::Upload { rect, .. } if rect == last)));
                        if let Some(id) = frame.frame_id {
                            assert!(all.ack_frame(id));
                        }
                    }
                    Event::Ended(reason) => panic!("the session ended: {reason:?}"),
                    _ => {}
                }
            }
            assert_eq!(connected, Some((104, 60)));
            assert_eq!(screens, [rect(0, 0, 64, 48), rect(64, 0, 40, 60)]);
            assert!(frames >= 7, "the surface, and three pictures of each screen: {frames} frames");
            assert_eq!(all.capabilities(), Capabilities::NONE);

            all.disconnect();
            Box::new(all).join();
            let (left, right) = (served_left.join().unwrap().strict(), served_right.join().unwrap().strict());
            assert!(left.played && right.played);

            // The picture: each server's own, at its place; black where there is none.
            assert_eq!((canvas.width, canvas.height), (104, 60));
            let part = |x: usize, y: usize, width: usize, height: usize| -> Vec<u8> { (y..y + height).flat_map(|row| canvas.bgra[(row * 104 + x) * 4..(row * 104 + x + width) * 4].to_vec()).collect() };
            assert!(part(0, 0, 64, 48) == left.framebuffer, "the first screen's picture differs from its server's");
            assert!(part(64, 0, 40, 60) == right.framebuffer, "the second screen's picture differs from its server's");
            assert!(part(0, 48, 64, 12).chunks(4).all(|p| p == [0, 0, 0, 0xff]), "below the first screen isn't black");

            // The input.
            let input = |messages: &[Message]| -> Vec<String> {
                let said = |m: &Message| match m {
                    Message::Pointer { buttons, x, y } => Some(format!("pointer {buttons} at {x},{y}")),
                    Message::Key { down, keysym } => Some(format!("key {keysym:#x} {}", if *down { "down" } else { "up" })),
                    _ => None,
                };
                messages.iter().filter_map(said).collect()
            };
            if own_tablets {
                assert_eq!(input(&left.messages), ["pointer 0 at 3,4"]);
                assert_eq!(input(&right.messages), ["pointer 0 at 5,7", "key 0x61 down", "key 0x61 up"]);
            } else {
                // (69 of 104 across is 42 of 64; 7 of 60 down is 5 of 48.)
                assert_eq!(input(&left.messages), ["pointer 0 at 42,5", "key 0x61 down", "key 0x61 up", "pointer 0 at 1,3"]);
                assert_eq!(input(&right.messages), Vec::<String>::new());
            }
        }
    }

    #[test]
    fn with_one_tablet_everything_goes_through_the_first_screen() {
        use InputEvent::{Key, MouseButton as Button, MouseMove, Wheel};
        let mut d = two(false);
        assert_eq!(d.size(), (1360, 480));
        // The same part of the first screen's 720×400 as of the whole 1360×480.
        assert_eq!(d.route(MouseMove { x: 0, y: 0 }).to, [(0, MouseMove { x: 0, y: 0 })]);
        assert_eq!(d.route(MouseMove { x: 680, y: 240 }).to, [(0, MouseMove { x: 360, y: 200 })]);
        // Over the second screen: still sent through the first, and the second's
        // pointer shape is the one to show.
        assert_eq!(d.route(MouseMove { x: 1359, y: 479 }), Routed { to: vec![(0, MouseMove { x: 719, y: 399 })], over: Some(1) });
        let press = |down| Button { button: MouseButton::Right, down, x: 1020, y: 120 };
        assert_eq!(d.route(press(true)).to, [(0, Button { button: MouseButton::Right, down: true, x: 540, y: 100 })]);
        assert_eq!(d.route(press(false)).to, [(0, Button { button: MouseButton::Right, down: false, x: 540, y: 100 })]);
        let key = Key { scancode: 0x1e, down: true, repeat: false, keysym: 0x61 };
        let wheel = Wheel { delta: -120, horizontal: false };
        assert_eq!((d.route(key).to, d.route(wheel).to), (vec![(0, key)], vec![(0, wheel)]));
    }
}
