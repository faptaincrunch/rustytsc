//! The keyring slot's wrapping key in the desktop keyring (the freedesktop Secret
//! Service), one entry per directory under its id. libsecret is loaded at run time, as
//! the session's `keyring.rs` does, so rustytsc runs where it is missing (the directory
//! then needs a password).

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use zeroize::Zeroizing;

use crate::crypto::KEY_LEN;
use crate::keyfile;
use crate::store::Secrets;

/// The desktop keyring.
pub struct Keyring;

impl Keyring {
    /// Whether libsecret can be loaded (a keyring service may still be missing).
    pub fn available() -> Result<(), String> {
        lib().map(drop).map_err(|e| e.clone())
    }
}

fn id_attr(id: &[u8; 16]) -> CString {
    CString::new(id.iter().map(|b| format!("{b:02x}")).collect::<String>()).expect("hex has no NUL")
}

/// Keep the key in a file too, if the user chose that. The keyring still has it.
fn keep(id: &[u8; 16], key: &[u8; KEY_LEN]) {
    if keyfile::on() {
        if let Err(e) = keyfile::write(&keyfile::folder(), id, key) {
            eprintln!("directory: couldn't keep its key in a file, so the keyring is asked again: {e}");
        }
    }
}

impl Secrets for Keyring {
    fn get(&self, id: &[u8; 16]) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, String> {
        // Kept in a file, if the user chose that: the keyring, and its prompt, aren't needed.
        if keyfile::on() {
            if let Some(key) = keyfile::read(&keyfile::folder(), id) {
                return Ok(Some(key));
            }
        }
        let lib = lib().map_err(|e| e.clone())?;
        let attr = id_attr(id);
        lib.unlock(&attr)?;
        let Some(hex) = lib.lookup(&attr)? else { return Ok(None) };
        let key = decode_key(hex.as_bytes()).ok_or("the keyring's entry for this directory isn't a key")?;
        keep(id, &key);
        Ok(Some(key))
    }

    fn put(&self, id: &[u8; 16], key: &[u8; KEY_LEN]) -> Result<(), String> {
        let lib = lib().map_err(|e| e.clone())?;
        let secret = encode_key(key);
        lib.store(&id_attr(id), c"rustytsc connections directory", &secret)?;
        keyfile::remove(&keyfile::folder(), id);
        keep(id, key);
        Ok(())
    }

    fn clear(&self, id: &[u8; 16]) -> Result<(), String> {
        keyfile::remove(&keyfile::folder(), id);
        lib().map_err(|e| e.clone())?.clear(&id_attr(id)).map(drop)
    }
}

// ---- libsecret, loaded at run time (as in the session's keyring.rs) -------------------

#[repr(C)]
struct SchemaAttribute {
    name: *const c_char,
    kind: c_int,
}

#[repr(C)]
struct Schema {
    name: *const c_char,
    flags: c_int,
    attributes: [SchemaAttribute; 32],
    reserved: c_int,
    reserved1: [*mut c_void; 7],
}

struct SyncSchema(Schema);
// Safety: read-only static data pointing at string literals.
unsafe impl Sync for SyncSchema {}

const SCHEMA_NAME: &CStr = c"io.github.hlalumiere.rustytsc.directory";
const DONT_MATCH_NAME: c_int = 1 << 1;

const fn schema(flags: c_int) -> Schema {
    const NONE: SchemaAttribute = SchemaAttribute { name: null(), kind: 0 };
    let mut attributes = [NONE; 32];
    attributes[0] = SchemaAttribute { name: c"id".as_ptr(), kind: 0 };
    Schema { name: SCHEMA_NAME.as_ptr(), flags, attributes, reserved: 0, reserved1: [null_mut(); 7] }
}

static SCHEMA: SyncSchema = SyncSchema(schema(0));
/// GNOME Keyring can't match `xdg:schema` while locked; unlock by the id alone.
static SEARCH_SCHEMA: SyncSchema = SyncSchema(schema(DONT_MATCH_NAME));

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

