//! Every connection setting rustytsc knows, in one table: the `.rdp` key, mstsc's
//! default, where the editor shows it, its command-line switch, who applies it, and what
//! an untrusted file may do with it.
//!
//! The dialog, the connection editor, the session's command line and the docs are built
//! from this table (docs/PLAN.md, "The app", 2.1). Three kinds of setting are in it:
//!
//! - the `.rdp` keys mstsc and FreeRDP know;
//! - the session's own options, as `rustytsc ...` keys, which mstsc ignores and
//!   [`crate::RdpFile`] keeps;
//! - FreeRDP settings that have no `.rdp` key, also as `rustytsc ...` keys, applied by
//!   name ([`Applies::FreeRdp`]).
//!
//! Raw FreeRDP command-line lines (`/proxy:...`) stay forbidden: every setting here is
//! typed, so the trust rules apply to it.

use crate::trust::Redirection;
use crate::ValueType::{self, Int, Str};

/// A protocol rustytsc connects with: one for each module built in.
///
/// The interface never asks which one a connection uses: it asks whether a setting
/// applies ([`Setting::applies_to`]) and what the connection can do (its
/// capabilities). Only module glue names a variant, and a test keeps it so
/// (`interface_code_names_no_protocol`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// The Remote Desktop Protocol.
    Rdp,
    /// RFB, the protocol of VNC.
    Vnc,
}

/// The key that names a connection's protocol ([`Protocol::name`]). A file without it
/// is RDP's, as every `.rdp` file is, unless its address begins with another protocol's
/// name (`vnc://`).
pub const PROTOCOL_KEY: &str = "rustytsc protocol";

/// The extension of rustytsc's own connection files: the `.rdp` syntax, for a connection
/// mstsc couldn't use (another protocol's).
pub const EXTENSION: &str = "rustytsc";

/// The protocol of a connection that names none: every `.rdp` file's.
impl std::default::Default for Protocol {
    fn default() -> Self {
        Protocol::Rdp
    }
}

impl Protocol {
    /// Those built in.
    pub const ALL: &'static [Protocol] = &[Protocol::Rdp, Protocol::Vnc];

    /// Its name in a file (`rustytsc protocol:s:vnc`) and before `://` in an address.
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Rdp => "rdp",
            Protocol::Vnc => "vnc",
        }
    }

    /// Its name for people.
    pub fn label(self) -> &'static str {
        match self {
            Protocol::Rdp => "RDP",
            Protocol::Vnc => "VNC",
        }
    }

    /// The protocol `name` is the name of, whatever its case.
    pub fn from_name(name: &str) -> Option<Protocol> {
        Self::ALL.iter().copied().find(|p| p.name().eq_ignore_ascii_case(name.trim()))
    }

    /// The port its servers listen on when none is given.
    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Rdp => crate::config::DEFAULT_PORT,
            Protocol::Vnc => 5900,
        }
    }

    /// The protocol `address` begins with (`vnc://host`), and the address after it.
    /// RDP's addresses have none: mstsc's are a name and a port, and `rdp://` is
    /// another thing altogether (a list of settings).
    pub fn of_address(address: &str) -> (Option<Protocol>, &str) {
        let address = address.trim();
        for p in Self::ALL.iter().copied().filter(|p| *p != Protocol::Rdp) {
            let n = p.name().len();
            if address.len() >= n + 3 && address.is_char_boundary(n) && address[..n].eq_ignore_ascii_case(p.name()) && address[n..].starts_with("://") {
                return (Some(p), &address[n + 3..]);
            }
        }
        (None, address)
    }

    /// The protocol of `f`'s connection: what its [`PROTOCOL_KEY`] names, else what its
    /// address begins with, else RDP. A key that names none of ours is RDP here too, for
    /// showing the file; nothing connects with one ([`Protocol::unknown`]).
    pub fn of_file(f: &crate::RdpFile) -> Protocol {
        f.get_str(PROTOCOL_KEY)
            .filter(|n| !n.trim().is_empty())
            .map(|n| Self::from_name(n).unwrap_or(Protocol::Rdp))
            .or_else(|| Self::of_address(f.get_str("full address").unwrap_or_default()).0)
            .unwrap_or(Protocol::Rdp)
    }

    /// The name in `f`'s [`PROTOCOL_KEY`] when it is none of ours (a file from a
    /// rustytsc with more protocols): such a file must not connect as RDP.
    pub fn unknown(f: &crate::RdpFile) -> Option<&str> {
        f.get_str(PROTOCOL_KEY).map(str::trim).filter(|n| !n.is_empty() && Self::from_name(n).is_none())
    }

    /// Where `f` connects with this protocol; `None` when it names no computer, or
    /// names one in a way that can't be read.
    ///
    /// VNC's address is RFC 7869's without its user name and parameters, which aren't
    /// read: `host`, `host:port` or `[v6]:port`, with or without `vnc://` before it. The
    /// number after the colon is a port, not a display number as some viewers take it.
    /// `server port` replaces it, as for RDP.
    pub fn target(self, f: &crate::RdpFile) -> Option<crate::Address> {
        match self {
            // An address that begins with another protocol's name isn't RDP's.
            Protocol::Rdp => {
                let used = f.get_str("alternate full address").filter(|a| !a.is_empty()).or_else(|| f.get_str("full address"));
                f.config().target.filter(|_| Self::of_address(used.unwrap_or_default()).0.is_none())
            }
            _ => {
                let (named, rest) = Self::of_address(f.get_str("full address")?);
                if named.is_some_and(|p| p != self) {
                    return None;
                }
                let rest = rest.strip_suffix('/').unwrap_or(rest);
                if rest.contains(['/', '?', '#', '@']) || rest.chars().any(char::is_whitespace) {
                    return None;
                }
                let a = crate::Address::parse(rest, self.default_port()).filter(|a| !a.host.is_empty())?;
                match f.get_int("server port") {
                    Some(p) => Some(crate::Address { port: u16::try_from(p).ok().filter(|p| *p != 0)?, ..a }),
                    None => Some(a),
                }
            }
        }
    }

    /// Make `f` a connection of this protocol: the key that names it (none for RDP: a
    /// file mstsc reads says nothing of ours), and an address that began with another
    /// protocol's name without that name. Every other setting stays: what the protocol
    /// doesn't read does nothing, and comes back with the protocol.
    pub fn set_in(self, f: &mut crate::RdpFile) {
        if let Some(address) = f.get_str("full address").map(str::to_string) {
            let (named, rest) = Self::of_address(&address);
            if named.is_some_and(|p| p != self) {
                f.set_str("full address", rest);
            }
        }
        match self {
            Protocol::Rdp => {
                f.remove(PROTOCOL_KEY);
            }
            other => f.set_str(PROTOCOL_KEY, other.name()),
        }
    }

    /// `address` as this protocol's files and the dialog write it: RDP's as mstsc does,
    /// another's with its name before it, the port left out when it is the usual one.
    pub fn address(self, address: &crate::Address) -> String {
        if self == Protocol::Rdp {
            return address.to_string();
        }
        let host = if address.host.contains(':') { format!("[{}]", address.host) } else { address.host.clone() };
        match address.port == self.default_port() {
            true => format!("{}://{host}", self.name()),
            false => format!("{}://{host}:{}", self.name(), address.port),
        }
    }

    /// Where `address` is, for people (a window's title, a list): the computer, and the
    /// port when it isn't this protocol's usual one. No protocol's name: what shows it
    /// says which beside it.
    pub fn place(self, address: &crate::Address) -> String {
        match (address.port == self.default_port(), address.host.contains(':')) {
            (true, _) => address.host.clone(),
            (false, true) => format!("[{}]:{}", address.host, address.port),
            (false, false) => format!("{}:{}", address.host, address.port),
        }
    }

    /// `typed`, an address as the Computer field holds it, in a form that says its
    /// protocol by itself (the list of recent computers keeps these): as it is for RDP,
    /// whose addresses name none, and with this protocol's name before it otherwise.
    pub fn named(self, typed: &str) -> String {
        let typed = typed.trim();
        match (self, Self::of_address(typed).0) {
            (Protocol::Rdp, _) | (_, Some(_)) => typed.to_string(),
            (other, None) => format!("{}://{typed}", other.name()),
        }
    }

    /// The extension of a file that holds a connection of this protocol: `rdp`, which
    /// mstsc opens, for RDP alone, so mstsc never gets a file it can't use.
    pub fn extension(self) -> &'static str {
        match self {
            Protocol::Rdp => "rdp",
            Protocol::Vnc => EXTENSION,
        }
    }

    /// Whether a file named `path` may hold a connection of this protocol: any name for
    /// RDP, any but `.rdp` for the others.
    pub fn fits(self, path: &std::path::Path) -> bool {
        self == Protocol::Rdp || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rdp"))
    }
}

/// The editor's pages, in order. The first five are mstsc's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    General,
    Display,
    LocalResources,
    Experience,
    Advanced,
    Gateway,
    RemoteApp,
    Security,
    Network,
    Codecs,
    Diagnostics,
}

impl Page {
    pub const ALL: [Page; 11] = [
        Page::General,
        Page::Display,
        Page::LocalResources,
        Page::Experience,
        Page::Advanced,
        Page::Gateway,
        Page::RemoteApp,
        Page::Security,
        Page::Network,
        Page::Codecs,
        Page::Diagnostics,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Display => "Display",
            Page::LocalResources => "Local Resources",
            Page::Experience => "Experience",
            Page::Advanced => "Advanced",
            Page::Gateway => "RD Gateway",
            Page::RemoteApp => "RemoteApp",
            Page::Security => "Security",
            Page::Network => "Network",
            Page::Codecs => "Graphics",
            Page::Diagnostics => "Diagnostics",
        }
    }

    /// A stable name, for tests, logs and the docs.
    pub fn id(self) -> &'static str {
        match self {
            Page::General => "general",
            Page::Display => "display",
            Page::LocalResources => "resources",
            Page::Experience => "experience",
            Page::Advanced => "advanced",
            Page::Gateway => "gateway",
            Page::RemoteApp => "remoteapp",
            Page::Security => "security",
            Page::Network => "network",
            Page::Codecs => "graphics",
            Page::Diagnostics => "diagnostics",
        }
    }

    /// A symbolic icon name for the page.
    pub fn icon(self) -> &'static str {
        match self {
            Page::General => "computer-symbolic",
            Page::Display => "video-display-symbolic",
            Page::LocalResources => "audio-speakers-symbolic",
            Page::Experience => "preferences-desktop-appearance-symbolic",
            Page::Advanced => "preferences-system-symbolic",
            Page::Gateway => "network-server-symbolic",
            Page::RemoteApp => "view-app-grid-symbolic",
            Page::Security => "channel-secure-symbolic",
            Page::Network => "network-wired-symbolic",
            Page::Codecs => "applications-graphics-symbolic",
            Page::Diagnostics => "utilities-terminal-symbolic",
        }
    }
}

/// Devices a list setting names (and the picker that fills it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Drives,
    Usb,
    Cameras,
    PlugAndPlay,
}

