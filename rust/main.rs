// ============================================================================
//  OP15Charge · 一加 15 独立控充守护进程（零外部 crate，静态 PIE AArch64）
//
//  功能：
//    * 多协议恒压加速（UFCS 120W 极速爬坡 / 13 门禁熄屏峰值续接 / PPS）与速度型 PI 温控闭环；
//    * 按需可逆 cvchg.ko 协同与 /dev/cvchg_ctl 崩溃看门狗；
//    * 全协议 9 列 CSV 充电曲线记录与梯形积分分析；
//    * 兼容模式充电限流（只降不升，闭环接管期自动让渡）；
//    * 独立 op15chg-srv 线程（0600 UNIX socket + 127.0.0.1:7892 令牌认证 WebUI）。
// ============================================================================
#![allow(static_mut_refs)]

mod cfg;
mod charge;
mod chglog;
mod cmd;
mod cvchg;
mod events;
mod journal;
mod net;
mod state;
mod uevent;
mod unlock;
mod util;

use std::fs;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use state::st;
use util::*;

static STOP: AtomicBool = AtomicBool::new(false);
static SIG_WAKE_WR: AtomicI32 = AtomicI32::new(-1);

fn wake_main_loop() {
    let fd = SIG_WAKE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = [1u8];
        unsafe {
            let _ = write(fd, b.as_ptr() as *const std::ffi::c_void, 1);
        }
    }
}

pub(crate) fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
    wake_main_loop();
}

extern "C" fn on_sig(_s: i32) {
    STOP.store(true, Ordering::SeqCst);
    wake_main_loop();
}

const TOOL_PATH: &str = "/system/bin:/system/xbin:/vendor/bin:/odm/bin:/data/adb/ksu/bin:/data/adb/ap/bin:/data/adb/magisk";

fn detect_bright() {
    let sys = st().p.sys.clone();
    for c in [
        "/class/backlight/panel0-backlight/brightness",
        "/class/backlight/panel1-backlight/brightness",
        "/class/leds/lcd-backlight/brightness",
    ] {
        let p = format!("{}{}", sys, c);
        if readable(&p) {
            st().p.bright = p;
            return;
        }
    }
}

fn screen_on() -> bool {
    let b = st().p.bright.clone();
    if b.is_empty() {
        return true;
    }
    rdnum(&b) != 0
}

pub fn refresh_screen(now: Instant) {
    let scr = screen_on();
    if scr != st().rt.screen {
        st().rt.screen = scr;
        st().rt.screen_since = Some(now);
    }
}

fn init_common() {
    cfg::cfg_load();
    detect_bright();
    st().rt.screen = screen_on();
    st().rt.screen_since = Some(Instant::now());
}

fn stop_marked() -> bool {
    let m = st().p.moddir.clone();
    [format!("{}/disable", m), format!("{}/remove", m), format!("{}/stop", st().p.data)]
        .iter()
        .any(|p| exists(p))
}

pub fn restore_all() {
    cvchg::cvchg_restore_all();
    charge::charge_restore();
    unlock::restore_for_shutdown();
    let left = if cvchg::is_failsafe_guard_active() {
        journal::restore_where(|p| !p.contains("/CHG_DISABLE/"))
    } else {
        journal::restore_all()
    };
    if left > 0 {
        logv(&format!("restore: 额外还原 {} 项", left));
    }
    logmsg("restore: 已安全还原全部充电控制与内核钩子");
}

