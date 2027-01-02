//! Program pages used only while starting. When the gateway's own start-up is over (settings
//! read, database loaded, web UI unpacked, API listening; networks start independently, then or
//! later), it asks the system once to take its program code and read-only data out of its
//! working set, on Windows with those of the libraries it loaded; it asks again after each network
//! start. Its own data stays. A page it runs again comes back from memory unless the system
//! reclaimed it meanwhile: on Windows from the standby list, on Linux from the page cache.
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};

/// Most memory regions or mappings examined; a process holds far fewer.
const REGIONS: usize = 1 << 16;

/// Set by the program's own start-up release; network starts release only after it.
static STARTED: AtomicBool = AtomicBool::new(false);
/// A release is running; a network that comes online meanwhile shares it.
static RELEASING: AtomicBool = AtomicBool::new(false);

/// Releases the program pages on a blocking thread once per process, when the gateway's own
/// start-up is over: a runtime restarted by a configuration change does not repeat it.
pub fn release_after_start_up() {
    if !STARTED.swap(true, Ordering::Relaxed) {
        release("start-up");
    }
}

/// How long after its start the module role releases what only the start ran: its networks have
/// come up, the core has read its devices and the first timers have run by then.
#[cfg(feature = "homesm-module")]
const SETTLE: std::time::Duration = std::time::Duration::from_secs(30);

/// Releases the program pages once the module role has settled. It has no listening API that
/// ends its start-up, so it waits a fixed time; a network that starts later releases again.
#[cfg(feature = "homesm-module")]
pub fn release_after_module_start() {
    tokio::spawn(async {
        tokio::time::sleep(SETTLE).await;
        release_after_start_up();
    });
}

/// Releases the program pages after a network started or reconnected: the code that inspected
/// and attached its coordinator is not needed while it runs.
pub fn release_after_network_start() {
    if cfg!(any(windows, target_os = "linux")) && STARTED.load(Ordering::Relaxed) {
        release("network start");
    }
}

/// Logs what was released and the resident memory before and after, or why it could not be.
fn release(after: &'static str) {
    if RELEASING.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::task::spawn_blocking(move || {
        let outcome = resident().and_then(|before| {
            let released = release_program_pages()?;
            Ok((before, released, resident()?))
        });
        RELEASING.store(false, Ordering::Release);
        match outcome {
            Ok((before, released, after_release)) => tracing::info!(
                after,
                released_bytes = released,
                resident_before = before,
                resident_after = after_release,
                "program and library pages released from memory"
            ),
            Err(error) => tracing::warn!(after, %error, "cannot release program pages"),
        }
    });
}

