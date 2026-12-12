//! Memory: how much the process uses.

/// The resident set size of the process in bytes, if the platform says.
pub fn resident() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: info is a proc_taskinfo of the size given.
        let n = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                &mut info as *mut _ as *mut libc::c_void,
                size,
            )
        };
        if n == size {
            return Some(info.pti_resident_size);
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
        Some(pages * page)
    }
    #[cfg(windows)]
    {
        process_memory().map(|c| c.WorkingSetSize as u64)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        None
    }
}

/// Process memory in bytes: `total` (RSS plus swap where reported) and
/// `trimmable` (file-backed resident pages that unmapping can release, where
/// reported separately).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryUse {
    pub total: u64,
    pub trimmable: Option<u64>,
}

/// Current process memory use, separating file-backed pages on Linux so the
/// pager knows when untrimmable heap dominates and avoids useless trims.
pub fn memory_use() -> Option<MemoryUse> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/status")
            && let Some(m) = parse_proc_status(&s)
        {
            return Some(m);
        }
        resident().map(|total| MemoryUse {
            total,
            trimmable: None,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        resident().map(|total| MemoryUse {
            total,
            trimmable: None,
        })
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_status(s: &str) -> Option<MemoryUse> {
    let mut rss: Option<u64> = None;
    let mut rss_file: Option<u64> = None;
    let mut rss_shmem: Option<u64> = None;
    let mut swap: u64 = 0;
    for line in s.lines() {
        let parse_kb = |rest: &str| -> Option<u64> {
            rest.split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
                .map(|kb| kb.saturating_mul(1024))
        };
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = parse_kb(rest);
        } else if let Some(rest) = line.strip_prefix("RssFile:") {
            rss_file = parse_kb(rest);
        } else if let Some(rest) = line.strip_prefix("RssShmem:") {
            rss_shmem = parse_kb(rest);
        } else if let Some(rest) = line.strip_prefix("VmSwap:") {
            swap = parse_kb(rest).unwrap_or(0);
        }
    }
    let rss = rss?;
    let trimmable = match (rss_file, rss_shmem) {
        (Some(f), Some(sh)) => Some(f.saturating_add(sh)),
        (Some(f), None) => Some(f),
        (None, Some(sh)) => Some(sh),
        (None, None) => None,
    };
    Some(MemoryUse {
        total: rss.saturating_add(swap),
        trimmable,
    })
}

/// The process's memory counters on Windows.
#[cfg(windows)]
fn process_memory() -> Option<windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the counters are plain data, given their own size as the call requires.
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: c is a PROCESS_MEMORY_COUNTERS of the size given.
    (unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) } != 0).then_some(c)
}

/// Lets the pages of part of a file mapping go: they are read from the file
/// again if they are needed, but no longer count as the process's memory.
pub fn release_mapped(part: &[u8]) {
    let page = tippecanoe::platform::get_page_size() as usize;
    let start = (part.as_ptr() as usize).next_multiple_of(page);
    let end = (part.as_ptr() as usize + part.len()) / page * page;
    if end <= start {
        return;
    }
    let (addr, len) = (start as *mut libc::c_void, end - start);
    // SAFETY: the range lies inside a read-only mapping of a file, whose
    // contents these calls leave as they are.
    unsafe {
        #[cfg(target_os = "macos")]
        libc::msync(addr, len, libc::MS_INVALIDATE);
        #[cfg(all(unix, not(target_os = "macos")))]
        libc::madvise(addr, len, libc::MADV_DONTNEED);
        // Unlocking pages that are not locked takes them out of the
        // process's working set.
        #[cfg(windows)]
        windows_sys::Win32::System::Memory::VirtualUnlock(addr, len);
    }
}

/// The peak resident set size of the process in bytes.
#[cfg(windows)]
pub fn peak_resident() -> Option<u64> {
    process_memory().map(|c| c.PeakWorkingSetSize as u64)
}

/// The peak resident set size of the process in bytes.
#[cfg(unix)]
pub fn peak_resident() -> Option<u64> {
    // SAFETY: rusage is plain data that getrusage fills in.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: ru is a valid rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return None;
    }
    let max = ru.ru_maxrss as u64;
    // bytes on macOS, kilobytes elsewhere
    if cfg!(target_os = "macos") {
        Some(max)
    } else {
        Some(max * 1024)
    }
}

/// The OS high-water mark includes brief spikes between pager samples.
/// Fail closed when it is unavailable. It covers the whole process, so
/// callers wanting a per-job limit should start each job in a fresh process.
pub(crate) fn check_peak(budget: u64) -> crate::Result<()> {
    use tippecanoe::errors::EXIT_MEMORY;
    let peak = peak_resident().ok_or_else(|| {
        Error::new(
            EXIT_MEMORY,
            "--strict-memory-budget requires peak resident memory reporting",
        )
    })?;
    if peak > budget {
        return Err(Error::new(
            EXIT_MEMORY,
            format!(
                "Peak resident memory of {peak} bytes exceeded --memory-budget of {budget} bytes. Increase the budget or reduce the input size."
            ),
        ));
    }
    Ok(())
}

