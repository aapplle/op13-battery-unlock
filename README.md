# 欧加电池解容 · `uvctl`

面向**一加 / OPPO / 真我（高通 & 天玑、Linux 6.1–6.18、ColorOS 14–17）**硅碳负极电池的**关机截止电压与 DDRC 渐进锁容控制模块**，采用零外部依赖静态 Rust 主控 + ColorOS COUI 原生风格 WebUI + 可选按需内核模块架构，兼容 **KernelSU / Magisk / APatch**。

---

## 核心特性（v13.0.0）

- **全机型统一安全默认 Mode A1（免 `.ko` / 零写芯片 / 卸载零残留）**
  - 纯用户态操控 `/proc/oplus-votable/GAUGE_SHUTDOWN_VOLTAGE`，直接改写驱动软件欠压关机判决门槛，**无需加载内核模块、不向电量计写入任何持久参数**，高通/天玑、6.1–6.18 零 KMI 门槛直接通吃。
- **Mode A2 · 去除渐进锁容（免 `.ko`）**
  - 针对高循环/深放后被 DDRC 曲线抬高关机电压（+300~700 mV）的硅碳机型，一键将 4 路电压投票器锁定回本机设备树 0 循环出厂状态，无需修改循环/深放计数。
- **Mode B · 深度解耦校准（仅白名单纯高通 ADSP QBG 机型开放）**
  - 严格收紧为与一加 13 同源（纯高通 ADSP QBG、**不写外置 I2C 芯片 Data Flash**）且存在出厂静态锁容的机型：**一加 13（`PJZ110`/`CPH2653`/`CPH2655`）**与**真我 GT7 Pro（`RMX5010`）**；
  - 按需加载零硬编码指令扫描内核模块 `uvctl.ko`（仅依赖 7 个最小 GKI 符号），带 `.ko_insmod_pending` 开机防循环守卫（失败自动降级 Mode A1）；**切回 Mode A1/A2 或恢复原厂时自动安全回写原厂值并当场 `rmmod uvctl`，无内核模块留存、无需重启**。
- **54 款实测机型 Profile + 动态 DTBO 解析（fail-closed）**
  - 覆盖 43 款硅碳 DDRC 机型（独立安全电压范围、4/6 温区、`1x/10x` 比例档、顶层/子节点自动适配）与 11 款非 DDRC 石墨/平板机型（自动 fail-closed 拒启保护）；未收录硅碳机型自动按本机 DTBO 推导安全范围并仅开放 Mode A。
- **标准模块目录零残留存储**
  - 全部配置与状态（`uvctl.conf`、`state.conf`、`logs/`）均收口于 `/data/adb/modules/uvctl/`，覆盖升级自动保留设置，卸载后由 Root 管理器彻底清零，不在 `/data/adb/` 留下外部冗余目录。
- **ColorOS COUI 风格三页 WebUI**
  - 首页总览 / 解容设置 / 诊断与日志三页架构，全组件统一高透液态毛玻璃与 6 段高光描边材质：悬浮底栏支持整条按压弹簧回弹与按住左右拖移跟手切换、顶部集成版本徽章与三页全局液态「撤销 / 保存」动作组、顶/底部 2 层裁剪递进边缘高斯模糊、底部全宽滑出弹窗（独立 4px 高斯模糊遮罩 + 关闭态休眠零残影）与同帧零闪烁日/夜主题切换。

---

## 安装与卸载

1. 从 GitHub Releases 下载通用包 `uvctl-universal-v13.0.0.zip`（或本地构建 `uvctl-v13.0.0.zip`）。
2. 在 **KernelSU / Magisk / APatch** 管理器中刷入并重启。
   - 若此前安装过旧版 `uv2800`，请先按旧版流程还原并卸载 `uv2800` 后重启，再安装 `uvctl`。
3. 刷入后在管理器中打开 **WebUI** 即可管理运行模式、关机截止电压、禁止 1% 超级省电、硬件侦察（`recon`）与运行日志。
4. **卸载**：在管理器中卸载模块即可。默认 Mode A 下无任何硬件写入且零文件残留；若曾启用 Mode B，建议在电量充足（单芯电压高于原厂值 + 50 mV）时在 WebUI 首页点击「恢复原厂」或直接卸载，模块会自动回写原厂值并卸载 `.ko`。

---

## 本地构建与验证

仓库不提交编译二进制（`bin/uvctl` 与 `bin/ko/*.ko` 均为纯构建产出）。

```bash
# 1. 运行 Rust 单元测试与 Clippy 门禁
cargo test && cargo clippy --all-targets -- -D warnings

# 2. 仅编译纯静态 aarch64-musl 主控（bin/uvctl）
bash 自动化测试矩阵/build.sh --rust

# 3. 拉取本地 SM8750 6.6 内核树并全量编译 + 5 项打包门禁 + 生成 zip
./fetch-kernel.sh
bash 自动化测试矩阵/build.sh --all --pack
```

云端 5 世代 KMI（`6.1` / `6.6` / `6.12-5` / `6.12-6` / `6.18`）通用包构建详见 [`.github/workflows/release.yml`](.github/workflows/release.yml)。

---

## 详细技术文档与声明

- 架构设计与底层原理：[`项目文档.md`](项目文档.md)
- 构建门禁与单测说明：[`自动化测试矩阵/README.md`](自动化测试矩阵/README.md)
- 上游内核来源与许可证声明：[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md)
- 版本更新日志：[`RELEASE-NOTES.md`](RELEASE-NOTES.md)

## 免责声明与许可证

修改关机截止电压属于底层电源管理干预，请始终遵循本机电芯安全下限；如在极端低温或过放状态下使用可能影响电芯寿命，风险由使用者自负。本项目以 **GPL-2.0-only** 开源发布，详见 [`LICENSE`](LICENSE)。
