//! The in-memory feature store that ingest fills, order sorts and the tiler reads.
//!
//! A `Feature` holds what tippecanoe serializes for a feature in its temporary
//! files. Geometry and attributes live in shared arrays that the records point
//! into, so sorting moves only the fixed-size records.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::{RwLock, RwLockReadGuard};

use rayon::prelude::*;

use crate::buf::{Buf, FileBufWriter};

use tippecanoe::geometry::{Draw, DrawVec, VT_LINETO, VT_MOVETO};
use tippecanoe::mbtiles::LayermapEntry;
use tippecanoe::serial::SerialVal;

/// One input feature, in 56 bytes. Its id, extent and label point, which
/// many features do not have, are in `FeatureStore`'s columns.
#[derive(Clone, Copy, Debug, Default)]
pub struct Feature {
    /// The position on the space-filling curve that features are sorted by,
    /// tippecanoe's `struct index` `ix`.
    pub ix: u64,
    /// Input sequence number, tippecanoe's `seq`, which keeps the order of
    /// features with the same index deterministic.
    pub seq: u64,
    /// The feature's vertices are `geometry[geom_start..geom_start + geom_len]`.
    pub geom_start: u64,
    /// The feature's attributes are `attrs[attr_start..attr_start + attr_len]`.
    pub attr_start: u64,
    pub geom_len: u32,
    pub attr_len: u32,
    /// Index into `FeatureStore::layers`: the layer that tippecanoe's tiling
    /// puts the feature in, which is the one it names except where layer
    /// numbers collide (see `segment_layers`).
    pub layer: u32,
    /// The tippecanoe reader that read the feature (`sf.segment`), whose
    /// string pool, layer numbers and `initial_x`/`initial_y` its serialized
    /// form refers to. The same for any number of manby threads.
    pub segment: u16,
    /// `VT_POINT`, `VT_LINE` or `VT_POLYGON`.
    pub t: i8,
    pub has_id: bool,
    /// The minimum zoom that the drop rate assigns (`calc_feature_minzoom`).
    pub feature_minzoom: i8,
    /// `"tippecanoe": {"minzoom": …, "maxzoom": …}` in the input, or -1.
    pub tippecanoe_minzoom: i8,
    pub tippecanoe_maxzoom: i8,
    /// Whether tippecanoe's serialized `index` keeps `ix`, which it does if an
    /// option needs it (dropping or coalescing the densest, gamma,
    /// clustering, ...).
    pub keep_index: bool,
}

impl Feature {
    /// tippecanoe's serialized `index`, as the tiling reads it: `ix`, or 0.
    pub fn index(&self) -> u64 {
        if self.keep_index { self.ix } else { 0 }
    }
}

/// An attribute of a feature: interned key and value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    pub key: u32,
    pub value: u32,
}

/// Where a feature's attribute is in its segment's string pool, as tippecanoe
/// serializes it: the offsets of the key and of the value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolOffsets {
    pub key: i64,
    pub value: i64,
}

/// A pointer that parallel jobs write through at places that do not
/// overlap.
struct Shared<T>(*mut T);

// SAFETY: the jobs write disjoint places, and the owner outlives them.
unsafe impl<T> Sync for Shared<T> {}

/// A sequence kept as the vectors it was built in, so that joining the
/// pieces that parallel jobs made does not copy them.
#[derive(Clone)]
pub struct Chunked<T> {
    parts: Vec<Buf<T>>,
    /// The end of each part in the whole sequence.
    ends: Vec<usize>,
}

impl<T> Default for Chunked<T> {
    fn default() -> Self {
        Chunked {
            parts: Vec::new(),
            ends: Vec::new(),
        }
    }
}

impl<T> Chunked<T> {
    pub fn len(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends a part.
    pub fn append(&mut self, part: impl Into<Buf<T>>) {
        let part = part.into();
        if part.is_empty() {
            return;
        }
        self.ends.push(self.len() + part.len());
        self.parts.push(part);
    }

    pub fn push(&mut self, v: T) {
        if self.parts.is_empty() {
            self.parts.push(Buf::new());
            self.ends.push(0);
        }
        self.parts.last_mut().unwrap().push(v);
        *self.ends.last_mut().unwrap() += 1;
    }

    fn locate(&self, i: usize) -> (usize, usize) {
        let n = self.parts.len();
        let p = if n == 1 {
            0
        } else {
            // the parts are often about the same size, so first try the
            // part that the position would be in if they all were
            let guess = (i as u64)
                .checked_mul(n as u64)
                .map_or(0, |x| x / self.len().max(1) as u64) as usize;
            let guess = guess.min(n - 1);
            let start = if guess == 0 { 0 } else { self.ends[guess - 1] };
            if start <= i && i < self.ends[guess] {
                guess
            } else {
                self.ends.partition_point(|&e| e <= i)
            }
        };
        let start = if p == 0 { 0 } else { self.ends[p - 1] };
        (p, i - start)
    }

    /// `len` items from `start`, which lie in one part.
    pub fn slice(&self, start: usize, len: usize) -> &[T] {
        if len == 0 {
            return &[];
        }
        let (p, off) = self.locate(start);
        &self.parts[p][off..off + len]
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.parts.iter().flatten()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.parts.iter_mut().flatten()
    }
}

impl<T> std::ops::Index<usize> for Chunked<T> {
    type Output = T;

    fn index(&self, i: usize) -> &T {
        let (p, off) = self.locate(i);
        &self.parts[p][off]
    }
}

impl<T: Clone> Chunked<T> {
    pub fn extend_from_slice(&mut self, s: &[T]) {
        for v in s {
            self.push(v.clone());
        }
    }
}

impl<'a, T> IntoIterator for &'a Chunked<T> {
    type Item = &'a T;
    type IntoIter = std::iter::Flatten<std::slice::Iter<'a, Buf<T>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.parts.iter().flatten()
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Chunked<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Feature geometry, packed as tippecanoe's temporary files keep it: for
/// each vertex its op and the differences of its coordinates from the
/// vertex before, in units of the geometry scale, as varints. The vertex
/// codes are `zigzag(dx) << 2 | k`, where `k` is 0 for a move, 1 for a
/// line, and 2 for any other op, which follows as a byte without
/// coordinates; `zigzag(dy)` follows a move or line.
#[derive(Default)]
pub struct Geometry {
    bytes: RwLock<Chunked<u8>>,
    vertices: u64,
}

impl Clone for Geometry {
    fn clone(&self) -> Self {
        Geometry {
            bytes: RwLock::new(self.bytes.read().unwrap().clone()),
            vertices: self.vertices,
        }
    }
}

impl std::fmt::Debug for Geometry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Geometry")
            .field("bytes", &*self.bytes.read().unwrap())
            .field("vertices", &self.vertices)
            .finish()
    }
}