/// How the editor shows a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Widget {
    /// An `i` key that is 0 or 1.
    Switch,
    /// An `i` key that says the opposite of its label (`disable wallpaper` shown as
    /// "Desktop background").
    ShownSwitch,
    /// An `i` key with named values.
    Choice(&'static [(i64, &'static str)]),
    /// An `s` key with named values (the first is the empty or default one).
    Words(&'static [(&'static str, &'static str)]),
    /// An `i` key in a range.
    Number { min: i64, max: i64, unit: &'static str },
    /// An `s` key.
    Text,
    /// An `s` key holding a local path.
    Path,
    /// An `s` list of devices, `;`-separated, `*` for all.
    Devices(DeviceKind),
    /// `selectedmonitors`: the local monitors to use.
    Monitors,
    /// `screen mode id` with `desktopwidth` and `desktopheight`, as mstsc's size slider.
    Size,
    /// `connection type`, which also sets the experience switches, as mstsc's speed list.
    Speed,
    /// [`PROTOCOL_KEY`]: the protocols built in, by their labels. Read and written
    /// through [`Protocol::of_file`] and [`Protocol::set_in`], which keep the address in
    /// step.
    Protocol,
    /// Edited through another row (`desktopwidth` through the size).
    Part,
    /// Never shown (a file's signature).
    Hidden,
}

/// A setting's default: what applies when the key is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Default {
    Int(i64),
    Str(&'static str),
}

/// Who acts on a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applies {
    /// FreeRDP reads it from the file.
    File,
    /// rustytsc's own code reads it.
    Rustytsc,
    /// rustytsc sets this FreeRDP setting (its name without `FreeRDP_`) from it: an `i`
    /// value is a number, or 0 and 1 for a boolean; an `s` value is a string.
    FreeRdp(&'static str),
    /// Read and kept, but it does nothing here, for this reason.
    Ignored(&'static str),
}

/// What an untrusted file (one the user didn't write) may do with a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Applied as written: it exposes nothing of this machine.
    Applied,
    /// It hands a local resource to the server: applied only if the user allows that
    /// redirection.
    Redirection(Redirection),
    /// It could weaken security or touch local files: dropped from untrusted files.
    Trusted,
    /// Applied, but [`crate::trust::restrict`] tightens it (the certificate check can't
    /// be turned off).
    Clamped,
}

/// One setting.
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    /// The `.rdp` key, lower case.
    pub key: &'static str,
    pub ty: ValueType,
    pub page: Page,
    /// The titled group on its page.
    pub section: &'static str,
    pub label: &'static str,
    /// One line of help.
    pub help: &'static str,
    pub default: Default,
    pub widget: Widget,
    pub applies: Applies,
    pub trust: Trust,
    /// mstsc's switch for it (`/f`, `/w`), without the value.
    pub switch: Option<&'static str>,
    /// rustytsc's GNU option for it (`--renderer`), without the value.
    pub option: Option<&'static str>,
    /// Whether a group in the connections directory can set it for the connections in
    /// it. The computer itself can't be inherited.
    pub inherit: bool,
    /// Shown only with "Show advanced settings".
    pub advanced: bool,
    /// What it depends on: it has no effect (the dialog greys it out) unless all of
    /// these hold.
    pub needs: &'static [Need],
    /// The protocols it applies to. The dialog hides it for a connection of any other
    /// (hidden, not greyed: greying is for `needs`).
    pub protocols: &'static [Protocol],
}

