# codex-pass

`codex-pass` 是一个 Codex Responses API 本地代理。代理使用 Rust 实现，构建时一并编译 zstd、SQLite 和 Opus。默认监听 `127.0.0.1:7777`，提供 `POST /v1/responses`、`POST /v1/chat/completions` 和 `GET /v1/models`，也支持下文的音频、图像和独立搜索接口。传入 `--codex` 可同时启用 Codex 专用入口。`GET /healthz` 无需认证，返回 HTTP 200 和 `{"status":"ok"}`。

`/v1/responses` 的流式模式按字节转发上游 SSE。非流式模式向上游发送 `stream: true`，再从 SSE 中提取 `response.completed.response`。两种模式都应用显式兼容改写，包括把字符串 `input` 包装为 Codex 用户消息列表，把 `service_tier: "fast"` 映射为 `"priority"`，设置 `store: false`，删除顶层的 `temperature` 和 `prompt_cache_options`，以及删除任意位置的 `prompt_cache_breakpoint`。Debug 日志记录这些改写，其他上游参数错误按原响应返回。

`/v1/chat/completions` 将 `messages` 转为 Responses `input`，再将上游结果转为 Chat Completions 格式。流式模式输出 SSE 并以 `[DONE]` 结束，非流式模式返回一个 `chat.completion` JSON 对象。

## 构建与测试

使用 Rust 1.99.1、CMake 3.16 或更高版本，以及本平台的 C 编译工具链。

```bash
rustup toolchain install 1.99.1 --profile minimal --component rustfmt --component clippy
cargo test --locked --all-targets
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
```

`cargo build --locked` 生成调试版本 `target/debug/codex-pass`，`cargo build --release --locked` 生成发布版本 `target/release/codex-pass`。Windows 的可执行文件带 `.exe` 后缀。以下示例假定二进制文件已复制到当前目录。

## 启动

```bash
./codex-pass \
  --key sk-local-secret \
  --listen 127.0.0.1:7777 \
  --codexpass-debug ./proxy.jsonl \
  --codexpass-sqlite ./usage \
  /path/to/copied-auth.json
```

代理模式需要通过 `--key` 或 `CODEXPASS_KEY` 至少配置一个本地 API Key。两种方式均支持用逗号分隔多个 Key，显式传入 `--key` 时使用命令行指定的整组 Key。认证文件可作为位置参数传入，也可设置 `CODEXPASS_AUTH_FILE`。环境变量中的多个路径在 Linux 和 macOS 上以 `:` 分隔，在 Windows 上以 `;` 分隔。位置参数覆盖环境变量中的整组路径。

SQLite 目录和调试日志路径分别默认读取 `CODEXPASS_SQLITE` 和 `CODEXPASS_DEBUG`。使用 `--codexpass-sqlite` 或 `--codexpass-debug` 可覆盖对应路径，显式传入空值 `--codexpass-sqlite=` 或 `--codexpass-debug=` 可关闭本次启动的对应日志。`--listen` 优先于 `CODEXPASS_PROXY_LISTEN`，默认监听 `127.0.0.1:7777`。如果改成非回环地址，程序会发出 TLS、访问控制和日志保护提示。

systemd 部署可参考仓库中的环境文件。[systemd 环境变量示例](examples/systemd/codex-pass.env.example)

`--scheduled-restart MINUTES` 或 `CODEXPASS_SCHEDULED_RESTART` 可设置定时重启周期，单位为分钟，默认 60 分钟，设置为 `0` 时关闭，命令行参数优先。每次启动后周期到期，再等待连续 1 分钟没有新请求且没有正在处理的请求才重启。代理和网页监听的 HTTP 请求都计入，包括流式响应、`/healthz` 和网页日志下载。

`--upstream-timeout SECONDS` 或 `CODEXPASS_UPSTREAM_TIMEOUT` 设置代理发送请求的空闲超时、等待响应头的超时和读取正文的空闲超时，默认 300 秒，`0` 关闭。持续产生数据的流式请求可以超过该时长。代理也将该值用于单次 OAuth 刷新请求的总超时。`--max-request-body MIB` 或 `CODEXPASS_MAX_REQUEST_BODY` 设置单个请求的正文上限，默认 128 MiB，原始请求和解压后的检查副本分别受限。两个参数均优先于环境变量。

`--codex` 默认关闭。启用后，`/v1` 仍然校验本地 Bearer Key。`/codex` 入口供 Codex 的内置 OpenAI Provider 使用。这个入口不校验本地 Key 或客户端携带的 ChatGPT 令牌，访问控制由监听地址或前置代理承担。两种方式的区别和客户端配置见下文“Codex 内置 OpenAI Provider”。

建议把官方 Codex 或 CPA 的认证文件复制到专用目录，供 Codex-Pass 的代理和账户命令使用。同一文件的刷新由旁边的 `.codex-pass.lock` 后缀文件协调。新令牌会原子写回认证文件实际所在的路径，需要父目录可写。Unix 上写回文件的权限为 `0600`。

支持两类明确格式：

