//! Reuse a whole branch only after matching its clipped, ordered input.
//! Below this cut the recipe must make each tile independently. Other
//! recipes use the per-pass cache so the zoom-wide reductions still run.
use super::engine::Ctx;
use super::make::{MakeResult, can_drop_as_needed};
use super::read::{ReadTile, TileInput};
use super::{TileOptions, TileStats};
use crate::Result;
use crate::sink::TileSink;
use crate::update::{Build, invalid};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, atomic::Ordering::Relaxed};
use tippecanoe::options::{A_EXTEND_ZOOMS, A_VARIABLE_DEPTH_PYRAMID};
use tippecanoe::tile::Strategy;

type Key = (u32, u32);
type Top = (i64, u32, u32);

#[derive(Default, Serialize, Deserialize)]
struct Summary {
    passes: u64,
    tiles: u64,
    levels: BTreeMap<i32, [usize; 9]>,
    top: Option<Top>,
}

fn better((len, x, y): Top, old: Top) -> bool {
    len > old.0 || (len == old.0 && (x, y) < (old.1, old.2))
}

impl Summary {
    fn add(&mut self, rt: &ReadTile, result: &MakeResult, maxzoom: i32) {
        self.passes += 1;
        self.tiles += u64::from(result.tile.is_some());
        let a = self.levels.entry(rt.z).or_default();
        if let Some(s) = result.strategy {
            a[0] += s.dropped_by_rate;
            a[1] += s.dropped_by_gamma;
            a[2] += s.dropped_as_needed;
            a[3] += s.coalesced_as_needed;
            a[4] += s.detail_reduced;
            a[5] += s.tiny_polygons;
            a[6] += s.truncated_zooms;
        }
        a[7] = a[7].max(result.tile_size_out as usize);
        a[8] = a[8].max(result.feature_count_out as usize);
        let top = (result.len, rt.x, rt.y);
        if rt.z == maxzoom && self.top.is_none_or(|old| better(top, old)) {
            self.top = Some(top);
        }
    }

    fn merge(
        &self,
        stats: &mut TileStats,
        largest: &mut i32,
        top: &mut Top,
        maxzoom: i32,
    ) -> Result<()> {
        for (&z, a) in &self.levels {
            if !(0..=maxzoom).contains(&z) {
                return Err(invalid("invalid cached zoom"));
            }
            *largest = (*largest).max(z);
            if stats.strategies.len() <= z as usize {
                stats.strategies.resize(z as usize + 1, Strategy::default());
            }
            let s = &mut stats.strategies[z as usize];
            s.dropped_by_rate += a[0];
            s.dropped_by_gamma += a[1];
            s.dropped_as_needed += a[2];
            s.coalesced_as_needed += a[3];
            s.detail_reduced += a[4];
            s.tiny_polygons += a[5];
            s.truncated_zooms += a[6];
            s.tile_size = s.tile_size.max(a[7]);
            s.feature_count = s.feature_count.max(a[8]);
        }
        if let Some(t) = self.top
            && better(t, *top)
        {
            *top = t;
        }
        Ok(())
    }
}

struct Branch {
    key: [u8; 16],
    reused: bool,
    summary: Summary,
}

pub(super) struct Branches {
    pub zoom: i32,
    maxzoom: i32,
    active: Mutex<BTreeMap<Key, Branch>>,
}

impl Branches {
    pub fn new(o: &TileOptions, b: &Build) -> Result<Option<Self>> {
        // Never prune below the minimum zoom. Tippecanoe chooses its jumps
        // there using the number and distribution of all parent tiles.
        let zoom = (o.maxzoom / 2).clamp(2, 7).max(o.minzoom).max(o.iz + 1);
        if zoom > 7
            || zoom >= o.maxzoom
            || o.a(A_VARIABLE_DEPTH_PYRAMID)
            || o.a(A_EXTEND_ZOOMS)
            || o.extend_zooms_max > 0
            || (!o.as_needed_per_tile && can_drop_as_needed(o, zoom, o.cluster_maxzoom))
        {
            return Ok(None);
        }
        b.db.lock()
            .unwrap()
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS branches(
                bx INTEGER, by_ INTEGER, fingerprint BLOB, summary BLOB,
                PRIMARY KEY(bx,by_)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS branch_tiles(
                bx INTEGER, by_ INTEGER, z INTEGER, x INTEGER, y INTEGER, payload BLOB,
                PRIMARY KEY(bx,by_,z,x,y)) WITHOUT ROWID;",
            )
            .map_err(invalid)?;
        Ok(Some(Self {
            zoom,
            maxzoom: o.maxzoom,
            active: Default::default(),
        }))
    }

