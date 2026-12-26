---
title: Differences from tippecanoe
description: What is not the same as tippecanoe and tile-join, and why.
---

manby makes tippecanoe's tiles, and `manby join` makes tile-join's. This page covers differences in the archives and cases where tippecanoe itself can produce different tiles.

## Archive bytes

The tiles decode to exactly tippecanoe's, but the archives are not tippecanoe's byte for byte, and a little smaller. zlib's exact output decides which features a tile keeps only when the tile could be near the size limit, and every other tile is compressed with libdeflate, which is faster and compresses better. `--compression=zlib` compresses every tile with zlib, as tippecanoe does, for the same archive bytes.

## Generated IDs on parallel streams

With `-P` (`--read-parallel`) and `--generate-ids`, tippecanoe bases IDs on the byte offsets of the pieces it reads in parallel. On large gzip files and standard input, it can start a new piece while reading only if the previous parser has finished or the input buffer reaches its limit. The timing can change the IDs between two runs of the same command.

manby uses the first eligible boundary each time. For matching generated IDs across both programs, omit `-P` on streams, or use the same uncompressed file and the same `TIPPECANOE_MAX_THREADS` setting. For IDs that survive input edits, supply feature IDs in the source or use `--use-attribute-for-id` with a stable numeric attribute.

## tippecanoe's arm64 builds

tippecanoe's arm64 builds, from Apple's clang on macOS and from GCC on Linux, fuse multiplications and additions where its x86-64 build does not, and that changes a few tiles near the size limit. On the benchmarks it changes only the census tracts at `-zg`, whose zoom 0 tile comes out 6 bytes smaller compressed, so that tippecanoe's retry keeps other features.

manby makes the same tiles on macOS, Linux and Windows, the tiles of tippecanoe's x86-64 build. Built for x86-64, or on arm64 with `-ffp-contract=off`, tippecanoe makes manby's tiles on the tracts too.

## Progress

manby shows tippecanoe's progress line, `  42.3%  12/2048/1361`, or with `-u` its `{"progress":42.3}` lines, and `-q`, `-Q` and `-U` work as in tippecanoe. tippecanoe counts the features each zoom level has read, and manby counts the tiles made at the first zoom level not yet finished, so the percentages rise at a different pace. The tile named is the last one made at that zoom level. For larger inputs and tilesets, manby also shows status lines while reading, ordering features, writing large zoom levels, and assembling PMTiles archives.

## A FlatGeobuf file's CRS

tippecanoe reads the coordinates of every FlatGeobuf file as longitude and latitude. manby reprojects them from the CRS that the file's header names, unless `-s` names one, so a file that GDAL wrote in a national grid needs no `-t_srs`. A file in WGS 84, or without a CRS, makes tippecanoe's tiles.

## IDs from an attribute

With `--use-attribute-for-id`, tippecanoe leaves a feature whose attribute is 0 without an ID, and turns -1 into the ID 18446744073709551615. manby takes 0 as an ID, and leaves a negative number as an attribute with a warning, as tippecanoe does with a negative `id` in GeoJSON. The largest ID, 18446744073709551615, works as well.

## What tippecanoe does not have

[manby's own options](../options/) lists every option that tippecanoe and tile-join do not have.

- **`--largest-maximum-zoom-guess`.** It chooses the maximum zoom as `-zg` does, but no higher than the zoom it is given, as `--smallest-maximum-zoom-guess` chooses no lower.
- **Filters.** Feature filters also take [`like`, `ilike` and `intersects`](../../guides/programs/#feature-filters).
- **Zooms from attributes.** [`--use-attribute-for-minzoom` and `--use-attribute-for-maxzoom`](../../guides/geoparquet/#zooms-from-a-column) take each feature's zooms from its attributes, for inputs without GeoJSON's `tippecanoe` object.

## manby join

- **Shared tiles.** Where several inputs have a tile at the same z/x/y, tile-join orders their features by the tiles' stored bytes. manby join compares tiles that manby made by the bytes zlib would make of them, so manby and then manby join make the tiles that tippecanoe and then tile-join make. tile-join itself, run on manby's tilesets, can order the features of those tiles differently, unless they were made with `--compression=zlib`.
- **Messages.** The progress line names the first tile of each batch, and tiles over the size limit are reported as threads finish them, so in another order.
- **Duplicate tiles.** An MBTiles database without a unique index can have two rows for one z/x/y. tile-join can write such a tile twice, and manby join joins the rows into one tile.

- **Damaged PMTiles.** For an archive whose header or directories cannot be read, tile-join stops with the C++ runtime's message for an exception, such as `libc++abi: terminating due to uncaught exception`, and exit status 134. manby join names the archive and says what is wrong with it, such as `in.pmtiles: not a readable PMTiles archive: a directory is past the end of the file`, and exits with status 114.
