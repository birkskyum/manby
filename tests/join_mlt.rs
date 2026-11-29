//! Integration tests for `manby join` with MapLibre Tiles (MLT) inputs and
//! outputs (#121), plus clean output removal when a PMTiles join fails.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use manby::join::args as join_args;
use manby::mlt::TileFormat;
use manby::options::Output;
use tippecanoe::errors::{EXIT_ARGS, EXIT_MVT};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "manby-join-mlt-{}-{}-{}",
            name,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(feature = "mlt")]
fn run_manby(args: &[&str]) -> manby::Result<()> {
    let argv: Vec<String> = std::iter::once("manby")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let opts = manby::options::parse_args(&argv)?;
    manby::run(&opts)?;
    Ok(())
}

fn run_join(args: &[&str]) -> manby::Result<manby::join::JoinSummary> {
    let argv: Vec<String> = std::iter::once("manby join")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let cmdline = tippecanoe::text::format_commandline(&argv);
    let opts = join_args::parse_args(&argv, cmdline)?;
    manby::join(&opts)
}

fn write_minimal_pmtiles(path: &Path, tile_format: TileFormat, tile_bytes: &[u8]) {
    let settings = manby::sink::SinkSettings {
        force: true,
        tile_compression: false,
        tile_format,
        tmpdir: std::env::temp_dir(),
        program: "manby".to_string(),
        ..Default::default()
    };
    let sink = manby::sink::open(
        &Output::Pmtiles(path.to_string_lossy().into_owned()),
        &settings,
    )
    .unwrap();
    sink.write_tile(0, 0, 0, tile_bytes).unwrap();
    let meta = tippecanoe::mbtiles::Metadata {
        name: "test".to_string(),
        version: 2,
        type_: "overlay".to_string(),
        format: tile_format.metadata_format().to_string(),
        minzoom: 0,
        maxzoom: 0,
        ..Default::default()
    };
    sink.finish(&meta).unwrap();
}

#[test]
fn join_corrupt_mvt_tile_leaves_no_zero_byte_pmtiles() {
    let dir = TempDir::new("corrupt-mvt");
    let bad = dir.path().join("bad.pmtiles");
    let out = dir.path().join("out.pmtiles");
    // Invalid protobuf wire type 7 in tile 0/0/0.
    write_minimal_pmtiles(&bad, TileFormat::Mvt, &[0xFF, 0xFF, 0xFF, 0xFF]);

    let err = run_join(&["-q", "-o", out.to_str().unwrap(), bad.to_str().unwrap()]).unwrap_err();
    assert_eq!(err.exit_code, EXIT_MVT);
    assert!(
        err.message.contains("PBF decoding error in tile 0/0/0"),
        "unexpected error: {}",
        err.message
    );
    assert!(
        !out.exists(),
        "failed join must not leave a 0-byte PMTiles output file behind"
    );
}

#[test]
fn join_cli_tile_format_args_and_usage() {
    let err = join_args::parse_args(
        &[
            "manby join".into(),
            "--tile-format=bogus".into(),
            "-o".into(),
            "out.pmtiles".into(),
            "in.pmtiles".into(),
        ],
        String::new(),
    )
    .unwrap_err();
    assert_eq!(err.exit_code, EXIT_ARGS);
    assert!(err.message.contains("--tile-format must be mvt or mlt"));

    let err = join_args::parse_args(
        &[
            "manby join".into(),
            "--mlt-profile=bogus".into(),
            "-o".into(),
            "out.pmtiles".into(),
            "in.pmtiles".into(),
        ],
        String::new(),
    )
    .unwrap_err();
    assert_eq!(err.exit_code, EXIT_ARGS);
    assert!(
        err.message
            .contains("--mlt-profile must be web, native, min-size or fast")
    );

    // Usage under `manby join` includes --tile-format and --mlt-profile;
    // under `tile-join` it strips manby-specific options.
    let manby_usage = join_args::parse_args(&["manby join".into()], String::new())
        .unwrap_err()
        .message;
    assert!(manby_usage.contains("--tile-format"));
    assert!(manby_usage.contains("--mlt-profile"));

    let tj_usage = join_args::parse_args(&["tile-join".into()], String::new())
        .unwrap_err()
        .message;
    assert!(!tj_usage.contains("--tile-format"));
    assert!(!tj_usage.contains("--mlt-profile"));
}

