//! Statistics overlay: a panel in the window's top-left corner, on a subsurface of the
//! session window, toggled with Ctrl+Alt+Shift+F12 and redrawn once a second while shown.
//!
//! Rates are averages over the last [`WINDOW`] (or since the overlay opened, if that is
//! shorter), so the figures don't jump around from one second to the next. The panel
//! takes no input (empty input region): clicks and pointer motion reach the desktop.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::RegistrationToken;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::Buffer;
use wayland_client::protocol::{wl_shm, wl_subsurface::WlSubsurface, wl_surface::WlSurface};

use super::App;
use crate::ui;

/// Offset of the panel from the window's top-left corner, in logical pixels.
const MARGIN: i32 = 8;
/// How often the figures refresh.
const PERIOD: Duration = Duration::from_secs(1);
/// Span the rates are averaged over.
const WINDOW: Duration = Duration::from_secs(5);

/// Counter values at one moment. All counters only grow.
#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    /// Desktop updates from the server (each FreeRDP paint batch).
    updates: u64,
    /// Frames committed to the compositor.
    presented: u64,
    bytes_in: u64,
    gfx_commands: u64,
    gfx_bytes: u64,
}

/// Averages over the samples kept in [`Samples`].
#[derive(Debug, Default, PartialEq)]
struct Rates {
    updates: f64,
    presented: f64,
    /// Bits per second received on the main (TCP) connection. Once a UDP tunnel carries
    /// the dynamic channels, graphics and audio no longer count here.
    bits: f64,
    /// Encoded graphics bits per second, whatever the transport.
    gfx_bits: f64,
    /// Encoded bytes per graphics command (0 when there were none).
    bytes_per_command: f64,
    /// Seconds the rates cover.
    span: f64,
}

/// The last [`WINDOW`] of samples, oldest first.
#[derive(Default)]
struct Samples(VecDeque<Sample>);

impl Samples {
    /// Add a sample and drop those older than [`WINDOW`], keeping at least two.
    fn push(&mut self, s: Sample) {
        self.0.push_back(s);
        while self.0.len() > 2 && s.at.duration_since(self.0[1].at) >= WINDOW {
            self.0.pop_front();
        }
    }

    /// Rates between the oldest and newest sample; all zero with fewer than two.
    fn rates(&self) -> Rates {
        let (Some(a), Some(b)) = (self.0.front(), self.0.back()) else { return Rates::default() };
        let span = b.at.duration_since(a.at).as_secs_f64();
        if span <= 0.0 {
            return Rates::default();
        }
        let per_s = |x: u64, y: u64| y.saturating_sub(x) as f64 / span;
        let commands = b.gfx_commands.saturating_sub(a.gfx_commands);
        Rates {
            updates: per_s(a.updates, b.updates),
            presented: per_s(a.presented, b.presented),
            bits: per_s(a.bytes_in, b.bytes_in) * 8.0,
            gfx_bits: per_s(a.gfx_bytes, b.gfx_bytes) * 8.0,
            bytes_per_command: if commands == 0 {
                0.0
            } else {
                b.gfx_bytes.saturating_sub(a.gfx_bytes) as f64 / commands as f64
            },
            span,
        }
    }
}

/// The overlay while it is shown.
pub struct Overlay {
    /// Its subsurface in our window; none while the app shows us (it gets the image).
    sub: Option<WlSubsurface>,
    surface: Option<WlSurface>,
    /// The buffer on screen; replaced on each redraw (sctk frees it once released).
    buffer: Option<Buffer>,
    timer: Option<RegistrationToken>,
    samples: Samples,
    /// When the figures last went to the log (`--debug=stats`).
    logged: Option<Instant>,
}

impl Drop for Overlay {
    /// Destroy the subsurface before its surface, as the protocol asks.
    fn drop(&mut self) {
        if let Some(s) = self.sub.take() {
            s.destroy();
        }
        if let Some(s) = self.surface.take() {
            s.destroy();
        }
    }
}

