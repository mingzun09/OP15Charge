# 变更说明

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
