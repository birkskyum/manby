//! Tile compression: the system zlib with tippecanoe's settings, where the
//! tile size limit needs the size zlib makes, and libdeflate at its default
//! level 6 otherwise, which is smaller than zlib -6 on tiles and 2 to 4 times
//! faster.
//!
//! The default output is byte for byte what tippecanoe-rs's `mvt::compress`
//! makes: gzip framing, level 6, a 15-bit window, memLevel 8 and the default
//! strategy, with the same zlib. zlib's output does not depend on how the
//! output buffer is split up, so one call with a large enough buffer gives the
//! same bytes as tippecanoe's loop that grows the buffer in steps.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use flate2::{Compress, Compression, FlushCompress, Status};
use libdeflater::CompressionLvl;
use xxhash_rust::xxh3::xxh3_128;

/// A gzip compressor that keeps its zlib and libdeflate state between calls,
/// so compressing a tile neither allocates nor clears that state again.
/// Use one per thread.
#[derive(Default)]
pub struct Gzip {
    zlib: Option<Compress>,
    libdeflate: Option<libdeflater::Compressor>,
}

impl Gzip {
    pub fn new() -> Gzip {
        Gzip::default()
    }

    /// Compresses `data` into `out` with libdeflate or zlib, replacing what
    /// `out` held.
    pub fn compress_into(&mut self, data: &[u8], libdeflate: bool, out: &mut Vec<u8>) {
        out.clear();
        if libdeflate {
            let c = self
                .libdeflate
                .get_or_insert_with(|| libdeflater::Compressor::new(CompressionLvl::default()));
            out.resize(c.gzip_compress_bound(data.len()), 0);
            let n = c
                .gzip_compress(data, out)
                .expect("the buffer has room for the compression bound");
            out.truncate(n);
            return;
        }

        let c = self
            .zlib
            .get_or_insert_with(|| Compress::new_gzip(Compression::new(6), 15));
        c.reset();
        // deflateBound() for these settings is a little over this.
        out.reserve(data.len() + (data.len() >> 10) + 64);
        loop {
            let consumed = c.total_in() as usize;
            let status = c
                .compress_vec(&data[consumed..], out, FlushCompress::Finish)
                .expect("deflate cannot fail with these settings");
            if status == Status::StreamEnd {
                break;
            }
            out.reserve(out.capacity().max(1024));
        }
    }

    /// Returns `data` compressed.
    pub fn compress(&mut self, data: &[u8], libdeflate: bool) -> Vec<u8> {
        let mut out = Vec::new();
        self.compress_into(data, libdeflate, &mut out);
        out
    }
}

thread_local! {
    // Scratch state only: what it holds never changes a result.
    static GZIP: RefCell<Gzip> = RefCell::new(Gzip::new());
}

/// Gzip-compresses a tile, reusing a compressor kept per thread.
pub fn gzip(data: &[u8], libdeflate: bool) -> Vec<u8> {
    GZIP.with(|g| g.borrow_mut().compress(data, libdeflate))
}

const SEEN_SLOTS: usize = 1 << 16;
const MEMO_SHARDS: usize = 64;
const MEMO_SLOTS: usize = 64;
/// Only memoize tile payloads up to this size; repeated tiles (solid fills,
/// single-feature tiles) are small and large tiles are almost always unique.
const MEMO_MAX_INPUT: usize = 8192;
/// Hard byte cap per shard (64 shards * 64 KiB = 4 MiB total).
const MEMO_MAX_SHARD_BYTES: usize = 64 << 10;
/// Tiny per-thread L1 cache for hot repeated payloads (e.g. solid-fill tiles),
/// avoiding shared mutex contention across worker threads.
const LOCAL_MEMO_SLOTS: usize = 8;
const LOCAL_MEMO_MAX_INPUT: usize = 1024;

struct MemoEntry {
    hash: u128,
    libdeflate: bool,
    raw: Box<[u8]>,
    gz: Box<[u8]>,
}

thread_local! {
    static LOCAL_MEMO: RefCell<[Option<MemoEntry>; LOCAL_MEMO_SLOTS]> =
        const { RefCell::new([const { None }; LOCAL_MEMO_SLOTS]) };
}

impl MemoEntry {
    fn bytes(&self) -> usize {
        self.raw.len() + self.gz.len()
    }
}

struct MemoShard {
    slots: Vec<Option<MemoEntry>>,
    bytes: usize,
}

