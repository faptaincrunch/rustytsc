//! Safe wrapper over FreeRDP 3.
//!
//! * [`Settings`]: typed access to `rdpSettings`, filled from an `.rdp` file
//!   ([`rdpfile::RdpFile`]) and a monitor layout ([`layout::Layout`]).
//! * [`Session`]: runs one connection on its own thread. It calls back into a
//!   [`Handler`] for credentials, certificates, frames and disconnects, and takes
//!   [`InputEvent`]s from any thread through [`SessionHandle`].
//!
//! Every FreeRDP call happens on the session thread. The handle only queues input and
//! signals events, which is thread-safe in WinPR.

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

mod addins;
mod audio;
mod certstore;
#[cfg(target_arch = "x86_64")]
mod chroma;
pub mod devices;
mod clipboard;
pub mod compare;
mod clipcopy;
mod clipfiles;
mod display;
mod error;
mod ffi_util;
mod handler;
mod location;
mod mousecursor;
mod session;
mod planar;
mod pointer;
mod rail;
mod settings;
mod sndclose;
mod stats;
mod gfx;

pub use audio::AudioOutput;
pub use error::Error;
pub use handler::*;
pub use session::{ended_on_purpose, logged_off, InputEvent, MouseButton, Session, SessionHandle};
pub use clipboard::{CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT};
pub use clipfiles::{ClipFiles, Copying, FILE_LIST_FORMAT};
pub use settings::{drives_for_linux, drives_for_untrusted, Drives, FileTrust, Settings, SettingsRef};
pub use stats::{codec_name, Stats, Timing, Transport};
pub use gfx::{GfxFrame, GfxOp, MAX_BATCH_BYTES};
#[cfg(feature = "video-test")]
pub use gfx::VideoTest;
pub use rail::{exec_error, RailCommand, RailEvent, RailIcon, RailWindow};

pub use freerdp_sys as sys;

/// FreeRDP library version string, e.g. "3.35.0".
pub fn version() -> &'static str {
    unsafe { ffi_util::cstr_static(sys::freerdp_get_version_string()) }
}

/// Check that the FreeRDP loaded at run time is the one this crate was built for. Built
/// against 3.33 or later, the connect callbacks live in `rdpClientContext`; an older
/// library ignores them there, so the session would connect without any of our
/// pre-connect setup (seen when a binary without an rpath picked up a system 3.32).
pub fn check_library() -> Result<(), String> {
    let (mut major, mut minor, mut rev) = (0, 0, 0);
    unsafe { sys::freerdp_get_version(&mut major, &mut minor, &mut rev) };
    let built_for_3_33 = cfg!(freerdp_3_33);
    if major != 3 || (built_for_3_33 && minor < 33) || (!built_for_3_33 && minor >= 33) {
        return Err(format!(
            "built for FreeRDP 3.{}, but FreeRDP {major}.{minor}.{rev} was loaded (check the binary's rpath or LD_LIBRARY_PATH)",
            if built_for_3_33 { "33 or later" } else { "x before 33" }
        ));
    }
    Ok(())
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn the_loaded_library_matches_the_build() {
        super::check_library().unwrap();
    }
}
