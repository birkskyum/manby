//! Reading a tile's input: what tippecanoe's `next_feature` does for every
//! feature of a tile, including writing the features out for the next zoom.
//!
//! tippecanoe does this again for every retry of a tile and every pass of a
//! zoom, but the results are always the same, so here it happens once and the
//! candidates are kept.

use std::collections::{BTreeSet, HashMap};

use flate2::{Compress, Compression, FlushCompress};
use tippecanoe::clip::{clip_lines, clip_point, remove_noop, simple_clip_poly};
use tippecanoe::geometry::VT_END;
use tippecanoe::geometry::{
    Draw, DrawVec, VT_LINE, VT_LINETO, VT_MOVETO, VT_POINT, VT_POLYGON, point_within_tile,
    quick_check,
};
use tippecanoe::mvt::{MVT_LINESTRING, MVT_POINT, MVT_POLYGON, MVT_STRING, MVT_UINT, MvtValue};
use tippecanoe::options::*;
use tippecanoe::projection::decode_index;
use tippecanoe::serial::{
    FEATURE_ADDED_FOR_MULTIPLIER_DENSITY, FEATURE_DROPPED, FEATURE_KEPT, serialize_byte,
    serialize_int, serialize_long_long, serialize_uint, serialize_ulong_long,
};
use tippecanoe::text::bit_reverse;

use super::engine::Ctx;
use super::util::{par_ranges, shift_right};
use crate::buf::Buf;
use crate::mem::{Place, Spool, Stored};
use crate::store::Attr;
use crate::store::{Chunked, Geometry, get_varint, put_varint};
use std::sync::Arc;
use tippecanoe::serial::SerialVal;

/// `pow(2, 64)`.
const TWO_TO_THE_64: f64 = 18446744073709551616.0;

/// How much one parallel read job reads at least: vertices, and a few for
/// each feature.
const READ_WEIGHT: u64 = 1 << 17;
const FEATURE_WEIGHT: u64 = 8;

/// Splits a sequence of weighted items into at most `width` consecutive
/// ranges of about equal weight, each of at least `READ_WEIGHT`.
fn split_by_weight(
    weights: impl ExactSizeIterator<Item = u64> + Clone,
    width: usize,
) -> Vec<(std::ops::Range<usize>, u64)> {
    let n = weights.len();
    let total: u64 = weights.clone().sum();
    let parts = (total / READ_WEIGHT).clamp(1, width.max(1) as u64);
    let mut out = Vec::with_capacity(parts as usize);
    let mut first = 0;
    let mut seen = 0u64;
    let mut cut = 0u64;
    for (i, w) in weights.enumerate() {
        seen += w;
        if seen * parts >= total * (out.len() as u64 + 1) && (out.len() as u64) + 1 < parts {
            out.push((first..i + 1, seen - cut));
            first = i + 1;
            cut = seen;
        }
    }
    if first < n || out.is_empty() {
        out.push((first..n, total - cut));
    }
    out
}

/// How many features of a tile input a run holds at most, so that reading
/// can be split at run boundaries.
const RUN: u32 = 4096;
const RUN_VERTICES: u32 = 1 << 15;

/// No feature: the run is the first of its input.
const NO_FEATURE: u32 = u32::MAX;

/// About the bytes that reading a tile holds for each feature and vertex of
/// its input: the candidate, its gap and packed geometry, the input itself and
/// the children's inputs.
const READ_PER_FEATURE: u64 = 48;
const READ_PER_VERTEX: u64 = 4;
/// About the bytes that making a tile holds for each feature it keeps and
/// its vertices: the kept feature, its geometry and attributes, and the
/// encoder's records of it.
const MAKE_PER_FEATURE: u64 = 200;
const MAKE_PER_VERTEX: u64 = 16;

/// Flush a child tile buffer to `child_spool` at a run boundary once it reaches
/// this size, keeping child assembly on bounded heap buffers instead of growing
/// `manby-memory` file regions by doubling.
const CHILD_FLUSH_BYTES: usize = 256 << 10;
/// Maximum total size of a child input kept as a single packed `Place` (so
/// millions of small high-zoom tiles still park into 40-byte `Parked` slots).
const CHILD_SINGLE_MAX: usize = 512 << 10;

/// A run of features in a tile input.
#[derive(Clone, Copy, Debug)]
struct Run {
    /// Chunk index in `InputData::Chunks`, or `0` for `InputData::Single`.
    chunk: u32,
    /// Where the run starts in its chunk or single byte slice.
    start: u64,
    count: u32,
    /// The features' vertices.
    vertices: u32,
    /// The feature before the run, or `NO_FEATURE`.
    prev: u32,
}

enum InputData {
    Single(Stored),
    /// A large tile input streamed directly into `spool` in bounded chunks,
    /// read one chunk at a time so multi-GB inputs never sit in memory whole.
    Chunks {
        spool: Arc<Spool>,
        chunks: Vec<Place>,
    },
}

/// The input of one tile: what tippecanoe writes into the temporary file for
/// it. Only the clipped geometry and the gap change on the way down;
/// everything else comes from the store.
///
/// The features are kept compact, since the inputs of whole zoom levels wait
/// in memory. For each feature: its store index as the difference from the
/// one before it in the run, its gap, and its geometry, each vertex as the
/// op and the differences of its coordinates, divided by `2^shift`, from the
/// vertex before. Numbers are varints, signed ones zigzag.
pub struct TileInput {
    pub z: i32,
    pub x: u32,
    pub y: u32,
    /// The first tile reads every feature of the store.
    pub root: bool,
    data: InputData,
    /// The parts that the parent's read chunks wrote, until `store_inputs`.
    pending: Vec<ChildPart>,
    runs: Vec<Run>,
    count: usize,
    vertices: u64,
    /// The last feature, which the next part's first run follows.
    last: u32,
    shift: u32,
    /// With `-at`: the parent stopped early, so the tile is made only once
    /// its zoom level drops features.
    pub skip_unless_dropping: bool,
    /// With `-at`: tippecanoe's `estimated_complexity` of the tile, if it is
    /// known without counting the bytes of its temporary file.
    pub complexity: Option<i64>,
}

/// A tile input in its zoom level's spool, kept without the spool, which the
/// level holds: a level keeps one for each of its tiles until the level is
/// written, which at high zooms can be millions, so it is small.
///
/// Its fields leave no gaps, so that blocks of them can be stored as bytes.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Parked {
    pub x: u32,
    pub y: u32,
    /// Where its bytes are: a `Place` packed small.
    at: u64,
    len: u32,
    count: u32,
    vertices: u32,
    shard: u8,
    shift: u8,
    pub skip_unless_dropping: bool,
    _pad: u8,
    /// `TileInput::complexity`, or `NO_COMPLEXITY`.
    complexity: i64,
}

const _: () = assert!(std::mem::size_of::<Parked>() == 40);

const NO_COMPLEXITY: i64 = i64::MIN;

impl Parked {
    /// The input again, its bytes in `spool`, at zoom `z`.
    pub fn input(&self, z: i32, spool: &Arc<Spool>) -> TileInput {
        TileInput {
            z,
            x: self.x,
            y: self.y,
            root: false,
            data: InputData::Single(
                crate::mem::Place::with_shard_byte(self.at, self.len as u64, self.shard)
                    .stored(spool, 0),
            ),
            pending: Vec::new(),
            runs: Vec::new(),
            count: self.count as usize,
            vertices: self.vertices as u64,
            last: NO_FEATURE,
            shift: self.shift as u32,
            skip_unless_dropping: self.skip_unless_dropping,
            complexity: self.complexity(),
        }
    }

    /// A stand-in for `input`, kept whole elsewhere as number `i`.
    pub fn stand_in(input: &TileInput, i: usize) -> Parked {
        Parked {
            x: input.x,
            y: input.y,
            at: i as u64,
            len: 0,
            shard: 0,
            shift: 0,
            skip_unless_dropping: input.skip_unless_dropping,
            count: 0,
            vertices: 0,
            _pad: 0,
            complexity: NO_COMPLEXITY,
        }
    }

    /// For a stand-in, the number it was given.
    pub fn index(&self) -> usize {
        self.at as usize
    }

    pub fn complexity(&self) -> Option<i64> {
        (self.complexity != NO_COMPLEXITY).then_some(self.complexity)
    }

