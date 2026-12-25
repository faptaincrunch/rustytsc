//! Connection statistics for the statistics overlay: bytes received, graphics commands
//! by codec, and the server's network measurements.
//!
//! Counters are atomics written from FreeRDP's threads (the session thread samples the
//! transport and autodetect figures; the dynamic-channel thread counts graphics
//! commands) and read from any thread through [`SessionHandle::stats`]. They only ever
//! grow, so readers compute rates over whatever window they like.
//!
//! [`SessionHandle::stats`]: crate::SessionHandle::stats

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;

use crate::sys;

pub use remote::Timing;

/// "No codec seen yet" in [`Counters::last_codec`].
const NO_CODEC: u32 = u32::MAX;

/// TUNNELTYPE_UDPFECR ([MS-RDPEDYC] 2.2.5.1.1), the reliable UDP tunnel. An anonymous C
/// enum, which bindgen tucks away under a generated name.
#[cfg(freerdp_3_33)]
const TUNNELTYPE_UDPFECR: u32 = 0x1;

/// A copy of the counters at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    /// Bytes received on the connection so far (all channels, after TLS).
    pub bytes_in: u64,
    /// Graphics pipeline (RDPGFX) surface commands decoded so far.
    pub gfx_commands: u64,
    /// Encoded bytes in those commands.
    pub gfx_bytes: u64,
    /// RDPGFX codec id of the latest command, if any (see [`codec_name`]).
    pub codec: Option<u32>,
    /// Average round-trip time the server measured, in ms (0 if not reported).
    pub rtt_ms: u32,
    /// Bandwidth the server measured, in kbit/s (0 if not reported).
    pub bandwidth_kbps: u32,
    /// What carries the dynamic channels (graphics, input extensions, audio).
    pub transport: Transport,
}

impl Stats {
    /// These counters as the session's statistics overlay shows them whatever the
    /// protocol, with the codec and the transport in RDP's words.
    pub fn shared(&self) -> remote::Stats {
        remote::Stats {
            bytes_in: self.bytes_in,
            gfx_commands: self.gfx_commands,
            gfx_bytes: self.gfx_bytes,
            codec: match self.codec {
                Some(c) => codec_line(c),
                None if self.gfx_commands == 0 => "legacy bitmaps (no graphics pipeline)",
                None => "unknown",
            },
            rtt_ms: self.rtt_ms,
            bandwidth_kbps: self.bandwidth_kbps,
            transport: self.transport.describe(),
        }
    }
}

/// The connection's transport. The main connection is always TCP; the server may ask for
/// a reliable UDP tunnel, and the dynamic channels move to it once it is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    /// TCP only: no tunnel was asked for, it was declined, or it failed to come up.
    #[default]
    Tcp,
    /// The reliable UDP tunnel is being set up; channels are still on TCP.
    UdpPending,
    /// The dynamic channels run over the reliable UDP tunnel.
    Udp,
    /// As [`Transport::Udp`], and the keyboard and mouse are on a dynamic channel too
    /// (MS-RDPECI, [`crate::Settings::udp_input`]).
    UdpInput,
}

impl Transport {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::UdpPending,
            2 => Self::Udp,
            3 => Self::UdpInput,
            _ => Self::Tcp,
        }
    }

    /// Short description for the statistics overlay.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::UdpPending => "TCP, reliable UDP being set up",
            Self::Udp => "TCP + reliable UDP (dynamic channels on UDP)",
            Self::UdpInput => "TCP + reliable UDP (dynamic channels, keyboard and mouse on UDP)",
        }
    }
}

/// Name of an RDPGFX codec id, as the spec names them.
pub fn codec_name(id: u32) -> &'static str {
    use sys::RDPGFX_CODECID as C;
    match id {
        C::RDPGFX_CODECID_UNCOMPRESSED => "Uncompressed",
        C::RDPGFX_CODECID_CAVIDEO => "RemoteFX",
        C::RDPGFX_CODECID_CLEARCODEC => "ClearCodec",
        C::RDPGFX_CODECID_CAPROGRESSIVE => "Progressive",
        C::RDPGFX_CODECID_CAPROGRESSIVE_V2 => "Progressive v2",
        C::RDPGFX_CODECID_PLANAR => "Planar",
        C::RDPGFX_CODECID_AVC420 => "H.264 AVC420",
        C::RDPGFX_CODECID_AVC444 => "H.264 AVC444",
        C::RDPGFX_CODECID_AVC444v2 => "H.264 AVC444v2",
        C::RDPGFX_CODECID_ALPHA => "Alpha",
        _ => "other",
    }
}

