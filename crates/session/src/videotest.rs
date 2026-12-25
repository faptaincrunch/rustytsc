//! rustytsc-video-test: what each way from H.264 to a drawn desktop costs on this computer,
//! with the session's own code and streams made for it (scripts/video-test-streams.py), and
//! whether both ways give the same pixels. No connection and no window. `live` watches a
//! running session instead.

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use media::Backend;
use remote::{GfxFrame, GfxOp};

use crate::render::Gpu;

macro_rules! stream {
    ($name:literal) => {
        include_bytes!(concat!(env!("VIDEO_TEST_STREAMS"), "/", $name))
    };
}

struct Case {
    name: &'static str,
    size: (u32, u32),
    /// Two pictures an update.
    full: bool,
    stream: &'static [u8],
}

const CASES: [Case; 4] = [
    Case { name: "1440p, normal colour (AVC420)", size: (2560, 1440), full: false, stream: stream!("avc420-1440.h264") },
    Case { name: "1440p, full colour (AVC444v2)", size: (2560, 1440), full: true, stream: stream!("avc444-1440.h264") },
    Case { name: "4K, normal colour (AVC420)", size: (3840, 2160), full: false, stream: stream!("avc420-2160.h264") },
    Case { name: "4K, full colour (AVC444v2)", size: (3840, 2160), full: true, stream: stream!("avc444-2160.h264") },
];

const RATE: u32 = 60;
const RUNS: usize = 3;
/// Updates drawn before the clock starts: the first ones set everything up.
const WARM: usize = 12;

/// What the process has used so far.
struct Used {
    at: Instant,
    cpu: Duration,
    /// Nanoseconds of each GPU engine, by the kernel's count for one process.
    gpu: BTreeMap<String, u64>,
}

impl Used {
    fn now(pid: &str) -> Option<Self> {
        Some(Self { at: Instant::now(), cpu: cpu(pid)?, gpu: engines(pid) })
    }

    /// Percent since `self`: of one processor core, and of each engine.
    fn percent(&self, now: &Self) -> (f64, BTreeMap<String, f64>) {
        let span = now.at.duration_since(self.at).as_secs_f64().max(1e-9);
        let gpu = now.gpu.iter().map(|(k, v)| (k.clone(), v.saturating_sub(self.gpu.get(k).copied().unwrap_or(0)) as f64 / 1e7 / span)).collect();
        (now.cpu.saturating_sub(self.cpu).as_secs_f64() * 100.0 / span, gpu)
    }
}

/// The processor time all threads of `pid` have used.
fn cpu(pid: &str) -> Option<Duration> {
    if pid == "self" {
        // SAFETY: plain data for getrusage to fill in.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } != 0 {
            return None;
        }
        let of = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
        return Some(of(u.ru_utime) + of(u.ru_stime));
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the name, which may hold spaces: the 12th and 13th are its ticks.
    let mut rest = stat.rsplit_once(") ")?.1.split(' ').skip(11).map_while(|v| v.parse::<u64>().ok());
    let ticks = rest.next()? + rest.next()?;
    let a_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|&n| n > 0)?;
    Some(Duration::from_nanos(ticks * 1_000_000_000 / a_second))
}

/// The kernel's per-process GPU times (drm-usage-stats), each client counted once.
fn engines(pid: &str) -> BTreeMap<String, u64> {
    let mut clients = BTreeMap::new();
    for f in std::fs::read_dir(format!("/proc/{pid}/fdinfo")).into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(f.path()) else { continue };
        let value = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map(str::trim);
        let Some(client) = value("drm-client-id:") else { continue };
        clients.insert((value("drm-pdev:").unwrap_or_default().to_owned(), client.to_owned()), text);
    }
    let mut sum = BTreeMap::new();
    for text in clients.values() {
        for l in text.lines() {
            let Some((name, v)) = l.strip_prefix("drm-engine-").and_then(|l| l.split_once(':')) else { continue };
            if let Some(ns) = v.trim().strip_suffix(" ns").and_then(|v| v.parse::<u64>().ok()) {
                *sum.entry(name.to_owned()).or_insert(0) += ns;
            }
        }
    }
    sum
}

struct Measured {
    /// Percent of one core.
    cpu: f64,
    /// Processor time an update took.
    cpu_ms: f64,
    gpu: BTreeMap<String, f64>,
    /// From an update's H.264 to it drawn, in ms: the median, the 95th of a hundred, the most.
    delay: [f64; 3],
    late: usize,
    updates: usize,
    stayed: bool,
}

/// One surface that shows a case's stream.
struct Player<'a> {
    units: Vec<&'a [u8]>,
    full: bool,
    next: usize,
    surface: freerdp::VideoTest,
}

impl<'a> Player<'a> {
    fn new(case: &'a Case, id: u16, backend: Backend) -> Result<Self, String> {
        Ok(Self { units: media::access_units(case.stream), full: case.full, next: 0, surface: freerdp::VideoTest::new(id, case.size.0, case.size.1, backend)? })
    }

