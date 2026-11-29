//! A shortcut for the polygon tippecanoe cleans most often: a single ring
//! that is already simple. A union of such a ring, with positive fill, gives
//! back the same ring in the same direction, starting at its point with the
//! smallest y, or of two such points the one with the larger x. The sweep then
//! has nothing to change, and this skips it.
//!
//! The test is conservative. A ring takes the shortcut only when no two of
//! its edges cross or touch, no point repeats, no three consecutive points
//! are collinear (which the sweep would drop), and no edge comes within a
//! pixel of a point that is not its own (which snap rounding would add to
//! it). Anything else goes through the sweep. Debug builds run the sweep as
//! well and check that the two agree.

use std::cell::RefCell;

use crate::geometry::{MultiPolygon, Point};

/// Rings up to this length use the zero-allocation quadratic loop.
const QUAD_POINTS: usize = 64;
/// Rings up to this length use a flat horizontal-strip box-pair sweep to prove
/// simplicity without running the full Vatti sweep.
const MAX_POINTS: usize = 4096;
const MAX_STRIPS: usize = 64;

fn cross(o: Point, a: Point, b: Point) -> i128 {
    (a.x - o.x) as i128 * (b.y - o.y) as i128 - (a.y - o.y) as i128 * (b.x - o.x) as i128
}

fn sign(v: i128) -> i32 {
    (v > 0) as i32 - (v < 0) as i32
}

/// Whether `p`, collinear with `a` and `b`, lies between them.
fn within(a: Point, b: Point, p: Point) -> bool {
    p.x >= a.x.min(b.x) && p.x <= a.x.max(b.x) && p.y >= a.y.min(b.y) && p.y <= a.y.max(b.y)
}

/// Whether segments a-b and c-d have any point in common.
fn touch(a: Point, b: Point, c: Point, d: Point) -> bool {
    let d1 = sign(cross(c, d, a));
    let d2 = sign(cross(c, d, b));
    let d3 = sign(cross(a, b, c));
    let d4 = sign(cross(a, b, d));
    if d1 * d2 < 0 && d3 * d4 < 0 {
        return true;
    }
    (d1 == 0 && within(c, d, a))
        || (d2 == 0 && within(c, d, b))
        || (d3 == 0 && within(a, b, c))
        || (d4 == 0 && within(a, b, d))
}

/// Whether segment a-b comes within one unit of `p` in x and y, which takes
/// in the pixel around `p` that snap rounding would round the edge to.
fn near(a: Point, b: Point, p: Point) -> bool {
    let (x0, x1, y0, y1) = (p.x - 1, p.x + 1, p.y - 1, p.y + 1);
    let inside = |q: Point| q.x >= x0 && q.x <= x1 && q.y >= y0 && q.y <= y1;
    if inside(a) || inside(b) {
        return true;
    }
    let c = [
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x1, y1),
        Point::new(x0, y1),
    ];
    (0..4).any(|i| touch(a, b, c[i], c[(i + 1) % 4]))
}

/// Strips consecutive duplicate vertices and strictly-collinear forward
/// vertices (`cross(a, b, c) == 0 && dot(b - a, c - b) > 0`), matching
/// `build_edge_list` before snap rounding. Returns false on 180-degree spikes,
/// unclosed/degenerate rings, or rings exceeding `MAX_POINTS`.
fn clean_collinear_ring(ring: &[Point], out: &mut Vec<Point>) -> bool {
    if ring.len() < 4 || ring[0] != ring[ring.len() - 1] {
        return false;
    }
    out.clear();
    let raw = &ring[..ring.len() - 1];
    out.reserve(raw.len());
    for &pt in raw {
        if out.last() != Some(&pt) {
            out.push(pt);
        }
    }
    while out.len() > 1 && out.last() == out.first() {
        out.pop();
    }
    if out.len() < 3 {
        return false;
    }

    let mut write = 0usize;
    for i in 0..out.len() {
        let c = out[i];
        while write >= 2 {
            let a = out[write - 2];
            let b = out[write - 1];
            if cross(a, b, c) == 0 {
                let dot = (b.x - a.x) as i128 * (c.x - b.x) as i128
                    + (b.y - a.y) as i128 * (c.y - b.y) as i128;
                if dot <= 0 {
                    return false;
                }
                write -= 1;
            } else {
                break;
            }
        }
        out[write] = c;
        write += 1;
    }
    out.truncate(write);

    loop {
        let n = out.len();
        if n < 3 {
            return false;
        }
        if cross(out[n - 2], out[n - 1], out[0]) == 0 {
            let (a, b, c) = (out[n - 2], out[n - 1], out[0]);
            let dot = (b.x - a.x) as i128 * (c.x - b.x) as i128
                + (b.y - a.y) as i128 * (c.y - b.y) as i128;
            if dot <= 0 {
                return false;
            }
            out.pop();
            continue;
        }
        if cross(out[n - 1], out[0], out[1]) == 0 {
            let (a, b, c) = (out[n - 1], out[0], out[1]);
            let dot = (b.x - a.x) as i128 * (c.x - b.x) as i128
                + (b.y - a.y) as i128 * (c.y - b.y) as i128;
            if dot <= 0 {
                return false;
            }
            out.remove(0);
            continue;
        }
        break;
    }

    out.len() >= 3 && out.len() <= MAX_POINTS
}

