#![forbid(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Open a file read-only without side effects: its access time is not
/// updated (`O_NOATIME`, so preload's reads don't make files look used), and
/// a terminal device never becomes the controlling terminal (`O_NOCTTY`).
pub(crate) fn open_quietly(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NOATIME)
        .open(path)
}
