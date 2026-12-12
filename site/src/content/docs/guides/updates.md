---
title: Incremental builds
description: Update a PMTiles or MBTiles archive by feature ID, or share projected inputs across shards.
---

## Start a tileset that can receive changes

Start with one GeoJSONL or GeoParquet file. Give each feature a unique ID and keep it across updates. The first build writes the archive and a SQLite file alongside it, for example `world.pmtiles` and `world.pmtiles.manby`. Keep them together. MBTiles works the same way.

### GeoJSONL

Use one GeoJSON Feature per line with an unsigned integer `id` at the top level. Both commands accept `-` for standard input.

```sh
manby --updatable -l places -z12 -o world.pmtiles places.geojsonl
manby update world.pmtiles changes.geojsonl
```

A change with geometry replaces the entire feature, including its properties. A new ID appends a feature. Set `geometry` explicitly to `null` to delete a feature. For example, these two lines replace or add feature 41 and remove feature 52.

```json
{"type":"Feature","id":41,"properties":{"name":"Depot"},"geometry":{"type":"Point","coordinates":[12.4,55.7]}}
{"type":"Feature","id":52,"properties":{},"geometry":null}
```

### GeoParquet

Use a local `.parquet` or `.geoparquet` file. Name a top-level integer column with `--use-attribute-for-id`. Use values from 1 through 9223372036854775807 so that Tippecanoe's ID conversion promotes each value to a feature ID. Manby saves the column name in the store.

```sh
manby --updatable --use-attribute-for-id=place_id -l places -z12 -o world.pmtiles places.parquet
manby update world.pmtiles changes.parquet
```

Every initial row needs a geometry. In the changes file, supply the same ID column and the full replacement row for each new or changed feature. A null in the geometry column deletes the ID. Include the [geometry and coordinate system metadata](../geoparquet/) in each file so Manby can project its coordinates.

### Applying changes

Use the same input format for the initial build and each update. Changes apply in input order. Replacements retain their original position and new IDs append in order. A missing ID or geometry column, a deletion of an unknown ID, or a batch that would leave no features fails the update. Manby rolls back the batch on input errors.

## What gets reused

The store holds projected geometries and typed properties, including features hidden at every zoom. Manby decodes batches in parallel and processes them in their original order. An update recomputes the global ordering and zoom plan. When tiles can be made independently, Manby compares the clipped input to each branch of the tile pyramid at an intermediate zoom. If the input, feature order, properties and zoom plan match, it copies the branch's tiles and restores its statistics without visiting its descendants. A move can affect both the old and new branches, including neighboring tiles within the buffer.

With zoom-wide dropping such as `--drop-densest-as-needed`, a change can affect distant tiles at the same zoom. Manby then checks each tile pass against its previous inputs and thresholds. It also uses this method when zooms may be extended or there is no suitable intermediate zoom up to zoom 7. For this cache, Manby reads previous passes in one batch if they fit in one eighth of `--memory-budget`, capped at 512 MiB. Larger caches use indexed SQLite lookups.

The writer assembles a new archive, so the work still includes reading the store and writing the output. When the tiles are inexpensive to encode, a full build can be faster. Allow space for the store, cached tiles, SQLite journal and a second archive. Use `-q --profile` to see `branches_reused`, `tile_passes_reused` and `tile_passes_rebuilt`. Reused passes include the passes in skipped branches.

When reading the store, Manby targets one sixteenth of `--memory-budget` for encoded records at a time, between 256 KiB and 64 MiB. At smaller budgets it decodes fewer batches in parallel so the column buffers are large enough to spill to disk. A batch always includes its last complete feature. Use [strict memory checks](../memory/#fail-on-a-memory-overrun) to stop an update if the reported peak exceeds the budget. Manby checks before committing changes to the store and publishing the new archive. Strict mode also limits each GeoJSONL line and each encoded store record to one eighth of the budget, including records saved by a previous run. The budget and strict mode apply to the current invocation only.

```sh
manby update --memory-budget=64M --strict-memory-budget world.pmtiles changes.geojsonl
```

## Reuse input across machines

For a read-only store, IDs are optional in both GeoJSONL and GeoParquet. Prepare it once, then give each machine a copy made with the same Manby version.

```sh
manby prepare -l roads -z12 -o roads.manby roads.geojsonl
manby build roads.manby --shard 0/2 -o a.pmtiles
manby build roads.manby --shard 1/2 -o b.pmtiles
manby merge -o roads.pmtiles a.pmtiles b.pmtiles
```

Each shard reads the projected features and does its own ordering and zoom planning. See [sharded builds](../shards/) for how to choose a pivot zoom and handle zoom-wide dropping. Omit `--shard` for a full build.

## Scope and recovery

- When the first argument is `prepare`, `build` or `update` and a file with that name exists in the working directory, Manby treats it as an input file. This keeps existing Tippecanoe commands working. Run the corresponding store command from a directory without that file.
- Use longitude and latitude for GeoJSONL. GeoParquet also supports automatic reprojection. Store compatibility depends on the record format. Manby reads stores created by 0.2.18 and upgrades them on the first successful update. Back up both files first. Older releases cannot read the upgraded store. A new encoder version rebuilds cached tiles from the projected features.
- Set tiling options at creation. Supported options include `-l`, `-n`, `-z` (including `-zg`), `-Z`, `-r`, `-B`, `-b`, `-d`, `-D`, `-m`, `-M`, `-O`, `--drop-densest-as-needed`, `--drop-smallest-as-needed`, `--drop-fraction-as-needed`, `--coalesce-densest-as-needed`, `--as-needed-per-tile`, `--extend-zooms-if-still-dropping`, `--tile-format`, `--mlt-profile` and `--compression`. Unsupported options fail before the build. Each invocation can set `--threads`, `--memory-budget`, `--strict-memory-budget`, `--profile` and `-q`.
- Use a new store path when starting over. Manby refuses to overwrite a store, even with `-f`. A regular archive lacks the original features needed for updates.
- Keep one writer per archive. Back up the pair together between updates. If the process stops after committing changes to SQLite but before replacing the archive, the next update includes those committed changes. To recover without adding changes, run `manby update --recover world.pmtiles`. A matching archive is left alone. A deletion that already committed does not need to be sent again.
- Recovery checks the previous archive's checksum recorded during publication. If another program replaced the archive or the store came from a different build, Manby refuses to overwrite it. Restore a matching backup, or export the last committed features as a standalone archive with `manby build world.pmtiles.manby -o recovered.pmtiles`.