    /// Sets the complexity, as the first read of the tile counted it.
    pub fn set_complexity(&mut self, c: i64) {
        debug_assert_ne!(c, NO_COMPLEXITY);
        self.complexity = c;
    }

    /// `TileInput::working_set`, for an input that is not a stand-in.
    pub fn working_set(&self, o: &super::TileOptions) -> u64 {
        working_set(self.count as u64, self.vertices as u64, o)
    }
}

impl TileInput {
    /// Hash the actual clipped inputs to a branch, including buffer copies,
    /// gaps, and the features in the order the children will see them.
    pub(super) fn branch_key(&self, ctx: &Ctx<'_>, recipe: u128) -> crate::Result<[u8; 16]> {
        use std::hash::Hash;
        let o = ctx.o;
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        (
            recipe,
            o.minzoom,
            o.maxzoom,
            o.basezoom,
            o.droprate.to_bits(),
            o.geometry_scale,
            o.cluster_maxzoom,
            self.z,
            self.x,
            self.y,
            self.count,
        )
            .hash(&mut h);
        let loaded = match &self.data {
            InputData::Single(stored) => Some(stored.load_sequential()?),
            InputData::Chunks { .. } => None,
        };
        let layout = self.layout(loaded.as_deref());
        let mut cursor = layout.cursor(0..layout.runs.len());
        let mut geom = DrawVec::new();
        let mut bbox = [0i64; 4];
        let mut scanned = 0usize;
        while let Some((fi, gap)) = cursor.next(&mut geom, &mut bbox)? {
            scanned += 1;
            crate::buf::scan_checkpoint(scanned);
            let f = &ctx.store.features[fi as usize];
            // Absolute row numbers shift after a deletion. The ordered stream
            // already captures tie breaks. Only input-order modes use seq later.
            (gap, f.layer, geom.len()).hash(&mut h);
            if o.p(P_INPUT_ORDER) || o.retain_points_multiplier > 1 {
                f.seq.hash(&mut h);
            }
            super::cache::hash_feature(&mut h, ctx.store, fi as usize);
            for d in &geom {
                (d.op, d.x, d.y).hash(&mut h);
            }
            geom.clear();
        }
        Ok(h.digest128().to_le_bytes())
    }

    /// The input as a `Parked`, if its bytes are in `spool` with its runs
    /// and so all that is left of it is where they are.
    pub fn park(&self, spool: &Arc<Spool>) -> Option<Parked> {
        let InputData::Single(stored) = &self.data else {
            return None;
        };
        let place = stored.place_in(spool)?;
        let small = |v: u64| u32::try_from(v).ok();
        if self.root
            || !self.pending.is_empty()
            || !self.runs.is_empty()
            || self.complexity == Some(NO_COMPLEXITY)
        {
            return None;
        }
        Some(Parked {
            x: self.x,
            y: self.y,
            at: place.at,
            len: small(place.len)?,
            shard: place.shard_byte(),
            shift: u8::try_from(self.shift).ok()?,
            skip_unless_dropping: self.skip_unless_dropping,
            count: small(self.count as u64)?,
            vertices: small(self.vertices)?,
            _pad: 0,
            complexity: self.complexity.unwrap_or(NO_COMPLEXITY),
        })
    }

    /// The first tile, which reads every feature of the store.
    pub fn root(z: i32, x: u32, y: u32, features: usize, complexity: i64) -> TileInput {
        TileInput {
            z,
            x,
            y,
            root: true,
            data: InputData::Single(Stored::Mem(Buf::new())),
            pending: Vec::new(),
            runs: Vec::new(),
            count: features,
            vertices: 0,
            last: NO_FEATURE,
            shift: 0,
            skip_unless_dropping: false,
            complexity: Some(complexity),
        }
    }

    fn empty(z: i32, x: u32, y: u32, shift: u32) -> TileInput {
        TileInput {
            z,
            x,
            y,
            root: false,
            data: InputData::Single(Stored::Mem(Buf::new())),
            pending: Vec::new(),
            runs: Vec::new(),
            count: 0,
            vertices: 0,
            last: NO_FEATURE,
            shift,
            skip_unless_dropping: false,
            complexity: None,
        }
    }

    /// About how much memory reading and making the tile takes.
    pub fn working_set(&self, store: &crate::store::FeatureStore, o: &super::TileOptions) -> u64 {
        let vertices = if self.root {
            store.geometry.vertices()
        } else {
            self.vertices
        };
        working_set(self.count as u64, vertices, o)
    }

    /// Appends a part that one read chunk of the parent wrote.
    fn append(&mut self, mut part: ChildPart) {
        if let Some(first) = part.runs.first_mut() {
            first.prev = self.last;
        }
        self.count += part.count;
        self.vertices += part.vertices;
        if part.count > 0 {
            self.last = part.last;
        }
        if !part.runs.is_empty() {
            self.pending.push(part);
        }
    }

    /// The runs and the features, from the input's bytes or chunks.
    fn layout<'a>(&'a self, bytes: Option<&'a [u8]>) -> Layout<'a> {
        match &self.data {
            InputData::Chunks { spool, chunks } => Layout {
                runs: self.runs.clone(),
                data: LayoutData::Chunks { spool, chunks },
                shift: self.shift,
            },
            InputData::Single(Stored::Mem(_)) => Layout {
                runs: self.runs.clone(),
                data: LayoutData::Single(bytes.unwrap_or(&[])),
                shift: self.shift,
            },
            InputData::Single(Stored::Spooled { .. }) => {
                let bytes = bytes.unwrap_or(&[]);
                let mut pos = 0;
                let n = get_varint(bytes, &mut pos) as usize;
                let mut runs = Vec::with_capacity(n);
                for _ in 0..n {
                    let start = get_varint(bytes, &mut pos);
                    let count = get_varint(bytes, &mut pos) as u32;
                    let vertices = get_varint(bytes, &mut pos) as u32;
                    let prev = (get_varint(bytes, &mut pos) as u32).wrapping_sub(1);
                    runs.push(Run {
                        chunk: 0,
                        start,
                        count,
                        vertices,
                        prev,
                    });
                }
                Layout {
                    runs,
                    data: LayoutData::Single(&bytes[pos..]),
                    shift: self.shift,
                }
            }
        }
    }

    /// The runs, as they go before the features in its stored bytes.
    fn encode_runs(runs: &[Run], out: &mut Vec<u8>) {
        put_varint(out, runs.len() as u64);
        for r in runs {
            put_varint(out, r.start);
            put_varint(out, r.count as u64);
            put_varint(out, r.vertices as u64);
            put_varint(out, r.prev.wrapping_add(1) as u64);
        }
    }
}

/// About how much memory reading and making a tile of `count` features and
/// `vertices` vertices takes. Reading holds every feature of the input, and
/// making the tile the features it keeps, of which there are at most the
/// feature limit.
fn working_set(count: u64, vertices: u64, o: &super::TileOptions) -> u64 {
    let kept = if o.p(P_FEATURE_LIMIT) {
        count
    } else {
        count.min(o.max_tile_features as u64)
    };
    let kept_vertices = (vertices as u128 * kept as u128 / count.max(1) as u128) as u64;
    let make_vertices = if o.p(P_KILOBYTE_LIMIT) {
        kept_vertices * MAKE_PER_VERTEX
    } else {
        // `make_tile` simplifies unsimplified geometry every 10 MB and targets
        // `max_tile_size`, so a tile never holds all unsimplified vertices at once.
        (kept_vertices * MAKE_PER_VERTEX).min((o.max_tile_size as u64).max(1 << 20) * 64)
    };
    count * READ_PER_FEATURE + vertices * READ_PER_VERTEX + kept * MAKE_PER_FEATURE + make_vertices
}

enum LayoutData<'a> {
    Single(&'a [u8]),
    Chunks {
        spool: &'a Spool,
        chunks: &'a [Place],
    },
}

/// An input's runs and features, ready to read.
struct Layout<'a> {
    runs: Vec<Run>,
    data: LayoutData<'a>,
    shift: u32,
}

impl Layout<'_> {
    /// Splits the runs into at most `parts` groups of about equal feature counts.
    fn groups(&self, width: usize) -> Vec<std::ops::Range<usize>> {
        split_by_weight(
            self.runs
                .iter()
                .map(|r| r.vertices as u64 + FEATURE_WEIGHT * r.count as u64),
            width,
        )
        .into_iter()
        .map(|(r, _)| r)
        .collect()
    }

    fn cursor(&self, runs: std::ops::Range<usize>) -> Cursor<'_> {
        Cursor {
            layout: self,
            first_run: runs.start,
            next_run: runs.start,
            end: runs.end,
            left: 0,
            pos: 0,
            base: 0,
            last_point: (0, 0),
            loaded_chunk: u32::MAX,
            chunk_buf: Vec::new(),
        }
    }
}

