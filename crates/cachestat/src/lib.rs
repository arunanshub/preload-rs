//! A safe wrapper for `cachestat(2)` (Linux 6.5+), which reports how many
//! pages of a byte range of a file are in the page cache.
//!
//! No Rust binding exists yet (rustix lists it as not implemented; nix and
//! libc lack it), so this crate makes the raw system call. It holds the
//! workspace's only `unsafe` code: one block, below. Every other crate keeps
//! `#![forbid(unsafe_code)]`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::io;
use std::os::fd::{AsFd, AsRawFd};

/// Page counts for a byte range of a file. Each field is a number of pages,
/// as in `struct cachestat`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStat {
    /// Pages in the page cache.
    pub cache: u64,
    /// Cached pages that are dirty.
    pub dirty: u64,
    /// Cached pages marked for writeback.
    pub writeback: u64,
    /// Pages that were in the page cache and have been evicted.
    pub evicted: u64,
    /// Evicted pages whose return would indicate active use under memory
    /// pressure.
    pub recently_evicted: u64,
}

/// `struct cachestat_range` from `include/uapi/linux/mman.h`.
#[repr(C)]
struct RawRange {
    off: u64,
    len: u64,
}

/// `struct cachestat` from `include/uapi/linux/mman.h`.
#[repr(C)]
#[derive(Default)]
struct RawStat {
    nr_cache: u64,
    nr_dirty: u64,
    nr_writeback: u64,
    nr_evicted: u64,
    nr_recently_evicted: u64,
}

/// The system call number. It is 451 in the kernel's table for each of these
/// architectures (`arch/*/entry/syscalls/*.tbl`, and `scripts/syscall.tbl`
/// for arm64, riscv and loongarch). x32 and MIPS add an offset to every
/// number, so they, like any architecture not listed, get `Unsupported`.
#[cfg(all(
    target_os = "linux",
    any(
        all(target_arch = "x86_64", target_pointer_width = "64"),
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "powerpc64",
        target_arch = "s390x",
    )
))]
const SYS_CACHESTAT: Option<libc::c_long> = Some(451);

#[cfg(not(all(
    target_os = "linux",
    any(
        all(target_arch = "x86_64", target_pointer_width = "64"),
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "powerpc64",
        target_arch = "s390x",
    )
)))]
const SYS_CACHESTAT: Option<libc::c_long> = None;

/// Count the pages of `file` in `[offset, offset + len)` that are in the page
/// cache. A `len` of 0 means "to the end of the file".
///
/// Returns an error of kind [`io::ErrorKind::Unsupported`] when the kernel is
/// older than 6.5, a seccomp filter blocks the call, or the architecture is
/// not one this crate knows the system call number for.
pub fn cachestat(file: impl AsFd, offset: u64, len: u64) -> io::Result<CacheStat> {
    let Some(nr) = SYS_CACHESTAT else {
        return Err(unsupported());
    };
    let fd = file.as_fd();
    let range = RawRange { off: offset, len };
    let mut stat = RawStat::default();
    // SAFETY: `fd` is a file descriptor borrowed for the whole call. `range`
    // and `stat` are live, properly aligned `repr(C)` structs with the
    // layouts of `struct cachestat_range` and `struct cachestat`; the kernel
    // reads `range` and writes only `stat`. `flags` must be 0.
    let ret = unsafe {
        libc::syscall(
            nr,
            fd.as_raw_fd() as libc::c_uint,
            &range as *const RawRange,
            &mut stat as *mut RawStat,
            0 as libc::c_uint,
        )
    };
    if ret != 0 {
        return Err(map_error(io::Error::last_os_error()));
    }
    Ok(CacheStat {
        cache: stat.nr_cache,
        dirty: stat.nr_dirty,
        writeback: stat.nr_writeback,
        evicted: stat.nr_evicted,
        recently_evicted: stat.nr_recently_evicted,
    })
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "cachestat(2) is not available (it needs Linux 6.5 or newer)",
    )
}

/// `ENOSYS` means the kernel or a seccomp filter does not provide the call.
fn map_error(err: io::Error) -> io::Error {
    if err.raw_os_error() == Some(libc::ENOSYS) {
        unsupported()
    } else {
        err
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_system_call_is_unsupported() {
        let err = map_error(io::Error::from_raw_os_error(libc::ENOSYS));
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn other_errors_pass_through() {
        let err = map_error(io::Error::from_raw_os_error(libc::EBADF));
        assert_eq!(err.raw_os_error(), Some(libc::EBADF));
    }
}
