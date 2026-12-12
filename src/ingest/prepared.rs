//! Persistent input records retain projected coordinates and typed attributes.
//! Unlike an archive they retain features hidden at every zoom.
use super::*;
use crate::update::{Build, invalid};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use tippecanoe::{geometry::Draw, serial::SerialVal};

// The input, parsed values, projected record and SQLite buffers can all
// overlap. A single feature cannot be split across decoding windows.
pub(crate) fn record_limit(o: &Options) -> Option<u64> {
    o.strict_memory_budget.then(|| o.memory_budget() / 8)
}

pub(crate) fn oversized_record(limit: u64) -> Error {
    Error::new(
        EXIT_MEMORY,
        format!(
            "Feature store record exceeds {limit} bytes (one eighth of --memory-budget). Increase the budget or reduce the size of the feature."
        ),
    )
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Projected {
    layer: String,
    kind: i8,
    id: Option<u64>,
    min: i32,
    max: i32,
    points: Vec<(i8, i64, i64)>,
    attributes: Vec<(String, i32, String)>,
}

impl Projected {
    pub(super) fn capture(sf: serialize::InFeature<'_>, layer: &str) -> Self {
        Self {
            layer: layer.to_owned(),
            kind: sf.t,
            id: sf.has_id.then_some(sf.id),
            min: sf.tippecanoe_minzoom,
            max: sf.tippecanoe_maxzoom,
            points: sf.geometry.iter().map(|p| (p.op, p.x, p.y)).collect(),
            attributes: sf
                .full_keys
                .into_iter()
                .zip(sf.full_values)
                .map(|(k, v)| (k.into_owned(), v.type_, v.s))
                .collect(),
        }
    }
    fn add(self, chunk: &mut Chunk, cfg: &Config<'_>) -> crate::Result<()> {
        if !(1..=3).contains(&self.kind)
            || self.points.is_empty()
            || self
                .points
                .iter()
                .any(|(op, _, _)| !matches!(op, 1 | 2 | 7))
            || self.attributes.iter().any(|(_, t, _)| !(0..=7).contains(t))
        {
            return Err(invalid("invalid prepared geometry or attribute"));
        }
        let (full_keys, full_values) = self
            .attributes
            .into_iter()
            .map(|(k, type_, s)| (Cow::Owned(k), SerialVal { type_, s }))
            .unzip();
        let mut sf = serialize::InFeature {
            t: self.kind,
            geometry: self
                .points
                .into_iter()
                .map(|(op, x, y)| Draw::new(op, x, y))
                .collect(),
            id: self.id.unwrap_or(0),
            has_id: self.id.is_some(),
            tippecanoe_minzoom: self.min,
            tippecanoe_maxzoom: self.max,
            full_keys,
            full_values,
        };
        serialize::serialize_feature(chunk, cfg, &mut sf, &self.layer);
        Ok(())
    }
}

/// Capture with the same parser and number formatting used for a normal build.
pub(crate) fn project(input: &[u8], cfg: &Config<'_>, layer: &str) -> crate::Result<Vec<u8>> {
    let mut c = Chunk {
        preparing: Some(Vec::new()),
        ..Default::default()
    };
    let reading = geojson::Reading {
        cfg,
        fname: "feature store",
        layer: 0,
        layername: layer,
    };
    geojson::parse(input, &reading, &mut c, 0);
    let rows = c.preparing.take().unwrap();
    if c.fatal.is_some()
        || c.error.is_some()
        || rows.is_empty()
        || rows.iter().any(|r| r.points.is_empty())
        || c.messages
            .iter()
            .any(|m| !matches!(m.kind, MessageKind::Once("non-numeric id")))
    {
        return Err(invalid("invalid GeoJSON feature, geometry or ID"));
    }
    serde_json::to_vec(&rows).map_err(invalid)
}

// SQLite owns each row until the next step. Copy a bounded window of records
// into contiguous batches so the worker pool can decode them independently.
#[derive(Default)]
struct Batch {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl Batch {
    fn decode(&self, layers: &[String], cfg: &Config<'_>) -> crate::Result<Chunk> {
        let mut chunk = Chunk::new(layers);
        // As in the regular readers, grow on the heap so workers don't
        // contend on the pager lock at every reallocation. Let an oversized
        // feature spill directly, then settle each chunk just once.
        if self.bytes.len() <= 32 << 20 {
            crate::buf::on_heap(|| self.read_into(&mut chunk, cfg))?;
        } else {
            self.read_into(&mut chunk, cfg)?;
        }
        chunk.finish();
        Ok(chunk)
    }

    fn read_into(&self, chunk: &mut Chunk, cfg: &Config<'_>) -> crate::Result<()> {
        let mut start = 0;
        for &end in &self.ends {
            let features: Vec<Projected> =
                serde_json::from_slice(&self.bytes[start..end]).map_err(invalid)?;
            for f in features {
                f.add(chunk, cfg)?;
            }
            if chunk.fatal.is_some() {
                break;
            }
            start = end;
        }
        Ok(())
    }
}

pub(crate) fn read(o: &Options, b: &Build) -> crate::Result<FeatureStore> {
    let threads = ingest_threads(o);
    let pool = crate::pool::Pool::new(threads)?;
    let mut parts = Parts::default();
    let layers = vec![b.layer.clone()];
    let sources = vec![Source {
        layer: b.layer.clone(),
        ..Default::default()
    }];
    let layer_source = BTreeMap::from([(b.layer.clone(), 0)]);
    let unit = [Unit {
        start: 0,
        end: 0,
        seq_base: 0,
        segment: false,
        reader: 0,
    }];
    let mut once = HashSet::new();
    let mut err = Vec::new();
    let mut consumer = UnitConsumer::new(
        &mut parts,
        &unit,
        o.max_tilestats_sample_values,
        "feature store",
        &mut err,
        &mut once,
    );
    let cfg = Config::new(o);
    let db = b.db.lock().unwrap();
    // SQLite can check the length of a BLOB without reading its contents.
    // Guard before stepping onto a huge record produced with a larger budget.
    let limit = record_limit(o);
    let sql = if limit.is_some() {
        "SELECT CASE WHEN length(record) <= ?1 THEN record END FROM features ORDER BY seq"
    } else {
        "SELECT record FROM features ORDER BY seq"
    };
    let mut stmt = db.prepare(sql).map_err(invalid)?;
    let mut records = stmt
        .query(rusqlite::params_from_iter(limit.map(|n| n as i64)))
        .map_err(invalid)?;
    let window_bytes = (o.memory_budget() / 16).clamp(1 << 18, 64 << 20) as usize;
    // Tiny batches leave many per-column buffers below the spill threshold.
    // Keep batches large enough to spill and reduce concurrency instead.
    let batch_bytes = (window_bytes / 8).max(4 << 20).min(window_bytes);
    loop {
        let mut batches = Vec::new();
        let mut bytes = 0;
        let mut batch = Batch::default();
        while let Some(row) = records.next().map_err(invalid)? {
            let record = row.get_ref(0).map_err(invalid)?;
            if let Some(max) = limit
                && matches!(record, rusqlite::types::ValueRef::Null)
            {
                return Err(oversized_record(max));
            }
            let blob = record.as_blob().map_err(invalid)?;
            batch.bytes.extend_from_slice(blob);
            batch.ends.push(batch.bytes.len());
            if batch.bytes.len() >= batch_bytes {
                // A single large geometry may already fill the entire window.
                // Stop at a batch boundary so thread count cannot change it.
                bytes += batch.bytes.len();
                batches.push(std::mem::take(&mut batch));
                if batches.len() == threads || bytes >= window_bytes {
                    break;
                }
            }
        }
        if !batch.ends.is_empty() {
            batches.push(batch);
        }
        if batches.is_empty() {
            break;
        }
        // Collect in sequence order to keep feature ordering and the
        // floating-point sums used by -zg independent of worker scheduling.
        let chunks: Vec<_> = pool.install(|| {
            batches
                .into_par_iter()
                .map(|b| b.decode(&layers, &cfg))
                .collect()
        });
        for chunk in chunks {
            consumer.push(0, chunk?, 0)?;
        }
        o.check_memory()?;
        crate::buf::relieve();
    }
    consumer.finish();
    Ok(pool.install(|| merge(parts, &sources, &layers, &layer_source, o)))
}
