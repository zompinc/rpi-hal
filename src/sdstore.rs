//! Power-safe storage on the SD card, for data a power cut must not lose
//! or corrupt: the car cuts power without warning.
//!
//! - [`RecordStore`] keeps one small record (Bluetooth link keys, say) in
//!   raw blocks before the first partition, outside any file system, as two
//!   copies. A write goes to the older copy, and each copy carries a sequence
//!   number and a CRC, so a write cut short leaves the previous record
//!   readable.
//! - [`file_extent`] finds where a file's data lies on a FAT32 partition,
//!   for overwriting a preallocated file (a kernel image) in place. That
//!   changes no file-system metadata, so a cut-short write damages only that
//!   file, never the FAT or another file.
//!
//! FAT writes that allocate or free clusters (creating, growing or
//! truncating a file) update the FAT and a directory entry in separate
//! writes, which a power cut can leave inconsistent. Avoid them on a card
//! that must keep booting.

use crate::sdhost::{BLOCK_SIZE, Block, Error as SdError, Sd};

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The card failed a transfer.
    Sd(SdError),
    /// The card has no MBR (a GPT or superfloppy card).
    NoMbr,
    /// The store's blocks overlap a partition or the MBR.
    Overlap,
    /// The record is larger than a copy holds.
    TooLarge,
    /// The partition is not FAT32, or not one this module reads (sectors
    /// other than 512 bytes).
    NotFat32,
    /// No file by that name in the root directory.
    NotFound,
    /// The file's clusters are not contiguous.
    Fragmented,
}

impl From<SdError> for Error {
    fn from(e: SdError) -> Self {
        Self::Sd(e)
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sd(e) => e.fmt(f),
            Self::NoMbr => f.write_str("the SD card has no MBR"),
            Self::Overlap => f.write_str("the record store overlaps a partition"),
            Self::TooLarge => f.write_str("the record is larger than the store holds"),
            Self::NotFat32 => f.write_str("the partition is not FAT32 with 512-byte sectors"),
            Self::NotFound => f.write_str("no such file in the root directory"),
            Self::Fragmented => f.write_str("the file is not contiguous"),
        }
    }
}

impl core::error::Error for Error {}

const MAGIC: [u8; 8] = *b"rpihalrs";
/// Magic, sequence number, length, CRC of the data, CRC of these 20 bytes.
const HEADER: usize = 24;

/// A partition from the MBR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    /// The partition type (`0x0B` or `0x0C` for FAT32).
    pub kind: u8,
    /// The first block.
    pub start: u64,
    /// The length in blocks.
    pub blocks: u64,
}

/// The MBR's partitions, in table order; unused entries are `None`.
///
/// # Errors
///
/// [`Error::NoMbr`] if block 0 has no MBR signature, or [`Error::Sd`].
pub fn partitions(sd: &mut Sd) -> Result<[Option<Partition>; 4], Error> {
    let mut mbr = [[0; BLOCK_SIZE]];
    sd.read(0, &mut mbr)?;
    let mbr = &mbr[0];
    if mbr[510..512] != [0x55, 0xAA] {
        return Err(Error::NoMbr);
    }
    Ok(core::array::from_fn(|i| {
        let e = &mbr[446 + 16 * i..446 + 16 * (i + 1)];
        let start = le32(e, 8);
        let blocks = le32(e, 12);
        (e[4] != 0 && blocks != 0).then_some(Partition {
            kind: e[4],
            start: u64::from(start),
            blocks: u64::from(blocks),
        })
    }))
}

/// One record, kept as two copies in raw blocks before the first
/// partition.
pub struct RecordStore {
    first: u64,
    blocks_per_copy: u32,
    /// The copy holding the newest valid record, and its sequence number.
    newest: Option<(u32, u32)>,
}

