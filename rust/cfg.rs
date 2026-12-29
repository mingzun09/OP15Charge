// ============================================================================
//  cfg.rs —— 充电模块 config.ini 解析、白名单校验、原子写回与设备信息读取
// ============================================================================
use std::fs;

use crate::state::{st, Cfg};
use crate::util::*;

enum Kind {
    Bool,
    Int(i64, i64),
    Curve,
    UnlockMode,
}

const KEYS: &[(&str, Kind)] = &[
    ("enable", Kind::Bool),
    ("log_level", Kind::Int(0, 2)),
    ("charge_ctrl", Kind::Bool),
    ("charge_knee_soc", Kind::Int(0, 100)),
    ("charge_temp_wall", Kind::Int(35, 55)),
    ("charge_resume_temp", Kind::Int(30, 50)),
    ("charge_curve", Kind::Curve),
    ("battery_cells", Kind::Int(0, 4)),
    ("cvchg_enable", Kind::Bool),
    ("cvchg_thermal_target", Kind::Int(350, 490)),
    ("cvchg_max_temp", Kind::Int(400, 500)),
    ("cvchg_resume_temp", Kind::Int(350, 490)),
    ("cvchg_setpoint", Kind::Int(0, 4580)),
    ("cvchg_pps_setpoint", Kind::Int(0, 4580)),
    ("cvchg_cap_max", Kind::Int(0, 13700)),
    ("cvchg_pps_cap_max", Kind::Int(500, 5000)),
    ("cvchg_derate_floor", Kind::Int(300, 2000)),
    ("cvchg_kmod_enable", Kind::Bool),
    ("cvchg_ladder_hook", Kind::Bool),
    ("cvchg_full_hook", Kind::Bool),
    ("cvchg_warm_hook", Kind::Bool),
    ("cvchg_pdo_hook", Kind::Bool),
    ("cvchg_timer_reset", Kind::Bool),
    ("cvchg_peak_boost", Kind::Bool),
    ("cvchg_ufcs_enable", Kind::Bool),
    ("cvchg_vooc_enable", Kind::Bool),
    ("cvchg_pps_enable", Kind::Bool),
    ("cvchg_bypass_buck", Kind::Bool),
    ("cvchg_shell_inject", Kind::Bool),
    ("cvchg_shell_val", Kind::Int(350, 450)),
    ("unlock_enable", Kind::Bool),
    ("unlock_mode", Kind::UnlockMode),
    ("unlock_target_mv", Kind::Int(2450, 3300)),
    ("unlock_no_super_ps", Kind::Bool),
    ("unlock_real_soc", Kind::Bool),
];

fn int_ok(v: &str, lo: i64, hi: i64) -> bool {
    match v.parse::<i64>() {
        Ok(n) => n >= lo && n <= hi,
        Err(_) => false,
    }
}

pub fn validate(key: &str, val: &str) -> Result<(), &'static str> {
    let kind = KEYS.iter().find(|(k, _)| *k == key).map(|(_, k)| k).ok_or("unknown_key")?;
    if val.is_empty() || val.len() > 128 || val.contains(['\n', '\r', '#', '=']) {
        return Err("bad_value");
    }
    let ok = match kind {
        Kind::Bool => val == "0" || val == "1",
        Kind::Int(lo, hi) => {
            if key == "cvchg_setpoint" {
                int_ok(val, 0, 0) || int_ok(val, 4300, 4580)
            } else if key == "cvchg_pps_setpoint" {
                int_ok(val, 0, 0) || int_ok(val, 4200, 4580)
            } else if key == "cvchg_cap_max" {
                int_ok(val, 0, 0) || int_ok(val, 500, 13700)
            } else {
                int_ok(val, *lo, *hi)
            }
        }
        Kind::UnlockMode => matches!(val, "a1" | "a2" | "b"),
        Kind::Curve => {
            let mut prev = i64::MIN;
            let mut count = 0usize;
            val.split(',').all(|t| match t.split_once(':') {
                Some((a, b)) => {
                    if let (Ok(ta), Ok(pb)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
                        let valid = (0..=90).contains(&ta) && (20..=100).contains(&pb) && ta > prev;
                        prev = ta;
                        count += 1;
                        valid
                    } else {
                        false
                    }
                }
                None => false,
            }) && count > 0
        }
    };
    if ok { Ok(()) } else { Err("bad_value") }
}

