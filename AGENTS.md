# AGENTS.md — op13-battery-unlock

本仓库是 `op13-battery-unlock` 的**唯一代码真源**（不要再建立平行开发副本）。

## 1. Git 工作流与脱敏红线
- **严禁直接向 `main` 提交或自主执行 `git push`**：所有开发与试错必须在功能分支（`feat/<任务>`）或独立 `git worktree` 中完成；确认全部验证通过后，由维护者审阅并通过 `git merge --squash feat/<任务>` 压平为单条干净提交合入 `main`。
- **本地私有数据边界**：测试日志、临时笔记、隐私正则黑名单与打包产物仅放 `.local/`、`自动化测试矩阵/results/` 或仓库根目录 `*.zip`（均已加入 `.gitignore`），严禁将本机用户名路径、设备序列号、内网 IP 或密钥提交入库。
- **Pre-commit 门禁**：仓库已挂载 `.git/hooks/pre-commit`，提交前自动校验 `noreply` 邮箱、禁止目录及暂存区敏感信息。

## 2. 目录与真源
- 内核模块唯一源码：`内核源码/uv2800.c`
- 打包模块根目录：`模块源目录/`（编译产物 `uv2800.ko` 同步到此）
- 上游编译用内核树：`编译用内核树`（本地通过软链指向共享内核工具链，或按 `fetch-kernel.sh` 拉取，不入库）
- 本地私有参考文档与历史归档：`/.local/docs/`（不入库）

## 3. 常用验证与构建命令
- 离线 DT 注入用例：`python3 自动化测试矩阵/dt_inject/run_cases.py`
- WebUI 宿主机冒烟测试：`sh 自动化测试矩阵/dev/webui_host_smoke.sh`
- 编译模块（仅编 `.ko`，不打 zip）：`./自动化测试矩阵/build.sh --no-zip`
- 编译并打包：`./自动化测试矩阵/build.sh`
- 注意：仅验证编译时若无源码变更，测试后注意还原 `模块源目录/uv2800.ko` 的时间戳污染（`git checkout -- 模块源目录/uv2800.ko`）。
