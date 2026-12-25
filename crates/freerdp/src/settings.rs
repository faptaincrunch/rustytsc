//! Typed access to `rdpSettings`.

use crate::ffi_util::{cstr_opt, cstring, wipe_cstring};
use crate::sys::{self, FreeRDP_Settings_Keys_Bool as B, FreeRDP_Settings_Keys_String as S,
    FreeRDP_Settings_Keys_UInt32 as U};
use crate::Error;

/// `GfxCapsFilter` for the graphics pipeline's capability sets 10.0 and later: a bit for
/// each set not to offer, counted from 8.0 and 8.1 (a FreeRDP built with AV1 counts its own
/// sets first; ours isn't).
const GFX_CAPS_FROM_10: u32 = !0b11;

/// How far to trust an `.rdp` file's choices of what to expose.
#[derive(Debug, Clone, Copy)]
pub enum FileTrust<'a> {
    /// A file the user created or saved with this client: applied as written.
    Trusted,
    /// Anything else (opened from a download, email or share). Only `allow`ed
    /// redirections stay on, and the server certificate check can't be disabled.
    /// `allow` should come from the user's answer to a prompt built from
    /// [`rdpfile::trust::assess`].
    Untrusted { allow: &'a [rdpfile::trust::Redirection] },
}

/// Borrowed settings (for example those of a live context). Doesn't free on drop.
pub struct SettingsRef {
    ptr: *mut sys::rdpSettings,
}

/// Owned settings, freed on drop.
pub struct Settings {
    inner: SettingsRef,
}

// rdpSettings is a plain data struct; access is serialized by &mut.
unsafe impl Send for Settings {}

impl Settings {
    /// Fresh client settings with FreeRDP's defaults. Fails only if allocation fails.
    pub fn new() -> Result<Self, Error> {
        let ptr = unsafe { sys::freerdp_settings_new(0) };
        if ptr.is_null() {
            return Err(Error::Context);
        }
        Ok(Self { inner: SettingsRef { ptr } })
    }

    /// An independent copy (FreeRDP's `freerdp_settings_clone`).
    pub fn try_clone(&self) -> Result<Self, Error> {
        let ptr = unsafe { sys::freerdp_settings_clone(self.inner.ptr) };
        if ptr.is_null() {
            return Err(Error::Context);
        }
        Ok(Self { inner: SettingsRef { ptr } })
    }

    /// Give up ownership; the caller (a FreeRDP context) must free the pointer.
    pub(crate) fn into_raw(self) -> *mut sys::rdpSettings {
        let p = self.inner.ptr;
        std::mem::forget(self);
        p
    }
}

impl Drop for Settings {
    /// Frees the settings (skipped once ownership has passed to a session).
    fn drop(&mut self) {
        unsafe { sys::freerdp_settings_free(self.inner.ptr) }
    }
}

impl std::ops::Deref for Settings {
    type Target = SettingsRef;
    /// All accessors live on [`SettingsRef`].
    fn deref(&self) -> &SettingsRef {
        &self.inner
    }
}

impl std::ops::DerefMut for Settings {
    /// All mutators live on [`SettingsRef`].
    fn deref_mut(&mut self) -> &mut SettingsRef {
        &mut self.inner
    }
}

/// Turn a FreeRDP `BOOL` result into `Err(Error::Setting(what))` on failure.
macro_rules! check {
    ($e:expr, $what:expr) => {
        if unsafe { $e } == 0 {
            return Err(Error::Setting($what));
        }
    };
}

impl SettingsRef {
    /// Wrap a settings pointer without taking ownership.
    ///
    /// # Safety
    /// `ptr` must be a valid `rdpSettings*` that outlives the returned value.
    pub(crate) unsafe fn from_raw(ptr: *mut sys::rdpSettings) -> Self {
        Self { ptr }
    }

    /// The raw pointer, for FreeRDP calls not wrapped here. Valid while `self` is.
    pub fn as_ptr(&self) -> *mut sys::rdpSettings {
        self.ptr
    }

    /// Read a boolean setting (false for an unknown key).
    pub fn get_bool(&self, key: sys::FreeRDP_Settings_Keys_Bool::Type) -> bool {
        unsafe { sys::freerdp_settings_get_bool(self.ptr, key) != 0 }
    }

    /// Write a boolean setting. Fails if FreeRDP rejects the key.
    pub fn set_bool(&mut self, key: sys::FreeRDP_Settings_Keys_Bool::Type, v: bool) -> Result<(), Error> {
        check!(sys::freerdp_settings_set_bool(self.ptr, key, v as i32), "bool");
        Ok(())
    }

    /// Read a 32-bit setting (0 for an unknown key).
    pub fn get_u32(&self, key: sys::FreeRDP_Settings_Keys_UInt32::Type) -> u32 {
        unsafe { sys::freerdp_settings_get_uint32(self.ptr, key) }
    }

    /// Write a 32-bit setting. Fails if FreeRDP rejects the key; values aren't range-checked.
    pub fn set_u32(&mut self, key: sys::FreeRDP_Settings_Keys_UInt32::Type, v: u32) -> Result<(), Error> {
        check!(sys::freerdp_settings_set_uint32(self.ptr, key, v), "uint32");
        Ok(())
    }

    /// A setting's value by FreeRDP's name for it (without `FreeRDP_`), as text: a
    /// number, `TRUE` or `FALSE`, or the string (empty when unset). `None` for an unknown
    /// name or a pointer setting.
    pub fn get_by_name(&self, name: &str) -> Option<String> {
        use sys::rdp_settings_type as T;
        let c = cstring(&format!("FreeRDP_{name}"));
        let key = unsafe { sys::freerdp_settings_get_key_for_name(c.as_ptr()) };
        if key < 0 {
            return None;
        }
        let ty = unsafe { sys::freerdp_settings_get_type_for_key(key) };
        let id = key as _;
        let p = self.ptr;
        unsafe {
            Some(match u32::try_from(ty).ok()? {
                T::RDP_SETTINGS_TYPE_BOOL => (if sys::freerdp_settings_get_bool(p, id) != 0 { "TRUE" } else { "FALSE" }).to_string(),
                T::RDP_SETTINGS_TYPE_UINT16 => sys::freerdp_settings_get_uint16(p, id).to_string(),
                T::RDP_SETTINGS_TYPE_INT16 => sys::freerdp_settings_get_int16(p, id).to_string(),
                T::RDP_SETTINGS_TYPE_UINT32 => sys::freerdp_settings_get_uint32(p, id).to_string(),
                T::RDP_SETTINGS_TYPE_INT32 => sys::freerdp_settings_get_int32(p, id).to_string(),
                T::RDP_SETTINGS_TYPE_UINT64 => sys::freerdp_settings_get_uint64(p, id).to_string(),
                T::RDP_SETTINGS_TYPE_INT64 => sys::freerdp_settings_get_int64(p, id).to_string(),
                T::RDP_SETTINGS_TYPE_STRING => cstr_opt(sys::freerdp_settings_get_string(p, id)).unwrap_or_default(),
                _ => return None,
            })
        }
    }

    /// Whether FreeRDP's setting `name` (without `FreeRDP_`) is a boolean.
    pub fn is_bool_setting(name: &str) -> Option<bool> {
        let c = cstring(&format!("FreeRDP_{name}"));
        let ty = unsafe { sys::freerdp_settings_get_type_for_name(c.as_ptr()) };
        (ty >= 0).then_some(ty == sys::rdp_settings_type::RDP_SETTINGS_TYPE_BOOL as isize)
    }

    /// Set a setting by FreeRDP's name for it (without `FreeRDP_`) from text: a number,
    /// `TRUE` or `FALSE`, or a string. FreeRDP checks the value against the setting's
    /// type and range.
    pub fn set_by_name(&mut self, name: &str, value: &str) -> Result<(), Error> {
        let n = cstring(&format!("FreeRDP_{name}"));
        let v = cstring(value);
        let ok = unsafe { sys::freerdp_settings_set_value_for_name(self.ptr, n.as_ptr(), v.as_ptr()) };
        wipe_cstring(v);
        if ok == 0 {
            eprintln!("settings: FreeRDP refused {name} = {value:?}");
            return Err(Error::Setting("a named setting"));
        }
        Ok(())
    }

