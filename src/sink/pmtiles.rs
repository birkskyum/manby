//! PMTiles written directly, without an intermediate SQLite database.
//!
//! tippecanoe writes a PMTiles archive by filling an MBTiles database, then
//! reading it back in tile-id order (`mbtiles_map_image_to_pmtiles`). This
//! sink makes the same archive, byte for byte, without the database:
//!
//! - Tiles arrive from any thread. Each is hashed (xxh3-128) and goes to one
//!   of 64 shards by its hash, so threads rarely wait for each other, and
//!   identical tiles are stored once, as tippecanoe's conversion does.
//! - Distinct tile data stays in memory up to a budget; beyond it, it goes to
//!   an unlinked temporary file. Each shard collects its spilled tiles and
//!   writes them a megabyte at a time at a range it reserves, so writers
//!   neither share a file offset nor make a system call per tile.
//! - At `finish`, the tiles are sorted by tile id and the data is laid out in
//!   the order tippecanoe's conversion uses: each distinct tile where it is
//!   first used. Runs and directories are built as tippecanoe builds them,
//!   with the leaves compressed in parallel, and the archive is written once,
//!   the tile data in pieces written in parallel at their final offsets.
//!
//! Because the layout depends only on the set of tiles, the archive does not
//! depend on the order the tiles arrived in or on the number of threads.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasherDefault, Hasher};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use flate2::{Compress, Compression, FlushCompress, Status};
use rayon::prelude::*;
use tippecanoe::errors::{EXIT_EXISTS, EXIT_IMPOSSIBLE, EXIT_OPEN, EXIT_SQLITE, EXIT_WRITE};
use tippecanoe::mbtiles::Metadata;
use tippecanoe::platform::FileAt;
use tippecanoe::pmtiles::{self, EntryV3, HeaderV3};
use tippecanoe::write_json::JsonWriter;

use super::{
    SinkSettings, TileSink, check_tile, first_tile_id, io_message, tileset_metadata,
    to_string_double,
};
use crate::buf::Buf;
use crate::compress::gzip;
use crate::tiler::Progress;
use crate::tiler::progress::PhaseProgress;
use crate::{Error, Result};

/// The PMTiles tile type of MapLibre Tiles, added to the spec after
/// tippecanoe's `pmtiles.hpp`.
pub const TILETYPE_MLT: u8 = 0x6;

const SHARDS: usize = 64;
const CHUNK: usize = 256 << 10;
/// Bytes of tile data per parallel write at `finish`.
const PIECE: u64 = 1 << 20;
/// Bytes of spilled tile data a shard collects before writing them out.
const SPILL_BATCH: usize = 256 << 10;

/// Where one distinct tile's data is.
#[derive(Clone, Copy)]
struct Content {
    len: u32,
    place: Place,
    /// `chunk << 32 | offset` in the shard's chunks, the offset in the shard's
    /// spill batch, or the offset in the spill file.
    pos: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Memory,
    Batch,
    Spilled,
}

/// The keys are already uniform hashes, so they are their own hash.
#[derive(Default)]
struct HashHasher(u64);

impl Hasher for HashHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 << 8) ^ b as u64;
        }
    }

    fn write_u128(&mut self, i: u128) {
        self.0 = i as u64;
    }
}

#[derive(Default)]
struct Shard {
    index: HashMap<u128, u32, BuildHasherDefault<HashHasher>>,
    contents: Buf<Content>,
    chunks: Vec<Vec<u8>>,
    /// (tile id, content number in this shard)
    tiles: Buf<(u64, u32)>,
    /// Spilled tiles not yet written to the spill file, and their content numbers.
    batch: Vec<u8>,
    batched: Vec<u32>,
}

impl Shard {
    fn store(&mut self, data: &[u8]) -> u64 {
        let fits = self
            .chunks
            .last()
            .is_some_and(|c| c.capacity() - c.len() >= data.len());
        if !fits {
            self.chunks.push(Vec::with_capacity(CHUNK.max(data.len())));
        }
        let chunk = self.chunks.len() - 1;
        let c = &mut self.chunks[chunk];
        let off = c.len();
        c.extend_from_slice(data);
        (chunk as u64) << 32 | off as u64
    }

