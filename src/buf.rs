//! Vectors whose storage may be a temporary file.
//!
//! A run has a memory budget. Large vectors take heap memory until together
//! they hold an eighth of it; past that, a new large vector's storage is a
//! region of an unlinked temporary file, mapped into memory, whose pages
//! the operating system may write out and drop. Whenever the process's
//! resident memory nears the budget, a pager thread maps file regions
//! afresh: that takes their pages out of the process's memory, while the
//! page cache keeps them for the next use as long as the machine has room.
//! Windows can't map a region afresh in place, so there the pager takes the
//! pages out of the process's working set instead, which ends the same way.

use std::alloc::Layout;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::File;
use std::marker::PhantomData;
use std::mem::{ManuallyDrop, MaybeUninit, needs_drop, size_of};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Instant;

/// Thousands of short columns can otherwise stay on the heap until the
/// merge, especially when Arrow batches are split into many segments.
fn spill_threshold(budget: u64) -> usize {
    (budget / 8192).clamp(4 << 10, 64 << 10) as usize
}

/// Maximum untrimmable heap held by large `Buf`s before new/settled buffers
/// spill to the pager file. Keeps small runs entirely on heap while avoiding
/// multi-GB untrimmable `RssAnon` pinning on 32–64 GiB hosts.
const HEAP_CAP_MAX: u64 = 256 << 20;
/// Maximum slice per `pwrite` call when writing buffers sequentially to the
/// pager file.
#[cfg(unix)]
const PWRITE_CHUNK: usize = 16 << 20;
/// File regions are multiples of this.
const GRANULE: usize = 1 << 16;
/// Maximum slice trimmed in one `madvise`/`mmap` step so giant multi-GB
/// buffers (`store.features`, `store.attrs`, `store.geometry`) are swept
/// round-robin instead of evicting the entire hot working set at once.
const TRIM_CHUNK: usize = 32 << 20;
/// At small budgets a single pass through sparse attributes can fault
/// in most of the remaining headroom between two normal pager ticks.
const SMALL_BUDGET: u64 = 256 << 20;
/// Pause after a full trim sweep that could not bring memory under budget,
/// so workers do not serialize on useless trims when untrimmable heap dominates.
const COOLDOWN_US: u64 = 50_000;
const COOLDOWN_STUCK_US: u64 = 100_000;
/// Shorter backoff when file-backed pages are still heavily resident and
/// workers are actively refaulting them past budget.
const COOLDOWN_ACTIVE_US: u64 = 10_000;

struct Pager {
    budget: AtomicU64,
    /// Whether any file storage is mapped, for a check without the lock.
    mapping: AtomicBool,
    /// Heap bytes held by vectors at or above the spill threshold.
    heap: AtomicU64,
    trims: AtomicU64,
    /// Coalesce memory samples from workers, independently of trim backoff.
    sample_after_us: AtomicU64,
    state: Mutex<PagerState>,
    started: Once,
}

static EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_us() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// A sweep can be expensive when most of the working set is on the heap.
/// Pause repeated sweeps only while memory stays near the same level. New
/// faults can bring hundreds of MiB back into RAM during a single backoff.
#[derive(Clone, Copy)]
struct TrimBackoff {
    until_us: u64,
    bytes: u64,
}

impl TrimBackoff {
    fn active(self, now: u64, bytes: u64, budget: u64) -> bool {
        now < self.until_us
            && bytes.abs_diff(self.bytes) < (budget / 32).min(16 << 20)
            && (bytes < budget) == (self.bytes < budget)
    }
}

struct PagerState {
    dir: Option<PathBuf>,
    file: Option<Arc<File>>,
    failed: bool,
    /// The file's end: regions are never reused, and freed ones become holes.
    next: u64,
    /// Mapped regions by address: their offset in the file and length.
    regions: BTreeMap<usize, (u64, usize)>,
    /// Where the next trim starts: region address and byte offset within it.
    cursor: usize,
    cursor_off: usize,
    mapped: u64,
    backoff: Option<TrimBackoff>,
}

static PAGER: Pager = Pager {
    budget: AtomicU64::new(u64::MAX),
    mapping: AtomicBool::new(false),
    heap: AtomicU64::new(0),
    trims: AtomicU64::new(0),
    sample_after_us: AtomicU64::new(0),
    state: Mutex::new(PagerState {
        dir: None,
        file: None,
        failed: false,
        next: 0,
        regions: BTreeMap::new(),
        cursor: 0,
        cursor_off: 0,
        mapped: 0,
        backoff: None,
    }),
    started: Once::new(),
};

/// Sets the memory budget in bytes, and the directory for the file that
/// holds what does not fit. Without a budget nothing goes to a file.
pub fn set_budget(budget: u64, dir: &Path) {
    let mut state = PAGER.state.lock().unwrap();
    state.dir = Some(dir.to_path_buf());
    state.backoff = None;
    PAGER.budget.store(budget, Relaxed);
    PAGER.sample_after_us.store(0, Relaxed);
}

/// The active memory budget in bytes (`u64::MAX` when unbounded).
pub fn budget() -> u64 {
    PAGER.budget.load(Relaxed)
}