/// Read lock over `Geometry`'s backing chunks so the root tile can decode
/// millions of features without re-acquiring the lock per feature.
pub struct GeometryGuard<'a> {
    bytes: RwLockReadGuard<'a, Chunked<u8>>,
}

impl GeometryGuard<'_> {
    /// The bytes of the `n` vertices from byte `start`.
    fn raw(&self, start: u64, n: u32) -> &[u8] {
        if n == 0 {
            return &[];
        }
        let (p, off) = self.bytes.locate(start as usize);
        let data = &self.bytes.parts[p][off..];
        let mut pos = 0;
        for _ in 0..n {
            if get_varint(data, &mut pos) & 3 == 2 {
                pos += 1;
            } else {
                get_varint(data, &mut pos);
            }
        }
        &data[..pos]
    }

    /// Appends `n` vertices from byte `start` to `out`, in world coordinates.
    pub fn decode(&self, start: u64, n: u32, geometry_scale: i32, out: &mut DrawVec) {
        if n == 0 {
            return;
        }
        let (p, off) = self.bytes.locate(start as usize);
        Geometry::decode_from(&self.bytes.parts[p][off..], n, geometry_scale, out);
    }
}

/// Where bytes can be appended.
pub trait Bytes {
    fn put(&mut self, b: u8);
}

impl Bytes for Vec<u8> {
    #[inline]
    fn put(&mut self, b: u8) {
        self.push(b);
    }
}

impl Bytes for Buf<u8> {
    #[inline]
    fn put(&mut self, b: u8) {
        self.push(b);
    }
}

#[inline]
pub(crate) fn put_varint(out: &mut impl Bytes, mut v: u64) {
    while v >= 0x80 {
        out.put(v as u8 | 0x80);
        v >>= 7;
    }
    out.put(v as u8);
}

#[inline(always)]
pub(crate) fn get_varint(data: &[u8], pos: &mut usize) -> u64 {
    let b = data[*pos];
    *pos += 1;
    if b < 0x80 {
        return b as u64;
    }
    let mut v = (b & 0x7F) as u64;
    let mut shift = 7;
    loop {
        let b = data[*pos];
        *pos += 1;
        v |= ((b & 0x7F) as u64) << shift;
        if b < 0x80 {
            return v;
        }
        shift += 7;
    }
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

impl Geometry {
    /// Acquires a read guard over the backing geometry chunks.
    pub fn read(&self) -> GeometryGuard<'_> {
        GeometryGuard {
            bytes: self.bytes.read().unwrap(),
        }
    }

    /// Drops all stored geometry buffers once the root tile has finished
    /// copying every feature into the next zoom's child inputs.
    pub fn clear(&self) {
        *self.bytes.write().unwrap() = Chunked::default();
    }

    /// Appends a feature's geometry, its coordinates already divided by the
    /// geometry scale, to `out`.
    pub fn encode(out: &mut impl Bytes, g: &[Draw]) {
        let (mut x, mut y) = (0i64, 0i64);
        for d in g {
            if d.op == VT_MOVETO || d.op == VT_LINETO {
                let k = (d.op == VT_LINETO) as u64;
                put_varint(out, zigzag(d.x - x) << 2 | k);
                put_varint(out, zigzag(d.y - y));
                x = d.x;
                y = d.y;
            } else {
                put_varint(out, 2);
                out.put(d.op as u8);
            }
        }
    }

    /// Appends the geometry that one reader wrote, with `vertices` vertices.
    pub fn append(&mut self, part: impl Into<Buf<u8>>, vertices: u64) {
        self.bytes.get_mut().unwrap().append(part);
        self.vertices += vertices;
    }

    /// The bytes so far, where the next feature's geometry starts.
    pub fn len(&self) -> usize {
        self.bytes.read().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.read().unwrap().is_empty()
    }

    /// The number of vertices.
    pub fn vertices(&self) -> u64 {
        self.vertices
    }

    /// Appends `n` vertices from byte `start` to `out`, in world coordinates.
    pub fn decode(&self, start: u64, n: u32, geometry_scale: i32, out: &mut DrawVec) {
        if n == 0 {
            return;
        }
        self.read().decode(start, n, geometry_scale, out);
    }

    /// Appends the `n` vertices that `encode` wrote at the start of `data` to
    /// `out`, the coordinates multiplied by `2^shift`.
    pub fn decode_from(data: &[u8], n: u32, shift: i32, out: &mut DrawVec) {
        let mut d = Decoder::default();
        out.reserve(n as usize);
        for _ in 0..n {
            out.push(d.next(data, shift));
        }
    }

    /// Fills `out` with the vertices that `encode` wrote at the start of
    /// `data`, as `decode_from` would.
    pub fn decode_slice(data: &[u8], shift: i32, out: &mut [Draw]) {
        let mut d = Decoder::default();
        for o in out {
            *o = d.next(data, shift);
        }
    }
}

#[derive(Default)]
struct Decoder {
    pos: usize,
    x: i64,
    y: i64,
}

impl Decoder {
    #[inline(always)]
    fn next(&mut self, data: &[u8], shift: i32) -> Draw {
        let c = get_varint(data, &mut self.pos);
        if c & 3 == 2 {
            let op = data[self.pos] as i8;
            self.pos += 1;
            return Draw::new(op, 0, 0);
        }
        self.x += unzigzag(c >> 2);
        self.y += unzigzag(get_varint(data, &mut self.pos));
        let op = if c & 3 == 0 { VT_MOVETO } else { VT_LINETO };
        Draw::new(op, self.x << shift, self.y << shift)
    }
}

/// A value: its type and its string, as tippecanoe's string pool keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Value<'a> {
    pub type_: i32,
    pub s: &'a str,
}

impl Value<'_> {
    pub fn to_serial(self) -> SerialVal {
        SerialVal::new(self.type_, self.s)
    }
}

