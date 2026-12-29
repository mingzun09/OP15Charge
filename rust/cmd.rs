// ============================================================================
//  cmd.rs —— 命令分发 / 实时充电状态 / 诊断 / state 落盘
// ============================================================================
use std::fs;
use std::time::Instant;

use crate::cfg::*;
use crate::charge::*;
use crate::state::{st, APP_VC, APP_VER};
use crate::util::*;
use crate::journal;

fn b(v: bool) -> i32 {
    v as i32
}

pub fn core_status_with_ps(ps_opt: Option<&PowerState>) -> String {
    let ps = match ps_opt {
        Some(p) => p.clone(),
        None => read_power_state(),
    };
    let cells = battery_cells();
    let (cl_act, cl_rows) = crate::chglog::active_status();
    let cvchg_s = crate::cvchg::status_lines();

    let s = &*st();
    let profile = if s.daemon {
        if s.rt.cur.is_empty() {
            "starting".to_string()
        } else {
            s.rt.cur.clone()
        }
    } else {
        "stopped".to_string()
    };
    let c = &s.c;
    let mut o = String::with_capacity(2048);
    let mut kv = |k: &str, v: String| {
        o.push_str(k);
        o.push('=');
        o.push_str(&v);
        o.push('\n');
    };
    kv("profile", profile);
    kv("screen", b(s.rt.screen).to_string());
    kv("battery", ps.soc.to_string());
    kv("soc_src", if crate::unlock::real_soc_active() { "chip_soc" } else { "ui_soc" }.to_string());
    kv("temp", (ps.temp01 / 10).to_string());
    kv("temp01", ps.temp01.to_string());
    kv("inotify", b(s.ev.ok).to_string());
    kv("uevent", b(s.uev.ok).to_string());
    kv("journal", s.journal.len().to_string());
    kv("chg_mv", ps.vbat_mv.to_string());
    kv("chg_ma", ps.ibat_ma.to_string());
    kv("chg_vbus_mv", ps.vbus_mv.to_string());
    kv("chg_w", ps.chg_w10.to_string());
    kv("chg_in_w", ps.in_w10.to_string());
    kv("chg_dischg_w", ps.dischg_w10.to_string());
    kv("chg_net_dischg", b(ps.net_dischg).to_string());
    kv("chg_proto", ps.proto);
    kv("chg_peak", s.chg.peak_w10.to_string());
    kv("chg_peak_on", s.chg.peak_on_w10.to_string());
    kv("chg_peak_off", s.chg.peak_off_w10.to_string());
    kv("plugged", b(ps.plugged).to_string());
    kv("charging", b(ps.charging).to_string());
    kv("cells", cells.to_string());
    kv("chg_status", ps.status);
    kv("chg_gear", s.chg.gear.to_string());
    kv("chg_node", if s.chg.cur.valid { chg_kind_name(s.chg.cur.kind).to_string() } else { "none".into() });
    kv("chg_suspend", b(s.chg.suspended).to_string());
    kv("chg_last_pct", s.chg.last_pct.to_string());
    kv("chglog_active", cl_act);
    kv("chglog_rows", cl_rows.to_string());
    kv("cfg_enable", c.enable.to_string());
    kv("cfg_charge_ctrl", c.charge_ctrl.to_string());
    kv("cfg_charge_knee_soc", c.charge_knee_soc.to_string());
    kv("cfg_charge_temp_wall", c.charge_temp_wall.to_string());
    kv("cfg_charge_resume_temp", c.charge_resume_temp.to_string());
    kv("cfg_log_level", c.log_level.to_string());
    kv("cfg_cvchg_max_temp", c.cvchg_max_temp.to_string());
    kv("cfg_cvchg_resume_temp", c.cvchg_resume_temp.to_string());
    kv("cfg_cvchg_ufcs_enable", c.cvchg_ufcs_enable.to_string());
    kv("cfg_cvchg_vooc_enable", c.cvchg_vooc_enable.to_string());
    kv("cfg_cvchg_pps_enable", c.cvchg_pps_enable.to_string());
    kv("cfg_cvchg_bypass_buck", c.cvchg_bypass_buck.to_string());
    kv("cfg_cvchg_ladder_hook", c.cvchg_ladder_hook.to_string());
    kv("cfg_cvchg_full_hook", c.cvchg_full_hook.to_string());
    kv("cfg_cvchg_warm_hook", c.cvchg_warm_hook.to_string());
    kv("cfg_cvchg_pdo_hook", c.cvchg_pdo_hook.to_string());
    kv("version", APP_VER.to_string());
    o.push_str(&cvchg_s);
    o.push_str(&crate::unlock::status_lines());
    o
}