/// What the file holds and how often the pager took its pages out of
/// memory: mapped bytes, and trims.
pub fn file_use() -> (u64, u64) {
    (
        PAGER.state.lock().unwrap().mapped,
        PAGER.trims.load(Relaxed),
    )
}

/// Whether anything has gone to the file.
pub fn spilling() -> bool {
    PAGER.mapping.load(Relaxed)
}

thread_local! {
    /// Whether this thread's vectors stay on the heap for now (`on_heap`).
    static ON_HEAP: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with the vectors this thread grows kept on the heap, whatever
/// the budget, for work that builds vectors a little at a time and then
/// settles them (`Buf::settle`): growing a vector in the file maps, copies
/// and unmaps a region at every doubling, under the pager's lock, which is
/// many times slower when threads do it at once.
pub fn on_heap<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ON_HEAP.set(self.0);
        }
    }
    let _restore = Restore(ON_HEAP.replace(true));
    f()
}

fn place_in_file(bytes: usize) -> bool {
    let budget = PAGER.budget.load(Relaxed);
    let heap_cap = (budget / 8).min(HEAP_CAP_MAX);
    !cfg!(target_family = "wasm")
        && bytes >= spill_threshold(budget)
        && budget != u64::MAX
        && PAGER.heap.load(Relaxed) + bytes as u64 > heap_cap
        && !ON_HEAP.get()
}

/// Reserves a contiguous `[off, off + aligned)` range in the pager file
/// without mapping it yet, so callers can populate it sequentially via `pwrite`
/// outside the pager lock (zero `page_mkwrite` faults and zero `RssFile`
/// charge until read).
fn file_reserve(bytes: usize) -> Option<(Arc<File>, u64, usize)> {
    let len = bytes.next_multiple_of(GRANULE);
    let mut s = PAGER.state.lock().unwrap();
    if s.failed {
        return None;
    }
    if s.file.is_none() {
        let dir = s
            .dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(tippecanoe::platform::default_tmpdir()));
        match crate::mem::create_unlinked(&dir, "memory") {
            Ok(f) => s.file = Some(Arc::new(f)),
            Err(e) => {
                eprintln!("Warning: keeping everything in memory: {}", e);
                s.failed = true;
                return None;
            }
        }
        PAGER.started.call_once(|| {
            std::thread::spawn(pager);
        });
    }
    let off = s.next;
    let file = s.file.as_ref().unwrap().clone();
    if let Err(e) = file.set_len(off + len as u64) {
        eprintln!("Warning: keeping everything in memory: {}", e);
        s.failed = true;
        return None;
    }
    s.next += len as u64;
    Some((file, off, len))
}

fn file_abort_reserve(file: &File, off: u64, len: usize, err: &str) {
    eprintln!("Warning: keeping everything in memory: {}", err);
    punch_hole(file, off, len);
    PAGER.state.lock().unwrap().failed = true;
}

fn file_finish_map(file: &File, off: u64, len: usize) -> Option<NonNull<u8>> {
    let p = map_region(file, off, len)?;
    let mut s = PAGER.state.lock().unwrap();
    s.mapped += len as u64;
    s.regions.insert(p as usize, (off, len));
    PAGER.mapping.store(true, Relaxed);
    NonNull::new(p as *mut u8)
}

fn map_error(len: usize) -> String {
    format!(
        "failed to map {} bytes of temporary file ({})",
        len,
        std::io::Error::last_os_error()
    )
}

#[cfg(unix)]
unsafe fn write_raw_at(
    file: &File,
    mut off: u64,
    mut ptr: *const u8,
    mut len: usize,
) -> std::io::Result<()> {
    let fd = file.as_raw_fd();
    while len > 0 {
        let chunk = len.min(PWRITE_CHUNK);
        // SAFETY: caller guarantees `ptr..ptr + len` is readable memory; passing
        // a raw pointer to `pwrite(2)` avoids creating `&[u8]` over struct padding.
        let n = unsafe { libc::pwrite(fd, ptr as *const libc::c_void, chunk, off as libc::off_t) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "pwrite returned 0",
            ));
        }
        let written = n as usize;
        crate::profile::temporary(written);
        // SAFETY: `written <= chunk <= len`.
        ptr = unsafe { ptr.add(written) };
        off += written as u64;
        len -= written;
    }
    Ok(())
}

#[cfg(unix)]
unsafe fn read_raw_at(
    file: &File,
    mut off: u64,
    mut ptr: *mut u8,
    mut len: usize,
) -> std::io::Result<()> {
    let fd = file.as_raw_fd();
    while len > 0 {
        let chunk = len.min(PWRITE_CHUNK);
        // SAFETY: caller guarantees `ptr..ptr + len` is writable memory.
        let n = unsafe { libc::pread(fd, ptr as *mut libc::c_void, chunk, off as libc::off_t) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "pread returned 0",
            ));
        }
        let read = n as usize;
        // SAFETY: `read <= chunk <= len`.
        ptr = unsafe { ptr.add(read) };
        off += read as u64;
        len -= read;
    }
    Ok(())
}