fn put_zigzag(out: &mut impl crate::store::Bytes, v: i64) {
    put_varint(out, ((v << 1) ^ (v >> 63)) as u64);
}

fn get_zigzag(data: &[u8], pos: &mut usize) -> i64 {
    let v = get_varint(data, pos);
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// Stores the inputs in `spool`: small inputs as one packed piece so they park
/// into 40-byte `Parked` slots, and large/streamed inputs as their list of
/// chunks in `spool` without copying or touching `manby-memory`.
pub fn store_inputs(inputs: &mut [TileInput], spool: &Arc<Spool>) -> crate::Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    for t in inputs.iter_mut() {
        let pending = std::mem::take(&mut t.pending);
        let any_chunked = pending.iter().any(|p| !p.chunks.is_empty());
        let tail_bytes: usize = pending.iter().map(|p| p.data.len()).sum();
        if !any_chunked && tail_bytes < CHILD_SINGLE_MAX {
            let mut runs = Vec::with_capacity(pending.iter().map(|p| p.runs.len()).sum());
            let mut off = 0u64;
            for p in &pending {
                for &(mut r) in &p.runs {
                    r.chunk = 0;
                    r.start += off;
                    runs.push(r);
                }
                off += p.data.len() as u64;
            }
            let mut header = Vec::new();
            TileInput::encode_runs(&runs, &mut header);
            let mut pieces: Vec<&[u8]> = Vec::with_capacity(pending.len() + 1);
            pieces.push(&header);
            for p in &pending {
                if !p.data.is_empty() {
                    pieces.push(&p.data);
                }
            }
            t.data = InputData::Single(spool.store_parts(&pieces)?);
            t.runs.clear();
        } else {
            let mut chunks = Vec::with_capacity(
                pending
                    .iter()
                    .map(|p| p.chunks.len() + usize::from(!p.data.is_empty()))
                    .sum(),
            );
            let mut runs = Vec::with_capacity(pending.iter().map(|p| p.runs.len()).sum());
            for p in pending {
                let base_chunk = chunks.len() as u32;
                chunks.extend(p.chunks);
                if !p.data.is_empty() {
                    let place = spool
                        .store(&p.data)?
                        .place_in(spool)
                        .expect("stored in spool");
                    chunks.push(place);
                }
                for mut r in p.runs {
                    r.chunk += base_chunk;
                    runs.push(r);
                }
            }
            t.data = InputData::Chunks {
                spool: spool.clone(),
                chunks,
            };
            t.runs = runs;
        }
        crate::buf::relieve();
    }
    Ok(())
}

/// Reads the features of some runs of a tile input in order.
struct Cursor<'a> {
    layout: &'a Layout<'a>,
    first_run: usize,
    next_run: usize,
    end: usize,
    left: u32,
    pos: usize,
    base: u32,
    last_point: (i64, i64),
    loaded_chunk: u32,
    chunk_buf: Vec<u8>,
}

impl Cursor<'_> {
    /// The feature before the first run.
    fn prev(&self) -> Option<u32> {
        match self.layout.runs.get(self.first_run).map(|r| r.prev) {
            Some(NO_FEATURE) | None => None,
            Some(p) => Some(p),
        }
    }

    /// The next feature: its store index and gap. Its geometry goes into
    /// `geometry`, and the bounds of its points into `bbox`.
    fn next(
        &mut self,
        geometry: &mut DrawVec,
        bbox: &mut [i64; 4],
    ) -> crate::Result<Option<(u32, u64)>> {
        while self.left == 0 {
            if self.next_run >= self.end {
                return Ok(None);
            }
            let r = self.layout.runs[self.next_run];
            self.next_run += 1;
            self.left = r.count;
            self.pos = r.start as usize;
            self.base = 0;
            self.last_point = (0, 0);
            if let LayoutData::Chunks { spool, chunks } = self.layout.data
                && r.chunk != self.loaded_chunk
            {
                chunks[r.chunk as usize].read_into(spool, 0, &mut self.chunk_buf)?;
                self.loaded_chunk = r.chunk;
            }
        }
        self.left -= 1;
        let data = match self.layout.data {
            LayoutData::Single(b) => b,
            LayoutData::Chunks { .. } => &self.chunk_buf,
        };
        let shift = self.layout.shift;
        let fi = (self.base as i64 + get_zigzag(data, &mut self.pos)) as u32;
        self.base = fi;
        let gap = get_varint(data, &mut self.pos);
        let n = get_varint(data, &mut self.pos) as usize;
        // Empty geometries never enter a child. Zero denotes a single
        // MoveTo relative to the previous single point in this run.
        if n == 0 {
            self.last_point.0 += get_zigzag(data, &mut self.pos);
            self.last_point.1 += get_zigzag(data, &mut self.pos);
            let (x, y) = (self.last_point.0 << shift, self.last_point.1 << shift);
            geometry.push(Draw::new(VT_MOVETO, x, y));
            *bbox = [x, y, x, y];
            return Ok(Some((fi, gap)));
        }
        geometry.reserve(n);
        *bbox = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        let (mut x, mut y) = (0i64, 0i64);
        for _ in 0..n {
            let op = data[self.pos] as i8;
            self.pos += 1;
            if op == VT_MOVETO || op == VT_LINETO {
                x += get_zigzag(data, &mut self.pos);
                y += get_zigzag(data, &mut self.pos);
                let (wx, wy) = (x << shift, y << shift);
                bbox[0] = bbox[0].min(wx);
                bbox[1] = bbox[1].min(wy);
                bbox[2] = bbox[2].max(wx);
                bbox[3] = bbox[3].max(wy);
                geometry.push(Draw::new(op, wx, wy));
            } else {
                geometry.push(Draw::new(op, 0, 0));
            }
        }
        Ok(Some((fi, gap)))
    }
}

/// A feature that survived reading: a candidate for the tile.
#[derive(Clone, Copy, Debug)]
pub struct Cand {
    pub fi: u32,
    pub dropped: i32,
    pub geom_start: u64,
    pub geom_len: u32,
    /// Rate-dropped points elided immediately before this candidate so low zooms
    /// do not materialize millions of candidates that `make_tile` skips.
    pub elided_before: u32,
}

const _: () = assert!(std::mem::size_of::<Cand>() == 24);

/// Whether making a tile at zoom `z` looks at the candidates' gaps: only
/// the densest-as-needed options do, and clustering only where it does not
/// cluster by distance.
pub fn needs_gaps(o: &super::TileOptions, z: i32) -> bool {
    let by_distance = z <= o.cluster_maxzoom && o.cluster_distance != 0;
    !by_distance
        && (o.a(A_DROP_DENSEST_AS_NEEDED)
            || o.a(A_COALESCE_DENSEST_AS_NEEDED)
            || o.a(A_CLUSTER_DENSEST_AS_NEEDED))
}

/// What some options add to a candidate.
#[derive(Clone, Copy, Debug)]
pub struct CandExtra {
    pub edge_start: u32,
    pub edge_len: u32,
    /// `NO_LIST` for the feature's own attributes without nulls, or an index
    /// into `ReadTile::attr_lists` when the filter excluded some.
    pub attrs: u32,
    /// `NO_LIST`, or an index into `ReadTile::full` for the full keys and
    /// values that a feature from the prefilter arrives with.
    pub full: u32,
}

impl CandExtra {
    pub const NONE: CandExtra = CandExtra {
        edge_start: 0,
        edge_len: 0,
        attrs: NO_LIST,
        full: NO_LIST,
    };
}

pub const NO_LIST: u32 = u32::MAX;