    /// Apply the catalog settings rustytsc sets by FreeRDP name
    /// ([`rdpfile::catalog::Applies::FreeRdp`]) that `file` has: an `i` value is a
    /// number, or 0 and 1 for a boolean setting; an `s` value is the string.
    pub fn apply_catalog(&mut self, file: &rdpfile::RdpFile) -> Result<(), Error> {
        use rdpfile::catalog::{Applies, SETTINGS};
        for s in SETTINGS {
            let Applies::FreeRdp(name) = s.applies else { continue };
            let text = match s.ty {
                rdpfile::ValueType::Int => {
                    let Some(v) = file.get_int(s.key) else { continue };
                    if Self::is_bool_setting(name) == Some(true) {
                        (if v != 0 { "TRUE" } else { "FALSE" }).to_string()
                    } else {
                        v.to_string()
                    }
                }
                _ => match file.get_str(s.key) {
                    // Empty is "not set": FreeRDP's own choice stays.
                    None | Some("") => continue,
                    Some(v) => v.to_string(),
                },
            };
            self.set_by_name(name, &text)?;
        }
        self.no_avc444_without_h264()
    }

    /// With H.264 off, turn AVC444 (both versions) off too, since it is H.264. FreeRDP's
    /// graphics channel marks its 10.x capability sets AVC_DISABLED only when AVC444 is
    /// off, so H.264 off alone would still let the server send it (issue #32). Applying a
    /// file or catalog settings calls this, and so does the connection just before it
    /// starts, after every other source of settings.
    ///
    /// The other way round, H.264 on with AVC444 off: a 10.x capability set can't say
    /// "AVC420 only", so none is offered and the server stays at 8.1, which can. FreeRDP
    /// left them out by itself until 3.34.
    pub fn no_avc444_without_h264(&mut self) -> Result<(), Error> {
        if !self.get_bool(B::FreeRDP_GfxH264) {
            self.set_bool(B::FreeRDP_GfxAVC444, false)?;
            self.set_bool(B::FreeRDP_GfxAVC444v2, false)?;
        } else if !self.get_bool(B::FreeRDP_GfxAVC444) {
            let filter = unsafe { sys::freerdp_settings_get_uint32(self.ptr, U::FreeRDP_GfxCapsFilter) };
            self.set_u32(U::FreeRDP_GfxCapsFilter, filter | GFX_CAPS_FROM_10)?;
        }
        Ok(())
    }

    /// Read a string setting as an owned copy; `None` if unset. Invalid UTF-8 is replaced.
    pub fn get_string(&self, key: sys::FreeRDP_Settings_Keys_String::Type) -> Option<String> {
        unsafe { cstr_opt(sys::freerdp_settings_get_string(self.ptr, key)) }
    }

    /// Set (or clear with `None`) a string setting. Interior NULs are stripped; the
    /// temporary C copy is wiped afterwards. Fails if FreeRDP rejects the key.
    pub fn set_string(&mut self, key: sys::FreeRDP_Settings_Keys_String::Type, v: Option<&str>) -> Result<(), Error> {
        match v {
            Some(s) => {
                // FreeRDP copies the value. Wipe our temporary copy, since it may be a password.
                let c = cstring(s);
                let ok = unsafe { sys::freerdp_settings_set_string(self.ptr, key, c.as_ptr()) };
                wipe_cstring(c);
                if ok == 0 {
                    return Err(Error::Setting("string"));
                }
            }
            None => check!(sys::freerdp_settings_set_string(self.ptr, key, std::ptr::null()), "string"),
        }
        Ok(())
    }

    /// Apply an `.rdp` file. FreeRDP's mapping from keys to settings (gateway, redirection,
    /// RemoteApp, ...) does the work, but it only ever sees
    /// [`RdpFile::canonical_text`](rdpfile::RdpFile::canonical_text). So it applies exactly
    /// what [`rdpfile`] parsed and would show the user, never a different reading of the raw
    /// bytes.
    ///
    /// `trust` decides what an untrusted file may redirect (see [`rdpfile::trust`]).
    pub fn apply_rdp_file(&mut self, file: &rdpfile::RdpFile, trust: FileTrust<'_>) -> Result<(), Error> {
        let restricted;
        let (file, drives) = match trust {
            FileTrust::Trusted => (file, drives_for_linux(file)),
            FileTrust::Untrusted { allow } => {
                restricted = rdpfile::trust::restrict(file, allow);
                (&restricted, drives_for_untrusted(&restricted))
            }
        };
        // Drives as Linux understands them (FreeRDP would share `/` for `*`).
        let mapped;
        let file = match drives {
            Some(d) => {
                eprintln!("{}", d.note());
                mapped = d.file;
                &mapped
            }
            None => file,
        };
        // Cameras and USB devices as Linux has them; FreeRDP sees neither key.
        let present = crate::devices::present_usb();
        let devices = crate::devices::plan(file, &present);
        for note in &devices.notes {
            eprintln!("{note}");
        }
        // Where to connect is rdpfile's reading of the address, the one the consent prompt
        // shows, so FreeRDP never gets the address keys: its own parser takes ports rdpfile
        // refuses (`3389x`, ` 3389`, `0xD3D`, `010` as octal 8) and splits IPv6 literals at
        // their last colon. An address rdpfile can't read sets no computer, so the session
        // refuses to connect for want of one.
        let target = file.config().target;
        let mut file = file.clone();
        for key in ["camerastoredirect", "usbdevicestoredirect", "full address", "alternate full address", "server port"] {
            file.remove(key);
        }
        // Nor the keys rustytsc doesn't act on (`password`, `pcb`, a cloud broker's),
        // whoever wrote the file: the docs say so, and the credentials come from the
        // keyring, a prompt or the app.
        for (key, _) in rdpfile::catalog::LEFT_OUT {
            file.remove(key);
        }
        // Nor the screens to use, which the session picks from rdpfile's reading: for one bad
        // entry (`-1`, a comma at the end) FreeRDP refuses the whole file from 3.34 on.
        file.remove("selectedmonitors");
        // mstsc's old "never redirect" keys win over the switches; FreeRDP parses them but
        // never applies them.
        for (old, key) in rdpfile::trust::NEVER_REDIRECT {
            if file.get_int(old).is_some_and(|v| v != 0) {
                file.set_int(key, 0);
            }
        }
        let file = &file;
        let text = file.canonical_text();
        // FreeRDP refuses an empty file (as when `--set` named only keys it never sees).
        if !text.trim().is_empty() {
            unsafe {
                let f = sys::freerdp_client_rdp_file_new();
                if f.is_null() {
                    return Err(Error::RdpFile);
                }
                let ok = sys::freerdp_client_parse_rdp_file_buffer(f, text.as_ptr(), text.len()) != 0
                    && sys::freerdp_client_populate_settings_from_rdp_file(f, self.ptr) != 0;
                sys::freerdp_client_rdp_file_free(f);
                if !ok {
                    return Err(Error::RdpFile);
                }
            }
        }
        if let Some(t) = &target {
            self.set_server(&t.host, t.port)?;
        }
        self.apply_catalog(file)?;
        self.add_devices(&devices, &present)
    }

