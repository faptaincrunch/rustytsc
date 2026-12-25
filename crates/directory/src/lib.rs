//! rustytsc's connections directory (docs/PLAN.md, "The app" §3): one encrypted file
//! holding a tree of groups and connections with their settings and passwords, opened by
//! a key in the desktop keyring or a password, with settings inherited down the tree.

pub mod crypto;
pub mod format;
pub mod import;
pub mod keyfile;
pub mod keyring;
pub mod resolve;
pub mod store;
pub mod tree;

pub use resolve::{Account, Origin};
pub use store::{default_path, DerivedPassword, Secrets, Store};
pub use tree::{Credentials, Directory, Kind, Node, NodeId, Value};

use std::path::{Path, PathBuf};

/// The file at `path`, refused (`Invalid`, naming `what` it should have been) when it is
/// larger than `cap` bytes, without reading more than that, or when it isn't a regular
/// file. The launcher reads the files it imports through it too.
pub fn read_capped(path: &Path, cap: u64, what: &str) -> Result<Vec<u8>, Error> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let io = |e| Error::Io(path.into(), e);
    let too_large = || Error::Invalid(format!("{}: too large to be {what} (over {} KiB)", path.display(), cap / 1024));
    // Opened without blocking: opening a FIFO (put in a file's place, in a folder someone
    // else controls) would otherwise wait for a writer, on the launcher's main thread.
    // The flag changes nothing for a regular file's reads.
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).map_err(io)?;
    let meta = f.metadata().map_err(io)?;
    if !meta.is_file() {
        return Err(Error::Invalid(format!("{}: not a file, so not {what}", path.display())));
    }
    let size = meta.len();
    if size > cap {
        return Err(too_large());
    }
    // Read through the cap, not the size: the file may grow meanwhile.
    let mut bytes = Vec::with_capacity(size as usize);
    f.take(cap + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 > cap {
        return Err(too_large());
    }
    Ok(bytes)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, #[source] std::io::Error),
    #[error("this isn't a rustytsc directory file")]
    NotADirectory,
    #[error("this directory was written by a newer rustytsc (format {0})")]
    UnsupportedVersion(u16),
    #[error("the directory file is cut short")]
    Truncated,
    #[error("the directory file is damaged: {0}")]
    Damaged(String),
    #[error("the directory file was changed or damaged: its contents don't match its checksum")]
    Tampered,
    #[error("the password is wrong")]
    WrongPassword,
    #[error("the directory needs its password")]
    NeedPassword,
    #[error("the keyring: {0}")]
    Keyring(String),
    #[error("the directory file changed on disk since it was opened")]
    ChangedOnDisk,
    #[error("the directory's password was changed elsewhere since it was opened here, so this version wasn't saved; open the directory again")]
    KeysChangedOnDisk,
    #[error("some of its older backups couldn't be checked or re-encrypted, so a password it had before may still open them (the directory itself was saved, and the next save tries again): {0}")]
    BackupsNotRekeyed(String),
    #[error("{0} already exists")]
    Exists(PathBuf),
    #[error("nothing in the directory is called {0:?}")]
    NotFound(String),
    #[error("more than one entry in the directory is called {0:?}")]
    Ambiguous(String),
    #[error("{0}")]
    Invalid(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A FIFO in a file's place is refused at once, not waited on for a writer (review
    /// 2026-12-20 #36, fix review).
    #[test]
    fn a_fifo_is_refused_without_waiting() {
        let t = store::tests::temp_dir("fifo");
        let p = t.join("x.rdp");
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let q = p.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_capped(&q, 1024, "an .rdp file").map(|_| ()));
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("read_capped waited on the FIFO");
        assert!(matches!(r, Err(Error::Invalid(ref m)) if m.contains("not a file")), "{r:?}");
        // A regular file still reads.
        let ok = t.join("ok.rdp");
        std::fs::write(&ok, b"full address:s:pc\r\n").unwrap();
        assert_eq!(read_capped(&ok, 1024, "an .rdp file").unwrap(), b"full address:s:pc\r\n");
        std::fs::remove_dir_all(&t).unwrap();
    }
}