- 官方 Codex：`auth_mode: "chatgpt"`，并且 `tokens` 内有 `access_token`、`refresh_token`、`account_id`。
- 已知 CPA 展平格式：`type: "codex"`，并有 `access_token`（或 `accessToken`）、`refresh_token`（或 `refreshToken`）、`account_id`（也接受 `chatgpt_account_id` / `accountId`）。

其他格式会在启动时以明确错误拒绝，不会猜测字段含义。

## 请求用量 SQLite 日志与汇总

通过 `--codexpass-sqlite DIR` 或 `CODEXPASS_SQLITE` 指定目录后，代理会创建并写入 `DIR/codex-pass.sqlite`。

数据库记录通过各自路由访问检查的推理、搜索、图像和音频请求。不记录模型目录、`/healthz`、未知路径、`/codex/responses` 的 WebSocket 探测或未通过 `/v1` 认证的流量。每条记录包含请求 ID、接口、开始和结束时间、模型名、请求结果和错误类型，以及输入、缓存写入、缓存读取、输出、推理 Token 数。推理强度保存为 `reasoning_effort`，优先读取请求中的 `reasoning.effort`，也接受顶层 `reasoning_effort`。请求正文、响应正文、认证信息和缓存键不会写入 SQLite。

`first_token_ms` 记录从代理开始处理请求到收到上游首个非空输出增量的毫秒数。文本、推理内容和工具参数等生成增量都可作为首 Token。代理打开旧数据库写入时会添加该列，旧记录以及未观测到首个生成增量的请求保留 `NULL`。面板可直接读取旧版数据库。

模型优先使用上游最终响应中的模型名，缺少时使用客户端请求中的模型名。缺失的用量字段保留 `NULL`，汇总只累加实际收到的有效数字。

请求结果有四种互斥状态。

- **成功**对应上游正常完成的 SSE `response.completed` 或 JSON 结果。
- **取消**对应客户端在结果确定前取消请求，或上游最终状态为 `canceled` / `cancelled`。
- **失败**包括上游错误、网络中断、SSE 提前结束以及响应解析或转换失败。
- **未结束**包括正在运行的请求，以及进程异常停止时尚未写入最终结果的请求。

使用 `sum` 子命令查询数据库，不会启动代理，也不要求 `--key` 或 Auth File：

```bash
./codex-pass sum --codexpass-sqlite ./usage
./codex-pass sum --codexpass-sqlite ./usage --time 2026-06-09,2026-10-10
./codex-pass sum --codexpass-sqlite ./usage --time 2026-06-09-10-00,2026-10-10-08-45
./codex-pass sum --codexpass-sqlite ./usage --time 2m
./codex-pass sum --codexpass-sqlite ./usage --time 1h
./codex-pass sum --codexpass-sqlite ./usage --time 2d
./codex-pass sum --codexpass-sqlite ./usage --time 1M
./codex-pass sum --codexpass-sqlite ./usage --human
./codex-pass --codexpass-sqlite ./usage --time 1h sum --human
```

`--codexpass-sqlite`、`--time`、`--human`、`--price` 是公共参数，可放在 `sum` 或 `req` 前后，重复指定时以后面的值为准。两个查询命令都需通过 `--codexpass-sqlite DIR` 或 `CODEXPASS_SQLITE` 指定 SQLite 目录。使用 `./codex-pass --help` 查看全部命令和参数，使用 `./codex-pass sum --help` 或 `./codex-pass req --help` 查看对应命令帮助。

汇总会输出全部请求的成功、失败、取消、未结束次数，以及输入、缓存写入、缓存读取、输出、思考 Token；同一组指标也会按模型分别输出。`sum` 或 `req` 指向不存在的数据库会报错，避免目录拼写错误时得到空统计。

`--time` 和 `--human` 用于汇总与请求明细查询。`--human` 会将请求次数和 Token 数按紧凑单位显示，最多保留两位小数，例如 `1.27K`、`2.41M`、`2.34B`；请求明细中括号内外的 Token 数都会转换。

`--time` 按请求开始时间过滤：

- `YYYY-MM-DD,YYYY-MM-DD`：按运行机器的本地时区解释，包含首日和末日的整天。
- `YYYY-MM-DD-HH-MM,YYYY-MM-DD-HH-MM`：精确到分钟，包含结束分钟。
- `2m`、`1h`、`2d`、`1w`、`3M`、`1y`：从执行命令时刻向前回溯到当前时刻，数量必须为正整数。单位区分大小写：`m` 表示分钟，`h` 表示小时，`d` 表示天（24 小时），`w` 表示周（7 天），`M` 和 `y` 分别按日历月和日历年计算。`1m` 表示最近 1 分钟，`1M` 表示最近 1 个月；原来表示月份的小写 `m` 请改为大写 `M`。

使用 `req` 查看时间范围内的每一条请求：

```bash
./codex-pass req --codexpass-sqlite ./usage --time 1h --human
./codex-pass --codexpass-sqlite ./usage --time 2m req --asc
./codex-pass req --codexpass-sqlite ./usage --time 1M --desc --human
./codex-pass req --codexpass-sqlite ./usage --num 20
./codex-pass req --codexpass-sqlite ./usage --time 1h --num 50 --human
CODEXPASS_SQLITE=./usage ./codex-pass req --models gpt-6-astra,gpt-6-luna --num 20
```