#[repr(C)]
struct GList {
    data: *mut c_void,
    next: *mut GList,
    prev: *mut GList,
}

const SEARCH_ALL: c_uint = 1 << 1;
const SEARCH_UNLOCK: c_uint = 1 << 2;

type Err = *mut *mut GError;
type SearchFn = unsafe extern "C" fn(*const Schema, c_uint, *mut c_void, Err, ...) -> *mut GList;
type LookupFn = unsafe extern "C" fn(*const Schema, *mut c_void, Err, ...) -> *mut c_char;
type StoreFn = unsafe extern "C" fn(*const Schema, *const c_char, *const c_char, *const c_char, *mut c_void, Err, ...) -> c_int;
type ClearFn = unsafe extern "C" fn(*const Schema, *mut c_void, Err, ...) -> c_int;

struct Lib {
    _lib: libloading::Library,
    search: SearchFn,
    lookup: LookupFn,
    store: StoreFn,
    clear: ClearFn,
    password_free: unsafe extern "C" fn(*mut c_char),
    object_unref: unsafe extern "C" fn(*mut c_void),
    list_free: unsafe extern "C" fn(*mut GList),
    error_free: unsafe extern "C" fn(*mut GError),
}

fn lib() -> Result<&'static Lib, &'static String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref()
}

fn load() -> Result<Lib, String> {
    // Safety: as in the session's keyring.rs: libsecret 0.19+'s and GLib's signatures.
    unsafe {
        let lib = libloading::Library::new("libsecret-1.so.0").map_err(|e| format!("libsecret isn't installed ({e})"))?;
        macro_rules! sym {
            ($name:literal) => {
                *lib.get($name).map_err(|e| format!("libsecret is too old ({e})"))?
            };
        }
        Ok(Lib {
            search: sym!(b"secret_password_search_sync\0"),
            lookup: sym!(b"secret_password_lookup_sync\0"),
            store: sym!(b"secret_password_store_sync\0"),
            clear: sym!(b"secret_password_clear_sync\0"),
            password_free: sym!(b"secret_password_free\0"),
            object_unref: sym!(b"g_object_unref\0"),
            list_free: sym!(b"g_list_free\0"),
            error_free: sym!(b"g_error_free\0"),
            _lib: lib,
        })
    }
}

impl Lib {
    fn take_error(&self, err: *mut GError) -> String {
        if err.is_null() {
            return "the keyring failed".into();
        }
        // Safety: a GError libsecret set, freed once here.
        unsafe {
            let msg = if (*err).message.is_null() { "the keyring failed".into() } else { CStr::from_ptr((*err).message).to_string_lossy().into_owned() };
            (self.error_free)(err);
            if msg.contains("org.freedesktop.secrets") {
                return format!("no keyring service runs (GNOME Keyring, KWallet or KeePassXC provide one): {msg}");
            }
            msg
        }
    }

    /// Unlock this directory's entry (which may ask for the keyring's password).
    fn unlock(&self, id: &CStr) -> Result<(), String> {
        let mut err: *mut GError = null_mut();
        // Safety: NULL-terminated name/value pairs; the returned list and its objects are ours.
        unsafe {
            let list = (self.search)(&SEARCH_SCHEMA.0, SEARCH_ALL | SEARCH_UNLOCK, null_mut(), &mut err, c"id".as_ptr(), id.as_ptr(), null::<c_char>());
            if !err.is_null() {
                return Err(self.take_error(err));
            }
            let mut node = list;
            while !node.is_null() {
                if !(*node).data.is_null() {
                    (self.object_unref)((*node).data);
                }
                node = (*node).next;
            }
            if !list.is_null() {
                (self.list_free)(list);
            }
        }
        Ok(())
    }

