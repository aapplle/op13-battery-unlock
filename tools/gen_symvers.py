#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Generate Kbuild Module.symvers from Android GKI abi.stg (6.1 / 6.6 / 6.12 / 6.18)."""

import argparse
import re
import sys
from pathlib import Path

REQUIRED_SYMS = (
    "module_layout",
    "_printk",
    "register_kprobe",
    "unregister_kprobe",
    "__stack_chk_fail",
    "kstrtoint",
    "memcpy",
    "param_ops_int",
    "param_ops_bool",
)


def locate_stg(src: Path) -> Path | None:
    if src.is_file():
        return src
    if src.is_dir():
        for rel in ("gki/aarch64/abi.stg", "android/abi_gki_aarch64.stg"):
            cand = src / rel
            if cand.is_file():
                return cand
    return None


def parse_abi_stg(stg_text: str) -> dict[str, int]:
    by_name: dict[str, int] = {}
    in_sym = False
    depth = 0
    name = None
    is_defined = False
    crc = None
    name_re = re.compile(r'^\s*name:\s*"([^"]+)"\s*$')
    crc_re = re.compile(r'^\s*crc:\s*(0x[0-9a-fA-F]+|\d+)\s*$')
    for line in stg_text.splitlines():
        s = line.strip()
        if not in_sym:
            if s == "elf_symbol {":
                in_sym, depth, name, is_defined, crc = True, 1, None, False, None
            continue
        opens = s.count("{")
        closes = s.count("}")
        if depth == 1:
            if s == "is_defined: true":
                is_defined = True
            elif name is None:
                m = name_re.match(line)
                if m:
                    name = m.group(1)
            if crc is None:
                m = crc_re.match(line)
                if m:
                    crc = int(m.group(1), 0)
        depth += opens - closes
        if depth <= 0:
            if is_defined and name and crc:
                by_name[name] = crc
            in_sym = False
            depth = 0
    return by_name


def parse_override_symvers(path: Path) -> dict[str, int]:
    overrides: dict[str, int] = {}
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) >= 2:
            crc = int(parts[0], 0)
            sym = parts[1].strip()
            if crc != 0 and sym:
                overrides[sym] = crc
    return overrides


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="Generate Module.symvers from GKI abi.stg")
    ap.add_argument("source", help="Path to kernel tree directory or abi.stg file")
    ap.add_argument("output", help="Output Module.symvers path")
    ap.add_argument("--override", default="", help="Optional symvers override file")
    args = ap.parse_args(argv)

    stg_path = locate_stg(Path(args.source))
    by_name: dict[str, int] = {}
    src_desc = args.override or args.source
    if stg_path is not None:
        by_name = parse_abi_stg(stg_path.read_text(encoding="utf-8"))
        src_desc = str(stg_path)
        if len(by_name) < 1000 and not args.override:
            sys.stderr.write(f"error: parsed too few symbols ({len(by_name)}) from {stg_path}\n")
            return 1

    if args.override:
        ov = parse_override_symvers(Path(args.override))
        by_name.update(ov)
        print(f"applied {len(ov)} override symbols from {args.override}")
    elif stg_path is None:
        sys.stderr.write(f"error: cannot locate GKI abi.stg under {args.source}\n")
        return 1

    missing = [s for s in REQUIRED_SYMS if s not in by_name or by_name[s] == 0]
    if missing:
        sys.stderr.write(f"error: missing required GKI symbols ({src_desc}): {missing}\n")
        return 1

    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        f"{crc:#010x}\t{name}\tvmlinux\tEXPORT_SYMBOL\t\n"
        for name, crc in sorted(by_name.items())
    ]
    out_path.write_text("".join(lines), encoding="utf-8", newline="\n")
    print(f"generated {out_path} ({len(by_name)} symbols from {src_desc})")
    for s in REQUIRED_SYMS:
        print(f"  {by_name[s]:#010x}  {s}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
