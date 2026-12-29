// ============================================================================
//  state.rs —— 全局状态（一加 15 独立充电守护进程）
//
//  主控循环单线程串行访问全局 State + st()，不加锁；
//  独立服务线程 op15chg-srv 仅通过不可变 ServerCtx + SyncSender 与主循环通信。
// ============================================================================
#![allow(static_mut_refs)]

use std::time::Instant;

pub const APP_VER: &str = "v1.1.0";
pub const APP_VC: i32 = 10100;

// ------------------------------------------------------------------- 路径 ----
#[derive(Default, Clone)]
pub struct Paths {
    pub data: String,
    pub moddir: String,
    pub sys: String,
    pub proc_: String,
    pub dev: String,
    pub conf: String,
    pub state: String,
    pub log: String,
    pub pid: String,
    pub sock: String,
    pub web: String,
    pub journal: String,
    pub bright: String,
}

fn env_or(k: &str, def: &str) -> String {
    match std::env::var(k) {
        Ok(v) if !v.is_empty() => v,
        _ => def.to_string(),
    }
}

pub fn path_init() -> Paths {
    let mut p = Paths::default();
    p.data = env_or("OP15CHG_DATA", "/data/adb/op15_charge");
    p.moddir = env_or("OP15CHG_MODDIR", "/data/adb/modules/op15_charge");
    p.sys = env_or("OP15CHG_SYS_ROOT", "/sys");
    p.proc_ = env_or("OP15CHG_PROC_ROOT", "/proc");
    p.dev = env_or("OP15CHG_DEV_ROOT", "/dev");
    p.conf = format!("{}/config.ini", p.data);
    p.state = format!("{}/state", p.data);
    p.log = format!("{}/op15chg.log", p.data);
    p.pid = format!("{}/op15chg-daemon.pid", p.data);
    p.sock = format!("{}/control.sock", p.data);
    p.journal = format!("{}/.restore.journal", p.data);
    p.web = env_or("OP15CHG_WEBROOT", &format!("{}/webroot", p.moddir));
    p
}

// ------------------------------------------------------------------- 配置 ----
#[derive(Clone)]
pub struct Cfg {
    pub enable: i32,
    pub log_level: i32,
    // 兼容充电限流（只降不升，默认关闭；多协议闭环接管时自动让渡）
    pub charge_ctrl: i32,
    pub charge_knee_soc: i32,
    pub charge_temp_wall: i32,
    pub charge_resume_temp: i32,
    pub chg_curve: String,
    pub battery_cells: i32,
    // 多协议恒压充电加速与速度型 PI 温控闭环（默认关闭，仅 UFCS/PPS 接管，SVOOC/PD 交还原厂）
    pub cvchg_enable: i32,
    pub cvchg_thermal_target: i32,
    pub cvchg_max_temp: i32,
    pub cvchg_resume_temp: i32,
    pub cvchg_setpoint: i32,
    pub cvchg_pps_setpoint: i32,
    pub cvchg_cap_max: i32,
    pub cvchg_pps_cap_max: i32,
    pub cvchg_derate_floor: i32,
    pub cvchg_kmod_enable: i32,
    pub cvchg_ladder_hook: i32,
    pub cvchg_full_hook: i32,
    pub cvchg_warm_hook: i32,
    pub cvchg_pdo_hook: i32,
    pub cvchg_timer_reset: i32,
    pub cvchg_peak_boost: i32,
    pub cvchg_ufcs_enable: i32,
    pub cvchg_vooc_enable: i32,
    pub cvchg_pps_enable: i32,
    pub cvchg_bypass_buck: i32,
    pub cvchg_shell_inject: i32,
    pub cvchg_shell_val: i32,
    // 一加 15 专属电池解容（默认关闭；纯用户态 Mode A1/A2，零 .ko、零写芯片）
    pub unlock_enable: i32,
    pub unlock_mode: String,
    pub unlock_target_mv: i32,
    pub unlock_no_super_ps: i32,
    pub unlock_real_soc: i32,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            enable: 1,
            log_level: 1,
            charge_ctrl: 0,
            charge_knee_soc: 67,
            charge_temp_wall: 50,
            charge_resume_temp: 45,
            chg_curve: "36:100,38:88,40:78,42:66,44:55,50:50".into(),
            battery_cells: 0,
            cvchg_enable: 0,
            cvchg_thermal_target: 450,
            cvchg_max_temp: 500,
            cvchg_resume_temp: 480,
            cvchg_setpoint: 0,
            cvchg_pps_setpoint: 0,
            cvchg_cap_max: 0,
            cvchg_pps_cap_max: 5000,
            cvchg_derate_floor: 910,
            cvchg_kmod_enable: 1,
            cvchg_ladder_hook: 1,
            cvchg_full_hook: 0,
            cvchg_warm_hook: 1,
            cvchg_pdo_hook: 1,
            cvchg_timer_reset: 1,
            cvchg_peak_boost: 0,
            cvchg_ufcs_enable: 1,
            cvchg_vooc_enable: 1,
            cvchg_pps_enable: 1,
            cvchg_bypass_buck: 0,
            cvchg_shell_inject: 0,
            cvchg_shell_val: 360,
            unlock_enable: 0,
            unlock_mode: "a1".into(),
            unlock_target_mv: 2750,
            unlock_no_super_ps: 0,
            unlock_real_soc: 0,
        }
    }
}

