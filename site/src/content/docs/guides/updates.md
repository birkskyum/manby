---
title: Incremental builds
description: Update a PMTiles or MBTiles archive by feature ID, or share projected inputs across shards.
---

## Start a tileset that can receive changes

Use one GeoJSON Feature per line. Each feature needs a unique unsigned integer `id` at the top level. Use the same ID for that feature in every update.

```sh
manby --updatable -l places -z12 --drop-densest-as-needed -o world.pmtiles places.geojsonl
manby update world.pmtiles changes.geojsonl
```

The first build writes `world.pmtiles` and a SQLite file called `world.pmtiles.manby`. Keep them together. The second command reads only the changes from GeoJSON. Both commands accept `-` for standard input. MBTiles works the same way.

A change with geometry replaces the entire feature, including its properties. A new ID appends a feature. Set `geometry` explicitly to `null` to delete a feature. For example, these two lines replace or add feature 41 and remove feature 52.

```json
{"type":"Feature","id":41,"properties":{"name":"Depot"},"geometry":{"type":"Point","coordinates":[12.4,55.7]}}
{"type":"Feature","id":52,"properties":{},"geometry":null}
```

Changes apply in input order. Replacements retain their original position. A missing ID or geometry, a deletion of an unknown ID, or a batch that would leave no features fails the update. Manby rolls back the batch on input errors.

## What gets reused

The store holds projected geometries and typed properties, including features hidden at every zoom. An update recomputes the global ordering and zoom plan, traverses the tiles, and compares each tile's clipped candidates, properties and dropping thresholds to the previous build. A matching pass reuses the encoded tile and its statistics. A feature move can change both its former and new tiles. A stricter threshold can also change distant tiles at that zoom.

For a small cache, Manby reads previous passes in one batch so workers can look them up in memory. It budgets at most one eighth of `--memory-budget`, capped at 512 MiB, for this step. Larger caches use indexed SQLite lookups.

The writer assembles a new archive, so the work still includes reading the store, traversing the pyramid and writing the output. When the tiles are inexpensive to encode, a full build can be faster. Allow space for the store, cached tile passes, SQLite journal and a second archive. Use `-q --profile` to see `tile_passes_reused` and `tile_passes_rebuilt` in the JSON report.

## Reuse input across machines

For a read-only store, IDs are optional. Prepare it once, then give each machine a copy made with the same Manby version.

```sh
manby prepare -l roads -z12 -o roads.manby roads.geojsonl
manby build roads.manby --shard 0/2 -o a.pmtiles
manby build roads.manby --shard 1/2 -o b.pmtiles
manby merge -o roads.pmtiles a.pmtiles b.pmtiles
```

Each shard reads the projected features and does its own ordering and zoom planning. See [sharded builds](../shards/) for how to choose a pivot zoom and handle zoom-wide dropping. Omit `--shard` for a full build.

## Scope and recovery

- When the first argument is `prepare`, `build` or `update` and a file with that name exists in the working directory, Manby treats it as an input file. This keeps existing Tippecanoe commands working. Run the corresponding store command from a directory without that file.
- This experimental format accepts one GeoJSONL input in longitude and latitude. The store uses the Manby version that created it. Keep your original input and change history for upgrades.
- Set tiling options at creation. Supported options include `-l`, `-n`, `-z` (including `-zg`), `-Z`, `-r`, `-B`, `-b`, `-d`, `-D`, `-m`, `-M`, `-O`, `--drop-densest-as-needed`, `--drop-smallest-as-needed`, `--drop-fraction-as-needed`, `--coalesce-densest-as-needed`, `--as-needed-per-tile`, `--extend-zooms-if-still-dropping`, `--tile-format`, `--mlt-profile` and `--compression`. Unsupported options fail before the build. Each invocation can set `--threads`, `--memory-budget`, `--profile` and `-q`.
- Use a new store path when starting over. Manby refuses to overwrite a store, even with `-f`. A regular archive lacks the original features needed for updates.
- Keep one writer per archive. Back up the pair together between updates. The SQLite commit and archive rename are separate operations. An interruption between them or a manual replacement leaves a mismatched pair. Manby verifies the archive checksum before applying changes and refuses mismatches. Restore a matching backup or start a new updatable build from your sources. You can also recover the last committed features as a standalone archive with `manby build world.pmtiles.manby -o recovered.pmtiles`.
