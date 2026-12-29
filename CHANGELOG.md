# 变更说明

## v1.2.1 · 2026-12-29

- **修复开启「真实电量显示（`chip_soc`）」后插线电量与控充策略口径不一致的问题**：
  - `rust/unlock.rs` 维护零热路径开销的 `real_soc_active()` 标志并实时联动 `cvchg.rs`、`charge.rs`、`chglog.rs` 与 `cmd.rs`；
  - 开启真实电量显示后，插线与未插线的电量读数、120Hz 充电曲线 CSV（`soc` / `START_SOC` / `END_SOC` / 等效容量）以及 `cvchg` 充电加速门禁（120W 峰值维持、恒压切换、重协商与兼容限流）统一切换至真实 `chip_soc`（优先 `chip_soc` → `batt_soc` → `ui_soc`），同时保留满充安全兜底（`chip_soc >= 95%` + `ui_soc == 100%` + 逼近恒压 + 低电流安全交还）；
  - WebUI 充电大卡在启用真实电量时同步展示 `（真实 chip_soc）` 标识，解容页继续以原厂平滑 `ui_soc` 对照展示真实 `chip_soc`。

## v1.2.0 · 2026-12-29

新增独立 6 门禁内核模块 `uvctl.ko`，并在严格安全边界下为一加 15 开放 **Mode B（深度解耦校准）**：

- **独立可逆内核模块 `kmod/uvctl.c` → `module/bin/uvctl.ko`（43 KiB）**：
  - 仅依赖 7 个最小 GKI 6.12 符号，通过全量 **6 道离线门禁**（`vermagic`、`this_module 0x640`、双 `MODVERSIONS` CRC、22 处严格 `kCFI` 哈希、ARM64 `PAC/BTI`、`Dynamic SCS`），与 `cvchg.ko` 零符号/零 kprobe/零投票器冲突；
  - 安全强化：默认旁路加载（`uv_bypass=1`，加载瞬间零写入）、一加 15 专属基线（`2750/2900mV`，派生下限收紧至 `2400mV`）、零硬编码指令扫描已在实机 ColorOS 17 `oplus_chg_v2.ko` 4/4 反汇编验证命中。
- **一加 15 安全受控 Mode B 完整闭环（`rust/unlock.rs`）**：
  - 仅精确匹配一加 15 且检测到高通 ADSP QBG（`/sys/firmware/devicetree/base/soc/pmic-glink/battery-charger/oplus,adsp_gauge`，仅写 PMIC SDAM，不写外置 I2C Flash）时开放；
  - 带 `.uvctl_insmod_pending` 防开机循环守卫（异常自动优雅降级 Mode A1）、自动备份原厂 `hw_orig_mv`、切回 Mode A1/A2 或恢复原厂/卸载时先校验电压安全（`>= orig + 50mV`）→ 回写原厂值并回读校验 → 当场 `rmmod uvctl` 零留存。
- **独立「电池解容」WebUI 升级支持 Mode B**：
  - 新增 3 档模式切换（A1 / A2 / B）、`uvctl.ko` 独立状态徽标、实时派生 ADSP 终止电压 `T = 2×V_s − base` 与原厂备份/实时读回显示，以及 Mode B 启用二次确认弹层。

## v1.1.0 · 2026-12-29

