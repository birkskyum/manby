//! Versioned, reusable projected inputs and the optional per-pass tile cache.
//! Each mutation holds an IMMEDIATE transaction from validation to publication.
//! Closing a connection on error rolls back the feature edits and cache writes.
use crate::{Error, Options, Result, ingest, options, sink::staged::Stage};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use tippecanoe::errors::EXIT_ARGS;
use xxhash_rust::xxh3::Xxh3;

const VERSION: &str = concat!("manby-store-1/", env!("CARGO_PKG_VERSION"));
pub(crate) const USAGE: &str = "Usage:
  manby prepare -o data.manby [tiling options] input.geojsonl
  manby build data.manby -o output.pmtiles [--shard I/N] [-f]
  manby --updatable -o output.pmtiles [tiling options] input.geojsonl
  manby update output.pmtiles changes.geojsonl
Updatable features need unique unsigned integer IDs. Use geometry:null to delete an ID.";

pub(crate) struct Build {
    pub db: Mutex<Connection>,
    pub layer: String,
    pub staged: Option<options::Output>,
    pub snapshot: Option<crate::tiler::cache::Snapshot>,
    pub recipe_hash: u128,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

pub(crate) fn invalid(e: impl std::fmt::Display) -> Error {
    Error::new(EXIT_ARGS, format!("manby: {e}"))
}

// The recipe is data in a file supplied by the caller. Never replay arbitrary
// argv (in particular output paths, filters, plugins, or commands) from it.
fn safe(arg: &str) -> bool {
    if let Some((key, value)) = arg.split_once('=') {
        return !value.is_empty()
            && matches!(
                key,
                "--layer"
                    | "--name"
                    | "--maximum-zoom"
                    | "--minimum-zoom"
                    | "--drop-rate"
                    | "--base-zoom"
                    | "--buffer"
                    | "--maximum-tile-features"
                    | "--maximum-tile-bytes"
                    | "--full-detail"
                    | "--low-detail"
                    | "--minimum-detail"
                    | "--tile-format"
                    | "--mlt-profile"
                    | "--compression"
                    | "--extend-zooms-if-still-dropping-maximum"
            );
    }
    matches!(
        arg,
        "--drop-densest-as-needed"
            | "--drop-smallest-as-needed"
            | "--drop-fraction-as-needed"
            | "--coalesce-densest-as-needed"
            | "--extend-zooms-if-still-dropping"
            | "--as-needed-per-tile"
            | "--no-tile-compression"
            | "--no-feature-limit"
            | "--no-tile-size-limit"
    )
}

#[derive(Default)]
struct Args {
    paths: Vec<String>,
    output: Option<String>,
    recipe: Vec<String>,
    runtime: Vec<String>,
    force: bool,
    quiet: bool,
}

impl Args {
    fn parse(input: &[String], build: bool) -> Result<Self> {
        let mut a = Self::default();
        let mut it = input.iter();
        while let Some(arg) = it.next() {
            let mut next = || {
                it.next()
                    .cloned()
                    .ok_or_else(|| invalid(format!("{arg} needs a value")))
            };
            match arg.as_str() {
                "--" => {
                    a.paths.extend(it.cloned());
                    break;
                }
                "-q" | "--quiet" => a.quiet = true,
                "-f" | "--force" => a.force = true,
                "--profile" => a.runtime.push(arg.clone()),
                "-o" | "--output" => a.output = Some(next()?),
                s if s.starts_with("--output=") => a.output = Some(s[9..].to_owned()),
                s if s.starts_with("-o") => a.output = Some(s[2..].to_owned()),
                s if !s.starts_with('-') || s == "-" => a.paths.push(arg.clone()),
                s if safe(s) => a.recipe.push(arg.clone()),
                s if s.starts_with("--") => {
                    let (key, value) = match s.split_once('=') {
                        Some((k, v)) => (k, v.to_owned()),
                        None => (s, next()?),
                    };
                    let flag = format!("{key}={value}");
                    if matches!(key, "--memory-budget" | "--threads")
                        || (build && matches!(key, "--shard" | "--shard-zoom"))
                    {
                        a.runtime.push(flag);
                    } else if safe(&flag) {
                        a.recipe.push(flag);
                    } else {
                        return Err(invalid(format!("unsupported feature store option {key}")));
                    }
                }
                _ => {
                    let key = match arg.as_bytes()[1] {
                        b'l' => "layer",
                        b'n' => "name",
                        b'z' => "maximum-zoom",
                        b'Z' => "minimum-zoom",
                        b'r' => "drop-rate",
                        b'B' => "base-zoom",
                        b'b' => "buffer",
                        b'O' => "maximum-tile-features",
                        b'M' => "maximum-tile-bytes",
                        b'd' => "full-detail",
                        b'D' => "low-detail",
                        b'm' => "minimum-detail",
                        _ => {
                            return Err(invalid(format!("unsupported feature store option {arg}")));
                        }
                    };
                    let value = if arg.len() == 2 {
                        next()?
                    } else {
                        arg[2..].to_owned()
                    };
                    a.recipe.push(format!("--{key}={value}"));
                }
            }
        }
        Ok(a)
    }
    fn options(&self, output: &str, recipe: &[String]) -> Result<Options> {
        if !recipe.iter().all(|s| safe(s)) {
            return Err(invalid("invalid feature store recipe"));
        }
        let mut argv = vec!["manby".into(), format!("--output={output}")];
        argv.extend_from_slice(recipe);
        argv.extend_from_slice(&self.runtime);
        if self.quiet {
            argv.push("-q".into());
        }
        let mut o = options::parse_args(&argv)?;
        o.force = self.force;
        Ok(o)
    }
}

fn digest(path: &str) -> Result<Vec<u8>> {
    let mut f = File::open(path).map_err(|e| invalid(format!("{path}: {e}")))?;
    let mut h = Xxh3::new();
    let mut buf = vec![0; 256 << 10];
    loop {
        let n = f.read(&mut buf).map_err(invalid)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.digest128().to_le_bytes().to_vec())
}

// Validate the envelope without allocating a second copy of the geometry.
// A missing geometry must never be interpreted as an explicit deletion.
#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    geometry: &'a RawValue,
}