/// What reading a tile produced.
pub struct ReadTile {
    pub z: i32,
    pub x: u32,
    pub y: u32,
    pub cands: Chunked<Cand>,
    /// For each candidate, its gap, if `needs_gaps`.
    pub gaps: Chunked<u64>,
    /// For each candidate, if an option needs them: its shared edge nodes,
    /// filtered attributes, or prefilter keys and values.
    pub extras: Chunked<CandExtra>,
    pub geom: Geoms,
    pub edges: Chunked<Draw>,
    pub attr_lists: Chunked<Vec<Attr>>,
    pub full: Vec<(Vec<Arc<String>>, Vec<SerialVal>)>,
    pub original_features: i64,
    pub unclipped_features: i64,
    pub minzoom_feature_pending: bool,
    /// Rate-dropped points elided after the last candidate.
    pub elided_tail: u64,
    /// Whether any elided point had `feature_minzoom > z + 1` (for `-at`).
    pub elided_dropping_by_rate: bool,
    /// The inputs of the tiles at the next zoom written, in tile order.
    pub children: Vec<TileInput>,
    pub skip_unless_dropping: bool,
    /// With `-at`: tippecanoe's `estimated_complexity`, as far as it matters.
    pub complexity: i64,
}

impl ReadTile {
    /// Candidate `i`'s gap, when `needs_gaps` for the tile.
    pub fn gap(&self, i: usize) -> u64 {
        self.gaps[i]
    }

    /// The candidate's geometry, which may be decoded into `scratch`.
    pub fn cand_geom<'a>(&'a self, c: &Cand, scratch: &'a mut DrawVec) -> &'a [Draw] {
        self.geom
            .get(c.geom_start as usize, c.geom_len as usize, scratch)
    }

    /// What options add to candidate `i`.
    pub fn extra(&self, i: usize) -> CandExtra {
        if self.extras.is_empty() {
            CandExtra::NONE
        } else {
            self.extras[i]
        }
    }

    pub fn cand_edges(&self, i: usize) -> &[Draw] {
        let e = self.extra(i);
        self.edges.slice(e.edge_start as usize, e.edge_len as usize)
    }
}

/// Geometry that one read chunk wrote. Each candidate's vertices are packed
/// in a fixed width, so that decoding is quick as well as the bytes few:
/// a byte with the power of two that divides every coordinate, a byte with
/// the bit width `w` of the deltas, the first vertex as zigzag varints, then
/// for each further vertex, `1 + 2 * w` bits: lineto rather than moveto, and
/// the zigzag deltas of x and y. A candidate whose deltas are wider, or that
/// has other ops, is written as `store::Geometry` writes it after `PLAIN`.
pub struct GeomPart {
    bytes: Buf<u8>,
}

const PLAIN: u8 = 0xFF;
const MAX_WIDTH: u32 = 28;
/// Bytes after a part's last candidate, so that a decoder can always read
/// eight bytes at once.
const PADDING: usize = 8;

impl GeomPart {
    fn new() -> GeomPart {
        GeomPart { bytes: Buf::new() }
    }

    /// Where the next candidate's geometry starts.
    fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Room for `features` with `vertices` in all: points take about 11
    /// bytes, other vertices fewer. Room that is not written takes no memory.
    fn reserve(&mut self, features: usize, vertices: usize) {
        self.bytes.reserve(features * 3 + vertices * 8);
    }

    fn extend(&mut self, g: &[Draw], scratch: &mut Vec<u8>) {
        let Some(first) = g.first() else { return };
        let mut simple = first.op == VT_MOVETO;
        let mut bits_or = 0u64;
        for d in g {
            simple &= d.op == VT_MOVETO || d.op == VT_LINETO;
            bits_or |= d.x as u64 | d.y as u64;
        }
        let shift = bits_or.trailing_zeros().min(32);
        let zz = |v: i64| ((v << 1) ^ (v >> 63)) as u64;
        let mut wide = 0u64;
        let mut px = first.x;
        let mut py = first.y;
        for d in &g[1..] {
            wide |= zz((d.x - px) >> shift) | zz((d.y - py) >> shift);
            px = d.x;
            py = d.y;
        }
        let w = 64 - wide.leading_zeros();
        if !simple || w > MAX_WIDTH {
            self.bytes.push(PLAIN);
            Geometry::encode(&mut self.bytes, g);
            return;
        }
        let bits = 1 + 2 * w;
        scratch.clear();
        scratch.reserve(2 + 20 + ((g.len() - 1) * bits as usize).div_ceil(8) + 8);
        scratch.push(shift as u8);
        scratch.push(w as u8);
        put_varint(scratch, zz(first.x >> shift));
        put_varint(scratch, zz(first.y >> shift));
        let (mut acc, mut n) = (0u64, 0u32);
        let mut px = first.x;
        let mut py = first.y;
        for d in &g[1..] {
            let e = (d.op == VT_LINETO) as u64
                | zz((d.x - px) >> shift) << 1
                | zz((d.y - py) >> shift) << (1 + w);
            px = d.x;
            py = d.y;
            acc |= e << n;
            n += bits;
            while n >= 8 {
                scratch.push(acc as u8);
                acc >>= 8;
                n -= 8;
            }
        }
        if n > 0 {
            scratch.push(acc as u8);
        }
        self.bytes.extend_from_slice(scratch);
    }

    /// Fills `out` with the vertices of the candidate at the start of `data`.
    fn decode(data: &[u8], out: &mut [Draw]) {
        let shift = data[0];
        if shift == PLAIN {
            Geometry::decode_slice(&data[1..], 0, out);
            return;
        }
        let w = data[1] as u32;
        let mut pos = 2;
        let unzz = |v: u64| (v >> 1) as i64 ^ -((v & 1) as i64);
        let mut x = unzz(get_varint(data, &mut pos));
        let mut y = unzz(get_varint(data, &mut pos));
        let mask = (1u64 << w) - 1;
        let bits = (1 + 2 * w) as usize;
        let mut at = pos * 8;
        let (first, rest) = out.split_first_mut().unwrap();
        *first = Draw::new(VT_MOVETO, x << shift, y << shift);
        for o in rest {
            let b = at >> 3;
            let v = u64::from_le_bytes(data[b..b + 8].try_into().unwrap()) >> (at & 7);
            at += bits;
            x += unzz((v >> 1) & mask);
            y += unzz((v >> (1 + w)) & mask);
            let op = if v & 1 == 0 { VT_MOVETO } else { VT_LINETO };
            *o = Draw::new(op, x << shift, y << shift);
        }
    }
}

/// The geometry of a read tile's candidates, as the read chunks wrote it.
#[derive(Default)]
pub struct Geoms {
    parts: Vec<Buf<u8>>,
    ends: Vec<usize>,
}