/// A condition on another setting's value (its default when the file lacks it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The switch is on (non-zero).
    On(&'static str),
    /// The switch is off (zero).
    Off(&'static str),
    /// The value is one of these.
    Is(&'static str, &'static [i64]),
    /// The value is none of these.
    Not(&'static str, &'static [i64]),
    /// Any of these holds.
    Any(&'static [Need]),
}

impl Need {
    /// Whether it holds for `f`.
    pub fn holds(&self, f: &crate::RdpFile) -> bool {
        let value = |key: &str| f.get_int(key).or_else(|| find(key).and_then(|s| if let Default::Int(v) = s.default { Some(v) } else { None })).unwrap_or(0);
        match *self {
            Need::On(k) => value(k) != 0,
            Need::Off(k) => value(k) == 0,
            Need::Is(k, vs) => vs.contains(&value(k)),
            Need::Not(k, vs) => !vs.contains(&value(k)),
            Need::Any(n) => n.iter().any(|n| n.holds(f)),
        }
    }

    /// What it asks for, in words: "Span the monitors is off".
    pub fn describe(&self) -> String {
        let label = |k: &'static str| find(k).map_or(k, |s| s.label);
        let choice = |k: &str, v: i64| match find(k).map(|s| s.widget) {
            Some(Widget::Choice(opts)) => opts.iter().find(|(o, _)| *o == v).map_or_else(|| v.to_string(), |(_, l)| l.to_string()),
            Some(Widget::Speed) if v == 7 => "Detect connection quality automatically".to_string(),
            _ => v.to_string(),
        };
        match *self {
            Need::On(k) => format!("{} is on", label(k)),
            Need::Off(k) => format!("{} is off", label(k)),
            Need::Is(k, vs) => format!("{} is {}", label(k), vs.iter().map(|v| choice(k, *v)).collect::<Vec<_>>().join(" or ")),
            Need::Not(k, vs) => format!("{} isn't {}", label(k), vs.iter().map(|v| choice(k, *v)).collect::<Vec<_>>().join(" or ")),
            Need::Any(n) => n.iter().map(Need::describe).collect::<Vec<_>>().join(", or "),
        }
    }
}

impl Setting {
    /// Whether it has an effect with `f`'s other settings.
    pub fn needs_met(&self, f: &crate::RdpFile) -> bool {
        self.needs.iter().all(|n| n.holds(f))
    }

    /// Whether it applies to a connection of `protocol`.
    pub fn applies_to(&self, protocol: Protocol) -> bool {
        self.protocols.contains(&protocol)
    }
}

/// The prefix of rustytsc's own keys.
pub const PREFIX: &str = "rustytsc ";

const BASE: Setting = Setting {
    key: "",
    ty: Int,
    page: Page::General,
    section: "",
    label: "",
    help: "",
    default: Default::Int(0),
    widget: Widget::Switch,
    applies: Applies::File,
    trust: Trust::Applied,
    switch: None,
    option: None,
    inherit: true,
    advanced: false,
    needs: &[],
    protocols: &[Protocol::Rdp],
};

const S: Setting = Setting { ty: Str, default: Default::Str(""), widget: Widget::Text, ..BASE };

/// A row every protocol has: the session reads it whichever one connects.
const EVERY: &[Protocol] = Protocol::ALL;
/// A row of VNC's own.
const VNC: &[Protocol] = &[Protocol::Vnc];

const ON: Default = Default::Int(1);

/// The largest `i` value a file can hold ([`crate::Entry::int_value`]): larger ones are
/// read as absent, so no widget offers them.
const MAX_INT: i64 = i32::MAX as i64;

const BPP: &[(i64, &str)] = &[(15, "High Color (15 bit)"), (16, "High Color (16 bit)"), (24, "True Color (24 bit)"), (32, "Highest Quality (32 bit)")];
const AUDIO: &[(i64, &str)] = &[(0, "Play on this computer"), (1, "Play on remote computer"), (2, "Do not play")];
const RECORD: &[(i64, &str)] = &[(0, "Do not record"), (1, "Record from this computer")];
const AUDIO_QUALITY: &[(i64, &str)] = &[(0, "Adjust to the connection"), (1, "Medium"), (2, "High")];
const HOOK: &[(i64, &str)] = &[(0, "On this computer"), (1, "On the remote computer"), (2, "Only when using the full screen")];
const AUTH_LEVEL: &[(i64, &str)] = &[(0, "Connect and don't warn me"), (2, "Warn me"), (1, "Do not connect")];
const GW_USAGE: &[(i64, &str)] =
    &[(0, "Don't use an RD Gateway server"), (1, "Always use this RD Gateway server"), (2, "Use it if a direct connection fails"), (3, "Detect the settings automatically"), (4, "Don't use an RD Gateway server (bypass for local addresses)")];
const GW_CREDS: &[(i64, &str)] =
    &[(4, "Allow me to select later"), (0, "Ask for password (NTLM)"), (1, "Smart card"), (2, "Use my local credentials"), (3, "Basic"), (5, "Cookie")];
const GW_PROFILE: &[(i64, &str)] = &[(0, "Use the default settings"), (1, "Use these settings")];
const VIDEO_QUALITY: &[(i64, &str)] = &[(0, "High compression"), (1, "Medium"), (2, "High quality")];
const COMPRESSION: &[(i64, &str)] = &[(0, "Off"), (1, "On")];
// 0 skips the negotiation: FreeRDP starts with the strongest protocol enabled (nego.c);
// Microsoft documents it as starting TLS directly. Not "RDP security only".
const SECURITY_LAYER: &[(i64, &str)] = &[(1, "Negotiate"), (0, "Don't negotiate")];
const PROXY: &[(i64, &str)] = &[(0, "No proxy"), (1, "HTTP"), (2, "SOCKS5")];
const TLS_VERSION: &[(i64, &str)] = &[(0x0301, "TLS 1.0"), (0x0302, "TLS 1.1"), (0x0303, "TLS 1.2"), (0x0304, "TLS 1.3")];
const TLS_MAX: &[(i64, &str)] = &[(0, "The newest both sides have"), (0x0302, "TLS 1.1"), (0x0303, "TLS 1.2"), (0x0304, "TLS 1.3")];
const KEYBOARD_TYPE: &[(i64, &str)] = &[(4, "IBM enhanced (101/102 keys)"), (7, "Japanese"), (8, "Korean")];
const RENDERER: &[(&str, &str)] = &[("gpu", "GPU (EGL/GLES), CPU if that fails"), ("shm", "CPU (shared memory)")];
const DECODER: &[(&str, &str)] = &[("auto", "Automatic: NVDEC, VA-API, then software"), ("cuda", "NVDEC (NVIDIA)"), ("vaapi", "VA-API"), ("software", "Software")];
const AUDIO_BACKEND: &[(&str, &str)] = &[("native", "rustytsc's player"), ("freerdp", "FreeRDP's PulseAudio output")];
// 10 is "no key": a file's `i` value can't be negative, and 0 to 9 are levels.
const VNC_QUALITY: &[(i64, &str)] = &[
    (11, "Automatic"),
    (10, "Exact"),
    (9, "JPEG, quality 9 (the best)"),
    (8, "JPEG, quality 8"),
    (7, "JPEG, quality 7"),
    (6, "JPEG, quality 6"),
    (5, "JPEG, quality 5"),
    (4, "JPEG, quality 4"),
    (3, "JPEG, quality 3"),
    (2, "JPEG, quality 2"),
    (1, "JPEG, quality 1"),
    (0, "JPEG, quality 0 (the smallest)"),
];
const VNC_COMPRESSION: &[(i64, &str)] =
    &[(10, "The server's own"), (0, "0 (none)"), (1, "1 (the fastest)"), (2, "2"), (3, "3"), (4, "4"), (5, "5"), (6, "6"), (7, "7"), (8, "8"), (9, "9 (the smallest)")];
const VNC_ENCODING: &[(&str, &str)] = &[("", "Automatic"), ("tight", "Tight"), ("zrle", "ZRLE"), ("hextile", "Hextile"), ("raw", "Raw"), ("h264", "H.264")];
const VNC_SECURITY: &[(i64, &str)] = &[(0, "Use it when the server has it"), (1, "Require it"), (2, "Require it, with a server that shows who it is")];
const LOG_LEVEL: &[(&str, &str)] = &[("", "FreeRDP's default"), ("trace", "Trace"), ("debug", "Debug"), ("info", "Info"), ("warn", "Warnings"), ("error", "Errors"), ("fatal", "Fatal errors"), ("off", "Off")];

/// Every setting, page by page.
pub const SETTINGS: &[Setting] = &[
    // General.
    Setting { key: PROTOCOL_KEY, page: Page::General, section: "Logon settings", label: "Protocol", help: "How the remote computer is reached", default: Default::Str("rdp"), widget: Widget::Protocol, applies: Applies::Rustytsc, inherit: false, protocols: EVERY, ..S },
    Setting { key: "full address", page: Page::General, section: "Logon settings", label: "Computer", help: "The remote computer's name or address, with :port if it isn't the protocol's usual one", switch: Some("/v"), applies: Applies::Rustytsc, inherit: false, protocols: EVERY, ..S },
    Setting { key: "username", page: Page::General, section: "Logon settings", label: "User name", help: "DOMAIN\\user or user@domain", option: Some("--user"), protocols: EVERY, ..S },
    Setting { key: "domain", page: Page::General, section: "Logon settings", label: "Domain", help: "Used when the user name names none", option: Some("--domain"), advanced: true, ..S },
    Setting { key: "prompt for credentials", page: Page::General, section: "Logon settings", label: "Always ask for credentials", help: "Ask even when credentials are saved", switch: Some("/prompt"), protocols: EVERY, ..BASE },
    Setting { key: "alternate full address", page: Page::General, section: "Connection", label: "Alternate address", help: "Connect here instead; the certificate is checked against this address", applies: Applies::Rustytsc, advanced: true, inherit: false, ..S },
    Setting { key: "server port", page: Page::General, section: "Connection", label: "Port", help: "Old style; replaces a port in the computer's address", default: Default::Int(3389), widget: Widget::Number { min: 1, max: 65535, unit: "" }, applies: Applies::Rustytsc, advanced: true, ..BASE },
    Setting { key: "loadbalanceinfo", page: Page::General, section: "Connection", label: "Load balancing info", help: "The RD Connection Broker's routing token or cookie", advanced: true, ..S },
    Setting { key: "administrative session", page: Page::General, section: "Connection", label: "Connect to the console session", help: "mstsc's /admin", switch: Some("/admin"), advanced: true, ..BASE },
    Setting { key: "connect to console", page: Page::General, section: "Connection", label: "Connect to the console (old key)", help: "Older files' name for the console session", advanced: true, ..BASE },
    Setting { key: "vnc view only", page: Page::General, section: "Connection", label: "View only", help: "Look at the remote desktop without touching it", protocols: VNC, ..BASE },
    Setting { key: "vnc shared", page: Page::General, section: "Connection", label: "Leave other viewers connected", help: "Others may be looking at the same desktop", default: ON, protocols: VNC, ..BASE },
    Setting { key: "alternate shell", page: Page::General, section: "Start a program", label: "Program", help: "Started instead of the desktop", advanced: true, needs: &[Need::Off("remoteapplicationmode")], ..S },
    Setting { key: "shell working directory", page: Page::General, section: "Start a program", label: "Start in", help: "The program's working folder on the remote computer", advanced: true, needs: &[Need::Off("remoteapplicationmode")], ..S },
    Setting { key: "rustytsc title", page: Page::General, section: "Window", label: "Window title", help: "Instead of the computer's name", option: Some("--title"), applies: Applies::Rustytsc, advanced: true, protocols: EVERY, ..S },
    // Display.
    Setting { key: "screen mode id", page: Page::Display, section: "Display configuration", label: "Size", help: "Of the remote desktop", default: Default::Int(2), widget: Widget::Size, switch: Some("/f"), protocols: EVERY, ..BASE },
    Setting { key: "desktopwidth", page: Page::Display, section: "Display configuration", label: "Width", help: "Of the remote desktop, in pixels", default: Default::Int(0), widget: Widget::Part, switch: Some("/w"), protocols: EVERY, ..BASE },
    Setting { key: "desktopheight", page: Page::Display, section: "Display configuration", label: "Height", help: "Of the remote desktop, in pixels", default: Default::Int(0), widget: Widget::Part, switch: Some("/h"), protocols: EVERY, ..BASE },
    Setting { key: "desktop size id", page: Page::Display, section: "Display configuration", label: "Size preset (old key)", help: "Older files' sizes: 0 640×480 to 4 1600×1200", widget: Widget::Number { min: 0, max: 4, unit: "" }, applies: Applies::File, advanced: true, ..BASE },
    Setting { key: "use multimon", page: Page::Display, section: "Display configuration", label: "Use all my monitors for the remote session", help: "One remote monitor for each local one", switch: Some("/multimon"), needs: &[Need::Off("span monitors")], protocols: EVERY, ..BASE },
    Setting { key: "selectedmonitors", page: Page::Display, section: "Display configuration", label: "Monitors to use", help: "Which local monitors, with all monitors on (IDs from /l)", widget: Widget::Monitors, needs: &[Need::Any(&[Need::On("use multimon"), Need::On("span monitors")])], protocols: EVERY, ..S },
    Setting { key: "span monitors", page: Page::Display, section: "Display configuration", label: "Span the monitors", help: "One large remote monitor across the local ones", switch: Some("/span"), advanced: true, protocols: EVERY, ..BASE },
    Setting { key: "vnc heads", page: Page::Display, section: "Display configuration", label: "Ports of the computer's other screens", help: "For a virtual machine that shows each screen on a port of its own", trust: Trust::Trusted, inherit: false, advanced: true, protocols: VNC, ..S },
    Setting { key: "vnc heads tablets", page: Page::Display, section: "Display configuration", label: "A pointer device for each screen", help: "For a virtual machine set up with a tablet for each of its screens", advanced: true, protocols: VNC, ..BASE },
    Setting { key: "dynamic resolution", page: Page::Display, section: "Display configuration", label: "Resize the remote desktop with the window", help: "Otherwise the size stays as it started", default: ON, needs: &[Need::Off("smart sizing")], protocols: EVERY, ..BASE },
    Setting { key: "smart sizing", page: Page::Display, section: "Display configuration", label: "Scale the remote desktop to the window", help: "Instead of scroll bars when the window is smaller", protocols: EVERY, ..BASE },
    Setting { key: "desktopscalefactor", page: Page::Display, section: "Display configuration", label: "Scale", help: "The remote desktop's scale in percent; 0 follows this computer's", default: Default::Int(0), widget: Widget::Number { min: 0, max: 500, unit: "%" }, advanced: true, ..BASE },
    Setting { key: "devicescalefactor", page: Page::Display, section: "Display configuration", label: "Device scale", help: "100, 140 or 180; 0 follows this computer's", default: Default::Int(0), widget: Widget::Number { min: 0, max: 180, unit: "%" }, applies: Applies::Rustytsc, advanced: true, ..BASE },
    Setting { key: "maximizetocurrentdisplays", page: Page::Display, section: "Display configuration", label: "Maximize to the current displays", help: "Maximizing fills only the monitors the window is on", applies: Applies::Ignored("the compositor decides where windows go"), advanced: true, ..BASE },
    Setting { key: "singlemoninwindowedmode", page: Page::Display, section: "Display configuration", label: "One monitor when windowed", help: "With all monitors in full screen, a window shows just one", applies: Applies::Ignored("a window always shows one monitor's worth here"), advanced: true, ..BASE },
    Setting { key: "winposstr", page: Page::Display, section: "Display configuration", label: "Window position", help: "", widget: Widget::Hidden, applies: Applies::Ignored("Wayland compositors place windows"), ..S },
    Setting { key: "session bpp", page: Page::Display, section: "Colours", label: "Colour depth", help: "Fewer colours use less bandwidth; 32-bit is needed for the graphics pipeline", default: Default::Int(32), widget: Widget::Choice(BPP), ..BASE },
    Setting { key: "displayconnectionbar", page: Page::Display, section: "Connection bar", label: "Display the connection bar when I use the full screen", help: "The bar at the top with the computer's name, minimize and close", default: ON, applies: Applies::Rustytsc, needs: &[Need::Any(&[Need::Is("screen mode id", &[2]), Need::On("use multimon"), Need::On("span monitors")])], protocols: EVERY, ..BASE },
    Setting { key: "pinconnectionbar", page: Page::Display, section: "Connection bar", label: "Pin the connection bar", help: "Otherwise it hides until the pointer reaches the top", default: ON, applies: Applies::Rustytsc, needs: &[Need::Any(&[Need::Is("screen mode id", &[2]), Need::On("use multimon"), Need::On("span monitors")]), Need::On("displayconnectionbar")], protocols: EVERY, ..BASE },
    Setting { key: "rustytsc statistics", page: Page::Display, section: "Connection bar", label: "Show statistics on connect", help: "The statistics overlay (Ctrl+Alt+Shift+F12)", option: Some("--stats"), applies: Applies::Rustytsc, advanced: true, protocols: EVERY, ..BASE },
    // Local Resources.
    Setting { key: "audiomode", page: Page::LocalResources, section: "Remote audio", label: "Remote audio playback", help: "Play the remote computer's sound here, on the remote computer, or not at all", widget: Widget::Choice(AUDIO), protocols: EVERY, ..BASE },
    Setting { key: "audiocapturemode", page: Page::LocalResources, section: "Remote audio", label: "Remote audio recording", help: "Send this computer's microphone to the remote computer", widget: Widget::Choice(RECORD), trust: Trust::Redirection(Redirection::Microphone), ..BASE },
    Setting { key: "audioqualitymode", page: Page::LocalResources, section: "Remote audio", label: "Audio quality", help: "Higher quality uses more bandwidth", widget: Widget::Choice(AUDIO_QUALITY), applies: Applies::Rustytsc, advanced: true, needs: &[Need::Is("audiomode", &[0])], ..BASE },
    Setting { key: "audiooutputdevice", page: Page::LocalResources, section: "Remote audio", label: "Playback device", help: "The local device the remote sound plays on", applies: Applies::Ignored("plays on the default output; choose it in the desktop's sound settings"), advanced: true, ..S },
    Setting { key: "audioinputdevice", page: Page::LocalResources, section: "Remote audio", label: "Recording device", help: "The local microphone the remote computer records from", applies: Applies::Ignored("records from the default input; choose it in the desktop's sound settings"), advanced: true, ..S },
    Setting { key: "rustytsc audio latency", page: Page::LocalResources, section: "Remote audio", label: "Audio buffer", help: "The most audio held back to ride out network jitter; less while the network is steady", default: Default::Int(150), widget: Widget::Number { min: 20, max: 1000, unit: "ms" }, option: Some("--audio-latency"), applies: Applies::Rustytsc, advanced: true, needs: &[Need::Is("audiomode", &[0])], protocols: EVERY, ..BASE },
    Setting { key: "rustytsc audio delay", page: Page::LocalResources, section: "Remote audio", label: "Sound delay", help: "Hold the sound back at least this long, so it lines up with video (Windows sends the sound sooner than the pictures)", default: Default::Int(0), widget: Widget::Number { min: 0, max: 1000, unit: "ms" }, option: Some("--audio-delay"), applies: Applies::Rustytsc, advanced: true, needs: &[Need::Is("audiomode", &[0])], protocols: EVERY, ..BASE },
    Setting { key: "rustytsc audio backend", page: Page::LocalResources, section: "Remote audio", label: "Audio output", help: "rustytsc's own player, or FreeRDP's PulseAudio output", default: Default::Str("native"), widget: Widget::Words(AUDIO_BACKEND), option: Some("--audio-backend"), applies: Applies::Rustytsc, advanced: true, needs: &[Need::Is("audiomode", &[0])], ..S },
    Setting { key: "keyboardhook", page: Page::LocalResources, section: "Keyboard", label: "Apply Windows key combinations", help: "Such as Alt+Tab", default: Default::Int(2), widget: Widget::Choice(HOOK), protocols: EVERY, ..BASE },
    Setting { key: "disable ctrl+alt+del", page: Page::LocalResources, section: "Keyboard", label: "No Ctrl+Alt+Del before signing in", help: "Sign in without pressing Ctrl+Alt+Del first", default: ON, applies: Applies::Ignored("FreeRDP always tells the computer that Ctrl+Alt+Del isn't needed"), advanced: true, ..BASE },
    Setting { key: "rustytsc keyboard layout", page: Page::LocalResources, section: "Keyboard", label: "Keyboard layout", help: "A Windows layout ID such as 0x409; 0 keeps the remote user's", default: Default::Int(0), widget: Widget::Number { min: 0, max: MAX_INT, unit: "" }, applies: Applies::FreeRdp("KeyboardLayout"), advanced: true, ..BASE },
    Setting { key: "rustytsc keyboard type", page: Page::LocalResources, section: "Keyboard", label: "Keyboard type", help: "The kind of keyboard the remote computer is told about", default: Default::Int(4), widget: Widget::Choice(KEYBOARD_TYPE), applies: Applies::FreeRdp("KeyboardType"), advanced: true, ..BASE },
    Setting { key: "rustytsc keyboard subtype", page: Page::LocalResources, section: "Keyboard", label: "Keyboard subtype", help: "An OEM keyboard subtype; 0 for most keyboards", default: Default::Int(0), widget: Widget::Number { min: 0, max: 255, unit: "" }, applies: Applies::FreeRdp("KeyboardSubType"), advanced: true, ..BASE },
    Setting { key: "rustytsc keyboard function keys", page: Page::LocalResources, section: "Keyboard", label: "Function keys", help: "How many function keys the keyboard has", default: Default::Int(12), widget: Widget::Number { min: 0, max: 24, unit: "" }, applies: Applies::FreeRdp("KeyboardFunctionKey"), advanced: true, ..BASE },
    Setting { key: "rustytsc unicode input", page: Page::LocalResources, section: "Keyboard", label: "Unicode input", help: "Lets the session send characters no key makes", default: ON, applies: Applies::FreeRdp("UnicodeInput"), advanced: true, ..BASE },
    Setting { key: "redirectprinters", page: Page::LocalResources, section: "Local devices and resources", label: "Printers", help: "Print from the remote computer to printers here", default: ON, trust: Trust::Redirection(Redirection::Printers), ..BASE },
    Setting { key: "disableprinterredirection", page: Page::LocalResources, section: "Local devices and resources", label: "Never redirect printers (old key)", help: "An old key that turns printer sharing off", applies: Applies::Rustytsc, advanced: true, ..BASE },
    Setting { key: "redirectclipboard", page: Page::LocalResources, section: "Local devices and resources", label: "Clipboard", help: "Copy and paste text, pictures and files both ways", default: ON, trust: Trust::Redirection(Redirection::Clipboard), protocols: EVERY, ..BASE },
    Setting { key: "disableclipboardredirection", page: Page::LocalResources, section: "Local devices and resources", label: "Never redirect the clipboard (old key)", help: "An old key that turns clipboard sharing off", applies: Applies::Rustytsc, advanced: true, protocols: EVERY, ..BASE },
    Setting { key: "redirectsmartcards", page: Page::LocalResources, section: "Local devices and resources", label: "Smart cards", help: "Use smart cards in this computer's readers on the remote computer", default: ON, trust: Trust::Redirection(Redirection::SmartCards), ..BASE },
    Setting { key: "redirectwebauthn", page: Page::LocalResources, section: "Local devices and resources", label: "Security keys (WebAuthn)", help: "Use this computer's security keys and passkeys on the remote computer", default: ON, trust: Trust::Redirection(Redirection::WebAuthn), ..BASE },
    Setting { key: "drivestoredirect", page: Page::LocalResources, section: "Local devices and resources", label: "Drives", help: "Folders to share, or all drives", widget: Widget::Devices(DeviceKind::Drives), trust: Trust::Redirection(Redirection::Drives), ..S },
    Setting { key: "redirectdrives", page: Page::LocalResources, section: "Local devices and resources", label: "All drives (old key)", help: "An old key that shares every drive", trust: Trust::Redirection(Redirection::Drives), advanced: true, ..BASE },
    Setting { key: "camerastoredirect", page: Page::LocalResources, section: "Local devices and resources", label: "Cameras", help: "Cameras the remote computer can use", widget: Widget::Devices(DeviceKind::Cameras), applies: Applies::Rustytsc, trust: Trust::Redirection(Redirection::Cameras), ..S },
    Setting { key: "usbdevicestoredirect", page: Page::LocalResources, section: "Local devices and resources", label: "USB devices", help: "USB devices handed over to the remote computer", widget: Widget::Devices(DeviceKind::Usb), applies: Applies::Rustytsc, trust: Trust::Redirection(Redirection::Usb), ..S },
    Setting { key: "devicestoredirect", page: Page::LocalResources, section: "Local devices and resources", label: "Plug and Play devices", help: "Media players and other Plug and Play devices", widget: Widget::Devices(DeviceKind::PlugAndPlay), trust: Trust::Redirection(Redirection::PlugAndPlay), advanced: true, ..S },
    Setting { key: "redirectcomports", page: Page::LocalResources, section: "Local devices and resources", label: "Serial ports", help: "Serial ports the remote computer can use", applies: Applies::Ignored("serial ports can't be shared yet"), trust: Trust::Redirection(Redirection::SerialPorts), ..BASE },
    Setting { key: "redirectposdevices", page: Page::LocalResources, section: "Local devices and resources", label: "Point of Service devices", help: "Barcode scanners, receipt printers and other point-of-sale devices", applies: Applies::Ignored("Point of Service devices can't be shared yet"), trust: Trust::Redirection(Redirection::PointOfService), advanced: true, ..BASE },
    Setting { key: "redirectlocation", page: Page::LocalResources, section: "Local devices and resources", label: "Location", help: "Tell the remote computer where this computer is", trust: Trust::Redirection(Redirection::Location), ..BASE },
    Setting { key: "rustytsc location", page: Page::LocalResources, section: "Local devices and resources", label: "Position to send", help: "LAT,LON or LAT,LON,ALT, when location is on", option: Some("--location"), applies: Applies::Rustytsc, trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "redirectdirectx", page: Page::LocalResources, section: "Local devices and resources", label: "DirectX", help: "Let the remote computer use DirectX through this computer", default: ON, applies: Applies::Ignored("no DirectX on Linux"), advanced: true, ..BASE },
    Setting { key: "encode redirected video capture", page: Page::LocalResources, section: "Cameras", label: "Encode camera video", help: "Compress camera video before sending it", default: ON, advanced: true, ..BASE },
    Setting { key: "redirected video capture encoding quality", page: Page::LocalResources, section: "Cameras", label: "Camera video quality", help: "Higher quality uses more bandwidth", widget: Widget::Choice(VIDEO_QUALITY), advanced: true, needs: &[Need::On("encode redirected video capture")], ..BASE },
    // Experience.
    Setting { key: "connection type", page: Page::Experience, section: "Performance", label: "Connection speed", help: "Sets the switches below", default: Default::Int(7), widget: Widget::Speed, ..BASE },
    Setting { key: "disable wallpaper", page: Page::Experience, section: "Performance", label: "Desktop background", help: "Show the remote desktop's background picture", widget: Widget::ShownSwitch, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "allow font smoothing", page: Page::Experience, section: "Performance", label: "Font smoothing", help: "ClearType text on the remote computer", default: ON, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "allow desktop composition", page: Page::Experience, section: "Performance", label: "Desktop composition", help: "Transparency and other effects on the remote computer", default: ON, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "disable full window drag", page: Page::Experience, section: "Performance", label: "Show window contents while dragging", help: "Draw windows while they move, not just their outline", widget: Widget::ShownSwitch, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "disable menu anims", page: Page::Experience, section: "Performance", label: "Menu and window animation", help: "Animate menus and windows as they open and close", widget: Widget::ShownSwitch, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "disable themes", page: Page::Experience, section: "Performance", label: "Visual styles", help: "Draw windows and buttons with the remote computer's theme", widget: Widget::ShownSwitch, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "disable cursor setting", page: Page::Experience, section: "Performance", label: "Cursor shadow and blinking", help: "The remote pointer's shadow and the text cursor's blinking", widget: Widget::ShownSwitch, applies: Applies::Ignored("FreeRDP doesn't pass it on"), advanced: true, needs: &[Need::Not("connection type", &[7])], ..BASE },
    Setting { key: "bitmapcachepersistenable", page: Page::Experience, section: "Performance", label: "Persistent bitmap caching", help: "Keep pictures on this computer between sessions to redraw faster", default: ON, ..BASE },
    Setting { key: "bitmapcachesize", page: Page::Experience, section: "Performance", label: "Bitmap cache size", help: "How much memory the bitmap cache may use, in KB", default: Default::Int(1500), widget: Widget::Number { min: 0, max: 32000, unit: "KB" }, applies: Applies::Ignored("FreeRDP sizes its caches itself"), advanced: true, ..BASE },
    Setting { key: "networkautodetect", page: Page::Experience, section: "Performance", label: "Detect network quality", help: "Measure the connection and pick the experience to match", default: ON, advanced: true, ..BASE },
    Setting { key: "bandwidthautodetect", page: Page::Experience, section: "Performance", label: "Detect bandwidth", help: "Measure the bandwidth when connecting", default: ON, advanced: true, ..BASE },
    Setting { key: "compression", page: Page::Experience, section: "Performance", label: "Compression", help: "Compress the data sent between the computers", default: ON, widget: Widget::Choice(COMPRESSION), advanced: true, ..BASE },
    Setting { key: "videoplaybackmode", page: Page::Experience, section: "Performance", label: "Efficient multimedia streaming", help: "Send video in its own format instead of as redrawn pictures", default: ON, advanced: true, ..BASE },
    Setting { key: "vnc quality", page: Page::Experience, section: "Picture", label: "Picture quality", help: "As the connection allows, exact, or as JPEG to use less bandwidth", default: Default::Int(11), widget: Widget::Choice(VNC_QUALITY), protocols: VNC, ..BASE },
    Setting { key: "vnc repair", page: Page::Experience, section: "Picture", label: "Make a still picture exact", help: "Ask again for what came as JPEG, once nothing moves", default: ON, advanced: true, needs: &[Need::Not("vnc quality", &[10])], protocols: VNC, ..BASE },
    Setting { key: "vnc local cursor", page: Page::Experience, section: "Picture", label: "Draw the pointer on this computer", help: "It follows the mouse at once, in the remote pointer's shape", default: ON, needs: &[Need::Off("vnc view only")], protocols: VNC, ..BASE },
    Setting { key: "vnc compression", page: Page::Experience, section: "Picture", label: "Compression", help: "How hard the server packs what it sends", default: Default::Int(10), widget: Widget::Choice(VNC_COMPRESSION), advanced: true, protocols: VNC, ..BASE },
    Setting { key: "vnc encoding", page: Page::Experience, section: "Picture", label: "Encoding", help: "The way of sending the picture asked for first", widget: Widget::Words(VNC_ENCODING), advanced: true, protocols: VNC, ..S },
    Setting { key: "autoreconnection enabled", page: Page::Experience, section: "Connection", label: "Reconnect if the connection is dropped", help: "Try to reconnect after a network break", default: ON, applies: Applies::Rustytsc, protocols: EVERY, ..BASE },
    Setting { key: "autoreconnect max retries", page: Page::Experience, section: "Connection", label: "Reconnect attempts", help: "How many times to try before giving up", default: Default::Int(20), widget: Widget::Number { min: 1, max: 1000, unit: "" }, applies: Applies::Rustytsc, advanced: true, needs: &[Need::On("autoreconnection enabled")], protocols: EVERY, ..BASE },
    Setting { key: "enableworkspacereconnect", page: Page::Experience, section: "Connection", label: "Workspace reconnect", help: "Reconnect the RemoteApp programs of a workspace together", applies: Applies::Ignored("RD Web workspaces aren't supported yet"), advanced: true, ..BASE },
    // Advanced.
    Setting { key: "authentication level", page: Page::Advanced, section: "Server authentication", label: "If server authentication fails", help: "What to do when the remote computer's identity can't be checked", default: Default::Int(2), widget: Widget::Choice(AUTH_LEVEL), trust: Trust::Clamped, ..BASE },
    Setting { key: "rustytsc certificate fingerprints", page: Page::Advanced, section: "Server authentication", label: "Accept these certificates", help: "sha256:… fingerprints, comma-separated, accepted without asking", option: Some("--cert-fingerprint"), applies: Applies::Rustytsc, trust: Trust::Trusted, advanced: true, protocols: EVERY, ..S },
    Setting { key: "kdcproxyname", page: Page::Advanced, section: "Kerberos", label: "KDC proxy", help: "Reach the Kerberos KDC through this HTTPS proxy", advanced: true, ..S },
    Setting { key: "rustytsc kerberos realm", page: Page::Advanced, section: "Kerberos", label: "Realm", help: "The Kerberos realm to sign in to, such as EXAMPLE.COM", applies: Applies::FreeRdp("KerberosRealm"), trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc kerberos kdc", page: Page::Advanced, section: "Kerberos", label: "KDC URL", help: "The Kerberos server (KDC) to use, as a URL", applies: Applies::FreeRdp("KerberosKdcUrl"), trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc kerberos cache", page: Page::Advanced, section: "Kerberos", label: "Credential cache", help: "A ccache path (FILE:/tmp/krb5cc_1000)", widget: Widget::Path, applies: Applies::FreeRdp("KerberosCache"), trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc kerberos keytab", page: Page::Advanced, section: "Kerberos", label: "Keytab", help: "A keytab file to sign in with instead of a password", widget: Widget::Path, applies: Applies::FreeRdp("KerberosKeytab"), trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc kerberos armor", page: Page::Advanced, section: "Kerberos", label: "FAST armor cache", help: "A ticket cache to protect the sign-in with (FAST)", widget: Widget::Path, applies: Applies::FreeRdp("KerberosArmor"), trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc kerberos lifetime", page: Page::Advanced, section: "Kerberos", label: "Ticket lifetime", help: "Such as 10h", applies: Applies::FreeRdp("KerberosLifeTime"), advanced: true, ..S },
    Setting { key: "rustytsc kerberos start time", page: Page::Advanced, section: "Kerberos", label: "Ticket start time", help: "When the requested ticket starts being valid", applies: Applies::FreeRdp("KerberosStartTime"), advanced: true, ..S },
    Setting { key: "rustytsc kerberos renewable lifetime", page: Page::Advanced, section: "Kerberos", label: "Renewable lifetime", help: "How long the ticket can be renewed", applies: Applies::FreeRdp("KerberosRenewableLifeTime"), advanced: true, ..S },
    // RD Gateway.
    Setting { key: "gatewayusagemethod", page: Page::Gateway, section: "Connection settings", label: "Use an RD Gateway server", help: "Whether to connect through an RD Gateway server", widget: Widget::Choice(GW_USAGE), ..BASE },
    Setting { key: "gatewayhostname", page: Page::Gateway, section: "Connection settings", label: "Server name", help: "The RD Gateway server's name", switch: Some("/g"), needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..S },
    Setting { key: "gatewaycredentialssource", page: Page::Gateway, section: "Connection settings", label: "Logon method", help: "How to sign in to the gateway", default: Default::Int(4), widget: Widget::Choice(GW_CREDS), needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "gatewayprofileusagemethod", page: Page::Gateway, section: "Connection settings", label: "Settings", help: "Use these gateway settings, or the defaults", widget: Widget::Choice(GW_PROFILE), applies: Applies::Ignored("the settings on this page are always used"), advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "promptcredentialonce", page: Page::Gateway, section: "Logon settings", label: "Use my RD Gateway credentials for the remote computer", help: "Sign in once for both the gateway and the computer", default: ON, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "use redirection server name", page: Page::Gateway, section: "Connection settings", label: "Use the redirection server name", help: "Follow a connection broker's redirection by name", applies: Applies::Ignored("FreeRDP follows the broker's choice"), advanced: true, ..BASE },
    Setting { key: "rdgiskdcproxy", page: Page::Gateway, section: "Connection settings", label: "The gateway is a KDC proxy", help: "Send Kerberos sign-ins through the gateway", advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "rustytsc gateway http", page: Page::Gateway, section: "Transport", label: "HTTP transport", help: "Reach the gateway over HTTP (the usual way)", default: ON, applies: Applies::FreeRdp("GatewayHttpTransport"), advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "rustytsc gateway websocket", page: Page::Gateway, section: "Transport", label: "WebSocket over HTTP", help: "Reach the gateway through a WebSocket", default: ON, applies: Applies::FreeRdp("GatewayHttpUseWebsockets"), advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "rustytsc gateway rpc", page: Page::Gateway, section: "Transport", label: "RPC transport (older gateways)", help: "Reach older gateways over RPC", default: ON, applies: Applies::FreeRdp("GatewayRpcTransport"), advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "rustytsc gateway udp", page: Page::Gateway, section: "Transport", label: "UDP transport", help: "Use UDP through the gateway when it offers it", applies: Applies::FreeRdp("GatewayUdpTransport"), advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "gatewaybrokeringtype", page: Page::Gateway, section: "Brokering", label: "Brokering type", help: "How the gateway's broker picks the computer", applies: Applies::Ignored("Cloud-brokered desktops aren't supported"), advanced: true, needs: &[Need::Not("gatewayusagemethod", &[0, 3, 4])], ..BASE },
    Setting { key: "gatewayaccesstoken", page: Page::Gateway, section: "Brokering", label: "Access token", help: "", widget: Widget::Hidden, trust: Trust::Trusted, advanced: true, ..S },
    // RemoteApp.
    Setting { key: "remoteapplicationmode", page: Page::RemoteApp, section: "Program", label: "Start a program instead of a desktop", help: "Show one program's windows instead of the whole desktop", ..BASE },
    Setting { key: "remoteapplicationprogram", page: Page::RemoteApp, section: "Program", label: "Program", help: "The alias (||name) or path on the server", option: Some("--app"), needs: &[Need::On("remoteapplicationmode")], ..S },
    Setting { key: "remoteapplicationcmdline", page: Page::RemoteApp, section: "Program", label: "Arguments", help: "Arguments for the program", option: Some("--app-args"), needs: &[Need::On("remoteapplicationmode")], ..S },
    Setting { key: "remoteapplicationname", page: Page::RemoteApp, section: "Program", label: "Name", help: "Shown while it starts", needs: &[Need::On("remoteapplicationmode")], ..S },
    Setting { key: "remoteapplicationfile", page: Page::RemoteApp, section: "Program", label: "File to open", help: "A file the program opens", advanced: true, needs: &[Need::On("remoteapplicationmode")], ..S },
    Setting { key: "remoteapplicationexpandcmdline", page: Page::RemoteApp, section: "Program", label: "Expand variables in the arguments on the server", help: "Expand %VARIABLES% in the arguments on the remote computer", default: ON, applies: Applies::Ignored("the program gets its arguments as written"), advanced: true, needs: &[Need::On("remoteapplicationmode")], ..BASE },
    Setting { key: "remoteapplicationexpandworkingdir", page: Page::RemoteApp, section: "Program", label: "Expand variables in the working folder on the server", help: "Expand %VARIABLES% in the working folder on the remote computer", default: ON, applies: Applies::Ignored("the program gets its working folder as written"), advanced: true, needs: &[Need::On("remoteapplicationmode")], ..BASE },
    Setting { key: "remoteapplicationguid", page: Page::RemoteApp, section: "Program", label: "Program ID", help: "The published program's ID", advanced: true, needs: &[Need::On("remoteapplicationmode")], ..S },
    Setting { key: "remoteapplicationicon", page: Page::RemoteApp, section: "Program", label: "Icon", help: "", widget: Widget::Hidden, applies: Applies::Ignored("window icons come from the server"), ..S },
    Setting { key: "remoteapplicationfileextensions", page: Page::RemoteApp, section: "Program", label: "File types", help: "", widget: Widget::Hidden, applies: Applies::Ignored("RD Web feeds aren't supported yet"), ..S },
    Setting { key: "disableremoteappcapscheck", page: Page::RemoteApp, section: "Program", label: "Skip the RemoteApp capability check", help: "Start the program even if the computer doesn't report RemoteApp support", advanced: true, needs: &[Need::On("remoteapplicationmode")], ..BASE },
    Setting { key: "remoteappmousemoveinject", page: Page::RemoteApp, section: "Program", label: "Inject mouse moves", help: "Send pointer moves to RemoteApp windows as input", applies: Applies::Ignored("not in FreeRDP"), advanced: true, needs: &[Need::On("remoteapplicationmode")], ..BASE },
    Setting { key: "workspace id", page: Page::RemoteApp, section: "Program", label: "Workspace", help: "", widget: Widget::Hidden, applies: Applies::Ignored("RD Web feeds aren't supported yet"), ..S },
    // Security.
    Setting { key: "vnc security", page: Page::Security, section: "Sign-in", label: "Encryption", help: "Whether a server without it is connected to", widget: Widget::Choice(VNC_SECURITY), protocols: VNC, ..BASE },
    Setting { key: "vnc allow none", page: Page::Security, section: "Sign-in", label: "Connect to a server that asks for no sign-in", help: "For a server set up without a password", trust: Trust::Trusted, protocols: VNC, ..BASE },
    Setting { key: "enablecredsspsupport", page: Page::Security, section: "Sign-in", label: "Network Level Authentication (CredSSP)", help: "Sign in before the session starts (Network Level Authentication)", default: ON, trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "negotiate security layer", page: Page::Security, section: "Sign-in", label: "Security layer", help: "Agree on the protection with the computer, or start with the strongest one turned on", default: ON, widget: Widget::Choice(SECURITY_LAYER), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "enablerdsaadauth", page: Page::Security, section: "Sign-in", label: "Microsoft Entra ID sign-in", help: "Sign in with a Microsoft Entra ID account", advanced: true, ..BASE },
    Setting { key: "targetisaadjoined", page: Page::Security, section: "Sign-in", label: "The computer is Entra ID joined", help: "The computer is joined to Microsoft Entra ID", applies: Applies::Ignored("FreeRDP decides from the sign-in"), advanced: true, ..BASE },
    Setting { key: "restricted administrative mode", page: Page::Security, section: "Sign-in", label: "Restricted Admin mode", help: "Your credentials aren't sent to the remote computer", switch: Some("/restrictedAdmin"), applies: Applies::FreeRdp("RestrictedAdminModeRequired"), advanced: true, ..BASE },
    Setting { key: "redirectedauthentication", page: Page::Security, section: "Sign-in", label: "Remote Credential Guard", help: "Sign in without sending your credentials to the remote computer", switch: Some("/remoteGuard"), applies: Applies::FreeRdp("RemoteCredentialGuard"), advanced: true, ..BASE },
    Setting { key: "public mode", page: Page::Security, section: "Sign-in", label: "Public computer", help: "Don't save credentials or certificate decisions", switch: Some("/public"), applies: Applies::Rustytsc, advanced: true, ..BASE },
    Setting { key: "disableconnectionsharing", page: Page::Security, section: "Sign-in", label: "Always a new session process", help: "Run this connection in its own process (mstsc may share one)", applies: Applies::Ignored("every connection is its own process here"), advanced: true, ..BASE },
    Setting { key: "rustytsc authentication packages", page: Page::Security, section: "Sign-in", label: "Authentication packages", help: "Such as !ntlm to refuse NTLM, or kerberos", applies: Applies::FreeRdp("AuthenticationPackageList"), trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc nla", page: Page::Security, section: "Protocols", label: "NLA", help: "Network Level Authentication: sign in before the session starts", default: ON, applies: Applies::FreeRdp("NlaSecurity"), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "rustytsc tls", page: Page::Security, section: "Protocols", label: "TLS", help: "Encrypt the connection with TLS", default: ON, applies: Applies::FreeRdp("TlsSecurity"), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "rustytsc rdp security", page: Page::Security, section: "Protocols", label: "Standard RDP security (legacy)", help: "Old RDP encryption; weak, for very old computers only", applies: Applies::FreeRdp("RdpSecurity"), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "rustytsc extended nla", page: Page::Security, section: "Protocols", label: "Extended NLA", help: "NLA where the computer says early whether you may sign in (HYBRID_EX)", default: ON, applies: Applies::FreeRdp("ExtSecurity"), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "rustytsc rdstls", page: Page::Security, section: "Protocols", label: "RDSTLS", help: "Sign in with credentials an RD Connection Broker provides", applies: Applies::FreeRdp("RdstlsSecurity"), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "rustytsc tls min version", page: Page::Security, section: "Protocols", label: "Oldest TLS version", help: "The oldest TLS version accepted", default: Default::Int(0x0303), widget: Widget::Choice(TLS_VERSION), applies: Applies::FreeRdp("TLSMinVersion"), trust: Trust::Trusted, advanced: true, needs: &[Need::On("rustytsc tls")], ..BASE },
    Setting { key: "rustytsc tls max version", page: Page::Security, section: "Protocols", label: "Newest TLS version", help: "The newest TLS version offered", widget: Widget::Choice(TLS_MAX), applies: Applies::FreeRdp("TLSMaxVersion"), trust: Trust::Trusted, advanced: true, needs: &[Need::On("rustytsc tls")], ..BASE },
    Setting { key: "rustytsc tls security level", page: Page::Security, section: "Protocols", label: "TLS security level", help: "OpenSSL's: 0 allows anything, higher refuses weaker keys and ciphers", default: Default::Int(2), widget: Widget::Number { min: 0, max: 5, unit: "" }, applies: Applies::FreeRdp("TlsSecLevel"), trust: Trust::Trusted, advanced: true, needs: &[Need::On("rustytsc tls")], ..BASE },
    Setting { key: "signature", page: Page::Security, section: "Signature", label: "Signature", help: "", widget: Widget::Hidden, applies: Applies::Rustytsc, ..S },
    Setting { key: "signscope", page: Page::Security, section: "Signature", label: "Signed keys", help: "", widget: Widget::Hidden, applies: Applies::Rustytsc, ..S },
    // Network.
    Setting { key: "rustytsc tcp only", page: Page::Network, section: "Transport", label: "TCP only", help: "Decline the server's UDP transport", option: Some("--tcp-only"), applies: Applies::Rustytsc, advanced: true, ..BASE },
    Setting { key: "rustytsc udp input", page: Page::Network, section: "Transport", label: "Keyboard and mouse over UDP", help: "Send input over the UDP transport too, where the server allows it", option: Some("--udp-input"), applies: Applies::Rustytsc, advanced: true, needs: &[Need::Off("rustytsc tcp only")], ..BASE },
    Setting { key: "rustytsc connect timeout", page: Page::Network, section: "Transport", label: "Connect timeout", help: "How long to wait for the computer to answer", default: Default::Int(15000), widget: Widget::Number { min: 1000, max: 300_000, unit: "ms" }, applies: Applies::FreeRdp("TcpConnectTimeout"), advanced: true, ..BASE },
    Setting { key: "rustytsc ack timeout", page: Page::Network, section: "Transport", label: "Acknowledgement timeout", help: "How long unacknowledged data may wait before the connection counts as lost", default: Default::Int(9000), widget: Widget::Number { min: 1000, max: 300_000, unit: "ms" }, applies: Applies::FreeRdp("TcpAckTimeout"), advanced: true, ..BASE },
    Setting { key: "rustytsc keepalive", page: Page::Network, section: "Transport", label: "TCP keepalive", help: "Check that an idle connection is still there", default: ON, applies: Applies::FreeRdp("TcpKeepAlive"), advanced: true, ..BASE },
    Setting { key: "rustytsc keepalive delay", page: Page::Network, section: "Transport", label: "Keepalive delay", help: "Idle time before the first check", default: Default::Int(5), widget: Widget::Number { min: 1, max: 3600, unit: "s" }, applies: Applies::FreeRdp("TcpKeepAliveDelay"), advanced: true, needs: &[Need::On("rustytsc keepalive")], ..BASE },
    Setting { key: "rustytsc keepalive interval", page: Page::Network, section: "Transport", label: "Keepalive interval", help: "Time between checks", default: Default::Int(2), widget: Widget::Number { min: 1, max: 3600, unit: "s" }, applies: Applies::FreeRdp("TcpKeepAliveInterval"), advanced: true, needs: &[Need::On("rustytsc keepalive")], ..BASE },
    Setting { key: "rustytsc keepalive retries", page: Page::Network, section: "Transport", label: "Keepalive retries", help: "Failed checks before the connection counts as lost", default: Default::Int(3), widget: Widget::Number { min: 1, max: 100, unit: "" }, applies: Applies::FreeRdp("TcpKeepAliveRetries"), advanced: true, needs: &[Need::On("rustytsc keepalive")], ..BASE },
    Setting { key: "rustytsc proxy type", page: Page::Network, section: "Proxy", label: "Proxy", help: "Connect through an HTTP or SOCKS proxy", widget: Widget::Choice(PROXY), applies: Applies::FreeRdp("ProxyType"), trust: Trust::Trusted, advanced: true, ..BASE },
    Setting { key: "rustytsc proxy host", page: Page::Network, section: "Proxy", label: "Proxy server", help: "The proxy's name or address", applies: Applies::FreeRdp("ProxyHostname"), trust: Trust::Trusted, advanced: true, needs: &[Need::Not("rustytsc proxy type", &[0])], ..S },
    Setting { key: "rustytsc proxy port", page: Page::Network, section: "Proxy", label: "Proxy port", help: "The proxy's port", widget: Widget::Number { min: 0, max: 65535, unit: "" }, applies: Applies::FreeRdp("ProxyPort"), trust: Trust::Trusted, advanced: true, needs: &[Need::Not("rustytsc proxy type", &[0])], ..BASE },
    Setting { key: "rustytsc proxy user", page: Page::Network, section: "Proxy", label: "Proxy user name", help: "The user name for the proxy, if it asks for one", applies: Applies::FreeRdp("ProxyUsername"), trust: Trust::Trusted, advanced: true, needs: &[Need::Not("rustytsc proxy type", &[0])], ..S },
    Setting { key: "rustytsc client name", page: Page::Network, section: "Identity", label: "Client name", help: "How the server names this computer (15 characters at most); empty for its host name", applies: Applies::FreeRdp("ClientHostname"), advanced: true, ..S },
    // Graphics.
    Setting { key: "rustytsc renderer", page: Page::Codecs, section: "Drawing", label: "Renderer", help: "Draw with the GPU, or on the CPU", default: Default::Str("gpu"), widget: Widget::Words(RENDERER), option: Some("--renderer"), applies: Applies::Rustytsc, advanced: true, protocols: EVERY, ..S },
    Setting { key: "rustytsc decoder", page: Page::Codecs, section: "Drawing", label: "H.264 decoder", help: "Decode H.264 video on the GPU or the CPU", default: Default::Str("auto"), widget: Widget::Words(DECODER), option: Some("--decoder"), applies: Applies::Rustytsc, advanced: true, needs: &[Need::On("rustytsc graphics pipeline"), Need::On("rustytsc h264")], ..S },
    Setting { key: "rustytsc guided colour", page: Page::Codecs, section: "Drawing", label: "Sharper colour in H.264 video", help: "Less of a fringe on coloured text where the video carries half the colour", applies: Applies::Rustytsc, advanced: true, protocols: EVERY, ..BASE },
    Setting { key: "rustytsc gpu video", page: Page::Codecs, section: "Drawing", label: "Keep video on the graphics card", help: "Show decoded H.264 without copying it through memory (experimental)", option: Some("--gpu-video"), applies: Applies::Rustytsc, advanced: true, needs: &[Need::On("rustytsc graphics pipeline"), Need::On("rustytsc h264"), Need::Off("rustytsc guided colour")], ..BASE },
    Setting { key: "rustytsc graphics pipeline", page: Page::Codecs, section: "Codecs", label: "Graphics pipeline (GFX)", help: "Needed for H.264 and the other modern codecs", default: ON, applies: Applies::FreeRdp("SupportGraphicsPipeline"), advanced: true, ..BASE },
    Setting { key: "rustytsc h264", page: Page::Codecs, section: "Codecs", label: "H.264 (AVC420)", help: "Accept H.264 video from the graphics pipeline", default: ON, applies: Applies::FreeRdp("GfxH264"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline")], ..BASE },
    Setting { key: "rustytsc avc444", page: Page::Codecs, section: "Codecs", label: "Full colour H.264 (AVC444)", help: "H.264 with full colour detail, sharper text", default: ON, applies: Applies::FreeRdp("GfxAVC444"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline"), Need::On("rustytsc h264")], ..BASE },
    Setting { key: "rustytsc avc444v2", page: Page::Codecs, section: "Codecs", label: "AVC444 version 2", help: "The newer form of full-colour H.264", default: ON, applies: Applies::FreeRdp("GfxAVC444v2"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline"), Need::On("rustytsc h264"), Need::On("rustytsc avc444")], ..BASE },
    Setting { key: "rustytsc progressive", page: Page::Codecs, section: "Codecs", label: "Progressive (RemoteFX)", help: "Pictures that sharpen as they arrive", default: ON, applies: Applies::FreeRdp("GfxProgressive"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline")], ..BASE },
    Setting { key: "rustytsc progressive v2", page: Page::Codecs, section: "Codecs", label: "Progressive version 2", help: "The newer form of progressive pictures", default: ON, applies: Applies::FreeRdp("GfxProgressiveV2"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline"), Need::On("rustytsc progressive")], ..BASE },
    Setting { key: "rustytsc remotefx", page: Page::Codecs, section: "Codecs", label: "RemoteFX", help: "The RemoteFX codec", default: ON, applies: Applies::FreeRdp("RemoteFxCodec"), advanced: true, ..BASE },
    Setting { key: "rustytsc planar", page: Page::Codecs, section: "Codecs", label: "Planar", help: "A lossless codec for pictures with few colours", default: ON, applies: Applies::FreeRdp("GfxPlanar"), advanced: true, ..BASE },
    Setting { key: "rustytsc nscodec", page: Page::Codecs, section: "Codecs", label: "NSCodec (without GFX)", help: "An older codec, used without the graphics pipeline", applies: Applies::FreeRdp("NSCodec"), advanced: true, needs: &[Need::Off("rustytsc graphics pipeline")], ..BASE },
    Setting { key: "rustytsc small cache", page: Page::Codecs, section: "Codecs", label: "Small GFX cache", help: "A smaller picture cache for computers short of memory", applies: Applies::FreeRdp("GfxSmallCache"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline")], ..BASE },
    Setting { key: "rustytsc thin client", page: Page::Codecs, section: "Codecs", label: "Thin client mode", help: "Ask the server to spare this computer's CPU", applies: Applies::FreeRdp("GfxThinClient"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline")], ..BASE },
    Setting { key: "rustytsc frame acknowledge", page: Page::Codecs, section: "Codecs", label: "Frames in flight", help: "How many frames the server may send ahead of what is shown; 0 for no limit", default: Default::Int(2), widget: Widget::Number { min: 0, max: 30, unit: "" }, applies: Applies::FreeRdp("FrameAcknowledge"), advanced: true, needs: &[Need::On("rustytsc graphics pipeline")], ..BASE },
    Setting { key: "rustytsc suppress output", page: Page::Codecs, section: "Codecs", label: "Pause drawing while minimized", help: "Tell the computer to stop drawing while the window is minimized or hidden, or its tab isn't shown", default: ON, applies: Applies::FreeRdp("SuppressOutput"), advanced: true, ..BASE },
    // Diagnostics.
    Setting { key: "rustytsc debug", page: Page::Diagnostics, section: "Logging", label: "Debug topics", help: "clip, audio, stats, window, frames, rail, host, cursor, vnc, comma-separated", option: Some("--debug"), applies: Applies::Rustytsc, trust: Trust::Trusted, advanced: true, protocols: EVERY, ..S },
    Setting { key: "rustytsc log level", page: Page::Diagnostics, section: "Logging", label: "FreeRDP log level", help: "How much FreeRDP writes to the log", widget: Widget::Words(LOG_LEVEL), option: Some("--log-level"), applies: Applies::Rustytsc, trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc log filter", page: Page::Diagnostics, section: "Logging", label: "FreeRDP log filter", help: "Such as com.freerdp.channels.rdpsnd.*:DEBUG", option: Some("--log-filter"), applies: Applies::Rustytsc, trust: Trust::Trusted, advanced: true, ..S },
    Setting { key: "rustytsc log file", page: Page::Diagnostics, section: "Logging", label: "Log file", help: "Instead of the session's log", widget: Widget::Path, option: Some("--log-file"), applies: Applies::Rustytsc, trust: Trust::Trusted, advanced: true, protocols: EVERY, ..S },
];

/// The setting for `key`, in any case.
pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key.eq_ignore_ascii_case(key.trim()))
}

/// The settings of a page, in order.
pub fn page(p: Page) -> impl Iterator<Item = &'static Setting> {
    SETTINGS.iter().filter(move |s| s.page == p)
}

/// Keys the catalog leaves out on purpose, with the reason.
pub const LEFT_OUT: &[(&str, &str)] = &[
    ("password", "never stored in a file (the keyring or the connections directory holds it)"),
    ("pcb", "Hyper-V console connections aren't supported"),
    ("wvd endpoint pool", "Cloud-brokered desktops aren't supported"),
    ("geo", "Cloud-brokered desktops aren't supported"),
    ("armpath", "Cloud-brokered desktops aren't supported"),
    ("aadtenantid", "Cloud-brokered desktops aren't supported"),
    ("diagnosticserviceurl", "Cloud-brokered desktops aren't supported"),
    ("hubdiscoverygeourl", "Cloud-brokered desktops aren't supported"),
    ("activityhint", "Cloud-brokered desktops aren't supported"),
    ("endpointfedauth", "Cloud-brokered desktops aren't supported"),
    ("resourceprovider", "Cloud-brokered desktops aren't supported"),
    ("arm", "Cloud-brokered desktops aren't supported"),
    ("enablesuperpan", "FreeRDP reads it but no client here pans"),
    ("superpanaccelerationfactor", "FreeRDP reads it but no client here pans"),
    ("workspaceid", "FreeRDP's spelling of workspace id; RD Web feeds aren't supported yet"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{keys, RdpFile};

    #[test]
    fn every_setting_names_its_protocols() {
        for s in SETTINGS {
            assert!(!s.protocols.is_empty(), "{} is for no protocol", s.key);
            for (i, p) in s.protocols.iter().enumerate() {
                assert!(Protocol::ALL.contains(p), "{}: {p:?} isn't built in", s.key);
                assert!(!s.protocols[..i].contains(p), "{}: {p:?} twice", s.key);
                assert!(s.applies_to(*p), "{}", s.key);
            }
        }
        // A row never waits on one its protocol doesn't show: it would stay grey with
        // nothing in sight to turn it on.
        fn keys(n: &Need, out: &mut Vec<&'static str>) {
            match *n {
                Need::On(k) | Need::Off(k) | Need::Is(k, _) | Need::Not(k, _) => out.push(k),
                Need::Any(all) => all.iter().for_each(|n| keys(n, out)),
            }
        }
        for s in SETTINGS {
            let mut on = Vec::new();
            s.needs.iter().for_each(|n| keys(n, &mut on));
            for k in on {
                let other = find(k).unwrap_or_else(|| panic!("{} needs {k}, which isn't a setting", s.key));
                for p in s.protocols {
                    assert!(other.applies_to(*p), "{} is shown for {p:?} and needs {k}, which isn't", s.key);
                }
            }
        }
        // VNC's own keys begin with its name, as ours begin with `rustytsc `; the rows
        // every protocol has are the ones the session reads before it knows which.
        for s in SETTINGS {
            assert_eq!(s.key.starts_with("vnc "), s.protocols == VNC, "{}", s.key);
        }
        assert!(find(PROTOCOL_KEY).unwrap().applies_to(Protocol::Vnc) && find("full address").unwrap().applies_to(Protocol::Vnc));
        assert!(!find("gatewayhostname").unwrap().applies_to(Protocol::Vnc) && !find("vnc quality").unwrap().applies_to(Protocol::Rdp));
        // A file that names no protocol is RDP's.
        let rdp = Protocol::of_file(&RdpFile::parse_str("full address:s:host\n"));
        assert!(find("full address").unwrap().applies_to(rdp));
        assert!(!Setting { protocols: &[], ..*find("full address").unwrap() }.applies_to(rdp));
    }

    #[test]
    fn a_file_names_its_protocol() {
        let of = |text: &str| Protocol::of_file(&RdpFile::parse_str(text));
        assert_eq!(of(""), Protocol::Rdp);
        assert_eq!(of("full address:s:host:5901\n"), Protocol::Rdp);
        assert_eq!(of("rustytsc protocol:s:vnc\nfull address:s:host\n"), Protocol::Vnc);
        assert_eq!(of("rustytsc protocol:s: VNC \n"), Protocol::Vnc);
        assert_eq!(of("full address:s:vnc://host\n"), Protocol::Vnc);
        assert_eq!(of("full address:s:VNC://host\n"), Protocol::Vnc);
        // The key wins over the address; an empty one says nothing.
        assert_eq!(of("rustytsc protocol:s:rdp\nfull address:s:vnc://host\n"), Protocol::Rdp);
        assert_eq!(of("rustytsc protocol:s:\nfull address:s:vnc://host\n"), Protocol::Vnc);
        // RDP's alternate address names no protocol.
        assert_eq!(of("full address:s:host\nalternate full address:s:vnc://other\n"), Protocol::Rdp);
        // A protocol we don't have: shown as RDP's, and said so that nothing connects.
        let f = RdpFile::parse_str("rustytsc protocol:s:spice\nfull address:s:host\n");
        assert_eq!((Protocol::of_file(&f), Protocol::unknown(&f)), (Protocol::Rdp, Some("spice")));
        assert_eq!(Protocol::unknown(&RdpFile::parse_str("rustytsc protocol:s:Vnc\n")), None);
        assert_eq!(Protocol::unknown(&RdpFile::parse_str("full address:s:host\n")), None);
        for p in Protocol::ALL {
            assert_eq!(Protocol::from_name(p.name()), Some(*p));
            assert_eq!(Protocol::from_name(p.label()), Some(*p), "the label is the name in capitals");
            assert_eq!(p.name(), p.name().to_ascii_lowercase());
        }
        assert_eq!(Protocol::of_address("vnc://h"), (Some(Protocol::Vnc), "h"));
        assert_eq!(Protocol::of_address(" vnc://"), (Some(Protocol::Vnc), ""));
        assert_eq!(Protocol::of_address("rdp://h"), (None, "rdp://h"));
        assert_eq!(Protocol::of_address("vnc:h"), (None, "vnc:h"));
        assert_eq!(Protocol::of_address("vn\u{e9}://h"), (None, "vn\u{e9}://h"));
        assert_eq!(Protocol::of_address("\u{e9}\u{e9}://h").0, None);
    }

    #[test]
    fn each_protocol_reads_its_address() {
        let a = |host: &str, port| Some(crate::Address { host: host.into(), port });
        let vnc = |text: &str| Protocol::Vnc.target(&RdpFile::parse_str(text));
        assert_eq!(vnc("full address:s:vnc://host\n"), a("host", 5900));
        assert_eq!(vnc("full address:s:vnc://host:5901\n"), a("host", 5901));
        assert_eq!(vnc("full address:s:vnc://host:5901/\n"), a("host", 5901));
        assert_eq!(vnc("full address:s:vnc://host:1\n"), a("host", 1), "a port, not a display number");
        assert_eq!(vnc("full address:s:vnc://[fe80::1]:5902\n"), a("fe80::1", 5902));
        assert_eq!(vnc("full address:s:vnc://[fe80::1]\n"), a("fe80::1", 5900));
        // With the key, the address needs no name before it.
        assert_eq!(vnc("rustytsc protocol:s:vnc\nfull address:s:host:5903\n"), a("host", 5903));
        assert_eq!(vnc("full address:s:host\n"), a("host", 5900));
        // `server port` replaces the address's, as for RDP; one that is no port leaves nothing.
        assert_eq!(vnc("full address:s:vnc://host:5901\nserver port:i:5999\n"), a("host", 5999));
        assert_eq!(vnc("full address:s:vnc://host\nserver port:i:0\n"), None);
        assert_eq!(vnc("full address:s:vnc://host\nserver port:i:70000\n"), None);
        // What can't be read: no computer, a port that isn't one, RFC 7869's user name
        // and parameters, a path.
        for bad in ["", "vnc://", "vnc://:5900", "vnc://host:", "vnc://host:0", "vnc://host:x", "vnc://host:70000", "vnc://me@host", "vnc://me:secret@host", "vnc://host?VncPassword=x", "vnc://host/1", "vnc://host name", "vnc://[fe80::1]x"] {
            assert_eq!(vnc(&format!("full address:s:{bad}\n")), None, "{bad}");
        }
        assert_eq!(vnc(""), None);
        // RDP's alternate address isn't VNC's.
        assert_eq!(vnc("full address:s:vnc://host\nalternate full address:s:other\n"), a("host", 5900));
        // RDP's is rdpfile's own reading, but for an address that is another protocol's.
        let rdp = |text: &str| Protocol::Rdp.target(&RdpFile::parse_str(text));
        assert_eq!(rdp("full address:s:host\n"), a("host", 3389));
        assert_eq!(rdp("full address:s:host:3390\nalternate full address:s:other\n"), a("other", 3389));
        assert_eq!(rdp("rustytsc protocol:s:rdp\nfull address:s:vnc://host\n"), None);
        assert_eq!(rdp("full address:s:host\nalternate full address:s:vnc://other\n"), None);
        assert_eq!(rdp("full address:s:vnc://host\nalternate full address:s:other\n"), a("other", 3389));
        // And written back as each reads it.
        let shown = |p: Protocol, host: &str, port| p.address(&crate::Address { host: host.into(), port });
        assert_eq!(shown(Protocol::Vnc, "host", 5900), "vnc://host");
        assert_eq!(shown(Protocol::Vnc, "host", 5901), "vnc://host:5901");
        assert_eq!(shown(Protocol::Vnc, "fe80::1", 5900), "vnc://[fe80::1]");
        assert_eq!(shown(Protocol::Vnc, "fe80::1", 5901), "vnc://[fe80::1]:5901");
        assert_eq!(shown(Protocol::Vnc, "host", 3389), "vnc://host:3389");
        assert_eq!(shown(Protocol::Rdp, "host", 3389), "host");
        assert_eq!(shown(Protocol::Rdp, "host", 3390), "host:3390");
        // For people: no name before it, the usual port left out.
        let place = |p: Protocol, host: &str, port| p.place(&crate::Address { host: host.into(), port });
        assert_eq!((place(Protocol::Vnc, "host", 5900), place(Protocol::Vnc, "host", 5901), place(Protocol::Vnc, "host", 3389)), ("host".into(), "host:5901".into(), "host:3389".into()));
        assert_eq!((place(Protocol::Vnc, "fe80::1", 5900), place(Protocol::Vnc, "fe80::1", 5901)), ("fe80::1".into(), "[fe80::1]:5901".into()));
        assert_eq!((place(Protocol::Rdp, "host", 3389), place(Protocol::Rdp, "host", 5900), place(Protocol::Rdp, "fe80::1", 3390)), ("host".into(), "host:5900".into(), "[fe80::1]:3390".into()));
        // What is typed, in a form that says its protocol.
        assert_eq!((Protocol::Vnc.named(" host:5901 "), Protocol::Vnc.named("VNC://host"), Protocol::Rdp.named("host:5901"), Protocol::Rdp.named("vnc://host")), ("vnc://host:5901".into(), "VNC://host".into(), "host:5901".into(), "vnc://host".into()));
        assert_eq!(Protocol::of_address(&Protocol::Vnc.named("host")), (Some(Protocol::Vnc), "host"));
        // Files: `.rdp` is mstsc's, and holds RDP alone.
        use std::path::Path;
        assert_eq!((Protocol::Rdp.extension(), Protocol::Vnc.extension()), ("rdp", "rustytsc"));
        assert!(Protocol::Rdp.fits(Path::new("a.rdp")) && Protocol::Rdp.fits(Path::new("a.rustytsc")) && Protocol::Rdp.fits(Path::new("a")));
        assert!(!Protocol::Vnc.fits(Path::new("a.rdp")) && !Protocol::Vnc.fits(Path::new("a.RDP")) && Protocol::Vnc.fits(Path::new("a.rustytsc")) && Protocol::Vnc.fits(Path::new("rdp")));
        for (p, text) in [(Protocol::Vnc, "vnc://host:5901"), (Protocol::Vnc, "vnc://[fe80::1]"), (Protocol::Rdp, "host:3390")] {
            let t = p.target(&RdpFile::parse_str(&format!("full address:s:{text}\n"))).unwrap();
            assert_eq!(p.address(&t), text);
        }
    }

    /// The interface never asks which protocol a connection uses
    /// (docs/PROTOCOLS-PLAN.md, "One user interface for every protocol"): it asks the
    /// catalog whether a setting applies and the connection's capabilities whether it
    /// can do something. So the launcher's code and the session's windows name no
    /// protocol and no module, but in the module glue listed here.
    #[test]
    fn interface_code_names_no_protocol() {
        use std::path::{Path, PathBuf};
        /// What naming a protocol looks like in code: its variant, its module's crate,
        /// its glue in the session and that glue's types.
        fn names(p: Protocol) -> &'static [&'static str] {
            match p {
                Protocol::Rdp => &["Protocol::Rdp", "freerdp", "RdpEvent", "RdpCommand", "Event::Rdp", "crate::bridge", "crate::gateway"],
                Protocol::Vnc => &["Protocol::Vnc", "rfb::", "crate::vnc"],
            }
        }
        /// The interface's code, from `crates`.
        const INTERFACE: &[&str] = &["launcher/src", "session/src/app"];
        /// Module glue among it: RemoteApp's windows and their icons, which only RDP has.
        const GLUE: &[&str] = &["session/src/app/rail.rs", "session/src/app/icons.rs"];
        fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
                let p = e.unwrap().path();
                if p.is_dir() {
                    sources(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        /// Where `text`'s code (not its comments) names a protocol: line and name.
        fn named(text: &str) -> Vec<(usize, &'static str)> {
            let mut out = Vec::new();
            for (i, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                for p in Protocol::ALL {
                    out.extend(names(*p).iter().filter(|n| code.contains(**n)).map(|n| (i + 1, *n)));
                }
            }
            out
        }
        // The check finds what it looks for, and leaves comments alone.
        assert_eq!(named("let x = 1; // freerdp's\nuse freerdp::Settings;\nmatch p { Protocol::Rdp => 1 }\n"), [(2, "freerdp"), (3, "Protocol::Rdp")]);
        assert_eq!(named("use rfb::Session; // rfb::Handler\nlet p = Protocol::Vnc;\ncrate::vnc::start();\n"), [(1, "rfb::"), (2, "Protocol::Vnc"), (3, "crate::vnc")]);
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files = Vec::new();
        for dir in INTERFACE {
            sources(&crates.join(dir), &mut files);
        }
        assert!(files.len() > 30, "{} files", files.len());
        let mut found = Vec::new();
        let mut glue_seen = Vec::new();
        for f in &files {
            let rel = f.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/");
            let hits = named(&std::fs::read_to_string(f).unwrap());
            if GLUE.contains(&rel.as_str()) {
                // Glue that names nothing is no glue: it comes off the list.
                assert!(!hits.is_empty(), "{rel} names no protocol");
                glue_seen.push(rel);
            } else {
                found.extend(hits.into_iter().map(|(line, name)| format!("{rel}:{line}: {name}")));
            }
        }
        assert!(found.is_empty(), "interface code names a protocol: {found:#?}");
        assert_eq!(glue_seen.len(), GLUE.len(), "a glue file is gone: {glue_seen:?}");
    }

    #[test]
    fn a_connection_is_made_another_protocols() {
        let made = |text: &str, p: Protocol| {
            let mut f = RdpFile::parse_str(text);
            p.set_in(&mut f);
            assert_eq!(Protocol::of_file(&f), p, "{text:?}");
            f.to_text().replace("\r\n", "\n")
        };
        // VNC is named by the key; the address stays as it was typed.
        assert_eq!(made("full address:s:host:5901\n", Protocol::Vnc), "full address:s:host:5901\nrustytsc protocol:s:vnc\n");
        assert_eq!(made("full address:s:vnc://host\n", Protocol::Vnc), "full address:s:vnc://host\nrustytsc protocol:s:vnc\n");
        assert_eq!(made("", Protocol::Vnc), "rustytsc protocol:s:vnc\n");
        // RDP has no key (mstsc's files have none), and no other protocol's name in the address.
        assert_eq!(made("rustytsc protocol:s:vnc\nfull address:s:vnc://host:5901\naudiomode:i:2\n", Protocol::Rdp), "full address:s:host:5901\naudiomode:i:2\n");
        assert_eq!(made("full address:s:VNC://host\n", Protocol::Rdp), "full address:s:host\n");
        assert_eq!(made("full address:s:host\n", Protocol::Rdp), "full address:s:host\n");
        // The other protocol's settings stay, for when it comes back.
        assert!(made("vnc quality:i:5\nfull address:s:vnc://h\n", Protocol::Rdp).contains("vnc quality:i:5"));
    }

    #[test]
    fn keys_are_unique_and_lower_case() {
        let mut seen = std::collections::HashSet::new();
        for s in SETTINGS {
            assert_eq!(s.key, s.key.to_ascii_lowercase(), "{}", s.key);
            assert_eq!(s.key, s.key.trim(), "{}", s.key);
            assert!(seen.insert(s.key), "{} twice", s.key);
            assert!(!s.label.is_empty(), "{} has no label", s.key);
            assert!(!s.section.is_empty(), "{} has no section", s.key);
        }
    }

    /// The dialog's tooltips are the help: every setting it shows explains itself.
    #[test]
    fn every_shown_setting_has_help() {
        let missing: Vec<&str> = SETTINGS.iter().filter(|s| s.widget != Widget::Hidden && s.help.trim().is_empty()).map(|s| s.key).collect();
        assert!(missing.is_empty(), "no help: {missing:?}");
    }

    /// What a setting needs is another number setting, and a choice it names exists.
    #[test]
    fn needs_name_real_settings_and_values() {
        fn check(s: &Setting, n: &Need) {
            let (k, vs): (&str, &[i64]) = match *n {
                Need::On(k) | Need::Off(k) => (k, &[]),
                Need::Is(k, vs) | Need::Not(k, vs) => (k, vs),
                Need::Any(ns) => {
                    ns.iter().for_each(|n| check(s, n));
                    return;
                }
            };
            assert_ne!(k, s.key, "{} needs itself", s.key);
            let t = find(k).unwrap_or_else(|| panic!("{} needs {k}, which isn't in the catalog", s.key));
            assert_eq!(t.ty, Int, "{} needs {k}, which isn't a number", s.key);
            if let Widget::Choice(opts) = t.widget {
                for v in vs {
                    assert!(opts.iter().any(|(o, _)| o == v), "{} needs {k} = {v}, not one of its choices", s.key);
                }
            }
        }
        for s in SETTINGS {
            s.needs.iter().for_each(|n| check(s, n));
        }
    }

    #[test]
    fn needs_follow_the_file_and_defaults() {
        let get = |k: &str| find(k).unwrap();
        let f = RdpFile::parse_str("");
        // Defaults: no proxy, windowed (screen mode 2 is full screen; the default is 2).
        assert!(!get("rustytsc proxy host").needs_met(&f));
        assert!(get("dynamic resolution").needs_met(&f));
        let f = RdpFile::parse_str("rustytsc proxy type:i:1\nsmart sizing:i:1\nspan monitors:i:1\n");
        assert!(get("rustytsc proxy host").needs_met(&f));
        assert!(!get("dynamic resolution").needs_met(&f));
        assert!(!get("use multimon").needs_met(&f));
        assert!(get("selectedmonitors").needs_met(&f));
        let f = RdpFile::parse_str("screen mode id:i:1\ndisplayconnectionbar:i:0\n");
        assert!(!get("displayconnectionbar").needs_met(&f));
        assert!(!get("pinconnectionbar").needs_met(&f));
        assert_eq!(get("rustytsc proxy host").needs[0].describe(), "Proxy isn't No proxy");
        // The gateway page has an effect exactly where a gateway may be used ([`crate::GatewayUsage`]:
        // 4 is "never", as 0 is; 3 takes the company's settings instead of the page's).
        for v in 0..=4 {
            let f = RdpFile::parse_str(&format!("gatewayusagemethod:i:{v}\n"));
            let used = matches!(f.config().gateway.usage, crate::GatewayUsage::Always | crate::GatewayUsage::IfDirectFails);
            assert_eq!(get("gatewayhostname").needs_met(&f), used, "{v}");
            let never = matches!(f.config().gateway.usage, crate::GatewayUsage::Never | crate::GatewayUsage::NeverAndBypassLocal);
            let Widget::Choice(choices) = get("gatewayusagemethod").widget else { panic!("a choice") };
            assert_eq!(choices.iter().find(|(o, _)| *o == v).unwrap().1.starts_with("Don't use"), never, "{v}");
        }
    }

    #[test]
    fn every_known_key_is_in_the_catalog() {
        for k in keys::KNOWN_KEYS {
            let s = find(k.name).unwrap_or_else(|| panic!("{} is missing", k.name));
            assert_eq!(s.ty, k.ty, "{}", k.name);
        }
    }

    /// Every key FreeRDP's own `.rdp` parser reads is in the catalog or left out with a
    /// reason. Skipped when the vendored FreeRDP isn't there (a system build).
    #[test]
    fn every_freerdp_file_key_is_covered() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/FreeRDP/client/common/file.c");
        let Ok(src) = std::fs::read_to_string(path) else { return };
        let mut missing = Vec::new();
        for line in src.lines() {
            let line = line.trim();
            // `static const char key_str_username[] = "username";` and the like.
            let Some(rest) = line.strip_prefix("static const char key_") else { continue };
            let Some(name) = rest.split('"').nth(1) else { continue };
            if find(name).is_none() && !LEFT_OUT.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
                missing.push(name.to_string());
            }
        }
        assert!(missing.is_empty(), "FreeRDP reads keys the catalog lacks: {missing:?}");
    }

    /// Review 2026-12-20 #28: a key the catalog says FreeRDP applies ([`Applies::File`])
    /// is one whose field FreeRDP's populate step reads, not one it only parses. Skipped
    /// when the vendored FreeRDP isn't there (a system build).
    #[test]
    fn keys_freerdp_applies_are_read_by_its_populate_step() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/FreeRDP/client/common/file.c");
        let Ok(src) = std::fs::read_to_string(path) else { return };
        // `static const char key_int_server_port[] = "server port";`
        let mut names = std::collections::HashMap::new();
        for line in src.lines() {
            let Some(rest) = line.trim().strip_prefix("static const char ") else { continue };
            let (Some(ident), Some(name)) = (rest.split('[').next(), rest.split('"').nth(1)) else { continue };
            names.insert(ident.to_string(), name.to_ascii_lowercase());
        }
        // `if (_stricmp(name, key_int_server_port) == 0)` then `*outValue = &file->ServerPort;`
        let mut fields = std::collections::HashMap::new();
        let mut key = None;
        for line in src.lines() {
            if let Some(i) = line.find("_stricmp(name, ") {
                key = line[i + 15..].split(')').next().and_then(|k| names.get(k.trim())).cloned();
            } else if let (Some(k), Some(i)) = (key.take(), line.find("*outValue = &file->")) {
                fields.insert(k, line[i + 19..].trim_end_matches(';').trim().to_string());
            }
        }
        let start = src.find("BOOL freerdp_client_populate_settings_from_rdp_file_unchecked").expect("populate");
        let end = start + src[start..].find("\nBOOL freerdp_client_populate_settings_from_rdp_file(").expect("its end");
        let populate = &src[start..end];
        let unread: Vec<&str> = SETTINGS
            .iter()
            .filter(|s| s.applies == Applies::File)
            .filter(|s| fields.get(s.key).is_some_and(|f| !populate.contains(&format!("file->{f}"))))
            .map(|s| s.key)
            .collect();
        assert!(!fields.is_empty(), "file.c's key table wasn't found");
        assert!(unread.is_empty(), "FreeRDP parses these but never applies them: {unread:?}");
    }

    #[test]
    fn our_keys_have_the_prefix_and_others_dont() {
        for s in SETTINGS {
            let ours = s.key.starts_with(PREFIX);
            match s.applies {
                Applies::FreeRdp(_) | Applies::Rustytsc if ours => {}
                _ if ours => panic!("{}: our key, but {:?}", s.key, s.applies),
                // Existing keys may be applied any way.
                _ => assert!(keys::lookup(s.key).is_some() || !ours, "{}", s.key),
            }
        }
    }

    #[test]
    fn widgets_fit_types_and_defaults() {
        for s in SETTINGS {
            match (s.widget, s.ty, s.default) {
                (Widget::Switch | Widget::ShownSwitch, Int, Default::Int(d)) => assert!(d == 0 || d == 1, "{}", s.key),
                (Widget::Choice(o), Int, Default::Int(d)) => assert!(o.iter().any(|(v, _)| *v == d), "{}: default {d} isn't a choice", s.key),
                // Review 2026-12-20 #31: nothing above what a file can hold.
                (Widget::Number { min, max, .. }, Int, Default::Int(d)) => {
                    assert!(min <= max && max <= MAX_INT && (d == 0 || (min..=max).contains(&d)), "{}", s.key)
                }
                (Widget::Words(o), Str, Default::Str(d)) => assert!(o.iter().any(|(v, _)| *v == d), "{}: default {d:?} isn't a choice", s.key),
                (Widget::Text | Widget::Path | Widget::Devices(_) | Widget::Monitors | Widget::Hidden, Str, Default::Str(_)) => {}
                (Widget::Size | Widget::Speed | Widget::Part | Widget::Hidden, Int, Default::Int(_)) => {}
                // The default is the protocol of a file that names none.
                (Widget::Protocol, Str, Default::Str(d)) => assert_eq!(Protocol::from_name(d), Some(Protocol::of_file(&RdpFile::new())), "{}", s.key),
                (w, t, d) => panic!("{}: {w:?} with {t:?} and {d:?}", s.key),
            }
        }
    }

    #[test]
    fn redirections_are_all_classed() {
        for r in Redirection::ALL {
            assert!(SETTINGS.iter().any(|s| s.trust == Trust::Redirection(r)), "{r:?}");
        }
    }

    /// The trust class says what [`crate::trust::restrict`] does with the key in a file
    /// whose user allowed nothing: a redirection is turned off, a trusted-only key is
    /// dropped, and everything else stays as written.
    #[test]
    fn trust_classes_match_restrict() {
        for s in SETTINGS {
            let value = match s.ty {
                Int => "1",
                _ if s.widget == Widget::Devices(DeviceKind::Drives) => "*",
                _ => "*",
            };
            let line = format!("{}:{}:{value}", s.key, if s.ty == Int { "i" } else { "s" });
            let f = RdpFile::parse_str(&line);
            let out = crate::trust::restrict(&f, &[]);
            let kept = out.get(s.key).map(|e| e.raw_value.clone());
            match s.trust {
                Trust::Applied | Trust::Clamped => assert_eq!(kept.as_deref(), Some(value), "{} should stay", s.key),
                Trust::Trusted => assert_eq!(kept, None, "{} should be dropped", s.key),
                Trust::Redirection(_) => assert_ne!(kept.as_deref(), Some(value), "{} should be turned off", s.key),
            }
        }
    }

    #[test]
    fn switches_and_options_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for s in SETTINGS {
            for n in s.switch.into_iter().chain(s.option) {
                assert!(seen.insert(n.to_ascii_lowercase()), "{n} twice");
            }
        }
    }

    #[test]
    fn every_page_has_settings() {
        for p in Page::ALL {
            assert!(page(p).next().is_some(), "{p:?}");
        }
    }
}