pub fn core_status() -> String {
    core_status_with_ps(None)
}

fn volatile(line: &str) -> bool {
    [
        "chg_mv=",
        "chg_ma=",
        "chg_vbus_mv=",
        "chg_w=",
        "chg_in_w=",
        "chg_dischg_w=",
        "temp=",
        "temp01=",
        "uptime=",
        "updated=",
        "cvchg_target_ma=",
        "cvchg_ceiling_ma=",
        "cvchg_th_pred=",
        "cvchg_r_int_mohm=",
        "cvchg_aux_cap_ma=",
        "cvchg_vbat_diff_mv=",
        "cvchg_peak_active=",
        "chglog_rows=",
    ]
    .iter()
    .any(|k| line.starts_with(k))
}

pub fn state_write_with_ps(force: bool, ps_opt: Option<&PowerState>) {
    let mut s = core_status_with_ps(ps_opt);
    let sig = s.lines().filter(|l| !volatile(l)).fold(0xcbf29ce484222325u64, |h, l| {
        l.bytes().fold(h, |h, c| (h ^ c as u64).wrapping_mul(0x100000001b3))
    });
    let now = Instant::now();
    let stale = st().rt.state_written.map(|t| now.duration_since(t).as_secs() >= 60).unwrap_or(true);
    if !force && sig == st().rt.state_sig && !stale {
        return;
    }
    s.push_str(&format!("uptime={}\nupdated={}\n", now_s() - st().rt.start_ts, now_s()));
    if write_atomic(&st().p.state.clone(), s.as_bytes(), false) {
        st().rt.state_sig = sig;
        st().rt.state_written = Some(now);
    }
}

pub fn state_write(force: bool) {
    state_write_with_ps(force, None);
}

pub fn write_stopped_state(profile: &str) {
    let mut s = core_status();
    s = s
        .lines()
        .map(|l| if l.starts_with("profile=") { format!("profile={}", profile) } else { l.to_string() })
        .collect::<Vec<_>>()
        .join("\n");
    s.push_str(&format!("\nupdated={}\n", now_s()));
    write_atomic(&st().p.state.clone(), s.as_bytes(), false);
}

fn cmd_status() -> String {
    let mut out = if st().daemon {
        core_status()
    } else {
        let mut t = fs::read_to_string(&st().p.state).unwrap_or_else(|_| "profile=stopped\n".into());
        t = t
            .lines()
            .filter(|l| !l.starts_with("runner=") && !l.starts_with("pid=") && !l.starts_with("cfg_enable="))
            .map(|l| if l.starts_with("profile=") && l != "profile=off" { "profile=stopped".to_string() } else { l.to_string() })
            .collect::<Vec<_>>()
            .join("\n");
        t.push('\n');
        t
    };
    let pid = rdnum(&st().p.pid);
    let running = st().daemon || crate::daemon_pid_matches(pid);
    out.push_str(&format!(
        "runner={}\npid={}\n",
        if running { "running" } else { "stopped" },
        if running { pid.max(0) } else { 0 }
    ));
    if let Some(k) = rdline("/proc/sys/kernel/osrelease") {
        out.push_str(&format!("kernel={}\n", k));
    }
    let s = &*st();
    out.push_str(&format!(
        "market={}\nmodel={}\ndevice={}\nplatform={}\nandroid={}\n",
        s.market, s.model, s.device, s.platform, s.android
    ));
    if !s.daemon {
        out.push_str(&format!("cfg_enable={}\n", s.c.enable));
    }
    out
}

