---
title: Fitting each tile on its own
description: --as-needed-per-tile thins only the tiles that are too big, not their whole zoom level.
---

When a tile is too big, the `-as-needed` options raise a threshold for it, such as how sparse a point must be to stay, until it fits. tippecanoe then makes the whole zoom level again with the highest threshold any of its tiles needed, so every tile at that zoom follows one rule. With `--as-needed-per-tile`, each tile keeps the threshold it needed, and no zoom level is made again.

```sh
manby -zg --coalesce-densest-as-needed --as-needed-per-tile -o tracts.pmtiles tracts.geojsonl
```

Because those tiles are already not tippecanoe's, `--as-needed-per-tile` also runs manby's faster fitting and polygon cleaning path: it checks tile size limits on libdeflate bytes (unless `--compression=zlib` is set, which always compresses and checks with zlib), probes oversized tiles from a sample before simplifying and encoding them in full, updates `-as-needed` thresholds from surviving features so dense tiles converge in fewer retries, and cleans coalesced polygons in one pass rather than two.

- **More detail where there is room.** Only the tiles that are too big are thinned. On the [census tracts](../../reference/benchmarks/) at `-zg`, z5 keeps 68,220 tract polygons rather than 17,094, and the archive is 26 MB rather than 21 MB.
- **Seams at tile edges.** Neighboring tiles can be thinned differently, so the density of points can change at a tile edge, and a line or polygon can be kept in one tile and dropped or merged in the next.
- **Higher peak memory.** Running more tiles concurrently across zooms uses more peak memory than default mode (exceeding tippecanoe on the roads and census tracts on macOS).
- **Not tippecanoe's tiles.** tippecanoe fits each tile on its own only with `--force-feature-limit`, which drops a fraction of the features. Only default-mode output is kept identical across releases; `--as-needed-per-tile` tiles can change as the fitting heuristics improve.
- **No repeated zooms in sharded builds.** Because no zoom level is made again with a zoom-wide threshold, [sharded builds](../shards/) with `--as-needed-per-tile` match a single-machine run at every zoom.

## Timings

Medians of three runs on an Apple M5 Max (18 cores), from the [benchmarks](../../reference/benchmarks/#per-tile-mode):

| Benchmark | Default (tippecanoe tiles) | `--as-needed-per-tile` |
| --- | --- | --- |
| 4 million points, `-zg --drop-densest-as-needed` | 3.10 s, 1,128 MB | 1.46 s, 1,115 MB |
| 17,522 roads to z14 | 0.71 s, 266 MB | 0.65 s, 436 MB |
| 85,186 census tracts to z12 | 2.98 s, 478 MB | 1.79 s, 625 MB |
| 85,186 census tracts, `-zg --coalesce-densest-as-needed` | 2.01 s, 519 MB | 0.75 s, 633 MB |

`--fast` from earlier 0.2 releases is accepted as a deprecated no-op.
