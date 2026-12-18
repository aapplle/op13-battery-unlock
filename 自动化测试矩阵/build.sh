#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# uvctl 统一构建、测试、门禁校验与打包脚本（支持本地单 KMI 与云端 5 世代多 KMI 矩阵）
#
# 用法：
#   ./自动化测试矩阵/build.sh              # 编译 uvctl.ko（本地 6.6 或 KT 指定内核树）
#   ./自动化测试矩阵/build.sh --rust       # 跑 cargo test + clippy 并静态交叉编译 bin/uvctl
#   ./自动化测试矩阵/build.sh --all --pack # 编译 Rust + uvctl.ko + 全套门禁 + 打包 zip
#   ./自动化测试矩阵/build.sh --pack-only  # 跳过编译，仅执行全套门禁后打包 zip
#
# 云端多 KMI 变量：
#   KT / LLVM_BIN / KO_OUT_NAME / EXPECTED_TM_SIZE / EXPECTED_INIT_OFF / EXPECTED_EXIT_OFF / ZIP_NAME
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_DIR="$ROOT/内核源码"
MOD="$ROOT/模块源目录"
RUST_TARGET="${RUST_TARGET:-aarch64-unknown-linux-musl}"
LLVM_BIN="${LLVM_BIN:-/usr/lib/llvm-18/bin}"
KT="${KT:-$ROOT/编译用内核树/android_kernel_oneplus_sm8750}"

DO_KO=0
DO_RUST=0
DO_PACK=0
PACK_ONLY=0

if [ $# -eq 0 ]; then
    DO_KO=1
else
    for arg in "$@"; do
        case "$arg" in
            --ko)        DO_KO=1 ;;
            --no-zip)    DO_KO=1 ;;
            --rust)      DO_RUST=1 ;;
            --all)       DO_KO=1; DO_RUST=1 ;;
            --pack)      DO_PACK=1 ;;
            --pack-only) PACK_ONLY=1; DO_PACK=1 ;;
            -h|--help)
                sed -n '3,12p' "$0"
                exit 0
                ;;
            *)
                echo "✗ 未知参数: $arg" >&2
                exit 2
                ;;
        esac
    done
fi

if [ "$PACK_ONLY" = "1" ]; then
    DO_KO=0
    DO_RUST=0
fi

detect_ko_kmi() {
    python3 - "$1" <<'PY'
import re, struct, sys

data = open(sys.argv[1], "rb").read()
if len(data) < 64 or data[:4] != b"\x7fELF":
    sys.exit(0)
e_shoff = struct.unpack_from("<Q", data, 0x28)[0]
e_shentsize = struct.unpack_from("<H", data, 0x3A)[0]
e_shnum = struct.unpack_from("<H", data, 0x3C)[0]
e_shstrndx = struct.unpack_from("<H", data, 0x3E)[0]
def shdr(i):
    return struct.unpack_from("<IIQQQQIIQQ", data, e_shoff + i * e_shentsize)
shstr_h = shdr(e_shstrndx)
shstr = data[shstr_h[4]:shstr_h[4] + shstr_h[5]]
for i in range(e_shnum):
    h = shdr(i)
    end = shstr.find(b"\x00", h[0])
    nm = shstr[h[0]:(end if end >= 0 else len(shstr))].decode("utf-8", errors="replace")
    if nm == ".modinfo":
        sec = data[h[4]:h[4] + h[5]]
        for ent in sec.split(b"\x00"):
            if ent.startswith(b"vermagic="):
                vm = ent[9:].decode("utf-8", errors="replace").split()[0]
                m = re.match(r"^(\d+\.\d+)\.\d+-(android\d+)-(\d+)(?:.*-(4k|16k))?", vm)
                if m:
                    page = m.group(4) or "4k"
                    print(f"{m.group(1)}-{m.group(2)}-{m.group(3)}-{page}")
                break
        break
PY
}

