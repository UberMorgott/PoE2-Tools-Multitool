use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use oozextract::Extractor;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DataError, Result};

const BUNDLE_OUTER_HEADER_LEN: usize = 12;
const BUNDLE_HEAD_FIXED_LEN: usize = 48;
const MAX_HEADER_SIZE: usize = 64 * 1024 * 1024;
const MAX_UNCOMPRESSED_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;
const STREAM_HASH_BUF_LEN: usize = 64 * 1024;
/// `PoE` 2 / post-3.21.2 root directory hash marker in `path_reps[0].hash` (`MurmurHash64A`).
const ROOT_HASH_MURMUR64A: u64 = 0xF42A_94E6_9CFF_42FE;
/// Legacy pre-3.21.2 root directory hash marker (FNV-1a 64-bit with `++`).
const ROOT_HASH_FNV1A_LEGACY: u64 = 0x07E4_7507_B4A9_2E53;

/// Deterministic full-file fingerprint of `Bundles2/_.index.bin` for patch & concurrent-update detection.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct IndexFingerprint {
    pub index_size_bytes: u64,
    pub content_sha256: [u8; 32],
}

impl IndexFingerprint {
    /// Returns the lowercase hexadecimal string `"{size}:{sha256_hex}"`.
    #[must_use]
    pub fn to_hex_string(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(24 + 64);
        let _ = write!(out, "{}:", self.index_size_bytes);
        for byte in self.content_sha256 {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }
}

/// Snapshot of a touched `.bundle.bin` file's metadata for concurrent-patch detection.
#[derive(Clone, Eq, PartialEq, Debug)]
struct TouchedBundleStamp {
    size: u64,
    modified: Option<SystemTime>,
    header_sha256: [u8; 32],
}

/// Parsed `.bundle.bin` container header.
#[derive(Clone, Debug)]
pub struct BundleHeader {
    pub first_file_encode: u32,
    pub uncompressed_size: u64,
    pub total_payload_size: u64,
    pub block_granularity: u32,
    pub data_offset: u64,
    pub chunk_sizes: Vec<u32>,
}

impl BundleHeader {
    /// Reads and validates a `.bundle.bin` header from `reader` against `file_len`.
    /// Returns `(header, raw_header_bytes)`.
    ///
    /// # Errors
    /// Returns an error on I/O failure or malformed/truncated bundle headers.
    pub fn read_from<R: Read>(
        reader: &mut R,
        file_len: u64,
        path: &Path,
    ) -> Result<(Self, Vec<u8>)> {
        let mut outer = [0u8; BUNDLE_OUTER_HEADER_LEN];
        reader
            .read_exact(&mut outer)
            .map_err(|e| DataError::io(path, e))?;

        let head_payload_size = read_u32_le(&outer, 8)? as usize;
        if !(BUNDLE_HEAD_FIXED_LEN..=MAX_HEADER_SIZE).contains(&head_payload_size) {
            return Err(DataError::BundleFormat(format!(
                "invalid head_payload_size {head_payload_size} in {}",
                path.display()
            )));
        }
        let header_total = (BUNDLE_OUTER_HEADER_LEN + head_payload_size) as u64;
        if header_total > file_len {
            return Err(DataError::BundleFormat(format!(
                "header ({header_total} B) exceeds file size ({file_len} B) in {}",
                path.display()
            )));
        }

        let mut raw_header = vec![0u8; BUNDLE_OUTER_HEADER_LEN + head_payload_size];
        raw_header[..BUNDLE_OUTER_HEADER_LEN].copy_from_slice(&outer);
        reader
            .read_exact(&mut raw_header[BUNDLE_OUTER_HEADER_LEN..])
            .map_err(|e| DataError::io(path, e))?;

        let header = Self::parse_from_slice(&raw_header, file_len, path)?;
        Ok((header, raw_header))
    }