    /// Appends the tile's data to `out`. Spilled data is read from the
    /// file rather than mapped, so that it stays out of the process's memory.
    fn data_into(
        &self,
        c: &Content,
        spill: Option<&File>,
        out: &mut Vec<u8>,
    ) -> std::io::Result<()> {
        let (from, to) = (c.pos as usize, c.pos as usize + c.len as usize);
        match c.place {
            Place::Spilled => {
                let at = out.len();
                out.resize(at + c.len as usize, 0);
                match spill {
                    Some(f) => f.read_exact_at(&mut out[at..], c.pos),
                    None => Err(std::io::Error::other("PMTiles spill file missing")),
                }
            }
            Place::Batch => {
                out.extend_from_slice(&self.batch[from..to]);
                Ok(())
            }
            Place::Memory => {
                let chunk = &self.chunks[(c.pos >> 32) as usize];
                let off = (c.pos & 0xFFFF_FFFF) as usize;
                out.extend_from_slice(&chunk[off..off + c.len as usize]);
                Ok(())
            }
        }
    }

    /// Takes the spill batch, reserving its range of the spill file, for the
    /// caller to write at the returned offset.
    fn take_batch(&mut self, spill_len: &AtomicU64) -> (Vec<u8>, u64) {
        let base = spill_len.fetch_add(self.batch.len() as u64, Ordering::Relaxed);
        for &n in &self.batched {
            let c = &mut self.contents[n as usize];
            c.pos += base;
            c.place = Place::Spilled;
        }
        self.batched.clear();
        (std::mem::take(&mut self.batch), base)
    }
}

pub struct PmtilesSink {
    path: PathBuf,
    file: Option<File>,
    finished: bool,
    tile_compression: bool,
    tile_format: crate::mlt::TileFormat,
    tmpdir: PathBuf,
    memory_budget: usize,
    long_runs: bool,
    shards: Vec<Mutex<Shard>>,
    in_memory: AtomicUsize,
    spill: OnceLock<std::result::Result<File, String>>,
    spill_len: AtomicU64,
    failed: AtomicBool,
    progress: Progress,
    progress_interval: f64,
}