// ----------------------------------------------------------------- daemon ----
fn run_daemon() -> i32 {
    unsafe {
        let name = cstr("op15chg-daemon");
        prctl(PR_SET_NAME, name.as_ptr() as u64, 0, 0, 0);
    }
    mkdir_p(&st().p.data.clone());
    let lockp = format!("{}/.daemon.lock", st().p.data);
    let lock_file = match fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&lockp) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("op15chg-daemon: cannot open lock {}: {}", lockp, e);
            return 1;
        }
    };
    if unsafe { flock(lock_file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        eprintln!("op15chg-daemon: already running");
        return 3;
    }
    st().daemon = true;
    unsafe {
        signal(SIGPIPE, SIG_IGN);
        signal(SIGHUP, SIG_IGN);
        signal(SIGTERM, on_sig as extern "C" fn(i32) as usize);
        signal(SIGINT, on_sig as extern "C" fn(i32) as usize);
        prctl(PR_SET_PDEATHSIG, 0, 0, 0, 0);
        prctl(PR_SET_TIMERSLACK, 50_000_000, 0, 0, 0);
    }
    let cg_escaped = escape_app_cgroup();
    let _ = fs::write("/proc/self/oom_score_adj", b"-1000");
    let inherited = std::env::var("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        if inherited.is_empty() {
            TOOL_PATH.to_string()
        } else {
            format!("{}:{}", inherited, TOOL_PATH)
        },
    );

    init_common();
    init_tz();
    cfg::read_buildprops();
    journal::replay_leftover();
    if stop_marked() || STOP.load(Ordering::SeqCst) {
        logmsg("daemon: 启动时已存在停止标记，不触碰硬件节点直接退出");
        cmd::write_stopped_state("stopped");
        drop(lock_file);
        return 0;
    }
    if let Some((before, after)) = cg_escaped {
        logmsg(&format!("cgroup: 已从应用控制组逃逸 [{}] -> [{}]", before, after));
    }
    logmsg(&format!(
        "daemon start {} pid={} model={} cells={} http_port={} cgroup={}",
        state::APP_VER,
        unsafe { getpid() },
        st().model,
        charge::battery_cells(),
        st().http_port,
        current_cgroup_summary()
    ));

    events::init();
    uevent::init();

    let mut wake_fds = [-1 as CInt; 2];
    if unsafe { pipe2(wake_fds.as_mut_ptr(), O_CLOEXEC | O_NONBLOCK) } != 0 {
        logmsg("daemon: 无法创建唤醒管道，退出");
        drop(lock_file);
        return 1;
    }
    let (wake_rd, wake_wr) = (wake_fds[0], wake_fds[1]);
    SIG_WAKE_WR.store(wake_wr, Ordering::SeqCst);

    let (req_tx, req_rx) = mpsc::sync_channel::<net::SrvReq>(32);
    let srv = net::start_server(req_tx, wake_wr);

    let _ = fs::write(st().p.pid.clone(), format!("{}\n", unsafe { getpid() }));
    st().rt.start_ts = now_s();
    st().rt.cur = if st().c.enable == 0 { "off".into() } else { "active".into() };

    let start_now = Instant::now();
    unlock::sync_on_boot();
    let mut last_plugged = housekeeping(0, start_now);
    cmd::state_write(true);

    let mut tick: u64 = 0;
    let mut next_tick = Instant::now() + Duration::from_secs(1);

    while !STOP.load(Ordering::SeqCst) {
        let now = Instant::now();
        let mut wake = next_tick;
        if let Some(d) = cvchg::next_wake(now) {
            wake = wake.min(d);
        }
        let dur = wake.saturating_duration_since(now);
        let timeout = if dur.is_zero() { 0 } else { dur.as_millis().clamp(1, 60_000) as i32 };

        let mut fds: Vec<PollFd> = Vec::with_capacity(4);
        let mut kinds: Vec<u8> = Vec::with_capacity(4);
        fds.push(PollFd { fd: wake_rd, events: POLLIN, revents: 0 });
        kinds.push(0);
        if events::fd() >= 0 {
            fds.push(PollFd { fd: events::fd(), events: POLLIN, revents: 0 });
            kinds.push(1);
        }
        if uevent::fd() >= 0 {
            fds.push(PollFd { fd: uevent::fd(), events: POLLIN, revents: 0 });
            kinds.push(2);
        }

        let n = unsafe { poll(fds.as_mut_ptr(), fds.len() as u64, timeout.max(0)) };
        if STOP.load(Ordering::SeqCst) {
            break;
        }
        let now = Instant::now();
        let mut power_evt = false;
        let mut quit = false;
        if n > 0 {
            for (f, &kind) in fds.iter().zip(kinds.iter()) {
                if f.revents == 0 {
                    continue;
                }
                let err_ev = (f.revents & (POLLERR | POLLHUP | POLLNVAL)) != 0;
                match kind {
                    0 => {
                        let mut drain_buf = [0u8; 64];
                        loop {
                            let r = unsafe { read(wake_rd, drain_buf.as_mut_ptr() as *mut std::ffi::c_void, drain_buf.len()) };
                            if r <= 0 {
                                break;
                            }
                        }
                        while let Ok(req) = req_rx.try_recv() {
                            let out = cmd::run_cmd(&req.cmd);
                            let _ = req.reply.send(out);
                            if STOP.load(Ordering::SeqCst) {
                                quit = true;
                                break;
                            }
                        }
                    }
                    1 => {
                        if err_ev {
                            logmsg("events: inotify fd 异常，关闭并回退周期轮询");
                            events::close_and_reset();
                            continue;
                        }
                        let fl = events::drain();
                        if fl.stop && stop_marked() {
                            logmsg("daemon: 检测到停止标记，还原并退出");
                            quit = true;
                            break;
                        }
                        if fl.screen {
                            refresh_screen(now);
                        }
                        if fl.cfg && cfg::cfg_load() {
                            cvchg::on_config_changed();
                            unlock::on_config_changed();
                            if st().c.enable == 0 {
                                restore_all();
                                st().rt.cur = "off".into();
                            } else {
                                st().rt.cur = "active".into();
                            }
                            power_evt = true;
                        }
                    }
                    2 => {
                        if err_ev {
                            logmsg("uevent: netlink fd 异常，关闭并回退 sysfs 轮询");
                            uevent::shutdown();
                            continue;
                        }
                        if uevent::drain() {
                            power_evt = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if quit || STOP.load(Ordering::SeqCst) {
            break;
        }
        if power_evt {
            refresh_screen(now);
            let ps = charge::read_power_state();
            let plug_changed = ps.plugged != last_plugged;
            last_plugged = ps.plugged;
            if !ps.status.is_empty() {
                st().rt.last_status = ps.status.clone();
            }
            if plug_changed || cvchg::next_wake(now).map(|t| now >= t).unwrap_or(true) {
                cvchg::cvchg_tick(now);
            }
            if st().c.enable != 0 {
                let eff_chg = ps.charging || (st().chg.suspended && ps.plugged);
                charge::charge_tick(eff_chg, st().rt.screen);
            }
            chglog::tick_with_ps(&ps);
            cmd::state_write_with_ps(false, Some(&ps));
        }
        if cvchg::next_wake(now).map(|t| now >= t).unwrap_or(false) {
            refresh_screen(now);
            cvchg::cvchg_tick(now);
        }
        if now >= next_tick {
            tick += 1;
            let interval = Duration::from_secs(if st().rt.screen || last_plugged { 1 } else { 2 });
            next_tick = if next_tick + interval > now { next_tick + interval } else { now + interval };
            if stop_marked() {
                logmsg("daemon: 检测到停止标记，还原并退出");
                break;
            }
            if cfg::cfg_load() {
                cvchg::on_config_changed();
                unlock::on_config_changed();
                if st().c.enable == 0 {
                    restore_all();
                    st().rt.cur = "off".into();
                } else {
                    st().rt.cur = "active".into();
                }
            }
            last_plugged = housekeeping(tick, now);
            cmd::state_write(false);
        }
    }

    SIG_WAKE_WR.store(-1, Ordering::SeqCst);
    srv.shutdown();
    unsafe {
        close(wake_rd);
        close(wake_wr);
    }
    restore_all();
    cvchg::cvchg_shutdown();
    chglog::shutdown();
    uevent::shutdown();
    events::close_and_reset();
    cmd::write_stopped_state("stopped");
    let _ = fs::remove_file(&st().p.sock);
    if rdnum(&st().p.pid) == unsafe { getpid() } as i64 {
        let _ = fs::remove_file(&st().p.pid);
    }
    logmsg("daemon exit");
    drop(lock_file);
    0
}

fn housekeeping(tick: u64, now: Instant) -> bool {
    refresh_screen(now);
    if st().c.enable == 0 {
        if st().rt.cur != "off" {
            restore_all();
            st().rt.cur = "off".into();
        }
    } else {
        st().rt.cur = "active".into();
    }
    if cvchg::next_wake(now).map(|t| now >= t).unwrap_or(true) {
        cvchg::cvchg_tick(now);
    }
    let ps = charge::read_power_state();
    st().rt.last_batt = ps.soc;
    st().rt.last_temp = ps.temp01 / 10;
    if !ps.status.is_empty() {
        st().rt.last_status = ps.status.clone();
    }
    let charging_now = ps.charging;
    let plugged_suspended = st().chg.suspended && ps.plugged;
    let effective_charging = charging_now || plugged_suspended;
    if st().c.enable != 0 {
        charge::charge_tick(effective_charging, st().rt.screen);
    }
    chglog::tick_with_ps(&ps);
    if charging_now && !ps.net_dischg && tick % 5 == 0 {
        charge::power_sample(true, st().rt.screen);
    } else if !effective_charging && st().chg.peak_w10 != 0 {
        charge::power_sample(false, st().rt.screen);
    }
    if tick % 60 == 0 {
        mkdir_p(&st().p.data.clone());
    }
    ps.plugged
}

// -------------------------------------------------------------------- CLI ----
fn sock_client(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(&st().p.sock).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(12)));
    s.write_all(format!("{}\n", cmd).as_bytes()).ok()?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    (!out.is_empty()).then_some(out)
}

pub(crate) fn daemon_pid_matches(pid: i64) -> bool {
    if pid <= 0 || !pid_alive(pid) {
        return false;
    }
    let proc = format!("/proc/{}", pid);
    if fs::read_to_string(format!("{}/comm", proc)).map(|c| c.trim() != "op15chg-daemon").unwrap_or(true) {
        return false;
    }
    let own = match std::env::current_exe().and_then(fs::canonicalize) {
        Ok(p) => p,
        Err(_) => return false,
    };
    fs::read_link(format!("{}/exe", proc)).map(|p| p == own).unwrap_or(false)
}

fn redirect_stdio_devnull() {
    if let Ok(f) = fs::OpenOptions::new().read(true).write(true).open("/dev/null") {
        let fd = f.as_raw_fd();
        unsafe {
            if fd != 0 {
                dup2(fd, 0);
            }
            if fd != 1 {
                dup2(fd, 1);
            }
            if fd != 2 {
                dup2(fd, 2);
            }
        }
        if fd <= 2 {
            std::mem::forget(f);
        }
    }
}

fn cli_daemonize() -> i32 {
    let pid = rdnum(&st().p.pid);
    if daemon_pid_matches(pid) {
        println!("already running ({})", pid);
        return 0;
    }
    let exe_c = std::env::current_exe()
        .ok()
        .and_then(|p| std::ffi::CString::new(p.to_string_lossy().as_bytes()).ok());
    let run_c = std::ffi::CString::new("run").ok();
    let p = unsafe { fork() };
    if p < 0 {
        return 1;
    }
    if p > 0 {
        let mut status: CInt = 0;
        loop {
            let w = unsafe { waitpid(p, &mut status, 0) };
            if w == p || (w < 0 && std::io::Error::last_os_error().raw_os_error() != Some(EINTR)) {
                break;
            }
        }
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(100));
            let np = rdnum(&st().p.pid);
            if np > 0 && np != pid && pid_alive(np) {
                println!("started ({})", np);
                return 0;
            }
        }
        println!("start failed");
        return 1;
    }
    unsafe {
        setsid();
        signal(SIGHUP, SIG_IGN);
        prctl(PR_SET_PDEATHSIG, 0, 0, 0, 0);
        let p2 = fork();
        if p2 < 0 {
            _exit(1);
        }
        if p2 > 0 {
            _exit(0);
        }
        signal(SIGHUP, SIG_IGN);
        prctl(PR_SET_PDEATHSIG, 0, 0, 0, 0);
        let _ = chdir(cstr("/").as_ptr());
        redirect_stdio_devnull();
        close_extra_fds();
        let _ = escape_app_cgroup();
        let _ = fs::write("/proc/self/oom_score_adj", b"-1000");
        if let (Some(e), Some(r)) = (exe_c.as_ref(), run_c.as_ref()) {
            let argv = [e.as_ptr(), r.as_ptr(), std::ptr::null()];
            execv(e.as_ptr(), argv.as_ptr());
        }
        _exit(run_daemon());
    }
}