`req` 输出 `Request Counts` 和 `Request Logs` 两张英文表格。`Request Counts` 包含实际选中请求的全局及按模型统计，未指定模型筛选和条数限制时与同一时间范围的 `sum` 请求次数表一致。`Request Logs` 包含下列字段。

| 列名 | 内容 |
| --- | --- |
| `Request time` | 将开始时间的 Unix 毫秒时间戳转换为运行机器本地时间，格式为 `YYYY-MM-DD HH:mm:ss`。 |
| `Time taken` | 结束时间减开始时间；不足 1 分钟显示秒，否则显示分钟，均最多保留 2 位小数，如 `1.45 seconds`、`1.45 minutes`。 |
| `Model` | 模型名，未知时显示 `(unknown)`。 |
| `Input` | 输入 Token 数，括号内为缓存命中 Token 数，如 `56.51K ( 49.52K )`。 |
| `Output` | 输出 Token 数，括号内为思考 Token 数，如 `500 ( 200 )`。 |
| `Cache hit` | 缓存命中 Token 数 ÷ 输入 Token 数，以百分比显示，保留 2 位小数。 |
| `Price` | 按价格表估算的单条请求金额。 |

默认按请求开始时间降序排列，最近的请求在前。`req --asc` 改为升序，`req --desc` 显式指定降序；这两个专属参数放在 `req` 后面，不能同时启用。时间戳相同时按请求 ID 确定顺序。

`req --models MODEL` 精确匹配记录中的模型名，可用逗号分隔多个模型。`req --num N` 最多输出 N 条请求，N 必须为正整数。查询先应用 `--time` 和 `--models`，再按指定顺序取前 N 条。默认取最近 N 条，配合 `--asc` 时取最早 N 条。匹配记录不足 N 条时全部输出。

`Request Counts`、模型费用和 `Sum` 金额均按实际选中的请求计算。报告标题会显示指定的模型和数量上限。

未结束请求的耗时、缺失的 Token 数，以及输入 Token 为零或数据缺失时的缓存命中率显示 `-`。没有匹配请求时，次数表显示零，日志表保留表头。

数据库内部使用 UTC Unix 毫秒保存请求时间。SQLite 启用 WAL，因此代理运行时可以执行独立的 `sum` 或 `req` 查询。`req` 的两张表从同一数据库快照读取，确保请求次数与明细一致。

### 网页日志查询

#### 启用与访问

面板默认关闭。启动代理前设置 `CODEXPASS_WEB_ENABLE=true`，并通过 `--codexpass-sqlite DIR` 或 `CODEXPASS_SQLITE` 指定日志目录。面板以只读方式查询该目录下的 SQLite 请求日志。日志关闭时，页面会显示配置提示。

`CODEXPASS_WEB_LISTEN` 控制独立的 HTTP 监听地址，默认是 `127.0.0.1:8888`。面板无需登录。通过带认证的反向代理访问回环监听时，将转发的 `Host` 设为回环监听地址。

#### 页面与操作

| 页面 | 查看内容与操作 |
| --- | --- |
| **Overview** | 最近 24 小时的请求数及各模型成功率，最近 24 小时和全部历史的估算金额。配额区按账号显示各 Codex 周期的剩余比例和下次重置时间。 |
| **Usage** | 可组合筛选时间、模型、接口和请求结果。模型表列出 Token 用量、平均 TPS 和平均首 Token 延迟，下方展示各模型的请求量占比以及请求量、Token 和缓存命中率趋势。 |
| **Request logs** | 可按时间、端点、模型和结果查单条请求。从 Endpoints 跳转时，端点筛选框会选中对应端点。`Duration` 后显示 TPS 和首 Token 延迟（TTFT，毫秒）。可按开始时间切换排序，每页可显示 10、25、50 或 100 条，默认 25 条。 |
| **Endpoints、Models** | 按接口或模型查看请求及结果。两页均提供请求量和 Token 消耗的占比及趋势图。Models 还按模型展示缓存命中率趋势。 |
| **Outcomes** | 按请求结果查看数量、占比和最近一次请求时间，并查看各结果的请求量趋势。 |
| **Performance** | 按模型查看 TPS、TTFT 的分位数和整体请求结果。点击模型可在弹窗中查看该模型在同一时段的结果占比及比率趋势。 |
| **Quota Reset** | 查询账号剩余额度、下次重置时间和重置券。周时间轴对照额度已用比例与七天周期内已过去的时间。该页可在 SQLite 日志关闭时使用。 |

在 Usage、Endpoints、Models 或 Outcomes 页选择模型、接口或请求结果，可跳转到同一时段的请求日志，并带上所选条件。

兑换重置券时，先在弹窗核对账号和券，确认后才提交给上游。兑换请求须来自同一面板来源并通过确认校验。查询配额或重置券以及兑换时，每次上游 HTTP 请求限时 8 秒，OAuth 刷新另行处理。

#### 筛选与导出

