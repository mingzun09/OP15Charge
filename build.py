#!/usr/bin/env python3
"""打包 OP15Charge 为可刷入 Root 模块 zip（LF 归一化、Unix 权限位、6 处版本同步、ELF/.ko 6 门禁校验）。"""
import hashlib
import json
import os
import re
import stat
import struct
import subprocess
import sys
import time
import zipfile
from tools.build_info import verify as verify_build

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "module")
OUT_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "dist")

TEXT_EXT = {
    ".sh", ".prop", ".ini", ".conf", ".cfg", ".js", ".css", ".html", ".htm",
    ".md", ".txt", ".json", ".yml", ".yaml", ".xml", ".toml", ".rs", ".c",
    ".h", ".py", ".symvers", ".lock",
}
BOM = b"\xef\xbb\xbf"


def is_text(arc: str) -> bool:
    return os.path.splitext(arc)[1].lower() in TEXT_EXT


def version():
    v, c = "v0.0.0", "0"
    with open(os.path.join(ROOT, "module.prop"), encoding="utf-8") as f:
        for line in f:
            if line.startswith("version="):
                v = line.split("=", 1)[1].strip()
            elif line.startswith("versionCode="):
                c = line.split("=", 1)[1].strip()
    return v, c


def collect():
    files = []
    for dirpath, _, names in os.walk(ROOT):
        for n in names:
            if n.startswith(".") or n.endswith("~") or n.endswith(".bak") or n.endswith(".orig"):
                continue
            p = os.path.join(dirpath, n)
            arc = os.path.relpath(p, ROOT).replace("\\", "/")
            files.append((arc, p))
    files.sort(key=lambda x: (x[0] != "module.prop", x[0]))
    return files


def load(arc: str, path: str):
    with open(path, "rb") as f:
        data = f.read()
    if not is_text(arc):
        return data, False
    changed = False
    if data.startswith(BOM):
        data = data[len(BOM):]
        changed = True
    if b"\r\n" in data:
        data = data.replace(b"\r\n", b"\n")
        changed = True
    if b"\r" in data:
        data = data.replace(b"\r", b"\n")
        changed = True
    return data, changed


def validate(arc: str, data: bytes):
    if arc == "bin/op15chg":
        if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", data, 18)[0] != 183:
            raise SystemExit("! bin/op15chg must be a little-endian ELF64 AArch64 executable")
        phoff = struct.unpack_from("<Q", data, 32)[0]
        phsize, phcount = struct.unpack_from("<HH", data, 54)
        if phsize < 4 or phoff + phsize * phcount > len(data):
            raise SystemExit("! invalid ELF program header table")
        if any(struct.unpack_from("<I", data, phoff + i * phsize)[0] == 3 for i in range(phcount)):
            raise SystemExit("! dynamic ELF interpreter is not supported")
    if arc.endswith(".ko"):
        if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<HH", data, 16) != (1, 183):
            raise SystemExit(f"! {arc} must be a little-endian ELF64 AArch64 relocatable kernel module")
        proj = os.path.dirname(os.path.abspath(__file__))
        ko_file = os.path.join(ROOT, arc)
        symvers = os.path.join(proj, "kmod", "op15_6.12.symvers")
        res = subprocess.run([sys.executable, os.path.join(proj, "tools", "verify_ko.py"), ko_file, symvers], capture_output=True, text=True)
        if res.returncode != 0:
            raise SystemExit(f"! {arc} failed 6-gate ABI/kCFI/SCS verification:\n{res.stdout}\n{res.stderr}")
    if arc == "module.prop":
        text = data.decode("utf-8", "replace")
        for k in ("id=", "version=", "versionCode=", "updateJson="):
            if not any(l.startswith(k) for l in text.splitlines()):
                raise SystemExit(f"! module.prop 缺少 {k}")
    if is_text(arc) and b"\r" in data:
        raise SystemExit(f"! {arc} 归一化后仍有 CR，拒绝打包")


def check_version_sync(proj_dir: str, v: str, c: str):
    plain = v.lstrip("v")
    minor = ".".join(plain.split(".")[:2])
    upd_path = os.path.join(proj_dir, "update.json")
    mod_upd_path = os.path.join(proj_dir, "module", "update.json")
    for label, up in (("update.json", upd_path), ("module/update.json", mod_upd_path)):
        if not os.path.exists(up):
            raise SystemExit(f"! 缺少 {label}")
        with open(up, encoding="utf-8") as uf:
            upd = json.load(uf)
        if upd.get("version") != v or int(upd.get("versionCode", -1)) != int(c):
            raise SystemExit(f"! {label} ({upd.get('version')}/{upd.get('versionCode')}) 与 module.prop ({v}/{c}) 不一致")
        expected_zip = f"/releases/download/{v}/OP15Charge_{v}.zip"
        if not str(upd.get("zipUrl", "")).endswith(expected_zip):
            raise SystemExit(f"! {label} zipUrl 应以 {expected_zip} 结尾")
    with open(upd_path, encoding="utf-8") as uf1, open(mod_upd_path, encoding="utf-8") as uf2:
        if json.load(uf1) != json.load(uf2):
            raise SystemExit("! module/update.json 与根目录 update.json 内容不一致")
    with open(os.path.join(proj_dir, "Cargo.toml"), encoding="utf-8") as cf:
        cargo = cf.read()
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', cargo)
    if not m or m.group(1) != plain:
        raise SystemExit(f"! Cargo.toml version ({m.group(1) if m else '?'}) 与 module.prop ({plain}) 不一致")
    with open(os.path.join(proj_dir, "rust", "state.rs"), encoding="utf-8") as sf:
        state_rs = sf.read()
    mv = re.search(r'APP_VER:\s*&str\s*=\s*"([^"]+)"', state_rs)
    mc = re.search(r'APP_VC:\s*[iu]32\s*=\s*(\d+)', state_rs)
    if not mv or mv.group(1) != v or not mc or int(mc.group(1)) != int(c):
        raise SystemExit(f"! rust/state.rs ({mv.group(1) if mv else '?'}/{mc.group(1) if mc else '?'}) 与 module.prop ({v}/{c}) 不一致")
    with open(os.path.join(proj_dir, "module", "customize.sh"), encoding="utf-8") as csf:
        cust = csf.read()
    if f"OP15Charge {v}" not in cust:
        raise SystemExit(f"! module/customize.sh 未同步版本号 {v}")
    with open(os.path.join(proj_dir, "module", "webroot", "index.html"), encoding="utf-8") as ihf:
        idx = ihf.read()
    if f">{v}<" not in idx or f">v{minor}<" not in idx:
        raise SystemExit(f"! module/webroot/index.html 未同步版本号 {v} / v{minor}")


