//! Copies of tippecanoe-rs's `clean_or_clip_poly` and `coalesce_polygon`, which
//! clean polygons with manby's own copy of wagyu (`crates/wagyu`), so that wagyu
//! can be made faster without changing tippecanoe-rs. The polygons are the same.

use std::cell::RefCell;
use std::io::Write;
use std::process::exit;

use tippecanoe::clip::{get_area, remove_noop};
use tippecanoe::errors::EXIT_IMPOSSIBLE;
use tippecanoe::geometry::{Draw, DrawVec, VT_LINETO, VT_MOVETO, VT_POLYGON};
use wagyu::{
    ClipType as WagyuClipType, FillType, LinearRing, MultiPolygon, Point, PolygonType, Wagyu,
};

#[derive(Default)]
struct CleanScratch {
    wagyu: Wagyu,
    ring: LinearRing,
    result: MultiPolygon,
}

thread_local! {
    static CLEAN_SCRATCH: RefCell<CleanScratch> = RefCell::new(CleanScratch::default());
}

fn decode_clipped(t: &MultiPolygon, out: &mut DrawVec, scale: f64) {
    out.clear();
    let total: usize = t.iter().flat_map(|p| p.iter()).map(|lr| lr.len()).sum();
    out.reserve(total);
    let inv_scale = 1.0 / scale;

    for polygon in t {
        for (j, lr) in polygon.iter().enumerate() {
            let start = out.len();

            for (k, p) in lr.iter().enumerate() {
                out.push(Draw::new(
                    if k == 0 { VT_MOVETO } else { VT_LINETO },
                    (p.x as f64 * inv_scale).round() as i64,
                    (p.y as f64 * inv_scale).round() as i64,
                ));
            }

            if out.len() > start && out[out.len() - 1] != out[start] {
                eprintln!("Had to close ring");
                let first = out[start];
                out.push(Draw::new(VT_LINETO, first.x, first.y));
            }

            let area = get_area(out, start, out.len());

            if (j == 0 && area < 0.0) || (j != 0 && area > 0.0) {
                eprintln!("Ring area has wrong sign: {:.6} for {}", area, j);
                exit(EXIT_IMPOSSIBLE);
            }
        }
    }
}

