//! `--tile-grid`: tiles cut in a square over another CRS than Web Mercator.
//!
//! tippecanoe's world is a square of 2^32 units to a side, which every zoom
//! level halves. Nothing in the tiler knows that it is Web Mercator, so a
//! grid is only another way from the input's coordinates to that square, and
//! back to longitudes and latitudes for the metadata.

use std::fmt;
use std::str::FromStr;

use tippecanoe::geometry::{Draw, DrawVec, VT_LINETO, VT_MOVETO, VT_POINT, VT_POLYGON};

use super::{Transform, normalize};

/// The world's side in world coordinates.
const WORLD: f64 = 4294967296.0;

/// The farthest off the square that a position is kept, for the clipping to
/// have room to compute in.
const FAR: f64 = 256.0 * WORLD;

/// What a position that the grid's CRS has no place for becomes, which
/// [`keep_placed`] takes out.
const NOWHERE: (i64, i64) = (1 << 48, 1 << 48);

/// Whether a position has a place in the grid's CRS.
pub fn placed(d: &Draw) -> bool {
    (d.x, d.y) != NOWHERE
}

/// A grid of tiles over a CRS (`--tile-grid`): tile 0/0/0 is a square, and
/// each zoom level splits each tile into four. The text form is GDAL's
/// tiling scheme, `CRS,LEFT,TOP,SIZE`:
///
/// ```
/// let lv95: manby::TileGrid = "EPSG:2056,2419995.75,1350004.29,1024000".parse()?;
/// assert_eq!(lv95.size, 256.0 * 4000.0);
/// # Ok::<(), String>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct TileGrid {
    /// The CRS, as an EPSG or ESRI code such as `EPSG:2056`.
    pub crs: String,
    /// The easting of tile 0/0/0's left edge, in the CRS's units.
    pub left: f64,
    /// The northing of tile 0/0/0's top edge.
    pub top: f64,
    /// The side of tile 0/0/0.
    pub size: f64,
}

impl FromStr for TileGrid {
    type Err = String;

    fn from_str(s: &str) -> Result<TileGrid, String> {
        let parts: Vec<&str> = s.split(',').map(str::trim).collect();
        let [crs, left, top, size] = parts[..] else {
            return Err(format!(
                "must be CRS,LEFT,TOP,SIZE, such as EPSG:2056,2419995.75,1350004.29,1024000, not {}",
                s
            ));
        };
        let number = |what: &str, v: &str| -> Result<f64, String> {
            v.parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("has {} {}, which is not a number", what, v))
        };
        let grid = TileGrid {
            crs: normalize(crs)
                .ok_or_else(|| format!("has CRS {}, which is not a code such as EPSG:2056", crs))?,
            left: number("left edge", left)?,
            top: number("top edge", top)?,
            size: number("size", size)?,
        };
        grid.check()?;
        Ok(grid)
    }
}

impl fmt::Display for TileGrid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{},{},{}", self.crs, self.left, self.top, self.size)
    }
}

const LONLAT: &str = "EPSG:4326";

/// The metadata's keys for a grid, which are GDAL's.
const KEYS: [&str; 4] = [
    "crs",
    "tile_origin_upper_left_x",
    "tile_origin_upper_left_y",
    "tile_dimension_zoom_0",
];

impl TileGrid {
    /// What a grid needs that was not parsed.
    pub(crate) fn check(&self) -> Result<(), String> {
        if !(self.size > 0.0 && self.size.is_finite()) {
            return Err(format!("has size {}, which must be above 0", self.size));
        }
        Transform::new(LONLAT, &self.crs).map(|_| ())
    }

    /// The metadata's keys and values for the grid. They are strings, as
    /// tippecanoe's other metadata is.
    pub(crate) fn metadata(&self) -> Vec<(String, String)> {
        let values = [
            self.crs.clone(),
            self.left.to_string(),
            self.top.to_string(),
            self.size.to_string(),
        ];
        KEYS.iter()
            .zip(values)
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    }