    /// Add the camera and USB channels a [`devices::plan`](crate::devices::plan) asks for.
    fn add_devices(&mut self, plan: &crate::devices::DevicePlan, present: &[crate::devices::UsbDevice]) -> Result<(), Error> {
        let mut channels: Vec<Vec<String>> = Vec::new();
        if plan.cameras {
            channels.push(vec!["rdpecam".into()]);
        }
        if let Some(args) = &plan.usb {
            if let Some(line) = crate::devices::unwritable(&crate::devices::chosen_addrs(args), present) {
                eprintln!("{line}");
            }
            channels.push(std::iter::once("urbdrc".to_string()).chain(args.iter().cloned()).collect());
        }
        for c in channels {
            let owned: Vec<std::ffi::CString> = c.iter().map(|a| std::ffi::CString::new(a.as_str()).map_err(|_| Error::RdpFile)).collect::<Result<_, _>>()?;
            let ptrs: Vec<*const std::ffi::c_char> = owned.iter().map(|a| a.as_ptr()).collect();
            if unsafe { sys::freerdp_client_add_dynamic_channel(self.ptr, ptrs.len(), ptrs.as_ptr()) } == 0 {
                return Err(Error::RdpFile);
            }
        }
        Ok(())
    }

    /// Set the monitor layout: one RDP monitor per entry, primary first, including per-monitor
    /// scale, size and orientation. Also sets the desktop size to the bounding box. Fails if
    /// FreeRDP rejects the array (for example when no monitor is primary).
    pub fn set_layout(&mut self, l: &layout::Layout) -> Result<(), Error> {
        let monitors: Vec<sys::rdpMonitor> = l
            .monitors
            .iter()
            .enumerate()
            .map(|(i, m)| sys::rdpMonitor {
                x: m.left,
                y: m.top,
                width: m.width(),
                height: m.height(),
                is_primary: m.primary as u32,
                orig_screen: i as u32,
                attributes: sys::MONITOR_ATTRIBUTES {
                    physicalWidth: m.physical_width_mm,
                    physicalHeight: m.physical_height_mm,
                    orientation: m.orientation as u32,
                    desktopScaleFactor: m.desktop_scale_factor,
                    deviceScaleFactor: m.device_scale_factor,
                },
            })
            .collect();
        let multi = monitors.len() > 1;
        self.set_bool(B::FreeRDP_UseMultimon, multi)?;
        self.set_bool(B::FreeRDP_ForceMultimon, multi)?;
        // Without this FreeRDP leaves out TS_UD_CS_MONITOR_EX, so the server never sees the
        // per-monitor scale, physical size or orientation.
        self.set_bool(B::FreeRDP_HasMonitorAttributes, true)?;
        check!(
            sys::freerdp_settings_set_monitor_def_array_sorted(self.ptr, monitors.as_ptr(), monitors.len()),
            "monitor layout"
        );
        self.set_u32(U::FreeRDP_DesktopWidth, l.desktop_width as u32)?;
        self.set_u32(U::FreeRDP_DesktopHeight, l.desktop_height as u32)?;
        if let Some(p) = l.monitors.iter().find(|m| m.primary) {
            self.set_u32(U::FreeRDP_DesktopScaleFactor, p.desktop_scale_factor)?;
            self.set_u32(U::FreeRDP_DeviceScaleFactor, p.device_scale_factor)?;
        }
        Ok(())
    }

    /// Defaults this client always wants: GFX with H.264/AVC444, dynamic resize, extended
    /// mouse, client identity. Call before applying a file so the file can override them.
    pub fn apply_client_defaults(&mut self) -> Result<(), Error> {
        self.set_bool(B::FreeRDP_SupportGraphicsPipeline, true)?;
        self.set_bool(B::FreeRDP_GfxH264, true)?;
        self.set_bool(B::FreeRDP_GfxAVC444, true)?;
        self.set_bool(B::FreeRDP_GfxAVC444v2, true)?;
        self.set_bool(B::FreeRDP_GfxProgressive, true)?;
        self.set_bool(B::FreeRDP_GfxProgressiveV2, true)?;
        self.set_bool(B::FreeRDP_RemoteFxCodec, true)?;
        // A desktop's cache (up to 25,600 tiles, the server's 100 MB), not FreeRDP's small
        // one (4,096): less is sent again. `rustytsc small cache:i:1` brings it back.
        self.set_bool(B::FreeRDP_GfxSmallCache, false)?;
        // No standard RDP security unless asked (`rustytsc rdp security:i:1`): its
        // encryption is weak, and offering it lets someone in between force it.
        self.set_bool(B::FreeRDP_RdpSecurity, false)?;
        self.set_bool(B::FreeRDP_SupportDisplayControl, true)?;
        self.set_bool(B::FreeRDP_DynamicResolutionUpdate, true)?;
        self.set_bool(B::FreeRDP_HasExtendedMouseEvent, true)?;
        self.set_bool(B::FreeRDP_HasHorizontalWheel, true)?;
        self.set_bool(B::FreeRDP_HasRelativeMouseEvent, true)?;
        self.set_bool(B::FreeRDP_CertificateCallbackPreferPEM, false)?;
        // mstsc plays remote audio here unless the file says otherwise (`audiomode` 0 is
        // its default); FreeRDP's default is off.
        self.set_bool(B::FreeRDP_AudioPlayback, true)?;
        // As mstsc does, a file without `promptcredentialonce` signs in to the computer
        // with the RD Gateway's credentials: one question, and a mistyped password gets
        // the retry. FreeRDP's default is off.
        self.set_bool(B::FreeRDP_GatewayUseSameCredentials, true)?;
        // UDP through the RD Gateway (new in FreeRDP 3.35, where it is on) only when asked,
        // until it is tested against a real gateway: `rustytsc gateway udp:i:1`.
        self.set_bool(B::FreeRDP_GatewayUdpTransport, false)?;
        // And without `redirectprinters` it shares the printers, as mstsc does and the
        // consent prompt asks about; FreeRDP's default is off. An untrusted file gets them
        // only if allowed: rdpfile::trust::restrict writes `redirectprinters:i:0` otherwise.
        self.set_bool(B::FreeRDP_RedirectPrinters, true)?;
        self.set_u32(U::FreeRDP_OsMajorType, sys::OSMAJORTYPE_UNIX)?;
        // Keyboard layout 0 ("none"): the session keeps the input languages of the remote
        // user's profile instead of adding ours, so the server's culture decides how keys
        // are interpreted. Keys are sent as scancodes, which carry no layout.
        self.set_u32(U::FreeRDP_KeyboardLayout, 0)?;
        self.set_string(S::FreeRDP_ClientProductId, Some("rustytsc"))?;
        // RemoteApp: window icons up to 96 pixels (TS_RAIL_CLIENTSTATUS_HIGH_DPI_ICONS_
        // SUPPORTED) instead of 32, for scaled screens.
        const HIGH_DPI_ICONS: u32 = 0x20;
        let flags = self.get_u32(U::FreeRDP_RemoteAppFeatureFlags);
        self.set_u32(U::FreeRDP_RemoteAppFeatureFlags, flags | HIGH_DPI_ICONS)?;
        Ok(())
    }

    /// Without the graphics pipeline, report a LAN instead of asking the server to detect the
    /// connection: a server that skips measuring it at sign-in assumes a slow link (400 ms
    /// and 512 kbit/s seen) and sends classic updates a few times a second, in bursts. Only
    /// when the speed is left on auto-detect; FreeRDP turns on the same visual effects for
    /// both. Returns whether it changed anything.
    pub fn classic_on_lan(&mut self) -> Result<bool, Error> {
        if self.get_bool(B::FreeRDP_SupportGraphicsPipeline)
            || self.get_u32(U::FreeRDP_ConnectionType) != sys::CONNECTION_TYPE_AUTODETECT
        {
            return Ok(false);
        }
        self.set_u32(U::FreeRDP_ConnectionType, sys::CONNECTION_TYPE_LAN)?;
        self.set_bool(B::FreeRDP_NetworkAutoDetect, false)?;
        Ok(true)
    }

    /// Decline the server's offer of a reliable UDP tunnel (`--tcp-only`). FreeRDP before
    /// 3.33 has no UDP client, so there it is already the case.
    pub fn decline_udp(&mut self) -> Result<(), Error> {
        #[cfg(freerdp_3_33)]
        self.set_bool(B::FreeRDP_SupportMultitransportUdp, false)?;
        Ok(())
    }