Usage、Request logs、Endpoints、Models、Outcomes 和 Performance 默认显示最近 24 小时。时间选项包括全部时间、最近 1 小时、6 小时、24 小时、7 天、30 天和自定义范围。同一浏览器标签页内，带时间筛选的页面共享上次应用的时段，其他筛选按页面保存。「重置」清除共享时段并恢复当前页的默认筛选。

自定义范围可在日历中选日期，也可输入 `YYYY-MM-DD` 或 `YYYY-MM-DD HH:MM:SS`，支持只填一端。时间按代理主机的本地时区解释。只填日期时，确认后保留日期格式，起点取当天零点，终点覆盖整天。填入截止时刻时，包含该秒内的全部请求。

Usage 和 Request logs 可同时选择多个模型。点击「应用筛选」查看合计，选择「全部模型」清除模型限制。Request logs 导出 CSV 或复制 Markdown 时，会按当前排序包含全部匹配记录。

Performance 页会在当前浏览器中自动保存 TPS 公式和分位数方向。切换页面、刷新或重新打开同一面板时，会恢复这两项选择。

日志分页、排序和导出沿用首次查询的结果快照。重新查询后可看到新请求及状态变化。含未结束请求的快照保存在服务内存中，闲置 30 分钟、被淘汰或服务重启后失效。翻页遇到失效快照会保留筛选并返回第一页，导出时会提示刷新。下载开始前，服务会生成临时文件并释放 SQLite 读事务。

#### 统计口径

