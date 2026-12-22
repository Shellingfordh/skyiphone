#!/usr/bin/env python3
"""Minimal stdio MCP server exposing iPhone control through skyiphone + WDA."""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request
from typing import Any


SERVER_NAME = "skyiphone-ios"
SERVER_VERSION = "0.2.0"
PROTOCOL_VERSION = "2024-11-05"


def skyiphone_bin() -> str:
    return os.environ.get("SKYIPHONE_BIN", "skyiphone")


def manina_bin() -> str:
    return os.environ.get("MANINA_BIN", "manina")


def default_wda_url() -> str:
    return os.environ.get("SKYIPHONE_WDA_URL", "http://127.0.0.1:8100").rstrip("/")


def missing_binary(binary: str, install_hint: str) -> dict[str, Any]:
    return text_result(f"{binary} not found on PATH. {install_hint}", is_error=True)


def text_result(text: str, is_error: bool = False) -> dict[str, Any]:
    result: dict[str, Any] = {"content": [{"type": "text", "text": text}]}
    if is_error:
        result["isError"] = True
    return result


def run_command(cmd: list[str], timeout: float, missing_hint: str | None = None) -> dict[str, Any]:
    try:
        proc = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError:
        hint = missing_hint or f"Set SKYIPHONE_BIN or install {cmd[0]} on PATH."
        return text_result(f"{cmd[0]} binary not found: {cmd[0]!r}. {hint}", is_error=True)
    except subprocess.TimeoutExpired:
        return text_result(f"command timed out after {timeout:.0f}s: {' '.join(cmd)}", is_error=True)

    output = proc.stdout.strip()
    if proc.stderr.strip():
        output = f"{output}\n{proc.stderr.strip()}".strip()
    if proc.returncode != 0:
        return text_result(output or f"command exited with code {proc.returncode}", is_error=True)
    return text_result(output or "ok")


def tool_list_devices(args: dict[str, Any]) -> dict[str, Any]:
    _ = args
    return run_command([skyiphone_bin(), "devices", "--platform", "ios", "--json"], timeout=30)


def tool_screenshot(args: dict[str, Any]) -> dict[str, Any]:
    wda_url = str(args.get("wda_url") or default_wda_url()).rstrip("/")
    try:
        with urllib.request.urlopen(f"{wda_url}/screenshot", timeout=15) as resp:
            data = resp.read()
            content_type = resp.headers.get("Content-Type", "image/png").split(";")[0].strip()
    except urllib.error.HTTPError as exc:
        return text_result(f"WDA screenshot failed: HTTP {exc.code}", is_error=True)
    except Exception as exc:  # noqa: BLE001 - return error to MCP client
        return text_result(f"WDA screenshot failed: {exc}", is_error=True)

    if not data:
        return text_result("WDA returned an empty screenshot", is_error=True)
    if content_type not in ("image/png", "image/jpeg"):
        content_type = "image/png"
    return {
        "content": [
            {
                "type": "image",
                "data": base64.b64encode(data).decode("ascii"),
                "mimeType": content_type,
            },
            {"type": "text", "text": f"Captured iPhone screenshot from {wda_url}/screenshot"},
        ]
    }


def tool_run_task(args: dict[str, Any]) -> dict[str, Any]:
    text = str(args.get("text") or "").strip()
    if not text:
        return text_result("missing required argument: text", is_error=True)

    max_duration = args.get("max_duration", 60)
    try:
        max_duration = max(1, int(float(max_duration)))
    except (TypeError, ValueError):
        return text_result("max_duration must be a number", is_error=True)

    cmd = [
        skyiphone_bin(),
        "run",
        "--ios",
        "--text",
        text,
        "--once",
        "--max-duration",
        str(max_duration),
    ]
    device = args.get("device")
    if device:
        cmd += ["--device", str(device)]
    wda_url = args.get("wda_url")
    if wda_url:
        cmd += ["--wda-url", str(wda_url)]
    for key in ("speed", "model", "reasoning"):
        value = args.get(key)
        if value:
            cmd += [f"--{key}", str(value)]
    for key in ("max_long_edge", "fps", "bitrate"):
        value = args.get(key)
        if value is not None:
            cmd += [f"--{key.replace('_', '-')}", str(value)]

    return run_command(cmd, timeout=max_duration + 60)


