<p align="center">
  <picture>
    <source media="(max-width: 600px) and (prefers-color-scheme: light)" srcset=".github/assets/banner-phone-light.svg">
    <source media="(max-width: 600px)" srcset=".github/assets/banner-phone.svg">
    <source media="(prefers-color-scheme: light)" srcset=".github/assets/banner-light.svg">
    <img src=".github/assets/banner.svg" width="100%" alt="Reformed Agent：Hermes Agent 的 Rust 移植版，无需 Python 或 Node.js 即可运行。像素风格的锤子敲击铁砧，旁边是 Reformed Agent 的粗衬线字标。">
  </picture>
</p>

<div align="center">

[![CI](https://github.com/yungSNAT/reformed-agent/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/ci.yml?query=branch%3Amain) [![Codecov](https://codecov.io/gh/yungSNAT/reformed-agent/branch/main/graph/badge.svg)](https://app.codecov.io/gh/yungSNAT/reformed-agent/tree/main) [![Mutation score (cron notifications)](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FyungSNAT%2Freformed-agent%2Fmain%2F.github%2Fmutation-score%2Fbadge.json)](.github/mutation-score/report.md) [![Audit](https://github.com/yungSNAT/reformed-agent/actions/workflows/audit.yml/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/audit.yml?query=branch%3Amain) [![SonarCloud](https://sonarcloud.io/api/project_badges/measure?project=yungSNAT_reformed-agent&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=yungSNAT_reformed-agent)<br> [![VirusTotal lookup](.github/assets/badges/virustotal.svg)](https://www.virustotal.com/gui/home/search)
[![rust: 1.100.1](.github/assets/badges/rust.svg)](docs/releases/v0.25.0.md#rust-11001) [![licence: MIT](.github/assets/badges/licence.svg)](#许可证)

[![CodeQL](https://github.com/yungSNAT/reformed-agent/actions/workflows/github-code-scanning/codeql/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/github-code-scanning/codeql) [![OpenSSF Scorecard](https://img.shields.io/ossf-scorecard/github.com/yungSNAT/reformed-agent?label=Scorecard&labelColor=000000&style=flat)](https://scorecard.dev/viewer/?uri=github.com/yungSNAT/reformed-agent)

[English](README.md) | [简体中文](README.zh-CN.md) | [Español](README.es.md)

</div>

> 本文是 [README.md](README.md) 的精简译文；英文 README 内容完整，并始终保持最新。

## 简介

Reformed Agent 是基于 Hermes Agent 的 Rust 优先自主代理运行时，可以在命令行中使用，也可以通过聊天平台使用。它以 Rust 二进制文件的形式安装，不需要 Python 或 Node.js 运行时。它以与 `NousResearch/hermes-agent` 实现功能对等为目标，并提供可靠性、安全性和运维监督方面的控制。相比之下，上游的源码安装程序会额外安装 Python 3.14、Node.js、npm、pnpm、ripgrep 和 FFmpeg；不过，调用其他程序的工具（例如用 FFmpeg 处理视频，或某些 MCP 服务器所需的 `npx`）仍然需要对应的程序。

## 为什么用 Rust

- **单个二进制文件**：代理循环、工具、网关、技能和 CLI/TUI 都以 Rust 原生实现，运行时不依赖 Python 或 Node.js。
- **体积小、启动快**：在 2026 年 12 月 12 日于一台 x86_64 Linux 机器上进行的基准测试中，与 Hermes Agent v1.0.2 相比，安装后的体积小 25.3 倍（43,504,416 B 对 1,100,662,323 B），冷启动执行 `--version` 快 25.7 倍（60.111 ms 对 1,544.649 ms）。这些只是单台机器上的启动和体积数据，并非全面的速度比较。测试方法和与其他工具的对比见英文 README 的 [Footprint](README.md#footprint) 一节。

与上游及同类工具的逐项对比表只保留在英文版中：[Against Hermes Agent](README.md#against-hermes-agent)、[Against OpenClaw](README.md#against-openclaw)。项目当前状态见 [Status](README.md#status)。

## 安装

### 预编译二进制文件

Linux 和 macOS（`x86_64`、`aarch64`）：

```bash
curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh -o install.sh
bash install.sh
```

Windows（`x86_64`，PowerShell）：

```powershell
irm https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.ps1 -OutFile install.ps1
.\install.ps1
```

Homebrew（macOS 和 Linux）：

```bash
test -d "$(brew --repository local/reformed)/Formula" || brew tap-new --no-git local/reformed
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/latest/download/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb" ||
  curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/packaging/homebrew/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb"
brew install local/reformed/reformed-agent
```

Debian、Ubuntu、Fedora 和 Rocky Linux（`x86_64`、`aarch64`）：从 v0.22.0 之后的第一个版本起，每个版本还会为每种架构提供 `.deb` 和 `.rpm` 包（v0.22.0 本身没有）。它们会把 `reformed` 安装到 `/usr/bin`，请使用系统包管理器（具备管理员权限）安装：

```bash
dpkg -i reformed-agent-linux-x86_64.deb     # Debian, Ubuntu (installs or upgrades)
rpm -U reformed-agent-linux-x86_64.rpm      # Fedora, Rocky Linux, RHEL
```

`x86_64` 包使用静态 musl 构建，可安装在任何 glibc 系统上；`aarch64` 包使用 glibc 构建，需要 glibc 2.39 或更高版本。安装前请先用 `SHA256SUMS` 校验文件。卸载命令为 `dpkg --purge reformed-agent` 或 `rpm -e reformed-agent`。这些包不运行任何脚本。

**校验与签名。** `install.sh` 和 [`scripts/install.ps1`](./scripts/install.ps1) 在解包前会用发布中的 `SHA256SUMS` 校验文件；如果 `PATH` 中有 `cosign`，还会校验 `SHA256SUMS` 的签名。v0.22.0 之后的版本使用 cosign 3 签名，请用 cosign 3.0 或更高版本校验。设置 `HERMES_REQUIRE_SIGNATURE=true` 后，无法通过这种方式校验的安装会被拒绝。`install.sh` 会拒绝低于 3.1.3 的 cosign（2.x 系列为低于 2.6.5），因为旧版本可能接受伪造的签名包。

在启用新名称的第一个版本发布之前，安装程序和 Homebrew 会把 v0.22.0 的二进制文件以 `reformed` 为名安装；它仍使用 v0.22.0 的主目录 `~/.hermes-agent-ultra` 和欢迎界面。

**原地更新。** 在 Linux 或 macOS 上运行 `reformed update --apply`。它只安装由 `yungSNAT/reformed-agent` 发布工作流签名的版本，需要 `PATH` 中有 cosign 3.1.3 或更高版本（2.x 系列为 2.6.5 或更高版本），并把旧二进制文件保留为 `reformed.previous`。它会拒绝预发布版本、降级和主版本变更，也不会更新由 Homebrew、Nix、cargo 或系统包管理器安装的副本，且不支持 Windows；这些情况请使用安装程序或包管理器。只运行 `reformed update` 时，仅报告是否有新版本。

每个发布压缩包都附带构建来源证明。v0.22.0 的 Linux 压缩包名为 `hermes-linux-x86_64.tar.gz`，启用新名称后为 `reformed-agent-linux-x86_64.tar.gz`：

```bash
gh attestation verify hermes-linux-x86_64.tar.gz --repo yungSNAT/reformed-agent
```

### 容器镜像

v0.23.1 之后的版本还会发布 Linux 镜像（`amd64`、`arm64`），基于 Debian 13，内含 `sh`、`bash` 和 `git`。`<version>` 是不带 `v` 的版本号，`latest` 指向最高的稳定版本。镜像以用户 10000 运行，配置档案保存在 `/data`；使用绑定挂载时请加上 `--user "$(id -u):$(id -g)"`。

```bash
docker run --rm ghcr.io/yungsnat/reformed-agent:<version> --version
```

如何用 cosign 3.1.3 或更高版本和 GitHub CLI 校验镜像的签名、构建来源和 SBOM，并按摘要运行镜像，见 [Container image](README.md#container-image)。

### 桌面应用

从 v0.23.0 起，可以在 [Releases](https://github.com/yungSNAT/reformed-agent/releases) 下载桌面安装包，并用 `SHA256SUMS` 校验：Windows x86_64 用 MSI，Apple 芯片 Mac 用 DMG，Linux x86_64 用 AppImage。如果 Windows 安装完成后 v0.23.0 无法打开，请安装 [v0.23.1](./docs/releases/v0.23.1.md) 或更高版本。在 Linux 上，AppImage 需要 `libxkbcommon-x11` 才能在 X11 下打开窗口；Debian 或 Ubuntu 可使用管理员权限运行 `apt install libxkbcommon-x11-0` 安装 `libxkbcommon-x11-0` 包。

```bash
chmod +x reformed-desktop-linux-x86_64.AppImage
./reformed-desktop-linux-x86_64.AppImage
```

关闭窗口后让当前轮次继续运行的方法，见 [Keep a turn running after closing the window](README.md#keep-a-turn-running-after-closing-the-window)。

### 从旧版本升级

安装更名后的发行版之前，请先用当前安装的命令停止正在运行的网关（v0.22.0 为 `hermes-ultra gateway stop`；如有 macOS launchd 服务，还需运行 `hermes-ultra gateway uninstall`）。不要想当然地使用 `hermes`：它可能是上游 Hermes 的命令，会停止或卸载上游的网关。默认主目录现在是 `~/.reformed-agent`；如果它还没有配置档案，而旧的默认目录 `~/.hermes-agent-ultra` 有，所有命令都会继续使用旧目录，不会移动、复制或删除任何文件。要继续使用现有配置档案，请设置 `HERMES_HOME`。完整步骤（包括计划任务、压缩规则和 launchd 任务）见 [Upgrading an existing install](README.md#upgrading-an-existing-install)。

### 从源码安装

```bash
cargo install --git https://github.com/yungSNAT/reformed-agent hermes-cli --locked --bin reformed
```

安装后运行 `reformed setup`。上游的 `hermes` 命令可以与 Reformed Agent 共存。

### 从检出的仓库安装

```bash
git clone https://github.com/yungSNAT/reformed-agent.git
cd reformed-agent
bash scripts/install.sh
```

安装程序会先查找匹配的预编译发布包；如果当前目标平台没有发布包，则在检出目录中用 `cargo` 从源码构建。可以用 `INSTALL_DIR=/usr/local/bin` 指定安装路径，加上 `--setup` 则会在安装后运行设置向导。

## 快速开始

更简短的入门指南见 [README_QUICKSTART.md](./README_QUICKSTART.md)。

设置：

```bash
reformed setup
```

交互式会话：

```bash
reformed
```

默认情况下，每个 Hermes 主目录同时只能运行一个交互式会话，以免并行的 TUI 会话共享同一状态。确实需要并行时，运行 `HERMES_ALLOW_PARALLEL_INTERACTIVE=1 reformed`。

单次查询：

```bash
reformed chat --query "summarize this repository"
```

`chat --query-file <path>` 从不超过 4 MiB 的 UTF-8 文件读取提示词，`--query-file -` 则从标准输入读取。单次运行可以用 `--max-turns <N>` 和 `--max-cost <USD>` 设定仅对该次运行有效的上限，例如 `reformed -z "fix the failing test" --max-turns 20 --max-cost 0.50`。被这两个参数中止时，退出码为 3。费用上限是根据每次回复报告的用量和模型标价得出的估算值，并在每次回复后检查，因此实际花费最多可能超出一次回复。完整规则和退出码表见英文 README 的 [Use](README.md#use) 一节。

在前台运行网关。没有配置聊天平台时，网关只处理定时任务（cron）和 HTTP webhook；用 `reformed gateway setup` 启用平台：

```bash
reformed gateway run
```

深度诊断包：

```bash
reformed doctor --deep --snapshot --bundle
```

### 从 Hermes 迁移

```bash
reformed migrate                            # plan only: lists each item and writes nothing
reformed migrate --apply                    # migrate into a new home
reformed migrate --apply --into-existing    # add to a home that already exists
```

它会迁移 `config.yaml`、`.env`、`state.db` 中的会话、`memories/`、`skills/`、`SOUL.md`、`plugins/`、`cron/jobs.json` 和 `scripts/`，但不迁移 `auth.json`，需要重新登录各提供商。它不会覆盖 Reformed 主目录中已有的任何内容。定时任务写入后处于暂停状态，因为 Reformed 按 UTC 解读时间表；请检查每个任务的时间，再用 `reformed cron resume <id>` 启动。详见 [Migrating from Hermes](README.md#migrating-from-hermes)。

### 从 Claude Code 或 Codex 导入

```bash
reformed import-agent claude-code            # plan only: lists each item and writes nothing
reformed import-agent claude-code --apply    # import
reformed import-agent codex --apply          # the same for Codex
```

它导入记忆、MCP 服务器和技能，从不读取这两个代理的凭据，也不覆盖已有内容。看起来像密钥的环境变量、请求头、记忆条目或技能会被跳过并列出，需要手动添加。详见 [Importing from Claude Code or Codex](README.md#importing-from-claude-code-or-codex)。

## 主要功能

- Rust 原生的核心运行时：代理循环、工具、网关、技能和基于 Ratatui 的 CLI/TUI。
- 多提供商推理路由，支持 OAuth 登录流程。
- 一流的本地和自托管后端：Ollama、llama.cpp/llamafile、vLLM、MLX、Apple ANE 端点、SGLang、TGI、LM Studio、LMDeploy、LocalAI、KoboldCpp、text-generation-webui、TabbyAPI。
- 17 个内置聊天平台，以及 API 服务器和 webhook。
- 终端后端：所有构建都包含本地、Docker、SSH 和 Singularity。构建中不包含 Modal 和 Daytona；如果配置了它们，命令和文件操作会报错停止，而不会改为在本地运行。
- 定时任务、MCP、ACP、技能和子代理。
- 记忆：内置记忆，以及 ContextLattice 与外部记忆提供商的融合。
- 运行时策略引擎、会话分支与时间回溯、工具调用模拟器。
- 运维工具：深度 `doctor` 快照、重放追踪、上游同步与对等性门禁。
- 从 v0.23.0 起提供桌面应用。
- 不再提供批量轨迹生成和强化学习训练工具：原有的 `rl_*` 工具及其批处理程序只报告模拟运行，并在不调用模型的情况下写入固定文本，因此已被移除。

本分支相对上游的具体改动见 [What Reformed changes](README.md#what-reformed-changes)，完整功能列表见 [Runtime features](README.md#runtime-features)。

## 配置

- 默认主目录是 `~/.reformed-agent`。可用 `HERMES_HOME` 指定其他目录；未设置 `HERMES_HOME` 时，也接受 `REFORMED_AGENT_HOME`。主配置文件是 `config.yaml`，密钥保存在主目录的 `.env` 中。配置示例见 [`cli-config.yaml.example`](./cli-config.yaml.example)。
- 代理会加载项目和人设上下文文件：`SOUL.md`、`AGENTS.md`、`DESIGN.md`、`.hermes.md` / `HERMES.md`、`MEMORY.md` / `USER.md`。
- 本地后端无需 API 密钥，`reformed setup` 中即可选择；端点地址可用 `OLLAMA_BASE_URL` 等环境变量覆盖。详见 [docs/local-backends.md](./docs/local-backends.md)。
- Mem0 记忆：运行 `reformed memory setup mem0 --mode selfhosted --host http://127.0.0.1:24220 -y`。只有当自托管服务器要求认证时才加上 `--api-key ...`。
- Nous Portal：运行 `reformed setup --portal` 完成 OAuth 设置，用 `reformed portal info` 查看当前状态。仍可为单个工具使用自己的密钥。详见 [Skip API-key collection With Nous Portal](README.md#skip-api-key-collection-with-nous-portal)。
- MCP：服务器较多时，可在 `config.yaml` 中设置 `mcp_tool_mode: gateway`，模型只会看到一个用于搜索和调用的 `mcp` 工具。详见 [docs/mcp.md](./docs/mcp.md)。

## 安全

- 技能在安装前和使用前都会经过安全扫描。技能防护模式：`strict`（默认）、`relaxed`（只拦截破坏性的 `rm` 操作）、`off`。
- 工具执行策略模式：`off`、`audit`（记录本应拦截的调用，但仍放行）、`simulate`、`enforce`；预设：`strict`、`balanced`、`dev`、`relaxed`。
- 安全默认值适用于所有入口（包括 `reformed` CLI）：当 `HERMES_SKILL_GUARD_MODE` 和 `HERMES_GUARD_MODE` 未设置或为空时，技能防护默认为 `strict`；当 `HERMES_TOOL_POLICY_PRESET` 和 `HERMES_TOOL_POLICY_MODE` 未设置或为空时，工具策略默认为 `enforce` 模式下的 `relaxed` 预设。如需使用 `off`、`dev` 或 `audit`，请显式设置对应变量；CLI 不会覆盖你配置的值。
- `security.tool_guard` 可以指定一个使用 Claude Code PreToolUse 钩子格式的程序；设置后，本地终端命令、`write_file`、`patch` 和定时任务脚本都会先询问它，只有明确允许时才运行。
- 已加载的密钥值会被精确匹配：名称表明是凭据的环境变量（如 `*_API_KEY`、`*_TOKEN`）以及 `config.yaml` 中凭据类键的值，在工具输出中显示为 `***`；参数中包含这些值的工具调用会被拒绝。少于 8 个字符的值、短单词、路径、`${VAR}` 引用和文档中的占位符不计入；经过编码或被拆分的副本不会被匹配。
- 追踪和日志中的敏感字段会被脱敏；另有针对路径遍历、不安全文件操作和运行时边界违规的防护。

详见 [Security Posture](README.md#security-posture) 和 [安全指南](./website/docs/user-guide/security.md)。请通过 [SECURITY.md](./SECURITY.md) 中说明的私密渠道报告漏洞，不要提交公开 issue。

## 文档

本分支的指南都在仓库中，目前还没有发布文档网站。[`website/docs`](./website/docs) 下的用户指南继承自 Hermes Agent 和最初的 Rust 移植版，只有部分内容针对本分支更新过；与 README 不一致时，以 README 为准。以下文档均为英文。

- [README_QUICKSTART.md](./README_QUICKSTART.md)：安装、设置和第一次会话。
- [安装故障排除](./docs/installer-troubleshooting.md)：`command not found` 等安装问题。
- [MCP](./docs/mcp.md)：连接 MCP 服务器，以及通过 MCP 提供 Reformed 的工具。
- [本地后端](./docs/local-backends.md)：本地和自托管模型端点。
- [会话生命周期](./docs/session-lifecycle.md)：会话保存在哪里、归谁所有。
- [安全](./website/docs/user-guide/security.md)：命令审批、工具防护和其他控制。
- [对等性报告](./docs/parity/README.md)、[上游同步](./docs/upstream-sync.md) 和 [决策记录](./docs/decisions/README.md)：如何衡量与上游的对等性、如何引入上游改动，以及相关决策。
- [一个轮次如何运行](./docs/architecture/how-a-turn-runs.md)：从提示词到回答，以及负责每一步的文件。
- [CONTRIBUTING.md](./CONTRIBUTING.md)：开发环境、PR 规则和禁止桩代码的门禁。

## 参与贡献

仓库本地 CI 是开发和发布的权威门禁；GitHub Actions 只是它的托管镜像。请在 Linux 上运行（不支持 Windows）：

```bash
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target} cargo run --locked -q -p hermes-parity-tools -- run-repo-ci
```

对等性治理测试使用 pytest 9.2.0；如果该环境的 Python 不是 `python3`，请设置 `PARITY_PYTHON`。Rust 工具链版本固定在 [`rust-toolchain.toml`](./rust-toolchain.toml) 中。开始之前请阅读 [CONTRIBUTING.md](./CONTRIBUTING.md)，了解环境搭建、PR 要求、对等性规则和完整性门禁。欢迎在 [Discussions](https://github.com/yungSNAT/reformed-agent/discussions) 中提问和交流想法。

## 许可证

本项目以 MIT 许可证发布。见 [LICENSE](./LICENSE)、[NOTICE](./NOTICE) 和 [UPSTREAM_ATTRIBUTION.md](./UPSTREAM_ATTRIBUTION.md)。

---

<p align="center"><sub>Post tenebras lux.<br>作者：<a href="https://github.com/yungSNAT">yungSNAT</a>。<i>Ad gloriam eius, non meam.</i></sub></p>