/// The overlay's codec line for an RDPGFX codec id: [`codec_name`], and that it came
/// through the graphics pipeline.
fn codec_line(id: u32) -> &'static str {
    use sys::RDPGFX_CODECID as C;
    match id {
        C::RDPGFX_CODECID_UNCOMPRESSED => "Uncompressed (graphics pipeline)",
        C::RDPGFX_CODECID_CAVIDEO => "RemoteFX (graphics pipeline)",
        C::RDPGFX_CODECID_CLEARCODEC => "ClearCodec (graphics pipeline)",
        C::RDPGFX_CODECID_CAPROGRESSIVE => "Progressive (graphics pipeline)",
        C::RDPGFX_CODECID_CAPROGRESSIVE_V2 => "Progressive v2 (graphics pipeline)",
        C::RDPGFX_CODECID_PLANAR => "Planar (graphics pipeline)",
        C::RDPGFX_CODECID_AVC420 => "H.264 AVC420 (graphics pipeline)",
        C::RDPGFX_CODECID_AVC444 => "H.264 AVC444 (graphics pipeline)",
        C::RDPGFX_CODECID_AVC444v2 => "H.264 AVC444v2 (graphics pipeline)",
        C::RDPGFX_CODECID_ALPHA => "Alpha (graphics pipeline)",
        _ => "other (graphics pipeline)",
    }
}

/// The live counters, shared by the session's callbacks and its handle.
pub(crate) struct Counters {
    bytes_in: AtomicU64,
    gfx_commands: AtomicU64,
    gfx_bytes: AtomicU64,
    last_codec: AtomicU32,
    rtt_ms: AtomicU32,
    bandwidth_kbps: AtomicU32,
    /// [`Transport`] as a u8 (session thread writes, anyone reads).
    transport: AtomicU8,
    /// GDI's own SurfaceCommand, which [`surface_command`] calls after counting.
    gdi_surface_command: Mutex<sys::pcRdpgfxSurfaceCommand>,
}

impl Counters {
    /// All zero, no codec seen.
    pub(crate) fn new() -> Self {
        Self {
            bytes_in: AtomicU64::new(0),
            gfx_commands: AtomicU64::new(0),
            gfx_bytes: AtomicU64::new(0),
            last_codec: AtomicU32::new(NO_CODEC),
            rtt_ms: AtomicU32::new(0),
            bandwidth_kbps: AtomicU32::new(0),
            transport: AtomicU8::new(0),
            gdi_surface_command: Mutex::new(None),
        }
    }

    /// Current values.
    pub(crate) fn snapshot(&self) -> Stats {
        let codec = self.last_codec.load(Relaxed);
        Stats {
            bytes_in: self.bytes_in.load(Relaxed),
            gfx_commands: self.gfx_commands.load(Relaxed),
            gfx_bytes: self.gfx_bytes.load(Relaxed),
            codec: (codec != NO_CODEC).then_some(codec),
            rtt_ms: self.rtt_ms.load(Relaxed),
            bandwidth_kbps: self.bandwidth_kbps.load(Relaxed),
            transport: Transport::from_u8(self.transport.load(Relaxed)),
        }
    }

    /// Copy the transport byte count and the server's network measurements. Session
    /// thread only: FreeRDP updates these fields there without locking.
    ///
    /// # Safety
    /// `ctx` must be the live context of this session, on its session thread.
    pub(crate) unsafe fn sample(&self, ctx: *mut sys::rdpContext) {
        let (mut inb, mut outb, mut inp, mut outp) = (0u64, 0u64, 0u64, 0u64);
        if !(*ctx).rdp.is_null() && sys::freerdp_get_stats((*ctx).rdp, &mut inb, &mut outb, &mut inp, &mut outp) != 0 {
            self.bytes_in.store(inb, Relaxed);
        }
        let ad = (*ctx).autodetect;
        if !ad.is_null() {
            self.rtt_ms.store((*ad).netCharAverageRTT, Relaxed);
            self.bandwidth_kbps.store((*ad).netCharBandwidth, Relaxed);
        }
        // FreeRDP before 3.33 has no UDP client: always TCP.
        #[cfg(freerdp_3_33)]
        let now = {
            use sys::FreeRDP_MultitransportTunnelState as T;
            match sys::freerdp_multitransport_get_tunnel_state(ctx, TUNNELTYPE_UDPFECR) {
                T::FREERDP_MULTITRANSPORT_TUNNEL_PENDING => Transport::UdpPending,
                #[cfg(freerdp_3_35)]
                T::FREERDP_MULTITRANSPORT_TUNNEL_READY if input_on_udp(ctx) => Transport::UdpInput,
                T::FREERDP_MULTITRANSPORT_TUNNEL_READY => Transport::Udp,
                _ => Transport::Tcp,
            }
        };
        #[cfg(not(freerdp_3_33))]
        let now = Transport::Tcp;
        let before = Transport::from_u8(self.transport.swap(now as u8, Relaxed));
        // The live tests look for these lines.
        match (before, now) {
            (Transport::Udp | Transport::UdpInput, Transport::Udp) | (Transport::UdpInput, Transport::UdpInput) => {}
            (_, Transport::UdpInput) => eprintln!("transport: keyboard and mouse on UDP"),
            (_, Transport::Udp) => eprintln!("transport: reliable UDP tunnel ready, dynamic channels on UDP"),
            (Transport::UdpPending, Transport::Tcp) => eprintln!("transport: reliable UDP tunnel failed, staying on TCP"),
            _ => {}
        }
    }
}

