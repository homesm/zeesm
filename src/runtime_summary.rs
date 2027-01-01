//! On-demand process measurements for the runtime summary. Values are read when a client
//! asks; nothing is sampled in the background.
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Mutex, OnceLock},
    time::Instant,
};

/// The previous request's CPU reading, so a client polling the summary gets the recent
/// CPU share between its own requests without any background sampling.
static PREVIOUS: Mutex<Option<(Instant, f64)>> = Mutex::new(None);
static STARTED: OnceLock<(Instant, chrono::DateTime<chrono::Utc>)> = OnceLock::new();

/// When the gateway started, fixed by the first call: the application makes it as it starts.
pub fn started() -> (Instant, chrono::DateTime<chrono::Utc>) {
    *STARTED.get_or_init(|| (Instant::now(), chrono::Utc::now()))
}

#[cfg(target_os = "linux")]
fn status_kib(status: &str, key: &str) -> Option<u64> {
    status
        .lines()
        .find(|l| l.starts_with(key))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// Resident, private resident and peak memory, threads and CPU time of this process, and the
/// gateway's data in memory now and at its highest ([`crate::heap`]; null in programs that do
/// not count it).
pub fn process(uptime: f64) -> Value {
    let mut process = system(uptime, &mut PREVIOUS.lock().unwrap());
    let data = crate::heap::usage();
    process["data_bytes"] = json!(data.map(|d| d.bytes));
    process["data_peak_bytes"] = json!(data.map(|d| d.peak));
    // The program file's own pages within the shared part; the rest of it is libraries and
    // other files. Null where the system cannot say.
    process["program_resident_bytes"] = json!(
        program_resident()
            .inspect_err(|error| tracing::debug!(%error, "program pages unavailable"))
            .ok()
    );
    process
}

/// Memory and CPU time of this process as the system reports them (the runtime summary's
/// `process` without its costlier parts), with the CPU share since the reading in `previous`,
/// which a periodic report keeps for itself.
pub fn usage(uptime: f64, previous: &mut Option<(Instant, f64)>) -> Value {
    system(uptime, previous)
}

/// Resident pages of the program file that are not private: its code and read-only data.
#[cfg(windows)]
fn program_resident() -> std::io::Result<u64> {
    use windows_sys::Win32::System::{
        LibraryLoader::GetModuleHandleW,
        ProcessStatus::{GetModuleInformation, MODULEINFO, QueryWorkingSet},
        Threading::GetCurrentProcess,
    };
    const PAGE: usize = 4096;
    /// Working-set entries read at most (4 GiB of 4 KiB pages).
    const ENTRIES: usize = 1 << 20;
    // SAFETY: a null name asks for the program's own module, which needs no release.
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    // SAFETY: an all-zero MODULEINFO is valid; the call overwrites it.
    let mut info: MODULEINFO = unsafe { std::mem::zeroed() };
    // SAFETY: the pseudo handle and the module handle stay valid; `info` is the size passed.
    if unsafe {
        GetModuleInformation(
            GetCurrentProcess(),
            module,
            &mut info,
            std::mem::size_of::<MODULEINFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let start = info.lpBaseOfDll.addr();
    let end = start + info.SizeOfImage as usize;
    // The buffer holds an entry count, then one entry per resident page: its address in the
    // upper bits and, in bit 8, whether the page is shared.
    let mut entries = 8192usize;
    while entries <= ENTRIES {
        let mut buffer = vec![0usize; entries + 1];
        // SAFETY: `buffer` is writable for the byte length passed.
        if unsafe {
            QueryWorkingSet(
                GetCurrentProcess(),
                buffer.as_mut_ptr().cast(),
                (buffer.len() * std::mem::size_of::<usize>()) as u32,
            )
        } != 0
        {
            let count = buffer[0].min(entries);
            let pages = buffer[1..=count]
                .iter()
                .filter(|entry| {
                    let address = **entry & !(PAGE - 1);
                    (start..end).contains(&address) && **entry & (1 << 8) != 0
                })
                .count();
            return Ok((pages * PAGE) as u64);
        }
        // A working set larger than the buffer reports ERROR_BAD_LENGTH; anything else fails.
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(windows_sys::Win32::Foundation::ERROR_BAD_LENGTH as i32) {
            return Err(error);
        }
        entries *= 4;
    }
    Err(std::io::Error::other("working set larger than expected"))
}
/// Resident file pages of the program's own mappings (`/proc/self/smaps`).
#[cfg(target_os = "linux")]
fn program_resident() -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata("/proc/self/exe")?.ino().to_string();
    let smaps = std::fs::read_to_string("/proc/self/smaps")?;
    let (mut ours, mut total) = (false, 0u64);
    let kib = |line: &str, key: &str| {
        line.strip_prefix(key)
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
    };
    for line in smaps.lines() {
        // A mapping's header starts with its address range; its fields follow.
        if line
            .split_whitespace()
            .next()
            .is_some_and(|f| f.contains('-'))
        {
            ours = line.split_whitespace().nth(4) == Some(inode.as_str());
        } else if ours {
            // File pages: resident minus the private copies written pages became.
            if let Some(rss) = kib(line, "Rss:") {
                total += rss;
            } else if let Some(anonymous) = kib(line, "Anonymous:") {
                total -= anonymous.min(total);
            }
        }
    }
    Ok(total * 1024)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn program_resident() -> std::io::Result<u64> {
    Err(std::io::ErrorKind::Unsupported.into())
}
/// What the system reports. Resident memory includes the program's and shared libraries'
/// pages, which other processes may share and the system can drop and reload; the private
/// part is held by this process alone.
fn system(uptime: f64, previous: &mut Option<(Instant, f64)>) -> Value {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let kib = |key| status_kib(&status, key).map(|v| v * 1024);
        let cpu = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|stat| {
                // Fields after the parenthesized command name; utime and stime are 14 and 15.
                let rest = stat.rsplit_once(')')?.1;
                let fields: Vec<&str> = rest.split_whitespace().collect();
                let ticks: f64 =
                    fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?;
                // SAFETY: sysconf has no preconditions.
                let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
                (hz > 0).then(|| ticks / hz as f64)
            });
        let recent = cpu.and_then(|seconds| share(previous, seconds));
        json!({
            "rss_bytes": kib("VmRSS:"),
            "private_resident_bytes": kib("RssAnon:"),
            "rss_peak_bytes": kib("VmHWM:"),
            "virtual_bytes": kib("VmSize:"),
            "threads": status_kib(&status, "Threads:"),
            "cpu_seconds": cpu.map(|c| (c * 100.0).round() / 100.0),
            "cpu_percent_average": cpu.filter(|_| uptime > 0.0).map(|c| (c / uptime * 1000.0).round() / 10.0),
            "cpu_percent_since_previous_request": recent.map(|p| (p * 10.0).round() / 10.0),
            "executable_bytes": std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()),
        })
    }
    // Windows reports the working set as resident memory and the private working set as its
    // private part; its accounting differs from Linux.
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::FILETIME,
            System::{ProcessStatus::*, Threading::*},
        };
        let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
        let mut query = |size: usize| {
            counters.cb = size as u32;
            // SAFETY: the pseudo handle needs no closing; `counters` is at least `size` bytes and
            // begins with the PROCESS_MEMORY_COUNTERS fields that every structure version shares.
            (unsafe {
                GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), size as u32)
            }) != 0
        };
        // The private working set needs Windows 10 or 11 22H2 with the September 2023 update;
        // earlier versions refuse the larger structure and still report the working set.
        let private = query(std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>());
        let memory = private || query(std::mem::size_of::<PROCESS_MEMORY_COUNTERS>());
        let empty = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (empty, empty, empty, empty);
        // SAFETY: all four outputs are valid FILETIME buffers.
        let cpu = (unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } != 0)
            .then(|| {
                let ticks =
                    |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
                // FILETIME counts 100-nanosecond intervals.
                (ticks(kernel) + ticks(user)) as f64 / 1e7
            });
        let recent = cpu.and_then(|seconds| share(previous, seconds));
        json!({
            "rss_bytes": memory.then_some(counters.WorkingSetSize as u64),
            "private_resident_bytes": private.then_some(counters.PrivateWorkingSetSize as u64),
            "rss_peak_bytes": memory.then_some(counters.PeakWorkingSetSize as u64),
            "cpu_seconds": cpu.map(|c| (c * 100.0).round() / 100.0),
            "cpu_percent_average": cpu.filter(|_| uptime > 0.0).map(|c| (c / uptime * 1000.0).round() / 10.0),
            "cpu_percent_since_previous_request": recent.map(|p| (p * 10.0).round() / 10.0),
            "executable_bytes": std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()),
        })
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (uptime, previous);
        json!({"rss_bytes": null, "private_resident_bytes": null, "rss_peak_bytes": null,
            "cpu_seconds": null, "cpu_percent_average": null, "cpu_percent_since_previous_request": null,
            "executable_bytes": std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len())})
    }
}

