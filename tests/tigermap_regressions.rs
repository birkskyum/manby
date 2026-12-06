//! Regression tests for issue #120:
//! 1. Low-zoom tiles where simplification removes most features collected
//!    before `too_many_features` must converge instead of looping forever
//!    (felt/tippecanoe#378).
//! 2. Large GeoJSON `FeatureCollection` files without `-P` must parse in
//!    parallel waves (or stream in bounded chunks when multi-line/minified)
//!    with output byte-for-byte identical to single-chunk serial parsing.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

static GLOBALS: Mutex<()> = Mutex::new(());

fn run_to_pmtiles(
    input: &Path,
    output: &Path,
    extra_args: &[&str],
    chunk_bytes: usize,
    threads: usize,
) -> manby::Summary {
    let mut argv: Vec<String> = vec![
        "manby".to_string(),
        "-q".to_string(),
        "-f".to_string(),
        "-o".to_string(),
        output.to_string_lossy().into_owned(),
    ];
    argv.extend(extra_args.iter().map(|s| (*s).to_string()));
    argv.push(input.to_string_lossy().into_owned());
    let mut o = manby::options::parse_args(&argv).unwrap();
    o.chunk_bytes = chunk_bytes;
    o.threads = threads;
    o.tippecanoe_cpus = 4;
    manby::run(&o).unwrap()
}

/// Many tiny lines that pass initial tile collection (`too_many_features`)
/// but simplify away to nothing at zoom 0, mixed with a few longer lines that
/// survive. Before the fix, post-cleanup `adjusted_feature_count` fell below
/// `max_tile_features` while `too_many_features` remained true, stalling
/// threshold retries in an effective infinite loop.
#[test]
fn low_zoom_retry_converges_when_simplification_drops_collected_features() {
    let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("manby-issue120-retry-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("tiny-lines.geojson");
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&input).unwrap());
        writeln!(f, r#"{{"type":"FeatureCollection","features":["#).unwrap();
        let total = 12_000usize;
        for i in 0..total {
            let lon = -100.0 + (i % 150) as f64 * 0.12 + (i / 150) as f64 * 0.0005;
            let lat = 35.0 + (i / 150) as f64 * 0.12;
            // Every 100th feature is a long line that survives z0 simplification;
            // the other 99% are short enough to collapse at z0 detail 12.
            let dl = if i % 100 == 0 { 0.8 } else { 0.00004 };
            let comma = if i + 1 < total { "," } else { "" };
            writeln!(
                f,
                r#"{{"type":"Feature","properties":{{"street":"S{i}"}},"geometry":{{"type":"LineString","coordinates":[[{lon:.6},{lat:.6}],[{:.6},{:.6}]]}}}}{comma}"#,
                lon + dl,
                lat + dl
            )
            .unwrap();
        }
        writeln!(f, "]}}").unwrap();
    }

    for extra in [
        &[
            "-Z0",
            "-z2",
            "--maximum-tile-features=1000",
            "--drop-densest-as-needed",
            "--extend-zooms-if-still-dropping",
        ][..],
        &[
            "-Z0",
            "-z2",
            "--maximum-tile-features=1000",
            "--drop-densest-as-needed",
            "--extend-zooms-if-still-dropping",
            "--as-needed-per-tile",
        ][..],
    ] {
        let out = dir.join(if extra.contains(&"--as-needed-per-tile") {
            "per-tile.pmtiles"
        } else {
            "default.pmtiles"
        });
        let started = std::time::Instant::now();
        let summary = run_to_pmtiles(&input, &out, extra, 0, 4);
        assert!(
            started.elapsed().as_secs() < 30,
            "retry loop stalled ({:?}) for {:?}",
            started.elapsed(),
            extra
        );
        assert!(!summary.incomplete);
        assert_eq!(summary.features, 12_000);
        assert!(summary.tiles > 0);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn sample_features(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            let lon = -120.0 + (i % 60) as f64 * 0.5 + (i / 60) as f64 * 0.01;
            let lat = 30.0 + (i / 60) as f64 * 0.4;
            format!(
                r#"{{"type":"Feature","properties":{{"name":"Road {i}","n":{i}}},"geometry":{{"type":"LineString","coordinates":[[{lon:.5},{lat:.5}],[{:.5},{:.5}]]}}}}"#,
                lon + 0.02,
                lat + 0.01
            )
        })
        .collect()
}

