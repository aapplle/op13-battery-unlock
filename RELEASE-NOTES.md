# `uvctl` v13.0.0 Release Notes

> 自 `v12.2` 起全面重构：从单机型 Shell 脚本模块（`uv2800`）升级为面向**一加 / OPPO / 真我（高通 & 天玑、Linux 6.1–6.18、ColorOS 14–17）**硅碳电池的 **零依赖静态 Rust 主控 + 零硬编码按需内核模块 + ColorOS COUI 原生风格 WebUI** 通用架构。

---

## 核心更新内容（自 `v12.2`）

### 1. 架构重构与零残留存储（`uv2800` → `uvctl`）
- **零外部依赖静态 Rust 主控**：以纯静态 `aarch64-unknown-linux-musl` 二进制 `bin/uvctl` 替换原全部 Shell 核心逻辑（原 `lib/*.sh`、`webui.sh`、`restore.sh`、`log.sh`），保留极简 3 行 POSIX 生命周期包装脚本。
- **单目录零残留存储**：配置、运行态与日志（`uvctl.conf`、`state.conf`、`devicepolicy.orig.xml`、`logs/uvctl.log`）统一收口于 `/data/adb/modules/uvctl/`，不再在 `/data/adb/` 创建外部持久化目录；覆盖升级自动保留设置，卸载由 Root 管理器彻底清零。
- **全 Root 管理器通用打包**：内置完整 Magisk `META-INF`，通用兼容 **KernelSU / Magisk / APatch**。

### 2. 三种运行模式与严格安全边界
- **Mode A1 · 纯改关机电压（全机型统一默认）**：纯用户态幂等覆写 `/proc/oplus-votable/GAUGE_SHUTDOWN_VOLTAGE`，**免加载 `.ko`、零写电量计芯片、卸载零残留**；默认关闭 `real_soc` 防止 `chip_soc=0` 提前触发系统关机。
- **Mode A2 · 去除渐进锁容（免 `.ko`）**：自动读取本机 DTBO 0 循环出厂档，将 4 路电压投票器锁定回新机状态，无需修改循环或深放计数。
- **Mode B · 深度解耦校准（白名单按需加载）**：严格收紧至 **一加 13（`PJZ110` / `CPH2653` / `CPH2655`）** 与 **真我 GT7 Pro（`RMX5010`）** 两款纯高通 ADSP QBG 机型（不写外置 I2C 芯片 Data Flash）；**切回 Mode A1/A2 或恢复原厂时自动低电压安全校验、回写原厂值并当场 `rmmod uvctl`**，无需重启。

### 3. 54 款实测机型标定库与原生 Rust DTB 引擎
- 内置 **54 款实测机型（58 SKU）** 安全电压区间：覆盖 **43 款（47 SKU）** 硅碳 DDRC 机型与 **11 款** 非 DDRC 石墨/平板机型（自动 fail-closed 拒启保护）；未收录硅碳机型自动按本机 DTBO 推导安全范围并仅开放 Mode A。
- 原生大端二进制 DTB 解析器完整支持 4/6 温区、顶层与 `<battery_type>` 子节点优先级、`ddrc_strategy_0/1`、`1x/10x` 比例档、0 循环新机与 16 项防投毒校验。

### 4. 零硬编码内核模块 `uvctl.c` 与 5 世代 KMI 云端矩阵
- `uvctl.c` 升级为 6 路带函数边界保护的动态指令扫描 kprobe 与虚拟电量计抽象层，自动适配 ColorOS 14–17 ABI，仅依赖 **7 个最小 GKI 符号**，兼容 ARM64 kCFI 与 MTE/KASAN。
- 新增完整并发卸载锁与 `.ko_insmod_pending`（含父目录 `fsync`）防开机循环守卫，异常自动优雅降级 Mode A1。
- GitHub Actions 云端自动构建 **5 世代 GKI 内核矩阵**（`6.6-android15-8-4k`、`6.12-android16-6-4k`、`6.12-android16-5-4k`，及实验性 `6.1-android14-11-4k`、`6.18-android17-5-4k`），并内置 5 项打包门禁（`META-INF` / 静态 ELF / `.ko` ELF & CRC / `mksh -n` / `node --check`）与 19 项 Rust 宿主机单元测试。

### 5. 全新 ColorOS COUI 风格三页 WebUI
- **统一液态玻璃质感**：悬浮底栏与顶部 5 控件（版本徽章、主题切换、刷新、撤销、保存）统一三段透明渐变、四层内外阴影与 `::before` 6 段高光描边；移除旧版底栏滑块胶囊，升级为**整条底栏按压弹簧回弹 + 按住左右拖移跟手切换**。
- **顶部全局撤销 / 保存工作流**：草稿修改后在顶部右侧无缝切出「撤销 / 保存」液态动作组并动态避让左侧版本徽章，支持三页全局一键保存或撤销未保存改动。
- **边缘高斯模糊与弹窗零残影优化**：新增顶部/底部 **2 层裁剪递进边缘高斯模糊**（等效 4 层柔焦且大幅降低滚动 GPU 采样开销）；底部全宽滑出弹窗（硬件侦察 `recon`、运行日志、关于模块、确认提示）独立解耦 `4px` 背景模糊遮罩，配合关闭态 `content-visibility: hidden` 休眠、`@starting-style` 首次滑入保真与防穿透滚动锁，全程零残影。
- **并发健壮性与无障碍细节**：全面接入 `window.ksu.spawn` 异步桥接与 `renderSeq` / 防连点锁；同帧零闪烁日/夜主题切换；支持非激活 Tab `inert` 焦点隔离、`contain: layout style paint` 及 `prefers-reduced-motion` / `prefers-reduced-transparency` 降级。

---

## 从旧版 `uv2800`（v12.x）升级说明
- 建议先在旧版 `uv2800` 中执行「恢复原厂」并卸载重启，再刷入 `uvctl-universal-v13.0.0.zip`；
- 若此前曾启用写芯片功能且留有旧版原厂备份文件，首次启动会自动识别接管，并在 WebUI 首页与诊断页提示清理旧版残留。
