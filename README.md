# SkyiPhone

**English** · [中文](#中文)

> **Control a real iPhone with ChatGPT Skydive and expose it to any AI agent via CLI, MCP, or HTTP.**

SkyiPhone is an iPhone-focused fork of [skyphone](https://github.com/qybaihe/skyphone). It keeps the Rust real-time control core, adds WebDriverAgent (WDA) based iOS sessions, and integrates [Manina](https://github.com/Manina-AI/manina) as an optional AirPlay + Bluetooth backend for stock iPhones. An MCP bridge lets Claude Code, Codex, Cursor, Cline, Trae, and other MCP-compatible agents drive an iPhone with text or voice instructions.

> **中文简介**：SkyiPhone 是一个面向 iPhone 的实时控制工具。它把 iPhone 屏幕通过 WebDriverAgent 采集并编码为 H.264，经 WebRTC 接入 ChatGPT Skydive 的实时操控引擎；同时提供 CLI、MCP 和本地 HTTP API，让任意 AI Agent 都能用自然语言操控 iPhone。

---

## English

### Features

- **Two iPhone backends**:
  - **WDA** (native Rust): WebDriverAgent + Skydive over WebRTC.
  - **Manina** (optional, recommended for stock iPhones): AirPlay mirroring + Bluetooth HID, no Xcode or Developer Mode; Manina's own phone-use model or ChatGPT Skydive.
- **ChatGPT Skydive realtime sessions**: screen video + voice/text instructions over WebRTC (`/realtime/sd`).
- **Agent-native interfaces**:
  - CLI: `skyiphone run --ios ...`
  - MCP stdio server: `skyiphone mcp` (direct phone tools + session control)
  - iPhone MCP bridge: `scripts/ios_mcp.py` (`ios_list_devices`, `ios_screenshot`, `ios_run_task`, plus `manina_devices`, `manina_doctor`, `manina_screenshot`, `manina_run`, `manina_skydive`)
  - Local HTTP API: `skyiphone serve`
  - Bundled agent skill: `skyiphone skill install`
- **Pluggable models**: Skydive session models, Manina-4B-Lite through Manina, and `--speed`, `--model`, `--reasoning` overrides.
- **Bilingual docs** and a clean Apache-2.0 license.

### Requirements

- macOS with Xcode and WebDriverAgent (WDA backend), **or** macOS/Windows with Bluetooth + same Wi-Fi for the Manina AirPlay backend
- iPhone or iOS Simulator with **Developer Mode** enabled and the device trusted (WDA backend only)
- For a physical iPhone on iOS 17+ with WDA: a CoreDevice tunnel forwarding ports `8100` / `9100` (`pymobiledevice3 remote start-tunnel` or `go-ios tunnel start`)
- Rust **1.85+**, `pkg-config`, and `libopus` (`brew install opus pkg-config`)
- Python **3.9+** (only for the optional iPhone MCP bridge)
- Optional Manina CLI for the AirPlay + Bluetooth backend: `curl -fsSL https://manina.ai/install.sh | sh` or `npm i -g manina`
- An active paid **ChatGPT Plus / Pro / ProMax** subscription for Skydive realtime sessions (or a Manina account for `manina run`). Free ChatGPT accounts are not supported for realtime Skydive control.

### Build and install

```bash
git clone https://github.com/Shellingfordh/skyiphone.git
cd skyiphone

# Required on macOS so OpenH264 can find system headers
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"

# iOS support is behind the `ios` feature flag
cargo build --release --features ios

# Optional: install the `skyiphone` binary into ~/.cargo/bin
cargo install --path . --features ios
```

### Prepare WebDriverAgent

1. Start WebDriverAgent on the simulator or iPhone and expose its HTTP port on `127.0.0.1:8100`.
   - Simulator: build/run WDA with `CODE_SIGNING_ALLOWED=NO`; no Apple ID is required.
   - Physical iPhone: enable Developer Mode, trust the device, use a signed WDA build, and start the CoreDevice tunnel:
     ```bash
     pymobiledevice3 remote start-tunnel --udid <UDID>
     # or
     go-ios tunnel start
     ```
2. Verify WDA is reachable:
   ```bash
   curl http://127.0.0.1:8100/status
   ```
3. You can override the WDA URL with `--wda-url` or `SKYIPHONE_WDA_URL`.

> Note: the upstream iOS pipeline is verified on the iOS Simulator. Physical iPhone control works through WDA + CoreDevice tunnel but has higher capture/encode/action latency than Android's hardware-encoded path.

### Alternative: Manina AirPlay + Bluetooth backend (no Xcode, no Developer Mode)

SkyiPhone integrates with [Manina](https://github.com/Manina-AI/manina) as an optional backend for stock iPhones. Manina mirrors the iPhone to your Mac/Windows PC over **AirPlay**, sends taps and text over **Bluetooth HID**, and can drive the phone with either its own phone-use model (`manina run`) or ChatGPT Skydive (`manina skydive`). No Xcode, WebDriverAgent, Developer Mode, or signed helper app is needed.

1. Install Manina (separate project, BUSL-1.1; not bundled with SkyiPhone):
   ```bash
   curl -fsSL https://manina.ai/install.sh | sh
   # or
   npm i -g manina
   ```
2. Sign in and pair the iPhone once:
   ```bash
   manina login                    # Manina account for manina run
   manina login openai-codex       # optional: ChatGPT sign-in for Skydive
   manina iphone pair              # follow the guided Bluetooth + Screen Mirroring steps
   manina devices                  # verify the iPhone is reachable
   manina doctor                   # diagnose Bluetooth / mirroring / AssistiveTouch
   ```
   Enable **AssistiveTouch**, then choose **Control Centre → Screen Mirroring → Manina** on the same Wi-Fi.
3. Run tasks:
   ```bash
   # ChatGPT Skydive over AirPlay + Bluetooth
   manina skydive check
   manina skydive "Open Settings and check Wi-Fi" --phone iphone

   # Manina-4B-Lite planner/actor
   manina run "Open Settings and go to Wi-Fi" --phone iphone --json
   manina screen /tmp/iphone.png --phone iphone
   ```
4. Remote agents over Tailscale (Manina feature):
   ```bash
   manina remote setup
   ```
   Manina prints a short-lived onboarding link; a remote agent on your tailnet can then control the phone through the local Manina server.

SkyiPhone's MCP bridge exposes the Manina backend through `manina_devices`, `manina_doctor`, `manina_screenshot`, `manina_run`, and `manina_skydive` tools, so the same MCP client can choose between WDA and AirPlay + Bluetooth.

> Manina is a separate source-available project under BUSL-1.1; SkyiPhone only invokes its CLI/HTTP interface and does not include Manina code. Review its license before commercial use.

### Sign in to ChatGPT / Skydive

```bash
skyiphone login                   # Browser OAuth 2.0 PKCE
skyiphone login --import-codex    # Reuse existing Codex CLI credentials
skyiphone login --manual          # Headless / SSH: paste the callback URL
skyiphone login --status          # Show plan and credential status
skyiphone logout                  # Remove ~/.skyiphone/auth.json
```

### Run on iPhone

```bash
# Discover booted simulators / paired iPhones
skyiphone devices --platform ios --json

# Run one bounded text task
skyiphone run --ios \
  --device <UDID> \
  --wda-url http://127.0.0.1:8100 \
  --text "Open Settings and check the battery usage" \
  --once --max-duration 60

# Voice-driven interactive session
skyiphone run --ios --device <UDID> --voice

# Offline check of the WDA MJPEG -> OpenH264 -> WebRTC pipeline
skyiphone run --ios --device <UDID> --dry-run --dry-run-secs 3
```

Useful flags: `--speed default|ultrafast` (`ultrafast` can consume up to **10x** quota), `--model <slug>`, `--reasoning low|medium|high|xhigh`, `--max-long-edge`, `--fps`, `--bitrate`, `--no-codec-fallback`.

### Use from AI agents

#### 1. Built-in MCP server

```bash
# Print the bundled skill or install it for Codex / Claude / generic agents
skyiphone skill install --agent all

# Register the stdio MCP server
skyiphone mcp install --agent codex
skyiphone mcp install --agent claude
skyiphone mcp install --agent cursor

# Or run it directly
skyiphone mcp
```

Bundled MCP tools: `list_devices`, `screenshot`, `tap`, `swipe`, `tap_text`, `launch_app`, `nav`, `start_session`, `send_instruction`, `stop_session`.

#### 2. iPhone MCP bridge

For iPhone-specific tools, run the included Python stdio MCP server:

```bash
python3 scripts/ios_mcp.py
```

Environment variables:

- `SKYIPHONE_BIN`: path to the `skyiphone` binary (default: `skyiphone` on `PATH`)
- `SKYIPHONE_WDA_URL`: default WDA URL (default: `http://127.0.0.1:8100`)
- `MANINA_BIN`: path to the `manina` binary (default: `manina` on `PATH`)

Tools exposed:

- **WDA backend**
  - `ios_list_devices`: list simulators and paired iPhones (`skyiphone devices --platform ios --json`)
  - `ios_screenshot`: capture the current iPhone screen through WDA (`GET /screenshot`)
  - `ios_run_task`: run a bounded Skydive task on an iPhone (`skyiphone run --ios ... --once --max-duration ...`)
- **Manina AirPlay + Bluetooth backend**
  - `manina_devices`: list phones reachable through `manina devices --json`
  - `manina_doctor`: diagnose Bluetooth / mirroring / AssistiveTouch with `manina doctor --json`
  - `manina_screenshot`: capture the iPhone screen via `manina screen` (AirPlay mirroring)
  - `manina_run`: run a whole task with Manina's own phone-use model (`manina run ... --json`)
  - `manina_skydive`: run ChatGPT Skydive over AirPlay + Bluetooth (`manina skydive "TASK" --phone iphone`)

Example MCP client configuration:

```json
{
  "mcpServers": {
    "skyiphone-ios": {
      "command": "python3",
      "args": ["/absolute/path/to/skyiphone/scripts/ios_mcp.py"],
      "env": {
        "SKYIPHONE_BIN": "skyiphone",
        "SKYIPHONE_WDA_URL": "http://127.0.0.1:8100",
        "MANINA_BIN": "manina"
      }
    }
  }
}
```

This works with any MCP stdio client, including Claude Code / Desktop, Codex, Cursor, Cline, Trae, and custom agent frameworks.

#### 3. Local HTTP API

```bash
skyiphone serve --addr 127.0.0.1:8787
```

Endpoints:

- `GET /healthz`
- `GET /v1/sessions`
- `POST /v1/tasks` with `{"serial": "...", "text": "...", "wait_ms": 30000}`
- `POST /stop` with `{"serial": "..."}` or `{}`

Bind to `127.0.0.1` unless you add your own authentication/reverse proxy.

### Deployment notes

- Install the binary on the same Mac that runs WebDriverAgent and the CoreDevice tunnel (WDA backend), or on the Mac/Windows PC that runs Manina and mirrors the iPhone (AirPlay backend).
- Keep the iPhone unlocked and WDA running during WDA sessions; keep Bluetooth, AssistiveTouch, and Screen Mirroring active during Manina sessions.
- Keep credentials in `~/.skyiphone/auth.json` (mode `0600`); override with `SKYIPHONE_AUTH_FILE`. Manina credentials stay in its own config directory.
- `skyiphone doctor --json` checks the local environment and returns executable `fix` commands; `manina doctor --json` does the same for the AirPlay + Bluetooth backend.
- For Android/direct-device workflows, `skyiphone up --voice --daemon`, `skyiphone status`, and `skyiphone stop` remain available; `skyiphone nav home` and the direct MCP tools use the Android/scrcpy path.

### Safety and limitations

- There are **no built-in confirmation prompts, app allowlists, or rate limits**. Only automate devices and accounts you own or are authorized to control.
- Stop controls: `Ctrl+C`, `SIGTERM`, `skyiphone stop --all`, HTTP `POST /stop`, or MCP `stop_session`.
- `FLAG_SECURE` screens (banking/payment/password pages) cannot be captured; `--secure-hint false` silences the warning.
- Skydive requires a paid ChatGPT plan and uses ChatGPT's realtime endpoint; keep the CLI updated if the endpoint changes.
- WDA-based iOS control is slower than Android's zero-transcode scrcpy path and requires a signed WDA build on physical devices.
- Manina's AirPlay backend sends screen/instructions to Manina or OpenAI according to the command you run; it has its own safety modes (`--mode ask|auto|always`) and limits. Review Manina's data and license terms before use.

### License

SkyiPhone is licensed under the **Apache License 2.0**. It is based on [skyphone](https://github.com/qybaihe/skyphone) by qybaihe and contributors (dual-licensed MIT OR Apache-2.0 upstream); see [LICENSE](LICENSE) and [NOTICE](NOTICE) for attribution.

---

## 中文

### 项目简介

**SkyiPhone** 是一个用 **ChatGPT Skydive 操控 iPhone** 的实时工具，并把这套能力通过 CLI、MCP 和本地 HTTP API 开放给任意 AI Agent。

它基于 [skyphone](https://github.com/qybaihe/skyphone) 的 Rust 实时控制核心，并参考 [Manina](https://github.com/Manina-AI/manina) 的 iPhone AirPlay + 蓝牙方案：既支持 **WebDriverAgent (WDA)** 的 Skydive 实时会话，也可以把 Manina 作为可选后端，用 **AirPlay 镜像 + 蓝牙 HID** 操控未越狱、无需开发者模式的真机 iPhone。同时提供 Python MCP 桥接脚本，让 Claude Code、Codex、Cursor、Cline、Trae 等支持 MCP 的 Agent 直接用自然语言操作 iPhone。

### 主要能力

- **两种 iPhone 后端**：
  - **WDA（原生 Rust）**：WebDriverAgent 采集 + Skydive WebRTC
  - **Manina（可选，推荐真机）**：AirPlay 镜像 + 蓝牙 HID，无需 Xcode/开发者模式；可用 Manina 自己的手机模型或 ChatGPT Skydive
- 通过 ChatGPT Skydive 进行 **实时语音 / 文本任务**
- 多种 Agent 接入方式：
  - CLI：`skyiphone run --ios ...`
  - 内置 MCP：`skyiphone mcp`
  - iPhone MCP 桥接：`scripts/ios_mcp.py`（含 `manina_devices`、`manina_doctor`、`manina_screenshot`、`manina_run`、`manina_skydive`）
  - 本地 HTTP API：`skyiphone serve`
  - Agent Skill：`skyiphone skill install`
- 支持 `--speed`、`--model`、`--reasoning` 调节会话策略

### 环境要求

- macOS + Xcode + WebDriverAgent（WDA 后端），**或** macOS/Windows 且手机与电脑在同一 Wi-Fi、蓝牙可用（Manina AirPlay 后端）
- iPhone 或 iOS 模拟器；WDA 真机需开启 **开发者模式** 并信任电脑
- iOS 17+ 真机使用 WDA 时需要 CoreDevice tunnel 转发 `8100` / `9100` 端口：
  ```bash
  pymobiledevice3 remote start-tunnel --udid <UDID>
  # 或
  go-ios tunnel start
  ```
- Rust **1.85+**、`pkg-config`、`libopus`（`brew install opus pkg-config`）
- Python **3.9+**（仅 iPhone MCP 桥接需要）
- 可选 Manina CLI（AirPlay + 蓝牙后端）：`curl -fsSL https://manina.ai/install.sh | sh` 或 `npm i -g manina`
- 一个有效的付费 **ChatGPT Plus / Pro / ProMax** 订阅（Skydive 实时会话需要；`manina run` 则需要 Manina 账号；免费 ChatGPT 账号不支持实时控制）

### 构建与安装

```bash
git clone https://github.com/Shellingfordh/skyiphone.git
cd skyiphone

# macOS 上必须设置，OpenH264 编译需要
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"

# iOS 支持在 `ios` feature 后面
cargo build --release --features ios

# 可选：安装到 ~/.cargo/bin
cargo install --path . --features ios
```

### 准备 WebDriverAgent

1. 在模拟器或 iPhone 上启动 WebDriverAgent，并把 HTTP 端口暴露到 `127.0.0.1:8100`：
   - 模拟器：使用 `CODE_SIGNING_ALLOWED=NO` 构建/运行 WDA，不需要 Apple ID。
   - 真机：开启开发者模式、信任设备、使用已签名的 WDA，并启动 CoreDevice tunnel。
2. 验证 WDA：
   ```bash
   curl http://127.0.0.1:8100/status
   ```
3. 可通过 `--wda-url` 或环境变量 `SKYIPHONE_WDA_URL` 覆盖地址。

> 说明：上游 iOS 链路在 iOS 模拟器上验证过；真机通过 WDA + CoreDevice tunnel 可用，但采集/编码/动作延迟高于 Android 硬件编码链路。

### 另一种方案：Manina AirPlay + 蓝牙后端（无需 Xcode / 开发者模式）

SkyiPhone 参考并集成了 [Manina](https://github.com/Manina-AI/manina) 作为可选后端：Manina 通过 **AirPlay** 把 iPhone 画面镜像到 Mac/Windows，通过 **蓝牙 HID** 发送点击和文字，可以用 Manina 自己的手机模型（`manina run`）或 ChatGPT Skydive（`manina skydive`）操控真机。无需 Xcode、WebDriverAgent、开发者模式或签名辅助 App。

1. 安装 Manina（独立项目，BUSL-1.1，不随 SkyiPhone 打包）：
   ```bash
   curl -fsSL https://manina.ai/install.sh | sh
   # 或
   npm i -g manina
   ```
2. 登录并配对一次 iPhone：
   ```bash
   manina login                    # manina run 使用 Manina 账号
   manina login openai-codex       # 可选：Skydive 使用 ChatGPT 登录
   manina iphone pair              # 按引导完成蓝牙配对 + 屏幕镜像
   manina devices                  # 确认 iPhone 已连接
   manina doctor                   # 检查蓝牙 / 镜像 / AssistiveTouch
   ```
   在 iPhone 上开启 **辅助触控 (AssistiveTouch)**，然后在同一 Wi-Fi 下选择 **控制中心 → 屏幕镜像 → Manina**。
3. 运行任务：
   ```bash
   # 通过 AirPlay + 蓝牙运行 ChatGPT Skydive
   manina skydive check
   manina skydive "打开设置并查看 Wi-Fi" --phone iphone

   # 用 Manina-4B-Lite 规划/执行
   manina run "打开设置并进入 Wi-Fi" --phone iphone --json
   manina screen /tmp/iphone.png --phone iphone
   ```
4. 通过 Tailscale 开放给远程 Agent（Manina 功能）：
   ```bash
   manina remote setup
   ```
   Manina 会输出短期 onboarding 链接，同一 tailnet 内的远程 Agent 即可通过本地 Manina 服务操控手机。

SkyiPhone 的 MCP 桥接已暴露 Manina 后端工具：`manina_devices`、`manina_doctor`、`manina_screenshot`、`manina_run`、`manina_skydive`，同一个 MCP 客户端可以在 WDA 与 AirPlay + 蓝牙两种后端间选择。

> Manina 是独立的 source-available 项目（BUSL-1.1），SkyiPhone 只调用其 CLI/HTTP 接口，不包含 Manina 源码；商业使用前请阅读其许可证。

### 登录 ChatGPT / Skydive

```bash
skyiphone login                   # 浏览器 OAuth 2.0 PKCE
skyiphone login --import-codex    # 复用本机 Codex CLI 登录
skyiphone login --manual          # SSH/无浏览器：粘贴回调 URL
skyiphone login --status          # 查看套餐与登录状态
skyiphone logout                  # 删除 ~/.skyiphone/auth.json
```

### 运行 iPhone 任务

```bash
# 发现已启动的模拟器 / 已配对 iPhone
skyiphone devices --platform ios --json

# 执行一条有界文本任务
skyiphone run --ios \
  --device <UDID> \
  --wda-url http://127.0.0.1:8100 \
  --text "打开设置并查看电池用量" \
  --once --max-duration 60

# 语音交互会话
skyiphone run --ios --device <UDID> --voice

# 离线检查 WDA MJPEG -> OpenH264 -> WebRTC 链路
skyiphone run --ios --device <UDID> --dry-run --dry-run-secs 3
```

常用参数：`--speed default|ultrafast`（`ultrafast` 最多消耗 **10 倍** 额度）、`--model <slug>`、`--reasoning low|medium|high|xhigh`、`--max-long-edge`、`--fps`、`--bitrate`、`--no-codec-fallback`。

### 接入更多 AI Agent

#### 1. 内置 MCP 服务

```bash
# 安装内置 Skill 到 Codex / Claude / 通用 Agent 目录
skyiphone skill install --agent all

# 注册 MCP 服务
skyiphone mcp install --agent codex
skyiphone mcp install --agent claude
skyiphone mcp install --agent cursor

# 或直接运行
skyiphone mcp
```

内置工具：`list_devices`、`screenshot`、`tap`、`swipe`、`tap_text`、`launch_app`、`nav`、`start_session`、`send_instruction`、`stop_session`。

#### 2. iPhone 专用 MCP 桥接

```bash
python3 scripts/ios_mcp.py
```

环境变量：

- `SKYIPHONE_BIN`：`skyiphone` 可执行文件路径（默认使用 `PATH` 里的 `skyiphone`）
- `SKYIPHONE_WDA_URL`：默认 WDA 地址（默认 `http://127.0.0.1:8100`）
- `MANINA_BIN`：`manina` 可执行文件路径（默认使用 `PATH` 里的 `manina`）

提供工具：

- **WDA 后端**
  - `ios_list_devices`：列出模拟器和已配对 iPhone
  - `ios_screenshot`：通过 WDA 截取当前 iPhone 屏幕
  - `ios_run_task`：在 iPhone 上执行一条有界 Skydive 任务
- **Manina AirPlay + 蓝牙后端**
  - `manina_devices`：列出 `manina devices --json` 可见的手机
  - `manina_doctor`：检查蓝牙 / 镜像 / AssistiveTouch
  - `manina_screenshot`：通过 AirPlay 镜像截取 iPhone 屏幕
  - `manina_run`：用 Manina 手机模型执行完整任务
  - `manina_skydive`：通过 AirPlay + 蓝牙运行 ChatGPT Skydive 任务

MCP 客户端配置示例：

```json
{
  "mcpServers": {
    "skyiphone-ios": {
      "command": "python3",
      "args": ["/absolute/path/to/skyiphone/scripts/ios_mcp.py"],
      "env": {
        "SKYIPHONE_BIN": "skyiphone",
        "SKYIPHONE_WDA_URL": "http://127.0.0.1:8100",
        "MANINA_BIN": "manina"
      }
    }
  }
}
```

Claude Code / Desktop、Codex、Cursor、Cline、Trae 以及自研 MCP 客户端都可以直接接入。

#### 3. 本地 HTTP API

```bash
skyiphone serve --addr 127.0.0.1:8787
```

接口：

- `GET /healthz`
- `GET /v1/sessions`
- `POST /v1/tasks`：`{"serial": "...", "text": "...", "wait_ms": 30000}`
- `POST /stop`：`{"serial": "..."}` 或 `{}`

默认只监听 `127.0.0.1`；如需对外暴露，请自行加鉴权或反向代理。

### 部署与运行注意事项

- WDA 后端把二进制装在运行 WebDriverAgent 和 CoreDevice tunnel 的那台 Mac 上；AirPlay 后端装在运行 Manina、能蓝牙配对并镜像 iPhone 的 Mac/Windows 上。
- WDA 会话期间保持 iPhone 解锁、开发者模式开启、WDA 运行；Manina 会话期间保持蓝牙、辅助触控和屏幕镜像开启。
- 登录凭据保存在 `~/.skyiphone/auth.json`（权限 `0600`），可用 `SKYIPHONE_AUTH_FILE` 覆盖；Manina 凭据保存在它自己的配置目录。
- `skyiphone doctor --json` 检查本机环境并返回可执行 `fix` 命令；`manina doctor --json` 检查 AirPlay + 蓝牙链路。
- Android / 直连设备路径仍保留 `skyiphone up --voice --daemon`、`skyiphone status`、`skyiphone stop`、`skyiphone nav home` 等命令。

### 安全与限制

- **没有内置确认弹窗、应用白名单或频率限制**，请只操作你有权控制的设备与账号。
- 停止方式：`Ctrl+C`、`SIGTERM`、`skyiphone stop --all`、HTTP `POST /stop`、MCP `stop_session`。
- `FLAG_SECURE` 页面（银行/支付/密码页）无法截屏；可用 `--secure-hint false` 关闭提示。
- Skydive 需要付费 ChatGPT 套餐并依赖其实时接口，接口变化时需更新 CLI。
- WDA 路径的延迟高于 Android 零转码 scrcpy 路径；真机需要签名 WDA。
- Manina 的 AirPlay 后端会根据所执行命令把屏幕/指令发送给 Manina 或 OpenAI；它有自己的安全模式（`--mode ask|auto|always`）和限制，使用前请阅读其数据与许可证条款。

### 许可证

SkyiPhone 采用 **Apache License 2.0** 许可证。项目基于 [skyphone](https://github.com/qybaihe/skyphone)（上游为 MIT OR Apache-2.0 双许可），归属信息见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。
