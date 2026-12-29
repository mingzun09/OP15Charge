<div align="center">

# ⚡ OP15Charge

**Standalone Multi-Protocol 120W CV Fast-Charging, Velocity-PI Thermal Closed-Loop, 120Hz Curve Logger & Userspace Battery Unlock for OnePlus 15 (Snapdragon SM8850 / ColorOS 17 / 7300mAh 2S Silicon-Carbon)**

[简体中文](./README.md) | **English**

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
> **Pure Charging Module · Zero CPU Scheduler Intrusion · Zero System Partition Changes**
> `OP15Charge` extracts the complete charging & thermal closed-loop engine from [FeatherTune](https://github.com/mingzun09/FeatherTune) into a clean, isolated standalone Root module with its own data directory (`/data/adb/op15_charge`), daemon (`op15chg-daemon`), and loopback WebUI port (`127.0.0.1:7892`). It never touches CPU frequencies, schedulers, or `/system`/`/vendor` partitions, making it safe for pseudo-relocked devices and fully compatible with standalone scheduler modules.

---

## ✨ Key Features

- **⚡ Multi-Protocol CV Acceleration (UFCS 120W & PPS)**
  - **Automatic Device-Tree Calibration**: Reads OnePlus 15 hardware specs directly from DT (`oplus_spec,vbatt-ov-thr-mv = 4600mV`, `fv-mv = 4530mV`, `curr_max_ma = 10900mA`), protecting the 7300mAh 2S silicon-carbon pack instead of reusing OnePlus 13's 4560/4575mV ceilings.
  - **UFCS 120W Fast Ramp**: Starts at 80% cap under wide voltage margin to hit full `10900mA` within 3 seconds; automatically drops back to conservative ramp whenever dual-cell imbalance reaches `≥60mV`.
  - **Opt-In 13-Gate Screen-Off Peak Hold**: Disabled by default. When enabled, sustains the 120W UFCS peak window only when all 13 strict gates pass (screen off `≥15s`, battery `≤41.5°C` and `≥3°C` below thermal target, SOC `<60%`, cell voltage `<4.39V`, balanced cells, zero prior thermal derating, max 3 boosts per session).
  - **Stock-Respecting Yield**: `SVOOC (14)`, `PD (6)`, `QC2/QC3`, and ColorOS Bypass Charging (`PLC status=3`) always yield cleanly back to OEM firmware.
- **🌡️ Velocity-PI Thermal Closed-Loop & Thermal-Voltage Derating**
  - First-order predictive outer velocity-PI thermal loop (`35.0–49.0°C` configurable target) prevents oscillation and premature OEM protocol downgrades.
  - **Coupled Thermal-Voltage Envelope**: Automatically tightens CV setpoint & `FV_MAX` by `-15 / -30 / -45mV` at `45.0 / 47.0 / 48.5°C` (with `1.0°C` cooling hysteresis) so high voltage and high heat never stack together.
  - **Dual Hard Safety Walls**: Instant atomic handover to OEM at `≥50.0°C` (resumes only at `≤48.0°C`); instant `FAILSAFE` latch (`CHG_DISABLE=1`) prior to cell OV threshold, held until cable unplug or cell voltage `<4200mV`.
- **🧩 On-Demand Reversible Kernel Helper (`cvchg.ko`)**
  - Loaded via `insmod` only when CV closed-loop + kmod synergy are enabled, with all 4 runtime `kprobe` hooks defaulting to OFF; automatically zeroed and unloaded on disable, exit, or unplug.
  - Built-in `/dev/cvchg_ctl` **process watchdog**: if the userspace daemon is killed unexpectedly (`SIGKILL` / OOM), closing the FD inside the kernel immediately zeroes all hooks.
  - Verified against **6 offline GKI 6.12 ABI gates** (`vermagic`, `this_module 0x640`, dual `MODVERSIONS` CRCs, strict `kCFI` preamble hashes, ARM64 `PAC/BTI`, and `Dynamic SCS`). Gracefully degrades to safe pure-userspace mode (`PPS ≤4480mV`) on non-matching kernels.
- **📈 120Hz Full-Protocol Charging Curve Logger**
  - Automatically logs 9-column CSV sessions for both stock and closed-loop charging (timestamp, SOC, cell voltage, current, temp, VBUS, protocol, target current, events).
  - Authoritative 3-state power model accurately separates **Unplugged / Fast Charging / PC USB Net Discharge**, preventing false consumption logs when unplugged; computes trapezoidal `Ah`, `Wh`, estimated pack capacity, and event markers.
- **🔋 OnePlus 15 Full-Mode Battery Unlock (`v1.2.0` adds standalone `uvctl.ko` Mode B)**
  - **Mode A1 / A2 (Default · Zero `.ko` · Zero Chip Write)**: Ported from [aapplle/op13-battery-unlock](https://github.com/aapplle/op13-battery-unlock) for OnePlus 15 (`PLK110`/`CPH2745`/`CPH2747`) with native big-endian DTBO parsing (top-level 6-band `ddrc_strategy`, `uv_thr=2750mV`), countering `SUPER_ENDURANCE_MODE_VOTER` (2900mV) and progressive DDRC lock.
  - **Mode B (Opt-In · Standalone 6-Gate `uvctl.ko` · ADSP QBG Deep Calibration)**: Strictly gated to OnePlus 15 with Qualcomm ADSP QBG (PMIC SDAM only, never external I2C Flash). Loads standalone `uvctl.ko` on demand (`uv_bypass=1` safe init, zero conflict with `cvchg.ko`) with `.uvctl_insmod_pending` crash-loop guard (auto-degrades to Mode A1), automatic `hw_orig_mv` backup, low-voltage exit guard (`< orig + 50mV`), and immediate write-back + `rmmod uvctl` when switching back to Mode A, restoring, or uninstalling.
- **🎨 Dedicated 4-Tab ColorOS 17 WebUI**
  - Clean 4-tab floating dock: **Live Curve**, **Control Strategy**, **Battery Unlock** (dedicated `#tab-unlock` page + standalone `unlock.js` controller, reachable via `#unlock`), and **Diagnostics & Settings**; strictly zero `innerHTML` with `Host`/`Origin`/`X-OP15Chg-Token`/`CSP` hardening.
- **🛡️ Reliable Boot Autostart & Recents-Swipe Immunity (`v1.0.1`)**
  - Built-in `op15chg _detach` double-fork helper and `escape_app_cgroup()` migrate both supervisor and daemon out of the Root manager's Android `cgroup v2` (`/sys/fs/cgroup/apps/uid_*/pid_*`) and ColorOS `/dev/freezer`, `/dev/cpuset`, `/dev/cpuctl`, and `/dev/blkio` slices back to root `cgroup.procs`, while ignoring `SIGHUP`, clearing `PR_SET_PDEATHSIG`, closing leaked FDs, and setting `oom_score_adj=-1000`. Swiping KernelSU / APatch Manager away from Recents will never trigger `cgroup.kill` or Hans freeze against the daemon.
  - `$DATA/stop` tracks kernel `boot_id` and automatically clears stale stop markers after installation or across reboots while strictly honoring manager `disable`/`remove` states.

---

## 🏗️ Architecture

```mermaid
flowchart LR
    subgraph UserSpace["Userspace · op15chg (Zero-Crate Static PIE Rust)"]
        CLI["ctl.sh / WebUI (127.0.0.1:7892)"] -->|X-OP15Chg-Token| SRV["op15chg-srv Thread"]
        SRV -->|SyncSender| LOOP["Main Event Loop<br/>poll(wake / inotify / netlink uevent)"]
        LOOP --> CVCHG["cvchg.rs<br/>UFCS/PPS CV · Velocity-PI · TV Derate"]
        LOOP --> CHG["charge.rs<br/>3-State Power · Legacy Only-Lower Limiter"]
        LOOP --> LOG["chglog.rs<br/>9-Col CSV Logger & Trapezoidal KPIs"]
        LOOP --> JRN["journal.rs<br/>Fail-Closed .restore.journal"]
    end

    subgraph Kernel["Kernel · OnePlus 15 GKI 6.12"]
        CVCHG -->|0444-safe write| VOT["/proc/oplus-votable/*"]
        CVCHG -->|On-demand + Watchdog FD| KMOD["cvchg.ko & /dev/cvchg_ctl"]
        CHG -->|Only-lower cap| PSY["/sys/class/power_supply/*"]
        VOT -.->|Crash replay| JRN
        KMOD -.->|Zero hooks on FD close| KMOD
    end
```

---

## 🔒 Safety Guarantees

| Guardrail | Mechanism |
| :--- | :--- |
| **Zero-Write Default** | `cvchg_enable=0` and `charge_ctrl=0` out of the box; only engages when explicitly enabled while passive curve logging works immediately |
| **DT Hardware Clamping** | Reads `vbatt-ov-thr-mv (4600mV)` directly from DT; `FAILSAFE` atomically asserts `CHG_DISABLE=1` before releasing control votables |
| **50°C Thermal Handover** | Releases all votables & kernel hooks at `≥50.0°C` with `≤48.0°C` resume hysteresis and persistent `.cvchg_ht_hold` |
| **Charging Soft Handover** | Clicking Restore during an active session smoothly hands current/voltage back to OEM first, zeroes hooks, and defers `rmmod cvchg` until unplug |
| **100% Reversible Lifecycle** | Every hardware write is journaled in `.restore.journal` (preserving `0444` permissions); uninstall cleanly restores nodes, unloads `.ko`, and removes `/data/adb/op15_charge` |

---

## 📦 Installation & CLI

1. Download `OP15Charge_vX.Y.Z.zip` from [GitHub Releases](https://github.com/mingzun09/OP15Charge/releases/latest).
2. Flash in **KernelSU / SukiSU / APatch / Magisk** and reboot.
3. Open the module **WebUI** (KernelSU / SukiSU / APatch) or press the **Action** button (`action.sh` → authenticated `http://127.0.0.1:7892/`).

> If you also run `FeatherTune`, disable charging control on one side to avoid two controllers competing over `oplus-votable`.

```sh
CTL=/data/adb/modules/op15_charge/bin/ctl.sh

$CTL status                        # Live power, CV phase & daemon telemetry
$CTL doctor                        # Full environment diagnostics (cgroup / uevent / votable / cvchg.ko)
$CTL charge                        # Charging controller & kernel hook counters
$CTL power                         # /sys/class/power_supply snapshot
$CTL chglog list                   # List recorded CSV charging sessions
$CTL chglog read latest            # Inspect latest session & trapezoidal Ah/Wh KPIs
$CTL unlock status                 # OnePlus 15 battery unlock telemetry JSON (4 votables/DTBO/real FCC)
$CTL unlock save a1 2750 1 0       # Apply Mode A1 2750mV cutoff (zero .ko) + block 1% super power saving
$CTL unlock save b 2750 1 0        # Apply Mode B deep calibration (loads standalone uvctl.ko, T=2600mV)
$CTL unlock restore                # Restore factory unlock settings only (keeps CV charging untouched)
$CTL unlock recon                  # Sanitized read-only hardware reconnaissance report
$CTL set cvchg_enable 1            # Enable multi-protocol CV closed-loop (0 = off)
$CTL set cvchg_thermal_target 460  # Set thermal target to 46.0°C (350–490)
$CTL restore                       # Safe soft handover & disable
$CTL restart                       # Detached cgroup-escaped restart
```

---

## 🛠️ Build & Verification

Built with **zero external Rust crates** as a static PIE AArch64 binary. On Linux / WSL (`rustup`, `aarch64-unknown-linux-gnu`, `aarch64-linux-gnu-gcc`, `qemu-aarch64-static`, `python3`, `node`):

```bash
bash tools/validate_release.sh
```

This runs `cargo clippy --all-targets -- -D warnings`, `cargo test --locked`, x86_64 + QEMU AArch64 dual-arch regression suites (`tests/test_cvchg_regressions.py` 24 cases + `tests/test_web_bridge.py` 5 cases), shell/JS syntax checks, 6-gate `cvchg.ko` verification (`tools/verify_ko.py`), and deterministic packaging (`python3 build.py`).

---

## 🙏 Acknowledgements & License

- CV closed-loop design and curve analytics inspired by [aapplle/op13-cvchg](https://github.com/aapplle/op13-cvchg); battery unlock ported from [aapplle/op13-battery-unlock](https://github.com/aapplle/op13-battery-unlock); OnePlus 15 DT/kernel interfaces audited against [OnePlusOSS/android_kernel_oneplus_sm8850](https://github.com/OnePlusOSS/android_kernel_oneplus_sm8850) and live PLK110 ColorOS 17 telemetry; extracted from [mingzun09/FeatherTune](https://github.com/mingzun09/FeatherTune).
- Licensed under [GPL-3.0](./LICENSE). Fast-charging overrides involve battery hardware safety; never bypass device-tree voltage or thermal protections. Use at your own risk.