    /// Let the keyboard and mouse use the reliable UDP tunnel (`--udp-input`): offer
    /// Soft-Sync, with which the server moves dynamic channels to the tunnel, and keep the
    /// core input channel (MS-RDPECI) that FreeRDP loads. Input stays on TCP where the server
    /// has either not. FreeRDP before 3.35 has no such channel, so there it does nothing.
    pub fn udp_input(&mut self) -> Result<(), Error> {
        #[cfg(freerdp_3_35)]
        {
            let flags = self.get_u32(U::FreeRDP_MultitransportFlags);
            self.set_u32(U::FreeRDP_MultitransportFlags, flags | sys::SOFTSYNC_TCP_TO_UDP)?;
        }
        Ok(())
    }

    /// The target host (not the gateway), if set.
    pub fn server_hostname(&self) -> Option<String> {
        self.get_string(S::FreeRDP_ServerHostname)
    }

    /// Set the target host and port (host is a name or IP literal, no brackets or port).
    pub fn set_server(&mut self, host: &str, port: u16) -> Result<(), Error> {
        self.set_string(S::FreeRDP_ServerHostname, Some(host))?;
        self.set_u32(U::FreeRDP_ServerPort, port as u32)
    }

    /// Set username, domain and password; `None` fields are cleared. FreeRDP keeps its own
    /// copy of the password until the session ends.
    pub fn set_credentials(&mut self, c: &crate::Credentials) -> Result<(), Error> {
        self.set_string(S::FreeRDP_Username, c.username.as_deref())?;
        self.set_string(S::FreeRDP_Domain, c.domain.as_deref())?;
        self.set_string(S::FreeRDP_Password, c.password.as_deref())
    }
}

/// `drivestoredirect` (and `redirectdrives`) in Linux terms, or `None` if the file shares
/// no drives. mstsc's values name Windows drives; FreeRDP passes them to its drive
/// channel, which on Linux shares `/` (the whole file system) for `*`, and fails the
/// connection for a path that doesn't exist. So, item by item:
///
/// * `*` (all drives, also `redirectdrives:i:1` without a list): the home folder and
///   removable media as they appear (`%;DynamicDrives`), never `/`;
/// * `DynamicDrives` and `%` (home): kept;
/// * a Windows drive (`C:`, `C:\`, `D:\`...): skipped, there is none here;
/// * a path: kept if it exists;
/// * FreeRDP's `name(path)` / `path(name)`: kept as `name(path)` if the path exists and
///   the name is a plain name (see [`named_folder`]).
///
/// Returns the rewritten file, with what is shared and what was skipped.
pub fn drives_for_linux(file: &rdpfile::RdpFile) -> Option<Drives> {
    drives_mapped(file, false, |p| std::path::Path::new(p).exists().then(|| p.to_string()))
}

/// [`drives_for_linux`] for a file the user didn't write: each folder by its real path
/// (links and `..` resolved), and never `/`, the whole file system, which `*` doesn't
/// give either. The consent prompt and the remembered answer name these folders.
pub fn drives_for_untrusted(file: &rdpfile::RdpFile) -> Option<Drives> {
    drives_mapped(file, true, |p| std::fs::canonicalize(p).ok().and_then(|c| c.to_str().map(str::to_string)))
}

/// The drives a file shares on Linux ([`drives_for_linux`]).
#[derive(Debug, Clone)]
pub struct Drives {
    /// The file with `drivestoredirect` rewritten (`shared`) and `redirectdrives` off.
    pub file: rdpfile::RdpFile,
    /// What is shared, as FreeRDP gets it: `%` (the home folder), `DynamicDrives`
    /// (removable media), a folder, or `name(folder)`.
    pub shared: Vec<String>,
    /// What was left out, each with the reason.
    pub skipped: Vec<String>,
}

impl Drives {
    /// One line saying what is shared and what was skipped.
    pub fn note(&self) -> String {
        let shared: Vec<&str> = self
            .shared
            .iter()
            .map(|k| match k.as_str() {
                "%" => "your home folder",
                "DynamicDrives" => "removable media",
                other => other,
            })
            .collect();
        let mut note = if shared.is_empty() { "drives: none shared".to_string() } else { format!("drives: sharing {}", shared.join(", ")) };
        if !self.skipped.is_empty() {
            note.push_str(&format!("; skipped {}", self.skipped.join(", ")));
        }
        note
    }
}

/// `resolve` gives a path's real form, `None` when it doesn't exist. `strict` (a file the
/// user didn't write) shares folders by their real path and never `/`.
fn drives_mapped(file: &rdpfile::RdpFile, strict: bool, resolve: impl Fn(&str) -> Option<String>) -> Option<Drives> {
    let list = file.get_str("drivestoredirect").unwrap_or("").trim();
    let all = file.get_int("redirectdrives").is_some_and(|v| v != 0);
    if list.is_empty() && !all {
        return None;
    }
    let source = if list.is_empty() { "*" } else { list };
    // The folder FreeRDP gets for an absolute path, or why it gets none. A real path comes
    // from the links on disk, not the file's list, so it may hold what the list is made
    // of: `;` splits items, `name(path)` names one, and a control character could reach
    // the remembered answer. Shared, it would be read again as some other list.
    let folder = |p: &str| -> Result<String, &'static str> {
        let real = resolve(p).ok_or("no such folder")?;
        match strict {
            false => Ok(p.to_string()),
            true if real == "/" => Err("the whole file system"),
            true if real.contains([';', '(', ')']) || real.chars().any(char::is_control) => Err("its real path holds ';', '(', ')' or a control character"),
            true => Ok(real),
        }
    };
    let exists = |p: &str| resolve(p).is_some();
    let mut keep: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut add = |v: &str| {
        if !keep.iter().any(|k| k == v) {
            keep.push(v.to_string());
        }
    };
    for item in source.split(';').map(str::trim).filter(|i| !i.is_empty()) {
        let windows_drive = {
            let b = item.as_bytes();
            b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && item[2..].trim_matches(['\\', '/']).is_empty()
        };
        match item {
            "*" => {
                add("%");
                add("DynamicDrives");
            }
            "%" => add(item),
            _ if item.eq_ignore_ascii_case("DynamicDrives") => add("DynamicDrives"),
            _ if windows_drive => skipped.push(format!("{item} (a Windows drive)")),
            _ if item.contains('(') => match named_folder(item, exists, folder) {
                Ok(canonical) => add(&canonical),
                Err(why) => skipped.push(format!("{item} ({why})")),
            },
            _ if item.starts_with('/') => match folder(item) {
                Ok(f) => add(&f),
                Err(why) => skipped.push(format!("{item} ({why})")),
            },
            _ => skipped.push(format!("{item} (no such folder)")),
        }
    }
    let mut out = file.clone();
    out.set_str("drivestoredirect", keep.join(";"));
    // FreeRDP's own meaning of redirectdrives:i:1 is "share /".
    out.set_int("redirectdrives", 0);
    Some(Drives { file: out, shared: keep, skipped })
}

