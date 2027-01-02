The changes in each version of manby, from the titles of the pull requests that made them.

## [0.2.23](https://github.com/birkskyum/manby/compare/v0.2.22...v0.2.23) - 2027-01-02

### Dependencies

- Bump the cargo group with 5 updates ([#173](https://github.com/birkskyum/manby/pull/173))
- Bump mlt-core from 0.29.0 to 0.30.1 ([#174](https://github.com/birkskyum/manby/pull/174))

## [0.2.22](https://github.com/birkskyum/manby/compare/v0.2.21...v0.2.22) - 2026-12-28

### Fixed

- Read the computed columns of a GeoPackage view ([#170](https://github.com/birkskyum/manby/pull/170))

### Faster or smaller

- Write one PMTiles entry for a whole run of tiles in manby join ([#172](https://github.com/birkskyum/manby/pull/172))
- List the tiles of a PMTiles archive in manby join a band at a time ([#171](https://github.com/birkskyum/manby/pull/171))

### Dependencies

- Bump flatbuffers from 25.12.19 to 26.12.11 and arrow to 60.3.0 ([#156](https://github.com/birkskyum/manby/pull/156))
- Bump rusqlite from 0.43.0 to 0.44.0 ([#157](https://github.com/birkskyum/manby/pull/157))
- Bump mimalloc from 0.1.52 to 3.7.3 ([#165](https://github.com/birkskyum/manby/pull/165))
- Bump mlt-core from 0.28.1 to 0.29.0 ([#166](https://github.com/birkskyum/manby/pull/166))

## [0.2.21](https://github.com/birkskyum/manby/compare/v0.2.20...v0.2.21) - 2026-12-26

### Added

- Cut tiles on a grid in another CRS (--tile-grid) ([#161](https://github.com/birkskyum/manby/pull/161))

### Fixed

- Take 0 as an ID from --use-attribute-for-id, and not a negative number ([#163](https://github.com/birkskyum/manby/pull/163))
- Don't cut characters in half in error messages ([#160](https://github.com/birkskyum/manby/pull/160))

### Dependencies

- Bump the cargo group across 1 directory with 4 updates ([#154](https://github.com/birkskyum/manby/pull/154))
- Bump mlt-core from 0.26.0 to 0.28.1 ([#155](https://github.com/birkskyum/manby/pull/155))

## [0.2.20](https://github.com/birkskyum/manby/compare/v0.2.19...v0.2.20) - 2026-12-13

### Added

- Support incremental GeoParquet builds and parallel feature store reads ([#151](https://github.com/birkskyum/manby/pull/151))

## [0.2.19](https://github.com/birkskyum/manby/compare/v0.2.18...v0.2.19) - 2026-12-12

### Faster or smaller

- Reuse unchanged tile branches and recover interrupted updates ([#148](https://github.com/birkskyum/manby/pull/148))

## [0.2.18](https://github.com/birkskyum/manby/compare/v0.2.17...v0.2.18) - 2026-12-12

### Added

- Stream GeoJSON, protect archive replacements and support incremental builds ([#146](https://github.com/birkskyum/manby/pull/146))

## [0.2.17](https://github.com/birkskyum/manby/compare/v0.2.16...v0.2.17) - 2026-12-12

### Dependencies

- Bump the cargo group with 3 updates ([#140](https://github.com/birkskyum/manby/pull/140))
- Bump mlt-core from 0.25.0 to 0.26.0 ([#141](https://github.com/birkskyum/manby/pull/141))
- Bump tikv-jemallocator from 0.7.0 to 0.8.0 ([#142](https://github.com/birkskyum/manby/pull/142))

## [0.2.16](https://github.com/birkskyum/manby/compare/v0.2.15...v0.2.16) - 2026-12-06

### Faster or smaller

- Reduce peak RSS, disk writes, and major page faults on large tilesets ([#139](https://github.com/birkskyum/manby/pull/139))

### Dependencies

- Bump windows-sys from 0.61.2 to 0.101.0 ([#136](https://github.com/birkskyum/manby/pull/136))
- Bump mlt-core from 0.23.0 to 0.25.0 ([#135](https://github.com/birkskyum/manby/pull/135))

## [0.2.15](https://github.com/birkskyum/manby/compare/v0.2.14...v0.2.15) - 2026-11-29

### Added

- *(tiler)* Enable fast fitting under --as-needed-per-tile and deprecate --fast ([#129](https://github.com/birkskyum/manby/pull/129))

### Faster or smaller

- *(tiler)* Parallelize upper zooms, pre-probe oversized tiles, and cut polygon/spool overhead ([#126](https://github.com/birkskyum/manby/pull/126))

## [0.2.14](https://github.com/birkskyum/manby/compare/v0.2.13...v0.2.14) - 2026-11-29

### Added

- *(join)* Support MLT tilesets and remove unfinished PMTiles on failure ([#125](https://github.com/birkskyum/manby/pull/125))

### Fixed

- *(tiler,ingest)* Fix low-zoom retry loop and stream/parallelize large FeatureCollections ([#124](https://github.com/birkskyum/manby/pull/124))
- *(geometry)* Match x86-64 center_of_mass_mp conversion for sliver polygons ([#123](https://github.com/birkskyum/manby/pull/123))

### Faster or smaller

- *(fast)* Probe oversized tiles before full encode and sample surviving features on retries ([#117](https://github.com/birkskyum/manby/pull/117))
- *(ingest)* Decode GeoParquet row groups in parallel in order and bound list-heavy batch sizes ([#116](https://github.com/birkskyum/manby/pull/116))
- *(tiler)* Reuse MVT encode buffers, memoize repeated gzip tiles, and extend simple-ring shortcut ([#115](https://github.com/birkskyum/manby/pull/115))

## [0.2.13](https://github.com/birkskyum/manby/compare/v0.2.12...v0.2.13) - 2026-11-28

### Added

- *(progress)* Report progress while reading, ordering, finalizing, and writing PMTiles ([#114](https://github.com/birkskyum/manby/pull/114))

### Fixed

- *(memory)* Keep memory near --memory-budget during ingest, tiling, and PMTiles assembly ([#110](https://github.com/birkskyum/manby/pull/110))
- *(options)* Accept GB/MB budget suffixes and default to half of available memory ([#109](https://github.com/birkskyum/manby/pull/109))

### Faster or smaller

- *(tiler)* Finalize spooled tiles in offset order in parallel and speed up PMTiles finish ([#112](https://github.com/birkskyum/manby/pull/112))

## [0.2.12](https://github.com/birkskyum/manby/compare/v0.2.11...v0.2.12) - 2026-11-28

### Fixed

- *(ingest)* Read presigned URLs with their query, and show it redacted ([#103](https://github.com/birkskyum/manby/pull/103))
- Clear RustSec advisories and audit the lockfile in CI ([#102](https://github.com/birkskyum/manby/pull/102))

### Dependencies

- Bump mlt-core from 0.22.2 to 0.23.0 ([#108](https://github.com/birkskyum/manby/pull/108))
- Bump the cargo group across 1 directory with 4 updates ([#88](https://github.com/birkskyum/manby/pull/88))
- Bump rusqlite from 0.41.1 to 0.43.0 ([#89](https://github.com/birkskyum/manby/pull/89))

## [0.2.11](https://github.com/birkskyum/manby/compare/v0.2.10...v0.2.11) - 2026-11-24

### Added

- *(ingest)* Reproject a FlatGeobuf file from the CRS its header names ([#97](https://github.com/birkskyum/manby/pull/97))

## [0.2.10](https://github.com/birkskyum/manby/compare/v0.2.9...v0.2.10) - 2026-11-22

### Added

- *(tiler)* Show tippecanoe's progress percentage while tiling ([#95](https://github.com/birkskyum/manby/pull/95))

## [0.2.9](https://github.com/birkskyum/manby/compare/v0.2.8...v0.2.9) - 2026-11-21

### Fixed

- Keep value-code offsets correct past 4 GiB ([#87](https://github.com/birkskyum/manby/pull/87))

## [0.2.8](https://github.com/birkskyum/manby/compare/v0.2.7...v0.2.8) - 2026-11-14

### Dependencies

- Bump webpki-root-certs ([#79](https://github.com/birkskyum/manby/pull/79))

## [0.2.7](https://github.com/birkskyum/manby/compare/v0.2.6...v0.2.7) - 2026-11-13

### Added

- Build manby into the R package from CRAN ([#76](https://github.com/birkskyum/manby/pull/76))
- SQL aggregates for H3 hexagons ([#75](https://github.com/birkskyum/manby/pull/75))
- A view of H3 hexagons in manby serve's map ([#68](https://github.com/birkskyum/manby/pull/68))
- H3 medians, modes, fades, resolutions and hexagons only ([#65](https://github.com/birkskyum/manby/pull/65))

### Fixed

- The CRAN package's workspace crates from the checkout ([#77](https://github.com/birkskyum/manby/pull/77))
- Keep manby serve's Meta as 0.2.6 has it ([#74](https://github.com/birkskyum/manby/pull/74))
- Build with Rust 1.90, with h3o 0.9.4 ([#69](https://github.com/birkskyum/manby/pull/69))

### Dependencies

- Bump the cargo group with 2 updates ([#70](https://github.com/birkskyum/manby/pull/70))

## [0.2.6](https://github.com/birkskyum/manby/compare/v0.2.5...v0.2.6) - 2026-11-12

### Added

- Read shapefiles ([#64](https://github.com/birkskyum/manby/pull/64))
- Read GeoPackage files ([#62](https://github.com/birkskyum/manby/pull/62))

## [0.2.5](https://github.com/birkskyum/manby/compare/v0.2.4...v0.2.5) - 2026-11-12

### Added

- Run the R package in webR ([#60](https://github.com/birkskyum/manby/pull/60))

## [0.2.4](https://github.com/birkskyum/manby/compare/v0.2.3...v0.2.4) - 2026-11-12

### Added

- --supercluster, clusters as MapLibre makes them ([#58](https://github.com/birkskyum/manby/pull/58))

### Fixed

- Name a damaged PMTiles archive in manby join's message ([#57](https://github.com/birkskyum/manby/pull/57))

## [0.2.3](https://github.com/birkskyum/manby/compare/v0.2.2...v0.2.3) - 2026-11-11

### Added

- --shard and manby merge, builds split across machines ([#54](https://github.com/birkskyum/manby/pull/54))

### Fixed

- Keep the shard record off the public tileset Meta ([#56](https://github.com/birkskyum/manby/pull/56))

## [0.2.2](https://github.com/birkskyum/manby/compare/v0.2.1...v0.2.2) - 2026-11-11

### Added

- Release manby for Windows ([#53](https://github.com/birkskyum/manby/pull/53))
- Build and test manby on Windows ([#50](https://github.com/birkskyum/manby/pull/50))

## [0.2.1](https://github.com/birkskyum/manby/compare/v0.2.0...v0.2.1) - 2026-11-10

### Added

- Take each feature's zooms from attributes with --use-attribute-for-minzoom and --use-attribute-for-maxzoom ([#48](https://github.com/birkskyum/manby/pull/48))

## [0.2.0](https://github.com/birkskyum/manby/compare/v0.1.11...v0.2.0) - 2026-11-09

### Changed

- [**breaking**] A public API of run, join and the commands, with the rest hidden ([#42](https://github.com/birkskyum/manby/pull/42))

## [0.1.11](https://github.com/birkskyum/manby/compare/v0.1.10...v0.1.11) - 2026-11-09

### Added

- Like, ilike and intersects in feature filters ([#31](https://github.com/birkskyum/manby/pull/31))
- --largest-maximum-zoom-guess caps the maxzoom that -zg chooses ([#35](https://github.com/birkskyum/manby/pull/35))

### Fixed

- Keep high zooms of large polygons within memory ([#37](https://github.com/birkskyum/manby/pull/37))
- Say that manby needs Rust 1.94, and build with it in CI ([#36](https://github.com/birkskyum/manby/pull/36))

## [0.1.10](https://github.com/birkskyum/manby/compare/v0.1.9...v0.1.10) - 2026-11-09

### Fixed

- Keep reading Arrow and FlatGeobuf within the memory budget ([#30](https://github.com/birkskyum/manby/pull/30))

## [0.1.9](https://github.com/birkskyum/manby/compare/v0.1.8...v0.1.9) - 2026-11-08

### Added

- Count an attribute's values in clusters with --cluster-categories ([#25](https://github.com/birkskyum/manby/pull/25))

## [0.1.8](https://github.com/birkskyum/manby/compare/v0.1.7...v0.1.8) - 2026-11-08

### Added

- Bin points into H3 hexagons below a base zoom with --h3 ([#24](https://github.com/birkskyum/manby/pull/24))
- Read coordinates in any EPSG or ESRI CRS, from -s or GeoParquet metadata ([#22](https://github.com/birkskyum/manby/pull/22))

## [0.1.7](https://github.com/birkskyum/manby/compare/v0.1.6...v0.1.7) - 2026-11-08

### Added

- Read GeoParquet from object storage and the web, and pick rows with --bbox ([#21](https://github.com/birkskyum/manby/pull/21))
- Report a tileset's tile sizes and features at each zoom with manby stats ([#19](https://github.com/birkskyum/manby/pull/19))

## [0.1.6](https://github.com/birkskyum/manby/compare/v0.1.5...v0.1.6) - 2026-11-07

### Added

- Serve tilesets with a map of them, from the command line, R and Python ([#18](https://github.com/birkskyum/manby/pull/18))

## [0.1.5](https://github.com/birkskyum/manby/compare/v0.1.4...v0.1.5) - 2026-11-07

### Added

- Tile sf data frames and DuckDB tables from R ([#15](https://github.com/birkskyum/manby/pull/15))
- Read GeoParquet and Arrow, and tile DuckDB queries and data frames from Python ([#13](https://github.com/birkskyum/manby/pull/13))

### Fixed

- Read GeoJSON with a third coordinate in linear time ([#11](https://github.com/birkskyum/manby/pull/11))

### Dependencies

- Bump rusqlite from 0.40.2 to 0.41.1 ([#6](https://github.com/birkskyum/manby/pull/6))
- Bump the cargo group with 2 updates ([#5](https://github.com/birkskyum/manby/pull/5))
- Bump tikv-jemallocator from 0.6.1 to 0.7.0 ([#7](https://github.com/birkskyum/manby/pull/7))

## [0.1.4](https://github.com/birkskyum/manby/compare/v0.1.3...v0.1.4) - 2026-11-07

### Added

- `pip install manby` and `uvx manby`, from wheels on PyPI for macOS and Linux
- Binaries for macOS and Linux on the GitHub releases, which write MapLibre Tiles too

## [0.1.3](https://github.com/birkskyum/manby/compare/v0.1.2...v0.1.3) - 2026-11-07

### Fixed

- `--no-simplification-of-shared-nodes` in a third of the memory, and no panic on lines that collapse to one point ([#3](https://github.com/birkskyum/manby/pull/3))

## [0.1.2](https://github.com/birkskyum/manby/compare/v0.1.1...v0.1.2) - 2026-11-06

### Added

- `--as-needed-per-tile`, which fits each tile on its own rather than its whole zoom level

## [0.1.1](https://github.com/birkskyum/manby/compare/v0.1.0...v0.1.1) - 2026-11-06

### Faster or smaller

- The union of a simple polygon ring without wagyu's sweep, 5 to 9% less CPU on the census tracts

## [0.1.0](https://github.com/birkskyum/manby/releases/tag/v0.1.0) - 2026-11-05

The first release.