#[cfg(not(feature = "mlt"))]
#[test]
fn join_without_mlt_feature_reports_clean_error_without_creating_output() {
    let dir = TempDir::new("no-mlt");
    let mlt_in = dir.path().join("in.pmtiles");
    let out = dir.path().join("out.pmtiles");
    write_minimal_pmtiles(&mlt_in, TileFormat::Mlt, &[0x01, 0x01]);

    let err = run_join(&["-q", "-o", out.to_str().unwrap(), mlt_in.to_str().unwrap()]).unwrap_err();
    assert_eq!(err.exit_code, EXIT_ARGS);
    assert!(err.message.contains("built without MLT support"));
    assert!(!out.exists());

    let err = join_args::parse_args(
        &[
            "manby join".into(),
            "--tile-format=mlt".into(),
            "-o".into(),
            out.to_str().unwrap().into(),
            mlt_in.to_str().unwrap().into(),
        ],
        String::new(),
    )
    .unwrap_err();
    assert_eq!(err.exit_code, EXIT_ARGS);
    assert!(err.message.contains("built without MLT support"));
}

#[cfg(feature = "mlt")]
mod with_mlt {
    use super::*;
    use std::collections::BTreeMap;

    use manby::join::JoinOptions;
    use manby::sink::pmtiles::TILETYPE_MLT;
    use mlt_core::{PropValue, TileLayer};
    use tippecanoe::mvt::MvtTile;
    use tippecanoe::pmtiles;