/// Default `--memory-budget`: half of the memory available at start
/// (respecting Linux cgroup limits), capped at half of physical memory,
/// or a quarter of physical memory if availability cannot be read.
pub fn default_memory_budget() -> u64 {
    const FLOOR: u64 = 256 << 20;
    let total = tippecanoe::platform::calc_memsize() as u64;
    let (avail, limit) = available_memory(total);
    let cap = limit / 2;
    let raw = match avail {
        Some(a) => (a / 2).min(cap),
        None => limit / 4,
    };
    raw.max(FLOOR.min(cap)).max(1)
}

/// `(available, effective_total)` in bytes: memory available without swapping
/// (if the platform reports it) and the effective memory limit (physical RAM,
/// clamped by any Linux cgroup limit).
fn available_memory(total: u64) -> (Option<u64>, u64) {
    #[cfg(target_os = "linux")]
    {
        let host_avail = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| parse_meminfo_available(&s));
        let (cg_avail, cg_limit) = linux_cgroup_memory(total);
        let limit = match cg_limit {
            Some(l) => total.min(l),
            None => total,
        };
        let avail = match (host_avail, cg_avail) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a.min(limit)),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        (avail, limit)
    }
    #[cfg(target_os = "macos")]
    {
        (macos_available_memory(), total)
    }
    #[cfg(windows)]
    {
        (windows_available_memory(), total)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        (None, total)
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_meminfo_available(s: &str) -> Option<u64> {
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_cgroup_stat_field(s: &str, name: &str) -> Option<u64> {
    for line in s.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some(name) {
            return parts.next()?.parse().ok();
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_cgroup_v2_path(s: &str) -> Option<&str> {
    for line in s.lines() {
        if let Some(path) = line.strip_prefix("0::") {
            return Some(path.trim());
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_cgroup_v1_memory_path(s: &str) -> Option<&str> {
    for line in s.lines() {
        let mut parts = line.splitn(3, ':');
        let _id = parts.next()?;
        let controllers = parts.next()?;
        let path = parts.next()?;
        if controllers.split(',').any(|c| c == "memory") {
            return Some(path.trim());
        }
    }
    None
}

/// Effective `(available, limit)` imposed by Linux cgroups, walking ancestor
/// directories so nested systemd slices and container namespaces both work.
#[cfg(target_os = "linux")]
fn linux_cgroup_memory(total: u64) -> (Option<u64>, Option<u64>) {
    let Ok(cgroup) = std::fs::read_to_string("/proc/self/cgroup") else {
        return (None, None);
    };
    let mut min_limit: Option<u64> = None;
    let mut min_avail: Option<u64> = None;

    if let Some(rel) = parse_cgroup_v2_path(&cgroup) {
        let root = Path::new("/sys/fs/cgroup");
        let mut dir = root.join(rel.trim_start_matches('/'));
        loop {
            if let Ok(max_s) = std::fs::read_to_string(dir.join("memory.max"))
                && let Ok(limit) = max_s.trim().parse::<u64>()
                && limit > 0
                && limit < total
            {
                min_limit = Some(min_limit.map_or(limit, |m| m.min(limit)));
                if let Ok(cur_s) = std::fs::read_to_string(dir.join("memory.current"))
                    && let Ok(cur) = cur_s.trim().parse::<u64>()
                {
                    let reclaimable = std::fs::read_to_string(dir.join("memory.stat"))
                        .ok()
                        .and_then(|st| parse_cgroup_stat_field(&st, "inactive_file"))
                        .unwrap_or(0);
                    let used = cur.saturating_sub(reclaimable);
                    let avail = limit.saturating_sub(used);
                    min_avail = Some(min_avail.map_or(avail, |m| m.min(avail)));
                }
            }
            if dir == root || !dir.pop() {
                break;
            }
        }
        return (min_avail, min_limit);
    }

    if let Some(rel) = parse_cgroup_v1_memory_path(&cgroup) {
        let root = Path::new("/sys/fs/cgroup/memory");
        let mut dir = root.join(rel.trim_start_matches('/'));
        loop {
            if let Ok(max_s) = std::fs::read_to_string(dir.join("memory.limit_in_bytes"))
                && let Ok(limit) = max_s.trim().parse::<u64>()
                && limit > 0
                && limit < total
            {
                min_limit = Some(min_limit.map_or(limit, |m| m.min(limit)));
                if let Ok(cur_s) = std::fs::read_to_string(dir.join("memory.usage_in_bytes"))
                    && let Ok(cur) = cur_s.trim().parse::<u64>()
                {
                    let reclaimable = std::fs::read_to_string(dir.join("memory.stat"))
                        .ok()
                        .and_then(|st| parse_cgroup_stat_field(&st, "total_inactive_file"))
                        .unwrap_or(0);
                    let used = cur.saturating_sub(reclaimable);
                    let avail = limit.saturating_sub(used);
                    min_avail = Some(min_avail.map_or(avail, |m| m.min(avail)));
                }
            }
            if dir == root || !dir.pop() {
                break;
            }
        }
    }

    (min_avail, min_limit)
}

#[cfg(target_os = "macos")]
fn macos_available_memory() -> Option<u64> {
    unsafe extern "C" {
        fn mach_host_self() -> libc::mach_port_t;
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
        static mach_task_self_: libc::mach_port_t;
    }
    let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: mach_host_self returns a host port; host_statistics64 fills vm
    // up to count integers; mach_port_deallocate releases the port.
    let kr = unsafe {
        let host = mach_host_self();
        let kr = libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            &mut vm as *mut libc::vm_statistics64 as libc::host_info64_t,
            &mut count,
        );
        mach_port_deallocate(mach_task_self_, host);
        kr
    };
    if kr != libc::KERN_SUCCESS {
        return None;
    }
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page <= 0 {
        return None;
    }
    let pages = u64::from(vm.free_count).saturating_add(u64::from(vm.inactive_count));
    Some(pages.saturating_mul(page as u64))
}

#[cfg(windows)]
fn windows_available_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: MEMORYSTATUSEX is plain data with dwLength set as required.
    let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: ms is a valid MEMORYSTATUSEX with dwLength set.
    (unsafe { GlobalMemoryStatusEx(&mut ms) } != 0).then_some(ms.ullAvailPhys)
}

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use tippecanoe::errors::{EXIT_OPEN, EXIT_READ, EXIT_WRITE};
use tippecanoe::platform::FileAt;

use crate::Error;
use crate::buf::Buf;

/// How many bytes a spool collects in one buffer.
const REGION: usize = 256 << 10;
/// Writers go to one of this many buffers, by thread.
const SPOOL_SHARDS: usize = 16;
/// Regions read back from the file that a spool keeps for the next reads.
const CACHED: usize = 32;
/// Minimum and maximum block sizes to try LZ4 compression on when spilling a
/// region to the temporary file.
const MIN_COMPRESS_LEN: usize = 1024;
const MAX_COMPRESS_LEN: usize = 16 << 20;
const NO_SHARD: u32 = u32::MAX;

static NEXT_SPOOL_SHARD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static THREAD_SPOOL_SHARD: usize = NEXT_SPOOL_SHARD.fetch_add(1, Ordering::Relaxed) % SPOOL_SHARDS;
}

/// How many bytes of data at rest may stay in memory; the rest goes to
/// temporary files.
pub struct Rest {
    used: AtomicU64,
    allowance: u64,
}

impl Rest {
    pub fn new(allowance: usize) -> Arc<Rest> {
        Arc::new(Rest {
            used: AtomicU64::new(0),
            allowance: allowance as u64,
        })
    }

    /// Takes room for `n` bytes, if there is room.
    fn take(&self, n: usize) -> bool {
        let n = n as u64;
        // fetch_update, which Rust 1.100 renamed try_update, a name that
        // manby's oldest Rust doesn't have
        let mut u = self.used.load(Relaxed);
        loop {
            if u + n > self.allowance {
                return false;
            }
            match self.used.compare_exchange_weak(u, u + n, Relaxed, Relaxed) {
                Ok(_) => return true,
                Err(now) => u = now,
            }
        }
    }

    fn give(&self, n: usize) {
        self.used.fetch_sub(n as u64, Relaxed);
    }
}

/// Metadata for one logical region written to the spool's temporary file.
#[derive(Clone, Copy)]
struct Written {
    /// Uncompressed length of the logical region.
    raw_len: usize,
    /// Byte offset in `Spool::file`.
    file_off: u64,
    /// On-disk byte length when LZ4-compressed, or `0` when stored raw.
    compressed_len: usize,
}

/// Data at rest: written once and read back later, kept in memory in large
/// blocks while `Rest` has room and otherwise in an unlinked temporary file,
/// whose pages are in the page cache but not part of the process's memory.
/// Writes are collected per thread into regions; a full region stays in
/// memory or is written out (LZ4-compressed when compressible) in one piece.
pub struct Spool {
    dir: PathBuf,
    rest: Arc<Rest>,
    file: OnceLock<std::result::Result<File, String>>,
    /// Next logical offset returned to callers.
    len: AtomicU64,
    /// Next physical byte offset in `file`.
    file_len: AtomicU64,
    shards: Vec<Mutex<Option<Region>>>,
    /// Full regions in memory, by start.
    kept: RwLock<BTreeMap<u64, Vec<u8>>>,
    kept_bytes: AtomicU64,
    /// Regions in the file, by logical start.
    written: RwLock<BTreeMap<u64, Written>>,
    has_written: AtomicBool,
    cache: RwLock<Vec<(u64, Arc<Vec<u8>>)>>,
    cache_regions: usize,
}

/// A region being filled.
struct Region {
    start: u64,
    buf: Vec<u8>,
}

impl Spool {
    pub fn new(dir: &Path, rest: &Arc<Rest>) -> Arc<Spool> {
        Arc::new(Spool {
            dir: dir.to_path_buf(),
            rest: rest.clone(),
            file: OnceLock::new(),
            len: AtomicU64::new(0),
            file_len: AtomicU64::new(0),
            shards: (0..SPOOL_SHARDS).map(|_| Mutex::new(None)).collect(),
            kept: RwLock::new(BTreeMap::new()),
            kept_bytes: AtomicU64::new(0),
            written: RwLock::new(BTreeMap::new()),
            has_written: AtomicBool::new(false),
            cache: RwLock::new(Vec::new()),
            // Each live zoom has its own spool. Keep its read cache within
            // one rest allowance, including when many zooms overlap.
            cache_regions: (rest.allowance as usize / REGION).clamp(1, CACHED),
        })
    }

    fn file(&self) -> crate::Result<&File> {
        self.file
            .get_or_init(|| create_unlinked(&self.dir, "spool"))
            .as_ref()
            .map_err(|m| Error::new(EXIT_OPEN, m.clone()))
    }

    /// Writes `data` to the temporary file (LZ4-compressed when that saves at
    /// least 12.5%) and publishes it under logical offset `start`.
    fn write_spilled(&self, start: u64, data: &[u8]) -> crate::Result<()> {
        let compressed = if data.len() >= MIN_COMPRESS_LEN && data.len() <= MAX_COMPRESS_LEN {
            let c = lz4_flex::block::compress(data);
            if c.len() < data.len() - (data.len() >> 3) {
                Some(c)
            } else {
                None
            }
        } else {
            None
        };
        let (disk_bytes, compressed_len) = match &compressed {
            Some(c) => (c.as_slice(), c.len()),
            None => (data, 0),
        };
        let file_off = self.file_len.fetch_add(disk_bytes.len() as u64, Relaxed);
        self.file()?
            .write_all_at(disk_bytes, file_off)
            .map_err(|e| Error::new(EXIT_WRITE, format!("{}: {}", self.dir.display(), e)))?;
        crate::profile::temporary(disk_bytes.len());
        self.written.write().unwrap().insert(
            start,
            Written {
                raw_len: data.len(),
                file_off,
                compressed_len,
            },
        );
        self.has_written.store(true, Ordering::Release);
        Ok(())
    }

    /// Keeps a full region in memory if there is room, or writes it out.
    fn retire(&self, start: u64, buf: Vec<u8>) -> crate::Result<()> {
        if self.rest.take(buf.capacity()) {
            let cap = buf.capacity() as u64;
            self.kept.write().unwrap().insert(start, buf);
            self.kept_bytes.fetch_add(cap, Ordering::Release);
            return Ok(());
        }
        self.write_spilled(start, &buf)
    }

    /// Stores `data`, returning where it is.
    pub fn store(self: &Arc<Self>, data: &[u8]) -> crate::Result<Stored> {
        self.store_parts(&[data])
    }

    /// Stores the parts one after the other, returning where they are.
    pub fn store_parts(self: &Arc<Self>, parts: &[&[u8]]) -> crate::Result<Stored> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        if len >= REGION / 4 {
            let at = self.len.fetch_add(len as u64, Relaxed);
            if self.rest.take(len) {
                self.kept.write().unwrap().insert(at, parts.concat());
                self.kept_bytes.fetch_add(len as u64, Ordering::Release);
            } else if len <= MAX_COMPRESS_LEN {
                let mut non_empty = parts.iter().copied().filter(|p| !p.is_empty());
                let first = non_empty.next();
                if let (Some(only), None) = (first, non_empty.next()) {
                    self.write_spilled(at, only)?;
                } else {
                    let joined = parts.concat();
                    self.write_spilled(at, &joined)?;
                }
            } else {
                let file_off = self.file_len.fetch_add(len as u64, Relaxed);
                let mut off = file_off;
                for p in parts {
                    self.file()?.write_all_at(p, off).map_err(|e| {
                        Error::new(EXIT_WRITE, format!("{}: {}", self.dir.display(), e))
                    })?;
                    off += p.len() as u64;
                }
                self.written.write().unwrap().insert(
                    at,
                    Written {
                        raw_len: len,
                        file_off,
                        compressed_len: 0,
                    },
                );
                self.has_written.store(true, Ordering::Release);
            }
            return Ok(Stored::Spooled {
                spool: self.clone(),
                shard: NO_SHARD,
                at,
                len,
            });
        }
        let shard = THREAD_SPOOL_SHARD.with(|&s| s);
        let mut region = self.shards[shard].lock().unwrap();
        if region.as_ref().is_none_or(|r| r.buf.len() + len > REGION) {
            if let Some(r) = region.take() {
                self.retire(r.start, r.buf)?;
            }
            *region = Some(Region {
                start: self.len.fetch_add(REGION as u64, Relaxed),
                buf: Vec::with_capacity(REGION),
            });
        }
        let r = region.as_mut().unwrap();
        let at = r.start + r.buf.len() as u64;
        for p in parts {
            r.buf.extend_from_slice(p);
        }
        Ok(Stored::Spooled {
            spool: self.clone(),
            shard: shard as u32,
            at,
            len,
        })
    }

    fn read_kept(&self, at: u64, out: &mut [u8]) -> bool {
        if self.kept_bytes.load(Ordering::Acquire) == 0 {
            return false;
        }
        let n = out.len() as u64;
        let kept = self.kept.read().unwrap();
        if let Some((&start, buf)) = kept.range(..=at).next_back()
            && at >= start
            && at + n <= start + buf.len() as u64
        {
            let from = (at - start) as usize;
            out.copy_from_slice(&buf[from..from + out.len()]);
            return true;
        }
        false
    }

    fn load_written_region(&self, w: Written) -> crate::Result<Vec<u8>> {
        let file = self.file()?;
        let err =
            |e: std::io::Error| Error::new(EXIT_READ, format!("{}: {}", self.dir.display(), e));
        if w.compressed_len == 0 {
            let mut b = vec![0u8; w.raw_len];
            file.read_exact_at(&mut b, w.file_off).map_err(err)?;
            return Ok(b);
        }
        let mut comp = vec![0u8; w.compressed_len];
        file.read_exact_at(&mut comp, w.file_off).map_err(err)?;
        lz4_flex::block::decompress(&comp, w.raw_len)
            .map_err(|e| Error::new(EXIT_READ, format!("{}: {}", self.dir.display(), e)))
    }

    fn read_written(&self, at: u64, out: &mut [u8], sequential: bool) -> crate::Result<bool> {
        if !self.has_written.load(Ordering::Acquire) {
            return Ok(false);
        }
        let n = out.len() as u64;
        let region = self
            .written
            .read()
            .unwrap()
            .range(..=at)
            .next_back()
            .map(|(&s, &w)| (s, w));
        let Some((start, w)) = region else {
            return Ok(false);
        };
        if at < start || at + n > start + w.raw_len as u64 {
            return Ok(false);
        }
        if out.is_empty() {
            return Ok(true);
        }
        let file = self.file()?;
        let err =
            |e: std::io::Error| Error::new(EXIT_READ, format!("{}: {}", self.dir.display(), e));
        if w.compressed_len == 0 {
            if sequential && out.len() < w.raw_len && w.raw_len <= REGION {
                let cached = self
                    .cache
                    .read()
                    .unwrap()
                    .iter()
                    .find(|(s, _)| *s == start)
                    .map(|(_, b)| b.clone());
                let buf = match cached {
                    Some(b) => b,
                    None => {
                        let b = Arc::new(self.load_written_region(w)?);
                        let mut cache = self.cache.write().unwrap();
                        if let Some((_, existing)) = cache.iter().find(|(s, _)| *s == start) {
                            existing.clone()
                        } else {
                            if cache.len() >= self.cache_regions {
                                cache.remove(0);
                            }
                            cache.push((start, b.clone()));
                            b
                        }
                    }
                };
                let from = (at - start) as usize;
                out.copy_from_slice(&buf[from..from + out.len()]);
            } else {
                file.read_exact_at(out, w.file_off + (at - start))
                    .map_err(err)?;
            }
            return Ok(true);
        }

        // Whole-region read of a compressed block (such as a streamed child
        // chunk): decompress directly into `out` without extra copies.
        if at == start && out.len() == w.raw_len {
            let mut comp = vec![0u8; w.compressed_len];
            file.read_exact_at(&mut comp, w.file_off).map_err(err)?;
            let got = lz4_flex::block::decompress_into(&comp, out)
                .map_err(|e| Error::new(EXIT_READ, format!("{}: {}", self.dir.display(), e)))?;
            if got != w.raw_len {
                return Err(Error::new(
                    EXIT_READ,
                    format!("{}: truncated compressed spool region", self.dir.display()),
                ));
            }
            return Ok(true);
        }

        if w.raw_len <= REGION {
            let cached = self
                .cache
                .read()
                .unwrap()
                .iter()
                .find(|(s, _)| *s == start)
                .map(|(_, b)| b.clone());
            let buf = match cached {
                Some(b) => b,
                None => {
                    let b = Arc::new(self.load_written_region(w)?);
                    let mut cache = self.cache.write().unwrap();
                    if let Some((_, existing)) = cache.iter().find(|(s, _)| *s == start) {
                        existing.clone()
                    } else {
                        if cache.len() >= self.cache_regions {
                            cache.remove(0);
                        }
                        cache.push((start, b.clone()));
                        b
                    }
                }
            };
            let from = (at - start) as usize;
            out.copy_from_slice(&buf[from..from + out.len()]);
        } else {
            let b = self.load_written_region(w)?;
            let from = (at - start) as usize;
            out.copy_from_slice(&b[from..from + out.len()]);
        }
        Ok(true)
    }

    /// Reads `out.len()` bytes from `at`. With `sequential`, a region read
    /// from the file is kept for the reads that follow, for a reader that
    /// goes through the data in about the order it was written.
    fn read(&self, shard: u32, at: u64, out: &mut [u8], sequential: bool) -> crate::Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        // Retired regions stay in `kept` or `written` forever, so check them
        // under shared read locks before contending on the active writer shard.
        if self.read_kept(at, out) || self.read_written(at, out, sequential)? {
            return Ok(());
        }
        let n = out.len() as u64;
        if let Some(region) = self.shards.get(shard as usize) {
            let region = region.lock().unwrap();
            if let Some(r) = region.as_ref()
                && at >= r.start
                && at + n <= r.start + r.buf.len() as u64
            {
                let from = (at - r.start) as usize;
                out.copy_from_slice(&r.buf[from..from + out.len()]);
                return Ok(());
            }
        }
        // If a concurrent `retire` just moved the region out of `shards[shard]`,
        // releasing `region` guarantees it is now published in `kept` or `written`.
        if self.read_kept(at, out) || self.read_written(at, out, sequential)? {
            return Ok(());
        }
        Err(Error::new(
            EXIT_READ,
            format!("{}: spool region at {} not found", self.dir.display(), at),
        ))
    }

    /// A reader that holds the last region it touched, for scanning many
    /// items of this spool in offset order without contending on `cache`.
    pub fn reader(&self) -> SpoolReader<'_> {
        SpoolReader {
            spool: self,
            region_start: 0,
            buf: Vec::new(),
            scratch: Vec::new(),
        }
    }
}

/// Cursor over a [`Spool`] that caches the single region it last read, so
/// offset-ordered reads touch each file region at most once.
pub struct SpoolReader<'a> {
    spool: &'a Spool,
    region_start: u64,
    buf: Vec<u8>,
    scratch: Vec<u8>,
}