fn clamp_cfg(c: &mut Cfg) {
    c.enable = if c.enable != 0 { 1 } else { 0 };
    c.log_level = c.log_level.clamp(0, 2);
    c.charge_ctrl = if c.charge_ctrl != 0 { 1 } else { 0 };
    c.charge_knee_soc = c.charge_knee_soc.clamp(0, 100);
    c.charge_temp_wall = c.charge_temp_wall.clamp(35, 55);
    c.charge_resume_temp = c.charge_resume_temp.clamp(30, (c.charge_temp_wall - 1).clamp(30, 50));
    c.battery_cells = c.battery_cells.clamp(0, 4);
    c.cvchg_enable = if c.cvchg_enable != 0 { 1 } else { 0 };
    c.cvchg_thermal_target = c.cvchg_thermal_target.clamp(350, 490);
    c.cvchg_max_temp = c.cvchg_max_temp.clamp(400, 500);
    c.cvchg_resume_temp = c.cvchg_resume_temp.clamp(350, (c.cvchg_max_temp - 10).max(350));
    if c.cvchg_setpoint != 0 {
        c.cvchg_setpoint = c.cvchg_setpoint.clamp(4300, 4580);
    }
    if c.cvchg_pps_setpoint != 0 {
        c.cvchg_pps_setpoint = c.cvchg_pps_setpoint.clamp(4200, 4580);
    }
    if c.cvchg_cap_max != 0 {
        c.cvchg_cap_max = c.cvchg_cap_max.clamp(500, 13700);
    }
    c.cvchg_pps_cap_max = c.cvchg_pps_cap_max.clamp(500, 5000);
    c.cvchg_derate_floor = c.cvchg_derate_floor.clamp(300, 2000);
    c.cvchg_kmod_enable = if c.cvchg_kmod_enable != 0 { 1 } else { 0 };
    c.cvchg_ladder_hook = if c.cvchg_ladder_hook != 0 { 1 } else { 0 };
    c.cvchg_full_hook = if c.cvchg_full_hook != 0 { 1 } else { 0 };
    c.cvchg_warm_hook = if c.cvchg_warm_hook != 0 { 1 } else { 0 };
    c.cvchg_pdo_hook = if c.cvchg_pdo_hook != 0 { 1 } else { 0 };
    c.cvchg_timer_reset = if c.cvchg_timer_reset != 0 { 1 } else { 0 };
    c.cvchg_peak_boost = if c.cvchg_peak_boost != 0 { 1 } else { 0 };
    c.cvchg_ufcs_enable = if c.cvchg_ufcs_enable != 0 { 1 } else { 0 };
    c.cvchg_vooc_enable = if c.cvchg_vooc_enable != 0 { 1 } else { 0 };
    c.cvchg_pps_enable = if c.cvchg_pps_enable != 0 { 1 } else { 0 };
    if c.cvchg_ufcs_enable == 0 && c.cvchg_vooc_enable == 0 && c.cvchg_pps_enable == 0 {
        c.cvchg_pps_enable = 1;
    }
    c.cvchg_bypass_buck = if c.cvchg_bypass_buck != 0 { 1 } else { 0 };
    c.cvchg_shell_inject = if c.cvchg_shell_inject != 0 { 1 } else { 0 };
    c.cvchg_shell_val = c.cvchg_shell_val.clamp(350, 450);
    c.unlock_enable = if c.unlock_enable != 0 { 1 } else { 0 };
    if c.unlock_mode != "a1" && c.unlock_mode != "a2" && c.unlock_mode != "b" {
        c.unlock_mode = "a1".into();
    }
    c.unlock_target_mv = c.unlock_target_mv.clamp(2450, 3300);
    c.unlock_no_super_ps = if c.unlock_no_super_ps != 0 { 1 } else { 0 };
    c.unlock_real_soc = if c.unlock_real_soc != 0 { 1 } else { 0 };
}