def mode_for(arc: str) -> int:
    if arc == "bin/op15chg" or arc.endswith(".sh"):
        return 0o755
    return 0o644


def pack_source(proj_dir: str, out_src: str):
    include_dirs = ("rust", "kmod", "module", "tools", "tests", ".cargo")
    include_files = ("Cargo.toml", "Cargo.lock", "build.py", "LICENSE", "README.md", "CHANGELOG.md", "update.json")
    now_t = time.localtime()[:6]
    with zipfile.ZipFile(out_src, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for fn in include_files:
            p = os.path.join(proj_dir, fn)
            if os.path.isfile(p):
                data, _ = load(fn, p)
                zi = zipfile.ZipInfo(fn, now_t)
                zi.create_system = 3
                zi.external_attr = (stat.S_IFREG | 0o644) << 16
                zf.writestr(zi, data)
        for d in include_dirs:
            base = os.path.join(proj_dir, d)
            if not os.path.isdir(base):
                continue
            for dirpath, _, names in os.walk(base):
                for n in sorted(names):
                    if n.startswith(".") or n.endswith((".pyc", ".bak", ".tmp")):
                        continue
                    p = os.path.join(dirpath, n)
                    arc = os.path.relpath(p, proj_dir).replace("\\", "/")
                    if arc in ("module/bin/op15chg", "module/bin/cvchg.ko", "module/bin/uvctl.ko"):
                        continue
                    data, _ = load(arc, p)
                    zi = zipfile.ZipInfo(arc, now_t)
                    zi.create_system = 3
                    m = 0o755 if arc.endswith(".sh") else 0o644
                    zi.external_attr = (stat.S_IFREG | m) << 16
                    zf.writestr(zi, data)


def main():
    try:
        info = verify_build()
    except (OSError, ValueError, KeyError) as exc:
        raise SystemExit(f"! build verification failed: {exc}")
    v, c = version()
    proj_dir = os.path.dirname(os.path.abspath(__file__))
    check_version_sync(proj_dir, v, c)
    os.makedirs(OUT_DIR, exist_ok=True)
    out = os.path.join(OUT_DIR, f"OP15Charge_{v}.zip")
    if os.path.exists(out):
        os.remove(out)

    files = collect()
    required = {"module.prop", "update.json", "customize.sh", "service.sh", "uninstall.sh", "action.sh", "bin/op15chg", "bin/ctl.sh", "etc/config.ini", "etc/build-info.json", "webroot/index.html", "webroot/app.js", "webroot/style.css", "webroot/unlock.js"}
    missing = required - {a for a, _ in files}
    if missing:
        raise SystemExit(f"! 缺少必备文件: {sorted(missing)}")

    now_t = time.localtime()[:6]
    raw_total = 0
    norm_cnt = 0
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for arc, path in files:
            data, changed = load(arc, path)
            validate(arc, data)
            if changed:
                norm_cnt += 1
            raw_total += len(data)
            zi = zipfile.ZipInfo(arc, now_t)
            zi.create_system = 3
            zi.external_attr = (stat.S_IFREG | mode_for(arc)) << 16
            zf.writestr(zi, data)

    digest = hashlib.sha256(open(out, "rb").read()).hexdigest()
    with open(out + ".sha256", "w", encoding="utf-8", newline="\n") as sf:
        sf.write(f"{digest}  {os.path.basename(out)}\n")

    # 自检
    with zipfile.ZipFile(out, "r") as zf:
        zi = zf.getinfo("bin/op15chg")
        bmode = (zi.external_attr >> 16) & 0o777
        if zi.create_system != 3 or bmode != 0o755:
            raise SystemExit(f"! bin/op15chg 权限异常: sys={zi.create_system} mode={oct(bmode)}")

    out_src = os.path.join(OUT_DIR, f"OP15Charge_{v}_source.zip")
    pack_source(proj_dir, out_src)
    print(f"built {out}")
    print(f"  sha256={digest} source={info['source_sha256']}")
    print(f"  version={v} versionCode={c}  files={len(files)}  raw={raw_total // 1024} KiB  zip={os.path.getsize(out) / 1024:.1f} KiB")
    print("  text files already LF (no CR found)" if norm_cnt == 0 else f"  normalized {norm_cnt} text files to LF")
    print(f"  self-check ok  bin/op15chg mode={oct(bmode)}")
    print(f"  corresponding source: {out_src}")


if __name__ == "__main__":
    main()