/// Parallel `FeatureCollection` waves and streaming chunked serial fallback
/// must produce the exact same tileset bytes as single-chunk serial parsing
/// across all layout variants (trailing commas, leading commas, CRS header or
/// footer, multi-line pretty-printed, single-line minified, concatenated FCs,
/// and syntax errors).
#[test]
fn feature_collection_parallel_and_streaming_match_serial() {
    let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("manby-issue120-fc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let feats = sample_features(400);
    let mut cases: Vec<(&str, String)> = Vec::new();

    // 1. Standard osmium export / ogr2ogr FeatureCollection (one feature per line, trailing comma).
    {
        let mut s = String::from("{\"type\":\"FeatureCollection\",\"features\":[\n");
        for (i, f) in feats.iter().enumerate() {
            s.push_str(f);
            if i + 1 < feats.len() {
                s.push(',');
            }
            s.push('\n');
        }
        s.push_str("]}\n");
        cases.push(("osmium_style", s));
    }

    // 2. Leading commas and blank lines, with UTF-8 BOM and CRS before features.
    {
        let mut s = String::from(
            "\u{FEFF}{\"type\":\"FeatureCollection\",\"crs\":{\"type\":\"name\",\"properties\":{\"name\":\"urn:ogc:def:crs:OGC:1.3:CRS84\"}},\"features\":[\n",
        );
        for (i, f) in feats.iter().enumerate() {
            if i > 0 {
                if i % 17 == 0 {
                    s.push_str("\n,\n");
                } else {
                    s.push(',');
                }
            }
            s.push_str(f);
            s.push('\n');
        }
        s.push_str("]}\n");
        cases.push(("leading_commas_and_crs", s));
    }

    // 3. Trailing `"type"` and `"crs"` after `"features"`.
    {
        let mut s = String::from("{\"features\":[\n");
        for (i, f) in feats.iter().enumerate() {
            s.push_str(f);
            if i + 1 < feats.len() {
                s.push(',');
            }
            s.push('\n');
        }
        s.push_str("],\"type\":\"FeatureCollection\",\"bbox\":[-120,30,-90,40]}\n");
        cases.push(("trailing_type_and_bbox", s));
    }

    // 4. Multi-line pretty-printed features (triggers streaming serial fallback).
    {
        let mut s = String::from("{\n  \"type\": \"FeatureCollection\",\n  \"features\": [\n");
        for (i, f) in feats.iter().enumerate() {
            s.push_str("    ");
            s.push_str(&f.replace(",\"geometry\":", ",\n    \"geometry\":"));
            if i + 1 < feats.len() {
                s.push(',');
            }
            s.push('\n');
        }
        s.push_str("  ]\n}\n");
        cases.push(("pretty_multiline", s));
    }

    // 5. Single-line minified FeatureCollection (zero newlines, triggers streaming serial).
    {
        let mut s = String::from("{\"type\":\"FeatureCollection\",\"features\":[");
        for (i, f) in feats.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(f);
        }
        s.push_str("]}");
        cases.push(("minified_single_line", s));
    }

    // 6. Two concatenated FeatureCollections in one file (triggers rollback + streaming serial).
    {
        let half = feats.len() / 2;
        let mut s = String::new();
        for slice in [&feats[..half], &feats[half..]] {
            s.push_str("{\"type\":\"FeatureCollection\",\"features\":[\n");
            for (i, f) in slice.iter().enumerate() {
                s.push_str(f);
                if i + 1 < slice.len() {
                    s.push(',');
                }
                s.push('\n');
            }
            s.push_str("]}\n");
        }
        cases.push(("concatenated_fcs", s));
    }

    // 7. Malformed trailing comma `[...,]` (triggers rollback + exact serial error behavior).
    {
        let mut s = String::from("{\"type\":\"FeatureCollection\",\"features\":[\n");
        for f in &feats {
            s.push_str(f);
            s.push_str(",\n");
        }
        s.push_str("]}\n");
        cases.push(("malformed_trailing_comma", s));
    }

    let args = [
        "-zg",
        "-l",
        "roads",
        "--generate-ids",
        "--drop-densest-as-needed",
    ];

    for (name, content) in cases {
        let input = dir.join(format!("{name}.geojson"));
        std::fs::write(&input, content).unwrap();
        let out = dir.join(format!("{name}.pmtiles"));

        // Single-chunk serial baseline vs small-chunk multi-wave / streaming.
        // Write to the same output path so PMTiles metadata `name` and
        // `generator_options` match byte for byte.
        let s1 = run_to_pmtiles(&input, &out, &args, usize::MAX / 2, 1);
        let serial_bytes = std::fs::read(&out).unwrap();
        let s2 = run_to_pmtiles(&input, &out, &args, 2048, 4);
        let chunked_bytes = std::fs::read(&out).unwrap();
        assert_eq!(s1.features, s2.features, "{name}: feature count mismatch");
        assert_eq!(s1.tiles, s2.tiles, "{name}: tile count mismatch");
        assert_eq!(
            serial_bytes, chunked_bytes,
            "{name}: tileset bytes differ between serial and chunked/parallel"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression test for issue #134:
/// 1. `-zg` alone must not populate `FeatureStore::extents` (so `sort_features`
///    stays on its in-place path without a 2x copy), whereas `-zg -as` still
///    computes and stores extents.
/// 2. Mixed points + polygons tiled under `-zg --drop-densest-as-needed
///    --extend-zooms-if-still-dropping` with a tight memory budget (forcing
///    chunked child streaming, compressed spool spills, rate-dropped point
///    elision, and sub-region pager trims) must match the unconstrained
///    single-threaded output byte for byte.
#[test]
fn memory_and_spool_optimizations_preserve_exact_output() {
    let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("manby-issue134-mem-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("mixed-addresses.geojson");
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&input).unwrap());
        writeln!(f, r#"{{"type":"FeatureCollection","features":["#).unwrap();
        let total = 25_000usize;
        for i in 0..total {
            let lon = -122.0 + (i % 500) as f64 * 0.015 + (i / 500) as f64 * 0.0002;
            let lat = 37.0 + (i / 500) as f64 * 0.025;
            let comma = if i + 1 < total { "," } else { "" };
            if i % 5 == 0 {
                // Building polygon with unique address attributes
                writeln!(
                    f,
                    r#"{{"type":"Feature","properties":{{"addr:housenumber":"{i}","addr:street":"Oak St {}","@id":{i},"@timestamp":"2026-01-01T00:00:{:02}Z"}},"geometry":{{"type":"Polygon","coordinates":[[[{lon:.6},{lat:.6}],[{:.6},{lat:.6}],[{:.6},{:.6}],[{lon:.6},{:.6}],[{lon:.6},{lat:.6}]]]}}}}{comma}"#,
                    i % 73,
                    i % 60,
                    lon + 0.0004,
                    lon + 0.0004,
                    lat + 0.0003,
                    lat + 0.0003,
                )
                .unwrap();
            } else {
                // Address point
                writeln!(
                    f,
                    r#"{{"type":"Feature","properties":{{"addr:housenumber":"{i}","addr:street":"Main St {}","@id":{i}}},"geometry":{{"type":"Point","coordinates":[{lon:.6},{lat:.6}]}}}}{comma}"#,
                    i % 97,
                )
                .unwrap();
            }
        }
        writeln!(f, "]}}").unwrap();
    }

    // Verify `-zg` alone leaves `store.extents` empty while `-zg -as` populates it.
    let argv_zg: Vec<String> = [
        "manby",
        "-q",
        "-zg",
        "--drop-densest-as-needed",
        "-o",
        "unused.pmtiles",
    ]
    .into_iter()
    .map(String::from)
    .chain(std::iter::once(input.to_string_lossy().into_owned()))
    .collect();
    let mut o_zg = manby::options::parse_args(&argv_zg).unwrap();
    o_zg.resolve().unwrap();
    let store_zg = manby::ingest::read_inputs(&o_zg).unwrap();
    assert!(
        store_zg.extents.is_empty(),
        "-zg alone should not populate store.extents"
    );

    let mut argv_as = argv_zg.clone();
    argv_as.insert(3, "--drop-smallest-as-needed".to_string());
    let mut o_as = manby::options::parse_args(&argv_as).unwrap();
    o_as.resolve().unwrap();
    let store_as = manby::ingest::read_inputs(&o_as).unwrap();
    assert!(
        !store_as.extents.is_empty(),
        "-zg --drop-smallest-as-needed must populate store.extents"
    );
    drop(store_zg);
    drop(store_as);

    // Compare unconstrained single-threaded run against tight-budget multi-threaded run.
    let out = dir.join("mixed.pmtiles");
    let run_with_budget = |budget: &str, threads: usize| -> (manby::Summary, Vec<u8>) {
        let argv: Vec<String> = [
            "manby",
            "-q",
            "-f",
            "-zg",
            "--drop-densest-as-needed",
            "--extend-zooms-if-still-dropping",
            "--maximum-tile-features=1500",
            "--memory-budget",
            budget,
            "-l",
            "streetaddress",
            "-o",
        ]
        .into_iter()
        .map(String::from)
        .chain([
            out.to_string_lossy().into_owned(),
            input.to_string_lossy().into_owned(),
        ])
        .collect();
        let mut o = manby::options::parse_args(&argv).unwrap();
        o.threads = threads;
        o.tippecanoe_cpus = 4;
        // Keep metadata command line identical across runs.
        o.commandline = "test".to_string();
        let s = manby::run(&o).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        (s, bytes)
    };

    let (s_big, bytes_big) = run_with_budget("4G", 1);
    let (s_tight, bytes_tight) = run_with_budget("4M", 4);
    assert_eq!(s_big.features, 25_000);
    assert_eq!(s_big.features, s_tight.features);
    assert_eq!(s_big.tiles, s_tight.tiles);
    assert_eq!(s_big.maxzoom, s_tight.maxzoom);
    assert_eq!(
        bytes_big, bytes_tight,
        "tight-budget multi-threaded output differs from unconstrained baseline"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