impl SpoolReader<'_> {
    /// Returns the `len` bytes stored at `at` (written via `shard`).
    pub fn read_slice(&mut self, shard: u32, at: u64, len: usize) -> crate::Result<&[u8]> {
        if len == 0 {
            return Ok(&[]);
        }
        if self.scratch.capacity() > REGION {
            self.scratch = Vec::new();
        }
        let n = len as u64;
        let within = |start: u64, rlen: usize| at >= start && at + n <= start + rlen as u64;
        if within(self.region_start, self.buf.len()) {
            let from = (at - self.region_start) as usize;
            return Ok(&self.buf[from..from + len]);
        }
        if let Some(region) = self.spool.shards.get(shard as usize) {
            let region = region.lock().unwrap();
            if let Some(r) = region.as_ref()
                && within(r.start, r.buf.len())
            {
                self.buf.clear();
                self.buf.extend_from_slice(&r.buf);
                self.region_start = r.start;
                let from = (at - self.region_start) as usize;
                return Ok(&self.buf[from..from + len]);
            }
        }
        {
            let kept = self.spool.kept.read().unwrap();
            if let Some((&start, buf)) = kept.range(..=at).next_back()
                && within(start, buf.len())
            {
                if buf.len() <= REGION {
                    self.buf.clear();
                    self.buf.extend_from_slice(buf);
                    self.region_start = start;
                    let from = (at - self.region_start) as usize;
                    return Ok(&self.buf[from..from + len]);
                }
                let from = (at - start) as usize;
                self.scratch.clear();
                self.scratch.extend_from_slice(&buf[from..from + len]);
                return Ok(&self.scratch);
            }
        }
        let region = self
            .spool
            .written
            .read()
            .unwrap()
            .range(..=at)
            .next_back()
            .map(|(&s, &w)| (s, w));
        let file = self.spool.file()?;
        let err = |e: std::io::Error| {
            Error::new(EXIT_READ, format!("{}: {}", self.spool.dir.display(), e))
        };
        let Some((start, w)) = region else {
            return Err(Error::new(
                EXIT_READ,
                format!(
                    "{}: spool region at {} not found",
                    self.spool.dir.display(),
                    at
                ),
            ));
        };
        if !within(start, w.raw_len) {
            return Err(Error::new(
                EXIT_READ,
                format!(
                    "{}: spool read at {}..{} out of region {}..{}",
                    self.spool.dir.display(),
                    at,
                    at + n,
                    start,
                    start + w.raw_len as u64
                ),
            ));
        }
        let from = (at - start) as usize;
        if w.compressed_len == 0 {
            if w.raw_len <= REGION {
                self.buf.resize(w.raw_len, 0);
                file.read_exact_at(&mut self.buf, w.file_off).map_err(err)?;
                self.region_start = start;
                Ok(&self.buf[from..from + len])
            } else {
                self.scratch.resize(len, 0);
                file.read_exact_at(&mut self.scratch, w.file_off + from as u64)
                    .map_err(err)?;
                Ok(&self.scratch)
            }
        } else if w.raw_len <= REGION {
            self.scratch.resize(w.compressed_len, 0);
            file.read_exact_at(&mut self.scratch, w.file_off)
                .map_err(err)?;
            self.buf.resize(w.raw_len, 0);
            let got =
                lz4_flex::block::decompress_into(&self.scratch, &mut self.buf).map_err(|e| {
                    Error::new(EXIT_READ, format!("{}: {}", self.spool.dir.display(), e))
                })?;
            if got != w.raw_len {
                return Err(Error::new(
                    EXIT_READ,
                    format!(
                        "{}: truncated compressed spool region",
                        self.spool.dir.display()
                    ),
                ));
            }
            self.region_start = start;
            Ok(&self.buf[from..from + len])
        } else {
            let mut comp = vec![0u8; w.compressed_len];
            file.read_exact_at(&mut comp, w.file_off).map_err(err)?;
            self.scratch.resize(w.raw_len, 0);
            let got = lz4_flex::block::decompress_into(&comp, &mut self.scratch).map_err(|e| {
                Error::new(EXIT_READ, format!("{}: {}", self.spool.dir.display(), e))
            })?;
            if got != w.raw_len {
                return Err(Error::new(
                    EXIT_READ,
                    format!(
                        "{}: truncated compressed spool region",
                        self.spool.dir.display()
                    ),
                ));
            }
            Ok(&self.scratch[from..from + len])
        }
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        self.rest.give(self.kept_bytes.load(Relaxed) as usize);
    }
}