impl Default for MemoShard {
    fn default() -> MemoShard {
        MemoShard {
            slots: (0..MEMO_SLOTS).map(|_| None).collect(),
            bytes: 0,
        }
    }
}

/// Bounded sharded memoization cache for gzip-compressing repeated tile
/// payloads. Uses lock-free 2-hit admission so unique tiles never acquire a
/// mutex or allocate cache entries, while repeated payloads (such as solid-fill
/// polygon tiles) skip gzip completely with byte-identical output.
pub struct GzipMemo {
    seen: Box<[AtomicU32]>,
    shards: Vec<Mutex<MemoShard>>,
}

impl Default for GzipMemo {
    fn default() -> GzipMemo {
        GzipMemo::new()
    }
}

impl GzipMemo {
    pub fn new() -> GzipMemo {
        GzipMemo {
            seen: (0..SEEN_SLOTS)
                .map(|_| AtomicU32::new(0))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            shards: (0..MEMO_SHARDS).map(|_| Mutex::default()).collect(),
        }
    }

    /// Returns `gzip(data, libdeflate)`, reusing a cached result when the
    /// exact same payload was already compressed with the same codec.
    pub fn compress(&self, data: &[u8], libdeflate: bool) -> Vec<u8> {
        if data.len() > MEMO_MAX_INPUT {
            return gzip(data, libdeflate);
        }
        let hash = xxh3_128(data);
        let local_idx = (hash as usize) & (LOCAL_MEMO_SLOTS - 1);
        if data.len() <= LOCAL_MEMO_MAX_INPUT {
            let hit = LOCAL_MEMO.with(|m| {
                let slots = m.borrow();
                slots[local_idx]
                    .as_ref()
                    .filter(|e| {
                        e.hash == hash && e.libdeflate == libdeflate && e.raw.as_ref() == data
                    })
                    .map(|e| e.gz.to_vec())
            });
            if let Some(gz) = hit {
                return gz;
            }
        }

        let seen_idx = ((hash >> 64) as usize) & (SEEN_SLOTS - 1);
        let tag = (((hash as u32) << 1) | (libdeflate as u32)).max(1);
        if self.seen[seen_idx].load(Relaxed) != tag {
            self.seen[seen_idx].store(tag, Relaxed);
            return gzip(data, libdeflate);
        }

        let shard_idx = (hash as usize) & (MEMO_SHARDS - 1);
        let slot_idx = ((hash >> 6) as usize) & (MEMO_SLOTS - 1);

        if let Ok(shard) = self.shards[shard_idx].lock()
            && let Some(entry) = &shard.slots[slot_idx]
            && entry.hash == hash
            && entry.libdeflate == libdeflate
            && entry.raw.as_ref() == data
        {
            let gz = entry.gz.to_vec();
            if data.len() <= LOCAL_MEMO_MAX_INPUT {
                LOCAL_MEMO.with(|m| {
                    m.borrow_mut()[local_idx] = Some(MemoEntry {
                        hash,
                        libdeflate,
                        raw: data.into(),
                        gz: gz.as_slice().into(),
                    });
                });
            }
            return gz;
        }

        let gz = gzip(data, libdeflate);
        let entry_bytes = data.len() + gz.len();
        if entry_bytes <= MEMO_MAX_SHARD_BYTES
            && let Ok(mut shard) = self.shards[shard_idx].lock()
        {
            if let Some(old) = shard.slots[slot_idx].take() {
                shard.bytes = shard.bytes.saturating_sub(old.bytes());
            }
            if shard.bytes + entry_bytes <= MEMO_MAX_SHARD_BYTES {
                shard.bytes += entry_bytes;
                shard.slots[slot_idx] = Some(MemoEntry {
                    hash,
                    libdeflate,
                    raw: data.into(),
                    gz: gz.as_slice().into(),
                });
            }
        }
        if data.len() <= LOCAL_MEMO_MAX_INPUT {
            LOCAL_MEMO.with(|m| {
                m.borrow_mut()[local_idx] = Some(MemoEntry {
                    hash,
                    libdeflate,
                    raw: data.into(),
                    gz: gz.as_slice().into(),
                });
            });
        }
        gz
    }
}

