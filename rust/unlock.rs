// ============================================================================
//  unlock.rs —— 一加 15（PLK110 / CPH2745 / CPH2747）专属电池解容子系统
//
//  移植自 aapplle/op13-battery-unlock (uvctl v13.0.0) 并针对一加 15 深度适配：
//    * 仅采用纯用户态零写芯片方案（Mode A1 自定义关机电压 / Mode A2 去除 DDRC 渐进锁容），
//      无需加载额外 .ko，与 cvchg.ko 零冲突，伪回锁设备 100% 安全可逆；
//    * 原生大端二进制 DTBO (`oplus,mms_gauge/ddrc_strategy`) 解析，完整支持一加 15
//      顶层 6 温区 + 10x 比例档（兼顾防御性 4 温区 / 子节点兼容）与 16 项防投毒校验；
//    * 识别一加 15 专属 SUPER_ENDURANCE_MODE_VOTER (2900mV) 抬高现象，清晰呈现真实生效源；
//    * 所有 4 路电压投票器写入均登记到持久化 .restore.journal（含 0444 权限保护）；
//    * 可选禁止 1% 超级省电（oplusdevicepolicy 原始 XML 备份还原）与 chip_soc 绑定（多层安全解绑）；
//    * 外部 uvctl/uv2800 冲突检测与非一加 15 防御性 fail-closed 保护。
// ============================================================================
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cfg::{cfg_load, cfg_set};
use crate::journal;
use crate::state::{st, APP_VER};
use crate::util::*;

pub const VOT_GAUGE_SHUTDOWN: &str = "GAUGE_SHUTDOWN_VOLTAGE";
pub const VOT_TARGET_SHUTDOWN: &str = "TARGET_SHUTDOWN_VOLTAGE";
pub const VOT_GAUGE_TERM: &str = "GAUGE_TERM_VOLTAGE";
pub const VOT_TARGET_TERM: &str = "TARGET_TERM_VOLTAGE";

pub const ALL_VOLTAGE_VOTABLES: [&str; 4] = [
    VOT_GAUGE_SHUTDOWN,
    VOT_TARGET_SHUTDOWN,
    VOT_GAUGE_TERM,
    VOT_TARGET_TERM,
];

pub const POLICY_KEY: &str = "oplus_diable_super_power_saving_mode";
const RESCUE_PENDING_PATH: &str = "/data/adb/.op15chg_unlock_pending_restore";
const UNLOCK_LOG_MAX_BYTES: u64 = 256 * 1024;
const UV_TERM_MV_FLOOR: i32 = 2400;

// 一加 15（PLK110 / CPH2745 / CPH2747 / OP60FFL1）实测 DTBO 安全基线
const OP15_UV_THR_MV: i32 = 2750;
const OP15_FRESH_VBAT0_MV: i32 = 2750;
const OP15_FRESH_VBAT1_MV: i32 = 2900;
const OP15_SLIDER_MIN_MV: i32 = 2750;
const OP15_SLIDER_MAX_MV: i32 = 3050;
const OP15_DEFAULT_TARGET_MV: i32 = 2750;

const RATIO_DIRS: [&str; 6] = [
    "strategy_ratio_range_min",
    "strategy_ratio_range_low",
    "strategy_ratio_range_mid_low",
    "strategy_ratio_range_mid",
    "strategy_ratio_range_mid_high",
    "strategy_ratio_range_high",
];

const TEMP_NAMES_4: [&str; 4] = [
    "strategy_temp_cold",
    "strategy_temp_cool",
    "strategy_temp_normal",
    "strategy_temp_warm",
];

const TEMP_NAMES_6: [&str; 6] = [
    "strategy_temp_0",
    "strategy_temp_1",
    "strategy_temp_2",
    "strategy_temp_3",
    "strategy_temp_4",
    "strategy_temp_5",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockMode {
    ShutdownOnly, // a1: 纯用户态改关机电压（免 .ko、零写电量计终止电压）
    DdrcZero,     // a2: 4 路投票器锁定 0 循环出厂基准（免 .ko）
    DeepCalib,    // b : 一加 15 ADSP QBG 专属，按需加载独立 uvctl.ko 深度解耦校准
}

impl UnlockMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UnlockMode::ShutdownOnly => "a1",
            UnlockMode::DdrcZero => "a2",
            UnlockMode::DeepCalib => "b",
        }
    }

    pub fn from_str_strict(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "a1" | "shutdown" | "shutdown_only" => Some(UnlockMode::ShutdownOnly),
            "a2" | "ddrc_zero" | "ddrc-zero" => Some(UnlockMode::DdrcZero),
            "b" | "deep" | "deep_calib" | "calib" => Some(UnlockMode::DeepCalib),
            _ => None,
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        Self::from_str_strict(s).unwrap_or(UnlockMode::ShutdownOnly)
    }
}

