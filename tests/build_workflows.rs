//! Exercise the public command line, including rollback and tile payload parity.
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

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
                .query_map([], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)))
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
    for i in 0..280 {
        let line = point(i, i as i32 % 171, 25);
        input.extend_from_slice(line.trim().as_bytes());
        input.resize((i as usize + 1) * 20000 - 1, b' ');
        input.push(b'\n');
    }
    w.write("plain.json", &input);
    let mut gz = gzip(&input[..12345]);
    gz.extend(gzip(&input[12345..]));
    w.write("in.json.gz", &gz);
    let cmd = "-q -l places -z2 --memory-budget=64M --generate-ids";
    w.ok(&format!("{cmd} -o reference.pmtiles plain.json"));
    let out = w.run(&format!("{cmd} --profile -o pipe.pmtiles"), &gz, true);
    let json: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    let p = &json["profile"];
    assert_eq!(p["features"], 280);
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