/// Bytes in memory, or stored in a spool.
pub enum Stored {
    Mem(Buf<u8>),
    Spooled {
        spool: Arc<Spool>,
        /// The buffer it went through, if any.
        shard: u32,
        at: u64,
        len: usize,
    },
}

/// Where some stored bytes are in a spool that their holder knows:
/// `Stored::Spooled` without the spool, for records kept by the million.
#[derive(Clone, Copy, Debug, Default)]
pub struct Place {
    pub at: u64,
    pub len: u64,
    pub shard: u32,
}

impl Place {
    /// The bytes from `skip` on, as stored bytes of `spool`.
    pub fn stored(&self, spool: &Arc<Spool>, skip: u64) -> Stored {
        debug_assert!(skip <= self.len);
        Stored::Spooled {
            spool: spool.clone(),
            shard: self.shard,
            at: self.at + skip,
            len: (self.len - skip) as usize,
        }
    }

    /// Reads `out.len()` bytes from the start.
    pub fn read(&self, spool: &Spool, out: &mut [u8]) -> crate::Result<()> {
        debug_assert!(out.len() as u64 <= self.len);
        spool.read(self.shard, self.at, out, false)
    }

    /// Reads the bytes from `skip` on into `out`, reusing its allocation.
    pub fn read_into(&self, spool: &Spool, skip: u64, out: &mut Vec<u8>) -> crate::Result<()> {
        debug_assert!(skip <= self.len);
        let len = (self.len - skip) as usize;
        out.resize(len, 0);
        if len > 0 {
            spool.read(self.shard, self.at + skip, out, false)?;
        }
        Ok(())
    }