/// Increasing offsets in 4 bytes each, and where they pass each multiple
/// of 2^32.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Ends {
    low: Buf<u32>,
    /// For each multiple of 2^32 passed, the first offset past it.
    wraps: Vec<u32>,
}

impl Ends {
    pub(crate) fn len(&self) -> usize {
        self.low.len()
    }

    pub(crate) fn get(&self, i: usize) -> u64 {
        let hi = if self.wraps.is_empty() {
            0
        } else {
            self.wraps.partition_point(|&w| w as usize <= i)
        };
        (hi as u64) << 32 | self.low[i] as u64
    }

    pub(crate) fn push(&mut self, e: u64) {
        while self.wraps.len() < (e >> 32) as usize {
            self.wraps.push(self.low.len() as u32);
        }
        self.low.push(e as u32);
    }

    pub(crate) fn reserve(&mut self, n: usize) {
        self.low.reserve(n);
    }

    pub(crate) fn settle(&mut self) {
        self.low.settle();
    }
}

/// The interned values, packed: a type and the end of its string per value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Values {
    types: Buf<i8>,
    ends: Ends,
    bytes: Buf<u8>,
}

impl Values {
    /// Room for `n` values with `bytes` of strings.
    pub fn with_capacity(n: usize, bytes: usize) -> Values {
        let mut v = Values {
            types: Buf::with_capacity(n),
            ends: Ends::default(),
            bytes: Buf::with_capacity(bytes),
        };
        v.ends.reserve(n);
        v
    }

    /// Appends values from their types, the ends of their strings within
    /// `bytes`, and the strings, which must be UTF-8.
    pub fn append(&mut self, types: &[i8], ends: &[usize], bytes: &[u8]) {
        debug_assert!(std::str::from_utf8(bytes).is_ok());
        let base = self.bytes.len() as u64;
        self.types.extend_from_slice(types);
        for &e in ends {
            self.ends.push(base + e as u64);
        }
        self.bytes.extend_from_slice(bytes);
    }

    /// Appends values whose ends are already packed in an [`Ends`] table.
    pub(crate) fn append_ends(&mut self, types: &[i8], ends: &Ends, bytes: &[u8]) {
        debug_assert!(std::str::from_utf8(bytes).is_ok());
        let base = self.bytes.len() as u64;
        self.types.extend_from_slice(types);
        for i in 0..ends.len() {
            self.ends.push(base + ends.get(i));
        }
        self.bytes.extend_from_slice(bytes);
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    pub fn bytes_len(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    pub fn is_null(&self, i: u32) -> bool {
        self.types[i as usize] as i32 == tippecanoe::mvt::MVT_NULL
    }

    pub fn get(&self, i: u32) -> Value<'_> {
        let i = i as usize;
        let start = if i == 0 {
            0
        } else {
            self.ends.get(i - 1) as usize
        };
        let bytes = &self.bytes[start..self.ends.get(i) as usize];
        Value {
            type_: self.types[i] as i32,
            // SAFETY: only strings are pushed.
            s: unsafe { std::str::from_utf8_unchecked(bytes) },
        }
    }

    pub fn push(&mut self, type_: i32, s: &str) {
        self.types.push(type_ as i8);
        self.bytes.extend_from_slice(s.as_bytes());
        self.ends.push(self.bytes.len() as u64);
    }

    pub fn iter(&self) -> impl Iterator<Item = Value<'_>> {
        (0..self.len() as u32).map(|i| self.get(i))
    }

    /// Values from their types, the ends of their strings, and the strings,
    /// which must be UTF-8.
    pub fn from_parts(
        types: impl Into<Buf<i8>>,
        ends: impl Into<Buf<u64>>,
        bytes: impl Into<Buf<u8>>,
    ) -> Values {
        let (types, ends, bytes): (Buf<i8>, Buf<u64>, Buf<u8>) =
            (types.into(), ends.into(), bytes.into());
        assert_eq!(types.len(), ends.len());
        assert!(std::str::from_utf8(&bytes).is_ok());
        let mut e = Ends::default();
        e.reserve(ends.len());
        for &x in ends.iter() {
            e.push(x);
        }
        Values {
            types,
            ends: e,
            bytes,
        }
    }
}

impl std::fmt::Debug for Values {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// A layer: its name and the statistics tippecanoe keeps for the metadata.
#[derive(Clone, Debug)]
pub struct Layer {
    pub name: String,
    pub entry: LayermapEntry,
}

#[derive(Default)]
pub struct FeatureStore {
    pub features: Buf<Feature>,
    /// Each feature's `extent`, or empty when they are all 0; features
    /// past its end have 0.
    pub extents: Buf<i64>,
    /// Each feature's `label_point`, in the same way.
    pub label_points: Buf<u64>,
    /// Each feature's id, in the same way; 0 for one without `has_id`.
    pub ids: Buf<u64>,
    /// World coordinates (2^32 per side at zoom 0), with tippecanoe's move and
    /// line ops, as `decode_geometry` returns them at zoom 0.
    pub geometry: Geometry,
    /// The geometry's coordinates are multiples of `2^geometry_scale`.
    pub geometry_scale: i32,
    pub attrs: Chunked<Attr>,
    /// Interned attribute keys.
    pub keys: Vec<String>,
    /// Interned attribute values, typed as tippecanoe's string pool types them.
    pub values: Values,
    pub layers: Vec<Layer>,
    /// Bounds of the input in world coordinates, as tippecanoe's `file_bbox`.
    pub bbox: [i64; 4],
    /// tippecanoe's `file_bbox1` and `file_bbox2`: the bounds on the -180 to
    /// 180 and the 0 to 360 world planes, for the antimeridian-aware bounds.
    pub bbox1: [i64; 4],
    pub bbox2: [i64; 4],
    /// What `-zg` needs from reading: tippecanoe's `dist_sum`, `dist_count`
    /// and `area_sum`.
    pub dist_sum: f64,
    pub dist_count: usize,
    pub area_sum: f64,
    /// `--no-simplification-of-shared-nodes`: the points shared between
    /// features, sorted, and tippecanoe's bloom filter of them. Both are
    /// empty without that option.
    pub shared_nodes: Vec<tippecanoe::serial::Node>,
    pub shared_nodes_bloom: Vec<u8>,
    /// tippecanoe's `initial_x` and `initial_y`, by segment: the point that
    /// the first geometry delta of each serialized feature is relative to,
    /// after `SHIFT_RIGHT`. 0 for a segment that read no point.
    pub initial_x: Vec<u32>,
    pub initial_y: Vec<u32>,
    /// `segment_layers[segment][layer]`: the layer number that tippecanoe
    /// serializes for a feature of store layer `layer` read by `segment`,
    /// or -1 if that segment has no such layer.
    pub segment_layers: Vec<Vec<i64>>,

