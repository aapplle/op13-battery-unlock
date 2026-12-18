# AGENTS.md — op13-battery-unlock

本仓库是 `op13-battery-unlock`（`uvctl`）的**唯一代码真源**（不要再建立平行开发副本）。

## 1. Git 工作流与脱敏红线
- **严禁直接向 `main` 提交或自主执行 `git push`**：所有开发与试错必须在功能分支（`feat/<任务>`）或独立 `git worktree` 中完成；确认全部验证通过后，由维护者审阅并通过 `git merge --squash feat/<任务>` 压平为单条干净提交合入 `main`。
- **纯构建产出不入库**：`模块源目录/bin/uvctl`、`模块源目录/bin/ko/*.ko`、根目录 `*.zip`、`target/`、`build/` 均已加入 `.gitignore`，由 `build.sh` 或 GitHub Actions 生成，严禁提交编译二进制入库。
- **本地私有数据边界**：测试日志、临时笔记与隐私正则黑名单仅放 `.local/` 或 `自动化测试矩阵/results/`，严禁将本机用户名路径、设备序列号、内网 IP 或密钥提交入库。
- **Pre-commit 门禁**：仓库已挂载 `.git/hooks/pre-commit`，提交前自动校验 `noreply` 邮箱、禁止目录及暂存区敏感信息。

## 2. 目录与真源
- 内核模块唯一源码：`内核源码/uvctl.c` + `内核源码/Makefile`
- 用户态 Rust 静态主控源码：`src/rust/`（`Cargo.toml` + `.cargo/config.toml`）
- 云端多 KMI 辅助：`tools/gen_symvers.py`、`abi/*.symvers`、`.github/workflows/release.yml`
- 打包模块骨架：`模块源目录/`（含 Magisk `META-INF/`、`customize.sh`、4 个薄包装脚本、COUI `webroot/`；构建产出落入 `bin/uvctl` 与 `bin/ko/<kmi>.ko`）
- 上游编译用内核树：`编译用内核树`（本地通过软链指向共享内核工具链，或按 `fetch-kernel.sh` 拉取，不入库）
- 本地私有参考文档与历史归档：`.local/docs/`（不入库）

## 3. 常用验证与构建命令
- Rust 单元测试与 Clippy：`cargo test && cargo clippy --all-targets -- -D warnings`
- 仅编译静态 `bin/uvctl`：`bash 自动化测试矩阵/build.sh --rust`
- 仅编译 `.ko`（不打 zip）：`bash 自动化测试矩阵/build.sh --ko`
- 全量编译 + META-INF/ELF/CRC/sh/JS 门禁 + 打包：`bash 自动化测试矩阵/build.sh --all --pack`