impl Geoms {
    pub fn len(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    pub fn append(&mut self, mut part: GeomPart) {
        if part.bytes.is_empty() {
            return;
        }
        part.bytes.resize(part.bytes.len() + PADDING, 0);
        part.bytes.shrink_to_fit();
        self.ends.push(self.len() + part.bytes.len());
        self.parts.push(part.bytes);
    }

    /// Appends one candidate's geometry, as the prefilter's are.
    pub fn push(&mut self, g: Vec<Draw>) {
        let mut part = GeomPart::new();
        let mut scratch = Vec::new();
        part.extend(&g, &mut scratch);
        self.append(part);
    }

    /// The `len` vertices from byte `start`, decoded into `scratch`.
    pub fn get<'a>(&'a self, start: usize, len: usize, scratch: &'a mut DrawVec) -> &'a [Draw] {
        scratch.clear();
        scratch.resize(len, Draw::new(0, 0, 0));
        self.get_into(start, scratch);
        scratch
    }

    /// Fills `out` with the `out.len()` vertices from byte `start`.
    fn get_into(&self, start: usize, out: &mut [Draw]) {
        if out.is_empty() {
            return;
        }
        let p = if self.parts.len() == 1 {
            0
        } else {
            self.ends.partition_point(|&e| e <= start)
        };
        let off = start - if p == 0 { 0 } else { self.ends[p - 1] };
        GeomPart::decode(&self.parts[p][off..], out);
    }
}

/// Zoom-level values that reading needs.
#[derive(Clone, Copy)]
pub struct ReadParams {
    pub nextzoom: i32,
    pub maxzoom: i32,
    pub extend_zooms_max: i64,
    /// Whether to write the features out for the next zoom, which happens
    /// only the first time a tile is read.
    pub children: bool,
}

/// The features one read chunk writes for one child tile.
struct ChildPart {
    x: u32,
    y: u32,
    /// Chunks already flushed into `child_spool` (empty for small tiles).
    chunks: Vec<Place>,
    /// Unflushed tail bytes (bounded heap buffer, never `manby-memory`).
    data: Vec<u8>,
    runs: Vec<Run>,
    count: usize,
    vertices: u64,
    /// The last feature written, and the one the deltas count from.
    last: u32,
    base: u32,
    last_point: (i64, i64),
}

struct ChunkOut {
    cands: Buf<Cand>,
    gaps: Buf<u64>,
    extras: Buf<CandExtra>,
    geom: GeomPart,
    edges: Buf<Draw>,
    attr_lists: Vec<Vec<Attr>>,
    children: Vec<ChildPart>,
    original_features: i64,
    unclipped_features: i64,
    minzoom_feature_pending: bool,
    elided_tail: u64,
    elided_dropping_by_rate: bool,
}

/// Reads one tile. `complexity` is the `-at` estimate if an earlier read
/// already counted it.
pub fn read_tile(
    ctx: &Ctx<'_>,
    input: &TileInput,
    rp: &ReadParams,
    complexity: Option<i64>,
    child_spool: Option<&Arc<Spool>>,
) -> crate::Result<ReadTile> {
    let loaded = match &input.data {
        InputData::Single(stored) => Some(stored.load_sequential()?),
        InputData::Chunks { .. } => None,
    };
    let layout = input.layout(loaded.as_deref());
    let complexity = match input.complexity.or(complexity) {
        Some(c) => c,
        None if ctx.o.a(A_VARIABLE_DEPTH_PYRAMID) => stream_complexity(ctx, input, &layout)?,
        None => 0,
    };

    let chunk_results: Vec<crate::Result<ChunkOut>> = if input.root {
        let groups = split_by_weight(
            ctx.store.features.iter().enumerate().map(|(i, f)| {
                // Both passes over the root visit the whole mapped store.
                crate::buf::scan_checkpoint(i + 1);
                f.geom_len as u64 + FEATURE_WEIGHT
            }),
            ctx.helpers.width(),
        );
        par_ranges(&ctx.helpers, groups.len(), 1, |r| {
            let (range, weight) = groups[r.start].clone();
            let vertices = weight - range.len() as u64 * FEATURE_WEIGHT;
            read_chunk(
                ctx,
                input,
                Source::Root(range, vertices as usize),
                rp,
                child_spool,
            )
        })
    } else {
        let groups = layout.groups(ctx.helpers.width());
        par_ranges(&ctx.helpers, groups.len(), 1, |r| {
            debug_assert_eq!(r.len(), 1);
            read_chunk(
                ctx,
                input,
                Source::Runs(&layout, groups[r.start].clone()),
                rp,
                child_spool,
            )
        })
    };
    let chunks: Vec<ChunkOut> = chunk_results.into_iter().collect::<crate::Result<_>>()?;

    let mut out = ReadTile {
        z: input.z,
        x: input.x,
        y: input.y,
        cands: Chunked::default(),
        gaps: Chunked::default(),
        extras: Chunked::default(),
        geom: Geoms::default(),
        edges: Chunked::default(),
        attr_lists: Chunked::default(),
        full: Vec::new(),
        original_features: 0,
        unclipped_features: 0,
        minzoom_feature_pending: false,
        elided_tail: 0,
        elided_dropping_by_rate: false,
        children: Vec::new(),
        skip_unless_dropping: input.skip_unless_dropping,
        complexity,
    };

    let shift = child_shift(ctx, rp.nextzoom);
    if chunks.len() == 1 {
        let c = chunks.into_iter().next().unwrap();
        out.cands.append(c.cands);
        out.gaps.append(c.gaps);
        out.extras.append(c.extras);
        out.geom.append(c.geom);
        out.edges.append(c.edges);
        out.attr_lists.append(c.attr_lists);
        out.original_features = c.original_features;
        out.unclipped_features = c.unclipped_features;
        out.minzoom_feature_pending = c.minzoom_feature_pending;
        out.elided_tail = c.elided_tail;
        out.elided_dropping_by_rate = c.elided_dropping_by_rate;
        out.children = c
            .children
            .into_iter()
            .map(|p| {
                let mut t = TileInput::empty(rp.nextzoom, p.x, p.y, shift);
                t.append(p);
                t
            })
            .collect();
    } else {
        let mut children: Vec<TileInput> = Vec::new();
        let mut carry_elided = 0u64;
        for mut c in chunks {
            let goff = out.geom.len() as u64;
            let eoff = out.edges.len() as u32;
            let aoff = out.attr_lists.len() as u32;
            if carry_elided > 0 && !c.cands.is_empty() {
                let add = carry_elided.min((u32::MAX - c.cands[0].elided_before) as u64);
                c.cands[0].elided_before += add as u32;
                carry_elided -= add;
            }
            for cand in c.cands.iter_mut() {
                cand.geom_start += goff;
            }
            for e in c.extras.iter_mut() {
                e.edge_start += eoff;
                if e.attrs != NO_LIST {
                    e.attrs += aoff;
                }
            }
            out.cands.append(c.cands);
            out.gaps.append(c.gaps);
            out.extras.append(c.extras);
            out.geom.append(c.geom);
            out.edges.append(c.edges);
            out.attr_lists.append(c.attr_lists);
            out.original_features += c.original_features;
            out.unclipped_features += c.unclipped_features;
            out.minzoom_feature_pending |= c.minzoom_feature_pending;
            out.elided_dropping_by_rate |= c.elided_dropping_by_rate;
            carry_elided += c.elided_tail;

            for p in c.children {
                let pos = children.binary_search_by(|t| (t.x, t.y).cmp(&(p.x, p.y)));
                let i = match pos {
                    Ok(i) => i,
                    Err(i) => {
                        children.insert(i, TileInput::empty(rp.nextzoom, p.x, p.y, shift));
                        i
                    }
                };
                children[i].append(p);
            }
        }
        out.elided_tail = carry_elided;
        out.children = children;
    }

    assign_dropped(ctx, &mut out);
    Ok(out)
}

/// The coordinates of a child tile at `nextzoom` are whole multiples of the
/// geometry scale when its origin is; then they are kept divided by it.
fn child_shift(ctx: &Ctx<'_>, nextzoom: i32) -> u32 {
    let gs = ctx.o.geometry_scale;
    if gs > 0 && 32 - nextzoom >= gs {
        gs as u32
    } else {
        0
    }
}

/// tippecanoe's `estimated_complexity` of a tile that is not the first: the
/// bytes its parent wrote for it into the temporary file before the end
/// marker, the features compressed. Counting stops once the size is too big
/// for the tile to try to stop early, since then the exact size does not matter.
fn stream_complexity(ctx: &Ctx<'_>, input: &TileInput, layout: &Layout<'_>) -> crate::Result<i64> {
    let o = ctx.o;
    let store = ctx.store;
    let gs = o.geometry_scale;

    let mut header = Vec::new();
    serialize_int(&mut header, input.z);
    serialize_uint(&mut header, input.x);
    serialize_uint(&mut header, input.y);
    let base = 8 + header.len() as i64;
    let limit = (0.9 * o.max_tile_size as f64) as i64;
    let enough = |c: i64| (c as f64).mul_add(0.6693, -3.36e+04) as i64 >= limit;

    let (ox, oy) = if input.z != 0 {
        (
            (input.x << (32 - input.z)) as i64,
            (input.y << (32 - input.z)) as i64,
        )
    } else {
        (0, 0)
    };

    let mut zs = Compress::new(Compression::default(), true);
    let mut out = vec![0u8; 1 << 17];
    let mut pending: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut s: Vec<u8> = Vec::new();
    let mut deflate = |zs: &mut Compress, data: &[u8]| {
        let mut used = 0;
        while used < data.len() {
            let before = zs.total_in();
            zs.compress(&data[used..], &mut out, FlushCompress::None)
                .expect("deflate cannot fail with these settings");
            used += (zs.total_in() - before) as usize;
        }
    };

    let mut cursor = layout.cursor(0..layout.runs.len());
    let mut geom = DrawVec::new();
    let mut bbox = [0i64; 4];
    loop {
        geom.clear();
        let Some((fi, gap)) = cursor.next(&mut geom, &mut bbox)? else {
            break;
        };
        let f = &store.features[fi as usize];
        let segment = f.segment as usize;

        s.clear();
        serialize_byte(&mut s, f.t);
        let mut layer: i64 = store.segment_layers[segment][f.layer as usize].wrapping_shl(7);
        let (extent, label_point) = (store.extent(fi as usize), store.label_point(fi as usize));
        layer |= ((label_point != 0) as i64) << 6;
        layer |= ((f.index() != 0) as i64) << 4;
        layer |= ((extent != 0) as i64) << 3;
        layer |= (f.has_id as i64) << 2;
        layer |= ((f.tippecanoe_minzoom != -1) as i64) << 1;
        layer |= (f.tippecanoe_maxzoom != -1) as i64;
        serialize_long_long(&mut s, layer);
        serialize_long_long(&mut s, f.seq as i64);
        if f.tippecanoe_minzoom != -1 {
            serialize_int(&mut s, f.tippecanoe_minzoom as i32);
        }
        if f.tippecanoe_maxzoom != -1 {
            serialize_int(&mut s, f.tippecanoe_maxzoom as i32);
        }
        if f.has_id {
            serialize_ulong_long(&mut s, store.id(fi as usize));
        }
        serialize_int(&mut s, f.segment as i32);

        let mut wx = shift_right(store.initial_x[segment] as i64, gs);
        let mut wy = shift_right(store.initial_y[segment] as i64, gs);
        for d in &geom {
            serialize_byte(&mut s, d.op);
            if d.op == VT_MOVETO || d.op == VT_LINETO {
                // the parent wrote whole multiples of the geometry scale
                let x = (d.x + ox) >> gs;
                let y = (d.y + oy) >> gs;
                serialize_long_long(&mut s, x - wx);
                serialize_long_long(&mut s, y - wy);
                wx = x;
                wy = y;
            }
        }
        serialize_byte(&mut s, VT_END);

        if f.index() != 0 {
            serialize_ulong_long(&mut s, f.index());
            serialize_ulong_long(&mut s, gap);
        }
        if label_point != 0 {
            serialize_ulong_long(&mut s, label_point);
        }
        if extent != 0 {
            serialize_long_long(&mut s, extent);
        }
        let pool = &store.pool_offsets[f.attr_start as usize..][..f.attr_len as usize];
        serialize_long_long(&mut s, pool.len() as i64);
        for p in pool {
            serialize_long_long(&mut s, p.key);
            serialize_long_long(&mut s, p.value);
        }
        serialize_byte(&mut s, f.feature_minzoom);

        serialize_long_long(&mut pending, s.len() as i64);
        pending.extend_from_slice(&s);
        if pending.len() >= 1 << 16 {
            deflate(&mut zs, &pending);
            pending.clear();
            let c = base + zs.total_out() as i64;
            if enough(c) {
                return Ok(c);
            }
        }
    }
    deflate(&mut zs, &pending);
    Ok(base + zs.total_out() as i64)
}

/// The multiplier and drop-rate decisions of `next_feature`, which depend on
/// the features before them, so they are made in order after the parallel part.
fn assign_dropped(ctx: &Ctx<'_>, rt: &mut ReadTile) {
    let o = ctx.o;
    let z = rt.z;
    let retain_points_multiplier = o.retain_points_multiplier;
    let extra_multiplier_zooms = (retain_points_multiplier as f64).ln() / o.droprate.ln();
    let pmdt = o.preserve_multiplier_density_threshold;

    // multiplier_state.count, by layer; every layer's count starts out absent
    let mut count: Vec<i32> = vec![-1; ctx.store.layers.len()];
    let mut prev_not_dropped_index: u64 = 0;

    for (i, c) in rt.cands.iter_mut().enumerate() {
        crate::buf::scan_checkpoint(i + 1);
        let f = &ctx.store.features[c.fi as usize];
        let mut dropped;
        if f.tippecanoe_minzoom == -1 {
            dropped = FEATURE_DROPPED;

            let layer = f.layer as usize;
            if count[layer] < 0 {
                count[layer] = 0;
                dropped = FEATURE_KEPT; // the first feature in each tile is always kept
            }

            let feature_minzoom =
                f.feature_minzoom as f64 - (bit_reverse(f.index() >> 2) as f64 / TWO_TO_THE_64);

            if z as f64 >= feature_minzoom || dropped == FEATURE_KEPT {
                count[layer] = 0;
                dropped = FEATURE_KEPT;
            } else if z as f64 + extra_multiplier_zooms >= feature_minzoom
                && count[layer] + 1 < retain_points_multiplier
            {
                count[layer] += 1;
                dropped = count[layer];
            } else if pmdt > 0
                && f.index().wrapping_sub(prev_not_dropped_index)
                    > ((1i64 << (32 - z)) as u64 / pmdt)
                        .wrapping_mul((1i64 << (32 - z)) as u64 / pmdt)
            {
                dropped = FEATURE_ADDED_FOR_MULTIPLIER_DENSITY;
            } else {
                dropped = FEATURE_DROPPED;
            }
        } else {
            dropped = FEATURE_KEPT;
        }

        if dropped != FEATURE_DROPPED {
            prev_not_dropped_index = f.index();
        }

        c.dropped = dropped;
    }
}

/// The features a read chunk reads: a range of the store's for the first
/// tile, otherwise some runs of the input.
enum Source<'a> {
    /// The features, and their vertices.
    Root(std::ops::Range<usize>, usize),
    Runs(&'a Layout<'a>, std::ops::Range<usize>),
}

