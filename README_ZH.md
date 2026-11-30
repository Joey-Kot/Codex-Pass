# Codex-Pass

[English](README.md) | 简体中文

Codex-Pass 是一个使用 ChatGPT 账户凭据访问 Codex 模型的本地代理。它为兼容 OpenAI API 的客户端提供 Responses 和 Chat Completions 接口，也支持官方 Codex 客户端通过内置 OpenAI Provider 接入。代理提供录音转写和实时语音对话，也可转发独立联网搜索、图像生成和图像编辑请求，并自动刷新令牌。通过命令行可以查询各账户的周配额和模型目录、查看或兑换重置券，并从 SQLite 请求日志生成用量报表。

## 下载

| 平台 | 下载 | SHA-256 |
| --- | --- | --- |
| Linux x86_64 | [linux-x86_64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-x86_64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-x86_64.tar.gz.sha256) |
| Linux arm64 | [linux-arm64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-arm64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-arm64.tar.gz.sha256) |
| Windows x86_64 | [windows-x86_64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-x86_64.zip) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-x86_64.zip.sha256) |
| Windows arm64 | [windows-arm64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-arm64.zip) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-arm64.zip.sha256) |
| macOS x86_64 | [macos-x86_64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-x86_64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-x86_64.tar.gz.sha256) |
| macOS arm64 | [macos-arm64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-arm64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-arm64.tar.gz.sha256) |

## 使用方法

### API 路由

