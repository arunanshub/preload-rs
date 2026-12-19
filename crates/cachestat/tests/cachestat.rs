use cachestat::cachestat;
use nix::fcntl::{PosixFadviseAdvice, posix_fadvise};
use std::fs::File;
use std::io::Write;
use tempfile::TempDir;

/// 1 MiB: a whole number of pages for every page size Linux supports.
const LEN: u64 = 1 << 20;

/// A file of `LEN` bytes, written and synced, so its pages are cached and
/// clean. It lives on the build disk: on tmpfs, pages never leave the cache.
fn cached_file() -> (TempDir, File) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut file = File::create(dir.path().join("data")).unwrap();
    file.write_all(&vec![1u8; LEN as usize]).unwrap();
    file.sync_all().unwrap();
    (dir, file)
}

#[test]
fn counts_the_cached_pages_of_a_range() {
    let (_dir, file) = cached_file();

    let whole = cachestat(&file, 0, LEN).unwrap();
    let first_half = cachestat(&file, 0, LEN / 2).unwrap();
    let to_end = cachestat(&file, LEN / 2, 0).unwrap();

    assert!(whole.cache > 0, "{whole:?}");
    assert_eq!(whole.dirty, 0, "the file was synced");
    assert_eq!(first_half.cache * 2, whole.cache);
    assert_eq!(
        to_end.cache, first_half.cache,
        "a length of 0 runs to the end"
    );
}

#[test]
fn dropped_pages_are_no_longer_counted() {
    let (_dir, file) = cached_file();

    posix_fadvise(&file, 0, 0, PosixFadviseAdvice::POSIX_FADV_DONTNEED).unwrap();

    assert_eq!(cachestat(&file, 0, 0).unwrap().cache, 0);
}
