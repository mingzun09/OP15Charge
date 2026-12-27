#!/system/bin/sh
# OP15Charge 生命周期唯一入口（开机 / CLI / WebUI）。硬件还原由 Rust 守护进程负责。
MODDIR=$(CDPATH= cd "${0%/*}" 2>/dev/null && pwd -P) || exit 1
DATA=${OP15CHG_DATA:-/data/adb/op15_charge}
BIN="$MODDIR/bin"
STOP="$DATA/stop"
SUPPID="$DATA/supervisor.pid"
PATH="${PATH:-/system/bin}:/system/bin:/system/xbin:/vendor/bin:/data/adb/ksu/bin:/data/adb/ap/bin:/data/adb/magisk"
export PATH OP15CHG_DATA="$DATA" OP15CHG_MODDIR="$MODDIR" OP15CHG_WEBROOT="$MODDIR/webroot"
mkdir -p "$DATA" 2>/dev/null || exit 1

log() { echo "$(date '+%m-%d %H:%M:%S') supervisor: $*" >> "$DATA/op15chg.log"; }
boot_id() {
  cat "${OP15CHG_PROC_ROOT:-/proc}/sys/kernel/random/boot_id" 2>/dev/null | head -n 1
}
read_pid() {
  p=$(cat "$1" 2>/dev/null)
  case "$p" in ''|*[!0-9]*|0|1) return 1 ;; esac
  printf '%s' "$p"
}
pid_is() {
  case "$1" in ''|*[!0-9]*|0|1) return 1 ;; esac
  if [ -x "$BIN/op15chg" ]; then
    "$BIN/op15chg" _pid-is "$1" "$2" "$MODDIR"
    return $?
  fi
  kill -0 "$1" 2>/dev/null || return 1
  if [ "$2" = "daemon" ]; then
    exe=$(readlink "/proc/$1/exe" 2>/dev/null)
    case "$exe" in
      "$BIN/op15chg"|"$BIN/op15chg (deleted)"|*/op15_charge/bin/op15chg|*/op15_charge/bin/op15chg" (deleted)") return 0 ;;
    esac
  elif [ "$2" = "supervisor" ]; then
    grep -a -q -- '--supervise' "/proc/$1/cmdline" 2>/dev/null && return 0
  fi
  return 1
}
should_stop() {
  [ -e "$STOP" ] || [ -e "$MODDIR/disable" ] || [ -e "$MODDIR/remove" ] || [ ! -x "$BIN/op15chg" ]
}
wait_dead() {
  n=0
  while pid_is "$1" "$2"; do
    [ "$n" -ge 10 ] && return 1
    sleep 1
    n=$((n + 1))
  done
  return 0
}
wait_lock_free() {
  [ -x "$BIN/op15chg" ] || return 0
  lockf="$1"
  [ -e "$lockf" ] || return 0
  w=0
  while [ "$w" -lt 30 ]; do
    "$BIN/op15chg" _lock -n "$lockf" true >/dev/null 2>&1
    rc=$?
    [ "$rc" != "75" ] && return 0
    sleep 0.1 2>/dev/null || { sleep 1; w=$((w + 9)); }
    w=$((w + 1))
  done
  return 1
}
clear_stale_boot_stop() {
  [ -e "$STOP" ] || return 0
  if [ -e "$MODDIR/disable" ] || [ -e "$MODDIR/remove" ]; then
    return 0
  fi
  sid=$(cat "$STOP" 2>/dev/null | head -n 1)
  cur=$(boot_id)
  if [ -z "$sid" ] || [ -z "$cur" ] || [ "$sid" != "$cur" ]; then
    rm -f "$STOP" 2>/dev/null
    log "cleared stale stop marker from previous boot/install"
  fi
}
stop_all() {
  bid=$(boot_id)
  if [ -n "$bid" ]; then
    printf '%s\n' "$bid" > "$STOP" || return 1
  else
    : > "$STOP" || return 1
  fi
  sup=$(read_pid "$SUPPID")
  pid_is "$sup" supervisor && kill "$sup" 2>/dev/null
  daemon=$(read_pid "$DATA/op15chg-daemon.pid")
  pid_is "$daemon" daemon && kill "$daemon" 2>/dev/null
  if ! wait_dead "$daemon" daemon; then
    log "daemon did not exit after SIGTERM; forcing stop"
    pid_is "$daemon" daemon && kill -9 "$daemon" 2>/dev/null
    "$BIN/op15chg" journal-restore >/dev/null 2>&1
  fi
  if ! wait_dead "$sup" supervisor; then
    pid_is "$sup" supervisor && kill -9 "$sup" 2>/dev/null
  fi
  if pid_is "$daemon" daemon || pid_is "$sup" supervisor; then
    log "stop failed: process still alive"
    return 1
  fi
  wait_lock_free "$DATA/.supervisor.lock" || log "warning: .supervisor.lock still busy after stop"
  wait_lock_free "$DATA/.daemon.lock" || log "warning: .daemon.lock still busy after stop"
  rm -f "$SUPPID" "$DATA/op15chg-daemon.pid" "$DATA/control.sock"
  return 0
}
wait_boot() {
  command -v getprop >/dev/null 2>&1 || return 0
  i=0
  while [ "$(getprop sys.boot_completed 2>/dev/null)" != "1" ] && [ "$i" -lt 90 ]; do
    should_stop && return 1
    sleep 2
    i=$((i + 1))
  done
  return 0
}
supervise() {
  if [ "${_OP15CHG_SUP_LOCKED:-}" != "1" ]; then
    [ -x "$BIN/op15chg" ] || { log "missing op15chg binary for supervision lock"; return 1; }
    shell=$(readlink "/proc/$$/exe" 2>/dev/null)
    case "$shell" in
      */busybox)
        if [ -x "$shell" ]; then
          _OP15CHG_SUP_LOCKED=1 "$BIN/op15chg" _lock -n "$DATA/.supervisor.lock" "$shell" sh "$MODDIR/service.sh" --supervise
        else
          _OP15CHG_SUP_LOCKED=1 "$BIN/op15chg" _lock -n "$DATA/.supervisor.lock" sh "$MODDIR/service.sh" --supervise
        fi
        ;;
      *)
        if [ -x /system/bin/sh ]; then
          _OP15CHG_SUP_LOCKED=1 "$BIN/op15chg" _lock -n "$DATA/.supervisor.lock" /system/bin/sh "$MODDIR/service.sh" --supervise
        else
          _OP15CHG_SUP_LOCKED=1 "$BIN/op15chg" _lock -n "$DATA/.supervisor.lock" sh "$MODDIR/service.sh" --supervise
        fi
        ;;
    esac
    rc=$?
    [ "$rc" = "75" ] && return 0
    return "$rc"
  fi
  should_stop && return 0
  echo $$ > "$SUPPID" || return 1
  child=
  cleanup() {
    trap '' TERM INT HUP
    if pid_is "$child" daemon; then
      kill "$child" 2>/dev/null
      if ! wait_dead "$child" daemon; then
        pid_is "$child" daemon && kill -9 "$child" 2>/dev/null
        "$BIN/op15chg" journal-restore >/dev/null 2>&1
      fi
    fi
    [ -n "$child" ] && wait "$child" 2>/dev/null
    [ "$(cat "$SUPPID" 2>/dev/null)" = "$$" ] && rm -f "$SUPPID"
  }
  # 监督进程必须忽略 SIGHUP，防止 KSU WebUI/shell 断开时误杀守护进程
  trap '' HUP
  trap 'exit 0' TERM INT
  trap cleanup EXIT
  log "supervisor started (pid=$$)"
  wait_boot || return 0
  tries=0
  while [ "$tries" -lt 30 ]; do
    should_stop && return 0
    [ -d "${OP15CHG_SYS_ROOT:-/sys}/class/power_supply/battery" ] && break
    sleep 1
    tries=$((tries + 1))
  done
  delay=2
  while ! should_stop; do
    start_ts=$(date +%s 2>/dev/null || echo 0)
    "$BIN/op15chg" run >/dev/null 2>&1 &
    child=$!
    wait "$child"
    rc=$?
    child=
    if [ "$rc" != "3" ]; then
      "$BIN/op15chg" journal-restore >/dev/null 2>&1
    fi
    should_stop && break
    if [ "$rc" = "3" ]; then
      log "another daemon owns the lock; not supervising a second one"
      break
    fi
    end_ts=$(date +%s 2>/dev/null || echo 0)
    if [ "$start_ts" -gt 0 ] 2>/dev/null && [ $((end_ts - start_ts)) -ge 60 ]; then
      delay=2
    fi
    log "daemon exited rc=$rc; retry in ${delay}s"
    remaining=$delay
    while [ "$remaining" -gt 0 ] && ! should_stop; do
      sleep 1
      remaining=$((remaining - 1))
    done
    [ "$delay" -lt 60 ] && delay=$((delay * 2))
    [ "$delay" -gt 60 ] && delay=60
  done
}
enable_in_config() {
  if [ -x "$BIN/op15chg" ] && [ -f "$DATA/config.ini" ]; then
    if grep -Eq '^[[:space:]]*enable[[:space:]]*=[[:space:]]*0([[:space:]]|#|$)' "$DATA/config.ini"; then
      OP15CHG_DATA="$DATA" OP15CHG_MODDIR="$MODDIR" "$BIN/op15chg" set enable 1 >/dev/null 2>&1 || true
    fi
  fi
}
start_supervisor() {
  if should_stop; then
    [ -e "$STOP" ] && log "skip start: stop marker present"
    return 0
  fi
  shell=$(readlink "/proc/$$/exe" 2>/dev/null)
  case "$shell" in
    */busybox)
      if [ -x "$shell" ]; then
        set -- "$shell" sh "$MODDIR/service.sh" --supervise
      else
        set -- sh "$MODDIR/service.sh" --supervise
      fi
      ;;
    *)
      if [ -x /system/bin/sh ]; then
        set -- /system/bin/sh "$MODDIR/service.sh" --supervise
      else
        set -- sh "$MODDIR/service.sh" --supervise
      fi
      ;;
  esac
  # 使用内建 _detach（双 fork + setsid + 关冗余 FD + 逃逸 Android 应用 cgroup + oom=-1000），
  # 彻底避免清除 KSU/APatch 管理器后台时连带被 cgroup.kill 误杀
  if [ -x "$BIN/op15chg" ]; then
    _OP15CHG_CTRL_LOCKED= _OP15CHG_SUP_LOCKED= "$BIN/op15chg" _detach "$@"
  elif command -v setsid >/dev/null 2>&1; then
    _OP15CHG_CTRL_LOCKED= _OP15CHG_SUP_LOCKED= setsid "$@" </dev/null >/dev/null 2>&1 &
  else
    _OP15CHG_CTRL_LOCKED= _OP15CHG_SUP_LOCKED= "$@" </dev/null >/dev/null 2>&1 &
  fi
}
case "${1:-boot}" in
  start|stop|restart)
    if [ "${_OP15CHG_CTRL_LOCKED:-}" != "1" ]; then
      if [ -x "$BIN/op15chg" ]; then
        export _OP15CHG_CTRL_LOCKED=1
        shell=$(readlink "/proc/$$/exe" 2>/dev/null)
        case "$shell" in
          */busybox)
            if [ -x "$shell" ]; then
              exec "$BIN/op15chg" _lock "$DATA/.control.lock" "$shell" sh "$MODDIR/service.sh" "$@"
            fi
            ;;
        esac
        if [ -x /system/bin/sh ]; then
          exec "$BIN/op15chg" _lock "$DATA/.control.lock" /system/bin/sh "$MODDIR/service.sh" "$@"
        else
          exec "$BIN/op15chg" _lock "$DATA/.control.lock" sh "$MODDIR/service.sh" "$@"
        fi
      fi
    fi
    ;;
esac
check_not_disabled() {
  if [ -e "$MODDIR/disable" ] || [ -e "$MODDIR/remove" ]; then
    echo "! module is disabled or pending removal ($MODDIR); enable in manager first" >&2
    return 1
  fi
  return 0
}
case "${1:-boot}" in
  stop) stop_all ;;
  restart) check_not_disabled && stop_all && enable_in_config && rm -f "$STOP" && start_supervisor ;;
  start) check_not_disabled && enable_in_config && rm -f "$STOP" && start_supervisor ;;
  boot) clear_stale_boot_stop; start_supervisor ;;
  ensure) start_supervisor ;;
  --supervise) supervise ;;
  *) echo "usage: service.sh [start|stop|restart|ensure]" >&2; exit 2 ;;
esac
