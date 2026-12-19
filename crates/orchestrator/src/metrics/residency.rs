#![forbid(unsafe_code)]

use std::io;
use std::path::Path;

/// Reports how much of a file is in the page cache.
pub trait ResidencyProbe: Send + Sync {
    /// For each `(offset, length)` range of `path`, the number of its bytes
    /// that are in the page cache.
    ///
    /// Returns an error of kind [`io::ErrorKind::Unsupported`] when the
    /// system cannot report residency at all, so callers can stop asking.
    fn resident_bytes(&self, path: &Path, ranges: &[(u64, u64)]) -> io::Result<Vec<u64>>;
}

/// Residency from `cachestat(2)`, which needs Linux 6.5 or newer.
#[derive(Debug, Clone, Copy, Default)]
pub struct CachestatProbe;

impl ResidencyProbe for CachestatProbe {
    fn resident_bytes(&self, path: &Path, ranges: &[(u64, u64)]) -> io::Result<Vec<u64>> {
        let file = crate::files::open_quietly(path)?;
        let page_size = procfs::page_size();
        ranges
            .iter()
            .map(|&(offset, length)| {
                // A length of 0 would mean "to the end of the file".
                if length == 0 {
                    return Ok(0);
                }
                let stat = cachestat::cachestat(&file, offset, length)?;
                Ok(stat.cache.saturating_mul(page_size).min(length))
            })
            .collect()
    }
}

/// For systems without a way to report residency.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopResidencyProbe;

impl ResidencyProbe for NoopResidencyProbe {
    fn resident_bytes(&self, _path: &Path, _ranges: &[(u64, u64)]) -> io::Result<Vec<u64>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "page cache residency is not measured",
        ))
    }
}