/// The fastest link the server's measurement can be believed for, in kbit/s (100
/// Gbit/s).
const MAX_LINK_KBPS: u32 = 100_000_000;

/// The link speed the server measured, for the statistics ("" if none). The server times
/// a burst of test data from the milliseconds the client reports (FreeRDP's whole ones):
/// on a fast link the burst fits in one, 0 ms goes back, and the server's figure is the
/// burst divided by about nothing (2 100 654 Mbit/s seen live). Past any real link, it
/// says so instead.
fn link(kbps: u32) -> String {
    match kbps {
        0 => String::new(),
        k if k > MAX_LINK_KBPS => ", link too fast to measure".into(),
        k => format!(", link {}", bitrate(f64::from(k) * 1e3)),
    }
}

/// "12.3 Mbit/s", "850 kbit/s".
/// The audio line: format, buffer fill against its target, drift correction, underruns.
fn audio_line(a: &audio::Stats) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    if !a.open.load(Relaxed) {
        return "not playing".into();
    }
    let (rate, ch) = (a.rate.load(Relaxed), a.channels.load(Relaxed));
    let overflows = a.overflows.load(Relaxed);
    let picture = a.picture_ms.load(Relaxed);
    format!(
        "{:.1} kHz {}, buffer {} of {} ms + {} ms device{}{}{}, drift {:+.2}%, {} underrun(s){}",
        f64::from(rate) / 1000.0,
        if ch == 2 { "stereo".to_string() } else { format!("{ch} ch") },
        a.fill_ms.load(Relaxed),
        a.target_ms.load(Relaxed),
        a.device_ms.load(Relaxed),
        if picture > 0 { format!(" (pictures {picture} ms after arriving)") } else { String::new() },
        match a.hold_ms.load(Relaxed) {
            0 => String::new(),
            h => format!(", held {h} ms"),
        },
        match a.trimmed_ms.load(Relaxed) {
            0 => String::new(),
            t => format!(", {t} ms cut to catch up"),
        },
        f64::from(a.drift_ppm.load(Relaxed)) / 1e4,
        a.underruns.load(Relaxed),
        if overflows > 0 { format!(", {overflows} overflow(s)") } else { String::new() },
    )
}

fn bitrate(bits: f64) -> String {
    if bits >= 1e6 {
        format!("{:.1} Mbit/s", bits / 1e6)
    } else {
        format!("{:.0} kbit/s", bits / 1e3)
    }
}

/// "14.2 KB", "830 B".
fn size(bytes: f64) -> String {
    if bytes >= 1024.0 {
        format!("{:.1} KB", bytes / 1024.0)
    } else {
        format!("{bytes:.0} B")
    }
}

impl App {
    /// Show the overlay, or hide it if shown. Does nothing without a window or without
    /// wl_subcompositor.
    pub(super) fn toggle_overlay(&mut self) {
        if let Some(mut o) = self.overlay.take() {
            if let Some(t) = o.timer.take() {
                self.loop_handle.remove(t);
            }
            let in_app = o.surface.is_none();
            drop(o);
            if in_app {
                self.host_overlay(None, 0);
            }
            if let Some(win) = &self.win {
                win.window.commit();
            }
            return;
        }
        // Shown by the app: it gets the panel as an image.
        if self.shown_by_app() {
            let timer = self
                .loop_handle
                .insert_source(Timer::immediate(), |_, _, app: &mut App| {
                    app.draw_overlay();
                    TimeoutAction::ToDuration(PERIOD)
                })
                .ok();
            self.overlay = Some(Overlay { sub: None, surface: None, buffer: None, timer, samples: Samples::default(), logged: None });
            return;
        }
        let (Some(sc), Some(win)) = (&self.subcompositor, &self.win) else { return };
        let (sub, surface) = sc.create_subsurface(win.window.wl_surface().clone(), &self.qh);
        sub.set_position(MARGIN, MARGIN);
        sub.set_desync();
        if let Ok(region) = Region::new(&*self.compositor) {
            surface.set_input_region(Some(region.wl_region()));
        }
        // The position is parent state: it applies with the parent's next commit.
        win.window.commit();
        let timer = self
            .loop_handle
            .insert_source(Timer::immediate(), |_, _, app: &mut App| {
                app.draw_overlay();
                TimeoutAction::ToDuration(PERIOD)
            })
            .ok();
        self.overlay = Some(Overlay { sub: Some(sub), surface: Some(surface), buffer: None, timer, samples: Samples::default(), logged: None });
    }

