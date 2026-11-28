//! tippecanoe's progress indicator: `  42.3%  z/x/y  \r` on standard error
//! as the tiles are made, or `{"progress":42.3}` lines with `-u`.

use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How the tiling reports how far it has got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    /// Nothing, as with `-q` or `-Q`, and by default from the library.
    #[default]
    Off,
    /// tippecanoe's line, rewritten in place: `  42.3%  12/2048/1361  \r`.
    Line,
    /// `-u`: a JSON object per line, `{"progress":42.3}`.
    Json,
}

impl Progress {
    /// The progress style chosen by CLI options (`-q`, `-Q`, `-u`).
    pub(crate) fn from_options(o: &crate::options::Options) -> Progress {
        if o.json_progress {
            Progress::Json
        } else if o.quiet || o.quiet_progress {
            Progress::Off
        } else {
            Progress::Line
        }
    }
}

/// Writes the progress as it rises, by tenths of a percent, at most once per
/// `-U` interval.
pub(super) struct Reporter {
    style: Progress,
    interval: Duration,
    last: Option<Instant>,
    shown: f64,
    wrote_line: bool,
}

impl Reporter {
    pub fn new(style: Progress, interval: f64) -> Reporter {
        Reporter {
            style,
            interval: Duration::try_from_secs_f64(interval.max(0.0)).unwrap_or(Duration::MAX),
            last: None,
            shown: 0.0,
            wrote_line: false,
        }
    }

    pub fn enabled(&self) -> bool {
        self.style != Progress::Off
    }

    /// Reports `progress`, a share from 0 to 1, having just made tile
    /// `z/x/y`. It is shown floored to a tenth of a percent, as tippecanoe
    /// shows it, and only when that has risen.
    pub fn report(&mut self, progress: f64, z: i32, x: u32, y: u32) {
        if !self.enabled() {
            return;
        }
        let percent = (progress.clamp(0.0, 1.0) * 1000.0).floor() / 10.0;
        if percent < self.shown + 0.1 {
            return;
        }
        if !self.interval.is_zero() {
            let now = Instant::now();
            if self
                .last
                .is_some_and(|t| now.duration_since(t) < self.interval)
            {
                return;
            }
            self.last = Some(now);
        }
        self.shown = percent;
        let mut err = std::io::stderr().lock();
        let _ = match self.style {
            Progress::Line => {
                self.wrote_line = true;
                write!(err, "  {:3.1}%  {}/{}/{}  \r", percent, z, x, y)
            }
            Progress::Json => writeln!(err, "{{\"progress\":{:3.1}}}", percent),
            Progress::Off => Ok(()),
        };
        let _ = err.flush();
    }

    /// Blanks the line once the tiling is over, so that what is printed next
    /// starts on a clean line.
    pub fn finish(&mut self) {
        if self.wrote_line {
            eprint!("{:40}\r", "");
            self.wrote_line = false;
        }
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.finish();
    }
}

struct PhaseState {
    last: Option<Instant>,
    phase: String,
    shown_tenth: i32,
    max_width: usize,
    wrote_line: bool,
}

/// Thread-safe progress line for phases outside tile-by-tile tiling
/// (reading, ordering, finalizing large zoom levels, writing PMTiles).
/// Silent unless `style == Progress::Line` so `-q`, `-Q`, and `-u`
/// (which keeps tippecanoe's monotonic JSON tiling lines) stay clean.
pub(crate) struct PhaseProgress {
    enabled: bool,
    interval: Duration,
    state: Mutex<PhaseState>,
}

impl PhaseProgress {
    pub fn new(style: Progress, interval: f64) -> PhaseProgress {
        PhaseProgress {
            enabled: style == Progress::Line,
            interval: Duration::try_from_secs_f64(interval.max(0.0)).unwrap_or(Duration::MAX),
            state: Mutex::new(PhaseState {
                last: None,
                phase: String::new(),
                shown_tenth: -1,
                max_width: 0,
                wrote_line: false,
            }),
        }
    }

