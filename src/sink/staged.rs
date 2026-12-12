//! Keep the published archive intact until the writer has closed successfully.
//! The private directory also isolates SQLite's journal and WAL files.
use super::{SinkSettings, TileSink};
use crate::{Error, Result, options::Output};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tippecanoe::errors::{EXIT_OPEN, EXIT_WRITE};
use tippecanoe::mbtiles::Metadata;

pub(crate) struct Stage {
    dir: PathBuf,
    pub path: PathBuf,
    dest: PathBuf,
}

impl Stage {
    pub fn new(dest: &Path) -> Result<Self> {
        static ID: AtomicU64 = AtomicU64::new(0);
        let error = |e| Error::new(EXIT_OPEN, format!("{}: {e}", dest.display()));
        let parent = dest.parent().unwrap_or_else(|| Path::new("."));
        let name = dest
            .file_name()
            .ok_or_else(|| error(std::io::Error::from(std::io::ErrorKind::InvalidInput)))?;
        for _ in 0..100 {
            let dir = parent.join(format!(
                ".manby-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&dir)
            };
            #[cfg(not(unix))]
            let created = fs::create_dir(&dir);
            match created {
                Ok(()) => {
                    return Ok(Self {
                        path: dir.join(name),
                        dir,
                        dest: dest.to_owned(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(error(e)),
            }
        }
        Err(Error::new(
            EXIT_OPEN,
            format!("{}: cannot stage output", dest.display()),
        ))
    }
    pub fn publish(self) -> Result<()> {
        fs::rename(&self.path, &self.dest)
            .map_err(|e| Error::new(EXIT_WRITE, format!("{}: {e}", self.dest.display())))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Replacement {
    sink: Box<dyn TileSink>,
    stage: Stage,
    limit: Option<u64>,
    force: bool,
}

pub(crate) fn archive(path: &str, output: &Output) -> Result<(Stage, Output)> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.is_file()
        && !meta.is_symlink()
    {
        return Err(Error::new(
            EXIT_OPEN,
            format!("{path}: expected a regular archive file"),
        ));
    }
    let stage = Stage::new(Path::new(path))?;
    let name = stage.path.to_string_lossy().into_owned();
    let staged = if matches!(output, Output::Pmtiles(_)) {
        Output::Pmtiles(name)
    } else {
        for suffix in ["-wal", "-shm", "-journal"] {
            if Path::new(&format!("{path}{suffix}")).exists() {
                return Err(Error::new(
                    EXIT_OPEN,
                    format!(
                        "{path}: existing SQLite sidecar {suffix}, close the database before replacing it"
                    ),
                ));
            }
        }
        Output::Mbtiles(name)
    };
    Ok((stage, staged))
}

/// Even a new archive must wait for the memory check after final assembly.
pub(crate) fn checked(
    output: &Output,
    settings: &SinkSettings,
    budget: u64,
) -> Result<Box<dyn TileSink>> {
    let path = match output {
        Output::Pmtiles(path) | Output::Mbtiles(path) if !settings.allow_existing => path,
        _ => {
            return Err(Error::new(
                tippecanoe::errors::EXIT_ARGS,
                "--strict-memory-budget requires an archive output without --allow-existing",
            ));
        }
    };
    if !settings.force && fs::symlink_metadata(path).is_ok() {
        return Err(Error::new(
            tippecanoe::errors::EXIT_EXISTS,
            format!("{path} already exists"),
        ));
    }
    replace(path, output, settings, Some(budget))
}

pub(super) fn replace(
    path: &str,
    output: &Output,
    settings: &SinkSettings,
    limit: Option<u64>,
) -> Result<Box<dyn TileSink>> {
    let (stage, staged) = archive(path, output)?;
    let sink = super::open(
        &staged,
        &SinkSettings {
            force: false,
            ..settings.clone()
        },
    )?;
    Ok(Box::new(Replacement {
        sink,
        stage,
        limit,
        force: settings.force,
    }))
}

impl TileSink for Replacement {
    fn write_tile(&self, z: u8, x: u32, y: u32, data: &[u8]) -> Result<()> {
        if let Some(limit) = self.limit {
            crate::mem::check_peak(limit)?;
        }
        self.sink.write_tile(z, x, y, data)
    }
    fn erase_zoom(&self, z: u8) -> Result<()> {
        self.sink.erase_zoom(z)
    }
    fn prefers_order(&self) -> bool {
        self.sink.prefers_order()
    }
    fn finish(self: Box<Self>, metadata: &Metadata) -> Result<()> {
        self.finish_with(metadata, &[])
    }
    fn finish_with(self: Box<Self>, metadata: &Metadata, extra: &[(String, String)]) -> Result<()> {
        self.sink.finish_with(metadata, extra)?;
        if let Some(limit) = self.limit {
            crate::mem::check_peak(limit)?;
        }
        if self.force {
            self.stage.publish()
        } else {
            // Do not overwrite a file created since the initial existence
            // check. The stage lives in the destination's parent directory.
            fs::hard_link(&self.stage.path, &self.stage.dest)
                .map_err(|e| Error::new(EXIT_WRITE, format!("{}: {e}", self.stage.dest.display())))
        }
    }
    fn replacing(&self) -> bool {
        true
    }
}