    /// The grid that a tileset's metadata names, or None for Web Mercator.
    pub(crate) fn from_metadata(
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<TileGrid>, String> {
        let values: Vec<String> = KEYS.iter().filter_map(|k| get(k)).collect();
        if values.len() < KEYS.len() {
            return Ok(None);
        }
        let text = values.join(",");
        match text.parse::<TileGrid>() {
            Ok(g) if g.is_web_mercator() => Ok(None),
            Ok(g) => Ok(Some(g)),
            Err(e) => Err(format!("its tile grid {}", e)),
        }
    }

    /// Whether this is the grid that tiles have without `--tile-grid`.
    fn is_web_mercator(&self) -> bool {
        let half = std::f64::consts::PI * 6378137.0;
        self.crs == "EPSG:3857"
            && (self.left + half).abs() < 0.01
            && (self.top - half).abs() < 0.01
            && (self.size - 2.0 * half).abs() < 0.01
    }

    /// How long the world's side is on the ground, against Web Mercator's at
    /// the equator, for the distances that `-zg` reports.
    pub(crate) fn ground(&self) -> f64 {
        let unit = match Transform::new(&self.crs, LONLAT) {
            Ok(t) if t.from_degrees => 111319.49,
            Ok(t) => t.from.to_meter(),
            Err(_) => 1.0,
        };
        self.size * unit / 40075016.68
    }

    /// Longitudes and latitudes of world coordinates, for the metadata.
    fn lonlat(&self) -> impl Fn(f64, f64) -> Option<(f64, f64)> + '_ {
        let to = Transform::new(&self.crs, LONLAT).expect("a CRS checked when parsed");
        let from = Transform::new(LONLAT, &self.crs).expect("a CRS checked when parsed");
        move |x, y| {
            let p = (
                self.left + x / WORLD * self.size,
                self.top - y / WORLD * self.size,
            );
            let (lon, lat) = to.apply(p.0, p.1);
            let back = from.apply(lon, lat);
            // not a position that only looks like one, past the edge of
            // what the projection covers
            let off = (back.0 - p.0).hypot(back.1 - p.1);
            (off < self.size * 1e-3).then_some((lon, lat))
        }
    }

    /// The longitude and latitude of world coordinates, if they have one.
    pub(crate) fn position(&self, x: i64, y: i64) -> Option<(f64, f64)> {
        self.lonlat()(x as f64, y as f64)
    }

    /// The bounds of a box of world coordinates `[x0, y0, x1, y1]`, as the
    /// least and greatest longitudes and latitudes, and the same with the
    /// antimeridian in the middle where that makes them narrower. The box is
    /// curved in longitude and latitude, so positions along its edges and
    /// inside it are looked at, and whether a pole is inside.
    pub(crate) fn bounds(&self, b: [i64; 4]) -> ([f64; 4], [f64; 4]) {
        const EDGE: usize = 128;
        const INSIDE: usize = 16;
        const EMPTY: [f64; 4] = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        fn add(b: &mut [f64; 4], lon: f64, lat: f64) {
            b[0] = b[0].min(lon);
            b[1] = b[1].min(lat);
            b[2] = b[2].max(lon);
            b[3] = b[3].max(lat);
        }

        let b = b.map(|v| v as f64);
        let lonlat = self.lonlat();
        let at = |fx: f64, fy: f64| lonlat(b[0] + (b[2] - b[0]) * fx, b[1] + (b[3] - b[1]) * fy);
        let edges = (0..=EDGE).flat_map(|i| {
            let f = i as f64 / EDGE as f64;
            [(f, 0.0), (f, 1.0), (0.0, f), (1.0, f)]
        });
        let inside = (1..INSIDE).flat_map(|i| {
            (1..INSIDE).map(move |j| (i as f64 / INSIDE as f64, j as f64 / INSIDE as f64))
        });

        // with longitudes from -180 to 180, and from 0 to 360
        let (mut plain, mut shifted) = (EMPTY, EMPTY);
        for (fx, fy) in edges.chain(inside) {
            if let Some((lon, lat)) = at(fx, fy) {
                add(&mut plain, lon, lat);
                add(&mut shifted, if lon < 0.0 { lon + 360.0 } else { lon }, lat);
            }
        }
        if plain[0] > plain[2] {
            let world = [-180.0, -90.0, 180.0, 90.0];
            return (world, world);
        }

        let from = Transform::new(LONLAT, &self.crs).expect("a CRS checked when parsed");
        for pole in [-90.0, 90.0] {
            let (x, y) = from.apply(0.0, pole);
            let (x, y) = (
                (x - self.left) / self.size * WORLD,
                (self.top - y) / self.size * WORLD,
            );
            if x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3] && lonlat(x, y).is_some() {
                for lon in [-180.0, 180.0] {
                    add(&mut plain, lon, pole);
                }
                shifted = plain;
            }
        }