    /// The shard in a byte, for records that keep places by the million.
    pub fn shard_byte(&self) -> u8 {
        if self.shard == NO_SHARD {
            u8::MAX
        } else {
            debug_assert!((self.shard as usize) < SPOOL_SHARDS);
            self.shard as u8
        }
    }

    /// The place with the shard from `shard_byte`.
    pub fn with_shard_byte(at: u64, len: u64, shard: u8) -> Place {
        Place {
            at,
            len,
            shard: if shard == u8::MAX {
                NO_SHARD
            } else {
                shard as u32
            },
        }
    }
}

impl Stored {
    /// Where the bytes are, if they are in `spool`.
    pub fn place_in(&self, spool: &Arc<Spool>) -> Option<Place> {
        match self {
            Stored::Spooled {
                spool: s,
                shard,
                at,
                len,
            } if Arc::ptr_eq(s, spool) => Some(Place {
                at: *at,
                len: *len as u64,
                shard: *shard,
            }),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Stored::Mem(v) => v.len(),
            Stored::Spooled { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn load(&self) -> crate::Result<Loaded<'_>> {
        self.load1(false)
    }

    /// `load`, for a reader that goes through a spool in about the order it
    /// was written.
    pub fn load_sequential(&self) -> crate::Result<Loaded<'_>> {
        self.load1(true)
    }

    fn load1(&self, sequential: bool) -> crate::Result<Loaded<'_>> {
        match self {
            Stored::Mem(v) => Ok(Loaded::Borrowed(v)),
            Stored::Spooled {
                spool,
                shard,
                at,
                len,
            } => {
                let mut out = Buf::with_capacity(*len);
                out.resize(*len, 0u8);
                spool.read(*shard, *at, &mut out, sequential)?;
                Ok(Loaded::Owned(out))
            }
        }
    }
}