    fn ops(&mut self) -> Result<Vec<GfxOp>, String> {
        let mut unit = || {
            self.next += 1;
            self.units[(self.next - 1) % self.units.len()].to_vec()
        };
        let (mut main, mut chroma) = (unit(), self.full.then(unit));
        self.surface.update(&mut main, chroma.as_deref_mut())
    }
}

fn frame(ops: Vec<GfxOp>) -> GfxFrame {
    GfxFrame { ops, ..Default::default() }
}

fn start(gpu: &mut Gpu, ids: &[u16], (width, height): (u32, u32)) -> Result<(), String> {
    let mut ops = vec![GfxOp::Reset { width, height }];
    for &id in ids {
        ops.push(GfxOp::Create { id, width, height, alpha: false });
        ops.push(GfxOp::Map { id, x: 0, y: 0, width, height, target: (width, height) });
    }
    gpu.run_gfx(&frame(ops)).map(drop)
}

fn end(gpu: &mut Gpu, ids: &[u16]) -> Result<(), String> {
    gpu.run_gfx(&frame(ids.iter().map(|&id| GfxOp::Delete { id }).collect())).map(drop)
}

/// `case` at [`RATE`] updates a second for `time`, straight from the decoder or by memory.
fn measure(gpu: &mut Gpu, case: &Case, backend: Backend, straight: bool, time: Duration) -> Result<Measured, String> {
    media::video::enable(straight);
    let mut player = Player::new(case, 1, backend)?;
    start(gpu, &[1], case.size)?;
    for _ in 0..WARM {
        gpu.run_gfx(&frame(player.ops()?))?;
    }
    gpu.finish();
    let before = Used::now("self").ok_or("no process times")?;
    let mut delays = Vec::with_capacity(4096);
    let mut late = 0;
    let mut due = Instant::now();
    while before.at.elapsed() < time {
        due += Duration::from_secs(1) / RATE;
        match due.checked_duration_since(Instant::now()) {
            Some(d) => std::thread::sleep(d),
            None => {
                late += 1;
                due = Instant::now();
            }
        }
        let began = Instant::now();
        gpu.run_gfx(&frame(player.ops()?))?;
        gpu.finish();
        delays.push(began.elapsed().as_secs_f64() * 1e3);
    }
    let after = Used::now("self").ok_or("no process times")?;
    let updates = delays.len();
    let stayed = media::video::stayed();
    if player.surface.backend() != Some(backend) {
        return Err("the hardware decoder gave up on this stream".into());
    }
    end(gpu, &[1])?;
    let (cpu, gpu) = before.percent(&after);
    delays.sort_by(f64::total_cmp);
    let at = |p: usize| delays[(delays.len() * p / 100).min(delays.len() - 1)];
    let cpu_ms = after.cpu.saturating_sub(before.cpu).as_secs_f64() * 1e3 / updates as f64;
    Ok(Measured { cpu, cpu_ms, gpu, delay: [at(50), at(95), at(100)], late, updates, stayed: straight && stayed })
}

/// How far two pictures' bytes are apart: how many differ, the most, and the PSNR in dB.
fn apart(a: &[u8], b: &[u8]) -> (usize, u8, f64) {
    let (mut n, mut most, mut squares) = (0, 0, 0u64);
    for (x, y) in a.iter().zip(b) {
        let d = x.abs_diff(*y);
        n += usize::from(d > 0);
        most = most.max(d);
        squares += u64::from(d) * u64::from(d);
    }
    (n, most, 10.0 * (255.0 * 255.0 * a.len() as f64 / squares as f64).log10())
}

/// `case`'s pictures by each way, against a software decoder's put together on the GPU (the
/// other way leaves out some of AVC444v2's colours of a software decoder's picture whose
/// rows have no room to spare).
fn compare(gpu: &mut Gpu, case: &Case, backend: Backend) -> Result<String, String> {
    let ways = [(1, Backend::Software, true), (2, backend, false), (3, backend, true)];
    let mut players = Vec::new();
    for (id, backend, straight) in ways {
        media::video::enable(straight);
        players.push(Player::new(case, id, backend)?);
    }
    start(gpu, &[1, 2, 3], case.size)?;
    let mut worst = [(0, 0, f64::INFINITY); 2];
    let mut compared = 0;
    for i in 0..18 {
        for (p, (_, _, straight)) in players.iter_mut().zip(ways) {
            media::video::enable(straight);
            gpu.run_gfx(&frame(p.ops()?))?;
        }
        if i % 4 == 1 {
            compared += 1;
            let right = gpu.surface_pixels(1, case.size);
            for (w, id) in worst.iter_mut().zip([2, 3]) {
                let (n, most, psnr) = apart(&right, &gpu.surface_pixels(id, case.size));
                *w = (w.0.max(n), w.1.max(most), w.2.min(psnr));
            }
        }
    }
    end(gpu, &[1, 2, 3])?;
    let say = |(n, most, psnr): (usize, u8, f64)| if n == 0 { "identical".to_owned() } else { format!("{n} values differ, by up to {most} of 255, PSNR {psnr:.1} dB") };
    Ok(format!("  Picture vs. reference, {compared} pictures: now {}; zero-copy {}", say(worst[0]), say(worst[1])))
}