        let narrower = if shifted[2] - shifted[0] < plain[2] - plain[0] {
            shifted
        } else {
            plain
        };
        (plain, narrower)
    }
}

/// The way from a CRS to a grid's world coordinates.
#[derive(Debug)]
pub struct ToGrid {
    grid: TileGrid,
    /// To the grid's CRS and back, unless the coordinates are in it already.
    transform: Option<(Transform, Transform)>,
}

impl ToGrid {
    pub fn new(from: &str, grid: &TileGrid) -> Result<ToGrid, String> {
        let from = normalize(from)
            .ok_or_else(|| format!("{} is not a CRS code such as EPSG:25832", from))?;
        Ok(ToGrid {
            transform: if from == grid.crs {
                None
            } else {
                Some((
                    Transform::new(&from, &grid.crs)?,
                    Transform::new(&grid.crs, &from)?,
                ))
            },
            grid: grid.clone(),
        })
    }

    /// The grid's CRS.
    pub fn crs(&self) -> &str {
        &self.grid.crs
    }

    pub fn world(&self, x: f64, y: f64, zoom: i32) -> (i64, i64) {
        let (wx, wy) = self.world32(x, y).unwrap_or(NOWHERE);
        if zoom >= 32 {
            return (wx, wy);
        }
        let scale = (1u64 << (32 - zoom)) as f64;
        (
            (wx as f64 / scale).round() as i64,
            (wy as f64 / scale).round() as i64,
        )
    }

    /// The position at zoom 32, or None where the grid's CRS has none.
    fn world32(&self, x: f64, y: f64) -> Option<(i64, i64)> {
        let (e, n) = match &self.transform {
            Some((to, _)) => to.apply(x, y),
            None => (x, y),
        };
        let wx = (e - self.grid.left) / self.grid.size * WORLD;
        let wy = (self.grid.top - n) / self.grid.size * WORLD;
        // not NaN either
        if !(wx.abs() < FAR && wy.abs() < FAR) {
            return None;
        }
        if let Some((_, back)) = &self.transform
            && !same_place(back, back.apply(e, n), (x, y))
        {
            // Some projections fold the far side of the world back over
            // the country or beside it.
            return None;
        }
        Some((wx.round() as i64, wy.round() as i64))
    }

    /// A box of world coordinates `[x0, y0, x1, y1]` around the box
    /// `[minx, miny, maxx, maxy]`, whose edges can be curved in the grid, or
    /// None if a part of it has no place there.
    pub fn around(&self, s: [f64; 4]) -> Option<[i64; 4]> {
        const STEPS: usize = 64;
        let mut b = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for i in 0..=STEPS {
            let f = i as f64 / STEPS as f64;
            let x = s[0] + (s[2] - s[0]) * f;
            let y = s[1] + (s[3] - s[1]) * f;
            for (x, y) in [(x, s[1]), (x, s[3]), (s[0], y), (s[2], y)] {
                let (wx, wy) = self.world32(x, y)?;
                b[0] = b[0].min(wx);
                b[1] = b[1].min(wy);
                b[2] = b[2].max(wx);
                b[3] = b[3].max(wy);
            }
        }
        Some(b)
    }
}