#[derive(Clone)]
pub struct JournalEntry {
    pub path: String,
    pub orig: String,
}

// --------------------------------------------------------------- 运行时 ----
#[derive(Default)]
pub struct Runtime {
    pub cur: String,
    pub screen: bool,
    pub screen_since: Option<Instant>,
    pub start_ts: i64,
    pub last_batt: i64,
    pub last_temp: i64,
    pub last_status: String,
    pub cfg_changed: bool,
    pub state_sig: u64,
    pub state_written: Option<Instant>,
}

#[derive(Default)]
pub struct EventState {
    pub ino_fd: i32,
    pub wd_data: i32,
    pub wd_mod: i32,
    pub wd_bright: i32,
    pub ok: bool,
}

#[derive(Default, Clone)]
pub struct ChgNode {
    pub path: String,
    pub valid: bool,
    pub kind: i32, // 0=uA 1=mA 2=charger v2 current_now
}

#[derive(Default)]
pub struct ChargeState {
    pub cur: ChgNode,
    pub suspend: ChgNode,
    pub ready: bool,
    pub active: bool,
    pub suspended: bool,
    pub gear: i32,
    pub last_pct: i32,
    pub orig_cur: i64,
    pub base_ma: i64,
    pub v2_written: i64,
    pub peak_w10: i64,
    pub peak_on_w10: i64,
    pub peak_off_w10: i64,
    pub cells: i32,
}

pub struct State {
    pub p: Paths,
    pub c: Cfg,
    pub rt: Runtime,
    pub ev: EventState,
    pub uev: crate::uevent::UeventState,
    pub chg: ChargeState,
    pub cv: crate::cvchg::CvChgState,
    pub chglog: crate::chglog::ChgLogState,
    pub unlock: crate::unlock::UnlockRuntime,
    pub journal: Vec<JournalEntry>,
    pub conf_mtime: Option<(i64, i64)>,
    pub daemon: bool,
    pub http_port: i32,
    pub http_errno: i32,
    pub web_token: Option<String>,
    pub tz_off: i64,
    pub log_writes: u64,
    pub trace: Option<String>,
    pub market: String,
    pub model: String,
    pub device: String,
    pub platform: String,
    pub android: String,
}

static mut G: Option<State> = None;

pub fn state_init() {
    let p = path_init();
    let http_port = std::env::var("OP15CHG_HTTP_PORT")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&v| v > 0 && v < 65536)
        .unwrap_or(7892);
    let trace = std::env::var("OP15CHG_WR_TRACE").ok().filter(|s| !s.is_empty());
    let s = State {
        p,
        c: Cfg::default(),
        rt: Runtime { screen: true, ..Default::default() },
        ev: EventState {
            ino_fd: -1,
            wd_data: -1,
            wd_mod: -1,
            wd_bright: -1,
            ok: false,
        },
        uev: crate::uevent::UeventState::fresh(),
        chg: ChargeState { last_pct: -1, ..Default::default() },
        cv: crate::cvchg::CvChgState::default(),
        chglog: crate::chglog::ChgLogState::default(),
        unlock: crate::unlock::UnlockRuntime::default(),
        journal: Vec::new(),
        conf_mtime: None,
        daemon: false,
        http_port,
        http_errno: 0,
        web_token: None,
        tz_off: 0,
        log_writes: 0,
        trace,
        market: String::new(),
        model: String::new(),
        device: String::new(),
        platform: String::new(),
        android: String::new(),
    };
    unsafe {
        G = Some(s);
    }
}

#[inline]
pub fn st() -> &'static mut State {
    unsafe {
        if G.is_none() {
            state_init();
        }
        G.as_mut().unwrap()
    }
}