MANINA_INSTALL_HINT = "Install Manina first: curl -fsSL https://manina.ai/install.sh | sh (or npm i -g manina)."


def tool_manina_devices(args: dict[str, Any]) -> dict[str, Any]:
    _ = args
    return run_command(
        [manina_bin(), "devices", "--json"],
        timeout=45,
        missing_hint=MANINA_INSTALL_HINT,
    )


def tool_manina_doctor(args: dict[str, Any]) -> dict[str, Any]:
    cmd = [manina_bin(), "doctor", "--json"]
    phone = args.get("phone")
    if phone:
        cmd += ["--phone", str(phone)]
    return run_command(cmd, timeout=90, missing_hint=MANINA_INSTALL_HINT)


def tool_manina_screenshot(args: dict[str, Any]) -> dict[str, Any]:
    import tempfile

    phone = args.get("phone")
    suffix = ".png"
    fd, path = tempfile.mkstemp(prefix="skyiphone-manina-", suffix=suffix)
    os.close(fd)
    try:
        cmd = [manina_bin(), "screen", path]
        if phone:
            cmd += ["--phone", str(phone)]
        result = run_command(cmd, timeout=45, missing_hint=MANINA_INSTALL_HINT)
        if result.get("isError"):
            return result
        try:
            with open(path, "rb") as handle:
                data = handle.read()
        except OSError:
            data = b""
        if not data:
            return text_result("manina screen did not produce an image", is_error=True)
        mime = "image/jpeg" if data[:2] == b"\xff\xd8" else "image/png"
        return {
            "content": [
                {
                    "type": "image",
                    "data": base64.b64encode(data).decode("ascii"),
                    "mimeType": mime,
                },
                {"type": "text", "text": f"Captured iPhone screen through Manina ({phone or 'default phone'})"},
            ]
        }
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass


def tool_manina_run(args: dict[str, Any]) -> dict[str, Any]:
    text = str(args.get("text") or "").strip()
    if not text:
        return text_result("missing required argument: text", is_error=True)
    cmd = [manina_bin(), "run", text, "--json"]
    phone = args.get("phone")
    if phone:
        cmd += ["--phone", str(phone)]
    mode = args.get("mode")
    if mode:
        cmd += ["--mode", str(mode)]
    max_steps = args.get("max_steps")
    if max_steps is not None:
        cmd += ["--max-steps", str(max_steps)]
    timeout = args.get("timeout", 600)
    try:
        timeout = max(30, int(float(timeout)))
    except (TypeError, ValueError):
        return text_result("timeout must be a number", is_error=True)
    return run_command(cmd, timeout=timeout + 30, missing_hint=MANINA_INSTALL_HINT)


def tool_manina_skydive(args: dict[str, Any]) -> dict[str, Any]:
    text = str(args.get("text") or "").strip()
    if not text:
        return text_result("missing required argument: text", is_error=True)
    cmd = [manina_bin(), "skydive", text]
    phone = args.get("phone")
    if phone:
        cmd += ["--phone", str(phone)]
    most = args.get("most")
    if most is not None:
        cmd += ["--most", str(most)]
    timeout = args.get("timeout", 300)
    try:
        timeout = max(30, int(float(timeout)))
    except (TypeError, ValueError):
        return text_result("timeout must be a number", is_error=True)
    return run_command(cmd, timeout=timeout + 30, missing_hint=MANINA_INSTALL_HINT)


