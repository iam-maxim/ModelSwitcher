# ModelSwitcher

![ModelSwitcher](src-tauri/icons/128x128@2x.png)

[![Release](https://img.shields.io/github/v/release/iam-maxim/ModelSwitcher)](https://github.com/iam-maxim/ModelSwitcher/releases)
[![License: GPLv3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Build](https://github.com/iam-maxim/ModelSwitcher/actions/workflows/build.yml/badge.svg)](https://github.com/iam-maxim/ModelSwitcher/actions/workflows/build.yml)


**[简体中文](#简体中文) | [English](#english)**

> 把你的所有模型供应商和模型放进同一个「订阅池」，启用任意 AI 编程工具时直接勾选复用——一次配置，处处可用。

## 界面预览 | Screenshots

| Agent 配置中心 / Agent Configuration           | 订阅池 / Subscription Pool           |
| ------------------------------------------ | --------------------------------- |
| ![Agent 配置中心](docs/screenshots/agents.png) | ![订阅池](docs/screenshots/pool.png) |

| MCP 中心 / MCP Center | Skills 中心 / Skills Center |
| --- | --- |
| ![MCP 中心](docs/screenshots/mcp.png) | ![Skills 中心](docs/screenshots/skills.png) |

| 用量分析 / Usage Analytics                  |
| --------------------------------------- |
| ![用量分析](docs/screenshots/analytics.png) |

---

## 简体中文

### 为什么要做 ModelSwitcher？

之前一直在使用 `cc-switch`，但用久了总觉得很折腾：每换一个或者新装一个 AI 编程工具（Harness / Agent），都得把模型供应商、API Key 和模型列表再填一遍。手头的订阅账号和供应商一多，在不同工具之间来回复制配置、挑模型，就变成了一件非常麻烦的事。

所以做 **ModelSwitcher** 的想法很简单：

1. **先把所有资源收进一个池子（订阅池）**——不管你有多少家供应商、多少个订阅或 API Key，统一加进来维护一次。
2. **用哪个工具，就直接从池子里挑**——当你启用某个 Agent / Harness 时，直接从订阅池勾选想用的模型和供应商即可，彻底告别在不同工具之间重复配置。

顺带把日常同样让人头疼的 **MCP 服务器、Skills 技能库、额度监控、思考档位映射和用量统计** 也整合在了一个桌面应用里。

### 你能用它做什么

- **统一订阅池，一次录入到处复用**
  集中管理各家模型供应商账号与 API Key，自动拉取模型列表并补全上下文长度、推理能力等参数。后台自动刷新各订阅的剩余额度或余额，macOS 上还可以在顶部菜单栏托盘里一眼看清额度状态。
- **Agent 配置中心，按需勾选即刻生效**
  自动识别本机已安装的 AI 编程工具，一键启用或停用。支持把**多个不同供应商的模型混搭**到同一个 Agent 里，拖拽即可调整使用顺序，还能自动或手动映射思考档位。每次写入配置前都会自动备份原文件，改完可预览、随时可一键还原。
- **两种接入方式，按习惯自由切换**
  - **本地路由**：把工具指向本机内置路由，由 ModelSwitcher 自动完成供应商选择与 OpenAI / Anthropic 协议互通。换模型、调优先级都即时生效，不用反复改写工具配置。
  - **直写配置**：把勾选好的模型和密钥直接写进对应工具的原生配置文件，不经过任何本地中转。
- **MCP 与 Skills 一处同步**
  统一管理本地命令或远程 URL 类型的 MCP 服务器，以及中央 Skills 技能库（支持从 skills.sh 搜索安装与更新）。扫描本机已有配置后，一键分发到你正在使用的各个 Agent，不再逐个工具折腾。
- **用量与成本看板**
  直观查看本地路由下的真实 Token 消耗、请求次数、缓存命中率、估算成本、生成速度和首字延迟；遇到报错时点开状态码即可查看详情，方便快速定位问题。
- **轻量、顺手的桌面体验**
  支持明暗主题、高对比度与自定义强调色、开机静默自启，以及通过 S3 或 iCloud 在多台设备间加密同步配置。

### 3 步快速上手

1. **下载安装**：前往 [GitHub Releases](https://github.com/iam-maxim/ModelSwitcher/releases) 下载对应安装包：
   - macOS（Apple Silicon）：`.dmg`
   - Windows x64：`.msi` 安装包或便携版 `.zip`
   - Windows ARM64：便携版 `.zip`
2. **把供应商放进「订阅池」**：添加你的订阅账号或 API Key，按需拉取模型列表。
3. **在「Agent」里勾选模型并同步**：开启你正在用的编程工具，直接从订阅池勾选想要的模型、拖拽排序，点击「同步配置」即可开始使用（选择本地路由时，记得在标题栏打开「路由」开关）。

### 支持的 Agent / Harness（16 款）

OpenCode · Claude Code · Claude Desktop · Codex · omp · Pi (Pi Desktop) · Antigravity · Grok Build CLI · DeepSeek Harness · Qwen Code · WorkBuddy · Kimi Code · MiMo Code · ZCode · Kilo Code · Step Code

### 内置模型供应商

OpenCode Zen · DeepSeek · StepFun 阶跃星辰 · Command Code · Grok (xAI OAuth) · GLM 智谱 · MiniMax · 小米 MiMo · 任意自定义 Provider（也支持在 `~/.modelswitcher/plugins/providers/` 放入 JSON 扩展更多服务商）。

### 数据安全与隐私

- **完全本地化**：所有配置、备份与日志均保存在本机 `~/.modelswitcher/` 目录，不收集任何遥测数据。
- **密钥加密保存**：API Key 使用本机生成的主密钥加密存放在本地数据库中；仅在你发起模型调用或刷新额度时发送给对应的上游服务商（直写模式下会写入对应工具的本地配置文件）。
- **本机隔离 & 可随时回退**：本地路由仅监听 `127.0.0.1`，不对外网开放；每次修改工具配置前都会自动备份原文件，随时可以恢复。

<details>
<summary>开发者指南（技术栈、源码构建与项目结构）</summary>

#### 技术栈

- 前端：React 19 · TypeScript · Vite 8 · Ant Design 6 · @ant-design/charts · react-countup
- 后端：Rust · Tauri 2 · rusqlite (SQLite) · reqwest (rustls) · tokio · serde
- 平台：macOS / Windows / Linux（CI 当前发布 macOS Apple Silicon 与 Windows 安装包，Linux 可按下方步骤自行构建）

#### 从源码构建

前置依赖：

- [Bun](https://bun.sh/)（推荐）或 Node.js 20.19+ / 22.12+
- Rust stable 工具链
- Tauri 2 平台依赖（macOS 需 Xcode Command Line Tools；Windows 需 WebView2 与 MSVC；Linux 需 `webkit2gtk` 等，详见 [Tauri 官方文档](https://v2.tauri.app/start/prerequisites/)）

```bash
# 安装依赖并启动开发模式
bun install
bun run tauri dev

# 构建安装包
bun run tauri build

# 仅启动前端界面调试（Tauri 原生 API 不可用）
bun run dev
```

使用 npm 亦可：`npm install`、`npm run tauri dev`、`npm run tauri build`。

#### 本地数据目录（`~/.modelswitcher/`）

| 路径 | 说明 |
| --- | --- |
| `data.db` | SQLite 数据库（订阅、Agent 绑定、MCP、Skills、用量日志、设置） |
| `.master.key` | 本机生成的 32 字节主密钥 |
| `backups/` | 各 Agent 原始配置备份 |
| `skills/` | 中央 Skills 目录 |
| `plugins/providers/` | 自定义 Provider 插件 |
| `logs/app.log` | 运行日志 |
| `models_dev_cache.json` | models.dev 模型参数缓存 |

#### 项目结构

```text
src/                    React 前端（pages / components / api / store / theme）
src-tauri/
  src/lib.rs            Tauri 命令注册与应用启动
  src/agents/           16 款 Agent 适配器、配置读写与备份
  src/providers/        供应商适配器、上游请求与额度查询
  src/gateway/          本地 HTTP 路由网关与请求管线
  src/protocol/         OpenAI / Anthropic 协议互转
  src/storage/          SQLite 持久化存储
  src/ops/              核心业务编排（订阅、Agent、MCP、Skills、用量）
  src/cloud_sync/       S3 / iCloud 加密云同步
  src/analytics.rs      用量统计聚合
  src/modelsdev.rs      models.dev 模型参数补全
  src/crypto.rs         本地主密钥加密
```

</details>

### 许可证

本项目基于 [GNU General Public License v3.0](LICENSE) 开源。

---

## English

**[简体中文](#简体中文) | [English](#english)**

> Put all your model providers and models into one **Subscription Pool**, then simply pick what you need whenever you enable any AI coding tool—configure once, reuse everywhere.

### Why I Built ModelSwitcher

I used `cc-switch` before, and over time it felt tedious: every time I switched to or added a new AI coding harness/agent, I had to set up the same model providers, API keys, and model lists all over again. Once you juggle multiple providers and subscriptions, repeating that setup across every tool quickly becomes a chore.

The idea behind **ModelSwitcher** is simple:

1. **Keep every provider and model in one shared pool (Subscription Pool)** — add your subscriptions and API keys once, in one place.
2. **Pick from the pool when you enable an agent** — turn on any harness/agent and simply check the providers and models you want to use with it, with zero duplicate setup.

Along the way, it also brings together the other pieces you normally configure over and over: **MCP servers, Skills, quota tracking, thinking-level mapping, and usage analytics**.

### What You Can Do

- **One Subscription Pool, Reused Everywhere**
  Keep all your providers and API keys in one place, pull model catalogs automatically, and fill in context limits and reasoning capabilities via models.dev. Quotas and balances refresh automatically in the background—and on macOS, you can check subscription quotas right from the menu bar tray.
- **Agent Configuration Center**
  Automatically detects installed AI coding tools and lets you enable or disable them in one click. Mix models from **multiple providers** inside a single agent, drag to set priority, and map thinking levels automatically or manually. Every sync backs up your original config first, with full preview and one-click restore.
- **Two Connection Modes**
  - **Local Routing**: Point the agent to ModelSwitcher's local router for automatic provider selection and seamless OpenAI / Anthropic protocol translation. Reorder or swap models anytime without rewriting agent configs.
  - **Direct Config**: Write your chosen providers, keys, and models straight into the agent's native config file with no local proxy in between.
- **Unified MCP & Skills Management**
  Register local-command or remote-URL MCP servers and maintain a central Skills library (with search, install, and updates from skills.sh). Scan existing setups and sync them across all your tools in one click.
- **Usage & Cost Analytics**
  Track token consumption, request counts, cache hit rates, estimated costs, generation speed, and time-to-first-token for locally routed traffic—and click any error badge to inspect details.
- **Polished Desktop Experience**
  Light/dark themes, high contrast and custom accent colors, silent launch at login, and encrypted multi-device sync via S3 or iCloud.

### Get Started in 3 Steps

1. **Download**: Grab the installer from [GitHub Releases](https://github.com/iam-maxim/ModelSwitcher/releases):
   - macOS (Apple Silicon): `.dmg`
   - Windows x64: `.msi` installer or portable `.zip`
   - Windows ARM64: portable `.zip`
2. **Fill your Subscription Pool**: Add your subscription accounts or API keys and fetch their model lists.
3. **Pick models for your Agents**: Enable the tools you use, check the models you want from the pool, drag to order them, and click **Sync config** (if using local routing, toggle **Routing** on in the title bar).

### Supported Agents / Harnesses (16)

OpenCode · Claude Code · Claude Desktop · Codex · omp · Pi (Pi Desktop) · Antigravity · Grok Build CLI · DeepSeek Harness · Qwen Code · WorkBuddy · Kimi Code · MiMo Code · ZCode · Kilo Code · Step Code

### Built-in Providers

OpenCode Zen · DeepSeek · StepFun · Command Code · Grok (xAI OAuth) · Zhipu GLM · MiniMax · Xiaomi MiMo · Custom Provider (plus extensible JSON provider plugins under `~/.modelswitcher/plugins/providers/`).

### Privacy & Security

- **Local-first**: All data, backups, and logs stay on your machine under `~/.modelswitcher/`. Zero telemetry.
- **Encrypted keys**: API keys are encrypted at rest with a locally generated master key and are only sent to the upstream providers you configure (or written to the agent's local config in Direct Config mode).
- **Loopback-only & reversible**: The local router binds exclusively to `127.0.0.1`, and every config sync backs up your original files so you can restore anytime.

<details>
<summary>Developer Guide (Tech Stack, Building from Source & Project Layout)</summary>

#### Tech Stack

- Frontend: React 19 · TypeScript · Vite 8 · Ant Design 6 · @ant-design/charts · react-countup
- Backend: Rust · Tauri 2 · rusqlite (SQLite) · reqwest (rustls) · tokio · serde
- Platforms: macOS / Windows / Linux (CI publishes macOS Apple Silicon and Windows builds; Linux can be built locally)

#### Building from Source

Prerequisites:

- [Bun](https://bun.sh/) (recommended) or Node.js 20.19+ / 22.12+
- Stable Rust toolchain
- Tauri 2 platform dependencies (see [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/))

```bash
# Install dependencies and run in dev mode
bun install
bun run tauri dev

# Build installers
bun run tauri build

# Frontend-only dev server (Tauri native APIs unavailable)
bun run dev
```

npm works too: `npm install`, `npm run tauri dev`, `npm run tauri build`.

#### Local Data Directory (`~/.modelswitcher/`)

| Path | Description |
| --- | --- |
| `data.db` | SQLite database (subscriptions, agent bindings, MCP, skills, usage logs, settings) |
| `.master.key` | Locally generated 32-byte master key |
| `backups/` | Backups of each agent's original config |
| `skills/` | Central skills directory |
| `plugins/providers/` | Custom provider plugins |
| `logs/app.log` | Application log |
| `models_dev_cache.json` | Cached model metadata from models.dev |

#### Project Layout

```text
src/                    React frontend (pages / components / api / store / theme)
src-tauri/
  src/lib.rs            Tauri command registration and app bootstrap
  src/agents/           16 agent adapters, config read/write, and backups
  src/providers/        Provider adapters, upstream requests, and quota queries
  src/gateway/          Local HTTP routing gateway and request pipeline
  src/protocol/         OpenAI / Anthropic protocol translation
  src/storage/          SQLite persistence
  src/ops/              Core orchestration (subscriptions, agents, MCP, skills, usage)
  src/cloud_sync/       Encrypted S3 / iCloud sync
  src/analytics.rs      Usage aggregation
  src/modelsdev.rs      models.dev metadata sync
  src/crypto.rs         Local master-key encryption
```

</details>

### License

This project is licensed under the [GNU General Public License v3.0](LICENSE).