    /// Parses and strictly validates a `.bundle.bin` header from an in-memory slice against `total_len`.
    ///
    /// # Errors
    /// Returns [`DataError::BundleFormat`] if the header, chunk count, payload sum, or bounds are invalid.
    pub fn parse_from_slice(data: &[u8], total_len: u64, path: &Path) -> Result<Self> {
        if data.len() < BUNDLE_OUTER_HEADER_LEN {
            return Err(DataError::BundleFormat(format!(
                "bundle too short ({} B) in {}",
                data.len(),
                path.display()
            )));
        }

        let head_payload_size = read_u32_le(data, 8)? as usize;
        let data_offset = BUNDLE_OUTER_HEADER_LEN
            .checked_add(head_payload_size)
            .ok_or_else(|| DataError::BundleFormat("header offset overflow".to_owned()))?;
        if head_payload_size < BUNDLE_HEAD_FIXED_LEN || data.len() < data_offset {
            return Err(DataError::BundleFormat(format!(
                "truncated bundle header in {}",
                path.display()
            )));
        }

        let head = &data[BUNDLE_OUTER_HEADER_LEN..data_offset];
        let first_file_encode = read_u32_le(head, 0)?;
        let uncompressed_size = read_u64_le(head, 8)?;
        let total_payload_size = read_u64_le(head, 16)?;
        let entry_count = read_u32_le(head, 24)? as usize;
        let block_granularity = read_u32_le(head, 28)?;

        if uncompressed_size > MAX_UNCOMPRESSED_BUNDLE_BYTES {
            return Err(DataError::BundleFormat(format!(
                "uncompressed_size {uncompressed_size} exceeds safety cap in {}",
                path.display()
            )));
        }

        if uncompressed_size == 0 {
            if entry_count != 0 {
                return Err(DataError::BundleFormat(format!(
                    "zero uncompressed_size with non-zero chunk count {entry_count} in {}",
                    path.display()
                )));
            }
        } else {
            if block_granularity == 0 {
                return Err(DataError::BundleFormat(format!(
                    "zero block_granularity with non-zero uncompressed_size in {}",
                    path.display()
                )));
            }
            let expected_chunks = uncompressed_size.div_ceil(u64::from(block_granularity));
            if entry_count as u64 != expected_chunks {
                return Err(DataError::BundleFormat(format!(
                    "chunk count mismatch ({entry_count} != expected {expected_chunks}) in {}",
                    path.display()
                )));
            }
        }

        let required_head = entry_count
            .checked_mul(4)
            .and_then(|n| n.checked_add(BUNDLE_HEAD_FIXED_LEN))
            .ok_or_else(|| DataError::BundleFormat("chunk table size overflow".to_owned()))?;
        if required_head > head_payload_size {
            return Err(DataError::BundleFormat(format!(
                "chunk table ({required_head} B) exceeds head_payload_size ({head_payload_size} B)"
            )));
        }

        let mut chunk_sizes = Vec::with_capacity(entry_count);
        let mut sum_chunks = 0u64;
        for i in 0..entry_count {
            let sz = read_u32_le(head, BUNDLE_HEAD_FIXED_LEN + i * 4)?;
            sum_chunks = sum_chunks
                .checked_add(u64::from(sz))
                .ok_or_else(|| DataError::BundleFormat("chunk sum overflow".to_owned()))?;
            chunk_sizes.push(sz);
        }

        if sum_chunks != total_payload_size {
            return Err(DataError::BundleFormat(format!(
                "chunk size sum ({sum_chunks} B) != total_payload_size ({total_payload_size} B) in {}",
                path.display()
            )));
        }

        let required_file_end = (data_offset as u64)
            .checked_add(total_payload_size)
            .ok_or_else(|| DataError::BundleFormat("bundle end overflow".to_owned()))?;
        if required_file_end > total_len {
            return Err(DataError::BundleFormat(format!(
                "bundle payload end ({required_file_end} B) exceeds available bytes ({total_len} B) in {}",
                path.display()
            )));
        }

        Ok(Self {
            first_file_encode,
            uncompressed_size,
            total_payload_size,
            block_granularity,
            data_offset: data_offset as u64,
            chunk_sizes,
        })
    }

