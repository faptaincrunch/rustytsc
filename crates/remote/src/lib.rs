//! What a remote desktop protocol shares with the session, with no protocol in it.
//!
//! rustytsc's protocols are modules: crates chosen when it is built (RDP through the
//! `freerdp` crate is the first; see `docs/PROTOCOLS-PLAN.md`, phase V1). The session's
//! windows, compositor, cursor, clipboard and prompts talk to a module in the types of
//! this crate, so none of that code knows which protocol it shows.
//!
//! **The rule for what goes here:** a type or call only when two protocols need it.
//! What one protocol alone has (RemoteApp, devices, a gateway's messages) stays in its
//! module. This crate depends on no protocol library and on nothing of the desktop.
//!
//! * [`Backend`]: a running connection, as the session controls it.
//! * [`Capabilities`]: what a connection can do; the interface hides what it can't.
//! * [`InputEvent`], [`MouseButton`]: keyboard and mouse for the remote side.
//! * [`GfxOp`], [`GfxFrame`]: the remote picture as steps for the GPU.
//! * [`PointerUpdate`], [`PointerImage`]: the remote pointer's shapes.
//! * [`ClipFormat`], [`ClipboardEvent`]: clipboard traffic from the remote side.
//! * [`Credentials`], [`CertificateInfo`], [`CertificateDecision`]: what prompts answer.
//! * [`FileCopy`], [`Copying`]: files through the clipboard.
//! * [`AudioOutput`]: where a module's decoded sound goes.
//! * [`Stats`]: a connection's counters, for the statistics overlay.
//! * [`EndReason`]: why a session ended.
//! * [`Timing`]: time spent in a stage, for the session's debug statistics.

mod backend;
mod capabilities;
mod clipboard;
mod end;
mod files;
mod frame;
mod gfx;
mod input;
mod pointer;
mod prompt;
mod sound;
mod stats;
mod timing;

pub use backend::Backend;
pub use capabilities::Capabilities;
pub use clipboard::{ClipFormat, ClipboardEvent, CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT};
pub use end::EndReason;
pub use files::{Copying, FileCopy, FILE_LIST_FORMAT};
pub use frame::Frame;
pub use gfx::{halved, Colours, Dmabuf, DmabufPlane, GfxFrame, GfxOp, Nv12, Planes, VideoPart, VideoPicture, VideoSource, VideoStep, GUIDE, MAX_BATCH_BYTES, MAX_BATCH_COVER};
pub use input::{InputEvent, MouseButton};
pub use pointer::{PointerImage, PointerSource, PointerUpdate};
pub use prompt::{CertificateDecision, CertificateInfo, Credentials};
pub use sound::AudioOutput;
pub use stats::Stats;
pub use timing::Timing;

/// A rectangle in pixels: of the remote desktop (damage) or of one of its surfaces
/// (graphics operations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
