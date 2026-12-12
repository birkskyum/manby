//! Stream GeoJSON without keeping an input-sized Vec. Parallel reads must
//! preserve tippecanoe's peculiar segment boundaries (and generated IDs).
use super::*;
use std::io::{BufReader, Write};
use tippecanoe::errors::EXIT_WRITE;

#[derive(Default)]
struct Window {
    buf: Vec<u8>,
    spill: Option<std::fs::File>,
    len: usize,
}

impl Window {
    fn append(&mut self, bytes: &[u8], limit: usize, dir: &str) -> crate::Result<()> {
        let error = |e| Error::new(EXIT_WRITE, format!("{dir}: buffering GeoJSON: {e}"));
        self.len += bytes.len();
        if self.spill.is_none() && self.len > limit {
            let mut f = crate::mem::create_unlinked(std::path::Path::new(dir), "input")
                .map_err(|m| Error::new(EXIT_OPEN, m))?;
            f.write_all(&self.buf).map_err(error)?;
            crate::profile::temporary(self.buf.len());
            self.buf.clear();
            self.spill = Some(f);
        }
        if let Some(f) = &mut self.spill {
            f.write_all(bytes).map_err(error)?;
            crate::profile::temporary(bytes.len());
        } else {
            self.buf.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn take(&mut self) -> crate::Result<Data> {
        self.len = 0;
        match self.spill.take() {
            // SAFETY: the unlinked scratch file is private and never written again.
            Some(f) => unsafe { memmap2::Mmap::map(&f) }
                .map(Data::Map)
                .map_err(|e| Error::new(EXIT_MEMORY, format!("mapping GeoJSON: {e}"))),
            None => Ok(Data::Owned(std::mem::take(&mut self.buf))),
        }
    }
}

#[derive(Default)]
struct Boundary {
    depth: usize,
    quoted: bool,
    escape: bool,
}

impl Boundary {
    fn newline(&mut self, b: u8) -> bool {
        if self.quoted {
            if self.escape {
                self.escape = false;
            } else if b == b'\\' {
                self.escape = true;
            } else if b == b'"' {
                self.quoted = false;
            }
        } else {
            match b {
                b'"' => self.quoted = true,
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                b'\n' if self.depth == 0 => return true,
                _ => {}
            }
        }
        false
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read(
    input: &mut dyn Read,
    reading: &geojson::Reading<'_>,
    layers: &[String],
    parts: &mut Parts,
    overall: &mut i64,
    once: &mut HashSet<&'static str>,
    stderr: &mut Vec<u8>,
) -> crate::Result<()> {
    let o = reading.cfg.o;
    let cpus = o.tippecanoe_cpus.max(1);
    let limit = (o.memory_budget() / 8).clamp(1 << 20, 16 << 20) as usize;
    let fail =
        |e: std::io::Error| Error::new(EXIT_READ, format!("{}: {}", reading.fname, os_message(&e)));
    let mut prefix = Vec::with_capacity(2);
    input.take(2).read_to_end(&mut prefix).map_err(fail)?;
    let compressed = prefix == [0x1f, 0x8b];
    let source = BufReader::with_capacity(128 << 10, prefix.as_slice().chain(input));
    let mut reader: Box<dyn Read + '_> = if compressed {
        Box::new(flate2::bufread::MultiGzDecoder::new(source))
    } else {
        Box::new(source)
    };
    let mut block = vec![0u8; 128 << 10];
    let mut window = Window::default();
    let mut boundary = Boundary::default();
    // Recognize a collection only after its header has been validated by the
    // normal GeoJSON parser. Split at array commas between whole objects.
    // For an unusual header or one large object, keep using the spill file.
    let mut collection = false;
    let mut previous = 0;
    let mut first = true;
    let mut sep = if o.read_parallel { b'\n' } else { 0 };
    let mut line = 0;
    let mut end_line = 0i32;
    let mut found = 0;
    let mut stopped = false;
    let progress = PhaseProgress::from_options(o);
    loop {
        o.check_memory()?;
        let n = match reader.read(&mut block) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) if compressed => {
                return Err(Error::new(
                    EXIT_READ,
                    format!("{}: Error reading compressed data", reading.fname),
                ));
            }
            other => other.map_err(fail)?,
        };
        if first && n > 0 {
            if block[0] == 0x1e {
                sep = 0x1e;
            }
            first = false;
        }
        let mut start = 0;
        while start < n || (n == 0 && (window.len > 0 || first)) {
            let mut end = start;
            let mut complete = n == 0;
            let mut split_array = false;
            while end < n {
                let b = block[end];
                end += 1;
                let pos = window.len + end - start;
                complete = if sep == 0 {
                    end_line = end_line.saturating_add(i32::from(b == b'\n'));
                    let newline = boundary.newline(b);
                    if !boundary.quoted && !b.is_ascii_whitespace() {
                        if boundary.depth < 2 {
                            collection = false;
                        } else if b == b'[' && boundary.depth == 2 && pos <= 65536 {
                            let mut shell = window.buf.clone();
                            shell.extend_from_slice(&block[start..end]);
                            shell.extend_from_slice(b"]}");
                            collection = geojson::find_feature_collection(&shell, reading)
                                .is_some_and(|fc| fc.array_start == pos);
                        } else if collection
                            && boundary.depth == 2
                            && b == b','
                            && previous == b'}'
                            && pos >= limit / 2
                        {
                            // Require the next item so a trailing comma still
                            // reaches the parser. At a read boundary just wait
                            // for the following complete feature.
                            split_array = block[end..n].iter().find(|b| !b.is_ascii_whitespace())
                                == Some(&b'{');
                        }
                        previous = b;
                    }
                    (newline && pos >= limit / 2) || split_array
                } else {
                    pos > 10_000_000 && pos.is_multiple_of(2000) && b == sep
                };
                if complete {
                    break;
                }
            }
            window.append(
                &block[start..end - usize::from(split_array)],
                limit,
                &o.tmpdir,
            )?;
            if split_array {
                window.append(b"]}", limit, &o.tmpdir)?;
            }
            start = end;
            if !complete {
                break;
            }
            first = false;
            let data = window.take()?;
            if split_array {
                window.append(
                    br#"{"type":"FeatureCollection","features":["#,
                    limit,
                    &o.tmpdir,
                )?;
            }
            let len = data.len();
            let units = if sep != 0 {
                let segs = segments(&data, 0, len, cpus, sep);
                (0..cpus)
                    .map(|i| Unit {
                        start: segs[i],
                        end: segs[i + 1],
                        seq_base: *overall + segs[i] as i64,
                        segment: true,
                        reader: i as u16,
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![Unit {
                    start: 0,
                    end: len,
                    seq_base: *overall,
                    segment: false,
                    reader: 0,
                }]
            };
            let mut consumer = UnitConsumer::new(
                parts,
                &units,
                o.max_tilestats_sample_values,
                reading.fname,
                stderr,
                once,
            );
            consumer.line_base = line;
            consumer.found_base = found;
            read_units(
                &data,
                matches!(data, Data::Map(_)),
                &units,
                if sep == 0 { b'\n' } else { sep },
                reading,
                layers,
                o.thread_count(),
                &progress,
                &mut consumer,
            )?;
            if sep == 0 {
                line = end_line;
                found += consumer.found;
                stopped = consumer.stopped;
            }
            let accepted = consumer.finish();
            *overall += if sep == 0 { accepted } else { len as i64 };
            if stopped {
                break;
            }
        }
        if n == 0 || stopped {
            break;
        }
    }
    progress.finish();
    Ok(())
}
