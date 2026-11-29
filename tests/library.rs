//! manby as a library: the options as fields, as the crate's first page
//! shows them, from outside the crate.

use std::path::PathBuf;

use manby::options::Output;
use manby::{JoinOptions, Options};

#[test]
fn tiles_and_joins_from_fields() {
    let input = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/tippecanoe-rs/tests/ne_110m_populated_places/in.json");
    let dir = std::env::temp_dir().join(format!("manby-library-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();

    let mut options = Options::default();
    options.inputs = vec![input.to_string_lossy().into_owned()];
    options.output = Output::Pmtiles(path("places.pmtiles"));
    options.maxzoom = 4;
    options.quiet = true;
    let summary = manby::run(&options).unwrap();
    assert_eq!((summary.minzoom, summary.maxzoom), (0, 4));
    assert_eq!(summary.features, 243);
    assert!(summary.tiles > 0 && !summary.incomplete);

    // the same options as a command line make the same tiles
    let args = [
        "manby",
        "-q",
        "-z4",
        "-o",
        &path("places-args.pmtiles"),
        &options.inputs[0],
    ];
    let parsed = manby::options::parse_args(&args.map(String::from)).unwrap();
    assert_eq!(manby::run(&parsed).unwrap().tiles, summary.tiles);

    let mut join = JoinOptions::default();
    join.inputs = vec![path("places.pmtiles")];
    join.output = Output::Mbtiles(path("joined.mbtiles"));
    join.quiet = true;
    let joined = manby::join(&join).unwrap();
    assert_eq!(joined.tiles, summary.tiles);
    assert_eq!((joined.minzoom, joined.maxzoom), (0, 4));

    let report = manby::stats::report(&path("joined.mbtiles"), false, 0).unwrap();
    let tiles: u64 = report.zooms.iter().map(|z| z.tiles).sum();
    assert_eq!(tiles, summary.tiles);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fast_mode_converges_within_tile_size_limit() {
    use std::io::Write;

    let dir = std::env::temp_dir().join(format!("manby-fast-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();

    // 10,000 dense points with unique attributes so z0..z2 exceed -M 16000 and
    // trigger both the two-point marginal sample probe (>= 4096 features) and
    // surviving-feature threshold selection.
    let pts_path = dir.join("points.geojsonl");
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&pts_path).unwrap());
        for i in 0..10_000u32 {
            let lon = -10.0 + (i % 200) as f64 * 0.05;
            let lat = 35.0 + (i / 200) as f64 * 0.05;
            writeln!(
                f,
                r#"{{"type":"Feature","properties":{{"id":{i},"v":{:.3}}},"geometry":{{"type":"Point","coordinates":[{lon:.4},{lat:.4}]}}}}"#,
                (i as f64 * 0.37) % 100.0
            )
            .unwrap();
        }
    }

    let out = path("points-per-tile.pmtiles");
    let args = [
        "manby",
        "-q",
        "-f",
        "-z2",
        "-Z0",
        "-M16000",
        "--drop-densest-as-needed",
        "--as-needed-per-tile",
        "-o",
        &out,
        &pts_path.to_string_lossy(),
    ];
    let opts = manby::options::parse_args(&args.map(String::from)).unwrap();
    let summary = manby::run(&opts).unwrap();
    assert!(!summary.incomplete);
    assert!(summary.tiles > 0);

    let report = manby::stats::report(&out, false, 10).unwrap();
    for z in &report.zooms {
        assert!(
            z.max <= 16_000,
            "zoom {} tile {} bytes exceeded -M 16000",
            z.z,
            z.max
        );
    }

    // `--compression=zlib` must still size-check and store zlib streams under
    // `--as-needed-per-tile`.
    let out_zlib = path("points-per-tile-zlib.pmtiles");
    let zlib_args = [
        "manby",
        "-q",
        "-f",
        "-z2",
        "-Z0",
        "-M16000",
        "--drop-densest-as-needed",
        "--as-needed-per-tile",
        "--compression=zlib",
        "-o",
        &out_zlib,
        &pts_path.to_string_lossy(),
    ];
    let zlib_opts = manby::options::parse_args(&zlib_args.map(String::from)).unwrap();
    let zlib_summary = manby::run(&zlib_opts).unwrap();
    assert!(!zlib_summary.incomplete);
    assert!(zlib_summary.tiles > 0);
    let zlib_report = manby::stats::report(&out_zlib, false, 10).unwrap();
    for z in &zlib_report.zooms {
        assert!(
            z.max <= 16_000,
            "zlib zoom {} tile {} bytes exceeded -M 16000",
            z.z,
            z.max
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}