/// The middle one of an odd number, with the least and the most.
fn spread(mut v: Vec<f64>) -> (f64, f64, f64) {
    v.sort_by(f64::total_cmp);
    (v[v.len() / 2], v[0], v[v.len() - 1])
}

fn show(name: &str, runs: &[Measured], f: impl Fn(&Measured) -> f64, unit: &str) -> String {
    let (mid, least, most) = spread(runs.iter().map(f).collect());
    format!("{name} {mid:.2} {unit} ({least:.2} to {most:.2})")
}

fn run(quick: bool) -> Result<(), String> {
    println!("rustytsc video test, 1 (rustytsc {})", env!("CARGO_PKG_VERSION"));
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let cpuinfo = read("/proc/cpuinfo");
    println!("Processor  {}", cpuinfo.lines().find_map(|l| l.strip_prefix("model name")).map_or("unknown", |l| l.trim_start_matches([' ', '\t', ':'])));
    println!("Kernel     {}", read("/proc/sys/kernel/osrelease").trim());
    let mut gpu = Gpu::offscreen()?;
    println!("Renderer   {}", gpu.renderer_name());
    println!("Sharing    {}", if gpu.can_import() { "EGL can import dma-bufs" } else { "EGL can't import dma-bufs: zero-copy isn't possible here" });
    let backend = match media::H264Decoder::open(Backend::Vaapi) {
        Ok(_) => Backend::Vaapi,
        Err(e) => {
            println!("Decoder    no VA-API ({e}); by software, which says nothing about zero-copy");
            Backend::Software
        }
    };
    if backend == Backend::Vaapi {
        println!("Decoder    VA-API");
    }
    let time = Duration::from_secs_f64(if quick { 1.0 } else { 5.0 });
    println!("{RATE} updates a second, {RUNS} runs of {} s each way in turn. Middle run (least to most).", time.as_secs());
    for case in &CASES[..if quick { 2 } else { CASES.len() }] {
        println!("\n{}", case.name);
        let (mut now, mut straight) = (Vec::new(), Vec::new());
        for i in 0..RUNS {
            // In turn, and the other first every second time: heat and clocks even out.
            for way in [i % 2 == 1, i % 2 == 0] {
                let m = measure(&mut gpu, case, backend, way, time)?;
                if way { &mut straight } else { &mut now }.push(m);
            }
        }
        for (name, runs) in [("Now      ", &now), ("Zero-copy", &straight)] {
            let late: usize = runs.iter().map(|m| m.late).sum();
            let all: usize = runs.iter().map(|m| m.updates).sum();
            println!("  {name}  {}; {}", show("CPU", runs, |m| m.cpu_ms, "ms an update"), show("load", runs, |m| m.cpu, "% of a core"));
            println!("             delay: {}; {}; {}; {late} of {all} late", show("median", runs, |m| m.delay[0], "ms"), show("95%", runs, |m| m.delay[1], "ms"), show("most", runs, |m| m.delay[2], "ms"));
            let engines: Vec<String> = runs[0].gpu.keys().map(|k| show(k, runs, |m| m.gpu.get(k).copied().unwrap_or(0.0), "%")).collect();
            println!("             GPU: {}", if engines.is_empty() { "the kernel gives no figures".into() } else { engines.join("; ") });
        }
        if !straight.iter().all(|m| m.stayed) {
            println!("  Zero-copy wasn't in use: the pictures went through memory.");
        }
        println!("{}", compare(&mut gpu, case, backend)?);
    }
    Ok(())
}

/// Watch every running session for `time`.
fn live(time: Duration) -> Result<(), String> {
    let mut sessions = Vec::new();
    for e in std::fs::read_dir("/proc").map_err(|e| e.to_string())?.flatten() {
        let Ok(pid) = e.file_name().into_string() else { continue };
        // The kernel keeps 15 letters of a name.
        if std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "rustytsc-sessio") {
            if let Some(u) = Used::now(&pid) {
                sessions.push((pid, u));
            }
        }
    }
    if sessions.is_empty() {
        return Err("no rustytsc session is running".into());
    }
    println!("Watching {} session(s) for {} s...", sessions.len(), time.as_secs());
    std::thread::sleep(time);
    for (pid, before) in sessions {
        let Some(after) = Used::now(&pid) else {
            println!("Session {pid} ended");
            continue;
        };
        let (cpu, gpu) = before.percent(&after);
        let gpu: Vec<String> = gpu.iter().map(|(k, v)| format!("{k} {v:.1}%")).collect();
        println!("Session {pid}: CPU {cpu:.1}% of a core; GPU: {}", if gpu.is_empty() { "no figures".into() } else { gpu.join(", ") });
    }
    Ok(())
}

pub fn main() -> ExitCode {
    crate::render::quiet_driver_probing();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => run(false),
        ["quick"] => run(true),
        ["live"] => live(Duration::from_secs(30)),
        _ => Err("usage: rustytsc-video-test [quick | live]".into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rustytsc-video-test: {e}");
            ExitCode::FAILURE
        }
    }
}