    fn chunk_uncompressed_len(&self, chunk_idx: usize) -> Result<usize> {
        let gran = u64::from(self.block_granularity);
        let start = (chunk_idx as u64)
            .checked_mul(gran)
            .ok_or_else(|| DataError::BundleFormat("chunk start overflow".to_owned()))?;
        if start >= self.uncompressed_size {
            return Err(DataError::BundleFormat(format!(
                "chunk index {chunk_idx} out of range"
            )));
        }
        let rem = self.uncompressed_size - start;
        let len = rem.min(gran);
        usize::try_from(len)
            .map_err(|_| DataError::BundleFormat("chunk length exceeds usize".to_owned()))
    }
}

/// Reusable scratch buffers for zero-redundant-copy chunk decompression.
#[derive(Default)]
pub struct BundleScratch {
    compressed: Vec<u8>,
    decompressed: Vec<u8>,
}

impl BundleScratch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn decompress_chunk(
    extractor: &mut Extractor,
    first_file_encode: u32,
    chunk_index: usize,
    compressed: &[u8],
    out: &mut [u8],
) -> Result<()> {
    if compressed.is_empty() && out.is_empty() {
        return Ok(());
    }
    // Only allow raw copy when the container explicitly declares uncompressed mode (0).
    if first_file_encode == 0 {
        if compressed.len() == out.len() {
            out.copy_from_slice(compressed);
            return Ok(());
        }
        return Err(DataError::Decompress {
            chunk_index,
            message: format!(
                "raw chunk length mismatch: got {} B, expected {} B",
                compressed.len(),
                out.len()
            ),
        });
    }
    match extractor.read_from_slice(compressed, out) {
        Ok(written) if written == out.len() => Ok(()),
        Ok(written) => Err(DataError::Decompress {
            chunk_index,
            message: format!(
                "short decompress: got {written} B, expected {} B",
                out.len()
            ),
        }),
        Err(err) => Err(DataError::Decompress {
            chunk_index,
            message: format!("{err:?}"),
        }),
    }
}

/// Decompresses an entire in-memory bundle container directly into an output buffer.
///
/// # Errors
/// Returns an error if the header is invalid or Oodle decompression fails.
pub fn decompress_bundle_slice(data: &[u8], path: &Path) -> Result<Vec<u8>> {
    let header = BundleHeader::parse_from_slice(data, data.len() as u64, path)?;
    let total_uncompressed = usize::try_from(header.uncompressed_size)
        .map_err(|_| DataError::BundleFormat("uncompressed size exceeds usize".to_owned()))?;
    let mut output = vec![0u8; total_uncompressed];
    let mut extractor = Extractor::new();

    let mut comp_pos = usize::try_from(header.data_offset)
        .map_err(|_| DataError::BundleFormat("data offset exceeds usize".to_owned()))?;
    let mut out_pos = 0usize;

    for (chunk_idx, &chunk_comp_size) in header.chunk_sizes.iter().enumerate() {
        let comp_len = chunk_comp_size as usize;
        let comp_end = comp_pos
            .checked_add(comp_len)
            .ok_or_else(|| DataError::BundleFormat("compressed slice overflow".to_owned()))?;
        if comp_end > data.len() {
            return Err(DataError::BundleFormat(format!(
                "chunk {chunk_idx} exceeds bundle slice length ({comp_end} > {})",
                data.len()
            )));
        }
        let uncomp_len = header.chunk_uncompressed_len(chunk_idx)?;
        let out_end = out_pos
            .checked_add(uncomp_len)
            .ok_or_else(|| DataError::BundleFormat("output slice overflow".to_owned()))?;
        if out_end > output.len() {
            return Err(DataError::BundleFormat("output overflow".to_owned()));
        }
        decompress_chunk(
            &mut extractor,
            header.first_file_encode,
            chunk_idx,
            &data[comp_pos..comp_end],
            &mut output[out_pos..out_end],
        )?;
        comp_pos = comp_end;
        out_pos = out_end;
    }

    if out_pos != total_uncompressed {
        return Err(DataError::BundleFormat(format!(
            "incomplete bundle decompression: wrote {out_pos} B, expected {total_uncompressed} B"
        )));
    }

    Ok(output)
}

/// Reads and decompresses only the exact byte ranges `ranges: &[(offset, size)]` from `bundle_path`,
/// reusing `scratch` and caching the most recently decompressed chunk across adjacent requests.
///
/// # Errors
/// Returns an error on I/O failure, out-of-bounds ranges, or Oodle decompression errors.
pub fn extract_ranges_from_bundle(
    bundle_path: &Path,
    ranges: &[(u32, u32)],
    scratch: &mut BundleScratch,
) -> Result<Vec<Vec<u8>>> {
    let (blobs, _) = extract_ranges_with_stamp(bundle_path, ranges, scratch)?;
    Ok(blobs)
}

#[allow(clippy::too_many_lines)]
fn extract_ranges_with_stamp(
    bundle_path: &Path,
    ranges: &[(u32, u32)],
    scratch: &mut BundleScratch,
) -> Result<(Vec<Vec<u8>>, TouchedBundleStamp)> {
    let mut file = File::open(bundle_path).map_err(|e| DataError::io(bundle_path, e))?;
    let meta = file.metadata().map_err(|e| DataError::io(bundle_path, e))?;
    let file_len = meta.len();
    let modified = meta.modified().ok();
    let (header, raw_header) = BundleHeader::read_from(&mut file, file_len, bundle_path)?;
    let header_sha256: [u8; 32] = Sha256::digest(&raw_header).into();

    let mut chunk_offsets = Vec::with_capacity(header.chunk_sizes.len());
    let mut cur = header.data_offset;
    for &sz in &header.chunk_sizes {
        chunk_offsets.push(cur);
        cur = cur
            .checked_add(u64::from(sz))
            .ok_or_else(|| DataError::BundleFormat("chunk offset overflow".to_owned()))?;
    }

    let mut extractor = Extractor::new();
    let mut cached_chunk: Option<usize> = None;
    let mut results = Vec::with_capacity(ranges.len());

    let gran = u64::from(header.block_granularity);
    for &(offset, size) in ranges {
        if size == 0 {
            results.push(Vec::new());
            continue;
        }
        if gran == 0 {
            return Err(DataError::BundleFormat(format!(
                "zero block_granularity in {}",
                bundle_path.display()
            )));
        }
        let start = u64::from(offset);
        let end = start
            .checked_add(u64::from(size))
            .ok_or_else(|| DataError::BundleFormat("range end overflow".to_owned()))?;
        if end > header.uncompressed_size {
            return Err(DataError::BundleFormat(format!(
                "requested range [{start}..{end}) exceeds bundle uncompressed size {} in {}",
                header.uncompressed_size,
                bundle_path.display()
            )));
        }

        let first_chunk = usize::try_from(start / gran)
            .map_err(|_| DataError::BundleFormat("chunk index overflow".to_owned()))?;
        let last_chunk = usize::try_from((end - 1) / gran)
            .map_err(|_| DataError::BundleFormat("chunk index overflow".to_owned()))?;
        if last_chunk >= chunk_offsets.len() {
            return Err(DataError::BundleFormat(format!(
                "chunk range [{first_chunk}..={last_chunk}] out of bounds ({}) in {}",
                chunk_offsets.len(),
                bundle_path.display()
            )));
        }

        let mut out = Vec::with_capacity(size as usize);
        for (chunk_idx, &disk_offset) in chunk_offsets
            .iter()
            .enumerate()
            .take(last_chunk + 1)
            .skip(first_chunk)
        {
            if cached_chunk != Some(chunk_idx) {
                let comp_size = *header.chunk_sizes.get(chunk_idx).ok_or_else(|| {
                    DataError::BundleFormat(format!("chunk {chunk_idx} out of bounds"))
                })? as usize;
                let uncomp_len = header.chunk_uncompressed_len(chunk_idx)?;

                file.seek(SeekFrom::Start(disk_offset))
                    .map_err(|e| DataError::io(bundle_path, e))?;
                scratch.compressed.resize(comp_size, 0);
                file.read_exact(&mut scratch.compressed)
                    .map_err(|e| DataError::io(bundle_path, e))?;
                scratch.decompressed.resize(uncomp_len, 0);
                decompress_chunk(
                    &mut extractor,
                    header.first_file_encode,
                    chunk_idx,
                    &scratch.compressed,
                    &mut scratch.decompressed,
                )?;
                cached_chunk = Some(chunk_idx);
            }

            let chunk_start = (chunk_idx as u64) * gran;
            let slice_start = usize::try_from(start.saturating_sub(chunk_start)).unwrap_or(0);
            let slice_end =
                usize::try_from((end - chunk_start).min(scratch.decompressed.len() as u64))
                    .unwrap_or(scratch.decompressed.len());
            out.extend_from_slice(&scratch.decompressed[slice_start..slice_end]);
        }

        if out.len() != size as usize {
            return Err(DataError::BundleFormat(format!(
                "extracted range length mismatch: got {} B, expected {size} B in {}",
                out.len(),
                bundle_path.display()
            )));
        }
        results.push(out);
    }

    Ok((
        results,
        TouchedBundleStamp {
            size: file_len,
            modified,
            header_sha256,
        },
    ))
}

#[derive(Clone, Debug)]
pub struct BundleEntry {
    pub name: String,
    pub uncompressed_size: u32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct FileEntry {
    pub hash: u64,
    pub bundle_index: u32,
    pub offset: u32,
    pub size: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct PathRepEntry {
    pub hash: u64,
    pub payload_offset: u32,
    pub payload_size: u32,
    pub payload_recursive_size: u32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PathHashAlgo {
    Murmur64A,
    Fnv1a64PlusPlus,
}

/// Parsed `Bundles2/_.index.bin` supporting O(log N) virtual-path lookup and selective extraction.
pub struct BundleIndex {
    bundles_root: PathBuf,
    fingerprint: IndexFingerprint,
    bundles: Vec<BundleEntry>,
    /// Sorted by `hash` ascending with unique hashes for allocation-free binary search.
    files_by_hash: Vec<FileEntry>,
    path_reps: Vec<PathRepEntry>,
    path_rep_data: Vec<u8>,
    hash_algo: PathHashAlgo,
    touched_bundles: Mutex<BTreeMap<PathBuf, TouchedBundleStamp>>,
}

impl BundleIndex {
    /// Computes the deterministic full-file SHA-256 fingerprint of `bundles_root/_.index.bin`
    /// by streaming the compressed index without decompressing it.
    ///
    /// # Errors
    /// Returns an error if `_.index.bin` cannot be opened or read.
    pub fn fingerprint_path(bundles_root: &Path) -> Result<IndexFingerprint> {
        let index_path = bundles_root.join("_.index.bin");
        let mut file = File::open(&index_path).map_err(|e| DataError::io(&index_path, e))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; STREAM_HASH_BUF_LEN].into_boxed_slice();
        let mut total_bytes = 0u64;
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| DataError::io(&index_path, e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total_bytes += n as u64;
        }
        Ok(IndexFingerprint {
            index_size_bytes: total_bytes,
            content_sha256: hasher.finalize().into(),
        })
    }

    /// Opens and parses `bundles_root/_.index.bin` using chunked decompression while streaming
    /// the full compressed content hash.
    ///
    /// # Errors
    /// Returns an error on I/O failure, corrupt index structure, duplicate conflicting file hashes,
    /// or Oodle decompression failure.
    #[allow(clippy::too_many_lines)]
    pub fn open(bundles_root: &Path) -> Result<Self> {
        let index_path = bundles_root.join("_.index.bin");
        let mut file = File::open(&index_path).map_err(|e| DataError::io(&index_path, e))?;
        let index_size_bytes = file
            .metadata()
            .map_err(|e| DataError::io(&index_path, e))?
            .len();
        let (header, raw_header) =
            BundleHeader::read_from(&mut file, index_size_bytes, &index_path)?;

        let mut hasher = Sha256::new();
        hasher.update(&raw_header);
        let mut hashed_bytes = raw_header.len() as u64;

        let total_uncompressed = usize::try_from(header.uncompressed_size)
            .map_err(|_| DataError::BundleFormat("index uncompressed size overflow".to_owned()))?;
        let mut index_payload = vec![0u8; total_uncompressed];
        let mut scratch = BundleScratch::new();
        let mut extractor = Extractor::new();

        let mut out_pos = 0usize;
        for (chunk_idx, &chunk_comp_size) in header.chunk_sizes.iter().enumerate() {
            let comp_len = chunk_comp_size as usize;
            let uncomp_len = header.chunk_uncompressed_len(chunk_idx)?;
            scratch.compressed.resize(comp_len, 0);
            file.read_exact(&mut scratch.compressed)
                .map_err(|e| DataError::io(&index_path, e))?;
            hasher.update(&scratch.compressed);
            hashed_bytes += comp_len as u64;

            let out_end = out_pos + uncomp_len;
            decompress_chunk(
                &mut extractor,
                header.first_file_encode,
                chunk_idx,
                &scratch.compressed,
                &mut index_payload[out_pos..out_end],
            )?;
            out_pos = out_end;
        }

        // Hash any trailing bytes after payload so `open()` matches `fingerprint_path()` byte-for-byte.
        let mut tail_buf = [0u8; 4096];
        loop {
            let n = file
                .read(&mut tail_buf)
                .map_err(|e| DataError::io(&index_path, e))?;
            if n == 0 {
                break;
            }
            hasher.update(&tail_buf[..n]);
            hashed_bytes += n as u64;
        }
        if hashed_bytes != index_size_bytes {
            return Err(DataError::BundleFormat(format!(
                "_.index.bin size changed while reading ({hashed_bytes} != {index_size_bytes})"
            )));
        }
        let fingerprint = IndexFingerprint {
            index_size_bytes: hashed_bytes,
            content_sha256: hasher.finalize().into(),
        };

        let mut cursor = 0usize;
        let bundle_count = read_u32_le(&index_payload, cursor)? as usize;
        cursor += 4;
        if bundle_count > (index_payload.len() - cursor) / 8 {
            return Err(DataError::BundleFormat(format!(
                "implausible bundle_count {bundle_count} for {} remaining bytes",
                index_payload.len() - cursor
            )));
        }
        let mut bundles = Vec::with_capacity(bundle_count);
        for _ in 0..bundle_count {
            let name_len = read_u32_le(&index_payload, cursor)? as usize;
            cursor += 4;
            let name_end = cursor
                .checked_add(name_len)
                .ok_or_else(|| DataError::BundleFormat("bundle name length overflow".to_owned()))?;
            if name_end + 4 > index_payload.len() {
                return Err(DataError::BundleFormat(
                    "truncated bundle table in _.index.bin".to_owned(),
                ));
            }
            let name = std::str::from_utf8(&index_payload[cursor..name_end])
                .map_err(|e| DataError::BundleFormat(format!("invalid UTF-8 bundle name: {e}")))?
                .to_owned();
            validate_relative_bundle_name(&name)?;
            cursor = name_end;
            let uncompressed_size = read_u32_le(&index_payload, cursor)?;
            cursor += 4;
            bundles.push(BundleEntry {
                name,
                uncompressed_size,
            });
        }

        let file_count = read_u32_le(&index_payload, cursor)? as usize;
        cursor += 4;
        if file_count > (index_payload.len() - cursor) / 20 {
            return Err(DataError::BundleFormat(format!(
                "implausible file_count {file_count} for {} remaining bytes",
                index_payload.len() - cursor
            )));
        }
        let mut files_by_hash = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            let hash = read_u64_le(&index_payload, cursor)?;
            let bundle_index = read_u32_le(&index_payload, cursor + 8)?;
            let offset = read_u32_le(&index_payload, cursor + 12)?;
            let size = read_u32_le(&index_payload, cursor + 16)?;
            cursor += 20;
            files_by_hash.push(FileEntry {
                hash,
                bundle_index,
                offset,
                size,
            });
        }
        files_by_hash.sort_unstable_by_key(|f| f.hash);
        // Reject ambiguous duplicate hashes (dedup identical records if any, fail on conflicts).
        let mut deduped: Vec<FileEntry> = Vec::with_capacity(files_by_hash.len());
        for entry in files_by_hash {
            if let Some(prev) = deduped.last()
                && prev.hash == entry.hash
            {
                if *prev == entry {
                    continue;
                }
                return Err(DataError::BundleFormat(format!(
                    "conflicting duplicate file hash {:#018x} in _.index.bin",
                    entry.hash
                )));
            }
            deduped.push(entry);
        }
        let files_by_hash = deduped;

        let path_rep_count = read_u32_le(&index_payload, cursor)? as usize;
        cursor += 4;
        if path_rep_count > (index_payload.len() - cursor) / 20 {
            return Err(DataError::BundleFormat(format!(
                "implausible path_rep_count {path_rep_count} for {} remaining bytes",
                index_payload.len() - cursor
            )));
        }
        let mut path_reps = Vec::with_capacity(path_rep_count);
        for _ in 0..path_rep_count {
            let hash = read_u64_le(&index_payload, cursor)?;
            let payload_offset = read_u32_le(&index_payload, cursor + 8)?;
            let payload_size = read_u32_le(&index_payload, cursor + 12)?;
            let payload_recursive_size = read_u32_le(&index_payload, cursor + 16)?;
            cursor += 20;
            path_reps.push(PathRepEntry {
                hash,
                payload_offset,
                payload_size,
                payload_recursive_size,
            });
        }

        let path_rep_data = decompress_bundle_slice(&index_payload[cursor..], &index_path)?;

        let mut index = Self {
            bundles_root: bundles_root.to_path_buf(),
            fingerprint,
            bundles,
            files_by_hash,
            path_reps,
            path_rep_data,
            hash_algo: PathHashAlgo::Murmur64A,
            touched_bundles: Mutex::new(BTreeMap::new()),
        };
        index.hash_algo = index.detect_hash_algo()?;
        Ok(index)
    }

    /// Re-verifies BOTH `_.index.bin` (full content SHA-256) AND every `.bundle.bin` file
    /// touched during extraction to detect concurrent Steam patching before snapshot commit.
    ///
    /// # Errors
    /// Returns an error if the index or any touched bundle changed on disk.
    pub fn verify_unchanged(&self) -> Result<()> {
        let current = Self::fingerprint_path(&self.bundles_root)?;
        if current != self.fingerprint {
            return Err(DataError::BundleFormat(
                "_.index.bin changed on disk during import (concurrent game patch detected)"
                    .to_owned(),
            ));
        }
        let snapshot_stamps: Vec<(PathBuf, TouchedBundleStamp)> = {
            let guard = self
                .touched_bundles
                .lock()
                .map_err(|_| DataError::BundleFormat("touched_bundles lock poisoned".to_owned()))?;
            guard.iter().map(|(p, s)| (p.clone(), s.clone())).collect()
        };
        for (bundle_path, prev) in snapshot_stamps {
            let mut file = File::open(&bundle_path).map_err(|e| DataError::io(&bundle_path, e))?;
            let meta = file
                .metadata()
                .map_err(|e| DataError::io(&bundle_path, e))?;
            let size = meta.len();
            let modified = meta.modified().ok();
            let (_, raw_header) = BundleHeader::read_from(&mut file, size, &bundle_path)?;
            let header_sha256: [u8; 32] = Sha256::digest(&raw_header).into();
            if size != prev.size || modified != prev.modified || header_sha256 != prev.header_sha256
            {
                return Err(DataError::BundleFormat(format!(
                    "bundle {} changed on disk during import",
                    bundle_path.display()
                )));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn fingerprint(&self) -> &IndexFingerprint {
        &self.fingerprint
    }

    #[must_use]
    pub fn hash_algo(&self) -> PathHashAlgo {
        self.hash_algo
    }

    #[must_use]
    pub fn bundle_count(&self) -> usize {
        self.bundles.len()
    }

    #[must_use]
    pub fn file_count(&self) -> usize {
        self.files_by_hash.len()
    }

    #[must_use]
    pub fn path_rep_count(&self) -> usize {
        self.path_reps.len()
    }

    /// Normalizes a virtual path to Unicode lowercase forward-slash form.
    #[must_use]
    pub fn normalize_path(path: &str) -> String {
        let trimmed = path.trim().trim_start_matches(['/', '\\']);
        let mut out = String::with_capacity(trimmed.len());
        for ch in trimmed.chars() {
            if ch == '\\' {
                out.push('/');
            } else {
                for lower in ch.to_lowercase() {
                    out.push(lower);
                }
            }
        }
        out
    }

    /// Looks up a single virtual path (case-insensitive) in O(log N) time.
    #[must_use]
    pub fn find_file(&self, virtual_path: &str) -> Option<FileEntry> {
        let norm = Self::normalize_path(virtual_path);
        let hash = hash_virtual_path(&norm, self.hash_algo);
        self.find_by_hash(hash)
    }

    #[must_use]
    fn find_by_hash(&self, hash: u64) -> Option<FileEntry> {
        let idx = self
            .files_by_hash
            .binary_search_by_key(&hash, |f| f.hash)
            .ok()?;
        self.files_by_hash.get(idx).copied()
    }

    /// Streams over every reconstructed virtual path from the path-rep table without
    /// retaining all paths in memory. Return `false` from `visit` to stop early.
    ///
    /// # Errors
    /// Returns [`DataError::BundleFormat`] if the path-rep stream is malformed or invalid UTF-8.
    pub fn for_each_path<F>(&self, mut visit: F) -> Result<()>
    where
        F: FnMut(&str) -> bool,
    {
        let mut bases: Vec<String> = Vec::new();
        let mut full = String::with_capacity(128);

        for rep in &self.path_reps {
            let start = rep.payload_offset as usize;
            let end = start
                .checked_add(rep.payload_size as usize)
                .ok_or_else(|| DataError::BundleFormat("path_rep range overflow".to_owned()))?;
            if end > self.path_rep_data.len() {
                return Err(DataError::BundleFormat(
                    "path_rep slice out of bounds".to_owned(),
                ));
            }
            let slice = &self.path_rep_data[start..end];
            let mut pos = 0usize;
            let mut base_mode = false;
            bases.clear();

            while pos + 4 <= slice.len() {
                let cmd = read_u32_le(slice, pos)?;
                pos += 4;
                if cmd == 0 {
                    base_mode = !base_mode;
                    if base_mode {
                        bases.clear();
                    }
                    continue;
                }
                let nul_rel = slice[pos..].iter().position(|&b| b == 0).ok_or_else(|| {
                    DataError::BundleFormat("unterminated string in path_rep".to_owned())
                })?;
                let segment = std::str::from_utf8(&slice[pos..pos + nul_rel]).map_err(|e| {
                    DataError::BundleFormat(format!("invalid UTF-8 in path_rep: {e}"))
                })?;
                pos += nul_rel + 1;

                full.clear();
                let base_idx = (cmd - 1) as usize;
                if let Some(prefix) = bases.get(base_idx) {
                    full.push_str(prefix);
                }
                full.push_str(segment);

                if base_mode {
                    bases.push(full.clone());
                } else if !visit(&full) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Collects all virtual paths matching `predicate`.
    ///
    /// # Errors
    /// Returns [`DataError::BundleFormat`] if the path-rep stream is malformed.
    pub fn list_paths<F>(&self, mut predicate: F) -> Result<Vec<String>>
    where
        F: FnMut(&str) -> bool,
    {
        let mut matches = Vec::new();
        self.for_each_path(|p| {
            if predicate(p) {
                matches.push(p.to_owned());
            }
            true
        })?;
        Ok(matches)
    }

    fn bundle_disk_path(&self, bundle_index: u32) -> Result<PathBuf> {
        let entry = self
            .bundles
            .get(bundle_index as usize)
            .ok_or_else(|| DataError::BundleFormat(format!("bad bundle_index {bundle_index}")))?;
        validate_relative_bundle_name(&entry.name)?;
        let mut rel = entry.name.clone();
        if !rel.ends_with(".bundle.bin") {
            rel.push_str(".bundle.bin");
        }
        let joined = self.bundles_root.join(&rel);
        // Verify canonical containment when both paths exist on disk.
        if let (Ok(canon_root), Ok(canon_target)) = (
            fs::canonicalize(&self.bundles_root),
            fs::canonicalize(&joined),
        ) && !canon_target.starts_with(&canon_root)
        {
            return Err(DataError::BundleFormat(format!(
                "bundle path escapes Bundles2 root: {}",
                entry.name
            )));
        }
        Ok(joined)
    }

    /// Selectively extracts ONLY the requested virtual paths, reading only the minimal
    /// chunk ranges from each referenced `.bundle.bin` file.
    ///
    /// # Errors
    /// Returns an error if any requested path is missing or bundle extraction fails.
    pub fn extract_files(&self, paths: &[&str]) -> Result<Vec<(String, Vec<u8>)>> {
        let mut by_bundle: BTreeMap<u32, Vec<(usize, String, u32, u32)>> = BTreeMap::new();
        for (req_idx, &path) in paths.iter().enumerate() {
            let norm = Self::normalize_path(path);
            let entry = self
                .find_file(&norm)
                .ok_or_else(|| DataError::VirtualFileNotFound(norm.clone()))?;
            by_bundle.entry(entry.bundle_index).or_default().push((
                req_idx,
                norm,
                entry.offset,
                entry.size,
            ));
        }

        let mut ordered: Vec<Option<(String, Vec<u8>)>> = vec![None; paths.len()];
        let mut scratch = BundleScratch::new();

        for (bundle_idx, mut items) in by_bundle {
            items.sort_unstable_by_key(|item| item.2);
            let ranges: Vec<(u32, u32)> = items.iter().map(|i| (i.2, i.3)).collect();
            let disk_path = self.bundle_disk_path(bundle_idx)?;
            let (blobs, stamp) = extract_ranges_with_stamp(&disk_path, &ranges, &mut scratch)?;
            {
                let mut guard = self.touched_bundles.lock().map_err(|_| {
                    DataError::BundleFormat("touched_bundles lock poisoned".to_owned())
                })?;
                if let Some(prev) = guard.get(&disk_path) {
                    if *prev != stamp {
                        return Err(DataError::BundleFormat(format!(
                            "bundle {} changed between reads",
                            disk_path.display()
                        )));
                    }
                } else {
                    guard.insert(disk_path, stamp);
                }
            }
            for ((req_idx, norm, _, _), blob) in items.into_iter().zip(blobs) {
                ordered[req_idx] = Some((norm, blob));
            }
        }

        let mut out = Vec::with_capacity(paths.len());
        for item in ordered.into_iter().flatten() {
            out.push(item);
        }
        Ok(out)
    }

    /// Extracts a single virtual file by path.
    ///
    /// # Errors
    /// Returns an error if the path is missing or bundle extraction fails.
    pub fn extract_file(&self, path: &str) -> Result<Vec<u8>> {
        let mut items = self.extract_files(&[path])?;
        items
            .pop()
            .map(|(_, bytes)| bytes)
            .ok_or_else(|| DataError::VirtualFileNotFound(path.to_owned()))
    }

    fn detect_hash_algo(&self) -> Result<PathHashAlgo> {
        let marker_algo = self.path_reps.first().and_then(|r| match r.hash {
            ROOT_HASH_MURMUR64A => Some(PathHashAlgo::Murmur64A),
            ROOT_HASH_FNV1A_LEGACY => Some(PathHashAlgo::Fnv1a64PlusPlus),
            _ => None,
        });

        let mut samples: Vec<String> = Vec::with_capacity(32);
        self.for_each_path(|p| {
            samples.push(Self::normalize_path(p));
            samples.len() < 32
        })?;

        if let Some(algo) = marker_algo {
            let hits = samples
                .iter()
                .filter(|p| self.find_by_hash(hash_virtual_path(p, algo)).is_some())
                .count();
            if samples.is_empty() || hits > 0 {
                return Ok(algo);
            }
        }

        for algo in [PathHashAlgo::Murmur64A, PathHashAlgo::Fnv1a64PlusPlus] {
            let hits = samples
                .iter()
                .filter(|p| self.find_by_hash(hash_virtual_path(p, algo)).is_some())
                .count();
            if hits > 0 {
                return Ok(algo);
            }
        }

        if samples.is_empty() {
            Ok(PathHashAlgo::Murmur64A)
        } else {
            Err(DataError::BundleFormat(format!(
                "could not match path hashes against _.index.bin file table (first sample: {})",
                samples[0]
            )))
        }
    }
}

fn validate_relative_bundle_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains('\\') || name.contains(':') {
        return Err(DataError::BundleFormat(format!(
            "unsafe bundle name `{name}`"
        )));
    }
    for comp in Path::new(name).components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(DataError::BundleFormat(format!(
                    "bundle name escapes root: `{name}`"
                )));
            }
        }
    }
    Ok(())
}

fn hash_virtual_path(norm_lowercase_path: &str, algo: PathHashAlgo) -> u64 {
    match algo {
        PathHashAlgo::Murmur64A => murmurhash64a_poe(norm_lowercase_path.as_bytes()),
        PathHashAlgo::Fnv1a64PlusPlus => fnv1a_64_plus_plus(norm_lowercase_path.as_bytes()),
    }
}

fn fnv1a_64_plus_plus(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    for &b in b"++" {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn murmurhash64a_poe(data: &[u8]) -> u64 {
    const SEED: u64 = 0x1337_b33f;
    const M: u64 = 0xc6a4_a793_5bd1_e995;
    const R: u32 = 47;

    let len = data.len();
    let mut h = SEED ^ (len as u64).wrapping_mul(M);

    let chunks = len / 8;
    for i in 0..chunks {
        let base = i * 8;
        let mut k = u64::from_le_bytes([
            data[base],
            data[base + 1],
            data[base + 2],
            data[base + 3],
            data[base + 4],
            data[base + 5],
            data[base + 6],
            data[base + 7],
        ]);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h ^= k;
        h = h.wrapping_mul(M);
    }

    let tail = &data[chunks * 8..];
    for (idx, &b) in tail.iter().enumerate() {
        h ^= u64::from(b) << (idx * 8);
    }
    if !tail.is_empty() {
        h = h.wrapping_mul(M);
    }

    h ^= h >> R;
    h = h.wrapping_mul(M);
    h ^= h >> R;
    h
}

pub(crate) fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| DataError::BundleFormat(format!("u32 out of bounds at {offset}")))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub(crate) fn read_u64_le(buf: &[u8], offset: usize) -> Result<u64> {
    let slice = buf
        .get(offset..offset + 8)
        .ok_or_else(|| DataError::BundleFormat(format!("u64 out of bounds at {offset}")))?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn build_synthetic_bundle(encode: u32, uncomp: u64, gran: u32, chunks: &[&[u8]]) -> Vec<u8> {
        let head_payload_size = (BUNDLE_HEAD_FIXED_LEN + chunks.len() * 4) as u32;
        let payload_len: u64 = chunks.iter().map(|c| c.len() as u64).sum();
        let mut out = Vec::new();
        out.extend_from_slice(&(uncomp as u32).to_le_bytes());
        out.extend_from_slice(&(payload_len as u32).to_le_bytes());
        out.extend_from_slice(&head_payload_size.to_le_bytes());
        out.extend_from_slice(&encode.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&uncomp.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        out.extend_from_slice(&gran.to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        for c in chunks {
            out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        }
        for c in chunks {
            out.extend_from_slice(c);
        }
        out
    }

    #[test]
    fn normalize_path_handles_slashes_and_unicode_case() {
        assert_eq!(
            BundleIndex::normalize_path(r"\Art\2DItems\Currency\CurrencyRerollRare.DDS "),
            "art/2ditems/currency/currencyrerollrare.dds"
        );
        assert_eq!(
            BundleIndex::normalize_path("Data/Жезл.DATC64"),
            "data/жезл.datc64"
        );
    }

    #[test]
    fn legacy_fnv1a_matches_known_vector() {
        assert_eq!(
            fnv1a_64_plus_plus(b"art/uidivinationimages.txt"),
            0x574c_c906_2dcd_a786
        );
    }

    #[test]
    fn rejects_missing_chunk_invalid_oodle_and_escaping_bundle_name() {
        // Declared 8 bytes with granularity 4 -> requires 2 chunks, only 1 provided.
        let missing_chunk = build_synthetic_bundle(0, 8, 4, &[b"ABCD"]);
        assert!(decompress_bundle_slice(&missing_chunk, Path::new("missing.bin")).is_err());

        // Compressed encode (12 = Kraken) with arbitrary raw "ABCD" MUST fail instead of copying raw.
        let bogus_oodle = build_synthetic_bundle(12, 4, 4, &[b"ABCD"]);
        assert!(decompress_bundle_slice(&bogus_oodle, Path::new("bogus.bin")).is_err());

        // Raw encode (0) with valid 2 chunks succeeds.
        let valid_raw = build_synthetic_bundle(0, 8, 4, &[b"ABCD", b"EFGH"]);
        assert_eq!(
            decompress_bundle_slice(&valid_raw, Path::new("raw.bin")).unwrap(),
            b"ABCDEFGH"
        );

        // Escaping bundle paths rejected.
        assert!(validate_relative_bundle_name("../escape").is_err());
        assert!(validate_relative_bundle_name("/abs/path").is_err());
        assert!(validate_relative_bundle_name("C:/windows/system32").is_err());
        assert!(validate_relative_bundle_name("Folders/data/balance").is_ok());
    }
}