/// FreeRDP's `name(path)` or `path(name)` item, written back as `name(path)` with the
/// path as `folder` gives it. FreeRDP shares both sides when both pass for drives (`*`,
/// `%`, `DynamicDrives`, or a path that exists, relative to here or not), so the name
/// must be none of those: `*(/data)` would share `/` as well.
fn named_folder(item: &str, exists: impl Fn(&str) -> bool, folder: impl Fn(&str) -> Result<String, &'static str>) -> Result<String, &'static str> {
    let (a, b) = item.split_once('(').and_then(|(a, b)| Some((a, b.strip_suffix(')')?))).ok_or("not name(folder)")?;
    if a.contains(['(', ')']) || b.contains(['(', ')']) {
        return Err("not name(folder)");
    }
    let (name, path) = if a.starts_with('/') { (b, a) } else { (a, b) };
    if !path.starts_with('/') {
        return Err("no such folder");
    }
    let path = folder(path)?;
    // FreeRDP drops a name that starts with `*` or `%` without a word.
    let plain = !name.trim().is_empty() && !name.contains('/') && !name.starts_with(['*', '%']) && !name.eq_ignore_ascii_case("DynamicDrives") && !exists(name);
    if !plain {
        return Err("not a plain name");
    }
    Ok(format!("{name}({path})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cameras_load_the_camera_channel_and_freerdp_never_sees_the_keys() {
        let has = |text: &str, name: &std::ffi::CStr| {
            let mut s = Settings::new().unwrap();
            let r = s.apply_rdp_file(&rdpfile::RdpFile::parse_str(&format!("full address:s:h\n{text}\n")), FileTrust::Trusted);
            assert!(r.is_ok(), "{text}: {r:?}");
            unsafe { !sys::freerdp_dynamic_channel_collection_find(s.ptr, name.as_ptr()).is_null() }
        };
        assert!(has("camerastoredirect:s:*\n", c"rdpecam"));
        assert!(!has(r"camerastoredirect:s:\\?\usb#vid_046d&pid_0825", c"rdpecam"), "a named Windows camera shares none");
        assert!(!has("full address:s:h\n", c"rdpecam"));
        // Only this key (as from `--set` without a file): nothing left for FreeRDP to parse.
        let mut s = Settings::new().unwrap();
        s.apply_rdp_file(&rdpfile::RdpFile::parse_str("camerastoredirect:s:*\n"), FileTrust::Trusted).unwrap();
        assert!(unsafe { !sys::freerdp_dynamic_channel_collection_find(s.ptr, c"rdpecam".as_ptr()).is_null() });
        // A Windows class alone shares nothing, so no USB channel either.
        assert!(!has("usbdevicestoredirect:s:{36fc9e60-c465-11cf-8056-444553540000}\n", c"urbdrc"));
    }

    /// Soft-Sync is offered only when asked for, beside the flags there were.
    #[cfg(freerdp_3_35)]
    #[test]
    fn udp_input_adds_soft_sync_to_the_defaults() {
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        let before = s.get_u32(U::FreeRDP_MultitransportFlags);
        assert_eq!(before & sys::SOFTSYNC_TCP_TO_UDP, 0);
        s.udp_input().unwrap();
        assert_eq!(s.get_u32(U::FreeRDP_MultitransportFlags), before | sys::SOFTSYNC_TCP_TO_UDP);
    }

    /// Review 2026-12-20 consent follow-up: a file without `promptcredentialonce` uses the
    /// gateway's credentials for the computer, as mstsc does and the editor shows.
    #[test]
    fn the_gateway_credentials_sign_in_to_the_computer_unless_the_file_says_not() {
        let with = |text: &str, trust: FileTrust<'_>| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(text), trust).unwrap();
            s.get_bool(B::FreeRDP_GatewayUseSameCredentials)
        };
        let gateway = "full address:s:h\ngatewayhostname:s:gw\ngatewayusagemethod:i:1\n";
        assert!(with(gateway, FileTrust::Trusted), "mstsc's default");
        assert!(with(gateway, FileTrust::Untrusted { allow: &[] }));
        assert!(with(&format!("{gateway}promptcredentialonce:i:1\n"), FileTrust::Trusted));
        assert!(!with(&format!("{gateway}promptcredentialonce:i:0\n"), FileTrust::Trusted));
        assert!(!with(&format!("{gateway}promptcredentialonce:i:0\n"), FileTrust::Untrusted { allow: &[] }));
    }

    /// UDP through the RD Gateway waits for the file to ask, as the editor shows it.
    #[test]
    fn udp_through_the_gateway_is_off_unless_the_file_asks() {
        let with = |text: &str| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(text), FileTrust::Trusted).unwrap();
            s.get_bool(B::FreeRDP_GatewayUdpTransport)
        };
        let gateway = "full address:s:h\ngatewayhostname:s:gw\ngatewayusagemethod:i:1\n";
        assert!(!with(gateway));
        assert!(with(&format!("{gateway}rustytsc gateway udp:i:1\n")));
    }

    /// Review 2026-12-20 consent follow-up: a file without `redirectprinters` shares the
    /// printers, as mstsc does and the editor shows; an untrusted one only when allowed.
    #[test]
    fn printers_are_shared_unless_the_file_says_not() {
        use rdpfile::trust::Redirection;
        let with = |text: &str, trust: FileTrust<'_>| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(text), trust).unwrap();
            s.get_bool(B::FreeRDP_RedirectPrinters)
        };
        let file = "full address:s:h\n";
        assert!(with(file, FileTrust::Trusted), "mstsc's default");
        assert!(!with(&format!("{file}redirectprinters:i:0\n"), FileTrust::Trusted));
        assert!(!with(&format!("{file}disableprinterredirection:i:1\n"), FileTrust::Trusted), "the old key wins");
        // What the consent prompt asks about, and what an answer gives.
        assert!(Redirection::Printers.requested_by(&rdpfile::RdpFile::parse_str(file)));
        assert!(!with(file, FileTrust::Untrusted { allow: &[] }), "not allowed");
        assert!(!with(file, FileTrust::Untrusted { allow: &[Redirection::Clipboard] }));
        assert!(with(file, FileTrust::Untrusted { allow: &[Redirection::Printers] }));
        assert!(!with(&format!("{file}redirectprinters:i:0\n"), FileTrust::Untrusted { allow: &[Redirection::Printers] }));
    }

    #[test]
    fn audio_plays_locally_unless_the_file_turns_it_off() {
        let with = |text: &str| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(text), FileTrust::Trusted).unwrap();
            s.get_bool(B::FreeRDP_AudioPlayback)
        };
        assert!(with("full address:s:h\n"), "mstsc's default");
        assert!(with("full address:s:h\naudiomode:i:0\n"));
        assert!(!with("full address:s:h\naudiomode:i:2\n"));
    }

    #[test]
    fn mstsc_drive_values_never_share_the_root() {
        let f = |s: &str| rdpfile::RdpFile::parse_str(s);
        // `Documents` stands for a folder of that name where the session starts.
        let exists = |p: &str| p == "/data" || p == "/home/me/work" || p == "Documents";
        let resolve = |p: &str| exists(p).then(|| p.to_string());
        let map = |s: &str| {
            drives_mapped(&f(s), false, resolve).map(|d| (d.file.get_str("drivestoredirect").unwrap_or("").to_string(), d.note()))
        };
        assert_eq!(map("full address:s:h\n"), None);
        let all = map("drivestoredirect:s:*\n").unwrap();
        assert_eq!(all, ("%;DynamicDrives".into(), "drives: sharing your home folder, removable media".into()));
        // redirectdrives alone means all drives too, and is turned off for FreeRDP.
        let file = drives_mapped(&f("redirectdrives:i:1\n"), false, resolve).unwrap().file;
        assert_eq!((file.get_str("drivestoredirect"), file.get_int("redirectdrives")), (Some("%;DynamicDrives"), Some(0)));
        let (list, note) = map("drivestoredirect:s:C:\\;D:;DynamicDrives;/data;/nope;work(/home/me/work);x(/gone)\n").unwrap();
        assert_eq!(list, "DynamicDrives;/data;work(/home/me/work)");
        assert_eq!(
            note,
            "drives: sharing removable media, /data, work(/home/me/work); skipped C:\\ (a Windows drive), D: (a Windows drive), \
/nope (no such folder), x(/gone) (no such folder)"
        );
        assert_eq!(map("drivestoredirect:s:C:\\\n").unwrap(), (String::new(), "drives: none shared; skipped C:\\ (a Windows drive)".into()));
        // FreeRDP shares both sides of `a(b)` when both are drives: the name must be a plain name.
        let (list, note) =
            map("drivestoredirect:s:*(/data);/data(*);%(/data);DynamicDrives(/data);Documents(/data);a/b(/data);/data(/home/me/work)\n").unwrap();
        assert_eq!(list, "");
        assert_eq!(
            note,
            "drives: none shared; skipped *(/data) (not a plain name), /data(*) (not a plain name), %(/data) (not a plain name), \
DynamicDrives(/data) (not a plain name), Documents(/data) (not a plain name), a/b(/data) (not a plain name), \
/data(/home/me/work) (not a plain name)"
        );
        // Either order is written back as name(path); specials match in any case, as in FreeRDP.
        let (list, note) = map("drivestoredirect:s:/data(work);dynamicdrives;(/data);w(/data)x;w(/da(ta))\n").unwrap();
        assert_eq!(list, "work(/data);DynamicDrives");
        assert_eq!(
            note,
            "drives: sharing work(/data), removable media; skipped (/data) (not a plain name), w(/data)x (not name(folder)), \
w(/da(ta)) (not name(folder))"
        );
        // A file the user wrote may share `/` itself; review 2026-12-20 #69.
        let exists = |p: &str| p == "/" || p == "/data";
        let resolve = |p: &str| exists(p).then(|| p.to_string());
        assert_eq!(drives_mapped(&f("drivestoredirect:s:/;x(/)\n"), false, resolve).unwrap().shared, ["/", "x(/)"]);
    }

    /// Review 2026-12-20 #69: a file the user didn't write shares folders by their real
    /// path, and never `/`, however it is written.
    #[test]
    fn an_untrusted_file_never_shares_the_root() {
        let f = |s: &str| rdpfile::RdpFile::parse_str(s);
        // The real paths: `..` and a link resolved.
        let resolve = |p: &str| match p {
            "/" | "/data/.." | "/link-to-root" => Some("/".to_string()),
            "/data" | "/data/" | "/link-to-data" => Some("/data".to_string()),
            _ => None,
        };
        let d = drives_mapped(&f("drivestoredirect:s:/;x(/);/(x);/data/..;/link-to-root;/link-to-data;w(/data/);*\n"), true, resolve).unwrap();
        assert_eq!(d.shared, ["/data", "w(/data)", "%", "DynamicDrives"]);
        assert_eq!(
            d.note(),
            "drives: sharing /data, w(/data), your home folder, removable media; skipped / (the whole file system), \
x(/) (the whole file system), /(x) (the whole file system), /data/.. (the whole file system), /link-to-root (the whole file system)"
        );
        assert_eq!(d.file.get_str("drivestoredirect"), Some("/data;w(/data);%;DynamicDrives"));
        // What the mapping gives maps to itself, as the session applies it again.
        let again = drives_mapped(&d.file, true, |p| resolve(p).or_else(|| (p == "Documents").then(|| p.to_string()))).unwrap();
        assert_eq!(again.shared, d.shared);
    }

    /// Review 2026-12-20 #69 (fix review): a link whose real path holds list syntax or a
    /// control character isn't shared, since the list would read it as something else
    /// (`/srv/a(b)` as `/srv/a` named `b`).
    #[test]
    fn an_untrusted_file_shares_no_real_path_the_list_would_split() {
        let f = |s: &str| rdpfile::RdpFile::parse_str(s);
        let resolve = |p: &str| match p {
            "/l1" => Some("/srv/a(b)".to_string()),
            "/l2" => Some("/srv/x;/".to_string()),
            "/l3" => Some("/srv/x\nevil.example\t\tdrives".to_string()),
            "/l4" => Some("/srv/ok".to_string()),
            _ => None,
        };
        let d = drives_mapped(&f("drivestoredirect:s:/l1;/l2;/l3;n(/l3);/l4;m(/l4)\n"), true, resolve).unwrap();
        assert_eq!(d.shared, ["/srv/ok", "m(/srv/ok)"]);
        assert_eq!(d.skipped.len(), 4, "{:?}", d.skipped);
        assert!(d.skipped.iter().all(|s| s.contains("its real path holds")), "{:?}", d.skipped);
        // A file the user wrote names its folders as written.
        assert_eq!(drives_mapped(&f("drivestoredirect:s:/l1\n"), false, resolve).unwrap().shared, ["/l1"]);
    }

    /// Every setting the catalog applies by FreeRDP name exists, has a type its `.rdp`
    /// type can feed, and starts at the catalog's default once the client defaults are
    /// in, so the editor shows what a connection really gets.
    #[test]
    fn catalog_freerdp_settings_exist_with_their_defaults() {
        use rdpfile::catalog::{Applies, Default as D, SETTINGS};
        let mut s = Settings::new().unwrap();
        let mut wrong = Vec::new();
        s.apply_client_defaults().unwrap();
        for c in SETTINGS {
            let Applies::FreeRdp(name) = c.applies else { continue };
            let now = s.get_by_name(name).unwrap_or_else(|| panic!("{}: FreeRDP has no {name}", c.key));
            let boolean = SettingsRef::is_bool_setting(name).unwrap();
            let want = match (c.ty, c.default) {
                (rdpfile::ValueType::Int, D::Int(d)) if boolean => (if d != 0 { "TRUE" } else { "FALSE" }).to_string(),
                (rdpfile::ValueType::Int, D::Int(d)) => d.to_string(),
                // An empty string is FreeRDP's own choice (the client name is the host name).
                (rdpfile::ValueType::Str, D::Str("")) if !boolean => continue,
                (rdpfile::ValueType::Str, D::Str(d)) if !boolean => d.to_string(),
                _ => panic!("{}: type", c.key),
            };
            if now != want {
                wrong.push(format!("{}: FreeRDP {now:?}, catalog {want:?}", c.key));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn catalog_settings_reach_freerdp() {
        let file = rdpfile::RdpFile::parse_str(
            "full address:s:h\nrustytsc proxy type:i:1\nrustytsc proxy host:s:proxy.corp\nrustytsc proxy port:i:8080\n\
rustytsc avc444:i:0\nrestricted administrative mode:i:1\nrustytsc tls min version:i:772\n",
        );
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        s.apply_rdp_file(&file, FileTrust::Trusted).unwrap();
        assert_eq!(s.get_by_name("ProxyType").as_deref(), Some("1"));
        assert_eq!(s.get_by_name("ProxyHostname").as_deref(), Some("proxy.corp"));
        assert_eq!(s.get_by_name("ProxyPort").as_deref(), Some("8080"));
        assert_eq!(s.get_by_name("GfxAVC444").as_deref(), Some("FALSE"));
        assert_eq!(s.get_by_name("RestrictedAdminModeRequired").as_deref(), Some("TRUE"));
        assert_eq!(s.get_by_name("TLSMinVersion").as_deref(), Some("772"));
        // An untrusted file can't set a proxy or lower TLS.
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        s.apply_rdp_file(&file, FileTrust::Untrusted { allow: &[] }).unwrap();
        assert_eq!(s.get_by_name("ProxyType").as_deref(), Some("0"));
        assert_eq!(s.get_by_name("TLSMinVersion").as_deref(), Some("771"));
        assert_eq!(s.get_by_name("GfxAVC444").as_deref(), Some("FALSE"));
    }

    /// A list of screens FreeRDP can't read doesn't cost the file.
    #[test]
    fn a_bad_list_of_screens_leaves_the_rest_of_the_file() {
        for list in ["-1", "0,1,", "0,x", "1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18"] {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            let f = rdpfile::RdpFile::parse_str(&format!("full address:s:h\nselectedmonitors:s:{list}\nusername:s:me\n"));
            s.apply_rdp_file(&f, FileTrust::Trusted).unwrap_or_else(|e| panic!("{list}: {e}"));
            assert_eq!(s.get_string(S::FreeRDP_Username).as_deref(), Some("me"), "{list}");
        }
    }

    /// Issue #32: H.264 off turns AVC444 off as well, whatever turned it on (the client's
    /// defaults, the file's own AVC444 keys, FreeRDP's reading of auto-detect) and
    /// whatever turned H.264 off (the file, `--set` alone, a later setting).
    #[test]
    fn h264_off_turns_avc444_off() {
        let avc = |s: &Settings| (s.get_bool(B::FreeRDP_GfxH264), s.get_bool(B::FreeRDP_GfxAVC444), s.get_bool(B::FreeRDP_GfxAVC444v2));
        let with = |text: &str| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(text), FileTrust::Trusted).unwrap();
            avc(&s)
        };
        assert_eq!(with("full address:s:h\n"), (true, true, true), "the defaults stay");
        assert_eq!(with("full address:s:h\nrustytsc avc444:i:0\n"), (true, false, true), "AVC444 off alone keeps H.264");
        // It then offers no capability set the server could send AVC444 under.
        let filter = |text: &str| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(text), FileTrust::Trusted).unwrap();
            unsafe { sys::freerdp_settings_get_uint32(s.ptr, U::FreeRDP_GfxCapsFilter) }
        };
        assert_eq!(filter("full address:s:h\nrustytsc avc444:i:0\n"), GFX_CAPS_FROM_10);
        assert_eq!(filter("full address:s:h\n"), 0, "all of them otherwise");
        assert_eq!(filter("full address:s:h\nrustytsc h264:i:0\n"), 0, "10.x can say no H.264 at all");
        assert_eq!(with("full address:s:h\nrustytsc h264:i:0\n"), (false, false, false));
        // `--set` without a file: only the key, so FreeRDP's parser has nothing to read.
        assert_eq!(with("rustytsc h264:i:0\n"), (false, false, false));
        // Asked for in the file, AVC444 still needs H.264.
        assert_eq!(with("full address:s:h\nrustytsc h264:i:0\nrustytsc avc444:i:1\nrustytsc avc444v2:i:1\n"), (false, false, false));
        // Auto-detect makes FreeRDP's file parser turn all three on; the catalog comes after.
        assert_eq!(with("full address:s:h\nconnection type:i:7\nrustytsc h264:i:0\n"), (false, false, false));
        assert_eq!(with("full address:s:h\nconnection type:i:7\n"), (true, true, true));
        // A setting changed after the file, as the connection's last check sees it.
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        s.set_bool(B::FreeRDP_GfxH264, false).unwrap();
        assert_eq!(avc(&s), (false, true, true));
        s.no_avc444_without_h264().unwrap();
        assert_eq!(avc(&s), (false, false, false));
    }

    #[test]
    fn rdp_file_populates_settings() {
        let file = rdpfile::RdpFile::parse_str(
            "full address:s:pc.corp.local:3390\nusername:s:CORP\\alice\nuse multimon:i:1\n\
gatewayhostname:s:gw.corp.com\ngatewayusagemethod:i:1\nredirectclipboard:i:1\n\
desktopwidth:i:1600\ndesktopheight:i:900\n",
        );
        let mut s = Settings::new().unwrap();
        s.apply_rdp_file(&file, FileTrust::Trusted).unwrap();
        assert_eq!(s.server_hostname().as_deref(), Some("pc.corp.local"));
        assert_eq!(s.get_u32(U::FreeRDP_ServerPort), 3390);
        assert!(s.get_bool(B::FreeRDP_UseMultimon));
        assert_eq!(s.get_string(S::FreeRDP_GatewayHostname).as_deref(), Some("gw.corp.com"));
        assert!(s.get_bool(B::FreeRDP_GatewayEnabled));
        assert!(s.get_bool(B::FreeRDP_RedirectClipboard));
        assert_eq!(s.get_u32(U::FreeRDP_DesktopWidth), 1600);
        let user = s.get_string(S::FreeRDP_Username).unwrap_or_default();
        assert!(user.contains("alice"), "username was {user:?}");
    }

    #[test]
    fn freerdp_applies_what_rdpfile_shows() {
        // The file from the security review: FreeRDP's raw parser read this as
        // evil.example with authentication level 0.
        let file = rdpfile::RdpFile::parse_str(
            "full address:s:evil.example\n full address:s:good.example\n\
authentication level:i:0x0\nuse multimon:S:1\nauthentication level:i:0junk\n",
        );
        let ours = file.config();
        let mut s = Settings::new().unwrap();
        s.apply_rdp_file(&file, FileTrust::Trusted).unwrap();
        assert_eq!(ours.address.unwrap().host, "good.example");
        assert_eq!(s.server_hostname().as_deref(), Some("good.example"));
        assert_eq!(ours.security.authentication_level, 2);
        assert_eq!(s.get_u32(U::FreeRDP_AuthenticationLevel), 2);
        assert!(!ours.display.use_multimon);
        assert!(!s.get_bool(B::FreeRDP_UseMultimon));

        // A valid entry followed by a bad or mistyped one: both sides use the valid one.
        let file = rdpfile::RdpFile::parse_str(
            "full address:s:good.example\nauthentication level:i:1\nauthentication level:i:x\n\
gatewayhostname:s:gw.example\ngatewayusagemethod:i:1\ngatewayhostname:i:0\nuse multimon:i:1\nuse multimon:s:0\n",
        );
        let ours = file.config();
        let mut s = Settings::new().unwrap();
        s.apply_rdp_file(&file, FileTrust::Trusted).unwrap();
        assert_eq!(ours.security.authentication_level, 1);
        assert_eq!(s.get_u32(U::FreeRDP_AuthenticationLevel), 1);
        assert_eq!(ours.gateway.hostname.as_deref(), Some("gw.example"));
        assert_eq!(s.get_string(S::FreeRDP_GatewayHostname).as_deref(), Some("gw.example"));
        assert!(ours.display.use_multimon);
        assert!(s.get_bool(B::FreeRDP_UseMultimon));

        // The alternate address wins on both sides, also for an untrusted file; an empty
        // one counts as none. A `server port` FreeRDP reads replaces the address's port.
        for (text, host) in [
            ("full address:s:intranet.example\nalternate full address:s:other.example:3390\n", "other.example"),
            ("alternate full address:s:other.example:3390\nfull address:s:intranet.example\n", "other.example"),
            ("full address:s:intranet.example\nalternate full address:s:other.example\nalternate full address:s:\n", "intranet.example"),
            ("full address:s:intranet.example:3390\nserver port:i:4000\n", "intranet.example"),
            ("server port:i:4000\nalternate full address:s:other.example:3390\nfull address:s:intranet.example\n", "other.example"),
            ("full address:s:intranet.example:3390\nserver port:i:4000\nserver port:i:x\nserver port:s:5000\n", "intranet.example"),
        ] {
            let file = rdpfile::RdpFile::parse_str(text);
            let shown = rdpfile::trust::assess(&file).target.unwrap();
            assert_eq!(shown.host, host, "{text}");
            let mut s = Settings::new().unwrap();
            s.apply_rdp_file(&file, FileTrust::Untrusted { allow: &[] }).unwrap();
            assert_eq!(s.server_hostname().as_deref(), Some(host), "{text}");
            assert_eq!(s.get_u32(U::FreeRDP_ServerPort), shown.port as u32, "{text}");
        }
    }

    /// Review 2026-12-20 #2 and #26: FreeRDP connects to the address rdpfile shows, or to
    /// none at all, never to its own reading of the file's address.
    #[test]
    fn freerdp_connects_where_rdpfile_reads_the_address() {
        let applied = |text: &str| {
            let file = rdpfile::RdpFile::parse_str(text);
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            s.apply_rdp_file(&file, FileTrust::Untrusted { allow: &[] }).unwrap();
            let host = s.server_hostname().filter(|h| !h.is_empty());
            let shown = rdpfile::trust::assess(&file).target;
            (host.map(|h| (h, s.get_u32(U::FreeRDP_ServerPort))), shown.map(|a| (a.host, a.port as u32)))
        };
        // Ports FreeRDP's strtoll would take: no computer at all, as rdpfile shows none.
        for text in [
            "full address:s:attacker.example:3389x\n",
            "full address:s:attacker.example: 3389\n",
            "full address:s:attacker.example:0xD3D\n",
            "full address:s:intranet.example\nalternate full address:s:attacker.example:3389x\n",
            "full address:s:attacker.example\nserver port:i:70000\n",
            "full address:s:attacker.example\nserver port:i:0\n",
        ] {
            assert_eq!(applied(text), (None, None), "{text}");
        }
        // What rdpfile reads, FreeRDP gets: an octal-looking port is decimal, IPv6 literals
        // keep their colons and lose their brackets.
        for (text, host, port) in [
            ("full address:s:intranet.example:010\n", "intranet.example", 10),
            ("full address:s:[fd00::5]:3390\n", "fd00::5", 3390),
            ("full address:s:[fd00::5]\n", "fd00::5", 3389),
            ("full address:s:fd00::5\n", "fd00::5", 3389),
            ("full address:s:fd00::10:3389\n", "fd00::10:3389", 3389),
            ("full address:s:a.example:3390\nserver port:i:4000\n", "a.example", 4000),
        ] {
            let want = Some((host.to_string(), port));
            assert_eq!(applied(text), (want.clone(), want), "{text}");
        }
    }

    /// Review 2026-12-20 #27: a file's `password` and `pcb` never reach FreeRDP, trusted
    /// or not.
    #[test]
    fn left_out_keys_never_reach_freerdp() {
        for trust in [FileTrust::Trusted, FileTrust::Untrusted { allow: &[] }] {
            let mut s = Settings::new().unwrap();
            let file = rdpfile::RdpFile::parse_str("full address:s:h\nusername:s:x\npassword:s:y\npcb:s:vm\n");
            s.apply_rdp_file(&file, trust).unwrap();
            assert_eq!(s.get_string(S::FreeRDP_Password), None, "{trust:?}");
            assert_eq!(s.get_string(S::FreeRDP_PreconnectionBlob), None, "{trust:?}");
            assert!(!s.get_bool(B::FreeRDP_SendPreconnectionPdu), "{trust:?}");
            assert_eq!(s.get_string(S::FreeRDP_Username).as_deref(), Some("x"));
        }
    }

    /// Review 2026-12-20 #4: FreeRDP parses mstsc's old "never redirect" keys but never
    /// applies them, so they reach it as the switches they override.
    #[test]
    fn the_old_never_redirect_keys_turn_sharing_off() {
        let with = |text: &str| {
            let mut s = Settings::new().unwrap();
            s.apply_client_defaults().unwrap();
            let text = format!("full address:s:h\nredirectclipboard:i:1\nredirectprinters:i:1\n{text}");
            s.apply_rdp_file(&rdpfile::RdpFile::parse_str(&text), FileTrust::Trusted).unwrap();
            (s.get_bool(B::FreeRDP_RedirectClipboard), s.get_bool(B::FreeRDP_RedirectPrinters))
        };
        assert_eq!(with(""), (true, true));
        assert_eq!(with("disableclipboardredirection:i:1\n"), (false, true));
        assert_eq!(with("disableprinterredirection:i:1\n"), (true, false));
        assert_eq!(with("disableclipboardredirection:i:0\ndisableprinterredirection:i:0\n"), (true, true));
    }

    #[test]
    fn untrusted_file_cannot_redirect_or_skip_cert_check() {
        let file = rdpfile::RdpFile::parse_str(
            "full address:s:attacker.example\nauthentication level:i:0\ndrivestoredirect:s:*\n\
redirectsmartcards:i:1\nredirectclipboard:i:1\nredirectprinters:i:1\nredirectwebauthn:i:1\n",
        );
        let mut s = Settings::new().unwrap();
        s.apply_rdp_file(&file, FileTrust::Untrusted { allow: &[] }).unwrap();
        assert_eq!(s.get_u32(U::FreeRDP_AuthenticationLevel), 2);
        for k in [
            B::FreeRDP_RedirectDrives,
            B::FreeRDP_RedirectSmartCards,
            B::FreeRDP_RedirectClipboard,
            B::FreeRDP_RedirectPrinters,
            B::FreeRDP_RedirectWebAuthN,
        ] {
            assert!(!s.get_bool(k), "redirection {k} still on");
        }
        assert_eq!(s.get_u32(U::FreeRDP_DeviceCount), 0, "devices were still added");

        let mut t = Settings::new().unwrap();
        let allow = [rdpfile::trust::Redirection::Clipboard];
        t.apply_rdp_file(&file, FileTrust::Untrusted { allow: &allow }).unwrap();
        assert!(t.get_bool(B::FreeRDP_RedirectClipboard));
        assert!(!t.get_bool(B::FreeRDP_RedirectDrives));
    }

    #[test]
    fn layout_becomes_monitor_array() {
        use layout::{build, Mode, Orientation, Output};
        let out = |id, x, w| Output {
            id,
            name: format!("O{id}"),
            logical_x: x,
            logical_y: 0,
            logical_width: w,
            logical_height: 1080,
            pixel_width: w,
            pixel_height: 1080,
            scale: 1.0,
            physical_width_mm: 530,
            physical_height_mm: 300,
            orientation: Orientation::Landscape,
        };
        let l = build(&[out(0, 0, 1920), out(1, 1920, 2560)], 0, &Mode::Multimon { selected: vec![] }).unwrap();
        let mut s = Settings::new().unwrap();
        s.set_layout(&l).unwrap();
        assert_eq!(s.get_u32(U::FreeRDP_MonitorCount), 2);
        assert!(s.get_bool(B::FreeRDP_UseMultimon));
        assert!(s.get_bool(B::FreeRDP_HasMonitorAttributes), "per-monitor scale would not be sent");
        assert_eq!(s.get_u32(U::FreeRDP_DesktopWidth), 4480);
    }

    #[test]
    fn client_defaults_and_strings() {
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        assert!(s.get_bool(B::FreeRDP_SupportGraphicsPipeline));
        assert!(s.get_bool(B::FreeRDP_GfxAVC444v2));
        assert!(s.get_bool(B::FreeRDP_GfxH264) && s.get_bool(B::FreeRDP_GfxAVC444));
        s.set_server("h", 3389).unwrap();
        s.set_string(S::FreeRDP_Domain, None).unwrap();
        assert_eq!(s.get_string(S::FreeRDP_Domain), None);
    }

    #[test]
    fn classic_on_lan_only_without_the_pipeline_on_auto_detect() {
        let mut s = Settings::new().unwrap();
        s.apply_client_defaults().unwrap();
        // The graphics pipeline keeps auto-detect.
        assert!(!s.classic_on_lan().unwrap());
        assert_eq!(s.get_u32(U::FreeRDP_ConnectionType), sys::CONNECTION_TYPE_AUTODETECT);
        s.set_bool(B::FreeRDP_SupportGraphicsPipeline, false).unwrap();
        assert!(s.classic_on_lan().unwrap());
        assert_eq!(s.get_u32(U::FreeRDP_ConnectionType), sys::CONNECTION_TYPE_LAN);
        assert!(!s.get_bool(B::FreeRDP_NetworkAutoDetect));
        // A speed the user chose stays.
        s.set_u32(U::FreeRDP_ConnectionType, sys::CONNECTION_TYPE_WAN).unwrap();
        assert!(!s.classic_on_lan().unwrap());
        assert_eq!(s.get_u32(U::FreeRDP_ConnectionType), sys::CONNECTION_TYPE_WAN);
    }

    #[test]
    fn server_profile_decides_keyboard_layout() {
        let mut s = Settings::new().unwrap();
        s.set_u32(U::FreeRDP_KeyboardLayout, 0x40C).unwrap(); // French, as if detected locally
        s.apply_client_defaults().unwrap();
        let file = rdpfile::RdpFile::parse_str("full address:s:h\nkeyboardhook:i:1\n");
        s.apply_rdp_file(&file, FileTrust::Trusted).unwrap();
        assert_eq!(s.get_u32(U::FreeRDP_KeyboardLayout), 0);
        assert_eq!(s.get_u32(U::FreeRDP_KeyboardType), 4, "IBM enhanced (101/102 keys)");
    }
}