    /// With `--debug=stats`, copy the overlay's figures to the log every
    /// [`WINDOW`] while it is open, to compare runs afterwards (TCP and UDP, say).
    fn log_stats(&mut self, lines: &[String]) {
        if !crate::flags::debug("stats") {
            return;
        }
        let Some(o) = self.overlay.as_mut() else { return };
        let now = Instant::now();
        if o.logged.is_some_and(|t| now.duration_since(t) < WINDOW) {
            return;
        }
        o.logged = Some(now);
        for l in lines {
            eprintln!("stats: {l}");
        }
    }

    /// The counters now.
    fn sample(&self) -> Sample {
        let net = self.session.as_ref().map(|s| s.stats()).unwrap_or_default();
        Sample {
            at: Instant::now(),
            updates: self.shared.frames.load(Ordering::Relaxed),
            presented: self.win.as_ref().map_or_else(|| self.host_shown().map_or(0, |(_, _, sent)| sent), |w| w.presented),
            bytes_in: net.bytes_in,
            gfx_commands: net.gfx_commands,
            gfx_bytes: net.gfx_bytes,
        }
    }

    /// Lines the overlay shows, after recording a new sample.
    fn overlay_lines(&mut self) -> Option<Vec<String>> {
        let sample = self.sample();
        let net = self.session.as_ref().map(|s| s.stats()).unwrap_or_default();
        let (dw, dh) = {
            let d = self.shared.desktop();
            (d.width, d.height)
        };
        let o = self.overlay.as_mut()?;
        o.samples.push(sample);
        let r = o.samples.rates();
        let window = match (self.win.as_ref(), self.host_shown()) {
            (Some(win), _) => format!("Window     {}×{} at scale {:.2}{}", win.size.0, win.size.1, win.scale, if win.fullscreen { ", fullscreen" } else { "" }),
            (None, Some(((w, h), scale, _))) => format!("Window     {w}×{h} device pixels in the rustytsc window, scale {scale:.2}"),
            (None, None) => return None,
        };

        let renderer = match &self.gpu {
            Some(g) => format!("EGL/GLES · {}", crate::prompt::clean(&g.renderer_name(), false)),
            None => "shm (CPU copy)".into(),
        };
        let codec = net.codec;
        // H.264 decoding: ours on the GPU path (once a picture came), else FreeRDP's.
        let pipeline = self.gpu.as_ref().is_some_and(|g| g.pipeline_active());
        let decode = match media::active_backend() {
            Some(b) if pipeline && media::video::stayed() => format!("H.264 {}, kept on the GPU without a copy", b.name()),
            Some(b) if pipeline => format!("H.264 {}, YUV to RGB on the GPU", b.name()),
            _ if pipeline => "GPU graphics pipeline (no H.264 yet)".into(),
            _ => "FreeRDP on the CPU (GDI)".into(),
        };
        let per_update = if r.bytes_per_command > 0.0 { format!(", {} per update", size(r.bytes_per_command)) } else { String::new() };
        let rtt = if net.rtt_ms > 0 { format!("{} ms", net.rtt_ms) } else { "not measured".into() };
        let bw = link(net.bandwidth_kbps);
        Some(vec![
            format!("Renderer   {renderer}"),
            format!("Codec      {codec}"),
            format!("Decode     {decode}"),
            format!(
                "Frames     {} waiting to be drawn, {} drawn awaiting the screen (acknowledged when shown)",
                self.shared.gfx_queued.load(std::sync::atomic::Ordering::Relaxed),
                self.pending_acks.len()
            ),
            format!("Updates    {:.1}/s from the server, {:.1}/s presented", r.updates, r.presented),
            format!("Bitrate    graphics {}{per_update}; {} received on TCP", bitrate(r.gfx_bits), bitrate(r.bits)),
            format!("Transport  {}", net.transport),
            format!("Network    round trip {rtt}{bw}"),
            format!("Audio      {}", audio_line(&self.shared.audio)),
            format!("Desktop    {dw}×{dh}"),
            window,
            format!("Averaged over {:.0} s · Ctrl+Alt+Shift+F12 hides this", r.span.max(1.0).min(WINDOW.as_secs_f64())),
        ])
    }