/// 彻底脱离调用方会话/管道/Android 应用 cgroup（双 fork + setsid + 忽略 SIGHUP + 清 PDEATHSIG + 关冗余 FD + cgroup 逃逸 + oom=-1000）
fn do_detach(args: &[String]) -> i32 {
    if args.is_empty() {
        return 2;
    }
    let cargs: Vec<std::ffi::CString> = match args.iter().map(|s| std::ffi::CString::new(s.as_str()).ok()).collect() {
        Some(v) => v,
        None => return 2,
    };
    let mut ptrs: Vec<*const std::ffi::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());

    let p1 = unsafe { fork() };
    if p1 < 0 {
        return 1;
    }
    if p1 > 0 {
        let mut status: CInt = 0;
        loop {
            let w = unsafe { waitpid(p1, &mut status, 0) };
            if w == p1 {
                break;
            }
            if w < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                    continue;
                }
                return 1;
            }
        }
        return if (status & 0x7f) == 0 && ((status >> 8) & 0xff) == 0 { 0 } else { 1 };
    }
    unsafe {
        setsid();
        signal(SIGHUP, SIG_IGN);
        prctl(PR_SET_PDEATHSIG, 0, 0, 0, 0);
        let p2 = fork();
        if p2 < 0 {
            _exit(1);
        }
        if p2 > 0 {
            _exit(0);
        }
        signal(SIGHUP, SIG_IGN);
        prctl(PR_SET_PDEATHSIG, 0, 0, 0, 0);
        let _ = chdir(cstr("/").as_ptr());
        redirect_stdio_devnull();
        close_extra_fds();
        let _ = escape_app_cgroup();
        let _ = fs::write("/proc/self/oom_score_adj", b"-1000");
        execvp(ptrs[0], ptrs.as_ptr());
        _exit(127);
    }
}

