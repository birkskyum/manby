//! Opt-in per-run diagnostics. Like the memory budget, process counters are
//! meaningful for one build at a time.
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

static WRITES: AtomicU64 = AtomicU64::new(0);
static PASSES: AtomicU64 = AtomicU64::new(0);
static RETRIES: AtomicU64 = AtomicU64::new(0);
pub fn temporary(n: usize) {
    WRITES.fetch_add(n as u64, Relaxed);
}
pub fn zoom_retry() {
    PASSES.fetch_add(1, Relaxed);
}
pub fn tile_retry() {
    RETRIES.fetch_add(1, Relaxed);
}

fn faults() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: getrusage fills a writable rusage on success.
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        unsafe {
            if libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) == 0 {
                return Some(r.assume_init().ru_majflt as u64);
            }
        }
    }
    None
}

pub struct Profile {
    start: Instant,
    last: Instant,
    writes: u64,
    faults: Option<u64>,
    retries: u64,
    passes: u64,
    phases: Vec<Value>,
}

impl Profile {
    pub fn new() -> Self {
        let start = Instant::now();
        Self {
            start,
            last: start,
            writes: WRITES.load(Relaxed),
            faults: faults(),
            retries: RETRIES.load(Relaxed),
            passes: PASSES.load(Relaxed),
            phases: Vec::new(),
        }
    }
    pub fn mark(&mut self, phase: &str) {
        let now = Instant::now();
        let writes = WRITES.load(Relaxed);
        let current = faults();
        self.phases.push(
            json!({"phase":phase,"seconds":(now-self.last).as_secs_f64(),
            "temp_write_bytes":writes-self.writes,"rss_bytes":crate::mem::resident(),
            "major_faults":current.zip(self.faults).map(|(a,b)|a.saturating_sub(b))}),
        );
        self.last = now;
        self.writes = writes;
        self.faults = current;
    }
    pub fn finish(mut self, features: u64, tiles: u64, cache: Option<(u64, u64, u64)>) {
        self.mark("publish");
        let writes: u64 = self
            .phases
            .iter()
            .filter_map(|p| p["temp_write_bytes"].as_u64())
            .sum();
        let major: Option<u64> = self.phases.iter().map(|p| p["major_faults"].as_u64()).sum();
        let mut data = json!({
            "seconds": self.start.elapsed().as_secs_f64(),
            "features": features,
            "tiles": tiles,
            "peak_rss_bytes": crate::mem::peak_resident(),
            "major_faults": major,
            "temp_write_bytes": writes,
            "zoom_retries": PASSES.load(Relaxed)-self.passes,
            "tile_retries": RETRIES.load(Relaxed)-self.retries,
            "phases": self.phases,
        });
        if let Some((hits, misses, branches)) = cache {
            data["branches_reused"] = branches.into();
            data["tile_passes_reused"] = hits.into();
            data["tile_passes_rebuilt"] = misses.into();
        }
        eprintln!("{}", json!({"profile":data}));
    }
}