fn ring_start_index(p: &[Point], min_y: i64, positive: bool) -> Option<usize> {
    let n = p.len();
    let mut lowest = (0..n).filter(|&k| p[k].y == min_y);
    let first = lowest.next()?;
    match (lowest.next(), lowest.next()) {
        (None, _) => Some(first),
        (Some(second), None) if positive => Some(if p[second].x > p[first].x {
            second
        } else {
            first
        }),
        _ => None,
    }
}

fn rotate_closed_ring(p: &[Point], start: usize) -> Vec<Point> {
    let mut out = Vec::with_capacity(p.len() + 1);
    out.extend_from_slice(&p[start..]);
    out.extend_from_slice(&p[..start]);
    out.push(p[start]);
    out
}

/// The union of a single closed ring with positive fill, as the sweep makes
/// it, if the ring is simple enough to tell without the sweep.
pub fn union_of_simple_ring(ring: &[Point]) -> Option<MultiPolygon> {
    if ring.len() < 4 || ring[0] != ring[ring.len() - 1] {
        return None;
    }
    let mut cleaned_buf = Vec::new();
    let p: &[Point] = if ring.len() <= MAX_POINTS + 1
        && (0..ring.len() - 1).all(|i| {
            let m = ring.len() - 1;
            let (a, b, c) = (ring[(i + m - 1) % m], ring[i], ring[(i + 1) % m]);
            a != b && cross(a, b, c) != 0
        }) {
        &ring[..ring.len() - 1]
    } else {
        if !clean_collinear_ring(ring, &mut cleaned_buf) {
            return None;
        }
        &cleaned_buf
    };
    let n = p.len();

    let mut min_y = i64::MAX;
    let mut max_y = i64::MIN;
    let mut area: i128 = 0;
    for i in 0..n {
        let b = p[i];
        let c = p[(i + 1) % n];
        min_y = min_y.min(b.y);
        max_y = max_y.max(b.y);
        area += b.x as i128 * c.y as i128 - c.x as i128 * b.y as i128;
    }
    if area <= 0 {
        return None;
    }

    if n <= QUAD_POINTS {
        if !check_simple_quad(p) {
            return None;
        }
    } else if !check_simple_strips(p, min_y, max_y) {
        return None;
    }

    let start = ring_start_index(p, min_y, true)?;
    let result = vec![vec![rotate_closed_ring(p, start)]];

    #[cfg(debug_assertions)]
    {
        let mut w = crate::Wagyu::new();
        w.add_ring(ring, crate::PolygonType::Subject);
        let swept = w.execute(
            crate::ClipType::Union,
            crate::FillType::Positive,
            crate::FillType::Positive,
        );
        debug_assert_eq!(
            swept.as_ref().ok(),
            Some(&result),
            "the shortcut for {ring:?}"
        );
    }

    Some(result)
}

fn check_simple_quad(p: &[Point]) -> bool {
    let n = p.len();
    let bbox = |i: usize| {
        let (a, b) = (p[i], p[(i + 1) % n]);
        (a.x.min(b.x), a.x.max(b.x), a.y.min(b.y), a.y.max(b.y))
    };
    for i in 0..n {
        let (a, b) = (p[i], p[(i + 1) % n]);
        let (x0, x1, y0, y1) = bbox(i);
        for j in i + 2..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let (u0, u1, v0, v1) = bbox(j);
            if u0 > x1 || u1 < x0 || v0 > y1 || v1 < y0 {
                continue;
            }
            if touch(a, b, p[j], p[(j + 1) % n]) {
                return false;
            }
        }
        for (k, &q) in p.iter().enumerate() {
            if k == i || k == (i + 1) % n {
                continue;
            }
            if q.x < x0 - 1 || q.x > x1 + 1 || q.y < y0 - 1 || q.y > y1 + 1 {
                continue;
            }
            if near(a, b, q) {
                return false;
            }
        }
    }
    true
}

#[derive(Copy, Clone)]
struct EdgeBox {
    x0: i64,
    x1: i64,
    y0: i64,
    y1: i64,
    s0: u8,
    s1: u8,
}

#[derive(Default)]
struct StripScratch {
    boxes: Vec<EdgeBox>,
    entries: Vec<u32>,
    prefix_max_x1: Vec<i64>,
}

