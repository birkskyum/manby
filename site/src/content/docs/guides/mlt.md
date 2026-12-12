---
title: MapLibre Tiles
description: Writing MapLibre Tiles (MLT) instead of Mapbox Vector Tiles, with the same features.
---

`--tile-format=mlt` writes [MapLibre Tiles](https://maplibre.org/maplibre-tile-spec/) instead of Mapbox Vector Tiles, with the same features, into PMTiles, MBTiles or a directory. The tiles are 2 to 45% smaller than MVT on the benchmarks, and MapLibre GL JS 5.12 and later reads them from a vector source with `encoding: "mlt"`.

```sh
manby -zg --drop-densest-as-needed --tile-format=mlt -o places.pmtiles places.geojson
```

`--mlt-profile` chooses the encodings, by what will read the tiles.

| Profile | For |
| --- | --- |
| `web` | Every MapLibre GL JS that reads MapLibre Tiles, 5.12 and later, with attribute values of the same JavaScript types as from Mapbox Vector Tiles. The default. |
| `native` | MapLibre Native, with every encoding and with polygon triangles where they save the map more time than their bytes cost. MapLibre GL JS reads these from 6.0, with 64-bit integers as `BigInt`. |
| `min-size` | The fewest bytes. Features can be sorted within a layer, so their drawing order can differ. |
| `fast` | The quickest to encode. |

manby from Homebrew, pip, uv or the [releases](https://github.com/birkskyum/manby/releases) writes MLT. The encoder, mlt-core, needs Rust 1.98, so built from source MLT output is a cargo feature.

```sh
cargo +1.98.1 install manby --features mlt
```

`make test-golden-mlt` checks the tiles against the MVT tiles of the same runs.

## Read and overzoom MLT tiles

`manby decode` recognizes the format of PMTiles, MBTiles and tile directories. For individual files, use `.mlt` or `.mlt.gz`. The output extension also selects the format in `manby overzoom`. Both commands read compressed and uncompressed tiles.

```sh
manby decode places.pmtiles 0 0 0
manby -z0 --tile-format=mlt -e tiles places.geojson
manby overzoom -o child.mlt tiles/0/0/0.mlt 0/0/0 1/1/0
manby decode child.mlt 1 1 0
```

Use `manby join` to combine or convert archives, `manby stats` for counts and sizes, and `manby serve` for a map preview.
