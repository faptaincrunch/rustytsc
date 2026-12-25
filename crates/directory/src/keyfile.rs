//! The keyring slot's wrapping key kept in a file only the user can read, beside the
//! directory: with "Open without the keyring" on (off by default), the directory opens
//! without the desktop keyring, and so without its unlock prompt. Whoever can read the
//! user's files can then open the directory, passwords included.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use zeroize::Zeroizing;

use crate::crypto::KEY_LEN;
use crate::keyring::{decode_key, encode_key};

static ON: AtomicBool = AtomicBool::new(false);

/// Use key files from now on, or not. Off, any there are deleted.
pub fn set(on: bool) -> std::io::Result<()> {
    ON.store(on, Relaxed);
    if on {
        return Ok(());
    }
    match fs::remove_dir_all(folder()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

pub(crate) fn folder() -> PathBuf {
    crate::default_path().with_file_name("keys")
}

fn file(folder: &Path, id: &[u8; 16]) -> PathBuf {
    folder.join(id.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// The key kept for this directory. None if there is none, or if the file isn't the
/// user's alone (someone else may have put it there, or read it).
pub(crate) fn read(folder: &Path, id: &[u8; 16]) -> Option<Zeroizing<[u8; KEY_LEN]>> {
    let f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(file(folder, id)).ok()?;
    let m = f.metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    if !m.is_file() || m.mode() & 0o077 != 0 || m.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let mut hex = Zeroizing::new(Vec::with_capacity(KEY_LEN * 2 + 1));
    f.take(KEY_LEN as u64 * 2 + 1).read_to_end(&mut hex).ok()?;
    decode_key(&hex)
}

/// Keep `key`, through a new file renamed over any old one.
pub(crate) fn write(folder: &Path, id: &[u8; 16], key: &[u8; KEY_LEN]) -> std::io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let (path, new) = (file(folder, id), folder.join(format!("new-{}", std::process::id())));
    let _ = fs::remove_file(&new);
    let hex = encode_key(key);
    let done = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new).and_then(|mut f| {
        f.write_all(&hex[..KEY_LEN * 2])?;
        f.sync_all()?;
        fs::rename(&new, &path)
    });
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

pub(crate) fn remove(folder: &Path, id: &[u8; 16]) {
    let _ = fs::remove_file(file(folder, id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_key_is_kept_for_the_user_alone() {
        let dir = std::env::temp_dir().join(format!("rustytsc-keyfile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (id, key) = ([7u8; 16], [9u8; KEY_LEN]);
        assert!(read(&dir, &id).is_none());
        write(&dir, &id, &[1; KEY_LEN]).unwrap();
        write(&dir, &id, &key).unwrap();
        assert_eq!(*read(&dir, &id).unwrap(), key);
        assert!(read(&dir, &[8; 16]).is_none(), "another directory's");
        let path = file(&dir, &id);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "nothing left behind");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(read(&dir, &id).is_none(), "others could read it");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, "not a key").unwrap();
        assert!(read(&dir, &id).is_none());
        remove(&dir, &id);
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