fn cmd_doctor() -> String {
    let mut o = format!("== OP15Charge doctor {} ==\n", APP_VER);
    o.push_str(&format!("kernel={}\n", rdline("/proc/sys/kernel/osrelease").unwrap_or("?".into())));
    o.push_str(&format!(
        "daemon={} inotify={} uevent={} uevent_events={} http_port={}\ncgroup={}\n",
        b(st().daemon), b(st().ev.ok), b(st().uev.ok), st().uev.events, st().http_port,
        current_cgroup_summary()
    ));
    o.push_str(&format!(
        "brightness={} ({})\n",
        if st().p.bright.is_empty() { "n/a".into() } else { rdline(&st().p.bright.clone()).unwrap_or("?".into()) },
        st().p.bright
    ));
    o.push_str(&format!(
        "battery={}% {} temp={} cells={}\n",
        battery_cap(), battery_status(), battery_temp(), battery_cells()
    ));
    charge_init();
    o.push_str(&format!(
        "charge ctrl={} node={} kind={} suspend_node={}\n",
        st().c.charge_ctrl,
        if st().chg.cur.valid { st().chg.cur.path.clone() } else { "-".into() },
        chg_kind_name(st().chg.cur.kind),
        if st().chg.suspend.valid { st().chg.suspend.path.clone() } else { "-".into() }
    ));
    o.push_str(&crate::cvchg::doctor_lines());
    o.push_str(&crate::unlock::doctor_lines());
    o.push_str(&format!("journal entries={}\n", st().journal.len()));
    for e in st().journal.iter().take(20) {
        o.push_str(&format!("  {} <= {}\n", e.path, e.orig));
    }
    let pid = rdnum(&st().p.pid);
    o.push_str(&format!("daemon pid={} alive={}\n", pid.max(0), b(pid_alive(pid))));
    o
}

fn cmd_log(n: i32) -> String {
    let text = fs::read_to_string(&st().p.log).unwrap_or_default();
    if text.is_empty() {
        return "(空)\n".into();
    }
    let lines: Vec<&str> = text.lines().collect();
    let skip = lines.len().saturating_sub(n.clamp(1, 500) as usize);
    let mut out = lines[skip..].join("\n");
    out.push('\n');
    out
}

fn cmd_charge() -> String {
    charge_init();
    let (mv, ma) = chg_read_power();
    let cur_path = st().chg.cur.path.clone();
    let cur_valid = st().chg.cur.valid;
    let orig = if cur_valid {
        journal::orig_of(&cur_path).or_else(|| rdline(&cur_path)).unwrap_or_default()
    } else {
        String::new()
    };
    let cap = battery_cap();
    let temp = battery_temp();
    let status = battery_status();
    let pw10 = power_w10(mv, ma);
    let cells = battery_cells();
    let adap10 = adapter_power_w10();
    let s = &*st();
    let c = &s.chg;
    let mut o = format!(
        "enabled={} active={} suspended={} gear={} last_pct={}\nnode={} kind={} orig={}\nsuspend_node={}\nsoc={} temp={} status={} knee={} wall={} resume={} curve={}\npower={:.1}W cells={} vbat={}mV ibat={:+}mA adapter={:.1}W peak={:.1}W on={:.1}W off={:.1}W\n",
        s.c.charge_ctrl,
        b(c.active),
        b(c.suspended),
        c.gear,
        c.last_pct,
        if c.cur.valid { c.cur.path.as_str() } else { "-" },
        chg_kind_name(c.cur.kind),
        orig,
        if c.suspend.valid { c.suspend.path.as_str() } else { "-" },
        cap,
        temp,
        status,
        s.c.charge_knee_soc,
        s.c.charge_temp_wall,
        s.c.charge_resume_temp,
        s.c.chg_curve,
        pw10 as f64 / 10.0,
        cells,
        voltage_mv(mv),
        current_ma(ma),
        adap10 as f64 / 10.0,
        c.peak_w10 as f64 / 10.0,
        c.peak_on_w10 as f64 / 10.0,
        c.peak_off_w10 as f64 / 10.0
    );
    o.push_str(&crate::cvchg::doctor_lines());
    o
}