    /// The secret for this id, copied out; libsecret's copy is wiped.
    fn lookup(&self, id: &CStr) -> Result<Option<Zeroizing<String>>, String> {
        let mut err: *mut GError = null_mut();
        // Safety: as in `unlock`; the result is freed with secret_password_free.
        unsafe {
            let p = (self.lookup)(&SCHEMA.0, null_mut(), &mut err, c"id".as_ptr(), id.as_ptr(), null::<c_char>());
            if !err.is_null() {
                if !p.is_null() {
                    (self.password_free)(p);
                }
                return Err(self.take_error(err));
            }
            if p.is_null() {
                return Ok(None);
            }
            let s = CStr::from_ptr(p).to_str().ok().map(|s| Zeroizing::new(s.to_string()));
            (self.password_free)(p);
            Ok(s)
        }
    }

    fn store(&self, id: &CStr, label: &CStr, secret: &[u8]) -> Result<(), String> {
        let mut err: *mut GError = null_mut();
        // Safety: as in `unlock`; `secret` ends with its NUL.
        let ok = unsafe { (self.store)(&SCHEMA.0, null(), label.as_ptr(), secret.as_ptr().cast(), null_mut(), &mut err, c"id".as_ptr(), id.as_ptr(), null::<c_char>()) };
        if !err.is_null() || ok == 0 {
            return Err(self.take_error(err));
        }
        Ok(())
    }

    fn clear(&self, id: &CStr) -> Result<bool, String> {
        let mut err: *mut GError = null_mut();
        // Safety: as in `unlock`.
        let removed = unsafe { (self.clear)(&SCHEMA.0, null_mut(), &mut err, c"id".as_ptr(), id.as_ptr(), null::<c_char>()) };
        if !err.is_null() {
            return Err(self.take_error(err));
        }
        Ok(removed != 0)
    }
}

/// A key as the keyring keeps it: lower-case hex and a NUL, in one buffer sized up front
/// (no temporaries or regrowth leave copies behind) and wiped when dropped.
pub(crate) fn encode_key(key: &[u8; KEY_LEN]) -> Zeroizing<Vec<u8>> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = Zeroizing::new(Vec::with_capacity(KEY_LEN * 2 + 1));
    for &b in key {
        out.push(DIGITS[usize::from(b >> 4)]);
        out.push(DIGITS[usize::from(b & 15)]);
    }
    out.push(0);
    out
}

/// A key as the keyring keeps it, hex (any case): None if it isn't one. Works on bytes:
/// another program can store anything under the same attributes.
pub(crate) fn decode_key(hex: &[u8]) -> Option<Zeroizing<[u8; KEY_LEN]>> {
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    if hex.len() != KEY_LEN * 2 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    for (out, pair) in key.iter_mut().zip(hex.as_chunks::<2>().0.iter()) {
        *out = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(key)
}

#[cfg(test)]
mod decode_tests {
    use super::{decode_key, encode_key, KEY_LEN};

    #[test]
    fn a_key_is_written_as_hex_in_one_buffer_and_read_back() {
        let key: [u8; KEY_LEN] = std::array::from_fn(|i| (i * 37 + 5) as u8);
        let hex = encode_key(&key);
        assert_eq!(hex.len(), KEY_LEN * 2 + 1);
        assert_eq!(hex.capacity(), KEY_LEN * 2 + 1);
        assert_eq!(hex.last(), Some(&0));
        assert_eq!(*decode_key(&hex[..KEY_LEN * 2]).unwrap(), key);
    }

    #[test]
    fn a_keyring_entry_that_isnt_a_key_is_refused_not_a_panic() {
        let good = "0aF1".repeat(KEY_LEN / 2);
        assert_eq!(decode_key(good.as_bytes()).map(|k| k[..2].to_vec()), Some(vec![0x0a, 0xf1]));
        // Multi-byte characters where a hex digit should be, the right length in bytes.
        let odd = format!("é{}", "0".repeat(KEY_LEN * 2 - 2));
        assert_eq!(odd.len(), KEY_LEN * 2);
        assert!(decode_key(odd.as_bytes()).is_none());
        assert!(decode_key(b"00").is_none());
        assert!(decode_key("zz".repeat(KEY_LEN).as_bytes()).is_none());
    }
}
