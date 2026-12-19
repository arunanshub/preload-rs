#![forbid(unsafe_code)]

use nix::fcntl::{PosixFadviseAdvice, posix_fadvise};
use orchestrator::{CachestatProbe, NoopResidencyProbe, ResidencyProbe};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use tempfile::TempDir;

const LEN: u64 = 1 << 20;

/// A file of `LEN` bytes, written and synced so its pages are cached. It
/// lives on the build disk: on tmpfs, pages never leave the cache.
fn cached_file() -> (TempDir, PathBuf, File) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("data");
    let mut file = File::create(&path).unwrap();
    file.write_all(&vec![1u8; LEN as usize]).unwrap();
    file.sync_all().unwrap();
    (dir, path, file)
}

#[test]
fn reports_resident_bytes_for_each_range() {
    let (_dir, path, _file) = cached_file();

    let resident = CachestatProbe
        .resident_bytes(
            &path,
            &[
                (0, LEN),
                (LEN / 2, LEN / 2),
                (0, 100),
                (LEN / 2, LEN),
                (0, 0),
            ],
        )
        .unwrap();

    // A partly covered page counts only the bytes asked for; a range past the
    // end of the file counts only what exists; an empty range counts nothing.
    assert_eq!(resident, vec![LEN, LEN / 2, 100, LEN / 2, 0]);
}

#[test]
fn dropped_pages_are_not_resident() {
    let (_dir, path, file) = cached_file();
    posix_fadvise(&file, 0, 0, PosixFadviseAdvice::POSIX_FADV_DONTNEED).unwrap();

    let resident = CachestatProbe.resident_bytes(&path, &[(0, LEN)]).unwrap();

    assert_eq!(resident, vec![0]);
}

#[test]
fn a_missing_file_is_an_error() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();

    let err = CachestatProbe
        .resident_bytes(&dir.path().join("missing"), &[(0, LEN)])
        .unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn the_noop_probe_is_unsupported() {
    let err = NoopResidencyProbe
        .resident_bytes(&PathBuf::from("/usr/bin/true"), &[(0, 1)])
        .unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
}