pub fn cfg_load() -> bool {
    let pconf = st().p.conf.clone();
    let mt = Some(mtime(&pconf));
    if st().conf_mtime == mt {
        return false;
    }
    let was_loaded = st().conf_mtime.is_some();
    st().conf_mtime = mt;
    let mut c = Cfg::default();
    if let Ok(text) = fs::read_to_string(&pconf) {
        for line in text.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') || s.starts_with(';') {
                continue;
            }
            let Some((k, v)) = s.split_once('=') else { continue };
            let key = k.trim();
            let v = v.split('#').next().unwrap_or("").trim();
            let b = |d: i32| atoi_safe(v, d);
            match key {
                "enable" => c.enable = b(1),
                "log_level" => c.log_level = b(1),
                "charge_ctrl" => c.charge_ctrl = b(0),
                "charge_knee_soc" => c.charge_knee_soc = b(67),
                "charge_temp_wall" => c.charge_temp_wall = b(50),
                "charge_resume_temp" => c.charge_resume_temp = b(45),
                "charge_curve" => c.chg_curve = v.to_string(),
                "battery_cells" => c.battery_cells = b(0),
                "cvchg_enable" => c.cvchg_enable = b(0),
                "cvchg_thermal_target" => c.cvchg_thermal_target = b(450),
                "cvchg_max_temp" => c.cvchg_max_temp = b(500),
                "cvchg_resume_temp" => c.cvchg_resume_temp = b(480),
                "cvchg_setpoint" => c.cvchg_setpoint = b(0),
                "cvchg_pps_setpoint" => c.cvchg_pps_setpoint = b(0),
                "cvchg_cap_max" => c.cvchg_cap_max = b(0),
                "cvchg_pps_cap_max" => c.cvchg_pps_cap_max = b(5000),
                "cvchg_derate_floor" => c.cvchg_derate_floor = b(910),
                "cvchg_kmod_enable" => c.cvchg_kmod_enable = b(1),
                "cvchg_ladder_hook" => c.cvchg_ladder_hook = b(1),
                "cvchg_full_hook" => c.cvchg_full_hook = b(0),
                "cvchg_warm_hook" => c.cvchg_warm_hook = b(1),
                "cvchg_pdo_hook" => c.cvchg_pdo_hook = b(1),
                "cvchg_timer_reset" => c.cvchg_timer_reset = b(1),
                "cvchg_peak_boost" => c.cvchg_peak_boost = b(0),
                "cvchg_ufcs_enable" => c.cvchg_ufcs_enable = b(1),
                "cvchg_vooc_enable" => c.cvchg_vooc_enable = b(1),
                "cvchg_pps_enable" => c.cvchg_pps_enable = b(1),
                "cvchg_bypass_buck" => c.cvchg_bypass_buck = b(0),
                "cvchg_shell_inject" => c.cvchg_shell_inject = b(0),
                "cvchg_shell_val" => c.cvchg_shell_val = b(360),
                "unlock_enable" => c.unlock_enable = b(0),
                "unlock_mode" => c.unlock_mode = v.to_ascii_lowercase(),
                "unlock_target_mv" => c.unlock_target_mv = b(2750),
                "unlock_no_super_ps" => c.unlock_no_super_ps = b(0),
                "unlock_real_soc" => c.unlock_real_soc = b(0),
                _ => {}
            }
        }
    }
    clamp_cfg(&mut c);
    let mut out = String::new();
    let mut last_t = i64::MIN;
    for tok in c.chg_curve.split(',') {
        if let Some((a, b)) = tok.split_once(':') {
            if let (Ok(t), Ok(p)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
                if t >= last_t && t <= 90 && (20..=100).contains(&p) {
                    last_t = t;
                    if !out.is_empty() {
                        out.push(',');
                    }
                    out.push_str(&format!("{}:{}", t, p));
                }
            }
        }
    }
    c.chg_curve = if out.is_empty() { Cfg::default().chg_curve } else { out };
    st().c = c;
    if was_loaded && st().daemon {
        st().rt.cfg_changed = true;
    }
    true
}

pub fn cfg_set(key: &str, val: &str) -> Result<(), &'static str> {
    validate(key, val)?;
    let pconf = st().p.conf.clone();
    let old = fs::read_to_string(&pconf).unwrap_or_default();
    let mut out = String::new();
    let mut done = false;
    for line in old.lines() {
        let s = line.trim_start();
        let matched = !s.starts_with('#')
            && !s.starts_with(';')
            && s.split_once('=').map(|(k, _)| k.trim() == key).unwrap_or(false);
        if matched {
            if !done {
                out.push_str(&format!("{}={}\n", key, val));
                done = true;
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !done {
        out.push_str(&format!("{}={}\n", key, val));
    }
    if !write_atomic(&pconf, out.as_bytes(), true) {
        return Err("write");
    }
    st().conf_mtime = Some((-1, -1));
    cfg_load();
    Ok(())
}

pub fn read_buildprops() {
    let get = |k: &str| run_first_line(&["getprop", k], 1200).unwrap_or_default();
    let mkt = {
        let mut v = String::new();
        for k in ["ro.vendor.oplus.market.name", "ro.product.marketname", "ro.product.odm.marketname"] {
            let t = get(k);
            if !t.is_empty() {
                v = t;
                break;
            }
        }
        v
    };
    st().market = mkt;
    st().model = get("ro.product.model");
    st().device = get("ro.product.device");
    st().platform = get("ro.board.platform");
    st().android = get("ro.build.version.release");
}