thread_local! {
    // Reusable scratch buffers so the horizontal-strip simplicity test makes
    // zero heap allocations per ring after warmup.
    static STRIP_SCRATCH: RefCell<StripScratch> = RefCell::new(StripScratch::default());
}

fn check_simple_strips(p: &[Point], min_y: i64, max_y: i64) -> bool {
    let n = p.len();
    let num_strips = (n / 8).clamp(4, MAX_STRIPS);
    let span = (max_y as i128 - min_y as i128 + 1).max(1) as u128;
    let strip_of = |y: i64| -> usize {
        let clamped = y.clamp(min_y, max_y);
        let off = (clamped as i128 - min_y as i128) as u128;
        ((off * num_strips as u128) / span).min((num_strips - 1) as u128) as usize
    };

    STRIP_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let StripScratch {
            boxes,
            entries,
            prefix_max_x1,
        } = &mut *scratch;

        boxes.clear();
        let mut counts = [0u32; MAX_STRIPS];
        let mut total_entries = 0usize;

        for i in 0..n {
            let a = p[i];
            let b = p[(i + 1) % n];
            let x0 = a.x.min(b.x);
            let x1 = a.x.max(b.x);
            let y0 = a.y.min(b.y);
            let y1 = a.y.max(b.y);
            // Expand y by 1 so any vertex within snap-rounding distance 1 of
            // edge `i` shares a strip with edge `i`.
            let s0 = strip_of(y0.saturating_sub(1));
            let s1 = strip_of(y1.saturating_add(1));
            boxes.push(EdgeBox {
                x0,
                x1,
                y0,
                y1,
                s0: s0 as u8,
                s1: s1 as u8,
            });
            for count in &mut counts[s0..=s1] {
                *count += 1;
            }
            total_entries += s1 - s0 + 1;
        }

        // Fall back to the sweep on pathological comb polygons where most
        // edges span many strips.
        if total_entries > n * 12 {
            return false;
        }

        let mut offsets = [0usize; MAX_STRIPS + 1];
        for s in 0..num_strips {
            offsets[s + 1] = offsets[s] + counts[s] as usize;
        }
        let mut cursor = [0usize; MAX_STRIPS];
        cursor[..num_strips].copy_from_slice(&offsets[..num_strips]);

        entries.resize(total_entries, 0);
        for (i, eb) in boxes.iter().enumerate() {
            for c in &mut cursor[eb.s0 as usize..=eb.s1 as usize] {
                entries[*c] = i as u32;
                *c += 1;
            }
        }

        for s in 0..num_strips {
            let slice = &mut entries[offsets[s]..offsets[s + 1]];
            if slice.len() <= 1 {
                continue;
            }
            slice.sort_unstable_by_key(|&e| boxes[e as usize].x0);

            prefix_max_x1.clear();
            let mut mx = i64::MIN;
            for &e in slice.iter() {
                mx = mx.max(boxes[e as usize].x1);
                prefix_max_x1.push(mx);
            }

            for idx in 1..slice.len() {
                let ei = slice[idx] as usize;
                let bi = boxes[ei];
                let ei_next = (ei + 1) % n;
                let ai = p[ei];
                let bi_pt = p[ei_next];
                let x_limit = bi.x0.saturating_sub(1);
                let bi_x1_plus = bi.x1.saturating_add(1);
                let bi_y0_minus = bi.y0.saturating_sub(1);
                let bi_y1_plus = bi.y1.saturating_add(1);

                let mut k = idx;
                while k > 0 {
                    k -= 1;
                    if prefix_max_x1[k] < x_limit {
                        break;
                    }
                    let ej = slice[k] as usize;
                    let bj = boxes[ej];
                    if bj.x1 < x_limit || bj.y1 < bi_y0_minus || bj.y0 > bi_y1_plus {
                        continue;
                    }

                    let ej_next = (ej + 1) % n;
                    let adjacent = ei_next == ej || ej_next == ei;
                    if !adjacent
                        && bj.x1 >= bi.x0
                        && bj.y0 <= bi.y1
                        && bj.y1 >= bi.y0
                        && touch(ai, bi_pt, p[ej], p[ej_next])
                    {
                        return false;
                    }

                    // Every (edge e, non-endpoint vertex v) pair with
                    // `near(e, p[v])` is guaranteed to meet here via the pair
                    // of distinct edges `(e, v)` in the strip of `p[v].y`.
                    if ej != ei_next {
                        let q = p[ej];
                        if q.x >= x_limit
                            && q.x <= bi_x1_plus
                            && q.y >= bi_y0_minus
                            && q.y <= bi_y1_plus
                            && near(ai, bi_pt, q)
                        {
                            return false;
                        }
                    }
                    if ei != ej_next
                        && ai.x >= bj.x0.saturating_sub(1)
                        && ai.x <= bj.x1.saturating_add(1)
                        && ai.y >= bj.y0.saturating_sub(1)
                        && ai.y <= bj.y1.saturating_add(1)
                        && near(p[ej], p[ej_next], ai)
                    {
                        return false;
                    }
                }
            }
        }

        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn circle_ring(n: usize, r: f64) -> Vec<Point> {
        // Positive (CCW in standard y-up, positive signed area) closed ring.
        let mut pts = Vec::with_capacity(n + 1);
        for i in 0..n {
            let theta = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            let x = (r * theta.cos()).round() as i64;
            let y = (r * theta.sin()).round() as i64;
            pts.push(Point::new(x, y));
        }
        pts.push(pts[0]);
        pts
    }

    #[test]
    fn large_simple_ring_takes_strip_shortcut() {
        for &n in &[65, 200, 1000] {
            let ring = circle_ring(n, 5_000_000.0);
            // In debug builds `union_of_simple_ring` also asserts equality
            // with the full Wagyu sweep.
            let res = union_of_simple_ring(&ring);
            assert!(res.is_some(), "expected shortcut for n={n}");
        }
    }

    #[test]
    fn large_self_intersecting_and_pinched_rings_rejected() {
        // Self-intersecting ring with > 64 points (swap two vertices to cross).
        let mut crossed = circle_ring(120, 500_000.0);
        crossed.swap(10, 70);
        *crossed.last_mut().unwrap() = crossed[0];
        assert!(union_of_simple_ring(&crossed).is_none());

        // Pinched ring where a vertex lies within 1 unit of a non-adjacent edge.
        let mut pinched = circle_ring(120, 500_000.0);
        let mid_x = (pinched[0].x + pinched[1].x) / 2;
        let mid_y = (pinched[0].y + pinched[1].y) / 2;
        pinched[60] = Point::new(mid_x, mid_y);
        assert!(union_of_simple_ring(&pinched).is_none());
    }

    #[test]
    fn strip_check_matches_quadratic_check_on_random_rings() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_u64 = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };

        for case in 0..200 {
            let n = 10 + (next_u64() as usize % 90);
            let mut ring = Vec::with_capacity(n);
            for i in 0..n {
                let theta = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
                let jitter = if case % 3 == 0 {
                    // Mild perturbation (mostly simple, occasionally pinched)
                    1.0 + ((next_u64() % 200) as f64 - 100.0) / 1000.0
                } else {
                    // Wild perturbation (crossings and near-touches)
                    0.2 + ((next_u64() % 1800) as f64) / 1000.0
                };
                let r = if case % 4 == 0 { 20.0 } else { 500.0 } * jitter;
                ring.push(Point::new(
                    (r * theta.cos()).round() as i64,
                    (r * theta.sin()).round() as i64,
                ));
            }
            // Occasionally inject a near-touch or hairpin.
            if case % 5 == 0 && n >= 6 {
                let a = ring[0];
                let b = ring[1];
                let dx = (next_u64() % 3) as i64 - 1;
                let dy = (next_u64() % 3) as i64 - 1;
                ring[n / 2] = Point::new((a.x + b.x) / 2 + dx, (a.y + b.y) / 2 + dy);
            }
            let min_y = ring.iter().map(|q| q.y).min().unwrap();
            let max_y = ring.iter().map(|q| q.y).max().unwrap();

            let quad = check_simple_quad(&ring);
            let strips = check_simple_strips(&ring, min_y, max_y);
            // If strips says simple, quad must agree (no false positives).
            // And when `total_entries <= n * 12`, both should match exactly.
            assert_eq!(
                strips, quad,
                "mismatch on case {case} (n={n}): strips={strips}, quad={quad}"
            );
        }
    }

    #[test]
    fn collinear_vertices_take_shortcut_and_match_wagyu() {
        let sq_collinear = vec![
            Point::new(0, 0),
            Point::new(50, 0),
            Point::new(100, 0),
            Point::new(100, 30),
            Point::new(100, 100),
            Point::new(0, 100),
            Point::new(0, 40),
            Point::new(0, 0),
        ];
        assert!(union_of_simple_ring(&sq_collinear).is_some());

        // Seam-wrapping collinear point at index 0.
        let seam = vec![
            Point::new(50, 0),
            Point::new(100, 0),
            Point::new(100, 100),
            Point::new(0, 100),
            Point::new(0, 0),
            Point::new(50, 0),
        ];
        assert!(union_of_simple_ring(&seam).is_some());

        // 180-degree spike must fall back to full Wagyu.
        let spike = vec![
            Point::new(0, 0),
            Point::new(100, 0),
            Point::new(100, 100),
            Point::new(50, 100),
            Point::new(50, 150),
            Point::new(50, 100),
            Point::new(0, 100),
            Point::new(0, 0),
        ];
        assert!(union_of_simple_ring(&spike).is_none());
    }
}