/// Stored bytes at hand.
pub enum Loaded<'a> {
    Borrowed(&'a [u8]),
    Owned(Buf<u8>),
}

impl std::ops::Deref for Loaded<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Loaded::Borrowed(b) => b,
            Loaded::Owned(b) => b,
        }
    }
}

/// Creates a file in `dir` and unlinks it at once, as tippecanoe does with
/// its temporary files, so that it goes away however the process ends.
pub fn create_unlinked(dir: &Path, what: &str) -> std::result::Result<File, String> {
    for attempt in 0..100u32 {
        let name = dir.join(format!(
            "manby-{}-{}-{}-{}",
            what,
            std::process::id(),
            attempt,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&name)
        {
            Ok(f) => {
                let _ = std::fs::remove_file(&name);
                return Ok(f);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {}", name.display(), e)),
        }
    }
    Err(format!("{}: cannot create a temporary file", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_meminfo_and_cgroup() {
        let meminfo = "MemTotal:       16384000 kB\nMemFree:         2000000 kB\nMemAvailable:    9123456 kB\n";
        assert_eq!(parse_meminfo_available(meminfo), Some(9123456 * 1024));
        assert_eq!(parse_meminfo_available("MemTotal: 100 kB\n"), None);

        assert_eq!(
            parse_cgroup_v2_path("0::/user.slice/foo\n"),
            Some("/user.slice/foo")
        );
        assert_eq!(parse_cgroup_v2_path("0::/\n"), Some("/"));
        assert_eq!(parse_cgroup_v2_path("2:memory:/docker/abc\n"), None);

        assert_eq!(
            parse_cgroup_v1_memory_path("1:cpu:/a\n2:memory:/docker/abc\n"),
            Some("/docker/abc")
        );
        assert_eq!(
            parse_cgroup_v1_memory_path("2:cpu,memory:/kubepods/p1\n"),
            Some("/kubepods/p1")
        );
        assert_eq!(
            parse_cgroup_stat_field("anon 100\nfile 500\ninactive_file 400\n", "inactive_file"),
            Some(400)
        );
    }

    #[test]
    fn default_budget_is_bounded() {
        let total = tippecanoe::platform::calc_memsize() as u64;
        let (avail, limit) = available_memory(total);
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(avail.is_some());
        }
        let budget = default_memory_budget();
        assert!(budget > 0);
        assert!(budget <= limit / 2);
    }

    #[test]
    fn spool_reader_reads_kept_written_shard_and_large_items() {
        let dir = std::env::temp_dir();
        // Allowance large enough for one kept region (256 KiB), forcing later
        // regions and large items to spill to the temporary file.
        let rest = Rest::new(REGION);
        let spool = Spool::new(&dir, &rest);

        let mut expected: Vec<(Place, Vec<u8>)> = Vec::new();
        // 1. Small items spanning kept, written, and active shard regions.
        for i in 0..800u32 {
            let data: Vec<u8> = (0..(500 + (i % 400) as usize))
                .map(|j| ((i as usize + j) % 251) as u8)
                .collect();
            let place = spool.store(&data).unwrap().place_in(&spool).unwrap();
            expected.push((place, data));
        }
        // 2. Empty item.
        let empty_place = spool.store(&[]).unwrap().place_in(&spool).unwrap();
        expected.push((empty_place, Vec::new()));
        // 3. Large item (>= REGION / 4) that bypasses shards.
        let large: Vec<u8> = (0..(REGION + 1234)).map(|j| (j % 251) as u8).collect();
        let large_place = spool.store(&large).unwrap().place_in(&spool).unwrap();
        expected.push((large_place, large));

        expected.sort_by_key(|(p, _)| p.at);
        let mut reader = spool.reader();
        for (place, want) in &expected {
            let got = reader
                .read_slice(place.shard, place.at, place.len as usize)
                .unwrap();
            assert_eq!(got, want.as_slice());
        }
        // Also verify Place::read_into with a non-zero skip.
        let mut scratch = Vec::new();
        for (place, want) in &expected {
            let skip = (want.len() / 3) as u64;
            place.read_into(&spool, skip, &mut scratch).unwrap();
            assert_eq!(scratch.as_slice(), &want[skip as usize..]);
        }
    }

    #[test]
    fn spool_compresses_compressible_spilled_blocks_and_preserves_bytes() {
        let dir = std::env::temp_dir();
        // Force every spilled region to disk.
        let rest = Rest::new(0);
        let spool = Spool::new(&dir, &rest);

        // Compressible large block (like varint/delta child inputs).
        let mut compressible = Vec::with_capacity(REGION);
        for i in 0..(REGION / 8) {
            compressible.extend_from_slice(&(i as u32).to_le_bytes());
            compressible.extend_from_slice(&[0x01, 0x02, 0x00, 0x00]);
        }
        // Incompressible block (pseudo-random bytes, like gzipped tiles).
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut incompressible = Vec::with_capacity(REGION / 2);
        for _ in 0..(REGION / 16) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            incompressible.extend_from_slice(&state.to_le_bytes());
        }

        let p_comp = spool
            .store(&compressible)
            .unwrap()
            .place_in(&spool)
            .unwrap();
        let p_raw = spool
            .store(&incompressible)
            .unwrap()
            .place_in(&spool)
            .unwrap();

        assert!(
            spool.file_len.load(Relaxed) < spool.len.load(Relaxed),
            "compressible block should shrink on disk: file_len={} len={}",
            spool.file_len.load(Relaxed),
            spool.len.load(Relaxed)
        );

        let mut got = Vec::new();
        p_comp.read_into(&spool, 0, &mut got).unwrap();
        assert_eq!(got, compressible);
        p_comp.read_into(&spool, 1234, &mut got).unwrap();
        assert_eq!(got.as_slice(), &compressible[1234..]);
        p_raw.read_into(&spool, 0, &mut got).unwrap();
        assert_eq!(got, incompressible);

        let mut reader = spool.reader();
        assert_eq!(
            reader
                .read_slice(p_comp.shard, p_comp.at + 500, 1000)
                .unwrap(),
            &compressible[500..1500]
        );
        assert_eq!(
            reader.read_slice(p_raw.shard, p_raw.at + 100, 500).unwrap(),
            &incompressible[100..600]
        );
    }
}
