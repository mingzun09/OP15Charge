#!/bin/bash
# 编译 aarch64 静态二进制（OP15Charge 守护进程）
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

cargo build --locked --release --target aarch64-unknown-linux-gnu
BIN="${CARGO_TARGET_DIR:-target}/aarch64-unknown-linux-gnu/release/op15chg"
readelf -h "$BIN" | grep -q 'Machine:.*AArch64'
if readelf -l "$BIN" | grep -q INTERP; then
  echo 'error: dynamically linked executable is not supported' >&2
  exit 1
fi
cp -f "$BIN" module/bin/op15chg
chmod 0755 module/bin/op15chg
python3 tools/build_info.py
echo "built $(stat -c %s module/bin/op15chg) bytes"
