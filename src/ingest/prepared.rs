//! Persistent input records retain projected coordinates and typed attributes.
//! Unlike an archive they retain features hidden at every zoom.
use super::*;
use crate::update::{Build, invalid};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use tippecanoe::{geometry::Draw, serial::SerialVal};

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

pub(crate) fn read(o: &Options, b: &Build) -> crate::Result<FeatureStore> {
    let pool = crate::pool::Pool::new(o.thread_count())?;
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
    let mut stmt = db
        .prepare("SELECT record FROM features ORDER BY seq")
        .map_err(invalid)?;
    let mut records = stmt.query([]).map_err(invalid)?;
    let mut chunk = Chunk::new(&layers);
    let mut bytes = 0;
    let limit = (o.memory_budget() / 16).clamp(1 << 18, 8 << 20) as usize;
    while let Some(row) = records.next().map_err(invalid)? {
        let blob = row
            .get_ref(0)
            .map_err(invalid)?
            .as_blob()
            .map_err(invalid)?;
        let features: Vec<Projected> = serde_json::from_slice(blob).map_err(invalid)?;
        for f in features {
            f.add(&mut chunk, &cfg)?;
        }
        bytes += blob.len();
        if bytes >= limit || chunk.fatal.is_some() {
            consumer.push(0, chunk, 0)?;
            chunk = Chunk::new(&layers);
            bytes = 0;
            crate::buf::relieve();
        }
    }
    if bytes > 0 {
        consumer.push(0, chunk, 0)?;
    }
    consumer.finish();
    Ok(pool.install(|| merge(parts, &sources, &layers, &layer_source, o)))
}
