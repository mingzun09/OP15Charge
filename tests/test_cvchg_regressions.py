#!/usr/bin/env python3
"""End-to-end regressions for OP15Charge cvchg (multi-protocol CV + thermal PI closed-loop)."""
import os
import pathlib
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent


def find_bin():
    for cand in [
        os.environ.get("OP15CHG_BIN", ""),
        str(ROOT / "target/debug/op15chg"),
        str(ROOT / "target/release/op15chg"),
    ]:
        if cand and os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
    raise SystemExit("OP15CHG_BIN not built; run cargo build first")


def write_u32_be(path: pathlib.Path, vals):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"".join(struct.pack(">I", v) for v in vals))


def write_text(path: pathlib.Path, text: str, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        os.chmod(path, 0o644)
    path.write_text(text, encoding="utf-8")
    os.chmod(path, mode)


def read_text(path: pathlib.Path) -> str:
    return path.read_text(encoding="utf-8").strip()


class FakeOp15Env:
    """Simulates a real OnePlus 15 (PLK110, 7300mAh silicon_1 2S, ColorOS 17) charging sysfs/procfs."""

    def __init__(self, tmp: pathlib.Path, with_kmod=True):
        self.root = tmp
        self.sys = tmp / "sys"
        self.proc = tmp / "proc"
        self.dev = tmp / "dev"
        self.data = tmp / "data"
        self.mod = tmp / "mod"
        for d in (self.sys, self.proc, self.dev, self.data, self.mod):
            d.mkdir(parents=True, exist_ok=True)

        # Screen backlight node so screen-on/off detection works cleanly
        write_text(self.sys / "class/backlight/panel0-backlight/brightness", "500\n")

        # Real OnePlus 15 DT values (vbatt-ov=4600, fv=4530, ufcs_hw=4580, ufcs_third=4530, pps=4530)
        dt = self.sys / "firmware/devicetree/base/soc"
        write_u32_be(dt / "oplus,comm/oplus,batt_num", [2])
        write_u32_be(dt / "oplus,comm/oplus_spec,vbatt-ov-thr-mv", [4600])
        write_u32_be(dt / "oplus,comm/oplus_spec,fv-mv", [4520, 4530, 4500, 4130])
        write_u32_be(dt / "oplus,ufcs_charge/oplus,ufcs_full_normal_sw_vbat", [4570])
        write_u32_be(dt / "oplus,ufcs_charge/oplus,ufcs_full_normal_hw_vbat", [4580])
        write_u32_be(dt / "oplus,ufcs_charge/oplus,ufcs_full_normal_sw_vbat_third", [4530])
        write_u32_be(dt / "oplus,ufcs_charge/oplus,curr_max_ma", [10900])
        write_u32_be(dt / "oplus,pps_charge/oplus,pps_full_normal_sw_vbat", [4530])
        write_u32_be(dt / "oplus,pps_charge/oplus,curr_max_ma", [5000])

        # Power supply nodes
        ps = self.sys / "class/power_supply"
        write_text(ps / "battery/capacity", "55\n")
        write_text(ps / "battery/temp", "360\n")
        write_text(ps / "battery/status", "Charging\n")
        write_text(ps / "battery/voltage_now", "4200000\n")
        write_text(ps / "battery/current_now", "-4500000\n")
        write_text(ps / "usb/online", "1\n")

        # Oplus votables (force_active intentionally 0444 just like real ColorOS 17!)
        vot = self.proc / "oplus-votable"
        for name in (
            "UFCS_CURR", "PPS_CURR", "COOL_DOWN", "FV_MAX", "GAUGE_UPDATE",
            "UFCS_DISABLE", "VOOC_DISABLE", "PPS_DISABLE", "CHG_DISABLE",
            "VOOC_CURR", "WIRED_FCC", "WIRED_ICL", "PLC_FORCE_BUCK",
        ):
            write_text(vot / name / "force_active", "0\n", mode=0o444)
            write_text(vot / name / "force_val", "0\n", mode=0o644)
        write_text(vot / "UFCS_CURR/status", "UFCS_CURR: ADAPTER_IMAX_VOTER: en=1, v=10950\n")

        # Oplus battery_log + common
        ob = self.sys / "class/oplus_chg/battery"
        oc = self.sys / "class/oplus_chg/common"
        write_text(
            ob / "battery_log_head",
            "vbat_mv,ibat_ma,ui_soc,batt_soc,batt_temp,shell_temp,wired_online,charge_type,wired_vbus_mv,wired_ibus_ma\n",
        )
        write_text(ob / "mmi_charging_enable", "1\n")
        write_text(oc / "adapter_power", "100000\n")
        write_text(oc / "cpa_power", "100000\n")
        write_text(oc / "plc", "status=2\n")
        self.set_sample(vbat_mv=4200, ibat_ma=-4500, soc=55, temp01=360, online=1, chgtype=15, vbus_mv=9200)

        # Optional fake cvchg.ko parameters
        if with_kmod:
            kp = self.sys / "module/cvchg/parameters"
            write_text(kp / "full_hook", "N\n")
            write_text(kp / "ladder_hook", "0\n")
            write_text(kp / "ladder_vbat", "4545\n")
            write_text(kp / "warm_hook", "0\n")
            write_text(kp / "pdo_hook", "N\n")
            write_text(kp / "puc_stat", "0 0 1 0 1 1096 0 0\n")
            write_text(kp / "full_stat", "0 0 1\n")
            write_text(kp / "warm_stat", "1 0 0 440 1 0 0 440 0 0 0\n")
            write_text(kp / "pdo_stat", "1 620 24 500 9408 1 0 0 0\n")

        # shell_back thermal zone
        tz = self.sys / "class/thermal/thermal_zone66"
        write_text(tz / "type", "shell_back\n")
        write_text(tz / "temp", "36000\n")
        write_text(tz / "emul_temp", "0\n")

        # Default config (enable=1, cvchg_enable=0 initially)
        write_text(self.data / "config.ini", "enable=1\ncvchg_enable=0\ncvchg_thermal_target=450\n")

    def set_sample(self, vbat_mv=4200, ibat_ma=-4500, soc=55, temp01=360, online=1, chgtype=15, vbus_mv=9200):
        write_text(
            self.sys / "class/oplus_chg/battery/battery_log_content",
            f"{vbat_mv},{ibat_ma},{soc},{soc},{temp01},{temp01},{online},{chgtype},{vbus_mv},3000\n",
        )
        write_text(self.sys / "class/power_supply/battery/capacity", f"{soc}\n")
        write_text(self.sys / "class/power_supply/battery/temp", f"{temp01}\n")
        write_text(self.sys / "class/power_supply/usb/online", f"{online}\n")

    def env(self, port=0):
        e = os.environ.copy()
        e.update({
            "OP15CHG_DATA": str(self.data),
            "OP15CHG_MODDIR": str(self.mod),
            "OP15CHG_SYS_ROOT": str(self.sys),
            "OP15CHG_PROC_ROOT": str(self.proc),
            "OP15CHG_DEV_ROOT": str(self.dev),
            "OP15CHG_HTTP_PORT": str(port or (20000 + (os.getpid() % 10000))),
        })
        return e


class CvChgTests(unittest.TestCase):
    def setUp(self):
        self.bin = find_bin()
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="op15c_cvchg_"))
        self.fake = FakeOp15Env(self.tmp)
        self.port = 24000 + (abs(hash(self._testMethodName)) % 5000)
        self.env = self.fake.env(self.port)
        self.proc = None

    def tearDown(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def start_daemon(self):
        self.proc = subprocess.Popen(
            [self.bin, "run"],
            env=self.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        sock = self.fake.data / "control.sock"
        for _ in range(50):
            if sock.exists():
                return
            time.sleep(0.05)
        self.fail("daemon did not bind control.sock")

    def cli(self, *args) -> str:
        out = subprocess.check_output([self.bin, *args], env=self.env, text=True, timeout=5)
        return out

    def kv(self, *args) -> dict:
        out = {}
        for line in self.cli(*args).splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                out[k.strip()] = v.strip()
        return out

    def vot_active(self, name: str) -> str:
        return read_text(self.fake.proc / "oplus-votable" / name / "force_active")

    def vot_val(self, name: str) -> str:
        return read_text(self.fake.proc / "oplus-votable" / name / "force_val")

    def kparam(self, name: str) -> str:
        return read_text(self.fake.sys / "module/cvchg/parameters" / name)

    def test_01_default_off_zero_writes(self):
        """With cvchg_enable=0 (default), daemon never touches votables or kmod hooks."""
        self.start_daemon()
        time.sleep(1.2)
        st = self.kv("status")
        self.assertEqual(st["cfg_cvchg_enable"], "0")
        self.assertEqual(st["cvchg_phase"], "off")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")
        self.assertEqual(self.kparam("pdo_hook"), "N")

    def test_02_op15_dt_calibration_and_ufcs_engage(self):
        """Enabling cvchg auto-calibrates OP15 4530/4555mV limits, engages UFCS, sets hooks, and restores on disable."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        time.sleep(0.3)
        st = self.kv("status")
        self.assertEqual(st["cvchg_engaged"], "1")
        self.assertEqual(st["cvchg_phase"], "engaged")
        self.assertEqual(st["cvchg_proto"], "UFCS")
        # OnePlus 15 safe DT auto calibration (NOT OP13's 4560/4575!)
        self.assertEqual(st["cvchg_setpoint_mv"], "4530")
        self.assertEqual(st["cvchg_failsafe_mv"], "4550")
        self.assertEqual(self.vot_active("UFCS_CURR"), "1")
        self.assertEqual(self.vot_active("COOL_DOWN"), "1")
        self.assertEqual(self.vot_active("FV_MAX"), "1")
        self.assertEqual(self.vot_val("FV_MAX"), "4535")
        # Verify 0444 original mode preserved on force_active
        mode = stat.S_IMODE(os.stat(self.fake.proc / "oplus-votable/UFCS_CURR/force_active").st_mode)
        self.assertEqual(mode, 0o444)
        # Hooks synced properly (ladder_vbat=4545, ladder=1, warm=1, pdo=1, full=0)
        self.assertEqual(self.kparam("ladder_vbat"), "4545")
        self.assertEqual(self.kparam("ladder_hook"), "1")
        self.assertEqual(self.kparam("warm_hook"), "1")
        self.assertEqual(self.kparam("pdo_hook"), "1")
        self.assertEqual(self.kparam("full_hook"), "N")

        # Disable cvchg -> immediate atomic restore of ALL votables & hooks
        self.cli("set", "cvchg_enable", "0")
        time.sleep(0.3)
        st2 = self.kv("status")
        self.assertEqual(st2["cvchg_engaged"], "0")
        self.assertEqual(st2["cvchg_phase"], "off")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")
        self.assertEqual(self.vot_active("FV_MAX"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("pdo_hook"), "0")
        self.assertEqual(self.kparam("ladder_vbat"), "4545")
        jtxt = (self.fake.data / ".restore.journal").read_text(encoding="utf-8") if (self.fake.data / ".restore.journal").exists() else ""
        self.assertNotIn("module/cvchg", jtxt)
        self.assertNotIn("ladder_vbat", jtxt)
        self.assertNotIn("oplus-votable", jtxt)

    def test_03_svooc_bypass_and_plc_yield(self):
        """SVOOC(14) is bypassed to stock; ColorOS PLC bypass (status=3) yields immediately."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        time.sleep(0.2)
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Switch to ColorOS PLC bypass charging (status=3)
        write_text(self.fake.sys / "class/oplus_chg/common/plc", "status=3\n")
        self.cli("apply")
        st = self.kv("status")
        self.assertEqual(st["cvchg_phase"], "bypass")
        self.assertEqual(st["cvchg_engaged"], "0")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")

        # Exit PLC bypass (needs 2 debounce ticks)
        write_text(self.fake.sys / "class/oplus_chg/common/plc", "status=2\n")
        self.cli("apply")
        self.cli("apply")
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Switch protocol to SVOOC(14) -> immediate release to stock
        self.fake.set_sample(vbat_mv=4200, ibat_ma=-8000, soc=55, temp01=380, online=1, chgtype=14, vbus_mv=10000)
        self.cli("apply")
        st_sv = self.kv("status")
        self.assertEqual(st_sv["cvchg_engaged"], "0")
        self.assertEqual(st_sv["cvchg_proto"], "SVOOC")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")

    def test_04_high_temp_50c_handover_and_hysteresis(self):
        """At >=50.0C, all forces & hooks are released; stays held at 49.0C; resumes at <=48.0C."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Hit 50.0C -> immediate handover to OEM
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-4000, soc=60, temp01=500, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        st_ht = self.kv("status")
        self.assertEqual(st_ht["cvchg_phase"], "high_temp")
        self.assertEqual(st_ht["cvchg_engaged"], "0")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")

        # 49.0C -> still held (hysteresis <= 48.0C)
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-4000, soc=60, temp01=490, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_phase"], "high_temp")

        # 48.0C -> resumes cleanly
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-4000, soc=60, temp01=480, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

    def test_05_failsafe_instant_latch_and_recover(self):
        """Extreme overvoltage (>=4580mV on OP15) latches CHG_DISABLE=1 immediately and recovers <4200mV."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Spike to 4580mV (>= instant_fs=4575, still 20mV below 4600 HW OV!)
        self.fake.set_sample(vbat_mv=4580, ibat_ma=-2000, soc=92, temp01=390, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        st_fs = self.kv("status")
        self.assertEqual(st_fs["cvchg_phase"], "failsafe")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "1")
        self.assertEqual(self.vot_val("CHG_DISABLE"), "1")
        # P0 #3: FAILSAFE latch MUST release UFCS_CURR / COOL_DOWN / FV_MAX forces!
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")
        self.assertEqual(self.vot_active("FV_MAX"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")

        # Still 4300mV -> remains latched
        self.fake.set_sample(vbat_mv=4300, ibat_ma=0, soc=92, temp01=380, online=1, chgtype=15, vbus_mv=5000)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_phase"], "failsafe")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "1")

        # Drops below 4200mV -> releases CHG_DISABLE
        self.fake.set_sample(vbat_mv=4180, ibat_ma=0, soc=90, temp01=370, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "0")

    def test_06_sigkill_journal_recovery_restores_0444_votables(self):
        """Even after SIGKILL, `op15chg journal-restore` clears 0444 force_active and hooks cleanly."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.vot_active("UFCS_CURR"), "1")
        self.assertEqual(self.kparam("ladder_hook"), "1")

        # Abrupt SIGKILL (simulating crash / OOM kill)
        self.proc.kill()
        self.proc.wait()

        # Run crash-recovery journal replay
        out = self.cli("journal-restore")
        self.assertIn("restored=", out)
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_val("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")
        self.assertEqual(self.vot_active("FV_MAX"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("pdo_hook"), "0")
        self.assertEqual(self.kparam("ladder_vbat"), "4545")
        jtxt = (self.fake.data / ".restore.journal").read_text(encoding="utf-8") if (self.fake.data / ".restore.journal").exists() else ""
        self.assertNotIn("module/cvchg", jtxt)
        self.assertNotIn("ladder_vbat", jtxt)
        self.assertNotIn("oplus-votable", jtxt)

    def test_07_pps_pure_userspace_fallback_clamps_4480(self):
        """Without cvchg.ko, PPS setpoint is safely clamped to <=4480mV to avoid OEM 4500mV curve exit."""
        shutil.rmtree(self.fake.sys / "module/cvchg")
        self.fake.set_sample(vbat_mv=4150, ibat_ma=-3000, soc=50, temp01=360, online=1, chgtype=8, vbus_mv=8800)
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        st = self.kv("status")
        self.assertEqual(st["cvchg_engaged"], "1")
        self.assertEqual(st["cvchg_proto"], "PPS")
        self.assertEqual(st["cvchg_kmod"], "0")
        self.assertEqual(st["cvchg_setpoint_mv"], "4480")
        self.assertEqual(self.vot_active("PPS_CURR"), "1")

    def test_08_thermal_pi_derating_reduces_ceiling(self):
        """Battery temp above thermal target (45.0C) drives velocity-PI ceiling down cleanly."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        ceil0 = int(st0["cvchg_ceiling_ma"])
        self.assertGreater(ceil0, 5000)

        # Simulate sustained temperature above target (47.0C = 470, err=+20 -> >=1.5C over target -> <= -80mA/s)
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-6000, soc=60, temp01=470, online=1, chgtype=15, vbus_mv=9200)
        time.sleep(2.3)
        st1 = self.kv("status")
        ceil1 = int(st1["cvchg_ceiling_ma"])
        self.assertLess(ceil1, ceil0, f"expected ceiling to drop under 47.0C: before={ceil0} after={ceil1}")
        self.assertGreaterEqual(ceil1, 910)

    def test_09_all_protocols_disabled_fail_closed(self):
        """Disabling UFCS+VOOC+PPS simultaneously fails closed by keeping PPS_DISABLE=0."""
        self.start_daemon()
        self.cli("set", "cvchg_ufcs_enable", "0")
        self.cli("set", "cvchg_vooc_enable", "0")
        self.cli("set", "cvchg_pps_enable", "0")
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.vot_active("UFCS_DISABLE"), "1")
        self.assertEqual(self.vot_active("VOOC_DISABLE"), "1")
        self.assertEqual(self.vot_active("PPS_DISABLE"), "0")

    def test_10_legacy_charge_ctrl_defers_while_cvchg_engaged(self):
        """When cvchg is engaged, legacy charge_ctrl does not fight over charging control."""
        self.start_daemon()
        self.cli("set", "charge_ctrl", "1")
        self.cli("set", "cvchg_enable", "1")
        time.sleep(0.3)
        st = self.kv("status")
        self.assertEqual(st["cvchg_engaged"], "1")
        self.assertEqual(st["chg_last_pct"], "-1")

    def test_11_pd_bypass_no_hooks_and_unplug_cleans_artifacts(self):
        """PD(6) does not activate warm_hook or shell_inject; unplug clears protocol disables and hooks."""
        self.start_daemon()
        self.cli("set", "cvchg_vooc_enable", "0")
        self.cli("set", "cvchg_shell_inject", "1")
        # Plug in PD(6) charger
        self.fake.set_sample(vbat_mv=4100, ibat_ma=-2000, soc=50, temp01=360, online=1, chgtype=6, vbus_mv=9000)
        self.cli("set", "cvchg_enable", "1")
        st = self.kv("status")
        self.assertEqual(st["cvchg_engaged"], "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(read_text(self.fake.sys / "class/thermal/thermal_zone66/emul_temp"), "0")
        self.assertEqual(self.vot_active("VOOC_DISABLE"), "1")

        # Unplug from non-engaged PD state -> MUST clear VOOC_DISABLE too!
        self.fake.set_sample(vbat_mv=4100, ibat_ma=0, soc=50, temp01=360, online=0, chgtype=0, vbus_mv=0)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_phase"], "unplugged")
        self.assertEqual(self.vot_active("VOOC_DISABLE"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")

    def test_12_voltage_mv_normalization_and_kmod_toggle(self):
        """status chg_mv/chg_ma are normalized to mV/mA; disabling cvchg_kmod_enable clears hooks immediately."""
        self.start_daemon()
        st0 = self.kv("status")
        # voltage_now in FakeEnv is 4200000 uV -> chg_mv MUST be 4200 mV (not 4200000!)
        self.assertEqual(st0["chg_mv"], "4200")
        self.assertEqual(st0["cvchg_nodes_ok"], "1")
        self.assertEqual(st0.get("cvchg_kmod_err", ""), "")

        self.cli("set", "cvchg_enable", "1")
        time.sleep(0.3)
        self.assertEqual(self.kparam("ladder_hook"), "1")
        self.assertEqual(self.kparam("warm_hook"), "1")
        self.assertEqual(self.kparam("pdo_hook"), "1")

        # Turn off cvchg_kmod_enable while engaged -> hooks immediately cleared, CV loop keeps running
        self.cli("set", "cvchg_kmod_enable", "0")
        time.sleep(0.3)
        st1 = self.kv("status")
        self.assertEqual(st1["cvchg_engaged"], "1")
        self.assertEqual(self.kparam("ladder_hook"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("pdo_hook"), "0")

    def test_13_thermal_49c_to_43c_80soc_recovers_power(self):
        """After thermal derating & cv_only at 80% SOC, cooling back to 43C (vbat=4505mV) unlatches cv_only and ramps power back up."""
        # Simulate a ~30W (3400mA cap) charging session at 80% SOC matching the user's real 49C -> 43C scenario
        write_text(self.fake.sys / "class/oplus_chg/common/adapter_power", "33000\n")
        write_text(self.fake.sys / "class/oplus_chg/common/cpa_power", "33000\n")
        self.start_daemon()
        self.cli("set", "cvchg_thermal_target", "480")
        self.fake.set_sample(vbat_mv=4320, ibat_ma=-3100, soc=80, temp01=440, online=1, chgtype=15, vbus_mv=9200)
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Hit thermal wall (49.5C) + high-current voltage polarization (4535mV >= vbat_cv_only=4530mV)
        # so both cv_only latches and thermal/PID drive ceiling + target down toward 10W floor.
        for ib in (-2800, -2000, -1400, -1000):
            self.fake.set_sample(vbat_mv=4535, ibat_ma=ib, soc=80, temp01=495, online=1, chgtype=15, vbus_mv=9200)
            time.sleep(0.55)
        st_hot = self.kv("status")
        self.assertEqual(st_hot["cvchg_phase"], "cv_only", f"expected cv_only at 4535mV: {st_hot}")
        ceil_hot = int(st_hot["cvchg_ceiling_ma"])
        tgt_hot = int(st_hot["cvchg_target_ma"])

        # Cool back down to 43.0C at 80% SOC, light-load vbat=4505mV (< setpoint-15=4515mV, previously deadlocked!).
        # Pulse tiny vbat jitter (4505/4504) so gauge_fresh triggers every cycle as on real BQ/SGM fuel gauge.
        for step in range(8):
            vb = 4505 if step % 2 == 0 else 4504
            self.fake.set_sample(vbat_mv=vb, ibat_ma=-1000 - step * 10, soc=80, temp01=430, online=1, chgtype=15, vbus_mv=9200)
            time.sleep(0.55)

        st_cool = self.kv("status")
        self.assertEqual(st_cool["cvchg_phase"], "engaged", f"cv_only must unlatch after cooling to 43C @ 4505mV: {st_cool}")
        self.assertGreater(
            int(st_cool["cvchg_ceiling_ma"]),
            ceil_hot,
            f"thermal ceiling must recover when cooled to 43C: hot={ceil_hot} cool={st_cool['cvchg_ceiling_ma']}",
        )
        self.assertGreater(
            int(st_cool["cvchg_target_ma"]),
            tgt_hot + 150,
            f"target_current must climb out of 10W stall when cooled to 43C: hot={tgt_hot} cool={st_cool['cvchg_target_ma']}",
        )

    def test_14_restore_while_charging_soft_handover_and_failsafe_guard(self):
        """Calling restore during FAILSAFE overvoltage releases hooks/votables in safe order while retaining CHG_DISABLE=1 until unplugged."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Trigger instant FAILSAFE latch (>= 4575mV)
        self.fake.set_sample(vbat_mv=4580, ibat_ma=-2000, soc=92, temp01=390, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_phase"], "failsafe")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "1")

        # User clicks "restore" while charger is still plugged and battery is still >= 4200mV (4480mV)
        self.fake.set_sample(vbat_mv=4480, ibat_ma=0, soc=92, temp01=385, online=1, chgtype=15, vbus_mv=9200)
        out = self.cli("restore")
        self.assertIn("ok=restored", out)
        st_rst = self.kv("status")
        self.assertEqual(st_rst["profile"], "off")
        self.assertEqual(st_rst["cvchg_phase"], "failsafe")
        # All charging control votables and kernel hooks cleared, EXCEPT CHG_DISABLE=1 overvoltage shield
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")
        self.assertEqual(self.vot_active("FV_MAX"), "0")
        self.assertEqual(self.kparam("ladder_hook"), "0")
        self.assertEqual(self.kparam("warm_hook"), "0")
        self.assertEqual(self.kparam("pdo_hook"), "0")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "1")
        self.assertEqual(self.vot_val("CHG_DISABLE"), "1")

        # Once user unplugs cable (usb/online=0), disabled-state monitor releases CHG_DISABLE=0 cleanly
        self.fake.set_sample(vbat_mv=4450, ibat_ma=0, soc=92, temp01=380, online=0, chgtype=0, vbus_mv=0)
        time.sleep(1.5)
        st_unplug = self.kv("status")
        self.assertEqual(st_unplug["cvchg_phase"], "off")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "0")

    def test_15_chglog_records_analyzes_downsamples_and_guards_delete(self):
        """Charging session logger records stock & cvchg charging, computes Ah/Wh/FCC KPIs, downsamples >180 rows, and blocks deleting active/invalid files."""
        self.start_daemon()
        # Even with cvchg_enable=0 (stock charging), active charging is recorded automatically
        time.sleep(1.3)
        lst = self.cli("chglog", "list")
        self.assertIn("RESULT=ok", lst)
        csv_lines = [l for l in lst.splitlines() if l.startswith("CSV=")]
        self.assertGreaterEqual(len(csv_lines), 1, f"expected active chglog CSV: {lst}")
        act_file = csv_lines[0].split("=", 1)[1].split("|")[0]
        self.assertTrue(act_file.startswith("chg_") and act_file.endswith(".csv"))

        # Active session cannot be deleted; path traversal is rejected (CLI returns exit 1 on err=*)
        r_inuse = subprocess.run([self.bin, "chglog", "del", act_file], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(r_inuse.returncode, 1)
        self.assertIn("err=csv_in_use", r_inuse.stdout)
        r_bad = subprocess.run([self.bin, "chglog", "del", "../config.ini"], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(r_bad.returncode, 1)
        self.assertIn("err=bad_file", r_bad.stdout)

        # Enable cvchg to record an ENGAGE event and a second sample
        self.fake.set_sample(vbat_mv=4260, ibat_ma=-6200, soc=57, temp01=385, online=1, chgtype=15, vbus_mv=9200)
        self.cli("set", "cvchg_enable", "1")
        time.sleep(1.3)
        rd = self.cli("chglog", "read", "latest")
        self.assertIn("RESULT=ok", rd)
        self.assertIn("---BEGIN---", rd)
        self.assertIn("CELL_SERIES=2", rd)
        self.assertIn("PROTO=15", rd)

        # Synthetic 240-row historical session verifies trapezoidal Ah/Wh, EST_FCC_AH and <=195-point fidelity downsampling
        hist_file = "chg_20260101_120000.csv"
        hist_dir = self.fake.data / "chglogs"
        hist_dir.mkdir(parents=True, exist_ok=True)
        lines = ["ts,soc,vbat_mv,ibat_ma,temp01,vbus_mv,chgtype,target_ma,note"]
        base_ts = 1767268800
        for i in range(240):
            soc = 20 + int(i * 60 / 239)
            vbat = 3950 + int(i * 550 / 239)
            ibat = 6000 if i < 180 else 2500
            temp = 320 + int(i * 110 / 239)
            note = "ENGAGE" if i == 0 else ("CV_ONLY" if i == 180 else "PID")
            lines.append(f"{base_ts + i * 5},{soc},{vbat},{ibat},{temp},9200,15,{ibat},{note}")
        (hist_dir / hist_file).write_text("\n".join(lines) + "\n", encoding="utf-8")

        hist_out = self.cli("chglog", "read", hist_file)
        head_txt, body_txt = hist_out.split("---BEGIN---\n", 1)
        hkv = dict(l.split("=", 1) for l in head_txt.splitlines() if "=" in l)
        self.assertEqual(hkv["ROWS"], "240")
        self.assertEqual(hkv["START_SOC"], "20")
        self.assertEqual(hkv["END_SOC"], "80")
        self.assertNotEqual(hkv["EST_FCC_AH"], "NA")
        self.assertGreater(float(hkv["CHARGE_WH"]), 10.0)
        self.assertEqual(hkv["CV_ONLY_SOC"], "65")
        out_rows = [l for l in body_txt.splitlines() if l.strip()]
        self.assertLessEqual(len(out_rows), 195)
        self.assertGreaterEqual(len(out_rows), 160)

        # Historical non-active file can be deleted cleanly
        self.assertIn(f"ok=deleted:{hist_file}", self.cli("chglog", "del", hist_file))
        self.assertFalse((hist_dir / hist_file).exists())

    def test_16_unplugged_or_discharging_never_records_chglog_or_fake_charging(self):
        """Unplugged draw never triggers charging/CSV; PC USB slow/net-discharge reports plugged+charging+net_dischg without logging fake charge; fresh PC USB is not vetoed by stale battery_log_content."""
        ps = self.fake.sys / "class/power_supply"
        # 1. Unplugged high power consumption (10W discharge) + stale battery_log_content still claiming wired_online=1
        write_text(ps / "usb/online", "0\n")
        write_text(ps / "battery/status", "Discharging\n")
        write_text(ps / "battery/current_now", "1200000\n")
        write_text(
            self.fake.sys / "class/oplus_chg/battery/battery_log_content",
            "4100,-3500,60,60,350,350,1,15,9200,3000\n",
        )
        self.start_daemon()
        time.sleep(1.4)
        st0 = self.kv("status")
        self.assertEqual(st0["plugged"], "0")
        self.assertEqual(st0["charging"], "0")
        self.assertEqual(st0["chg_w"], "0")
        self.assertEqual(st0["chg_ma"], "0")
        self.assertEqual(st0["chglog_active"], "")
        self.assertEqual(st0["chglog_rows"], "0")
        lst0 = self.cli("chglog", "list")
        self.assertNotIn("CSV=", lst0, f"unplugged discharge must NOT create CSV: {lst0}")

        # 2. Plugged into PC USB (usb/online=1, usb/type=USB, status=Charging) while screen draw > USB input (net discharge +850mA)
        write_text(ps / "usb/online", "1\n")
        write_text(ps / "usb/type", "USB\n")
        write_text(ps / "battery/status", "Charging\n")
        write_text(
            self.fake.sys / "class/oplus_chg/battery/battery_log_content",
            "4050,850,59,59,360,360,1,1,5000,500\n",
        )
        time.sleep(1.4)
        st1 = self.kv("status")
        self.assertEqual(st1["plugged"], "1")
        self.assertEqual(st1["charging"], "1")
        self.assertEqual(st1["chg_net_dischg"], "1")
        self.assertEqual(st1["chg_proto"], "USB")
        self.assertEqual(st1["chg_w"], "0")
        self.assertGreater(int(st1["chg_dischg_w"]), 0)
        self.assertNotIn("CSV=", self.cli("chglog", "list"), "net discharging must NOT create fake charging CSV")

        # 2b. Freshly plugged PC USB (usb/online=1, status=Charging, current_now=-250mA) even while battery_log_content still has stale wired_online=0!
        write_text(ps / "battery/current_now", "-250000\n")
        write_text(
            self.fake.sys / "class/oplus_chg/battery/battery_log_content",
            "4100,400,59,59,355,355,0,0,0,0\n",
        )
        time.sleep(0.3)
        st1b = self.kv("status")
        self.assertEqual(st1b["plugged"], "1")
        self.assertEqual(st1b["charging"], "1")
        self.assertEqual(st1b["chg_net_dischg"], "0")
        self.assertEqual(st1b["chg_proto"], "USB")
        self.assertGreater(int(st1b["chg_w"]), 10)

        # 3. Genuine fast charging (usb/online=1, ibat_raw=-4500mA) -> records cleanly; unplug immediately stops charging status
        self.fake.set_sample(vbat_mv=4200, ibat_ma=-4500, soc=60, temp01=360, online=1, chgtype=15, vbus_mv=9200)
        write_text(ps / "battery/status", "Charging\n")
        time.sleep(1.4)
        st2 = self.kv("status")
        self.assertEqual(st2["plugged"], "1")
        self.assertEqual(st2["charging"], "1")
        self.assertEqual(st2["chg_net_dischg"], "0")
        self.assertGreater(int(st2["chg_w"]), 300)
        self.assertIn("CSV=", self.cli("chglog", "list"))

        write_text(ps / "usb/online", "0\n")
        write_text(ps / "battery/status", "Discharging\n")
        time.sleep(1.2)
        st3 = self.kv("status")
        self.assertEqual(st3["plugged"], "0")
        self.assertEqual(st3["charging"], "0")
        self.assertEqual(st3["chg_w"], "0")

    def test_17_thermal_voltage_coupled_derate_and_hysteresis_recovery(self):
        """High temperature (>=44.0C) continuously tightens CV setpoint & FV_MAX (1mV/0.1C, zero 15mV cliffs) and recovers smoothly with 0.6C hysteresis."""
        self.start_daemon()
        self.cli("set", "cvchg_thermal_target", "480")
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        self.assertEqual(st0["cvchg_engaged"], "1")
        self.assertEqual(st0["cvchg_tv_derate_mv"], "0")
        self.assertEqual(st0["cvchg_setpoint_mv"], "4530")
        self.assertEqual(st0["cvchg_failsafe_mv"], "4550")
        self.assertEqual(self.vot_val("FV_MAX"), "4535")

        # 45.2C steady high power -> continuous -12mV (4518mV / FV_MAX 4523mV), ZERO mmi=0 pulse!
        self.fake.set_sample(vbat_mv=4396, ibat_ma=-9168, soc=52, temp01=452, online=1, chgtype=15, vbus_mv=8977)
        self.cli("apply")
        st45 = self.kv("status")
        self.assertEqual(st45["cvchg_tv_derate_mv"], "12")
        self.assertEqual(st45["cvchg_setpoint_mv"], "4518")
        self.assertEqual(st45["cvchg_failsafe_mv"], "4550")
        self.assertEqual(self.vot_val("FV_MAX"), "4523")
        self.assertEqual(read_text(self.fake.sys / "class/oplus_chg/battery/mmi_charging_enable"), "1")

        # 47.2C -> continuous -32mV (4498mV / FV_MAX 4503mV)
        self.fake.set_sample(vbat_mv=4420, ibat_ma=-7200, soc=55, temp01=472, online=1, chgtype=15, vbus_mv=9000)
        self.cli("apply")
        st47 = self.kv("status")
        self.assertEqual(st47["cvchg_tv_derate_mv"], "32")
        self.assertEqual(st47["cvchg_setpoint_mv"], "4498")
        self.assertEqual(self.vot_val("FV_MAX"), "4503")

        # 48.6C -> capped -45mV (4485mV / FV_MAX 4490mV)
        self.fake.set_sample(vbat_mv=4430, ibat_ma=-5500, soc=57, temp01=486, online=1, chgtype=15, vbus_mv=9000)
        self.cli("apply")
        st48 = self.kv("status")
        self.assertEqual(st48["cvchg_tv_derate_mv"], "45")
        self.assertEqual(st48["cvchg_setpoint_mv"], "4485")
        self.assertEqual(self.vot_val("FV_MAX"), "4490")
        self.assertEqual(st48["cvchg_failsafe_mv"], "4550")

        # Cool to 44.5C -> 0.6C hysteresis holds -11mV (4519mV); cool to 43.4C -> restores 0mV (4530mV / FV_MAX 4535mV)
        self.fake.set_sample(vbat_mv=4400, ibat_ma=-5000, soc=58, temp01=445, online=1, chgtype=15, vbus_mv=9000)
        self.cli("apply")
        st_hyst = self.kv("status")
        self.assertEqual(st_hyst["cvchg_tv_derate_mv"], "11")
        self.assertEqual(st_hyst["cvchg_setpoint_mv"], "4519")

        self.fake.set_sample(vbat_mv=4400, ibat_ma=-5000, soc=58, temp01=434, online=1, chgtype=15, vbus_mv=9000)
        self.cli("apply")
        st_rec = self.kv("status")
        self.assertEqual(st_rec["cvchg_tv_derate_mv"], "0")
        self.assertEqual(st_rec["cvchg_setpoint_mv"], "4530")
        self.assertEqual(self.vot_val("FV_MAX"), "4535")

    def test_18_normal_cv_phase_no_false_unlatch_and_shell_inject_and_qc2_label(self):
        """Normal CV taper at 4510mV (without prior thermal derating) stays smoothly in cv_only; shell_back inject toggles/restores safely; type=11 reports QC2."""
        self.start_daemon()
        self.cli("set", "cvchg_thermal_target", "480")
        self.fake.set_sample(vbat_mv=4531, ibat_ma=-6200, soc=74, temp01=385, online=1, chgtype=15, vbus_mv=9160)
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        self.assertEqual(st0["cvchg_phase"], "cv_only")

        # Reproduces real OP15 23:01:11-23:04:42: normal CV dips to 4510mV must NOT falsely unlatch CV_ONLY!
        for step in range(8):
            vb = 4510 if step % 2 == 0 else 4511
            self.fake.set_sample(vbat_mv=vb, ibat_ma=-5800 + step * 50, soc=74, temp01=384, online=1, chgtype=15, vbus_mv=9130)
            self.cli("apply")
        st_cv = self.kv("status")
        self.assertEqual(st_cv["cvchg_phase"], "cv_only", f"normal CV taper must stay latched at 4510mV: {st_cv}")
        self.assertEqual(read_text(self.fake.sys / "class/oplus_chg/battery/mmi_charging_enable"), "1")

        # Enable shell_back injection while engaged & <50C -> writes 36000; disabling immediately clears back to 0
        self.cli("set", "cvchg_shell_inject", "1")
        self.cli("apply")
        st_sh = self.kv("status")
        self.assertEqual(st_sh["cfg_cvchg_shell_inject"], "1")
        self.assertEqual(st_sh["cvchg_shell_on"], "1")
        self.assertEqual(read_text(self.fake.sys / "class/thermal/thermal_zone66/emul_temp"), "36000")

        self.cli("set", "cvchg_shell_inject", "0")
        st_sh_off = self.kv("status")
        self.assertEqual(st_sh_off["cvchg_shell_on"], "0")
        self.assertEqual(read_text(self.fake.sys / "class/thermal/thermal_zone66/emul_temp"), "0")

        # Protocol fallback to QC2 (charge_type=11) reports QC2 cleanly and yields control
        self.fake.set_sample(vbat_mv=4120, ibat_ma=-1800, soc=55, temp01=360, online=1, chgtype=11, vbus_mv=8780)
        self.cli("apply")
        st_qc = self.kv("status")
        self.assertEqual(st_qc["cvchg_proto"], "QC2")
        self.assertEqual(st_qc["cvchg_engaged"], "0")

    def test_19_pre_engage_ov_guard_and_offline_failsafe_recovery(self):
        """P0-C2 & P0-C5: refuse ENGAGE at >=failsafe, instant-latch at >=instant_fs before ENGAGE, and unlock FAILSAFE when !s.online && vbat < 4200mV."""
        self.fake.set_sample(vbat_mv=4555, ibat_ma=-2000, soc=92, temp01=380, online=1, chgtype=15, vbus_mv=9200)
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        self.assertEqual(st0["cvchg_engaged"], "0", f"must refuse ENGAGE at 4555mV >= failsafe(4550): {st0}")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")
        self.assertEqual(self.vot_active("COOL_DOWN"), "0")

        # Instant OV while not yet engaged -> direct FAILSAFE latch with CHG_DISABLE=1
        self.fake.set_sample(vbat_mv=4580, ibat_ma=-1500, soc=93, temp01=380, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        st_fs = self.kv("status")
        self.assertEqual(st_fs["cvchg_phase"], "failsafe")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "1")
        self.assertEqual(self.vot_active("UFCS_CURR"), "0")

        # Charger goes wired_online=0 inside battery_log_content while usb/online=1 (due to CHG_DISABLE=1),
        # then battery voltage drops below 4200mV -> MUST release CHG_DISABLE cleanly!
        write_text(
            self.fake.sys / "class/oplus_chg/battery/battery_log_content",
            "4150,0,88,88,370,370,0,0,5000,0\n",
        )
        write_text(self.fake.sys / "class/power_supply/usb/online", "1\n")
        self.cli("apply")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "0")
        self.assertNotEqual(self.kv("status")["cvchg_phase"], "failsafe")

    def test_20_high_temp_unplug_cleans_without_loop_and_chglog_records_terminal_failsafe(self):
        """P1 regressions: unplugging during high_temp_hold cleans RAM hold cleanly; chglog immediately flushes terminal FAILSAFE event."""
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        self.assertEqual(self.kv("status")["cvchg_engaged"], "1")

        # Hit 50.0C -> high_temp_hold active
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-4000, soc=60, temp01=500, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_phase"], "high_temp")
        self.assertTrue((self.fake.data / ".cvchg_ht_hold").exists())

        # Unplug -> transitions cleanly to unplugged, preserves disk .cvchg_ht_hold, no repeated release log loop
        self.fake.set_sample(vbat_mv=4200, ibat_ma=0, soc=60, temp01=490, online=0, chgtype=0, vbus_mv=0)
        self.cli("apply")
        self.assertEqual(self.kv("status")["cvchg_phase"], "unplugged")
        self.assertTrue((self.fake.data / ".cvchg_ht_hold").exists())
        log1 = (self.fake.data / "op15chg.log").read_text(encoding="utf-8")
        c1 = log1.count("检测到拔线，释放全部强控与钩子")
        self.cli("apply")
        log2 = (self.fake.data / "op15chg.log").read_text(encoding="utf-8")
        self.assertEqual(log2.count("检测到拔线，释放全部强控与钩子"), c1)

        # Replug cool -> start recording, then trigger FAILSAFE -> chglog captures FAILSAFE note
        self.fake.set_sample(vbat_mv=4200, ibat_ma=-4500, soc=60, temp01=370, online=1, chgtype=15, vbus_mv=9200)
        write_text(self.fake.sys / "class/power_supply/battery/status", "Charging\n")
        self.cli("apply")
        time.sleep(1.3)
        self.fake.set_sample(vbat_mv=4580, ibat_ma=-2000, soc=92, temp01=380, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        rd = self.cli("chglog", "read", "latest")
        self.assertIn("FAILSAFE", rd)

    def test_21_ufcs_120w_fast_ramp_and_input_power_and_cell_balance_guard(self):
        """120W UFCS wide-margin start jumps to 80% cap and hits 10900mA in <3s, reports honest USB input power, and falls back to conservative ramp on >=60mV cell imbalance."""
        ob = self.fake.sys / "class/oplus_chg/battery"
        oc = self.fake.sys / "class/oplus_chg/common"
        write_text(oc / "adapter_power", "120000\n")
        write_text(oc / "cpa_power", "120000\n")
        write_text(
            ob / "battery_log_head",
            "vbat_mv,vbat_min_mv,ibat_ma,ui_soc,batt_soc,batt_temp,shell_temp,wired_online,charge_type,wired_vbus_mv,wired_ibus_ma\n",
        )
        def set_120w(vbat, vbat_min, ibat, ibus, soc=22, temp=330, vbus=9600):
            write_text(
                ob / "battery_log_content",
                f"{vbat},{vbat_min},{ibat},{soc},{soc},{temp},{temp},1,15,{vbus},{ibus}\n",
            )
            write_text(self.fake.sys / "class/power_supply/battery/capacity", f"{soc}\n")
            write_text(self.fake.sys / "class/power_supply/battery/temp", f"{temp}\n")
            write_text(self.fake.sys / "class/power_supply/usb/online", "1\n")

        set_120w(3980, 3978, -3200, 3400)
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        self.assertEqual(st0["cvchg_engaged"], "1")
        self.assertEqual(st0["cvchg_cap_ma"], "10900")
        self.assertGreaterEqual(int(st0["cvchg_target_ma"]), 8700, f"expected 80% fast start: {st0}")
        self.assertEqual(st0["cvchg_vbat_diff_mv"], "2")

        # Advance 2.2s with fresh gauge ticks -> must climb smoothly past 85% cliff all the way to 10900mA!
        for step in range(4):
            set_120w(4020 + step * 35, 4018 + step * 35, -(8500 + step * 800), 8700 + step * 800)
            time.sleep(0.55)
        st1 = self.kv("status")
        self.assertEqual(st1["cvchg_target_ma"], "10900", f"must hit full 10900mA within 3s: {st1}")
        self.assertEqual(self.vot_val("UFCS_CURR"), "10900")
        self.assertEqual(st1["cvchg_peak_active"], "1")
        self.assertGreater(int(st1["chg_in_w"]), int(st1["chg_w"]), f"USB input power must exceed pack power: {st1}")

        # Energy-conservation guard: if wired_ibus_ma only reports buck branch (200mA) during 10.9A direct charge, chg_in_w MUST be 0 (not bogus 1.9W)
        set_120w(4150, 4148, -10800, 200)
        st_buck = self.kv("status")
        self.assertEqual(st_buck["chg_in_w"], "0")

        # Dual-cell imbalance guard (>=60mV): fresh engage with 80mV imbalance MUST NOT jump to 80% cap
        self.cli("set", "cvchg_enable", "0")
        set_120w(3980, 3900, -2800, 3000)
        self.cli("set", "cvchg_enable", "1")
        st_imbal = self.kv("status")
        self.assertEqual(st_imbal["cvchg_vbat_diff_mv"], "80")
        self.assertLessEqual(int(st_imbal["cvchg_target_ma"]), 3500, f"imbalanced cells must start conservatively: {st_imbal}")

    def test_22_peak_boost_config_and_status_fields(self):
        """cvchg_peak_boost defaults to 0, validates boolean values, and reports state in status/doctor."""
        self.start_daemon()
        st0 = self.kv("status")
        self.assertEqual(st0["cfg_cvchg_peak_boost"], "0")
        self.assertEqual(st0["cvchg_peak_boost_cnt"], "0")

        bad = subprocess.run([self.bin, "set", "cvchg_peak_boost", "2"], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("err=bad_value", bad.stdout)

        self.cli("set", "cvchg_peak_boost", "1")
        st1 = self.kv("status")
        self.assertEqual(st1["cfg_cvchg_peak_boost"], "1")
        doc = self.cli("doctor")
        self.assertIn("peak_boost=1(cnt=0)", doc)

    def test_23_legacy_charge_ctrl_49c_to_43c_and_uninstall_cleanup(self):
        """Legacy charge_ctrl throttles at 49C, suspends at wall+4C, fully releases vote at <=43C, and uninstall.sh wipes sandbox data safely."""
        ps = self.fake.sys / "class/power_supply"
        write_text(ps / "battery/input_suspend", "0\n")
        write_text(self.fake.sys / "class/backlight/panel0-backlight/brightness", "0\n")
        self.start_daemon()
        self.cli("set", "charge_ctrl", "1")
        self.cli("set", "charge_knee_soc", "60")
        self.cli("set", "charge_temp_wall", "49")
        self.cli("set", "charge_resume_temp", "43")

        # Hit 49C (wall) -> gear 1 throttled (< 100%)
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-3500, soc=70, temp01=490, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        st_49 = self.kv("status")
        self.assertEqual(st_49["chg_gear"], "1")
        self.assertLess(int(st_49["chg_last_pct"]), 100)

        # Hit 53C (wall + 4) -> gear 3 suspends charging via input_suspend=1
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-3500, soc=70, temp01=530, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        st_wall = self.kv("status")
        self.assertEqual(st_wall["chg_gear"], "3")
        self.assertEqual(st_wall["chg_suspend"], "1")
        self.assertEqual(read_text(ps / "battery/input_suspend"), "1")

        # Cool to 43C (<= resume) -> unsuspends AND cancels v2 current_now vote (100%, restored to 0)
        self.fake.set_sample(vbat_mv=4200, ibat_ma=-1200, soc=70, temp01=430, online=1, chgtype=15, vbus_mv=9200)
        self.cli("apply")
        st_ok = self.kv("status")
        self.assertEqual(st_ok["chg_gear"], "0")
        self.assertEqual(st_ok["chg_suspend"], "0")
        self.assertEqual(st_ok["chg_last_pct"], "100")
        self.assertEqual(read_text(ps / "battery/input_suspend"), "0")
        self.assertEqual(read_text(ps / "battery/current_now"), "0")

        # Stop daemon cleanly, then test uninstall.sh data-dir cleanup inside /tmp sandbox
        self.proc.terminate()
        self.proc.wait(timeout=4)
        self.proc = None
        shutil.copy2(ROOT / "module/uninstall.sh", self.fake.mod / "uninstall.sh")
        shutil.copy2(ROOT / "module/service.sh", self.fake.mod / "service.sh")
        (self.fake.mod / "bin").mkdir(parents=True, exist_ok=True)
        shutil.copy2(self.bin, self.fake.mod / "bin/op15chg")
        os.chmod(self.fake.mod / "bin/op15chg", 0o755)
        tmp_data = pathlib.Path(tempfile.mkdtemp(prefix="op15c_uninst_", dir="/tmp"))
        try:
            write_text(tmp_data / "config.ini", "enable=1\n")
            env_u = self.env.copy()
            env_u["OP15CHG_DATA"] = str(tmp_data)
            r = subprocess.run(["sh", str(self.fake.mod / "uninstall.sh")], env=env_u, capture_output=True, text=True, timeout=10)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertFalse(tmp_data.exists(), "uninstall.sh should remove /tmp/op15c_* sandbox data dir")
        finally:
            shutil.rmtree(tmp_data, ignore_errors=True)

    def test_24_boot_autostart_clears_stale_stop_and_detach_ignores_sighup(self):
        """Boot clears stale stop marker from previous boot, spawns via _detach, and both supervisor & daemon ignore SIGHUP."""
        import signal as sigmod
        shutil.copy2(ROOT / "module/service.sh", self.fake.mod / "service.sh")
        os.chmod(self.fake.mod / "service.sh", 0o755)
        (self.fake.mod / "bin").mkdir(parents=True, exist_ok=True)
        shutil.copy2(self.bin, self.fake.mod / "bin/op15chg")
        os.chmod(self.fake.mod / "bin/op15chg", 0o755)
        boot_file = self.fake.proc / "sys/kernel/random/boot_id"
        write_text(boot_file, "11111111-1111-1111-1111-111111111111\n")

        # 1. Stop in boot-1 writes boot-1 id into stop; ensure in SAME boot respects stop and does NOT start
        r_stop = subprocess.run(["sh", str(self.fake.mod / "service.sh"), "stop"], env=self.env, capture_output=True, text=True, timeout=10)
        self.assertEqual(r_stop.returncode, 0, r_stop.stderr)
        self.assertTrue((self.fake.data / "stop").exists())
        subprocess.run(["sh", str(self.fake.mod / "service.sh"), "ensure"], env=self.env, check=True, timeout=10)
        time.sleep(0.4)
        self.assertFalse((self.fake.data / "control.sock").exists(), "ensure during same boot must honor stop marker")

        # 2. Simulate reboot (new boot_id) -> service.sh (no args = boot) clears stale stop and starts via _detach
        write_text(boot_file, "22222222-2222-2222-2222-222222222222\n")
        try:
            r_boot = subprocess.run(["sh", str(self.fake.mod / "service.sh")], env=self.env, capture_output=True, text=True, timeout=10)
            self.assertEqual(r_boot.returncode, 0, r_boot.stderr)
            self.assertFalse((self.fake.data / "stop").exists(), "boot must clear stale stop marker from previous boot")
            sock = self.fake.data / "control.sock"
            for _ in range(80):
                if sock.exists() and (self.fake.data / "op15chg-daemon.pid").exists() and (self.fake.data / "supervisor.pid").exists():
                    break
                time.sleep(0.05)
            self.assertTrue(sock.exists(), "daemon did not auto-start on boot after clearing stale stop")
            st0 = self.kv("status")
            self.assertEqual(st0["runner"], "running")

            # 3. SIGHUP must be ignored by BOTH supervisor and op15chg-daemon (immune to KSU WebUI hangup)
            sup_pid = int(read_text(self.fake.data / "supervisor.pid"))
            dmn_pid = int(read_text(self.fake.data / "op15chg-daemon.pid"))
            os.kill(sup_pid, sigmod.SIGHUP)
            os.kill(dmn_pid, sigmod.SIGHUP)
            time.sleep(0.5)
            st1 = self.kv("status")
            self.assertEqual(st1["runner"], "running")
            self.assertEqual(int(st1["pid"]), dmn_pid, "daemon must survive SIGHUP without restarting")
            doc = self.cli("doctor")
            self.assertIn("cgroup=", doc)
        finally:
            subprocess.run(["sh", str(self.fake.mod / "service.sh"), "stop"], env=self.env, capture_output=True, timeout=15)

    def test_25_op15_unlock_mode_a1_a2_lowvolt_conflict_and_journal(self):
        """OnePlus 15 unlock: Mode A1/A2, SUPER_ENDURANCE voter detection, low-volt restore guard, conflict fail-closed, and SIGKILL journal restore."""
        import json
        vot = self.fake.proc / "oplus-votable"
        for name, st_txt in (
            (
                "GAUGE_SHUTDOWN_VOLTAGE",
                "GAUGE_SHUTDOWN_VOLTAGE: SPEC_VOTER: en=1 v=2750\n"
                "GAUGE_SHUTDOWN_VOLTAGE: DEEP_COUNT_VOTER: en=1 v=2750\n"
                "GAUGE_SHUTDOWN_VOLTAGE: SUPER_ENDURANCE_MODE_VOTER: en=1 v=2900\n"
                "GAUGE_SHUTDOWN_VOLTAGE: effective=SUPER_ENDURANCE_MODE_VOTER type=Max v=2900\n",
            ),
            ("TARGET_SHUTDOWN_VOLTAGE", "TARGET_SHUTDOWN_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2750\n"),
            (
                "GAUGE_TERM_VOLTAGE",
                "GAUGE_TERM_VOLTAGE: DEEP_COUNT_VOTER: en=1 v=3150\n"
                "GAUGE_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=3150\n",
            ),
            ("TARGET_TERM_VOLTAGE", "TARGET_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=3150\n"),
        ):
            write_text(vot / name / "force_active", "0\n", mode=0o444)
            write_text(vot / name / "force_val", "0\n", mode=0o644)
            write_text(vot / name / "status", st_txt)

        ob = self.fake.sys / "class/oplus_chg/battery"
        oc_virt = self.fake.sys / "devices/virtual/oplus_chg/common"
        write_text(ob / "battery_type", "silicon_1\n")
        write_text(ob / "vbat_uv", "2900\n")
        write_text(ob / "chip_soc", "50\n")
        write_text(ob / "battery_rm", "4000\n")
        write_text(ob / "battery_fcc", "6200\n")
        write_text(ob / "battery_cc", "306\n")
        write_text(oc_virt / "deep_dischg_counts", "52\n")
        write_text(oc_virt / "deep_dischg_count_cali", "0\n")

        ddrc = self.fake.sys / "firmware/devicetree/base/soc/oplus,mms_gauge/ddrc_strategy"
        (ddrc / "strategy_ratio_range_min").mkdir(parents=True, exist_ok=True)
        write_u32_be(ddrc.parent / "deep_spec,uv_thr", [2750])
        write_u32_be(ddrc / "oplus,ratio_range", [20, 30, 50, 70, 90])
        (ddrc / "oplus,temp_range").write_bytes(b"".join(struct.pack(">i", x) for x in (-100, 0, 100, 200, 350)))
        write_u32_be(ddrc / "strategy_ratio_range_min/strategy_temp_4", [0, 2750, 2900, 0, 400, 2900, 2910, 1])

        policy_xml = self.tmp / "policy.xml"
        write_text(policy_xml, "<root><userid userId=\"0\" /></root>\n", mode=0o600)
        mod_root = self.tmp / "adb_modules"
        mod_root.mkdir(parents=True, exist_ok=True)
        self.env["OP15CHG_UNLOCK_MODEL"] = "PLK110"
        self.env["OP15CHG_UNLOCK_DRY_RUN"] = "1"
        self.env["OP15CHG_POLICY_XML"] = str(policy_xml)
        self.env["OP15CHG_MODULES_ROOT"] = str(mod_root)

        self.start_daemon()
        # 1. Default off: zero writes to 4 voltage votables, detects OP15 + SUPER_ENDURANCE_MODE_VOTER=2900
        st0 = json.loads(self.cli("unlock", "status"))
        self.assertTrue(st0["ok"])
        self.assertTrue(st0["device"]["is_op15"])
        self.assertTrue(st0["device"]["supported"])
        self.assertEqual(st0["battery"]["super_endurance_mv"], 2900)
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "0")

        # 2. Mode A1: overrides SHUTDOWN=2750, preserves 0444, leaves TERM untouched (zero chip write)
        st_a1 = json.loads(self.cli("unlock", "save", "a1", "2750", "1", "0"))
        self.assertTrue(st_a1["ok"])
        self.assertEqual(st_a1["state"]["active_mode"], "a1")
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "1")
        self.assertEqual(self.vot_val("GAUGE_SHUTDOWN_VOLTAGE"), "2750")
        self.assertEqual(self.vot_active("GAUGE_TERM_VOLTAGE"), "0")
        self.assertTrue(st_a1["state"]["policy_applied"])
        mode = stat.S_IMODE(os.stat(vot / "GAUGE_SHUTDOWN_VOLTAGE/force_active").st_mode)
        self.assertEqual(mode, 0o444)

        # 3. Mode A2: locks all 4 votables to 0-cycle factory 2750/2900; low voltage blocks restore cleanly
        st_a2 = json.loads(self.cli("unlock", "save", "a2", "-", "1", "0"))
        self.assertTrue(st_a2["ok"])
        self.assertEqual(st_a2["state"]["active_mode"], "a2")
        self.assertEqual(self.vot_val("GAUGE_TERM_VOLTAGE"), "2900")
        write_text(self.fake.sys / "class/power_supply/battery/voltage_now", "3050000\n")
        r_low = subprocess.run([self.bin, "unlock", "restore"], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(r_low.returncode, 1)
        j_low = json.loads(r_low.stdout)
        self.assertEqual(j_low["code"], "restore_blocked")
        self.assertEqual(self.vot_active("GAUGE_TERM_VOLTAGE"), "1")

        # 4. Safe voltage restores cleanly (and restores policy XML backup)
        write_text(self.fake.sys / "class/power_supply/battery/voltage_now", "4150000\n")
        st_rst = json.loads(self.cli("unlock", "restore"))
        self.assertEqual(st_rst["state"]["active_mode"], "factory")
        self.assertFalse(st_rst["state"]["policy_applied"])
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "0")
        self.assertEqual(self.vot_active("GAUGE_TERM_VOLTAGE"), "0")

        # 5. SIGKILL during Mode A1 -> `op15chg journal-restore` clears 0444 voltage votables cleanly
        self.cli("unlock", "save", "a1", "2800", "0", "0")
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "1")
        self.proc.kill()
        self.proc.wait()
        self.proc = None
        out_jr = self.cli("journal-restore")
        self.assertIn("restored=", out_jr)
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "0")
        self.assertEqual(self.vot_active("TARGET_SHUTDOWN_VOLTAGE"), "0")

        # 6. External uvctl module conflict fails closed with explicit blocked_reason
        (mod_root / "uvctl").mkdir(parents=True, exist_ok=True)
        self.start_daemon()
        st_conf = json.loads(self.cli("unlock", "status"))
        self.assertFalse(st_conf["device"]["supported"])
        self.assertEqual(st_conf["device"]["conflict_module"], "module:uvctl")
        r_blk = subprocess.run([self.bin, "unlock", "save", "a1", "2750", "0", "0"], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(r_blk.returncode, 1)
        self.assertIn("冲突", json.loads(r_blk.stdout)["error"])

    def test_26_op15_unlock_mode_b_uvctl_ko_lowvolt_guard_and_degrade(self):
        """OnePlus 15 Mode B: ADSP QBG gate, graceful degrade when uvctl.ko unavailable, derived T=2600mV write, low-volt exit guard, and clean restore."""
        import json
        vot = self.fake.proc / "oplus-votable"
        for name, st_txt in (
            ("GAUGE_SHUTDOWN_VOLTAGE", "GAUGE_SHUTDOWN_VOLTAGE: SUPER_ENDURANCE_MODE_VOTER: en=1 v=2900\nGAUGE_SHUTDOWN_VOLTAGE: effective=SUPER_ENDURANCE_MODE_VOTER type=Max v=2900\n"),
            ("TARGET_SHUTDOWN_VOLTAGE", "TARGET_SHUTDOWN_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2750\n"),
            ("GAUGE_TERM_VOLTAGE", "GAUGE_TERM_VOLTAGE: DEEP_COUNT_VOTER: en=1 v=2900\nGAUGE_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2900\n"),
            ("TARGET_TERM_VOLTAGE", "TARGET_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2900\n"),
        ):
            write_text(vot / name / "force_active", "0\n", mode=0o444)
            write_text(vot / name / "force_val", "0\n", mode=0o644)
            write_text(vot / name / "status", st_txt)

        ob = self.fake.sys / "class/oplus_chg/battery"
        oc_virt = self.fake.sys / "devices/virtual/oplus_chg/common"
        write_text(ob / "battery_type", "silicon_1\n")
        write_text(ob / "vbat_uv", "2900\n")
        write_text(ob / "battery_cc", "306\n")
        write_text(oc_virt / "deep_dischg_counts", "52\n")
        write_text(oc_virt / "deep_dischg_count_cali", "0\n")

        ddrc = self.fake.sys / "firmware/devicetree/base/soc/oplus,mms_gauge/ddrc_strategy"
        (ddrc / "strategy_ratio_range_min").mkdir(parents=True, exist_ok=True)
        write_u32_be(ddrc.parent / "deep_spec,uv_thr", [2750])
        write_u32_be(ddrc / "oplus,ratio_range", [20, 30, 50, 70, 90])
        (ddrc / "oplus,temp_range").write_bytes(b"".join(struct.pack(">i", x) for x in (-100, 0, 100, 200, 350)))
        write_u32_be(ddrc / "strategy_ratio_range_min/strategy_temp_4", [0, 2750, 2900, 0])
        (self.fake.sys / "firmware/devicetree/base/soc/pmic-glink/battery-charger/oplus,adsp_gauge").mkdir(parents=True, exist_ok=True)

        mod_root = self.tmp / "adb_modules"
        mod_root.mkdir(parents=True, exist_ok=True)
        self.env["OP15CHG_UNLOCK_MODEL"] = "PLK110"
        self.env["OP15CHG_UNLOCK_DRY_RUN"] = "1"
        self.env["OP15CHG_MODULES_ROOT"] = str(mod_root)

        self.start_daemon()
        # 1. Without loaded uvctl.ko -> Mode B gracefully degrades to Mode A1 with explicit degraded_reason
        st_deg = json.loads(self.cli("unlock", "save", "b", "2750", "0", "0"))
        self.assertTrue(st_deg["ok"])
        self.assertEqual(st_deg["state"]["active_mode"], "a1")
        self.assertNotEqual(st_deg["state"]["degraded_reason"], "")
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "1")

        # 2. Simulate loaded standalone uvctl.ko -> Mode B engages cleanly, clears user force_active, writes derived T=2600mV
        uk = self.fake.sys / "module/uvctl/parameters"
        for pname, pval in (("uv_base_mv", "2900\n"), ("uv_target_mv", "2750\n"), ("uv_term_mv", "2600\n"),
                            ("resume", "0\n"), ("uv_apply", "1\n"), ("adsp_read", "2900\n"), ("adsp_write", "0\n")):
            write_text(uk / pname, pval)
        st_b = json.loads(self.cli("unlock", "save", "b", "2750", "0", "0"))
        self.assertTrue(st_b["ok"])
        self.assertEqual(st_b["state"]["active_mode"], "b")
        self.assertTrue(st_b["state"]["ko_loaded"])
        self.assertTrue(st_b["state"]["hw_dirty"])
        self.assertEqual(st_b["state"]["hw_orig_mv"], 2900)
        self.assertEqual(st_b["state"]["hw_written_mv"], 2600)
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "0")
        self.assertEqual(read_text(uk / "resume"), "1")
        self.assertEqual(read_text(uk / "adsp_write"), "2600")

        # 3. Low battery voltage (2920mV < 2900+50) blocks both Mode B->A1 switch AND unlock restore without corrupting config
        write_text(self.fake.sys / "class/power_supply/battery/voltage_now", "2920000\n")
        r_sw = subprocess.run([self.bin, "unlock", "save", "a1", "2750", "0", "0"], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(r_sw.returncode, 1)
        self.assertFalse(json.loads(r_sw.stdout)["ok"])
        r_rst = subprocess.run([self.bin, "unlock", "restore"], env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(r_rst.returncode, 1)
        self.assertEqual(json.loads(r_rst.stdout)["code"], "restore_blocked")
        self.assertTrue(json.loads(self.cli("unlock", "status"))["state"]["hw_dirty"])

        # 4. Charge to safe 4100mV -> Mode B->A1 writes back 2900mV, disables resume=0, establishes Mode A1 guard
        write_text(self.fake.sys / "class/power_supply/battery/voltage_now", "4100000\n")
        st_a1 = json.loads(self.cli("unlock", "save", "a1", "2750", "0", "0"))
        self.assertEqual(st_a1["state"]["active_mode"], "a1")
        self.assertFalse(st_a1["state"]["hw_dirty"])
        self.assertEqual(read_text(uk / "resume"), "0")
        self.assertEqual(read_text(uk / "adsp_write"), "2900")
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "1")

        # 5. Final restore clears everything
        st_end = json.loads(self.cli("unlock", "restore"))
        self.assertEqual(st_end["state"]["active_mode"], "factory")
        self.assertEqual(self.vot_active("GAUGE_SHUTDOWN_VOLTAGE"), "0")

    def test_27_real_soc_syncs_charging_telemetry_cvchg_and_chglog(self):
        """Enabling unlock real_soc switches plugged charging status, cvchg CV_ONLY/peak gates, and chglog CSV SOC from ui_soc to real chip_soc."""
        import json
        vot = self.fake.proc / "oplus-votable"
        for name, st_txt in (
            ("GAUGE_SHUTDOWN_VOLTAGE", "GAUGE_SHUTDOWN_VOLTAGE: SUPER_ENDURANCE_MODE_VOTER: en=1 v=2900\nGAUGE_SHUTDOWN_VOLTAGE: effective=SUPER_ENDURANCE_MODE_VOTER type=Max v=2900\n"),
            ("TARGET_SHUTDOWN_VOLTAGE", "TARGET_SHUTDOWN_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2750\n"),
            ("GAUGE_TERM_VOLTAGE", "GAUGE_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2900\n"),
            ("TARGET_TERM_VOLTAGE", "TARGET_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2900\n"),
        ):
            write_text(vot / name / "force_active", "0\n", mode=0o444)
            write_text(vot / name / "force_val", "0\n", mode=0o644)
            write_text(vot / name / "status", st_txt)

        ob = self.fake.sys / "class/oplus_chg/battery"
        oc_virt = self.fake.sys / "devices/virtual/oplus_chg/common"
        write_text(ob / "battery_type", "silicon_1\n")
        write_text(ob / "vbat_uv", "2900\n")
        write_text(ob / "chip_soc", "78\n")
        write_text(ob / "battery_cc", "306\n")
        write_text(oc_virt / "deep_dischg_counts", "52\n")
        write_text(oc_virt / "deep_dischg_count_cali", "0\n")

        ddrc = self.fake.sys / "firmware/devicetree/base/soc/oplus,mms_gauge/ddrc_strategy"
        (ddrc / "strategy_ratio_range_min").mkdir(parents=True, exist_ok=True)
        write_u32_be(ddrc.parent / "deep_spec,uv_thr", [2750])
        write_u32_be(ddrc / "oplus,ratio_range", [20, 30, 50, 70, 90])
        (ddrc / "oplus,temp_range").write_bytes(b"".join(struct.pack(">i", x) for x in (-100, 0, 100, 200, 350)))
        write_u32_be(ddrc / "strategy_ratio_range_min/strategy_temp_4", [0, 2750, 2900, 0])

        mod_root = self.tmp / "adb_modules"
        mod_root.mkdir(parents=True, exist_ok=True)
        self.env["OP15CHG_UNLOCK_MODEL"] = "PLK110"
        self.env["OP15CHG_UNLOCK_DRY_RUN"] = "1"
        self.env["OP15CHG_MODULES_ROOT"] = str(mod_root)

        # Simulate realistic gap: ui_soc=87% (>= SOC_CV_ONLY=85%), real chip_soc/batt_soc=78% (< 85%), vbat=4320mV (< setpoint)
        write_text(
            ob / "battery_log_content",
            "4320,-6200,87,78,360,360,1,15,9200,6400\n",
        )
        write_text(self.fake.sys / "class/power_supply/battery/capacity", "87\n")
        write_text(self.fake.sys / "class/power_supply/battery/temp", "360\n")
        write_text(self.fake.sys / "class/power_supply/usb/online", "1\n")

        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        st_ui = self.kv("status")
        # Before real_soc: uses ui_soc=87% -> cvchg enters cv_only because 87 >= 85
        self.assertEqual(st_ui["soc_src"], "ui_soc")
        self.assertEqual(st_ui["battery"], "87")
        self.assertEqual(st_ui["cvchg_phase"], "cv_only")

        # Turn ON real_soc (chip_soc) -> telemetry, cvchg phase, AND chglog CSV immediately switch to chip_soc=78%!
        u_on = json.loads(self.cli("unlock", "save", "a1", "2750", "0", "1"))
        self.assertTrue(u_on["ok"])
        self.cli("apply")
        time.sleep(1.3)
        st_real = self.kv("status")
        self.assertEqual(st_real["soc_src"], "chip_soc")
        self.assertEqual(st_real["battery"], "78")
        self.assertEqual(st_real["cvchg_phase"], "engaged", f"chip_soc=78% (<85) must stay in engaged fast-charge: {st_real}")
        self.assertIn("soc_src=chip_soc", self.cli("doctor"))

        # Verify chglog CSV records chip_soc=78 (not stale ui_soc=87)
        rd = self.cli("chglog", "read", "latest")
        self.assertIn("END_SOC=78", rd, f"chglog must record chip_soc=78 when real_soc is active:\n{rd}")

        # Disable unlock/real_soc -> switches cleanly back to ui_soc=87%
        json.loads(self.cli("unlock", "restore"))
        self.cli("apply")
        st_back = self.kv("status")
        self.assertEqual(st_back["soc_src"], "ui_soc")
        self.assertEqual(st_back["battery"], "87")

    def test_28_warm_stat_mismatch_blocks_fake_warm_hook_and_caps_temp_wall(self):
        """When cvchg.ko warm_stat reports 0 (probe unmatched), daemon must NOT falsely enable warm_hook and auto-caps effective thermal target to <=43.2C."""
        write_text(self.fake.sys / "module/cvchg/parameters/warm_stat", "0 0 0 0 0 0 0 0 0 0 0\n")
        self.start_daemon()
        self.cli("set", "cvchg_thermal_target", "480")
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        self.assertEqual(st0["cvchg_engaged"], "1")
        self.assertEqual(st0["cvchg_warm_ok"], "00")
        self.assertEqual(self.kparam("warm_hook"), "0")
        ceil0 = int(st0["cvchg_ceiling_ma"])

        # At 44.8C (below user 48.0C, but above 43.2C fallback wall + 1.5C!), ceiling MUST actively derate!
        self.fake.set_sample(vbat_mv=4250, ibat_ma=-6000, soc=55, temp01=448, online=1, chgtype=15, vbus_mv=9200)
        time.sleep(2.2)
        st1 = self.kv("status")
        self.assertLess(int(st1["cvchg_ceiling_ma"]), ceil0, f"expected 43.2C fallback cap to derate at 44.8C: {st1}")
        log_txt = (self.fake.data / "op15chg.log").read_text(encoding="utf-8")
        self.assertIn("探针未就绪", log_txt)

    def test_29_high_soc_rint_feedforward_and_soft_failsafe_no_910ma_cliff(self):
        """Reproduces real OP15 72% SOC engage: R_int feedforward bounds target (~6950mA, never rushes 10900mA), FAILSAFE hit 1 softens to >=2000mA (no 910mA cliff) & logs PROTECT_HITS."""
        oc = self.fake.sys / "class/oplus_chg/common"
        write_text(oc / "adapter_power", "120000\n")
        write_text(oc / "cpa_power", "120000\n")
        self.fake.set_sample(vbat_mv=4239, ibat_ma=-1436, soc=72, temp01=310, online=1, chgtype=15, vbus_mv=9100)
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        time.sleep(1.3)
        st0 = self.kv("status")
        self.assertEqual(st0["cvchg_engaged"], "1")
        # Must be bounded by R_int feedforward (~6979mA), NOT blindly rocketed to 10900mA!
        self.assertLessEqual(int(st0["cvchg_target_ma"]), 7200, f"R_int feedforward must prevent 10900mA blind rush at 72% SOC: {st0}")

        # Simulate soft over-voltage hit 1 (4555mV >= failsafe=4550, < instant_fs=4575) -> tiered 70% soft drop (>=2000mA, NOT 910mA cliff!)
        self.fake.set_sample(vbat_mv=4555, ibat_ma=-6400, soc=73, temp01=320, online=1, chgtype=15, vbus_mv=9150)
        self.cli("apply")
        time.sleep(0.2)
        st_fs1 = self.kv("status")
        self.assertNotEqual(st_fs1["cvchg_phase"], "failsafe")
        self.assertGreaterEqual(int(st_fs1["cvchg_target_ma"]), 2000, f"hit 1 must NOT cliff-drop to 910mA: {st_fs1}")
        self.assertLess(int(st_fs1["cvchg_target_ma"]), 5000)

        # Verify chglog captured FAILSAFE_SOFT and counts PROTECT_HITS >= 1
        time.sleep(0.4)
        rd = self.cli("chglog", "read", "latest")
        self.assertIn("FAILSAFE_SOFT", rd)
        kv_rd = dict(l.split("=", 1) for l in rd.split("---BEGIN---")[0].splitlines() if "=" in l)
        self.assertGreaterEqual(int(kv_rd["PROTECT_HITS"]), 1)

    def test_30_aux_thermal_btb_usb_board_guard_smoothly_caps_current(self):
        """Hot BTB/USB/board thermal zones smoothly lower ceiling even while battery temp stays cool, and restore cleanly on cooling."""
        oc = self.fake.sys / "class/oplus_chg/common"
        write_text(oc / "adapter_power", "120000\n")
        write_text(oc / "cpa_power", "120000\n")
        btb = self.fake.sys / "class/thermal/thermal_zone84"
        usb = self.fake.sys / "class/thermal/thermal_zone92"
        write_text(btb / "type", "svooc_mos_btb_usr\n")
        write_text(btb / "temp", "36000\n")
        write_text(usb / "type", "usb_therm\n")
        write_text(usb / "temp", "36000\n")
        self.fake.set_sample(vbat_mv=4020, ibat_ma=-6000, soc=35, temp01=350, online=1, chgtype=15, vbus_mv=9200)
        self.start_daemon()
        self.cli("set", "cvchg_enable", "1")
        st0 = self.kv("status")
        self.assertEqual(int(st0["cvchg_aux_cap_ma"]), 10900)

        # Heat BTB MOS to 62.0C (between 58C..64C -> ~56% cap) while battery stays cool at 35.0C
        write_text(btb / "temp", "62000\n")
        time.sleep(1.3)
        self.cli("apply")
        st_hot = self.kv("status")
        self.assertLess(int(st_hot["cvchg_aux_cap_ma"]), 7000, f"hot BTB must reduce aux_cap_ma: {st_hot}")
        self.assertLessEqual(int(st_hot["cvchg_ceiling_ma"]), int(st_hot["cvchg_aux_cap_ma"]))

        # Cool BTB back to 42.0C -> aux_cap_ma restores to full 10900mA
        write_text(btb / "temp", "42000\n")
        time.sleep(1.3)
        self.cli("apply")
        st_cool = self.kv("status")
        self.assertEqual(int(st_cool["cvchg_aux_cap_ma"]), 10900)

    def test_31_op15_4550mv_9v1_voltage_and_10900ma_third_ufcs_current_caps(self):
        """Enforces OP15 official <=4.55V (9.10V pack) & DTBO current caps: rejects >4535mV/>10900mA, instant-latches at 4560mV, and guards 3rd-party UFCS <=5000mA (<5400mA ibat_over_third)."""
        dt = self.fake.sys / "firmware/devicetree/base/soc"
        write_u32_be(dt / "oplus,ufcs_charge/oplus,ufcs_ibat_over_oplus", [12300])
        write_u32_be(dt / "oplus,ufcs_charge/oplus,ufcs_ibat_over_third", [5400])
        write_u32_be(dt / "oplus,pps_charge/oplus,pps_ibat_over_oplus", [6400])

        self.start_daemon()
        # 1. Manual config above OP15 4.55V envelope or 10900mA DT ceiling is rejected
        for k, bad_v in (("cvchg_setpoint", "4550"), ("cvchg_setpoint", "4580"),
                         ("cvchg_pps_setpoint", "4540"), ("cvchg_cap_max", "12000"), ("cvchg_cap_max", "13700")):
            r = subprocess.run([self.bin, "set", k, bad_v], env=self.env, capture_output=True, text=True, timeout=5)
            self.assertNotEqual(r.returncode, 0, f"{k}={bad_v} should be rejected")
            self.assertIn("err=bad_value", r.stdout)

        # 2. Third-party 55W UFCS charger (ADAPTER_IMAX=5400mA) is safely bounded <=5000mA (<5400mA ibat_over_third)
        oc = self.fake.sys / "class/oplus_chg/common"
        write_text(oc / "adapter_power", "55000\n")
        write_text(oc / "cpa_power", "55000\n")
        write_text(self.fake.proc / "oplus-votable/UFCS_CURR/status", "UFCS_CURR: ADAPTER_IMAX_VOTER: en=1, v=5400\n")
        self.cli("set", "cvchg_enable", "1")
        st_3p = self.kv("status")
        self.assertEqual(st_3p["cvchg_engaged"], "1")
        self.assertEqual(st_3p["cvchg_failsafe_mv"], "4550")
        self.assertLessEqual(int(st_3p["cvchg_cap_ma"]), 5000)

        # 3. Single-cell 4560mV (9.12V pack, tightened from legacy 4575mV) triggers instant FAILSAFE CHG_DISABLE=1 in 1 tick
        self.fake.set_sample(vbat_mv=4560, ibat_ma=-2000, soc=90, temp01=370, online=1, chgtype=15, vbus_mv=9100)
        self.cli("apply")
        st_inst = self.kv("status")
        self.assertEqual(st_inst["cvchg_phase"], "failsafe", f"4560mV must instant-latch FAILSAFE: {st_inst}")
        self.assertEqual(self.vot_active("CHG_DISABLE"), "1")


if __name__ == "__main__":
    unittest.main(verbosity=2)
