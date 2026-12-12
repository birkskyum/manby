---
title: Incremental builds
description: Update a PMTiles or MBTiles archive by feature ID, or share projected inputs across shards.
---

## Start a tileset that can receive changes

Use one GeoJSON Feature per line. Each feature needs a unique unsigned integer `id` at the top level. Use the same ID for that feature in every update.

```sh
manby --updatable -l places -z12 -o world.pmtiles places.geojsonl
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

The store holds projected geometries and typed properties, including features hidden at every zoom. An update recomputes the global ordering and zoom plan. When tiles can be made independently, Manby compares the clipped input to each branch of the tile pyramid at an intermediate zoom. If the input, feature order, properties and zoom plan match, it copies the branch's tiles and restores its statistics without visiting its descendants. A move can affect both the old and new branches, including neighboring tiles within the buffer.

With zoom-wide dropping such as `--drop-densest-as-needed`, a change can affect distant tiles at the same zoom. Manby then checks each tile pass against its previous inputs and thresholds. It also uses this method when zooms may be extended or there is no suitable intermediate zoom up to zoom 7. For this cache, Manby reads previous passes in one batch if they fit in one eighth of `--memory-budget`, capped at 512 MiB. Larger caches use indexed SQLite lookups.

The writer assembles a new archive, so the work still includes reading the store and writing the output. When the tiles are inexpensive to encode, a full build can be faster. Allow space for the store, cached tiles, SQLite journal and a second archive. Use `-q --profile` to see `branches_reused`, `tile_passes_reused` and `tile_passes_rebuilt`. Reused passes include the passes in skipped branches.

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
- This experimental format accepts one GeoJSONL input in longitude and latitude. Store compatibility depends on the record format. Manby reads stores created by 0.2.18 and upgrades them on the first successful update. Back up both files first. Older releases cannot read the upgraded store. A new encoder version rebuilds cached tiles from the projected features.
- Set tiling options at creation. Supported options include `-l`, `-n`, `-z` (including `-zg`), `-Z`, `-r`, `-B`, `-b`, `-d`, `-D`, `-m`, `-M`, `-O`, `--drop-densest-as-needed`, `--drop-smallest-as-needed`, `--drop-fraction-as-needed`, `--coalesce-densest-as-needed`, `--as-needed-per-tile`, `--extend-zooms-if-still-dropping`, `--tile-format`, `--mlt-profile` and `--compression`. Unsupported options fail before the build. Each invocation can set `--threads`, `--memory-budget`, `--profile` and `-q`.
- Use a new store path when starting over. Manby refuses to overwrite a store, even with `-f`. A regular archive lacks the original features needed for updates.
- Keep one writer per archive. Back up the pair together between updates. If the process stops after committing changes to SQLite but before replacing the archive, the next update includes those committed changes. To recover without adding changes, run `manby update --recover world.pmtiles`. A matching archive is left alone. A deletion that already committed does not need to be sent again.
- Recovery checks the previous archive's checksum recorded during publication. If another program replaced the archive or the store came from a different build, Manby refuses to overwrite it. Restore a matching backup, or export the last committed features as a standalone archive with `manby build world.pmtiles.manby -o recovered.pmtiles`.