- Usage 和 Request logs 的统计卡片汇总全部匹配记录，包含各结果数量、输入及缓存读取 Token、输出及推理 Token、成功率和估算金额。总请求数包含取消和未结束。成功率为成功数 ÷（成功数 + 失败数），分母为零时显示「—」。统计卡片和 Usage 模型表中的请求数和 Token 数达到千时使用 K/M/B 缩写，保留两位小数。
- TPS 默认按 `（输出 Token 数 − 1）÷（总耗时 − 首 Token 延迟）` 计算，时间按秒计。该公式至少需要两个输出 Token，且首 Token 后的耗时须大于零。Performance 页的「− TTFT」使用此公式。点击切换为「+ TTFT」后，按每条请求的输出 Token 总数除以请求总耗时（秒）计算 TPS，再汇总分位数。只要有有效的输出 Token 数和正的总耗时，这种算法也能统计缺少首 Token 延迟的请求。Usage 按模型对 TPS 和首 Token 延迟分别取算术平均，每项仅使用有该项测量值的请求。页面用「—」表示缺少测量值。
- Token 总量是已上报的输入与输出之和，输入已含缓存读取量。缓存命中率用缓存读取总量除以输入总量，只统计同时上报有效输入和缓存读取量的请求。Usage、Endpoints 和 Models 按同一口径计算 Token，Models 的缓存命中率按 Usage 的口径计算各时段和选定范围的总计。
- Performance 分别对 TPS 和 TTFT 的有效样本做线性插值。分位数表默认显示「↓ Worst」，从 P50 到 P99，TPS 取较低的一端，TTFT 取较高的一端。点击「↓ Worst」可切换为「↑ Best」，查看较高的 TPS 和较低的 TTFT。两种模式的 P50 都是中位数。环形图按成功、失败、取消展示已结束请求的占比。折线图的成功率和失败率以成功数加失败数为分母，取消率以全部已结束请求数为分母。
- 金额使用内置价表或显式指定的价格文件估算，只合计可计算的费用。价格文件出错时，请求和配额统计仍可查询。金额显示及错误处理见[价格表与费用估算](#价格表与费用估算)。

#### 界面与图表

面板默认使用英语和亮色主题。顶栏可切换亮色或暗色，以及英语、简体中文、法语、德语、意大利语和日语，浏览器会保存这两项偏好。视口宽度在 740 px 及以下时，面板使用折叠导航、纵向明细表和单月日期选择器。 [桌面参考稿](UI-Design/DesktopUI/) · [手机参考稿](UI-Design/MobileUI/)

趋势按代理主机本地时区的请求开始时间分组。Endpoints、Models、Outcomes 和 Performance 的成对图表中，环形图在桌面端位于折线图左侧，在移动端位于折线图上方。环形图图例列出分组数值和占比，中心标签随可用空间调整字号。Endpoints 和 Models 的请求量和 Token 趋势分别按对应总量排序，默认各显示最多八组。

通过图例的彩色复选框可切换曲线。Usage 的 Token 图可单独显示总量、输入、缓存读取和输出，切换后仍有曲线可见时，提示框会保留采样点并更新数值。Performance 的整体视图和模型弹窗可独立切换各条结果比率曲线。

鼠标悬停、点按或方向键可查看采样值，缺少测量值时显示「无数据」。触屏点按或横滑可选中采样点，松手后保留，点图表外关闭提示。分组较多时可在提示框内滚动。

### 价格表与费用估算

网页面板、`sum` 和 `req` 默认使用编译进程序的 `prices.example.json`。可用 `--price FILE` 或 `CODEXPASS_PRICE` 指定自定义价格文件，命令行参数优先。[价格表](prices.example.json)

```bash
./codex-pass sum --codexpass-sqlite ./usage --time 1M --human
./codex-pass --price ./prices.local.json req --codexpass-sqlite ./usage --time 1h --human
```

自定义文件按字段覆盖内置价格表，未指定的字段沿用内置值。模型名与日志中的模型名精确匹配。费率使用非负 JSON 数字，允许为零。若指定其他币种，则只使用外部文件提供的模型和工具费率。

按总 Token 计价的模型在 `short_context` 和 `long_context` 中分别提供 `input`、`cached_input`、`output` 三项每 Token 单价。输入 Token 总数（包含缓存命中 Token）小于或等于 `context_threshold` 时用短上下文价。输入超过阈值时用长上下文价。逐条按下式估算后，再按模型及全局合计。

`Price = (Input - Cached input) × input + Cached input × cached_input + Output × output`

缓存写入 Token 使用普通输入价格，已包含在输入 Token 中；思考 Token 已包含在输出 Token 中，两者都不额外累加费用。`service_tier` 标识所选价格表的档位，并显示在查询输出中；当前日志未记录每条请求的服务档位，因此所有选中请求统一按合并后的价格表估算。

图像和实时对话使用 OpenAI Standard 费率。`modalities` 中的 `text`、`image`、`audio` 分别填写每 Token 单价，按上游用量分项计算。`audio_per_minute` 是每分钟音频单价。`estimated_audio_per_minute` 是公开的每分钟参考估算，仅在分项不足以按 Token 估价且有音频时长时使用。 [OpenAI API 价格](https://developers.openai.com/api/docs/pricing#multimodal-models)

`tools.web_search.per_call` 是独立联网搜索的每次调用费。每条成功的 `/v1/alpha/search` 或 `/codex/alpha/search` 日志按一次公开 API 工具费估算，默认 USD 0.01。有可计价的 Token 用量时，再加模型费用。历史记录可直接参与计算。[OpenAI API 工具定价](https://developers.openai.com/api/docs/pricing#tools)

SQLite 的 `pricing_usage` 列保存分项用量、音频时长及 SVG 编写模型的用量。SVG 编写和图像渲染分别按各自的模型计价。实时对话逐轮累计有效明细，缺失轮次或缺少某类费率时，报表保留可计算的金额并标注 `(partial)`。读旧版日志时，缺失的明细按空值处理。只有建连记录的 WebRTC 通话和缺少用量的转写仍显示 `-`。

以下三张命令行报表默认显示 `Price` 列，底部的 `Sum` 行合计金额。

- `sum` 的 `Token Usage`：显示每个模型及全部模型的费用。
- `req` 的 `Request Counts`：显示每个模型及全部模型的费用。
- `req` 的 `Request Logs`：显示每条请求的费用。

`Sum` 从请求明细合计，已有的 `All models` 行不会被重复计入。费用以精确十进制计算，仅在显示时四舍五入：小于 `1` 的金额最多保留五位小数，大于或等于 `1` 的金额最多保留三位小数，至少保留两位小数，例如 `USD 0.18915`、`USD 261.165`。`Price` 列显示币种和金额，并左对齐。`--human` 继续格式化请求次数和 Token 数，金额保持十进制显示。

单条请求的费用全部无法计算时显示 `-`，只有部分费用可计算时显示金额与 `(partial)`。模型和总计累加可计算的费用，存在缺失项时也标注 `(partial)`，并在表格后分别注明完全缺少费用和只能估算部分费用的请求数。全部无法计价时，总计显示 `- (partial)`。没有匹配请求时合计为零，网页金额沿用相同的计算规则。指定的价格文件无法读取或格式有误时，`sum` 和 `req` 会报错，网页金额卡片会提示检查配置，服务日志会记录原因。

## 调用示例

流式请求：

```bash
curl -N http://127.0.0.1:7777/v1/responses \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  -H 'session-id: cache-experiment-1' \
  --data '{
    "model":"gpt-6-luna",
    "stream":true,
    "prompt_cache_key":"cache-experiment-1",
    "input":[{"role":"user","content":[{"type":"input_text","text":"Hello"}]}]
  }'
```

非流式请求：

```bash
curl http://127.0.0.1:7777/v1/responses \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{"model":"gpt-6-luna","stream":false,"input":"Hello"}'
```

省略 `stream` 时，代理执行非流式聚合。启用 SQLite 或 Debug 日志时，代理会读取流式 SSE 中的用量和时延信息，发给客户端的 SSE 仍按原字节转发。代理应用前文的兼容改写时会重新编码请求 JSON，并保留 `prompt_cache_key`。非流式聚合支持多行 `data:`、`\r\n`、keepalive 和任意 TCP 分块。

Chat Completions 请求示例：

```bash
curl http://127.0.0.1:7777/v1/chat/completions \
  -H 'Authorization: Bearer sk-local-secret' \
  -H 'Content-Type: application/json' \
  --data '{
    "model":"gpt-6-luna",
    "messages":[{"role":"user","content":"Hello"}]
  }'
```

在相同请求中设置 `"stream": true` 可获得 `text/event-stream` 格式的 Chat Completion 块。`stream_options.include_usage: true` 会在结束块后、`[DONE]` 前增加一个空 `choices` 且带 `usage` 的标准 Usage 块。Chat 输入支持 `system`、`developer`、`user`、`assistant`、`tool` 消息，文本、图片、音频内容块和函数调用；`n` 仅支持 `1`。输出会拼接 Responses 的 `output_text`，并将 `function_call` 映射为 Chat 的 `tool_calls`。

### 音频和图像接口

| 功能 | `/v1` 路由 | 启用 `--codex` 后的路由 |
| --- | --- | --- |
| 录音转写 | `POST /v1/audio/transcriptions` | — |
| 实时转写 | `WS /v1/realtime?intent=transcription` | — |
| WebSocket 语音对话 | `WS /v1/realtime?model=...` | — |
| WebRTC 语音对话 | `POST /v1/realtime/calls` | — |
| 图像生成 | `POST /v1/images/generations` | `POST /codex/images/generations` |
| 图像编辑 | `POST /v1/images/edits` | `POST /codex/images/edits` |

`/v1` 入口使用本地 Key，浏览器也可通过 `realtime` 和 `openai-insecure-api-key.<本地 API Key>` 子协议完成 WebSocket 鉴权。代理使用已配置的 ChatGPT 登录凭证访问上游。两种 WebSocket 连接都计入定时重启的活跃请求数。

- 录音转写接收含 `file` 和 `model` 的 multipart 表单，转发到 `/backend-api/transcribe`。实际转写模型由 ChatGPT 选择。用同一段合成语音请求流式输出、时间戳、字幕、说话人标注和 `logprobs` 时，上游均返回 HTTP 200 和同样结构的 JSON，仅有最终文本与音频资源信息。代理支持 `{"text":"..."}` 或纯文本，对这些需要上游额外数据的请求返回 HTTP 400。[OpenAI 文件转写接口](https://developers.openai.com/api/docs/guides/speech-to-text)
- 实时转写使用 `/backend-api/dictation/stream`，接受 Base64 编码的 24 kHz 单声道 PCM16LE。客户端手动提交每段录音，每段使用一个最长 5 分钟的上游会话，同一条客户端 WebSocket 可以继续转写下一段并沿用选定账号。每条连接记录一行日志，模型列显示最后完成一段时配置的模型。报表按每段完成时的模型和音频时长估算费用。
- 使用配置的 ChatGPT 登录凭证和 `gpt-realtime-1.5` 直连 `wss://chatgpt.com/backend-api/codex/realtime` 时，实测握手返回 HTTP 403。代理通过 `/backend-api/codex/realtime/calls` 建立 WebRTC 通话并收到了 `session.created`，音频经 Opus 音轨传输，事件经 `oai-events` 数据通道传输。代理主机需要能通过 UDP 访问上游媒体端点。
- WebSocket 语音对话默认使用 24 kHz 单声道 PCM16LE（`audio/pcm`），也接受 8 kHz 单声道 G.711 μ-law（`audio/pcmu`）和 A-law（`audio/pcma`），代理在客户端格式和上游 Opus 之间双向转码。通过 `session.update` 的 `session.audio.input.format` 和 `session.audio.output.format` 独立设置输入与输出，`response.create` 的 `response.audio.output.format` 可覆盖单次回复的输出格式。[OpenAI Realtime 客户端事件](https://developers.openai.com/api/reference/resources/realtime/client-events)
- `POST /v1/realtime/calls` 通过同一个 Codex 接口交换 SDP。后续媒体和 Realtime 事件由客户端与上游直接交换，SQLite 的成功状态对应建连响应。实测 Codex 上游的 `client_secrets` 返回 HTTP 404，通过 WebSocket 加入有效 `call_id` 对应的活跃通话返回 HTTP 403。
- 图像接口遵循各自前缀的鉴权规则。生成请求使用 `model` 和 `prompt`，JSON 编辑请求在 `images` 数组中提供参考图。`/v1/images/edits` 也接受 multipart 的 `image`、`image[]` 和可选的 `mask` 文件，代理转为 Codex JSON。`/v1` 图像接口在 `stream: true` 时即时转发 SSE。多图请求收到第 `n` 个完成事件后才记为成功。若上游返回最终 JSON，先校验图片数量和用量，再逐图发送完成事件。各事件携带同一份整批用量，SQLite 只记录一次。缺少必要用量且无法推导时返回 HTTP 502。

[音频和图像接口调用示例](README_ZH.md#音频和图像接口)

### 独立联网搜索

`POST /v1/alpha/search` 和 `POST /codex/alpha/search` 遵循各自前缀的鉴权规则。查询放在 Codex JSON 的 `commands.search_query` 中，代理按原字节转发请求及上游响应。启用 SQLite 后会记录上游上报的用量。[联网搜索调用示例](README_ZH.md#web-search联网搜索)

## Codex 内置 OpenAI Provider

同一个代理进程可以同时服务以下两种方式，由客户端的 Base URL 路径选择：

| Base URL 路径 | 客户端 | 本地认证 | 请求体处理 |
| --- | --- | --- | --- |
| `/v1` | 通用 OpenAI 客户端，或 Codex 自定义 Provider | 发送通过 `--key` 或 `CODEXPASS_KEY` 配置的任意一个 Bearer Key | 保留现有 Responses 兼容改写和 Chat Completions 转换 |
| `/codex` | Codex 内置 `openai` Provider，保持 ChatGPT 登录 | 不要求本地 Key；须由代理启动参数 `--codex` 启用 | 原始请求体按字节转发，不改业务参数 |

在现有启动命令中加入 `--codex` 即可同时提供这两个入口，原来的 Key 和 Auth File 继续使用：

```bash
./codex-pass --key sk-local-secret --codex --codexpass-sqlite ./usage /path/to/copied-auth.json
```

使用新入口时，在用户级 `~/.codex/config.toml` 中选择内置提供方，覆盖基础地址，并保持客户端的 ChatGPT 登录：

```toml
model_provider = "openai"
openai_base_url = "http://127.0.0.1:7777/codex"
```

把地址改为 Codex 所在主机可以访问的代理地址；这两个设置应放在第一个 TOML 表之前。已有自定义 Provider 的声明可以保留，但 `model_provider` 必须选为 `"openai"`。不需要新建 `[model_providers.openai]`，也不需要为此入口配置 `env_key` 或 `model_catalog_url`。移除生效的 `model_catalog_json`，否则本地目录会覆盖远程获取。修改后重启 Codex。

Codex 自动请求 `/codex/models?client_version=...` 获取完整模型目录，并向 `/codex/responses` 发送推理请求。此方式依赖 ChatGPT 登录，不能替换成 API Key 登录后仍期待自动发现目录；通用 API Key 客户端和 Codex 自定义 Provider 继续使用 `/v1`。配置机制见 [Codex 官方高级配置](https://learn.chatgpt.com/docs/config-file/config-advanced) 和 [模型目录说明](https://learn.chatgpt.com/docs/model-catalogs)。

`/codex/responses` 保留客户端发出的全部 JSON 字段和值，包括未知字段，不执行 `store`、`stream`、`service_tier`、`temperature`、`input` 或缓存参数的兼容改写。支持 Codex 的 zstd 压缩请求，也接受 gzip：只解压检查副本以提取模型、思考强度和缓存键，转发及 401 重试始终使用原始请求字节与 `Content-Encoding`。压缩前后的请求体均受请求大小限制。上游拒绝参数时直接返回其错误。

认证仍由代理所配置的 Auth File 提供，客户端的认证头和账号头会被替换。原生推理请求的 SQLite `endpoint` 为 `codex/responses`。客户端未指定 `Accept-Encoding` 时，代理向上游发送 `Accept-Encoding: identity`，便于读取终止事件中的用量。WebSocket 探测返回 HTTP 426，提示 Codex 改用 HTTP/SSE。JSON 成功响应保留上游状态码、可转发的响应头和正文。

可用本机官方 Codex 做隔离集成测试；测试使用临时客户端配置、虚拟登录凭据和本地模拟上游，不使用真实账号：

```bash
CODEX_PASS_TEST_CODEX_BIN=/path/to/codex cargo test --locked --test codex_client -- --ignored
```

## Codex 模型目录

`GET /v1/models` 使用同一个本地 API Key 认证，代理用配置的 Auth File 请求 `https://chatgpt.com/backend-api/codex/models`。未提供 `client_version` 或其值为空时，自动补为 `0.166.0`；显式传入的版本号和其他查询参数保留原始编码、顺序及重复值，启用后的 `/codex/models` 同样适用。返回的完整 Codex 模型目录、HTTP 状态码、ETag 和缓存控制头直接转发，不转换为只有模型 ID 的 OpenAI 模型列表，也不在代理内缓存或合并多个账号的目录。账号按 `session-id` 稳定选择，没有该头时使用第一个 Auth File。此接口支持自动刷新令牌和一次 401 重试，不计入 SQLite 推理用量日志。

```bash
curl 'http://127.0.0.1:7777/v1/models?client_version=0.164.0' \
  -H 'Authorization: Bearer sk-local-secret'
```

Codex 使用自定义提供商时，在 `config.toml` 对应提供商下显式配置 `model_catalog_url`，指向代理的目录接口。例如，代理运行在本机：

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

将客户端的 `CODEX_PASS_KEY` 设为代理已配置的任意一个 Key。远程连接时，把两个 URL 中的 `127.0.0.1:7777` 换成客户端可访问的代理地址。Codex 会自动附加自己的 `client_version`，无需在配置中手写版本号。把 `api_key_model_discovery = true` 加到已有的 `[features]` 表中，不要重复声明该表：桌面端可能通过运行时设置关闭此开关，显式配置可覆盖该设置；关闭时，配置 `model_catalog_url` 会使模型选择器为空。移除生效的 `model_catalog_json` 配置，因为本地目录覆盖会阻止远程获取。配置机制见 [Codex 官方模型目录说明](https://developers.openai.com/codex/model-catalogs)。修改后重启 Codex。

## 账户命令

`quota`、`reset` 和 `models` 使用传入的认证文件或 `CODEXPASS_AUTH_FILE` 直接查询上游，无需启动代理、配置本地 API Key 或启用 SQLite。

```bash
./codex-pass quota /path/to/copied-auth.json
./codex-pass reset /path/to/copied-auth.json
./codex-pass reset 1 /path/to/copied-auth.json
./codex-pass models --client-version 0.166.0 /path/to/copied-auth.json
```

- `quota` 按认证文件显示七天配额周期的已用比例、剩余比例和下次重置时间。
- `reset` 列出可用重置券。所有认证文件均返回完整的券详情后才会编号，券号从 1 开始。`reset N` 显示所选券并要求输入 `y` 或 `Y` 确认，直接回车会取消。
- `models` 按认证文件查询 Codex 和 ChatGPT 模型目录。`--client-version` 控制 Codex 目录请求的客户端版本，默认为 `0.166.0`。

## 上游认证与亲和性

推理、模型目录、独立工具和语音对话使用 `https://chatgpt.com/backend-api/codex`，录音与实时转写使用 `https://chatgpt.com/backend-api`。推理请求映射到 `/responses`。代理替换客户端的 `Authorization` 和 `ChatGPT-Account-ID`，并保留推理请求中客户端显式提供的 `session-id`、`thread-id`、`originator` 等非认证头。没有显式 `session-id` 时，若推理请求包含字符串 `prompt_cache_key`，代理将该值作为上游 `session-id`。

多个 Auth File 按文件去重，再按 `prompt_cache_key` 优先、`session-id` 次之的顺序做稳定选择。两者均无时使用第一个文件。代理检查 JWT 是否将在 5 分钟内到期，没有 JWT 到期时间时依据 `last_refresh` 是否已超过 8 天判断。刷新前会获取认证文件旁的锁并重新读盘。若上游在尚未输出前返回 401，会先复用磁盘上的有效新令牌，必要时才刷新，然后重试一次。刷新请求一旦发出，调用方断开后仍会处理上游响应并写回收到的新令牌。

代理使用官方 Codex CLI 源码中可确认的 OAuth refresh JSON grant、`ChatGPT-Account-ID`、`session-id`、`thread-id`、`originator` 和 User-Agent 协议习惯；它不生成或注入 Codex 的私有 turn metadata。

## Debug 日志

`--codexpass-debug` 或 `CODEXPASS_DEBUG` 指定 JSON Lines 调试日志路径，Unix 上文件权限设为 `0600`。每条记录都有 `timestamp`、`request_id` 和 `stage`。主要阶段包括以下几项。

- `CLIENT_REQUEST`、`REQUEST_DIFF`、`AUTH_SELECTION`、`UPSTREAM_REQUEST`、`UPSTREAM_RESPONSE_HEADERS`
- `UPSTREAM_SSE`、`UPSTREAM_COMPLETED`、`CLIENT_RESPONSE`、`REQUEST_SUMMARY`

日志中包含客户端与实际上游 JSON、请求头对照、自动字段差异、账号文件编号、缓存键、实际 session id、时延和上游 Usage。缓存计量会以 `absent`、`null`、`zero`、`positive`（以及异常负数）区分 `input_tokens`、`cached_tokens`、`cache_write_tokens`，从不自行推测。

日志会脱敏 Bearer 凭证、`sk-...`、OAuth Access / Refresh / ID Token；脱敏仅发生在日志副本上，绝不会影响上游请求。独立线程按顺序写入日志。队列满时，请求会等待写入，不会丢弃记录。

通过 `--key` 设置的值会出现在进程参数中。可以从受保护的环境文件中设置 `CODEXPASS_KEY`。

## 诊断脚本

脚本不会自行寻找或使用任何凭证。调用者明确传入 Auth File 后才会启动本地代理并向上游发送请求。

准备一个基础 JSON（Developer 前缀至少 1500 tokens）后运行缓存实验：

```bash
scripts/probe_cache.sh \
  --bin ./codex-pass \
  --auth /path/to/copied-auth.json \
  --key sk-local-secret \
  --request ./request.json \
  --model gpt-6-luna \
  --cache-key fixed-translation-key \
  --session-id fixed-translation-key
```

脚本将同一请求发送三次，保存每次响应、首字节与总耗时记录，以及完整的 `proxy.jsonl`。汇总表显示 HTTP 状态、Input、Cached、Cache Write 和总耗时。

Fast / Priority 对照：

```bash
scripts/probe_fast.sh \
  --bin ./codex-pass \
  --auth /path/to/copied-auth.json \
  --key sk-local-secret \
  --request ./request.json \
  --model gpt-6-luna
```

它按 `service_tier` 缺省、`fast`、`priority` 各运行三次，并记录请求值、响应回显、Usage 和时延。当前代理会将 `fast` 显式改写为 `priority`；可在同目录的 `proxy.jsonl` 中查看原始请求、实际上游请求和 `REQUEST_DIFF`。脚本只报告观测结果；响应回显值不被解释为调度行为的充分证据。

## 范围

未提供用户系统、模型映射、通用参数修复、请求内容缓存或负载均衡。聚合非流式请求的 SSE 时，如果流结束前缺少 `response.completed`，或收到 `response.failed`、`response.incomplete`、`error` 事件，代理返回 HTTP 502 聚合错误。超过聚合体积上限时返回 HTTP 413。