fn file_alloc(bytes: usize) -> Option<NonNull<u8>> {
    let (file, off, len) = file_reserve(bytes)?;
    let p = file_finish_map(&file, off, len);
    if p.is_none() {
        file_abort_reserve(&file, off, len, &map_error(len));
    }
    p
}

#[cfg(unix)]
unsafe fn file_alloc_from(
    cap_bytes: usize,
    src_ptr: *const u8,
    init_bytes: usize,
) -> Option<NonNull<u8>> {
    let (file, off, len) = file_reserve(cap_bytes)?;
    // SAFETY: forwarded from caller.
    if let Err(e) = unsafe { write_raw_at(&file, off, src_ptr, init_bytes) } {
        file_abort_reserve(&file, off, len, &e.to_string());
        return None;
    }
    let p = file_finish_map(&file, off, len);
    if p.is_none() {
        file_abort_reserve(&file, off, len, &map_error(len));
    }
    p
}

fn file_free(p: *mut u8) {
    let mut s = PAGER.state.lock().unwrap();
    let Some((off, len)) = s.regions.remove(&(p as usize)) else {
        return;
    };
    if s.cursor == p as usize {
        s.cursor_off = 0;
    }
    s.mapped -= len as u64;
    unmap_region(p, len);
    if let Some(f) = &s.file {
        punch_hole(f, off, len);
    }
}

/// A new shared, writable mapping of a range of the file, which exists.
#[cfg(unix)]
fn map_region(file: &File, off: u64, len: usize) -> Option<*mut libc::c_void> {
    // SAFETY: a new shared mapping of a range of the file, which now exists.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            off as libc::off_t,
        )
    };
    (p != libc::MAP_FAILED).then_some(p)
}

/// A view of a range of the file. `off` is a multiple of `GRANULE`, which is
/// Windows' allocation granularity.
#[cfg(windows)]
fn map_region(file: &File, off: u64, len: usize) -> Option<*mut libc::c_void> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
    };
    let end = off + len as u64;
    // SAFETY: a mapping of the open file, as large as the file now is.
    let m = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READWRITE,
            (end >> 32) as u32,
            end as u32,
            std::ptr::null(),
        )
    };
    if m.is_null() {
        return None;
    }
    // SAFETY: a view of a range inside the mapping, which the view keeps
    // alive after its handle is closed.
    let v = unsafe { MapViewOfFile(m, FILE_MAP_ALL_ACCESS, (off >> 32) as u32, off as u32, len) };
    // SAFETY: the handle was opened above.
    unsafe { CloseHandle(m) };
    (!v.Value.is_null()).then_some(v.Value)
}

fn unmap_region(p: *mut u8, len: usize) {
    // SAFETY: the region was mapped by file_alloc and nothing uses it now.
    #[cfg(unix)]
    unsafe {
        libc::munmap(p as *mut libc::c_void, len)
    };
    // SAFETY: as above.
    #[cfg(windows)]
    unsafe {
        let _ = len;
        windows_sys::Win32::System::Memory::UnmapViewOfFile(
            windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: p as _ },
        )
    };
}