/// The process's resident memory (working set on Windows, VmRSS on Linux).
#[cfg(windows)]
fn resident() -> io::Result<u64> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    // SAFETY: an all-zero PROCESS_MEMORY_COUNTERS is valid; the call overwrites it.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    counters.cb = size;
    // SAFETY: the pseudo handle needs no closing; `counters` is `size` bytes.
    if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.WorkingSetSize as u64)
}
#[cfg(target_os = "linux")]
fn resident() -> io::Result<u64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
        .map(|kib| kib * 1024)
        .ok_or_else(|| io::Error::other("no VmRSS in /proc/self/status"))
}
#[cfg(not(any(windows, target_os = "linux")))]
fn resident() -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Releases the read-only and executable pages of the program and its libraries from the
/// working set; returns the size of the ranges released.
#[cfg(windows)]
pub fn release_program_pages() -> io::Result<u64> {
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, ERROR_NOT_LOCKED, GetLastError},
        System::Memory::{
            MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
            PAGE_READONLY, VirtualQuery, VirtualUnlock,
        },
    };
    let mut address = 0usize;
    let mut released = 0u64;
    for _ in 0..REGIONS {
        // SAFETY: an all-zero MEMORY_BASIC_INFORMATION is valid; VirtualQuery overwrites it.
        let mut region: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `region` is a writable buffer of the size passed; the address is only queried.
        let size = unsafe {
            VirtualQuery(
                std::ptr::without_provenance(address),
                &mut region,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if size == 0 {
            // SAFETY: reads this thread's last error.
            let error = unsafe { GetLastError() };
            // An address past the last region of the address space ends the walk.
            return if error == ERROR_INVALID_PARAMETER {
                Ok(released)
            } else {
                Err(io::Error::from_raw_os_error(error as i32))
            };
        }
        let protection = region.Protect & 0xff;
        if region.State == MEM_COMMIT
            && region.Type == MEM_IMAGE
            && matches!(protection, PAGE_READONLY | PAGE_EXECUTE | PAGE_EXECUTE_READ)
        {
            // On pages that are not locked, VirtualUnlock removes them from the working set and
            // reports ERROR_NOT_LOCKED; nothing here is locked.
            // SAFETY: the range is a committed region of this process's image mappings.
            if unsafe { VirtualUnlock(region.BaseAddress, region.RegionSize) } == 0 {
                // SAFETY: reads this thread's last error.
                let error = unsafe { GetLastError() };
                if error != ERROR_NOT_LOCKED {
                    return Err(io::Error::from_raw_os_error(error as i32));
                }
            }
            released += region.RegionSize as u64;
        }
        address = region
            .BaseAddress
            .addr()
            .checked_add(region.RegionSize)
            .ok_or_else(|| io::Error::other("memory region wraps the address space"))?;
    }
    Err(io::Error::other("more memory regions than expected"))
}

/// Releases this program's own read-only pages (code and constants) from its resident set with
/// `MADV_DONTNEED`; returns the size of the ranges released. The pages stay in the page cache, so
/// code that runs again comes back from memory unless the system reclaimed it meanwhile.
///
/// Only the program file's mappings: they stay mapped while the process runs, so no other mapping
/// can take a range's place between reading it here and the advice, which would discard that
/// mapping's data. A mapping holding private copies keeps them (read-only data the start
/// relocated, `GNU_RELRO`): the advice would put the file's unrelocated bytes in their place.
///
/// A kernel without `/proc/self/smaps` (no page monitor, as the SMHUB's) does not say which
/// mappings hold private copies; there the program's own headers name the segments that are
/// never written.
#[cfg(target_os = "linux")]
pub fn release_program_pages() -> io::Result<u64> {
    if !std::path::Path::new("/proc/self/smaps").exists() {
        return release_read_only_segments();
    }
    let program = std::fs::read_link("/proc/self/exe")?;
    release_file_pages(
        program
            .to_str()
            .ok_or_else(|| io::Error::other("the program path is not UTF-8"))?,
    )
}

/// Releases the whole pages of the program's `PT_LOAD` segments without write permission. The
/// loader relocates only writable segments (`GNU_RELRO` lies in one), so these hold the file's
/// bytes; a program with text relocations (`DT_TEXTREL`), which breaks that, does not link for
/// any target zeesm is built for.
#[cfg(target_os = "linux")]
fn release_read_only_segments() -> io::Result<u64> {
    let mut released = 0u64;
    // SAFETY: sysconf only reads a value of the system.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
        .ok()
        .filter(|page| page.is_power_of_two())
        .ok_or_else(|| io::Error::other("the page size is unknown"))?;
    for (start, end) in read_only_segments() {
        let (start, end) = (start.next_multiple_of(page), end / page * page);
        if start >= end {
            continue;
        }
        // SAFETY: whole pages of a segment of this program that is mapped for its lifetime and
        // never written: each page dropped comes back with the same bytes from the file.
        let status = unsafe {
            libc::madvise(
                std::ptr::without_provenance_mut(start),
                end - start,
                libc::MADV_DONTNEED,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        released += (end - start) as u64;
    }
    Ok(released)
}

/// The loaded address ranges of the program's `PT_LOAD` segments without write permission.
#[cfg(target_os = "linux")]
fn read_only_segments() -> Vec<(usize, usize)> {
    unsafe extern "C" fn object(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        ranges: *mut std::ffi::c_void,
    ) -> std::ffi::c_int {
        // SAFETY: dl_iterate_phdr passes a valid description for this call, and `ranges` is the
        // vector handed to it below, which nothing else uses meanwhile.
        let (info, ranges) = unsafe { (&*info, &mut *ranges.cast::<Vec<(usize, usize)>>()) };
        if !info.dlpi_phdr.is_null() {
            // SAFETY: the object's `dlpi_phnum` program headers.
            let headers =
                unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()) };
            for header in headers {
                if header.p_type == libc::PT_LOAD && header.p_flags & libc::PF_W == 0 {
                    let start = (info.dlpi_addr as usize).wrapping_add(header.p_vaddr as usize);
                    ranges.push((start, start.wrapping_add(header.p_filesz as usize)));
                }
            }
        }
        // The first object is the program itself; a value other than zero ends the walk.
        1
    }
    let mut ranges = Vec::new();
    // SAFETY: `object` reads what it is given and writes `ranges`, which outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(object), (&raw mut ranges).cast()) };
    ranges
}

/// Releases the read-only mappings of `file` that hold no private copies, as
/// [`release_program_pages`] does for the program file; returns the size of the ranges released.
#[cfg(target_os = "linux")]
fn release_file_pages(file: &str) -> io::Result<u64> {
    let smaps = std::fs::read_to_string("/proc/self/smaps")?;
    let mut released = 0u64;
    let mut mappings = 0;
    // The current mapping's range while it is one to release; its Anonymous line decides.
    let mut candidate = None;
    for line in smaps.lines() {
        if line
            .split_whitespace()
            .next()
            .is_some_and(|key| key.ends_with(':'))
        {
            let Some(value) = line.strip_prefix("Anonymous:") else {
                continue;
            };
            let Some((start, end)) = candidate.take() else {
                continue;
            };
            let private: u64 = value
                .split_whitespace()
                .next()
                .and_then(|kib| kib.parse().ok())
                .ok_or_else(|| io::Error::other(format!("unreadable smaps line: {line}")))?;
            if private != 0 {
                continue;
            }
            // SAFETY: the range is a read-only mapping of `file`, which stays mapped, holding no
            // private copies: each page dropped comes back with the same bytes from the file.
            let status = unsafe {
                libc::madvise(
                    std::ptr::without_provenance_mut(start),
                    end - start,
                    libc::MADV_DONTNEED,
                )
            };
            if status != 0 {
                return Err(io::Error::last_os_error());
            }
            released += (end - start) as u64;
            continue;
        }
        mappings += 1;
        if mappings > REGIONS {
            return Err(io::Error::other("more mappings than expected"));
        }
        if candidate.is_some() {
            return Err(io::Error::other("a mapping without its Anonymous line"));
        }
        let Some((range, permissions, path)) = mapping(line) else {
            return Err(io::Error::other(format!("unreadable mapping: {line}")));
        };
        if path != file || permissions.as_bytes().get(1) != Some(&b'-') {
            continue;
        }
        candidate = Some(
            range
                .split_once('-')
                .and_then(|(start, end)| {
                    Some((
                        usize::from_str_radix(start, 16).ok()?,
                        usize::from_str_radix(end, 16).ok()?,
                    ))
                })
                .filter(|(start, end)| start < end)
                .ok_or_else(|| io::Error::other(format!("unreadable mapping: {line}")))?,
        );
    }
    match candidate {
        Some(_) => Err(io::Error::other("a mapping without its Anonymous line")),
        None => Ok(released),
    }
}

/// The range, permissions and path (empty for anonymous memory) of a mapping line of
/// `/proc/self/smaps`: address range, permissions, offset, device, inode, then the path, which
/// may hold spaces.
#[cfg(target_os = "linux")]
fn mapping(line: &str) -> Option<(&str, &str, &str)> {
    let mut rest = line;
    let mut fields = [""; 5];
    for field in &mut fields {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        (*field, rest) = rest.split_at(end);
    }
    (!fields[4].is_empty()).then(|| (fields[0], fields[1], rest.trim()))
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn release_program_pages() -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::fd::AsRawFd;

    /// The resident KiB of the mapping that starts at `address` (`/proc/self/smaps`).
    fn resident(address: usize) -> u64 {
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let header = format!("{address:x}-");
        let mut lines = smaps.lines().skip_while(|l| !l.starts_with(&header));
        assert!(lines.next().is_some(), "no mapping at {header}");
        lines
            .find_map(|l| l.strip_prefix("Rss:"))
            .and_then(|v| v.split_whitespace().next()?.parse().ok())
            .unwrap()
    }

    const SIZE: usize = 1 << 20;
    const PAGE: usize = 4096;

    /// A 1 MiB file of sevens that only the test maps, and its path.
    fn file() -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pages");
        std::fs::write(&path, vec![7u8; SIZE]).unwrap();
        std::fs::File::open(&path).unwrap().sync_all().unwrap();
        (directory, path)
    }

    /// A private mapping of the whole file with `protection`.
    fn map(path: &std::path::Path, protection: libc::c_int) -> *mut libc::c_void {
        let file = std::fs::File::open(path).unwrap();
        // SAFETY: a private mapping of a file the test owns, unmapped by the test.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                protection,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        base
    }

    /// The sum of the first byte of every page of the mapping, which touches each page.
    fn first_bytes(base: *mut libc::c_void) -> u64 {
        // SAFETY: the mapping is SIZE readable bytes until the test unmaps it.
        let bytes = unsafe { std::slice::from_raw_parts(base.cast::<u8>(), SIZE) };
        bytes.iter().step_by(PAGE).map(|b| u64::from(*b)).sum()
    }

    /// How many of the mapping's pages the system holds in memory (`mincore`).
    fn in_memory(base: *mut libc::c_void) -> usize {
        let mut pages = vec![0u8; SIZE / PAGE];
        // SAFETY: `base` is a mapping of SIZE bytes; `pages` has one byte per page.
        assert_eq!(unsafe { libc::mincore(base, SIZE, pages.as_mut_ptr()) }, 0);
        pages.iter().filter(|p| *p & 1 == 1).count()
    }

    #[test]
    fn read_only_file_pages_leave_the_process_but_stay_in_memory() {
        let (_directory, path) = file();
        let base = map(&path, libc::PROT_READ);
        assert_eq!(first_bytes(base), 7 * (SIZE / PAGE) as u64);
        assert_eq!(resident(base.addr()), (SIZE / 1024) as u64);
        let released = super::release_file_pages(path.to_str().unwrap()).unwrap();
        assert_eq!(released, SIZE as u64);
        assert_eq!(resident(base.addr()), 0);
        // The page cache keeps them, so they come back without reading storage.
        assert_eq!(in_memory(base), SIZE / PAGE);
        assert_eq!(first_bytes(base), 7 * (SIZE / PAGE) as u64);
        // SAFETY: unmaps the mapping made above.
        assert_eq!(unsafe { libc::munmap(base, SIZE) }, 0);
    }

    #[test]
    fn relocated_read_only_pages_keep_their_contents() {
        // As the start relocates GNU_RELRO: written while writable, then made read-only.
        let (_directory, path) = file();
        let base = map(&path, libc::PROT_READ | libc::PROT_WRITE);
        for page in 0..SIZE / PAGE {
            // SAFETY: the byte is inside the writable mapping.
            unsafe { base.cast::<u8>().add(page * PAGE).write(9) };
        }
        // SAFETY: the whole mapping made above.
        assert_eq!(unsafe { libc::mprotect(base, SIZE, libc::PROT_READ) }, 0);
        let released = super::release_file_pages(path.to_str().unwrap()).unwrap();
        assert_eq!(released, 0);
        assert_eq!(resident(base.addr()), (SIZE / 1024) as u64);
        assert_eq!(first_bytes(base), 9 * (SIZE / PAGE) as u64);
        // SAFETY: unmaps the mapping made above.
        assert_eq!(unsafe { libc::munmap(base, SIZE) }, 0);
    }

    /// What a kernel without smaps goes by: the segments named are the program file's, none
    /// writable, and none of them holds a private copy here, where smaps can tell.
    #[test]
    fn the_program_headers_name_only_pages_without_private_copies() {
        let segments = super::read_only_segments();
        assert!(!segments.is_empty());
        let program = std::fs::read_link("/proc/self/exe").unwrap();
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut inside = false;
        let mut checked = 0;
        for line in smaps.lines() {
            if let Some((range, permissions, path)) = super::mapping(line)
                && let Some((start, end)) = range.split_once('-')
                && let (Ok(start), Ok(end)) = (
                    usize::from_str_radix(start, 16),
                    usize::from_str_radix(end, 16),
                )
            {
                inside = segments.iter().any(|s| s.0 < end && start < s.1);
                if inside {
                    checked += 1;
                    assert_eq!(path, program.to_str().unwrap());
                    assert_eq!(permissions.as_bytes()[1], b'-', "{line}");
                }
            } else if inside && let Some(private) = line.strip_prefix("Anonymous:") {
                assert_eq!(private.trim(), "0 kB");
            }
        }
        assert!(checked > 0);
        assert!(super::release_read_only_segments().unwrap() > 0);
        assert_eq!(super::read_only_segments(), segments);
    }

    #[test]
    fn only_the_program_file_is_released() {
        let (_directory, path) = file();
        let base = map(&path, libc::PROT_READ);
        assert_eq!(first_bytes(base), 7 * (SIZE / PAGE) as u64);
        assert!(super::release_program_pages().unwrap() > 0);
        // Another file's mapping, which could be unmapped and its range reused, is left alone.
        assert_eq!(resident(base.addr()), (SIZE / 1024) as u64);
        // SAFETY: unmaps the mapping made above.
        assert_eq!(unsafe { libc::munmap(base, SIZE) }, 0);
    }
}
