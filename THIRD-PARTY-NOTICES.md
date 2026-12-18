# 上游来源与第三方声明（THIRD-PARTY NOTICES）

> 本仓库主体（`uvctl` Rust 主控、内核辅助模块 `uvctl.c`、COUI WebUI、构建脚本与文档）以 **GPL-2.0-only** 发布（全文见 [`LICENSE`](LICENSE)）。
> 下列第三方组件各自保留其原有许可证，与 GPL-2.0 部分**分区**（独立文件 / 独立进程，属单纯聚合）。
> 本仓库**不随代码分发**任何第三方源码树、第三方二进制或模块编译产物 —— 需要时由脚本或 GitHub Actions 按需拉取构建。

| 第三方组件 | 许可证 | 获取方式 | 随仓库分发 |
|---|---|---|---|
| Linux GKI 内核源码树（编译 `uvctl.ko` 用） | GPL-2.0 | [`fetch-kernel.sh`](fetch-kernel.sh) / `.github/workflows/release.yml` | ❌ 否 |
| GhostLock 越狱工具（CLI / 提取器 / App，可选研究用） | **Apache-2.0** | [`自动化测试矩阵/手机测试环境准备/fetch-ghostlock.sh`](自动化测试矩阵/手机测试环境准备/fetch-ghostlock.sh) | ❌ 否 |
| 本仓库自研部分（`src/rust/`、`内核源码/uvctl.c`、`模块源目录/`、`tools/gen_symvers.py`、`自动化测试矩阵/build.sh`） | GPL-2.0-only | 本仓库 | ✅ 是 |

---

## 一、Linux GKI 内核源码树 —— GPL-2.0

### 1.1 上游仓库（多世代 GKI 构建链）

| 目标 KMI | 上游仓库 | 分支 / 修订 |
|---|---|---|
| `6.6-android15-8-4k`（SM8750，一加 13 / GT7 Pro） | [OnePlusOSS/android_kernel_common_oneplus_sm8750](https://github.com/OnePlusOSS/android_kernel_common_oneplus_sm8750) | `oneplus/sm8750_b_16.0.0_oneplus_13` |
| `6.12-android16-6-4k`（SM8850） | [OnePlusOSS/android_kernel_common_oneplus_sm8850](https://github.com/OnePlusOSS/android_kernel_common_oneplus_sm8850) | `oneplus/sm8850_b_16.0.0_oneplus_15` |
| `6.12-android16-5-4k`（SM8845） | [OnePlusOSS/android_kernel_common_oneplus_sm8845](https://github.com/OnePlusOSS/android_kernel_common_oneplus_sm8845) | `oneplus/sm8845_b_16.0.0_ace_6t` |
| `6.1-android14-11-4k`（实验性） | [aosp-mirror/kernel_common](https://github.com/aosp-mirror/kernel_common) | `android14-6.1-lts` |
| `6.18-android17-5-4k`（实验性） | [android.googlesource.com/kernel/common](https://android.googlesource.com/kernel/common) | 固定提交见 `.github/workflows/release.yml` |

- **许可证**：GPL-2.0（`SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note`）
- **本地构建（SM8750 6.6）**：

```bash
./fetch-kernel.sh
# 首次准备内核树（如需）
KT="$PWD/编译用内核树/android_kernel_oneplus_sm8750"
zcat 编译前置/device_config.gz > "$KT/.config"
make -C "$KT" ARCH=arm64 LLVM=1 olddefconfig modules_prepare
cp 编译前置/Module.symvers "$KT/Module.symvers"

# 编译静态 Rust 主控 + uvctl.ko + 全套门禁 + 打包 zip
bash 自动化测试矩阵/build.sh --all --pack
```

---

## 二、GhostLock（越狱工具，可选测试辅助）—— Apache-2.0

| 项 | 值 |
|---|---|
| 名称 | GhostLock（GhostLock One-Tap Execution App，CVE-2026-43499） |
| 上游仓库 | https://github.com/YuKongA/ghostlock-app |
| 许可证 | **Apache License 2.0**（全文见 [`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt)） |
| 校验方式 | 不入库；由 `自动化测试矩阵/手机测试环境准备/fetch-ghostlock.sh` 按官方 SHA256 下载校验 |

本仓库仅在独立测试脚本中通过 `adb` 调用，不链接、不内嵌其代码，与 GPL-2.0-only 主体属单纯聚合。

---

## 三、仓库目录一览

| 目录 / 文件 | 说明 |
|---|---|
| `src/rust/` | 零外部依赖静态 AArch64 Rust 主控源码（`uvctl` 唯一用户态真源） |
| `内核源码/` | Mode B 可选内核辅助模块唯一源码 `uvctl.c` + `Makefile` |
| `模块源目录/` | 通用刷机包骨架（`META-INF/`、`module.prop`、`customize.sh`、4 个 3 行薄壳脚本、COUI `webroot/`）；`bin/uvctl` 与 `bin/ko/*.ko` 为纯构建产出不入库 |
| `tools/gen_symvers.py` & `abi/` | 从 GKI `abi.stg` 生成 `Module.symvers` 与实验性 KMI CRC 覆写表 |
| `.github/workflows/release.yml` | 云端 Rust 静态构建 + 5 世代 KMI 内核模块矩阵与全套门禁发布流水线 |
| `自动化测试矩阵/` | 统一构建/门禁/打包脚本 `build.sh`、`放电监测.sh`、可选环境脚本 |
| `编译前置/` | SM8750 6.6 本地编译参考配置 `device_config.gz`、`Module.symvers`、`uvprobe.c` |
| `逆向脚本与产物/` | 历史逆向分析记录 |
| `fetch-kernel.sh` | 按需拉取本地 SM8750 编译用内核树（落至 `.gitignore` 忽略的 `编译用内核树/`） |
