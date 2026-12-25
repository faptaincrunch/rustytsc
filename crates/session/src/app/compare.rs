//! `--debug=compare`: which way of decoding Progressive pictures costs less, on what the
//! server sends in this very session. The two ways take turns of [`TURN`]; only turns with
//! the picture on screen count. A summary every [`TURNS`] turns.

use std::time::{Duration, Instant};

use freerdp::compare::{self, Counted};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};

use super::App;

const TURN: Duration = Duration::from_secs(2);
const TURNS: usize = 30;

/// One way's turn, or a sum of them.
#[derive(Clone, Copy, Default)]
struct Turn {
    span: f64,
    cpu: f64,
    updates: u64,
    tiles: u32,
    pictures: u64,
    decoding: f64,
}

struct Mark {
    at: Instant,
    cpu: Duration,
    updates: u64,
    counted: Counted,
}

pub(super) struct Compare {
    mark: Mark,
    /// Counters at the last summary, for what the server sent since.
    since: Counted,
    /// Whether the picture was off the screen at some time in this turn.
    hidden: bool,
    turn: usize,
    /// FreeRDP's way, then ours.
    ways: [Vec<Turn>; 2],
}

/// Ours, FreeRDP's, FreeRDP's, ours: a clip that gets busier or calmer favours neither.
fn plain(turn: usize) -> bool {
    matches!(turn % 4, 1 | 2)
}

/// Processor time of this process, all threads.
fn cpu() -> Duration {
    // SAFETY: plain data for getrusage to fill in.
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let of = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
    of(u.ru_utime) + of(u.ru_stime)
}

fn sum(turns: &[Turn]) -> Turn {
    turns.iter().fold(Turn::default(), |a, t| Turn {
        span: a.span + t.span,
        cpu: a.cpu + t.cpu,
        updates: a.updates + t.updates,
        tiles: a.tiles + t.tiles,
        pictures: a.pictures + t.pictures,
        decoding: a.decoding + t.decoding,
    })
}

/// `a` over `b`, 0 without any `b`.
fn per(a: f64, b: f64) -> f64 {
    if b > 0.0 { a / b } else { 0.0 }
}

/// The summary's lines about the two ways: FreeRDP's turns and ours.
fn summary(ways: &[Vec<Turn>; 2]) -> String {
    let mut out = String::new();
    let each = [sum(&ways[0]), sum(&ways[1])];
    for (name, t) in ["old", "new"].iter().zip(&each) {
        out += &format!(
            "  {name} step: CPU {:.1}% of a core, {:.1} updates/s, {:.0} tiles/s; CPU {:.1} us a tile, {:.2} ms an update; {:.2} ms to decode a Progressive picture\n",
            per(t.cpu * 100.0, t.span),
            per(t.updates as f64, t.span),
            per(f64::from(t.tiles), t.span),
            per(t.cpu * 1e6, f64::from(t.tiles)),
            per(t.cpu * 1e3, t.updates as f64),
            per(t.decoding * 1e3, t.pictures as f64),
        );
    }
    let change = |f: fn(&Turn) -> f64| match (f(&each[0]), f(&each[1])) {
        (old, new) if old > 0.0 && new > 0.0 => format!("{:+.0}%", (new / old - 1.0) * 100.0),
        _ => "no figure".into(),
    };
    // Every turn of ours against the turn of FreeRDP's beside it: how sure this is.
    let a_tile = |t: &Turn| per(t.cpu, f64::from(t.tiles));
    let pairs: Vec<bool> = ways[0].iter().zip(&ways[1]).filter(|(o, n)| o.tiles > 0 && n.tiles > 0).map(|(o, n)| a_tile(n) < a_tile(o)).collect();
    out += &format!(
        "  new against old: CPU a tile {}, CPU an update {}; less CPU a tile in {} of {} pairs of turns\n",
        change(|t| per(t.cpu, f64::from(t.tiles))),
        change(|t| per(t.cpu, t.updates as f64)),
        pairs.iter().filter(|&&less| less).count(),
        pairs.len()
    );
    out
}