/// The most bytes zlib makes from `n` bytes at tippecanoe's settings:
/// zlib's `deflateBound()` for a gzip stream with the default window and
/// memLevel, which is the same in zlib 1.2.12 and 1.3. Whatever the content,
/// a tile of `n` bytes compresses to at most this many.
pub fn zlib_bound(n: usize) -> usize {
    n + (n >> 12) + (n >> 14) + (n >> 25) + 13 - 6 + 18
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn tippecanoe_gzip(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        tippecanoe::mvt::compress(data, &mut out, true);
        out
    }

    fn samples() -> Vec<Vec<u8>> {
        let mut seed: u64 = 7;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u8
        };
        let mut v = vec![
            Vec::new(),
            b"a".to_vec(),
            b"hello hello hello hello".to_vec(),
        ];
        for &n in &[100usize, 1000, 4096, 65536, 300_000, 3_000_000] {
            v.push((0..n).map(|_| next()).collect());
            v.push((0..n).map(|i| (i % 251) as u8 ^ (next() & 3)).collect());
            v.push(vec![0u8; n]);
        }
        v
    }

    #[test]
    fn same_bytes_as_tippecanoe() {
        let mut g = Gzip::new();
        for data in samples() {
            let expected = tippecanoe_gzip(&data);
            assert_eq!(g.compress(&data, false), expected, "{} bytes", data.len());
            assert_eq!(gzip(&data, false), expected, "{} bytes", data.len());
        }
    }

    #[test]
    fn libdeflate_round_trips() {
        let mut g = Gzip::new();
        for data in samples() {
            let z = g.compress(&data, true);
            let mut back = Vec::new();
            flate2::read::GzDecoder::new(&z[..])
                .read_to_end(&mut back)
                .unwrap();
            assert_eq!(back, data);
        }
    }

    unsafe extern "C" fn zalloc(
        _: *mut std::ffi::c_void,
        items: u32,
        size: u32,
    ) -> *mut std::ffi::c_void {
        // SAFETY: calloc has no preconditions.
        unsafe { libc::calloc(items as usize, size as usize) }
    }

    unsafe extern "C" fn zfree(_: *mut std::ffi::c_void, p: *mut std::ffi::c_void) {
        // SAFETY: zlib frees only what zalloc returned.
        unsafe { libc::free(p) }
    }

    #[test]
    fn bound_is_zlibs_own() {
        // SAFETY: the stream is set up by deflateInit2_ before deflateBound
        // reads it, and ended once.
        unsafe {
            let mut strm = libz_sys::z_stream {
                next_in: std::ptr::null_mut(),
                avail_in: 0,
                total_in: 0,
                next_out: std::ptr::null_mut(),
                avail_out: 0,
                total_out: 0,
                msg: std::ptr::null_mut(),
                state: std::ptr::null_mut(),
                zalloc,
                zfree,
                opaque: std::ptr::null_mut(),
                data_type: 0,
                adler: 0,
                reserved: 0,
            };
            let version = libz_sys::zlibVersion();
            assert_eq!(
                libz_sys::deflateInit2_(
                    &mut strm,
                    6,
                    libz_sys::Z_DEFLATED,
                    31,
                    8,
                    libz_sys::Z_DEFAULT_STRATEGY,
                    version,
                    std::mem::size_of::<libz_sys::z_stream>() as i32,
                ),
                libz_sys::Z_OK
            );
            let mut n = 0usize;
            while n < 100_000_000 {
                assert_eq!(
                    libz_sys::deflateBound(&mut strm, n as libz_sys::uLong) as usize,
                    zlib_bound(n),
                    "{} bytes",
                    n
                );
                n = n * 3 / 2 + 1;
            }
            libz_sys::deflateEnd(&mut strm);
        }
    }

    #[test]
    fn compresses_within_the_bound() {
        let mut g = Gzip::new();
        for data in samples() {
            assert!(g.compress(&data, false).len() <= zlib_bound(data.len()));
        }
    }

    #[test]
    fn gzip_memo_matches_uncached_for_both_codecs() {
        let memo = GzipMemo::new();
        for data in samples() {
            for libdeflate in [false, true] {
                let want = gzip(&data, libdeflate);
                // 1st call warms `seen`, 2nd inserts, 3rd hits cache.
                assert_eq!(memo.compress(&data, libdeflate), want);
                assert_eq!(memo.compress(&data, libdeflate), want);
                assert_eq!(memo.compress(&data, libdeflate), want);
            }
        }
    }
}
