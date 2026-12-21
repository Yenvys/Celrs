//! Lightweight zero-dependency process & host resource stats (Linux & Windows).

#[derive(Debug, Clone, Default)]
pub struct SystemStats {
    pub os: &'static str,
    pub arch: &'static str,
    pub cpu_cores: usize,
    pub cpu_model: Option<String>,
    pub load_avg: Option<[f64; 3]>,
    pub proc_rss_kb: Option<u64>,
    pub mem_total_kb: Option<u64>,
    pub mem_avail_kb: Option<u64>,
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

pub fn collect_stats() -> SystemStats {
    let cpu_cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);

    #[cfg(target_os = "linux")]
    let (cpu_model, load_avg, proc_rss_kb, mem_total_kb, mem_avail_kb) = (
        linux_cpu_model(),
        linux_load_avg(),
        rss_kb(),
        linux_meminfo_kb("MemTotal:"),
        linux_meminfo_kb("MemAvailable:"),
    );

    #[cfg(target_os = "windows")]
    let (cpu_model, load_avg, proc_rss_kb, mem_total_kb, mem_avail_kb) = {
        let (total, avail) = windows_mem_kb();
        (
            std::env::var("PROCESSOR_IDENTIFIER")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            None,
            rss_kb(),
            total,
            avail,
        )
    };

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let (cpu_model, load_avg, proc_rss_kb, mem_total_kb, mem_avail_kb) =
        (None, None, None, None, None);

    SystemStats {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        cpu_cores,
        cpu_model,
        load_avg,
        proc_rss_kb,
        mem_total_kb,
        mem_avail_kb,
    }
}

pub fn rss_kb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        parse_proc_kb("/proc/self/status", "VmRSS:")
    }
    #[cfg(target_os = "windows")]
    {
        windows_rss_kb()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn parse_proc_kb(path: &str, prefix: &str) -> Option<u64> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix(prefix) {
            let digits: String = rest
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(kb) = digits.parse::<u64>() {
                return Some(kb);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn linux_meminfo_kb(prefix: &str) -> Option<u64> {
    parse_proc_kb("/proc/meminfo", prefix)
}

#[cfg(target_os = "linux")]
fn linux_load_avg() -> Option<[f64; 3]> {
    let raw = std::fs::read_to_string("/proc/loadavg").ok()?;
    let mut parts = raw.split_whitespace();
    let a = parts.next()?.parse().ok()?;
    let b = parts.next()?.parse().ok()?;
    let c = parts.next()?.parse().ok()?;
    Some([a, b, c])
}

#[cfg(target_os = "linux")]
fn linux_cpu_model() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("model name")
            && let Some((_, val)) = rest.split_once(':')
        {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    fn K32GetProcessMemoryInfo(
        process: *mut std::ffi::c_void,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
fn windows_mem_kb() -> (Option<u64>, Option<u64>) {
    let mut mem = std::mem::MaybeUninit::<MemoryStatusEx>::zeroed();
    unsafe {
        (*mem.as_mut_ptr()).dw_length = std::mem::size_of::<MemoryStatusEx>() as u32;
        if GlobalMemoryStatusEx(mem.as_mut_ptr()) != 0 {
            let mem = mem.assume_init();
            return (
                Some(mem.ull_total_phys / 1024),
                Some(mem.ull_avail_phys / 1024),
            );
        }
    }
    (None, None)
}

#[cfg(target_os = "windows")]
fn windows_rss_kb() -> Option<u64> {
    let mut counters = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    unsafe {
        (*counters.as_mut_ptr()).cb = cb;
        let proc = GetCurrentProcess();
        if K32GetProcessMemoryInfo(proc, counters.as_mut_ptr(), cb) != 0 {
            let counters = counters.assume_init();
            return Some((counters.working_set_size / 1024) as u64);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_process_and_system_memory_stats() {
        let stats = collect_stats();
        assert!(stats.cpu_cores >= 1);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            assert!(stats.proc_rss_kb.is_some());
            assert!(stats.mem_total_kb.is_some());
        }
    }
}
