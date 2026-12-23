//! `--tile-grid`: tiles cut on a grid in another CRS than Web Mercator.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use tippecanoe::mvt::{MVT_CLOSEPATH, MvtTile};

/// The Swiss grid's origin and coarsest resolution (eCH-0056), halving.
const LV95: &str = "EPSG:2056,2419995.75,1350004.29,1024000";
/// The United States in Albers.
const ALBERS: &str = "EPSG:5070,-3000000,4000000,6000000";

/// tippecanoe-rs's globals are process-wide, and a run sets them, so the
/// tests here take turns.
static GLOBALS: Mutex<()> = Mutex::new(());

struct Dir(PathBuf, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Dir {
    fn new(name: &str) -> Dir {
        let turn = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("manby-grid-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir, turn)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }

    /// Writes GeoJSON features, a line for each `(name, geometry)`.
    fn write(&self, name: &str, features: &[(&str, String)]) -> String {
        let text: String = features
            .iter()
            .map(|(n, g)| {
                format!(
                    "{{\"type\":\"Feature\",\"properties\":{{\"n\":\"{}\"}},\"geometry\":{}}}\n",
                    n, g
                )
            })
            .collect();
        let path = self.path(name);
        std::fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn point(x: f64, y: f64) -> String {
    format!("{{\"type\":\"Point\",\"coordinates\":[{},{}]}}", x, y)
}

fn geometry(kind: &str, coordinates: &str) -> String {
    format!("{{\"type\":\"{}\",\"coordinates\":{}}}", kind, coordinates)
}

fn run(args: &str, grid: &str, files: &[&str]) -> manby::Result<()> {
    let mut argv: Vec<String> = ["manby", "-q", "-f", "-l", "a"].map(String::from).to_vec();
    argv.extend(args.split_whitespace().map(String::from));
    if !grid.is_empty() {
        argv.push(format!("--tile-grid={}", grid));
    }
    argv.extend(files.iter().map(|f| f.to_string()));
    manby::run(&manby::options::parse_args(&argv)?).map(|_| ())
}

fn message(r: manby::Result<()>) -> String {
    r.unwrap_err().message
}

fn data(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/arrow")
        .join(path)
}

/// A tile's features: their name if they have one, and their vertices as
/// parts of the tile's side.
fn features(tileset: &str, z: u8, x: u32, y: u32) -> Vec<(String, Vec<(f64, f64)>)> {
    let t = manby::serve::tileset::Tileset::new(tileset, String::new()).unwrap();
    let Some(data) = t.opened().unwrap().tile(z, x, y).unwrap() else {
        return Vec::new();
    };
    let mut tile = MvtTile::default();
    assert!(tile.try_decode(&data, &mut false).unwrap());
    let mut out = Vec::new();
    for layer in &tile.layers {
        for f in &layer.features {
            let name = f.tags.chunks(2).find(|t| layer.keys[t[0] as usize] == "n");
            let name = name.map(|t| layer.values[t[1] as usize].get_string_value());
            let vertices = f.geometry.iter().filter(|g| g.op != MVT_CLOSEPATH);
            let side = layer.extent as f64;
            out.push((
                name.unwrap_or_default(),
                vertices
                    .map(|g| (g.x as f64 / side, g.y as f64 / side))
                    .collect(),
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn names(tileset: &str, z: u8, x: u32, y: u32) -> Vec<String> {
    let f = features(tileset, z, x, y);
    f.into_iter().map(|(name, _)| name).collect()
}

fn metadata(tileset: &str, key: &str) -> String {
    let db = rusqlite::Connection::open(tileset).unwrap();
    db.query_row("SELECT value FROM metadata WHERE name = ?", [key], |r| {
        r.get(0)
    })
    .unwrap()
}

#[test]
fn positions_and_metadata() {
    let d = Dir::new("positions");
    let own = d.write("own.geojsonl", &[("bern", point(2600000.0, 1200000.0))]);
    let lonlat = d.write("ll.geojsonl", &[("bern", point(7.438632421, 46.951082772))]);
    let out = d.path("a.mbtiles");
    for (args, file) in [("-s EPSG:2056", &own), ("", &lonlat)] {
        run(&format!("-z8 -r1 {} -o {}", args, out), LV95, &[file]).unwrap();
        // a tile of zoom 8 is 4 km wide
        let (x, y) = (
            (2600000.0 - 2419995.75) / 4000.0,
            (1350004.29 - 1200000.0) / 4000.0,
        );
        let f = features(&out, 8, x as u32, y as u32);
        let (px, py) = f[0].1[0];
        assert!((px - f64::fract(x)).abs() < 1.5 / 4096.0, "{} {}", px, x);
        assert!((py - f64::fract(y)).abs() < 1.5 / 4096.0, "{} {}", py, y);

        assert_eq!(metadata(&out, "crs"), "EPSG:2056");
        assert_eq!(metadata(&out, "tile_origin_upper_left_x"), "2419995.75");
        assert_eq!(metadata(&out, "tile_origin_upper_left_y"), "1350004.29");
        assert_eq!(metadata(&out, "tile_dimension_zoom_0"), "1024000");
        let bounds = metadata(&out, "bounds");
        let bounds: Vec<f64> = bounds.split(',').map(|v| v.parse().unwrap()).collect();
        for (v, want) in bounds
            .iter()
            .zip([7.438632, 46.951083, 7.438632, 46.951083])
        {
            assert!((v - want).abs() < 2e-6, "{:?}", bounds);
        }
    }
}

#[test]
fn ends_at_its_edges() {
    let d = Dir::new("edges");
    let (left, right) = (2419995.75, 2419995.75 + 1024000.0);
    let file = d.write(
        "in.geojsonl",
        &[
            ("in-left", point(left + 1000.0, 1200000.0)),
            ("in-right", point(right - 1000.0, 1200000.0)),
            ("out-left", point(left - 1000.0, 1200000.0)),
            ("out-right", point(right + 1000.0, 1200000.0)),
            ("out-top", point(2600000.0, 1351000.0)),
            (
                "across",
                geometry("LineString", "[[2400000,1200000],[2440000,1200000]]"),
            ),
        ],
    );
    let out = d.path("a.mbtiles");
    run(&format!("-z3 -r1 -s EPSG:2056 -o {}", out), LV95, &[&file]).unwrap();
    // without the copies that a world that goes around has at its edges
    for (z, x, want) in [
        (0, 0, vec!["across", "in-left", "in-right"]),
        (3, 0, vec!["across", "in-left"]),
        (3, 7, vec!["in-right"]),
    ] {
        assert_eq!(names(&out, z, x, u32::from(z == 3)), want, "{} {}", z, x);
    }
    let across = &features(&out, 0, 0, 0)[0].1;
    assert_eq!(across[0].0, 0.0, "{:?}", across);
}

#[test]
fn the_rest_of_the_world_is_left_out() {
    let d = Dir::new("world");
    let mut all: Vec<(&str, String)> = Vec::new();
    for lon in (-180..=180).step_by(10) {
        for lat in (-90..=90).step_by(10) {
            all.push(("away", point(lon as f64, lat as f64)));
        }
    }
    // a mask of the world with a hole around Switzerland, whose outer ring
    // the Swiss CRS has no place for
    all.push((
        "mask",
        geometry(
            "Polygon",
            "[[[-180,-90],[180,-90],[180,90],[-180,90],[-180,-90]],[[5,45],[5,48],[11,48],[11,45],[5,45]]]",
        ),
    ));
    all.push(("bern", point(7.4386, 46.951)));
    let file = d.write("in.geojsonl", &all);
    let out = d.path("a.mbtiles");
    run(&format!("-z1 -r1 -o {}", out), LV95, &[&file]).unwrap();
    // 10 east, 40 north is in Sardinia
    assert_eq!(names(&out, 0, 0, 0), ["away", "bern"]);
}

#[test]
fn own_crs_and_reprojected() {
    let d = Dir::new("albers");
    let case = "ne_110m_admin_1_states_provinces_lines";
    let tiles = |file: &str, args: &str| {
        let out = d.path("a.mbtiles");
        let file = data(file).to_string_lossy().into_owned();
        run(&format!("-z4 {} -o {}", args, out), ALBERS, &[&file]).unwrap();
        let mut all = Vec::new();
        for x in 0..16 {
            for y in 0..16 {
                all.push(features(&out, 4, x, y));
            }
        }
        all
    };
    // the file's own CRS, or -s, is the grid's, so nothing is reprojected
    let own = tiles(&format!("{}-5070.parquet", case), "");
    assert!(own.iter().filter(|t| !t.is_empty()).count() > 20);
    let geojson = tiles(&format!("{}-5070.geojson", case), "-s EPSG:5070");
    assert!(own == geojson);
    // the same places from longitude and latitude, but for the rounding
    let lonlat = tiles(&format!("{}.parquet", case), "");
    let full = |t: &[Vec<_>]| t.iter().map(|f| f.len()).collect::<Vec<_>>();
    assert_eq!(full(&own), full(&lonlat));

    // rows by --bbox, in and out of row groups' statistics
    let some = tiles(&format!("{}.parquet", case), "--bbox=-110,30,-90,45");
    let count = |t: &[Vec<_>]| t.iter().map(Vec::len).sum::<usize>();
    assert!(count(&some) > 0 && count(&some) < count(&lonlat));
}

#[test]
fn over_the_antimeridian() {
    let d = Dir::new("nz");
    let line = "[[174.8,-41.3],[179.9,-43.5],[-179.9,-43.6],[-176.5,-44]]";
    let file = d.write("in.geojsonl", &[("ferry", geometry("LineString", line))]);
    let out = d.path("a.mbtiles");
    let nztm = "EPSG:2193,-3260586.7284,10438190.1652,10018754.1714";
    run(&format!("-z0 -r1 -o {}", out), nztm, &[&file]).unwrap();
    // one line to the Chatham Islands
    let f = features(&out, 0, 0, 0);
    assert_eq!(f.len(), 1);
    assert!(f[0].1.windows(2).all(|w| w[0].0 < w[1].0), "{:?}", f);
    let bounds = metadata(&out, "antimeridian_adjusted_bounds");
    let bounds: Vec<f64> = bounds.split(',').map(|v| v.parse().unwrap()).collect();
    assert!((bounds[0] - 174.8).abs() < 0.1, "{:?}", bounds);
    assert!((bounds[2] - 183.5).abs() < 0.1, "{:?}", bounds);
}

#[test]
fn shards_and_joins() {
    let d = Dir::new("join");
    let places: Vec<(&str, String)> = (0..400)
        .map(|i| {
            let (x, y) = (i % 20, i / 20);
            (
                "p",
                point(
                    2500000.0 + x as f64 * 17000.0,
                    1080000.0 + y as f64 * 11000.0,
                ),
            )
        })
        .collect();
    let file = d.write("in.geojsonl", &places);
    let whole = d.path("whole.mbtiles");
    let make = |args: &str, out: &str, grid: &str| {
        run(
            &format!("-z6 -s EPSG:2056 {} -n a -o {}", args, out),
            grid,
            &[&file],
        )
        .unwrap()
    };
    make("", &whole, LV95);
    let parts: Vec<String> = (0..2).map(|i| d.path(&format!("{}.mbtiles", i))).collect();
    for (i, p) in parts.iter().enumerate() {
        make(&format!("--shard={}/2", i), p, LV95);
    }
    let argv = |program: &str, out: &str, files: &[&str]| -> Vec<String> {
        let argv = [program, "-q", "-f", "-o", out];
        argv.iter().chain(files).map(|a| a.to_string()).collect()
    };
    let merged = d.path("merged.mbtiles");
    let a = argv("manby merge", &merged, &[&parts[1], &parts[0]]);
    manby::merge(&manby::shard::parse_args(&a).unwrap()).unwrap();

    let join = |out: &str, files: &[&str]| {
        let a = argv("manby join", out, files);
        manby::join(&manby::join::args::parse_args(&a, String::new()).unwrap()).map(|_| ())
    };
    let joined = d.path("joined.mbtiles");
    join(&joined, &[&whole, &merged]).unwrap();
    for key in [
        "crs",
        "tile_origin_upper_left_x",
        "tile_dimension_zoom_0",
        "bounds",
    ] {
        assert_eq!(metadata(&merged, key), metadata(&whole, key), "{}", key);
        if key != "bounds" {
            assert_eq!(metadata(&joined, key), metadata(&whole, key), "{}", key);
        }
    }
    // of the tiles' positions, which are rounded
    let bounds = |t: &str| -> Vec<f64> {
        let b = metadata(t, "bounds");
        b.split(',').map(|v| v.parse().unwrap()).collect()
    };
    for (a, b) in bounds(&joined).iter().zip(bounds(&whole)) {
        assert!((a - b).abs() < 0.001, "{} {}", a, b);
    }
    for x in 0..4 {
        assert_eq!(names(&merged, 2, x, 0), names(&whole, 2, x, 0));
        assert_eq!(
            names(&joined, 2, x, 0).len(),
            2 * names(&whole, 2, x, 0).len()
        );
    }

    // tiles on different grids don't go together
    let other = d.path("other.mbtiles");
    make("", &other, "EPSG:2056,2420000,1350000,1024000");
    let e = message(join(&joined, &[&whole, &other]));
    assert!(
        e.contains("has tiles on the grid EPSG:2056,2420000,"),
        "{}",
        e
    );
    run(
        &format!("-z1 -o {}", other),
        "",
        &[&d.write("b", &[("b", point(7.0, 46.0))])],
    )
    .unwrap();
    let e = message(join(&joined, &[&whole, &other]));
    assert!(e.contains("other.mbtiles has Web Mercator tiles"), "{}", e);
}

#[test]
fn serves_what_maplibre_needs() {
    let d = Dir::new("serve");
    let file = d.write("in.geojsonl", &[("bern", point(7.4386, 46.951))]);
    let tilejson = |out: &str, grid: &str| {
        run(&format!("-z1 -o {}", out), grid, &[&file]).unwrap();
        let t = manby::serve::tileset::Tileset::new(out, "t".to_string()).unwrap();
        manby::serve::tilejson(&t, &t.opened().unwrap(), "http://localhost")
    };
    for name in ["a.pmtiles", "a.mbtiles"] {
        let json = tilejson(&d.path(name), LV95);
        let want = r#""manby_grid":{"crs":"EPSG:2056","definition":"+proj=somerc "#;
        assert!(json.contains(want), "{}", json);
        let want = r#""origin":[2419995.75,1350004.29],"extentAtZoom0":1024000}"#;
        assert!(json.contains(want), "{}", json);
    }
    let json = tilejson(&d.path("b.pmtiles"), "");
    assert!(!json.contains("manby_grid"), "{}", json);
}

#[test]
fn refuses_what_does_not_go_with_it() {
    let d = Dir::new("refuse");
    let file = d.write("in.geojsonl", &[("bern", point(7.4386, 46.951))]);
    let out = d.path("a.pmtiles");
    let e =
        |args: &str, grid: &str| message(run(&format!("-z1 -o {} {}", out, args), grid, &[&file]));
    assert!(e("--h3", LV95).contains("--tile-grid does not work with --h3"));
    assert!(e("-C cat", LV95).contains("--tile-grid does not work with -C or -c"));
    assert!(
        e("--detect-longitude-wraparound", LV95)
            .contains("--tile-grid does not work with --detect-longitude-wraparound")
    );
    let covers = "reaches beyond what EPSG:2056 covers";
    assert!(e("--bbox=-170,-80,170,80", LV95).contains(covers));
    assert!(e("--clip-bounding-box=-170,-80,170,80", LV95).contains(covers));
    assert!(e("", "EPSG:2056,0,0").contains("--tile-grid must be CRS,LEFT,TOP,SIZE"));
    assert!(e("", "EPSG:2056,0,0,-1").contains("--tile-grid has size -1"));

    // a box within the country is fine
    run(
        &format!("-z1 -o {} --clip-bounding-box=7,46,8,47", out),
        LV95,
        &[&file],
    )
    .unwrap();
    assert_eq!(names(&out, 0, 0, 0), ["bern"]);
}