impl RecordStore {
    /// The default location: blocks 64-95, two copies of 16 blocks (each
    /// holding up to 8168 bytes). Partitioning tools leave at least the
    /// first 1 MiB (2048 blocks) before the first partition.
    pub const DEFAULT_FIRST_BLOCK: u64 = 64;
    /// Blocks per copy at the default location.
    pub const DEFAULT_BLOCKS_PER_COPY: u32 = 16;

    /// A store of two `blocks_per_copy`-block copies from block `first`,
    /// after checking that they lie between the MBR and the first
    /// partition. Finds the newest valid copy.
    ///
    /// # Errors
    ///
    /// [`Error::Overlap`] if the blocks overlap the MBR or a partition,
    /// [`Error::NoMbr`], or [`Error::Sd`].
    pub fn open(sd: &mut Sd, first: u64, blocks_per_copy: u32) -> Result<Self, Error> {
        let end = first + 2 * u64::from(blocks_per_copy);
        let overlaps = partitions(sd)?
            .iter()
            .flatten()
            .any(|p| first < p.start + p.blocks && p.start < end);
        if first == 0 || blocks_per_copy == 0 || overlaps {
            return Err(Error::Overlap);
        }
        let mut store = Self {
            first,
            blocks_per_copy,
            newest: None,
        };
        for copy in 0..2 {
            if let Some((seq, _)) = store.check(sd, copy)? {
                let newer = store
                    .newest
                    .is_none_or(|(_, s)| seq.wrapping_sub(s).cast_signed() > 0);
                if newer {
                    store.newest = Some((copy, seq));
                }
            }
        }
        Ok(store)
    }

    /// The most a record can hold, in bytes.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.blocks_per_copy as usize * BLOCK_SIZE - HEADER
    }

    /// Copies the newest record into `buf` and returns its length, or
    /// `None` if neither copy holds one. A record longer than `buf` is cut
    /// to fit.
    ///
    /// # Errors
    ///
    /// [`Error::Sd`] if the card fails a read.
    pub fn read(&self, sd: &mut Sd, buf: &mut [u8]) -> Result<Option<usize>, Error> {
        let Some((copy, _)) = self.newest else {
            return Ok(None);
        };
        let mut len = None;
        let mut pos = 0;
        self.for_each_block(sd, copy, |i, block| {
            let data = if i == 0 {
                len = Some(le32(block, 12) as usize);
                &block[HEADER..]
            } else {
                &block[..]
            };
            let want = len.unwrap_or(0).min(buf.len());
            let n = want.saturating_sub(pos).min(data.len());
            buf[pos..pos + n].copy_from_slice(&data[..n]);
            pos += n;
        })?;
        Ok(Some(pos))
    }

    /// Writes `data` as the new record, into the copy that does not hold the
    /// newest one, and returns once the card has it.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] past [`capacity`](Self::capacity), or
    /// [`Error::Sd`] if the card fails a write.
    pub fn write(&mut self, sd: &mut Sd, data: &[u8]) -> Result<(), Error> {
        if data.len() > self.capacity() {
            return Err(Error::TooLarge);
        }
        let (copy, seq) = match self.newest {
            Some((copy, seq)) => (1 - copy, seq.wrapping_add(1)),
            None => (0, 1),
        };
        let mut header = [0u8; HEADER];
        header[..8].copy_from_slice(&MAGIC);
        header[8..12].copy_from_slice(&seq.to_le_bytes());
        header[12..16].copy_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_le_bytes());
        header[16..20].copy_from_slice(&crc32(data).to_le_bytes());
        let header_crc = crc32(&header[..20]);
        header[20..24].copy_from_slice(&header_crc.to_le_bytes());

        let mut rest = data;
        for i in 0..self.blocks_per_copy {
            let mut block = [0u8; BLOCK_SIZE];
            let space = if i == 0 {
                block[..HEADER].copy_from_slice(&header);
                &mut block[HEADER..]
            } else {
                &mut block[..]
            };
            let n = rest.len().min(space.len());
            space[..n].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            sd.write(self.block(copy, i), &[block])?;
            if rest.is_empty() {
                break;
            }
        }
        self.newest = Some((copy, seq));
        Ok(())
    }

    fn block(&self, copy: u32, i: u32) -> u64 {
        self.first + u64::from(copy * self.blocks_per_copy + i)
    }

    /// Reads copy `copy` and returns its sequence number and length if its
    /// header and data check out.
    fn check(&self, sd: &mut Sd, copy: u32) -> Result<Option<(u32, usize)>, Error> {
        let mut header = None;
        let mut crc = Crc32::new();
        let mut remaining = 0;
        self.for_each_block(sd, copy, |i, block| {
            let data = if i == 0 {
                let valid = block[..8] == MAGIC && crc32(&block[..20]) == le32(block, 20);
                if !valid {
                    return;
                }
                remaining = le32(block, 12) as usize;
                header = Some((le32(block, 8), remaining, le32(block, 16)));
                &block[HEADER..]
            } else {
                &block[..]
            };
            let n = remaining.min(data.len());
            crc.update(&data[..n]);
            remaining -= n;
        })?;
        Ok(match header {
            Some((seq, len, data_crc)) if len <= self.capacity() && crc.finish() == data_crc => {
                Some((seq, len))
            }
            _ => None,
        })
    }

    /// Reads copy `copy`'s blocks in order, stopping after the first if its
    /// header is not valid, and after the last that holds data.
    fn for_each_block(
        &self,
        sd: &mut Sd,
        copy: u32,
        mut f: impl FnMut(u32, &Block),
    ) -> Result<(), Error> {
        let mut len = 0;
        for i in 0..self.blocks_per_copy {
            let mut block = [[0; BLOCK_SIZE]];
            sd.read(self.block(copy, i), &mut block)?;
            if i == 0 {
                if block[0][..8] != MAGIC {
                    return Ok(());
                }
                len = le32(&block[0], 12) as usize + HEADER;
            }
            f(i, &block[0]);
            if (i as usize + 1) * BLOCK_SIZE >= len {
                break;
            }
        }
        Ok(())
    }
}