/// Gives the disk space of a range of the file back.
fn punch_hole(f: &File, off: u64, len: usize) {
    #[cfg(target_os = "macos")]
    {
        let arg = libc::fpunchhole_t {
            fp_flags: 0,
            reserved: 0,
            fp_offset: off as libc::off_t,
            fp_length: len as libc::off_t,
        };
        // SAFETY: arg is the fpunchhole_t that F_PUNCHHOLE takes.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_PUNCHHOLE, &arg) };
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: fallocate on an open file descriptor.
        unsafe {
            libc::fallocate(
                f.as_raw_fd(),
                libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                off as libc::off_t,
                len as libc::off_t,
            )
        };
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = (f, off, len);
}

fn pager() {
    loop {
        let interval = if budget() < SMALL_BUDGET && PAGER.mapping.load(Relaxed) {
            200
        } else {
            2_000
        };
        std::thread::sleep(std::time::Duration::from_micros(interval));
        relieve();
    }
}

/// Long scans over mapped features can outrun the background pager.
/// Check at the same cadence as the tile reader, keeping the hot loop cheap.
#[inline]
pub(crate) fn scan_checkpoint(scanned: usize) {
    if scanned.is_multiple_of(128) && (scanned.is_multiple_of(4096) || budget() < SMALL_BUDGET) {
        relieve();
    }
}

/// Takes pages of the file storage out of memory if resident memory is
/// near the budget, until it reaches the lower target. Give small budgets extra
/// headroom, and have workers wait for an ongoing sweep sooner.
pub fn relieve() {
    if !PAGER.mapping.load(Relaxed) {
        return;
    }
    let now = now_us();
    if now < PAGER.sample_after_us.load(Relaxed) {
        return;
    }
    let budget = PAGER.budget.load(Relaxed);
    let Some(m) = crate::mem::memory_use() else {
        return;
    };
    // A parallel scan can fault in tens of MiB between the pager's ticks.
    // With less headroom, let worker checkpoints sample more frequently.
    let small = budget < SMALL_BUDGET;
    let sample_us = if small {
        (budget / (4 << 20)).clamp(16, 64)
    } else {
        (budget / (512 << 10)).min(2_000)
    };
    let (trigger, target) = if small {
        (budget / 16 * 9, budget / 8 * 3)
    } else {
        (budget / 4 * 3, budget / 2)
    };
    let trimmable_floor = (budget / 16).min(16 << 20);
    let needs_trim = |m: crate::mem::MemoryUse| {
        m.total > trigger && m.trimmable.is_none_or(|f| f > trimmable_floor)
    };
    if !needs_trim(m) {
        PAGER.sample_after_us.store(now + sample_us, Relaxed);
        return;
    }
    let state = if small || m.total > budget / 8 * 7 {
        Some(PAGER.state.lock().unwrap())
    } else {
        PAGER.state.try_lock().ok()
    };
    if let Some(mut s) = state {
        let now = now_us();
        if now < PAGER.sample_after_us.load(Relaxed) {
            return;
        }
        let Some(before) = crate::mem::memory_use() else {
            return;
        };
        if !needs_trim(before)
            || s.backoff
                .is_some_and(|b| b.active(now, before.total, budget))
        {
            PAGER
                .sample_after_us
                .store(now + sample_us.min(1_000), Relaxed);
            return;
        }
        s.backoff = None;
        let reached_target = trim_locked(&mut s, target, trimmable_floor);
        if !reached_target
            && let Some(after) = crate::mem::memory_use()
            && needs_trim(after)
        {
            let freed = before.total.saturating_sub(after.total);
            let pause = if after.trimmable.is_some_and(|f| f > budget / 4) {
                COOLDOWN_ACTIVE_US
            } else if freed < (4 << 20) {
                COOLDOWN_STUCK_US
            } else {
                COOLDOWN_US
            };
            s.backoff = Some(TrimBackoff {
                until_us: now_us() + pause,
                bytes: before.total.min(after.total),
            });
        }
    }
}

/// Takes the pages of all the file storage out of the process's memory.
pub fn trim() {
    trim_locked(&mut PAGER.state.lock().unwrap(), 0, 0);
}

fn trim_slice(f: &File, addr: usize, off: u64, len: usize) {
    // SAFETY: the range lies inside a live shared mapping of the file; on Linux
    // MADV_DONTNEED drops the PTEs under a read mmap_lock while keeping the
    // file's pages intact, and on other Unixes MAP_FIXED replaces the slice
    // with the same file range (both `addr` and `off` are `GRANULE`-aligned).
    #[cfg(target_os = "linux")]
    unsafe {
        let _ = (f, off);
        libc::madvise(addr as *mut libc::c_void, len, libc::MADV_DONTNEED);
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    unsafe {
        libc::mmap(
            addr as *mut libc::c_void,
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED,
            f.as_raw_fd(),
            off as libc::off_t,
        );
    }
    // SAFETY: unlocking pages that are not locked takes them out of the
    // working set; the view and its contents stay as they are.
    #[cfg(windows)]
    unsafe {
        let _ = (f, off);
        windows_sys::Win32::System::Memory::VirtualUnlock(addr as *const libc::c_void, len);
    }
}

/// Maps file regions afresh (or advises them unneeded on Linux), going round
/// them in bounded `TRIM_CHUNK` slices from where the last trim stopped, until
/// memory is down to `target` or file-backed resident memory is down to
/// `trimmable_floor`. Returns whether the stop condition was reached before
/// exhausting all regions.
fn trim_locked(s: &mut PagerState, target: u64, trimmable_floor: u64) -> bool {
    let Some(f) = &s.file else { return true };
    let from = s.cursor;
    let start_off = s.cursor_off;
    let mut next_cursor: Option<(usize, usize)> = None;
    let mut reached = false;
    let mut since_check_bytes = 0usize;
    let mut since_check_ops = 0usize;

    let done_check = |target: u64, trimmable_floor: u64| -> bool {
        target > 0
            && crate::mem::memory_use().is_some_and(|m| {
                m.total <= target || m.trimmable.is_some_and(|f| f <= trimmable_floor)
            })
    };

    'outer: for (&addr, &(off, len)) in s.regions.range(from..).chain(s.regions.range(..from)) {
        let mut pos = if target > 0 && addr == from && start_off < len {
            start_off
        } else {
            0
        };
        let step = if target > 0 { TRIM_CHUNK } else { len };
        while pos < len {
            let chunk = (len - pos).min(step);
            trim_slice(f, addr + pos, off + pos as u64, chunk);
            pos += chunk;
            if pos < len {
                next_cursor = Some((addr, pos));
            } else {
                next_cursor = Some((addr.saturating_add(1), 0));
            }
            since_check_bytes += chunk;
            since_check_ops += 1;
            if target > 0 && (since_check_bytes >= TRIM_CHUNK || since_check_ops >= 16) {
                since_check_bytes = 0;
                since_check_ops = 0;
                if done_check(target, trimmable_floor) {
                    reached = true;
                    break 'outer;
                }
            }
        }
    }
    if let Some((a, o)) = next_cursor {
        s.cursor = a;
        s.cursor_off = o;
    }
    PAGER.trims.fetch_add(1, Relaxed);
    reached
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Heap,
    /// Heap memory counted against the budget.
    BigHeap,
    File,
}

/// A vector like `Vec`, whose storage may be a temporary file when it is
/// large and the budget is used up. Only types without drop glue go to a
/// file.
pub struct Buf<T> {
    ptr: NonNull<T>,
    len: usize,
    cap: usize,
    kind: Kind,
    _owns: PhantomData<T>,
}

// SAFETY: a Buf owns its elements as a Vec does.
unsafe impl<T: Send> Send for Buf<T> {}
// SAFETY: as above.
unsafe impl<T: Sync> Sync for Buf<T> {}

impl<T> Buf<T> {
    pub const fn new() -> Buf<T> {
        Buf {
            ptr: NonNull::dangling(),
            len: 0,
            cap: 0,
            kind: Kind::Heap,
            _owns: PhantomData,
        }
    }

    pub fn with_capacity(cap: usize) -> Buf<T> {
        let mut b = Buf::new();
        b.set_capacity(cap);
        b
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Whether the storage is a temporary file.
    pub fn in_file(&self) -> bool {
        self.kind == Kind::File
    }

    pub fn as_slice(&self) -> &[T] {
        // SAFETY: the first len elements are initialized.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: as above, and self is borrowed mutably.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    pub fn reserve(&mut self, additional: usize) {
        let need = self.len.checked_add(additional).expect("capacity overflow");
        if need > self.cap {
            let min = if size_of::<T>() == 1 { 8 } else { 4 };
            self.set_capacity(need.max(self.cap * 2).max(min));
        }
    }

    pub fn reserve_exact(&mut self, additional: usize) {
        let need = self.len.checked_add(additional).expect("capacity overflow");
        if need > self.cap {
            self.set_capacity(need);
        }
    }

    /// Gives back heap memory beyond the length. Storage in the file stays:
    /// its unused end takes no memory, and moving it would copy it all.
    pub fn shrink_to_fit(&mut self) {
        if self.cap > self.len && self.kind != Kind::File {
            self.set_capacity(self.len);
        }
    }

    /// For a vector that is done growing: gives back heap memory beyond the
    /// length, and moves heap storage to the file if the budget says so.
    pub fn settle(&mut self) {
        if self.kind == Kind::File {
            return;
        }
        if self.cap > self.len || (!needs_drop::<T>() && place_in_file(self.len * size_of::<T>())) {
            self.set_capacity(self.len);
        }
    }

    #[inline]
    pub fn push(&mut self, v: T) {
        if self.len == self.cap {
            self.reserve(1);
        }
        // SAFETY: len < cap.
        unsafe { self.ptr.as_ptr().add(self.len).write(v) };
        self.len += 1;
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: element len was initialized and is no longer counted.
        Some(unsafe { self.ptr.as_ptr().add(self.len).read() })
    }

    pub fn truncate(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        let tail = std::ptr::slice_from_raw_parts_mut(
            // SAFETY: len < self.len.
            unsafe { self.ptr.as_ptr().add(len) },
            self.len - len,
        );
        self.len = len;
        // SAFETY: the tail was initialized and is no longer counted.
        unsafe { std::ptr::drop_in_place(tail) };
    }

    pub fn clear(&mut self) {
        self.truncate(0);
    }

    pub fn spare_capacity_mut(&mut self) -> &mut [MaybeUninit<T>] {
        // SAFETY: the storage holds cap elements, of which len are in use.
        unsafe {
            std::slice::from_raw_parts_mut(
                self.ptr.as_ptr().add(self.len) as *mut MaybeUninit<T>,
                self.cap - self.len,
            )
        }
    }

    /// # Safety
    ///
    /// As `Vec::set_len`: `len <= capacity()`, and the elements up to `len`
    /// are initialized.
    pub unsafe fn set_len(&mut self, len: usize) {
        debug_assert!(len <= self.cap);
        self.len = len;
    }

    /// The vector as a `Vec`, without a copy if its storage is the heap.
    pub fn into_vec(self) -> Vec<T> {
        let mut b = ManuallyDrop::new(self);
        match b.kind {
            Kind::File => {
                let mut v = Vec::with_capacity(b.len);
                // SAFETY: the elements move into v; b's storage is freed
                // without dropping them.
                unsafe {
                    std::ptr::copy_nonoverlapping(b.ptr.as_ptr(), v.as_mut_ptr(), b.len);
                    v.set_len(b.len);
                }
                release::<T>(b.ptr, b.cap, b.kind);
                b.cap = 0;
                v
            }
            kind => {
                if kind == Kind::BigHeap {
                    PAGER.heap.fetch_sub(b.bytes(b.cap) as u64, Relaxed);
                }
                // SAFETY: heap storage comes from the global allocator with
                // Layout::array::<T>(cap), as a Vec's does.
                unsafe { Vec::from_raw_parts(b.ptr.as_ptr(), b.len, b.cap) }
            }
        }
    }

    fn bytes(&self, cap: usize) -> usize {
        cap * size_of::<T>()
    }

    fn set_capacity(&mut self, cap: usize) {
        debug_assert!(cap >= self.len);
        let size = size_of::<T>();
        if size == 0 {
            self.cap = usize::MAX;
            return;
        }
        let bytes = cap.checked_mul(size).expect("capacity overflow");
        let to_file = !needs_drop::<T>() && place_in_file(bytes);
        if !to_file && self.cap > 0 && self.kind != Kind::File && cap > 0 {
            let old = Layout::array::<T>(self.cap).unwrap();
            // SAFETY: the storage was allocated with layout old, and the new
            // size is not zero.
            let p = unsafe { std::alloc::realloc(self.ptr.as_ptr() as *mut u8, old, bytes) };
            let Some(p) = NonNull::new(p as *mut T) else {
                std::alloc::handle_alloc_error(Layout::array::<T>(cap).unwrap());
            };
            if self.kind == Kind::BigHeap {
                PAGER.heap.fetch_sub(self.bytes(self.cap) as u64, Relaxed);
            }
            self.kind = count_heap(bytes);
            self.ptr = p;
            self.cap = cap;
            return;
        }
        #[cfg(unix)]
        if to_file && self.kind != Kind::File && self.len > 0 {
            // Write initialized data sequentially via `pwrite` before `mmap`
            // so moving heap -> file creates a single contiguous extent, avoids
            // per-page `page_mkwrite` faults, and leaves `RssFile` at 0 until read.
            // SAFETY: `self.ptr..self.ptr + self.len` holds initialized `T` with
            // `!needs_drop::<T>()`.
            if let Some(p) =
                unsafe { file_alloc_from(bytes, self.ptr.as_ptr() as *const u8, self.len * size) }
            {
                release::<T>(self.ptr, self.cap, self.kind);
                self.ptr = p.cast();
                self.cap = cap;
                self.kind = Kind::File;
                return;
            }
        }
        let (p, kind) = allocate::<T>(cap, to_file);
        // SAFETY: both hold at least len elements and do not overlap.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.as_ptr(), p.as_ptr(), self.len) };
        release::<T>(self.ptr, self.cap, self.kind);
        self.ptr = p;
        self.cap = cap;
        self.kind = kind;
    }
}

fn count_heap(bytes: usize) -> Kind {
    if bytes >= spill_threshold(budget()) {
        PAGER.heap.fetch_add(bytes as u64, Relaxed);
        Kind::BigHeap
    } else {
        Kind::Heap
    }
}

fn allocate<T>(cap: usize, to_file: bool) -> (NonNull<T>, Kind) {
    if cap == 0 {
        return (NonNull::dangling(), Kind::Heap);
    }
    let bytes = cap * size_of::<T>();
    if to_file && let Some(p) = file_alloc(bytes) {
        return (p.cast(), Kind::File);
    }
    let layout = Layout::array::<T>(cap).unwrap();
    // SAFETY: the layout's size is not zero.
    let p = unsafe { std::alloc::alloc(layout) };
    let Some(p) = NonNull::new(p as *mut T) else {
        std::alloc::handle_alloc_error(layout);
    };
    (p, count_heap(bytes))
}

fn release<T>(ptr: NonNull<T>, cap: usize, kind: Kind) {
    if cap == 0 || size_of::<T>() == 0 {
        return;
    }
    match kind {
        Kind::File => file_free(ptr.as_ptr() as *mut u8),
        Kind::Heap | Kind::BigHeap => {
            let layout = Layout::array::<T>(cap).unwrap();
            if kind == Kind::BigHeap {
                PAGER.heap.fetch_sub(layout.size() as u64, Relaxed);
            }
            // SAFETY: allocated with this layout.
            unsafe { std::alloc::dealloc(ptr.as_ptr() as *mut u8, layout) };
        }
    }
}

impl<T: Copy> Buf<T> {
    pub fn extend_from_slice(&mut self, s: &[T]) {
        self.reserve(s.len());
        // SAFETY: there is room for s after len, and s is not in it.
        unsafe {
            std::ptr::copy_nonoverlapping(s.as_ptr(), self.ptr.as_ptr().add(self.len), s.len())
        };
        self.len += s.len();
    }
}

impl<T: Clone> Buf<T> {
    pub fn resize(&mut self, len: usize, v: T) {
        if len <= self.len {
            self.truncate(len);
            return;
        }
        self.reserve_exact(len - self.len);
        while self.len < len {
            self.push(v.clone());
        }
    }
}

impl<T> Drop for Buf<T> {
    fn drop(&mut self) {
        self.clear();
        release(self.ptr, self.cap, self.kind);
    }
}

impl<T> Default for Buf<T> {
    fn default() -> Buf<T> {
        Buf::new()
    }
}

impl<T: Clone> Clone for Buf<T> {
    fn clone(&self) -> Buf<T> {
        let mut b = Buf::with_capacity(self.len);
        for v in self.iter() {
            b.push(v.clone());
        }
        b
    }
}

impl<T> std::ops::Deref for Buf<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T> std::ops::DerefMut for Buf<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Buf<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl<T: PartialEq> PartialEq for Buf<T> {
    fn eq(&self, other: &Buf<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for Buf<T> {}

impl<T> From<Vec<T>> for Buf<T> {
    /// Takes the vector's storage, or copies it to a file if the budget
    /// says so.
    fn from(v: Vec<T>) -> Buf<T> {
        let mut v = ManuallyDrop::new(v);
        let (ptr, len, cap) = (v.as_mut_ptr(), v.len(), v.capacity());
        if cap == 0 || size_of::<T>() == 0 {
            ManuallyDrop::into_inner(v);
            let mut b = Buf::new();
            b.len = len;
            if size_of::<T>() == 0 {
                b.cap = usize::MAX;
            }
            return b;
        }
        let mut b = Buf {
            // SAFETY: a Vec's pointer is not null.
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            len,
            cap,
            kind: count_heap(cap * size_of::<T>()),
            _owns: PhantomData,
        };
        if !needs_drop::<T>() && place_in_file(len * size_of::<T>()) {
            b.set_capacity(len);
        }
        b
    }
}

impl<T> FromIterator<T> for Buf<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Buf<T> {
        let mut b = Buf::new();
        b.extend(iter);
        b
    }
}

impl<T> Extend<T> for Buf<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        self.reserve(iter.size_hint().0);
        for v in iter {
            self.push(v);
        }
    }
}

impl<'a, T> IntoIterator for &'a Buf<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Buf<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

/// Builds a fixed-length `Buf<T>` by writing contiguous chunks sequentially.
///
/// When the buffer belongs in the pager file (on Unix), chunks are written via
/// `pwrite` into a reserved unmapped range and mapped only in `finish()`. That
/// eliminates concurrent random `MAP_SHARED` `page_mkwrite` storms (which cause
/// severe write amplification on CoW filesystems like btrfs) and keeps
/// `RssFile` at zero while the buffer is being constructed.
pub struct FileBufWriter<T> {
    len: usize,
    inner: WriterInner<T>,
}

enum WriterInner<T> {
    Heap(Buf<T>),
    #[cfg(unix)]
    File {
        file: Arc<File>,
        off: u64,
        aligned: usize,
        written_end: usize,
    },
}

impl<T: Copy> FileBufWriter<T> {
    pub fn new(len: usize) -> FileBufWriter<T> {
        let size = size_of::<T>();
        if len == 0 || size == 0 {
            return FileBufWriter {
                len,
                inner: WriterInner::Heap(Buf::with_capacity(len)),
            };
        }
        #[cfg(unix)]
        {
            let bytes = len.checked_mul(size).expect("capacity overflow");
            if !needs_drop::<T>()
                && place_in_file(bytes)
                && let Some((file, off, aligned)) = file_reserve(bytes)
            {
                return FileBufWriter {
                    len,
                    inner: WriterInner::File {
                        file,
                        off,
                        aligned,
                        written_end: 0,
                    },
                };
            }
            let b = on_heap(|| Buf::with_capacity(len));
            FileBufWriter {
                len,
                inner: WriterInner::Heap(b),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = len.checked_mul(size).expect("capacity overflow");
            FileBufWriter {
                len,
                inner: WriterInner::Heap(Buf::with_capacity(len)),
            }
        }
    }

    pub fn is_file(&self) -> bool {
        !matches!(self.inner, WriterInner::Heap(_))
    }

    /// Direct pointer for single-pass parallel scatter when the destination is
    /// already on the heap.
    pub fn as_heap_mut_ptr(&mut self) -> Option<*mut T> {
        match &mut self.inner {
            WriterInner::Heap(b) => Some(b.as_mut_ptr()),
            #[cfg(unix)]
            WriterInner::File { .. } => None,
        }
    }

    /// Writes `src` starting at element `elem_offset`. Callers must cover
    /// every element `0..len` before calling `finish()`.
    pub fn write_at(&mut self, elem_offset: usize, src: &[T]) {
        debug_assert!(elem_offset + src.len() <= self.len);
        if src.is_empty() || size_of::<T>() == 0 {
            return;
        }
        match &mut self.inner {
            WriterInner::Heap(b) => {
                // SAFETY: `elem_offset + src.len() <= self.len <= b.capacity()`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src.as_ptr(),
                        b.as_mut_ptr().add(elem_offset),
                        src.len(),
                    );
                }
            }
            #[cfg(unix)]
            WriterInner::File {
                file,
                off,
                aligned,
                written_end,
            } => {
                let size = size_of::<T>();
                let byte_off = elem_offset * size;
                let byte_len = std::mem::size_of_val(src);
                // SAFETY: `src` holds initialized `T`.
                let res = unsafe {
                    write_raw_at(
                        file,
                        *off + byte_off as u64,
                        src.as_ptr() as *const u8,
                        byte_len,
                    )
                };
                if let Err(e) = res {
                    let mut heap = on_heap(|| Buf::<T>::with_capacity(self.len));
                    let prev_bytes = *written_end * size;
                    if prev_bytes > 0 {
                        // SAFETY: `heap` has capacity for `self.len` elements.
                        let _ = unsafe {
                            read_raw_at(file, *off, heap.as_mut_ptr() as *mut u8, prev_bytes)
                        };
                    }
                    // SAFETY: `elem_offset + src.len() <= self.len`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src.as_ptr(),
                            heap.as_mut_ptr().add(elem_offset),
                            src.len(),
                        );
                    }
                    file_abort_reserve(file, *off, *aligned, &e.to_string());
                    self.inner = WriterInner::Heap(heap);
                } else {
                    *written_end = (*written_end).max(elem_offset + src.len());
                }
            }
        }
    }

    /// Maps the completed range (if file-backed) and returns the finished `Buf<T>`.
    ///
    /// # Safety
    /// Every element in `0..len` must have been initialized via `write_at` or
    /// `as_heap_mut_ptr`.
    pub unsafe fn finish(mut self) -> Buf<T> {
        let len = self.len;
        let inner = std::mem::replace(&mut self.inner, WriterInner::Heap(Buf::new()));
        match inner {
            WriterInner::Heap(mut b) => {
                // SAFETY: caller guarantees `0..len` was initialized.
                unsafe { b.set_len(len) };
                b
            }
            #[cfg(unix)]
            WriterInner::File {
                file, off, aligned, ..
            } => {
                if let Some(p) = file_finish_map(&file, off, aligned) {
                    Buf {
                        ptr: p.cast(),
                        len,
                        cap: len,
                        kind: Kind::File,
                        _owns: PhantomData,
                    }
                } else {
                    let err = map_error(aligned);
                    let mut heap = on_heap(|| Buf::<T>::with_capacity(len));
                    let total_bytes = len * size_of::<T>();
                    if total_bytes > 0 {
                        // SAFETY: `heap` has capacity `len`.
                        let _ = unsafe {
                            read_raw_at(&file, off, heap.as_mut_ptr() as *mut u8, total_bytes)
                        };
                    }
                    file_abort_reserve(&file, off, aligned, &err);
                    // SAFETY: caller guarantees `0..len` was initialized.
                    unsafe { heap.set_len(len) };
                    heap
                }
            }
        }
    }
}

