---
name: skyiphone
description: Control an iPhone or iOS Simulator in real time with ChatGPT Skydive through CLI, MCP, or the iOS MCP bridge. Use when the user wants to operate an iPhone ("打开设置", "open Settings", "run this task on my iPhone"), automate iOS UI testing, capture the screen, or connect an AI agent to a real iPhone via WebDriverAgent.
---

# skyiphone

`skyiphone` drives an iPhone or iOS Simulator through WebDriverAgent (WDA) and streams the screen to ChatGPT Skydive over WebRTC. It also exposes MCP tools and a local HTTP API so agents can list devices, capture screenshots, and run bounded tasks.

## When to use

- The user asks to operate an iPhone / iOS Simulator ("打开设置", "open Safari on my iPhone", "check battery usage").
- iOS UI automation, exploratory QA, or end-to-end app testing.
- Exposing iPhone control to MCP clients such as Claude Code, Codex, Cursor, Cline, Trae, or custom agents.
- Voice or text realtime sessions through Skydive (`--voice` / `--text`).

## iPhone quick workflow

1. **Diagnose the environment first:**
   ```sh
   skyiphone doctor --json
   ```
   Parse the JSON `checks[]` array. Each item has `id`, `status` (`ok` | `warn` | `fail`), `message`, optional `detail`, and an optional executable `fix` command. Run `fix` commands for `fail` items when non-interactive.

2. **Sign in (once):**
   ```sh
   skyiphone login
   # or reuse Codex credentials
   skyiphone login --import-codex
   ```
   Headless / SSH users can use `skyiphone login --manual`. A paid ChatGPT Plus / Pro / ProMax plan is required for Skydive realtime sessions; `403` responses usually mean the account lacks Skydive access or the session quota is exhausted.

3. **Check WebDriverAgent and list devices:**
   ```sh
   curl http://127.0.0.1:8100/status
   skyiphone devices --platform ios --json
   ```
   Start WDA on the simulator or paired iPhone first. On iOS 17+ physical devices, start a CoreDevice tunnel forwarding ports `8100` / `9100` (`pymobiledevice3 remote start-tunnel` or `go-ios tunnel start`).

4. **Run a bounded task (recommended for agents):**
   ```sh
   skyiphone run --ios \
     --device <UDID> \
     --wda-url http://127.0.0.1:8100 \
     --text "Open Settings and check battery usage" \
     --once --max-duration 60
   ```
   Useful options: `--speed default|ultrafast` (use `--speed ultrafast` only when lowest latency is worth up to 10x quota), `--model <slug>`, `--reasoning low|medium|high|xhigh`, `--no-codec-fallback`.

5. **Voice / continuous sessions:**
   ```sh
   skyiphone run --ios --device <UDID> --voice
   ```
   Keep `Ctrl+C` or `skyiphone stop --all` within reach; sessions have no built-in confirmation prompts.

## MCP and agent integration

- **iPhone MCP bridge** (recommended for iPhone agents):
  ```sh
  python3 scripts/ios_mcp.py
  ```
  WDA tools: `ios_list_devices`, `ios_screenshot`, `ios_run_task`.
  Manina AirPlay + Bluetooth tools: `manina_devices`, `manina_doctor`, `manina_screenshot`, `manina_run`, `manina_skydive`.
  Env: `SKYIPHONE_BIN`, `SKYIPHONE_WDA_URL` (default `http://127.0.0.1:8100`), `MANINA_BIN` (default `manina`).

- **Manina AirPlay backend** (no Xcode / Developer Mode):
  ```sh
  manina login
  manina iphone pair
  manina skydive "Open Settings" --phone iphone
  manina run "Open Settings and go to Wi-Fi" --phone iphone --json
  ```
  Install Manina separately (`curl -fsSL https://manina.ai/install.sh | sh` or `npm i -g manina`).

- **Built-in MCP server** (direct device tools + session control):
  ```sh
  skyiphone mcp
  skyiphone mcp install --agent codex
  skyiphone mcp install --agent claude
  skyiphone mcp install --agent cursor
  ```
  Tools include `list_devices`, `screenshot`, `tap`, `swipe`, `tap_text`, `launch_app`, `nav`, `start_session`, `send_instruction`, `stop_session`.

- **Local HTTP API:**
  ```sh
  skyiphone serve --addr 127.0.0.1:8787
  ```
  Endpoints: `GET /healthz`, `GET /v1/sessions`, `POST /v1/tasks`, `POST /stop`.

- **Skill installation:**
  ```sh
  skyiphone skill install --agent all
  ```

## Legacy / direct-device tools

Android / emulator and direct-device workflows remain available:

- `skyiphone up --voice --daemon`, `skyiphone status`, `skyiphone stop`
- `skyiphone nav home` and the direct MCP tools above
- `FLAG_SECURE` pages cannot be captured; `--secure-hint false` silences the warning.

## Safety

- Only automate devices and accounts you own or are authorized to control.
- There are no confirmation dialogs, app allowlists, or rate limits.
- Stop with `Ctrl+C`, `SIGTERM`, `skyiphone stop --all`, HTTP `POST /stop`, or MCP `stop_session`.
