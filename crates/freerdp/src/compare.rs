//! `--debug=compare`: decoding Progressive pictures as FreeRDP does and with our changes to
//! it (crates/freerdp-sys/patches), in turn in one session, and what the server sends.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

use crate::sys;

extern "C" {
    /// 0003-progressive-compare.patch: 1 for FreeRDP's own way, 0 for ours, -1 to leave it.
    /// Returns the tiles decoded so far.
    fn rustytsc_progressive_compare(plain: i32) -> u32;
}

static ON: AtomicBool = AtomicBool::new(false);
static DECODE_NS: AtomicU64 = AtomicU64::new(0);
static PICTURES: AtomicU64 = AtomicU64::new(0);
/// Commands and bytes by codec id.
static CODECS: Mutex<BTreeMap<u32, (u64, u64)>> = Mutex::new(BTreeMap::new());

/// Everything counted so far.
#[derive(Clone, Default)]
pub struct Counted {
    pub tiles: u32,
    /// Progressive commands, and how long the session waited for them to decode.
    pub pictures: u64,
    pub decoding: Duration,
    /// Commands and bytes by codec.
    pub codecs: BTreeMap<&'static str, (u64, u64)>,
}

/// Count from now on.
pub fn start() {
    ON.store(true, Relaxed);
}

/// Decode as FreeRDP does (`plain`) or with our changes, from the next command on.
pub fn decode_plain(plain: bool) {
    // SAFETY: sets a number the decoder reads.
    unsafe { rustytsc_progressive_compare(plain.into()) };
}

pub fn counted() -> Counted {
    let mut codecs = BTreeMap::new();
    for (id, (n, bytes)) in CODECS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter() {
        let c: &mut (u64, u64) = codecs.entry(crate::stats::codec_name(*id)).or_default();
        *c = (c.0 + n, c.1 + bytes);
    }
    // SAFETY: reads a number.
    let tiles = unsafe { rustytsc_progressive_compare(-1) };
    Counted { tiles, pictures: PICTURES.load(Relaxed), decoding: Duration::from_nanos(DECODE_NS.load(Relaxed)), codecs }
}

pub(crate) fn command(cmd: &sys::RDPGFX_SURFACE_COMMAND) {
    if ON.load(Relaxed) {
        let mut all = CODECS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let c = all.entry(cmd.codecId).or_default();
        *c = (c.0 + 1, c.1 + u64::from(cmd.length));
    }
}

pub(crate) fn decoded(took: Duration) {
    PICTURES.fetch_add(1, Relaxed);
    DECODE_NS.fetch_add(took.as_nanos() as u64, Relaxed);
}