fn read_chunk(
    ctx: &Ctx<'_>,
    input: &TileInput,
    source: Source<'_>,
    rp: &ReadParams,
    child_spool: Option<&Arc<Spool>>,
) -> crate::Result<ChunkOut> {
    let o = ctx.o;
    let store = ctx.store;
    let z = input.z;
    let tx = input.x;
    let ty = input.y;
    let buffer = o.buffer;

    // shared nodes and attribute filters need more about each candidate
    let extras = o.p(P_SIMPLIFY_SHARED_NODES) || ctx.filter.is_some();
    let gaps = needs_gaps(o, z);
    // At zooms below `basezoom` on a single-layer store without point
    // multipliers, accumulation, extent-based dropping, or prefiltering,
    // rate-dropped points after the first non-empty point in a chunk can be
    // counted without storing `Cand`, `gap`, or packed geometry.
    let can_elide_points = z >= o.minzoom
        && z < o.basezoom
        && store.layers.len() == 1
        && o.retain_points_multiplier == 1
        && o.preserve_multiplier_density_threshold == 0
        && !o.accumulates()
        && o.prefilter.is_none()
        && !o.a(A_DROP_SMALLEST_AS_NEEDED)
        && !o.a(A_COALESCE_SMALLEST_AS_NEEDED)
        && !o
            .order_by
            .iter()
            .any(|f| f.name == tippecanoe::globals::ORDER_BY_SIZE)
        && o.drop_by_attribute.as_deref() != Some(tippecanoe::globals::ORDER_BY_SIZE)
        && o.limit_tile_feature_count == 0
        && o.limit_tile_feature_count_at_maxzoom == 0;
    let mut out = ChunkOut {
        cands: Buf::new(),
        gaps: Buf::new(),
        extras: Buf::new(),
        geom: GeomPart::new(),
        edges: Buf::new(),
        attr_lists: Vec::new(),
        children: Vec::new(),
        original_features: 0,
        unclipped_features: 0,
        minzoom_feature_pending: false,
        elided_tail: 0,
        elided_dropping_by_rate: false,
    };

    // room for the expected surviving features and vertices, so that nothing
    // grows by copying while avoiding gigabytes of unused reservation at low
    // zooms where most points are rate-dropped.
    if z >= o.minzoom {
        let (features, vertices) = match &source {
            Source::Root(r, vertices) => (r.len(), *vertices),
            Source::Runs(layout, r) => layout.runs[r.clone()].iter().fold((0, 0), |(f, v), run| {
                (f + run.count as usize, v + run.vertices as usize)
            }),
        };
        let (res_features, res_vertices) = if can_elide_points && o.droprate > 1.0 {
            let l = &store.layers[0].entry;
            let pts = l.points as f64;
            let non_pts = (l.lines + l.polygons) as f64;
            let total = (pts + non_pts).max(1.0);
            let keep_pts = pts / o.droprate.powi((o.basezoom - z).max(0));
            let frac = ((non_pts + keep_pts) / total * 1.15).clamp(0.01, 1.0);
            let rf = ((features as f64 * frac).ceil() as usize)
                .max(64)
                .min(features);
            let dropped_pts = (features.saturating_sub(rf)).min(vertices);
            let rv = vertices.saturating_sub(dropped_pts);
            (rf, rv)
        } else {
            (features, vertices)
        };
        out.cands.reserve(res_features);
        if gaps {
            out.gaps.reserve(res_features);
        }
        out.geom.reserve(res_features, res_vertices);
    }

    let (mut root, mut cursor) = match source {
        Source::Root(r, _) => (Some(r), None),
        Source::Runs(layout, r) => (None, Some(layout.cursor(r))),
    };

    // next_feature_state.previndex: the index of the feature read before
    let prev = match (&root, &cursor) {
        (Some(r), _) => r.start.checked_sub(1).map(|i| i as u32),
        (_, Some(c)) => c.prev(),
        _ => None,
    };
    let mut previndex: u64 = prev
        .map(|i| store.features[i as usize].index())
        .unwrap_or(0);

    let (ox_root, oy_root) = if input.root && z != 0 {
        ((tx << (32 - z)) as i64, (ty << (32 - z)) as i64)
    } else {
        (0, 0)
    };

    let root_geom = input.root.then(|| store.geometry.read());
    let mut geometry = DrawVec::new();
    let mut edge_nodes = DrawVec::new();
    let mut pack_scratch = Vec::new();
    let mut seen_point = false;
    let mut pending_elided = 0u32;

    let mut n = 0u32;
    loop {
        n = n.wrapping_add(1);
        crate::buf::scan_checkpoint(n as usize);
        geometry.clear();
        let mut bbox = [0i64; 4];
        let (fi, mut gap) = if let Some(r) = root.as_mut() {
            let Some(i) = r.next() else {
                break;
            };
            (i as u32, 0)
        } else {
            match cursor.as_mut().unwrap().next(&mut geometry, &mut bbox)? {
                Some(next) => next,
                None => break,
            }
        };
        let f = &store.features[fi as usize];

        if input.root {
            root_geom.as_ref().unwrap().decode(
                f.geom_start,
                f.geom_len,
                store.geometry_scale,
                &mut geometry,
            );
            bbox = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
            for d in geometry.iter_mut() {
                if d.op == VT_MOVETO || d.op == VT_LINETO {
                    d.x -= ox_root;
                    d.y -= oy_root;
                    bbox[0] = bbox[0].min(d.x);
                    bbox[1] = bbox[1].min(d.y);
                    bbox[2] = bbox[2].max(d.x);
                    bbox[3] = bbox[3].max(d.y);
                }
            }
        }

        out.original_features += 1;

        if gap == 0 && f.index() != previndex {
            let ox: i64 = (1i64 << (32 - z)).wrapping_mul(tx as i64);
            let oy: i64 = (1i64 << (32 - z)).wrapping_mul(ty as i64);

            let (wx1, wy1) = decode_index(previndex);

            for g in &geometry {
                let dx: i64 = wx1 as i64 - (g.x + ox);
                let dy: i64 = wy1 as i64 - (g.y + oy);

                let d = dx.wrapping_mul(dx).wrapping_add(dy.wrapping_mul(dy)) as u64;
                if d > gap {
                    gap = d;
                }
            }
        }
        previndex = f.index();

        edge_nodes.clear();
        let mut clipped_poly = false;
        if clip_to_tile(
            ctx,
            &mut geometry,
            &mut bbox,
            &mut edge_nodes,
            &mut clipped_poly,
            f.t,
            z,
            buffer as i64,
        ) {
            continue;
        }

        if !geometry.is_empty() {
            out.unclipped_features += 1;
        }

        if rp.children && (f.tippecanoe_maxzoom == -1 || f.tippecanoe_maxzoom as i32 >= rp.nextzoom)
        {
            let aligned = !clipped_poly
                && (o.geometry_scale <= 0
                    || ((input.root || input.shift == o.geometry_scale as u32)
                        && (z == 0 || 32 - z >= o.geometry_scale)));
            rewrite(
                ctx,
                fi,
                gap,
                &geometry,
                &bbox,
                z,
                tx,
                ty,
                rp,
                aligned,
                child_spool,
                &mut pack_scratch,
                &mut out.children,
            )?;
        }

        if z < o.minzoom {
            continue;
        }

        if f.tippecanoe_minzoom != -1 && z < f.tippecanoe_minzoom as i32 {
            // a leaf at z carries only z-visible content, so an excluded feature at
            // any deeper minzoom (even z + 1) must block leafing here
            out.minzoom_feature_pending = true;
            continue;
        }
        if f.tippecanoe_maxzoom != -1 && z > f.tippecanoe_maxzoom as i32 {
            continue;
        }

        let mut attrs = NO_LIST;
        if let Some(filter) = ctx.filter {
            match filter_feature(ctx, filter, fi, z) {
                None => continue,
                Some(None) => {}
                Some(Some(list)) => {
                    attrs = out.attr_lists.len() as u32;
                    out.attr_lists.push(list);
                }
            }
        }

        if can_elide_points
            && seen_point
            && f.t as i32 == VT_POINT
            && f.tippecanoe_minzoom == -1
            && !geometry.is_empty()
            && pending_elided < u32::MAX
        {
            let feature_minzoom =
                f.feature_minzoom as f64 - (bit_reverse(f.index() >> 2) as f64 / TWO_TO_THE_64);
            if (z as f64) < feature_minzoom {
                pending_elided += 1;
                if f.feature_minzoom as i32 > z + 1 {
                    out.elided_dropping_by_rate = true;
                }
                continue;
            }
        }
        if can_elide_points && f.t as i32 == VT_POINT && !geometry.is_empty() {
            seen_point = true;
        }

        let geom_start = out.geom.len() as u64;
        out.geom.extend(&geometry, &mut pack_scratch);
        let edge_start = out.edges.len() as u32;
        out.edges.extend_from_slice(&edge_nodes);

        out.cands.push(Cand {
            fi,
            dropped: FEATURE_DROPPED,
            geom_start,
            geom_len: geometry.len() as u32,
            elided_before: std::mem::take(&mut pending_elided),
        });
        if gaps {
            out.gaps.push(gap);
        }
        if extras {
            out.extras.push(CandExtra {
                edge_start,
                edge_len: edge_nodes.len() as u32,
                attrs,
                full: NO_LIST,
            });
        }
    }

    out.elided_tail = u64::from(pending_elided);
    out.children.sort_by_key(|p| (p.x, p.y));
    Ok(out)
}