/// Takes the positions out of a geometry of type `t` that have no place in
/// the grid's CRS, with what is left of a part once it is too short, and a
/// polygon without its outer ring. Returns whether there were any.
pub fn keep_placed(geom: &mut DrawVec, t: i32) -> bool {
    let vertex = |d: &Draw| d.op == VT_MOVETO || d.op == VT_LINETO;
    if geom.iter().all(|d| !vertex(d) || placed(d)) {
        return false;
    }
    if t == VT_POINT {
        geom.retain(|d| !vertex(d) || placed(d));
        return true;
    }
    let mut out = DrawVec::new();
    // whether the next ring is a polygon's outer one, and whether the outer
    // one is gone
    let (mut outer, mut gone) = (true, false);
    let mut i = 0;
    while i < geom.len() {
        if !vertex(&geom[i]) {
            out.push(geom[i]);
            (outer, gone) = (true, false);
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < geom.len() && geom[j].op == VT_LINETO {
            j += 1;
        }
        let mut part: Vec<Draw> = geom[i..j].iter().filter(|d| placed(d)).copied().collect();
        let cut = part.len() < j - i;
        i = j;
        if cut && t == VT_POLYGON {
            if let (Some(&a), Some(b)) = (part.first(), part.last())
                && (a.x, a.y) != (b.x, b.y)
            {
                part.push(a);
            }
        }
        let short = cut && part.len() < if t == VT_POLYGON { 4 } else { 2 };
        if t == VT_POLYGON {
            gone = if outer { short } else { gone };
            outer = false;
        }
        if short || gone {
            continue;
        }
        for (k, d) in part.iter().enumerate() {
            let op = if k == 0 { VT_MOVETO } else { VT_LINETO };
            out.push(Draw::new(op, d.x, d.y));
        }
    }
    *geom = out;
    true
}

/// Whether two positions in the CRS that `t` goes to are the same to about
/// a hundred meters.
fn same_place(t: &Transform, a: (f64, f64), b: (f64, f64)) -> bool {
    if !t.to_degrees {
        return (a.0 - b.0).hypot(a.1 - b.1) * t.to.to_meter() < 100.0;
    }
    // as points on a sphere, where longitudes meet at 180 and at the poles
    let on_sphere = |(lon, lat): (f64, f64)| {
        let (lon, lat) = (lon.to_radians(), lat.to_radians());
        [lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()]
    };
    let (a, b) = (on_sphere(a), on_sphere(b));
    let d: f64 = a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum();
    d < 2.5e-10
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grid that halves from 4000 m a pixel at zoom 0, with the origin of
    /// the Swiss standard eCH-0056.
    const LV95: &str = "EPSG:2056,2419995.75,1350004.29,1024000";
    const NZTM: &str = "EPSG:2193,-3260586.7284,10438190.1652,10018754.1714";
    const ARCTIC: &str = "EPSG:3413,-4194304,4194304,8388608";

    fn grid(s: &str) -> TileGrid {
        s.parse().unwrap()
    }

    #[test]
    fn parses() {
        let g = grid(" epsg:2056, 2419995.75 ,1350004.29,1024000");
        assert_eq!(g.to_string(), LV95);
        for (s, message) in [
            ("EPSG:2056", "must be CRS,LEFT,TOP,SIZE"),
            ("EPSG:2056,1,2,3,4", "must be CRS,LEFT,TOP,SIZE"),
            ("LV95,1,2,3", "not a code"),
            ("EPSG:999999,1,2,3", "EPSG:999999"),
            ("EPSG:2056,a,2,3", "left edge a"),
            ("EPSG:2056,1,2,0", "above 0"),
            ("EPSG:2056,1,2,inf", "not a number"),
        ] {
            let e = s.parse::<TileGrid>().unwrap_err();
            assert!(e.contains(message), "{}: {}", s, e);
        }
    }

    #[test]
    fn metadata_round_trip() {
        let g = grid(NZTM);
        let m: std::collections::HashMap<_, _> = g.metadata().into_iter().collect();
        assert_eq!(TileGrid::from_metadata(|k| m.get(k).cloned()), Ok(Some(g)));
        assert_eq!(TileGrid::from_metadata(|_| None), Ok(None));
        // GDAL's name for the usual grid
        let usual = ["EPSG:3857", "-20037508.343", "20037508.343", "40075016.686"];
        let get = |k: &str| Some(usual[KEYS.iter().position(|x| *x == k)?].to_string());
        assert_eq!(TileGrid::from_metadata(get), Ok(None));
        let wkt = |k: &str| Some(if k == "crs" { "PROJCS[\"X\"]" } else { "1" }.to_string());
        assert!(TileGrid::from_metadata(wkt).is_err());
    }

    #[test]
    fn own_crs_is_exact() {
        let g = grid(LV95);
        let to = ToGrid::new("EPSG:2056", &g).unwrap();
        assert_eq!(to.world(g.left, g.top, 32), (0, 0));
        assert_eq!(
            to.world(g.left + g.size / 2.0, g.top - g.size / 4.0, 32),
            (1 << 31, 1 << 30)
        );
        assert_eq!(to.world(g.left + g.size / 2.0, g.top, 1), (1, 0));
        // off the square, on both sides
        assert_eq!(
            to.world(g.left - g.size, g.top + g.size, 32),
            (-1 << 32, -1 << 32)
        );
        assert_eq!(to.world(f64::NAN, 0.0, 32), NOWHERE);
    }

    #[test]
    fn from_lonlat() {
        // the origin of the Swiss grid
        let g = grid(LV95);
        let to = ToGrid::new("EPSG:4326", &g).unwrap();
        let (x, y) = to.world(7.438632421, 46.951082772, 32);
        let meters = g.size / WORLD;
        assert!((g.left + x as f64 * meters - 2600000.0).abs() < 0.2);
        assert!((g.top - y as f64 * meters - 1200000.0).abs() < 0.2);
        // and in Web Mercator
        let to = ToGrid::new("EPSG:3857", &g).unwrap();
        let (mx, my) = to.world(828064.77, 5934093.19, 32);
        assert!((mx - x).abs() as f64 * meters < 1.0, "{} {}", mx, x);
        assert!((my - y).abs() as f64 * meters < 1.0, "{} {}", my, y);
    }

    #[test]
    fn the_rest_of_the_world_is_off_the_grid() {
        let inside = |s: &str, lon: f64, lat: f64| {
            let (x, y) = ToGrid::new("EPSG:4326", &grid(s))
                .unwrap()
                .world(lon, lat, 32);
            (0..1 << 32).contains(&x) && (0..1 << 32).contains(&y)
        };
        for lon in (-180..=180).step_by(2) {
            for lat in (-90..=90).step_by(2) {
                let (lon, lat) = (lon as f64, lat as f64);
                if !(4.0..=20.0).contains(&lon) || !(38.0..=50.0).contains(&lat) {
                    assert!(!inside(LV95, lon, lat), "{} {}", lon, lat);
                }
                if lat < 40.0 {
                    assert!(!inside(ARCTIC, lon, lat), "{} {}", lon, lat);
                }
            }
        }
        assert!(inside(LV95, 8.5, 47.4));
        assert!(inside(ARCTIC, 0.0, 90.0));
        assert!(inside(ARCTIC, 180.0, 70.0) && inside(ARCTIC, -180.0, 70.0));
        // New Zealand's grid goes over the antimeridian
        assert!(inside(NZTM, 174.8, -41.3) && inside(NZTM, -176.5, -44.0));
    }

    #[test]
    fn bounds() {
        // Switzerland's extent
        let g = grid(LV95);
        let to = ToGrid::new("EPSG:2056", &g).unwrap();
        let b = to
            .around([2485000.0, 1075000.0, 2834000.0, 1296000.0])
            .unwrap();
        let (plain, narrower) = g.bounds(b);
        assert_eq!(plain, narrower);
        for (v, want) in plain.iter().zip([5.89, 45.80, 10.57, 47.82]) {
            assert!((v - want).abs() < 0.03, "{:?}", plain);
        }

        // around the pole every longitude is inside
        let g = grid(ARCTIC);
        let (plain, narrower) = g.bounds([0, 0, u32::MAX as i64, u32::MAX as i64]);
        assert_eq!((plain[0], plain[2], plain[3]), (-180.0, 180.0, 90.0));
        assert!(plain[1] > 30.0 && plain[1] < 40.0, "{:?}", plain);
        assert_eq!(plain, narrower);

        // New Zealand with the Chatham Islands
        let g = grid(NZTM);
        let to = ToGrid::new("EPSG:4326", &g).unwrap();
        let (a, c) = (to.world(166.0, -47.5, 32), to.world(-176.0, -34.0, 32));
        let (plain, narrower) = g.bounds([a.0, c.1, c.0, a.1]);
        assert!(plain[0] < -179.0 && plain[2] > 179.0, "{:?}", plain);
        assert!(
            narrower[0] > 160.0 && narrower[2] > 183.0 && narrower[2] < 190.0,
            "{:?}",
            narrower
        );
    }

    #[test]
    fn around_curved_edges() {
        // A parallel is curved in the grid, so the box reaches farther north
        // or south than its corners.
        let g = grid(LV95);
        let to = ToGrid::new("EPSG:4326", &g).unwrap();
        let b = to.around([6.0, 46.0, 10.0, 47.5]).unwrap();
        let south = to.world(7.44, 46.0, 32).1;
        let corner = to.world(10.0, 46.0, 32).1;
        assert!(
            south > corner && b[3] >= south - 1000,
            "{} {} {:?}",
            south,
            corner,
            b
        );
        // the whole world has no box in the Swiss grid
        assert_eq!(to.around([-180.0, -90.0, 180.0, 90.0]), None);
    }

    #[test]
    fn takes_out_what_has_no_place() {
        use tippecanoe::geometry::{VT_CLOSEPATH, VT_LINE};
        const N: (i64, i64) = NOWHERE;
        let ring = |points: &[(i64, i64)]| -> Vec<Draw> {
            let op = |i| if i == 0 { VT_MOVETO } else { VT_LINETO };
            let points = points.iter().enumerate();
            points.map(|(i, p)| Draw::new(op(i), p.0, p.1)).collect()
        };
        let end = || vec![Draw::new(VT_CLOSEPATH, 0, 0)];
        let check = |t: i32, before: Vec<Vec<Draw>>, after: Vec<Vec<Draw>>, any: bool| {
            let mut geom: DrawVec = before.concat().into_iter().collect();
            assert_eq!(keep_placed(&mut geom, t), any);
            let whole = |d: &Draw| (d.op, d.x, d.y);
            assert_eq!(
                geom.iter().map(whole).collect::<Vec<_>>(),
                after.concat().iter().map(whole).collect::<Vec<_>>()
            );
        };

        let square = [(0, 0), (9, 0), (9, 9), (0, 9), (0, 0)];
        let whole = || vec![ring(&square), end()];
        check(VT_POLYGON, whole(), whole(), false);
        // the first corner, which closes the ring too
        check(
            VT_POLYGON,
            vec![ring(&[N, (9, 0), (9, 9), (0, 9), N]), end()],
            vec![ring(&[(9, 0), (9, 9), (0, 9), (9, 0)]), end()],
            true,
        );
        // a hole goes with its outer ring, but not the next polygon
        check(
            VT_POLYGON,
            [vec![ring(&[N, N, N, N]), ring(&square), end()], whole()].concat(),
            [vec![end()], whole()].concat(),
            true,
        );
        check(
            VT_LINE,
            vec![ring(&[N, (1, 1), N, (2, 2)]), ring(&[N, (3, 3)])],
            vec![ring(&[(1, 1), (2, 2)])],
            true,
        );
        check(
            VT_POINT,
            vec![ring(&[(1, 1)]), ring(&[N]), ring(&[(2, 2)])],
            vec![ring(&[(1, 1)]), ring(&[(2, 2)])],
            true,
        );
    }

    #[test]
    fn ground() {
        let meters = |s: &str| grid(s).ground() * 40075016.68;
        assert!((meters(LV95) - 1024000.0).abs() < 1.0);
        assert!((meters("EPSG:4326,-180,180,360") - 40075016.0).abs() < 1000.0);
        // New York's grid is in US feet
        assert!((meters("EPSG:2263,0,1000000,1000000") - 304800.6).abs() < 0.1);
    }
}