fn wait_exit(pid: i64) {
    for _ in 0..50 {
        if !daemon_pid_matches(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn do_stop() {
    let pid = rdnum(&st().p.pid);
    let accepted = sock_client("stop").map(|o| o.starts_with("ok=stopping")).unwrap_or(false);
    if accepted {
        wait_exit(pid);
    } else if daemon_pid_matches(pid) {
        unsafe { kill(pid as CInt, SIGTERM) };
        wait_exit(pid);
    }
}

fn do_reset() -> i32 {
    let moddir = st().p.moddir.clone();
    if let Ok(b) = fs::read(format!("{}/etc/config.ini", moddir)) {
        if write_atomic(&format!("{}/config.ini", st().p.data), &b, true) {
            println!("ok=reset");
            return 0;
        }
    }
    println!("err=write");
    1
}

fn do_lock(args: &[String]) -> i32 {
    let (nonblock, rest) = match args.first().map(|s| s.as_str()) {
        Some("-n") => (true, &args[1..]),
        _ => (false, args),
    };
    if rest.len() < 2 {
        return 2;
    }
    let lock_path = &rest[0];
    let f = match fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(lock_path) {
        Ok(f) => f,
        Err(_) => return 1,
    };
    let op = if nonblock { LOCK_EX | LOCK_NB } else { LOCK_EX };
    if unsafe { flock(f.as_raw_fd(), op) } != 0 {
        return if nonblock { 75 } else { 1 };
    }
    let cargs: Vec<std::ffi::CString> = match rest[1..].iter().map(|s| std::ffi::CString::new(s.as_str()).ok()).collect() {
        Some(v) => v,
        None => return 2,
    };
    let mut ptrs: Vec<*const std::ffi::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let pid = unsafe { fork() };
    if pid < 0 {
        return 1;
    }
    if pid == 0 {
        unsafe {
            execvp(ptrs[0], ptrs.as_ptr());
            _exit(127);
        }
    }
    let mut status: CInt = 0;
    loop {
        let w = unsafe { waitpid(pid, &mut status, 0) };
        if w == pid {
            break;
        }
        if w < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            break;
        }
    }
    drop(f);
    if (status & 0x7f) != 0 {
        128 + (status & 0x7f)
    } else {
        (status >> 8) & 0xff
    }
}

fn do_pid_is(args: &[String]) -> i32 {
    if args.len() < 2 {
        return 1;
    }
    let pid = atoi_safe(&args[0], 0) as i64;
    if pid <= 1 || !pid_alive(pid) {
        return 1;
    }
    let role = args[1].as_str();
    let moddir = args.get(2).map(|s| s.as_str()).unwrap_or("");
    let cmd = fs::read(format!("/proc/{}/cmdline", pid))
        .map(|mut b| {
            for x in &mut b {
                if *x == 0 {
                    *x = b' ';
                }
            }
            String::from_utf8_lossy(&b).into_owned()
        })
        .unwrap_or_default();
    match role {
        "supervisor" => {
            let own = !moddir.is_empty() && cmd.contains(&format!("{}/service.sh --supervise", moddir));
            if own || cmd.contains("/op15_charge/service.sh --supervise") { 0 } else { 1 }
        }
        "daemon" => {
            if cmd.contains(" _lock ")
                || cmd.ends_with(" _lock")
                || cmd.contains(" _detach ")
                || cmd.ends_with(" _detach")
            {
                return 1;
            }
            let own = !moddir.is_empty() && cmd.contains(&format!("{}/bin/op15chg run", moddir));
            if own || cmd.contains("/op15_charge/bin/op15chg run") || cmd.contains("/bin/op15chg run") {
                return 0;
            }
            let comm = fs::read_to_string(format!("/proc/{}/comm", pid)).unwrap_or_default();
            if comm.trim() != "op15chg-daemon" {
                return 1;
            }
            let exe = fs::read_link(format!("/proc/{}/exe", pid))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let own_exe = !moddir.is_empty()
                && (exe == format!("{}/bin/op15chg", moddir) || exe == format!("{}/bin/op15chg (deleted)", moddir));
            if own_exe
                || exe.ends_with("/op15_charge/bin/op15chg")
                || exe.ends_with("/op15_charge/bin/op15chg (deleted)")
            {
                0
            } else {
                1
            }
        }
        _ => 1,
    }
}

fn cli_main() -> i32 {
    let argv: Vec<String> = std::env::args().collect();
    if argv.len() < 2 {
        println!("usage: op15chg <run|start|stop|restart|status|doctor|charge|chglog|unlock|power|set|apply|restore|journal-restore|unlock-uninstall|reset|log|journal|version>");
        return 2;
    }
    match argv[1].as_str() {
        "_lock" => return do_lock(&argv[2..]),
        "_detach" => return do_detach(&argv[2..]),
        "_pid-is" => return do_pid_is(&argv[2..]),
        "run" => return run_daemon(),
        "start" => {
            cfg::cfg_load();
            if st().c.enable == 0 {
                let _ = cfg::cfg_set("enable", "1");
            }
            return cli_daemonize();
        }
        "stop" => {
            do_stop();
            println!("stopped");
            return 0;
        }
        "restart" => {
            do_stop();
            cfg::cfg_load();
            if st().c.enable == 0 {
                let _ = cfg::cfg_set("enable", "1");
            }
            return cli_daemonize();
        }
        "reset" => return do_reset(),
        "journal-restore" => {
            let lockp = format!("{}/.daemon.lock", st().p.data);
            let lock_busy = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lockp)
                .map(|f| unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) != 0 })
                .unwrap_or(false);
            if lock_busy || daemon_pid_matches(rdnum(&st().p.pid)) {
                println!("err=daemon_running");
                return 1;
            }
            println!("restored={}", journal::replay_leftover());
            return 0;
        }
        "unlock-uninstall" => {
            init_common();
            cfg::read_buildprops();
            unlock::restore_for_shutdown();
            println!("ok=unlock_restored");
            return 0;
        }
        "version" => {
            println!("{} ({})", state::APP_VER, state::APP_VC);
            return 0;
        }
        _ => {}
    }
    let line = argv[1..].join(" ");
    if let Some(out) = sock_client(&line) {
        print!("{}", out);
        return if out.starts_with("err=") || out.contains("\"ok\":false") { 1 } else { 0 };
    }
    init_common();
    cfg::read_buildprops();
    if argv[1] == "restore" {
        let out = cmd::run_cmd("restore");
        print!("{}", out);
        return 0;
    }
    let out = cmd::run_cmd(&line);
    print!("{}", out);
    if out.starts_with("err=") || out.contains("\"ok\":false") { 1 } else { 0 }
}

fn main() {
    state::state_init();
    std::process::exit(cli_main());
}