    pub fn from_options(o: &crate::options::Options) -> PhaseProgress {
        PhaseProgress::new(Progress::from_options(o), o.progress_interval)
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Shows a status message for an indeterminate phase (e.g. sorting).
    pub fn message(&self, msg: &str) {
        if !self.enabled {
            return;
        }
        let mut s = self.state.lock().unwrap();
        let mut err = std::io::stderr().lock();
        self.write_message_to(&mut s, msg, &mut err);
    }

    /// Shows percentage progress (`0.0..=1.0`) for `label`, rising by tenths
    /// of a percent and skipping if another worker is currently writing.
    pub fn percent(&self, label: &str, share: f64) {
        if !self.enabled {
            return;
        }
        let Ok(mut s) = self.state.try_lock() else {
            return;
        };
        let mut err = std::io::stderr().lock();
        self.write_percent_to(&mut s, label, share, &mut err);
    }

    /// Blanks the line once the phase is over so later output starts clean.
    pub fn finish(&self) {
        if !self.enabled {
            return;
        }
        let mut s = self.state.lock().unwrap();
        let mut err = std::io::stderr().lock();
        self.finish_to(&mut s, &mut err);
    }

    fn interval_allows(&self, s: &mut PhaseState) -> bool {
        if self.interval.is_zero() {
            return true;
        }
        let now = Instant::now();
        if s.last
            .is_some_and(|t| now.duration_since(t) < self.interval)
        {
            return false;
        }
        s.last = Some(now);
        true
    }

    fn write_line_to(s: &mut PhaseState, text: &str, out: &mut impl Write) {
        s.max_width = s.max_width.max(text.len());
        let pad = s.max_width.saturating_sub(text.len());
        s.wrote_line = true;
        let _ = write!(out, "{}{:pad$}\r", text, "", pad = pad);
        let _ = out.flush();
    }

    fn write_message_to(&self, s: &mut PhaseState, msg: &str, out: &mut impl Write) {
        if s.phase == msg || !self.interval_allows(s) {
            return;
        }
        s.phase.clear();
        s.phase.push_str(msg);
        s.shown_tenth = -1;
        let line = format!("  {}  ", msg);
        Self::write_line_to(s, &line, out);
    }

    fn write_percent_to(&self, s: &mut PhaseState, label: &str, share: f64, out: &mut impl Write) {
        let tenth = (share.clamp(0.0, 1.0) * 1000.0).floor() as i32;
        if s.phase != label {
            s.phase.clear();
            s.phase.push_str(label);
            s.shown_tenth = -1;
        }
        if tenth <= s.shown_tenth || tenth == 0 {
            return;
        }
        if !self.interval_allows(s) {
            return;
        }
        s.shown_tenth = tenth;
        let line = format!("  {}  {:3.1}%  ", label, tenth as f64 / 10.0);
        Self::write_line_to(s, &line, out);
    }

    fn finish_to(&self, s: &mut PhaseState, out: &mut impl Write) {
        if s.wrote_line {
            let width = s.max_width.max(40);
            let _ = write!(out, "{:width$}\r", "", width = width);
            let _ = out.flush();
            s.wrote_line = false;
            s.max_width = 0;
            s.phase.clear();
            s.shown_tenth = -1;
        }
    }
}

impl Drop for PhaseProgress {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rises_by_tenths() {
        let mut r = Reporter::new(Progress::Json, 0.0);
        r.report(0.1234, 3, 1, 2);
        assert_eq!(r.shown, 12.3);
        // the same tenth, or less, is not shown again
        r.report(0.1239, 3, 1, 2);
        r.report(0.05, 3, 1, 2);
        assert_eq!(r.shown, 12.3);
        r.report(2.0, 3, 1, 2);
        assert_eq!(r.shown, 100.0);
    }

    #[test]
    fn interval() {
        let mut r = Reporter::new(Progress::Json, 3600.0);
        r.report(0.1, 0, 0, 0);
        r.report(0.5, 0, 0, 0);
        assert_eq!(r.shown, 10.0);
    }

    #[test]
    fn off() {
        let mut r = Reporter::new(Progress::Off, 0.0);
        r.report(0.5, 0, 0, 0);
        assert_eq!(r.shown, 0.0);
        assert!(!r.enabled());
    }

    #[test]
    fn phase_progress_respects_flags_and_blanks_cleanly() {
        let mut o = crate::Options::default();
        assert_eq!(Progress::from_options(&o), Progress::Line);
        assert!(PhaseProgress::from_options(&o).enabled());

        o.quiet = true;
        assert_eq!(Progress::from_options(&o), Progress::Off);
        assert!(!PhaseProgress::from_options(&o).enabled());

        o.quiet = false;
        o.quiet_progress = true;
        assert_eq!(Progress::from_options(&o), Progress::Off);
        assert!(!PhaseProgress::from_options(&o).enabled());

        o.quiet_progress = false;
        o.json_progress = true;
        assert_eq!(Progress::from_options(&o), Progress::Json);
        assert!(!PhaseProgress::from_options(&o).enabled());

        let p = PhaseProgress::new(Progress::Line, 0.0);
        let mut out = Vec::new();
        {
            let mut s = p.state.lock().unwrap();
            p.write_percent_to(&mut s, "Reading", 0.123, &mut out);
            // Same tenth does not emit again.
            let len1 = out.len();
            p.write_percent_to(&mut s, "Reading", 0.1234, &mut out);
            assert_eq!(out.len(), len1);
            // Phase switch resets tenth tracking and pads shorter lines.
            p.write_message_to(&mut s, "Sorting features...", &mut out);
            p.write_percent_to(&mut s, "Writing z15", 0.5, &mut out);
            p.finish_to(&mut s, &mut out);
            assert!(!s.wrote_line);
        }
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Reading  12.3%"));
        assert!(text.contains("Sorting features..."));
        assert!(text.contains("Writing z15  50.0%"));
        assert!(text.ends_with('\r'));

        // Interval throttles subsequent writes.
        let throttled = PhaseProgress::new(Progress::Line, 3600.0);
        let mut out = Vec::new();
        {
            let mut s = throttled.state.lock().unwrap();
            throttled.write_percent_to(&mut s, "Reading", 0.1, &mut out);
            let len1 = out.len();
            throttled.write_percent_to(&mut s, "Reading", 0.9, &mut out);
            assert_eq!(out.len(), len1);
            throttled.finish_to(&mut s, &mut out);
        }
    }
}
