# Contributing

Pull requests are welcome. A pull request's title becomes its commit on main and its line in the [changelog](CHANGELOG.md), so it starts with a type from [Conventional Commits](https://www.conventionalcommits.org), such as `feat:` for something new, `fix:` for a bug, `perf:` for speed or memory, or `docs:`, `test:`, `ci:` and `chore:` for the rest. The title can be fixed when merging.

CI checks the formatting, lints manby's code with clippy, and runs the unit tests and tippecanoe's golden tests, as MVT and as MLT, on Linux and macOS. Locally that is `cargo fmt --check`, `cargo clippy --features mlt,remote -p manby --all-targets --no-deps -- -D warnings` and `make test test-golden-mlt`.

manby's Rust API is what `src/lib.rs` does not hide: `run`, `join`, their options and the commands. A pull request that breaks it has `!` after its type, such as `feat!:`, and makes a minor release. The hidden modules can change freely.

On Linux x86-64, CI also builds C++ Tippecanoe 2.82.0 and compares the uncompressed MVT bytes at every coordinate after randomized inserts, moves and deletions. Run `python3 golden/updates.py --tippecanoe /path/to/tippecanoe` against a local build. The test prints the seed, options and edit step before each comparison. Use `--seed 219` to repeat a single seed.

Releases need no one. Each merge updates the release PR, and merging that publishes manby to crates.io, PyPI, the GitHub releases and Homebrew.

CRAN is the exception, as its maintainer submits each version. Once a release is out, `python3 r/tools/cran.py` makes the source package with manby and its crates vendored, `R CMD check --as-cran` checks it, and it goes in at [CRAN's submission page](https://cran.r-project.org/submit.html), with `r/cran-comments.md`.