    pub fn reuse(&self, b: &Build, ctx: &Ctx<'_>, input: &TileInput) -> Result<bool> {
        let key = input.branch_key(ctx, b.recipe_hash)?;
        let (x, y) = (input.x, input.y);
        let mut active = self.active.lock().unwrap();
        let db = b.db.lock().unwrap();
        let saved: Option<Vec<u8>> = db
            .prepare_cached("SELECT summary FROM branches WHERE bx=? AND by_=? AND fingerprint=?")
            .map_err(invalid)?
            .query_row(params![x, y, key], |row| row.get(0))
            .optional()
            .map_err(invalid)?;
        let reused = saved.is_some();
        let summary = if let Some(bytes) = saved {
            serde_json::from_slice(&bytes).map_err(invalid)?
        } else {
            // A move or deletion can leave no output for an old coordinate.
            db.prepare_cached("DELETE FROM branch_tiles WHERE bx=? AND by_=?")
                .map_err(invalid)?
                .execute([x, y])
                .map_err(invalid)?;
            Summary::default()
        };
        active.insert(
            (x, y),
            Branch {
                key,
                reused,
                summary,
            },
        );
        Ok(reused)
    }

    pub fn save(&self, b: &Build, rt: &ReadTile, result: &MakeResult) -> Result<()> {
        b.misses.fetch_add(1, Relaxed);
        let shift = rt.z - self.zoom;
        let coords = (rt.x >> shift, rt.y >> shift);
        let mut active = self.active.lock().unwrap();
        // A direct root chain can bypass the cut entirely.
        let Some(branch) = active.get_mut(&coords) else {
            return Ok(());
        };
        if result.len < 0 || result.error.is_some() {
            return Ok(());
        }
        if !result.tilestats.is_empty() || result.skipped {
            return Err(invalid("unexpected tile statistics in a fixed branch"));
        }
        branch.summary.add(rt, result, self.maxzoom);
        if let Some(data) = &result.tile {
            b.db.lock()
                .unwrap()
                .prepare_cached("INSERT INTO branch_tiles VALUES (?,?,?,?,?,?)")
                .map_err(invalid)?
                .execute(params![coords.0, coords.1, rt.z, rt.x, rt.y, data])
                .map_err(invalid)?;
        }
        Ok(())
    }

    // Replay only branches seen in this walk. Stream payloads directly from
    // SQLite to the sink, without queuing child work or allocating spools.
    pub fn finish(
        &self,
        b: &Build,
        sink: &dyn TileSink,
        stats: &mut TileStats,
        largest: &mut i32,
        most: i64,
    ) -> Result<()> {
        let active = self.active.lock().unwrap();
        let db = b.db.lock().unwrap();
        let mut top = (most, stats.midx, stats.midy);
        let mut old = db
            .prepare("SELECT bx,by_ FROM branches")
            .map_err(invalid)?
            .query_map([], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)))
            .map_err(invalid)?
            .collect::<rusqlite::Result<BTreeSet<Key>>>()
            .map_err(invalid)?;
        let mut select = db
            .prepare("SELECT z,x,y,payload FROM branch_tiles WHERE bx=? AND by_=?")
            .map_err(invalid)?;
        let mut write = db
            .prepare("INSERT OR REPLACE INTO branches VALUES (?,?,?,?)")
            .map_err(invalid)?;
        for (&(x, y), branch) in active.iter() {
            old.remove(&(x, y));
            if !branch.reused {
                write
                    .execute(params![
                        x,
                        y,
                        branch.key,
                        serde_json::to_vec(&branch.summary).map_err(invalid)?
                    ])
                    .map_err(invalid)?;
                continue;
            }
            let mut rows = select.query([x, y]).map_err(invalid)?;
            let mut count = 0;
            while let Some(row) = rows.next().map_err(invalid)? {
                sink.write_tile(
                    row.get(0).map_err(invalid)?,
                    row.get(1).map_err(invalid)?,
                    row.get(2).map_err(invalid)?,
                    row.get_ref(3)
                        .map_err(invalid)?
                        .as_blob()
                        .map_err(invalid)?,
                )?;
                count += 1;
            }
            if count != branch.summary.tiles {
                return Err(invalid("incomplete cached branch"));
            }
            stats.tiles += count;
            branch
                .summary
                .merge(stats, largest, &mut top, self.maxzoom)?;
            b.hits.fetch_add(branch.summary.passes, Relaxed);
            b.branches_reused.fetch_add(1, Relaxed);
        }
        (stats.midx, stats.midy) = (top.1, top.2);
        for (x, y) in old {
            db.execute("DELETE FROM branches WHERE bx=? AND by_=?", [x, y])
                .map_err(invalid)?;
            db.execute("DELETE FROM branch_tiles WHERE bx=? AND by_=?", [x, y])
                .map_err(invalid)?;
        }
        Ok(())
    }
}
