#![forbid(unsafe_code)]

//! Which pages of its file mappings a process has touched, read from
//! `/proc/<pid>/pagemap`.
//!
//! The pagemap file holds one 64-bit entry per page of the process's address
//! space; bit 63 says the page is present in its page table. For a file
//! mapping that means the process faulted the page in (or the kernel mapped it
//! around a fault), not merely that the page is in the page cache. See
//! `Documentation/admin-guide/mm/pagemap.rst` in the kernel tree.

use crate::domain::{TOUCH_BLOCK, TouchedBlocks};
use std::io::{self, Read, Seek, SeekFrom};

const PRESENT: u64 = 1 << 63;
const ENTRY_SIZE: u64 = 8;
/// Entries read per `read`: a fixed buffer, whatever the size of the mapping.
const ENTRIES_PER_READ: usize = 512;

/// The blocks of a mapping whose pages are present in the page table of the
/// process `pagemap` belongs to.
///
/// `start` is the mapping's first address and `length` its size in bytes;
/// block numbers count from `start`. Both are page-aligned, as in
/// `/proc/<pid>/maps`.
pub(crate) fn touched_blocks<R: Read + Seek>(
    pagemap: &mut R,
    start: u64,
    length: u64,
    page_size: u64,
) -> io::Result<TouchedBlocks> {
    let mut blocks = TouchedBlocks::default();
    let pages = length.div_ceil(page_size);
    pagemap.seek(SeekFrom::Start((start / page_size) * ENTRY_SIZE))?;

    let mut buf = [0u8; ENTRIES_PER_READ * ENTRY_SIZE as usize];
    let mut page = 0u64;
    while page < pages {
        let entries = (pages - page).min(ENTRIES_PER_READ as u64) as usize;
        let bytes = &mut buf[..entries * ENTRY_SIZE as usize];
        pagemap.read_exact(bytes)?;
        for entry in bytes.chunks_exact(ENTRY_SIZE as usize) {
            let entry = u64::from_ne_bytes(entry.try_into().expect("8-byte entries"));
            if entry & PRESENT != 0 {
                // A page larger than a block covers several blocks.
                let first = page * page_size / TOUCH_BLOCK;
                let last = ((page + 1) * page_size).min(length).div_ceil(TOUCH_BLOCK);
                for block in first..last {
                    blocks.insert(block);
                }
            }
            page += 1;
        }
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A pagemap whose pages `present` (counted from address 0) are present.
    fn pagemap(pages: u64, present: &[u64]) -> Cursor<Vec<u8>> {
        let bytes = (0..pages)
            .flat_map(|page| {
                // Other bits, such as a PFN or "file page", must not count.
                let entry = if present.contains(&page) {
                    PRESENT | 1 << 61 | 0x1234
                } else {
                    1 << 61 | 1 << 55
                };
                entry.to_ne_bytes()
            })
            .collect();
        Cursor::new(bytes)
    }

    // The mapping starts at its own address, not at 0, and a block is
    // counted from the mapping's start. Mixing the two would prefetch the
    // wrong part of the file.
    #[test]
    fn blocks_count_from_the_start_of_the_mapping() {
        const PAGE: u64 = 4096;
        let start = 1000 * PAGE;
        let length = 64 * PAGE; // 4 blocks
        // Pages 0 and 17 of the mapping, then its last page.
        let mut file = pagemap(1100, &[1000, 1017, 1063, 1064]);

        let blocks = touched_blocks(&mut file, start, length, PAGE).unwrap();

        assert_eq!(
            blocks.runs(),
            vec![(0, 2), (3, 1)],
            "pages 0, 17 and 63 are in blocks 0, 1 and 3; page 64 is past the mapping"
        );
    }

    // On kernels with 64 KiB pages one page fills a whole block, and a
    // mapping can end partway into one.
    #[test]
    fn a_page_larger_than_a_block_marks_every_block_it_covers() {
        const PAGE: u64 = 256 * 1024;
        let mut file = pagemap(4, &[1, 3]);

        let blocks = touched_blocks(&mut file, PAGE, 2 * PAGE + 64 * 1024, PAGE).unwrap();

        assert_eq!(blocks.runs(), vec![(0, 4), (8, 1)]);
    }

    // A mapping larger than the read buffer must be read to its end.
    #[test]
    fn a_mapping_longer_than_one_read_is_read_to_its_end() {
        const PAGE: u64 = 4096;
        let pages = ENTRIES_PER_READ as u64 * 3 + 5;
        let mut file = pagemap(pages, &[pages - 1]);

        let blocks = touched_blocks(&mut file, 0, pages * PAGE, PAGE).unwrap();

        assert_eq!(blocks.runs(), vec![((pages - 1) * PAGE / TOUCH_BLOCK, 1)]);
    }
}
