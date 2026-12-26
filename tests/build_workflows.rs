//! Exercise the public command line, including rollback and tile payload parity.
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arrow_array::{
    ArrayRef, BinaryArray, Float64Array, Int64Array, RecordBatch, StringArray, UInt64Array,
};
use parquet::arrow::ArrowWriter;

struct Work(PathBuf);

impl Work {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "manby-build-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let work = Self(path);
        work.write(
            "in.geojsonl",
            format!(
                "{}{}{}",
                point(1, 30, 30),
                point(2, -120, -50),
                point(3, 110, 55)
            ),
        );
        work
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        fs::write(self.0.join(name), data).unwrap();
    }
    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
    fn run(&self, args: &str, input: &[u8], success: bool) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_manby"))
            .args(args.split_whitespace())
            .current_dir(&self.0)
            .env("TIPPECANOE_MAX_THREADS", "2")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.success(),
            success,
            "{args}: {:?} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn ok(&self, args: &str) -> Output {
        self.run(args, &[], true)
    }
    fn tiles(&self, name: &str) -> BTreeMap<(u8, u32, u32), Vec<u8>> {
        if name.ends_with(".pmtiles") {
            let data = self.read(name);
            tippecanoe::pmtiles_file::pmtiles_entries_tms(&data, 0, 32)
                .into_iter()
                .map(|e| {
                    (
                        (e.z, e.x, e.y),
                        data[e.offset as usize..e.offset as usize + e.length as usize].to_vec(),
                    )
                })
                .collect()
        } else {
            let db = rusqlite::Connection::open(self.0.join(name)).unwrap();
            db.prepare("SELECT zoom_level,tile_column,tile_row,tile_data FROM tiles")
                .unwrap()
                .query_map([], |r| {
                    // MBTiles stores TMS rows. Compare both formats in XYZ.
                    let z: u8 = r.get(0)?;
                    let y: u32 = r.get(2)?;
                    Ok(((z, r.get(1)?, (1u32 << z) - 1 - y), r.get(3)?))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        }
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn point(i: u32, x: i32, y: i32) -> String {
    format!(
        "{{\"type\":\"Feature\",\"id\":{i},\"properties\":{{\"label\":\"place {i}\",\"n\":{i}}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[{x},{y}]}}}}\n"
    )
}

fn gzip(input: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(input).unwrap();
    gz.finish().unwrap()
}

fn wkb(x: f64) -> Vec<u8> {
    let mut g = vec![1, 1, 0, 0, 0];
    g.extend(x.to_le_bytes());
    g.extend(30f64.to_le_bytes());
    g
}

fn parquet(w: &Work, name: &str, ids: ArrayRef, rows: &[(Option<Vec<u8>>, Option<&str>)]) {
    let geom = BinaryArray::from_iter(rows.iter().map(|r| r.0.as_deref()));
    let labels = StringArray::from_iter(rows.iter().map(|r| r.1));
    let batch = RecordBatch::try_from_iter([
        ("key", ids),
        ("label", Arc::new(labels) as ArrayRef),
        ("geometry", Arc::new(geom) as ArrayRef),
    ])
    .unwrap();
    let file = fs::File::create(w.0.join(name)).unwrap();
    let mut writer = ArrowWriter::try_new(file, batch.schema(), None).unwrap();
    // Split edits across row groups, including successive writes to one ID.
    for i in 0..rows.len() {
        writer.write(&batch.slice(i, 1)).unwrap();
        writer.flush().unwrap();
    }
    writer.close().unwrap();
}

#[test]
fn geoparquet_updates_match_full_builds() {
    let w = Work::new();
    let old = (Some(wkb(0.)), Some("old"));
    let moved = (Some(wkb(-135.)), Some("Zürich"));
    let kept = (Some(wkb(46.)), None);
    let added = (Some(wkb(60.)), Some("new"));
    // the smallest and the largest ID, in a column of another type than the edits
    let ids = |v: Vec<u64>| Arc::new(UInt64Array::from(v)) as ArrayRef;
    parquet(
        &w,
        "places.geoparquet",
        ids(vec![0, u64::MAX, 2]),
        &[old.clone(), kept.clone(), (Some(wkb(10.)), None)],
    );
    parquet(
        &w,
        "edits.parquet",
        Arc::new(Int64Array::from(vec![0, 2, 3, 0])),
        &[old, (None, None), added.clone(), moved.clone()],
    );
    parquet(
        &w,
        "result.parquet",
        ids(vec![0, u64::MAX, 3]),
        &[moved, kept, added],
    );
    let opts = "-q -z5 -r1 --use-attribute-for-id=key";
    for ext in ["pmtiles", "mbtiles"] {
        let name = format!("out.{ext}");
        let before = format!("before.{ext}");
        let after = format!("after.{ext}");
        w.ok(&format!("{opts} -o {before} places.geoparquet"));
        w.ok(&format!("{opts} -l places -o {after} result.parquet"));
        assert_ne!(w.tiles(&before), w.tiles(&after));
        w.ok(&format!("{opts} --updatable -o {name} places.geoparquet"));
        assert_eq!(w.tiles(&name), w.tiles(&before));
        w.ok(&format!("update -q {name} edits.parquet"));
        assert_eq!(w.tiles(&name), w.tiles(&after));
    }
}

#[test]
fn updates_tiles_on_a_grid() {
    let w = Work::new();
    w.write(
        "in.geojsonl",
        format!("{}{}", point(1, 7, 47), point(2, 9, 46)),
    );
    // moved, taken out, and one of two that the grid has no place for
    let gone = "{\"type\":\"Feature\",\"id\":2,\"geometry\":null}\n";
    let added = format!("{}{}", point(3, 10, 45), point(4, -120, -50));
    w.write("edits", format!("{}{gone}{added}", point(1, 8, 47)));
    w.write("after.geojsonl", format!("{}{added}", point(1, 8, 47)));
    let grid = "--tile-grid=EPSG:2056,2419995.75,1350004.29,1024000";
    let opts = format!("-q -z4 -r1 -l in {grid}");
    w.ok(&format!("{opts} --updatable -o out.mbtiles in.geojsonl"));
    w.ok("update -q out.mbtiles edits");
    w.ok(&format!("{opts} -o after.mbtiles after.geojsonl"));
    assert!(!w.tiles("out.mbtiles").is_empty());
    assert_eq!(w.tiles("out.mbtiles"), w.tiles("after.mbtiles"));
    let crs = |name: &str| -> String {
        let db = rusqlite::Connection::open(w.0.join(name)).unwrap();
        let sql = "SELECT group_concat(value) FROM (SELECT value FROM metadata \
                   WHERE name IN ('crs', 'bounds') ORDER BY name)";
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    };
    assert_eq!(crs("out.mbtiles"), crs("after.mbtiles"));
    assert!(crs("out.mbtiles").ends_with("EPSG:2056"));
}

#[test]
fn geoparquet_rejects_ambiguous_ids_and_rolls_back_bad_edits() {
    let w = Work::new();
    let row = (Some(wkb(12.)), None);
    let ids = |v: Vec<Option<i64>>| Arc::new(Int64Array::from(v)) as ArrayRef;
    let one = || ids(vec![Some(1)]);
    let create = "-q -z3 --updatable -o out.pmtiles";
    let with_id = format!("{create} --use-attribute-for-id key in.parquet");
    parquet(&w, "in.parquet", one(), std::slice::from_ref(&row));
    w.run(&format!("{create} in.parquet"), &[], false);
    w.run(
        &format!("{create} --use-attribute-for-id=missing in.parquet"),
        &[],
        false,
    );
    parquet(
        &w,
        "in.parquet",
        ids(vec![Some(1), Some(1)]),
        &[row.clone(), row.clone()],
    );
    w.run(&with_id, &[], false);
    parquet(&w, "in.parquet", one(), &[(None, None)]);
    w.run(&with_id, &[], false);
    parquet(&w, "in.parquet", one(), std::slice::from_ref(&row));
    w.ok(&with_id);
    let before = w.read("out.pmtiles");
    w.run("update out.pmtiles in.geojsonl", &[], false);
    let edit = "update out.pmtiles bad.parquet";
    for id in [
        ids(vec![None]),
        ids(vec![Some(-1)]),
        Arc::new(Float64Array::from(vec![1.])),
    ] {
        parquet(&w, "bad.parquet", id, std::slice::from_ref(&row));
        w.run(edit, &[], false);
    }
    for (key, geom) in [
        (4, None),                                  // unknown delete
        (1, Some(vec![1, 1])),                      // truncated WKB
        (1, Some(vec![1, 2, 0, 0, 0, 0, 0, 0, 0])), // empty line
        (1, Some(vec![1, 7, 0, 0, 0, 0, 0, 0, 0])), // geometry collection
    ] {
        parquet(
            &w,
            "bad.parquet",
            ids(vec![Some(2), Some(key)]),
            &[(Some(wkb(80.)), Some("rollback")), (geom, None)],
        );
        w.run(edit, &[], false);
        assert_eq!(w.read("out.pmtiles"), before);
    }
    w.ok("build -q out.pmtiles.manby -o rebuilt.pmtiles");
    assert_eq!(w.tiles("out.pmtiles"), w.tiles("rebuilt.pmtiles"));
}

#[test]
fn prepare_geoparquet_projects_without_an_id_column() {
    let w = Work::new();
    w.write(
        "lines.parquet",
        include_bytes!("arrow/ne_110m_admin_1_states_provinces_lines-5070.parquet"),
    );
    w.ok("prepare -q -z4 -o lines.manby lines.parquet");
    w.ok("build -q lines.manby -o replay.pmtiles");
    w.ok("-q -z4 -o direct.pmtiles lines.parquet");
    assert_eq!(w.tiles("direct.pmtiles"), w.tiles("replay.pmtiles"));
}

#[test]
fn strict_budget_is_per_invocation_and_preserves_the_archive_and_store() {
    let w = Work::new();
    let strict = "--strict-memory-budget --memory-budget=512M";
    let tiny = "--strict-memory-budget --memory-budget=1";
    w.ok(&format!(
        "-q -z3 {strict} --updatable -o live.pmtiles in.geojsonl"
    ));
    w.write("change.geojsonl", point(2, 100, 15));
    let before = w.read("live.pmtiles");
    for args in [
        format!("update -q {tiny} live.pmtiles change.geojsonl"),
        format!("-q {tiny} -f -o live.pmtiles in.geojsonl"),
        format!("prepare -q {tiny} -o bad.manby in.geojsonl"),
        format!("build -q {tiny} live.pmtiles.manby -o bad.mbtiles"),
    ] {
        let failure = w.run(&args, &[], false);
        assert_eq!(failure.status.code(), Some(tippecanoe::errors::EXIT_MEMORY));
        assert!(String::from_utf8_lossy(&failure.stderr).contains("memory-budget"));
        assert_eq!(w.read("live.pmtiles"), before);
        assert!(!w.0.join("bad.manby").exists());
        assert!(!w.0.join("bad.mbtiles").exists());
    }
    w.ok("build -q live.pmtiles.manby -o intact.pmtiles");
    assert_eq!(w.tiles("live.pmtiles"), w.tiles("intact.pmtiles"));
    w.ok(&format!("update -q {strict} live.pmtiles change.geojsonl"));
    assert_ne!(w.tiles("live.pmtiles"), w.tiles("intact.pmtiles"));
    w.ok(&format!(
        "build -q {strict} live.pmtiles.manby -o result.mbtiles"
    ));
    assert_eq!(w.tiles("live.pmtiles"), w.tiles("result.mbtiles"));
}

#[test]
fn strict_budget_rejects_oversized_records_and_rolls_back_earlier_edits() {
    let w = Work::new();
    let strict = "--strict-memory-budget --memory-budget=128M";
    w.ok("-q -z3 --updatable -o live.pmtiles in.geojsonl");
    let archive = w.read("live.pmtiles");
    let store = w.read("live.pmtiles.manby");
    // Apply one valid edit before encountering a line over the 16 MiB limit.
    let large = point(2, 0, 0).replace("place 2", &"x".repeat(16 << 20));
    w.write("changes.geojsonl", point(1, 0, 0) + &large);
    let rejected = |args: &str| {
        let out = w.run(args, &[], false);
        assert_eq!(out.status.code(), Some(tippecanoe::errors::EXIT_MEMORY));
        assert!(String::from_utf8_lossy(&out.stderr).contains("16777216 bytes"));
    };
    rejected(&format!("update -q {strict} live.pmtiles changes.geojsonl"));
    assert_eq!(w.read("live.pmtiles"), archive);
    assert_eq!(w.read("live.pmtiles.manby"), store);
    // A store prepared under another budget may already contain a huge
    // record. It must be refused before SQLite materializes the BLOB.
    let db = rusqlite::Connection::open(w.0.join("live.pmtiles.manby")).unwrap();
    db.execute(
        "UPDATE features SET record=zeroblob(16777217) WHERE seq=(SELECT min(seq) FROM features)",
        [],
    )
    .unwrap();
    drop(db);
    rejected(&format!(
        "build -q {strict} live.pmtiles.manby -o large.pmtiles"
    ));
    assert!(!w.0.join("large.pmtiles").exists());
}

#[test]
fn strict_budget_requires_an_explicit_size_and_protects_existing_files() {
    let w = Work::new();
    let failure = w.run(
        "-q --strict-memory-budget -o new.pmtiles in.geojsonl",
        &[],
        false,
    );
    assert!(String::from_utf8_lossy(&failure.stderr).contains("requires --memory-budget"));
    assert!(!w.0.join("new.pmtiles").exists());
    let args = "-q -z2 --strict-memory-budget --memory-budget=512M -o new.pmtiles in.geojsonl";
    w.ok(args);
    let first = w.read("new.pmtiles");
    w.run(args, &[], false);
    assert_eq!(w.read("new.pmtiles"), first);
    w.ok(&format!("-f {args}"));
}

#[test]
fn prepared_reads_preserve_order_across_worker_counts() {
    let w = Work::new();
    // Cross the 4 MiB batch boundary even with a small feature count.
    let note = format!(r#""note":"{}","n":"#, "x".repeat(640));
    let features: String = (0..7000)
        .map(|i| point(i, (i % 280) as i32 - 140, 32).replace("\"n\":", &note))
        .collect();
    w.write("many.geojsonl", features);
    w.ok("prepare -q -r1 -z3 -o many.manby many.geojsonl");
    for (threads, budget) in [(1, "16M"), (4, "128M")] {
        w.ok(&format!(
            "build -q --threads={threads} --memory-budget={budget} many.manby -o {threads}.pmtiles"
        ));
    }
    w.ok("-q -r1 -z3 -o fresh.pmtiles many.geojsonl");
    assert_eq!(w.tiles("1.pmtiles"), w.tiles("4.pmtiles"));
    assert_eq!(w.tiles("1.pmtiles"), w.tiles("fresh.pmtiles"));
}

#[test]
fn store_commands_do_not_capture_tippecanoe_inputs_or_option_values() {
    let w = Work::new();
    w.ok("-q -z1 -l places -o reference.pmtiles in.geojsonl");
    for name in ["prepare", "build", "update"] {
        w.write(name, w.read("in.geojsonl"));
        w.ok(&format!("{name} -q -z1 -l places -o {name}.pmtiles"));
        assert_eq!(
            w.tiles(&format!("{name}.pmtiles")),
            w.tiles("reference.pmtiles")
        );
    }
    w.ok("-q -z1 -l --updatable -o plain.pmtiles in.geojsonl");
    assert!(!w.0.join("plain.pmtiles.manby").exists());
    w.ok("-q -z1 -l --updatable --updatable -o stored.pmtiles in.geojsonl");
    assert!(w.0.join("stored.pmtiles.manby").is_file());
    assert_eq!(w.tiles("plain.pmtiles"), w.tiles("stored.pmtiles"));
    w.write("--updatable", w.read("in.geojsonl"));
    w.ok("-q -z1 -l places -o literal.pmtiles -- --updatable");
    assert_eq!(w.tiles("literal.pmtiles"), w.tiles("reference.pmtiles"));
}

#[test]
fn force_publishes_only_after_success() {
    let w = Work::new();
    for ext in ["mbtiles", "pmtiles"] {
        let name = format!("old.{ext}");
        let cmd = format!("-q -f -z1 -o {name}");
        w.ok(&format!("{cmd} in.geojsonl"));
        let old = w.read(&name);
        w.run(&format!("{cmd} missing.geojson"), &[], false);
        assert_eq!(w.read(&name), old);
        let mut corrupt = gzip(&w.read("in.geojsonl"));
        corrupt.truncate(corrupt.len() - 5);
        w.run(&cmd, &corrupt, false);
        assert_eq!(w.read(&name), old);
        w.run(&cmd, point(7, 12, 34).as_bytes(), true);
        assert_ne!(w.read(&name), old);
        assert!(!w.tiles(&name).is_empty());
    }
    assert!(!fs::read_dir(&w.0).unwrap().any(|f| {
        f.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".manby-")
    }));
}

#[test]
fn streamed_members_and_profile() {
    let w = Work::new();
    let mut input = Vec::new();
    for i in 0..550 {
        let line = point(i, i as i32 % 171, 25).replace(&format!("\"id\":{i},"), "");
        input.extend_from_slice(line.trim().as_bytes());
        input.resize((i as usize + 1) * 20000 - 1, b' ');
        input.push(b'\n');
    }
    w.write("plain.json", &input);
    let mut gz = gzip(&input[..12345]);
    gz.extend(gzip(&input[12345..]));
    w.write("in.json.gz", &gz);
    let cmd = "-q -l places -z2 -r1 --memory-budget=64M --generate-ids --preserve-input-order";
    w.ok(&format!("{cmd} -o reference.pmtiles plain.json"));
    let out = w.run(&format!("{cmd} --profile -o pipe.pmtiles"), &gz, true);
    let json: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    let p = &json["profile"];
    assert_eq!(p["features"], 550);
    assert!(p["tiles"].as_u64().unwrap() > 0);
    for key in [
        "peak_rss_bytes",
        "major_faults",
        "tile_retries",
        "zoom_retries",
        "temp_write_bytes",
    ] {
        assert!(p.get(key).is_some());
    }
    let phases = p["phases"].as_array().unwrap();
    assert_eq!(phases.first().unwrap()["phase"], "ingest");
    assert_eq!(phases.last().unwrap()["phase"], "publish");
    assert_eq!(
        p["temp_write_bytes"],
        phases
            .iter()
            .map(|v| v["temp_write_bytes"].as_u64().unwrap())
            .sum::<u64>()
    );
    assert_eq!(w.tiles("reference.pmtiles"), w.tiles("pipe.pmtiles"));
    w.ok(&format!("{cmd} -P -o file.pmtiles in.json.gz"));
    w.run(&format!("{cmd} -P -o parallel.pmtiles"), &input, true);
    assert_eq!(w.tiles("file.pmtiles"), w.tiles("parallel.pmtiles"));
    // Tippecanoe 2.82, two readers. Each 20,000-byte record ends in a newline.
    // A new parallel read begins after row 501, just past 10 MB. Each reader's
    // starting ID depends on the byte offset, including in the second read.
    let mut tile = tippecanoe::mvt::MvtTile::default();
    assert!(tile.decode(&w.tiles("parallel.pmtiles")[&(0, 0, 0)], &mut false));
    let ids: Vec<_> = tile.layers[0].features.iter().map(|f| f.id).collect();
    let expected: Vec<_> = (1..=251)
        .chain(5_020_000..5_020_250)
        .chain(10_020_001..10_020_026)
        .chain(10_520_000..10_520_024)
        .collect();
    assert_eq!(ids, expected);
}

#[test]
fn update_moves_deletes_and_rolls_back() {
    let w = Work::new();
    let updated = point(1, 30, 30).replace("place 1", "updated");
    let edits = format!(
        "{}{}{{\"type\":\"Feature\",\"id\":3,\"geometry\":null}}\n",
        point(2, -30, 47),
        point(4, -120, 30)
    );
    w.write("edits.geojsonl", edits);
    w.write(
        "full.geojsonl",
        format!("{updated}{}{}", point(2, -30, 47), point(4, -120, 30)),
    );
    for ext in ["mbtiles", "pmtiles"] {
        let name = format!("world.{ext}");
        let fresh = format!("fresh.{ext}");
        let cmd = "-q -l places -z4";
        w.ok(&format!("{cmd} --updatable -o {name} in.geojsonl"));
        let before = w.read(&name);
        let bad = format!("{}{{\"type\":\"Feature\",\"id\":5}}\n", point(5, 10, 10));
        w.run(&format!("update {name} -"), bad.as_bytes(), false);
        assert_eq!(w.read(&name), before);
        let out = w.run(&format!("update {name} -"), updated.as_bytes(), true);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("Tile passes reused ")
                && !stderr.contains("reused 0,")
                && !stderr.contains("rebuilt 0"),
            "{stderr}"
        );
        w.ok(&format!("update {name} edits.geojsonl"));
        w.ok(&format!("{cmd} -o {fresh} full.geojsonl"));
        assert_eq!(w.tiles(&name), w.tiles(&fresh));
        w.write(&name, b"another archive");
        w.run(&format!("update {name} edits.geojsonl"), &[], false);
        assert_eq!(w.read(&name), b"another archive");
    }
}

#[test]
fn recovers_only_the_recorded_previous_archive() {
    let w = Work::new();
    for ext in ["pmtiles", "mbtiles"] {
        let name = format!("recover.{ext}");
        let store = w.0.join(format!("{name}.manby"));
        w.ok(&format!("-q --updatable -l in -z4 -o {name} in.geojsonl"));
        let old = w.read(&name);
        // Simulate a 0.2.18 store, before the pending table existed.
        let db = rusqlite::Connection::open(&store).unwrap();
        db.execute_batch("DROP TABLE pending; UPDATE meta SET version='manby-store-1/0.2.18'")
            .unwrap();
        let prior: Vec<u8> = db
            .query_row("SELECT digest FROM meta", [], |row| row.get(0))
            .unwrap();
        drop(db);
        w.run(
            &format!("update {name} -"),
            point(2, 4, 32).as_bytes(),
            true,
        );
        let expected = w.tiles(&name);
        let mark_pending = || {
            let db = rusqlite::Connection::open(&store).unwrap();
            db.execute("INSERT INTO pending VALUES (?)", [&prior])
                .unwrap();
        };
        // Crash after rename but before clearing the old checksum. Confirming
        // the current archive must retire the old checksum permanently.
        mark_pending();
        let current = w.read(&name);
        w.ok(&format!("update --recover {name}"));
        assert_eq!(w.read(&name), current);
        w.write(&name, &old);
        w.run(&format!("update --recover {name}"), &[], false);

        // Crash after SQLite committed, before the new archive was renamed.
        mark_pending();
        w.write(&name, b"unrelated archive");
        w.run(&format!("update --recover {name}"), &[], false);
        assert_eq!(w.read(&name), b"unrelated archive");
        w.write(&name, &old);
        w.ok(&format!("update --recover {name}"));
        assert_eq!(w.tiles(&name), expected);
        w.write(&name, &old);
        w.run(&format!("update --recover {name}"), &[], false);
        mark_pending();
        w.run(
            &format!("update {name} -"),
            point(3, 80, 45).as_bytes(),
            true,
        );
        let fresh = format!("full.{ext}");
        let all = point(1, 30, 30) + &point(2, 4, 32) + &point(3, 80, 45);
        w.run(&format!("-q -z4 -l in -o {fresh}"), all.as_bytes(), true);
        assert_eq!(w.tiles(&name), w.tiles(&fresh));

        // A missing archive is recoverable only when the first publication
        // was interrupted, recorded as a pending row with a NULL checksum.
        std::fs::remove_file(w.0.join(&name)).unwrap();
        w.run(&format!("update --recover {name}"), &[], false);
        rusqlite::Connection::open(&store)
            .unwrap()
            .execute("INSERT INTO pending VALUES (NULL)", [])
            .unwrap();
        w.ok(&format!("update --recover {name}"));
        assert_eq!(w.tiles(&name), w.tiles(&fresh));
    }
}

#[test]
fn reused_branches_match_fresh_tiles_and_zoom_metadata() {
    let w = Work::new();
    let mut rows: Vec<_> = (0..160u32)
        .map(|i| point(i, (i * 37 % 356) as i32 - 178, (i * 43 % 148) as i32 - 74))
        .collect();
    let flags = "-q -l places -z7 -r1 --memory-budget=64M";
    w.run(
        &format!("--updatable {flags} -o data.mbtiles -"),
        rows.concat().as_bytes(),
        true,
    );
    let metadata = |name: &str| {
        let db = rusqlite::Connection::open(w.0.join(name)).unwrap();
        db.prepare(
            "SELECT name,value FROM metadata WHERE name IN
            ('strategies','center','maxzoom','minzoom','bounds','json')",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .collect::<Result<BTreeMap<_, _>, _>>()
        .unwrap()
    };
    for edit in ["", "move", "delete", ""] {
        let change = match edit {
            "move" => {
                rows[0] = point(0, 179, 30);
                rows[0].clone()
            }
            "delete" => {
                rows.remove(0);
                "{\"type\":\"Feature\",\"id\":0,\"geometry\":null}\n".to_owned()
            }
            _ => String::new(),
        };
        let out = w.run(
            "update data.mbtiles -q --profile --threads=2 -",
            change.as_bytes(),
            true,
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
        let p = &report["profile"];
        assert!(p["branches_reused"].as_u64().unwrap() > 0, "{p}");
        if edit.is_empty() {
            assert_eq!(p["tile_passes_rebuilt"], 0);
        }
        w.run(
            &format!("{flags} -f -o full.mbtiles"),
            rows.concat().as_bytes(),
            true,
        );
        let expected = w.tiles("full.mbtiles");
        assert_eq!(p["tiles"], expected.len());
        assert_eq!(w.tiles("data.mbtiles"), expected);
        assert_eq!(metadata("data.mbtiles"), metadata("full.mbtiles"));
    }
}

#[test]
fn updated_zoom_thresholds_match_a_full_build() {
    let w = Work::new();
    let mut base = String::new();
    let mut more = String::new();
    for i in 0..160 {
        base += &point(i, -165 + (i % 53) as i32, 15 + (i % 41) as i32);
        more += &point(160 + i, 120 + (i % 21) as i32, 15 + (i % 13) as i32);
    }
    let flags = "-q -z4 -l places -O30 --drop-densest-as-needed";
    w.run(
        &format!("--updatable {flags} -o world.pmtiles -"),
        base.as_bytes(),
        true,
    );
    let out = w.run("update world.pmtiles -q --profile -", more.as_bytes(), true);
    let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(report["profile"]["zoom_retries"].as_u64().unwrap() > 0);
    let repeat = w.run("update world.pmtiles -q --profile -", b"", true);
    let report: serde_json::Value = serde_json::from_slice(&repeat.stderr).unwrap();
    let profile = &report["profile"];
    assert_eq!(profile["branches_reused"], 0);
    assert!(profile["tile_passes_reused"].as_u64().unwrap() > 0);
    assert_eq!(profile["tile_passes_rebuilt"], 0);
    w.run(
        &format!("{flags} -o fresh.pmtiles"),
        (base + &more).as_bytes(),
        true,
    );
    assert_eq!(w.tiles("world.pmtiles"), w.tiles("fresh.pmtiles"));
}

#[test]
fn shards_share_read_only_projected_features() {
    let w = Work::new();
    let input = String::from_utf8(w.read("in.geojsonl")).unwrap()
        + r#"{"type":"Feature","properties":{"k":true},"geometry":{"type":"Polygon","coordinates":[[[0,0],[10,0],[10,10],[0,10],[0,0]]]}}"#;
    w.write("in.geojsonl", input);
    w.ok("prepare -l places -z4 -o data.manby in.geojsonl");
    w.ok("-q -l places -z4 -o reference.pmtiles in.geojsonl");
    fs::remove_file(w.0.join("in.geojsonl")).unwrap();
    let before = w.read("data.manby");
    w.ok("build data.manby -q --shard 0/2 -o a.pmtiles");
    w.ok("build data.manby -q --shard 1/2 -o b.pmtiles");
    w.ok("merge -q -o merged.pmtiles a.pmtiles b.pmtiles");
    assert_eq!(before, w.read("data.manby"));
    assert_eq!(w.tiles("merged.pmtiles"), w.tiles("reference.pmtiles"));
}

#[cfg(feature = "mlt")]
#[test]
fn mlt_decode_and_overzoom() {
    let w = Work::new();
    for (output, path) in [
        ("-o a.pmtiles", "a.pmtiles"),
        ("-o b.mbtiles", "b.mbtiles"),
        ("-e dir", "dir"),
    ] {
        w.ok(&format!("-q -z0 --tile-format=mlt {output} in.geojsonl"));
        let report = manby::stats::report(w.0.join(path).to_str().unwrap(), true, 1).unwrap();
        assert_eq!(report.format, "MLT");
        assert_eq!(report.zooms[0].layers.values().next().unwrap().features, 3);
        for coords in ["", "0 0 0"] {
            let out = w.ok(&format!("decode {path} {coords}"));
            let s = String::from_utf8(out.stdout).unwrap();
            assert!(
                s.contains("place 1") && s.contains("place 2") && s.contains("place 3"),
                "{s}"
            );
        }
    }
    for path in ["child.mlt", "child.pbf"] {
        w.ok(&format!("overzoom -o {path} dir/0/0/0.mlt 0/0/0 1/1/0"));
        let decoded = w.ok(&format!("decode {path} 1 1 0"));
        let s = String::from_utf8(decoded.stdout).unwrap();
        assert!(s.contains("place 1") && !s.contains("place 2"), "{s}");
    }
}

#[test]
fn streamed_collection_splits_only_between_features() {
    let w = Work::new();
    let mut input =
        String::from(r#"{"type":"FeatureCollection","bbox":[-120,0,120,45],"features":["#);
    for i in 0..115 {
        if i != 0 {
            input.push_str(",\n");
        }
        let row = point(i, i as i32, 25).replace("place", r#"fake },{ ] \" , ["#);
        input.push_str(row.trim());
        input.push_str(&" ".repeat(85000));
    }
    input.push_str("],\"tail\":[{},{}]}");
    w.write("collection.json", &input);
    let flags = "-q -l places -z2 --memory-budget=64M --generate-ids";
    w.ok(&format!("{flags} -o reference.pmtiles collection.json"));
    let r = w.run(
        &format!("{flags} --profile -o incoming.pmtiles"),
        input.as_bytes(),
        true,
    );
    let profile: serde_json::Value = serde_json::from_slice(&r.stderr).unwrap();
    assert_eq!(profile["profile"]["features"], 115);
    assert_eq!(profile["profile"]["phases"][0]["temp_write_bytes"], 0);
    assert_eq!(w.tiles("reference.pmtiles"), w.tiles("incoming.pmtiles"));
}

#[test]
fn store_rejects_duplicate_ids_and_unsupported_recipes() {
    let w = Work::new();
    let source = point(5, 0, 0) + &point(5, 12, 12);
    w.run(
        "--updatable -q -z1 -o dup.pmtiles -",
        source.as_bytes(),
        false,
    );
    assert!(!w.0.join("dup.pmtiles").exists());
    assert!(!w.0.join("dup.pmtiles.manby").exists());
    w.ok("prepare -z1 -o store.manby in.geojsonl");
    let db = rusqlite::Connection::open(w.0.join("store.manby")).unwrap();
    db.execute(
        "UPDATE meta SET recipe=?",
        [r#"["--output=surprise.pmtiles"]"#],
    )
    .unwrap();
    drop(db);
    w.run("build store.manby -o regular.pmtiles", &[], false);
    assert!(!w.0.join("surprise.pmtiles").exists());
    assert!(!w.0.join("regular.pmtiles").exists());
}