impl App {
    fn compare_mark(&self) -> Mark {
        Mark { at: Instant::now(), cpu: cpu(), updates: self.shared.frames.load(std::sync::atomic::Ordering::Relaxed), counted: compare::counted() }
    }

    /// Start taking turns, with `--debug=compare`; or decode FreeRDP's way all session, with
    /// `--debug=original-decode`.
    pub(super) fn start_compare(&mut self) {
        if !crate::flags::debug("compare") {
            if crate::flags::debug("original-decode") {
                compare::decode_plain(true);
                eprintln!("original-decode: Progressive pictures are decoded as FreeRDP does");
            }
            return;
        }
        if self.compare.is_some() {
            return;
        }
        compare::start();
        compare::decode_plain(plain(0));
        let mark = self.compare_mark();
        let since = mark.counted.clone();
        self.compare = Some(Compare { mark, since, hidden: self.output_hidden, turn: 0, ways: Default::default() });
        eprintln!("compare: started; the first summary comes after {} s with the picture on screen", TURN.as_secs() * TURNS as u64);
        let _ = self.loop_handle.insert_source(Timer::from_duration(TURN), |_, _, app: &mut App| {
            app.compare_turn();
            TimeoutAction::ToDuration(TURN)
        });
    }

    /// The picture left the screen: this turn doesn't count.
    pub(super) fn compare_hidden(&mut self) {
        if let Some(c) = self.compare.as_mut() {
            c.hidden = true;
        }
    }

    fn compare_turn(&mut self) {
        let now = self.compare_mark();
        let hidden = self.output_hidden;
        let Some(c) = self.compare.as_mut() else { return };
        if !std::mem::replace(&mut c.hidden, hidden) {
            c.ways[usize::from(!plain(c.turn))].push(Turn {
                span: now.at.duration_since(c.mark.at).as_secs_f64(),
                cpu: now.cpu.saturating_sub(c.mark.cpu).as_secs_f64(),
                updates: now.updates.saturating_sub(c.mark.updates),
                tiles: now.counted.tiles.wrapping_sub(c.mark.counted.tiles),
                pictures: now.counted.pictures - c.mark.counted.pictures,
                decoding: now.counted.decoding.saturating_sub(c.mark.counted.decoding).as_secs_f64(),
            });
            c.turn += 1;
            compare::decode_plain(plain(c.turn));
            if c.turn % TURNS == 0 {
                let mut text = format!(
                    "compare: {} turns of {} s on screen; zero-copy video {}\n{}",
                    c.turn,
                    TURN.as_secs(),
                    if media::video::enabled() { "on" } else { "off" },
                    summary(&c.ways)
                );
                let sent: Vec<(&str, u64, u64)> = (now.counted.codecs.iter())
                    .map(|(name, (n, bytes))| {
                        let before = c.since.codecs.get(name).copied().unwrap_or_default();
                        (*name, n - before.0, bytes - before.1)
                    })
                    .collect();
                let all: u64 = sent.iter().map(|s| s.2).sum();
                for (name, n, bytes) in sent.iter().filter(|s| s.1 > 0) {
                    text += &format!("  received {name}: {n} pieces, {:.1} MB, {:.0}% of the picture data\n", *bytes as f64 / 1e6, per(*bytes as f64 * 100.0, all as f64));
                }
                c.since = now.counted.clone();
                eprint!("{text}");
            }
        }
        c.mark = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ways_get_as_many_turns_and_the_summary_compares_them() {
        assert_eq!((0..TURNS + 2).filter(|&t| plain(t)).count(), (TURNS + 2) / 2);
        let turn = |cpu| Turn { span: 2.0, cpu, updates: 20, tiles: 1000, pictures: 10, decoding: cpu / 4.0 };
        let text = summary(&[vec![turn(1.0), turn(1.2)], vec![turn(0.5), turn(0.6)]]);
        assert!(text.contains("old step: CPU 55.0% of a core, 10.0 updates/s, 500 tiles/s; CPU 1100.0 us a tile, 55.00 ms an update"), "{text}");
        assert!(text.contains("CPU a tile -50%, CPU an update -50%; less CPU a tile in 2 of 2 pairs"), "{text}");
        assert!(summary(&[vec![], vec![]]).contains("no figure"));
    }
}
