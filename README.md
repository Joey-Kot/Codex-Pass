# Codex-Pass

English | [简体中文](README_ZH.md)

Codex-Pass is a local proxy that uses ChatGPT credentials to access Codex models. It serves OpenAI-compatible Responses and Chat Completions clients and supports the official Codex client through its built-in OpenAI provider. It supports transcription and realtime voice, forwards standalone web search and image requests, and refreshes credentials automatically. The CLI can check weekly quotas, list and redeem reset credits, inspect account model catalogs, and build usage reports from SQLite logs.

## Downloads

| Platform | Download | SHA-256 |
| --- | --- | --- |
| Linux x86_64 | [linux-x86_64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-x86_64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-x86_64.tar.gz.sha256) |
| Linux arm64 | [linux-arm64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-arm64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-linux-arm64.tar.gz.sha256) |
| Windows x86_64 | [windows-x86_64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-x86_64.zip) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-x86_64.zip.sha256) |
| Windows arm64 | [windows-arm64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-arm64.zip) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-windows-arm64.zip.sha256) |
| macOS x86_64 | [macos-x86_64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-x86_64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-x86_64.tar.gz.sha256) |
| macOS arm64 | [macos-arm64](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-arm64.tar.gz) | [sha256](https://github.com/Joey-Kot/Codex-Pass/releases/download/Latest/codex-pass-macos-arm64.tar.gz.sha256) |

## Usage

### API routes

Both base URLs can run in the same proxy. Codex-Pass uses its configured auth files for upstream requests on either route. [Audio and image API routes and examples](#audio-and-image-apis)

| Base URL | Use it with | Access |
| --- | --- | --- |
| `http://127.0.0.1:7777/v1` | OpenAI-compatible clients and Codex custom providers | Send one of the local Bearer keys configured with `--key` or `CODEXPASS_KEY`. |
| `http://127.0.0.1:7777/codex` | Codex with its built-in OpenAI provider and ChatGPT login | Enable direct client access with `--codex`. |

#### OpenAI-compatible clients (`/v1`)

Set your client's base URL to `http://127.0.0.1:7777/v1` and its API key to one of the proxy's configured keys.

| Method and path | Purpose |
| --- | --- |
| `POST /v1/responses` | Send Responses API requests with compatibility adjustments for the Codex upstream. Supports streaming SSE and a single JSON response. |
| `POST /v1/chat/completions` | Send Chat Completions requests. The proxy converts `messages` to Responses input and converts the result back to Chat Completions format. |
| `GET /v1/models` | Fetch the upstream Codex model catalog, including model instructions and capabilities. The JSON uses the Codex catalog schema. |

```bash
curl http://127.0.0.1:7777/v1/responses \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-6-luna","input":"Hello"}'

curl http://127.0.0.1:7777/v1/chat/completions \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-6-luna","messages":[{"role":"user","content":"Hello"}]}'
```

Set `stream` to `true` in either inference request to receive SSE events as they arrive.

For a Codex custom provider, set `CODEX_PASS_KEY` in the Codex client's environment to one of the proxy's configured keys. In `~/.codex/config.toml`, place `model_provider` before the first TOML table and merge `api_key_model_discovery` into the existing `[features]` table if present.

```toml
model_provider = "codex_pass"

[features]
api_key_model_discovery = true

[model_providers.codex_pass]
name = "Codex Pass"
base_url = "http://127.0.0.1:7777/v1"
wire_api = "responses"
env_key = "CODEX_PASS_KEY"
model_catalog_url = "http://127.0.0.1:7777/v1/models"
supports_standalone_web_search = true
```

#### Codex built-in OpenAI provider (`/codex`)

Start the proxy with `--codex` and keep the Codex client signed in with ChatGPT. Put these values before the first TOML table in `~/.codex/config.toml`.

```toml
model_provider = "openai"
openai_base_url = "http://127.0.0.1:7777/codex"
```

| Method and path | Purpose |
| --- | --- |
| `POST /codex/responses` | Forward native Codex inference requests. The proxy preserves the original request bytes and supports zstd compression. WebSocket probes receive HTTP 426 so Codex can switch to HTTP/SSE. |
| `GET /codex/models` | Let the built-in provider discover its model catalog automatically. |

The request body limit is 128 MiB, applied separately to the received and decompressed bodies.

For either Codex setup, remove any active `model_catalog_json` override and restart the client to use remote discovery. For remote clients, use the proxy address reachable by the client. Both model catalog endpoints use `0.166.0` when `client_version` is absent or empty and preserve explicit versions and other query parameters. [Base URL configuration](https://learn.chatgpt.com/docs/config-file/config-advanced) · [Model catalogs](https://learn.chatgpt.com/docs/model-catalogs)

#### Web Search

Use `POST /v1/alpha/search` or `POST /codex/alpha/search` to fetch web search results as a standalone tool call. Send search queries in `commands.search_query`. For automatic calls from Codex, the client and selected model must support standalone search, and the configured search mode must allow it. The custom provider above advertises `supports_standalone_web_search = true`. [Codex search request schema](https://github.com/openai/codex/blob/rust-v0.166.0/codex-rs/codex-api/src/search.rs)

```bash
curl http://127.0.0.1:7777/v1/alpha/search \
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

Web Search follows the authentication rules for its route prefix. The proxy forwards Codex JSON and records upstream-reported token counts when SQLite logging is enabled.

#### Health check (`GET /healthz`)

Use an unauthenticated `GET /healthz` for a local liveness probe. The proxy returns HTTP 200 with `{"status":"ok"}` when its HTTP listener is responding.

```bash
curl --fail --silent --show-error http://127.0.0.1:7777/healthz
```

### Audio and image APIs

| Feature | Route |
| --- | --- |
| [Audio transcription](#audio-transcription) | `POST /v1/audio/transcriptions` |
| [Realtime transcription](#realtime-transcription) | `WS /v1/realtime?intent=transcription` |
| [Realtime WebSocket voice conversation](#realtime-websocket-voice-conversation) | `WS /v1/realtime?model=...` |
| [WebRTC voice conversation](#webrtc-voice-conversation) | `POST /v1/realtime/calls` |
| [Image Generation](#image-generation) | `POST /v1/images/generations` · `POST /codex/images/generations` |
| [Image Editing](#image-editing) | `POST /v1/images/edits` · `POST /codex/images/edits` |

All six features use the ChatGPT credentials configured in the proxy. The examples use the default listener. Replace `sk-local-secret` with your local key. With `--codex` enabled, use the JSON examples for images by replacing `/v1` with `/codex` and omitting the local authorization header.

#### Audio transcription

Upload a recording as multipart form data with `file` and `model`. ChatGPT selects the transcription model. Optional `language`, `prompt`, and `temperature` fields are forwarded upstream.

```bash
curl --fail-with-body http://127.0.0.1:7777/v1/audio/transcriptions \
  -H 'Authorization: Bearer sk-local-secret' \
  -F 'file=@clip.wav' \
  -F 'model=gpt-transcribe'
```

The upstream returns the final transcript in one JSON response. The default response is `{"text":"..."}`, and `response_format=text` returns plain text. Requests for streaming, timestamps, subtitles, speaker labels, or logprobs receive HTTP 400. The configured request body limit applies.

#### Realtime transcription

Send Base64-encoded 24 kHz mono PCM16LE chunks in `input_audio_buffer.append` and finish each recording with `input_audio_buffer.commit`. The script below uploads a recording in 40 ms chunks while reading interim events. Both WebSocket examples read `input.wav`. Prepare a short clip and install the Python client in a virtual environment.

```bash
python3 -m venv .venv
.venv/bin/python -m pip install 'websockets>=14'
ffmpeg -i clip.wav -ar 24000 -ac 1 -c:a pcm_s16le input.wav
```

Browser WebSocket clients can authenticate to either WebSocket endpoint using the `realtime` and `openai-insecure-api-key.<local-api-key>` subprotocols.

Save the example as `transcribe_ws.py` and run `.venv/bin/python transcribe_ws.py`.

```python
import asyncio
import json
import wave
from base64 import b64encode

from websockets.asyncio.client import connect


async def main():
    url = "ws://127.0.0.1:7777/v1/realtime?intent=transcription"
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

The final text comes from `conversation.item.input_audio_transcription.completed`. Each turn opens a WebSocket dictation session of up to five minutes at ChatGPT's `/backend-api/dictation/stream`. The same client WebSocket accepts subsequent turns. Each completion reports the duration of audio sent for that turn. The session accepts a model name for SDK compatibility, and reports use that name and the duration to estimate the turn's cost. ChatGPT selects the actual model. [Realtime transcription protocol](https://developers.openai.com/api/docs/guides/realtime-transcription)

#### Realtime WebSocket voice conversation

The upstream Codex WebSocket returned HTTP 403 in testing. Codex-Pass bridges the client WebSocket over an upstream WebRTC call, which requires UDP connectivity. Input and output each support 24 kHz mono PCM16LE (`audio/pcm`) and 8 kHz mono G.711 (`audio/pcmu` or `audio/pcma`).

This one-turn example commits `input.wav`, requests a response, and saves the returned audio as `reply.wav`. Save it as `voice_ws.py` and run `.venv/bin/python voice_ws.py`.

```python
import json
import wave
from base64 import b64decode, b64encode
from time import sleep

from websockets.sync.client import connect


url = "ws://127.0.0.1:7777/v1/realtime?model=gpt-realtime-1.5"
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

Stream audio to the speaker as `response.output_audio.delta` events arrive. The final transcript is in `response.output_audio_transcript.done`. For automatic turns, set `session.audio.input.turn_detection` to `{"type":"server_vad"}` and let server VAD commit the audio and trigger replies. [Realtime WebSocket guide](https://developers.openai.com/api/docs/guides/voice-websockets)

#### WebRTC voice conversation

Create an SDP offer from a live peer connection with a send-and-receive audio track and an `oai-events` data channel. After ICE gathering completes, save the local SDP to `offer.sdp` and keep the peer open. This command submits the offer and a session configuration as multipart form data.

```bash
curl --fail-with-body -D - -o answer.sdp \
  -H 'Authorization: Bearer sk-local-secret' \
  -F 'sdp=<offer.sdp;type=application/sdp' \
  -F 'session={"type":"realtime","model":"gpt-realtime-1.5"};type=application/json' \
  http://127.0.0.1:7777/v1/realtime/calls
```

You can also submit the offer as `application/sdp`. The default model is `gpt-realtime-1.5`. Codex-Pass creates the call at `/backend-api/codex/realtime/calls` and logs the setup outcome. A successful request returns HTTP 201, an SDP answer, and a `Location` header containing the call ID. Apply `answer.sdp` as the remote description of the same peer connection. The client then exchanges audio and Realtime events directly with the upstream over WebRTC. [OpenAI WebRTC guide](https://developers.openai.com/api/docs/guides/voice-webrtc?voice-api=realtime)

This route uses the local API key. In testing, the upstream Codex endpoint `/backend-api/codex/realtime/client_secrets` returned HTTP 404, and attaching a WebSocket to an active call at `/backend-api/codex/realtime?call_id=...` returned HTTP 403.

#### Image Generation

Send a Codex image model and a `prompt` in the JSON body. When the upstream returns Base64 image data, read it from `data[].b64_json`.

```bash
curl --fail-with-body http://127.0.0.1:7777/v1/images/generations \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-image-2","prompt":"A red fox in a snowy forest"}'
```

#### Image Editing

Upload a reference image to `/v1/images/edits` as the multipart field `image` or repeat `image[]` for multiple references. You can also upload a PNG in the optional `mask` field. The proxy encodes the files as data URLs for the Codex backend. [OpenAI image editing reference](https://developers.openai.com/api/reference/resources/images/methods/edit)

```bash
curl --fail-with-body http://127.0.0.1:7777/v1/images/edits \
  -H 'Authorization: Bearer sk-local-secret' \
  -F 'model=gpt-image-2' \
  -F 'prompt=Add a red scarf to the fox' \
  -F 'image=@reference.png'
```

For JSON edits, put the references in the `images` array. This example sends `reference.png` as a data URL.

```bash
curl --fail-with-body http://127.0.0.1:7777/v1/images/edits \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data-binary @- <<EOF
{
  "model": "gpt-image-2",
  "prompt": "Add a red scarf to the fox",
  "images": [
    {"image_url": "data:image/png;base64,$(base64 < reference.png | tr -d '\r\n')"}
  ]
}
EOF
```

With `stream: true` in JSON or `-F 'stream=true'` in an edit form, the `/v1` image routes forward upstream SSE as it arrives. Preview events depend on the upstream. If the backend returns final JSON, the proxy sends one `image_generation.completed` or `image_edit.completed` event per image. Each event carries the same request-wide token usage. Count it once per batch, as SQLite does. An incomplete JSON batch or insufficient usage data returns HTTP 502.

### Start from the command line

Use writable copies of official Codex ChatGPT auth files or supported CPA Codex auth files. Configure at least one local API key with `--key` or `CODEXPASS_KEY`. Put auth file paths after the options when supplying them on the command line. On Windows, use `codex-pass.exe` with the same arguments.

```bash
./codex-pass --key sk-local-secret /path/to/copied-auth.json
```

To enable `/codex` alongside `/v1` and write both logs, use the following command.

```bash
./codex-pass \
  --key sk-local-secret \
  --listen 127.0.0.1:7777 \
  --codex \
  --codexpass-sqlite ./usage \
  --codexpass-debug ./proxy.jsonl \
  /path/to/copied-auth.json
```

The proxy and account commands coordinate token refresh through a sibling lock file with the `.codex-pass.lock` suffix. They atomically update the resolved auth file, so its parent directory must be writable.

### Environment variables

| Variable | Applies to | Purpose |
| --- | --- | --- |
| `CODEXPASS_KEY` | Proxy | One local Bearer key or a comma-separated list of keys. |
| `CODEXPASS_AUTH_FILE` | Proxy, `quota`, `reset`, `models` | Default auth file paths. Separate multiple paths with `:` on Linux and macOS or `;` on Windows. |
| `CODEXPASS_SQLITE` | Proxy, `sum`, `req` | Directory containing `codex-pass.sqlite`. The proxy writes the database and the report commands query it. |
| `CODEXPASS_PRICE` | Proxy, `sum`, `req` | Optional JSON file with overrides for the built-in price table. |
| `CODEXPASS_DEBUG` | Proxy | Path to the JSON Lines debug log. |
| `CODEXPASS_SCHEDULED_RESTART` | Proxy | Scheduled restart interval in minutes; defaults to `60`, and `0` disables it. |
| `CODEXPASS_UPSTREAM_TIMEOUT` | Proxy | Upstream write-idle, response-header and read-idle timeout in seconds; defaults to `300`, and `0` disables it. |
| `CODEXPASS_MAX_REQUEST_BODY` | Proxy | Maximum size of one request body in MiB; defaults to `128`. |
| `CODEXPASS_PROXY_LISTEN` | Proxy | Listen address when `--listen` is omitted. Defaults to `127.0.0.1:7777`. |
| `CODEXPASS_WEB_ENABLE` | Proxy | Set to `true` to enable the web request log viewer. Off by default. |
| `CODEXPASS_WEB_LISTEN` | Proxy | Address of the web listener when enabled. Defaults to `127.0.0.1:8888`. |

Command-line paths take precedence. Explicit auth file arguments replace the whole environment list for that invocation. Repeated references to the same file are processed once in first-seen order. In proxy mode, `--codexpass-sqlite=` or `--codexpass-debug=` disables the corresponding log for that run.

`--key` accepts the same comma-separated syntax and replaces the entire `CODEXPASS_KEY` list for that run.

```bash
export CODEXPASS_KEY='sk-local-secret,sk-second-local-secret'
export CODEXPASS_AUTH_FILE='/path/to/first.json:/path/to/second.json'
export CODEXPASS_SQLITE=./usage
export CODEXPASS_DEBUG=./proxy.jsonl
./codex-pass --codex
```

### Web log viewer

Set these variables before starting the proxy to enable the dashboard and write SQLite request logs.

```bash
export CODEXPASS_WEB_ENABLE=true
export CODEXPASS_SQLITE=./usage
```

Open the [local dashboard](http://127.0.0.1:8888/). It listens on loopback by default and reads the request logs in read-only mode. The web interface requires no login.

| Page | Features | Preview |
| --- | --- | --- |
| Overview | Request counts, success rates by model, estimated costs, remaining quotas and reset times | <a href="UI-Design/DesktopUI/Overview.light.svg"><img src="UI-Design/DesktopUI/Overview.light.svg" alt="Overview preview" width="260"></a> |
| Usage | Request filters, token totals by model, average TPS and first-token latency, request and token trends, cache hit rates | <a href="UI-Design/DesktopUI/Usage.light.svg"><img src="UI-Design/DesktopUI/Usage.light.svg" alt="Usage preview" width="260"></a> |
| Request logs | Individual requests (last 24 hours by default), time/endpoint/model/outcome filters, TPS and first-token latency, CSV export, copy as Markdown | <a href="UI-Design/DesktopUI/Request%20logs.light.svg"><img src="UI-Design/DesktopUI/Request%20logs.light.svg" alt="Request logs preview" width="260"></a> |
| Endpoints | Request and token totals by endpoint, outcome breakdown, usage trends, links to matching request logs | <a href="UI-Design/DesktopUI/Endpoints.light.svg"><img src="UI-Design/DesktopUI/Endpoints.light.svg" alt="Endpoints preview" width="260"></a> |
| Models | Request and token totals by model, outcome breakdown, usage and cache hit rate trends, links to matching request logs | <a href="UI-Design/DesktopUI/Models.light.svg"><img src="UI-Design/DesktopUI/Models.light.svg" alt="Models preview" width="260"></a> |
| Outcomes | Request counts and shares by outcome, latest request times, request trends, links to matching request logs | <a href="UI-Design/DesktopUI/Outcomes.light.svg"><img src="UI-Design/DesktopUI/Outcomes.light.svg" alt="Outcomes preview" width="260"></a> |
| Performance | TPS and first-token latency percentiles by model, outcome shares and rate trends, per-model details | <a href="UI-Design/DesktopUI/Performance.light.svg"><img src="UI-Design/DesktopUI/Performance.light.svg" alt="Performance preview" width="260"></a> |
| Quota Reset | Remaining quota and reset times by account, weekly quota timeline, reset credit redemption (SQLite logging optional) | <a href="UI-Design/DesktopUI/Quota%20Reset.light.svg"><img src="UI-Design/DesktopUI/Quota%20Reset.light.svg" alt="Quota Reset preview" width="260"></a> |

[Filters, metrics, export, and remote access](Agents.md#网页日志查询)

### Run with systemd

Install a build that supports `CODEXPASS_KEY` and create the configuration directory. Linux packages include the service unit and environment template below. [systemd files](examples/systemd)

```bash
sudo install -m 0755 codex-pass /usr/local/bin/codex-pass
sudo install -d -m 0755 /etc/codex-pass
```

Save this unit as `/etc/systemd/system/codex-pass.service`. It runs as `root` to access the files under `/root`.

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

Save the following as `/etc/codex-pass/codex-pass.env` with permissions `0600`. Replace `sk-xxx` with your local API key. The proxy writes refreshed tokens back to `CODEXPASS_AUTH_FILE`.

```ini
CODEXPASS_PROXY_LISTEN="0.0.0.0:7777"
CODEXPASS_SQLITE="/root/codex-log"
CODEXPASS_AUTH_FILE="/root/.codex/auth.json"
CODEXPASS_KEY="sk-xxx"
```

Once the service is running, LAN clients can use `http://<server-address>:7777/codex` as their base URL.

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now codex-pass
systemctl status codex-pass
journalctl -u codex-pass -f
```

For a service that is already running, use `sudo systemctl restart codex-pass` after reloading the unit to apply the changes.

### Subcommand examples

#### SQLite reports

`sum` aggregates request outcomes and token usage. `req` displays request counts and individual records. Both query an existing SQLite directory supplied with `--codexpass-sqlite` or `CODEXPASS_SQLITE`.

```bash
./codex-pass sum --codexpass-sqlite ./usage --time 1w --human
./codex-pass req --codexpass-sqlite ./usage --time 1d --models gpt-6-astra,gpt-6-luna --num 20
CODEXPASS_SQLITE=./usage ./codex-pass req --asc --num 10
```

For `req`, time and model filters apply before sorting and limiting. The request counts, rows, and estimated costs all use the selected records. SQLite stores request metadata and usage. The separate debug log also contains request and response bodies with credential redaction.

#### Price overrides

The binary includes the rates from [prices.example.json](prices.example.json). To change only the short-context output price for `gpt-6-astra`, save the following as `prices.local.json` and pass `--price prices.local.json` or set `CODEXPASS_PRICE=prices.local.json`. The command-line option takes precedence.

```json
{"models": {"gpt-6-astra": {"short_context": {"output": 0.00006}}}}
```

Omitted fields inherit their built-in values. For models priced by total tokens, provide `input`, `cached_input`, and `output` in both `short_context` and `long_context`. Image and Realtime models use separate text, image, and audio rates under `modalities`. Duration-based transcription uses `audio_per_minute`. If you specify a different currency, supply the model and tool rates you want to use in that currency. CLI reports return an error for an unreadable or invalid override file.

Reports count each successful standalone web search request as one call at the public OpenAI API rate of USD 0.01. Set `tools.web_search.per_call` to override it. When reported token usage can be priced, reports add that cost to the call fee. Call-fee-only estimates are marked partial. [OpenAI API tool pricing](https://developers.openai.com/api/docs/pricing#tools)

#### Account queries and resets

These commands query ChatGPT directly. Pass auth files as arguments or use `CODEXPASS_AUTH_FILE`. The `reset` examples below use the environment variable.

```bash
./codex-pass quota /path/to/copied-auth.json
./codex-pass reset
./codex-pass reset 1
./codex-pass models --client-version 0.166.0 /path/to/copied-auth.json
```

- `quota` lists weekly usage, remaining quota, and the next reset time by auth file.
- `reset` shows the available credit count and a single table with auth file names and expiration times. Numbering and redemption require complete credit details. Credits are numbered from `1` in file order, with the oldest grants first within a file. `reset N` shows the selected credit and asks for `[y/N]` confirmation. Only `y` or `Y` redeems it. Press Enter to cancel.
- `models` shows separate Codex and ChatGPT catalogs for each auth file and includes hidden Codex entries. The ChatGPT catalog identifies models that advertise the image tool. The command lists `gpt-image-2` separately as the built-in image tool's default model. Tool access depends on the account. [Codex image generation](https://learn.chatgpt.com/docs/image-generation)

### Command and option reference

```text
codex-pass [--key KEY[,KEY...]] [--listen ADDRESS] [--codex] [--codexpass-sqlite DIR] [--codexpass-debug FILE] [--price FILE] [--scheduled-restart MINUTES] [--upstream-timeout SECONDS] [--max-request-body MIB] [AUTH_FILE ...]
codex-pass [REPORT_OPTIONS] sum [REPORT_OPTIONS]
codex-pass [REPORT_OPTIONS] req [REPORT_OPTIONS] [--asc | --desc] [--num N] [--models MODEL[,MODEL...]]
codex-pass quota [AUTH_FILE ...]
codex-pass reset [N] [AUTH_FILE ...]
codex-pass models [--client-version VERSION] [AUTH_FILE ...]
codex-pass [COMMAND] --help
```

| Option or argument | Applies to | Usage |
| --- | --- | --- |
| `--key KEY[,KEY...]` | Proxy | Set one or more local Bearer keys and override `CODEXPASS_KEY`. The proxy requires at least one key even when `--codex` is enabled. |
| `--listen ADDRESS` | Proxy | Set the listen address, for example `127.0.0.1:7777`. Overrides `CODEXPASS_PROXY_LISTEN`. |
| `--codex` | Proxy | Enable the `/codex` routes. Off by default. |
| `--codexpass-sqlite DIR` | Proxy, `sum`, `req` | Store or query `DIR/codex-pass.sqlite`. Reports require a directory from this option or `CODEXPASS_SQLITE`. |
| `--codexpass-debug FILE` | Proxy | Write the JSON Lines debug log to `FILE`. Overrides `CODEXPASS_DEBUG`. |
| `--scheduled-restart MINUTES` | Proxy | Set the scheduled restart interval, overriding `CODEXPASS_SCHEDULED_RESTART`; defaults to `60`, and `0` disables it. |
| `--upstream-timeout SECONDS` | Proxy | Set the upstream write-idle, response-header and read-idle timeout, overriding `CODEXPASS_UPSTREAM_TIMEOUT`. Defaults to `300`; `0` disables it. |
| `--max-request-body MIB` | Proxy | Set the maximum size of one request body, overriding `CODEXPASS_MAX_REQUEST_BODY`. Defaults to `128` MiB. |
| `--time RANGE` | `sum`, `req` | Filter by request start time. By default, include all recorded times. |
| `--human` | `sum`, `req` | Format counts and token totals with compact K/M/B units. |
| `--price FILE` | Proxy, `sum`, `req` | Apply price overrides from this JSON file. Takes precedence over `CODEXPASS_PRICE`. [Price overrides](#price-overrides) |
| `--asc` | `req` | Show oldest requests first. |
| `--desc` | `req` | Show newest requests first. This is the default. |
| `--num N` | `req` | Limit results to a positive number of requests after filtering and sorting. By default, show all matches. |
| `--models MODEL[,MODEL...]` | `req` | Match one or more exact stored model names. |
| `--client-version VERSION` | `models` | Set the version sent to the Codex catalog endpoint. Defaults to `0.166.0`. |
| `--help` | All commands | Show help for the selected command. |
| `AUTH_FILE ...` | Proxy, `quota`, `reset`, `models` | Auth file paths. Supply these after the options, or set `CODEXPASS_AUTH_FILE`. |
| `N` | `reset` | Positive credit number from the current list. Omit it to list credits. |

Use GNU-style long options. Pass values as `--option VALUE` or `--option=VALUE`. Boolean switches also accept `=true` or `=false`. The report options `--codexpass-sqlite`, `--time`, `--human`, and `--price` can appear before or after `sum` or `req`. Put request-specific options after `req`, and choose at most one of `--asc` and `--desc`.

`--time` accepts relative ranges such as `2m`, `1h`, `2d`, `1w`, `3M`, and `1y`. Units are minutes (`m`), hours (`h`), 24-hour days (`d`), 7-day weeks (`w`), calendar months (`M`), and calendar years (`y`). Use `YYYY-MM-DD,YYYY-MM-DD` for local dates or `YYYY-MM-DD-HH-MM,YYYY-MM-DD-HH-MM` for local times. The range includes the final date or minute.

## Build from source

Use Rust 1.99.1, CMake 3.16 or later, and a C toolchain for your platform. Cargo builds SQLite, zstd, and Opus from bundled sources. [Pinned toolchain](rust-toolchain.toml)

```bash
git clone https://github.com/Joey-Kot/Codex-Pass.git
cd Codex-Pass
rustup toolchain install 1.99.1 --profile minimal --component rustfmt --component clippy
cargo build --release --locked
```

The executable is `target/release/codex-pass` (`codex-pass.exe` on Windows). To check the source, run the following commands.

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

To produce a release archive locally, run the packaging script with a target OS and architecture. Supported targets are `linux`, `darwin`, and `windows` with `amd64` or `arm64`. Install the Rust target and C toolchain for the requested platform first. For example, a native Linux x86_64 build uses the `x86_64-unknown-linux-musl` target and `musl-gcc` (the `musl-tools` package on Ubuntu). The GitHub Actions workflow uses the same packaging script. [Release workflow](.github/workflows/build.yml)

```bash
rustup target add --toolchain 1.99.1 x86_64-unknown-linux-musl
./scripts/package.sh linux amd64 v1.0.0
```

## License

Codex-Pass is licensed under MIT. [Full license text](LICENSE)
