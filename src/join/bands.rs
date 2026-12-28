use std::cmp::Reverse;
use std::ops::Range;

use tippecanoe::pmtiles::{self, EntryV3};

use super::source::{Loc, TileRef};
use crate::sink::first_tile_id;

pub(super) fn end_id(e: &EntryV3) -> u64 {
    e.tile_id.saturating_add(e.run_length as u64)
}

struct Square {
    first_id: u64,
    entries: Range<usize>,
}

struct Band {
    side_log2: u32,
    squares: Vec<Square>,
}

pub(super) struct Bands {
    entries: Vec<EntryV3>,
    tile_data_offset: u64,
    max_tiles: u64,
    remaining: Vec<Band>,
}

fn overlapping(entries: &[EntryV3], within: Range<usize>, ids: Range<u64>) -> Range<usize> {
    let e = &entries[within.clone()];
    let from = e.partition_point(|e| end_id(e) <= ids.start);
    let to = from + e[from..].partition_point(|e| e.tile_id < ids.end);
    within.start + from..within.start + to
}

impl Bands {
    pub(super) fn new(
        entries: Vec<EntryV3>,
        tile_data_offset: u64,
        minzoom: i32,
        maxzoom: i32,
        max_tiles: u64,
    ) -> Bands {
        let mut remaining = Vec::new();
        for zoom in (minzoom.max(0)..=maxzoom.min(31)).rev() {
            let first_id = first_tile_id(zoom as u8);
            let side_log2 = zoom as u32;
            let ids = first_id..first_id + (1 << (2 * side_log2));
            let entries = overlapping(&entries, 0..entries.len(), ids);
            if !entries.is_empty() {
                remaining.push(Band {
                    side_log2,
                    squares: vec![Square { first_id, entries }],
                });
            }
        }
        Bands {
            entries,
            tile_data_offset,
            max_tiles,
            remaining,
        }
    }

    fn runs<'a>(&'a self, band: &'a Band) -> impl Iterator<Item = (&'a EntryV3, Range<u64>)> {
        band.squares.iter().flat_map(move |s| {
            let end = s.first_id + (1 << (2 * band.side_log2));
            self.entries[s.entries.clone()]
                .iter()
                .map(move |e| (e, e.tile_id.max(s.first_id)..end_id(e).min(end)))
        })
    }

    fn halves(&self, band: &Band) -> [Band; 2] {
        let side_log2 = band.side_log2 - 1;
        let mut halves = [(); 2].map(|()| Band {
            side_log2,
            squares: Vec::new(),
        });
        for s in &band.squares {
            for quarter in 0..4 {
                let first_id = s.first_id + (quarter << (2 * side_log2));
                let ids = first_id..first_id + (1 << (2 * side_log2));
                let entries = overlapping(&self.entries, s.entries.clone(), ids);
                if !entries.is_empty() {
                    let half = (pmtiles::tileid_to_zxy(first_id).x >> side_log2) & 1;
                    halves[half as usize]
                        .squares
                        .push(Square { first_id, entries });
                }
            }
        }
        halves
    }

    pub(super) fn next_band(&mut self) -> Option<Vec<TileRef>> {
        loop {
            let Some(band) = self.remaining.pop() else {
                self.entries = Vec::new();
                return None;
            };
            let mut count = 0;
            let too_many = self.runs(&band).any(|(_, ids)| {
                count += ids.end - ids.start;
                count > self.max_tiles
            });
            if too_many && band.side_log2 > 0 {
                let [left, right] = self.halves(&band);
                self.remaining.extend(
                    [right, left]
                        .into_iter()
                        .filter(|half| !half.squares.is_empty()),
                );
                continue;
            }
            let mut tiles = Vec::with_capacity(count as usize);
            for (entry, ids) in self.runs(&band) {
                tiles.extend(ids.map(|id| {
                    let t = pmtiles::tileid_to_zxy(id);
                    TileRef {
                        z: t.z as i64,
                        x: t.x as i64,
                        y: t.y as i64,
                        loc: Loc::Range {
                            offset: self.tile_data_offset + entry.offset,
                            len: entry.length,
                        },
                    }
                }));
            }
            tiles.sort_unstable_by_key(|t| (t.x, Reverse(t.y)));
            return Some(tiles);
        }
    }
}