/// The ring wagyu would be given, scaled, if the geometry has just one, written
/// into `out` to avoid allocating a fresh vector per polygon.
fn single_ring_into(geom: &DrawVec, scale: f64, out: &mut LinearRing) -> bool {
    let mut found = None;
    let mut i = 0;
    while i < geom.len() {
        if geom[i].op == VT_MOVETO {
            let mut j = i + 1;
            while j < geom.len() && geom[j].op == VT_LINETO {
                j += 1;
            }
            if j >= i + 4 {
                if found.is_some() {
                    return false;
                }
                found = Some(i..j);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    let Some(range) = found else {
        return false;
    };
    out.clear();
    out.extend(
        geom[range]
            .iter()
            .map(|g| Point::new((g.x as f64 * scale) as i64, (g.y as f64 * scale) as i64)),
    );
    true
}

pub fn clean_or_clip_poly(
    geom: &mut DrawVec,
    z: i32,
    buffer: i32,
    clip: bool,
    try_scaling: bool,
) -> DrawVec {
    *geom = remove_noop(std::mem::take(geom), VT_POLYGON, 0);

    let mut scale = 16.0;
    if !try_scaling {
        scale = 1.0;
    }

    CLEAN_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let CleanScratch {
            wagyu,
            ring,
            result,
        } = &mut *scratch;
        result.clear();

        let mut again = true;
        while again {
            again = false;

            // A single ring that is already simple comes out of wagyu as it went
            // in, which wagyu::union_of_simple_ring tells without the sweep.
            if !clip
                && single_ring_into(geom, scale, ring)
                && let Some(r) = wagyu::union_of_simple_ring(ring)
            {
                *result = r;
                break;
            }

            wagyu.clear();

            let mut i = 0;
            while i < geom.len() {
                if geom[i].op == VT_MOVETO {
                    let mut j = i + 1;
                    while j < geom.len() {
                        if geom[j].op != VT_LINETO {
                            break;
                        }
                        j += 1;
                    }

                    if j >= i + 4 {
                        ring.clear();
                        ring.extend(geom[i..j].iter().map(|g| {
                            Point::new((g.x as f64 * scale) as i64, (g.y as f64 * scale) as i64)
                        }));

                        if ring.len() >= 3 {
                            wagyu.add_ring(ring, PolygonType::Subject);
                        }
                    }

                    i = j - 1;
                }
                i += 1;
            }

            if clip {
                let mut area: i64 = 0xFFFFFFFF;
                if z != 0 {
                    area = 1i64 << (32 - z);
                }
                let clip_buffer: i64 = buffer as i64 * area / 256;

                let lr: [Point; 5] = [
                    Point::new(
                        (scale * (-clip_buffer) as f64) as i64,
                        (scale * (-clip_buffer) as f64) as i64,
                    ),
                    Point::new(
                        (scale * (-clip_buffer) as f64) as i64,
                        (scale * (area + clip_buffer) as f64) as i64,
                    ),
                    Point::new(
                        (scale * (area + clip_buffer) as f64) as i64,
                        (scale * (area + clip_buffer) as f64) as i64,
                    ),
                    Point::new(
                        (scale * (area + clip_buffer) as f64) as i64,
                        (scale * (-clip_buffer) as f64) as i64,
                    ),
                    Point::new(
                        (scale * (-clip_buffer) as f64) as i64,
                        (scale * (-clip_buffer) as f64) as i64,
                    ),
                ];

                wagyu.add_ring(&lr, PolygonType::Clip);
            }

            result.clear();
            match wagyu.execute_into(
                WagyuClipType::Union,
                result,
                FillType::Positive,
                FillType::Positive,
            ) {
                Ok(_) => {}
                Err(e) => {
                    let mut f = String::new();
                    f.push_str(&format!("{}\n", e));
                    eprintln!("{}", e);
                    f.push('[');

                    let mut i = 0;
                    while i < geom.len() {
                        if geom[i].op == VT_MOVETO {
                            let mut j = i + 1;
                            while j < geom.len() {
                                if geom[j].op != VT_LINETO {
                                    break;
                                }
                                j += 1;
                            }

                            if j >= i + 4 {
                                if i != 0 {
                                    f.push(',');
                                }
                                f.push('[');

                                for (k, g) in geom[i..j].iter().enumerate() {
                                    if k != 0 {
                                        f.push(',');
                                    }
                                    f.push_str(&format!("[{},{}]", g.x, g.y));
                                }

                                f.push(']');
                            }

                            i = j - 1;
                        }
                        i += 1;
                    }

                    f.push(']');
                    f.push_str("\n\n\n\n\n");

                    if let Ok(mut file) = std::fs::File::create("/tmp/wagyu.log") {
                        let _ = file.write_all(f.as_bytes());
                    }
                    eprintln!("Internal error: Polygon cleaning failed. Log in /tmp/wagyu.log");
                    exit(EXIT_IMPOSSIBLE);
                }
            }

            if scale != 1.0 {
                let inv_scale = 1.0 / scale;
                'check: for outer in result.iter() {
                    for r in outer {
                        for p in r {
                            let sx = p.x as f64 * inv_scale;
                            let sy = p.y as f64 * inv_scale;
                            if sx != sx.round() || sy != sy.round() {
                                scale = 1.0;
                                again = true;
                                break 'check;
                            }
                        }
                    }
                }
            }
        }

        let mut ret = DrawVec::new();
        decode_clipped(result, &mut ret, scale);

        // Keep thread-local scratch bounded after occasional huge polygons.
        if geom.len() > 65_536 {
            *wagyu = Wagyu::new();
        }
        if ring.capacity() > 65_536 {
            *ring = LinearRing::new();
        }
        if result.capacity() > 1024 {
            *result = MultiPolygon::new();
        }
        result.clear();
        ret
    })
}

pub fn coalesce_polygon(geom: &mut DrawVec, scale_up: bool) {
    // wagyu should be able to straightforwardly handle
    // anything under a few hundred thousand vertices
    if geom.len() < 100000 {
        *geom = clean_or_clip_poly(geom, 0, 0, false, scale_up);
        return;
    }

    // These geometries were assembled in geometric order,
    // so sub-batches of them should hopefully union into
    // reasonable sets.
    //
    // Find the first outer ring after halfway point.

    let mut i = geom.len() / 2;
    while i < geom.len() {
        if geom[i].op == VT_MOVETO {
            let mut j = i + 1;
            while j < geom.len() {
                if geom[j].op != VT_LINETO {
                    break;
                }
                j += 1;
            }

            if get_area(geom, i, j) > 0.0 {
                // If we have an outer ring, split there
                // and coalesce the two halves

                // Copy second half to new vector
                let mut geom2: Vec<Draw> = geom[i..].to_vec();

                // Resize vector to include only first half
                geom.truncate(i);

                // Clean each half individually
                coalesce_polygon(geom, scale_up);
                coalesce_polygon(&mut geom2, scale_up);

                // Copy second half back with first
                geom.extend_from_slice(&geom2);
                geom2.clear();

                // Clean the combined geometry
                *geom = clean_or_clip_poly(geom, 0, 0, false, scale_up);
                return;
            }

            i = j - 1;
        }
        i += 1;
    }

    // Can't find a breakpoint; take what we can get.
    *geom = clean_or_clip_poly(geom, 0, 0, false, scale_up);
}
