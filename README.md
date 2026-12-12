# manby

[![crates.io](https://img.shields.io/crates/v/manby)](https://crates.io/crates/manby)
[![PyPI](https://img.shields.io/pypi/v/manby)](https://pypi.org/project/manby/)
[![R-universe](https://birkskyum.r-universe.dev/manby/badges/version)](https://birkskyum.r-universe.dev/manby)
[![Homebrew](https://img.shields.io/badge/homebrew-birkskyum%2Ftap-orange)](https://github.com/birkskyum/homebrew-tap)
[![release](https://img.shields.io/github/v/release/birkskyum/manby)](https://github.com/birkskyum/manby/releases)

manby builds vector tilesets from GeoJSON, FlatGeobuf, CSV, Geobuf, GeoParquet, Arrow, GeoPackage or Shapefile features, GeoParquet in object storage, and DuckDB queries and data frames in Python and R. It takes [tippecanoe](https://github.com/felt/tippecanoe)'s options and makes the same tiles, ten to twenty times faster on macOS and Linux (up to 48 times where tippecanoe's disk slows it down). `manby join` is tippecanoe's tile-join, two to thirty-five times faster.

[Documentation](https://birkskyum.github.io/manby/) · [Benchmarks](https://birkskyum.github.io/manby/reference/benchmarks/) · [Why manby?](https://birkskyum.github.io/manby/why/) · [Options](https://birkskyum.github.io/manby/reference/options/) · [Rust API](https://docs.rs/manby)

```sh
manby -zg --drop-densest-as-needed -o places.pmtiles places.geojson
```

## Install

manby runs on macOS, Linux and Windows.

| | |
| --- | --- |
| Homebrew | `brew install birkskyum/tap/manby` |
| pip, with the Python module | `pip install manby` |
| uv, without installing | `uvx manby` |
| mise | `mise use -g github:birkskyum/manby` |
| cargo, with Rust 1.90 or later | `cargo install manby` |
| R, from [R-universe](https://birkskyum.r-universe.dev/manby) | `install.packages("manby", repos = c("https://birkskyum.r-universe.dev", "https://cloud.r-project.org"))` |
| The program alone | the [releases](https://github.com/birkskyum/manby/releases), for macOS, Linux and Windows on arm64 and x86-64 |

cargo builds it without MapLibre Tiles and URLs; `--features remote` adds URLs on Rust 1.90, and `--features mlt` adds MapLibre Tiles on Rust 1.98.

## Direct inputs and object storage

manby reads GeoParquet, Arrow, GeoPackage and Shapefile directly with automatic CRS reprojection, and fetches only the overlapping row groups of remote GeoParquet from `s3://`, `gs://`, `az://` and `https://` URLs. See [GeoParquet, Arrow and object storage](https://birkskyum.github.io/manby/guides/geoparquet/) and [Shapefile, GeoPackage and GDAL](https://birkskyum.github.io/manby/guides/other-formats/).

```sh
manby -zg --drop-densest-as-needed --bbox=13.08,52.33,13.76,52.68 -o berlin.pmtiles \
  's3://overturemaps-us-west-2/release/2026-10-21.0/theme=places/type=place/*'
```

## From Python and R

From Python, a DuckDB query streams to manby in Arrow batches, alongside GeoDataFrames and Polars or PyArrow tables ([From Python](https://birkskyum.github.io/manby/guides/python/)).

```python
import duckdb, manby

places = duckdb.sql("SELECT name, geometry FROM 'places.parquet' WHERE country = 'DE'")
manby.tile(places, "places.pmtiles", maximum_zoom="g", drop_densest_as_needed=True)
```

The R package tiles `sf` data frames, DuckDB tables and Arrow streams the same way, including in webR in the browser ([From R](https://birkskyum.github.io/manby/guides/r/)).

```r
manby::tile(sf::st_read("places.gpkg"), "places.pmtiles", maximum_zoom = "g", drop_densest_as_needed = TRUE)
```

## Beyond tippecanoe

- **MapLibre Tiles (`--tile-format=mlt`).** Writes [MapLibre Tiles](https://maplibre.org/maplibre-tile-spec/), 2 to 45% smaller than MVT, into PMTiles, MBTiles or a directory; included in Homebrew, pip, uv and release binaries ([guide](https://birkskyum.github.io/manby/guides/mlt/)).
- **Per-tile fitting (`--as-needed-per-tile`).** Fits each tile's size limit on its own without remaking zoom levels, keeping more detail in sparse tiles and running faster on dense data (0.75 s on the census tracts, 1.46 s on 4 million points on a Mac) at the cost of non-tippecanoe tiles and higher peak memory ([guide](https://birkskyum.github.io/manby/guides/per-tile/)).
- **H3 hexagons (`--h3`).** Bins points into H3 hexagons below a base zoom with counts, accumulated attributes, medians and categories ([guide](https://birkskyum.github.io/manby/guides/h3/)).
- **Supercluster (`--supercluster`).** Clusters points with MapLibre's Supercluster algorithm, including `cluster_expansion_zoom` ([guide](https://birkskyum.github.io/manby/guides/supercluster/)).
- **Incremental builds (experimental).** `--updatable` keeps projected features and tile passes for `manby update`. GeoJSONL uses feature IDs and GeoParquet uses an integer column named with `--use-attribute-for-id`. With either format, `manby prepare` and `manby build` let shards share projected inputs ([guide](https://birkskyum.github.io/manby/guides/updates/)).
- **Build diagnostics.** `-q --profile` writes a JSON report on stderr with phase timings, memory use, temporary writes, page faults and retries.
- **Sharded builds (`--shard` and `manby merge`).** Splits a tileset across machines and merges the parts byte for byte ([guide](https://birkskyum.github.io/manby/guides/shards/)).
- **Inspect and preview (`manby serve`, `manby stats`).** Serves PMTiles, MBTiles or tile directories on a local MapLibre map, and reports tile sizes and feature counts from the CLI, Python or R ([guide](https://birkskyum.github.io/manby/guides/serve/)).

```sh
manby -zg --drop-densest-as-needed --tile-format=mlt -o places.pmtiles places.geojson
manby -z14 --h3 --accumulate-attribute=capacity:sum -o plants.pmtiles plants.parquet
manby serve places.pmtiles --open
```

GeoJSON from pipes, standard input and gzip is read in bounded windows. Large windows can spill to the temporary directory. When replacing an existing PMTiles or MBTiles archive with `-f`, Manby finishes a sibling file before renaming it into place. Directory output and `-F` updates still write in place.

## Benchmarks

Against tippecanoe 2.82.0 (C++ built with its own Makefile), writing PMTiles with the same tiles. Medians of three runs; memory is peak resident memory. Full charts, methodology and caveats are on the [benchmarks page](https://birkskyum.github.io/manby/reference/benchmarks/) and in [`bench/`](https://github.com/birkskyum/manby/tree/main/bench).

On macOS (Apple M5 Max, 18 cores, 128 GB):

| Benchmark | tippecanoe | manby | |
| --- | --- | --- | --- |
| 4 million points, `-zg --drop-densest-as-needed` | 61.4 s, 2,276 MB | 3.10 s, 1,128 MB | 19.8x |
| The same points, `-zg -r1 --cluster-distance=10 --cluster-densest-as-needed --accumulate-attribute=value:sum` | 54.4 s, 1,318 MB | 3.57 s, 1,008 MB | 15.2x |
| The same points, `-zg --cluster-densest-as-needed` | 59.8 s, 2,330 MB | 3.49 s, 1,127 MB | 17.1x |
| The same points, `-zg -r1 --cluster-densest-as-needed --accumulate-attribute=value:sum` | 87.7 s, 3,443 MB | 7.11 s, 1,450 MB | 12.3x |
| 17,522 roads at `-z14`, 122,725 tiles | 11.8 s, 327 MB | 0.71 s, 266 MB | 16.6x |
| 85,186 census tracts at `-z12`, 312,073 tiles | 46.6 s, 566 MB | 2.98 s, 478 MB | 15.6x |
| 85,186 census tracts, `-zg --coalesce-densest-as-needed` | 24.8 s, 554 MB | 2.01 s, 519 MB | 12.3x |

On Linux (Lenovo Yoga Slim 7x, Snapdragon X Elite, 12 cores, 32 GB, Arch Linux ARM):

| Benchmark | tippecanoe | manby | |
| --- | --- | --- | --- |
| 4 million points, `-zg --drop-densest-as-needed` | 88.5 s, 1,088 MB | 5.56 s, 1,187 MB | 15.9x |
| The same points, clustered within 10 pixels, summing `value` | 82.5 s, 1,028 MB | 5.54 s, 1,080 MB | 14.9x |
| The same points, `-zg --cluster-densest-as-needed` | 89.6 s, 1,165 MB | 6.08 s, 1,199 MB | 14.7x |
| The same points, `-zg -r1 --cluster-densest-as-needed`, summing `value` | 133.6 s, 1,498 MB | 11.63 s, 1,516 MB | 11.5x |
| 17,522 roads at `-z14`, 122,725 tiles | 59.0 s, 240 MB | 1.23 s, 339 MB | 48.0x |
| 85,186 census tracts at `-z12`, 312,073 tiles | 196.8 s, 456 MB | 5.26 s, 500 MB | 37.4x |
| 85,186 census tracts, `-zg --coalesce-densest-as-needed` | 36.1 s, 451 MB | 3.60 s, 522 MB | 10.0x |

Inputs larger than memory stay near `--memory-budget` by spilling to temporary files (`bench/large.sh`, once each; [Inputs larger than memory](https://birkskyum.github.io/manby/guides/memory/)):

| Input | System | tippecanoe | manby, `--memory-budget=1G` |
| --- | --- | --- | --- |
| 40 million points (5.6 GB), `-zg --drop-densest-as-needed` | macOS | 652 s, 10,206 MB | 79 s, 1,139 MB |
| | Linux | 1,025 s, 6,379 MB | 121 s, 1,188 MB |
| The census tracts 20 times over (3 GB), `-zg --coalesce-densest-as-needed` | macOS | 564 s, 4,810 MB | 137 s, 1,022 MB |
| | Linux | 854 s, 3,730 MB | 269 s, 1,206 MB |

On Linux, tippecanoe rounds 12 cores down to 8 (keeping its memory low) and writes PMTiles through SQLite on compressed btrfs (making tile-heavy runs slower), while Arch's transparent huge pages (`always`) and 64 KB jemalloc pages add to manby's peak memory. For every run, the decoded tiles match tippecanoe's x86-64 output (`--compression=zlib` matches archive bytes too; see [Differences from tippecanoe](https://birkskyum.github.io/manby/reference/differences/)).

manby keeps features in memory sorted once, tiles the pyramid in parallel on every core, retries oversized tiles in memory, and writes PMTiles directly. Its faithful Rust port [tippecanoe-rs](https://github.com/birkskyum/manby/tree/main/crates/tippecanoe-rs) runs at C++ speed, so the speedup comes from how the work is scheduled rather than the language ([How it works](https://birkskyum.github.io/manby/reference/how/), [DESIGN.md](https://github.com/birkskyum/manby/blob/main/DESIGN.md)).

## tippecanoe's other programs

One binary replaces all six of tippecanoe's programs (as subcommands or through symlinks named after them):

| tippecanoe | manby |
| --- | --- |
| `tippecanoe` | `manby` |
| `tile-join` | `manby join` |
| `tippecanoe-decode` | `manby decode` |
| `tippecanoe-enumerate` | `manby enumerate` |
| `tippecanoe-overzoom` | `manby overzoom` |
| `tippecanoe-json-tool` | `manby json-tool` |

`manby join` makes tile-join's tiles 2 to 35 times faster ([Joining tilesets](https://birkskyum.github.io/manby/guides/join/)), and feature filters (`-j`, `-J`) add `like`, `ilike` and `intersects` ([tippecanoe's other programs](https://birkskyum.github.io/manby/guides/programs/)).

```sh
manby join -o merged.pmtiles roads.pmtiles places.mbtiles
manby join -c tracts.csv -o joined.pmtiles tracts.pmtiles
```

## Building, testing and Rust library

```sh
cargo build --release
make test
```

`make test` runs the unit tests and tippecanoe's own test suite against manby, from GeoJSON and again from Geobuf. All 188 of tippecanoe's expected outputs match, and the tests of tippecanoe's other programs pass.

manby is also a Rust library: `manby::run(&Options)` and `manby::join(&JoinOptions)` return results without exiting the process ([From Rust](https://birkskyum.github.io/manby/guides/rust/), [docs.rs](https://docs.rs/manby)).

## Thanks

manby is built on tippecanoe. [Erica Fischer](https://github.com/e-n-f) started it in 2014 and, over twelve years at Mapbox and then at Felt, wrote nearly all of it. The way it thins features evenly across a zoom level until every tile fits, and the test suite that pins all of that down, are what manby keeps, and they are her work. Thank you, Erica.

## License

BSD 2-Clause, see [LICENSE.md](https://github.com/birkskyum/manby/blob/main/LICENSE.md).