    // The rest is what tippecanoe's temporary files hold beyond the features
    // themselves, which `-at` needs to estimate tile sizes from their bytes.
    // Without `-at` it is left empty.
    /// For each entry of `attrs`, its offsets in its feature's segment's
    /// string pool.
    pub pool_offsets: Buf<PoolOffsets>,
    /// The bytes the features take in tippecanoe's geometry files: for each,
    /// its length as a varint and its serialized form.
    pub serialized_bytes: u64,
}

impl FeatureStore {
    /// Feature `i`'s extent.
    pub fn extent(&self, i: usize) -> i64 {
        self.extents.get(i).copied().unwrap_or(0)
    }

    /// Feature `i`'s id.
    pub fn id(&self, i: usize) -> u64 {
        self.ids.get(i).copied().unwrap_or(0)
    }

    /// Feature `i`'s label point.
    pub fn label_point(&self, i: usize) -> u64 {
        self.label_points.get(i).copied().unwrap_or(0)
    }

    /// Sets feature `i`'s id, extent and label point.
    pub fn set_extras(&mut self, i: usize, id: u64, extent: i64, label_point: u64) {
        set_sparse(&mut self.ids, i, id);
        set_sparse(&mut self.extents, i, extent);
        set_sparse(&mut self.label_points, i, label_point);
    }

    /// Sorts the features by index and sequence, which makes every key
    /// distinct, and their ids, extents and label points with them.
    pub fn sort_features(&mut self) {
        let n = self.features.len();
        if n <= 1 {
            return;
        }
        let has_ids = !self.ids.is_empty();
        let has_ext = !self.extents.is_empty();
        let has_lp = !self.label_points.is_empty();
        if !has_ids && !has_ext && !has_lp {
            sort_buf_by_key(&mut self.features, |f| (f.ix, f.seq));
            return;
        }
        if self.features.in_file()
            || self.ids.in_file()
            || self.extents.in_file()
            || self.label_points.in_file()
        {
            self.sort_features_external(has_ids, has_ext, has_lp);
            return;
        }

        let mut keys: Buf<(u64, u64, u32)> = crate::buf::on_heap(|| Buf::with_capacity(n));
        for (i, f) in self.features.iter().enumerate() {
            keys.push((f.ix, f.seq, i as u32));
            if i % (1 << 16) == 0 {
                crate::buf::relieve();
            }
        }
        keys.par_sort_unstable();
        let mut order: Buf<u32> = crate::buf::on_heap(|| Buf::with_capacity(n));
        for (i, &(_, _, orig)) in keys.iter().enumerate() {
            order.push(orig);
            if i % (1 << 16) == 0 {
                crate::buf::relieve();
            }
        }
        drop(keys);

        if has_ids {
            self.ids.resize(n, 0);
        }
        if has_ext {
            self.extents.resize(n, 0);
        }
        if has_lp {
            self.label_points.resize(n, 0);
        }

        // Permute `features` and any populated sparse columns in place by
        // following permutation cycles, avoiding a 2x copy of `features`.
        let mut visited: Vec<u64> = vec![0u64; n.div_ceil(64)];
        let mut moved = 0usize;
        for start in 0..n {
            if (visited[start >> 6] >> (start & 63)) & 1 != 0 {
                continue;
            }
            if order[start] as usize == start {
                visited[start >> 6] |= 1u64 << (start & 63);
                continue;
            }
            let tmp_f = self.features[start];
            let tmp_id = has_ids.then(|| self.ids[start]);
            let tmp_ext = has_ext.then(|| self.extents[start]);
            let tmp_lp = has_lp.then(|| self.label_points[start]);
            let mut cur = start;
            loop {
                visited[cur >> 6] |= 1u64 << (cur & 63);
                moved += 1;
                if moved.is_multiple_of(1 << 16) {
                    crate::buf::relieve();
                }
                let next = order[cur] as usize;
                if next == start {
                    self.features[cur] = tmp_f;
                    if let Some(v) = tmp_id {
                        self.ids[cur] = v;
                    }
                    if let Some(v) = tmp_ext {
                        self.extents[cur] = v;
                    }
                    if let Some(v) = tmp_lp {
                        self.label_points[cur] = v;
                    }
                    break;
                }
                self.features[cur] = self.features[next];
                if has_ids {
                    self.ids[cur] = self.ids[next];
                }
                if has_ext {
                    self.extents[cur] = self.extents[next];
                }
                if has_lp {
                    self.label_points[cur] = self.label_points[next];
                }
                cur = next;
            }
        }
    }

