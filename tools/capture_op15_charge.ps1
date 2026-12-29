# ============================================================================
#  OP15Charge · 一加 15 充电全链路一次性只读采集与打包脚本（Windows PowerShell）
#  全程 100% 只读查询（cat/getprop/dmesg/od/ps），不修改任何节点或分区。
#  用法：
#    .\tools\capture_op15_charge.ps1 -DurationSec 1800 -IntervalSec 1
# ============================================================================
param(
    [int]$DurationSec = 120,
    [int]$IntervalSec = 1,
    [string]$OutDir = "$PSScriptRoot\..\captures"
)

$ErrorActionPreference = 'Stop'
if ($IntervalSec -lt 1) { $IntervalSec = 1 }
if ($DurationSec -lt 10) { $DurationSec = 10 }

$ts = Get-Date -Format "yyyyMMdd_HHmmss"
$stage = Join-Path $OutDir "op15_cap_$ts"
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Write-Output "[1/4] 检查 ADB 连接（仅只读）..."
adb devices -l
if ($LASTEXITCODE -ne 0) { throw "adb devices failed" }

$remoteScript = @"
set -u
OUT=/data/local/tmp/op15_cap_$ts
rm -rf "`$OUT"
mkdir -p "`$OUT"

{
  echo "=== PROPS ==="
  for k in ro.product.model ro.product.device ro.build.display.id ro.build.version.release ro.build.version.sdk ro.build.version.oplusrom ro.boot.verifiedbootstate ro.boot.vbmeta.device_state ro.board.platform; do
    echo "`$k=`$(getprop `$k)"
  done
  echo "=== UNAME ==="; uname -a
  echo "=== MODULES ==="; cat /proc/modules
  echo "=== PS ==="; ps -ef
} > "`$OUT/01_identity_env.txt" 2>&1

{
  for m in cvchg uvctl oplus_chg_v2; do
    echo "=== /sys/module/`$m/parameters ==="
    for p in /sys/module/`$m/parameters/*; do
      [ -r "`$p" ] && echo "`$(basename `$p)=`$(cat "`$p" 2>/dev/null | tr '\n' ' ')"
    done
  done
  echo "=== OP15CHG DOCTOR ==="
  /data/adb/modules/op15_charge/bin/op15chg doctor 2>/dev/null
  echo "=== OP15CHG STATUS ==="
  /data/adb/modules/op15_charge/bin/op15chg status 2>/dev/null
} > "`$OUT/02_modules_and_op15chg.txt" 2>&1

mkdir -p "`$OUT/op15_charge"
for f in config.ini state unlock.state op15chg.log unlock.log .restore.journal; do
  [ -f "/data/adb/op15_charge/`$f" ] && cp "/data/adb/op15_charge/`$f" "`$OUT/op15_charge/" 2>/dev/null
done
[ -d /data/adb/op15_charge/chglogs ] && cp -r /data/adb/op15_charge/chglogs "`$OUT/op15_charge/" 2>/dev/null
[ -f /odm/etc/horae/horae_target.conf ] && cp /odm/etc/horae/horae_target.conf "`$OUT/" 2>/dev/null
[ -f /odm/etc/charge.cfg ] && cp /odm/etc/charge.cfg "`$OUT/" 2>/dev/null
cat /sys/class/oplus_chg/battery/battery_log_head > "`$OUT/03_battery_log_head.txt" 2>/dev/null

