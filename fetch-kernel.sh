#!/usr/bin/env bash
# ============================================================
# fetch-kernel.sh —— 拉取本地编译 uvctl.ko (6.6-android15-8-4k) 所需的上游内核源码树
#
# 本仓库【不分发】内核源码树（GPL-2.0，一加官方已公开发布）。
# 上游地址、许可证与编译方法见同目录《THIRD-PARTY-NOTICES.md》§一。
#
# 用法:
#   ./fetch-kernel.sh                          # 默认落到 ./编译用内核树/android_kernel_oneplus_sm8750
#   KERNEL_DIR=/data/kernel ./fetch-kernel.sh  # 自定义落点
# ============================================================
set -euo pipefail

REPO_URL="${REPO_URL:-https://github.com/OnePlusOSS/android_kernel_common_oneplus_sm8750.git}"
BRANCH="${BRANCH:-oneplus/sm8750_b_16.0.0_oneplus_13}"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
KERNEL_DIR="${KERNEL_DIR:-${ROOT_DIR}/编译用内核树}"
TARGET="${KERNEL_DIR}/android_kernel_oneplus_sm8750"

echo "== 拉取上游 SM8750 GKI 内核树 =="
echo "   仓库: $REPO_URL"
echo "   分支: $BRANCH"
echo "   目标: $TARGET"

if [ -d "$TARGET/.git" ]; then
    echo "   目录已存在，执行浅拉取更新 ..."
    git -C "$TARGET" fetch --depth 1 origin "$BRANCH"
    git -C "$TARGET" checkout --detach FETCH_HEAD
else
    mkdir -p "$KERNEL_DIR"
    git clone --depth 1 --branch "$BRANCH" "$REPO_URL" "$TARGET"
fi

HEAD_SHA="$(git -C "$TARGET" rev-parse HEAD)"
echo "   已就绪: $TARGET"
echo "   HEAD:   $HEAD_SHA"
echo "   版本:   $(grep -m1 '^VERSION' "$TARGET/Makefile") $(grep -m1 '^PATCHLEVEL' "$TARGET/Makefile") $(grep -m1 '^SUBLEVEL' "$TARGET/Makefile")"
echo
echo "下一步：运行 bash 自动化测试矩阵/build.sh --all --pack 构建静态二进制、uvctl.ko 并打包 zip"