    /// Chunked RAM sort + sequential K-way merge into `FileBufWriter` when
    /// `features` or its sparse columns are file-backed, avoiding random
    /// `MAP_SHARED` writes.
    fn sort_features_external(&mut self, has_ids: bool, has_ext: bool, has_lp: bool) {
        #[derive(Clone, Copy)]
        struct Row {
            f: Feature,
            id: u64,
            ext: i64,
            lp: u64,
        }

        let n = self.features.len();
        let row_size = std::mem::size_of::<Row>();
        let budget = crate::buf::budget();
        let run_bytes = if budget == u64::MAX {
            256 << 20
        } else {
            (budget / 4).clamp(8 << 20, 256 << 20)
        };
        let run_len = (run_bytes as usize / row_size).max(1);

        let mut runs: Vec<Buf<Row>> = Vec::with_capacity(n.div_ceil(run_len));
        for start in (0..n).step_by(run_len) {
            let end = (start + run_len).min(n);
            let mut v = Vec::with_capacity(end - start);
            for i in start..end {
                crate::buf::scan_checkpoint(i + 1);
                v.push(Row {
                    f: self.features[i],
                    id: if has_ids { self.id(i) } else { 0 },
                    ext: if has_ext { self.extent(i) } else { 0 },
                    lp: if has_lp { self.label_point(i) } else { 0 },
                });
            }
            v.par_sort_unstable_by_key(|r| (r.f.ix, r.f.seq));
            if start == 0 && end == n {
                self.features = Buf::new();
                self.ids = Buf::new();
                self.extents = Buf::new();
                self.label_points = Buf::new();
                let mut wf = FileBufWriter::<Feature>::new(n);
                let mut wi = has_ids.then(|| FileBufWriter::<u64>::new(n));
                let mut we = has_ext.then(|| FileBufWriter::<i64>::new(n));
                let mut wl = has_lp.then(|| FileBufWriter::<u64>::new(n));
                let chunk_len = ((4 << 20) / row_size).max(1024).min(n);
                let mut cf = Vec::with_capacity(chunk_len);
                let mut ci = Vec::with_capacity(if has_ids { chunk_len } else { 0 });
                let mut ce = Vec::with_capacity(if has_ext { chunk_len } else { 0 });
                let mut cl = Vec::with_capacity(if has_lp { chunk_len } else { 0 });
                for (pos, slice) in v.chunks(chunk_len).enumerate() {
                    let at = pos * chunk_len;
                    cf.clear();
                    ci.clear();
                    ce.clear();
                    cl.clear();
                    for r in slice {
                        cf.push(r.f);
                        if has_ids {
                            ci.push(r.id);
                        }
                        if has_ext {
                            ce.push(r.ext);
                        }
                        if has_lp {
                            cl.push(r.lp);
                        }
                    }
                    wf.write_at(at, &cf);
                    if let Some(w) = wi.as_mut() {
                        w.write_at(at, &ci);
                    }
                    if let Some(w) = we.as_mut() {
                        w.write_at(at, &ce);
                    }
                    if let Some(w) = wl.as_mut() {
                        w.write_at(at, &cl);
                    }
                }
                drop(v);
                // SAFETY: every element `0..n` was written sequentially.
                unsafe {
                    self.features = wf.finish();
                    if let Some(w) = wi {
                        self.ids = w.finish();
                    }
                    if let Some(w) = we {
                        self.extents = w.finish();
                    }
                    if let Some(w) = wl {
                        self.label_points = w.finish();
                    }
                }
                return;
            }
            let mut r = Buf::from(v);
            r.settle();
            runs.push(r);
            crate::buf::relieve();
        }
        self.features = Buf::new();
        self.ids = Buf::new();
        self.extents = Buf::new();
        self.label_points = Buf::new();

        let mut pos = vec![0usize; runs.len()];
        let mut heap: BinaryHeap<Reverse<((u64, u64), usize)>> =
            BinaryHeap::with_capacity(runs.len());
        for (r, run) in runs.iter().enumerate() {
            if !run.is_empty() {
                heap.push(Reverse(((run[0].f.ix, run[0].f.seq), r)));
            }
        }
        let chunk_len = ((4 << 20) / row_size).max(1024).min(n);
        let mut cf = Vec::with_capacity(chunk_len);
        let mut ci = Vec::with_capacity(if has_ids { chunk_len } else { 0 });
        let mut ce = Vec::with_capacity(if has_ext { chunk_len } else { 0 });
        let mut cl = Vec::with_capacity(if has_lp { chunk_len } else { 0 });
        let mut wf = FileBufWriter::<Feature>::new(n);
        let mut wi = has_ids.then(|| FileBufWriter::<u64>::new(n));
        let mut we = has_ext.then(|| FileBufWriter::<i64>::new(n));
        let mut wl = has_lp.then(|| FileBufWriter::<u64>::new(n));
        let mut written = 0usize;
        while let Some(Reverse((_, r))) = heap.pop() {
            let idx = pos[r];
            let row = runs[r][idx];
            cf.push(row.f);
            if has_ids {
                ci.push(row.id);
            }
            if has_ext {
                ce.push(row.ext);
            }
            if has_lp {
                cl.push(row.lp);
            }
            pos[r] = idx + 1;
            if pos[r] < runs[r].len() {
                let next = runs[r][pos[r]];
                heap.push(Reverse(((next.f.ix, next.f.seq), r)));
            }
            if cf.len() == chunk_len {
                wf.write_at(written, &cf);
                if let Some(w) = wi.as_mut() {
                    w.write_at(written, &ci);
                }
                if let Some(w) = we.as_mut() {
                    w.write_at(written, &ce);
                }
                if let Some(w) = wl.as_mut() {
                    w.write_at(written, &cl);
                }
                written += cf.len();
                cf.clear();
                ci.clear();
                ce.clear();
                cl.clear();
                crate::buf::relieve();
            }
        }
        if !cf.is_empty() {
            wf.write_at(written, &cf);
            if let Some(w) = wi.as_mut() {
                w.write_at(written, &ci);
            }
            if let Some(w) = we.as_mut() {
                w.write_at(written, &ce);
            }
            if let Some(w) = wl.as_mut() {
                w.write_at(written, &cl);
            }
            written += cf.len();
        }
        debug_assert_eq!(written, n);
        drop(runs);
        // SAFETY: every element `0..n` was written sequentially.
        unsafe {
            self.features = wf.finish();
            if let Some(w) = wi {
                self.ids = w.finish();
            }
            if let Some(w) = we {
                self.extents = w.finish();
            }
            if let Some(w) = wl {
                self.label_points = w.finish();
            }
        }
    }

    /// The feature's geometry, in world coordinates, as `decode_geometry`
    /// reads it back at zoom 0.
    pub fn feature_geometry(&self, f: &Feature) -> DrawVec {
        let mut out = DrawVec::new();
        self.geometry_into(f, &mut out);
        out
    }

    /// Appends the feature's geometry to `out`.
    pub fn geometry_into(&self, f: &Feature, out: &mut DrawVec) {
        self.geometry
            .decode(f.geom_start, f.geom_len, self.geometry_scale, out);
    }

    /// Appends world geometry, whose coordinates must be multiples of the
    /// geometry scale, returning where it starts.
    pub fn push_geometry(&mut self, g: &[Draw]) -> u64 {
        let gs = self.geometry_scale;
        let scaled: DrawVec = g
            .iter()
            .map(|d| {
                debug_assert!(d.x % (1i64 << gs) == 0 && d.y % (1i64 << gs) == 0);
                Draw::new(d.op, d.x >> gs, d.y >> gs)
            })
            .collect();
        let start = self.geometry.len() as u64;
        let mut part = Vec::new();
        Geometry::encode(&mut part, &scaled);
        self.geometry.append(part, g.len() as u64);
        start
    }