impl Drop for PmtilesSink {
    fn drop(&mut self) {
        // Close the handle before removing so Windows lets the unlink succeed.
        self.file.take();
        if !self.finished {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl PmtilesSink {
    /// Prepares `path` the way tippecanoe does for `-o x.pmtiles`.
    pub fn create(path: &str, settings: &SinkSettings) -> Result<PmtilesSink> {
        if settings.force {
            let _ = fs::remove_file(path);
        } else if fs::metadata(path).is_ok() {
            let mut message = format!(
                "{}: Tileset \"{}\" already exists. You can use --force if you want to delete the old tileset.\n{}: {}: file exists",
                settings.program, path, settings.program, path
            );
            if settings.allow_existing {
                message += &format!(
                    "\n{}: --allow-existing is not supported for pmtiles",
                    settings.program
                );
            }
            return Err(Error::new(EXIT_EXISTS, message));
        }

        // tippecanoe would create its SQLite database here, and SQLite
        // reports any failure to create it this way.
        let file = File::create(path).map_err(|_| {
            Error::new(EXIT_OPEN, format!("{}: unable to open database file", path))
        })?;

        Ok(PmtilesSink {
            path: PathBuf::from(path),
            file: Some(file),
            finished: false,
            tile_compression: settings.tile_compression,
            tile_format: settings.tile_format,
            tmpdir: settings.tmpdir.clone(),
            memory_budget: settings.memory_budget,
            long_runs: settings.long_runs,
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            in_memory: AtomicUsize::new(0),
            spill: OnceLock::new(),
            spill_len: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            progress: settings.progress,
            progress_interval: settings.progress_interval,
        })
    }

    fn spill_file(&self) -> Result<&File> {
        self.spill
            .get_or_init(|| create_unlinked(&self.tmpdir))
            .as_ref()
            .map_err(|m| Error::new(EXIT_OPEN, m.clone()))
    }

    fn spill_write(&self, bytes: &[u8], at: u64) -> Result<()> {
        let written = self.spill_file().and_then(|f| {
            f.write_all_at(bytes, at)
                .map_err(|e| Error::new(EXIT_WRITE, io_message("PMTiles spill file", &e)))
        });
        if written.is_ok() {
            crate::profile::temporary(bytes.len());
        }
        if written.is_err() {
            self.failed.store(true, Ordering::Relaxed);
        }
        written
    }

    fn lock(&self, shard: usize) -> std::sync::MutexGuard<'_, Shard> {
        self.shards[shard]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A temporary file in `dir` that is already unlinked, as tippecanoe makes them.
fn create_unlinked(dir: &Path) -> std::result::Result<File, String> {
    for attempt in 0..100u32 {
        let name = dir.join(format!(
            "manby-pmtiles-{}-{}-{}",
            std::process::id(),
            attempt,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&name)
        {
            Ok(f) => {
                let _ = fs::remove_file(&name);
                return Ok(f);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_message(&name.to_string_lossy(), &e)),
        }
    }
    Err(format!("{}: cannot create a temporary file", dir.display()))
}

impl TileSink for PmtilesSink {
    fn write_tile(&self, z: u8, x: u32, y: u32, data: &[u8]) -> Result<()> {
        check_tile(z, x, y)?;
        let len = u32::try_from(data.len()).map_err(|_| {
            Error::new(
                EXIT_IMPOSSIBLE,
                format!("tile {}/{}/{} is too large for PMTiles", z, x, y),
            )
        })?;
        let tile_id = pmtiles::zxy_to_tileid(z, x, y);
        let hash = xxhash_rust::xxh3::xxh3_128(data);

        let mut batch = None;
        {
            let mut shard = self.lock(((hash >> 64) % SHARDS as u128) as usize);
            let n = match shard.index.get(&hash) {
                Some(&n) => n,
                None => {
                    let n = shard.contents.len() as u32;
                    let used = self.in_memory.fetch_add(data.len(), Ordering::Relaxed);
                    let content = if used + data.len() <= self.memory_budget {
                        let pos = shard.store(data);
                        Content {
                            len,
                            place: Place::Memory,
                            pos,
                        }
                    } else {
                        self.in_memory.fetch_sub(data.len(), Ordering::Relaxed);
                        let pos = shard.batch.len() as u64;
                        shard.batch.extend_from_slice(data);
                        shard.batched.push(n);
                        Content {
                            len,
                            place: Place::Batch,
                            pos,
                        }
                    };
                    shard.contents.push(content);
                    shard.index.insert(hash, n);
                    // All shards can have a pending write at once. Keep their
                    // combined batch allowance close to the in-memory tile data.
                    let batch_size = (self.memory_budget / SHARDS).clamp(4096, SPILL_BATCH);
                    if shard.batch.len() >= batch_size {
                        batch = Some(shard.take_batch(&self.spill_len));
                    }
                    n
                }
            };
            shard.tiles.push((tile_id, n));
        }

        if let Some((bytes, at)) = batch {
            self.spill_write(&bytes, at)?;
        }
        Ok(())
    }

    fn erase_zoom(&self, z: u8) -> Result<()> {
        if z > 31 {
            return Ok(());
        }
        let range = first_tile_id(z)..first_tile_id(z + 1);
        for i in 0..SHARDS {
            let mut shard = self.lock(i);
            let mut kept = Buf::new();
            for &(id, n) in shard.tiles.iter() {
                if !range.contains(&id) {
                    kept.push((id, n));
                }
            }
            shard.tiles = kept;
        }
        Ok(())
    }

    fn finish(self: Box<Self>, metadata: &Metadata) -> Result<()> {
        self.finish_with(metadata, &[])
    }

    fn finish_with(self: Box<Self>, metadata: &Metadata, extra: &[(String, String)]) -> Result<()> {
        let mut this = *self;
        if this.failed.load(Ordering::Relaxed) {
            return Err(Error::new(
                EXIT_WRITE,
                "PMTiles spill file: an earlier write failed",
            ));
        }
        let mut shards: Vec<Shard> = std::mem::take(&mut this.shards)
            .into_iter()
            .map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
            .collect();
        for shard in &mut shards {
            shard.index = HashMap::default();
            if !shard.batch.is_empty() {
                let (bytes, at) = shard.take_batch(&this.spill_len);
                this.spill_write(&bytes, at)?;
            }
        }
        let spill: Option<&File> = match this.spill.get() {
            Some(Ok(f)) => Some(f),
            _ => None,
        };

        let phase = PhaseProgress::new(this.progress, this.progress_interval);
        let layout = Layout::new(&mut shards, this.long_runs, &phase)?;
        let show = phase.enabled() && layout.addressed_tiles >= 10_000;
        if show {
            phase.message("Building PMTiles directories...");
        }
        let metadata = tileset_metadata(metadata, this.tile_format);
        let archive = Archive::new(&layout, &metadata, extra, this.tile_compression);
        let order = layout.order;
        drop(layout.entries);

        let write_error = |e: std::io::Error| {
            Error::new(EXIT_WRITE, io_message(&this.path.to_string_lossy(), &e))
        };
        let file = this
            .file
            .as_ref()
            .expect("PMTiles output file stays open until drop");
        let head = [&archive.header[..], &archive.root, &archive.json].concat();
        let leaves_off = head.len() as u64;
        let data_off = leaves_off + archive.leaves.len() as u64;
        file.write_all_at(&head, 0).map_err(write_error)?;
        if !archive.leaves.is_empty() {
            file.write_all_at(&archive.leaves, leaves_off)
                .map_err(write_error)?;
        }
        drop(archive);

        // The tile data, in pieces written in parallel at their final offsets.
        let len = |&(s, n): &(u32, u32)| shards[s as usize].contents[n as usize].len as u64;
        let mut pieces: Vec<(usize, usize, u64, u64)> = Vec::new();
        let (mut start, mut at, mut bytes) = (0, data_off, 0u64);
        for (i, item) in order.iter().enumerate() {
            if bytes >= PIECE {
                pieces.push((start, i, at, bytes));
                (start, at, bytes) = (i, at + bytes, 0);
            }
            bytes += len(item);
        }
        pieces.push((start, order.len(), at, bytes));
        let total_pieces = pieces.len();
        let done_pieces = AtomicUsize::new(0);
        let gather = || {
            pieces
                .into_par_iter()
                .try_for_each(|(from, to, at, bytes)| {
                    let mut buf = Vec::with_capacity(bytes as usize);
                    for &(s, n) in &order[from..to] {
                        let shard = &shards[s as usize];
                        shard.data_into(&shard.contents[n as usize], spill, &mut buf)?;
                    }
                    file.write_all_at(&buf, at)?;
                    #[cfg(target_os = "linux")]
                    {
                        // SAFETY: `file` is an open file descriptor and
                        // `SYNC_FILE_RANGE_WRITE` only starts async writeback
                        // without blocking or mutating process memory.
                        unsafe {
                            libc::sync_file_range(
                                file.as_raw_fd(),
                                at as libc::off64_t,
                                buf.len() as libc::off64_t,
                                libc::SYNC_FILE_RANGE_WRITE,
                            );
                        }
                    }
                    if show {
                        let done = done_pieces.fetch_add(1, Ordering::Relaxed) + 1;
                        phase.percent("Writing PMTiles", done as f64 / total_pieces as f64);
                    }
                    crate::buf::relieve();
                    Ok(())
                })
        };
        // Reads of one file do not overlap on macOS (152,000 random reads
        // take 0.1 s on one thread and 0.15 s on eighteen), so spilled tiles
        // are read back by two threads there; on other platforms use the pool.
        #[cfg(target_os = "macos")]
        let gathered = match spill {
            Some(_) => match rayon::ThreadPoolBuilder::new().num_threads(2).build() {
                Ok(pool) => pool.install(gather),
                Err(_) => gather(),
            },
            None => gather(),
        };
        #[cfg(not(target_os = "macos"))]
        let gathered = gather();
        phase.finish();
        gathered.map_err(write_error)?;
        this.finished = true;
        Ok(())
    }
}

/// The tiles in tile-id order, the directory entries tippecanoe's conversion
/// makes for them, and the order the distinct tiles are written in.
struct Layout {
    entries: Buf<EntryV3>,
    /// (shard, content number) of each distinct tile, in archive order.
    order: Buf<(u32, u32)>,
    addressed_tiles: u64,
    tile_data_bytes: u64,
}

impl Layout {
    fn new(shards: &mut [Shard], long_runs: bool, phase: &PhaseProgress) -> Result<Layout> {
        let total_tiles: usize = shards.iter().map(|s| s.tiles.len()).sum();
        let show = phase.enabled() && total_tiles >= 10_000;
        if show {
            phase.message("Sorting PMTiles index...");
        }
        let mut tiles: Buf<(u64, u64)> = Buf::with_capacity(total_tiles);
        for (i, shard) in shards.iter_mut().enumerate() {
            let hi = (i as u64) << 32;
            for (k, &(id, n)) in shard.tiles.iter().enumerate() {
                tiles.push((id, hi | n as u64));
                if k % (1 << 16) == 0 {
                    crate::buf::relieve();
                }
            }
            shard.tiles = Buf::new();
        }
        tiles.par_sort_unstable();
        if let Some(w) = tiles.windows(2).find(|w| w[0].0 == w[1].0) {
            let t = pmtiles::tileid_to_zxy(w[0].0);
            return Err(Error::new(
                EXIT_SQLITE,
                format!(
                    "sqlite3 map insert failed: UNIQUE constraint failed: map.zoom_level, map.tile_column, map.tile_row (tile {}/{}/{} written twice)",
                    t.z, t.x, t.y
                ),
            ));
        }

        let mut content_base = Vec::with_capacity(shards.len());
        let mut total_contents = 0usize;
        for s in shards.iter() {
            content_base.push(total_contents);
            total_contents += s.contents.len();
        }
        let mut offsets: Buf<u64> = Buf::new();
        offsets.resize(total_contents, u64::MAX);
        let mut entries: Buf<EntryV3> = Buf::with_capacity(tiles.len());
        let mut order: Buf<(u32, u32)> = Buf::with_capacity(total_contents);
        let mut offset: u64 = 0;

        // As in mbtiles_map_image_to_pmtiles(), including that a run only
        // grows while the tile follows the run's first tile, so no run is
        // longer than 2 without `long_runs`.
        for (k, &(tile_id, key)) in tiles.iter().enumerate() {
            let (s, n) = ((key >> 32) as usize, (key & 0xFFFF_FFFF) as usize);
            let len = shards[s].contents[n].len;
            let oi = content_base[s] + n;
            let at = offsets[oi];
            if at != u64::MAX {
                match entries.last_mut() {
                    Some(last)
                        if last.offset == at
                            && (last.run_length == 1 || long_runs)
                            && tile_id == last.tile_id + last.run_length as u64 =>
                    {
                        last.run_length += 1;
                    }
                    _ => entries.push(EntryV3::new(tile_id, at, len, 1)),
                }
            } else {
                offsets[oi] = offset;
                entries.push(EntryV3::new(tile_id, offset, len, 1));
                order.push((s as u32, n as u32));
                offset += len as u64;
            }
            if k % (1 << 16) == 0 {
                if show {
                    phase.percent("Indexing PMTiles", (k + 1) as f64 / total_tiles as f64);
                }
                crate::buf::relieve();
            }
        }
        let addressed_tiles = tiles.len() as u64;
        drop(tiles);
        drop(offsets);

        Ok(Layout {
            entries,
            order,
            addressed_tiles,
            tile_data_bytes: offset,
        })
    }
}

/// Everything in the archive before the tile data.
struct Archive {
    header: Vec<u8>,
    root: Vec<u8>,
    json: Vec<u8>,
    leaves: Buf<u8>,
}

impl Archive {
    fn new(
        layout: &Layout,
        m: &Metadata,
        extra: &[(String, String)],
        tile_compression: bool,
    ) -> Archive {
        let (root, leaves) = make_root_leaves_buf(&layout.entries);
        let json = metadata_json(m, extra);

        let mut header = HeaderV3 {
            min_zoom: m.minzoom as u8,
            max_zoom: m.maxzoom as u8,
            min_lon_e7: (m.minlon * 10000000.0) as i32,
            min_lat_e7: (m.minlat * 10000000.0) as i32,
            max_lon_e7: (m.maxlon * 10000000.0) as i32,
            max_lat_e7: (m.maxlat * 10000000.0) as i32,
            center_zoom: m.center_z as u8,
            center_lon_e7: (m.center_lon * 10000000.0) as i32,
            center_lat_e7: (m.center_lat * 10000000.0) as i32,
            clustered: true,
            internal_compression: pmtiles::COMPRESSION_GZIP,
            tile_compression: if tile_compression {
                pmtiles::COMPRESSION_GZIP
            } else {
                pmtiles::COMPRESSION_NONE
            },
            tile_type: if m.format == "pbf" {
                pmtiles::TILETYPE_MVT
            } else if m.format == "png" {
                pmtiles::TILETYPE_PNG
            } else if m.format == "mlt" {
                TILETYPE_MLT
            } else {
                pmtiles::TILETYPE_UNKNOWN
            },
            root_dir_offset: 127,
            root_dir_bytes: root.len() as u64,
            ..Default::default()
        };
        header.json_metadata_offset = header.root_dir_offset + header.root_dir_bytes;
        header.json_metadata_bytes = json.len() as u64;
        header.leaf_dirs_offset = header.json_metadata_offset + header.json_metadata_bytes;
        header.leaf_dirs_bytes = leaves.len() as u64;
        header.tile_data_offset = header.leaf_dirs_offset + header.leaf_dirs_bytes;
        header.tile_data_bytes = layout.tile_data_bytes;
        header.addressed_tiles_count = layout.addressed_tiles;
        header.tile_entries_count = layout.entries.len() as u64;
        header.tile_contents_count = layout.order.len() as u64;

        Archive {
            header: header.serialize(),
            root,
            json,
            leaves,
        }
    }
}

const ROOT_DIR_LIMIT: usize = 16384 - 127;

#[inline]
fn push_varint(buf: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        buf.push(((value & 0x7f) as u8) | 0x80);
        value >>= 7;
    }
    buf.push(value as u8);
}

/// Streams PMTiles v3 directory serialization through gzip and aborts as soon
/// as the compressed output exceeds `limit` bytes, avoiding gigabytes of work
/// when millions of entries cannot fit in a single root directory.
fn gzip_directory_if_fits(entries: &[EntryV3], limit: usize) -> Option<Vec<u8>> {
    let mut comp = Compress::new_gzip(Compression::new(6), 15);
    let mut out = Vec::with_capacity(limit + 64);
    let mut stage = Vec::with_capacity(16 << 10);

    let flush_stage = |stage: &mut Vec<u8>, comp: &mut Compress, out: &mut Vec<u8>| -> bool {
        let mut pos = 0;
        while pos < stage.len() {
            let before = comp.total_in();
            comp.compress_vec(&stage[pos..], out, FlushCompress::None)
                .expect("deflate cannot fail with these settings");
            pos += (comp.total_in() - before) as usize;
            if out.len() > limit {
                return false;
            }
            if pos < stage.len() {
                out.reserve(1024);
            }
        }
        stage.clear();
        true
    };

    push_varint(&mut stage, entries.len() as u64);

    let mut last_id = 0u64;
    for entry in entries {
        push_varint(&mut stage, entry.tile_id.wrapping_sub(last_id));
        last_id = entry.tile_id;
        if stage.len() >= (16 << 10) - 16 && !flush_stage(&mut stage, &mut comp, &mut out) {
            return None;
        }
    }
    for entry in entries {
        push_varint(&mut stage, entry.run_length as u64);
        if stage.len() >= (16 << 10) - 16 && !flush_stage(&mut stage, &mut comp, &mut out) {
            return None;
        }
    }
    for entry in entries {
        push_varint(&mut stage, entry.length as u64);
        if stage.len() >= (16 << 10) - 16 && !flush_stage(&mut stage, &mut comp, &mut out) {
            return None;
        }
    }
    for i in 0..entries.len() {
        if i > 0
            && entries[i].offset
                == entries[i - 1]
                    .offset
                    .wrapping_add(entries[i - 1].length as u64)
        {
            push_varint(&mut stage, 0);
        } else {
            push_varint(&mut stage, entries[i].offset.wrapping_add(1));
        }
        if stage.len() >= (16 << 10) - 16 && !flush_stage(&mut stage, &mut comp, &mut out) {
            return None;
        }
    }
    if !stage.is_empty() && !flush_stage(&mut stage, &mut comp, &mut out) {
        return None;
    }

    loop {
        let status = comp
            .compress_vec(&[], &mut out, FlushCompress::Finish)
            .expect("deflate cannot fail with these settings");
        if out.len() > limit {
            return None;
        }
        if status == Status::StreamEnd {
            break;
        }
        out.reserve(1024);
    }
    Some(out)
}

/// tippecanoe's `make_root_leaves()` with gzip, making the same bytes, with
/// early abort for the root-only check and leaves compressed in parallel.
pub fn make_root_leaves(entries: &[EntryV3]) -> (Vec<u8>, Vec<u8>) {
    let (root, leaves) = make_root_leaves_buf(entries);
    (root, leaves.to_vec())
}

fn make_root_leaves_buf(entries: &[EntryV3]) -> (Vec<u8>, Buf<u8>) {
    if let Some(whole) = gzip_directory_if_fits(entries, ROOT_DIR_LIMIT) {
        return (whole, Buf::new());
    }
    let mut leaf_size = 4096;
    loop {
        if let Some(built) = try_build_root_leaves(entries, leaf_size) {
            return built;
        }
        leaf_size *= 2;
    }
}

/// Compresses leaves of `leaf_size` entries in parallel and returns `(root,
/// leaves)` only when the root directory fits under `ROOT_DIR_LIMIT`.
fn try_build_root_leaves(entries: &[EntryV3], leaf_size: usize) -> Option<(Vec<u8>, Buf<u8>)> {
    let mut leaves: Vec<Vec<u8>> = entries
        .par_chunks(leaf_size)
        .map(|leaf| gzip(&pmtiles::serialize_directory(leaf), false))
        .collect();
    let mut root_entries = Vec::with_capacity(leaves.len());
    let mut total_bytes = 0usize;
    for (i, leaf) in leaves.iter().enumerate() {
        root_entries.push(EntryV3::new(
            entries[i * leaf_size].tile_id,
            total_bytes as u64,
            leaf.len() as u32,
            0,
        ));
        total_bytes += leaf.len();
    }
    let root = gzip(&pmtiles::serialize_directory(&root_entries), false);
    if root.len() >= ROOT_DIR_LIMIT {
        return None;
    }
    let mut leaves_bytes = Buf::with_capacity(total_bytes);
    let mut copied = 0usize;
    for leaf in &mut leaves {
        leaves_bytes.extend_from_slice(leaf);
        copied += leaf.len();
        *leaf = Vec::new();
        if copied >= (4 << 20) {
            copied = 0;
            crate::buf::relieve();
        }
    }
    Some((root, leaves_bytes))
}

fn out(state: &mut JsonWriter<'_>, k: &str, v: &str) {
    state.json_comma_newline();
    state.json_write_string(k);
    state.json_write_string(v);
}

/// tippecanoe's `metadata_to_pmtiles_json()`: the metadata JSON, gzipped.
pub fn metadata_to_pmtiles_json(m: &Metadata) -> Vec<u8> {
    metadata_json(m, &[])
}

/// The metadata JSON with more string keys at the end, gzipped.
fn metadata_json(m: &Metadata, extra: &[(String, String)]) -> Vec<u8> {
    let mut buf = String::new();
    {
        let mut state = JsonWriter::new_string(&mut buf);

        state.json_write_hash();
        state.json_write_newline();

        out(&mut state, "name", &m.name);
        out(&mut state, "format", &m.format);
        out(&mut state, "type", &m.type_);
        out(&mut state, "description", &m.description);
        out(&mut state, "version", &m.version.to_string());
        if !m.attribution.is_empty() {
            out(&mut state, "attribution", &m.attribution);
        }
        if !m.strategies_json.is_empty() {
            state.json_comma_newline();
            state.json_write_string("strategies");
            state.json_write_json(&m.strategies_json);
        }
        if !m.decisions_json.is_empty() {
            state.json_comma_newline();
            state.json_write_string("tippecanoe_decisions");
            state.json_write_json(&m.decisions_json);
        }

        out(&mut state, "generator", &m.generator);
        out(&mut state, "generator_options", &m.generator_options);

        let bounds2 = to_string_double(m.minlon2)
            + ","
            + &to_string_double(m.minlat2)
            + ","
            + &to_string_double(m.maxlon2)
            + ","
            + &to_string_double(m.maxlat2);
        out(&mut state, "antimeridian_adjusted_bounds", &bounds2);

        if !m.vector_layers_json.is_empty() {
            state.json_comma_newline();
            state.json_write_string("vector_layers");
            state.json_write_json(&m.vector_layers_json);
        }
        if !m.tilestats_json.is_empty() {
            state.json_comma_newline();
            state.json_write_string("tilestats");
            state.json_write_json(&m.tilestats_json);
        }
        for (k, v) in extra {
            out(&mut state, k, v);
        }

        state.json_write_newline();
        state.json_end_hash();
        state.json_write_newline();
    }
    gzip(buf.as_bytes(), false)
}