{
  for d in /sys/firmware/devicetree/base/soc/oplus,ufcs_charge /sys/firmware/devicetree/base/soc/oplus,pps_charge /sys/firmware/devicetree/base/soc/oplus,comm; do
    echo "=== DT `$d ==="
    for f in "`$d"/*; do
      [ -f "`$f" ] || continue
      sz=`$(wc -c < "`$f" 2>/dev/null)
      [ "`$sz" -le 256 ] && echo "`$(basename `$f) (`$sz): `$(od -An -tx1 -w64 "`$f" | tr '\n' ' ')"
    done
  done
} > "`$OUT/04_dtbo_specs.txt" 2>&1

tz_of() {
  for z in /sys/class/thermal/thermal_zone*; do
    [ "`$(cat "`$z/type" 2>/dev/null)" = "`$1" ] && { echo "`$z/temp"; return; }
  done
}
TZ_BATT=`$(tz_of battery)
TZ_SBACK=`$(tz_of shell_back)
TZ_SFRONT=`$(tz_of shell_front)
TZ_SFRAME=`$(tz_of shell_frame)
TZ_BOARD=`$(tz_of board_temp)
TZ_BTB=`$(tz_of svooc_mos_btb_usr)
TZ_PMIC=`$(tz_of pmih010x_tz)
TZ_PMICL=`$(tz_of pmih010x_lite_tz)
TZ_USB=`$(tz_of usb_therm)

CSV="`$OUT/05_timeseries.csv"
echo "epoch_s,uptime_s,chip_soc,cap_soc,vbat_uv,ibat_ma,usb_online,usb_vbus_uv,usb_ibus_ua,adapter_mw,cpa_mw,plc,cool_down,ai_cv_curve,t_batt,t_sback,t_sfront,t_sframe,t_board,t_btb,t_pmic,t_pmicl,t_usb,bright,cpu0_khz,cpu6_khz,load1,blog_content" > "`$CSV"

VOT_LOG="`$OUT/06_votables_snapshots.txt"
dump_vots() {
  echo "=== VOT SNAP `$(date '+%H:%M:%S') uptime=`$(cut -d' ' -f1 /proc/uptime) ===" >> "`$VOT_LOG"
  for v in UFCS_CURR PPS_CURR VOOC_CURR WIRED_FCC WIRED_ICL COOL_DOWN FV_MAX GAUGE_UPDATE UFCS_DISABLE UFCS_NOT_ALLOW PPS_DISABLE PPS_NOT_ALLOW CHG_DISABLE GAUGE_SHUTDOWN_VOLTAGE GAUGE_TERM_VOLTAGE; do
    [ -r "/proc/oplus-votable/`$v/status" ] && { echo "--- `$v ---" >> "`$VOT_LOG"; cat "/proc/oplus-votable/`$v/status" >> "`$VOT_LOG"; }
  done
}

rd() { [ -n "`$1" ] && [ -r "`$1" ] && cat "`$1" 2>/dev/null | tr '\n,' ' ;' | sed 's/ *$//' || echo ""; }

i=0
while [ "`$i" -lt $DurationSec ]; do
  [ `$((i % 10)) -eq 0 ] && dump_vots
  ep=`$(date +%s)
  up=`$(cut -d' ' -f1 /proc/uptime)
  bl=`$(cat /sys/class/oplus_chg/battery/battery_log_content 2>/dev/null | tr '\n' ' ' | sed 's/,/|/g')
  echo "`$ep,`$up,`$(rd /sys/class/oplus_chg/battery/chip_soc),`$(rd /sys/class/power_supply/battery/capacity),`$(rd /sys/class/power_supply/battery/voltage_now),`$(rd /sys/class/power_supply/battery/current_now),`$(rd /sys/class/power_supply/usb/online),`$(rd /sys/class/power_supply/usb/voltage_now),`$(rd /sys/class/power_supply/usb/current_now),`$(rd /sys/class/oplus_chg/common/adapter_power),`$(rd /sys/class/oplus_chg/common/cpa_power),`$(rd /sys/class/oplus_chg/common/plc),`$(rd /sys/class/oplus_chg/battery/cool_down),`$(rd /sys/class/oplus_chg/battery/ai_cv_curve),`$(rd "`$TZ_BATT"),`$(rd "`$TZ_SBACK"),`$(rd "`$TZ_SFRONT"),`$(rd "`$TZ_SFRAME"),`$(rd "`$TZ_BOARD"),`$(rd "`$TZ_BTB"),`$(rd "`$TZ_PMIC"),`$(rd "`$TZ_PMICL"),`$(rd "`$TZ_USB"),`$(rd /sys/class/backlight/panel0-backlight/brightness),`$(rd /sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq),`$(rd /sys/devices/system/cpu/cpufreq/policy6/scaling_cur_freq),`$(cut -d' ' -f1 /proc/loadavg),`$bl" >> "`$CSV"
  i=`$((i + $IntervalSec))
  sleep $IntervalSec
done
dump_vots

dmesg > "`$OUT/07_dmesg_full.txt" 2>&1
tar -czf "/data/local/tmp/op15_cap_$ts.tar.gz" -C /data/local/tmp "op15_cap_$ts"
rm -rf "`$OUT"
ls -lh "/data/local/tmp/op15_cap_$ts.tar.gz"
"@

Write-Output "[2/4] 开始执行 $DurationSec 秒只读采样（间隔 ${IntervalSec}s）..."
$b64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes(($remoteScript -replace "`r`n", "`n")))
adb shell "su -c 'echo $b64 | base64 -d | sh'"
if ($LASTEXITCODE -ne 0) { throw "remote capture failed" }

Write-Output "[3/4] 拉回采集包并清理临时文件..."
$tarLocal = Join-Path $stage "op15_cap_$ts.tar.gz"
adb pull "/data/local/tmp/op15_cap_$ts.tar.gz" "$tarLocal"
adb shell "su -c 'rm -f /data/local/tmp/op15_cap_$ts.tar.gz'"

Write-Output "[4/4] 完成 -> $tarLocal"
