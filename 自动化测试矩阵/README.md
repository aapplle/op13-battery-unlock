# 构建、门禁与测试说明（`uvctl` v13）

## 1. 统一构建与门禁入口：`build.sh`

`build.sh` 统一管理 Rust 单测/Lint/静态交叉编译、内核模块 `.ko` 编译、全套打包门禁校验与刷机包生成：

```bash
# 仅跑 Rust 单测 + Clippy + 编译纯静态 aarch64-musl bin/uvctl
bash 自动化测试矩阵/build.sh --rust

# 仅编译内核辅助模块 uvctl.ko（支持通过 KT / KO_OUT_NAME 指定其他 KMI 内核树）
bash 自动化测试矩阵/build.sh --ko

# 全量编译 + 全套门禁校验 + 打包 uvctl-v<ver>.zip
bash 自动化测试矩阵/build.sh --all --pack

# 跳过编译，仅对已有产物执行门禁校验并打包（供 CI 组装多 KMI 通用包）
bash 自动化测试矩阵/build.sh --pack-only
```

### 自动执行的 5 项打包门禁
1. **Magisk / KSU / APatch 通用刷机头校验**：检查 `META-INF/com/google/android/{update-binary,updater-script}`（含 `#MAGISK`）。
2. **纯静态 Rust 二进制校验**：`readelf` 校验 `AArch64` 且无 `PT_INTERP`。
3. **内核 `.ko` ELF/KMI 门禁**：校验 `.modinfo` `vermagic` 与文件名 KMI 匹配、`.gnu.linkonce.this_module` 大小与 `init_module`/`cleanup_module` 重定位偏移、`__versions` / `__version_ext_crcs` 全非零 CRC、导入符号严格处于 9 符号最小 GKI 白名单内（实际仅 7 个）。
4. **POSIX 壳脚本语法校验**：`mksh -n` / `sh -n` 校验全部 `*.sh` 与 `update-binary`。
5. **WebUI 前端语法校验**：`node --check 模块源目录/webroot/app.js`。

## 2. Rust 宿主机单元测试

```bash
cargo test && cargo clippy --all-targets -- -D warnings
```

覆盖范围：
- `dt.rs`：4 温区 / 6 温区、`1x / 10x` 比例档、顶层 / `<battery_type>` 优先级、0 循环新机 `(0,0)`、缺失温度室温回落、非单调/畸形表/多供应商歧义 fail-closed 防投毒测试；
- `device.rs`：58 SKU Profile 范围校验、Mode B 白名单硬锁（仅一加 13 与真我 GT7 Pro）、非 DDRC 机型 fail-closed、KMI 字符串解析；
- `votable.rs`：`0444 -> 0644 -> 0444` 幂等覆写与回读校验、禁用 voter (`en=0`) 忽略与前缀防碰撞；
- `service.rs`：Mode A1 零残留闭环、Mode A2 DDRC 归零、非白名单 Mode B 优雅降级、低电压拦截还原且不脏写配置、`fresh_vbat1_mv==0` 防 0 mV 写入、缺 votable fail-closed；
- `webui.rs`：严格参数校验、JSON 转义、`save`/`toggle` 事务回环；
- `sys.rs`：原子落盘、`flock` 互斥与 `display` FCC 缓存。

## 3. 真机辅助脚本
- `放电监测.sh`：ADB 脱离会话式低电放电记录脚本（每 15 秒记录单芯电压、系统电量、`chip_soc`、`vbat_uv`、`battery_rm`/`battery_fcc` 与温度）。
- `手机测试环境准备/`：可选的 GhostLock / 临时测试环境准备工具。