移植 [aapplle/op13-battery-unlock](https://github.com/aapplle/op13-battery-unlock)（`uvctl v13.0.0`）为一加 15 专属版本并完整集成至 `OP15Charge`：

- **一加 15 专属纯用户态电池解容后端（`rust/unlock.rs`）**：
  - 清理全部一加 13 / 非一加 15 硬编码与高风险 Mode B 写芯片链路；专为一加 15（`PLK110`/`CPH2745`/`CPH2747`/`OP60FFL1`）顶层 6 温区 `ddrc_strategy`（`2750/2900mV` 基准）打造免 `.ko`、零写芯片的 **Mode A1（自定义关机截止电压 `2750–3050mV`）** 与 **Mode A2（4 路电压投票器锁定 0 循环出厂档，去除 DDRC 渐进锁容）**；
  - 新增一加 15 专属 `SUPER_ENDURANCE_MODE_VOTER`（`2900mV`）解析识别，直观呈现 0 循环阶段关机门槛被抬高 +150mV 的根因；
  - 接入持久化 `.restore.journal`（`0444` 权限恢复与崩毁回放）、外部 `uvctl`/`uv2800` 冲突 fail-closed 拦截、非一加 15 设备防御性回退/拦截、低电压恢复安全护栏（`< orig_vbat1 + 50mV` 默认拦截）、可选「禁止 1% 超级省电（`oplusdevicepolicy` XML 原子备份还原）」与「真实电量显示（`chip_soc` 多层安全解绑）」。
- **新增 WebUI 独立「电池解容」页面（`module/webroot/unlock.js`）**：
  - 升级底部悬浮液态胶囊为 4 栏（实时曲线 / 控充策略 / **电池解容** / 诊断设置），支持 `#unlock` 直达独立页面，新增 `/unlock/{status,save,toggle,restore,recon,logs,clear-logs}` 鉴权 JSON 接口；
  - 独立呈现解容状态、4 格电芯与 DDRC 遥测、Mode A1/A2 策略与电压滑块/快捷预设、4 路电压投票器实时明细、只读硬件侦察（`recon`）、解容专属日志与低电压二次确认弹层，零 `innerHTML`，不影响原有控充与曲线页面。

## v1.0.1 · 2026-12-28

修复一加 15（ColorOS 17 / KernelSU）实机反馈的两项守护进程生命周期问题：

- **修复刷入后重启未自动运行**：
  - `customize.sh` 安装/升级时停止旧进程后自动清理 `$DATA/stop` 停止标记，不再阻断重启后的开机自启；
  - `service.sh stop` 在 `$DATA/stop` 中记录内核 `boot_id`，开机 `boot` 入口自动清理跨重启残留的旧停止标记（同时严格尊重管理器禁用 `disable` / 卸载 `remove` 状态）。
- **修复清除 KSU 管理器后台后守护进程被杀**：
  - 新增内建 `op15chg _detach` 脱离器与 `escape_app_cgroup()`：通过双 `fork` 过继 `init`、`setsid()`、关闭全部 `>=3` 冗余文件描述符、忽略 `SIGHUP`、清除 `PR_SET_PDEATHSIG`、设置 `oom_score_adj=-1000`，并将监督进程与守护进程同时从 KSU 管理器 App cgroup（`/sys/fs/cgroup/apps/uid_*/pid_*`）及 ColorOS `/dev/freezer`、`/dev/cpuset`、`/dev/cpuctl`、`/dev/blkio` 全部迁回根 `cgroup.procs`（与 `init`/`ksud` 同级 `0::/`），彻底免疫 `cgroup.kill` 后台查杀与 Hans 墓碑冻结；
  - `service.sh` 监督进程与 `op15chg-daemon` 均改为忽略 `SIGHUP`，`op15chg doctor` 新增当前 `cgroup` 诊断输出。

## v1.0.0 · 2026-12-28

从 FeatherTune 完整剥离打造的 **一加 15 独立充电模块（OP15Charge）** 首个正式版本：

- **独立零调度纯充电守护进程（`op15chg`）**：零外部 Rust crate、静态 PIE AArch64 ELF，独立数据目录 `/data/adb/op15_charge` 与独立回环端口 `127.0.0.1:7892`（`X-OP15Chg-Token` 强鉴权），两线程解耦架构（`NETLINK_KOBJECT_UEVENT` 毫秒级插拔监听 + 200ms 过压保护零阻塞）。
- **完整多协议控充与 120W 安全峰值优化**：设备树自动电芯标定（一加 15 `4600/4530mV` / `10900mA`）、UFCS 120W 极速爬坡 + 可选 13 门禁熄屏峰值续接、PPS 恒压、速度型 PI 温控外环 + 温压耦合衰减、双芯压差保护、真实端口输入功率遥测、`≥50℃` 强退交还原厂与按需可逆 `cvchg.ko`（含 `/dev/cvchg_ctl` 看门狗与 6 道离线门禁）。
- **全协议 120Hz 充电曲线记录与兼容限流**：9 列 CSV 自动记录、梯形积分 Ah/Wh/等效容量分析与兼容模式只降不升限流。
- **ColorOS 17 专属充电 WebUI**：3 栏清爽界面（实时曲线 / 控充策略 / 诊断设置）、120Hz 双缓冲 Canvas 交互曲线、原生 `<dialog>` 弹层、`<meta name="color-scheme">` 三态外观切换、零 `innerHTML` 与完整 KSU `io()`/`exec()` + HTTP 通道切换。