fn edit(
    db: &Connection,
    path: &str,
    o: &Options,
    layer: &str,
    changes: bool,
    require_id: bool,
) -> Result<()> {
    let mut resolved = o.clone();
    resolved.resolve()?;
    options::set_tippecanoe_globals(&resolved, resolved.cluster_maxzoom);
    let cfg = ingest::serialize::Config::new(&resolved);
    let reader: Box<dyn BufRead> = if path == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(BufReader::new(
            File::open(path).map_err(|e| invalid(format!("{path}: {e}")))?,
        ))
    };
    let insert = if changes {
        "INSERT INTO features(id,record) VALUES(?,?)
         ON CONFLICT(id) DO UPDATE SET record=excluded.record"
    } else {
        "INSERT INTO features(id,record) VALUES(?,?)"
    };
    let mut put = db.prepare(insert).map_err(invalid)?;
    let mut remove = db
        .prepare("DELETE FROM features WHERE id=?")
        .map_err(invalid)?;
    for (n, line) in reader.lines().enumerate() {
        let err = |msg: String| invalid(format!("{path}:{}: {msg}", n + 1));
        let line = line.map_err(|e| err(e.to_string()))?;
        if line.trim().is_empty() {
            continue;
        }
        let row: Envelope<'_> = serde_json::from_str(&line).map_err(|e| err(e.to_string()))?;
        if row.kind != "Feature" {
            return Err(err("expected one GeoJSON Feature per line".into()));
        }
        let id = if require_id {
            let id = row
                .id
                .and_then(|v| v.get().parse::<u64>().ok())
                .ok_or_else(|| err("expected an unsigned integer feature id".into()))?;
            Some(id.to_string())
        } else {
            None
        };
        if changes && row.geometry.get() == "null" {
            if remove.execute([&id]).map_err(invalid)? == 0 {
                return Err(err("cannot delete unknown feature id".into()));
            }
        } else {
            let record = ingest::prepared::project(line.as_bytes(), &cfg, layer)
                .map_err(|e| err(e.message))?;
            put.execute(params![id, record])
                .map_err(|e| err(e.to_string()))?;
        }
    }
    if !db
        .query_row("SELECT EXISTS(SELECT 1 FROM features)", [], |r| {
            r.get::<_, bool>(0)
        })
        .map_err(invalid)?
    {
        return Err(invalid("a tileset needs at least one feature"));
    }
    Ok(())
}

