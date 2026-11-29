//! A whole run must make the same tileset with any number of threads.

use std::path::PathBuf;
use std::sync::Mutex;

/// tippecanoe-rs's globals are process-wide, and a run sets them, so the
/// tests here take turns.
static GLOBALS: Mutex<()> = Mutex::new(());

fn tests_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("crates/tippecanoe-rs/tests")
}

#[test]
fn same_tiles_with_any_thread_count() {
    let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    let tests = tests_dir();
    let inputs = [
        tests.join("ne_110m_populated_places/in.json"),
        tests.join("tl_2015_us_county/piscataquis.json"),
        tests.join("tl_2015_us_county/somerset.json"),
    ];
    let dir = std::env::temp_dir().join(format!("manby-determinism-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    for args in [
        "-zg --drop-densest-as-needed -P",
        "-z8 --coalesce-densest-as-needed -ai",
    ] {
        let mut first: Option<Vec<u8>> = None;
        for threads in [1, 3, 18] {
            let out = dir.join("out.pmtiles");
            let mut argv = vec![
                "tippecanoe".to_string(),
                "-q".to_string(),
                "-f".to_string(),
                "-o".to_string(),
                out.to_string_lossy().into_owned(),
            ];
            argv.extend(args.split_whitespace().map(|s| s.to_string()));
            argv.extend(inputs.iter().map(|p| p.to_string_lossy().into_owned()));
            let mut o = manby::options::parse_args(&argv).unwrap();
            o.tippecanoe_cpus = 4;
            // not on the command line, which the metadata records
            o.threads = threads;
            manby::run(&o).unwrap();
            let bytes = std::fs::read(&out).unwrap();
            match &first {
                None => first = Some(bytes),
                Some(f) => assert!(
                    *f == bytes,
                    "{}: {} threads made different tiles",
                    args,
                    threads
                ),
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A join must make the same tileset with any number of threads.
#[test]
fn join_same_tiles_with_any_thread_count() {
    let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    let tests = tests_dir();
    let dir = std::env::temp_dir().join(format!("manby-join-determinism-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();

    // two tilesets that overlap, one deeper than the other
    for (out, args, input) in [
        ("ocean.pmtiles", "-z2", "ne_110m_ocean/in.json"),
        (
            "countries.mbtiles",
            "-z4 -d8 -y name",
            "ne_110m_admin_0_countries/in.json.gz",
        ),
    ] {
        let mut argv = vec!["tippecanoe".to_string(), "-q".to_string(), "-f".to_string()];
        argv.extend(args.split_whitespace().map(|s| s.to_string()));
        argv.extend(["-o".to_string(), path(out)]);
        argv.push(tests.join(input).to_string_lossy().into_owned());
        manby::run(&manby::options::parse_args(&argv).unwrap()).unwrap();
    }

    for args in ["", "--overzoom", "-X -l countries --no-tile-compression"] {
        let mut first: Option<Vec<u8>> = None;
        for threads in [1, 3, 18] {
            let mut argv = vec!["tile-join".to_string(), "-q".to_string(), "-f".to_string()];
            argv.extend(args.split_whitespace().map(|s| s.to_string()));
            argv.extend([
                "-o".to_string(),
                path("joined.pmtiles"),
                path("ocean.pmtiles"),
                path("countries.mbtiles"),
            ]);
            let mut o = manby::join::args::parse_args(&argv, String::new()).unwrap();
            o.threads = threads;
            manby::join(&o).unwrap();
            let bytes = std::fs::read(path("joined.pmtiles")).unwrap();
            match &first {
                None => first = Some(bytes),
                Some(f) => assert!(
                    *f == bytes,
                    "tile-join {}: {} threads made a different tileset",
                    args,
                    threads
                ),
            }
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Regression test for issue #122: a sliver polygon whose scaled area is
/// strictly between 0 and 1 must get Hilbert index 0 (sorting first), matching
/// x86-64 tippecanoe under `--drop-densest-as-needed` and
/// `--coalesce-densest-as-needed`.
#[test]
fn sliver_polygon_order_matches_x86_tippecanoe() {
    let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("manby-sliver-order-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let geojson = dir.join("two.geojson");
    std::fs::write(
        &geojson,
        concat!(
            r#"{"type":"FeatureCollection","features":["#,
            "\n",
            r#"{"type":"Feature","properties":{"name":"sliver"},"geometry":{"type":"Polygon","coordinates":[[[9.139359,53.700239],[9.139354,53.700239],[9.139351,53.700240],[9.139353,53.700241],[9.139359,53.700239]]]}}"#,
            ",\n",
            r#"{"type":"Feature","properties":{"name":"small"},"geometry":{"type":"Polygon","coordinates":[[[9.139210,53.700335],[9.139230,53.700329],[9.139221,53.700318],[9.139189,53.700322],[9.139174,53.700329],[9.139182,53.700341],[9.139210,53.700335]]]}}"#,
            "\n]}\n",
        ),
    )
    .unwrap();

    for flag in ["--drop-densest-as-needed", "--coalesce-densest-as-needed"] {
        let out_dir = dir.join(flag.trim_start_matches('-'));
        let argv = vec![
            "manby".to_string(),
            "-q".to_string(),
            "-f".to_string(),
            "-e".to_string(),
            out_dir.to_string_lossy().into_owned(),
            "-l".to_string(),
            "s".to_string(),
            "-Z14".to_string(),
            "-z14".to_string(),
            "--no-tiny-polygon-reduction".to_string(),
            "--no-tile-compression".to_string(),
            "--calculate-feature-index".to_string(),
            flag.to_string(),
            geojson.to_string_lossy().into_owned(),
        ];
        let o = manby::options::parse_args(&argv).unwrap();
        manby::run(&o).unwrap();

        let pbf = std::fs::read(out_dir.join("14/8607/5283.pbf")).unwrap();
        let tile = manby::join::tile::Decoded::decode(&pbf).unwrap();
        assert_eq!(tile.layers.len(), 1);
        let layer = &tile.layers[0];
        let name_key = layer.keys.iter().position(|k| k == "name").unwrap() as u32;
        let ix_key = layer
            .keys
            .iter()
            .position(|k| k == "tippecanoe:index")
            .unwrap() as u32;

        let mut names = Vec::new();
        let mut indices = Vec::new();
        for f in &layer.features {
            let tags = &tile.tags[f.tags.start as usize..f.tags.end as usize];
            for pair in tags.as_chunks::<2>().0 {
                if pair[0] == name_key {
                    if let manby::join::tile::Val::Str(s) = &layer.values[pair[1] as usize] {
                        names.push(s.as_ref().to_string());
                    }
                } else if pair[0] == ix_key {
                    indices.push(layer.values[pair[1] as usize].number().unwrap());
                }
            }
        }
        assert_eq!(names, vec!["sliver", "small"], "wrong order for {}", flag);
        assert_eq!(indices[0], 0.0, "sliver index must be 0 for {}", flag);
    }

    let _ = std::fs::remove_dir_all(&dir);
}