/// Where a file's data lies: `blocks` contiguous blocks from `first_block`,
/// of which the first `size` bytes are the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    /// The first block of the file's first cluster.
    pub first_block: u64,
    /// The blocks the file's clusters span.
    pub blocks: u64,
    /// The file's size in bytes.
    pub size: u32,
}

/// Finds the file `name` (an 8.3 name such as `"KERNEL_B.IMG"`, any case)
/// in the root directory of the first FAT32 partition, and checks that its
/// clusters are contiguous.
///
/// # Errors
///
/// [`Error::NotFat32`], [`Error::NotFound`], [`Error::Fragmented`],
/// [`Error::NoMbr`] or [`Error::Sd`].
pub fn file_extent(sd: &mut Sd, name: &str) -> Result<Extent, Error> {
    let wanted = short_name(name).ok_or(Error::NotFound)?;
    let part = partitions(sd)?
        .into_iter()
        .flatten()
        .find(|p| matches!(p.kind, 0x0B | 0x0C))
        .ok_or(Error::NotFat32)?;
    let fat = Fat32::open(sd, part.start)?;

    let mut cluster = fat.root_cluster;
    let mut found = None;
    'dir: loop {
        for b in 0..fat.blocks_per_cluster {
            let mut block = [[0; BLOCK_SIZE]];
            sd.read(fat.cluster_block(cluster) + u64::from(b), &mut block)?;
            for entry in block[0].as_chunks::<32>().0 {
                match entry[0] {
                    0x00 => break 'dir,
                    0xE5 => continue,
                    _ => {}
                }
                // Skip long-name entries and volume labels.
                if entry[11] & 0x0F == 0x0F || entry[11] & 0x08 != 0 {
                    continue;
                }
                if entry[..11] == wanted {
                    let hi = u32::from(u16::from_le_bytes([entry[20], entry[21]]));
                    let lo = u32::from(u16::from_le_bytes([entry[26], entry[27]]));
                    found = Some(((hi << 16) | lo, le32(entry, 28)));
                    break 'dir;
                }
            }
        }
        match fat.next(sd, cluster)? {
            Some(next) => cluster = next,
            None => break,
        }
    }
    let (first, size) = found.ok_or(Error::NotFound)?;
    if first < 2 {
        return Err(Error::NotFound);
    }

    let mut clusters: u32 = 1;
    let mut cluster = first;
    while let Some(next) = fat.next(sd, cluster)? {
        if next != cluster + 1 {
            return Err(Error::Fragmented);
        }
        cluster = next;
        clusters += 1;
    }
    Ok(Extent {
        first_block: fat.cluster_block(first),
        blocks: u64::from(clusters) * u64::from(fat.blocks_per_cluster),
        size,
    })
}