/// 一加 15 Mode B 派生学习终止电压 T = 2*V_s - base（安全下限收紧至 2400mV，一加 15 base=2900 -> 2750=>2600mV）
pub fn derive_term_mv(vs: i32, base_mv: i32) -> i32 {
    let t = if base_mv > 0 && vs < base_mv {
        2 * vs - base_mv
    } else {
        vs
    };
    t.clamp(UV_TERM_MV_FLOOR, 4500)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PolicyOrigState {
    #[default]
    None,
    Absent,
    Existed,
}

impl PolicyOrigState {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyOrigState::None => "none",
            PolicyOrigState::Absent => "absent",
            PolicyOrigState::Existed => "existed",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "absent" => PolicyOrigState::Absent,
            "existed" => PolicyOrigState::Existed,
            _ => PolicyOrigState::None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnlockPersist {
    pub active_mode: String, // "factory" | "a1" | "a2" | "b" | "blocked"
    pub hw_dirty: bool,
    pub hw_orig_mv: i32,
    pub hw_written_mv: i32,
    pub degraded_reason: String,
    pub policy_orig: PolicyOrigState,
    pub policy_applied: bool,
    pub last_result: String,
    pub last_error: String,
    pub last_ts: i64,
}

impl UnlockPersist {
    pub fn load(path: &Path) -> Self {
        let mut s = Self::default();
        let Ok(txt) = fs::read_to_string(path) else { return s };
        for raw in txt.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                match k {
                    "active_mode" => s.active_mode = v.to_string(),
                    "hw_dirty" => s.hw_dirty = v == "1",
                    "hw_orig_mv" => s.hw_orig_mv = v.parse::<i32>().unwrap_or(0),
                    "hw_written_mv" => s.hw_written_mv = v.parse::<i32>().unwrap_or(0),
                    "degraded_reason" => s.degraded_reason = v.to_string(),
                    "policy_orig" => s.policy_orig = PolicyOrigState::from_str_loose(v),
                    "policy_applied" => s.policy_applied = v == "1",
                    "last_result" => s.last_result = v.to_string(),
                    "last_error" => s.last_error = v.to_string(),
                    "last_ts" => s.last_ts = v.parse::<i64>().unwrap_or(0),
                    _ => {}
                }
            }
        }
        s
    }

    pub fn save(&self, path: &Path) {
        let clean = |v: &str| v.chars().filter(|&c| c != '\n' && c != '\r').collect::<String>();
        let body = format!(
            "# OP15Charge unlock runtime state\n\
             active_mode={}\n\
             hw_dirty={}\n\
             hw_orig_mv={}\n\
             hw_written_mv={}\n\
             degraded_reason={}\n\
             policy_orig={}\n\
             policy_applied={}\n\
             last_result={}\n\
             last_error={}\n\
             last_ts={}\n",
            clean(&self.active_mode),
            if self.hw_dirty { 1 } else { 0 },
            self.hw_orig_mv,
            self.hw_written_mv,
            clean(&self.degraded_reason),
            self.policy_orig.as_str(),
            if self.policy_applied { 1 } else { 0 },
            clean(&self.last_result),
            clean(&self.last_error),
            self.last_ts
        );
        let _ = write_atomic(&path.to_string_lossy(), body.as_bytes(), false);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DdrcRow {
    pub cycle_thr: u32,
    pub vbat0_mv: u32,
    pub vbat1_mv: u32,
    pub idx: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DtSpec {
    pub ddrc_dir: PathBuf,
    pub batt_node: String,
    pub is_top_level: bool,
    pub uv_thr_mv: Option<i32>,
    pub ratio_range: Vec<u32>,
    pub temp_range: Vec<i32>,
    pub fresh_vbat0_mv: i32,
    pub fresh_vbat1_mv: i32,
    pub table_min_v1_mv: i32,
    pub table_max_v1_mv: i32,
    pub dual_ddrc: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdrcEval {
    pub batt_node: String,
    pub ratio: i64,
    pub region: usize,
    pub region_name: &'static str,
    pub temp_idx: usize,
    pub temp_name: &'static str,
    pub vbat0_mv: i32,
    pub vbat1_mv: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VotableSnapshot {
    pub name: String,
    pub exists: bool,
    pub force_active: bool,
    pub force_val: i32,
    pub effective_client: String,
    pub effective_val: Option<i32>,
    pub deep_count_val: Option<i32>,
    pub spec_val: Option<i32>,
    pub super_endurance_val: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct UnlockDevice {
    pub model: String,
    pub device_code: String,
    pub display_name: String,
    pub system_version: String,
    pub osrelease: String,
    pub is_op15: bool,
    pub supported: bool,
    pub blocked_reason: String,
    pub conflict_module: String,
    pub uv_thr_mv: i32,
    pub fresh_vbat0_mv: i32,
    pub fresh_vbat1_mv: i32,
    pub slider_min_mv: i32,
    pub slider_max_mv: i32,
    pub default_target_mv: i32,
    pub allow_mode_b: bool,
    pub derive_base_mv: i32,
    pub ko_exists: bool,
    pub dt_spec: Option<DtSpec>,
}

impl UnlockDevice {
    pub fn quick_presets(&self) -> Vec<i32> {
        let lo = self.slider_min_mv;
        let hi = self.slider_max_mv;
        let mut pts = vec![lo];
        let mut push_mid = |v: i32| {
            let c = (v / 10) * 10;
            if c > lo && c < hi && !pts.contains(&c) {
                pts.push(c);
            }
        };
        if self.is_op15 {
            push_mid(2850);
            push_mid(2900);
        } else {
            if self.uv_thr_mv > lo && self.uv_thr_mv < hi {
                push_mid(self.uv_thr_mv);
            }
            let mid = ((lo + hi) / 2 / 50) * 50;
            if mid > lo + 40 && mid < hi - 40 {
                push_mid(mid);
            }
            if self.fresh_vbat1_mv > lo && self.fresh_vbat1_mv < hi {
                push_mid(self.fresh_vbat1_mv);
            }
        }
        pts.sort();
        if hi > lo {
            if pts.len() > 3 {
                pts.truncate(3);
            }
            if !pts.contains(&hi) {
                pts.push(hi);
            }
        }
        pts
    }
}

#[derive(Default)]
pub struct UnlockRuntime {
    pub cached_spec: Option<DtSpec>,
    pub spec_probed: bool,
    pub real_soc_bound: bool,
    pub pending_b_retries: u8,
    pub pending_b_term: i32,
    pub pending_ps_retries: u8,
    pub active_mode: String,
    pub last_error: String,
    pub last_result: String,
}

/// 真实电量显示（chip_soc）是否处于激活态（零热路径 syscall，供 cvchg/charge/chglog 统一 SOC 口径）
pub fn real_soc_active() -> bool {
    (st().c.enable != 0 && st().c.unlock_enable != 0 && st().c.unlock_real_soc != 0)
        || st().unlock.real_soc_bound
}

// ----------------------------------------------------------------- 路径解析 ----
fn dry_run() -> bool {
    std::env::var("OP15CHG_UNLOCK_DRY_RUN").as_deref() == Ok("1")
        || std::env::var_os("OP15CHG_SYS_ROOT").is_some()
        || std::env::var_os("OP15CHG_PROC_ROOT").is_some()
}

fn vot_dir() -> PathBuf {
    PathBuf::from(format!("{}/oplus-votable", st().p.proc_))
}

fn dt_mms_gauge_dir() -> PathBuf {
    PathBuf::from(format!("{}/firmware/devicetree/base/soc/oplus,mms_gauge", st().p.sys))
}

fn dt_adsp_gauge_dir() -> PathBuf {
    PathBuf::from(format!(
        "{}/firmware/devicetree/base/soc/pmic-glink/battery-charger/oplus,adsp_gauge",
        st().p.sys
    ))
}

fn uvctl_ko_param_dir() -> PathBuf {
    PathBuf::from(format!("{}/module/uvctl/parameters", st().p.sys))
}

pub fn uvctl_ko_loaded() -> bool {
    uvctl_ko_param_dir().is_dir()
}

fn uvctl_ko_path() -> PathBuf {
    PathBuf::from(format!("{}/bin/uvctl.ko", st().p.moddir))
}

fn uvctl_ko_guard_file() -> PathBuf {
    PathBuf::from(format!("{}/.uvctl_insmod_pending", st().p.data))
}

fn oplus_batt_dir() -> PathBuf {
    let p1 = PathBuf::from(format!("{}/class/oplus_chg/battery", st().p.sys));
    if p1.is_dir() {
        return p1;
    }
    PathBuf::from(format!("{}/devices/virtual/oplus_chg/battery", st().p.sys))
}

fn oplus_common_dir() -> PathBuf {
    let p1 = PathBuf::from(format!("{}/devices/virtual/oplus_chg/common", st().p.sys));
    if p1.is_dir() {
        return p1;
    }
    PathBuf::from(format!("{}/class/oplus_chg/common", st().p.sys))
}

fn ps_batt_dir() -> PathBuf {
    PathBuf::from(format!("{}/class/power_supply/battery", st().p.sys))
}

fn oplus_mms_gauge_sysfs() -> PathBuf {
    PathBuf::from(format!(
        "{}/devices/platform/soc/soc:oplus,mms_gauge/oplus_mms/gauge",
        st().p.sys
    ))
}

fn unlock_state_file() -> PathBuf {
    PathBuf::from(format!("{}/unlock.state", st().p.data))
}

fn unlock_log_file() -> PathBuf {
    PathBuf::from(format!("{}/unlock.log", st().p.data))
}

fn policy_backup_file() -> PathBuf {
    PathBuf::from(format!("{}/devicepolicy.orig.xml", st().p.data))
}

fn fcc_cache_file() -> PathBuf {
    PathBuf::from(format!("{}/.unlock.fcc_cache", st().p.data))
}

fn policy_xml_path() -> PathBuf {
    if let Ok(p) = std::env::var("OP15CHG_POLICY_XML") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    PathBuf::from("/data/system/oplus_devicepolicy_data_customize.xml")
}

fn modules_root_dir() -> PathBuf {
    if let Ok(p) = std::env::var("OP15CHG_MODULES_ROOT") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    PathBuf::from("/data/adb/modules")
}

fn read_trimmed_p(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_i32_p(path: &Path) -> Option<i32> {
    read_trimmed_p(path)?.parse::<i32>().ok()
}

fn read_i64_p(path: &Path) -> Option<i64> {
    read_trimmed_p(path)?.parse::<i64>().ok()
}

fn append_unlock_log(msg: &str) {
    let p = unlock_log_file();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(md) = fs::metadata(&p) {
        if md.len() >= UNLOCK_LOG_MAX_BYTES {
            let bak = PathBuf::from(format!("{}.1", p.display()));
            let _ = fs::rename(&p, bak);
        }
    }
    let line = format!("{} unlock: {}\n", ts_string(), msg);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = f.write_all(line.as_bytes());
    }
    logmsg(&format!("unlock: {}", msg));
}

// ------------------------------------------------ DTBO ddrc_strategy 解析器 ----
pub fn parse_be_u32_vec(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for c in bytes.chunks_exact(4) {
        out.push(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
    }
    Some(out)
}

pub fn parse_be_i32_vec(bytes: &[u8]) -> Option<Vec<i32>> {
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for c in bytes.chunks_exact(4) {
        out.push(i32::from_be_bytes([c[0], c[1], c[2], c[3]]));
    }
    Some(out)
}

fn read_be_u32_vec(path: &Path) -> Option<Vec<u32>> {
    parse_be_u32_vec(&fs::read(path).ok()?)
}

fn read_be_i32_vec(path: &Path) -> Option<Vec<i32>> {
    parse_be_i32_vec(&fs::read(path).ok()?)
}

/// 解析并校验 16 字节/行的 DDRC 策略表（防投毒：16B 对齐、1..=8 行、首行 cycle=0、非递减、电压在 [2000,5000]mV）
pub fn parse_ddrc_table(bytes: &[u8]) -> Result<Vec<DdrcRow>, String> {
    if bytes.is_empty() {
        return Err("empty".into());
    }
    if bytes.len() % 16 != 0 {
        return Err(format!("size={}", bytes.len()));
    }
    let rows = bytes.len() / 16;
    if !(1..=8).contains(&rows) {
        return Err(format!("rows={}", rows));
    }
    let mut out = Vec::with_capacity(rows);
    let mut prev_f0: Option<u32> = None;
    for (i, c) in bytes.chunks_exact(16).enumerate() {
        let f0 = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        let v0 = u32::from_be_bytes([c[4], c[5], c[6], c[7]]);
        let v1 = u32::from_be_bytes([c[8], c[9], c[10], c[11]]);
        let idx = u32::from_be_bytes([c[12], c[13], c[14], c[15]]);
        if !(2000..=5000).contains(&v0) || !(2000..=5000).contains(&v1) {
            return Err(format!("volt_range(v0={},v1={})", v0, v1));
        }
        if i == 0 {
            if f0 != 0 {
                return Err(format!("f0_base({})", f0));
            }
        } else if let Some(prev) = prev_f0 {
            if f0 < prev {
                return Err(format!("f0_order({}<{})", f0, prev));
            }
        }
        prev_f0 = Some(f0);
        out.push(DdrcRow { cycle_thr: f0, vbat0_mv: v0, vbat1_mv: v1, idx });
    }
    Ok(out)
}

pub fn locate_ddrc_dir(mms_gauge_dt: &Path, battery_type: Option<&str>) -> Result<(PathBuf, String, bool, bool), String> {
    if !mms_gauge_dt.is_dir() {
        return Err(format!("mms_gauge DT dir missing: {}", mms_gauge_dt.display()));
    }
    let bt = battery_type.map(|s| s.trim()).filter(|s| !s.is_empty());

    if let Some(b) = bt {
        for sub_name in ["ddrc_strategy", "ddrc_strategy_0"] {
            let cand = mms_gauge_dt.join(b).join(sub_name);
            if cand.is_dir() {
                let dual = mms_gauge_dt.join(b).join("ddrc_strategy_1").is_dir();
                return Ok((cand, b.to_string(), false, dual));
            }
        }
    }

    let mut child_candidates: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(mms_gauge_dt) {
        for ent in entries.flatten() {
            let p = ent.path();
            if p.is_dir() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if name.starts_with("ddrc_strategy") {
                    continue;
                }
                for sub_name in ["ddrc_strategy", "ddrc_strategy_0"] {
                    let sub = p.join(sub_name);
                    if sub.is_dir() {
                        child_candidates.push((name.clone(), sub));
                        break;
                    }
                }
            }
        }
    }
    child_candidates.sort_by(|a, b| a.0.cmp(&b.0));

    if !child_candidates.is_empty() {
        if let Some(b) = bt {
            let first = &child_candidates[0];
            if first.0 != b {
                return Err(format!("battery_type={} mismatches child node={}", b, first.0));
            }
        } else if child_candidates.len() > 1 {
            return Err(format!("ambiguous multiple battery_type nodes ({})", child_candidates.len()));
        }
        let (cname, cpath) = &child_candidates[0];
        let dual = mms_gauge_dt.join(cname).join("ddrc_strategy_1").is_dir();
        return Ok((cpath.clone(), cname.clone(), false, dual));
    }

    // 一加 15 标准布局：顶层 `<dtb>/ddrc_strategy`
    let top = mms_gauge_dt.join("ddrc_strategy");
    if top.is_dir() {
        let dual = mms_gauge_dt.join("ddrc_strategy_1").is_dir();
        return Ok((top, bt.unwrap_or("default").to_string(), true, dual));
    }
    let top0 = mms_gauge_dt.join("ddrc_strategy_0");
    if top0.is_dir() {
        let dual = mms_gauge_dt.join("ddrc_strategy_1").is_dir();
        return Ok((top0, bt.unwrap_or("default").to_string(), true, dual));
    }
    Err(format!("no ddrc_strategy found under {}", mms_gauge_dt.display()))
}

fn read_uv_thr_for_node(mms_gauge_dt: &Path, ddrc_dir: &Path) -> Option<i32> {
    let mut dirs = Vec::new();
    if let Some(parent) = ddrc_dir.parent() {
        dirs.push(parent.to_path_buf());
    }
    if !dirs.iter().any(|d| d == mms_gauge_dt) {
        dirs.push(mms_gauge_dt.to_path_buf());
    }
    for d in dirs {
        if let Some(vals) = read_be_u32_vec(&d.join("deep_spec,uv_thr")) {
            if let Some(&v) = vals.first() {
                if (2000..=4000).contains(&v) {
                    return Some(v as i32);
                }
            }
        }
    }
    None
}

pub fn probe_dt_spec(mms_gauge_dt: &Path, battery_type: Option<&str>) -> Result<DtSpec, String> {
    let (ddrc_dir, batt_node, is_top_level, dual_ddrc) = locate_ddrc_dir(mms_gauge_dt, battery_type)?;

    let ratio_range = read_be_u32_vec(&ddrc_dir.join("oplus,ratio_range"))
        .ok_or_else(|| "missing oplus,ratio_range".to_string())?;
    if ratio_range.len() != 5 {
        return Err(format!("ratio_range len={} (expected 5)", ratio_range.len()));
    }
    if ratio_range.windows(2).any(|w| w[0] > w[1]) {
        return Err(format!("non-monotonic ratio_range: {:?}", ratio_range));
    }

    let temp_range = read_be_i32_vec(&ddrc_dir.join("oplus,temp_range"))
        .ok_or_else(|| "missing oplus,temp_range".to_string())?;
    if temp_range.len() != 3 && temp_range.len() != 5 {
        return Err(format!("temp_range len={} (expected 3 or 5)", temp_range.len()));
    }
    if temp_range.windows(2).any(|w| w[0] > w[1]) {
        return Err(format!("non-monotonic temp_range: {:?}", temp_range));
    }

    let temp_names: &[&str] = if temp_range.len() == 5 { &TEMP_NAMES_6 } else { &TEMP_NAMES_4 };
    let room_temp_name = if temp_range.len() == 5 { "strategy_temp_4" } else { "strategy_temp_normal" };

    let min_dir = ddrc_dir.join(RATIO_DIRS[0]);
    let fresh_bytes = fs::read(min_dir.join(room_temp_name))
        .map_err(|_| format!("missing fresh table {}/{}", RATIO_DIRS[0], room_temp_name))?;
    let fresh_rows = parse_ddrc_table(&fresh_bytes)?;

    let mut fresh_v0 = fresh_rows[0].vbat0_mv;
    let mut fresh_v1 = fresh_rows[0].vbat1_mv;
    for r in &fresh_rows {
        if r.cycle_thr <= 15 {
            fresh_v0 = fresh_v0.min(r.vbat0_mv);
            fresh_v1 = fresh_v1.min(r.vbat1_mv);
        }
    }

    let mut tmin = i32::MAX;
    let mut tmax = i32::MIN;
    for rdir in RATIO_DIRS {
        let pdir = ddrc_dir.join(rdir);
        if !pdir.is_dir() {
            continue;
        }
        for tname in temp_names {
            if let Ok(b) = fs::read(pdir.join(tname)) {
                if let Ok(rows) = parse_ddrc_table(&b) {
                    for r in rows {
                        tmin = tmin.min(r.vbat1_mv as i32);
                        tmax = tmax.max(r.vbat1_mv as i32);
                    }
                }
            }
        }
    }
    if tmin == i32::MAX {
        tmin = fresh_v1 as i32;
        tmax = fresh_v1 as i32;
    }

    let uv_thr_mv = read_uv_thr_for_node(mms_gauge_dt, &ddrc_dir);

    Ok(DtSpec {
        ddrc_dir,
        batt_node,
        is_top_level,
        uv_thr_mv,
        ratio_range,
        temp_range,
        fresh_vbat0_mv: fresh_v0 as i32,
        fresh_vbat1_mv: fresh_v1 as i32,
        table_min_v1_mv: tmin,
        table_max_v1_mv: tmax,
        dual_ddrc,
    })
}

pub fn eval_ddrc_with_spec(
    spec: &DtSpec,
    counts: i64,
    cc: i64,
    cali: i64,
    temp_01c: Option<i32>,
) -> Result<DdrcEval, String> {
    if !(0..=1_000_000).contains(&counts) {
        return Err(format!("counts out of range: {}", counts));
    }
    if !(0..=1_000_000).contains(&cc) {
        return Err(format!("cc out of range: {}", cc));
    }
    if !(0..=10_000).contains(&cali) {
        return Err(format!("count_cali out of range: {}", cali));
    }

    let scale = if spec.ratio_range.last().copied().unwrap_or(90) <= 15 { 1i64 } else { 10i64 };
    let ratio = if cc > 0 && cc < 5000 { (scale * counts) / cc } else { scale * counts };

    let mut region = 0usize;
    for (i, &thr) in spec.ratio_range.iter().enumerate() {
        if ratio >= thr as i64 {
            region = i + 1;
        }
    }
    let region = region.min(RATIO_DIRS.len() - 1);
    let region_name = RATIO_DIRS[region];

    let temp_names: &[&str] = if spec.temp_range.len() == 5 { &TEMP_NAMES_6 } else { &TEMP_NAMES_4 };
    let mut temp_idx = if spec.temp_range.len() == 5 { 4 } else { 2 };
    if let Some(t) = temp_01c {
        temp_idx = temp_names.len() - 1;
        for (j, &thr) in spec.temp_range.iter().enumerate() {
            if t <= thr {
                temp_idx = j;
                break;
            }
        }
    }
    let temp_name = temp_names[temp_idx];

    let table_path = spec.ddrc_dir.join(region_name).join(temp_name);
    let bytes = fs::read(&table_path)
        .map_err(|_| format!("missing table {}/{}", region_name, temp_name))?;
    let rows = parse_ddrc_table(&bytes)?;

    let mut chosen = rows[0];
    for r in &rows {
        let thr = (r.cycle_thr as i64 - cali).max(0);
        if thr <= cc {
            chosen = *r;
        }
    }
    let v0 = chosen.vbat0_mv as i32;
    let v1 = chosen.vbat1_mv as i32;
    if !(2400..=3600).contains(&v1) {
        return Err(format!("result vbat1={} out of [2400,3600]", v1));
    }
    Ok(DdrcEval {
        batt_node: spec.batt_node.clone(),
        ratio,
        region,
        region_name,
        temp_idx,
        temp_name,
        vbat0_mv: v0,
        vbat1_mv: v1,
    })
}

fn eval_live_ddrc(spec: Option<&DtSpec>) -> Option<DdrcEval> {
    let counts = read_i64_p(&oplus_common_dir().join("deep_dischg_counts"))?;
    let cc = read_i64_p(&oplus_batt_dir().join("battery_cc"))?;
    let cali = read_i64_p(&oplus_common_dir().join("deep_dischg_count_cali")).unwrap_or(0);
    let temp = read_i32_p(&ps_batt_dir().join("temp"));
    if let Some(s) = spec {
        eval_ddrc_with_spec(s, counts, cc, cali, temp).ok()
    } else {
        let btype = read_trimmed_p(&oplus_batt_dir().join("battery_type"));
        let sp = probe_dt_spec(&dt_mms_gauge_dir(), btype.as_deref()).ok()?;
        eval_ddrc_with_spec(&sp, counts, cc, cali, temp).ok()
    }
}

// ------------------------------------------------ 一加 15 专属机型解析 & 冲突 ----
fn detect_conflict_module() -> String {
    let mod_root = modules_root_dir();
    for id in ["uvctl", "uv2800"] {
        let dir = mod_root.join(id);
        if dir.is_dir() && !dir.join("disable").exists() && !dir.join("remove").exists() {
            return format!("module:{}", id);
        }
    }
    let sys_mod = PathBuf::from(format!("{}/module", st().p.sys));
    // 仅拦截旧版外部 uv2800 内核模块；/sys/module/uvctl 由本模块按需加载并管理
    if sys_mod.join("uv2800").is_dir() {
        return "kmod:uv2800".into();
    }
    String::new()
}

fn is_op15_sku(model: &str, device_code: &str) -> Option<&'static str> {
    let up = model.trim().to_ascii_uppercase();
    if up == "PLK110" || up.starts_with("PLK110-") {
        return Some("一加 15");
    }
    if up == "CPH2745" || up.starts_with("CPH2745-") {
        return Some("OnePlus 15 (Global)");
    }
    if up == "CPH2747" || up.starts_with("CPH2747-") {
        return Some("OnePlus 15 (NA)");
    }
    if device_code.trim().eq_ignore_ascii_case("OP60FFL1") {
        return Some("一加 15 (OP60FFL1)");
    }
    None
}

fn read_system_version() -> String {
    if dry_run() {
        return "ColorOS 17 (sandbox)".into();
    }
    for k in ["ro.build.display.id", "ro.build.version.oplusrom", "ro.build.version.release"] {
        if let Some(v) = run_first_line(&["getprop", k], 1000) {
            if !v.is_empty() {
                return v;
            }
        }
    }
    String::new()
}

fn cached_dt_spec() -> Option<DtSpec> {
    if !st().unlock.spec_probed {
        st().unlock.spec_probed = true;
        let btype = read_trimmed_p(&oplus_batt_dir().join("battery_type"));
        st().unlock.cached_spec = probe_dt_spec(&dt_mms_gauge_dir(), btype.as_deref()).ok();
    }
    st().unlock.cached_spec.clone()
}

pub fn resolve_device() -> UnlockDevice {
    let model = std::env::var("OP15CHG_UNLOCK_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if !st().model.is_empty() {
                st().model.clone()
            } else if dry_run() {
                "PLK110".to_string()
            } else {
                run_first_line(&["getprop", "ro.product.model"], 1000).unwrap_or_default()
            }
        });
    let device_code = if !st().device.is_empty() {
        st().device.clone()
    } else if dry_run() {
        "OP60FFL1".to_string()
    } else {
        run_first_line(&["getprop", "ro.product.device"], 1000).unwrap_or_default()
    };
    let osrelease = rdline(&format!("{}/sys/kernel/osrelease", st().p.proc_))
        .or_else(|| rdline("/proc/sys/kernel/osrelease"))
        .unwrap_or_default();
    let system_version = read_system_version();
    let dt_spec = cached_dt_spec();
    let has_vot = vot_dir().join(VOT_GAUGE_SHUTDOWN).is_dir();
    let has_adsp_gauge = dt_adsp_gauge_dir().is_dir();
    let ko_exists = uvctl_ko_path().is_file();
    let conflict = detect_conflict_module();

    if let Some(disp) = is_op15_sku(&model, &device_code) {
        let uv_thr = dt_spec.as_ref().and_then(|s| s.uv_thr_mv).unwrap_or(OP15_UV_THR_MV);
        let f0 = dt_spec.as_ref().map(|s| s.fresh_vbat0_mv).unwrap_or(OP15_FRESH_VBAT0_MV);
        let f1 = dt_spec.as_ref().map(|s| s.fresh_vbat1_mv).unwrap_or(OP15_FRESH_VBAT1_MV);
        let smin = uv_thr.clamp(OP15_SLIDER_MIN_MV, 3000);
        let smax = OP15_SLIDER_MAX_MV.max(f1).min(3250);
        let def = OP15_DEFAULT_TARGET_MV.clamp(smin, smax);
        let mut blocked = String::new();
        if !conflict.is_empty() {
            blocked = format!("检测到外部解容模块冲突（{}），请先停用或卸载后再启用本模块解容", conflict);
        } else if !has_vot {
            blocked = "未检测到 /proc/oplus-votable/GAUGE_SHUTDOWN_VOLTAGE，当前内核充电栈不可用".into();
        }
        // 仅在精确匹配一加 15 且检测到高通 ADSP QBG 节点（绝非外置 I2C Flash 电量计）时开放 Mode B
        let allow_b = blocked.is_empty() && has_adsp_gauge;
        let derive_base = if allow_b {
            if (2700..=3300).contains(&f1) { f1 } else { OP15_FRESH_VBAT1_MV }
        } else {
            0
        };
        return UnlockDevice {
            model: if model.is_empty() { "PLK110".into() } else { model },
            device_code,
            display_name: disp.to_string(),
            system_version,
            osrelease,
            is_op15: true,
            supported: blocked.is_empty(),
            blocked_reason: blocked,
            conflict_module: conflict,
            uv_thr_mv: uv_thr,
            fresh_vbat0_mv: f0,
            fresh_vbat1_mv: f1,
            slider_min_mv: smin,
            slider_max_mv: smax,
            default_target_mv: def,
            allow_mode_b: allow_b,
            derive_base_mv: derive_base,
            ko_exists,
            dt_spec,
        };
    }

    // 非一加 15 防御性处理：绝不开放 Mode B，无 votable 或无合法 DTBO ddrc_strategy 一律 fail-closed
    let model_norm = if model.is_empty() { "unknown".to_string() } else { model.clone() };
    if !conflict.is_empty() {
        return UnlockDevice {
            model: model_norm,
            device_code,
            display_name: format!("非一加 15（{}）", if model.is_empty() { "未知机型" } else { &model }),
            system_version,
            osrelease,
            is_op15: false,
            supported: false,
            blocked_reason: format!("检测到外部解容模块冲突（{}），已禁止写入以防投票器冲突", conflict),
            conflict_module: conflict,
            uv_thr_mv: 0,
            fresh_vbat0_mv: 0,
            fresh_vbat1_mv: 0,
            slider_min_mv: OP15_SLIDER_MIN_MV,
            slider_max_mv: OP15_SLIDER_MAX_MV,
            default_target_mv: OP15_DEFAULT_TARGET_MV,
            allow_mode_b: false,
            derive_base_mv: 0,
            ko_exists,
            dt_spec,
        };
    }
    if has_vot {
        if let Some(spec) = dt_spec {
            let uv_thr = spec.uv_thr_mv.unwrap_or(spec.fresh_vbat0_mv);
            let smin = uv_thr.clamp(2450, 3100);
            let smax = spec.fresh_vbat1_mv.max(smin + 100).clamp(smin, 3300);
            let def = spec.fresh_vbat0_mv.clamp(smin, smax);
            return UnlockDevice {
                model: model_norm,
                device_code,
                display_name: format!("{}（非一加 15 · DTBO 安全回退）", if model.is_empty() { "未知欧加机型" } else { &model }),
                system_version,
                osrelease,
                is_op15: false,
                supported: true,
                blocked_reason: String::new(),
                conflict_module: String::new(),
                uv_thr_mv: uv_thr,
                fresh_vbat0_mv: spec.fresh_vbat0_mv,
                fresh_vbat1_mv: spec.fresh_vbat1_mv,
                slider_min_mv: smin,
                slider_max_mv: smax,
                default_target_mv: def,
                allow_mode_b: false,
                derive_base_mv: 0,
                ko_exists,
                dt_spec: Some(spec),
            };
        }
    }

    UnlockDevice {
        model: model_norm,
        device_code,
        display_name: if model.is_empty() { "未识别设备".into() } else { format!("{}（不兼容）", model) },
        system_version,
        osrelease,
        is_op15: false,
        supported: false,
        blocked_reason: if has_vot {
            "非一加 15 且设备树未检测到合法 ddrc_strategy 硅碳降压表，出于电芯安全已禁止启用".into()
        } else {
            "未检测到 /proc/oplus-votable/GAUGE_SHUTDOWN_VOLTAGE，非兼容欧加充电栈".into()
        },
        conflict_module: String::new(),
        uv_thr_mv: 0,
        fresh_vbat0_mv: 0,
        fresh_vbat1_mv: 0,
        slider_min_mv: OP15_SLIDER_MIN_MV,
        slider_max_mv: OP15_SLIDER_MAX_MV,
        default_target_mv: OP15_DEFAULT_TARGET_MV,
        allow_mode_b: false,
        derive_base_mv: 0,
        ko_exists,
        dt_spec: None,
    }
}

// ------------------------------------------------ 4 路电压投票器读写（带 journal） ----
pub fn read_votable_status(name: &str) -> VotableSnapshot {
    let mut snap = VotableSnapshot { name: name.to_string(), ..Default::default() };
    let dir = vot_dir().join(name);
    if !dir.is_dir() {
        return snap;
    }
    snap.exists = true;
    snap.force_active = read_trimmed_p(&dir.join("force_active")).as_deref() == Some("1");
    snap.force_val = read_i32_p(&dir.join("force_val")).unwrap_or(0);

    if let Ok(text) = fs::read_to_string(dir.join("status")) {
        for line in text.lines() {
            if let Some(rest) = line.split("effective=").nth(1) {
                let mut parts = rest.split_whitespace();
                if let Some(cli) = parts.next() {
                    snap.effective_client = cli.to_string();
                }
                for tok in parts {
                    if let Some(v) = tok.strip_prefix("v=") {
                        if let Ok(n) = v.parse::<i32>() {
                            snap.effective_val = Some(n);
                        }
                    }
                }
            } else {
                let toks: Vec<&str> = line.split_whitespace().collect();
                let is_deep = toks.contains(&"DEEP_COUNT_VOTER:");
                let is_spec = toks.contains(&"SPEC_VOTER:");
                let is_se = toks.contains(&"SUPER_ENDURANCE_MODE_VOTER:");
                if (is_deep || is_spec || is_se) && toks.contains(&"en=1") {
                    for tok in &toks {
                        if let Some(v) = tok.strip_prefix("v=") {
                            if let Ok(n) = v.parse::<i32>() {
                                if is_deep {
                                    snap.deep_count_val = Some(n);
                                }
                                if is_spec {
                                    snap.spec_val = Some(n);
                                }
                                if is_se {
                                    snap.super_endurance_val = Some(n);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    snap
}

fn vot_force_set(name: &str, mv: i32) -> Result<bool, String> {
    let dir = vot_dir().join(name);
    if !dir.is_dir() {
        return Ok(false);
    }
    let fv = dir.join("force_val");
    let fa = dir.join("force_active");
    if !fv.exists() || !fa.exists() {
        return Err(format!("missing force_val/force_active in {}", dir.display()));
    }
    let fv_s = fv.to_string_lossy().into_owned();
    let fa_s = fa.to_string_lossy().into_owned();
    let want = mv.to_string();
    let cur_act = read_trimmed_p(&fa).unwrap_or_default();
    let cur_val = read_trimmed_p(&fv).unwrap_or_default();
    if cur_act == "1" && cur_val == want {
        let _ = fs::set_permissions(&fa, fs::Permissions::from_mode(0o444));
        return Ok(true);
    }
    // 严格先登记 journal 再写入（保持 0444 恢复与异常回放顺序）
    if !journal::record(&fv_s, "0") || !journal::record(&fa_s, "0") {
        return Err(format!("journal record failed for {}", name));
    }
    if !crate::cvchg::write_node_chmod(&fv_s, &want, false) {
        return Err(format!("write {} force_val={} failed", name, want));
    }
    if !crate::cvchg::write_node_chmod(&fa_s, "1", false) {
        return Err(format!("write {} force_active=1 failed", name));
    }
    let rb_act = read_trimmed_p(&fa).unwrap_or_default();
    let rb_val = read_trimmed_p(&fv).unwrap_or_default();
    if rb_act != "1" || rb_val != want {
        return Err(format!(
            "{} 回读校验不一致（active={} val={}，期望 1/{}）",
            name, rb_act, rb_val, want
        ));
    }
    Ok(true)
}

fn vot_force_clear(name: &str) -> Result<bool, String> {
    let dir = vot_dir().join(name);
    if !dir.is_dir() {
        return Ok(false);
    }
    let fv = dir.join("force_val");
    let fa = dir.join("force_active");
    if !fa.exists() {
        return Ok(false);
    }
    let fv_s = fv.to_string_lossy().into_owned();
    let fa_s = fa.to_string_lossy().into_owned();
    let cur_act = read_trimmed_p(&fa).unwrap_or_default();
    let cur_val = read_trimmed_p(&fv).unwrap_or_default();
    if cur_act == "0" && (cur_val.is_empty() || cur_val == "0") {
        let _ = fs::set_permissions(&fa, fs::Permissions::from_mode(0o444));
        journal::drop_where(|p| p == fa_s || p == fv_s);
        return Ok(true);
    }
    if !crate::cvchg::write_node_chmod(&fa_s, "0", false) {
        return Err(format!("clear {} force_active=0 failed", name));
    }
    if fv.exists() {
        let _ = crate::cvchg::write_node_chmod(&fv_s, "0", false);
    }
    let rb_act = read_trimmed_p(&fa).unwrap_or_default();
    if rb_act != "0" {
        return Err(format!("{} 清除回读失败（active={}）", name, rb_act));
    }
    journal::drop_where(|p| p == fa_s || p == fv_s);
    Ok(true)
}

fn clear_all_voltage_votables() -> Vec<String> {
    let mut errs = Vec::new();
    for name in ALL_VOLTAGE_VOTABLES {
        if let Err(e) = vot_force_clear(name) {
            errs.push(e);
        }
    }
    errs
}

// ------------------------------------------------ real_soc / policy / real_fcc ----
fn find_cmd(name: &str) -> String {
    for dir in [
        "/system/bin",
        "/system/xbin",
        "/vendor/bin",
        "/data/adb/ksu/bin",
        "/data/adb/ap/bin",
        "/data/adb/magisk",
        "/usr/bin",
        "/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return cand.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

pub fn read_real_soc_bind_layers() -> i32 {
    if dry_run() {
        return 0;
    }
    let count_in = |text: &str| -> i32 {
        text.lines().filter(|l| l.contains("chip_soc") && l.contains("capacity")).count() as i32
    };
    let ns_self = fs::read_link("/proc/self/ns/mnt").ok();
    let ns_init = fs::read_link("/proc/1/ns/mnt").ok();
    if ns_self.is_some() && ns_init.is_some() && ns_self != ns_init {
        if let Ok(out) = Command::new(find_cmd("nsenter"))
            .args(["-t", "1", "-m", "--", "cat", "/proc/self/mountinfo"])
            .output()
        {
            if out.status.success() {
                return count_in(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }
    fs::read_to_string("/proc/self/mountinfo").map(|s| count_in(&s)).unwrap_or(0)
}

pub fn unbind_real_soc() -> i32 {
    if dry_run() {
        st().unlock.real_soc_bound = false;
        return 0;
    }
    let cap = ps_batt_dir().join("capacity");
    let cap_s = cap.to_string_lossy().into_owned();
    let mut removed = 0;
    let nsenter = find_cmd("nsenter");
    for _ in 0..8 {
        let ok = Command::new(&nsenter)
            .args(["-t", "1", "-m", "--", "umount", &cap_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            removed += 1;
        } else {
            break;
        }
    }
    let umount = find_cmd("umount");
    for _ in 0..8 {
        let ok = Command::new(&umount)
            .arg(&cap_s)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            removed += 1;
        } else {
            break;
        }
    }
    if read_real_soc_bind_layers() > 0 {
        let _ = Command::new(&nsenter)
            .args(["-t", "1", "-m", "--", "umount", "-l", &cap_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new(&umount)
            .args(["-l", &cap_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        removed += 1;
    }
    if removed > 0 {
        let _ = fs::write(ps_batt_dir().join("uevent"), "change\n");
    }
    st().unlock.real_soc_bound = false;
    removed
}

pub fn bind_real_soc() -> Result<(), String> {
    if dry_run() {
        st().unlock.real_soc_bound = true;
        return Ok(());
    }
    let cs = oplus_batt_dir().join("chip_soc");
    let cap = ps_batt_dir().join("capacity");
    if !cs.exists() || !cap.exists() {
        return Err("缺少 chip_soc 或 capacity sysfs 节点".into());
    }
    let _ = unbind_real_soc();
    let cs_s = cs.to_string_lossy().into_owned();
    let cap_s = cap.to_string_lossy().into_owned();
    let ns_self = fs::read_link("/proc/self/ns/mnt").ok();
    let ns_init = fs::read_link("/proc/1/ns/mnt").ok();
    let in_init_ns = ns_self.is_none() || ns_init.is_none() || ns_self == ns_init;

    let ns_ok = Command::new(find_cmd("nsenter"))
        .args(["-t", "1", "-m", "--", "mount", "--bind", &cs_s, &cap_s])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let ok = if ns_ok {
        true
    } else if in_init_ns {
        Command::new(find_cmd("mount"))
            .args(["--bind", &cs_s, &cap_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        false
    };
    if ok {
        st().unlock.real_soc_bound = true;
        let _ = fs::write(ps_batt_dir().join("uevent"), "change\n");
        Ok(())
    } else {
        st().unlock.real_soc_bound = false;
        Err("mount --bind chip_soc -> capacity 失败（init 挂载命名空间）".into())
    }
}

fn apply_super_ps_policy(pst: &mut UnlockPersist) -> Result<(), String> {
    let xml = policy_xml_path();
    let bak = policy_backup_file();
    if dry_run() {
        if !pst.policy_applied {
            if xml.is_file() {
                if let Ok(data) = fs::read(&xml) {
                    let _ = fs::write(&bak, data);
                    pst.policy_orig = PolicyOrigState::Existed;
                }
            } else {
                pst.policy_orig = PolicyOrigState::Absent;
            }
        }
        pst.policy_applied = true;
        return Ok(());
    }

    let su = find_cmd("su");
    let probe_cmd = format!("service call oplusdevicepolicy 4 s16 {} i32 1", POLICY_KEY);
    // 绝不在单线程主控充循环中阻塞 4s 睡眠等待；仅做单次快速探测，开机未就绪时交由 unlock::tick() 异步重试
    let mut ready = false;
    if let Ok(o) = Command::new(&su).args(["1000", "-c", &probe_cmd]).output() {
        let txt = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        if txt.contains("Parcel") && !txt.contains("Exception") {
            ready = true;
        } else if txt.contains("Transaction too large") {
            return Err("oplusdevicepolicy Transaction too large".into());
        }
    }
    if !ready {
        st().unlock.pending_ps_retries = 10;
        return Err("oplusdevicepolicy 服务暂未就绪，已登记后台 1s 非阻塞重试".into());
    }
    st().unlock.pending_ps_retries = 0;

    let mut next_orig = pst.policy_orig;
    if !pst.policy_applied {
        if xml.is_file() {
            let data = fs::read(&xml).map_err(|e| format!("读取原始策略 XML 失败: {}", e))?;
            if let Some(p) = bak.parent() {
                let _ = fs::create_dir_all(p);
            }
            fs::write(&bak, data).map_err(|e| format!("备份原始策略 XML 失败: {}", e))?;
            let _ = fs::set_permissions(&bak, fs::Permissions::from_mode(0o600));
            next_orig = PolicyOrigState::Existed;
        } else {
            next_orig = PolicyOrigState::Absent;
        }
    }

    let set_cmd = format!("service call oplusdevicepolicy 1 s16 {} s16 true i32 1", POLICY_KEY);
    let out = Command::new(&su)
        .args(["1000", "-c", &set_cmd])
        .output()
        .map_err(|e| format!("执行 oplusdevicepolicy 失败: {}", e))?;
    let txt = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() && txt.contains("Parcel") && !txt.contains("Exception") {
        pst.policy_orig = next_orig;
        pst.policy_applied = true;
        Ok(())
    } else {
        Err(format!("设置禁止 1% 超级省电失败: {}", txt.trim().chars().take(80).collect::<String>()))
    }
}

fn restore_super_ps_policy(pst: &mut UnlockPersist) {
    let xml = policy_xml_path();
    let bak = policy_backup_file();
    if !dry_run() {
        let su = find_cmd("su");
        let cmd = format!("service call oplusdevicepolicy 1 s16 {} s16 false i32 1", POLICY_KEY);
        let _ = Command::new(&su)
            .args(["1000", "-c", &cmd])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !st().cv.engaged {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    match pst.policy_orig {
        PolicyOrigState::Existed => {
            if bak.is_file() {
                if let Ok(data) = fs::read(&bak) {
                    if fs::write(&xml, data).is_ok() {
                        let _ = fs::set_permissions(&xml, fs::Permissions::from_mode(0o600));
                        if !dry_run() {
                            let _ = Command::new(find_cmd("chown"))
                                .args(["system:system", &xml.to_string_lossy()])
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        }
                        let _ = fs::remove_file(&bak);
                    }
                }
            }
        }
        PolicyOrigState::Absent => {
            let _ = fs::remove_file(&xml);
        }
        PolicyOrigState::None => {}
    }
    pst.policy_applied = false;
    pst.policy_orig = PolicyOrigState::None;
}

/// 读取真实电池 FCC（mAh，60 秒缓存）：
/// 1) dmesg `bs_update_data fcc=`（ColorOS 16/17 实测精确）
/// 2) `oplus_mms/gauge/{item_id=7,data}`（读完还原原 item_id）
/// 3) 回退 `battery_fcc`（表显值）
pub fn read_real_fcc() -> (Option<i32>, &'static str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cache = fcc_cache_file();
    if let Some(cached) = read_trimmed_p(&cache) {
        let mut it = cached.split_whitespace();
        if let (Some(v), Some(src), Some(ts)) = (it.next(), it.next(), it.next()) {
            if let (Ok(val), Ok(t)) = (v.parse::<i32>(), ts.parse::<u64>()) {
                if now >= t && now - t < 60 && val > 0 {
                    let s = match src {
                        "bs" => "bs",
                        "mms" => "mms",
                        _ => "display",
                    };
                    return (Some(val), s);
                }
            }
        }
    }

    if !dry_run() {
        if let Ok(out) = Command::new(find_cmd("dmesg")).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines().rev() {
                    if line.contains("bs_update_data") {
                        if let Some(rest) = line.split("fcc=").nth(1) {
                            let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                            if let Ok(v) = num.parse::<i32>() {
                                if v > 500 {
                                    let _ = write_atomic(
                                        &cache.to_string_lossy(),
                                        format!("{} bs {}\n", v, now).as_bytes(),
                                        false,
                                    );
                                    return (Some(v), "bs");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mms = oplus_mms_gauge_sysfs();
    let item_id = mms.join("item_id");
    let data = mms.join("data");
    if item_id.exists() && data.exists() {
        let orig = read_trimmed_p(&item_id);
        if fs::write(&item_id, "7\n").is_ok() {
            let raw = read_i32_p(&data);
            if let Some(ref o) = orig {
                if o != "7" && !o.is_empty() {
                    let _ = fs::write(&item_id, format!("{}\n", o));
                }
            }
            if let Some(v) = raw {
                if v > 500 {
                    let _ = write_atomic(
                        &cache.to_string_lossy(),
                        format!("{} mms {}\n", v, now).as_bytes(),
                        false,
                    );
                    return (Some(v), "mms");
                }
            }
        }
    }

    if let Some(v) = read_i32_p(&oplus_batt_dir().join("battery_fcc")) {
        if v > 0 {
            let _ = write_atomic(
                &cache.to_string_lossy(),
                format!("{} display {}\n", v, now).as_bytes(),
                false,
            );
            return (Some(v), "display");
        }
    }
    (None, "none")
}

fn read_battery_voltage_mv() -> Option<i32> {
    let raw = read_i64_p(&ps_batt_dir().join("voltage_now"))?;
    if raw <= 0 {
        return None;
    }
    let mv = if raw > 20_000 { raw / 1000 } else { raw };
    (2000..=15_000).contains(&mv).then_some(mv as i32)
}

fn check_voltage_safe_for_raise(target_orig_mv: i32, force_low_volt: bool) -> Result<(), String> {
    if force_low_volt {
        return Ok(());
    }
    if let Some(vnow) = read_battery_voltage_mv() {
        if vnow < target_orig_mv + 50 {
            return Err(format!(
                "当前单芯电压 {} mV 低于原厂安全门槛 {} mV（含 50mV 裕度），请充电后再恢复原厂（或确认后强制恢复）",
                vnow,
                target_orig_mv + 50
            ));
        }
    }
    Ok(())
}

// ------------------------------------------ 独立 uvctl.ko 生命周期与 Mode B ----
fn ko_guard_signature(ko_path: &Path, osrel: &str) -> String {
    let meta = fs::metadata(ko_path).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}:{}:{}", len, mtime, osrel.trim())
}

fn should_skip_uvctl_insmod(guard_file: &Path, sig: &str) -> bool {
    !sig.is_empty() && read_trimmed_p(guard_file).map(|prev| !prev.is_empty() && prev == sig).unwrap_or(false)
}

fn ko_adsp_read() -> Option<i32> {
    let p = uvctl_ko_param_dir().join("adsp_read");
    if !p.exists() {
        return None;
    }
    if !dry_run() {
        fs::write(&p, "1\n").ok()?;
    }
    read_i32_p(&p).filter(|&v| (UV_TERM_MV_FLOOR..=4500).contains(&v))
}

fn ko_adsp_write(mv: i32) -> Result<Option<i32>, String> {
    if !(UV_TERM_MV_FLOOR..=4500).contains(&mv) {
        return Err(format!("adsp_write 数值越界: {} mV", mv));
    }
    let p = uvctl_ko_param_dir().join("adsp_write");
    if !p.exists() {
        return Err("uvctl.ko adsp_write 参数不可用".into());
    }
    fs::write(&p, format!("{}\n", mv)).map_err(|e| format!("写入 adsp_write={} 失败: {}", mv, e))?;
    if dry_run() {
        let _ = fs::write(uvctl_ko_param_dir().join("adsp_read"), format!("{}\n", mv));
        return Ok(Some(mv));
    }
    Ok(ko_adsp_read())
}

fn trigger_ddrc_dev_capture() -> bool {
    if dry_run() {
        return true;
    }
    let p = oplus_common_dir().join("deep_dischg_counts");
    if let Some(cur) = read_i64_p(&p) {
        return fs::write(&p, format!("{}\n", cur)).is_ok();
    }
    false
}

fn import_rescue_pending(pst: &mut UnlockPersist) {
    if dry_run() {
        return;
    }
    let rescue = Path::new(RESCUE_PENDING_PATH);
    if rescue.is_file() {
        if let Some(mv) = read_i32_p(rescue) {
            if (UV_TERM_MV_FLOOR..=4500).contains(&mv) {
                pst.hw_dirty = true;
                if pst.hw_orig_mv < UV_TERM_MV_FLOOR {
                    pst.hw_orig_mv = mv;
                }
                append_unlock_log(&format!("接管上次未完成硬件恢复原厂值: {} mV", mv));
            }
        }
    }
}

fn resolve_factory_orig_mv(dev: &UnlockDevice, pst: &UnlockPersist) -> Option<i32> {
    let dt_min = dev.dt_spec.as_ref().map(|s| s.table_min_v1_mv).unwrap_or(UV_TERM_MV_FLOOR);
    let floor = if dev.fresh_vbat1_mv >= UV_TERM_MV_FLOOR {
        dt_min.min(dev.fresh_vbat1_mv)
    } else {
        dt_min
    }
    .max(UV_TERM_MV_FLOOR);

    if pst.hw_orig_mv >= floor && pst.hw_orig_mv <= 4500 {
        return Some(pst.hw_orig_mv);
    }
    eval_live_ddrc(dev.dt_spec.as_ref())
        .map(|e| e.vbat1_mv)
        .filter(|&v| (UV_TERM_MV_FLOOR..=4500).contains(&v))
        .or_else(|| (dev.fresh_vbat1_mv >= UV_TERM_MV_FLOOR).then_some(dev.fresh_vbat1_mv))
}

fn try_load_uvctl_ko(dev: &UnlockDevice) -> Result<(), String> {
    if uvctl_ko_loaded() {
        return Ok(());
    }
    if !dev.allow_mode_b {
        return Err("device_not_whitelisted_for_mode_b".into());
    }
    let ko_path = uvctl_ko_path();
    if !ko_path.is_file() {
        return Err(format!("uvctl_ko_missing({})", ko_path.display()));
    }
    let guard_file = uvctl_ko_guard_file();
    let sig = ko_guard_signature(&ko_path, &dev.osrelease);
    if should_skip_uvctl_insmod(&guard_file, &sig) {
        append_unlock_log(&format!("防开机循环守卫已拦截重复 insmod ({})", sig));
        return Err("insmod_crash_guarded".into());
    }
    if dry_run() {
        return Err("uvctl_ko_not_loaded_in_sandbox".into());
    }
    if !Path::new("/sys/module/oplus_chg_v2").is_dir() {
        return Err("oplus_chg_v2_not_ready".into());
    }
    let _ = write_atomic(&guard_file.to_string_lossy(), format!("{}\n", sig).as_bytes(), true);
    let status = Command::new(find_cmd("insmod"))
        .arg(&ko_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_file(&guard_file);

    match status {
        Ok(s) if s.success() && uvctl_ko_loaded() => {
            append_unlock_log(&format!("按需加载独立内核模块 uvctl.ko 成功（{}）", ko_path.display()));
            Ok(())
        }
        Ok(s) => Err(format!("uvctl_insmod_failed(rc={:?})", s.code())),
        Err(e) => Err(format!("uvctl_insmod_exec_failed({})", e)),
    }
}

fn unload_uvctl_ko() {
    if !uvctl_ko_loaded() {
        return;
    }
    let _ = fs::write(uvctl_ko_param_dir().join("resume"), "0\n");
    if dry_run() {
        return;
    }
    let ok = Command::new(find_cmd("rmmod"))
        .arg("uvctl")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && !uvctl_ko_loaded() {
        append_unlock_log("已安全卸载独立内核模块 uvctl.ko（零内核模块留存）");
    } else if !uvctl_ko_loaded() {
        append_unlock_log("uvctl.ko 已卸载");
    } else {
        append_unlock_log("uvctl.ko 暂无法 rmmod（已通过 resume=0 旁路并清空全部投票覆写）");
    }
}

fn try_restore_hardware_term_volt(
    dev: &UnlockDevice,
    pst: &mut UnlockPersist,
    force_low_volt: bool,
) -> Result<bool, String> {
    if !pst.hw_dirty {
        return Ok(false);
    }
    let orig = resolve_factory_orig_mv(dev, pst)
        .ok_or_else(|| "无法计算原厂终止电压基准，拒绝写回".to_string())?;
    check_voltage_safe_for_raise(orig, force_low_volt)?;

    // 路径 1：uvctl.ko 已加载 -> 先置 resume=0，再经 adsp_write 写回原厂值并回读校验
    if uvctl_ko_loaded() {
        fs::write(uvctl_ko_param_dir().join("resume"), "0\n")
            .map_err(|e| format!("置位 uvctl resume=0 失败: {}", e))?;
        if ko_adsp_read().is_none() {
            trigger_ddrc_dev_capture();
            if !dry_run() {
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        if let Ok(rb) = ko_adsp_write(orig) {
            if rb == Some(orig) {
                pst.hw_dirty = false;
                pst.hw_written_mv = 0;
                if !dry_run() {
                    let _ = fs::remove_file(RESCUE_PENDING_PATH);
                }
                append_unlock_log(&format!("已通过 uvctl.ko 安全回写原厂终止电压 {} mV（校验一致）", orig));
                return Ok(true);
            }
        }
    }

    // 路径 2：纯用户态原生 GAUGE_TERM_VOLTAGE 回调写回原厂值
    if vot_dir().join(VOT_GAUGE_TERM).is_dir() && vot_force_set(VOT_GAUGE_TERM, orig)? {
        if !dry_run() {
            std::thread::sleep(Duration::from_millis(600));
        }
        let _ = vot_force_clear(VOT_GAUGE_TERM);
        pst.hw_dirty = false;
        pst.hw_written_mv = 0;
        if !dry_run() {
            let _ = fs::remove_file(RESCUE_PENDING_PATH);
        }
        append_unlock_log(&format!("已通过原生 GAUGE_TERM_VOLTAGE 写回原厂终止电压 {} mV", orig));
        return Ok(true);
    }

    Err("缺少可用的硬件终止电压恢复通道".into())
}

// ------------------------------------------------ 核心应用与恢复状态机 ----
fn sync_runtime_cache(pst: &UnlockPersist) {
    st().unlock.active_mode = pst.active_mode.clone();
    st().unlock.last_result = pst.last_result.clone();
    st().unlock.last_error = pst.last_error.clone();
}

pub fn apply_current() -> Result<String, String> {
    let dev = resolve_device();
    let st_path = unlock_state_file();
    let mut pst = UnlockPersist::load(&st_path);
    import_rescue_pending(&mut pst);
    let enable_global = st().c.enable != 0;
    let u_en = st().c.unlock_enable != 0;

    if !enable_global || !u_en {
        return restore_inner(&dev, &mut pst, false, false);
    }

    if !dev.supported {
        st().unlock.pending_b_retries = 0;
        st().unlock.pending_b_term = 0;
        st().unlock.pending_ps_retries = 0;
        let _ = clear_all_voltage_votables();
        unload_uvctl_ko();
        pst.active_mode = "blocked".into();
        pst.degraded_reason = dev.blocked_reason.clone();
        pst.last_error = dev.blocked_reason.clone();
        pst.last_result = "拒绝应用：设备不满足安全门禁".into();
        pst.last_ts = now_s();
        pst.save(&st_path);
        sync_runtime_cache(&pst);
        append_unlock_log(&format!("拒绝应用: {}", dev.blocked_reason));
        return Err(dev.blocked_reason);
    }

    let req_mode = UnlockMode::from_str_loose(&st().c.unlock_mode);
    let target_mv = st().c.unlock_target_mv.clamp(dev.slider_min_mv, dev.slider_max_mv);
    pst.degraded_reason.clear();

    let effective_mode = match req_mode {
        UnlockMode::DeepCalib => {
            if !dev.allow_mode_b {
                pst.degraded_reason = "device_not_whitelisted_for_mode_b".into();
                append_unlock_log("当前设备未命中一加 15 ADSP QBG 白名单，自动优雅降级至 Mode A1");
                UnlockMode::ShutdownOnly
            } else if let Err(e) = try_load_uvctl_ko(&dev) {
                pst.degraded_reason = e.clone();
                append_unlock_log(&format!("uvctl.ko 加载失败（{}），自动优雅降级至 Mode A1", e));
                UnlockMode::ShutdownOnly
            } else {
                UnlockMode::DeepCalib
            }
        }
        other => other,
    };

    match effective_mode {
        UnlockMode::ShutdownOnly => {
            st().unlock.pending_b_retries = 0;
            st().unlock.pending_b_term = 0;
            if pst.hw_dirty {
                try_restore_hardware_term_volt(&dev, &mut pst, false)?;
                pst.save(&st_path);
            } else if pst.active_mode == "a2" {
                let snap = read_votable_status(VOT_GAUGE_TERM);
                let orig_term = snap
                    .deep_count_val
                    .or_else(|| eval_live_ddrc(dev.dt_spec.as_ref()).map(|e| e.vbat1_mv))
                    .unwrap_or(0);
                if orig_term > dev.fresh_vbat1_mv {
                    check_voltage_safe_for_raise(orig_term, false)?;
                }
            }
            // 先建立用户态关机保护再卸载 uvctl.ko，确保卸载瞬间关机门槛不跳升
            if !vot_force_set(VOT_GAUGE_SHUTDOWN, target_mv)? {
                return Err("GAUGE_SHUTDOWN_VOLTAGE 投票器不可用".into());
            }
            let _ = vot_force_set(VOT_TARGET_SHUTDOWN, target_mv);
            unload_uvctl_ko();
            // Mode A1 严格释放 TERM 投票，确保零写入电量计终止电压
            let _ = vot_force_clear(VOT_GAUGE_TERM);
            let _ = vot_force_clear(VOT_TARGET_TERM);
            pst.active_mode = "a1".into();
            pst.last_result = if pst.degraded_reason.is_empty() {
                format!("Mode A1 已生效：关机门槛 {} mV（零写芯片）", target_mv)
            } else {
                format!("Mode B 已自动降级为 Mode A1：关机门槛 {} mV（原因：{}）", target_mv, pst.degraded_reason)
            };
            pst.last_error.clear();
            append_unlock_log(&pst.last_result);
        }
        UnlockMode::DdrcZero => {
            st().unlock.pending_b_retries = 0;
            st().unlock.pending_b_term = 0;
            if pst.hw_dirty {
                try_restore_hardware_term_volt(&dev, &mut pst, false)?;
                pst.save(&st_path);
            }
            let v0 = dev.fresh_vbat0_mv;
            let v1 = dev.fresh_vbat1_mv;
            if !vot_force_set(VOT_GAUGE_SHUTDOWN, v0)? {
                return Err("GAUGE_SHUTDOWN_VOLTAGE 投票器不可用".into());
            }
            let _ = vot_force_set(VOT_TARGET_SHUTDOWN, v0);
            unload_uvctl_ko();
            if !vot_force_set(VOT_GAUGE_TERM, v1)? {
                return Err("GAUGE_TERM_VOLTAGE 投票器不可用".into());
            }
            let _ = vot_force_set(VOT_TARGET_TERM, v1);
            pst.active_mode = "a2".into();
            pst.last_result = format!("Mode A2 已生效：锁定 0 循环出厂档 {}/{} mV", v0, v1);
            pst.last_error.clear();
            append_unlock_log(&pst.last_result);
        }
        UnlockMode::DeepCalib => {
            // 先清除 /proc/oplus-votable 的 force_active，避免遮蔽 uvctl.ko 的 vote_override("UVCTL")
            let _ = clear_all_voltage_votables();
            let base = dev.derive_base_mv;
            let term = derive_term_mv(target_mv, base);
            let kdir = uvctl_ko_param_dir();

            fs::write(kdir.join("uv_base_mv"), format!("{}\n", base))
                .map_err(|e| format!("写入 uv_base_mv 失败: {}", e))?;
            fs::write(kdir.join("uv_target_mv"), format!("{}\n", target_mv))
                .map_err(|e| format!("写入 uv_target_mv 失败: {}", e))?;

            // 黄金顺序：在 resume=1 激活覆写前（uv_bypass=1 旁路态）先捕获 uv_dev 读取纯净原厂 ADSP 终止电压；
            // 严禁在单线程 200ms 控充主循环内执行秒级 sleep，未就绪部分交由 unlock::tick() 每 1s 非阻塞补齐。
            if pst.hw_orig_mv < UV_TERM_MV_FLOOR {
                let mut orig_hw = ko_adsp_read();
                if orig_hw.is_none() {
                    trigger_ddrc_dev_capture();
                    if !dry_run() && !st().cv.engaged {
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    orig_hw = ko_adsp_read();
                }
                if let Some(ohw) = orig_hw {
                    if ohw >= dev.fresh_vbat1_mv {
                        pst.hw_orig_mv = ohw;
                        pst.save(&st_path);
                    }
                }
            }

            fs::write(kdir.join("resume"), "1\n")
                .map_err(|e| format!("激活 uvctl resume=1 失败: {}", e))?;

            let mut cur_hw = ko_adsp_read();
            if cur_hw.is_none() {
                trigger_ddrc_dev_capture();
                if !dry_run() && !st().cv.engaged {
                    std::thread::sleep(Duration::from_millis(80));
                    cur_hw = ko_adsp_read();
                }
            }
            let mut need_async_sync = false;
            if let Some(hw) = cur_hw {
                if pst.hw_orig_mv < UV_TERM_MV_FLOOR {
                    if hw >= dev.fresh_vbat1_mv {
                        pst.hw_orig_mv = hw;
                    } else if let Some(dt_orig) = resolve_factory_orig_mv(&dev, &pst) {
                        pst.hw_orig_mv = dt_orig;
                    }
                    pst.save(&st_path);
                }
                if hw != term {
                    match ko_adsp_write(term) {
                        Ok(rb) => {
                            pst.hw_dirty = true;
                            pst.hw_written_mv = term;
                            pst.save(&st_path);
                            append_unlock_log(&format!(
                                "Mode B 写入 ADSP QBG deep_term_volt: {} -> {} mV (readback={:?})",
                                hw, term, rb
                            ));
                        }
                        Err(e) => {
                            append_unlock_log(&format!("Mode B 写入 ADSP QBG 失败: {}", e));
                            pst.degraded_reason = format!("adsp_write_err({})", e);
                        }
                    }
                } else {
                    pst.hw_dirty = true;
                    pst.hw_written_mv = term;
                    pst.save(&st_path);
                }
            } else {
                need_async_sync = true;
                append_unlock_log("Mode B: uv_dev 暂未就绪，已启用 4 路覆写并登记非阻塞后台同步");
            }

            let _ = fs::write(kdir.join("uv_apply"), "1\n");
            let ov_ready = read_i32_p(&kdir.join("uv_apply")) == Some(1);
            if !ov_ready {
                need_async_sync = true;
            }
            if need_async_sync && !dry_run() {
                st().unlock.pending_b_retries = 12;
                st().unlock.pending_b_term = term;
            } else {
                st().unlock.pending_b_retries = 0;
                st().unlock.pending_b_term = 0;
                if !ov_ready {
                    pst.degraded_reason = "uv_apply_incomplete".into();
                    append_unlock_log("Mode B 告警：uv_apply 未达到预期 4 路投票器覆写数");
                }
            }
            pst.active_mode = "b".into();
            pst.last_result = format!(
                "Mode B 已生效（uvctl.ko）：关机 {} mV / ADSP 终止 {} mV（基准 {} mV）",
                target_mv, term, base
            );
            pst.last_error.clear();
            append_unlock_log(&pst.last_result);
        }
    }

    let prev_real_soc = real_soc_active();
    let mut warns: Vec<String> = Vec::new();
    if st().c.unlock_real_soc != 0 {
        if let Err(e) = bind_real_soc() {
            append_unlock_log(&format!("real_soc 绑定告警: {}", e));
            warns.push(format!("真实电量绑定失败({})", e));
        }
    } else {
        let _ = unbind_real_soc();
    }
    if real_soc_active() != prev_real_soc {
        crate::cvchg::on_soc_source_changed();
    }

    if st().c.unlock_no_super_ps != 0 {
        if let Err(e) = apply_super_ps_policy(&mut pst) {
            append_unlock_log(&format!("禁止 1% 超级省电告警: {}", e));
            warns.push(format!("禁止 1% 超级省电未生效({})", e));
        }
    } else if pst.policy_applied {
        restore_super_ps_policy(&mut pst);
    }

    if !warns.is_empty() {
        pst.last_error = warns.join("；");
    }
    pst.last_ts = now_s();
    pst.save(&st_path);
    sync_runtime_cache(&pst);
    Ok(pst.active_mode)
}

fn restore_inner(
    dev: &UnlockDevice,
    pst: &mut UnlockPersist,
    force_low_volt: bool,
    from_explicit: bool,
) -> Result<String, String> {
    if pst.hw_dirty {
        try_restore_hardware_term_volt(dev, pst, force_low_volt)?;
    } else if pst.active_mode == "a2" && !force_low_volt {
        let snap = read_votable_status(VOT_GAUGE_TERM);
        let orig_term = snap
            .deep_count_val
            .or_else(|| eval_live_ddrc(dev.dt_spec.as_ref()).map(|e| e.vbat1_mv))
            .unwrap_or(0);
        if orig_term > dev.fresh_vbat1_mv {
            check_voltage_safe_for_raise(orig_term, false)?;
        }
    }
    let prev_real_soc = real_soc_active();
    st().unlock.pending_b_retries = 0;
    st().unlock.pending_b_term = 0;
    st().unlock.pending_ps_retries = 0;
    unload_uvctl_ko();
    let errs = clear_all_voltage_votables();
    let _ = unbind_real_soc();
    if prev_real_soc && !real_soc_active() {
        crate::cvchg::on_soc_source_changed();
    }
    if pst.policy_applied {
        restore_super_ps_policy(pst);
    }
    let st_path = unlock_state_file();
    let was_active = matches!(pst.active_mode.as_str(), "a1" | "a2" | "b");
    pst.active_mode = "factory".into();
    pst.degraded_reason.clear();
    if errs.is_empty() {
        pst.last_error.clear();
        if from_explicit || was_active {
            pst.last_result = "已安全恢复原厂解容参数并卸载 uvctl.ko".into();
            append_unlock_log(&pst.last_result);
        }
    } else {
        pst.last_error = errs.join("; ");
        append_unlock_log(&format!("恢复原厂存在告警: {}", pst.last_error));
    }
    pst.last_ts = now_s();
    pst.save(&st_path);
    sync_runtime_cache(pst);
    Ok("factory".into())
}

pub fn restore_only(force_low_volt: bool) -> Result<String, String> {
    let dev = resolve_device();
    let mut pst = UnlockPersist::load(&unlock_state_file());
    import_rescue_pending(&mut pst);
    let prev_real_soc = real_soc_active();
    let res = restore_inner(&dev, &mut pst, force_low_volt, true)?;
    let _ = cfg_set("unlock_enable", "0");
    let _ = cfg_set("unlock_real_soc", "0");
    if prev_real_soc && !real_soc_active() {
        crate::cvchg::on_soc_source_changed();
    }
    Ok(res)
}

pub fn restore_for_shutdown() {
    let dev = resolve_device();
    let mut pst = UnlockPersist::load(&unlock_state_file());
    if matches!(pst.active_mode.as_str(), "a1" | "a2" | "b")
        || pst.hw_dirty
        || pst.policy_applied
        || uvctl_ko_loaded()
        || read_real_soc_bind_layers() > 0
    {
        if let Err(e) = restore_inner(&dev, &mut pst, false, false) {
            append_unlock_log(&format!("退出期低电暂缓硬件回写（保留 hw_orig={}mV 供后续恢复）: {}", pst.hw_orig_mv, e));
            let _ = fs::write(uvctl_ko_param_dir().join("resume"), "0\n");
            let _ = clear_all_voltage_votables();
            let _ = unbind_real_soc();
            if pst.policy_applied {
                restore_super_ps_policy(&mut pst);
            }
            pst.save(&unlock_state_file());
        }
    }
}

pub fn uninstall_cleanup() -> String {
    let dev = resolve_device();
    let mut pst = UnlockPersist::load(&unlock_state_file());
    import_rescue_pending(&mut pst);
    let mut tag = "unlock_clean".to_string();
    if pst.hw_dirty {
        match try_restore_hardware_term_volt(&dev, &mut pst, false) {
            Ok(_) => tag = "unlock_hw_restored".into(),
            Err(e) => {
                if !dry_run() {
                    if let Some(orig) = resolve_factory_orig_mv(&dev, &pst) {
                        let _ = write_atomic(RESCUE_PENDING_PATH, format!("{}\n", orig).as_bytes(), true);
                    }
                }
                tag = format!("unlock_hw_deferred({})", e);
            }
        }
    }
    unload_uvctl_ko();
    let _ = clear_all_voltage_votables();
    let _ = unbind_real_soc();
    if pst.policy_applied {
        restore_super_ps_policy(&mut pst);
    }
    pst.active_mode = "factory".into();
    pst.save(&unlock_state_file());
    tag
}

pub fn sync_on_boot() {
    let mut pst = UnlockPersist::load(&unlock_state_file());
    import_rescue_pending(&mut pst);
    st().unlock.real_soc_bound = read_real_soc_bind_layers() > 0;
    sync_runtime_cache(&pst);
    if st().c.enable != 0 && st().c.unlock_enable != 0 {
        if let Err(e) = apply_current() {
            append_unlock_log(&format!("开机同步未应用: {}", e));
        }
    } else if pst.hw_dirty || pst.policy_applied || uvctl_ko_loaded() || read_real_soc_bind_layers() > 0 {
        let dev = resolve_device();
        let _ = restore_inner(&dev, &mut pst, false, false);
    }
}

pub fn on_config_changed() {
    if st().c.enable == 0 || st().c.unlock_enable == 0 {
        let dev = resolve_device();
        let mut pst = UnlockPersist::load(&unlock_state_file());
        if matches!(pst.active_mode.as_str(), "a1" | "a2" | "b")
            || pst.hw_dirty
            || pst.policy_applied
            || uvctl_ko_loaded()
            || read_real_soc_bind_layers() > 0
        {
            let _ = restore_inner(&dev, &mut pst, false, false);
        }
    } else if let Err(e) = apply_current() {
        append_unlock_log(&format!("配置变更应用失败: {}", e));
    }
}

/// 非阻塞后台同步（由 main.rs::housekeeping 每 1s 调用一次，绝不阻塞 200ms 控充主循环）
pub fn tick() {
    if !st().daemon || dry_run() {
        return;
    }
    if st().c.enable == 0 || st().c.unlock_enable == 0 {
        st().unlock.pending_b_retries = 0;
        st().unlock.pending_b_term = 0;
        st().unlock.pending_ps_retries = 0;
        return;
    }

    if st().unlock.pending_b_retries > 0 {
        st().unlock.pending_b_retries -= 1;
        let term = st().unlock.pending_b_term;
        if !uvctl_ko_loaded() || term < UV_TERM_MV_FLOOR {
            st().unlock.pending_b_retries = 0;
        } else {
            let kdir = uvctl_ko_param_dir();
            let _ = fs::write(kdir.join("uv_apply"), "1\n");
            let ov_ready = read_i32_p(&kdir.join("uv_apply")) == Some(1);
            let mut hw_done = false;
            let st_path = unlock_state_file();
            let mut pst = UnlockPersist::load(&st_path);
            if pst.hw_dirty && pst.hw_written_mv == term {
                hw_done = true;
            } else {
                let mut cur_hw = ko_adsp_read();
                if cur_hw.is_none() {
                    trigger_ddrc_dev_capture();
                    cur_hw = ko_adsp_read();
                }
                if let Some(hw) = cur_hw {
                    let dev = resolve_device();
                    if pst.hw_orig_mv < UV_TERM_MV_FLOOR {
                        if hw >= dev.fresh_vbat1_mv {
                            pst.hw_orig_mv = hw;
                        } else if let Some(dt_orig) = resolve_factory_orig_mv(&dev, &pst) {
                            pst.hw_orig_mv = dt_orig;
                        }
                    }
                    if hw != term {
                        if let Ok(rb) = ko_adsp_write(term) {
                            pst.hw_dirty = true;
                            pst.hw_written_mv = term;
                            pst.degraded_reason.clear();
                            pst.save(&st_path);
                            sync_runtime_cache(&pst);
                            append_unlock_log(&format!(
                                "Mode B 异步同步写入 ADSP QBG: {} -> {} mV (readback={:?})",
                                hw, term, rb
                            ));
                            hw_done = true;
                        }
                    } else {
                        pst.hw_dirty = true;
                        pst.hw_written_mv = term;
                        pst.save(&st_path);
                        sync_runtime_cache(&pst);
                        hw_done = true;
                    }
                }
            }
            if hw_done && ov_ready {
                st().unlock.pending_b_retries = 0;
                st().unlock.pending_b_term = 0;
            } else if st().unlock.pending_b_retries == 0 && !ov_ready {
                pst.degraded_reason = "uv_apply_incomplete".into();
                pst.save(&st_path);
                sync_runtime_cache(&pst);
                append_unlock_log("Mode B 异步同步结束：uv_apply 未达到预期 4 路投票器覆写数");
            }
        }
    }

    if st().unlock.pending_ps_retries > 0 && st().c.unlock_no_super_ps != 0 {
        st().unlock.pending_ps_retries -= 1;
        let st_path = unlock_state_file();
        let mut pst = UnlockPersist::load(&st_path);
        if !pst.policy_applied && apply_super_ps_policy(&mut pst).is_ok() {
            pst.last_error.clear();
            pst.save(&st_path);
            sync_runtime_cache(&pst);
            append_unlock_log("异步重试成功：已应用禁止 1% 超级省电策略");
        }
    }
}

// ------------------------------------------------ JSON 序列化 & WebUI 后端 ----
fn json_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn opt_i32_json(v: Option<i32>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".into())
}

fn opt_i64_json(v: Option<i64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".into())
}

fn json_err(code: &str, msg: &str) -> String {
    format!("{{\"ok\":false,\"code\":{},\"error\":{}}}\n", json_esc(code), json_esc(msg))
}

fn count_lines_fast(path: &Path) -> usize {
    let Ok(f) = File::open(path) else { return 0 };
    let mut reader = BufReader::new(f);
    let mut buf = Vec::with_capacity(256);
    let mut lines = 0usize;
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        lines += 1;
        buf.clear();
    }
    lines
}

pub fn build_status_json() -> String {
    let dev = resolve_device();
    let pst = UnlockPersist::load(&unlock_state_file());
    let c = &st().c;

    let vbat_uv = read_i32_p(&oplus_batt_dir().join("vbat_uv"));
    let vbat_now = read_battery_voltage_mv();
    let temp_01c = read_i32_p(&ps_batt_dir().join("temp"));
    let real_soc_layers = read_real_soc_bind_layers();
    if !dry_run() {
        st().unlock.real_soc_bound = real_soc_layers > 0;
    }
    let chip_soc = read_i32_p(&oplus_batt_dir().join("chip_soc"));
    // 已绑定 chip_soc -> capacity 时，优先从 battery_log_content 取原厂平滑 ui_soc 作为对照显示
    let ui_soc = if real_soc_layers > 0 {
        crate::cvchg::sample_for_log()
            .map(|s| s.ui_soc as i32)
            .filter(|v| (0..=100).contains(v))
            .or_else(|| read_i32_p(&ps_batt_dir().join("capacity")))
    } else {
        read_i32_p(&ps_batt_dir().join("capacity"))
    };
    let rm_mah = read_i32_p(&oplus_batt_dir().join("battery_rm"));
    let (fcc_mah, fcc_src) = read_real_fcc();
    let cc = read_i64_p(&oplus_batt_dir().join("battery_cc"));
    let ddrc = read_i64_p(&oplus_common_dir().join("deep_dischg_counts"));
    let cali = read_i64_p(&oplus_common_dir().join("deep_dischg_count_cali")).unwrap_or(0);
    let btype = read_trimmed_p(&oplus_batt_dir().join("battery_type")).unwrap_or_default();
    let ddrc_eval = eval_live_ddrc(dev.dt_spec.as_ref());
    let ko_loaded = uvctl_ko_loaded();
    let hw_term_live = if ko_loaded { ko_adsp_read() } else { None };
    let target_clamped = c.unlock_target_mv.clamp(dev.slider_min_mv, dev.slider_max_mv);
    let derived_term = derive_term_mv(target_clamped, dev.derive_base_mv);

    let presets_json = dev
        .quick_presets()
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",");

    let mut eff_sd_mv: Option<i32> = None;
    let mut eff_sd_client = String::new();
    let mut super_endurance_mv: Option<i32> = None;
    let mut vots_json = String::from("[");
    for (idx, name) in ALL_VOLTAGE_VOTABLES.iter().enumerate() {
        let s = read_votable_status(name);
        if *name == VOT_GAUGE_SHUTDOWN {
            eff_sd_mv = if s.force_active && s.force_val > 0 { Some(s.force_val) } else { s.effective_val };
            eff_sd_client = if s.force_active { "FORCE_OVERRIDE".into() } else { s.effective_client.clone() };
            super_endurance_mv = s.super_endurance_val;
        }
        if idx > 0 {
            vots_json.push(',');
        }
        vots_json.push_str(&format!(
            "{{\"name\":{},\"exists\":{},\"force_active\":{},\"force_val\":{},\"effective_client\":{},\"effective_val\":{},\"deep_count_val\":{},\"spec_val\":{},\"super_endurance_val\":{}}}",
            json_esc(&s.name),
            s.exists,
            s.force_active,
            s.force_val,
            json_esc(&s.effective_client),
            opt_i32_json(s.effective_val),
            opt_i32_json(s.deep_count_val),
            opt_i32_json(s.spec_val),
            opt_i32_json(s.super_endurance_val)
        ));
    }
    vots_json.push(']');

    let active_mode = if !pst.active_mode.is_empty() {
        pst.active_mode.clone()
    } else if c.unlock_enable != 0 && dev.supported {
        UnlockMode::from_str_loose(&c.unlock_mode).as_str().to_string()
    } else if !dev.supported {
        "blocked".into()
    } else {
        "factory".into()
    };

    let log_lines = count_lines_fast(&unlock_log_file());
    let temp_bands = dev.dt_spec.as_ref().map(|s| s.temp_range.len() + 1).unwrap_or(0);
    let is_top_level = dev.dt_spec.as_ref().map(|s| s.is_top_level).unwrap_or(false);

    format!(
        "{{\
        \"ok\":true,\
        \"version\":{},\
        \"device\":{{\
            \"model\":{},\"device_code\":{},\"display_name\":{},\"system_version\":{},\"osrelease\":{},\
            \"is_op15\":{},\"supported\":{},\"blocked_reason\":{},\"conflict_module\":{},\
            \"allow_mode_b\":{},\"derive_base_mv\":{},\"ko_exists\":{},\
            \"uv_thr_mv\":{},\"fresh_vbat0_mv\":{},\"fresh_vbat1_mv\":{},\
            \"slider_min_mv\":{},\"slider_max_mv\":{},\"default_target_mv\":{},\
            \"dt_temp_bands\":{},\"dt_top_level\":{},\"quick_presets\":[{}]\
        }},\
        \"config\":{{\
            \"enabled\":{},\"mode\":{},\"target_mv\":{},\"derived_term_mv\":{},\"no_super_ps\":{},\"real_soc\":{}\
        }},\
        \"state\":{{\
            \"active_mode\":{},\"degraded_reason\":{},\"ko_loaded\":{},\"hw_dirty\":{},\"hw_orig_mv\":{},\"hw_written_mv\":{},\"hw_term_live_mv\":{},\
            \"last_result\":{},\"last_error\":{},\"last_ts\":{},\
            \"policy_applied\":{},\"real_soc_bound\":{},\"real_soc_layers\":{},\"log_lines\":{}\
        }},\
        \"battery\":{{\
            \"vbat_uv_mv\":{},\"effective_shutdown_mv\":{},\"effective_shutdown_client\":{},\"super_endurance_mv\":{},\
            \"vbat_now_mv\":{},\"temp_01c\":{},\"ui_soc\":{},\"chip_soc\":{},\
            \"rm_mah\":{},\"fcc_mah\":{},\"fcc_src\":{},\"cc\":{},\"ddrc_counts\":{},\"ddrc_cali\":{},\
            \"battery_type\":{},\"orig_vbat0_mv\":{},\"orig_vbat1_mv\":{}\
        }},\
        \"votables\":{}\
        }}\n",
        json_esc(APP_VER),
        json_esc(&dev.model),
        json_esc(&dev.device_code),
        json_esc(&dev.display_name),
        json_esc(&dev.system_version),
        json_esc(&dev.osrelease),
        dev.is_op15,
        dev.supported,
        json_esc(&dev.blocked_reason),
        json_esc(&dev.conflict_module),
        dev.allow_mode_b,
        dev.derive_base_mv,
        dev.ko_exists,
        dev.uv_thr_mv,
        dev.fresh_vbat0_mv,
        dev.fresh_vbat1_mv,
        dev.slider_min_mv,
        dev.slider_max_mv,
        dev.default_target_mv,
        temp_bands,
        is_top_level,
        presets_json,
        c.unlock_enable != 0,
        json_esc(UnlockMode::from_str_loose(&c.unlock_mode).as_str()),
        target_clamped,
        derived_term,
        c.unlock_no_super_ps != 0,
        c.unlock_real_soc != 0,
        json_esc(&active_mode),
        json_esc(&pst.degraded_reason),
        ko_loaded,
        pst.hw_dirty,
        pst.hw_orig_mv,
        pst.hw_written_mv,
        opt_i32_json(hw_term_live),
        json_esc(&pst.last_result),
        json_esc(&pst.last_error),
        pst.last_ts,
        pst.policy_applied,
        real_soc_layers > 0,
        real_soc_layers,
        log_lines,
        opt_i32_json(vbat_uv),
        opt_i32_json(eff_sd_mv.or(vbat_uv)),
        json_esc(&eff_sd_client),
        opt_i32_json(super_endurance_mv),
        opt_i32_json(vbat_now),
        opt_i32_json(temp_01c),
        opt_i32_json(ui_soc),
        opt_i32_json(chip_soc),
        opt_i32_json(rm_mah),
        opt_i32_json(fcc_mah),
        json_esc(fcc_src),
        opt_i64_json(cc),
        opt_i64_json(ddrc),
        cali,
        json_esc(&btype),
        opt_i32_json(ddrc_eval.as_ref().map(|e| e.vbat0_mv)),
        opt_i32_json(ddrc_eval.as_ref().map(|e| e.vbat1_mv)),
        vots_json
    )
}

pub fn run_recon() -> String {
    let dev = resolve_device();
    let btype = read_trimmed_p(&oplus_batt_dir().join("battery_type")).unwrap_or_else(|| "NA".into());
    let vbat_uv = read_i32_p(&oplus_batt_dir().join("vbat_uv"));
    let vnow = read_battery_voltage_mv();
    let temp = read_i32_p(&ps_batt_dir().join("temp"));
    let cc = read_i64_p(&oplus_batt_dir().join("battery_cc"));
    let ddrc = read_i64_p(&oplus_common_dir().join("deep_dischg_counts"));
    let cali = read_i64_p(&oplus_common_dir().join("deep_dischg_count_cali")).unwrap_or(0);
    let (fcc, fcc_src) = read_real_fcc();

    let mut out = String::new();
    out.push_str(&format!("=== OP15Charge unlock recon ({}, read-only) ===\n", APP_VER));
    out.push_str(&format!(
        "model={} device={} display={} is_op15={} supported={}\n",
        dev.model, dev.device_code, dev.display_name, dev.is_op15, dev.supported
    ));
    out.push_str(&format!("system={}\nosrelease={}\n", dev.system_version, dev.osrelease));
    if !dev.blocked_reason.is_empty() {
        out.push_str(&format!("blocked_reason={}\n", dev.blocked_reason));
    }
    out.push_str(&format!(
        "range={}..{} default={} uv_thr={} fresh_v0={} fresh_v1={} allow_mode_b={} derive_base={} uvctl_ko_exists={} uvctl_ko_loaded={}\n",
        dev.slider_min_mv, dev.slider_max_mv, dev.default_target_mv, dev.uv_thr_mv,
        dev.fresh_vbat0_mv, dev.fresh_vbat1_mv, dev.allow_mode_b, dev.derive_base_mv,
        dev.ko_exists, uvctl_ko_loaded()
    ));
    out.push_str(&format!(
        "battery_type={} vbat_uv={:?} vbat_now={:?} temp_01c={:?} cc={:?} ddrc={:?} cali={} fcc={:?}({})\n",
        btype, vbat_uv, vnow, temp, cc, ddrc, cali, fcc, fcc_src
    ));
    if let Some(ref spec) = dev.dt_spec {
        out.push_str(&format!(
            "dt_ddrc={} top_level={} dual={} temp_bands={} ratio_range={:?} temp_range={:?} v1_span={}..{}\n",
            spec.ddrc_dir.display(),
            spec.is_top_level,
            spec.dual_ddrc,
            spec.temp_range.len() + 1,
            spec.ratio_range,
            spec.temp_range,
            spec.table_min_v1_mv,
            spec.table_max_v1_mv
        ));
        if let (Some(c), Some(n)) = (ddrc, cc) {
            match eval_ddrc_with_spec(spec, c, n, cali, temp) {
                Ok(ev) => out.push_str(&format!(
                    "ddrc_eval: ratio={} region={}({}) temp={}({}) -> orig_v0={} orig_v1={}\n",
                    ev.ratio, ev.region, ev.region_name, ev.temp_idx, ev.temp_name, ev.vbat0_mv, ev.vbat1_mv
                )),
                Err(e) => out.push_str(&format!("ddrc_eval_err={}\n", e)),
            }
        }
    } else {
        out.push_str("dt_ddrc=MISSING\n");
    }
    out.push_str("votables:\n");
    for name in ALL_VOLTAGE_VOTABLES {
        let s = read_votable_status(name);
        out.push_str(&format!(
            "  {}: exists={} force={}/{} eff={}({:?}) deep={:?} spec={:?} super_endurance={:?}\n",
            s.name, s.exists, s.force_active as u8, s.force_val,
            s.effective_client, s.effective_val, s.deep_count_val, s.spec_val, s.super_endurance_val
        ));
    }
    out
}

fn parse_strict_flag(s: &str) -> Result<bool, String> {
    match s.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        other => Err(format!("无效布尔参数: {}", other)),
    }
}

pub fn handle_cmd(args: &[&str]) -> String {
    let sub = args.first().copied().unwrap_or("status");
    match sub {
        "status" => build_status_json(),
        "recon" => format!("{{\"ok\":true,\"text\":{}}}\n", json_esc(&run_recon())),
        "logs" => {
            let limit: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(120).clamp(1, 500);
            let txt = fs::read_to_string(unlock_log_file()).unwrap_or_default();
            let lines: Vec<&str> = txt.lines().collect();
            let start = lines.len().saturating_sub(limit);
            let tail = lines[start..].join("\n");
            format!("{{\"ok\":true,\"text\":{}}}\n", json_esc(&tail))
        }
        "clear-logs" => {
            let _ = fs::remove_file(unlock_log_file());
            let _ = fs::remove_file(format!("{}.1", unlock_log_file().display()));
            "{\"ok\":true}\n".into()
        }
        "restore" => {
            let force = args.get(1).copied() == Some("force") || args.get(1).copied() == Some("--force");
            match restore_only(force) {
                Ok(_) => {
                    if st().daemon {
                        crate::cmd::state_write(true);
                    }
                    build_status_json()
                }
                Err(e) => {
                    let mut pst = UnlockPersist::load(&unlock_state_file());
                    pst.last_error = e.clone();
                    pst.last_ts = now_s();
                    pst.save(&unlock_state_file());
                    sync_runtime_cache(&pst);
                    json_err("restore_blocked", &e)
                }
            }
        }
        "toggle" => {
            let key = args.get(1).copied().unwrap_or("");
            let val = match args.get(2) {
                Some(v) => match parse_strict_flag(v) {
                    Ok(b) => b,
                    Err(e) => return json_err("bad_arg", &e),
                },
                None => return json_err("bad_arg", "缺少开关值（0 或 1）"),
            };
            if key == "enabled" && !val {
                return match restore_only(false) {
                    Ok(_) => build_status_json(),
                    Err(e) => json_err("restore_blocked", &e),
                };
            }
            let cfg_key = match key {
                "enabled" => "unlock_enable",
                "no_super_ps" => "unlock_no_super_ps",
                "real_soc" => "unlock_real_soc",
                _ => return json_err("bad_arg", &format!("未知解容开关项: {}", key)),
            };
            let prev_real_soc_cmd = real_soc_active();
            let prev_en = st().c.unlock_enable;
            let prev_ps = st().c.unlock_no_super_ps;
            let prev_rs = st().c.unlock_real_soc;
            if cfg_key == "unlock_enable" && val && st().c.enable == 0 {
                let _ = cfg_set("enable", "1");
            }
            if let Err(e) = cfg_set(cfg_key, if val { "1" } else { "0" }) {
                return json_err("cfg_write", e);
            }
            cfg_load();
            match apply_current() {
                Ok(_) => {
                    if real_soc_active() != prev_real_soc_cmd {
                        crate::cvchg::on_soc_source_changed();
                    }
                    if st().daemon {
                        crate::cmd::state_write(true);
                    }
                    build_status_json()
                }
                Err(e) => {
                    let _ = cfg_set("unlock_enable", &prev_en.to_string());
                    let _ = cfg_set("unlock_no_super_ps", &prev_ps.to_string());
                    let _ = cfg_set("unlock_real_soc", &prev_rs.to_string());
                    cfg_load();
                    json_err("apply_failed", &e)
                }
            }
        }
        "save" | "apply" => {
            let prev_real_soc_cmd = real_soc_active();
            let dev = resolve_device();
            let mode_arg = match args.get(1).copied() {
                None | Some("") | Some("-") => None,
                Some(m) => match UnlockMode::from_str_strict(m) {
                    Some(parsed) => Some(parsed),
                    None => return json_err("bad_arg", &format!("不支持的运行模式: {}（仅允许 a1 / a2 / b）", m)),
                },
            };
            let mv_arg = match args.get(2).copied() {
                None | Some("") | Some("-") => None,
                Some(v) => match v.parse::<i32>() {
                    Ok(n) => Some(n),
                    Err(_) => return json_err("bad_arg", &format!("无效电压数值: {}", v)),
                },
            };
            let ps_arg = match args.get(3).copied() {
                None | Some("") | Some("-") => None,
                Some(v) => match parse_strict_flag(v) {
                    Ok(b) => Some(b),
                    Err(e) => return json_err("bad_arg", &e),
                },
            };
            let rs_arg = match args.get(4).copied() {
                None | Some("") | Some("-") => None,
                Some(v) => match parse_strict_flag(v) {
                    Ok(b) => Some(b),
                    Err(e) => return json_err("bad_arg", &e),
                },
            };

            let target_mode = mode_arg.unwrap_or_else(|| UnlockMode::from_str_loose(&st().c.unlock_mode));
            if target_mode != UnlockMode::DdrcZero {
                if let Some(mv) = mv_arg {
                    if mv < dev.slider_min_mv || mv > dev.slider_max_mv {
                        return json_err(
                            "bad_arg",
                            &format!("目标电压 {} mV 超出本机安全范围 {}~{} mV", mv, dev.slider_min_mv, dev.slider_max_mv),
                        );
                    }
                }
            }

            let prev = (
                st().c.enable,
                st().c.unlock_enable,
                st().c.unlock_mode.clone(),
                st().c.unlock_target_mv,
                st().c.unlock_no_super_ps,
                st().c.unlock_real_soc,
            );
            if st().c.enable == 0 {
                let _ = cfg_set("enable", "1");
            }
            let _ = cfg_set("unlock_enable", "1");
            let _ = cfg_set("unlock_mode", target_mode.as_str());
            if target_mode != UnlockMode::DdrcZero {
                if let Some(mv) = mv_arg {
                    if let Err(e) = cfg_set("unlock_target_mv", &mv.to_string()) {
                        return json_err("cfg_write", e);
                    }
                }
            }
            if let Some(b) = ps_arg {
                let _ = cfg_set("unlock_no_super_ps", if b { "1" } else { "0" });
            }
            if let Some(b) = rs_arg {
                let _ = cfg_set("unlock_real_soc", if b { "1" } else { "0" });
            }
            cfg_load();

            match apply_current() {
                Ok(_) => {
                    if real_soc_active() != prev_real_soc_cmd {
                        crate::cvchg::on_soc_source_changed();
                    }
                    if st().daemon {
                        crate::cmd::state_write(true);
                    }
                    build_status_json()
                }
                Err(e) => {
                    let _ = cfg_set("enable", &prev.0.to_string());
                    let _ = cfg_set("unlock_enable", &prev.1.to_string());
                    let _ = cfg_set("unlock_mode", &prev.2);
                    let _ = cfg_set("unlock_target_mv", &prev.3.to_string());
                    let _ = cfg_set("unlock_no_super_ps", &prev.4.to_string());
                    let _ = cfg_set("unlock_real_soc", &prev.5.to_string());
                    cfg_load();
                    json_err("apply_failed", &e)
                }
            }
        }
        _ => json_err("unknown_cmd", sub),
    }
}

pub fn status_lines() -> String {
    let c = &st().c;
    let pst = UnlockPersist::load(&unlock_state_file());
    let mode = if !pst.active_mode.is_empty() {
        pst.active_mode.as_str()
    } else if c.unlock_enable != 0 {
        c.unlock_mode.as_str()
    } else {
        "factory"
    };
    let vbat_uv = read_i32_p(&oplus_batt_dir().join("vbat_uv")).unwrap_or(0);
    format!(
        "cfg_unlock_enable={}\ncfg_unlock_mode={}\ncfg_unlock_target_mv={}\ncfg_unlock_no_super_ps={}\ncfg_unlock_real_soc={}\nunlock_active_mode={}\nunlock_ko_loaded={}\nunlock_hw_dirty={}\nunlock_vbat_uv={}\n",
        c.unlock_enable,
        UnlockMode::from_str_loose(&c.unlock_mode).as_str(),
        c.unlock_target_mv,
        c.unlock_no_super_ps,
        c.unlock_real_soc,
        mode,
        uvctl_ko_loaded() as i32,
        pst.hw_dirty as i32,
        vbat_uv
    )
}

pub fn doctor_lines() -> String {
    let dev = resolve_device();
    let pst = UnlockPersist::load(&unlock_state_file());
    let gsd = read_votable_status(VOT_GAUGE_SHUTDOWN);
    format!(
        "unlock enable={} mode={} active={} is_op15={} supported={} allow_b={} ko_exists={} ko_loaded={} hw_dirty={} hw_orig={} hw_wr={} target={}mV range={}..{} fresh={}/{} vbat_uv_eff={:?} se_voter={:?} policy={}\n",
        st().c.unlock_enable,
        st().c.unlock_mode,
        if pst.active_mode.is_empty() { "factory" } else { pst.active_mode.as_str() },
        dev.is_op15 as i32,
        dev.supported as i32,
        dev.allow_mode_b as i32,
        dev.ko_exists as i32,
        uvctl_ko_loaded() as i32,
        pst.hw_dirty as i32,
        pst.hw_orig_mv,
        pst.hw_written_mv,
        st().c.unlock_target_mv,
        dev.slider_min_mv,
        dev.slider_max_mv,
        dev.fresh_vbat0_mv,
        dev.fresh_vbat1_mv,
        gsd.effective_val,
        gsd.super_endurance_val,
        pst.policy_applied as i32
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be_u32s(vals: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn be_i32s(vals: &[i32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn be_rows(rows: &[(u32, u32, u32, u32)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rows.len() * 16);
        for &(a, b, c, d) in rows {
            out.extend_from_slice(&a.to_be_bytes());
            out.extend_from_slice(&b.to_be_bytes());
            out.extend_from_slice(&c.to_be_bytes());
            out.extend_from_slice(&d.to_be_bytes());
        }
        out
    }

    #[test]
    fn op15_six_band_top_level_ddrc_matches_real_plk110_telemetry() {
        let ns = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("op15c_dt_{}_{}", std::process::id(), ns));
        let ddrc = root.join("ddrc_strategy");
        fs::create_dir_all(ddrc.join("strategy_ratio_range_min")).unwrap();
        fs::create_dir_all(ddrc.join("strategy_ratio_range_high")).unwrap();
        fs::write(root.join("deep_spec,uv_thr"), be_u32s(&[2750])).unwrap();
        fs::write(ddrc.join("oplus,ratio_range"), be_u32s(&[20, 30, 50, 70, 90])).unwrap();
        fs::write(ddrc.join("oplus,temp_range"), be_i32s(&[-100, 0, 100, 200, 350])).unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_min/strategy_temp_4"),
            be_rows(&[
                (0, 2750, 2900, 0),
                (400, 2900, 2910, 1),
                (900, 3000, 3010, 2),
                (1400, 3050, 3050, 3),
                (1900, 3100, 3100, 4),
                (2400, 3150, 3150, 5),
            ]),
        )
        .unwrap();
        fs::write(
            ddrc.join("strategy_ratio_range_high/strategy_temp_4"),
            be_rows(&[
                (0, 2750, 2900, 0),
                (50, 2900, 2910, 1),
                (150, 3000, 3010, 2),
                (250, 3100, 3100, 3),
                (350, 3150, 3150, 4),
                (450, 3200, 3200, 5),
            ]),
        )
        .unwrap();

        let spec = probe_dt_spec(&root, Some("silicon_1")).unwrap();
        assert!(spec.is_top_level);
        assert_eq!(spec.uv_thr_mv, Some(2750));
        assert_eq!((spec.fresh_vbat0_mv, spec.fresh_vbat1_mv), (2750, 2900));
        assert_eq!((spec.table_min_v1_mv, spec.table_max_v1_mv), (2900, 3200));

        // 复现真机 PLK110 (cc=306, ddrc=52, temp=29.4℃) -> ratio=1 -> min / temp_4 -> 2750/2900
        let live = eval_ddrc_with_spec(&spec, 52, 306, 0, Some(294)).unwrap();
        assert_eq!(live.region_name, "strategy_ratio_range_min");
        assert_eq!(live.temp_name, "strategy_temp_4");
        assert_eq!((live.vbat0_mv, live.vbat1_mv), (2750, 2900));

        // 高老化高深放场景 (cc=460, ddrc=4600, temp=28.0℃) -> ratio=100 (high) -> 3200/3200
        let aged = eval_ddrc_with_spec(&spec, 4600, 460, 0, Some(280)).unwrap();
        assert_eq!(aged.region_name, "strategy_ratio_range_high");
        assert_eq!((aged.vbat0_mv, aged.vbat1_mv), (3200, 3200));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ddrc_table_poison_guards_and_sku_matcher() {
        assert!(parse_ddrc_table(&[]).is_err());
        assert!(parse_ddrc_table(&[0u8; 12]).is_err());
        assert!(parse_ddrc_table(&be_rows(&[(10, 2750, 2900, 0)])).is_err());
        assert!(parse_ddrc_table(&be_rows(&[(0, 1800, 2900, 0)])).is_err());
        assert!(parse_ddrc_table(&be_rows(&[(0, 2750, 2900, 0), (100, 2900, 2910, 1), (50, 3000, 3010, 2)])).is_err());

        assert!(is_op15_sku("PLK110", "").is_some());
        assert!(is_op15_sku("CPH2745", "").is_some());
        assert!(is_op15_sku("CPH2747", "").is_some());
        assert!(is_op15_sku("UNKNOWN", "OP60FFL1").is_some());
        assert!(is_op15_sku("PJZ110", "OP5CF9L1").is_none()); // 一加 13 明确识别为非一加 15
    }

    #[test]
    fn op15_mode_b_derive_term_respects_2400mv_floor() {
        // 一加 15 基准 2900mV：2750 -> 2600, 2800 -> 2700, 2850 -> 2800, 2900 -> 2900
        assert_eq!(derive_term_mv(2750, 2900), 2600);
        assert_eq!(derive_term_mv(2800, 2900), 2700);
        assert_eq!(derive_term_mv(2850, 2900), 2800);
        assert_eq!(derive_term_mv(2900, 2900), 2900);
        assert_eq!(derive_term_mv(3050, 2900), 3050);
        assert_eq!(derive_term_mv(2500, 2900), 2400); // 硬下限 2400mV
        assert_eq!(derive_term_mv(2750, 0), 2750);
    }
}