    /// The bounds of the feature's points, min x, min y, max x, max y, as
    /// `decode_geometry` gives them at zoom 0.
    pub fn feature_bbox(&self, f: &Feature) -> [i64; 4] {
        let mut b = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for d in &self.feature_geometry(f) {
            if d.op == VT_MOVETO || d.op == VT_LINETO {
                b[0] = b[0].min(d.x);
                b[1] = b[1].min(d.y);
                b[2] = b[2].max(d.x);
                b[3] = b[3].max(d.y);
            }
        }
        b
    }

    /// Lay out one destination range at a time. Sorting its gather list by
    /// source offset keeps reads local without writing a second, globally
    /// sorted index or scanning every entry once per destination range.
    pub fn lay_out_in_order(&mut self, bucket_bytes: u64) {
        let budget = bucket_bytes.clamp(8 << 20, 256 << 20);
        let source = self.geometry.read();
        let pooled = !self.pool_offsets.is_empty();
        let mut geometry = Geometry::default();
        let mut attrs = Chunked::default();
        let mut pool = FileBufWriter::<PoolOffsets>::new(if pooled { self.attrs.len() } else { 0 });
        let mut rest = &mut self.features[..];
        while !rest.is_empty() {
            // Include the gather list and lengths. A single enormous feature
            // may exceed the target, but is never split across two parts.
            let mut bytes = 0;
            let mut n = 0;
            for f in rest.iter() {
                let cost = 32
                    + u64::from(f.geom_len) * 12
                    + u64::from(f.attr_len) * if pooled { 24 } else { 8 };
                if n > 0 && bytes + cost > budget {
                    break;
                }
                bytes += cost;
                n += 1;
            }
            let (batch, tail) = rest.split_at_mut(n);
            rest = tail;
            let mut order: Vec<_> = batch
                .iter()
                .enumerate()
                .map(|(i, f)| (f.geom_start, f.attr_start, i as u32))
                .collect();
            order.par_sort_unstable();
            let mut lengths = vec![0usize; n];
            let out = Shared(lengths.as_mut_ptr());
            order.par_chunks(4096).for_each(|block| {
                let out = &out;
                for &(g, _, i) in block {
                    let len = source.raw(g, batch[i as usize].geom_len).len();
                    // SAFETY: the gather list contains each batch index exactly once.
                    unsafe { *out.0.add(i as usize) = len };
                }
                crate::buf::relieve();
            });
            let (g0, a0) = (geometry.len(), attrs.len());
            let (mut ng, mut na, mut vertices) = (0, 0, 0);
            for (f, len) in batch.iter_mut().zip(&lengths) {
                f.geom_start = (g0 + ng) as u64;
                f.attr_start = (a0 + na) as u64;
                ng += len;
                na += f.attr_len as usize;
                vertices += u64::from(f.geom_len);
            }
            let mut g = Vec::<u8>::with_capacity(ng);
            let mut a = Vec::<Attr>::with_capacity(na);
            let mut p = Vec::<PoolOffsets>::with_capacity(if pooled { na } else { 0 });
            let to = (
                Shared(g.as_mut_ptr()),
                Shared(a.as_mut_ptr()),
                Shared(p.as_mut_ptr()),
            );
            let (old_attrs, old_pool) = (&self.attrs, &self.pool_offsets);
            order.par_chunks(4096).for_each(|block| {
                let to = &to;
                for &(og, oa, i) in block {
                    let f = &batch[i as usize];
                    let (oa, len) = (oa as usize, f.attr_len as usize);
                    let data = source.bytes.slice(og as usize, lengths[i as usize]);
                    let dest = f.attr_start as usize - a0;
                    // SAFETY: prefix sums give disjoint slices covering all
                    // three outputs. The source parts remain live throughout.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr(),
                            to.0.0.add(f.geom_start as usize - g0),
                            data.len(),
                        );
                        std::ptr::copy_nonoverlapping(
                            old_attrs.slice(oa, len).as_ptr(),
                            to.1.0.add(dest),
                            len,
                        );
                        if pooled {
                            std::ptr::copy_nonoverlapping(
                                old_pool[oa..oa + len].as_ptr(),
                                to.2.0.add(dest),
                                len,
                            );
                        }
                    }
                }
                crate::buf::relieve();
            });
            // SAFETY: all jobs joined and filled the slices above.
            unsafe {
                g.set_len(ng);
                a.set_len(na);
                if pooled {
                    p.set_len(na);
                }
            }
            geometry.append(g, vertices);
            attrs.append(a);
            if pooled {
                pool.write_at(a0, &p);
            }
        }
        drop(source);
        if pooled {
            assert_eq!(attrs.len(), self.attrs.len());
        }
        // SAFETY: every pooled attribute was copied once in batch order.
        self.pool_offsets = unsafe { pool.finish() };
        self.geometry = geometry;
        self.attrs = attrs;
    }

    /// Numbers the values in the order the attributes, in turn, first use
    /// them, and lays them out in that order, so that going through the
    /// features in order goes through their values about in order too.
    pub fn number_values_in_order(&mut self, bucket_bytes: u64) {
        let nv = self.values.len();
        if nv == 0 {
            return;
        }
        let stage_budget = bucket_bytes.clamp(8 << 20, 256 << 20);
        let mut new_id: Buf<u32> = if (nv * std::mem::size_of::<u32>()) as u64 <= stage_budget {
            crate::buf::on_heap(|| {
                let mut b = Buf::with_capacity(nv);
                b.resize(nv, u32::MAX);
                b
            })
        } else {
            let mut b = Buf::with_capacity(nv);
            b.resize(nv, u32::MAX);
            b
        };
        // For large string pools keep the inverse permutation in first-use
        // order. Each staging window can then gather just its own values.
        let mut inverse =
            (self.values.bytes_len() as u64 > stage_budget).then(|| Buf::<u32>::with_capacity(nv));
        let mut next = 0u32;
        for (k, a) in self.attrs.iter_mut().enumerate() {
            let v = &mut new_id[a.value as usize];
            if *v == u32::MAX {
                if let Some(ids) = &mut inverse {
                    ids.push(a.value);
                }
                *v = next;
                next += 1;
            }
            a.value = *v;
            crate::buf::scan_checkpoint(k + 1);
        }
        for (original, v) in new_id.iter_mut().enumerate() {
            if *v == u32::MAX {
                if let Some(ids) = &mut inverse {
                    ids.push(original as u32);
                }
                *v = next;
                next += 1;
            }
        }

        let old = &self.values;
        let span = |o: usize| {
            let start = if o == 0 { 0 } else { old.ends.get(o - 1) };
            (start as usize, old.ends.get(o) as usize)
        };
        let fit_meta = (nv * 5) as u64 <= stage_budget;
        let mut types: Buf<i8> = if fit_meta {
            crate::buf::on_heap(|| {
                let mut b = Buf::with_capacity(nv);
                b.resize(nv, 0);
                b
            })
        } else {
            let mut b = Buf::with_capacity(nv);
            b.resize(nv, 0);
            b
        };
        let mut lens: Buf<u32> = if fit_meta {
            crate::buf::on_heap(|| {
                let mut b = Buf::with_capacity(nv);
                b.resize(nv, 0);
                b
            })
        } else {
            let mut b = Buf::with_capacity(nv);
            b.resize(nv, 0);
            b
        };
        for (o, &n) in new_id.iter().enumerate() {
            let (start, end) = span(o);
            types[n as usize] = old.types[o];
            lens[n as usize] = (end - start) as u32;
            crate::buf::scan_checkpoint(o + 1);
        }
        types.settle();

        let mut total = 0u64;
        let mut packed = Ends::default();
        if (nv * std::mem::size_of::<u32>()) as u64 <= stage_budget {
            crate::buf::on_heap(|| {
                packed.reserve(nv);
                for (i, &l) in lens.iter().enumerate() {
                    total += u64::from(l);
                    packed.push(total);
                    if i % (1 << 16) == 0 {
                        crate::buf::relieve();
                    }
                }
            });
        } else {
            packed.reserve(nv);
            for (i, &l) in lens.iter().enumerate() {
                total += u64::from(l);
                packed.push(total);
                if i % (1 << 16) == 0 {
                    crate::buf::relieve();
                }
            }
        }
        drop(lens);

        let mut bytes = FileBufWriter::<u8>::new(total as usize);
        if !bytes.is_file() && inverse.is_none() {
            let to = Shared(bytes.as_heap_mut_ptr().unwrap());
            new_id
                .par_chunks(1 << 14)
                .enumerate()
                .for_each(|(c, block)| {
                    let to = &to;
                    for (k, &n) in block.iter().enumerate() {
                        let (start, end) = span((c << 14) + k);
                        let at = if n == 0 {
                            0
                        } else {
                            packed.get(n as usize - 1) as usize
                        };
                        // SAFETY: the values' new places are disjoint and in bounds.
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                old.bytes.as_ptr().add(start),
                                to.0.add(at),
                                end - start,
                            )
                        };
                    }
                    crate::buf::relieve();
                });
        } else {
            let mut lo = 0usize;
            while lo < nv {
                let b_lo = if lo == 0 { 0 } else { packed.get(lo - 1) };
                let mut hi = lo + 1;
                // Account for both the output bytes and the gather list.
                // A single long string still gets its own window.
                let overhead = if inverse.is_some() { 8 } else { 0 };
                while hi < nv
                    && packed.get(hi) - b_lo + (hi + 1 - lo) as u64 * overhead <= stage_budget
                {
                    hi += 1;
                }
                let b_hi = packed.get(hi - 1);
                let b_len = (b_hi - b_lo) as usize;
                let mut stage: Vec<u8> = Vec::with_capacity(b_len);
                let to = Shared(stage.as_mut_ptr());
                let offset = |n: usize| {
                    if n == lo {
                        0
                    } else {
                        (packed.get(n - 1) - b_lo) as usize
                    }
                };
                let copy = |original: usize, dest: usize| {
                    let (start, end) = span(original);
                    // SAFETY: the permutation partitions [b_lo,b_hi) into
                    // disjoint ranges, one per value.
                    let to = &to;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            old.bytes.as_ptr().add(start),
                            to.0.add(dest),
                            end - start,
                        )
                    };
                };
                if let Some(ids) = &inverse {
                    // Random lookups can fault in the entire old string pool
                    // between pager ticks. Read it in source order and scatter
                    // into the bounded window, just as for geometry above.
                    let mut gather: Vec<_> = ids[lo..hi]
                        .iter()
                        .enumerate()
                        .map(|(i, &id)| {
                            // Windows are at most 256 MiB, except a single
                            // oversized string whose destination is zero.
                            (id, offset(lo + i) as u32)
                        })
                        .collect();
                    gather.par_sort_unstable_by_key(|&(id, _)| id);
                    gather.par_chunks(4096).for_each(|block| {
                        for &(original, dest) in block {
                            copy(original as usize, dest as usize);
                        }
                        crate::buf::relieve();
                    });
                } else {
                    // A file-backed pool that fits in one staging window.
                    new_id
                        .par_chunks(1 << 14)
                        .enumerate()
                        .for_each(|(c, block)| {
                            for (k, &n) in block.iter().enumerate() {
                                copy((c << 14) + k, offset(n as usize));
                            }
                            crate::buf::relieve();
                        });
                }
                // SAFETY: every byte in `[b_lo, b_hi)` was initialized above.
                unsafe { stage.set_len(b_len) };
                bytes.write_at(b_lo as usize, &stage);
                lo = hi;
            }
        }
        drop(new_id);
        packed.settle();
        // SAFETY: every byte in `0..total` was written above.
        let bytes = unsafe { bytes.finish() };
        self.values = Values {
            types,
            ends: packed,
            bytes,
        };
    }

    pub fn feature_attrs(&self, f: &Feature) -> &[Attr] {
        self.attrs.slice(f.attr_start as usize, f.attr_len as usize)
    }

    /// The layer statistics in the form tippecanoe-rs's metadata code takes.
    pub fn layermap(&self) -> BTreeMap<String, LayermapEntry> {
        self.layers
            .iter()
            .map(|l| (l.name.clone(), l.entry.clone()))
            .collect()
    }
}