TOOLS: list[dict[str, Any]] = [
    {
        "name": "ios_list_devices",
        "description": "List booted iOS Simulators and paired iPhones discovered by skyiphone.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "ios_screenshot",
        "description": "Capture the current iPhone screen through WebDriverAgent (WDA).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "wda_url": {
                    "type": "string",
                    "description": "WebDriverAgent base URL. Defaults to SKYIPHONE_WDA_URL or http://127.0.0.1:8100.",
                }
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "ios_run_task",
        "description": "Run a bounded ChatGPT Skydive task on an iPhone through WebDriverAgent.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Natural-language instruction for the iPhone."},
                "device": {"type": "string", "description": "iPhone / simulator UDID."},
                "wda_url": {"type": "string", "description": "WebDriverAgent base URL."},
                "max_duration": {
                    "type": "number",
                    "description": "Maximum task duration in seconds.",
                    "default": 60,
                },
                "speed": {"type": "string", "enum": ["default", "ultrafast"]},
                "model": {"type": "string"},
                "reasoning": {"type": "string", "enum": ["low", "medium", "high", "xhigh"]},
                "max_long_edge": {"type": "number"},
                "fps": {"type": "number"},
                "bitrate": {"type": "number"},
            },
            "required": ["text"],
            "additionalProperties": False,
        },
    },
    {
        "name": "manina_devices",
        "description": "List iPhones / Android phones reachable through the Manina CLI (AirPlay + Bluetooth backend).",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "manina_doctor",
        "description": "Run `manina doctor --json` to diagnose the AirPlay + Bluetooth iPhone connection.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "phone": {"type": "string", "description": "Phone selector such as iphone, iphone:main, or iphone:any."}
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "manina_screenshot",
        "description": "Capture the current iPhone screen through Manina (AirPlay mirroring, no WebDriverAgent needed).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "phone": {"type": "string", "description": "Phone selector such as iphone, iphone:main, or iphone:any."}
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "manina_run",
        "description": "Run a whole task with Manina's own phone-use model over AirPlay + Bluetooth (no Xcode or Developer Mode).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Natural-language task for the iPhone."},
                "phone": {"type": "string", "description": "Phone selector such as iphone, iphone:main, or iphone:any."},
                "mode": {"type": "string", "enum": ["ask", "auto", "always"]},
                "max_steps": {"type": "number"},
                "timeout": {"type": "number", "description": "Command timeout in seconds.", "default": 600},
            },
            "required": ["text"],
            "additionalProperties": False,
        },
    },
    {
        "name": "manina_skydive",
        "description": "Run a ChatGPT Skydive task on an iPhone through Manina's AirPlay + Bluetooth pipeline.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Natural-language task for Skydive."},
                "phone": {"type": "string", "description": "Phone selector such as iphone, iphone:main, or iphone:any."},
                "most": {"type": "number", "description": "Maximum number of steps for the Skydive task."},
                "timeout": {"type": "number", "description": "Command timeout in seconds.", "default": 300},
            },
            "required": ["text"],
            "additionalProperties": False,
        },
    },
]


def call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    handlers = {
        "ios_list_devices": tool_list_devices,
        "ios_screenshot": tool_screenshot,
        "ios_run_task": tool_run_task,
        "manina_devices": tool_manina_devices,
        "manina_doctor": tool_manina_doctor,
        "manina_screenshot": tool_manina_screenshot,
        "manina_run": tool_manina_run,
        "manina_skydive": tool_manina_skydive,
    }
    handler = handlers.get(name)
    if handler is None:
        return text_result(f"Unknown tool: {name}", is_error=True)
    return handler(args)


def handle_request(message: dict[str, Any]) -> dict[str, Any] | None:
    method = message.get("method")
    msg_id = message.get("id")
    params = message.get("params") or {}

    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            },
        }
    if method == "notifications/initialized":
        return None
    if method == "ping":
        return {"jsonrpc": "2.0", "id": msg_id, "result": {}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}}
    if method == "tools/call":
        name = str(params.get("name") or "")
        args = params.get("arguments") or {}
        if not isinstance(args, dict):
            result = text_result("arguments must be an object", is_error=True)
        else:
            result = call_tool(name, args)
        return {"jsonrpc": "2.0", "id": msg_id, "result": result}
    if msg_id is None:
        return None
    return {
        "jsonrpc": "2.0",
        "id": msg_id,
        "error": {"code": -32601, "message": f"Method not found: {method}"},
    }


def main() -> int:
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError as exc:
            response: Any = {
                "jsonrpc": "2.0",
                "id": None,
                "error": {"code": -32700, "message": f"Parse error: {exc}"},
            }
        else:
            if not isinstance(message, dict):
                response = {
                    "jsonrpc": "2.0",
                    "id": None,
                    "error": {"code": -32600, "message": "Invalid Request"},
                }
            else:
                response = handle_request(message)
        if response is not None:
            sys.stdout.write(json.dumps(response, ensure_ascii=False) + "\n")
            sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