/// Evaluates the `-j` filter. `None` if the feature is filtered out,
/// `Some(Some(attrs))` if some of its attributes are to be removed.
fn filter_feature(
    ctx: &Ctx<'_>,
    filter: &crate::filter::Filter,
    fi: u32,
    z: i32,
) -> Option<Option<Vec<Attr>>> {
    let store = ctx.store;
    let f = &store.features[fi as usize];
    let mut attributes: HashMap<String, MvtValue> = HashMap::new();
    let layername = &store.layers[f.layer as usize].name;
    let mut exclude_attributes: BTreeSet<String> = BTreeSet::new();

    for a in store.feature_attrs(f) {
        attributes
            .entry(store.keys[a.key as usize].clone())
            .or_insert_with(|| ctx.value(a.value));
    }

    if f.has_id {
        let mut v = MvtValue {
            type_: MVT_UINT,
            ..Default::default()
        };
        v.numeric_value.set_uint_value(store.id(fi as usize));
        attributes.entry("$id".to_string()).or_insert(v);
    }

    let mut v = MvtValue {
        type_: MVT_STRING,
        ..Default::default()
    };
    if f.t as i32 == MVT_POINT {
        v.set_string_value("Point");
    } else if f.t as i32 == MVT_LINESTRING {
        v.set_string_value("LineString");
    } else if f.t as i32 == MVT_POLYGON {
        v.set_string_value("Polygon");
    }
    attributes.entry("$type".to_string()).or_insert(v);

    let mut v2 = MvtValue {
        type_: MVT_UINT,
        ..Default::default()
    };
    v2.numeric_value.set_uint_value(z as u64);
    attributes.entry("$zoom".to_string()).or_insert(v2);

    if !filter.evaluate(
        &attributes,
        layername,
        &mut exclude_attributes,
        &ctx.o.unidecode_data,
    ) {
        return None;
    }

    if exclude_attributes.is_empty() {
        return Some(None);
    }

    Some(Some(
        store
            .feature_attrs(f)
            .iter()
            .filter(|a| {
                !ctx.store.values.is_null(a.value)
                    && !exclude_attributes.contains(&store.keys[a.key as usize])
            })
            .copied()
            .collect(),
    ))
}