/// The fields of a FAT32 boot sector this module needs.
struct Fat32 {
    fat_start: u64,
    data_start: u64,
    blocks_per_cluster: u32,
    root_cluster: u32,
}

impl Fat32 {
    fn open(sd: &mut Sd, start: u64) -> Result<Self, Error> {
        let mut boot = [[0; BLOCK_SIZE]];
        sd.read(start, &mut boot)?;
        let b = &boot[0];
        let bytes_per_sector = u16::from_le_bytes([b[11], b[12]]);
        let blocks_per_cluster = u32::from(b[13]);
        let reserved = u64::from(u16::from_le_bytes([b[14], b[15]]));
        let fats = u64::from(b[16]);
        let fat_blocks = u64::from(le32(b, 36));
        let root_cluster = le32(b, 44);
        if bytes_per_sector != 512
            || blocks_per_cluster == 0
            || fat_blocks == 0
            || b[510..] != [0x55, 0xAA]
        {
            return Err(Error::NotFat32);
        }
        Ok(Self {
            fat_start: start + reserved,
            data_start: start + reserved + fats * fat_blocks,
            blocks_per_cluster,
            root_cluster,
        })
    }

    fn cluster_block(&self, cluster: u32) -> u64 {
        self.data_start + u64::from(cluster - 2) * u64::from(self.blocks_per_cluster)
    }

    /// The cluster after `cluster` in its chain, or `None` at the end.
    fn next(&self, sd: &mut Sd, cluster: u32) -> Result<Option<u32>, Error> {
        let offset = cluster as usize * 4;
        let mut block = [[0; BLOCK_SIZE]];
        sd.read(self.fat_start + (offset / BLOCK_SIZE) as u64, &mut block)?;
        let next = le32(&block[0], offset % BLOCK_SIZE) & 0x0FFF_FFFF;
        Ok((2..0x0FFF_FFF7).contains(&next).then_some(next))
    }
}

/// `name` as the 11 bytes of a directory entry: upper case, padded.
fn short_name(name: &str) -> Option<[u8; 11]> {
    let (base, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }
    let mut out = [b' '; 11];
    for (dst, c) in out[..8].iter_mut().zip(base.bytes()) {
        *dst = c.to_ascii_uppercase();
    }
    for (dst, c) in out[8..].iter_mut().zip(ext.bytes()) {
        *dst = c.to_ascii_uppercase();
    }
    Some(out)
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// CRC-32 (IEEE), bit by bit: records are a few KB.
struct Crc32(u32);

impl Crc32 {
    fn new() -> Self {
        Self(!0)
    }

    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.0 ^= u32::from(b);
            for _ in 0..8 {
                self.0 = (self.0 >> 1) ^ (0xEDB8_8320 & (self.0 & 1).wrapping_neg());
            }
        }
    }

    fn finish(&self) -> u32 {
        !self.0
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(data);
    crc.finish()
}