audit_ko_elf() {
    local ko_file="$1"
    local want_tm="${2:-}"
    local want_init="${3:-}"
    local want_exit="${4:-}"
    python3 - "$ko_file" "$want_tm" "$want_init" "$want_exit" <<'PY'
import os, re, struct, sys

ALLOWED_GKI = {
    "module_layout", "_printk", "register_kprobe", "unregister_kprobe",
    "__stack_chk_fail", "kstrtoint", "memcpy", "param_ops_int", "param_ops_bool",
}

ko_path, want_tm, want_init, want_exit = sys.argv[1:5]
data = open(ko_path, "rb").read()
if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
    sys.exit(f"FAIL: {ko_path} is not ELF64 LE")

e_shoff = struct.unpack_from("<Q", data, 0x28)[0]
e_shentsize = struct.unpack_from("<H", data, 0x3A)[0]
e_shnum = struct.unpack_from("<H", data, 0x3C)[0]
e_shstrndx = struct.unpack_from("<H", data, 0x3E)[0]

def shdr(i):
    return struct.unpack_from("<IIQQQQIIQQ", data, e_shoff + i * e_shentsize)

shstr_h = shdr(e_shstrndx)
shstr = data[shstr_h[4]:shstr_h[4] + shstr_h[5]]
def cstr(blob, pos):
    end = blob.find(b"\x00", pos)
    return blob[pos:(end if end >= 0 else len(blob))].decode("utf-8", errors="replace")

secs = {}
sec_list = []
for i in range(e_shnum):
    h = shdr(i)
    nm = cstr(shstr, h[0])
    info = {"name": nm, "type": h[1], "off": h[4], "size": h[5], "link": h[6], "info": h[7], "entsize": h[9]}
    secs[nm] = info
    sec_list.append(info)

# 1. vermagic vs KMI filename check
vermagic = ""
if ".modinfo" in secs:
    mi = secs[".modinfo"]
    for ent in data[mi["off"]:mi["off"] + mi["size"]].split(b"\x00"):
        if ent.startswith(b"vermagic="):
            vermagic = ent[9:].decode("utf-8", errors="replace")
            break
if not vermagic:
    sys.exit(f"FAIL: missing vermagic in {ko_path}")
base_nm = os.path.basename(ko_path)
m_fn = re.match(r"^(\d+\.\d+)-android\d+-\d+-(?:4k|16k)\.ko$", base_nm)
if m_fn and not vermagic.startswith(m_fn.group(1) + "."):
    sys.exit(f"FAIL: {ko_path} filename KMI {m_fn.group(1)} mismatches vermagic={vermagic!r}")

# 2. this_module size & optional init/exit reloc offsets
if ".gnu.linkonce.this_module" not in secs:
    sys.exit(f"FAIL: missing .gnu.linkonce.this_module in {ko_path}")
tm_size = secs[".gnu.linkonce.this_module"]["size"]
if want_tm:
    exp = int(want_tm, 0)
    if tm_size != exp:
        sys.exit(f"FAIL: {ko_path} this_module={hex(tm_size)} != expected {hex(exp)}")

if want_init or want_exit:
    rela = secs.get(".rela.gnu.linkonce.this_module")
    symtab = secs.get(".symtab")
    if not rela or not symtab:
        sys.exit(f"FAIL: missing rela/symtab for init/exit check in {ko_path}")
    strtab_s = sec_list[symtab["link"]]
    strtab = data[strtab_s["off"]:strtab_s["off"] + strtab_s["size"]]
    sym_names = {}
    entsz = symtab["entsize"] or 24
    for idx, off in enumerate(range(symtab["off"], symtab["off"] + symtab["size"], entsz)):
        st_name = struct.unpack_from("<I", data, off)[0]
        sym_names[idx] = cstr(strtab, st_name)
    found_init = found_exit = None
    for off in range(rela["off"], rela["off"] + rela["size"], 24):
        r_offset, r_info, _ = struct.unpack_from("<QQq", data, off)
        sn = sym_names.get(r_info >> 32, "")
        if sn == "init_module":
            found_init = r_offset
        elif sn == "cleanup_module":
            found_exit = r_offset
    if want_init and found_init != int(want_init, 0):
        sys.exit(f"FAIL: {ko_path} init_module@{found_init} != {want_init}")
    if want_exit and found_exit != int(want_exit, 0):
        sys.exit(f"FAIL: {ko_path} cleanup_module@{found_exit} != {want_exit}")

# 3. modversions (__versions or __version_ext_crcs/__version_ext_names)
modvers = {}
has_ext = ("__version_ext_crcs" in secs and "__version_ext_names" in secs)
if "__versions" in secs:
    s = secs["__versions"]
    if s["size"] == 0:
        if not has_ext:
            sys.exit(f"FAIL: {ko_path} empty __versions without extended modversions")
    else:
        if s["size"] % 64 != 0:
            sys.exit(f"FAIL: {ko_path} __versions bad size={s['size']}")
        raw = data[s["off"]:s["off"] + s["size"]]
        for off in range(0, len(raw), 64):
            crc = struct.unpack_from("<Q", raw, off)[0]
            nm = cstr(raw, off + 8)
            if crc == 0 or not nm:
                sys.exit(f"FAIL: {ko_path} zero CRC or empty name in __versions: {nm!r}={hex(crc)}")
            modvers[nm] = crc & 0xFFFFFFFF
if has_ext:
    sc = secs["__version_ext_crcs"]
    sn = secs["__version_ext_names"]
    rc = data[sc["off"]:sc["off"] + sc["size"]]
    rn = data[sn["off"]:sn["off"] + sn["size"]]
    names = [x.decode("utf-8", errors="replace") for x in rn.split(b"\x00") if x]
    if len(rc) != len(names) * 4:
        sys.exit(f"FAIL: {ko_path} __version_ext_crcs len={len(rc)} != {len(names) * 4}")
    for idx, nm in enumerate(names):
        crc = struct.unpack_from("<I", rc, idx * 4)[0]
        if crc == 0:
            sys.exit(f"FAIL: {ko_path} zero CRC in __version_ext_crcs for {nm}")
        modvers[nm] = crc

if not modvers:
    sys.exit(f"FAIL: {ko_path} has no modversions section")

extra = sorted(set(modvers.keys()) - ALLOWED_GKI)
if extra:
    sys.exit(f"FAIL: {ko_path} imported non-whitelisted KMI symbols: {extra}")

print(f"  [ELF GATE OK] {ko_path}: this_module={hex(tm_size)}, {len(modvers)} GKI syms (all CRCs non-zero)")
PY
}

