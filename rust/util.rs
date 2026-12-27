// ============================================================================
//  util.rs —— 底层 IO / 时间 / 日志 / 外部命令 / libc 绑定（零第三方 crate）
// ============================================================================
#![allow(static_mut_refs)]

use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;

use crate::state::st;

pub type CInt = i32;

extern "C" {
    pub fn prctl(option: CInt, a2: u64, a3: u64, a4: u64, a5: u64) -> CInt;
    pub fn flock(fd: CInt, op: CInt) -> CInt;
    pub fn kill(pid: CInt, sig: CInt) -> CInt;
    pub fn getpid() -> CInt;
    pub fn fork() -> CInt;
    pub fn setsid() -> CInt;
    pub fn setpgid(pid: CInt, pgid: CInt) -> CInt;
    pub fn _exit(code: CInt) -> !;
    pub fn dup2(a: CInt, b: CInt) -> CInt;
    pub fn fcntl(fd: CInt, cmd: CInt, arg: CInt) -> CInt;
    pub fn open(path: *const std::ffi::c_char, flags: CInt, ...) -> CInt;
    pub fn chdir(p: *const u8) -> CInt;
    pub fn close(fd: CInt) -> CInt;
    pub fn read(fd: CInt, buf: *mut std::ffi::c_void, n: usize) -> isize;
    pub fn write(fd: CInt, buf: *const std::ffi::c_void, n: usize) -> isize;
    pub fn pipe2(fds: *mut CInt, flags: CInt) -> CInt;
    pub fn execvp(file: *const std::ffi::c_char, argv: *const *const std::ffi::c_char) -> CInt;
    pub fn execv(path: *const std::ffi::c_char, argv: *const *const std::ffi::c_char) -> CInt;
    pub fn waitpid(pid: CInt, status: *mut CInt, options: CInt) -> CInt;
    pub fn signal(sig: CInt, handler: usize) -> usize;
    pub fn poll(fds: *mut PollFd, nfds: u64, timeout: CInt) -> CInt;
    pub fn clock_gettime(clk_id: CInt, tp: *mut Timespec) -> CInt;
    pub fn umask(mask: u32) -> u32;
    pub fn geteuid() -> u32;
    pub fn inotify_init1(flags: CInt) -> CInt;
    pub fn inotify_add_watch(fd: CInt, path: *const std::ffi::c_char, mask: u32) -> CInt;
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

pub const POLLIN: i16 = 1;
pub const POLLERR: i16 = 8;
pub const POLLHUP: i16 = 16;
pub const POLLNVAL: i16 = 32;
pub const CLOCK_BOOTTIME: CInt = 7;
pub const F_DUPFD_CLOEXEC: CInt = 1030;
pub const O_WRONLY: CInt = 1;
pub const EINTR: CInt = 4;
pub const PR_SET_PDEATHSIG: CInt = 1;
pub const PR_SET_NAME: CInt = 15;
pub const PR_SET_TIMERSLACK: CInt = 29;
pub const LOCK_EX: CInt = 2;
pub const LOCK_NB: CInt = 4;
pub const SIGTERM: CInt = 15;
pub const SIGKILL: CInt = 9;
pub const SIGINT: CInt = 2;
pub const SIGHUP: CInt = 1;
pub const SIGPIPE: CInt = 13;
pub const SIG_DFL: usize = 0;
pub const SIG_IGN: usize = 1;
pub const O_CLOEXEC: CInt = 0o2000000;
pub const O_NONBLOCK: CInt = 0o4000;
pub const WNOHANG: CInt = 1;

pub fn cstr(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

// -------------------------------------------------------------------- io ----
pub fn rdline(path: &str) -> Option<String> {
    let b = fs::read(path).ok()?;
    if b.is_empty() {
        return None;
    }
    let end = b.iter().position(|&c| c == b'\n').unwrap_or(b.len());
    let s = String::from_utf8_lossy(&b[..end]);
    Some(s.trim_matches(|c| c == ' ' || c == '\t' || c == '\r').to_string())
}

pub fn read_all(path: &str) -> Option<String> {
    let b = fs::read(path).ok()?;
    if b.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&b).to_string())
}

