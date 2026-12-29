#!/bin/bash
# 全量发布验证（在 Linux/WSL 的项目根目录执行）
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
X86="${CARGO_TARGET_DIR:-$PWD/target}/release/op15chg"
OP15CHG_BIN="$X86" python3 tests/test_cvchg_regressions.py
OP15CHG_TEST_BIN="$X86" python3 tests/test_web_bridge.py
python3 tests/test_packaging.py
for script in module/*.sh module/bin/*.sh; do
  [ -f "$script" ] && sh -n "$script"
done
NODE_BIN=$(command -v node || command -v node.exe || true)
[ -n "$NODE_BIN" ] && "$NODE_BIN" --check module/webroot/app.js && "$NODE_BIN" --check module/webroot/unlock.js
bash tools/build_arm64.sh
wrapper=$(mktemp /tmp/op15chg-arm64.XXXXXX)
trap 'rm -f "$wrapper"' EXIT
printf '#!/bin/sh\nexec /usr/bin/qemu-aarch64-static "%s/module/bin/op15chg" "$@"\n' "$PWD" > "$wrapper"
chmod 0755 "$wrapper"
"$wrapper" version
OP15CHG_BIN="$wrapper" python3 tests/test_cvchg_regressions.py
OP15CHG_TEST_BIN="$wrapper" python3 tests/test_web_bridge.py
if [ -f module/bin/cvchg.ko ]; then
  python3 tools/verify_ko.py module/bin/cvchg.ko kmod/op15_6.12.symvers
fi
if [ -f module/bin/uvctl.ko ]; then
  python3 tools/verify_ko.py module/bin/uvctl.ko kmod/op15_6.12.symvers
fi
python3 -c 'from tools.build_info import verify; print(verify())'
python3 build.py