if [ "$DO_RUST" = "1" ]; then
    echo "== [1/3] Rust 单测 + Clippy + 静态交叉编译 ($RUST_TARGET) =="
    ( cd "$ROOT" && cargo test && cargo clippy --all-targets -- -D warnings )
    ( cd "$ROOT" && cargo build --release --target "$RUST_TARGET" )
    mkdir -p "$MOD/bin"
    cp -f "$ROOT/target/$RUST_TARGET/release/uvctl" "$MOD/bin/uvctl"
    chmod 0755 "$MOD/bin/uvctl"
    echo "   bin/uvctl: $(stat -c%s "$MOD/bin/uvctl") B"
fi

if [ "$DO_KO" = "1" ]; then
    echo "== [2/3] 编译内核辅助模块 uvctl.ko =="
    [ -d "$KT" ] || { echo "✗ 找不到内核树: $KT（请先运行 ./fetch-kernel.sh 或设置 KT=...）" >&2; exit 2; }
    [ -f "$SRC_DIR/uvctl.c" ] || { echo "✗ 找不到内核源码: $SRC_DIR/uvctl.c" >&2; exit 2; }

    export PATH="$LLVM_BIN:$PATH"
    BUILD_KO_DIR="$ROOT/build/_build_uvctl"
    rm -rf "$BUILD_KO_DIR"
    mkdir -p "$BUILD_KO_DIR"
    cp -f "$SRC_DIR/uvctl.c" "$SRC_DIR/Makefile" "$BUILD_KO_DIR/"

    MLOG="$(mktemp)"
    trap 'rm -f "$MLOG"' EXIT
    MAKE_ARGS=( -C "$KT" ARCH=arm64 LLVM=1 M="$BUILD_KO_DIR" )
    if [ -n "${HOSTCFLAGS:-}" ]; then
        MAKE_ARGS+=( "HOSTCFLAGS=$HOSTCFLAGS" )
    fi
    if ! LOCALVERSION="${LOCALVERSION-}" make "${MAKE_ARGS[@]}" modules >"$MLOG" 2>&1; then
        cat "$MLOG" >&2
        exit 1
    fi
    tail -5 "$MLOG"

    llvm-strip --strip-debug "$BUILD_KO_DIR/uvctl.ko"
    mkdir -p "$MOD/bin/ko"
    KO_NAME="${KO_OUT_NAME:-}"
    if [ -z "$KO_NAME" ]; then
        KO_NAME="$(detect_ko_kmi "$BUILD_KO_DIR/uvctl.ko" || true)"
        KO_NAME="${KO_NAME:-6.6-android15-8-4k}"
    fi
    OUT_KO="$MOD/bin/ko/${KO_NAME}.ko"
    cp -f "$BUILD_KO_DIR/uvctl.ko" "$OUT_KO"
    chmod 0644 "$OUT_KO"
    DEF_TM=""
    DEF_INIT=""
    DEF_EXIT=""
    if [ "$KO_NAME" = "6.6-android15-8-4k" ]; then
        DEF_TM="0x600"
        DEF_INIT="0x188"
        DEF_EXIT="0x5b8"
    fi
    audit_ko_elf "$OUT_KO" "${EXPECTED_TM_SIZE:-$DEF_TM}" "${EXPECTED_INIT_OFF:-$DEF_INIT}" "${EXPECTED_EXIT_OFF:-$DEF_EXIT}"