/// Sorts `buf` by `key` without running parallel random writes directly into
/// a file-backed `MAP_SHARED` mapping (which triggers heavy write
/// amplification on CoW filesystems like btrfs).
fn sort_buf_by_key<T, K, F>(buf: &mut Buf<T>, key: F)
where
    T: Copy + Send + Sync,
    K: Ord + Send,
    F: Fn(&T) -> K + Sync,
{
    let n = buf.len();
    if n <= 1 {
        return;
    }
    if !buf.in_file() {
        buf.par_sort_unstable_by_key(key);
        return;
    }
    let elem_size = std::mem::size_of::<T>().max(1);
    let budget = crate::buf::budget();
    let run_bytes = if budget == u64::MAX {
        256 << 20
    } else {
        (budget / 4).clamp(8 << 20, 256 << 20)
    };
    let run_len = (run_bytes as usize / elem_size).max(1);
    if n <= run_len {
        let mut v = buf.to_vec();
        *buf = Buf::new();
        v.par_sort_unstable_by_key(key);
        *buf = Buf::from(v);
        return;
    }
    let mut runs: Vec<Buf<T>> = Vec::with_capacity(n.div_ceil(run_len));
    for start in (0..n).step_by(run_len) {
        let end = (start + run_len).min(n);
        let mut v = buf[start..end].to_vec();
        v.par_sort_unstable_by_key(&key);
        let mut r = Buf::from(v);
        r.settle();
        runs.push(r);
        crate::buf::relieve();
    }
    *buf = Buf::new();
    let mut pos = vec![0usize; runs.len()];
    let mut heap: BinaryHeap<Reverse<(K, usize)>> = BinaryHeap::with_capacity(runs.len());
    for (r, run) in runs.iter().enumerate() {
        if !run.is_empty() {
            heap.push(Reverse((key(&run[0]), r)));
        }
    }
    let out_cap = ((4 << 20) / elem_size).max(1024).min(n);
    let mut out_chunk = Vec::with_capacity(out_cap);
    let mut writer = FileBufWriter::<T>::new(n);
    let mut written = 0usize;
    while let Some(Reverse((_, r))) = heap.pop() {
        let idx = pos[r];
        out_chunk.push(runs[r][idx]);
        pos[r] = idx + 1;
        if pos[r] < runs[r].len() {
            heap.push(Reverse((key(&runs[r][pos[r]]), r)));
        }
        if out_chunk.len() == out_cap {
            writer.write_at(written, &out_chunk);
            written += out_chunk.len();
            out_chunk.clear();
            crate::buf::relieve();
        }
    }
    if !out_chunk.is_empty() {
        writer.write_at(written, &out_chunk);
        written += out_chunk.len();
    }
    debug_assert_eq!(written, n);
    drop(runs);
    // SAFETY: all `n` elements were written sequentially.
    *buf = unsafe { writer.finish() };
}