    /// Redraw the overlay with fresh figures. The buffer is drawn at the window's scale
    /// rounded up to a whole number (the compositor scales it down if fractional).
    fn draw_overlay(&mut self) {
        let Some(lines) = self.overlay_lines() else { return };
        self.log_stats(&lines);
        // For the app: at its scale, shown 1:1 (at most 3, and less if the image wouldn't
        // go in one message).
        if self.overlay.as_ref().is_some_and(|o| o.surface.is_none()) {
            let s = self.host_shown().map_or(1.0, |(_, s, _)| s.clamp(1.0, 3.0));
            if let Some((img, s)) = super::host::drawn_to_fit(s, 0.5, |s| ui::text_panel(&lines, s), |i| (i.width, i.height)) {
                self.host_overlay(Some(&img), (f64::from(MARGIN) * s).round() as u32);
            }
            return;
        }
        // The scale the panel is drawn at (it draws at 4 at most): the buffer must say the same.
        let bscale = self.win.as_ref().map_or(1.0, |w| ui::buffer_scale(w.scale));
        let Some(img) = ui::text_panel(&lines, bscale) else { return };
        let Self { pool, overlay, .. } = self;
        let Some(o) = overlay.as_mut() else { return };
        let Some(surface) = o.surface.as_ref() else { return };
        let (w, h) = (img.width as i32, img.height as i32);
        let Ok((buffer, canvas)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return };
        canvas[..img.pixels.len()].copy_from_slice(&img.pixels);
        surface.set_buffer_scale(bscale as i32);
        if buffer.attach_to(surface).is_err() {
            return;
        }
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        o.buffer = Some(buffer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sample `secs` after `t0` with every counter at `n`.
    fn at(t0: Instant, secs: u64, n: u64) -> Sample {
        Sample {
            at: t0 + Duration::from_secs(secs),
            updates: n,
            presented: n,
            bytes_in: n * 1000,
            gfx_commands: n,
            gfx_bytes: n * 500,
        }
    }

    #[test]
    fn rates_average_over_the_window() {
        let t0 = Instant::now();
        let mut s = Samples::default();
        assert_eq!(s.rates(), Rates::default());
        s.push(at(t0, 0, 0));
        assert_eq!(s.rates(), Rates::default());
        // 30 per second for 10 s, then a burst: the 5 s window still averages it out.
        for i in 1..=10 {
            s.push(at(t0, i, i * 30));
        }
        let r = s.rates();
        assert!((r.span - 5.0).abs() < 1e-9, "span {}", r.span);
        assert!((r.updates - 30.0).abs() < 1e-9);
        assert!((r.bits - 30.0 * 1000.0 * 8.0).abs() < 1e-6);
        assert!((r.gfx_bits - 30.0 * 500.0 * 8.0).abs() < 1e-6);
        assert!((r.bytes_per_command - 500.0).abs() < 1e-9);
        s.push(at(t0, 11, 300 + 100));
        assert!((s.rates().updates - (400.0 - 180.0) / 5.0).abs() < 1e-9);
    }

    #[test]
    fn link_speeds() {
        assert_eq!(link(0), "");
        assert_eq!(link(95_000), ", link 95.0 Mbit/s");
        assert_eq!(link(MAX_LINK_KBPS), ", link 100000.0 Mbit/s");
        // Seen live: the measurement fit in one millisecond.
        assert_eq!(link(2_100_654_100), ", link too fast to measure");
    }

    #[test]
    fn units() {
        assert_eq!(bitrate(12_340_000.0), "12.3 Mbit/s");
        assert_eq!(bitrate(850_000.0), "850 kbit/s");
        assert_eq!(size(14_540.0), "14.2 KB");
        assert_eq!(size(830.0), "830 B");
    }
}

/// `--debug=stats`: how often [`App::log_perf`] writes.
const PERF_EVERY: Duration = Duration::from_secs(5);

/// The counters at the last `perf:` line.
#[derive(Default)]
pub(super) struct PerfMark {
    at: Option<Instant>,
    updates: u64,
    presented: u64,
    host: super::host::HostPerf,
}

impl App {
    /// With `--debug=stats`, write a `perf:` line every [`PERF_EVERY`] from now on,
    /// whether or not the overlay is open and whether the desktop is shown in our
    /// window or in a tab: updates from the server, pictures shown, and for a tab what
    /// drawing into its buffers costs. Used to compare the two (scripts/compare-tab.sh).
    pub(super) fn start_perf_log(&mut self) {
        if !crate::flags::debug("stats") || self.perf.at.is_some() {
            return;
        }
        self.perf.at = Some(Instant::now());
        let _ = self.loop_handle.insert_source(Timer::from_duration(PERF_EVERY), |_, _, app: &mut App| {
            app.log_perf();
            TimeoutAction::ToDuration(PERF_EVERY)
        });
    }

    fn log_perf(&mut self) {
        let now = Instant::now();
        let secs = self.perf.at.map_or(1.0, |t| now.duration_since(t).as_secs_f64()).max(0.001);
        let updates = self.shared.frames.load(Ordering::Relaxed);
        let presented = self.win.as_ref().map_or(0, |w| w.presented);
        let host = self.hosted.as_ref().map(|h| h.perf).unwrap_or_default();
        let rate = |a: u64, b: u64| a.saturating_sub(b) as f64 / secs;
        let (dw, dh) = {
            let d = self.shared.desktop();
            (d.width, d.height)
        };
        let mut line = format!(
            "{:9.3} perf: desktop {dw}x{dh}, server {:.1}/s, window {:.1}/s, waiting {}, unacknowledged {}",
            crate::flags::elapsed(),
            rate(updates, self.perf.updates),
            rate(presented, self.perf.presented),
            self.shared.gfx_queued.load(Ordering::Relaxed),
            self.pending_acks.len()
        );
        let t = &self.shared.times;
        line += &format!(
            ", input waits {}, classic paints: decode {}, lock wait {}, copy {}, to draw {}, upload {}, swap {}",
            self.session.as_ref().map_or_else(|| "-".into(), |s| s.input_wait()),
            t.decode.take(),
            t.lock_wait.take(),
            t.copy.take(),
            t.to_draw.take(),
            t.upload.take(),
            t.swap.take()
        );
        if self.hosted.is_some() {
            let sent = host.sent.saturating_sub(self.perf.host.sent);
            let ns = host.draw_ns.saturating_sub(self.perf.host.draw_ns);
            let avg = if sent > 0 { ns as f64 / sent as f64 / 1e6 } else { 0.0 };
            let ready = host.ready_ns.saturating_sub(self.perf.host.ready_ns);
            let ready_avg = if sent > 0 { ready as f64 / sent as f64 / 1e6 } else { 0.0 };
            line += &format!(
                ", tab {:.1}/s, drawing for it {avg:.2} ms avg {:.2} ms max, ready after {ready_avg:.2} ms avg {:.2} ms max, {} waits for a free buffer",
                sent as f64 / secs,
                host.draw_max_ns as f64 / 1e6,
                host.ready_max_ns as f64 / 1e6,
                host.no_buffer.saturating_sub(self.perf.host.no_buffer)
            );
            if let Some(h) = self.hosted.as_mut() {
                h.perf.draw_max_ns = 0;
                h.perf.ready_max_ns = 0;
            }
        }
        eprintln!("{line}");
        self.perf = PerfMark { at: Some(now), updates, presented, host: super::host::HostPerf { draw_max_ns: 0, ..host } };
    }
}