两个入口可以在同一个代理进程中使用。Codex-Pass 会用代理配置的认证文件向上游发起请求。 [音频和图像接口及示例](#音频和图像接口)

| Base URL | 适用客户端 | 访问方式 |
| --- | --- | --- |
| `http://127.0.0.1:8317/v1` | 兼容 OpenAI API 的客户端、Codex 自定义 Provider | 发送通过 `--key` 或 `CODEXPASS_KEY` 配置的任意一个本地 Bearer Key。 |
| `http://127.0.0.1:8317/codex` | 使用内置 OpenAI Provider 并通过 ChatGPT 登录的 Codex | 通过 `--codex` 启用，客户端可直接访问。 |

#### OpenAI 兼容入口（`/v1`）

将客户端的 Base URL 设为 `http://127.0.0.1:8317/v1`，API Key 填写代理已配置的任意一个 Key。

| 方法和路径 | 用途 |
| --- | --- |
| `POST /v1/responses` | 提交 Responses API 请求。代理对请求做 Codex 上游兼容处理，支持 SSE 流式输出和单个 JSON 响应。 |
| `POST /v1/chat/completions` | 提交 Chat Completions 请求。代理将 `messages` 转成 Responses 输入，再把结果转换为 Chat Completions 格式。 |
| `GET /v1/models` | 获取上游 Codex 模型目录，包含模型指令和能力配置。JSON 使用 Codex 模型目录格式。 |

```bash
curl http://127.0.0.1:8317/v1/responses \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-6-luna","input":"你好"}'

curl http://127.0.0.1:8317/v1/chat/completions \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-6-luna","messages":[{"role":"user","content":"你好"}]}'
```

两个推理接口都可以通过 `stream: true` 接收实时 SSE 事件。

用 Codex 自定义 Provider 接入时，将客户端的环境变量 `CODEX_PASS_KEY` 设为代理已配置的任意一个 Key。在 `~/.codex/config.toml` 中，将 `model_provider` 放在第一个 TOML 表之前。如果已有 `[features]` 表，把 `api_key_model_discovery` 合并进去。

```toml
model_provider = "codex_pass"

[features]
api_key_model_discovery = true

[model_providers.codex_pass]
name = "Codex Pass"
base_url = "http://127.0.0.1:8317/v1"
wire_api = "responses"
env_key = "CODEX_PASS_KEY"
model_catalog_url = "http://127.0.0.1:8317/v1/models"
supports_standalone_web_search = true
```

#### Codex 内置 OpenAI Provider 入口（`/codex`）

用 `--codex` 启动代理，Codex 客户端保持 ChatGPT 登录。在 `~/.codex/config.toml` 的第一个 TOML 表之前加入以下设置。

```toml
model_provider = "openai"
openai_base_url = "http://127.0.0.1:8317/codex"
```

| 方法和路径 | 用途 |
| --- | --- |
| `POST /codex/responses` | 转发 Codex 原生推理请求。代理保留原始请求字节，支持 zstd 压缩。WebSocket 探测会收到 HTTP 426，Codex 据此切换到 HTTP/SSE。 |
| `GET /codex/models` | 供内置 Provider 自动发现模型目录。 |

请求体上限为 128 MiB，接收到的请求体和解压后的请求体分别受此限制。

两种 Codex 配置都需移除生效的 `model_catalog_json` 覆盖并重启客户端，才能获取远程目录。客户端在另一台机器上运行时，改用它能访问的代理地址。两个模型目录接口在 `client_version` 缺失或为空时使用 `0.166.0`，并保留显式传入的版本和其他查询参数。 [Base URL 配置](https://learn.chatgpt.com/docs/config-file/config-advanced) · [模型目录说明](https://learn.chatgpt.com/docs/model-catalogs)

#### Web Search（联网搜索）

通过 `POST /v1/alpha/search` 或 `POST /codex/alpha/search` 单独执行联网搜索。查询放在 JSON 的 `commands.search_query` 中。由 Codex 自动调用时，客户端和所选模型都需支持独立联网搜索，搜索模式也需允许调用。上面的自定义 Provider 已声明 `supports_standalone_web_search = true`。 [Codex 搜索请求格式](https://github.com/openai/codex/blob/rust-v0.166.0/codex-rs/codex-api/src/search.rs)

```bash
curl http://127.0.0.1:8317/v1/alpha/search \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data-binary @- <<'JSON'
{
  "id": "d95493fa-2a91-4e1e-a1b1-934bca0fb441",
  "model": "gpt-6.1-sol",
  "commands": {"search_query": [{"q": "Rust Duration", "domains": ["doc.rust-lang.org"]}]},
  "settings": {"external_web_access": true}
}
JSON
```

联网搜索遵循各自路由前缀的鉴权规则。代理原样转发 Codex JSON，启用 SQLite 日志时会记录上游上报的 Token 用量。

#### 健康检查（`GET /healthz`）

用无需认证的 `GET /healthz` 做存活探测。本地 HTTP 服务正常响应时返回 HTTP 200 和 `{"status":"ok"}`。

```bash
curl --fail --silent --show-error http://127.0.0.1:8317/healthz
```

### 音频和图像接口

| 功能 | 接口 |
| --- | --- |
| [录音转写](#录音转写) | `POST /v1/audio/transcriptions` |
| [实时转写](#实时转写) | `WS /v1/realtime?intent=transcription` |
| [WebSocket 语音对话](#websocket-语音对话) | `WS /v1/realtime?model=...` |
| [WebRTC 语音对话](#webrtc-语音对话) | `POST /v1/realtime/calls` |
| [图像生成](#图像生成) | `POST /v1/images/generations` · `POST /codex/images/generations` |
| [图像编辑](#图像编辑) | `POST /v1/images/edits` · `POST /codex/images/edits` |

这六项功能都使用代理配置的 ChatGPT 登录凭证。示例使用默认监听地址，将 `sk-local-secret` 换成本地 API Key。启用 `--codex` 后，可将图像 JSON 示例路径中的 `/v1` 换成 `/codex`，并去掉本地鉴权头。

#### 录音转写

用 multipart 表单上传录音，填写 `file` 和 `model`。实际转写模型由 ChatGPT 选择。可选的 `language`、`prompt` 和 `temperature` 会转发给上游。

```bash
curl --fail-with-body http://127.0.0.1:8317/v1/audio/transcriptions \
  -H 'Authorization: Bearer sk-local-secret' \
  -F 'file=@clip.wav' \
  -F 'model=gpt-transcribe'
```

上游一次性返回最终转写文本。默认响应为 `{"text":"..."}`，也可用 `response_format=text` 返回纯文本。请求流式输出、时间戳、字幕、说话人标注或 `logprobs` 会收到 HTTP 400。文件受代理的请求体上限约束。

#### 实时转写

用 `input_audio_buffer.append` 分段发送 Base64 编码的 24 kHz 单声道 PCM16LE，录音结束后发送 `input_audio_buffer.commit`。下面的示例每次发送 40 毫秒音频，同时接收并显示转写增量。两个 WebSocket 示例都读取 `input.wav`。先准备一段短录音，并在虚拟环境中安装 Python 客户端。

```bash
python3 -m venv .venv
.venv/bin/python -m pip install 'websockets>=14'
ffmpeg -i clip.wav -ar 24000 -ac 1 -c:a pcm_s16le input.wav
```

浏览器可以使用 `realtime` 和 `openai-insecure-api-key.<本地 API Key>` 两个 WebSocket 子协议完成握手鉴权。

将示例保存为 `transcribe_ws.py`，运行 `.venv/bin/python transcribe_ws.py`。

```python
import asyncio
import json
import wave
from base64 import b64encode

from websockets.asyncio.client import connect


async def main():
    url = "ws://127.0.0.1:8317/v1/realtime?intent=transcription"
    headers = {"Authorization": "Bearer sk-local-secret"}
    async with connect(url, additional_headers=headers) as ws:
        await ws.send(json.dumps({
            "type": "session.update",
            "session": {"type": "transcription"},
        }))

        async def upload():
            with wave.open("input.wav", "rb") as recording:
                while chunk := recording.readframes(960):
                    await ws.send(json.dumps({
                        "type": "input_audio_buffer.append",
                        "audio": b64encode(chunk).decode("ascii"),
                    }))
                    await asyncio.sleep(0.04)
            await ws.send(json.dumps({"type": "input_audio_buffer.commit"}))

        async def receive():
            async for raw in ws:
                event = json.loads(raw)
                kind = event["type"]
                if kind == "conversation.item.input_audio_transcription.delta":
                    print(event["delta"], end="", flush=True)
                elif kind == "conversation.item.input_audio_transcription.completed":
                    print("\nFinal transcript:", event["transcript"])
                    return
                elif kind in {"error", "conversation.item.input_audio_transcription.failed"}:
                    raise RuntimeError(event["error"]["message"])
            raise RuntimeError("Connection closed before transcription completed")

        await asyncio.gather(upload(), receive())


asyncio.run(main())
```

最终文字见 `conversation.item.input_audio_transcription.completed`。每段通过 ChatGPT 的 `/backend-api/dictation/stream` 建立最长 5 分钟的 WebSocket 听写会话，同一条客户端 WebSocket 可以继续转写下一段。完成事件里的时长按该段实际发送的音频计算。会话接受转写模型名以兼容 SDK，报表按该段配置的模型和时长估算费用。实际模型由 ChatGPT 选择。[实时转写协议](https://developers.openai.com/api/docs/guides/realtime-transcription)

#### WebSocket 语音对话

直连上游 Codex WebSocket 实测返回 HTTP 403。Codex-Pass 通过上游 WebRTC 通话桥接客户端 WebSocket，代理主机需能通过 UDP 访问上游。输入和输出均支持 24 kHz 单声道 PCM16LE（`audio/pcm`）以及 8 kHz 单声道 G.711（`audio/pcmu` 或 `audio/pcma`）。

下面的示例提交 `input.wav`，请求模型回答，并把回复音频保存为 `reply.wav`。将示例保存为 `voice_ws.py`，运行 `.venv/bin/python voice_ws.py`。

```python
import json
import wave
from base64 import b64decode, b64encode
from time import sleep

from websockets.sync.client import connect


url = "ws://127.0.0.1:8317/v1/realtime?model=gpt-realtime-1.5"
headers = {"Authorization": "Bearer sk-local-secret"}
with connect(url, additional_headers=headers) as ws:
    def send(kind, **fields):
        ws.send(json.dumps({"type": kind, **fields}))

    def receive():
        event = json.loads(ws.recv(timeout=30))
        if event["type"] == "error":
            raise RuntimeError(event["error"]["message"])
        return event

    pcm = {"type": "audio/pcm", "rate": 24000}
    send("session.update", session={
        "type": "realtime",
        "output_modalities": ["audio"],
        "audio": {
            "input": {"format": pcm, "turn_detection": None},
            "output": {"format": pcm},
        },
    })
    while receive()["type"] != "session.updated":
        pass

    with wave.open("input.wav", "rb") as recording:
        while chunk := recording.readframes(960):
            send("input_audio_buffer.append", audio=b64encode(chunk).decode("ascii"))
            sleep(0.04)
    send("input_audio_buffer.commit")
    send("response.create")

    with wave.open("reply.wav", "wb") as reply:
        reply.setnchannels(1)
        reply.setsampwidth(2)
        reply.setframerate(24000)
        while True:
            event = receive()
            if event["type"] == "response.output_audio.delta":
                reply.writeframesraw(b64decode(event["delta"]))
            elif event["type"] == "response.output_audio_transcript.done":
                print(event["transcript"])
            elif event["type"] == "response.done":
                if event["response"]["status"] != "completed":
                    raise RuntimeError(f"Response {event['response']['status']}")
                break
```

实时播放时，可把 `response.output_audio.delta` 的音频增量依次交给播放器，最终字幕见 `response.output_audio_transcript.done`。将 `session.audio.input.turn_detection` 设为 `{"type":"server_vad"}` 后，服务端会自动断句、提交音频并发起回复。[Realtime WebSocket 指南](https://developers.openai.com/api/docs/guides/voice-websockets)

#### WebRTC 语音对话

用带双向音轨和 `oai-events` 数据通道的 WebRTC 连接生成 SDP offer。等 ICE 候选收集完成后，将本地 SDP 保存为 `offer.sdp`，并保持该连接打开。下面用 multipart 表单提交 offer 和会话配置。

```bash
curl --fail-with-body -D - -o answer.sdp \
  -H 'Authorization: Bearer sk-local-secret' \
  -F 'sdp=<offer.sdp;type=application/sdp' \
  -F 'session={"type":"realtime","model":"gpt-realtime-1.5"};type=application/json' \
  http://127.0.0.1:8317/v1/realtime/calls
```

也可以直接提交 `application/sdp` 请求体。默认模型为 `gpt-realtime-1.5`。Codex-Pass 向 `/backend-api/codex/realtime/calls` 建连并记录建连结果。成功时返回 HTTP 201、SDP answer，以及含通话 ID 的 `Location` 响应头。把 `answer.sdp` 作为远端描述应用到生成 offer 的连接，客户端便可直接通过 WebRTC 与上游收发音频和 Realtime 事件。[OpenAI WebRTC 指南](https://developers.openai.com/api/docs/guides/voice-webrtc?voice-api=realtime)

此路由使用本地 API Key。实测 Codex 上游的 `/backend-api/codex/realtime/client_secrets` 返回 HTTP 404，使用有效的 `call_id` 从 `/backend-api/codex/realtime?call_id=...` 接入活跃通话也返回 HTTP 403。

#### 图像生成

在 JSON 中指定图像模型和 `prompt`。上游返回 Base64 图像时，可从 `data[].b64_json` 读取。

```bash
curl --fail-with-body http://127.0.0.1:8317/v1/images/generations \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-image-2","prompt":"雪林中的一只红狐"}'
```

#### 图像编辑

向 `/v1/images/edits` 上传单张参考图时，使用 multipart 表单的 `image` 字段。上传多张时，重复使用 `image[]` 字段。也可以通过可选的 `mask` 字段上传 PNG 蒙版。代理将文件编码为数据 URL 后转发给 Codex 后端。 [OpenAI 图像编辑接口](https://developers.openai.com/api/reference/resources/images/methods/edit)

```bash
curl --fail-with-body http://127.0.0.1:8317/v1/images/edits \
  -H 'Authorization: Bearer sk-local-secret' \
  -F 'model=gpt-image-2' \
  -F 'prompt=给狐狸加一条红色围巾' \
  -F 'image=@reference.png'
```

使用 JSON 编辑时，将参考图放入 `images` 数组。下面将 `reference.png` 作为数据 URL 提交。

```bash
curl --fail-with-body http://127.0.0.1:8317/v1/images/edits \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data-binary @- <<EOF
{
  "model": "gpt-image-2",
  "prompt": "给狐狸加一条红色围巾",
  "images": [
    {"image_url": "data:image/png;base64,$(base64 < reference.png | tr -d '\r\n')"}
  ]
}
EOF
```

`/v1` 的图像生成和编辑接口支持 `stream: true`，编辑表单也可以用 `-F 'stream=true'`。代理即时转发上游 SSE，预览图取决于上游。若后端返回最终 JSON，每张图会产生一个 `image_generation.completed` 或 `image_edit.completed` 事件。每个事件都包含同一份整批 Token 用量，统计时只计一次，SQLite 也按整批记录。返回的图片数量或用量明细不足时，代理返回 HTTP 502。

### 命令行启动

准备可写的官方 Codex ChatGPT 认证文件副本，或使用已支持的 CPA Codex 认证文件。通过 `--key` 或 `CODEXPASS_KEY` 至少设置一个本地 API Key。通过命令行指定认证文件时，把路径放在所有选项之后。Windows 下使用 `codex-pass.exe`，参数相同。

```bash
./codex-pass --key sk-local-secret /path/to/copied-auth.json
```

下面的命令同时开放 `/v1` 和 `/codex`，并开启 SQLite 用量日志和调试日志。

```bash
./codex-pass \
  --key sk-local-secret \
  --listen 127.0.0.1:8317 \
  --codex \
  --codexpass-sqlite ./usage \
  --codexpass-debug ./proxy.jsonl \
  /path/to/copied-auth.json
```

代理和账户命令通过认证文件旁带有 `.codex-pass.lock` 后缀的文件协调令牌刷新。令牌会原子写回认证文件实际所在的路径，因此其父目录需要可写。

### 环境变量

| 变量 | 适用范围 | 用途 |
| --- | --- | --- |
| `CODEXPASS_KEY` | 代理 | 本地 Bearer Key，可填写一个或用逗号分隔的多个。 |
| `CODEXPASS_AUTH_FILE` | 代理、`quota`、`reset`、`models` | 默认认证文件路径。多个路径在 Linux 和 macOS 下用 `:` 分隔，在 Windows 下用 `;` 分隔。 |
| `CODEXPASS_SQLITE` | 代理、`sum`、`req` | `codex-pass.sqlite` 所在目录。代理写入数据库，报表子命令查询数据库。 |
| `CODEXPASS_PRICE` | 代理、`sum`、`req` | 可选的 JSON 文件路径，用于覆盖内置价格。 |
| `CODEXPASS_DEBUG` | 代理 | JSON Lines 调试日志文件路径。 |
| `CODEXPASS_SCHEDULED_RESTART` | 代理 | 定时重启周期，单位为分钟；默认 `60`，`0` 表示关闭。 |
| `CODEXPASS_UPSTREAM_TIMEOUT` | 代理 | 上游发送空闲、响应头和读取空闲超时，单位为秒；默认 `300`，`0` 表示关闭。 |
| `CODEXPASS_MAX_REQUEST_BODY` | 代理 | 单个请求正文大小上限，单位为 MiB，默认 `128`。 |
| `CODEXPASS_PROXY_LISTEN` | 代理 | 未指定 `--listen` 时使用的监听地址，默认是 `127.0.0.1:8317`。 |
| `CODEXPASS_WEB_ENABLE` | 代理 | 设为 `true` 开启网页请求日志查询，默认关闭。 |
| `CODEXPASS_WEB_LISTEN` | 代理 | 启用网页查询后的监听地址和端口，默认是 `127.0.0.1:8888`。 |

命令行路径优先。显式传入认证文件时，本次使用这些文件替代环境变量中的整组路径。同一文件按首次出现的位置处理一次。代理模式下，可用 `--codexpass-sqlite=` 或 `--codexpass-debug=` 关闭本次启动对应的日志。

`--key` 同样支持用逗号分隔多个 Key。显式传入时，本次启动使用命令行指定的整组 Key。

```bash
export CODEXPASS_KEY='sk-local-secret,sk-second-local-secret'
export CODEXPASS_AUTH_FILE='/path/to/first.json:/path/to/second.json'
export CODEXPASS_SQLITE=./usage
export CODEXPASS_DEBUG=./proxy.jsonl
./codex-pass --codex
```

### 网页日志查询

启动代理前设置以下环境变量，开启网页面板和 SQLite 请求日志。

```bash
export CODEXPASS_WEB_ENABLE=true
export CODEXPASS_SQLITE=./usage
```

启动后打开 [本地面板](http://127.0.0.1:8888/)。面板默认只监听本机，无需登录，以只读方式查询 SQLite 日志。

| 页面 | 功能 | 预览 |
| --- | --- | --- |
| Overview（概览） | 请求量，各模型成功率，费用估算，账号剩余额度和重置时间 | <a href="UI-Design/DesktopUI/Overview.light.svg"><img src="UI-Design/DesktopUI/Overview.light.svg" alt="Overview（概览）预览" width="260"></a> |
| Usage（用量） | 多条件筛选，按模型汇总 Token，平均 TPS 和首 Token 延迟，请求量和 Token 用量趋势，缓存命中率 | <a href="UI-Design/DesktopUI/Usage.light.svg"><img src="UI-Design/DesktopUI/Usage.light.svg" alt="Usage（用量）预览" width="260"></a> |
| Request logs（请求日志） | 请求明细（默认最近 24 小时），按时间、端点、模型和结果筛选，TPS 和首 Token 延迟，导出 CSV，复制为 Markdown | <a href="UI-Design/DesktopUI/Request%20logs.light.svg"><img src="UI-Design/DesktopUI/Request%20logs.light.svg" alt="Request logs（请求日志）预览" width="260"></a> |
| Endpoints（端点） | 按接口汇总请求量和 Token，查看请求结果分布，查看用量趋势，跳转到对应的请求日志 | <a href="UI-Design/DesktopUI/Endpoints.light.svg"><img src="UI-Design/DesktopUI/Endpoints.light.svg" alt="Endpoints（端点）预览" width="260"></a> |
| Models（模型） | 按模型汇总请求量和 Token，查看请求结果分布，查看用量和缓存命中率趋势，跳转到对应的请求日志 | <a href="UI-Design/DesktopUI/Models.light.svg"><img src="UI-Design/DesktopUI/Models.light.svg" alt="Models（模型）预览" width="260"></a> |
| Outcomes（请求结果） | 各结果的请求量和占比，最近一次请求时间，请求量趋势，跳转到对应的请求日志 | <a href="UI-Design/DesktopUI/Outcomes.light.svg"><img src="UI-Design/DesktopUI/Outcomes.light.svg" alt="Outcomes（请求结果）预览" width="260"></a> |
| Performance（性能） | 各模型的 TPS 和首 Token 延迟分位数，请求结果占比和比率趋势，单个模型的明细 | <a href="UI-Design/DesktopUI/Performance.light.svg"><img src="UI-Design/DesktopUI/Performance.light.svg" alt="Performance（性能）预览" width="260"></a> |
| Quota Reset（额度重置） | 账号剩余额度和重置时间，周额度时间轴，兑换重置券（可在 SQLite 日志关闭时使用） | <a href="UI-Design/DesktopUI/Quota%20Reset.light.svg"><img src="UI-Design/DesktopUI/Quota%20Reset.light.svg" alt="Quota Reset（额度重置）预览" width="260"></a> |

[筛选规则、统计口径、导出及远程访问](Agents.md#网页日志查询)

### 使用 systemd

安装支持 `CODEXPASS_KEY` 的新版程序，并创建配置目录。Linux 发行包已包含下方的服务文件和环境变量模板。 [systemd 示例文件](examples/systemd)

```bash
sudo install -m 0755 codex-pass /usr/local/bin/codex-pass
sudo install -d -m 0755 /etc/codex-pass
```

将下面的 unit 保存为 `/etc/systemd/system/codex-pass.service`。服务以 `root` 运行，直接读取 `/root` 下的文件。

```ini
[Unit]
Description=Codex Pass Service
After=network.target

[Service]
Type=simple
User=root
Restart=always
RestartSec=3s
EnvironmentFile=/etc/codex-pass/codex-pass.env
ExecStart=/usr/local/bin/codex-pass --codex

[Install]
WantedBy=multi-user.target
```

将下面的内容保存为 `/etc/codex-pass/codex-pass.env`，文件权限设为 `0600`。把 `sk-xxx` 换成你的本地 API Key。代理刷新令牌后会写回 `CODEXPASS_AUTH_FILE` 指向的文件。

```ini
CODEXPASS_PROXY_LISTEN="0.0.0.0:8317"
CODEXPASS_SQLITE="/root/codex-log"
CODEXPASS_AUTH_FILE="/root/.codex/auth.json"
CODEXPASS_KEY="sk-xxx"
```

服务启动后，局域网客户端可将 Base URL 设为 `http://<服务器地址>:8317/codex`。

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now codex-pass
systemctl status codex-pass
journalctl -u codex-pass -f
```

如果服务已在运行，执行 `daemon-reload` 后用 `sudo systemctl restart codex-pass` 应用新配置。

### 子命令用法示例

#### SQLite 用量报表

`sum` 汇总请求结果和 Token 用量，`req` 显示请求次数和逐条记录。两者都通过 `--codexpass-sqlite` 或 `CODEXPASS_SQLITE` 查询已有的 SQLite 数据库。

```bash
./codex-pass sum --codexpass-sqlite ./usage --time 1w --human
./codex-pass req --codexpass-sqlite ./usage --time 1d --models gpt-6-astra,gpt-6-luna --num 20
CODEXPASS_SQLITE=./usage ./codex-pass req --asc --num 10
```

`req` 先按时间和模型筛选，再排序和限制条数。请求次数、明细和估算费用使用同一批记录。SQLite 保存请求元数据和用量，单独的调试日志还会保存请求与响应正文，并对凭据脱敏。

#### 自定义价格

程序已内置 [prices.example.json](prices.example.json) 中的价格。要单独修改 `gpt-6-astra` 短上下文的输出单价，将以下内容保存为 `prices.local.json`，运行时传入 `--price prices.local.json`，或设置 `CODEXPASS_PRICE=prices.local.json`。命令行参数优先。

```json
{"models": {"gpt-6-astra": {"short_context": {"output": 0.00006}}}}
```

省略的字段沿用内置值。针对按总 Token 计价的模型，在 `short_context` 和 `long_context` 中分别提供 `input`、`cached_input`、`output` 三项单价。图像和实时对话在 `modalities` 中按文本、图像、音频分别报价。按时长收费的转写使用 `audio_per_minute`。指定其他币种时，需填写要使用的模型和工具在该币种下的费率。命令行报表遇到无法读取或无效的价格文件会报错。

报表把每条成功的独立联网搜索请求按一次调用估算，默认采用 OpenAI API 公开费率 USD 0.01，可在 `tools.web_search.per_call` 中覆盖。上游上报的 Token 用量可计价时，报表将其与调用费相加。只能计算调用费时，报表标记为部分估算。[OpenAI API 工具定价](https://developers.openai.com/api/docs/pricing#tools)

#### 账户查询与重置

账户子命令直接查询 ChatGPT。可以传入认证文件路径，也可以使用 `CODEXPASS_AUTH_FILE`。下面的 `reset` 示例使用环境变量中的文件。

```bash
./codex-pass quota /path/to/copied-auth.json
./codex-pass reset
./codex-pass reset 1
./codex-pass models --client-version 0.166.0 /path/to/copied-auth.json
```

- `quota` 按认证文件显示周配额已用比例、剩余比例和下次重置时间。
- `reset` 显示可用券总数，并用一张表列出各张券的所属文件和到期时间。所有文件的券详情完整后才会编号并允许兑换。券号从 `1` 开始，按文件顺序排列，同一文件内先列领取较早的券。运行 `reset N` 后，程序会显示所选券并提示 `[y/N]`。输入 `y` 或 `Y` 才会兑换，直接回车则取消。
- `models` 按认证文件分别显示 Codex 和 ChatGPT 模型目录，保留 Codex 选择器隐藏的条目。ChatGPT 目录标注哪些模型提供图像工具。Codex 内置图像工具的默认模型 `gpt-image-2` 单独列出，能否使用取决于账户权限。 [Codex 图像生成](https://learn.chatgpt.com/docs/image-generation)

### 完整命令和参数

```text
codex-pass [--key KEY[,KEY...]] [--listen ADDRESS] [--codex] [--codexpass-sqlite DIR] [--codexpass-debug FILE] [--price FILE] [--scheduled-restart MINUTES] [--upstream-timeout SECONDS] [--max-request-body MIB] [AUTH_FILE ...]
codex-pass [REPORT_OPTIONS] sum [REPORT_OPTIONS]
codex-pass [REPORT_OPTIONS] req [REPORT_OPTIONS] [--asc | --desc] [--num N] [--models MODEL[,MODEL...]]
codex-pass quota [AUTH_FILE ...]
codex-pass reset [N] [AUTH_FILE ...]
codex-pass models [--client-version VERSION] [AUTH_FILE ...]
codex-pass [COMMAND] --help
```

| 参数 | 适用范围 | 用法 |
| --- | --- | --- |
| `--key KEY[,KEY...]` | 代理 | 设置一个或多个本地 Bearer Key，覆盖 `CODEXPASS_KEY`。启用 `--codex` 时也需至少配置一个 Key。 |
| `--listen ADDRESS` | 代理 | 设置监听地址，例如 `127.0.0.1:8317`。优先于 `CODEXPASS_PROXY_LISTEN`。 |
| `--codex` | 代理 | 启用 `/codex` 路由，默认关闭。 |
| `--codexpass-sqlite DIR` | 代理、`sum`、`req` | 写入或查询 `DIR/codex-pass.sqlite`。报表命令需通过此参数或 `CODEXPASS_SQLITE` 指定目录。 |
| `--codexpass-debug FILE` | 代理 | 将 JSON Lines 调试日志写入 `FILE`，优先于 `CODEXPASS_DEBUG`。 |
| `--scheduled-restart MINUTES` | 代理 | 设置定时重启周期，优先于 `CODEXPASS_SCHEDULED_RESTART`；默认 `60`，`0` 表示关闭。 |
| `--upstream-timeout SECONDS` | 代理 | 上游发送空闲、响应头和读取空闲超时，优先于 `CODEXPASS_UPSTREAM_TIMEOUT`；默认 `300` 秒，`0` 表示关闭。 |
| `--max-request-body MIB` | 代理 | 单个请求正文大小上限，优先于 `CODEXPASS_MAX_REQUEST_BODY`；默认 `128` MiB。 |
| `--time RANGE` | `sum`、`req` | 按请求开始时间筛选。默认查询全部时间。 |
| `--human` | `sum`、`req` | 用 K/M/B 等紧凑单位显示请求次数和 Token 数。 |
| `--price FILE` | 代理、`sum`、`req` | 从指定 JSON 文件读取自定义价格，优先于 `CODEXPASS_PRICE`。 [自定义价格](#自定义价格) |
| `--asc` | `req` | 按请求开始时间从旧到新排列。 |
| `--desc` | `req` | 按请求开始时间从新到旧排列，这是默认顺序。 |
| `--num N` | `req` | 筛选和排序后最多显示 `N` 条，要求正整数。默认显示全部匹配记录。 |
| `--models MODEL[,MODEL...]` | `req` | 精确匹配数据库中的模型名，多个名称用逗号分隔。 |
| `--client-version VERSION` | `models` | 指定查询 Codex 模型目录时发送的客户端版本，默认是 `0.166.0`。 |
| `--help` | 所有命令 | 显示对应命令的帮助。 |
| `AUTH_FILE ...` | 代理、`quota`、`reset`、`models` | 认证文件路径，放在选项之后。也可以设置 `CODEXPASS_AUTH_FILE`。 |
| `N` | `reset` | 要兑换的券号，必须为正整数。省略时列出可用券。 |

选项统一使用 GNU 风格的长选项。选项值可写成 `--选项名 值` 或 `--选项名=值`，开关也可显式传入 `=true` 或 `=false`。报表公共选项 `--codexpass-sqlite`、`--time`、`--human` 和 `--price` 可以放在 `sum` 或 `req` 前后。`req` 的专用选项放在子命令后，`--asc` 和 `--desc` 二选一。

`--time` 支持 `2m`、`1h`、`2d`、`1w`、`3M` 和 `1y` 等相对时长。单位依次是分钟、小时、24 小时、7 天、日历月和日历年。可用 `YYYY-MM-DD,YYYY-MM-DD` 指定本地日期范围，或用 `YYYY-MM-DD-HH-MM,YYYY-MM-DD-HH-MM` 精确到分钟，范围包含结束日期或结束分钟。

## 从源码构建

使用 Rust 1.99.1、CMake 3.16 或更高版本，以及本平台的 C 编译工具链。Cargo 会一并编译 SQLite、zstd 和 Opus。[工具链配置](rust-toolchain.toml)

```bash
git clone https://github.com/Joey-Kot/Codex-Pass.git
cd Codex-Pass
rustup toolchain install 1.99.1 --profile minimal --component rustfmt --component clippy
cargo build --release --locked
```

生成的程序位于 `target/release/codex-pass`，Windows 下文件名为 `codex-pass.exe`。可用以下命令检查源码。

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

生成发行压缩包时，指定目标操作系统和架构。系统支持 `linux`、`darwin` 和 `windows`，架构支持 `amd64` 和 `arm64`。先安装对应的 Rust 目标和 C 工具链。例如，在 Linux x86_64 本机打包需要 `x86_64-unknown-linux-musl` 目标和 `musl-gcc`（Ubuntu 的 `musl-tools` 软件包）。GitHub Actions 使用同一个打包脚本。 [发布工作流](.github/workflows/build.yml)

```bash
rustup target add --toolchain 1.99.1 x86_64-unknown-linux-musl
./scripts/package.sh linux amd64 v1.0.0
```

## 许可证

本项目采用 MIT 许可证。 [许可证全文](LICENSE)