pub fn rdnum(path: &str) -> i64 {
    match rdline(path) {
        Some(s) => parse_leading_num(&s),
        None => -1,
    }
}

pub fn parse_leading_num(s: &str) -> i64 {
    let b = s.trim_start().as_bytes();
    let mut i = 0;
    let mut neg = false;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        neg = b[i] == b'-';
        i += 1;
    }
    let start = i;
    let mut v: i64 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add((b[i] - b'0') as i64);
        i += 1;
    }
    if i == start {
        return -1;
    }
    if neg { -v } else { v }
}

pub fn wrp(path: &str, value: &str) -> bool {
    let mut f = match fs::OpenOptions::new().write(true).truncate(true).open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if f.write_all(value.as_bytes()).is_err() {
        return false;
    }
    if let Some(trace) = st().trace.as_ref() {
        if let Ok(mut tf) = fs::OpenOptions::new().create(true).append(true).open(trace) {
            let _ = writeln!(tf, "{} <- {}", path, value);
        }
    }
    true
}

pub fn wrl(path: &str, v: i64) -> bool {
    wrp(path, &v.to_string())
}

pub fn exists(path: &str) -> bool {
    fs::metadata(path).is_ok()
}

pub fn writable(path: &str) -> bool {
    match fs::metadata(path) {
        Ok(md) if md.is_file() => fs::OpenOptions::new().write(true).open(path).is_ok(),
        _ => false,
    }
}

pub fn readable(path: &str) -> bool {
    fs::File::open(path).is_ok()
}

pub fn is_dir(path: &str) -> bool {
    fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

pub fn mtime(path: &str) -> (i64, i64) {
    match fs::metadata(path) {
        Ok(m) => (m.mtime(), m.mtime_nsec()),
        Err(_) => (0, 0),
    }
}

pub fn mkdir_p(path: &str) {
    let _ = fs::create_dir_all(path);
}

pub fn write_atomic(path: &str, data: &[u8], sync: bool) -> bool {
    let tmp = format!("{}.tmp{}", path, unsafe { getpid() });
    let ok = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        if sync {
            f.sync_all()?;
        }
        Ok(())
    })();
    if ok.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