fn archive(path: &str) -> Result<()> {
    if !path.ends_with(".pmtiles") && !path.ends_with(".mbtiles") {
        return Err(invalid("expected a .pmtiles or .mbtiles output"));
    }
    Ok(())
}

pub(crate) fn command(argv: &[String]) -> Result<bool> {
    let cmd = argv[1].as_str();
    if argv.iter().any(|s| s == "--help" || s == "-h") {
        println!("{USAGE}");
        return Ok(false);
    }
    let prepare = cmd == "prepare";
    let build = cmd == "build";
    let changes = cmd == "update";
    let mut input = argv[if prepare || build || changes { 2 } else { 1 }..].to_vec();
    if !prepare && !build && !changes {
        input.remove(
            input
                .iter()
                .position(|s| s == "--updatable")
                .ok_or_else(|| invalid(USAGE))?,
        );
    }
    let mut args = Args::parse(&input, build)?;
    if args.paths.len() != if changes { 2 } else { 1 }
        || (changes && args.output.is_some())
        || ((changes || build) && !args.recipe.is_empty())
    {
        return Err(invalid(USAGE));
    }
    if changes {
        args.output = Some(args.paths[0].clone());
        args.force = true;
    }
    let output = args.output.as_deref().ok_or_else(|| invalid(USAGE))?;
    if !prepare {
        archive(output)?;
    }
    let path = if prepare {
        output.to_owned()
    } else if build {
        args.paths[0].clone()
    } else {
        format!("{output}.manby")
    };
    let src = args.paths.last().unwrap();
    if output == src
        || path == *src && !build
        || (Path::new(output).exists()
            && std::fs::canonicalize(output).ok() == std::fs::canonicalize(src).ok())
    {
        return Err(invalid("input and output paths must differ"));
    }
    let mut profile = args
        .runtime
        .iter()
        .any(|a| a == "--profile")
        .then(crate::profile::Profile::new);
    let creating = !build && !changes;
    let (db, stage, o, layer, recipe) = if creating {
        if Path::new(&path).exists() {
            return Err(invalid(format!("{path}: feature store already exists")));
        }
        if !prepare && !args.force && Path::new(output).exists() {
            return Err(invalid(format!("{output} already exists")));
        }
        let o = args.options(output, &args.recipe)?;
        let layer = o
            .layer_name
            .clone()
            .unwrap_or_else(|| ingest::layer_name_for(src, output, 0));
        let stage = Stage::new(Path::new(&path))?;
        let db = Connection::open(&stage.path).map_err(invalid)?;
        db.execute_batch(
            "BEGIN IMMEDIATE;
            CREATE TABLE meta(version TEXT NOT NULL, layer TEXT NOT NULL,
                              recipe TEXT NOT NULL, digest BLOB);
            CREATE TABLE features(seq INTEGER PRIMARY KEY, id TEXT UNIQUE, record BLOB NOT NULL);
            CREATE TABLE cache(z INTEGER, x INTEGER, y INTEGER, pass INTEGER,
                               fingerprint BLOB, header BLOB, payload BLOB,
                               PRIMARY KEY(z,x,y,pass)) WITHOUT ROWID;",
        )
        .map_err(invalid)?;
        db.execute(
            "INSERT INTO meta VALUES (?,?,?,NULL)",
            params![
                VERSION,
                layer,
                serde_json::to_string(&args.recipe).map_err(invalid)?
            ],
        )
        .map_err(invalid)?;
        (db, Some(stage), o, layer, args.recipe)
    } else {
        let flags = if build {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let db = Connection::open_with_flags(&path, flags)
            .map_err(|e| invalid(format!("{path}: {e}")))?;
        db.execute_batch(if build { "BEGIN" } else { "BEGIN IMMEDIATE" })
            .map_err(invalid)?;
        let (version, layer, recipe, hash): (String, String, String, Option<Vec<u8>>) = db
            .query_row("SELECT version,layer,recipe,digest FROM meta", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(invalid)?;
        if version != VERSION {
            return Err(invalid(format!(
                "incompatible store {version}, expected {VERSION}"
            )));
        }
        if changes && hash != Some(digest(output)?) {
            return Err(invalid(
                "archive and feature store do not match, refusing update",
            ));
        }
        let recipe: Vec<String> = serde_json::from_str(&recipe).map_err(invalid)?;
        let o = args.options(output, &recipe)?;
        (db, None, o, layer, recipe)
    };
    // The archive must stay untouched until the writer, checksum and
    // SQLite commit have all succeeded. Preserve its real name in metadata.
    let (publication, staged) = if prepare || build {
        (None, None)
    } else {
        let (stage, dest) = crate::sink::staged::archive(output, &o.output)?;
        (Some(stage), Some(dest))
    };
    if !build {
        edit(&db, src, &o, &layer, changes, !prepare)?;
        if let Some(p) = &mut profile {
            p.mark("prepare");
        }
    }
    let snapshot = if changes {
        let snapshot =
            crate::tiler::cache::Snapshot::load(&db, o.memory_budget()).map_err(invalid)?;
        if let Some(p) = &mut profile {
            p.mark("cache");
        }
        snapshot
    } else {
        Some(Default::default())
    };
    let b = Build {
        snapshot,
        db: Mutex::new(db),
        layer,
        staged,
        recipe_hash: xxhash_rust::xxh3::xxh3_128(&serde_json::to_vec(&recipe).map_err(invalid)?),
        hits: AtomicU64::new(0),
        misses: AtomicU64::new(0),
    };
    let (features, tiles) = if prepare {
        let count: i64 =
            b.db.lock()
                .unwrap()
                .query_row("SELECT count(*) FROM features", [], |r| r.get(0))
                .map_err(invalid)?;
        (count as u64, 0)
    } else {
        let s = crate::run_inner(&o, Some(&b), &mut profile)?;
        if let Some(out) = &b.staged {
            let hash = digest(out.path().unwrap())?;
            b.db.lock()
                .unwrap()
                .execute("UPDATE meta SET digest=?", [hash])
                .map_err(invalid)?;
        }
        (s.features, s.tiles)
    };
    let db = b.db.into_inner().unwrap();
    db.execute_batch("COMMIT").map_err(invalid)?;
    db.close().map_err(|(_, e)| invalid(e))?;
    if let Some(stage) = stage {
        stage.publish()?;
    }
    // SQLite and the archive cannot be renamed as a pair. A crash here
    // leaves a digest mismatch, which the next update refuses to apply.
    if let Some(stage) = publication {
        stage.publish()?;
    }
    let counts = (b.hits.load(Relaxed), b.misses.load(Relaxed));
    if changes && !args.quiet {
        eprintln!("Tile passes reused {}, rebuilt {}", counts.0, counts.1);
    }
    if let Some(p) = profile {
        p.finish(features, tiles, b.staged.is_some().then_some(counts));
    }
    Ok(false)
}
