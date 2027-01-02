//! The gateway's data in memory: a counting wrapper around the system allocator, which the
//! `zeesm` program installs, with SQLite's allocations routed through it. The runtime summary
//! reports the bytes allocations hold now and their highest total since start. Each
//! allocation adds one atomic update; nothing is sampled. Memory that other C libraries
//! allocate themselves (TLS, compression) is not counted.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    ffi::{c_int, c_void},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static COUNTING: AtomicBool = AtomicBool::new(false);

/// The system allocator, counting what its allocations hold.
pub struct Counting;
fn grew(bytes: usize) {
    let now = CURRENT.fetch_add(bytes, Relaxed) + bytes;
    if now > PEAK.load(Relaxed) {
        PEAK.fetch_max(now, Relaxed);
    }
}
// SAFETY: every call is forwarded to the system allocator with the caller's arguments; the
// counters do not affect what is returned. Each method stays one function: inlined into every
// allocation site, the counting grew the Windows program's code by 2.9 MiB.
unsafe impl GlobalAlloc for Counting {
    #[inline(never)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` holds for `System`.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }
    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as for `alloc`.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }
    #[inline(never)]
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` came from this allocator, which is `System`, with `layout`.
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }
    #[inline(never)]
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: as for `dealloc`; `size` is the caller's valid new size.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            if size > layout.size() {
                grew(size - layout.size());
            } else {
                CURRENT.fetch_sub(layout.size() - size, Relaxed);
            }
        }
        moved
    }
}

/// What allocations hold now and at most since start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub bytes: u64,
    pub peak: u64,
}
/// The counts, when this program installed [`Counting`] and called [`count_program`].
pub fn usage() -> Option<Usage> {
    COUNTING.load(Relaxed).then(|| Usage {
        bytes: CURRENT.load(Relaxed) as u64,
        peak: PEAK.load(Relaxed) as u64,
    })
}

/// Give the allocator's free pages back to the operating system after a large release, such
/// as traffic statistics switched off. glibc keeps freed arena pages until trimmed, and the
/// Windows heap keeps freed blocks committed until asked to optimize its resources; musl's
/// allocator unmaps wholly free groups itself, so there it has nothing to do. Blocking: run
/// it off the application actor.
pub fn release_free_pages() -> std::io::Result<()> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim has no preconditions; it only releases unused allocator pages.
    unsafe {
        libc::malloc_trim(0);
    }
    #[cfg(windows)]
    optimize_heaps()?;
    Ok(())
}
#[cfg(windows)]
fn optimize_heaps() -> std::io::Result<()> {
    use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    /// HEAP_OPTIMIZE_RESOURCES_INFORMATION (Win32 SystemServices): version 1, no flags.
    #[repr(C)]
    struct Optimize {
        version: u32,
        flags: u32,
    }
    let information = Optimize {
        version: 1,
        flags: 0,
    };
    // SAFETY: a null heap handle applies the request to every heap of the process; the
    // information is a valid version-1 structure of the size given, read during the call.
    let done = unsafe {
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            (&raw const information).cast(),
            std::mem::size_of::<Optimize>(),
        )
    };
    if done == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Called once by a program whose global allocator is [`Counting`], before it opens any
/// database: routes SQLite's allocations through the counted allocator and enables
/// [`usage`].
pub fn count_program() -> anyhow::Result<()> {
    let methods = rusqlite::ffi::sqlite3_mem_methods {
        xMalloc: Some(sqlite_malloc),
        xFree: Some(sqlite_free),
        xRealloc: Some(sqlite_realloc),
        xSize: Some(sqlite_size),
        xRoundup: Some(sqlite_roundup),
        xInit: Some(sqlite_init),
        xShutdown: Some(sqlite_shutdown),
        pAppData: std::ptr::null_mut(),
    };
    // SAFETY: SQLite copies the methods before the call returns; it accepts this call only
    // before it initializes, and the functions keep its allocation contract (8-byte
    // alignment, the size each allocation was given).
    let status = unsafe {
        rusqlite::ffi::sqlite3_config(rusqlite::ffi::SQLITE_CONFIG_MALLOC, &raw const methods)
    };
    anyhow::ensure!(
        status == rusqlite::ffi::SQLITE_OK,
        "cannot route SQLite allocations through the counted allocator (SQLite error {status}); it must happen before any database opens"
    );
    COUNTING.store(true, Relaxed);
    Ok(())
}

/// Bytes SQLite holds now (page caches, schemas, statements), from its own count.
pub fn sqlite_bytes() -> anyhow::Result<u64> {
    let (mut current, mut highwater) = (0, 0);
    // SAFETY: the call only reads SQLite's global counters into the two outputs.
    let status = unsafe {
        rusqlite::ffi::sqlite3_status64(
            rusqlite::ffi::SQLITE_STATUS_MEMORY_USED,
            &mut current,
            &mut highwater,
            0,
        )
    };
    anyhow::ensure!(
        status == rusqlite::ffi::SQLITE_OK,
        "SQLite did not report its memory (error {status})"
    );
    Ok(u64::try_from(current)?)
}

/// Each SQLite allocation starts with its size in an 8-byte header, which `xSize` and `xFree`
/// read; 8 bytes keep the result aligned as SQLite requires.
const HEADER: usize = 8;
fn sqlite_layout(size: usize) -> Option<Layout> {
    Layout::from_size_align(size.checked_add(HEADER)?, HEADER).ok()
}
/// SQLite treats a null result as out of memory.
unsafe extern "C" fn sqlite_malloc(size: c_int) -> *mut c_void {
    let Some(layout) = usize::try_from(size)
        .ok()
        .filter(|s| *s > 0)
        .and_then(sqlite_layout)
    else {
        return std::ptr::null_mut();
    };
    // SAFETY: the layout has a non-zero size.
    let base = unsafe { std::alloc::alloc(layout) };
    if base.is_null() {
        return base.cast();
    }
    // SAFETY: the allocation starts with HEADER bytes aligned for a usize.
    unsafe {
        base.cast::<usize>().write(layout.size() - HEADER);
        base.add(HEADER).cast()
    }
}
/// The start of the allocation behind `pointer` and the size SQLite asked for.
///
/// # Safety
/// `pointer` came from [`sqlite_malloc`] or [`sqlite_realloc`] and was not freed.
unsafe fn sqlite_base(pointer: *mut c_void) -> (*mut u8, usize) {
    // SAFETY: by the caller's contract, the header precedes `pointer` in the same allocation.
    unsafe {
        let base = pointer.cast::<u8>().sub(HEADER);
        (base, base.cast::<usize>().read())
    }
}
unsafe extern "C" fn sqlite_free(pointer: *mut c_void) {
    if pointer.is_null() {
        return;
    }
    // SAFETY: SQLite frees only what its allocator returned.
    let (base, size) = unsafe { sqlite_base(pointer) };
    // SAFETY: this layout was valid when the allocation was made with it.
    unsafe {
        std::alloc::dealloc(
            base,
            Layout::from_size_align_unchecked(size + HEADER, HEADER),
        );
    }
}
unsafe extern "C" fn sqlite_realloc(pointer: *mut c_void, size: c_int) -> *mut c_void {
    // SQLite reallocates only live allocations to a positive size.
    let Some(new) = usize::try_from(size)
        .ok()
        .filter(|s| *s > 0)
        .and_then(sqlite_layout)
    else {
        return std::ptr::null_mut();
    };
    // SAFETY: SQLite reallocates only what its allocator returned.
    let (base, old) = unsafe { sqlite_base(pointer) };
    // SAFETY: the old layout was valid when the allocation was made with it; the new size is
    // non-zero and fits a layout with the same alignment.
    let moved = unsafe {
        std::alloc::realloc(
            base,
            Layout::from_size_align_unchecked(old + HEADER, HEADER),
            new.size(),
        )
    };
    if moved.is_null() {
        return moved.cast();
    }
    // SAFETY: as in `sqlite_malloc`.
    unsafe {
        moved.cast::<usize>().write(new.size() - HEADER);
        moved.add(HEADER).cast()
    }
}
unsafe extern "C" fn sqlite_size(pointer: *mut c_void) -> c_int {
    if pointer.is_null() {
        return 0;
    }
    // SAFETY: SQLite asks only about what its allocator returned.
    let (_, size) = unsafe { sqlite_base(pointer) };
    // SQLite allocates less than 2 GiB at a time.
    c_int::try_from(size).expect("SQLite allocations fit a C int")
}
unsafe extern "C" fn sqlite_roundup(size: c_int) -> c_int {
    size.saturating_add(7) & !7
}
unsafe extern "C" fn sqlite_init(_: *mut c_void) -> c_int {
    rusqlite::ffi::SQLITE_OK
}
unsafe extern "C" fn sqlite_shutdown(_: *mut c_void) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_allocations_keep_their_size_alignment_and_content_across_reallocation() {
        // SAFETY: the pointers come from these functions and are freed once.
        unsafe {
            let small = sqlite_malloc(5);
            assert!(!small.is_null());
            assert_eq!(small.addr() % 8, 0);
            assert_eq!(sqlite_size(small), 5);
            small
                .cast::<u8>()
                .copy_from_nonoverlapping(b"hello".as_ptr(), 5);
            let grown = sqlite_realloc(small, 4000);
            assert_eq!(sqlite_size(grown), 4000);
            assert_eq!(std::slice::from_raw_parts(grown.cast::<u8>(), 5), b"hello");
            let shrunk = sqlite_realloc(grown, 3);
            assert_eq!(sqlite_size(shrunk), 3);
            assert_eq!(std::slice::from_raw_parts(shrunk.cast::<u8>(), 3), b"hel");
            sqlite_free(shrunk);
            assert!(sqlite_malloc(0).is_null());
            assert!(sqlite_malloc(-1).is_null());
            assert_eq!(sqlite_roundup(9), 16);
            assert_eq!(sqlite_roundup(16), 16);
        }
    }
    #[test]
    fn counting_tracks_the_bytes_held_and_their_highest_total() {
        let (before, peak_before) = (CURRENT.load(Relaxed), PEAK.load(Relaxed));
        let layout = Layout::from_size_align(1 << 20, 8).unwrap();
        // SAFETY: allocated, grown and freed through the same allocator with matching layouts.
        unsafe {
            let a = Counting.alloc(layout);
            assert!(!a.is_null());
            let after_alloc = CURRENT.load(Relaxed);
            let grown = Counting.realloc(a, layout, 3 << 20);
            assert!(!grown.is_null());
            let after_grow = CURRENT.load(Relaxed);
            assert!(PEAK.load(Relaxed) >= after_grow && PEAK.load(Relaxed) >= peak_before);
            Counting.dealloc(grown, Layout::from_size_align(3 << 20, 8).unwrap());
            // Other tests allocate through the system allocator, not this one, so these
            // counters move only by this test's own calls.
            assert_eq!(after_alloc, before + (1 << 20));
            assert_eq!(after_grow, before + (3 << 20));
            assert_eq!(CURRENT.load(Relaxed), before);
        }
    }
}