fi

if [ "$DO_PACK" = "1" ]; then
    echo "== [3/3] 全套打包门禁校验 & 打包 zip =="

    # 1. 校验 Magisk META-INF（兼容 Magisk / KSU / APatch / Recovery）
    [ -f "$MOD/META-INF/com/google/android/update-binary" ] || { echo "✗ 缺少 META-INF update-binary" >&2; exit 1; }
    [ -f "$MOD/META-INF/com/google/android/updater-script" ] || { echo "✗ 缺少 META-INF updater-script" >&2; exit 1; }
    grep -qx "#MAGISK" "$MOD/META-INF/com/google/android/updater-script" || { echo "✗ updater-script 必须包含 #MAGISK" >&2; exit 1; }
    echo "  [META-INF OK] Magisk/KSU/APatch 通用刷机头校验通过"

    # 2. 校验 bin/uvctl 纯静态 AArch64 ELF（无 PT_INTERP）
    BIN="$MOD/bin/uvctl"
    [ -f "$BIN" ] || { echo "✗ 缺少 $BIN，请先执行 --rust" >&2; exit 1; }
    readelf -h "$BIN" | grep -q "AArch64" || { echo "✗ $BIN 不是 AArch64 ELF" >&2; exit 1; }
    if readelf -l "$BIN" | grep -q "INTERP"; then
        echo "✗ $BIN 包含 PT_INTERP，不是纯静态二进制" >&2
        exit 1
    fi
    echo "  [BIN GATE OK] $BIN ($(stat -c%s "$BIN") B, AArch64 static)"

    # 3. 校验全部内置 .ko（并告警源码新于产物）
    KO_CNT=0
    if [ -d "$MOD/bin/ko" ]; then
        for kof in "$MOD/bin/ko"/*.ko; do
            [ -f "$kof" ] || continue
            if [ -f "$SRC_DIR/uvctl.c" ] && [ "$SRC_DIR/uvctl.c" -nt "$kof" ]; then
                echo "  [WARN] $kof 旧于 内核源码/uvctl.c，建议先执行 --ko 重新编译"
            fi
            audit_ko_elf "$kof" "" "" ""
            KO_CNT=$((KO_CNT + 1))
        done
    fi
    if [ "$KO_CNT" -eq 0 ]; then
        echo "  [WARN] bin/ko/ 下无 .ko，将产出纯 Mode A 刷机包"
    fi

    # 4. 校验全部 .sh 脚本与 update-binary 语法
    SH_CHK="sh"
    command -v mksh >/dev/null 2>&1 && SH_CHK="mksh"
    for sf in "$MOD"/*.sh "$MOD/META-INF/com/google/android/update-binary"; do
        [ -f "$sf" ] || continue
        "$SH_CHK" -n "$sf"
    done
    echo "  [SH GATE OK] 全部壳脚本与 update-binary 通过 $SH_CHK -n"

    # 5. 校验前端 JS 语法
    if [ -f "$MOD/webroot/app.js" ]; then
        if command -v node >/dev/null 2>&1; then
            node --check "$MOD/webroot/app.js"
            echo "  [JS GATE OK] webroot/app.js 通过 node --check"
        elif [ -n "${CI:-}" ]; then
            echo "✗ CI 环境缺少 node，无法校验 webroot/app.js" >&2
            exit 1
        else
            echo "  [WARN] 本机未安装 node，跳过 webroot/app.js 语法校验"
        fi
    fi

    # 6. 打包 zip（严格排除日志、运行态、临时文件与隐藏垃圾）
    VER="$(awk -F= '$1=="version"{print $2; exit}' "$MOD/module.prop" | tr -d '\r[:space:]')"
    ZIP_NAME="${ZIP_NAME:-uvctl-v${VER}.zip}"
    OUT="$ROOT/$ZIP_NAME"
    rm -f "$OUT"
    ( cd "$MOD" && zip -q -r "$OUT" . \
        -x "logs/*" "logs" "uvctl.conf" "state.conf" "devicepolicy.orig.xml" \
           "*.prev" "*.bak" "*.tmp" ".*.tmp.*" "*/.*.tmp.*" "*.DS_Store" "*/.DS_Store" )
    echo ""
    echo "== 产物就绪 =="
    echo "   $OUT ($(stat -c%s "$OUT") B)"
    sha256sum "$OUT" "$BIN"
fi