impl<T> Drop for FileBufWriter<T> {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let WriterInner::File {
            file, off, aligned, ..
        } = &self.inner
        {
            punch_hole(file, *off, *aligned);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_columns_can_spill_under_a_small_budget() {
        assert_eq!(spill_threshold(64 << 20), 8 << 10);
        assert_eq!(spill_threshold(1 << 30), 64 << 10);
        assert_eq!(spill_threshold(u64::MAX), 64 << 10);
    }

    #[test]
    fn trim_backoff_only_applies_to_a_stable_working_set() {
        const MIB: u64 = 1 << 20;
        let pause = TrimBackoff {
            bytes: 900 * MIB,
            until_us: 100,
        };
        assert!(pause.active(99, 904 * MIB, 1024 * MIB));
        assert!(!pause.active(100, 900 * MIB, 1024 * MIB));
        // A new phase can fault in large regions while a sweep is paused.
        assert!(!pause.active(1, 920 * MIB, 1024 * MIB));
        assert!(!pause.active(1, 800 * MIB, 1024 * MIB));
        let small = TrimBackoff {
            bytes: 126 * MIB,
            until_us: 100,
        };
        assert!(small.active(1, 127 * MIB, 128 * MIB));
        assert!(!small.active(1, 128 * MIB, 128 * MIB));
    }

    #[test]
    fn grows_and_moves_between_heap_and_file() {
        let mut b: Buf<u64> = Buf::new();
        for i in 0..1_000_000u64 {
            b.push(i * 3);
        }
        assert_eq!(b.len(), 1_000_000);
        assert!(b.iter().enumerate().all(|(i, &v)| v == i as u64 * 3));
        let v = b.clone().into_vec();
        assert_eq!(&v[..], &b[..]);
        let c: Buf<u64> = Buf::from(v);
        assert_eq!(c, b);
        b.truncate(10);
        b.shrink_to_fit();
        assert_eq!(&b[..], &[0, 3, 6, 9, 12, 15, 18, 21, 24, 27]);
    }

    #[test]
    fn file_storage_keeps_its_contents_through_trims() {
        let dir = std::env::temp_dir();
        PAGER.state.lock().unwrap().dir = Some(dir.clone());
        let mut b: Buf<u32> = Buf::new();
        let (p, kind) = allocate::<u32>(4 << 20, true);
        b.ptr = p;
        b.cap = 4 << 20;
        b.kind = kind;
        assert!(b.in_file());
        for i in 0..(3 << 19) {
            b.push(i);
        }
        trim();
        assert!(b.iter().enumerate().all(|(i, &v)| v == i as u32));
        b.extend_from_slice(&[7; 1 << 20]);
        assert!(b.in_file());
        assert_eq!(b.len(), (3 << 19) + (1 << 20));
        trim();
        assert_eq!(b[3 << 19], 7);
        assert_eq!(b[(3 << 19) - 1], (3 << 19) - 1);
    }

    #[test]
    fn parses_linux_proc_status() {
        let status = "Name:\tmanby\nVmRSS:\t  3600000 kB\nRssAnon:\t  3000000 kB\nRssFile:\t   500000 kB\nRssShmem:\t   100000 kB\nVmSwap:\t  1700000 kB\n";
        let m = crate::mem::parse_proc_status(status).unwrap();
        assert_eq!(m.total, (3_600_000 + 1_700_000) * 1024);
        assert_eq!(m.trimmable, Some((500_000 + 100_000) * 1024));
    }
}
