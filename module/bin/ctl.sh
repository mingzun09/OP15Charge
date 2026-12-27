#!/system/bin/sh
# OP15Charge 稳定 CLI / WebUI 入口
BINDIR=$(CDPATH= cd "${0%/*}" 2>/dev/null && pwd -P) || exit 1
MODDIR=${BINDIR%/*}
export OP15CHG_MODDIR="$MODDIR" OP15CHG_WEBROOT="$MODDIR/webroot"
case "${1:-}" in
  start|stop|restart) exec sh "$MODDIR/service.sh" "$1" ;;
esac
[ -x "$BINDIR/op15chg" ] || { echo "err=no_binary" >&2; exit 1; }
exec "$BINDIR/op15chg" "$@"
