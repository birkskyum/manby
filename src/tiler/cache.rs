//! Reuse the result of making a tile, never the decision to visit it.
//! Replaying the result of *each pass* lets the zoom-wide threshold reduction
//! run normally. A change on the other side of the world can invalidate a tile.
use super::engine::Ctx;
use super::make::{MakeParams, MakeResult, Thresholds, make_tile};
use super::read::ReadTile;
use crate::update::{Build, invalid};
use rusqlite::{Connection, OptionalExtension, params};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::hash::Hash;
use std::sync::atomic::Ordering::Relaxed;
use tippecanoe::{geometry::DrawVec, tile::Strategy};
use xxhash_rust::xxh3::Xxh3;

// Reading the whole cache in key order avoids serializing every worker on
// SQLite for a point lookup. Keep one contiguous buffer and a small index.
// Large stores retain the indexed SQLite lookup with a bounded page cache.
type Slot = (i32, u32, u32, i64);
struct Record {
    fingerprint: [u8; 16],
    start: usize,
    header_end: usize,
    tile_end: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    records: FxHashMap<Slot, Record>,
    bytes: Vec<u8>,
}

impl Snapshot {
    pub fn load(db: &Connection, budget: u64) -> rusqlite::Result<Option<Self>> {
        let limit = (budget / 8).min(512 << 20);
        // Avoid a full table scan on databases far larger than the budget.
        let pages: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = db.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        if pages.saturating_mul(page_size) as u64 > limit.saturating_mul(4) {
            return Ok(None);
        }
        let (count,size):(i64,i64)=db.query_row(
            "SELECT count(*), coalesce(sum(length(header) + coalesce(length(payload),0)),0) FROM cache",
            [],|row| Ok((row.get(0)?,row.get(1)?)))?;
        // Allow for the hash table's capacity rounding and control bytes.
        if (size as u64).saturating_add((count as u64).saturating_mul(192)) > limit {
            return Ok(None);
        }
        let mut records = FxHashMap::with_capacity_and_hasher(count as usize, Default::default());
        let mut bytes = Vec::with_capacity(size as usize);
        let mut stmt = db.prepare("SELECT z,x,y,pass,fingerprint,header,payload FROM cache")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let slot = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            let fingerprint = row.get(4)?;
            let start = bytes.len();
            bytes.extend_from_slice(row.get_ref(5)?.as_blob()?);
            let header_end = bytes.len();
            let tile_end = row.get_ref(6)?.as_blob_or_null()?.map(|tile| {
                bytes.extend_from_slice(tile);
                bytes.len()
            });
            records.insert(
                slot,
                Record {
                    fingerprint,
                    start,
                    header_end,
                    tile_end,
                },
            );
        }
        Ok(Some(Self { records, bytes }))
    }

    fn lookup(&self, slot: Slot, key: [u8; 16]) -> Option<(&[u8], Option<Vec<u8>>)> {
        let r = self.records.get(&slot)?;
        if key != r.fingerprint {
            return None;
        }
        Some((
            &self.bytes[r.start..r.header_end],
            r.tile_end.map(|end| self.bytes[r.header_end..end].to_vec()),
        ))
    }
}