/// The CPU share in percent of one core since the reading in `previous`, which becomes this
/// one; none for a first reading or one less than half a second after it.
#[cfg(any(target_os = "linux", windows))]
fn share(previous: &mut Option<(Instant, f64)>, seconds: f64) -> Option<f64> {
    let now = Instant::now();
    let share = previous.and_then(|(at, before)| {
        let elapsed = now.duration_since(at).as_secs_f64();
        (elapsed >= 0.5).then(|| (seconds - before) / elapsed * 100.0)
    });
    *previous = Some((now, seconds));
    share
}

/// Database files and free space on the data directory's file system.
pub fn storage(data_dir: &Path) -> Value {
    let used: u64 = ["zeesm.sqlite", "zeesm.sqlite-wal", "zeesm.sqlite-shm"]
        .iter()
        .filter_map(|name| std::fs::metadata(data_dir.join(name)).ok())
        .map(|m| m.len())
        .sum();
    #[cfg(unix)]
    let free = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(data_dir.as_os_str().as_bytes())
            .ok()
            .and_then(|path| {
                let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
                // SAFETY: `path` is NUL-terminated and `stat` is a valid output buffer.
                (unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0).then(|| {
                    // The field widths differ between 32- and 64-bit targets.
                    #[allow(clippy::unnecessary_cast)]
                    let free = stat.f_bavail as u64 * stat.f_frsize as u64;
                    free
                })
            })
    };
    #[cfg(windows)]
    let free = {
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<u16> = data_dir.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: `path` is NUL-terminated; the unused totals may be null.
        (unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } != 0)
            .then_some(free)
    };
    #[cfg(not(any(unix, windows)))]
    let free: Option<u64> = None;
    json!({"database_bytes": used, "free_bytes": free})
}

/// Compiled optional features, so a client knows what this build can do.
pub fn features() -> Vec<&'static str> {
    [
        ("ui", cfg!(feature = "ui")),
        ("mqtt", cfg!(feature = "mqtt")),
        ("mcp", cfg!(feature = "mcp")),
        ("zha", cfg!(feature = "zha")),
        ("radio-znp", cfg!(feature = "radio-znp")),
        ("radio-ezsp", cfg!(feature = "radio-ezsp")),
        ("radio-deconz", cfg!(feature = "radio-deconz")),
        ("radio-xbee", cfg!(feature = "radio-xbee")),
        ("radio-espzb", cfg!(feature = "radio-espzb")),
        ("radio-zhs", cfg!(feature = "radio-zhs")),
        ("self-update", cfg!(feature = "self-update")),
    ]
    .into_iter()
    .filter_map(|(name, on)| on.then_some(name))
    .collect()
}
