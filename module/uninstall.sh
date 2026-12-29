#!/system/bin/sh
MODDIR=$(CDPATH= cd "${0%/*}" 2>/dev/null && pwd -P) || exit 1
DATA=${OP15CHG_DATA:-/data/adb/op15_charge}
# 1. 先停监督与守护进程（守护进程正常退出时会还原全部 votable 与钩子）
if ! sh "$MODDIR/service.sh" stop; then
  for pf in "$DATA/op15chg-daemon.pid" "$DATA/supervisor.pid"; do
    p=$(cat "$pf" 2>/dev/null)
    case "$p" in ''|*[!0-9]*|0|1) continue ;; esac
    kill -9 "$p" 2>/dev/null || true
  done
  sleep 1
fi
# 2. 兜底回放持久化还原日志（含 0444 oplus-votable）并还原解容策略与 chip_soc 绑定
[ -x "$MODDIR/bin/op15chg" ] && OP15CHG_DATA="$DATA" OP15CHG_MODDIR="$MODDIR" "$MODDIR/bin/op15chg" unlock-uninstall >/dev/null 2>&1
[ -x "$MODDIR/bin/op15chg" ] && OP15CHG_DATA="$DATA" OP15CHG_MODDIR="$MODDIR" "$MODDIR/bin/op15chg" journal-restore >/dev/null 2>&1
# 3. 卸载可逆内核辅助模块（cvchg.ko 与独立 uvctl.ko）
if grep -q '^cvchg ' /proc/modules 2>/dev/null; then
  rmmod cvchg 2>/dev/null || true
fi
if grep -q '^uvctl ' /proc/modules 2>/dev/null; then
  [ -w /sys/module/uvctl/parameters/resume ] && echo 0 > /sys/module/uvctl/parameters/resume 2>/dev/null || true
  rmmod uvctl 2>/dev/null || true
fi
# 4. 清理用户配置与运行数据目录（严格白名单前缀护栏）
case "$DATA" in
  ""|"/"|"/data"|"/data/"|"/data/adb"|"/data/adb/"|*..* ) ;;
  "/data/adb/op15_charge"|"/data/adb/op15_charge/"*|"/tmp/"*|"/data/local/tmp/"*)
    rm -rf "$DATA" 2>/dev/null || true
    ;;
esac
exit 0