// Infinite attribute thresholds need a lossless representation in JSON.
type Limits = [u64; 5];
fn bits(t: Thresholds) -> Limits {
    [
        t.gamma.to_bits(),
        t.mingap,
        t.minextent as u64,
        t.mindrop_sequence,
        t.minattribute.to_bits(),
    ]
}
fn limits(b: Limits) -> Thresholds {
    Thresholds {
        gamma: f64::from_bits(b[0]),
        mingap: b[1],
        minextent: b[2] as i64,
        mindrop_sequence: b[3],
        minattribute: f64::from_bits(b[4]),
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    len: i64,
    strategy: Option<[usize; 9]>,
    th: Limits,
    size: u64,
    count: u64,
    dropping: bool,
    reusable: Option<Limits>,
    gap: u64,
    sequence: u64,
    truncated: bool,
    children: bool,
    skipped: bool,
}

impl Saved {
    fn capture(r: &MakeResult) -> Self {
        Self {
            len: r.len,
            strategy: r.strategy.as_ref().map(|s| {
                [
                    s.dropped_by_rate,
                    s.dropped_by_gamma,
                    s.dropped_as_needed,
                    s.coalesced_as_needed,
                    s.detail_reduced,
                    s.tiny_polygons,
                    s.truncated_zooms,
                    s.tile_size,
                    s.feature_count,
                ]
            }),
            th: bits(r.th_out),
            size: r.tile_size_out,
            count: r.feature_count_out,
            dropping: r.still_dropping,
            reusable: r.reusable.map(bits),
            gap: r.reuse_gap,
            sequence: r.reuse_drop_sequence,
            truncated: r.truncated,
            children: r.children_must_go_on,
            skipped: r.skipped,
        }
    }
    fn restore(self, tile: Option<Vec<u8>>) -> MakeResult {
        MakeResult {
            len: self.len,
            tile,
            strategy: self.strategy.map(|a| Strategy {
                dropped_by_rate: a[0],
                dropped_by_gamma: a[1],
                dropped_as_needed: a[2],
                coalesced_as_needed: a[3],
                detail_reduced: a[4],
                tiny_polygons: a[5],
                truncated_zooms: a[6],
                tile_size: a[7],
                feature_count: a[8],
            }),
            th_out: limits(self.th),
            tile_size_out: self.size,
            feature_count_out: self.count,
            still_dropping: self.dropping,
            reusable: self.reusable.map(limits),
            reuse_gap: self.gap,
            reuse_drop_sequence: self.sequence,
            truncated: self.truncated,
            children_must_go_on: self.children,
            skipped: self.skipped,
            error: None,
            tilestats: Default::default(),
        }
    }
}

// Hash values, not offsets or pool indices, which can change on every build.
// This path is only used with update's fixed, restricted tiling recipe.
fn fingerprint(recipe: u128, ctx: &Ctx<'_>, rt: &ReadTile, mp: &MakeParams) -> [u8; 16] {
    let mut h = Xxh3::new();
    recipe.hash(&mut h);
    let o = ctx.o;
    (
        o.minzoom,
        o.maxzoom,
        o.basezoom,
        o.droprate.to_bits(),
        o.geometry_scale,
        o.cluster_maxzoom,
        mp.maxzoom,
        mp.simplification.to_bits(),
        bits(mp.th),
    )
        .hash(&mut h);
    (
        rt.z,
        rt.x,
        rt.y,
        rt.original_features,
        rt.unclipped_features,
        rt.minzoom_feature_pending,
        rt.elided_tail,
        rt.elided_dropping_by_rate,
        rt.skip_unless_dropping,
        rt.cands.len(),
        rt.gaps.len(),
    )
        .hash(&mut h);
    let mut scratch = DrawVec::new();
    let store = ctx.store;
    for (i, c) in rt.cands.iter().enumerate() {
        crate::buf::scan_checkpoint(i + 1);
        (c.dropped, c.elided_before, c.geom_len).hash(&mut h);
        if !rt.gaps.is_empty() {
            rt.gap(i).hash(&mut h);
        }
        for d in rt.cand_geom(c, &mut scratch) {
            (d.op, d.x, d.y).hash(&mut h);
        }
        hash_feature(&mut h, store, c.fi as usize);
    }
    h.digest128().to_le_bytes()
}

pub(super) fn hash_feature(h: &mut Xxh3, store: &crate::store::FeatureStore, idx: usize) {
    let f = &store.features[idx];
    (
        f.ix,
        f.feature_minzoom,
        f.tippecanoe_minzoom,
        f.tippecanoe_maxzoom,
        f.t,
        f.keep_index,
        f.has_id,
        store.id(idx),
        store.extent(idx),
        store.label_point(idx),
        f.attr_len,
    )
        .hash(h);
    store.layers[f.layer as usize].name.hash(h);
    for a in store.feature_attrs(f) {
        store.keys[a.key as usize].hash(h);
        let v = store.values.get(a.value);
        (v.type_, v.s).hash(h);
    }
}

pub(crate) fn make(
    b: &Build,
    ctx: &Ctx<'_>,
    rt: &ReadTile,
    mp: &MakeParams,
    pass: usize,
) -> crate::Result<MakeResult> {
    // Extra geometry and filter-generated values are outside the recipe.
    if !rt.extras.is_empty() {
        b.misses.fetch_add(1, Relaxed);
        return Ok(make_tile(ctx, rt, mp));
    }
    let pass = pass as i64;
    let key = fingerprint(b.recipe_hash, ctx, rt, mp);
    let saved = if let Some(snapshot) = &b.snapshot {
        snapshot
            .lookup((rt.z, rt.x, rt.y, pass), key)
            .map(|(header, tile)| (Cow::Borrowed(header), tile))
    } else {
        let db = b.db.lock().unwrap();
        let mut stmt = db
            .prepare_cached(
                "SELECT header,payload FROM cache
             WHERE z=? AND x=? AND y=? AND pass=? AND fingerprint=?",
            )
            .map_err(invalid)?;
        stmt.query_row(params![rt.z, rt.x, rt.y, pass, key], |row| {
            Ok((Cow::Owned(row.get::<_, Vec<u8>>(0)?), row.get(1)?))
        })
        .optional()
        .map_err(invalid)?
    };
    if let Some((header, tile)) = saved {
        let entry: Saved = serde_json::from_slice(&header).map_err(invalid)?;
        b.hits.fetch_add(1, Relaxed);
        return Ok(entry.restore(tile));
    }
    b.misses.fetch_add(1, Relaxed);
    let r = make_tile(ctx, rt, mp);
    if r.len >= 0 && r.error.is_none() && r.tilestats.is_empty() {
        let header = serde_json::to_vec(&Saved::capture(&r)).map_err(invalid)?;
        b.db.lock()
            .unwrap()
            .prepare_cached("INSERT OR REPLACE INTO cache VALUES (?,?,?,?,?,?,?)")
            .map_err(invalid)?
            .execute(params![rt.z, rt.x, rt.y, pass, key, header, r.tile])
            .map_err(invalid)?;
    }
    Ok(r)
}