/// tippecanoe's `clip_to_tile`. Returns true if the feature is entirely
/// outside the tile by its bounding box alone.
#[allow(clippy::too_many_arguments)]
fn clip_to_tile(
    ctx: &Ctx<'_>,
    geometry: &mut DrawVec,
    bbox: &mut [i64; 4],
    edge_nodes: &mut DrawVec,
    modified: &mut bool,
    t: i8,
    z: i32,
    buffer: i64,
) -> bool {
    let o = ctx.o;
    let mut quick = quick_check(bbox, z, buffer);

    if z == 0
        && o.wraps
        && (bbox[0] <= (1i64 << 32) * buffer / 256
            || bbox[2] >= (1i64 << 32) - ((1i64 << 32) * buffer / 256))
    {
        *modified = true;
        // If the geometry extends off the edge of the world, concatenate on another copy
        // shifted by 360 degrees, and then make sure both copies get clipped down to size.

        let n = geometry.len();

        if bbox[0] <= (1i64 << 32) * buffer / 256 {
            for i in 0..n {
                let g = geometry[i];
                geometry.push(Draw::new(g.op, g.x + (1i64 << 32), g.y));
            }
        }

        if bbox[2] >= (1i64 << 32) - ((1i64 << 32) * buffer / 256) {
            for i in 0..n {
                let g = geometry[i];
                geometry.push(Draw::new(g.op, g.x - (1i64 << 32), g.y));
            }
        }

        bbox[0] = 0;
        bbox[2] = 1i64 << 32;

        quick = -1;
    }

    if quick == 0 {
        return true;
    }

    if quick != 1 || o.p(P_DUPLICATION) {
        *modified = true;
        let t = t as i32;
        let mut clipped = DrawVec::new();
        if t == VT_LINE {
            clipped = clip_lines(geometry, z, buffer);
        }
        if t == VT_POLYGON {
            clipped = simple_clip_poly(
                geometry,
                z,
                buffer as i32,
                edge_nodes,
                o.p(P_SIMPLIFY_SHARED_NODES),
            );
        }
        if t == VT_POINT {
            clipped = clip_point(geometry, z, buffer);
        }

        clipped = remove_noop(clipped, t, 0);

        if o.p(P_DUPLICATION) && z != 0 {
            if !point_within_tile((bbox[0] + bbox[2]) / 2, (bbox[1] + bbox[3]) / 2, z) {
                geometry.clear();
            }
        } else if o.p(P_CLIPPING) && z != 0 {
            if clipped.is_empty() {
                geometry.clear();
            }
        } else {
            *geometry = clipped;
        }
    }

    false
}

/// tippecanoe's `rewrite`: hands a copy of the feature to every child tile it
/// can touch, with its geometry as the child will read it back from the
/// temporary file (scaled down and back up by the geometry scale).
#[allow(clippy::too_many_arguments)]
fn rewrite(
    ctx: &Ctx<'_>,
    fi: u32,
    gap: u64,
    geometry: &DrawVec,
    bbox: &[i64; 4],
    z: i32,
    tx: u32,
    ty: u32,
    rp: &ReadParams,
    aligned: bool,
    child_spool: Option<&Arc<Spool>>,
    scratch: &mut Vec<u8>,
    children: &mut Vec<ChildPart>,
) -> crate::Result<()> {
    let o = ctx.o;
    let nextzoom = rp.nextzoom;
    if geometry.is_empty()
        || !(nextzoom <= rp.maxzoom || o.a(A_EXTEND_ZOOMS) || rp.extend_zooms_max > 0)
    {
        return Ok(());
    }

    let buffer = o.buffer;
    let gs = o.geometry_scale;
    let span: i32 = 1 << (nextzoom - z);

    let mut bbox2 = [0i64; 4];
    for (b, &v) in bbox2.iter_mut().zip(bbox.iter()) {
        *b = v / 1i32.wrapping_shl((32 - nextzoom - 8) as u32) as i64;
    }
    bbox2[0] -= (buffer + 1) as i64;
    bbox2[1] -= (buffer + 1) as i64;
    bbox2[2] += buffer as i64;
    bbox2[3] += buffer as i64;

    for b in bbox2.iter_mut() {
        if *b < 0 {
            *b = 0;
        }
        if *b >= 256 * span as i64 {
            *b = 256 * (span as i64 - 1);
        }
        *b /= 256;
    }

    let mut sx: u32 = 0;
    let mut sy: u32 = 0;
    if z != 0 {
        sx = tx << (32 - z);
        sy = ty << (32 - z);
    }

    let scale = (1i32 << gs) as i64;
    let inv_scale = 1.0 / (1i64 << gs) as f64;
    let shift = child_shift(ctx, nextzoom);

    let mut xo = bbox2[0] as i32;
    while xo as i64 <= bbox2[2] {
        let mut yo = bbox2[1] as i32;
        while yo as i64 <= bbox2[3] {
            let cx: u32 = tx.wrapping_mul(span as u32).wrapping_add(xo as u32);
            let cy: u32 = ty.wrapping_mul(span as u32).wrapping_add(yo as u32);
            let cox = (cx << (32 - nextzoom)) as i64;
            let coy = (cy << (32 - nextzoom)) as i64;

            let i = match children.iter().position(|p| p.x == cx && p.y == cy) {
                Some(i) => i,
                None => {
                    children.push(ChildPart {
                        x: cx,
                        y: cy,
                        chunks: Vec::new(),
                        data: Vec::new(),
                        runs: Vec::new(),
                        count: 0,
                        vertices: 0,
                        last: NO_FEATURE,
                        base: 0,
                        last_point: (0, 0),
                    });
                    children.len() - 1
                }
            };
            let part = &mut children[i];
            if part
                .runs
                .last()
                .is_none_or(|r| r.count >= RUN || r.vertices >= RUN_VERTICES)
            {
                if part.data.len() >= CHILD_FLUSH_BYTES
                    && let Some(spool) = child_spool
                {
                    let place = spool
                        .store(&part.data)?
                        .place_in(spool)
                        .expect("stored in child spool");
                    part.chunks.push(place);
                    part.data.clear();
                }
                part.runs.push(Run {
                    chunk: part.chunks.len() as u32,
                    start: part.data.len() as u64,
                    count: 0,
                    vertices: 0,
                    prev: part.last,
                });
                part.base = 0;
                part.last_point = (0, 0);
            }
            let run = part.runs.last_mut().unwrap();
            run.count += 1;
            run.vertices = run.vertices.saturating_add(geometry.len() as u32);
            part.count += 1;
            part.vertices += geometry.len() as u64;
            scratch.clear();
            scratch.reserve(24 + geometry.len() * 8);
            put_zigzag(scratch, fi as i64 - part.base as i64);
            part.base = fi;
            part.last = fi;
            put_varint(scratch, gap);
            if aligned && geometry.len() == 1 && geometry[0].op == VT_MOVETO {
                let x = (geometry[0].x + sx as i64 - cox) >> shift;
                let y = (geometry[0].y + sy as i64 - coy) >> shift;
                scratch.push(0);
                put_zigzag(scratch, x - part.last_point.0);
                put_zigzag(scratch, y - part.last_point.1);
                part.last_point = (x, y);
                part.data.extend_from_slice(scratch);
                yo += 1;
                continue;
            }
            put_varint(scratch, geometry.len() as u64);
            let (mut px, mut py) = (0i64, 0i64);
            if aligned {
                let dx_off = sx as i64 - cox;
                let dy_off = sy as i64 - coy;
                for g in geometry {
                    scratch.push(g.op as u8);
                    if g.op == VT_MOVETO || g.op == VT_LINETO {
                        let x = (g.x + dx_off) >> shift;
                        let y = (g.y + dy_off) >> shift;
                        put_zigzag(scratch, x - px);
                        put_zigzag(scratch, y - py);
                        px = x;
                        py = y;
                    }
                }
            } else {
                for g in geometry {
                    scratch.push(g.op as u8);
                    if g.op == VT_MOVETO || g.op == VT_LINETO {
                        let x = ((((g.x + sx as i64) as f64) * inv_scale).round() as i64 * scale
                            - cox)
                            >> shift;
                        let y = ((((g.y + sy as i64) as f64) * inv_scale).round() as i64 * scale
                            - coy)
                            >> shift;
                        put_zigzag(scratch, x - px);
                        put_zigzag(scratch, y - py);
                        px = x;
                        py = y;
                    }
                }
            }
            part.data.extend_from_slice(scratch);

            yo += 1;
        }
        xo += 1;
    }
    Ok(())
}