fn cmd_power() -> String {
    let (mv, ma) = chg_read_power();
    let w10 = power_w10(mv, ma);
    let mut out = format!(
        "soc={} temp={} status={} cells={}\nbattery: vbat={}mV ibat={:+}mA → {}.{}W\n",
        battery_cap(),
        battery_temp(),
        battery_status(),
        battery_cells(),
        voltage_mv(mv),
        current_ma(ma),
        w10 / 10,
        w10 % 10
    );
    let dir = format!("{}/class/power_supply", st().p.sys);
    let mut names: Vec<String> = fs::read_dir(&dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    names.sort();
    for n in names.iter().take(12) {
        let mut line = String::new();
        for a in ["online", "status", "type", "voltage_now", "voltage_max", "current_now", "current_max", "capacity", "temp"] {
            if let Some(v) = rdline(&format!("{}/{}/{}", dir, n, a)) {
                line.push_str(&format!("{}={} ", a, v));
            }
        }
        if !line.is_empty() {
            out.push_str(&format!("{}: {}\n", n, line.trim_end()));
        }
    }
    out
}

fn apply_now() -> String {
    if !st().daemon {
        return "ok=saved daemon=down\n".into();
    }
    st().rt.cfg_changed = true;
    let now = Instant::now();
    crate::refresh_screen(now);
    crate::cvchg::on_config_changed();
    crate::unlock::on_config_changed();
    if st().c.enable == 0 {
        crate::restore_all();
        st().rt.cur = "off".into();
    } else {
        st().rt.cur = "active".into();
        crate::cvchg::cvchg_tick(now);
        let ps = read_power_state();
        if !ps.status.is_empty() {
            st().rt.last_status = ps.status.clone();
        }
        let eff_chg = ps.charging || (st().chg.suspended && ps.plugged);
        charge_tick(eff_chg, st().rt.screen);
        crate::chglog::tick_with_ps(&ps);
        state_write_with_ps(true, Some(&ps));
        return format!("applied={} phase={}\n", st().rt.cur, st().cv.phase);
    }
    state_write(true);
    format!("applied={} phase={}\n", st().rt.cur, st().cv.phase)
}

pub fn run_cmd(line: &str) -> String {
    let args: Vec<&str> = line.split_whitespace().collect();
    let Some(&cmd) = args.first() else { return "err=empty\n".into() };
    cfg_load();
    match cmd {
        "status" => cmd_status(),
        "doctor" | "probe" => cmd_doctor(),
        "apply" => apply_now(),
        "set" => match (args.get(1), args.get(2)) {
            (Some(k), Some(v)) => match cfg_set(k, v) {
                Ok(()) => apply_now(),
                Err(e) => format!("err={}\n", e),
            },
            _ => "err=usage\n".into(),
        },
        "restore" => {
            if cfg_set("enable", "0").is_err() {
                return "err=write\n".into();
            }
            if st().daemon {
                crate::restore_all();
                st().rt.cur = "off".into();
                state_write(true);
            } else {
                journal::replay_leftover();
            }
            "ok=restored\n".into()
        }
        "stop" => {
            if st().daemon {
                crate::request_stop();
                "ok=stopping\n".into()
            } else {
                "err=daemon_down\n".into()
            }
        }
        "log" => cmd_log(args.get(1).map(|s| atoi_safe(s, 60)).unwrap_or(60)),
        "charge" => cmd_charge(),
        "unlock" => crate::unlock::handle_cmd(&args[1..]),
        "chglog" => match args.get(1).copied().unwrap_or("list") {
            "list" => crate::chglog::cmd_list(),
            "read" => crate::chglog::cmd_read(args.get(2).copied().unwrap_or("latest")),
            "del" | "delete" => match args.get(2).copied() {
                Some(f) => crate::chglog::cmd_delete(f),
                None => "err=bad_file\n".into(),
            },
            _ => "err=usage\n".into(),
        },
        "power" => cmd_power(),
        "journal" => {
            if !st().daemon {
                return fs::read_to_string(&st().p.journal).unwrap_or_else(|_| "entries=0\n".into());
            }
            let mut o = format!("entries={}\n", st().journal.len());
            for e in st().journal.iter() {
                o.push_str(&format!("{} <= {}\n", e.path, e.orig));
            }
            o
        }
        "version" => format!("{} ({})\n", APP_VER, APP_VC),
        _ => "err=unknown_cmd\n".into(),
    }
}
