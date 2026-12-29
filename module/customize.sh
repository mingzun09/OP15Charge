#!/system/bin/sh
# 由管理器安装器 source 执行：结束时 return，不能 exit 调用方。
SKIPUNZIP=0
DATA=/data/adb/op15_charge

command -v ui_print >/dev/null 2>&1 || ui_print() { echo "$1"; }
if ! command -v abort >/dev/null 2>&1; then
  ui_print "! 缺少管理器 abort 函数，请从受支持的 ROOT 管理器安装"
  return 1 2>/dev/null || exit 1
fi
[ -n "${MODPATH:-}" ] || abort "MODPATH 为空，安装环境异常"
ui_print "- 一加15充电 OP15Charge v1.3.0"
ABI=$(getprop ro.product.cpu.abi 2>/dev/null)
SDK=$(getprop ro.build.version.sdk 2>/dev/null)
[ "$ABI" = "arm64-v8a" ] || abort "仅支持 arm64-v8a；当前 ABI: ${ABI:-unknown}"
case "$SDK" in
  35|36|37) ;;
  *) abort "仅支持 Android SDK 35–37；当前 SDK: ${SDK:-unknown}" ;;
esac

ROOT_ENV=unknown
if [ "${APATCH:-}" = "true" ]; then
  ROOT_ENV="APatch ${APATCH_VER:-unknown}"
elif [ "${KSU:-}" = "true" ]; then
  ROOT_ENV="KernelSU-compatible ${KSU_VER:-unknown}"
elif [ -n "${MAGISK_VER_CODE:-}" ]; then
  ROOT_ENV="Magisk ${MAGISK_VER:-unknown}"
fi
ui_print "- 安装环境: $ROOT_ENV / ABI=$ABI / SDK=$SDK"
ui_print "- 无需 system 挂载；可与调度类模块独立共存"

[ -f "$MODPATH/bin/op15chg" ] || abort "安装包缺少守护进程 bin/op15chg"
chmod 0755 "$MODPATH/bin/op15chg" "$MODPATH"/*.sh "$MODPATH"/bin/*.sh 2>/dev/null || abort "无法设置可执行权限"
[ -f "$MODPATH/bin/cvchg.ko" ] && chmod 0644 "$MODPATH/bin/cvchg.ko" 2>/dev/null
[ -f "$MODPATH/bin/uvctl.ko" ] && chmod 0644 "$MODPATH/bin/uvctl.ko" 2>/dev/null
V=$(OP15CHG_DATA="$MODPATH/.version-check" OP15CHG_MODDIR="$MODPATH" "$MODPATH/bin/op15chg" version 2>/dev/null)
RC=$?
rm -rf "$MODPATH/.version-check" 2>/dev/null
[ "$RC" = "0" ] && [ -n "$V" ] || abort "守护进程自检失败，不安装"
ui_print "- 守护进程可执行: $V"
[ -f "$MODPATH/etc/config.ini" ] || abort "安装包缺少默认配置: config.ini"

mkdir -p "$DATA" 2>/dev/null || abort "无法创建用户数据目录"
sh "$MODPATH/service.sh" stop || abort "旧进程未停止，保留现有配置并中止升级"
if [ ! -e "$DATA/config.ini" ]; then
  cp "$MODPATH/etc/config.ini" "$DATA/config.ini" || abort "无法初始化配置: config.ini"
  ui_print "- 初始化配置: config.ini"
fi

CONF="$DATA/config.ini"
has_key() {
  grep -Eq "^[[:space:]]*$1[[:space:]]*=" "$CONF"
}
if [ -f "$CONF" ]; then
  missing=""
  for kv in \
    enable=1 log_level=1 battery_cells=0 \
    cvchg_enable=0 cvchg_thermal_target=450 cvchg_max_temp=500 cvchg_resume_temp=480 \
    cvchg_setpoint=0 cvchg_pps_setpoint=0 cvchg_cap_max=0 cvchg_pps_cap_max=5000 \
    cvchg_derate_floor=910 cvchg_kmod_enable=1 cvchg_ladder_hook=1 cvchg_full_hook=0 \
    cvchg_warm_hook=1 cvchg_pdo_hook=1 cvchg_timer_reset=1 cvchg_peak_boost=0 \
    cvchg_ufcs_enable=1 cvchg_vooc_enable=1 cvchg_pps_enable=1 cvchg_bypass_buck=0 \
    cvchg_shell_inject=0 cvchg_shell_val=360 \
    charge_ctrl=0 charge_knee_soc=67 charge_temp_wall=50 charge_resume_temp=45 \
    charge_curve=36:100,38:88,40:78,42:66,44:55,50:50 \
    unlock_enable=0 unlock_mode=a1 unlock_target_mv=2750 unlock_no_super_ps=0 unlock_real_soc=0
  do
    k=${kv%%=*}
    has_key "$k" || missing="${missing}${kv}
"
  done
  if [ -n "$missing" ]; then
    {
      echo ""
      echo "# --- 自动补全缺失配置项 ---"
      printf '%s' "$missing"
    } >> "$CONF"
    ui_print "- 已无损补全缺失配置项"
  fi
fi

# 清理安装阶段停止旧进程时留下的停止标记与过期 uvctl.ko 防循环守卫
rm -f "$DATA/stop" "$DATA/.uvctl_insmod_pending" 2>/dev/null
[ -e "$DATA/op15chg.log" ] || touch "$DATA/op15chg.log" 2>/dev/null
ui_print "- 安装完成，重启后生效；也可运行 bin/ctl.sh start"
ui_print "- KernelSU/APatch: WebUI；Magisk: 操作按钮打开 127.0.0.1:7892"
# 不 exit：交还安装器完成清理
