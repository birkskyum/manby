## Resubmission

Thank you for reviewing manby 0.2.8. This resubmission uses the current
release, 0.2.19.

* Removed all five `\dontrun` blocks. The examples use a small GeoJSON file
  included in the package and write only to temporary files. The server
  example uses a free loopback port, keeps the browser closed and stops the
  server. The executable lookup runs only when an executable is configured,
  so the examples require no download in the CRAN package.
* `tile()` is quiet by default. Set `quiet = FALSE` to request progress.
  The R wrapper uses `message()` for command output and the server display,
  so users can call `suppressMessages()`. The server object exposes the map
  and TileJSON URLs directly.

## Rust

The package builds manby, a Rust port of tippecanoe, from its source and the
crates it needs, vendored in src/rust/vendor.tar.xz, offline, with two jobs
(cargo build --offline --locked -j 2), and prints the versions of cargo and
rustc in the installation log. It builds with rustc 1.90 and later. The
crates' authors and licenses are listed in inst/AUTHORS. The build directory
and the unpacked crates are removed once the library is linked.

## Local check results

The source package passed with 0 errors, 0 warnings and 4 notes. The slowest
example took 0.224 seconds.

* Incoming checks reported the maintainer and source package size. The
  archive is about 12 MB because it includes the crates for offline builds.
  Crates unused on CRAN platforms retain only their manifests. Tests and
  benchmarks of the vendored crates are omitted.
* The installed package is 30.2 MB on this Mac, including 30 MB for the
  compiled library.
* The optional arrow and duckdb packages were unavailable locally.
* R could not verify the current time on this machine.

## Test environments

* Local checks used macOS arm64, R 4.3.1 and rustc 1.100.0 with
  `R CMD check --as-cran --no-manual` and remote incoming checks disabled.
* GitHub Actions checks the source package on Ubuntu 24.04, macOS and
  Windows Server 2025 with rustc 1.91.1, including R-devel on Ubuntu.