/// Whether the keyboard and mouse go over the UDP tunnel, once that is ready: they are on
/// their dynamic channel, and the server agreed to Soft-Sync (FreeRDP keeps only the flags
/// both sides have), which moves the channels there.
///
/// # Safety
/// `ctx` must be the live context of this session, on its session thread.
#[cfg(freerdp_3_35)]
unsafe fn input_on_udp(ctx: *mut sys::rdpContext) -> bool {
    let flags = sys::freerdp_settings_get_uint32((*ctx).settings, sys::FreeRDP_Settings_Keys_UInt32::FreeRDP_MultitransportFlags);
    flags & sys::SOFTSYNC_TCP_TO_UDP != 0 && sys::freerdp_input_has_channel(ctx) != 0
}

/// After GDI took over the graphics channel: put [`surface_command`] in front of its
/// SurfaceCommand. Called again if the channel reconnects (GDI's is set anew each time).
///
/// # Safety
/// `gfx` must be the connected RdpgfxClientContext of the session behind `counters`,
/// already initialized by `gdi_graphics_pipeline_init` (which sets `custom` to the GDI).
pub(crate) unsafe fn hook_gfx(counters: &Counters, gfx: *mut sys::RdpgfxClientContext) {
    let current = (*gfx).SurfaceCommand;
    if current.map(|f| f as *const ()) == Some(surface_command as *const ()) {
        return;
    }
    *counters.gdi_surface_command.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = current;
    (*gfx).SurfaceCommand = Some(surface_command);
}

/// Count one graphics command (codec and size), then let GDI decode it. Runs on the
/// dynamic-channel thread; never fails on its own.
unsafe extern "C" fn surface_command(gfx: *mut sys::RdpgfxClientContext, cmd: *const sys::RDPGFX_SURFACE_COMMAND) -> u32 {
    let next = crate::session::guard(None, || {
        let gdi = (*gfx).custom as *mut sys::rdpGdi;
        if gdi.is_null() || (*gdi).context.is_null() {
            return None;
        }
        let c = &crate::session::state((*gdi).context).stats;
        if !cmd.is_null() {
            c.gfx_commands.fetch_add(1, Relaxed);
            c.gfx_bytes.fetch_add(u64::from((*cmd).length), Relaxed);
            c.last_codec.store((*cmd).codecId, Relaxed);
            crate::compare::command(&*cmd);
        }
        *c.gdi_surface_command.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    match next {
        Some(f) => f(gfx, cmd),
        // CHANNEL_RC_OK: nothing to hand on to (shouldn't happen once hooked).
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_names() {
        assert_eq!(codec_name(sys::RDPGFX_CODECID::RDPGFX_CODECID_AVC444v2), "H.264 AVC444v2");
        assert_eq!(codec_name(sys::RDPGFX_CODECID::RDPGFX_CODECID_PLANAR), "Planar");
        assert_eq!(codec_name(0x7777), "other");
    }

    #[test]
    fn the_overlays_lines_are_rdps_words() {
        use sys::RDPGFX_CODECID as C;
        // Every codec's line is its name, and that it came through the graphics pipeline.
        for id in [
            C::RDPGFX_CODECID_UNCOMPRESSED,
            C::RDPGFX_CODECID_CAVIDEO,
            C::RDPGFX_CODECID_CLEARCODEC,
            C::RDPGFX_CODECID_CAPROGRESSIVE,
            C::RDPGFX_CODECID_CAPROGRESSIVE_V2,
            C::RDPGFX_CODECID_PLANAR,
            C::RDPGFX_CODECID_AVC420,
            C::RDPGFX_CODECID_AVC444,
            C::RDPGFX_CODECID_AVC444v2,
            C::RDPGFX_CODECID_ALPHA,
            0x7777,
        ] {
            assert_eq!(codec_line(id), format!("{} (graphics pipeline)", codec_name(id)));
        }
        let none = Stats::default().shared();
        assert_eq!((none.codec, none.transport), ("legacy bitmaps (no graphics pipeline)", "TCP"));
        // Commands were counted, but the codec wasn't seen.
        assert_eq!(Stats { gfx_commands: 3, ..Default::default() }.shared().codec, "unknown");
        let s = Stats { bytes_in: 9, gfx_commands: 3, gfx_bytes: 7, codec: Some(C::RDPGFX_CODECID_AVC444v2), rtt_ms: 12, bandwidth_kbps: 5000, transport: Transport::Udp };
        let shared = s.shared();
        assert_eq!(shared.codec, "H.264 AVC444v2 (graphics pipeline)");
        assert_eq!(shared.transport, Transport::Udp.describe());
        assert_eq!((shared.bytes_in, shared.gfx_commands, shared.gfx_bytes, shared.rtt_ms, shared.bandwidth_kbps), (9, 3, 7, 12, 5000));
    }

    #[test]
    fn snapshot_starts_empty() {
        let s = Counters::new().snapshot();
        assert_eq!(s, Stats::default());
        assert_eq!(s.codec, None);
    }
}