// ------------------------------------------------------------------- 时间 ----
pub fn now_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn init_tz() {
    if let Some((out, 0)) = run_argv(&["date", "+%z"], 1500, 64) {
        let t = out.trim();
        if t.len() == 5 && (t.starts_with('+') || t.starts_with('-')) {
            let h: i64 = t[1..3].parse().unwrap_or(0);
            let m: i64 = t[3..5].parse().unwrap_or(0);
            let off = (h * 3600 + m * 60) * if t.starts_with('-') { -1 } else { 1 };
            st().tz_off = off;
        }
    }
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn ts_string() -> String {
    let t = now_s() + st().tz_off;
    let days = t.div_euclid(86400);
    let sec = t.rem_euclid(86400);
    let (_, m, d) = civil(days);
    format!("{:02}-{:02} {:02}:{:02}:{:02}", m, d, sec / 3600, (sec / 60) % 60, sec % 60)
}

pub fn file_ts_string() -> String {
    let t = now_s() + st().tz_off;
    let days = t.div_euclid(86400);
    let sec = t.rem_euclid(86400);
    let (y, m, d) = civil(days);
    format!("{:04}{:02}{:02}_{:02}{:02}{:02}", y, m, d, sec / 3600, (sec / 60) % 60, sec % 60)
}

// ------------------------------------------------------------------- 日志 ----
const LOG_MAX: u64 = 512 * 1024;

pub fn logmsg(msg: &str) {
    let line = format!("{} {}\n", ts_string(), msg);
    let p = st().p.log.clone();
    if p.is_empty() {
        return;
    }
    st().log_writes += 1;
    if st().log_writes % 128 == 1 {
        log_rotate();
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn logv(msg: &str) {
    if st().c.log_level >= 2 {
        logmsg(msg);
    }
}

pub fn log_rotate() {
    let p = st().p.log.clone();
    if let Ok(md) = fs::metadata(&p) {
        if md.len() > LOG_MAX {
            let _ = fs::rename(&p, format!("{}.1", p));
        }
    }
}

// ------------------------------------------------------------- 进程/时钟 ----
pub fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    match fs::read(format!("/proc/{}/stat", pid)) {
        Ok(b) => {
            let s = String::from_utf8_lossy(&b);
            match s.rfind(')') {
                Some(pos) => match s[pos + 1..].trim_start().chars().next() {
                    Some(ch) => ch != 'Z' && ch != 'X',
                    None => false,
                },
                None => false,
            }
        }
        Err(_) => false,
    }
}

pub fn boot_id() -> String {
    let p = format!("{}/sys/kernel/random/boot_id", st().p.proc_);
    rdline(&p)
        .or_else(|| rdline("/proc/sys/kernel/random/boot_id"))
        .unwrap_or_default()
}

pub fn now_boottime_ms() -> u64 {
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { clock_gettime(CLOCK_BOOTTIME, &mut ts) } == 0 && ts.tv_sec >= 0 {
        let ms = (ts.tv_sec as u64)
            .saturating_mul(1000)
            .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000_000);
        return ms.max(1);
    }
    1
}

pub fn acquire_wakelock(name: &str) -> bool {
    let p = format!("{}/power/wake_lock", st().p.sys);
    exists(&p) && wrp(&p, name)
}

pub fn release_wakelock(name: &str) -> bool {
    let p = format!("{}/power/wake_unlock", st().p.sys);
    exists(&p) && wrp(&p, name)
}

pub fn atoi_safe(s: &str, def: i32) -> i32 {
    let t = s.trim();
    let rest = t.strip_prefix('-').or_else(|| t.strip_prefix('+')).unwrap_or(t);
    if !rest.as_bytes().first().map(|b| b.is_ascii_digit()).unwrap_or(false) {
        return def;
    }
    let v = parse_leading_num(t);
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

// ------------------------------------------------------------- 外部命令 ----
pub fn run_argv(argv: &[&str], timeout_ms: u64, max_out: usize) -> Option<(String, i32)> {
    run_argv_impl(argv, timeout_ms, max_out, false).map(|(b, c)| (String::from_utf8_lossy(&b).to_string(), c))
}

pub fn run_argv_merged(argv: &[&str], timeout_ms: u64, max_out: usize) -> Option<(String, i32)> {
    run_argv_impl(argv, timeout_ms, max_out, true).map(|(b, c)| (String::from_utf8_lossy(&b).to_string(), c))
}

fn move_above_stdio(fd: CInt) -> CInt {
    if !(0..3).contains(&fd) {
        return fd;
    }
    let nfd = unsafe { fcntl(fd, F_DUPFD_CLOEXEC, 3) };
    if nfd >= 3 {
        unsafe { close(fd) };
        nfd
    } else {
        fd
    }
}

unsafe fn child_reset_oom_adj() {
    const PATH: &[u8] = b"/proc/self/oom_score_adj\0";
    const ZERO: &[u8] = b"0";
    let fd = open(PATH.as_ptr() as *const std::ffi::c_char, O_WRONLY | O_CLOEXEC, 0u32);
    if fd >= 0 {
        let _ = write(fd, ZERO.as_ptr() as *const std::ffi::c_void, ZERO.len());
        close(fd);
    }
}

fn run_argv_impl(argv: &[&str], timeout_ms: u64, max_out: usize, merge_stderr: bool) -> Option<(Vec<u8>, i32)> {
    if argv.is_empty() {
        return None;
    }
    let cargs: Vec<CString> = argv.iter().map(|s| CString::new(*s).ok()).collect::<Option<_>>()?;
    let mut ptrs: Vec<*const std::ffi::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let fallback = CString::new(format!("/system/bin/{}", argv[0].rsplit('/').next().unwrap_or(argv[0]))).ok()?;
    let devnull_raw = unsafe {
        const DN: &[u8] = b"/dev/null\0";
        open(DN.as_ptr() as *const std::ffi::c_char, 2 | O_CLOEXEC, 0u32)
    };
    if devnull_raw < 0 {
        return None;
    }
    let dn = move_above_stdio(devnull_raw);
    let mut fds = [0 as CInt; 2];
    if unsafe { pipe2(fds.as_mut_ptr(), O_CLOEXEC) } != 0 {
        unsafe { close(dn) };
        return None;
    }
    fds[0] = move_above_stdio(fds[0]);
    fds[1] = move_above_stdio(fds[1]);
    let pid = unsafe { fork() };
    if pid < 0 {
        unsafe {
            close(dn);
            close(fds[0]);
            close(fds[1]);
        }
        return None;
    }
    if pid == 0 {
        unsafe {
            setpgid(0, 0);
            signal(SIGPIPE, SIG_DFL);
            signal(SIGTERM, SIG_DFL);
            signal(SIGINT, SIG_DFL);
            child_reset_oom_adj();
            dup2(dn, 0);
            dup2(fds[1], 1);
            dup2(if merge_stderr { fds[1] } else { dn }, 2);
            execvp(ptrs[0], ptrs.as_ptr());
            execv(fallback.as_ptr(), ptrs.as_ptr());
            _exit(127);
        }
    }
    unsafe {
        setpgid(pid, pid);
        close(fds[1]);
        close(dn);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let mut out: Vec<u8> = Vec::new();
    let mut killed = false;
    let mut buf = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            unsafe { kill(-pid, SIGKILL) };
            killed = true;
            break;
        }
        let mut pfd = [PollFd { fd: fds[0], events: POLLIN, revents: 0 }];
        let n = unsafe { poll(pfd.as_mut_ptr(), 1, left.as_millis().min(i32::MAX as u128) as i32) };
        if n <= 0 {
            continue;
        }
        let r = unsafe { read(fds[0], buf.as_mut_ptr() as *mut std::ffi::c_void, buf.len()) };
        if r < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            break;
        }
        if r == 0 {
            break;
        }
        out.extend_from_slice(&buf[..r as usize]);
        if out.len() >= max_out {
            unsafe { kill(-pid, SIGKILL) };
            killed = true;
            break;
        }
    }
    unsafe { close(fds[0]) };
    let mut status: CInt = 0;
    loop {
        let w = unsafe { waitpid(pid, &mut status, WNOHANG) };
        if w == pid {
            break;
        }
        if w < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            break;
        }
        if std::time::Instant::now() >= deadline {
            unsafe { kill(-pid, SIGKILL) };
            loop {
                let wr = unsafe { waitpid(pid, &mut status, 0) };
                if wr == pid || (wr < 0 && std::io::Error::last_os_error().raw_os_error() != Some(EINTR)) {
                    break;
                }
            }
            killed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let code = if killed {
        -2
    } else if status & 0x7f != 0 {
        128 + (status & 0x7f)
    } else {
        (status >> 8) & 0xff
    };
    Some((out, code))
}

pub fn run_first_line(argv: &[&str], timeout_ms: u64) -> Option<String> {
    let (s, _) = run_argv(argv, timeout_ms, 256 * 1024)?;
    s.lines().map(|l| l.trim()).find(|l| !l.is_empty()).map(|l| l.to_string())
}

// -------------------------------------------------- 进程脱离 & Android cgroup 逃逸 ----
pub fn parse_cgroup_mounts(mounts_txt: &str) -> Vec<String> {
    let mut v2: Vec<String> = Vec::new();
    let mut v1: Vec<String> = Vec::new();
    for line in mounts_txt.lines() {
        let mut it = line.split_whitespace();
        let Some(_dev) = it.next() else { continue };
        let Some(mp) = it.next() else { continue };
        let Some(fstype) = it.next() else { continue };
        if fstype != "cgroup2" && fstype != "cgroup" {
            continue;
        }
        let clean = mp.replace("\\040", " ");
        let dst = if fstype == "cgroup2" { &mut v2 } else { &mut v1 };
        if !dst.iter().any(|x| x == &clean) {
            dst.push(clean);
        }
    }
    for mp in v1 {
        if !v2.iter().any(|x| x == &mp) {
            v2.push(mp);
        }
    }
    v2
}

pub fn needs_cgroup_escape(proc_cgroup_txt: &str) -> bool {
    proc_cgroup_txt.lines().any(|line| {
        line.rsplit_once(':')
            .map(|(_, path)| {
                let p = path.trim();
                !p.is_empty() && p != "/"
            })
            .unwrap_or(false)
    })
}

pub fn format_cgroup_summary(proc_cgroup_txt: &str) -> String {
    let parts: Vec<&str> = proc_cgroup_txt.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    if parts.is_empty() {
        "n/a".into()
    } else {
        parts.join("; ")
    }
}

pub fn current_cgroup_summary() -> String {
    let raw = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    format_cgroup_summary(&raw)
}

fn write_cgroup_pid(path: &str, pid_bytes: &[u8]) -> bool {
    match fs::OpenOptions::new().write(true).open(path) {
        Ok(mut f) => f.write_all(pid_bytes).is_ok(),
        Err(_) => false,
    }
}

pub fn escape_cgroup_roots(mounts: &[String], pid: CInt) -> usize {
    let pid_s = pid.to_string();
    let pid_b = pid_s.as_bytes();
    let mut moved = 0usize;
    for mp in mounts {
        let base = mp.trim_end_matches('/');
        if base.is_empty() {
            continue;
        }
        let cands = [
            format!("{}/cgroup.procs", base),
            format!("{}/system/uid_0/cgroup.procs", base),
            format!("{}/uid_0/cgroup.procs", base),
            format!("{}/tasks", base),
        ];
        for cand in &cands {
            if write_cgroup_pid(cand, pid_b) {
                moved += 1;
                break;
            }
        }
    }
    moved
}

/// 将进程从调用方 App cgroup（如 KSU 管理器 `/sys/fs/cgroup/apps/uid_*/pid_*`
/// 及 ColorOS `/dev/freezer`、`/dev/cpuset`、`/dev/cpuctl`、`/dev/blkio`）迁回根 cgroup，
/// 防止清理管理器后台时触发 Android `cgroup.kill` / `KillProcessGroup` 或 Hans 墓碑冻结误杀守护进程。
pub fn escape_app_cgroup() -> Option<(String, String)> {
    if std::env::var_os("OP15CHG_SYS_ROOT").is_some() || std::env::var_os("OP15CHG_PROC_ROOT").is_some() {
        return None;
    }
    if unsafe { geteuid() } != 0 {
        return None;
    }
    let before_raw = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    if !needs_cgroup_escape(&before_raw) {
        return None;
    }
    let mounts_raw = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut mounts = parse_cgroup_mounts(&mounts_raw);
    for fallback in [
        "/sys/fs/cgroup",
        "/dev/freezer",
        "/dev/cpuset",
        "/dev/cpuctl",
        "/dev/blkio",
        "/acct",
        "/dev/cg2_bpf",
        "/dev/memcg",
        "/dev/stune",
    ] {
        if !mounts.iter().any(|x| x == fallback) && is_dir(fallback) {
            mounts.push(fallback.to_string());
        }
    }
    let _ = escape_cgroup_roots(&mounts, unsafe { getpid() });
    let after_raw = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    Some((format_cgroup_summary(&before_raw), format_cgroup_summary(&after_raw)))
}

/// 关闭全部继承自父进程（如 ksu.exec / libsu / sh）的 >=3 冗余文件描述符，避免管道阻塞或锁泄漏。
pub fn close_extra_fds() {
    let mut fds: Vec<CInt> = Vec::new();
    if let Ok(rd) = fs::read_dir("/proc/self/fd") {
        for entry in rd.flatten() {
            if let Ok(fd) = entry.file_name().to_string_lossy().parse::<CInt>() {
                if fd >= 3 {
                    fds.push(fd);
                }
            }
        }
    } else {
        for fd in 3..=1024 {
            fds.push(fd);
        }
    }
    for fd in fds {
        unsafe {
            close(fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_coloros17_cgroup_mounts_with_v2_first() {
        let mounts = "\
none /dev/blkio cgroup rw,nosuid,nodev,noexec,relatime,blkio 0 0
none /sys/fs/cgroup cgroup2 rw,nosuid,nodev,noexec,relatime,memory_recursiveprot 0 0
none /dev/cpuctl cgroup rw,nosuid,nodev,noexec,relatime,cpu 0 0
none /dev/cpuset cgroup rw,nosuid,nodev,noexec,relatime,cpuset,noprefix,cpuset_v2_mode 0 0
none /dev/freezer cgroup rw,relatime,freezer 0 0
tmpfs /dev tmpfs rw,nosuid,relatime 0 0
";
        let got = parse_cgroup_mounts(mounts);
        assert_eq!(
            got,
            vec!["/sys/fs/cgroup", "/dev/blkio", "/dev/cpuctl", "/dev/cpuset", "/dev/freezer"]
        );
    }

    #[test]
    fn detects_app_cgroup_vs_root_cgroup() {
        let root_cg = "4:freezer:/\n3:cpuset:/\n2:cpu:/\n1:blkio:/\n0::/\n";
        assert!(!needs_cgroup_escape(root_cg));

        let app_cg = "4:freezer:/thaw\n3:cpuset:/top-app\n2:cpu:/top-app\n1:blkio:/\n0::/apps/uid_10350/pid_18234\n";
        assert!(needs_cgroup_escape(app_cg));
    }

    #[test]
    fn escapes_cgroup_roots_into_procs_and_fallback() {
        let base = std::env::temp_dir().join(format!("op15c_cg_test_{}", unsafe { getpid() }));
        let _ = fs::remove_dir_all(&base);
        let cg2 = base.join("cg2");
        let frz = base.join("freezer");
        let fb = base.join("v2_fb/system/uid_0");
        fs::create_dir_all(&cg2).unwrap();
        fs::create_dir_all(&frz).unwrap();
        fs::create_dir_all(&fb).unwrap();
        fs::write(cg2.join("cgroup.procs"), "").unwrap();
        fs::write(frz.join("cgroup.procs"), "").unwrap();
        fs::write(fb.join("cgroup.procs"), "").unwrap();

        let mounts = vec![
            cg2.to_string_lossy().into_owned(),
            frz.to_string_lossy().into_owned(),
            base.join("v2_fb").to_string_lossy().into_owned(),
        ];
        let moved = escape_cgroup_roots(&mounts, 4242);
        assert_eq!(moved, 3);
        assert_eq!(fs::read_to_string(cg2.join("cgroup.procs")).unwrap(), "4242");
        assert_eq!(fs::read_to_string(frz.join("cgroup.procs")).unwrap(), "4242");
        assert_eq!(fs::read_to_string(fb.join("cgroup.procs")).unwrap(), "4242");
        let _ = fs::remove_dir_all(&base);
    }
}