/// Sets item `i` of a column that is empty while all its items are 0.
pub fn set_sparse<T: Copy + Default + PartialEq>(column: &mut Buf<T>, i: usize, v: T) {
    if v == T::default() && column.len() <= i {
        return;
    }
    if column.len() <= i {
        // Buf::resize reserves exactly. Grow geometrically for successive
        // writes so a file-backed column isn't remapped for every feature.
        column.reserve(i + 1 - column.len());
        column.resize(i + 1, T::default());
    }
    column[i] = v;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_windows_preserve_first_use_order_and_oversized_values() {
        let mut store = FeatureStore::default();
        // The middle string needs a window of its own. The other windows
        // contain values gathered in a different order from their output.
        let large = "x".repeat((8 << 20) + 1);
        let words = ["first", "", large.as_str(), "third", "last"];
        for (i, word) in words.iter().enumerate() {
            store
                .values
                .append(&[i as i8], &[word.len()], word.as_bytes());
        }
        store.attrs.append(
            [3, 0, 2, 3, 4, 1]
                .map(|value| Attr { key: 0, value })
                .to_vec(),
        );
        store.number_values_in_order(8 << 20);
        assert_eq!(
            store.attrs.iter().map(|a| a.value).collect::<Vec<_>>(),
            [0, 1, 2, 0, 3, 4]
        );
        for (i, original) in [3, 0, 2, 4, 1].into_iter().enumerate() {
            let v = store.values.get(i as u32);
            assert_eq!(v.type_, original as i32);
            assert_eq!(v.s, words[original]);
        }
    }

    #[test]
    fn sparse_columns_grow_in_batches_and_keep_gaps_zeroed() {
        let mut ids = Buf::new();
        set_sparse(&mut ids, 1000, 0u64);
        assert_eq!(ids.capacity(), 0);
        let mut growths = 0;
        for i in 0..1024 {
            let before = ids.capacity();
            set_sparse(&mut ids, 2 * i, i as u64 + 1);
            growths += usize::from(ids.capacity() != before);
        }
        assert!(growths < 20);
        for (i, &id) in ids.iter().enumerate() {
            assert_eq!(id, if i % 2 == 0 { (i / 2 + 1) as u64 } else { 0 });
        }
    }

    #[test]
    fn sort_features_in_place_permutes_sparse_columns() {
        let mut store = FeatureStore::default();
        let specs = [
            (30u64, 1u64, 100u64, 5i64, 900u64),
            (10, 2, 0, 0, 0),
            (20, 0, 200, 15, 0),
            (10, 1, 300, 0, 700),
            (20, 0, 0, 25, 0),
        ];
        // Ensure every (ix, seq) is distinct.
        let mut seen_seq = 0u64;
        for (i, &(ix, _, id, ext, lp)) in specs.iter().enumerate() {
            seen_seq += 1;
            store.features.push(Feature {
                ix,
                seq: 100 - seen_seq,
                ..Default::default()
            });
            store.set_extras(i, id, ext, lp);
        }
        let mut expected: Vec<(u64, u64, u64, i64, u64)> = (0..specs.len())
            .map(|i| {
                let f = store.features[i];
                (
                    f.ix,
                    f.seq,
                    store.id(i),
                    store.extent(i),
                    store.label_point(i),
                )
            })
            .collect();
        expected.sort_by_key(|&(ix, seq, _, _, _)| (ix, seq));

        store.sort_features();
        let got: Vec<(u64, u64, u64, i64, u64)> = (0..specs.len())
            .map(|i| {
                let f = store.features[i];
                (
                    f.ix,
                    f.seq,
                    store.id(i),
                    store.extent(i),
                    store.label_point(i),
                )
            })
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn ends_past_4_gb() {
        let all = [
            0,
            5,
            (1 << 32) - 1,
            1 << 32,
            (1 << 32) + 7,
            (3 << 32) + 1,
            3 << 33,
        ];
        let mut e = Ends::default();
        for &x in &all {
            e.push(x);
        }
        for (i, &x) in all.iter().enumerate() {
            assert_eq!(e.get(i), x);
        }
    }
}
