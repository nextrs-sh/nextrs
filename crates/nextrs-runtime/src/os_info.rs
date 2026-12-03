//! Host facts for `node:os` (`hostname`, `release`, `homedir`, `cpus`), read
//! as Node.js (libuv) reads them on Linux. Returning a path grants nothing:
//! the read policy (`sandbox.rs`) is unchanged, and no environment variable
//! other than `HOME` (for `homedir`, as `uv_os_homedir`) is consulted.

use std::ffi::CStr;

use deno_core::op2;
use serde::Serialize;

/// `os.hostname()`: `gethostname(2)` (`uv_os_gethostname`).
#[op2]
#[string]
pub(crate) fn op_nextrs_os_hostname() -> String {
    hostname()
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname writes at
    // most that many bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// `os.release()`: `uname(2)`'s release (`uv_os_uname`).
#[op2]
#[string]
pub(crate) fn op_nextrs_os_release() -> String {
    release()
}

fn release() -> String {
    // SAFETY: utsname is plain data; uname fills it.
    let mut name: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut name) } != 0 {
        return String::new();
    }
    // SAFETY: uname NUL-terminates the field.
    unsafe { CStr::from_ptr(name.release.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// `os.homedir()`: `HOME` of the server process if set and not empty,
/// otherwise the user database (`uv_os_homedir`).
#[op2]
#[string]
pub(crate) fn op_nextrs_os_homedir() -> String {
    homedir()
}

fn homedir() -> String {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return home.to_string_lossy().into_owned();
    }
    passwd_dir().unwrap_or_default()
}

fn passwd_dir() -> Option<String> {
    let mut buf = vec![0u8; 4096];
    // SAFETY: passwd is plain data; getpwuid_r fills it with pointers into
    // `buf`, which outlives every read below.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r NUL-terminates pw_dir inside `buf`.
    Some(
        unsafe { CStr::from_ptr(pwd.pw_dir) }
            .to_string_lossy()
            .into_owned(),
    )
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct CpuTimes {
    user: u64,
    nice: u64,
    sys: u64,
    idle: u64,
    irq: u64,
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Cpu {
    model: String,
    speed: u64,
    times: CpuTimes,
}

/// `os.cpus()`: one entry per online CPU of the host, with its model,
/// speed in MHz and times in milliseconds, as libuv reads them
/// (`/proc/stat`, `/proc/cpuinfo`, `cpufreq`). These describe the host;
/// a container's CPU quota is not reflected (as in Node.js).
#[op2]
#[serde]
pub(crate) fn op_nextrs_os_cpus() -> Vec<Cpu> {
    host_cpus()
}

fn host_cpus() -> Vec<Cpu> {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let ms_per_tick = if ticks > 0 { 1000 / ticks as u64 } else { 10 };
    cpus(&stat, &cpuinfo, ms_per_tick, |n| {
        std::fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{n}/cpufreq/scaling_cur_freq"
        ))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|khz| khz / 1000)
    })
}

fn cpus(
    stat: &str,
    cpuinfo: &str,
    ms_per_tick: u64,
    cpufreq_mhz: impl Fn(usize) -> Option<u64>,
) -> Vec<Cpu> {
    // Per-processor blocks of /proc/cpuinfo, by "processor" number.
    let mut models = std::collections::HashMap::new();
    let mut mhz = std::collections::HashMap::new();
    let mut current: Option<usize> = None;
    for line in cpuinfo.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "processor" => current = value.parse().ok(),
            "model name" => {
                if let Some(n) = current {
                    models.insert(n, value.to_owned());
                }
            }
            "cpu MHz" => {
                if let (Some(n), Ok(v)) = (current, value.parse::<f64>()) {
                    mhz.insert(n, v as u64);
                }
            }
            _ => {}
        }
    }
    stat.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("cpu")?;
            let (num, fields) = rest.split_once(' ')?;
            let n: usize = num.parse().ok()?;
            let v: Vec<u64> = fields
                .split_whitespace()
                .map(|f| f.parse().unwrap_or(0))
                .collect();
            let field = |i: usize| v.get(i).copied().unwrap_or(0) * ms_per_tick;
            Some(Cpu {
                model: models.get(&n).cloned().unwrap_or_else(|| "unknown".into()),
                speed: cpufreq_mhz(n).or_else(|| mhz.get(&n).copied()).unwrap_or(0),
                times: CpuTimes {
                    user: field(0),
                    nice: field(1),
                    sys: field(2),
                    idle: field(3),
                    irq: field(5),
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpus_read_proc_stat_and_cpuinfo_as_libuv_does() {
        let stat = "cpu  10 1 5 100 0 2 0 0 0 0\n\
                    cpu0 4 0 2 50 0 1 0 0 0 0\n\
                    cpu1 6 1 3 50 0 1 0 0 0 0\n\
                    intr 123\n";
        let cpuinfo = "processor\t: 0\nmodel name\t: Test CPU\ncpu MHz\t\t: 2400.123\n\n\
                       processor\t: 1\nmodel name\t: Test CPU\ncpu MHz\t\t: 2500.0\n";
        let got = cpus(stat, cpuinfo, 10, |n| (n == 1).then_some(3000));
        assert_eq!(got.len(), 2, "the aggregate `cpu` line is not a CPU");
        assert_eq!(got[0].model, "Test CPU");
        assert_eq!(got[0].speed, 2400, "cpuinfo MHz without cpufreq");
        assert_eq!(got[1].speed, 3000, "cpufreq first");
        assert_eq!(
            got[0].times,
            CpuTimes {
                user: 40,
                nice: 0,
                sys: 20,
                idle: 500,
                irq: 10
            }
        );
    }

    #[test]
    fn host_values_are_read() {
        assert!(!hostname().is_empty());
        assert!(release().contains('.'));
        assert!(homedir().starts_with('/'));
        assert!(!host_cpus().is_empty());
    }
}