    const LAYER_A_GEOJSON: &str = r#"{
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "id": 101,
                "properties": { "key": "k1", "name": "alpha", "count": 42, "neg": -7, "ratio": 1.25, "ok": true },
                "geometry": { "type": "Point", "coordinates": [10.0, 50.0] }
            },
            {
                "type": "Feature",
                "id": 102,
                "properties": { "key": "k2", "name": "road", "count": 99, "neg": -1, "ratio": 2.5, "ok": false },
                "geometry": { "type": "LineString", "coordinates": [[9.5, 49.5], [10.5, 50.5], [11.0, 50.2]] }
            }
        ]
    }"#;

    const LAYER_B_GEOJSON: &str = r#"{
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "id": 201,
                "properties": { "key": "k1", "kind": "park", "area": 500 },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [
                        [[9.0, 49.0], [11.5, 49.0], [11.5, 51.0], [9.0, 51.0], [9.0, 49.0]],
                        [[9.8, 49.8], [9.8, 50.2], [10.2, 50.2], [10.2, 49.8], [9.8, 49.8]]
                    ]
                }
            },
            {
                "type": "Feature",
                "id": 202,
                "properties": { "key": "k3", "kind": "island", "area": 120 },
                "geometry": {
                    "type": "MultiPolygon",
                    "coordinates": [
                        [[[12.0, 51.0], [13.0, 51.0], [13.0, 52.0], [12.0, 52.0], [12.0, 51.0]]],
                        [[[13.5, 51.0], [14.5, 51.0], [14.5, 52.0], [13.5, 52.0], [13.5, 51.0]]]
                    ]
                }
            }
        ]
    }"#;

    fn read_pmtiles_header_and_format(path: &Path) -> (pmtiles::HeaderV3, String) {
        let bytes = fs::read(path).unwrap();
        let header = pmtiles::deserialize_header(&bytes[..127]);
        let db = tippecanoe::pmtiles_file::pmtilesmeta2tmp(path.to_str().unwrap(), &bytes);
        let format: String = db
            .query_row(
                "SELECT value FROM metadata WHERE name = 'format'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (header, format)
    }

    fn decode_pmtiles_mlt(path: &Path) -> BTreeMap<(u8, u32, u32), Vec<TileLayer>> {
        let bytes = fs::read(path).unwrap();
        let header = pmtiles::deserialize_header(&bytes[..127]);
        assert_eq!(header.tile_type, TILETYPE_MLT);
        let entries = tippecanoe::pmtiles_file::pmtiles_entries_tms(&bytes, 0, 32);
        let mut out = BTreeMap::new();
        for e in entries {
            let slice = &bytes[e.offset as usize..e.offset as usize + e.length as usize];
            let raw = if header.tile_compression == pmtiles::COMPRESSION_GZIP {
                let mut buf = Vec::new();
                assert_ne!(tippecanoe::mvt::decompress(slice, &mut buf), 0);
                buf
            } else {
                slice.to_vec()
            };
            let layers = manby::mlt::decode_tile(&raw).unwrap_or_else(|err| {
                panic!(
                    "{} tile {}/{}/{} failed MLT decode: {}",
                    path.display(),
                    e.z,
                    e.x,
                    e.y,
                    err
                )
            });
            out.insert((e.z, e.x, e.y), layers);
        }
        out
    }

    fn decode_pmtiles_mvt(path: &Path) -> BTreeMap<(u8, u32, u32), MvtTile> {
        let bytes = fs::read(path).unwrap();
        let header = pmtiles::deserialize_header(&bytes[..127]);
        assert_eq!(header.tile_type, pmtiles::TILETYPE_MVT);
        let entries = tippecanoe::pmtiles_file::pmtiles_entries_tms(&bytes, 0, 32);
        let mut out = BTreeMap::new();
        for e in entries {
            let slice = &bytes[e.offset as usize..e.offset as usize + e.length as usize];
            let mut tile = MvtTile::default();
            let mut was_compressed = false;
            assert!(tile.decode(slice, &mut was_compressed));
            out.insert((e.z, e.x, e.y), tile);
        }
        out
    }

    #[test]
    fn join_mlt_single_non_overlapping_and_disjoint_layers_pmtiles_mbtiles_dir() {
        let dir = TempDir::new("mlt-basic");
        let ga = dir.path().join("a.geojson");
        let gb = dir.path().join("b.geojson");
        fs::write(&ga, LAYER_A_GEOJSON).unwrap();
        fs::write(&gb, LAYER_B_GEOJSON).unwrap();

        // Non-overlapping zooms: z0..=2 (layer a) and z3..=4 (layer b).
        let a_low = dir.path().join("a_low.pmtiles");
        let b_high = dir.path().join("b_high.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z2",
            "-l",
            "roads",
            "-o",
            a_low.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z3",
            "-z4",
            "-l",
            "parks",
            "-o",
            b_high.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();

        // 1) Single MLT PMTiles input (reproducer case 1 from #121).
        let single_out = dir.path().join("single.pmtiles");
        let summary = run_join(&[
            "-q",
            "-f",
            "-o",
            single_out.to_str().unwrap(),
            a_low.to_str().unwrap(),
        ])
        .unwrap();
        assert!(summary.tiles > 0);
        let (hdr, fmt) = read_pmtiles_header_and_format(&single_out);
        assert_eq!(hdr.tile_type, TILETYPE_MLT);
        assert_eq!(fmt, "mlt");
        let single_tiles = decode_pmtiles_mlt(&single_out);
        let orig_tiles = decode_pmtiles_mlt(&a_low);
        assert_eq!(single_tiles.len(), orig_tiles.len());
        for (zxy, layers) in &single_tiles {
            assert_eq!(layers.len(), 1);
            assert_eq!(layers[0].name(), "roads");
            assert_eq!(
                layers[0].feature_count(),
                orig_tiles[zxy][0].feature_count()
            );
        }

        // 2) Non-overlapping zooms (reproducer case 2 from #121).
        let non_overlap_out = dir.path().join("non_overlap.pmtiles");
        let summary = run_join(&[
            "-q",
            "-f",
            "-o",
            non_overlap_out.to_str().unwrap(),
            a_low.to_str().unwrap(),
            b_high.to_str().unwrap(),
        ])
        .unwrap();
        assert_eq!(summary.minzoom, 0);
        assert_eq!(summary.maxzoom, 4);
        let (hdr, fmt) = read_pmtiles_header_and_format(&non_overlap_out);
        assert_eq!(hdr.tile_type, TILETYPE_MLT);
        assert_eq!(fmt, "mlt");
        let tiles = decode_pmtiles_mlt(&non_overlap_out);
        assert!(tiles.keys().any(|&(z, _, _)| z == 0));
        assert!(tiles.keys().any(|&(z, _, _)| z == 4));

        // 3) Overlapping zooms with distinct layers (MLT raw layer concatenation path).
        let a_ov = dir.path().join("a_ov.pmtiles");
        let b_ov = dir.path().join("b_ov.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z3",
            "-l",
            "roads",
            "-o",
            a_ov.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z3",
            "-l",
            "parks",
            "-o",
            b_ov.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();
        let disjoint_out = dir.path().join("disjoint.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "-o",
            disjoint_out.to_str().unwrap(),
            a_ov.to_str().unwrap(),
            b_ov.to_str().unwrap(),
        ])
        .unwrap();
        let disjoint_tiles = decode_pmtiles_mlt(&disjoint_out);
        let z0 = &disjoint_tiles[&(0, 0, 0)];
        let names: Vec<&str> = z0.iter().map(|l| l.name()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"roads"));
        assert!(names.contains(&"parks"));

        // Verify bounds, zooms, vector_layers and tilestats on the MLT
        // pass-through path match joining the equivalent MVT tilesets, and
        // that the joined MLT output is deterministic across thread counts.
        let a_mvt = dir.path().join("a_ov_mvt.pmtiles");
        let b_mvt = dir.path().join("b_ov_mvt.pmtiles");
        let mvt_disjoint_out = dir.path().join("disjoint_mvt.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "-Z0",
            "-z3",
            "-l",
            "roads",
            "-o",
            a_mvt.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "-Z0",
            "-z3",
            "-l",
            "parks",
            "-o",
            b_mvt.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();
        run_join(&[
            "-q",
            "-f",
            "-o",
            mvt_disjoint_out.to_str().unwrap(),
            a_mvt.to_str().unwrap(),
            b_mvt.to_str().unwrap(),
        ])
        .unwrap();
        let (mlt_hdr, _) = read_pmtiles_header_and_format(&disjoint_out);
        let (mvt_hdr, _) = read_pmtiles_header_and_format(&mvt_disjoint_out);
        assert_eq!(
            (
                mlt_hdr.min_zoom,
                mlt_hdr.max_zoom,
                mlt_hdr.min_lon_e7,
                mlt_hdr.min_lat_e7,
                mlt_hdr.max_lon_e7,
                mlt_hdr.max_lat_e7
            ),
            (
                mvt_hdr.min_zoom,
                mvt_hdr.max_zoom,
                mvt_hdr.min_lon_e7,
                mvt_hdr.min_lat_e7,
                mvt_hdr.max_lon_e7,
                mvt_hdr.max_lat_e7
            ),
            "MLT pass-through join bounds/zooms must match MVT join"
        );
        let read_json = |p: &Path| -> String {
            let b = fs::read(p).unwrap();
            let db = tippecanoe::pmtiles_file::pmtilesmeta2tmp(p.to_str().unwrap(), &b);
            db.query_row("SELECT value FROM metadata WHERE name = 'json'", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(
            read_json(&disjoint_out),
            read_json(&mvt_disjoint_out),
            "MLT pass-through join vector_layers/tilestats must match MVT join"
        );

        let det_out = dir.path().join("det.pmtiles");
        let run_det = |threads: usize| {
            let mut opts = JoinOptions::default();
            opts.inputs = vec![
                a_ov.to_string_lossy().into_owned(),
                b_ov.to_string_lossy().into_owned(),
            ];
            opts.output = Output::Pmtiles(det_out.to_string_lossy().into_owned());
            opts.force = true;
            opts.quiet = true;
            opts.threads = threads;
            manby::join(&opts).unwrap();
            fs::read(&det_out).unwrap()
        };
        assert_eq!(
            run_det(1),
            run_det(4),
            "MLT join must be deterministic across thread counts"
        );

        // 4) MLT MBTiles output and re-join from MBTiles -> Directory -> PMTiles.
        let mbt_out = dir.path().join("out.mbtiles");
        run_join(&[
            "-q",
            "-f",
            "-o",
            mbt_out.to_str().unwrap(),
            a_ov.to_str().unwrap(),
            b_ov.to_str().unwrap(),
        ])
        .unwrap();
        let db = rusqlite::Connection::open(&mbt_out).unwrap();
        let fmt: String = db
            .query_row(
                "SELECT value FROM metadata WHERE name = 'format'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fmt, "mlt");
        drop(db);

        let dir_out = dir.path().join("mlt_dir");
        run_join(&[
            "-q",
            "-f",
            "-pC",
            "-e",
            dir_out.to_str().unwrap(),
            mbt_out.to_str().unwrap(),
        ])
        .unwrap();
        assert!(dir_out.join("0/0/0.mlt").exists());
        let meta_json = fs::read_to_string(dir_out.join("metadata.json")).unwrap();
        assert!(meta_json.contains("\"format\": \"mlt\""));

        let roundtrip_pm = dir.path().join("roundtrip.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "-o",
            roundtrip_pm.to_str().unwrap(),
            dir_out.to_str().unwrap(),
        ])
        .unwrap();
        let rt_tiles = decode_pmtiles_mlt(&roundtrip_pm);
        assert_eq!(rt_tiles.len(), disjoint_tiles.len());
        assert_eq!(rt_tiles[&(0, 0, 0)].len(), 2);
    }

    #[test]
    fn join_mlt_shared_layer_merges_features() {
        let dir = TempDir::new("mlt-shared");
        let ga = dir.path().join("a.geojson");
        let gb = dir.path().join("b.geojson");
        fs::write(&ga, LAYER_A_GEOJSON).unwrap();
        fs::write(&gb, LAYER_B_GEOJSON).unwrap();

        let a = dir.path().join("a.pmtiles");
        let b = dir.path().join("b.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z3",
            "-l",
            "shared",
            "-o",
            a.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z3",
            "-l",
            "shared",
            "-o",
            b.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();

        let merged = dir.path().join("merged.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "-o",
            merged.to_str().unwrap(),
            a.to_str().unwrap(),
            b.to_str().unwrap(),
        ])
        .unwrap();

        let tiles = decode_pmtiles_mlt(&merged);
        let z0 = &tiles[&(0, 0, 0)];
        assert_eq!(z0.len(), 1);
        assert_eq!(z0[0].name(), "shared");
        assert_eq!(z0[0].feature_count(), 4);

        // Verify ids and properties survived decode -> merge -> MLT re-encode.
        let ids: Vec<Option<u64>> = z0[0].features().iter().map(|f| f.id()).collect();
        for expected in [101u64, 102, 201, 202] {
            assert!(
                ids.contains(&Some(expected)),
                "missing id {}: {:?}",
                expected,
                ids
            );
        }
        let neg_col = z0[0]
            .property_names()
            .iter()
            .position(|n| n == "neg")
            .expect("neg column present");
        let has_neg_7 = z0[0].features().iter().any(|f| {
            matches!(
                f.properties()[neg_col],
                PropValue::I8(Some(-7)) | PropValue::I32(Some(-7)) | PropValue::I64(Some(-7))
            )
        });
        assert!(has_neg_7, "signed negative property did not round-trip");
    }

    #[test]
    fn join_mlt_transform_options_csv_filter_rename_and_attrs() {
        let dir = TempDir::new("mlt-transforms");
        let ga = dir.path().join("a.geojson");
        let gb = dir.path().join("b.geojson");
        let csv = dir.path().join("extra.csv");
        fs::write(&ga, LAYER_A_GEOJSON).unwrap();
        fs::write(&gb, LAYER_B_GEOJSON).unwrap();
        fs::write(&csv, "key,label,score\nk1,matched_one,77.5\n").unwrap();

        let a = dir.path().join("a.pmtiles");
        let b = dir.path().join("b.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z2",
            "-l",
            "roads",
            "-o",
            a.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z2",
            "-l",
            "parks",
            "-o",
            b.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();

        // CSV join + -i (only matched) + rename + attribute exclude.
        let out = dir.path().join("transformed.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "-c",
            csv.to_str().unwrap(),
            "-i",
            "-R",
            "roads:streets",
            "-L",
            "parks",
            "-x",
            "neg",
            "-o",
            out.to_str().unwrap(),
            a.to_str().unwrap(),
            b.to_str().unwrap(),
        ])
        .unwrap();

        let tiles = decode_pmtiles_mlt(&out);
        let z0 = &tiles[&(0, 0, 0)];
        assert_eq!(z0.len(), 1);
        assert_eq!(z0[0].name(), "streets");
        assert_eq!(z0[0].feature_count(), 1);
        assert!(!z0[0].property_names().iter().any(|n| n == "neg"));
        let label_col = z0[0]
            .property_names()
            .iter()
            .position(|n| n == "label")
            .expect("CSV label column added");
        assert_eq!(
            z0[0].features()[0].properties()[label_col],
            PropValue::Str(Some("matched_one".into()))
        );

        // Feature filter (`-j`) on MLT input.
        let filtered = dir.path().join("filtered.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "-j",
            r#"{"roads": ["==", "name", "road"]}"#,
            "-o",
            filtered.to_str().unwrap(),
            a.to_str().unwrap(),
        ])
        .unwrap();
        let ftiles = decode_pmtiles_mlt(&filtered);
        let fz0 = &ftiles[&(0, 0, 0)];
        assert_eq!(fz0.len(), 1);
        assert_eq!(fz0[0].feature_count(), 1);
        assert_eq!(fz0[0].features()[0].id(), Some(102));
    }

    #[test]
    fn join_mlt_overzoom_pmtiles_and_directory() {
        let dir = TempDir::new("mlt-overzoom");
        let ga = dir.path().join("a.geojson");
        let gb = dir.path().join("b.geojson");
        fs::write(&ga, LAYER_A_GEOJSON).unwrap();
        fs::write(&gb, LAYER_B_GEOJSON).unwrap();

        let a_low = dir.path().join("a_low.pmtiles");
        let b_high = dir.path().join("b_high.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z2",
            "-l",
            "roads",
            "-o",
            a_low.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z4",
            "-l",
            "parks",
            "-o",
            b_high.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();

        let out = dir.path().join("overzoomed.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "--overzoom",
            "-o",
            out.to_str().unwrap(),
            a_low.to_str().unwrap(),
            b_high.to_str().unwrap(),
        ])
        .unwrap();
        let tiles = decode_pmtiles_mlt(&out);
        let z4_with_both = tiles
            .iter()
            .filter(|&(&(z, _, _), layers)| {
                z == 4
                    && layers.iter().any(|l| l.name() == "roads")
                    && layers.iter().any(|l| l.name() == "parks")
            })
            .count();
        assert!(
            z4_with_both > 0,
            "expected overzoomed z4 tiles with both MLT layers"
        );

        // Directory MLT source with --overzoom too.
        let a_dir = dir.path().join("a_dir");
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z2",
            "-l",
            "roads",
            "-e",
            a_dir.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        let dir_oz_out = dir.path().join("dir_overzoomed.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "--overzoom",
            "-o",
            dir_oz_out.to_str().unwrap(),
            a_dir.to_str().unwrap(),
            b_high.to_str().unwrap(),
        ])
        .unwrap();
        let dir_tiles = decode_pmtiles_mlt(&dir_oz_out);
        let dir_z4_both = dir_tiles
            .iter()
            .filter(|&(&(z, _, _), layers)| {
                z == 4
                    && layers.iter().any(|l| l.name() == "roads")
                    && layers.iter().any(|l| l.name() == "parks")
            })
            .count();
        assert!(
            dir_z4_both > 0,
            "expected overzoomed z4 tiles from MLT directory"
        );
    }

    #[test]
    fn join_mvt_mlt_conversions_mixed_inputs_and_profiles() {
        let dir = TempDir::new("mlt-convert");
        let ga = dir.path().join("a.geojson");
        let gb = dir.path().join("b.geojson");
        fs::write(&ga, LAYER_A_GEOJSON).unwrap();
        fs::write(&gb, LAYER_B_GEOJSON).unwrap();

        let a_mvt = dir.path().join("a.mvt.pmtiles");
        let b_mlt = dir.path().join("b.mlt.pmtiles");
        run_manby(&[
            "-q",
            "-f",
            "-Z0",
            "-z2",
            "-l",
            "roads",
            "-o",
            a_mvt.to_str().unwrap(),
            ga.to_str().unwrap(),
        ])
        .unwrap();
        run_manby(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "-Z0",
            "-z2",
            "-l",
            "parks",
            "-o",
            b_mlt.to_str().unwrap(),
            gb.to_str().unwrap(),
        ])
        .unwrap();

        // Mixed MVT + MLT without --tile-format must fail cleanly without creating output.
        let mixed_fail = dir.path().join("mixed_fail.pmtiles");
        let err = run_join(&[
            "-q",
            "-o",
            mixed_fail.to_str().unwrap(),
            a_mvt.to_str().unwrap(),
            b_mlt.to_str().unwrap(),
        ])
        .unwrap_err();
        assert_eq!(err.exit_code, EXIT_ARGS);
        assert!(err.message.contains("mix MVT and MLT"));
        assert!(!mixed_fail.exists());

        // Mixed MVT + MLT with --tile-format=mlt --mlt-profile=native.
        let mixed_mlt = dir.path().join("mixed_mlt.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "--tile-format=mlt",
            "--mlt-profile=native",
            "-o",
            mixed_mlt.to_str().unwrap(),
            a_mvt.to_str().unwrap(),
            b_mlt.to_str().unwrap(),
        ])
        .unwrap();
        let (hdr, fmt) = read_pmtiles_header_and_format(&mixed_mlt);
        assert_eq!(hdr.tile_type, TILETYPE_MLT);
        assert_eq!(fmt, "mlt");
        let tiles = decode_pmtiles_mlt(&mixed_mlt);
        assert_eq!(tiles[&(0, 0, 0)].len(), 2);

        // Mixed MVT + MLT with --tile-format=mvt.
        let mixed_mvt = dir.path().join("mixed_mvt.pmtiles");
        run_join(&[
            "-q",
            "-f",
            "--tile-format=mvt",
            "-o",
            mixed_mvt.to_str().unwrap(),
            a_mvt.to_str().unwrap(),
            b_mlt.to_str().unwrap(),
        ])
        .unwrap();
        let (hdr, fmt) = read_pmtiles_header_and_format(&mixed_mvt);
        assert_eq!(hdr.tile_type, pmtiles::TILETYPE_MVT);
        assert_eq!(fmt, "pbf");
        let mvt_tiles = decode_pmtiles_mvt(&mixed_mvt);
        let z0 = &mvt_tiles[&(0, 0, 0)];
        assert_eq!(z0.layers.len(), 2);
        // Verify polygon from MLT input survived conversion to MVT with both rings
        // (exterior + interior hole).
        let parks = z0.layers.iter().find(|l| l.name == "parks").unwrap();
        assert_eq!(parks.features.len(), 2);
        let park_with_hole = parks.features.iter().find(|f| f.id == 201).unwrap();
        let close_count = park_with_hole
            .geometry
            .iter()
            .filter(|g| g.op == tippecanoe::mvt::MVT_CLOSEPATH)
            .count();
        assert_eq!(
            close_count, 2,
            "polygon exterior + hole should both close in MVT"
        );

        // MVT -> MLT single-input conversion via library API as well.
        let mvt_to_mlt = dir.path().join("mvt_to_mlt.pmtiles");
        let mut opts = JoinOptions::default();
        opts.inputs = vec![a_mvt.to_string_lossy().into_owned()];
        opts.output = Output::Pmtiles(mvt_to_mlt.to_string_lossy().into_owned());
        opts.force = true;
        opts.quiet = true;
        opts.tile_format = Some(TileFormat::Mlt);
        opts.mlt_profile = Some(manby::mlt::MltProfile::Fast);
        manby::join(&opts).unwrap();
        let converted = decode_pmtiles_mlt(&mvt_to_mlt);
        assert_eq!(converted[&(0, 0, 0)].len(), 1);
        assert_eq!(converted[&(0, 0, 0)][0].name(), "roads");
    }

    #[test]
    fn join_corrupt_mlt_tile_leaves_no_zero_byte_pmtiles() {
        let dir = TempDir::new("corrupt-mlt");
        let bad = dir.path().join("bad_mlt.pmtiles");
        let out = dir.path().join("out.pmtiles");
        write_minimal_pmtiles(&bad, TileFormat::Mlt, &[0xFF, 0xFF, 0xFF, 0xFF]);

        let err =
            run_join(&["-q", "-o", out.to_str().unwrap(), bad.to_str().unwrap()]).unwrap_err();
        assert_eq!(err.exit_code, EXIT_MVT);
        assert!(
            err.message.contains("MLT decoding error in tile 0/0/0"),
            "unexpected error: {}",
            err.message
        );
        assert!(
            !out.exists(),
            "failed MLT join must not leave a 0-byte PMTiles output file behind"
        );
    }
}
