<div align="center">

# ⚡ 一加 15 充电 · OP15Charge

**面向一加 15（Snapdragon SM8850 / ColorOS 17 / 7300mAh 2S 硅碳电芯）的独立多协议 120W 恒压控充、速度型 PI 温控闭环、120Hz 充电曲线记录与纯用户态电池解容模块**

**简体中文** | [English](./README_EN.md)

[![Release](https://img.shields.io/github/v/release/mingzun09/OP15Charge?style=flat-square&color=0066ff&label=Release)](https://github.com/mingzun09/OP15Charge/releases/latest)
[![License: GPL v3](https://img.shields.io/badge/License-GPL--3.0-blue.svg?style=flat-square)](./LICENSE)
[![Device](https://img.shields.io/badge/Device-OnePlus%2015%20(PLK110%20%2F%20SM8850)-eb0028?style=flat-square)](https://github.com/mingzun09/OP15Charge)
[![OS](https://img.shields.io/badge/Android-15--17%20%7C%20ColorOS%2017-00b36b?style=flat-square)](https://github.com/mingzun09/OP15Charge)
[![Kernel](https://img.shields.io/badge/Kernel-GKI%206.12%20aarch64-6366f1?style=flat-square)](./kmod/cvchg.c)
[![Rust](https://img.shields.io/badge/Rust-Zero%20Crates%20%7C%20Static%20PIE-f97316?style=flat-square)](./Cargo.toml)
[![Root](https://img.shields.io/badge/Root-KernelSU%20%7C%20SukiSU%20%7C%20APatch%20%7C%20Magisk-111827?style=flat-square)](./module/module.prop)

</div>

---

> [!IMPORTANT]
> **纯充电独立模块 · 零 CPU 调度侵入 · 零系统分区改动**
> `OP15Charge` 从 [FeatherTune](https://github.com/mingzun09/FeatherTune) 完整剥离充电与控充子系统独立打造，拥有完全隔离的数据目录（`/data/adb/op15_charge`）、独立进程（`op15chg-daemon`）与独立本地端口（`127.0.0.1:7892`），不触碰 CPU 频率、调度器或任何 `/system` / `/vendor` 分区，适配伪回锁设备与所有主流 Root 管理器，可与各类调度模块和平共存。

---

## ✨ 核心特性

- **⚡ 多协议恒压加速（UFCS 120W & PPS）**
  - **设备树自动标定**：启动时自动解析一加 15 设备树 `oplus_spec,vbatt-ov-thr-mv (4600mV)`、`fv-mv (4530mV)` 与 `curr_max_ma (10900mA)`，拒绝生搬硬套一加 13（4560/4575mV）上限，为 7300mAh 2S 硅碳电芯留足安全裕度。
  - **UFCS 120W 极速爬坡**：低电压宽裕量场景以 80% 功率起步并在 3 秒内平滑贴合 10900mA 满载窗口；电芯双芯压差 `≥60mV` 时自动退回保守爬坡，优先保护电芯均衡。
  - **可选 13 道安全门禁熄屏峰值续接**：默认关闭；开启后仅在 120W UFCS、熄屏静默 `≥15s`、电池 `≤41.5℃` 且低于目标温 `≥3℃`、电量 `<60%`、单芯电压 `<4.39V`、双芯均衡且未触发过温控降流时，续接适配器 30s 峰值窗口（每轮限 3 次，过热自动收束）。
  - **原厂协议自动让渡**：`SVOOC (14)`、`PD (6)`、`QC2/QC3` 及 ColorOS 旁路充电（`PLC status=3`）始终零干扰交还原厂，绝不抢控。
- **🌡️ 速度型 PI 温控闭环 + 温压耦合衰减**
  - 外环采用一阶预测 + 速度型 PI 控温（`35.0–49.0℃` 可调），避免剧烈功率震荡。
  - **温压耦合安全包络**：`≥45.0 / 47.0 / 48.5℃` 时自动将恒压点与 `FV_MAX` 动态收紧 `-15 / -30 / -45mV`（降温 `1.0℃` 滞回恢复），从根源避免高温高压同时叠加导致电芯极化与协议降档。
  - **双层硬红线保护**：`≥50.0℃` 立即原子释放全部强控与内核钩子交还原厂（降温至 `≤48.0℃` 才允许恢复）；单芯电压触及硬件过压阈值前瞬间锁存 `CHG_DISABLE=1`（`FAILSAFE`），直至拔线或电压回落 `<4200mV` 才解除。
- **🧩 按需可逆内核辅助模块（`cvchg.ko`）**
  - 仅在开启多协议闭环且勾选内核协同时按需 `insmod`，4 处运行期可逆 `kprobe` 默认全关；退出、停用或拔线后自动清零并卸载。
  - 内置 `/dev/cvchg_ctl` 字符设备**进程崩溃看门狗**：即便守护进程遭遇 `SIGKILL` / OOM，内核关闭文件描述符瞬间自动清零全部钩子，杜绝挂钩残留。
  - 构建期通过 **6 道离线内核 ABI 门禁**（`vermagic`、`this_module 0x640`、双 `MODVERSIONS` CRC、严格 `kCFI` 哈希、ARM64 `PAC/BTI`、`Dynamic SCS`），未加载时自动无缝降级至纯用户态安全上限（PPS `≤4480mV`）。
- **📈 全协议 120Hz 充电曲线记录与分析**
  - 原厂充电与闭环加速均自动记录 9 列高精度 CSV（时间戳 / SOC / 单芯电压 / 实充电流 / 温度 / VBUS / 协议 / 目标电流 / 关键事件）。
  - 权威三态电源模型严格区分**未插电 / 插电快充 / 电脑 USB 慢充净耗**，彻底杜绝拔线高功耗误录或插电脑 USB 不识别的问题；支持梯形积分计算充入 `Ah` / `Wh`、估算等效容量与关键事件标柱。
- **🔋 一加 15 专属全模式电池解容（`v1.2.0` 开放独立 `uvctl.ko` Mode B）**
  - **Mode A1 / A2（默认推荐 · 免 `.ko` · 零写芯片）**：移植自 [aapplle/op13-battery-unlock](https://github.com/aapplle/op13-battery-unlock) 并为一加 15（`PLK110`/`CPH2745`/`CPH2747`）深度定制；内置原生大端二进制 DTBO（顶层 6 温区 `oplus,mms_gauge/ddrc_strategy`、`deep_spec,uv_thr=2750mV`）解析与 16 项防投毒校验，精准压制 `SUPER_ENDURANCE_MODE_VOTER`（2900mV）与 DDRC 渐进锁容。
  - **Mode B（可选 · 独立 6 门禁 `uvctl.ko` · ADSP QBG 深度解耦校准）**：仅在精确识别一加 15 且检测到高通 ADSP QBG（PMIC SDAM，不写外置 I2C Flash）时按需加载独立 `uvctl.ko`（默认旁路加载 `uv_bypass=1`，与 `cvchg.ko` 零冲突），内置 `.uvctl_insmod_pending` 防开机循环守卫（失败自动降级 Mode A1）、原厂 `hw_orig_mv` 自动备份、低电压恢复安全护栏（`< orig + 50mV`），切回 Mode A / 恢复原厂 / 卸载时自动回写原厂并当场 `rmmod uvctl`。
- **🎨 ColorOS 17 专属 4 栏充电与解容 WebUI**
  - 独立 4 栏悬浮液态底栏：**实时曲线**、**控充策略**、**电池解容**（独立页面 + 独立 `unlock.js` 控制器，支持 `#unlock` 直达）、**诊断设置**；全程零 `innerHTML` 与严格 `Host/Origin/Token/CSP` 防护。
- **🛡️ 开机稳定自启 & 免疫清后台查杀（`v1.0.1`）**
  - 内建 `op15chg _detach` 双 `fork` 脱离器与 `escape_app_cgroup()`：拉起监督进程与守护进程时，自动迁出 KSU/APatch 管理器 App 的 `cgroup v2`（`/sys/fs/cgroup/apps/uid_*/pid_*`）以及 ColorOS `/dev/freezer`、`/dev/cpuset`、`/dev/cpuctl`、`/dev/blkio` 控制组至根 `cgroup.procs`，并忽略 `SIGHUP`、清除 `PR_SET_PDEATHSIG`、关闭冗余 FD、设置 `oom_score_adj=-1000`，彻底免疫清理管理器后台触发的 `cgroup.kill` 误杀与 Hans 墓碑冻结。
  - `$DATA/stop` 绑定内核 `boot_id`，安装完成与跨重启开机均自动清理过期停止标记，保证刷入重启即刻在线。

---

## 🏗️ 架构总览

```mermaid
flowchart LR
    subgraph UserSpace["用户态 · op15chg（零外部 crate 静态 PIE）"]
        CLI["ctl.sh / WebUI (127.0.0.1:7892)"] -->|X-OP15Chg-Token| SRV["op15chg-srv 服务线程"]
        SRV -->|SyncSender| LOOP["主控事件循环<br/>poll(wake / inotify / netlink uevent)"]
        LOOP --> CVCHG["cvchg.rs<br/>UFCS/PPS 恒压 · 速度型 PI · 温压耦合"]
        LOOP --> CHG["charge.rs<br/>权威三态电源 · 兼容只降不升限流"]
        LOOP --> LOG["chglog.rs<br/>9 列 CSV 曲线记录 & 梯形积分"]
        LOOP --> JRN["journal.rs<br/>Fail-Closed .restore.journal"]
    end

    subgraph Kernel["内核态 · 一加 15 GKI 6.12"]
        CVCHG -->|0444 权限保护写入| VOT["/proc/oplus-votable/*"]
        CVCHG -->|按需加载 + 看门狗 FD| KMOD["cvchg.ko & /dev/cvchg_ctl"]
        CHG -->|只降不升| PSY["/sys/class/power_supply/*"]
        VOT -.->|异常退出自动回放| JRN
        KMOD -.->|FD 关闭即刻清零钩子| KMOD
    end
```

---

## 🔒 安全边界与可逆保障

| 防护层 | 具体机制 |
| :--- | :--- |
| **默认零侵入** | 刷入后 `cvchg_enable=0`、`charge_ctrl=0` 默认关闭，仅在用户主动开启后接管，且始终记录全协议充电曲线 |
| **电芯硬件上限约束** | 自动读取设备树 `vbatt-ov-thr-mv (4600mV)`，所有手动配置均受设备树安全上限硬钳位，单芯 `FAILSAFE` 锁存先置 `CHG_DISABLE=1` 再释放其余强控 |
| **高温强退红线** | `≥50.0℃` 立刻释放全部 votable 与内核钩子交还原厂，需降温至 `≤48.0℃` 才允许恢复，磁盘持久化 `.cvchg_ht_hold` 防热插拔绕过 |
| **充电期软移交还原** | 充电中点击「安全还原并停用」采用先归还电流/电压、再清零钩子、拔线后再卸载 `.ko` 的有序退让；`FAILSAFE` 状态下保留 `CHG_DISABLE=1` 直至安全 |
| **崩溃与卸载全可逆** | 每次硬件写入先登记 `.restore.journal`（含 `0444` 权限恢复）；`/dev/cvchg_ctl` 看门狗兜底内核钩子；卸载模块自动还原全部节点、卸载 `.ko` 并清理 `/data/adb/op15_charge` |

---

## 📦 安装与使用

### 1. 环境要求
- **推荐设备**：一加 15（`PLK110` / `SM8850` / ColorOS 17 / GKI 6.12）；亦兼容其他支持 `oplus-votable` 或标准 `power_supply` 的 Android 15–17（SDK 35–37）ARM64 设备（非匹配内核自动降级纯用户态，不强行加载 `.ko`）。
- **Root 管理器**：KernelSU / SukiSU / APatch / Magisk。
- **共存提示**：如同时安装有原版 `FeatherTune`，请确保只开启其中一个模块的控充开关，避免双控争夺 `oplus-votable`。

### 2. 安装步骤
1. 前往 [Releases](https://github.com/mingzun09/OP15Charge/releases/latest) 下载 `OP15Charge_vX.Y.Z.zip`（可选核对 `.sha256`）。
2. 在 KernelSU / SukiSU / APatch / Magisk 中刷入模块并重启设备。
3. 重启后守护进程自动运行：
   - **KernelSU / SukiSU / APatch**：直接点击模块的 **WebUI** 按钮进入界面。
   - **Magisk / 浏览器访问**：点击模块「操作」按钮（`action.sh`），自动拉起带一次性令牌的 `http://127.0.0.1:7892/`。

### 3. 常用 CLI 命令（Root Shell）

```sh
CTL=/data/adb/modules/op15_charge/bin/ctl.sh

$CTL status          # 查看实时充电遥测、闭环相位与守护状态
$CTL doctor          # 全量环境诊断（含 cgroup / uevent / votable / cvchg.ko 状态）
$CTL charge          # 查看控充参数与 4 处内核钩子计数
$CTL power           # 导出 /sys/class/power_supply 全节点快照
$CTL chglog list     # 列出已记录的充电曲线 CSV 会话
$CTL chglog read latest  # 读取最新一条充电曲线与梯形积分汇总
$CTL unlock status   # 查看一加 15 电池解容状态 JSON（4 路投票器/DTBO/真实 FCC）
$CTL unlock save a1 2750 1 0  # 启用 Mode A1 2750mV 关机电压（免 .ko）并禁止 1% 超级省电
$CTL unlock save b 2750 1 0   # 启用 Mode B 深度校准（按需加载独立 uvctl.ko，派生 T=2600mV）
$CTL unlock restore  # 仅恢复原厂解容参数（不影响快充温控闭环）
$CTL unlock recon    # 导出只读脱敏硬件侦察报告
$CTL set cvchg_enable 1  # 开启多协议恒压闭环（0 为关闭）
$CTL set cvchg_thermal_target 460  # 设置目标温控为 46.0℃（350–490）
$CTL restore         # 安全软移交还原并停用控充
$CTL restart         # 脱离 cgroup 重启守护进程并恢复启用
```

---

## 🛠️ 从源码构建与验证

项目守护进程采用 **零第三方 Rust crate** 静态链接架构，在 Linux / WSL（已安装 `rustup`、`aarch64-unknown-linux-gnu`、`aarch64-linux-gnu-gcc`、`qemu-aarch64-static`、`python3`、`node`）下执行一条命令即可完成全量校验与打包：

```bash
bash tools/validate_release.sh
```

该脚本自动依次执行：
1. `cargo clippy --all-targets -- -D warnings`（零警告静态审计）
2. `cargo test --locked`（Rust 单元测试：含温压滞回、120W 爬坡、13 门禁峰值、ColorOS 17 五层 cgroup 逃逸）
3. x86_64 Release 构建 + 24 项端到端控充/生命周期回归（`tests/test_cvchg_regressions.py`）+ 5 项 HTTP/UNIX/WebUI 桥接与防 XSS 测试（`tests/test_web_bridge.py`）+ 打包与脚本语法检查
4. 静态 PIE AArch64 交叉编译（`tools/build_arm64.sh` → `module/bin/op15chg`）
5. QEMU AArch64 全量双端回归复验（24 + 5 项）
6. `cvchg.ko` 6 门禁校验（`tools/verify_ko.py`）与可复现打包（`python3 build.py` → `dist/OP15Charge_v*.zip` + `.sha256` + `_source.zip`）

---

## 📂 目录结构

```text
OP15Charge/
├── rust/                # 零外部 crate Rust 守护进程源码（main/cvchg/charge/chglog/journal/net/uevent...）
├── kmod/                # 按需可逆内核模块 cvchg.c 与一加 15 GKI 6.12 符号表
├── module/
│   ├── webroot/         # ColorOS 17 专属充电 WebUI（index.html / style.css / app.js）
│   ├── bin/             # 静态 PIE op15chg、6 门禁 cvchg.ko 与 ctl.sh 入口
│   ├── etc/             # 默认 config.ini 与构建溯源 build-info.json
│   └── *.sh             # customize.sh / service.sh / uninstall.sh / action.sh
├── tests/               # 24 项控充与生命周期回归 + WebUI 桥接 + 打包自检
├── tools/               # ARM64 交叉编译、.ko 6 门禁校验、全量发布验证脚本
├── build.py             # 确定性模块打包器（LF 归一化 / Unix 权限 / 6 处版本同步）
└── update.json          # KernelSU / Magisk / APatch 在线更新清单
```

---

## 🙏 致谢与协议

- 恒压闭环思路与充电曲线分析参考自 [aapplle/op13-cvchg](https://github.com/aapplle/op13-cvchg)，电池解容机制移植自 [aapplle/op13-battery-unlock](https://github.com/aapplle/op13-battery-unlock)，设备树及内核接口核对基于 [OnePlusOSS/android_kernel_oneplus_sm8850](https://github.com/OnePlusOSS/android_kernel_oneplus_sm8850) 与一加 15（ColorOS 17）实机遥测，并独立剥离自 [mingzun09/FeatherTune](https://github.com/mingzun09/FeatherTune)。
- 本项目基于 [GPL-3.0](./LICENSE) 协议开源。充电硬件参数涉及电池安全，请勿随意绕过设备树电压红线或高温保护；使用本模块即代表你理解并自行承担相关风险。
