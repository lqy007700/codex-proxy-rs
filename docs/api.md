# Codex Proxy RS 接口

本文描述当前源码的公开 HTTP 合同，路由以 `backend/crates/gateway-api/src` 中的 router 为准

配置客户端见[部署文档](../deploy/README.md#客户端配置)，内部职责见[系统架构](architecture.md)，部署实例的功能以实际运行版本和 revision 为准

| 查找内容 | 入口 |
| --- | --- |
| 鉴权与响应 | [公共约定](#1-鉴权与公共约定) · [浏览器会话与 Key 自助页](#4-浏览器认证) |
| 客户端协议 | [Responses、Chat、Messages、Images、模型与 Provider 操作](#3-模型数据面与模型目录) · [额度查询](#api-key-额度查询) |
| 账号与授权范围 | [账号](#5-账号) · [代理](#独立代理管理--managed-proxies) · [分组](#6-账号分组) · [Client Key](#7-client-key) |
| 系统与运维 | [健康检查](#2-健康检查) · [运行设置](#8-运行设置) · [备份](#9-备份) · [统计与诊断](#10-dashboard用量与错误) · [版本与更新](#11-版本更新与重启) |

## 1. 鉴权与公共约定

### OpenAI 数据面客户端接口

默认情况下，`/v1/*` 使用管理端创建的 Client Key：

```http
Authorization: Bearer sk_...
```

自动生成的 Key 保持 `sk_` 格式；迁入的自定义 Key 使用保存时的原值，不限制前缀或固定长度。
无论格式如何，只有已保存且启用的 Client Key 能通过鉴权

`/v1/messages`、`/v1/messages/count_tokens`、`/v1/models` 和 `/v1/models/{model_id}` 也接受 `x-api-key: <Client Key>`。
`/v1beta` GenAI 入口也接受 `x-goog-api-key: <Client Key>`。
同时提供两个认证头时优先使用 `Authorization`，不会在 Bearer 认证失败后改用另一把 Key。
客户端提供网关 Client Key，上游密钥只由服务端选中的账号提供

Codex 原生生图配置还会携带 `X-OpenAI-Actor-Authorization: proxy-managed`。
它仅用于客户端识别服务端托管认证，不能代替 Client Key。网关和 OpenAI Provider 都会过滤该请求头，
上游账号身份只由服务端选中的账号提供；不要把真实账号 token 放进该标记

Client Key 通过账号分组限定路由范围：未绑定分组时可使用全部账号，绑定一个或多个分组时只能使用
已启用分组成员的并集。分组可以混合 `openai` 与 `xai` 账号；同一请求只会在模型能力明确匹配且满足
重放安全边界时跨 Provider fallback

运行设置可以分别配置 `minCodexDesktopVersion` 与 `minCodexCliVersion`。两者只接受 SemVer，`null`
表示不限制。API 在 Client Key 鉴权成功后识别官方 Desktop/CLI 请求头；适用门禁的客户端没有合法版本，或版本
低于对应门槛时，仅限制 OpenAI 平台。固定 OpenAI 入口在转发或升级连接前返回 `400 Bad Request`；
多平台 Key 按实际选中的平台执行门禁，拒绝后不再换平台重试，模型目录排除受限来源。只读 `/v1/usage` 不受影响。
未知客户端保持兼容，不应用版本门禁

`minCodexCliVersion` 检查官方客户端 User-Agent 产品段中的 Core 版本，支持
`codex_cli_rs`、`codex-cli`、`codex-tui`、`codex_exec`、`codex_vscode`、`codex_sdk_ts`、
`codex_python_sdk`、`codex-app-server`、`codex-app-server-sdk` 与 `codex_mcp_server`
名称按完整标识匹配且不区分大小写，括号后缀中的应用或 SDK 版本不能替代 Core 版本

TUI 连接共享 App Server 时，User-Agent 可以是 `Codex Desktop/<Core 版本> … (codex-tui; <TUI 版本>)`。
这种请求按 CLI 门槛检查前缀中的 Core 版本，`version` 头可以省略或与 Core 版本相同。
若该头提供不同的值，或 UA 另含 Desktop 应用版本后缀，则按 Desktop 规则校验

Desktop 应用版本优先取 `version` 头，未提供时取 User-Agent 后缀 `(Codex Desktop; <应用版本>)`。
若 `version` 头与 User-Agent 前缀 `Codex Desktop/<Core 版本>` 中的有效 Core 版本完全相同，且 UA 包含应用版本后缀，网关按后缀校验。
ChatGPT 远程控制使用 `(codex_chatgpt_<平台>_remote; <版本>)` 形式的 User-Agent 后缀，已知平台包括
`android` 和 `ios`。网关按该命名格式识别非空的平台名，后缀须完整，平台名和版本均不能含空白、括号或分号。
这类 Desktop 请求未提供应用版本时不应用版本门禁；Core 版本和
远程客户端版本不能替代 Desktop 应用版本，因此也无法保证其满足 Desktop 最低版本要求。
携带 `version` 头或 Desktop 应用版本后缀时仍按上述规则校验，非法版本不会因远程标记而放行

低版本响应使用 OpenAI 风格错误格式：

```json
{
  "error": {
    "message": "Codex CLI 0.151.0 is outdated. Upgrade to 0.152.0 or later.",
    "type": "invalid_request_error",
    "code": "client_version_too_old",
    "client": "codex_cli",
    "current_version": "0.151.0",
    "min_version": "0.152.0"
  }
}
```

因缺失或非法版本被门禁拒绝时，`code` 为 `client_version_unavailable`，`current_version` 为 `null`，
提示检查客户端版本及反向代理是否保留 `User-Agent` 和 `version` 头

### 可信调用方身份

Client Key 的 `identityPolicy` 默认为 `{ "mode": "direct" }`，以 CPR Key 隔离亲和，忽略客户端伪造的身份头。
New API 共用 CPR Key 分发多用户、多 Token 请求时，管理员可将该 Key 配置为：

```json
{"mode":"newApi","sourceId":"b7bb7de9-7b06-4caa-8070-352af86a8a4a","allowUnidentified":false}
```

`sourceId` 引用启用的稳定身份来源；同一 New API 实例的替换 Key 应复用该来源。
New API 须在验证终端 Token 后覆盖以下头，不得透传终端用户自行提交的值：

```http
Authorization: Bearer <共享 CPR Key>
X-CPR-User-Id: 101
X-CPR-Token-Id: 1001
```

两个 ID 均使用正整数的规范十进制字符串，最大为 `18446744073709551615`；前导零、空白、
逗号合并或重复头不能建立可信身份。CPR 只信任显式配置的转发 Key，来源由该 Key 的配置确定，不接受请求指定来源。
这些 ID 不包含实际 Token 密钥；持有转发 Key 即具备声明该来源下用户和 Token 的权限，该 Key 只应交给可信分发端

可选 `X-CPR-Token-Name` 用于亲和列表展示 Token 名称，由 New API 在认证后覆盖填写。
字段使用 UTF-8 百分号编码（New API 的 `url.PathEscape`），CPR 在接收时解码一次，`+` 保持原字符。
编码值最长 768 字节，解码后的名称最长 256 字节；重复头、非法百分号编码、空白、无效 UTF-8、控制字符或超长值均忽略。
仅完整可信 New API 身份采信名称，名称不参与认证、账号选择、绑定或续接隔离，也不转发上游。
有效名称随后续准入更新，缺失或无效值保留未过期绑定的已有名称，无名称时页面显示 `Token #ID`

New API 以来源、用户和 Token 隔离调用方，轮换 CPR Key 不改变该身份。账号亲和按调用方内的逻辑会话建立，不同会话独立调度。
同一用户的不同 Token 不共享会话、轮次或传输关联。指定账号和自动切换见[账号亲和与换号](#账号亲和与换号)。
认证、预算、并发和分组权限仍归 CPR Key；来源停用后关联 Key 无法通过新请求认证。
身份头在最终出站边界移除，不传给模型上游。HTTP JSON、SSE 与 Responses WebSocket 均使用此身份；
New API 模式的 Live 创建、挂断、Realtime sideband、视频文件与 MCP 入口暂不支持，返回 `501`

身份头缺失、部分缺失、重复或非法时，请求仍须通过 CPR Key 认证，但不会仅因身份识别失败返回 `401`。
`allowUnidentified` 默认关闭，此时回退到该 CPR Key 原有直连范围，复用直连亲和与续接规则；
降级请求不归属任何 New API 用户，同一 CPR Key 下的降级请求共用范围，不能据此提供用户或 Token 隔离。
开启 `allowUnidentified` 时，识别失败的请求改用每次请求独立的临时范围，不建立会话绑定或轮次关联，
也不能使用 `previous_response_id`，适用于渠道探测。合法双 ID 不受此开关影响

降级请求不能读取已识别 New API 用户的续接记录，用户和 Token 之间的原生续接归属检查仍然生效。
转发请求的原生续接必须找到同一来源、用户和 Token 的原始账号记录；记录丢失或归属不符时拒绝续接，须发送完整历史开始新链

### 管理接口

所有 `/api/admin/*` 请求都需要以下任一鉴权方式：

- 管理员登录后得到的 `cpr_session` Cookie（服务端会话身份必须为 `admin`）
- `x-api-key: <admin-api-key>`

同源管理端的登录和退出根据浏览器 `Origin` 自动设置会话 Cookie：HTTP 来源省略 `Secure`，
HTTPS 来源以及缺失、`null` 或非法来源保留 `Secure`。`HttpOnly`、`SameSite=Lax` 始终保留。
不根据 `X-Forwarded-Proto` 等转发头降级；HTTPS 反代使用 HTTP 回源不影响 Cookie。
部署要求见 [公网访问](../deploy/README.md#公网访问)

请求无需自带 `x-request-id`；缺失时服务端自动生成 UUID 并在响应头回传同一 request ID。
`api.request_id_header` 可改变注入与回传的 header 名，管理端鉴权不依赖该名字。
管理端 JSON 与动态响应统一带 `Cache-Control: no-store`

管理端长度已知且至少 1 KiB 的 `application/json` 响应按 `Accept-Encoding` 协商 gzip，
压缩时返回 `Content-Encoding: gzip`，可协商的响应带 `Vary: accept-encoding`。
小响应、SSE、其他流式正文及已有内容编码的响应不再压缩；模型执行接口不经过管理端压缩层

配置了 CORS 白名单 origin 时，跨域请求以凭据模式放行，仅允许 `GET`/`POST` 方法和
`authorization`、`content-type`、`x-api-key`、`anthropic-version`、`anthropic-beta` 与 request ID 请求头，不使用通配符

普通成功响应使用以下信封：

```json
{
  "code": 200,
  "message": "OK",
  "data": {}
}
```

所有 `/api/admin/*` 错误（包括 JSON/Query rejection、未知路由和错误 HTTP method）统一返回
`application/json`：

```json
{
  "code": 40001,
  "message": "请求参数不合法",
  "data": null
}
```

管理端本地产生的 `message` 是可安全展示的中文文案，不包含内部异常或原始上游正文。稳定业务码如下：

| HTTP | `code` | 含义 |
| ---: | ---: | --- |
| 400 | `40000` | 请求体不是合法 JSON |
| 400 / 405 / 415 / 422 | `40001` | 通用请求、方法、Content-Type 或字段错误；HTTP 状态保留具体语义 |
| 400 | `40002` | 时间范围不合法 |
| 401 | `40101` / `40102` / `40103` | 会话缺失、过期或吊销 / 登录凭据错误 / 管理 API Key 错误 |
| 403 | `40301` | 有效会话的身份无权访问目标接口；不清除会话 |
| 404 | `40401` | 资源或管理接口不存在 |
| 409 | `40901` | 资源状态冲突 |
| 429 | `42901` | 登录尝试过多 |
| 429 | `42902` | 管理操作请求过于频繁；安全文案可说明具体受限操作 |
| 500 | `50001` | 服务内部错误 |
| 502 | `50201` | 上游服务请求失败 |
| 502 | `50202` | 不可逆上游操作的执行结果未知；刷新状态后再决定是否重试 |
| 503 | `50301` | 依赖服务暂不可用 |

未知 `/api/admin/*` 路径使用 `40401`，不会落入 SPA；已存在路径使用错误 method 时返回 `405`、
`40001`，并保留标准 `Allow` header。request ID 继续通过配置的响应 header 返回

`50201`、`50202` 和 `50301` 的 `message` 提供可安全展示的具体原因；缺少安全消息时使用通用提示。
认证错误和未知内部错误使用固定文案，不公开 Provider 内部 message、原始响应或凭据

手动刷新令牌时，按错误类型处理：

| `code` | 场景 | 调用方处理 |
| --- | --- | --- |
| `40901` | 刷新容量、账号租约占用或账号快照冲突 | 按提示等待，或重新查询账号后操作 |
| `40001` | 缺少或无效的凭据、已确认刷新令牌失效或账号停用 | 检查凭据或重新授权 |
| `50201` | 明确的上游失败，且未归类为凭据永久失效 | 根据安全消息处理上游拒绝、限流或服务异常 |
| `50202` | 无法确认令牌轮换结果，包括 xAI 返回无效的新凭据 | 先核对账号状态，不要自动重发可能已轮换的一次性令牌 |
| `50301` | 刷新服务或依赖暂不可用 | 检查出站连接与依赖服务后重试 |

手动刷新 OpenAI 凭据时，上游 `401` 明确指出[刷新令牌失效](#openai-身份额度与状态)会返回 `40001`，其余 `401` 返回 `50201`。两者都无需重新登录管理端。
Codex PAT 验证服务不可用和身份响应无效分别返回 `50301`、`50201` 及对应的安全提示

### 页面时间合同

管理端与 Key 用量接口保留原始 RFC3339 时间点，并提供 `createdAtDisplay`、`updatedAtDisplay`、
`expiresAtDisplay` 等展示字段。展示文本由后端按部署 `host.timezone` 生成，完整时间通常为
`YYYY-MM-DD HH:mm:ss`，短时间、相对时间和图表标签按对应视图返回；缺失时间的展示字段为 `null` 或占位文本。
调用者直接显示文本，使用原始时间点进行排序、比较和输入，不把展示文本转回请求时间

账号冷却返回 RFC3339 `rateLimitedUntil` 和 `rateLimitRecoveryDisplay`，后者包含剩余时长、
到期时间或等待恢复探测的提示，随账号数据刷新；前端不解析展示文本或自行计算恢复提示

`period=today|7d|30d` 表达自然日范围，`asOf` 是 Unix 毫秒查询锚点，省略时取服务端当前时刻。
近 7 天包含锚点所在日期及前 6 个自然日，近 30 天同理包含前 29 日；结束点为锚点。
同一组汇总、趋势与列表共享 `asOf`，分页保持锚点，刷新再更新。显式 `startTime` / `endTime`
使用带偏移的 RFC3339，不能与 `period` 或 `asOf` 混用；对应接口仍执行范围上限校验。
自然日刚开始时允许空的今日快照，显式起止范围仍要求开始早于结束

图表的 `label`、日期提示和空桶由后端提供；日粒度按本地日界，小时及 15 分钟桶以 UTC 时间点定位。
账号请求柱覆盖截至锚点的最近 24 个 UTC 小时桶，包含当前未完整小时，独立于今日汇总的自然日范围。
健康时间线覆盖锚点所在自然日，每 15 分钟一个桶，夏令时日期可以为 92 或 100 个桶。
图表时间标签不显示时区偏移，重复本地时刻可以使用相同展示文本；唯一键、排序和去重使用原始时间点。
只有日历日期的上游统计保留日期语义，不当作 UTC 午夜换算

### 管理写入一致性

会改变路由快照或安全配置的写入由后端在事务内推进 `config_revision`，用于快照发布与审计。
账号、分组等响应中的 `configRevision` 表示已提交事实，不是这些接口的写入前置条件。
[运行设置整体更新](#8-运行设置)必须提交读取时的 `configRevision`，过期返回 `409`；
代理的 `revision` 属于该资源，按对应接口提交，不与全局版本混用

## 2. 健康检查

| 方法 | 路由 | 鉴权 | 说明 |
| --- | --- | --- | --- |
| `GET` | `/healthz` | 无 | Core、Store 和关键后台任务健康时返回 `204`，否则返回 `503` |
| `GET` | `/readyz` | 无 | 接流所需 Core、PostgreSQL、Redis 和配置快照可用时返回 `204`，否则返回 `503`；不包含后台任务健康状态 |

## 3. 模型数据面与模型目录

除下述 Responses 入站解压保护外，Responses、Images 和 standalone Search HTTP body、
WebSocket message 和 frame 不设置网关私有长度上限；协议可接受性由上游决定

| 方法 | 路由 | 说明 |
| --- | --- | --- |
| `POST` | `/v1/responses` | OpenAI Responses JSON；`stream=true` 返回 SSE，否则返回完整 JSON |
| `POST` | `/v1/chat/completions` | Chat Completions 兼容接口；通过 Responses 执行，支持 JSON 与 SSE |
| `POST` | `/v1/messages` | Anthropic Messages；`stream=true` 返回 SSE，否则返回完整 JSON |
| `POST` | `/v1/messages/count_tokens` | 返回输入 Token 数，原生计数与本地估算的边界见下 |
| `POST` | `/v1beta/models/{model}:generateContent` | Google GenAI 原生 JSON，见 [Antigravity 原生生成](#antigravity-原生生成) |
| `POST` | `/v1beta/models/{model}:streamGenerateContent?alt=sse` | Google GenAI 原生 SSE，允许最后一个候选结束后继续接收用量帧 |
| `POST` | `/v1beta/models/{model}:countTokens` | 上游输入计数 JSON，返回 `totalTokens` |
| `GET` | `/v1beta/models`、`/v1beta/models/{model}` | Gemini 格式的模型列表与详情，仅包含当前 Key 可经原生 GenAI 入口路由的模型 |
| `POST` | `/v1beta:{method}` | 客户端后台指标；验证 Key 后返回 `{}`，不启动模型请求 |
| `GET` | `/v1/responses` | 通过 HTTP Upgrade 建立 Responses WebSocket |
| `POST` | `/v1/alpha/search` | Codex standalone web search；JSON 请求与响应正文原样转发 |
| `POST` | `/v1/audio/transcriptions` | ChatGPT OAuth 语音听写；按原始 `multipart/form-data` 表单流式转发并原样返回上游成功响应与 `Content-Type`，不计费 |
| `POST` | `/v1/images/generations` | 通过 OpenAI Provider 发起图像生成，支持 JSON 与 SSE 响应 |
| `POST` | `/v1/images/edits` | 通过 OpenAI Provider 发起图像编辑；JSON 原样转发，multipart 上传转为原生 Images JSON |
| `GET` | `/v1/models` | 返回当前 Client Key 账号范围内可用模型，支持 OpenAI、Codex 和 Messages 格式 |
| `GET` | `/v1/models/{model_id}` | 返回当前 Key 可见的模型详情，支持 OpenAI 和 Messages 格式 |
| `POST` | `/v1/providers/{provider}/models/{model}/count_tokens` | 调用指定 Provider/model 声明的 Token 计数；计数方式由 Provider 决定 |
| `GET` / `POST` | `/v1/providers/{provider}/http/{endpoint}` | 调用指定 Provider 预先声明的固定 HTTP 操作；不是任意 URL 代理 |
| `GET` | `/v1/usage` | 查询当前 Client Key 的日与周额度，仅使用网关已结算的 USD 账本 |
| `GET` | `/v1/cpr/link` | 返回当前 Key 获准公开的预算及直连账号池观测 |

### Antigravity 原生生成

GenAI 短路径使用 `Authorization: Bearer <Client Key>` 或 `x-goog-api-key: <Client Key>`。模型名取自 URL，入口只在当前 Key 的账号范围内选择声明 GenAI 协议的原生模型，目前由 Antigravity OAuth 账号承接；Responses、Chat Completions 与 Messages 也可转换到 Antigravity 目录中声明接受转换的模型

- 上游目录声明的模型分组可使用基础模型名，并通过 `generationConfig.thinkingConfig.thinkingLevel` 指定档位。普通生成与计数缺少或不支持的档位时返回 400，完整型号与指向完整型号的模型映射保持原目标
- 使用基础模型名调用 `generateContent` 时，唯一工具为 `googleSearch`（兼容 `google_search`）且未提供 `thinkingConfig` 的非流式请求可直接使用目录中的专用搜索型号，搜索选项随请求发送。同一个账号和授权该账号的同一个分组均须允许调用至少一个分组成员与专用搜索型号
- 客户端以 `gemini-3.1-flash-lite-preview` 发起相同的独立搜索时，优先采用显式映射或已有的 GenAI 原生型号；否则使用账号目录 `webSearchModelIds` 的首个型号，账号和授权分组均须允许实际搜索型号
- 常规生成与 Token 计数将 Antigravity 画像的系统提示放在客户端指令之前，保留客户端规则、工具说明和系统指令扩展字段。出站统一使用 `systemInstruction`，两种拼写同时出现时优先使用驼峰名称。独立联网搜索使用专用提示
- 原生生成会移除可识别的异家族思考历史，保留同家族或来源未知的签名。Claude 原生生成按相邻 `model`／`user` 轮次的工具名补齐缺失 ID。同名并行调用和结果数量一致且全部缺 ID 时，按各自出现顺序配对。混有现有 ID 的同名并行组、数量不匹配或有歧义的历史由上游校验
- GenAI 模型列表按当前 Key 可调用的上游目录顺序展示，目录项可包含可用的上游模型描述与限制。原生 SSE 在两帧之间保持静默，首帧前失败沿用 HTTP 错误状态
- Responses 显式选择联网搜索时，使用当前 Key 与账号均可调用的搜索模型。正文引用可随 JSON 或 SSE 返回，`include` 可请求完整来源列表
- Antigravity 的 Responses WebSocket 预热在网关内完成。生成成功后客户端重连，并在下一轮携带完整上下文
- 原生生成按 `X-Http-Session-Id`、`X-Session-Id`、正文 `sessionId` 或 `session_id` 识别会话；转换入口沿用 Codex 与 Claude Code 会话解析，绑定按 Client Key、模型和入站协议隔离，共用 `openaiAccountAffinity` 设置
- AGY 桌面端或 CLI 的原生生成带有有效的 `labels.trajectory_source`、`cascade_id`、`trajectory_id` 和 `last_step_index` 时，Cloud Code 外层 `requestId` 使用当前步骤号加一，保留 `labels.request_id`。仅在两种正文会话字段都缺失时从 `cascade_id` 派生出站 `sessionId`，不改变选号、独立搜索或计数
- 账号列表的本地用量按部署时区汇总今天及前 6 天，`usage.windowLabelDisplay` 为 `近一周`
- 价格档位支持 `standard`、`long_standard` 与 `image`；全局客户端画像保存在 `providerRequestProfiles.antigravity`，Key 可用 `providerRequestProfileOverrides.antigravity` 覆盖

### Chat Completions 请求

`POST /v1/chat/completions` 接受 Chat 消息历史，转换为 Responses 请求执行，再交付 Chat 格式结果。
每次请求须提供非空字符串 `model` 和非空数组 `messages`，多轮对话由客户端携带完整历史；
没有 Chat 查询、删除或服务端历史续接接口。`stream` 省略、`null` 或 `false` 时返回 JSON，`true` 时返回 SSE

同一调用方、逻辑会话和线程在同一账号的 Codex OAuth WebSocket 连接上连续请求时，网关可将已核对的历史前缀替换为 `previous_response_id`，只向上游发送新增输入。
Chat 仅复用能精确回填的单条助手文本或单次函数调用。会话身份缺失、连接重建、历史分支或工具配置变化时发送完整输入，计费以上游返回为准

官方 OpenAI SDK 可使用 Chat Completions 方法，将 `base_url` 指向网关的 `/v1`。
下面的 `CPR_CLIENT_KEY` 为管理端创建的 Client Key，`CPR_MODEL` 为当前 Key 可用的模型 ID，可通过 `/v1/models` 查询：

```python
import os
from openai import OpenAI

client = OpenAI(
    base_url="https://gateway.example.com/v1",
    api_key=os.environ["CPR_CLIENT_KEY"],
)
completion = client.chat.completions.create(
    model=os.environ["CPR_MODEL"],
    messages=[{"role": "user", "content": "你好"}],
)
print(completion.choices[0].message.content)
```

#### 请求字段

入口负责将 Chat 结构映射为 Responses；同语义字段的模型支持范围、取值范围与业务有效性由 Provider 和上游判断。
只有结构无法解码或不能正确表达的语义在本地返回 `400`，错误中的 `param` 指向字段，不回显字段值

| 字段 | 支持与映射 |
| --- | --- |
| `messages[].role` | `system`、`developer`、`user`、`assistant`、`tool`，保持顺序；assistant 文本历史转为 `output_text` |
| `messages[].content` | 字符串或内容块数组；user 和 tool 可包含图片、文件与音频，assistant 支持文本与拒绝内容。跳过 `content` 显式为 `null` 的 system 和 developer 占位，转换后至少保留一项输入 |
| `image_url` 内容块 | HTTP(S) URL 或非空 `data:image/...;base64,...`，保留 `detail`，网关不代取图片 |
| `file` 内容块 | `file.file_id`、`file.file_data`、`file.file_url` 至少提供一种，保留可选 `filename`；URL 和非 PDF 文件为网关的 Responses 扩展，实际支持由上游判断 |
| `input_audio` 内容块 | Chat 的 `data` 和 `format` 转为 Responses `audio_url` data URL；原生音频引用与 `input_text`、`input_image`、`input_file` 内容块也可携带 |
| `messages[].refusal`、assistant 的 `refusal` 内容块 | 保留拒绝历史；assistant 同时有工具调用或拒绝内容时，`content` 可省略或为 `null` |
| `messages[].tool_calls`、`messages[].tool_call_id` | function 和 custom 调用及结果映射为对应的 Responses 项，保留参数或输入字符串。无工具名且调用 ID 缺失或为 `null` 时，按顺序匹配紧邻 assistant 批次中尚未回复的调用。找不到匹配、显式空 ID 或 ID 类型无效时返回 `400`。带显式 ID 的结果继续按该 ID 映射，custom 结果须携带前序调用历史 |
| `messages[].name` | tool 消息的工具名随结果携带；其他角色的名称作为辅助信息忽略 |
| `tools` | 展开 function/custom 定义，保留 schema、format 及原生工具对象；function 的 `strict` 省略或 `null` 时使用 `false` |
| `tool_choice`、`parallel_tool_calls` | 展开指定 function/custom 和 `allowed_tools` 选择；原生选择与并行布尔值交给上游 |
| `web_search_options` | `{}` 即要求上游执行 `web_search`；支持 `search_context_size` 与 `user_location.approximate` |
| `response_format` | 映射到 `text.format`，保留 JSON Schema；未知格式交给上游 |
| `reasoning_effort`、`verbosity` | 覆盖 `reasoning.effort`、`text.verbosity`，不固定枚举档位 |
| `max_completion_tokens`、`max_tokens`、`max_output_tokens` | 映射到 `max_output_tokens`，按本行从左到右的顺序优先 |
| `temperature`、`top_p` | 原值进入 Provider；是否生效见下文正文兼容规则 |
| `user`、`safety_identifier`、`service_tier`、`prompt_cache_key`、`prompt_cache_retention` | 同语义字段保留原值 |
| `metadata`、`prompt_cache_options`、`moderation` | 同结构对象原样携带，不递归清理业务字段 |
| `instructions`、`reasoning`、`text`、`include`、`max_tool_calls`、`truncation`、`context_management` | Responses 原生扩展，保留原值；`reasoning`、`text` 须为对象 |
| `logprobs`、`top_logprobs` | `logprobs: true` 请求输出文本 logprobs，并携带 `top_logprobs`；返回值位于 Chat 的 `choices[].logprobs` |
| 内容块的 `prompt_cache_breakpoint` | 接受对象，assistant 输出消息不支持。Codex OAuth 在[出站时省略断点](#正文兼容)，Responses API Key 保留原值 |

可选映射参数为 `null` 时按未提供处理。`stop`、`seed`、`frequency_penalty`、`presence_penalty`、
`logit_bias` 和 `prediction` 没有对应的 Responses 控制语义，接受后忽略，不保证生效。
消息的 `reasoning_content` 和 `reasoning` 作为辅助历史忽略，不转为用户正文

本地保留以下限制：`n` 只能为 `1`，`store` 和 `background` 只能为 `false`，
`modalities` 只能为 `["text"]`，旧式 `functions` 只能为空数组；这些字段也可省略或为 `null`。
非空旧式函数定义、`function_call`、旧式 `function` 角色、音频输出以及无法映射的内容类型会被拒绝。
入口不接收 `input`、`previous_response_id` 或 `conversation`；需要服务端续接时使用 `/v1/responses`

未知客户端附加字段在协议包装对象中忽略，不据名称自动转交 Responses；schema、metadata、工具参数和
已识别的原生对象内部不做递归过滤。新工具声明可交给上游，但返回的业务输出仍须具有明确的 Chat 映射

#### 响应与共用规则

非流式响应包含一个 `choices` 项，支持文本、拒绝及 function/custom 工具调用；流式响应交付对应的 Chat delta。
两种响应的 `id` 均由网关生成，`model` 保留客户端请求的模型 ID；流内各块使用同一身份。
正常完成的 `finish_reason` 为 `stop`，包含工具调用时为 `tool_calls`；上游明确因输出长度或内容过滤而未完成时，
分别为 `length` 或 `content_filter`

联网搜索使用请求指定的模型，能否搜索取决于上游。搜索请求不接受非空 `tools`，`tool_choice` 可省略或使用 `auto`。
需要由模型在搜索和其他工具之间选择时使用 `/v1/responses`。非流式结果的 URL 引用位于 `choices[0].message.annotations`，
索引对应合并后的消息正文。流式结果保留正文中的行内链接，并在结束前通过 `delta.annotations` 交付结构化引用，
索引对应实际交付的合并正文

`stream_options` 仅在 `stream: true` 时可提供，
`include_usage: true` 在完整上游用量可用时于结束前追加 `choices: []` 的用量块，其余块的 `usage` 为 `null`。
未提供完整用量时不补造 Token 数；缺省不启用流长度混淆，`include_obfuscation: true` 不受支持，`false` 可接受

响应对象的额外普通属性、非必要事件不影响已有内容映射；无法表达的业务输出、缺少必要终态或终态冲突会失败，
不补造成功终态。SSE 已开始后通过 `data: {"error": ...}` 交付错误，再以 `[DONE]` 结束，
因此 `[DONE]` 仅表示流结束，不能单独作为成功依据。
OpenAI 是此入口的兼容目标，混合分组沿用账号范围内的选路与 fallback 规则，
不能据此推导所有 Provider 都具备相同的 Chat 能力

公开的推理摘要和推理文本投影到 `message.reasoning_content` / `delta.reasoning_content`；
推理和上下文压缩的 `encrypted_content` 不作为可读内容返回，密文回放应使用原生 Responses。实际推理用量与上游 Token 明细保留

原生 `image_generation` 工具的图片结果通过网关扩展 `message.images` / `delta.images` 返回，
每项为 `type: "image_url"` 和包含 data URL 的 `image_url` 对象；流中带图片 `index`，预览与最终结果可能更新同一项。
这是 Chat 扩展，需要客户端支持；音频输出和需要客户端执行的其他未映射动作不受支持

Chat 沿用 [Client Key 鉴权](#openai-数据面客户端接口)、[请求期限](#请求期限)、[请求解压](#请求解压)、
[请求头与身份](#请求头与身份)及[隐私策略](#隐私策略)。隐私策略的 `request_body` 面向目标上游实际发送的协议结构，
例如 Responses 的 `$.input` 或 Messages 的 `$.messages`

转换后的请求按选中的 Provider 执行。OpenAI 的字段处理见[正文兼容](#正文兼容)；
输出上限原值交给上游校验，低于模型下限时会收到上游错误

### Messages 请求

`POST /v1/messages` 接受非空 `model`、非空 `messages` 数组和非负整数 `max_tokens`。
`content` 可以是字符串或内容块数组，支持顶层 `system`；模型支持的消息角色与参数范围由上游校验。
`stream` 缺省或 `false` 返回 JSON，`true` 返回 SSE。客户端每轮发送完整上下文，不提供 Messages WebSocket 或服务端历史续接

明确的 `x-claude-code-session-id` 或 `metadata.user_id` 中的会话标识参与账号亲和；普通用户标识与消息内容不用于推断会话。亲和仍受当前调用方范围、账号策略及恢复规则约束

```bash
curl https://gateway.example.com/v1/messages \
  -H "x-api-key: ${CPR_CLIENT_KEY}" \
  -H 'anthropic-version: 2023-06-01' \
  -H 'Content-Type: application/json' \
  -d '{"model":"<model-id>","max_tokens":128,"messages":[{"role":"user","content":"你好"}]}'
```

在「账号」中添加 OpenAI API Key 账号，选择 Messages 上游协议即可连接 Anthropic 或兼容服务，
也可以使用既有 Responses 上游。入口与上游协议分别选择，共用 Client Key、模型映射、账号范围、亲和、并发、额度和请求恢复预算

同协议请求保留工具、thinking、缓存控制和未知扩展，由上游校验。
SSE 使用 `message_start`、`content_block_start/delta/stop`、`message_delta` 和 `message_stop`，不附加 OpenAI 的 `[DONE]`。
JSON 顶层及 `message_start.message.model` 使用客户端入口模型名，上游真实模型仍用于观测和价格。
流式交付不能仅凭 HTTP 200 或连接结束推断成功，缺少必要终态或工具输入不能正确聚合时返回错误。
Messages 上游的单个非流式 JSON 响应最多 16 MiB，该限制不针对 SSE 全流

跨协议转换支持文本、图片、文档、工具定义、调用与结果、公开推理及用量。
推理签名和加密内容按来源处理，不能作为另一协议的原生签名；可选扩展可能忽略或降级，要求完整保留时使用同协议上游。
无法执行的工具约束在发送前拒绝，明确因输出长度中断的结果保持未完成状态，不补造成功终态。
推理模式与预算读取所选账号已发现的模型能力，不根据客户端别名猜测；不为每次生成额外查询目录。
服务档位按目标协议转换，`priority` 与 `speed: fast` 的映射不代表相同服务承诺，目标支持情况由上游校验。
Messages 转向 Codex OAuth 时省略转换生成的 `auto/default`，转向 Responses API Key 时保留。
Messages 推理强度只观测顶层 `output_config.effort` 的非空字符串，不根据 `thinking.budget_tokens`
或模型默认值推断；该记录不代表上游最终执行的档位

错误使用 `{"type":"error","error":{"type":"...","message":"..."}}`，SSE 开始后使用 `event: error`。
请求中间件读取原生 Messages 正文，隐私策略读取实际发送的目标协议结构。
观测与结算中的输入、输出和缓存用量缺失时保持未知，不补 0；费用按管理员显式配置的模型价格计算。
未配置价格，或 fast、1 小时缓存写入、服务端工具费用超出现有价格合同时，保留用量并将费用标为未知

#### Messages 输入计数

`POST /v1/messages/count_tokens` 接受 `model`、`messages`、可选 `system`、`tools` 等输入，不要求 `max_tokens`，
返回 `{"input_tokens":123}`。它只计算输入，不生成助手输出，仍受模型映射、账号范围和准入规则约束

计数使用请求中间件改写后的输入，不继承仅适用于生成的能力声明

| 选中的上游 | 计数方式 |
| --- | --- |
| Messages，地址为官方 `https://api.anthropic.com` 且 HTTPS 端口为 443 | 请求 API 前缀下的 `messages/count_tokens`，返回原生结果 |
| 自定义 Messages 上游 | 本地 BPE tokenizer 估算 |
| Responses 上游，包括 OAuth | 先投影为 Responses 内容，再本地估算 |

本地估算只覆盖可提取的文本、工具定义和工具内容，不包含多模态或隐藏推理的模型专用成本，不保证与上游账单一致。
估算不发送上游生成请求；官方原生计数失败时保留失败，不静默切换为估算

### Images 请求

图像生成默认返回 JSON，指定 `stream: true` 时可接收 SSE，`partial_images` 可请求 0 到 3 张预览图。
上游决定实际预览数量，也可能直接返回完整 JSON。预览事件为 `image_generation.partial_image`，完成事件为 `image_generation.completed`。
`/v1/images/edits` 还接受 `multipart/form-data`，将上传转换为原生 Images JSON 请求

严格亲和下，会话主账号在授权范围内但其模型权限、套餐或上游协议不支持本次生图时，主会话或后代线程可临时使用有资格的账号。
借号不改变聊天会话绑定或 Token 指定账号，仍受 Client Key 的账号范围、模型权限和调度约束

multipart 的 `image` 和 `image[]` 上传按出现顺序组成 `images` 数组，每项为
`{"image_url":"data:image/...;base64,..."}`；`mask` 上传转换为同结构的单个对象。
图片支持 PNG、JPEG、WebP，根据内容识别格式，原始文件字节直接编码，不缩放或重新编码

| 表单字段 | JSON 类型 |
| --- | --- |
| `n`、`output_compression`、`partial_images`、`frame_count`、`frame_duration_ms` | JSON 数字，不经浮点数中转 |
| `stream` | JSON 布尔值 `true` 或 `false`；转换不增加流式响应支持 |
| 其余文本字段，包括未知字段 | 字符串，保留字段名、空白与原值 |

未提供的参数保持缺省；除 `image` / `image[]` 聚合外，其余同名字段按出现顺序保留为重复 JSON 键，
解释与校验交给上游。
缺少图片、损坏的 multipart、无效的 UTF-8 或字段类型返回 `400`。
需要为扩展字段指定其他 JSON 类型，或传入 `file_id` 等图片引用时，使用 JSON 请求

### Provider 自有操作

这两类 `/v1/providers/*` 路由使用同一 Client Key 鉴权、账号组范围、Provider 账号资格、租约、
并发/频率准入、请求记录和发送事实。`provider`、`model` 与 `endpoint` 都是已发布目录中的稳定 ID；
宿主不会接受客户端提供的上游 URL，也不会把下游 Authorization、Cookie、API Key、Host、转发头或
`Connection` 声明的逐跳头交给目标 Provider。原生执行的上游账号认证来自宿主选中的账号

`POST /v1/providers/{provider}/models/{model}/count_tokens` 接受最多 8 MiB 的合法 JSON，且只路由到
为该模型明确声明 `count_tokens` 的 Provider。Core 不解释或重写请求/响应 JSON，响应必须符合目标 Provider 的计数合同。
OpenAI Provider 接受 Messages 计数正文，路径确定模型；官方 Messages 使用原生计数，其他账号使用与
`/v1/messages/count_tokens` 相同的本地 BPE 估算。响应固定使用 `application/json` 并重算 `Content-Length`

`GET|POST /v1/providers/{provider}/http/{endpoint}` 只允许 Provider descriptor 中该 endpoint 声明的
方法；`HEAD`、其他方法、未声明 endpoint 和未声明的方法在出站前拒绝。GET 不能携带正文，POST 正文
最多 8 MiB；query 作为不透明值交给目标 Provider 再按其固定合同校验，不能改变上游 origin 或路径。
成功响应由最多 64 KiB 的有序原始片段组成，聚合后最多 8 MiB，字节不经 JSON 转码。宿主保留允许的
`Content-Type` 和安全业务响应头，移除认证、`Set-Cookie`、`Location`、逐跳、压缩及 framing 头，
并按最终正文重算 `Content-Length`；缺少媒体类型时使用 `application/octet-stream`。Provider 的结构化
失败仍沿用数据面错误映射和已确认的上游状态/可见正文边界，不把非 2xx 成功封套当作成功

Codex 的 review 等子代理请求仍使用 `/v1/responses`，并通过 `x-openai-subagent` 请求头携带子代理类型；
网关不提供独立的子代理请求路径

### Chat Completions

`POST /v1/chat/completions` 使用同一 Client Key、模型映射、账号范围、并发和额度策略。
必填 `model` 与非空 `messages`；省略 `stream` 或设为 `false` 返回 `chat.completion`，
`stream=true` 返回 `chat.completion.chunk` SSE，最后以 `data: [DONE]` 结束。
请求记录保留 `/v1/chat/completions` 入口，Token 和费用由同一上游执行结算

| 字段或能力 | 合同 |
| --- | --- |
| 消息 | 支持 `system`、`developer`、`user`、`assistant`、`tool`，保留历史顺序；多轮请求提交完整 `messages` |
| 内容 | 支持文本、拒答、用户图片、`file` 文件与 `input_audio` 音频输入；文件与音频转换为 Responses 对应内容，实际能力由上游模型决定 |
| 工具 | 支持 `function` 和 `custom` 工具调用及结果、`tool_choice`、`parallel_tool_calls`；函数未声明 `strict` 时保持非严格模式；`web_search_options` 映射为强制搜索，不能与非空工具列表或其他显式工具选择混用 |
| 工具历史 | `assistant.tool_calls[].id` 与 `tool.tool_call_id` 成对回填；流式工具使用稳定的 `index` 和客户端 `call_id` |
| 输出格式 | 支持 `response_format.type=text/json_object/json_schema`，转换为 Responses `text.format` |
| 推理与扩展输出 | `reasoning_effort` 覆盖 `reasoning.effort`；公开推理输出为 `reasoning_content`，图片输出为 `images`，引用输出为 `annotations`，加密推理与压缩项不作为正文 |
| 输出预算 | 正整数参数按 `max_completion_tokens`、`max_tokens`、`max_output_tokens` 的优先级映射为 Responses `max_output_tokens`；`null` 不覆盖其他值，是否执行上限取决于 Provider，不能依赖它限制费用 |
| 用量与概率 | JSON 返回实际 Token 明细；`stream_options.include_usage=true` 在结束标记前返回 `choices: []` 的用量块，其他块 `usage=null`；`logprobs=true` 请求并投影 Responses 文本概率，支持 `top_logprobs` |
| 其他参数 | 支持 `metadata`、`service_tier`、`temperature`、`top_p`、`verbosity`、`prompt_cache_key`、`prompt_cache_retention`、`prompt_cache_options`、`moderation`、`user`、`safety_identifier`；`n` 仅支持 `1`，`store` 仅支持 `false` |

支持 Responses 的 `instructions`、`text`、`reasoning`、`include`、`max_tool_calls`、`truncation` 与 `context_management`。
`stop`、`seed`、`presence_penalty`、`frequency_penalty`、`logit_bias` 及未知扩展被接受但不转为 Responses 控制，不能保证生效。
`n>1`、非空旧版 `functions/function_call`、音频输出、服务端历史续接及后台执行返回 `400`，错误的 `param` 指明字段。
不提供 Chat 对象存储与查询，也不把 Chat 响应 ID 用作 Responses 原生续接状态

如果上游只返回了不含输出的 `response.created` 或 `response.in_progress`，网关发出 `assistant` 角色帧后仍可按原有安全条件重试。
重试时不重复发送角色帧，后续块沿用首帧的 `id` 和 `created`。实际正文或工具输出交付后不再透明重试

鉴权与准入失败保留 HTTP 错误状态；SSE 已开始后失败使用 `data: {"error": ...}` 与结束标记，
不补造成功的 `finish_reason`。等待首帧和流式交付期间每 15 秒发送注释心跳；首个心跳提交 HTTP `200` 后，
后续错误通过上述流内错误表达。拒答投影为 `message.refusal` 或 `delta.refusal`，
正常、长度与工具终态分别投影为 `stop`、`length`、`tool_calls`

请求压缩沿用 [Responses 请求解压](#请求解压) 的编码与解压上限。
原始 Chat 请求与最终 Chat 响应经过请求中间件，Provider 执行和 attempt 中间件使用所选上游协议合同

### Responses 请求与传输

#### 请求期限

模型请求默认不限制总执行时长。排队受[并发等待设置](#8-运行设置)约束，上游传输仍有独立的连接、空闲与心跳超时；
持续有输出的请求不会仅因总时长达到固定值而结束

OpenAI Responses 走上游 HTTP/SSE 时，每次尝试从发送请求开始计时。连接、上传、等待响应头和读取非成功响应的正文共用 300 秒，连接另有 15 秒上限。错误正文超时时，网关保留已收到的状态码和请求 ID，不透传残缺正文，也不据此重放请求。收到成功响应头后，网关等待首个正文数据块最多 300 秒，此后每收到一个数据块重新计时

`api.request_timeout_seconds` 控制 HTTP 路由处理到返回响应的等待，默认 `null`；不限制已返回响应的流式正文寿命，
也不是 WebSocket 每轮模型执行的总时限。客户端断开或取消仍会结束所属执行，反向代理和客户端可另设超时

#### 请求解压

`POST /v1/responses` 在鉴权后按 `Content-Encoding` 解压，再解析 JSON；支持单一 `gzip`、
`deflate`（zlib 封装）和 `zstd`，缺省、空值或 `identity` 直接使用原始正文。gzip 多成员与 zstd
多帧连续解码，整体展开结果受运行设置 `responsesMaxDecompressedBodyBytes` 约束（默认 64 MiB），
超限在继续展开前返回 `400 request_too_large`，错误信息包含当前请求的上限字节数。zstd
回溯窗口独立固定为最多 64 MiB，不能满足该限制的帧按解码失败处理。这个限制保护入站解压资源，不是
模型上下文或 Token 上限；未压缩正文不经过此解压检查
不支持的编码、逗号分隔的叠加编码和重复 `Content-Encoding` 头返回
`400 unsupported_content_encoding`；压缩正文损坏、截断或解压后不是合法 JSON 返回
`400 invalid_json`。本地错误不包含原始正文或解压库细节。WebSocket 文本帧不经过这条解压路径

#### 请求头与身份

Responses 不透传下游的逐跳头、反代元数据（如 `cf-*`、`x-forwarded-*`、`forwarded`、`via`、
`cdn-loop`）以及 `Accept-Encoding` / `Content-Encoding`。链路元数据和编解码能力
由各段传输层独立管理；其余业务扩展头继续透传，不使用固定业务头白名单。
此规则同时适用于上游 HTTP 和 WebSocket，不影响上游响应的 `cf-ray` 等诊断信息。
API Key 与 OAuth 默认共用模拟客户端画像（`User-Agent`、`originator`、`version`）和业务头透传规则，
包括会话、线程、Lite 和其他业务扩展头。
上游认证只来自选中的账号；API Key 不携带 OAuth Cookie、ChatGPT 账号身份或下游的
`X-OpenAI-Actor-Authorization` 托管认证声明。
`x-codex-installation-id` 默认使用选中账号已持久化的安装身份，Key 可显式固定安装 ID；请求头与正文 `client_metadata` 中的值一致。
`x-openai-internal-codex-residency` 和 `x-openai-account-routing-override` 使用冻结的运行覆盖值，未覆盖时沿用对应 YAML 配置。
显式关闭或没有配置值时省略出站头。客户端提供的同名头由网关处理，配置说明见 [部署与运维](../deploy/README.md#启动后的运行设置)。
`x-openai-fedramp` 按业务头透传，保留原始多值

`x-codex-exclude` 与 `x-codex-exclude-stream-fields` 分别决定上游省略的响应字段和流事件字段。
上游 WebSocket 在握手时读取这两组头，复用连接要求各组的全部头值分别匹配。任一组值改变时，依赖旧连接的精确续接需要客户端重放完整历史

Responses 也不透传 `x-stainless-*`、`Origin`、`Referer`、`sec-ch-ua*` 和 `sec-fetch-*`
携带的下游 SDK/浏览器环境或页面来源。过滤规则适用于所有下游客户端，与 User-Agent 无关；
原始入站头仍供 CORS、鉴权和本地观测使用。
`session_id` 请求头仅作为入站会话别名，上游通过 `session-id` 表达；
两者同时存在时仍优先使用 `session-id`。正文中的 `client_metadata.session_id`、
`prompt_cache_key` 不受这条请求头规则影响。
`thread-id`、turn metadata 等 Codex 协议字段及未知业务扩展不受下游环境头过滤规则影响；
`traceparent`、`tracestate`、`sentry-trace`、`baggage` 及 WS metadata 中对应的
`ws_request_header_*` 副本在未确认换号时保持原值；明确换号时清除这些追踪字段与 `x-openai-fedramp` 的各 wire 副本

Responses 的会话、线程、窗口、父子线程及预测来源线程 `prediction_source_thread_id` 按客户端 Key、账号记录和生效安装身份稳定映射，重置会话后使用新代次。HTTP 请求头、正文 metadata、WS 副本及
已识别的 Desktop 自动 Git 上下文使用一致映射。
UUIDv7 保留原始创建时间，复合窗口标识保留窗口序号；这些信息对上游可见。
轮次及父子轮次引用保留客户端原值，包括输入项的 `internal_chat_message_metadata_passthrough.turn_id`、
请求 metadata 中的 `turn_id`、`parent_turn_id`、`root_turn_id`、`prediction_source_turn_id`，以及 `x-client-turn-id`、
Images 的 `x-codex-image-turn-id` 和 Desktop 自动 Git 上下文的 `clientUserMessageId`。
输入项元数据保持不变。Search 的会话 `id` 按安装身份映射，只替换该值的原始字节，其余正文保持不变。
Responses 的 `prompt_cache_key` 与会话使用相同映射范围，保留同一身份内的缓存共享关系；未提供时不补造。
续接 response ID、历史 item/call ID、业务正文和未知扩展不参与映射，
该处理减少显式追踪标识的跨账号复用，不保证会话内容或业务 metadata 无法关联

`x-codex-turn-state` 是上游返回的轮次路由 token，同一轮内应原样回传，开始新轮次时清除。
全量请求缺少本地续接记录时仍保留客户端回传值，不要求进程内 token 证明；明确换号或已确认开始新轮次时清除。
下游 WS 握手中的轮次状态和元数据仅供首次请求使用。当前帧的轮次状态优先，帧中的元数据用于解释该帧的正文。
该 token 只用于上游轮次路由，不作为 response ID、其他账号状态或原生续接的授权依据

#### 正文兼容

Responses 上游编码会移除 Codex 不接受的顶层 `temperature`、`max_output_tokens` 和
`prompt_cache_retention`。缺少顶层 `store` 时补齐 `false`，与官方 Codex 客户端一致；
显式提供的值保持原样。顶层 `input` 为字符串时按公开 Responses API 的语义展开为一条
`user` 文本消息条目（`{"type": "message", "role": "user", "content": [{"type": "input_text", ...}]}`），
因为 Codex 后端只接受条目数组；数组及其他类型原样透传。`input` 数组中显式指定 `type: "message"`
且 `role: "system"` 的消息，其角色转换为 Codex 接受的 `developer`；消息内容、顺序、其他字段和顶层
`instructions` 保持不变。HTTP/SSE 与 WebSocket 共用这条正文兼容规则。
`prompt_cache_key`、`reasoning`、`include` 等 Codex 参数继续保留。上述参数过滤只作用于顶层，
不删除工具参数 schema、输入内容或 `client_metadata` 内的同名业务字段；其他未知字段继续透传。
`prompt_cache_key` 不用于补造会话或线程请求头；客户端未提供缓存键、会话或线程身份时保持缺省。确认换号的当次请求省略旧会话、线程和窗口标识，显式缓存键仍按当前 Key、新账号、安装身份和会话代次映射，本地亲和与历史匹配继续使用原始标识

Grok 客户端经 Codex/OAuth 上游执行时，仅在带有 `x-grok-model-override`、`x-grok-turn-idx` 或
`x-grok-session-id` 标记的请求中，移除 `developer` 消息首个文本块开头的
`You are Grok released by xAI.`。其余内容、用户消息和顶层 `instructions` 保留；
普通 Codex 请求与 API Key 上游不应用这条兼容规则
发往 Codex/OAuth 的 Responses 请求另按下表处理；API Key 上游保留这些字段。规则只匹配表中列出的位置

| 请求字段 | Codex/OAuth 出站行为 |
| --- | --- |
| `top_p`、`frequency_penalty`、`presence_penalty`、`chat_template_kwargs`、`user`、`metadata`、`safety_identifier` | 省略；采样参数取默认值时也省略 |
| `stream_options.include_usage` | 省略该成员，保留其他流式选项 |
| `truncation`、`stop_sequences`、`prompt_cache_options` | 分别仅在值为 `"disabled"`、`[]`、`{}` 时省略；显式策略交给上游校验 |
| `input[].prompt_cache_breakpoint`、`input[].content[].prompt_cache_breakpoint`、`input[].output[].prompt_cache_breakpoint` | HTTP 和 WebSocket 均省略这些缓存断点。工具参数、工具定义和更深层业务数据中的同名字段保持原样 |
| `max_completion_tokens`、`max_tokens` | 转为 `max_output_tokens`。原生字段优先，其次按左列顺序取首个非 `null` 值 |

Codex/OAuth 上游的历史回填按字段形状兼容，不以 User-Agent 品牌区分：显式 `type: "reasoning"`
的 `input` 项移除顶层 `status`；该项具有非空字符串 `encrypted_content` 时，还会移除非空数组
`content`。其他字段及顺序保持不变，缺少非空加密载荷的明文历史由上游判定。
普通消息、工具项及未知类型不受此规则影响，API Key 上游不应用此规则
Key 开启 `portableHistory` 时另按[跨渠道历史合同](#7-client-key)处理，不能据此假定加密推理始终透传

请求头过滤不提供客户端匿名化；系统提示词、工具定义、工具结果、工作目录及其他业务 metadata
保持原有语义，可能包含客户端环境信息。
环境正文中的工作区路径、shell 和文件权限信息不会因位置覆盖而隐藏。
turn metadata 的 `workspaces` 也会保留仓库绝对路径、Git 远端地址、提交及工作区变更状态；
安装身份和账号绑定字段的处理不提供这些信息的脱敏

`client_metadata.parent_response_id` 是 Guardian 的账号内响应引用，只有归属可信且仍为同一账号时保留；
切号或归属未知时移除。`x-codex-guardian`、`guardian_credits_requested` 和序列化
`x-codex-turn-metadata` 内普通扩展的同名 `parent_response_id` 保持原样

同一 Client Key、同一 OAuth 账号的 Guardian 请求可利用网关记录的父响应 WS 握手信息，
尽力复用父请求的上游路由。路由 Cookie 仅在网关与上游之间使用，不传给客户端；
网关重启、记录淘汰或 Cookie 到期后仍可按普通路由请求，不保证上游路由亲和

#### WebSocket 与上游传输

Responses WebSocket 接受文本消息，`response.create` 在同一连接串行执行。当前响应期间收到的后续创建请求
留在有界接收队列中，待当前响应完成终结和写出后再逐条校验、准入与执行，不因请求提前到达而断开。
接收队列容量为 32 个事件，超载仍关闭连接；Ping/Pong、客户端关闭和服务关闭不等待队列中的请求执行

下游探活包含消息接收中的字节进度，完整消息收齐后才进入中间件与请求处理。
持续上传可刷新链路活动，停传且不响应心跳的连接仍会超时回收；心跳参数见[部署说明](../deploy/README.md#公网访问)

Codex OAuth 上游 WS 首包未声明搜索时，后续首次启用搜索需要新连接，非生成预热也属于首包。
HTTP/SSE 与 WS 入站共用此判断；新链在发送前重新建连，依赖原连接的增量请求返回
`400 previous_response_not_found`，由客户端携带完整历史重试。网关保留搜索配置与完整输入，
已初始化搜索的连接可继续复用；API Key Responses API 不应用此限制

上游 Close、EOF 或传输失败使绑定连接失效时，网关先完成终态后的结算并处理已接收消息，
在下游空闲时以关闭码 1000 提示客户端重连并发送完整输入
续接请求与失效通知同时到达时，仍按 `previous_response_not_found` 合同处理，不通过控制帧重建上游连接

其余文本消息默认发送到当前执行绑定的上游 WebSocket，未知类型、模式和扩展字段由上游校验。
控制帧不重新选号、不创建推理 attempt；响应结束后原连接仍可接收控制帧并返回上游事件，下一轮执行使用新绑定的控制入口

生成期间，`response.interrupt` 的 `discard_partial_items` 模式若指向当前逻辑请求已交付的响应 ID，网关根据本轮上游策略处理；
重试交付新的 `response.created` 后，尚未明确拒绝的中断按新连接的策略处理，转发时使用新 ID

- OpenAI API Key 连接官方 `api.openai.com/v1/responses` 时，网关在发送前本地拒绝该中断（适用所有模型），避免上游因 `unsupported_native_inflight_message` 关闭连接；Codex OAuth 与第三方地址仍转发中断
- 没有绑定上游控制通道时（包括实际走 HTTP），网关同样本地拒绝有效的中断请求；未知控制消息、未知模式或无效响应 ID 字段在无控制通道时仍返回 `400`

网关拒绝中断时返回带原 `response_id` 的 `response.interrupt.failed`，当前模型响应继续交付真实事件与终态，客户端可收完后再续接。
该事件只表示网关无法转发中断，不表示上游已停止生成或丢弃部分输出。
除上述重试期间保留中断的情况外，已绑定的原连接失效或发送失败仍返回 `400`，不能通过控制帧新建上游连接；
跨账号缺少原连接上下文时，仍通过恢复错误要求客户端完整重放

中断后继续转发上游事件与终态；只有 `response.incomplete` 的 `incomplete_details.reason` 为
`interrupted` 时，才按官方中断语义保留原连接续接能力。部分输出是否被丢弃以上游终态为准。
控制帧发送成功不等于上游已确认中断；若上游仍返回 `response.completed`，按正常完成处理

OAuth 账号默认 `prefer_websocket`，客户端使用 HTTP/SSE 时仍可能选择上游 WebSocket；
可将账号上游传输方式设为 `http`，固定使用 HTTP/SSE。API Key 账号默认使用 HTTP/SSE，
也可配置 `prefer_websocket`。必须依赖 WS 的协议预热、非持久化新链和连接内续接不使用 HTTP-only 账号。
客户端配置的 `supports_websockets` 只控制第一段连接，不是服务端传输策略开关。
上游在响应终态前发送 Close 1000 仍属于失败，不能按“正常关闭”计为成功

同一账号和逻辑会话的 WS 传输失败耗尽重试预算后，允许回退的请求暂用 HTTP/SSE。
冷却从降级时开始，默认持续 5 分钟，若上游给出的 `Retry-After` 更长则按该值等待。
到期后，下一个允许选择 WS 的新请求会重新尝试 WS；期间的 HTTP 流量不延长冷却，同一次请求的重试或回退不触发恢复。
握手返回 `426` 时保持会话级 HTTP/SSE，空闲 8 小时后释放状态。
协议预热和连接内续接仍要求 WS，消息超限只影响当前请求

内建 xAI 适配器不支持 `generate=false` 的非生成预热请求，在发送推理请求前返回
`400 unsupported_prewarm`，不会将其当作普通生成调用。`generate=true` 或省略该字段正常执行；
客户端可跳过预热继续正式请求

上游 WS 握手声明 `x-codex-websocket-max-message-bytes` 时，按当前连接的上限检查最终
`response.create` 的 UTF-8 字节数，包含 JSON 转义；等于上限仍可发送。未声明或值无效时不做大小预判。
OAuth 与配置 `prefer_websocket` 的 API Key 账号均适用，HTTP 和 WS 入站的下游交付协议不变。
超过上限的新链、持久化续接及未知外部 previous ID 在发送前选择 HTTP/SSE，下一请求重新按连接判断；
显式 `generate=false` 预热返回 `websocket_message_too_large`，不转为 HTTP 或自动重试。
允许发送的文本超过 1 MiB 时按 1 MiB 分帧，接收方仍收到一条完整消息

上传准入最多等待 300 秒；接单后每个正文分片写入并刷新后重新计时，连续 300 秒未完成一个分片会触发
`send_timeout`。上传期间持续读取上游帧并回复 Ping，心跳不会重置上传计时

上传开始后，若首条上游响应文本前收到 `1009`，或分片上传（大于 1 MiB）中途收到上游无状态码 `Close` 帧，可回退的请求使用同一账号直接改走 HTTP/SSE，不重复尝试 WebSocket 或触发账号降级，后续请求重新按连接判断。
小包请求、上传完成后关闭、显式预热、收到响应文本（包括元数据）后关闭或单独的断管、TCP 重置仍保留 WebSocket 错误或传输失败语义

对 `/v1/responses` 的 HTTP 流式请求，若上游 WS 以 400 `unsupported_persisted_item_context`（`error.param = "previous_response_id"`）拒绝网关自动补入的续接参数，网关在允许重试时使用原账号重发一次本轮完整输入；重发优先使用新 WS，发送前仍可按原规则回退 HTTP。客户端显式传入的 `previous_response_id` 不触发该恢复

握手预判超限或上传时收到 `1009` 的 connection-local 精确续接返回 `400 previous_response_not_found`，由客户端完整重放。
上游 HTTP/SSE 在 `store=false` 下成功后，若网关已记录该响应需要完整重放，HTTP 和 WS 客户端携带其
`previous_response_id` 继续生成时也会收到同一错误。客户端应清除旧 ID，
携带完整历史及工具调用／输出重试。官方 Codex 支持重连 WS 后完整重发，也可能按自身重试预算
切到 HTTP；其他客户端需要自行实现此合同。代理不缓存 transcript，不把增量输入当作独立新链，
连接内续接失去原连接时仍需客户端恢复；HTTP 链后续步骤可能增加一次恢复信号、重连及全量上传

已建立模型执行的 Responses、Images 和 Search HTTP 响应按以下规则返回关联 ID：
`x-gateway-request-id` 为模型执行 ID；`x-request-id` 保留有效上游值，只有上游
`x-oai-request-id` 时复用其值，没有上游 ID 时使用模型执行 ID。`x-oai-request-id` 不是必需字段，
也不要求客户端识别它；OpenAI 与 xAI 路由使用相同规则。失败响应的关联 ID 不采用会话 opening ID，
错误正文读取失败时仍返回已知上游 ID；已采集的 turn state 等允许的会话头继续按原合同交付。
尚未建立执行的入口拒绝继续使用 middleware 的入口关联

WebSocket 在尚未交付上游业务事件时合成的错误，除下述容量恢复合同外，保留已确认的失败状态，
以及 Provider 提取的结构化 message/type/code；没有结构化错误时使用稳定安全文案，不把原始
HTML 或截断正文当作 message。
合成错误自身的 `headers` 携带允许下发的响应头：优先保留实际失败的上游 request ID，无上游 ID 时
提供网关关联 ID，并用 `x-gateway-request-id` 独立标识网关请求。除下述客户端错误兼容与原生续写额度恢复外，
已经取得的原始上游错误帧不重写

### 模型目录

`GET /v1/models` 默认返回 OpenAI 兼容列表 `{"object": "list", "data": [...]}`；请求携带非空
`client_version` query 参数（Codex 客户端）时改为返回 Codex 专用目录合同 `{"models": [...]}`
携带 `anthropic-version` 时优先返回 Messages 模型目录，包含 `data`、`first_id`、`last_id`、
`has_more`，支持 `before_id`、`after_id` 和 `limit` 分页；同样受 Key 范围、模型政策及映射过滤。
`Authorization` 和 `x-api-key` 仅用于鉴权，不选择目录协议；详情同样由 `anthropic-version` 选择协议
Messages 单模型详情包含 `type: "model"`，不返回账号凭据

OpenAI Provider 按客户端传入的 `client_version` 请求上游目录，完整保留每个模型 JSON 对象，包括
`base_instructions`、`model_messages`、`service_tiers`、工具与能力字段，以及未知嵌套字段、显式 `null`
和字段缺失的区别。
API Key 上游返回完整 Codex `models` 目录时沿用该合同；仅返回普通 `data` 模型列表时使用通用画像，
未提供的推理能力保持未知，不补充推理档位。
同时返回 `data` 与 `models` 时，`models` 条目出现 `slug` 或 `display_name` 即按原生目录完整校验；
否则读取标准 `data[].id`，不将只有 `name` 等字段的扩展列表、空列表或 `null` 当作原生目录。
原生条目校验失败时不回退为普通 ID 列表。
模型别名仅替换 `slug`，不替换上游展示名、提示词、能力或 `priority`；保持原生模型顺序，新增别名附在后面。
目录按当前路由快照的模型存在性及账号模型政策过滤，避免公布已知无法路由的模型；新模型需待后台目录对账后进入列表。
xAI 没有 Codex 原生目录，使用官方 CLI proxy 当前目录生成通用画像。推理菜单读取
`reasoning_efforts` 对象列表，默认值只取菜单中的显式标记；缺失时保持未知

已知模型只路由到明确提供该模型的 Provider，账号不可用时不转发给其他平台的未知模型通道。
未知模型只在当前范围与路由约束下存在唯一 Provider 透传候选时发送；无法确定归属时返回不可用错误，
可通过 Client Key 分组限定目标平台。一个 Provider 内的多个 API Key 账号仍按账号模型政策与调度规则选择，
原生账号默认排除有效目录未收录的模型；OpenAI 精确白名单的目录例外见[账号模型限制](#账号模型限制)。
同账号、凭据版本和套餐没有成功目录时交由上游验证；已有目录不因过期或刷新失败而放开模型排除。
OAuth 与 API Key 目录均按账号、凭据版本和套餐隔离；权重、亲和和固定账号不能绕过资格。
OpenAI 仅按结构化 `model_not_found` 与 HTTP 400/403/404 或无状态码的流内错误识别模型拒绝，
只冷却该账号与模型 30 分钟，不从消息正文推断权限。`unsupported_value` 属于请求参数错误，
不触发模型冷却或换号；受管适配器使用自身模型合同。
ChatGPT OAuth 账号不接受 Grok 模型

目录账号只能来自本次 Client Key 冻结的账号范围，OAuth 与 API Key 均聚合该范围内已有成功目录的合格账号。同名模型优先采用 OAuth 原生对象，
其次采用 API Key 的完整 Codex 对象，再使用普通模型 ID；同类 API Key 目录按账号 ID 确定来源，不跨账号
或套餐混拼字段。因此单账号、无别名时可保持该账号的模型对象一致，多账号/多 Provider 聚合不代表
“与某个官方账号的整个目录完全一致”，也不会固定后续推理账号。
读取失败返回 `503 model_catalog_unavailable`，不以简化模板或空成功响应覆盖客户端缓存。
成功获取的 API Key 目录被账号模型政策全部过滤时返回空列表，区别于读取失败。

原生目录读取后台已发布的账号快照，不在请求中查询上游。启动恢复最后一次成功目录，后台刷新缺失、
超过 30 分钟或收到新 ETag 的账号；失败保留原有结果，凭据或套餐变化后旧目录不再作为新身份的证据。
每次查询都检查当前账号资格与 Client Key 冻结范围；账号模型映射先保留来源对象，再由 Core 投影公开模型名。
后台及管理端查询 Responses 上游目录时携带全局画像版本 `client_version`，仅在上游明确以
`unknown_parameter/unsupported_parameter` 拒绝该参数时无参重试一次；Messages 分页规则不变。
成功目录响应带 `Cache-Control: private, no-store`，不借用上游 ETag 标识经过选择/别名/聚合后的正文

`service_tiers` 的 `name` 用于生成 `/fast` 等命令，`id` 是请求使用的 `service_tier` 值，二者不能互换。
上游未声明或明确返回空数组时不补档位，也不根据模型名推断 Fast。
该合同对齐
[官方 Codex 0.154.0 的模型元数据](https://github.com/openai/codex/blob/6b9826e3aa83b1a5947db50f4332cb9c65f1b340/codex-rs/protocol/src/openai_models.rs)
与其动态服务档位命令；客户端需重新加载模型目录才能使用更新后的档位信息

Codex 专用目录中的 `context_window` 与 `max_context_window` 分别表示默认上下文窗口和客户端本地
覆盖的上限。OpenAI Provider 原样保留上游对应字段，缺失与 `null` 不互相转换；网关不通过部署配置
覆盖这些值。Codex 客户端配置 `model_context_window` 后，按该值与非空 `max_context_window` 的较小值
使用窗口；上限为空时保留客户端本地值。xAI 默认窗口取 `context_window`，缺失时取 `context_windows`
中的首个有效值；覆盖上限取默认窗口和可选窗口的最大值，只有标量时以该值作为上限

### 透传与错误恢复

#### OpenAI 透传

OpenAI 路径保留客户端 Responses wire 语义：请求 body 的未知字段和字段顺序保持不变（受控模型
映射除外），HTTP SSE 与 WebSocket 的上游业务事件除下述模型名称投影、客户端错误兼容及响应头隔离外按原始字节转发，
response ID 按 opaque 值处理而不假设 UUID 或固定长度；除客户端错误兼容与原生续写额度恢复外，
OpenAI 上游错误 envelope 和允许下发的 opaque header 值也不由 canonical 观测结果重写。
`reasoning.effort` 的数字和未知扩展值保留给上游判断，本地观测不限制参数形态。
`response.metadata` 的业务内容继续交付，仅其中的响应头沿用凭据、账号身份和逐跳头隔离规则。
WebSocket 文本不依赖 JSON 旁路解析成功；原始 SSE 心跳
和无法提取事实的未改写内容不构成协议失败。

文本生成的客户端模型名取自原生协议入口首次校验通过的请求，在请求中间件和模型映射前冻结，
重试、换号和保底不改变该名称；WebSocket 每轮 `response.create` 独立冻结。
Responses JSON 顶层及标准响应生命周期事件中的已有字符串 `model` 使用该名称，
HTTP 和标准响应、metadata 事件 headers 中已有的 `openai-model` / `x-openai-model` 同步投影，
头名称匹配不区分大小写。请求名无法表示成合法 HTTP 头值时移除相应 HTTP 模型头，不拒绝正文请求。
Responses 缺失的模型字段不补造，Chat JSON 与全部流式块统一使用入口请求名。
正文、工具参数、普通错误内容和未知业务扩展不参与替换；未发生改写的帧保持原始字节。
Provider 原始模型观测、实际发送目标与计费保持原值，记录字段见[请求字段与筛选](#请求字段与筛选)。
响应中间件仍可显式改写最终输出；Images、Search、Live 与模型目录不使用该投影

Images 固定使用 OpenAI Provider，不重建正文或映射模型字段；Provider 从原始 JSON 旁路提取图片模型，
按[账号模型限制](#账号模型限制)选号。账号选择、鉴权头替换和端点路由
不改变请求正文，成功与非容量失败响应正文保持原始字节。

仍以 `invalid_encrypted_content` 交付的 HTTP 错误统一使用 `409`，错误正文、错误码及允许下发的响应头保持不变。
Key 开启[跨渠道历史兼容](#7-client-key)时，可先尝试同账号恢复或向客户端投影完整重放信号
SSE 已开始交付时无法修改 HTTP 状态，错误继续按流内失败合同交付；内部诊断保留真实上游状态

Images 排除已知为 Free 套餐的 OAuth 账号；套餐缺失或未知时不推断为 Free，API Key 账号不套用该套餐规则。
其余账号仍需满足模型限制、额度等调度条件，实际生图权限由上游决定

`/v1/alpha/search` 使用相同的 OpenAI Provider 原生端点边界：正文原样转发，模型不映射，
Provider 旁路读取请求中的 `model`，按[账号模型限制](#账号模型限制)选号。
`x-codex-turn-metadata` 在移除客户端账号身份并按选中账号重写 installation ID 后转发；上游账号
Authorization、Cookie、account ID、originator 和 User-Agent 均由代理安全重建。
Images 与 Search 保留通过现有过滤规则的普通业务请求头及多值字节；Responses 原连接的 turn state
不随独立端点转发，turn metadata 仍由所属端点按当前账号处理。
文本生成优先使用账号的精确模型映射，未命中时使用全局映射，均未命中时模型名原样交给候选 Provider；分组只限定账号集合，不参与模型改名

#### xAI 适配

xAI Provider 将 Grok wire 转换为 Responses wire。上游结构化错误的 message/code/type 可透出，内嵌的账号指纹 UUID 脱敏。
模型名完整保留，不剥离前缀；别名使用显式模型映射。目录读取失败返回错误，不用硬编码型号补全能力

xAI 的 `reasoning.effort` 接受 `none / minimal / low / medium / high / xhigh / max`，去除两端
空白并转为小写后保留档位，不按模型名称降档或删除；模型是否支持该选择由上游判断。
未知值或错误类型返回字段错误，其他 reasoning 字段保留。`web_search.filters` 支持
`allowed_domains` 与 `excluded_domains`，两者不能同时为非空；客户端函数与托管搜索工具
同名时使用内部别名，并在返回工具调用时还原客户端名称。搜索工具顶层的 `allowed_domains` 不受支持，返回请求错误

#### 容量拒绝与重试

OpenAI HTTP 与 WebSocket 在单请求内共享最多 4 次建连、30 秒预算。
HTTP 瞬时建连失败（含原生 TLS 握手期间的连接重置和 EOF），或 WebSocket 新请求在发送前遇到连接拒绝、网络不可达等瞬时建连失败时，使用同一换号规则：
先在原账号上退避重试；允许换号且至少还能建连两次时，这次重试最多使用一半剩余时间，给重选账号留一次建连机会。
再次建连失败才按调度规则重选账号。如果确认连不上账号绑定的代理入口，本请求后续选号会跳过绑定同一主机和端口的账号；没有其他可用账号时返回原错误。新请求重新按正常规则选号。
其他瞬时建连失败在没有替代账号时仍可使用原账号的剩余预算；固定账号或换号预算不足时仅在原账号恢复。
证书、TLS 协议及配置错误不进入该恢复，取消与请求截止时间优先终止等待

OpenAI HTTP 请求收到带 `CF-Ray` 的 `530`，且正文去除首尾空白后为 `error code: 1033` 时，若尚未向客户端提交响应且允许安全重放，网关默认等待 1 秒后在原账号重试。
普通账号和保底账号在同一请求内合计最多补试一次，不消耗配置的业务恢复次数，也不因该错误换号。上游指定的等待时间优先，仍受请求截止时间、取消和总尝试预算限制

客户端推理请求提供有效逻辑线程、轮次及 `request_kind=turn` 时，网关按 Client Key 隔离短期失败状态。
“同账号重试后返回错误”策略终态失败后，5 分钟内同轮次再次命中该策略时直接返回错误，不重复执行其最多 5 次重试；
再次失败刷新有效期，成功结束后解除限制。其他重试策略不受影响，缺少有效身份、状态过期或状态存储不可用时沿用原策略。
这是一项轮次重试预算控制，不是客户端重试意图的精确检测；状态与交付顺序见[数据面请求生命周期](architecture.md#4-数据面请求生命周期)

`turn_rate_limit_exceeded` 保留原始错误和 `Retry-After`，由客户端按自身重试预算等待。
代理不因此写入账号冷却、换号或透明重试，其他会话仍可使用该账号

`/v1/responses` 流式请求尚未发出数据或心跳时，若上游 WS `error` 明确返回 400，
且网关判定为普通请求参数错误，客户端收到 HTTP 400 和原始 `error` 对象。
已发出数据或心跳时，同一错误通过 SSE `response.failed` 和 `[DONE]` 结束。
上游 WS `error` 转为 SSE `response.failed` 时，事件级的有效 `Retry-After` 和 `retry-after-ms` 同时放入
`response.error.headers`，供客户端读取；错误对象已有有效重试头时优先保留

Responses 的 HTTP/SSE 与 WebSocket 按顺序即时交付正常事件，不暂存前导等待后续输出。
未启用中间件链时，无输出的 `response.created`、`response.in_progress`
及 `codex.response.metadata`、`codex.rate_limits` 元数据交付后仍可按已有安全条件重试，
客户端可能收到下一次尝试的新 `response.created`。
其他事件也立即交付，但会关闭透明重试窗口，后续前导事件不再恢复重试资格。
中间件链不启用可替换前导例外；错误事件先按既有重试规则处理，无法重试时交付错误

等待沿用[请求期限](#请求期限)与传输超时配置。
WebSocket 独立 Ping 保活；上游 WS 每 25 秒发送 Ping 并回复 Pong，Ping/Pong 不跨段转发，也不转换为 SSE 事件；Responses HTTP 流式请求完成准入后，执行仍在等待且连续 15 秒无输出时提交 `200`
和 SSE 注释心跳，此后的等待继续每 15 秒保活，包括请求中间件等待和上游尚未返回事件。
首次心跳前仍保留最终 HTTP 状态与响应头；心跳发出后发生的失败使用 `response.failed` 和 `[DONE]`，
后续取得的重试等待头转入流内错误的 `response.error.headers`。
心跳不代表业务输出，不关闭已有的安全重试窗口。
SSE 注释和 WebSocket Ping/Pong 不重置官方 Codex 客户端的事件空闲超时，
其 `stream_idle_timeout_ms` 默认是 300 秒；长请求需持续收到真实事件，
或同时调整客户端与上游传输的空闲等待预算，单独缩短心跳间隔不能延长业务等待

WebSocket 已连接、尚未交付有效输出时断线或超时，可按 `stream_max_retries` 做同账号、有退避的尽力重试
（默认最多 5 次），耗尽后仅在请求允许时改用 HTTP。已发送或发送结果不明不单独阻止这项恢复；
次数限制不保证上游只执行一次，诊断保留原始发送状态。精确连接续接、显式终止拒绝、已观测的
外部副作用和下游提交仍限制恢复；取消与请求截止时间随时终止等待

OpenAI 明确返回 `server_is_overloaded`、`slow_down` 或模型容量不足错误时，代理在允许安全重放且
尚未交付输出的前提下，初始账号 A 最多尝试 `recoveryAttempts=N` 次（含首次），默认 4，取值 1～31。
失败后再按 `recoveryRotationAttempts=M` 在排除 A 的其他合格普通账号中合计尝试 M 次，默认 1，取值 0～30。
M 为 0 时直接进入保底；换号后不重新获得 N 次预算。N 与 M 合计最多 31 次，最后保底额外尝试 1 次。
例如 A、B、C 为普通账号，D 为保底账号时：

| N | M | 全部失败时的尝试顺序 |
| --- | --- | --- |
| 3 | 0 | `A-A-A-D` |
| 2 | 0 | `A-A-D` |
| 2 | 1 | `A-A-B-D` |
| 3 | 2 | `A-A-A-B-C-D`，仅 B 可用时为 `A-A-A-B-B-D` |
| 4（默认） | 1（默认） | `A-A-A-A-B-D` |

换号阶段按轮询选择，M 统计实际业务尝试次数，不是不同账号数量。
没有其他普通账号时直接进入保底，没有保底或保底失败时返回最后一次上游错误；任意一次成功立即结束。
普通可恢复服务故障采用同一恢复链；HTTP 已发送请求被 `400` 拒绝且 JSON 正文仅含 `{"detail":"Bad Request"}` 时，也使用该恢复链并共享预算。
这类通用拒绝保留同轮次失败抑制，耗尽后返回最后一次原始 `400`；它不证明故障一定是瞬态。
具体参数错误、带额外字段的错误、WS opening 拒绝和发送结果不明不适用该例外。
明确不可用的账号可提前切换，安全重放和原生续接限制不放宽。
恢复轮询遍历除初始账号之外的合格普通池，不按日常调度策略或权重层截断候选；权限、模型、额度、冷却和并发限制仍然有效。
恢复轮询与保底保留根会话主绑定，下一条普通请求仍按原有亲和与调度规则选号。
严格亲和的跟随子线程和原生增量续接仍遵守账号归属，不能为保底强行跨账号。
有效的上游 `Retry-After` 接受秒数、HTTP 日期和零延迟，同账号重试时优先于本地等待，不截断、不叠加随机等待。
`maxRetryAfterSeconds` 限制单次建议等待，默认 240 秒，取值 0～4294967295，0 表示不接受正数等待。
超过上限时默认跳过当前账号等待，在原有共享预算、安全门禁及普通／保底阶段内尝试换号；
无法恢复时保留最后一次上游错误，不截短建议后重试原账号；容量错误的客户端等待提示按下述交付合同移除。该限制同样作用于 WS 同账号传输重试和转 HTTP 回退。
仅在 OpenAI 明确过载且建议等待超限时应用 `overloadWaitAction`。旧客户端保存设置时可省略新增字段，分别保留当前值

- `switch_account`（默认）按现有预算尝试换号和保底
- `return_error` 结束恢复，按现有错误合同返回
- `retry_same_account` 在允许安全重试的初始账号阶段按 `overloadRetryDelaysSeconds` 等待。默认 `[30, 60, 120]`，每项取 0～4294967295 秒，0 表示立即重试，空数组跳过同账号等待并推进阶段。按已消耗的业务重试次数取值，超出数组长度沿用末项，不增加尝试次数

工具限流 `tool_rate_limit_exceeded` 直接返回上游错误，不按账号限流重试或冷却

策略允许恢复时，具有会话绑定的原生续接在有效输出前遇到可安全重放的容量拒绝且建议等待超限时，在剩余换号预算内迁移到可用替代账号，
再返回 `previous_response_not_found`，由客户端携带完整历史开启新链；不向替代账号发送当前增量输入。
没有替代账号、持久会话绑定或换号预算时返回原容量错误，显式固定账号和严格模式后代跟随约束仍生效。
原生续接在原账号排队超时且尚未发送时，网关可即时检查同 Provider 的其他可用账号；检查成功时返回同一完整历史重发信号。
检查不额外排队或改写账号绑定，固定目标、手工指令或换号策略禁止时保留原排队错误。
未提供有效等待建议时，初始账号的业务重试固定间隔 1 秒；进入其他普通账号或保底阶段不继承前一账号的等待。本地等待不受此设置限制。
该值不是请求总时长，在请求入场时冻结；等待仍受截止时间和取消约束，重试受请求总尝试次数约束。
已发送的容量失败计入[智能调度健康分](architecture.md#智能调度)，可用账号的会话亲和优先。
容量不足不触发 Provider 全局熔断，也不作为账号额度耗尽；启用账号错误保护且规则达到阈值时写入临时冷却。
客户端错误兼容由 API 编码出口统一处理：最终交付的 `server_is_overloaded`、`slow_down` 错误码
投影为 `server_error`，HTTP 错误状态及 WS 包装错误的数字状态投影为 `503`，让客户端执行自己的
有界重试。Provider 已确认容量不足的初始失败，即使没有这两个错误码，也返回 `503`。
SSE/WS 的 `response.failed` 保留原消息、响应 ID 与其他业务字段；客户端无法消费的裸 `error`
继续按现有规则投影为 `response.failed`。容量错误的 `Retry-After`、`retry-after-ms` 从响应头及错误事件的
headers 中移除，避免客户端再次等待旧账号；关联 ID 等其他响应头保留。
普通初始错误的 HTTP 与 WS 包装可从错误正文补齐缺少的等待头，已有响应头优先
内部上游状态、等待提示、错误码、原始事件及计量事实保持不变；已开始输出的请求由
客户端决定如何恢复，代理不因此重放已提交的请求。
`flex_unavailable` 是当前请求的终止拒绝，保留原始错误，不自动重试、切换传输或冷却账号

#### 额度耗尽与续写

上游 HTTP 429 或无 HTTP 状态的流内错误携带 `api_key_spend_limit_exceeded`、
`project_spend_limit_exceeded` 或 `organization_spend_limit_exceeded` 时，保留原始错误码，
记录当前账号的额度拒绝，并结束本次请求。原生续写返回同一支出上限错误。

明确额度耗尽触发账号隔离与安全换号，包括 WebSocket 握手返回的 429；不会因其长 `Retry-After` 而转入同账号传输恢复等待

OpenAI 选号阶段确认本次可选账号全部额度耗尽时，HTTP 返回 `429`，WebSocket 错误帧返回
`status: 429`，两者的 `error.type` 与 `error.code` 均为 `usage_limit_reached`，提示客户端停止
本轮自动重试，等待额度恢复或补充可用账号。空账号池、认证失效和临时容量不足不按额度耗尽处理；
仍有其他可用 Provider 或可安全恢复的续写时，网关先按现有路由规则尝试恢复

同一账号有多个耗尽窗口时，以最后一个阻塞窗口的重置时间为准，再取本次实际检查过的普通池和保底池中可选账号最早的已知恢复时间。
可确定未来恢复时间时，`error.resets_at` 返回 Unix 秒，`error.resets_in_seconds` 返回向上取整的剩余秒数，
与 HTTP 的 `Retry-After` 或 WebSocket 的 `headers["retry-after"]` 一致。SSE 已发送保活时，
`response.failed` 事件的 `response.error` 包含相同的时间字段及 `headers["retry-after"]`。无法确定时省略这些时间字段

带 `previous_response_id` 的 OpenAI 原生续写仍绑定原账号。若该账号明确拒绝请求且额度已耗尽，
并且请求可安全重放、尚无语义输出且未提交下游，网关隔离该账号，对客户端返回 HTTP `400`
（WebSocket 为 `status: 400`）及 `previous_response_not_found`，不附带额度窗口的 `Retry-After`。
支持该恢复协议的客户端应去掉 `previous_response_id`、携带完整历史重试，由正常调度选择可用账号；
官方 Codex 的 WebSocket 客户端支持这一流程。其他客户端需要自行处理，网关不会跨账号发送原增量输入。
普通限流、容量不足、发送结果不明以及已经交付输出的失败不触发此转换

上游错误对象或事件 `headers` 中的 `x-retry-metadata: NO_MORE_RETRY` 禁止继续尝试当前账号，
即使同时返回较短的 `Retry-After` 也不等待、不执行同账号传输或请求恢复。
该信号不等于禁止所有恢复；换号、保底及最终错误仍服从请求冻结的 N/M 预算与重放安全门禁，
不重置已消耗次数，也不放宽原生续接、已输出或外部副作用限制

### API Key 额度查询

`GET /v1/usage` 使用同一数据面入口认证，默认传入 `Authorization: Bearer <Client Key>`；
不接受会话 Cookie、管理 API Key 或查询参数。
只返回当前 Key 的日与周额度，不包含明文 Key、账号资料或其他 Key 的数据。查询本身不执行模型推理、扣费或占用推理并发/RPM，
不更新最近使用时间或开启预算窗口；额度耗尽后仍可查询。已配置的入口认证和 request 中间件仍按授权执行

成功响应直接返回以下 JSON，不使用管理接口信封，所有响应带 `Cache-Control: no-store`：

```json
{
  "unit": "USD",
  "daily": { "total": "1", "used": "0.640001", "remaining": "0.359999", "resetsAt": "2026-09-21T16:00:00Z" },
  "weekly": { "total": "5", "used": "2.35", "remaining": "2.65", "resetsAt": "2026-09-27T16:00:00Z" }
}
```

金额使用十进制字符串，`total` 为当前周期限额，`used` 为该周期已结算金额，`remaining` 为限额减已用且最低为零。
不限额时 `total`、`remaining` 均为 `null`，仍返回已用金额。`resetsAt` 为 RFC3339 时间，尚未开启或已到期的窗口返回 `null`，
已到期窗口的 `used` 为 `"0"`。日窗口按部署时区的自然日划分，周窗口沿用首次使用起的七个本地日历日周期，不固定为周一。
修改限额、管理员重置和费用结算均复用现有 Key 账本，不从请求日志重算余额

缺失、非法、已禁用或已删除的 Key 返回 OpenAI 风格 `401` 错误；未知查询参数返回 `400 invalid_usage_query`，
读取账本失败返回 `503 usage_unavailable`，不会用零余额掩盖故障

### 视频文件与 MCP

直连 Client Key 需有可用的 OpenAI OAuth 账号。MCP 初始化时与上游协商版本，`tools/list` 合并上游分页，仅返回支持的视频工具，保留各工具的参数定义和 `_meta`，不返回分页游标或页面级 `_meta`

工具发现不绑定文件。客户端将视频直接上传到返回的临时地址，再确认上传并调用视频工具。
确认与读取限创建文件的 Key 和原始账号，账号不再符合资格或归属过期时不能换号访问

| 路由 | 用途 |
| --- | --- |
| `POST /v1/openai/backend-api/files` | 创建视频文件并取得上传地址 |
| `POST /v1/openai/backend-api/files/{file_id}/uploaded` | 确认上传 |
| `POST /v1/openai/backend-api/ps/mcp` | MCP 握手、工具发现和调用，仅支持 `video_understanding.get_metadata` 与 `video_understanding.video_view` |

### Codex Live 语音通话

语音通话复用数据面 Client Key 鉴权，并按该 Key 的账号分组选路。通话引导是一次性请求，走与其他
`/v1/*` 数据面请求相同的调度、准入与请求记录；通话建立后的 sideband 与 hangup 使用引导时选中的
账号（call id 与账号、创建 Key 绑定），音频流不经过网关。

| 路由 | 说明 |
| --- | --- |
| `POST /v1/live` | WebRTC SDP 引导；`POST /v1/realtime` 与 `POST /v1/realtime/calls` 为同一处理的别名，成功响应的 `Location` 会改写为 `/v1/realtime/calls/{call_id}` |
| `GET /v1/live/{call_id}` | 通话 sideband WebSocket，双向透传事件帧 |
| `GET /v1/realtime/calls/{call_id}` | 同上的 realtime 路径形态 |
| `GET /v1/realtime?call_id=…` | 同上的查询参数形态 |
| `POST /v1/realtime/calls/{call_id}/hangup` | 用钉住账号转发挂断，成功后解除绑定 |

引导请求接受三种入口形态并统一为上游要求的 `{"sdp": …, "session"?: …}` JSON：JSON 保留原有字段、
`application/sdp` / `text/plain` 包装为 `sdp` 字段、`multipart/form-data` 取 `sdp` 与 `session` 两个部分。
`session.model` 或顶层 `model` 中的 `gpt-realtime` 系模型名归一为 `gpt-live-1-codex`，其余模型原样透传；
模型字段缺失时按默认语音模型参与检查。归一后的模型参与账号模型权限检查：账号范围整体禁止该模型时
引导请求按路由错误拒绝，被禁账号不会服务语音通话

引导、sideband 与 hangup 的业务扩展头默认透传；认证、账号身份、下游环境与传输头遵守
[请求头与身份](#请求头与身份)边界。`X-Session-Id`、`Voice-Session-Id` 是 Live 业务会话标识，原样透传。
`Session-Id`、`Thread-Id` 等已识别追踪标识按选中账号的安装身份稳定映射，同账号各阶段保持一致，
换账号使用不同标识，客户端 trace 原样透传。后续 sideband / hangup 使用钉住账号的身份
Live 不继承 Responses 的路由提示与续接状态；turn metadata 中的原账号绑定信息清理后保留其他字段。
真实 call ID 保留用于钉住账号访问通话。HTTP 业务头保留原始多值字节，sideband 握手沿用 WebSocket 可编码的头值

引导与 hangup 的成功响应透传上游状态码、普通业务响应头和 `Content-Type`，剥离认证、账号身份、Cookie
及传输字段；正文按字节透传。sideband 中继不做协议解释：Text/Binary 帧双向透传，
Ping 由网关本地应答，关闭帧保留原关闭码，异常中断投影为正常关闭。同一 call id 只允许一条 sideband，重复加入返回 `409`；
非创建该通话的 Client Key 访问 sideband 或 hangup 返回 `403`；call id 未知或已过期返回 `404`。
hangup 不受 sideband 占用限制，通话中可随时挂断；挂断与 sideband 都走钉住账号的出口代理。

通话使用引导时解析的 Client Key 画像，sideband、重连和 hangup 复用同一画像；画像配置更新只影响新通话。
后续连接与挂断读取钉住账号当前有效的凭据和代理配置

通话归属保存在共享 Redis，按 `sessionAffinityTtlHours` 过期。连接期间定期续租，正常断开后释放租约。
同一部署的其他实例可接手续接与挂断。实例异常退出时，重连可能需要等待最长 30 秒的租约到期。
挂断成功或上游报告通话不存在时解除绑定

限制：

- 引导与 sideband 只使用 OAuth 凭据账号；API Key 类账号不在语音调度范围。
- 引导按当前账号范围、模型政策、额度与冷却状态选取账号；sideband 固定使用创建通话的账号，每次连接重新检查当前授权范围、模型政策与账号启用状态，失权时返回 `403`，不会切换账号
- 已连接的 sideband 不随权限变更自动断开；仍有效的创建方 Client Key 可调用 hangup 结束通话
- 标准实时 WebSocket（`GET /v1/realtime?model=…`）、realtime client secrets、legacy sessions、
  transcription/translation 会话与 SIP 控制返回 `501 realtime_capability_not_supported`。

## 4. 浏览器认证

### 统一登录与会话

管理员和密钥登录共用 `/api/auth/*`。登录模式 `mode` 只用于选择凭据验证方式，不直接授予权限；
验证成功后，由后端写入身份和绑定 ID。浏览器通过 `cpr_session` HttpOnly Cookie 访问业务接口，
管理员另持有仅发送到 `/api/auth` 的 `cpr_refresh` HttpOnly Cookie。原始 Key 不进入 URL、Pinia 或浏览器存储。
登录页的切换只改变本地表单，不改变 URL。
管理员进入管理端；Key 登录后进入 `/key-usage`，只读取当前会话绑定 Key 的数据

| 方法 | 路由 | 请求 | 说明 |
| --- | --- | --- | --- |
| `POST` | `/api/auth/login` | `{ mode: "admin", username?, password }` 或 `{ mode: "key", apiKey }` | 验证凭据、创建会话；成功后撤销请求携带的旧会话 |
| `GET` | `/api/auth/status` | 无 | 只读校验 Cookie 对应身份，返回 `{ authenticated, session }` |
| `POST` | `/api/auth/refresh` | 无 | 使用管理员续期 Cookie 恢复访问凭据；返回同 status 的结构并同步 Cookie，Key 会话保持原期限 |
| `POST` | `/api/auth/logout` | 无 | 删除当前会话并清除 Cookie；存储失败返回 503，不假装退出成功 |
| `POST` | `/api/auth/password` | `{ currentPassword, newPassword }` | 仅管理员会话可用；验证当前密码后修改密码，撤销全部管理员会话并清除当前 Cookie |

登录返回 `data: { role: "admin" | "key", expiresAt }`；status 和 refresh 已登录时的 `session` 使用同一结构，
未登录时为 `{ authenticated: false, session: null }`。`role` 由服务端已验证身份推导，不接受客户端声明。
不返回凭据或绑定 ID

修改密码要求新密码至少 12 个字符、最多 1024 字节，不能包含控制字符、使用常见弱口令或与当前密码相同。
成功返回 `{ message }`，需要重新登录；当前密码错误或新密码不合法返回 400，并保留原会话。
并发修改中只有旧密码哈希仍匹配的请求可以提交，冲突返回 409；密码更新与安全审计在同一事务提交。
该入口共用登录尝试限流，超限返回 429。普通设置变更和管理员 API Key 变更不撤销密码登录会话，密钥身份会话也不受改密影响

会话由服务端保存，两种 Cookie 均为 `HttpOnly; SameSite=Lax`，`Max-Age` / `Expires` 对齐各自有效期，
`Secure` 沿用上述 Origin 规则。访问 Cookie 使用 `Path=/`，续期 Cookie 使用 `Path=/api/auth`，不能直接访问业务接口。
普通业务请求和状态轮询不会续期。管理员访问凭据到期后，仍可通过续期 Cookie 恢复登录；续期成功会轮换两种凭据，
并重新计算不活动期限，但不能超过登录时确定的最长有效期。访问凭据仍有效时，refresh 返回同一组凭据和期限。
轮换后 30 秒内重试上一代续期凭据返回同一组新凭据；超出窗口再次使用已识别的上一代凭据会撤销该会话。
续期已过期或会话已撤销时不会重新创建；未认证返回 `{ authenticated: false, session: null }`，不写 Cookie；依赖故障返回 503。
退出可以只携带续期 Cookie，并清除两种 Cookie。Key 登录清除续期 Cookie，密钥身份会话保持固定期限。
期限配置见[部署配置](../deploy/README.md#手动安装)

每次恢复密钥会话时重新确认 Key 存在且启用；停用或删除后会话失效，重新启用不会恢复已撤销会话。
依赖不可用时返回 503，不返回已认证或假装未登录。预算耗尽不妨碍登录

密钥会话访问管理接口返回 403，不清除仍然有效的会话。
浏览器会话不能替代 `/v1/*` 的 Bearer Key，数据面 Key 也不能替代浏览器会话

所有 `/api/auth/*` 响应带 `Cache-Control: no-store`；未知路径和错误 method 返回 JSON，不落入 SPA。
两种登录共享来源桶和全局桶，分别为每 60 秒 10 次 / 200 次；来源取连接 IP，不信任任意转发头。
拒绝时使用 `42901` 和 `Retry-After`

认证错误共用 `40101`（会话失效）、`40102`（凭据错误）和 `40301`（权限不足）。
前端首次读取状态未认证时尝试续期；业务请求在 `40101` 后统一尝试一次会话恢复，并发请求等待同一恢复结果；
恢复成功后最多重放一次，确认失效才退出。
`40102` 和 `40301` 不触发恢复，网络或依赖故障不清除身份

### Key 用量与客户端配置

以下接口仅接受 Key 身份的 `cpr_session`，不接受 Bearer Key 或管理 API Key。管理员会话返回 `40301`；
缺失、失效或已停用的 Key 会话返回 `40101`。所有响应带 `Cache-Control: no-store`，未知路径和错误方法返回 JSON

| 方法 | 路由 | 查询 | 说明 |
| --- | --- | --- | --- |
| `GET` | `/api/key-usage/overview` | `period?`、`asOf?` 或 `startTime?`、`endTime?`，另含 `model?` | 用量汇总、趋势、当前额度和锚点所在日期的健康时间线 |
| `GET` | `/api/key-usage/records` | 同上，另含 `kind?`、`currentPage?`、`pageSize?` | 当前 Key 的请求记录 |
| `GET` | `/api/key-usage/config` | 无 | 当前 Key 的客户端配置凭据 |
| `GET` | `/api/key-usage/version` | 无 | “关于”弹窗使用的当前版本号和提交号 |

用量查询支持[页面时间合同](#页面时间合同)，默认 `period=7d`，一次最多 31 天。模型按完整名称匹配；
不接受 Key ID、账号、Provider 等范围参数或其他未知字段。页码默认 1，每页默认 20，允许 1–100 条；
`kind` 为 `success`（默认）、`error` 或 `all`：成功沿用完整交付且有用量证据的范围，错误包括失败和未完成请求，
全部还包括取消与进行中的请求；一次请求只占一条记录。分页响应为 `{ items, currentPage, pageSize, total }`

overview 返回 `asOf`、`asOfDisplay`、`startTime`、`endTime`、`key`、`summary`、`trend`、`healthTimeline`。
`key` 仅包含名称、掩码前缀、并发/RPM、日与周限额、已用 USD 及重置时间；零限额表示不限，
未启动窗口的重置时间为 null。额度使用现有结算账本，不受日志日期或模型筛选影响。
健康时间线沿用管理端的自然日分桶与可用性语义，以 `asOf` 为锚点，不受所选周期长度和模型筛选影响

汇总和趋势返回请求数、输入、输出、缓存读写、推理、总 Tokens 与 USD 成本；输入已包含缓存读写，
推理为输出的明细，不得把缓存或推理重复计入总消耗。趋势另含 `time` 与 `bucketSeconds`。
`costUsd` 为十进制字符串或 null；`costIncomplete` 表示部分请求计费不完整，不能把已知费用当作完整总费用。
没有请求或只有免费输入计数时，`costUsd` 为 `"0"`，`costIncomplete` 为 `false`。缺少定价且没有已知金额时，`costUsd` 为 `null`

日志只返回时间、公开请求模型、推理强度、接口、上下游传输方式、当前请求的 IP / User-Agent、
Token 明细、费用明细、用时/首字与状态。Token 和费用复用现有展示合同；延迟仅包含当前请求的首事件、
首推理、首文本、总耗时与上游性能指标，口径见[记录范围与统计口径](#记录范围与统计口径)，不含账号容量或调度诊断。
`status` 为 `success`、`error`、`incomplete`、`cancelled`、`running` 或 `unknown`，`statusCode` 只返回已记录的客户端状态码。
各结果均保留已采集的 Token/费用明细，缺失时为 null。不返回账号资料、Key ID、上游模型或请求标识、原始错误正文或诊断内容

version 返回 `{ version, gitSha }`，不接受查询参数，不包含部署模式、更新状态或内部诊断

config 返回 `{ name, plaintextKey }`，仅读取服务端会话绑定的当前 Key，不接受任何查询参数。
使用统计页在打开“密钥配置”弹窗时读取，用于复制 Codex 配置文件或导入 CCSwitch；
明文不进入用量轮询响应或浏览器持久化存储，关闭弹窗后清除页面中的配置状态

## 5. 账号

账号 API 使用统一路由，不存在 Provider Instance 或 Provider 专属账号路由。`provider` 使用 Provider ID，
固定为内置 `openai`、`xai`；操作可用性由平台实现与账号认证类型决定

| 方法 | 路由 | 主要 query/body | 说明 |
| --- | --- | --- | --- |
| `GET` | `/api/admin/accounts` | `page`、`pageSize`、`provider`、`groupId`、`search`、`status`、排序字段 | 分页查询账号与汇总 |
| `GET` | `/api/admin/accounts/concurrency` | `accountId`、`page=1`、`pageSize=20` | 查询账号当前并发占用；每页最多 100 条 |
| `GET` | `/api/admin/accounts/detail` | `accountId` | 查询账号详情、额度和本地用量 |
| `GET` | `/api/admin/accounts/export` | `accountIds`、`confirm=export_sensitive_accounts` | 显式导出最多 200 个账号的敏感 Provider 文档 |
| `POST` | `/api/admin/accounts/import` | `{ provider, data, settings?, outboundProxyId? }` | 导入或按上游身份更新账号，可同时应用调度、分组设置与默认代理 |
| `POST` | `/api/admin/accounts/import-tasks` | `{ submissionId, items: [{ provider, data, settings?, outboundProxyId? }] }` | 接受后台导入，返回 HTTP 202 和任务摘要 |
| `GET` | `/api/admin/accounts/import-tasks` | 无 | 当前管理员仍保留的任务，按创建时间倒序 |
| `GET` | `/api/admin/accounts/import-tasks/detail` | `taskId` | 任务摘要和逐条结果，不含原始凭据 |
| `POST` | `/api/admin/accounts/import-tasks/stop` | `{ taskId }` | 跳过未开始的条目，已开始的条目继续完成 |
| `POST` | `/api/admin/accounts/refresh` | `{ accountId }` | 手工刷新 OAuth credential（`idToken` / `accessToken` / `refreshToken`），不刷新额度 |
| `POST` | `/api/admin/accounts/recover` | `{ accountId }` | 恢复账号启用、本地错误/额度/cooldown 事实及 Provider 临时状态；保留窗口上限与暂停依据，不访问上游 |
| `POST` | `/api/admin/accounts/update` | `{ accountId, enabled, concurrencyLimit, weight, groupIds, displayName?, fastMode?, notes?, schedulingRole?, modelAccess?, outboundProxyId?, outboundProxyUrl?, connection? }` | 一次更新账号设置；`connection` 支持 OpenAI OAuth 传输方式及 OpenAI/xAI API Key 连接配置，见下文 |
| `POST` | `/api/admin/accounts/batch-update` | `{ accountIds, enabled?, concurrencyLimit?, weight?, groupIds?, schedulingRole?, modelAccess?, allowCredits?, quotaLimits?, outboundProxyId?, outboundProxyUrl? }` | 一次事务更新所选账号；仅修改提供的字段，至少提供一项修改 |
| `POST` | `/api/admin/accounts/delete` | `{ provider, accountIds }` | 批量删除 1–200 个账号 |
| `GET` | `/api/admin/accounts/quota` | `accountId` | 读取当前额度，不强制访问上游；Provider 未提供额度能力时返回空额度投影 |
| `GET` | `/api/admin/accounts/quota-forecast` | `accountId` | 按需读取周/月容量预测、源窗口剩余估算与采样依据，不刷新上游额度 |
| `POST` | `/api/admin/accounts/quota/refresh` | `{ accountId }` | 访问 Provider 并刷新额度，同时同步额度所属状态 |
| `GET` | `/api/admin/accounts/personal-info` | `accountId` | 按需汇聚 Provider 上游个人资料、累计活动与订阅信息，不更新额度或 credential |
| `GET` | `/api/admin/accounts/subscription` | `accountId`、可选 `expectedProxyId` | 独立按需查询账号实时订阅、套餐与宽限期状态，不拉取个人资料，不更新额度或 credential |
| `GET` | `/api/admin/accounts/profile-avatar` | `accountId`、可选 `version` | 返回支持头像能力的 Provider 字节流，需要管理员会话；`version` 仅区分浏览器缓存 |
| `GET` | `/api/admin/accounts/reset-credits` | `accountId` | 查询支持该能力的 Provider 重置卡，不读取本地库存 |
| `POST` | `/api/admin/accounts/reset-credits` | `{ accountId, creditId?, redeemRequestId }` | 使用 UUIDv4 幂等键消费一张 Provider 重置卡 |
| `GET` | `/api/admin/accounts/reset-credits/automation` | `accountId` | 读取自动使用开关与本地计划，不查询上游 |
| `POST` | `/api/admin/accounts/reset-credits/automation` | `{ accountId, enabled }` | 设置账号自动使用开关，默认关闭 |
| `GET` | `/api/admin/accounts/models` | `accountId` | 优先读取 Provider 模型目录缓存，缺失时有限实时拉取；返回 `{ models, observedAt, observedAtDisplay }` |
| `GET` | `/api/admin/accounts/models/catalog` | `accountId` | 读取指定账号的完整 Codex 原生模型目录，返回 `{ modelCount, observedAt, catalog }` |
| `POST` | `/api/admin/accounts/models/refresh` | `{ accountId }` | 强制拉取最新模型并覆盖缓存，响应结构与模型目录查询相同 |
| `GET` | `/api/admin/accounts/connection-test` | `accountId`、`modelId` | 通过 SSE 返回实时连接测试事件，不作为业务 Responses 用量记录 |
| `POST` | `/api/admin/accounts/model-tests` | `{ accountId, modelId, kind, prompt }` | 提交后台测试，返回 HTTP 202 和 `{ testId }` |
| `GET` | `/api/admin/accounts/model-tests` | 可选 `accountId`、`page` | 按发起时间倒序分页查询测试摘要 |
| `GET` | `/api/admin/accounts/model-tests/detail` | `testId` | 查询测试状态、原始提示词和文本结果 |
| `GET` | `/api/admin/accounts/model-tests/image` | `testId` | 读取图片结果，需要管理员身份 |
| `POST` | `/api/admin/accounts/oauth/start` | `{ provider, name, accountId?, outboundProxyId?, outboundProxyUrl? }` | 为支持登录的 Provider 创建 flow；`accountId` 表示重新授权 |
| `POST` | `/api/admin/accounts/oauth/complete` | `{ provider, flowId, callbackUrl, settings? }` | 消费 OAuth callback；首次授权可附带账号设置，重新授权保留原设置 |

### 查询与账号字段

账号列表支持以下稳定值：

- `provider`: `openai` 或 `xai`，省略或空值表示不过滤
- `groupId`: 分组 ID、`ungrouped`，或省略以不过滤
- `status`: `normal`、`quota_paused`、`quota_exhausted`、`rate_limited`、`disabled`、`error`
- `sortBy`: `email`、`status`、`planType`、`usage`、`groups`、`lastUsedAt`、`expiresAt`
- `sortDirection`: `asc`、`desc`

`sortBy=groups` 忽略大小写，先将每个账号的分组名称按升序排列，再逐项比较；未分组账号在升序时排最前，降序时排最后，分组相同时按本地 ID 排列

账号视图的 `schedulingRole` 为 `regular`（常规）或 `fallback`（仅保底），与 OAuth / API Key 认证类型独立。
新建和已有账号默认 `regular`；单账号与批量更新可修改该字段，省略时保留原值，重新导入不覆盖用途。
`fallback` 不参与日常调度，仅在普通恢复耗尽或没有可用普通账号时尝试一次；保底仍须满足账号范围、模型与可用性限制。
管理端连接测试可直接探测保底账号，不会改变其用途

账号视图的 `displayName` 是管理员设置的显示名称，默认返回 `null`。更新时省略或传 `null` 保留原值，传空字符串恢复默认显示。
显示名称去除首尾空白后最多 512 个 UTF-8 字节，且不能包含控制字符

账号视图的 `platformIcon` 可为 `openai`、`xai`、`antigravity` 或 `null`。默认 `null` 时使用所属 Provider 的图标。
账号更新省略字段保留原值，显式传 `null` 恢复默认图标；导入设置可指定内置图标，省略时沿用账号已有设置

账号列表的 `search` 按字面量包含匹配显示名称、原始名称、邮箱、内部账号 ID 和上游账号／用户 ID，不区分大小写；`%`、`_` 和 `\` 按普通字符处理

OpenAI API Key 账号不主动发现或同步远端额度，账号列表展示本机累计用量。
额度查询与刷新能力由 `capabilities.quota`、`capabilities.quotaRefresh` 声明，未声明刷新能力的账号不提供额度刷新操作

账号视图的 `capacity` 返回查询时的普通并发容量：`usedSlots` 不含独立审批池和排队请求，
读取运行态失败时为 `null`；`totalSlots` 是应用账号独立配置或全局默认值后的上限，`null` 表示不限。
该上限不代表上游实际允许的并发数

账号视图的 `websocketDegraded` 表示 OpenAI 账号是否至少有一个仍在冷却或保留期内的逻辑会话因 WebSocket
失败而临时使用 HTTP/SSE。普通传输失败冷却到期（默认 5 分钟，或更长的 `Retry-After`）后新请求会重新尝试 WS，
握手 `426` 降级在会话空闲超过 8 小时后清除；不提供此运行状态的 Provider 固定返回 `false`。
调用账号恢复接口会清除目标账号的全部临时传输降级，不影响其他账号

并发明细返回 `accountId`、`entries`、`total`、`page`、`pageSize` 和 `observedAt`，只统计普通并发池。每条包含 `leaseId`、`requestId`、`clientKeyId`、`clientKeyName`、`model`（入口请求模型）、`clientIp`、`startedAt`、`startedAtDisplay` 和 `occupiedMs`。占用时长从取得账号租约开始，不包含排队；缺少入口事实时相应字段为 `null`，租约仍计入总数

查询需要管理员会话，账号不存在返回 404；`page` 从 1 开始，`pageSize` 为 1–100，偏移不能超过 `u32` 范围。结果是查询时的实时快照，按租约有效期排列，续期和请求完成可能改变跨页位置；接口禁止缓存，不提供历史记录

模型目录导出保留上游原生模型对象和能力字段，不包含账号凭据；不支持 Codex 原生目录的账号不能导出。
管理端下载文件名为 `cpr-model-catalog-<套餐>-<账号名称>.json`，文件正文为 `catalog`，可用于
Codex 的 `model_catalog_json` 配置。账号设置保存不等待上游模型目录刷新完成

模型目录查询和刷新响应中的 `observedAt` 表示 Provider 最近一次成功获取目录的时间，`observedAtDisplay` 按部署时区格式化；Provider 未提供观察时间时分别返回 `null` 和 `—`

`models` 只表示上游目录返回了这些模型 ID，不表示 Responses、Chat Completions、Embeddings 等所有端点均已验证可用。
连接测试仅验证所选模型在 Provider 测试路径上的请求，其他端点需通过对应请求确认；目录观察时间不改变路由或账号能力判断

账号限流详情在 `quota` 中返回：`rateLimitReason` 为 `upstream_rate_limit`（上游临时限流）、
`error_protection`（匹配策略组触发错误保护）或 `null`。`recoveryProbeRequired` 表示解除冻结是否需要成功探测；
此时 `rateLimitedUntil` 是最早探测时间，到期后仍保持 `rate_limited`，直到探测成功或手动恢复。
未要求探测时，该字段表示冷却结束时间。错误保护显示“错误保护”并提供命中策略组与规则摘要（`protectionRules` 每项包含 `id`、`name` 及可选的 `groupId`、`groupName`），上游临时限流显示“限流中”

`quota.credits` 返回上游点数余额，未提供点数信息时为 `null`。对象包含 `hasCredits`、`unlimited` 和
`balance`，余额为保留上游精度的十进制字符串，未提供余额时为 `null`，明确的零余额为 `"0"`。
OpenAI 点数随现有额度刷新和正常请求的额度信息同步，不与主动重置卡库存或百分比限额合并，
不根据 `balance` 单独推导可用性。主动查询明确 `hasCredits=true` 或 `unlimited=true`，且无阻止
点数支出的上限或工作区限制时，点数可用于套餐窗口耗尽后的继续使用。
账号字段 `allowCredits` 控制网关是否允许此类请求，默认 `false`，仅 OpenAI OAuth 账号支持。
通过 `/api/admin/accounts/batch-update` 显式传入 `allowCredits` 更新，省略时保留设置；
开启后允许使用可用点数，关闭时套餐额度耗尽即停止调度，额度恢复后重新参与调度。
该设置与主动重置卡自动使用独立，重新导入、重新授权及额度刷新保留设置。
额度信息可能延迟，已发送的请求仍可能消耗点数，本地开关不修改上游账号的点数支出设置。
允许使用点数时，真实额度拒绝后的后台回读同样支持此恢复路径，但不会自动重发本次失败请求；点数不能清除
凭据错误、停用或冷却状态。上游点数信息也可能延迟，后续真实拒绝仍会记录额度耗尽

账号列表和详情返回 `notes`（无备注时为 `null`）。编辑时省略或 `null` 保留原备注；字符串最多 500 个 Unicode
字符，允许换行和制表符，保存时去除首尾空白，空字符串清空备注。备注独立于上游身份，导入时未显式提供备注、
重新授权、凭据刷新及批量调度更新均保留已有备注

账号视图和 Dashboard 账号概览中的 `planType` 保留原始套餐值；`planTypeDisplay` 使用 Provider 提供的最终名称，
前端直接展示。OpenAI 的 `prolite`、`pro`、`promax` 分别显示为 `ProLite`、`Pro`、`ProMax`；
其余已知套餐使用官方名称，未知 OpenAI 套餐保留原值。
展示名称保留空格和括号，未提供专属名称规则的 Provider 使用通用大驼峰格式。
OpenAI 主动额度刷新和正常响应携带的明确套餐会同步到账号，支持升级与降级；
空值或 `unknown` 不覆盖已有套餐，同族泛化值（如 `team`）保留已知的具体套餐子类型。
账号套餐为空或 `unknown` 时，后端优先用已保存的上游额度响应
中的明确套餐值补全 `planType` 和 `planTypeDisplay`；两处均无套餐信息时才显示“未知套餐”

`outboundProxyId` 绑定已保存的代理，不要求出口测试成功；省略或 `null` 保留当前绑定，空字符串清除绑定。
`outboundProxyUrl` 兼容 HTTP、HTTPS、SOCKS5、SOCKS5H 代理 URL，可带用户名和密码；不能与 ID 同时设置。
编辑时省略或 `null` 表示保持原配置，空字符串表示清除代理并直连。列表和详情返回绑定的
`outboundProxyId`（未绑定时为 `null`，禁用代理仍保留 ID）和不含认证信息的 `outboundProxyEndpoint`
（未配置时为 `null`）；只有显式敏感导出包含完整 URL

`outboundProxySummary` 为绑定受管代理的摘要，未绑定受管代理时为 `null`。摘要包含名称 `name`、启用状态
`enabled`、最近一次测试的 `lastTestSuccess`（未测试时为 `null`）、`exitIpv4`、`exitIpv6`、
位置解析状态 `locationStatus` 以及保存的 `detectedLocation`，位置字段见[独立代理管理](#独立代理管理--managed-proxies)。
仅当测试成功、解析状态不是 `failed` 或 `conflict`，且出口 IP 与检测记录一致时，才将检测位置作为该次测试的出口位置。
禁用代理保留摘要，关联账号的新请求使用服务器直连
指定代理后，推理、OAuth 服务端交换/刷新及账号辅助请求使用同一出口；代理失败不会退回直连。
浏览器打开的第三方 OAuth 授权页仍使用浏览器自身网络。
账号出口与连接隔离见 [架构说明](architecture.md#账号出站代理)

### 通用额度窗口使用率上限

账号返回 `quotaLimits`，键为额度窗口的稳定 `key`，值为 1–100 的整数使用率上限，默认 `{}`。
通过 `/api/admin/accounts/batch-update` 提交完整策略，省略或 `null` 保留原值，`{}` 清除全部上限。
仅 `capabilities.quotaLimitsSupported` 为 `true` 的 OpenAI OAuth 账号支持设置；新增键必须来自该账号已观测且
`accountWide: true` 的通用额度窗口，模型专属窗口不能配置。临时缺少观测的已配置键仍可调整或移除

任一配置窗口的已用比例达到或超过上限时，账号暂停接收新请求，在途请求继续。
账号状态投影为 `quota_paused`，停用、凭据错误、真实耗尽和冷却仍按既有优先级展示；账号列表及 Dashboard 摘要的
`quotaPaused` 单独计数。额度投影的 `pausedWindows` 返回触发上限的窗口键，不把本地策略写成上游额度耗尽

只有对应窗口的新使用率观测或策略调整才能解除暂停，缺失窗口和迟到响应不推断为恢复。
额度观测可能延迟，上限不是严格的消费封顶。该策略与 `allowCredits`、自动使用重置卡独立，
也不改变普通／保底用途、会话绑定、原生续接及请求恢复预算

### 账号快速模式

账号列表和详情返回 `fastMode`。`POST /api/admin/accounts/update` 可为 OpenAI 账号设置此字段，省略或 `null` 保留当前值。
新账号默认为 `default`，设为 `default` 可恢复跟随客户端

| `fastMode` | 行为 |
| --- | --- |
| `default`（跟随客户端） | 保留客户端的 `service_tier` |
| `enabled`（开启） | 所选上游模型目录声明 `priority` 时，将缺失、`null` 或 `default` 改为 `priority` |
| `disabled`（关闭） | 将 `priority`、`fast`、`auto`、缺失或 `null` 改为显式 `default`，不继承上游项目默认档位 |

仅处理 OpenAI Responses 顶层 `service_tier`，不改变 `flex`、`ultrafast`、嵌套字段或其他协议。
HTTP 和每个 WebSocket `response.create` 从请求冻结的账号目录读取实际选中账号的策略，换号时按新账号重新计算。
显式账号设置优先于 request 中间件的调用级 Fast 设置；attempt 中间件仍能改写实际出站字段，统计和费用按最终出站档位计算

### 账号模型限制

账号列表和详情返回 `modelAccess: { mode, models }`，模型 ID 区分大小写并精确匹配：

| `mode` | `models` | 含义 |
| --- | --- | --- |
| `all` | `[]` | 不额外限制模型，默认值 |
| `allowlist` | 非空 ID 数组 | 仅允许指定模型 |
| `denylist` | 非空 ID 数组 | 排除指定模型 |

最多 256 项，每个 ID 最多 256 字节；重复 ID 去重，不接受空白、控制字符、`__` 前缀或 `*` 通配符。
允许保存当前上游目录尚未返回的 ID。命中账号映射时，限制按左侧请求模型 ID 判断；
未命中账号映射时，按全局映射后的实际上游 ID 判断。不扩大账号本身的上游权限。
原生 OpenAI OAuth 或 API Key 请求通过本账号精确白名单授权时，可调用有效目录未列出的模型，由上游确认是否可用。
命中账号映射的目录例外仅适用于同一账号已冻结并授权的映射目标。
该例外不适用于 `all`、`denylist` 或 xAI，不绕过账号启停、Key 范围、认证类型、模型冷却、额度和租约限制。
例如 Plus 设置 `allowlist` 并选中 luna 的实际 ID，Pro 设置 `denylist` 并选中同一 ID，即可严格分流；
Pro 使用 `all` 时也能参与 luna 调度。套餐名称不自动生成或修改规则

单账号更新或批量更新省略 `modelAccess` 时保留原值，显式提交 `{ "mode": "all", "models": [] }` 清除限制。
批量接口的调度、分组、模型与代理字段均可省略；省略的字段保持各账号原值。
提供 `groupIds` 时替换完整分组集合，提供 `concurrencyLimit: null` 时恢复继承运行参数

限制适用于 Responses HTTP、WebSocket 及其带压缩触发的请求，以及 Images 生图、编辑与独立 Search 选号，包括重试、亲和和换号；没有合规账号时沿用
无可用账号错误，不会回退到被禁止的账号。已开始请求使用冻结的政策，新请求使用已发布的新配置。
Images 和 Search 按原始请求正文的模型 ID 检查，不依赖模型目录或全局模型映射；可手动添加目录未列出的模型 ID。
模型缺失、重复或无法识别时，仅使用模型政策为 `all` 的账号，不推测上游默认模型。
管理员连接测试的模型选项包含上游目录与本账号白名单中的 ID，目录读取失败时仍可选择已配置的白名单 ID。
连接测试跳过普通选号的模型政策、目录资格和模型拒绝冷却，成功仅证明所选账号在测试端点可调用该模型。
普通 `/v1/models` 和单模型查询将已发现的 OpenAI 模型关联到来源账号，至少一个来源账号在当前 Key 范围内且政策允许时才展示；
同 Provider 中未发现该模型的 `all` 账号不会使它进入列表。原生目录保留已有来源选择和完整模型对象

### 账号模型映射

账号列表和详情返回 `modelMappings`，键为请求模型 ID，默认 `{}`。启用项的值为最终上游模型 ID 字符串，禁用项的值为 `{"target":"上游模型 ID","enabled":false}`。
写入时也可传 `enabled: true` 的对象，读回时归一为字符串。禁用项仍占用配置名额，重新启用无需重填。
只支持字符串映射的旧版本无法读取禁用项。共享数据库的实例全部升级后再禁用映射，回滚前先重新启用或删除禁用项
单账号更新和批量更新省略或传 `null` 时保留设置，传对象时完整替换，传 `{}` 时清空。
导入、重新授权和凭据刷新保留已有映射，新账号默认无映射

每个账号最多 256 对，每个 ID 最多 256 字节；区分大小写，拒绝空值、首尾空白、控制字符、
`__` 前缀及 `*` 通配符。可手动填写目录未返回的 ID，保存不验证上游调用权限

文本生成按以下顺序解析，包括 Responses HTTP、WebSocket 和 Chat Completions：

1. 精确匹配该账号对本次路由请求模型已启用的配置，禁用项视为未命中。目标直接作为最终上游 ID，不继续解释其他映射
2. 未命中时沿用全局映射的有界别名链
3. 均未命中时保留请求模型名

命中账号映射时，`modelAccess` 检查左侧请求模型，右侧目标无需再次加入已选择模型。
例如仅选中 `0001` 并配置 `0001 → 0002` 时，请求 `0001` 可发送为 `0002`，直接请求未选中的 `0002` 仍被拒绝。
账号仍属于原 Provider，映射目标须满足该 Provider 的路由资格、能力、上游权限、额度和租约约束；
目录资格及精确白名单例外遵循[账号模型限制](#账号模型限制)。
重试和保底按新账号的有效目标重新选号及构造请求，费用和 attempt 记录使用实际发送模型。
配置随请求快照冻结，原生增量续接因映射变更需要改变目标，或无法确认既有目标时，返回完整历史重放信号

普通目录按当前 Key 范围和模型来源展示账号别名；原生目录为同一公开名称选择稳定来源账号的完整目标对象，
不混拼多个目标的能力字段。目录不会保证所有映射目标具有相同能力，执行仍按实际目标验证。
Images、独立 Search、Live 和管理员连接测试不应用账号模型映射

### 独立代理管理 / Managed Proxies

所有端点要求管理员身份。代理自身的连接地址仅通过脱敏后的 `endpoint` 返回

| 方法 / Method | 路径 / Path | 请求 / Request | 结果 / Result |
| --- | --- | --- | --- |
| `GET` | `/api/admin/proxies` | `page`、`pageSize`（1-200）、`search`（名称） | `{ items, page }` |
| `GET` | `/api/admin/proxies/accounts` | `proxyId`、`page`、`pageSize`（1-200）、`search`（账号名称或邮箱） | `{ items, page }` |
| `POST` | `/api/admin/proxies/accounts/remove` | `{ proxyId, accountId }` | `{ configRevision }` |
| `POST` | `/api/admin/proxies/create` | `[{ name, proxyUrl, location?, autoLocation?, maxWebsocketConnections? }]` | 逐项结果数组，成功项的 `data` 为 `{ record, configRevision }` |
| `POST` | `/api/admin/proxies/update` | `{ id, revision, name, enabled?, proxyUrl?, location?, autoLocation?, maxWebsocketConnections? }` | `{ record, configRevision }` |
| `POST` | `/api/admin/proxies/probe` | `{ proxyUrl, detectLocation? }` | 测试未保存的地址，空字符串表示直连，返回连通性及可选位置结果，不创建代理 |
| `POST` | `/api/admin/proxies/probe/direct` | 无 | 解析网关服务器的直连出口位置，返回同一探测结果结构，不修改配置 |
| `GET` | `/api/admin/proxies/test-targets` | 无 | `{ revision, targets: [{ name, url }] }` |
| `POST` | `/api/admin/proxies/test-targets` | `{ revision, targets: [{ name, url }] }` | 更新后的配置，版本过期返回 409 |
| `POST` | `/api/admin/proxies/test` | `[{ id, revision, detectLocation? }]` | 逐项结果数组，成功项的 `data` 为最新代理记录 |
| `POST` | `/api/admin/proxies/delete` | `{ id, revision }` | `{ configRevision }` |

添加与测试统一接收 1–100 项数组，单条操作传一个元素，响应 `data` 按输入顺序返回等长数组。
每项为 `{ status: "succeeded", data }`、`{ status: "failed", httpStatus, code, message, data: null }`
或 `{ status: "skipped" }`。整个请求的 JSON、数组形状、数量或重复测试 ID 校验失败时返回 4xx，不执行任何项；
通过请求校验后返回 HTTP 200，各项独立提交，单项字段格式、名称或位置校验失败、重复 URL、版本冲突等只影响当前项。
遇到服务异常或结果不确定时停止派发后续项，已开始的测试等待结果，其余标记为 `skipped`。
调用方不能自动重试整批；请求中断时先刷新核对已保存项。测试每批最多并发两条，与单条探测共用四条并发上限；
调用方应按超时预算分组发送，请求中断不会回滚已提交项

`record` 包含 `id`、`name`、`enabled`、`endpoint`、`hasAuthentication`、`revision`、`accountCount`、`location`、
`autoLocation`、`detectedLocation`、`maxWebsocketConnections`、`lastTestAt`、
`lastTest: { success, latencyMs, exitIp, exitIpv4, exitIpv6, message, location, targetResults }`、`createdAt`、`updatedAt`。
未测试时 `lastTestAt` / `lastTest` 为 `null`。连通性失败返回 HTTP 200 和 `lastTest.success=false`；
记录版本过期、重复 URL 或代理正在用于账号导入时对应 409，并发测试满载对应 429；
添加和测试在各项的 `httpStatus` 返回这些状态，其他单项接口使用 HTTP 状态码

代理列表只返回关联账号数量。关联账号按需查询，每项包含 `id`、`name`、`email`、`provider`、`enabled`、
`authenticationKind`、`planType`、`planTypeDisplay` 和 `groups: [{ id, name, color, enabled }]`，
不返回账号凭据。默认每页 20 条，按名称、ID 稳定排序；搜索不区分大小写，匹配名称或邮箱的字面子串。
不存在的代理返回 404，未绑定账号或没有匹配结果时返回空页。数量与当前页对应同一查询快照

移除关联账号只清除指定账号的代理绑定与连接地址，使其改为直连，保留凭据、调度参数与分组。
若账号已不再绑定请求中的代理，则返回 409
删除代理会自动解除全部关联账号的代理绑定与连接地址，账号保留其余设置并改为直连。
旧插件归档引用随代理删除清空，不阻止原生账号解绑

`maxWebsocketConnections` 为此代理的 OpenAI Responses 上游 WS 连接上限，范围 0–4294967295，0 表示不限制。
创建时省略默认为 0，更新时省略或 `null` 保留原值。关联账号共享预算，修改后新请求使用新值，已存在的连接仍计数。
容量回收、等待及多实例边界见[部署说明](../deploy/README.md#公网访问)

更新省略 `proxyUrl` 保留认证；连接配置改变时清除测试结果并更新所有绑定账号。
测试结果只在请求中的版本仍匹配时保存

代理默认启用，更新 `enabled: false` 后保留配置、测试结果和账号绑定，关联账号的新请求改为直连，
不应用该代理的位置覆盖；重新启用后恢复原出口及位置规则。省略 `enabled` 保留当前状态。
禁用代理仍可执行连接测试，但不能以 ID 选择用于账号绑定、新的账号授权、导入

「代理管理 → 测试地址」的附加地址由所有已保存代理共用，最多 5 项。使用默认端口的公网 HTTPS URL，
可以填写路径，禁止认证信息、查询参数或片段。传入空数组清除附加地址。
每个测试请求读取一次配置；通过代理发起 GET，公网解析检查在网关执行，远端解析由所选代理负责，探测不跟随重定向。
未保存代理和网关直连探测只运行内置出口检测。

`targetResults` 按探测顺序包含 `{ target: { name, url }, builtIn, latencyMs, exitIp, statusCode, error }`，
与最近一次测试一起保存。内置探测记录出口 IP 或失败信息。附加地址有 HTTP 响应时记录状态码，连接失败时记录错误。
附加地址的结果与现有出口连通性判定独立。没有逐地址明细的旧记录返回空数组

`detectLocation: true` 在测试连接时解析出口位置；结果 `location.status` 为 `notRequested`、
`detected`、`failed` 或 `conflict`。`detected` 携带 `location`，`failed` 携带安全错误说明；
位置查询失败不等同于代理连接失败。管理端的解析按钮把成功结果填入自定义位置表单，保存后生效；
失败时保留已有输入，不自动启用持续跟随。
API 的 `autoLocation` 默认为 `false`；开启时使用已检测位置，测试连接会刷新检测结果。
`detectedLocation` 保存 `{ location, exitIpv4, exitIpv6, detectedAt }`，手动位置独立保留

`location` 为 `null` 或完整对象 `{ country, region, city, timezone }`。国家代码为两位大写 ASCII 字母；
地区、城市禁止控制字符，去除首尾空白后须为 1–128 个字符；时区必须是有效 IANA 名称，例如 `Asia/Tokyo`。
创建时省略或 `null` 表示继承全局；更新时省略表示保留，`null` 清除覆盖，完整对象替换覆盖。
只改位置不清空连通性测试结果，也不更改账号凭据版本

关联账号的 OpenAI/Codex Responses 请求（HTTP/SSE、WebSocket）优先使用代理位置，否则使用全局
运行设置中已开启的 `requestLocation`；两者均未开启时保留客户端原有位置和时区。全局覆盖按请求冻结，
新请求使用保存后的设置，无需重启；代理覆盖在每次执行时读取，
换号或换出口按该次选定账号解析。位置只影响客户端时间上下文的时区和 Web Search 的结构化位置，
不改变 epoch 时间戳、真实出口 IP、服务或管理端时区、数据驻留约束及 xAI 请求

时间上下文支持以下两种消息，文本块均为 `type: "input_text"`：

| 消息角色 | 完整 XML 根标签 | 内容分类 |
| --- | --- | --- |
| `user` | `environment_context` | `environments.environment_context` |
| `developer` | `codex_apps_client_time_context` | `additional_content.codex_apps_client_time_context` |

文本去除首尾空白后须由对应标签完整包围且为合法 XML，只替换根节点直属的 `timezone`。
`current_date` 保留客户端原值，不按请求时间刷新历史日期，也不根据仅有的日期推算目标时区日期。
有 `internal_chat_message_metadata_passthrough.content_item_kinds` 数组时，文本块的对应分类须匹配上表；
没有分类时，按消息角色和完整 XML 识别。
显式标为 `user.text` 或其他分类的内容、普通聊天中引用的示例、工具结果及无法解析的上下文保持原样。
客户端实际本机时区不受影响，工具读取本机时区后的输出仍可包含真实值；排查见
[时区与客户端环境信息](../deploy/README.md#时区与客户端环境信息)

测试经代理并发访问 IPv4 专用端点 `https://api.ipify.org?format=json` 与 IPv6 专用端点 `https://api6.ipify.org?format=json`，
分别验证并记录双栈出口（IPv4 与 IPv6 地址），在任一地址族可用时即判定连接成功。超时 15 秒，每进程最多同时测试 4 条。
解析位置时还会向 `https://ipwho.is/<出口 IP>` 查询地理位置，出口 IP 会发送给该第三方服务；
自定义位置和时区不改变这些探测请求
探测器复用 OpenAI 的证书信任配置：优先读取非空的 `CODEX_CA_CERTIFICATE`，
其次读取 `SSL_CERT_FILE`，并保留系统根证书；证书配置错误不会回退为不验证证书。
出口测试结果仅供诊断，不限制代理的选择和绑定；未测试或测试失败的代理仍可使用。
出口测试通过不表示 Provider 账号权限或额度可用；账号可用性使用账号连接测试。
导入请求可以携带顶层 `outboundProxyId`，在令牌交换前解析为默认出口；文件中显式的代理配置优先。
文件及 AT/RT 导入从凭据交换到落库期间保护所选代理；此时修改、删除或写入测试结果返回 409，
避免已轮换的凭据因代理状态变化而丢失。完成导入或请求取消后自动释放保护。
OAuth 等待回调期间不持有保护；提交仍拒绝已删除或连接配置改变的代理

### 账号连接测试 SSE

`GET /api/admin/accounts/connection-test` 固定探测请求指定的账号，不参与普通账号轮换。成功流沿用
`test_start`、`request`、`content`、`test_complete` 事件；失败事件为：

```json
{
  "type": "error",
  "source": "upstream",
  "gatewayErrorCode": "rate_limited",
  "sendState": "sent",
  "proxyHint": null,
  "error": "upstream unavailable",
  "providerErrorCode": "usage_exhausted",
  "providerErrorType": "invalid_request_error",
  "upstreamStatus": 429,
  "upstreamContentType": "application/json",
  "upstreamBody": "{\"error\":{...}}"
}
```

所有连接测试事件都包含服务端发出时的 `occurredAt`、完整 `occurredAtDisplay` 和短 `timeDisplay`。
浏览器本地取消或断网没有服务端发生时间，应保持事件顺序和状态，不伪造时间戳

- `source` 为 `gateway`、`provider` 或 `upstream`：分别表示尚未进入 Provider、Provider 本地且未发送、
  已发送/可能已发送或已经捕获到上游事实
- `gatewayErrorCode` 是 `GatewayErrorKind` 的稳定机器值，管理端据此生成中文摘要
- `proxyHint` 仅在 Provider 发送前失败且有代理诊断时返回：`invalid_configuration` 表示代理配置无效，
  `unreachable` 表示无法连接代理端点，`tunnel_failed` 表示代理隧道协商失败。
  `check_proxy` 表示本次使用代理且建连失败，不能据此判定故障在代理；无提示时为 `null`
- `sendState` 为 `not_sent`、`sent`、`ambiguous`，非 Provider 错误为 `null`
- `upstreamStatus` 可单独返回；`upstreamContentType` 和 `upstreamBody` 取自可展示的上游响应，缺失时为 `null`
- Antigravity 的 `providerErrorCode` 取 Google ErrorInfo 的 `reason`，`providerErrorType` 取 Google 的 `status`。
  `error` 优先使用可安全展示的上游消息，缺失时使用网关提示。连接测试省略 Google 验证链接

### 降智测试

从账号的「更多操作」提交测试，在「账号管理 → 降智测试」查看历史。提交成功后可关闭浏览器，网关在请求期限内继续执行。
同一账号同时执行一个测试，每个账号保留最近 10 条终态记录及其图片，
删除账号时一并清理。网关中断的在途测试到期后记为失败，重新发起需要管理员操作

在测试弹窗中填写提示词或修改内置题后，可用「保存为新题」保存题目名称、请求类型和提示词。自定义题仅保存在当前浏览器，可跨账号选用、更新或删除。保存题目不会发起测试，选题时仍需为当前账号选择模型

`kind` 为 `text`、`animation`（返回 SVG 等文本源码）或 `image`（原生生图）。
`modelId` 必须是发往上游的原始 ID。网关固定账号，跳过全局映射、账号映射、公开别名与普通账号轮换。
原生图片目前使用 OpenAI Provider 的 Images 能力，需要填写上游图片模型 ID。提示词上限为 32 KiB，
可保存的文本与图片分别最多 1 MiB 和 16 MiB

列表数据包含 `items` 与 `page`，记录的 `status` 为 `running`、`succeeded` 或 `failed`。
详情在摘要字段之外返回 `prompt`、`text`、`error`、`hasImage`。测试会消耗上游额度

### 后台导入任务

管理端通过后台任务导入账号，关闭页面不会取消执行。`submissionId` 为客户端生成的 UUID；同一管理员在任务记录
保留期间使用相同标识和相同输入重新提交，会返回已有任务，内容改变则返回 409。修改输入须使用新标识

每个任务接受 1–200 个 `items`，请求体上限为 4 MiB。每个条目遵循下节的 Provider 文档与设置合同，独立处理
并返回结果。批量 AT / RT 按非空输入顺序拆成单账号条目，因此可逐条统计；
管理端上传的 OpenAI JSON 文件按 `accounts` 数组拆成单账号条目，每项保留该账号引用的代理，
成功与失败分别记录；xAI 文档及直接调用导入 API 的多账号文档仍由 Provider 按自身语义处理。
管理端按条目数和请求体大小分批创建任务，同一输入重试时复用各批的提交标识，已创建任务不会重复执行。
一个未拆分的文档可导入多个账号，条目成功数与入库账号数可能不同

摘要字段为 `taskId`、`createdAt`、`finishedAt`（未结束为 null）、`stopRequested`、`total`、`counts`。
`counts` 包含 `pending`、`running`、`succeeded`、`failed`、`unknown`、`skipped` 和 `importedAccounts`。
详情追加 `items: [{ index, provider, status, accountIds, message }]`，`index` 从 1 开始；`status` 对应上述前六类状态。
列表返回 `{ items: [摘要] }`。结果未知时保留 `unknown`，先核对账号目录再决定是否重新导入；服务端不自动重试凭据交换。
停止请求可重复调用，已结束的任务保持原结果；未知、已过期或其他管理员的任务 ID 返回 404

所有后台导入共享 3 个执行槽位；
最多接受 8 个未结束任务、保留 100 个任务，达到上限返回 429。成功、失败或跳过后立即释放对应输入，
终态结果保留 1 小时后自动清理。服务重启会丢失任务与未执行输入，已提交的账号不受影响；
任务记录仍在保留期内时，可通过列表接口查询当前管理员的任务及进度

### 账号能力、导入与 OAuth

敏感账号导出要求所选全部账号属于支持导出的内置平台。不支持时整个请求在读取任何凭据前拒绝，不返回部分导出结果

账号列表及额度详情中的 `capabilities` 则针对当前账号，包含布尔字段 `quota`、`quotaRefresh`、`profile`、
`subscription`、`avatar`、`resetCredits` 和 `consumeResetCredit`，分别表示额度读取、额度刷新、资料、订阅、
头像、重置卡查询及消费能力。服务端结合 Provider 实现与账号认证类型生成，客户端据此显示
操作；只读与写入能力分别判断，不按 Provider 名称推测。
能力是查询时的投影，不能代替实际操作的权限校验，也不保证上游可用

导入的 `data` 必须是 JSON object，Admin API 请求上限为 64 MiB；Provider 可以收紧限制，
当前 xAI 导入上限为 16 MiB。内部 schema 由目标 Provider 独占解释：

- OpenAI 接受单账号 OAuth 或 API Key 文档、`accounts` 数组（最多 200 项）、CPR 账号 bundle 和含代理引用的 sub2api 导出
- OpenAI OAuth token 字段接受 `accessToken`、`refreshToken`、`idToken`，以及官方
  `auth.json` 中的 `access_token`、`refresh_token`、`id_token`，可以嵌套在 `tokens` 等账号 object 内；
  每项至少包含 AT 或 RT。仅含 `OPENAI_API_KEY` 的客户端代理配置不是 OAuth 账号导入材料；
  RT-only 会在导入时换取 AT，已知过期的 AT-only 会拒绝导入，其他 AT-only 不具备自动续期能力
- OpenAI 与 xAI 的账号条目接受 `outboundProxyUrl`；OpenAI 还会解析 sub2api 的 `proxy_key` 和顶层 `proxies`。
  代理在 token 刷新前绑定。缺失、重复、停用、带到期时间或配置回退策略的 sub2api 代理会拒绝导入
- xAI 从单账号 object 或 `accounts` 数组中提取 OAuth token 或标准 API Key；并发、优先级等字段不参与认证
- xAI 批量导入逐条独立校验：失败条目跳过并记录日志，不中断其余条目，仅当没有任何条目成功时整个导入才报错
- xAI API Key 仅支持 Responses 兼容上游，要求 `base_url`、`api_key`，并固定使用 HTTP/SSE
- OAuth 导入由目标 Provider 完成必要的 token exchange 或身份投影。API Key 导入校验凭据格式与地址，不调用 OAuth 或 ChatGPT 身份接口；可用性由模型目录和连接测试验证

API Key 账号使用以下独立凭据形态：

```json
{
  "provider": "openai",
  "data": {
    "authentication_kind": "api_key",
    "name": "团队上游",
    "base_url": "https://api.example.com/v1",
    "api_key": "<upstream-api-key>",
    "protocol": "responses",
    "transport": "http"
  }
}
```

`protocol` 支持 `responses` 和 `messages`，省略时为 `responses`，旧凭据保持 Responses 行为。
`base_url` 是 API 前缀，不自动补 `/v1`：Responses 追加 `responses`、`models` 等端点，
Messages 追加 `messages`、`models` 或 `messages/count_tokens`，官方示例为 `https://api.anthropic.com/v1`。
地址支持 HTTP(S)、内网 IP 与容器名，拒绝 URL 认证信息、查询串和 fragment；HTTP 仅用于可信网络。
Responses 使用 Bearer，传输默认 `http`，可选 `prefer_websocket`；Messages 使用 `x-api-key` 和
`anthropic-version: 2023-06-01`，仅支持 `http`（HTTP/SSE），不能与 `prefer_websocket` 组合。
两者均不携带 OAuth Cookie 或 ChatGPT 身份，目录按账号和凭据版本隔离，资格与能力规则见[模型目录](#模型目录)。
API Key 每次导入创建独立账号；更新已有账号使用 `/api/admin/accounts/update` 的 `connection` 字段。
导出会显式包含密钥，沿用敏感导出的确认合同

xAI API Key 使用相同的账号文档结构，将 `provider` 改为 `xai`。xAI 只接受 `protocol: "responses"`
和 `transport: "http"`，第三方上游需要提供标准 Bearer 认证、`GET {base_url}/models` 和
`POST {base_url}/responses`。

sub2api 的 `platform=openai`、`type=apikey` 使用 `credentials.base_url` / `credentials.api_key`；
导入时按其端点规则将服务根、版本前缀或完整 `/responses` 地址转换为 API 前缀，缺省地址为官方 `/v1`。
非空模型映射、请求头覆盖、其他协议和启用的 `extra.openai_*` 设置尚未适配，返回输入错误，需先移除并在本项目重新配置

API Key 账号与 OAuth 共用现有 Responses、Images 和 standalone Search 请求与响应链路，
包括 Responses Lite 和原生压缩协议的透传，实际支持情况由上游决定；不提供独立 compact 路由。
模型目录、连接测试和本地用量统计可用；OAuth 刷新/重新授权、ChatGPT 额度、个人资料、订阅和重置卡不适用。
客户端的 `image_generation` 和 `X-OpenAI-Actor-Authorization` 声明不改变账号的实际能力。
账号列表和详情的 API Key `usage` 汇总该账号创建后仍保留的本地请求记录，`windowLabelDisplay` 为 `通用额度`；
日志清理会影响累计范围，不代表上游余额。OAuth 账号仍按实际周/月额度窗口统计

批量导入 AT / RT 使用 `accounts` JSON 数组，最多 200 项，不接受纯文本 token 列表。例如：

```json
{
  "provider": "openai",
  "data": {
    "accounts": [
      { "accessToken": "eyJ..." },
      { "accessToken": "eyJ...", "refreshToken": "rt_...", "idToken": "eyJ..." }
    ]
  }
}
```

RT-only 使用同一形状，只提交 `refreshToken`。不得把真实 token 写入日志、issue、fixture 或文档

账号导入与首次 OAuth complete 可附带 `settings: { enabled, concurrencyLimit, weight, groupIds, notes?, modelAccess? }`。
提供 `settings` 时前四项均必填，`concurrencyLimit: null` 继承运行参数，否则为 1–4294967295 的整数；
`weight` 为 1–100，`groupIds` 为完整分组集合。设置应用于本次导入的全部账号，包括匹配到的已有账号，
与凭据在同一事务内提交；分组不存在时整次回滚。省略 `settings` 时新账号使用默认设置并保持未分组，
已有账号保留原有分组、权重与并发设置。可选 `notes` 与编辑备注使用相同的校验和清空语义，省略或 `null` 保留已有备注；
管理端新建表单留空时省略 `notes`。重新授权不接受 `settings`，凭据刷新保留账号设置

账号列表的每个 item 返回轻量 `groups: [{ id, name, enabled }]`

OpenAI 的 CPR 导出保持 OAuth 账号的既有 token 与过期时间字段。OpenAI 与 xAI 的 CPR 账号条目均包含
`modelAccess`，重新导入时恢复；导入 `settings.modelAccess` 显式提供时覆盖条目中的政策。
导入条目未提供 `modelAccess` 且 `settings` 未指定该字段时，新账号默认 `all`，已有账号保留原值；凭据刷新、重新授权和目录刷新均保留政策。
sub2api 的 `credentials.model_mapping` 不转换为本项目的账号模型限制

编辑 OpenAI 或 xAI API Key 账号时，在 `POST /api/admin/accounts/update` 的账号设置中附带 `connection`：

```json
{
  "accountId": "acct_...",
  "enabled": true,
  "concurrencyLimit": null,
  "weight": 1,
  "groupIds": [],
  "connection": {
    "baseUrl": "https://api.example.com/v1",
    "protocol": "messages",
    "transport": "http",
    "apiKey": "..."
  }
}
```

`connection.protocol` 支持 `responses`、`messages`，省略保留当前协议；Messages 仅支持 `connection.transport: http`。
Responses 的 `transport` 支持 `http`、`prefer_websocket`。省略 `connection` 时只更新账号设置；
xAI API Key 只接受 `protocol: responses` 和 `transport: http`。
省略 `connection.apiKey` 保留当前密钥，空字符串无效。
OpenAI OAuth 账号只接受 `connection: { transport }`，不接受 `protocol`、`baseUrl`、`apiKey` 或 OAuth token。
连接设置不能修改账号 ID、Provider 或认证类型，也不接受通用凭据文档。
凭据与设置在同一事务中保存，任一校验或持久化失败均不落库。
`GET /api/admin/accounts/detail` 对 API Key 账号额外返回 `credentialConfiguration: { base_url, protocol, transport }`；
OAuth 账号返回 `credentialConfiguration: { transport }`。响应不回显密钥或 token；不适用的账号省略该字段。
更新会推进凭据 revision 并失效目录与连接；旧版本会话不可静默续接到新上游

OAuth start 使用：

```json
{
  "provider": "openai",
  "name": "account name",
  "accountId": null
}
```

重新授权已有账号时，start 请求仍携带 `provider` 和展示用 `name`，只额外提供目标 `accountId`；
客户端不得提交 `credentialRevision`、旧 token 身份或其他并发控制字段。complete 请求也不重复提交
`accountId`，后端通过 `flowId` 中保存的目标绑定完成授权

OpenAI 重新授权按本次登录更新目标记录的上游用户、工作区、邮箱和套餐，保留本地名称、分组、代理、
普通／保底用途、模型映射及 `allowCredits`。缺少用户身份或与已有记录身份重复时不提交。
实际换号会清除旧身份的 Cookie、认证主体、额度耗尽事实和重置卡计划；存在未决自动消费时暂不能换号，
同身份重新授权不受此限制。本地账号 ID 及其会话／New API 绑定保留，旧身份的上游续接需提供完整输入重建

流程只允许发起它的管理员身份继续；尚未完成的流程过期后需重新发起。
账号提交成功后，`complete` 保留 24 小时的完成结果。同一管理员使用相同 `provider`、`flowId`
重试时返回原账号结果，不再执行授权或更新凭据；新提交的 `callbackUrl` 和 `settings` 不会再次应用

OpenAI 授权码交换与令牌刷新请求的连接超时为 30 秒，单次上游请求总超时为 60 秒

授权码交换使用表单提交。刷新请求的 `refresh_reason` 区分手动刷新及仅 RT 导入（`forced`）、临期续期（`proactive_expiry`）和认证拒绝后的恢复（`unauthorized_recovery`）

- 授权码交换未能建立连接时返回 `50301`，提示区分连接超时与其他连接失败
- 无法确认发送结果或未完整接收响应时返回 `50202`，应先核对账号状态，不立即重复提交授权码
- 代理出口探测成功不代表 OpenAI 授权端点可达

### OpenAI 身份、额度与状态

刷新接口返回 `refresh_token_expired`、`refresh_token_reused` 或 `refresh_token_invalidated` 时，需重新授权该账号。手动刷新和仅用刷新令牌同步导入返回 `40001`，保留已有凭据。后台续期将当前凭据标为过期并停止重试。其他 `401` 仍按退避策略重试，恢复期限为访问令牌到期后两小时

- OAuth 文件导入接受 camelCase 与 snake_case 的三个 token 字段，内部统一保存为
  `accessToken`、`refreshToken`、`idToken`，不接受含义模糊的 `token`。
  仅有 refresh token 时先换取 access token
- 普通 OAuth 的身份补全复用官方 `token_data.rs::parse_chatgpt_jwt_claims`：优先解析 `idToken`，缺失字段再由
  `accessToken` 补齐；`email` 优先 JWT 顶层值、其次 `https://api.openai.com/profile.email`，用户 ID
  优先 `chatgpt_user_id`、其次 `user_id`。该路径不调用 `whoami`，也不信任导入文档顶层的
  `userId/accountId`
- `at-` 开头的 Codex Personal Access Token（PAT）可直接粘贴到现有 **AT 导入** 入口，或使用
  `{"accessToken":"at-..."}` JSON；也接受官方 `auth.json` 的 `personal_access_token` 字段
  （兼容 `personalAccessToken`）。导入时向 OpenAI auth 的
  `/api/accounts/v1/user-auth-credential/whoami` 验证令牌，以响应中的用户 ID、账号 ID 和套餐建立身份，
  `email` 可缺失；不从导入文件的身份字段或附带的 ID token 回退补齐。验证失败不导入，接口区分提示
  PAT 格式无效、被上游拒绝、验证服务不可用和身份响应无效，不回显令牌或原始上游响应。
  PAT 不保存附带的 refresh token、ID token 或推测的过期时间，不参加 OAuth RT 刷新；
  失效后需取得新 PAT 再导入。FedRAMP 路由标记只取自验证结果，缺少该标记的 FedRAMP PAT 需重新导入
- 首次 OAuth 保留回调 `state`、PKCE 与官方 token exchange，并持久化 `idToken`、`accessToken`、
  `refreshToken`。刷新响应中的三个 token 字段均按官方语义独立轮换：返回新值时替换，省略时分别保留
  现值。重新授权也保留这些回调保护，并更新本次登录身份；授权响应省略 refresh token 时，
  仅同身份可沿用旧值，实际换号不回退旧令牌。回调地址只承载 `code`/`state`，
  不以 host/path 形式作为拒绝条件
- OAuth 账号文件导入和 OAuth complete（包括重新授权）在 credential 提交后后台尝试一次额度观测，不等待
  观测完成才返回成功。观测失败只记录告警，不回滚已提交的账号；手工或后台 RT 刷新只更新 token，
  不隐式等同于手工额度刷新，也不更新既有账号资料或 OAuth principal。xAI 导入与 OAuth complete
  使用相同的提交后观察流程
- OAuth pending flow 先取得带过期时间的独占 claim，只有账号事务提交成功后才消费。失败会释放 claim，
  但上游 authorization code 本身通常只能交换一次；已完成过 token exchange 时应重新创建 OAuth flow
- `GET /accounts/quota` 只读取最后一次落库快照；`POST /accounts/quota/refresh` 才访问上游。access token
  已过期时，额度刷新要求先走 credential 刷新或重新授权，不会拿过期 token 探测额度
- OpenAI 账号额度耗尽后，手动或后台刷新确认套餐变更时，若上游明确返回 `allowed=true`，且至少返回一个通用窗口、所有返回的通用窗口都有使用率且未触顶，即可解除旧套餐限制，无需等待旧窗口重置。套餐别名、同一套餐泛称与细分名称切换、无法识别套餐均不能证明变更；仅更新套餐但缺少用量时不提前解除限制，后续刷新继续确认；新套餐也已耗尽时按新套餐窗口复核
- OpenAI 已耗尽账号首次可复核，在 `resetAt` 尚未到达或未知时按 30 分钟间隔兜底，也可发现
  官方提前重置。到达最早未恢复窗口的 `resetAt` 后，先等待 10 秒传播余量，再在下一轮后台检查
  复核；reset 后前 5 分钟最小查询间隔为 30 秒，之后仍耗尽则改为 5 分钟。正常账号有非零用量或触顶窗口时，仍在
  `resetAt + 2 分钟` 后复核，未更新则按 30 分钟间隔重试。后台每 30 秒检查条件，实际恢复时间还受
  排队、查询耗时和上游传播影响；查询失败也遵守间隔。未确认套餐变更且无可用点数时，到期前仍按原窗口证据恢复；
  本次耗尽之后的已记录窗口 reset 全部到期后，新查询明确 `allowed=true` 可解除限制，即使用量仍为
  100%，换套餐后也适用此规则。未知 reset 或再次拒绝后残留的旧 reset 仍走原规则，不复用旧边界解封；时间到期本身不会
  解除限制，也不会将展示用量归零
- 账号 `enabled` 控制是否参与请求调度，不控制 OAuth 凭据续期。OpenAI 与 xAI 的停用账号仍按各自刷新
  策略维护 Token；刷新结果更新凭据状态，但不会启用调度。无 refresh token 或凭据已进入失效、无效、
  封禁状态的账号不参加后台自动续期
- `POST /accounts/recover` 对停用账号只将 `enabled` 改为 `true`，保留已有额度快照、凭据、错误和 Redis
  cooldown；启用后仍按这些事实投影状态，不会把已有错误或耗尽改成正常。对已启用账号则执行强制恢复：
  清除 Redis cooldown 和已保存的额度/错误，恢复为可调度 credential。两条路径均不访问上游；强制恢复
  不验证上游账号是否已经恢复，下一次真实请求仍可重新写入失败事实。两条路径都会清除目标账号的
  Provider 临时运行状态，包括 OpenAI 会话的 WebSocket 临时降级
- 成功额度观测会 revision-fenced 写入 quota；明确 `Allowed` 投影为 `normal`，明确耗尽投影为
  `quota_exhausted`。额度观测不会清除凭据过期、无效或封禁事实；这些事实统一投影为 `error`，并由
  `errorReason` 区分。OpenAI 额度查询收到 `401 token_revoked` 时，将所用版本的访问令牌标记为过期，
  仍有效的 refresh token 可用于续期。其他额度 401/403 保留原状态，refresh token 是否永久失效由 OAuth 续期结果判断
- xAI 额度百分比只读取 `creditUsagePercent`，缺失时保持未知，不由旧月额度与用量计算。
  预付余额保留上游账本符号，非零余额及剩余按量额度可独立证明可用；窗口已过期或缺少可用证据时，
  不凭旧快照恢复账号
- 正常 Responses 请求会解析上游响应的 rate-limit headers，合并进同一 quota 快照并同步状态。Free、
  K12 等套餐共用该状态机；套餐只参与账号展示和按套餐隔离的模型目录 cache，不存在 K12 专属额度路径
- 账号详情的 Token 统计、模型排行和列表 Token 汇总优先使用账号级周额度窗口，无可统计的周窗口时
  使用月额度窗口；xAI 无完整周/月窗口时使用独立的近 24 小时滚动统计，不依赖上游额度快照。
  `usage.windowLabelDisplay` 随选中窗口返回“周额度窗口”“月额度窗口”或“近 24 小时”。周/月查询边界
  严格为 `[resetAt - windowSeconds, resetAt)`，不是自然周/月或最近 7/30 天；额度刷新若返回了更早的
  重置时间，会按新边界重新聚合。本机请求按完成时间归入额度窗口，恰好在窗口结束时完成的请求计入下一窗口。
  没有边界完整、可归属到账号的周/月窗口时显示无数据，标签为
  “周/月额度窗口”，不回退到 5 小时限流窗口或历史累计。滚动日统计不参与周/月额度预测。
  金额原值保持完整精度，USD 展示值
  小于 1 美元时最多保留四位小数，其余保留两位

### 周/月额度预测

`GET /api/admin/accounts/quota-forecast?accountId=...` 使用管理员鉴权，每次查询返回独立的预测结果。
该接口不刷新上游额度；需要重新观测时，先调用 `POST /api/admin/accounts/quota/refresh`，再查询预测

响应 `data` 包含 `accountId`、`generatedAt` 和 `forecasts`（`weekly`、`monthly`）：

- `targetDays`、`extrapolated`：对应周期存在真实账号级窗口时采用实际时长；缺少对应窗口时，使用
  可统计的周/月窗口按 7/30 天折算，明确标记 `extrapolated: true`。不把短期限流或模型专属桶当作账号容量
- `estimatedTokens` / `estimatedUsd` 及对应 `*Display`：本周期已记录用量加预计剩余量，
  公式为 `(本周期已记录用量 + 样本用量 × (100 - usedPercent) / sampledPercent) × 目标窗口秒数 / 源窗口秒数`。
  真实周期由上游额度重置边界定义，不按自然周/月累计；只有折算结果才乘以目标与源窗口的时长比
- `source`：源窗口名称 `label`、已用比例 `usedPercent` / `usedPercentDisplay`、
  额度观测时间 `observedAt` / `observedAtDisplay`、用于过期检查的 `resetAt`，以及本周期累计
  已记录的 `tokensDisplay` / `usdDisplay`。`source: null` 表示没有可选的源窗口。
  `observedAt` 表示额度观测时间，与本次查询的 `generatedAt` 不同
- `unavailableReason`：不能估算时的说明，正常为 `null`。有效进度少于 5 个百分点不预测；
  `lowSample` 表示有效进度不足 10 个百分点，或增量采样少于 2 个完整段，仅是质量提示，不承诺精度。
  `incompleteCost` / `incompleteTokens` 仅提示费用 / Token 记录存在缺口，不阻断已有数据的预测。
  Token 使用已记录的正数用量，费用使用已知的有效 USD 金额；对应数据完全缺失时该项为 `null`，
  两项均不可估算时才返回无可用数据的说明。明确记录的零 USD 仍可估算为零，未知费用不能当成零。
  不按请求数量补齐未知消耗；漏记、失败或缺少计量可能使估算偏低，不代表完整账单或真实剩余额度

`sampledPercent` 是公式中的有效额度进度（百分点），不是时间进度或响应字段

样本仅使用当前额度窗口内、账号加入后开始且截至观测时间已完整交付的请求，缓存命中不重复计入输入

重置或套餐变化后重新积累有效进度，中途加入的账号可在新基线后采样。疑似跨周期且仍待确认时，接口保留来源用量并暂停估算，详见[额度预测架构](architecture.md#额度预测)

预测不参与调度或账单结算，站外消耗、日志清理、异步延迟、未成功交付的上游消耗和模型组合变化均可能造成误差

等价 USD 费用不是订阅价格或额度承诺，30 天折算不是自然月额度，记录覆盖率也不代表预测准确率

### OpenAI 账号辅助请求

额度、资料、订阅和重置卡请求使用所选 Desktop 或 CLI 画像。认证头、账号 ID、安装身份和出口来自同一账号。
OAuth 或已验证的 PAT 声明 FedRAMP 时，账号请求和受保护的头像下载带上 `x-openai-fedramp: true`。
公共头像下载不携带账号凭据、Cookie 或路由标记。Responses API Key 按密钥类型选择 FedRAMP 路由

OAuth 账号的额度、个人资料、订阅与重置卡请求先使用 `openai.api.base_url`。自定义上游明确返回 HTTP 404 时，
仅回退一次到官方账号接口，沿用当前账号凭据与出站代理；其他状态码、解析错误或传输失败不触发回退。
部署者需允许账号请求访问官方端点；回退不绕过账号出站代理，也不保证官方可达。
回退后的响应或错误作为最终结果，不以原来的 404 覆盖。重置卡消费回退复用原始请求体和幂等键，
传输失败仍按消费结果不明确处理。API Key 账号不会因此获得 OAuth 账号能力，也不会改变推理请求的目标地址

### 账号个人信息

`GET /api/admin/accounts/personal-info?accountId=...` 需要管理员会话，提供 OpenAI/Codex OAuth 账号的个人信息。后端并发读取资料统计与订阅，
一次返回；每次请求均重新查询，不刷新 credential，不读取本地 usage/billing 记录，也不缓存或估算统计结果。
查询沿用上述 OpenAI 404 路由回退

响应 `data` 包含：

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `profile` | object 或 null | 官方个人资料、累计统计与活动洞察；查询失败为 null |
| `profileError` | string 或 null | 资料查询失败时的安全错误提示；成功为 null |
| `subscription` | object 或 null | 当前绑定账号的订阅周期；无可用周期或查询失败为 null |

两部分的查询结果独立：资料失败时仍返回可用订阅，订阅失败时仍返回资料。账号不存在、查询参数不合法或
无管理员会话时，仍返回标准错误；请求期间账号身份或 credential revision 改变时拒绝整份结果

#### 官方资料与累计统计

`profile` 包含：

- `displayName`、`username`、`imageUrl`：官方账号资料
- `summary`：累计文本 Token、单日峰值 Token、最长任务时长、当前连续天数和最长连续天数
- `dailyUsage`：按日期返回的 Token 活动
- `activityInsights`：快速模式占比、上游原样返回的推理强度及占比、Skill 探索/使用数、聊天总数，
  以及插件与 Skill 调用排行

官方未返回的字段保持 `null`，不使用本地数据补齐；`hasStatsError: true` 表示账号资料可用，但官方统计
部分不可用。access token 已过期或官方返回 401 时，通过 `profileError` 提示先刷新 credential 或重新授权

#### 订阅信息

OpenAI 使用当前凭据、绑定的上游账号 ID 和账号出站代理访问 `/backend-api/subscriptions?account_id=...`，
不枚举其他账号，不返回上游订阅 ID 或原始响应

`GET /api/admin/accounts/subscription?accountId=...` 可单独查询实时订阅与宽限期状态，不拉取个人资料。
可选 `expectedProxyId` 须匹配账号当前启用且绑定的出站代理 ID，否则在发向上游前返回冲突错误。
响应 `data` 为 `null`（同时缺失 `expiresAt` 与 `planType`，或未获得可用对象）或包含以下字段。
`GET /api/admin/accounts/personal-info` 中的 `subscription` 仅在存在 `expiresAt` 时返回同一对象结构

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `startsAt` / `startsAtDisplay` | RFC 3339 字符串、展示文本或 null | 上游本期开始时间 |
| `expiresAt` / `expiresAtDisplay` | RFC 3339 字符串、展示文本或 null | 上游本期结束时间，不代表自动续费账号最终失效 |
| `planType` | string 或 null | 上游返回的订阅套餐标识 |
| `isActive` | boolean 或 null | 上游报告的活跃状态；未知不推断为 false |
| `isDelinquent` | boolean 或 null | 上游报告的欠费/逾期状态；未知不推断为 false |
| `delinquentSince` / `delinquentSinceDisplay` | RFC 3339 字符串、展示文本或 null | 上游进入欠费状态的时间 |
| `graceEndsAt` / `graceEndsAtDisplay` | RFC 3339 字符串、展示文本或 null | 上游宽限期结束时间 |
| `willRenew` | boolean 或 null | 自动续费状态；未知不推断为 false |
| `billingPeriod` | string 或 null | 上游计费周期标识 |
| `billingCurrency` | string 或 null | 上游计费币种 |
| `observedAt` / `observedAtDisplay` | RFC 3339 字符串与展示文本 | 本次查询时间 |

订阅不写入额度快照或数据库，不参与账号状态或调度；OpenAI 查询含 404 回退共用最多 5 秒预算，响应最多 64 KiB。
上游失败、响应非 JSON 对象、非空 `account_id` 与绑定账号不一致时返回未知，不据此标记免费、过期或禁用；
发起前账号身份、代理绑定或 credential revision 变化时返回冲突拒绝，请求在途期间发生变化时丢弃结果并返回未知

### 主动额度重置卡

`GET /api/admin/accounts/reset-credits?accountId=...` 每次都查询对应 Provider，不用本地计划代替库存。
当前由 OpenAI Provider 为 OAuth 账号提供，账号视图分别以 `resetCredits` 和
`consumeResetCredit` 表示查询和消费能力

查询响应：

```json
{
  "availableCount": 1,
  "credits": [{
    "id": "credit_...",
    "status": "available",
    "title": "...",
    "expiresAt": "2026-08-31T12:00:00Z",
    "resetType": "..."
  }]
}
```

消费请求的 `redeemRequestId` 必须是小写、带连字符的 canonical UUIDv4；`creditId` 可省略，由上游选择
可用卡。一次请求发出后若传输结果不明确，重试必须复用完全相同的 `redeemRequestId`、`creditId` 和
账号。服务在单副本进程内按账号串行消费，并在 credential 需要刷新时以同一命令重试一次；它不会对不明
结果自动创建新消费

若服务无法确认不可逆消费是否完成，返回 HTTP `502` / 业务码 `50202`；客户端应先刷新卡片与额度状态，
并在确需重试时复用原 `redeemRequestId`。明确的上游 HTTP 拒绝仍使用 `50201`，不会误标为结果未知

```json
{
  "accountId": "acct_...",
  "creditId": "credit_...",
  "redeemRequestId": "8fbf302d-11df-4bd5-82e4-08e4b3df7874"
}
```

消费响应只返回上游结果 `code` 和可选 `credit`。消费端确认成功后应重新 GET 卡片列表，并显式调用
`POST /api/admin/accounts/quota/refresh` 回读上游额度；未提供 `quotaRefresh` 能力时不发起该查询。
不得因为消费成功直接改写本地 `resetAt` 或解除冻结。xAI 不支持该能力

消费期间账号身份或凭据版本变化时返回结果未知，不将旧结果套用到新绑定账号

自动使用通过 `/api/admin/accounts/reset-credits/automation` 按账号开启，默认关闭；账号本身停用时暂停执行。
GET 和 POST 均返回 `enabled`、`leadMinutes`、`nextDiscoveryAtDisplay`、`nextConsumeAtDisplay`、`lastResult`，
时间展示沿用部署时区，无计划时为 `null`

运行设置 `resetCreditLeadMinutes` 表示在重置卡到期前多少分钟尝试自动使用，默认 10，范围 1～1440 分钟，
对所有已开启自动使用的账号生效。例如卡片 20:00 到期，设置为 10 时在 19:50 左右错峰尝试，
实际消费仍须满足剩余周额度上限等条件；此时间不以账号套餐额度的恢复时间为参照

`resetCreditMaxWeeklyRemainingPercent` 是可选的全局剩余周额度上限，范围 0～100 的整数，默认 `null` 表示不限制。
设置后，每次新的自动消费前刷新账号周额度；剩余比例大于上限或无法确认周额度时，保留卡片并在到期前错峰重查，
等于上限时允许使用。仅采用账号级周窗口，不回退到短期、月度或模型专属额度；手动使用不受此上限影响

开启后在一分钟内错峰执行首次发现，此后按部署时区每天随机发现一次，普通发现失败也等待下一日。
已知且有明确到期时间的可用卡片在提前窗口内错峰执行，消费前重新查询；已在其他地方使用或已到期的卡片
会移出计划，查询失败不直接消费。上游返回 `already_redeemed` 后结束该次操作，不切换另一张卡重试。
无卡片 ID 或到期时间时不自动消费；每天发现一次可能错过两次发现之间发放并到期的卡片

自动消费确认后先保存结果再刷新周额度。若尚未确认恢复，即使用完最后一张卡或重启服务，仍按已保存的计划复查。
复查只查询额度，不重复消费卡片

`lastResult` 的 `pending` 表示消费结果待确认；重试沿用已持久化的幂等键，重启或关闭再开启也不换键。
`expired_unknown` 表示未确认操作的卡片已经到期，停止重试；`reset`、`already_redeemed` 表示对应终态，
`discovery_failed` 表示最近查询失败，`not_redeemed` 表示上游明确未完成消费。
`weekly_quota_above_threshold` 表示剩余周额度高于上限，`weekly_quota_unavailable` 表示暂时无法确认周额度；
`nothing_to_reset` 表示当前没有可重置窗口，这三种状态均保留卡片并稍后重查，其中 `nothing_to_reset` 的下一次消费使用新幂等键。
结果未知的未决操作继续使用原幂等键确认，不重新应用周额度上限；自动操作未决且对应卡片尚未到期时，手动消费返回 `409`

## 6. 账号分组

分组是 Provider-neutral 的账号集合；一个组可包含任意 Provider 账号，一个账号也可属于多个组。
分组详情和完整列表返回 `allowImageGeneration`。创建时省略默认为 `true`，更新时省略或 `null` 保留现值。
Client Key 任一绑定分组（包括已禁用分组）为 `false` 时，禁止生图；未绑定分组的 Key 允许生图。
限制覆盖 Images 生成与编辑，以及 Responses 中的原生 `image_generation` 工具声明或显式工具选择，
HTTP 返回 `403` 和 `image_generation_disabled`，WebSocket 每个 `response.create` 独立校验并返回对应错误事件。
普通图片输入和 Codex 被动声明的 `image_gen` namespace 不触发拒绝；实际 Images 调用仍受限制。
请求采用开始时冻结的权限，重试期间保持不变；attempt 中间件添加生图工具也会在发送前被策略拒绝

| 方法 | 路由 | 主要 query/body | 说明 |
| --- | --- | --- | --- |
| `GET` | `/api/admin/account-groups` | `page`、`pageSize`、`search`、`enabled` | 分页查询分组；返回账号可用性、并发槽位（Redis 不可用时 `usedSlots=null`）及成功请求 USD 用量 |
| `GET` | `/api/admin/account-groups/options` | `page`、`pageSize`、`search`、`enabled` | 分页查询分组选择项；item 仅返回 `id`、`name`、`color`、`enabled` |
| `POST` | `/api/admin/account-groups/create` | `{ name, description, color, allowImageGeneration? }` | 创建空分组；`color` 严格为 `#RRGGBBAA`，返回时统一大写 |
| `POST` | `/api/admin/account-groups/update` | `{ id, name, description, color, allowImageGeneration? }` | 更新分组信息和生图权限 |
| `POST` | `/api/admin/account-groups/enable` | `{ id }` | 启用 |
| `POST` | `/api/admin/account-groups/disable` | `{ id }` | 禁用；已绑定 Key 保持受限，不回退到全部账号 |
| `POST` | `/api/admin/account-groups/delete` | `{ id }` | 删除未被 Client Key 引用的组 |

两种列表数据均为 `{ items, page, configRevision }`。完整列表 item 返回 `memberCount`、按 Provider 聚合的
`providerCounts` 和 `clientKeyCount`。查询分组成员使用账号列表的 `groupId` 筛选，
不提供独立的分组成员路由；账号的 Provider 不代表整个分组的 Provider。
`capacity.totalSlots` 为 `number | null`：`null` 表示可用成员中存在继承无限并发的账号，`0` 表示没有可用槽位。
分组容量只统计普通池，`capacity.usedSlots` 返回其实际在途数；Redis 不可用时为 `null`

分组费用按当前组成员实际完成请求的费用汇总，不按 Client Key 绑定的分组分摊。
账号属于多个组时，各组均包含该账号的请求费用；调整账号分组后，留存窗口内费用随当前成员关系重新汇总

## 7. Client Key

| 方法 | 路由 | 主要 query/body | 说明 |
| --- | --- | --- | --- |
| `GET` | `/api/admin/client-keys` | `cursor`、`limit`、`search`、`sortBy`、`sortDirection` | 游标分页查询 |
| `POST` | `/api/admin/client-keys/create` | 创建字段 | 创建带账号范围的 Client Key |
| `GET` | `/api/admin/client-keys/reveal` | `id` | 显式读取完整明文 Key |
| `POST` | `/api/admin/client-keys/update` | 更新字段 | 原子更新名称、分组范围和限额 |
| `POST` | `/api/admin/client-keys/reset-budget` | `{ id, period }` | 管理员清零日／周已用金额；`period` 为 `daily`、`weekly` 或 `all` |
| `POST` | `/api/admin/client-keys/enable` | `{ id }` | 启用 |
| `POST` | `/api/admin/client-keys/disable` | `{ id }` | 禁用 |
| `POST` | `/api/admin/client-keys/delete` | `{ id }` | 删除 |

创建字段为 `name`、可选 `label`、`groupIds`、`maxConcurrency`、`requestsPerMinute`、可选
`dailyLimitUsd`、`weeklyLimitUsd`、`customKey`、`portableHistory`、`identityPolicy` 和 `providerRequestProfileOverrides`。更新请求携带 `id`，不接受 `customKey`。
`groupIds` 必须显式提交：空数组派生 `routingScope: "all"`，非空数组派生
`routingScope: "groups"`。响应同时返回分组引用 `groups`，以及从当前有效账号池派生、仅供展示的
`providerKinds`。创建和 reveal 响应会返回完整明文 Key，调用方
必须立即安全保存

`identityPolicy` 创建时省略为直连，更新时省略或 `null` 保留原值，列表与详情返回当前配置。
模式、来源与转发要求见[可信调用方身份](#可信调用方身份)

`portableHistory` 控制 OpenAI Provider 的跨渠道聊天兼容，创建时默认 `false`，更新时省略或 `null` 保留原值，列表与详情返回当前布尔值
开启时正常保留推理 ID、密文和原生续接，包括 `previous_response_id` 和上游支持的压缩历史，不根据换号或地址变化主动清理
上游明确拒绝输入且尚未交付有效输出时，HTTP/SSE 和 WebSocket 共用同账号兼容恢复流程，不消耗换号次数，也不重置其他恢复预算

- OAuth 与 API Key 收到结构化 `invalid_encrypted_content` 时，移除该输入中具有非空密文的 `reasoning` 整项，清除旧轮次路由状态
- OAuth 在 `store: false` 下收到 `404 invalid_request_error`，且上游明确指出 `input` 中某个未持久化的 ID 时，须先唯一匹配可独立回填的明文 `reasoning`。同账号重试时移除所有符合条件的内联推理项的 `id`，保留摘要及其余字段。各项须有 `summary` 数组、无密文且 `rs_` ID 唯一。后台请求、非生成请求、引用提示模板、启用出站中间件时跳过此恢复。隐私策略仅启用工作区附加信息（`turn_metadata`）步骤时允许恢复，重发时仍执行隐私处理；启用其他范围的步骤时跳过此恢复

首次恢复保留可见消息、消息阶段、工具调用及结果的顺序、ID 和正文。清除推理密文允许工具调用、结果或 `call_id` 缺失，明文 ID 恢复仍要求已知工具按顺序配对且 `call_id` 完整。遇到重复的待处理调用 ID 时不做这两种恢复

仅在清除推理密文后同账号再次明确拒绝历史输入时，允许最后重试一次。按错误类型仅移除最后一条可读用户消息之前的孤立工具结果、缺少结果的工具调用、缺失或为空 `call_id` 的工具项或被再次拒绝的加密压缩项；针对 `input[k].call_id` 的拒绝仅在该出站下标对应旧的缺失 `call_id` 工具项时触发清理。不会把工具结果改写成用户指令。出站中间件或可能改写输入的隐私策略会禁用这一步
可重放的流式元数据不阻止恢复，已交付不可重放事件、观察到执行副作用或发送结果不确定时停止恢复

恢复输入不能依赖 previous-response、conversation 或 item 引用，须具有可读消息内容
首次恢复保留压缩记录、业务密文及扩展项，由上游解释；未知条目本身不阻断恢复，也不代表网关已验证其依赖完整性
增量请求在实际遇到密文拒绝后投影 `previous_response_not_found`，请求客户端在当前会话重发完整历史，内部保留真实上游错误和发送事实
缺少历史依赖时保留上游拒绝，需要客户端补齐历史；网关不解密、拼接或保存整份聊天，也不能从孤立引用还原缺失内容

明文 ID 恢复成功完成后，缓存该次恢复实际移除的明文推理 ID 摘要；单批超出上限时仅缓存上游明确拒绝的 ID 摘要。无稳定会话身份时不缓存明文 ID。密文恢复产生有效输出或成功完成后记录排除项指纹，无会话时使用该调用方和目标内的独立无会话范围
两类记录分别按调用方、线程或会话、目标账号、凭据版本和端点隔离。后续自包含请求只移除精确命中的明文 ID 或旧密文项，新推理继续保留；相同 ID 搭配不同密文不视为同一项
末次恢复排除的旧项与推理密文共用指纹容量；仅在有稳定会话且旧项仍满足清理条件时复用，已恢复配对的工具记录原样保留
记录按会话亲和时长保留，最长 24 小时，匹配后续期，每个范围最多 4096 项
缓存读写各最多等待 100ms；记录过期、缓存故障或超限不阻断正常响应，也不退化为全量清理，后续请求可能再次经历拒绝与恢复
关闭开关停用自动恢复及旧项过滤，不启用每次清空推理的模式

`providerRequestProfileOverrides` 按 Provider ID 保存身份选择，列表返回同名对象。创建时各项为完整配置对象，
未提供的 Provider 跟随通用设置；更新时省略某项保留原值，设为 `null` 清除该项覆盖。最多 256 项，每项最多 64 KiB。
独立配置整体覆盖通用设置，不逐字段继承；OpenAI 支持 `{ "inherit": { "installationId": "<UUID>" } }` 固定安装 ID，
也支持 `{ "inherit": { "installationSeed": "<UUID>" } }` 按 Key 与账号稳定派生安装身份，两者均继续继承通用 UA。
完整 OpenAI 画像也可附加 `installationId` 或 `installationSeed`；Seed 生效时优先使用 Seed 派生值。
省略、`null` 或空字符串使用账号默认身份。固定值须为带连字符的 UUID，生成与清除均由管理员显式操作；修改安装身份后不复用旧 WS 握手。
管理端新建 API Key 默认生成并启用 Seed；编辑已有 Key 时保留当前安装身份模式，关闭 Seed 后才回到安装 ID 或账号默认身份。
本地调用方、续接与亲和隔离仍使用原始身份，固定安装 ID 或 Seed 均不放宽授权。目录与选择规则见 [Provider 客户端身份](#provider-客户端身份)

兼容字段 `openaiClientProfileOverride` 和 `xaiClientProfileOverride` 分别对应上述映射中的 `openai`、`xai`。
创建时省略或 `null` 表示无覆盖；更新时省略保留、`null` 清除。与通用字段同时提交时必须一致，否则拒绝整个请求；
响应中的兼容字段从同一映射派生，不是第二份配置

密钥列表的 `search` 仅匹配名称和标签，不匹配密钥值或可见前缀；搜索不区分大小写，使用字面量包含匹配，`%`、`_` 和 `\` 按普通字符处理。
创建和更新时去除名称首尾空白，并按忽略大小写、首尾空格的名称查重，重复返回 `409`。
更新排除当前记录，并发写入同样执行查重；失败不会留下审计或配置版本变更。
历史重名数据不自动改名，已有凭据继续有效；再次保存时需使用未被其他密钥占用的名称

`customKey` 仅用于创建：省略、`null` 或空字符串时继续自动生成；非空时按原值保存，不追加前缀、
不截断、不修剪空白，也不要求固定长度。Key 须为 HTTP Bearer 可传输的非空可见 ASCII 字符，
支持标点，空格、控制字符和非 ASCII 文本会返回 `400`。重复 Key 返回 `409`，包括并发创建时。
应用不另设 Key 长度上限；创建请求和 `Authorization` 头仍受 Web 服务器及反向代理的通用大小限制。
更新接口不接受 `customKey`，防止修改策略时意外替换正在使用的凭据。
列表仅展示最多前 10 个字符，且至少隐藏一半字符；单字符 Key 的可见前缀为空。
完整值仍只通过创建和显式 reveal 返回，不进入普通 Debug 或审计

自定义 Key 创建示例：

```json
{
  "name": "迁入的客户端",
  "customKey": "legacy-platform-key/example+=",
  "groupIds": [],
  "maxConcurrency": 2,
  "requestsPerMinute": 0
}
```

自定义 Key 的分组权限、日／周限额和并发规则按本平台配置执行，不导入其他平台的历史用量

金额字段为非负十进制字符串，最多 10 位整数与 10 位小数，`"0"` 表示不限额。
创建时省略金额字段默认为零；更新时省略或 `null` 保留当前值，修改限额不会清空已用金额。
`maxConcurrency` 限制同一 Key 的执行中请求数，`requestsPerMinute` 限制同一 Key 在最近 60 秒内成功准入的请求数。API 接受非负 64 位有符号整数，零表示不限。管理端表单的上限为 JavaScript 的 `Number.MAX_SAFE_INTEGER`

列表返回 `dailyLimitUsd`、`weeklyLimitUsd`、`dailyUsedUsd`、`weeklyUsedUsd`（均为字符串）、
`dailyResetsAt`、`weeklyResetsAt`（RFC3339 或 `null`）。
记账和限额比较保留完整精度。
日窗口按部署时区的下一自然日边界重置；周窗口从首次准入当天日界起持续七个本地日历日，到期后在下一次使用时重新开启。
切换部署时区不修改已打开窗口的起止点或金额，到期后续接窗口不与旧窗口重叠。
手动重置清零所选周期的已用金额并清除到期时间，保留限额上限和历史费用，返回 `{ id }`。
所选窗口的重置时间返回 `null`，下次使用时按新建 Key 的规则重新开启。重置前完成但延迟结算的费用不再计入所选周期，也不会开启窗口；
重置后完成的请求继续计费，包括重置时仍在进行的请求。操作保留管理员审计，不改变账号上游额度。
费用按请求完成时间归属窗口。并发按同一 Key 的执行中请求累计，包含 SSE 与每个 WebSocket
`response.create`；空闲连接不占名额，内部重试不重复占用。
修改 Key 策略对既有 WebSocket 连接的下一次请求同样生效，已开始的请求保持原有快照

运行设置可以分别启用 Key 与账号的有界排队。Key 并发满时按 Key 等待；OpenAI 优先亲和下会话请求优先主账号，
繁忙时先按调度策略选择可用账号，临时分流不改写会话绑定；没有可立即使用的账号时才按配置排队。严格亲和下已有绑定的后代线程只等待当前会话账号，
根线程迁移后跟随新账号。子线程因绑定账号的模型权限受限而等待换号时，`concurrency_queue_timeout` 的响应消息会指出模型限制。
绑定缺失时，任何有可靠会话身份的请求都可按调度策略原子首绑，后续请求沿用该绑定

严格亲和下的后代线程始终启用账号排队，沿用 `concurrencyWaitTimeoutSeconds` 和请求截止时间；
`maxWaitingPerAccount` 为 0 时使用每队列 1,000 人上限，否则沿用配置的上限。
可识别来源的 Search、Images、Live 创建请求共用会话绑定。主账号缺少生图资格时，后代可按 [Images 请求](#images-请求) 规则借号。
身份与轮次关联见[会话绑定](architecture.md#6-路由账号范围与-continuation)。
普通请求关闭账号排队且没有可用容量时返回 `503` / `account_capacity_unavailable`，
与无候选账号的 `no_available_provider` 区分；排队不绕过账号范围、模型权限、RPM 或金额限额

OpenAI 会话因之前的上游 `cyber_policy` 拒绝而排除全部可选账号时，选号失败返回 `400` / `cyber_policy`，
提示停止反复重试该会话，不代表账号被封或服务整体不可用；固定账号请求只判断其绑定范围。
该本地失败禁止自动重放；会话排除期限为一小时，严格亲和后代线程仍按上述规则等待。
同次请求换号耗尽时保留已收到的原始上游错误；后续请求没有上游失败可交付时才使用上述本地提示。
已开始交付的请求沿用流内错误合同，不能再改变 HTTP 状态

xAI 由本地账号/模型冷却、无可选账号、并发容量不足及选号基础设施不可用引起的终态错误返回 `503`，
保留 `account_unavailable_error` 类型和各自的机器码；可用备用 Provider 仍按路由范围与换号预算尝试。
同次请求选号耗尽时保留最近一次上游失败，新的基础设施故障仍按自身原因报告

队列满返回 `429` / `concurrency_queue_full`，排队超时返回 `429` / `concurrency_queue_timeout`；
WebSocket 使用对应错误事件。等待期间不发送上游请求，取消后释放等待位置，排队重查不重复计入 RPM。
SSE 在 Key 准入完成并取得执行会话前不发送保活帧，此阶段保留 HTTP 错误状态；
取得会话后的账号等待受 SSE 保活覆盖，已开始交付的失败沿用流内错误合同

任一周期的已落库金额与当前进程已接管的待结算费用合计达到限额后拒绝新请求，已准入请求可完成并使金额超过阈值。
HTTP 返回 `429`，`error.code` 为 `key_daily_budget_exceeded` 或 `key_weekly_budget_exceeded`，
并附 `Retry-After`；WebSocket 每次 `response.create` 执行相同检查并返回协议错误事件。
只累计上游上报或按用量与模型价格计算出的 USD 费用；无法取得费用的尝试按零累计，
保留错误和用量诊断，不产生待核账记录或阻断。内部重试中已经取得的费用仍会累计。
预算检查超时、存储不可用或待结算队列无法接受新请求时返回 `503`、`key_budget_unavailable`

自动结算按网关请求 ID 幂等执行，响应交付不等待费用落库，额度查询中的已用金额在后台写入后可见。
账本独立于使用统计日志，删除 Key 保留预算窗口与费用事件，在途请求继续按原 Key ID 幂等结算，
已删除 Key 不允许新准入，同名新 Key 不继承其费用；不受 `usageRetentionDays` 影响

### 账号亲和管理

管理端 `/affinity` 按 New API Key 汇总已观测且未过期的会话数和绑定账号分布，不代表并发请求数。
可查看会话、调整单个会话的账号，或为整个 Key 指定账号、取消指定。请求记录按同一来源、用户和 Token 查询，不按最近请求或账号缩小范围。
身份来源与操作记录通过页面标签切换，页面不自动轮询。
概览请求明细可点击上游 Key 调整整个 Token 的指定账号，按记录的来源、用户、Token 和平台定位当前绑定，
不以历史请求 ID 或当时使用的账号限定范围；保存沿用预览、版本校验与操作记录恢复机制。
从 Key 或请求详情进入的筛选范围会保留，页面可返回全部绑定

活动列表只覆盖已观测且未过期的 OpenAI 绑定。永久绑定单独查询，不要求存在活动记录。xAI 的确定性选号不产生可管理的持久绑定。
[扩展头选号提示](#账号亲和与换号)产生的绑定计入会话数。New API 已识别 Token 在没有会话标识和提示时也可建立 Token 管理记录，记录本身不计入会话数，未知轮次不推测会话

| 方法 | 路径 | 作用 |
| --- | --- | --- |
| `GET` | `/api/admin/affinity/sessions` | 查询绑定类型与版本 |
| `GET` | `/api/admin/affinity/sources` | 查询稳定身份来源 |
| `POST` | `/api/admin/affinity/sources/save` | 保存 `{ id, name, enabled }`，`id` 为 UUID，改名保留原 ID |
| `GET` | `/api/admin/affinity/permanent` | 查询全部 New API Token 的永久绑定，返回 `items` |
| `POST` | `/api/admin/affinity/permanent` | 创建、修改或解除单个 Token 的永久绑定 |
| `GET` | `/api/admin/affinity/newapi-rule` | 查询全局默认及指定 Token 的持久覆盖 |
| `POST` | `/api/admin/affinity/newapi-rule` | 保存默认规则、保存 Token 覆盖或删除覆盖 |
| `POST` | `/api/admin/affinity/preview` | 冻结明确选择的绑定与版本，创建 15 分钟预览 |
| `POST` | `/api/admin/affinity/apply` | 提交 `{ operationId }`，逐项执行或恢复原操作结果 |
| `GET` | `/api/admin/affinity/operations` | 最近 50 条预览及逐项结果 |

永久绑定按 `identity` 中的 `sourceId`、`userId`、`tokenId` 精确匹配，同一用户的其他 Key 不受影响。列表项含 `identity`、`accountId`、`clientKeyId`、`accountName`、`accountEnabled`、`updatedAt` 和 `updatedAtDisplay`。删除目标账号后仍保留配置，名称为 `null`。启用状态不表示实时可用性

写入示例

```json
{
  "identity": {"sourceId":"b7bb7de9-7b06-4caa-8070-352af86a8a4a","userId":"1001","tokenId":"2056"},
  "clientKeyId":"key_example",
  "accountId":"acct_a",
  "expectedAccountId":null
}
```

- 新增时 `expectedAccountId` 为 `null`，修改或解除时填写当前固定账号 ID。目标已变更时刷新列表再操作
- 保存目标须提供关联来源的当前 `clientKeyId`，校验普通 OpenAI 账号及授权范围。轮换 CPR Key 不改变绑定身份，每次请求仍按实际 Key 校验权限
- 解除时 `accountId` 为 `null`，清除临时 Key 指定和本轮计数，恢复已保存的切换规则。永久绑定期间不可另行指定 Key 或会话账号，也不能修改该 Token 的切换规则

规则查询不带参数时返回全局默认；查询 Token 时同时提供 `sourceId`、`userId`、`tokenId`，响应包含 `default` 和可为空的 `overrideConfig`，不要求存在活动绑定。规则包含 `enabled`、`requestLimit`、`allowFailureFallback`、可为空的 `initialAccount` 和 `targetAccount`，默认关闭、阈值为 50、源账号为空；阈值须为正整数，启用须指定目标账号。`initialAccount` 省略或为 `null` 时不限制首次账号

写入使用 `{identity, clientKeyId, config}`：`identity` 为 `{sourceId,userId,tokenId}` 时写入 Token 覆盖，`config: null` 删除覆盖并恢复继承；`identity: null` 时写入全局默认且 `config` 不能为空。源账号和目标账号须为可调度的普通 OpenAI 账号，Token 指定任一账号时须提供当前 `clientKeyId`，账号须在该 Key 的范围内；运行时仍按当前 Key 权限和账号状态选择。Token 覆盖是完整规则，即使显式关闭也优先于全局默认。持久规则随配置修订发布，不随 Redis 绑定过期

绑定查询可组合 `bindingScope`（`token` / `session`）、`mode`（`direct` / `newApi`）、`sourceId`、`clientKeyId`、`userId`、`tokenId`、
`provider`、`accountId`、`reference`、`requestId`、`status`（`bound` / `pending` / `primary` / `spillover`）及 `cursor`。
`accountId` 筛选绑定记录的账号，`requestId` 筛选最近观测的请求。
Token 记录仅在 `manualTarget` 为 `true` 时将 `accountId` 解释为管理员指定的账号；缺省为 `false`，不能用该账号推断各会话的归属。
没有指定标记的既有记录按自动调度处理。若需让新会话继续优先使用特定账号，请为该 Key 重新指定。
`primary` / `spillover` 分别表示最近请求使用指定账号或其他账号，不表示当前健康状态。
每页最多扫描 200 个索引项，筛选后可能为空；
存在 `nextCursor` 时可继续翻页，不返回全局总数。`observation.bindingScope` 区分 Token 管理记录与会话绑定；
缺少该字段的既有观测按 `session` 解释，省略筛选时返回两类绑定。响应 `coverage: "observedOnly"`，索引或元数据明确缺失时返回 `503`。
列表项顶层可选 `tokenName` 仅用于展示；名称缺失或损坏不影响绑定查询，名称不写入操作预览快照

预览示例：

```json
{
  "operationId": "9bd88c29-d2e1-44fa-a46c-c8de30d6de61",
  "selection": [{"provider":"openai","reference":"<绑定不透明引用>","revision":"<32 位绑定版本>"}],
  "directive": {"action":"reassign"}
}
```

每次须显式选择 1～200 个绑定，不提供不受限的全用户清理。
`directive` 为 `{action:"clear"}`、`{action:"reassign"}` 或 `{action:"target",accountId:"..."}`。目标须属于当前 Key 的启用普通账号范围；模型、健康、容量和其他调度条件仍在实际请求时检查，预览不预留容量

- Token `target` 设置整个 Key 的账号偏好，`clear` 取消指定，不重分配已有会话。指定期间不可单独调整会话
- 会话 `target` 只调整选中的会话。`clear` 允许下次仍选原账号，`reassign` 在指令生效时排除原账号

预览不会修改绑定。执行按完整绑定和版本比较，结果以 `provider:reference` 为键，状态为
`applied`、`conflict`、`rejected` 或可重试的 `failed`。过期或冲突项不覆盖新状态，已执行项重试返回原结果。
Token 指定和取消在提交成功后更新管理记录，不批量改写会话。各会话在后续允许换号的新请求中独立应用，已准入请求继续完成。
New API 的单会话指令在安全新链取得租约并更新绑定后消耗，原生续接、重试、重放、恢复轮询、保底及严格后代跟随不消费。直连会话有待执行指令时，原生续接要求客户端提交完整历史开始新链

`auditRecorded:false` 表示审计尚未持久化，可使用同一 `operationId` 重试补写；补写依赖主动重试，没有后台自动对账。
Redis 操作回执保留 30 天；预览日志在到期 30 天后随新预览按批回收，独立管理审计遵守审计保留期。
亲和操作日志不随业务备份恢复。时间字段保留 UTC 原值，并返回部署时区的 `...AtDisplay` 显示值

## 8. 运行设置

| 方法 | 路由 | 说明 |
| --- | --- | --- |
| `GET` | `/api/admin/settings` | 读取运行设置 |
| `POST` | `/api/admin/settings/update` | 原子保存运行设置；身份配置按显式提供的 Provider 项更新 |
| `POST` | `/api/admin/settings/location/detect` | 无请求体，检测网关服务器直连出口的位置，不保存设置 |
| `POST` | `/api/admin/settings/privacy/preview` | 使用管理员提供的样本预览隐私规则，不保存设置或样本 |
| `POST` | `/api/admin/settings/prompt-rewrite/preview` | 提交 `{ rule, text }`，返回 `{ matched, output }`，预览不保存规则或样本 |
| `GET` | `/api/admin/settings/client-downloads/codex-desktop/windows` | 提取 Codex Desktop Windows 离线安装直链；`refresh=true` 强制刷新进程内短缓存 |
| `GET` | `/api/admin/settings/client-profiles/{provider}` | 读取 `openai` 或 `xai` 的可选配置和 `globalConfiguration` |
| `POST` | `/api/admin/settings/client-profiles/{provider}/preview` | `{ configuration }`，完整配置对象或 `null`（解析当前通用设置）；使用已加载版本与最近检查时间，不触发上游检查或保存 |
| `GET` | `/api/admin/settings/admin-api-key` | 只返回管理 API Key 是否存在 |
| `POST` | `/api/admin/settings/admin-api-key/delete` | 删除管理 API Key |
| `POST` | `/api/admin/settings/admin-api-key/regenerate` | 重新生成并一次性返回完整管理 API Key |

读取设置返回 `configRevision`。更新请求必须携带读取时的同一版本；版本比较、设置替换和审计在同一事务内完成。
并发修改导致版本过期时返回 `409`，不保存当前请求；读取最新设置并确认差异后再提交，不能静默重试覆盖。
成功响应返回新版本，后续请求使用发布后的快照

`openaiRequestSettings` 支持 `residency` 和 `accountRoutingOverride`，字段值为字符串或 `null`，`null` 表示省略请求头。
`openaiWebsocketPool` 支持 `maxAgeMs`、`maxConnecting`、`fastPathBudgetMs`、`idleTimeoutMs` 和 `streamIdleTimeoutMs`。
数值须为正整数，`fastPathBudgetMs` 限制建连连续无进展的等待时间，范围为 1–15000 毫秒，流式空闲超时可设 0 以使用默认值。
更新时省略整个对象会保留当前覆盖。提交对象会替换该组，省略的成员沿用启动配置，空对象恢复整组继承。读取返回已保存的覆盖值

位置检测返回 `status: detected` 与 `location`，双栈出口时区不一致时返回 `conflict`，
无法获取出口或位置时返回 `failed` 与 `message`。检测忽略进程代理环境变量，复用代理探测的超时与并发限制；
前端仅在成功时填入草稿，仍需保存设置才会生效

设置更新字段按用途分组如下：

| 用途 | 字段 |
| --- | --- |
| 并发控制版本 | `configRevision` |
| [客户端身份](#provider-客户端身份) | `providerRequestProfiles`、`openaiClientProfile`、`xaiClientProfile` |
| [请求位置](#请求位置) | `requestLocationEnabled`、`requestLocation` |
| OpenAI 路由与连接池 | `openaiRequestSettings`、`openaiWebsocketPool` |
| [隐私策略](#隐私策略) | `codexPrivacyPolicy` |
| [提示词改写](#提示词改写) | `promptRewriteRules` |
| 模型映射 | `modelMappings` |
| 凭据刷新 | `refreshMarginSeconds`、`refreshConcurrency` |
| [并发与排队](#并发与排队) | `maxConcurrentPerAccount`、`maxWaitingPerKey`、`maxWaitingPerAccount`、`openaiGuardianReservedConcurrency`、`concurrencyWaitTimeoutSeconds` |
| [上游重试等待](#容量拒绝与重试) | `maxRetryAfterSeconds`、`overloadWaitAction`、`overloadRetryDelaysSeconds` |
| [亲和与换号](#账号亲和与换号) | `openaiAccountAffinity`、`openaiSessionAffinityTtlHours`、`maxAccountRotations`、`recoveryAttempts`、`recoveryRotationAttempts`、`apiKeySessionResetRecovery` |
| [调度策略](#智能调度) | `rotationStrategy`、`smartScheduling`、`quotaResetWindowWeights` |
| [请求解压](#请求解压上限) | `responsesMaxDecompressedBodyBytes` |
| [客户端门禁](#1-鉴权与公共约定) | `minCodexDesktopVersion`、`minCodexCliVersion` |
| [历史保留](#历史保留) | `usageRetentionDays`、`opsEventRetentionDays`、`auditRetentionDays` |
| [账号错误保护](#账号错误保护) | `accountErrorProtection` |
| [账号预热](#账号预热) | `accountWarmupEnabled`、`accountWarmupCron`、`accountWarmupModel` |
| [主动额度重置卡](#主动额度重置卡) | `resetCreditLeadMinutes`、`resetCreditMaxWeeklyRemainingPercent` |

### 提示词改写

`promptRewriteRules` 是有序规则数组，默认空。更新设置时省略字段保留当前值，提交空数组清除全部规则。
每条规则包含 `name`、`providers`、`matchMode`、`pattern` 和 `replacement`。
`providers` 留空适用于所有 Provider，`matchMode` 支持 `prefix` 和 `regex`，两种方式均从文本开头匹配。
正则替换支持捕获组，空替换删除命中前缀，首条匹配规则生效

网关按本次尝试所选 Provider 处理请求的首条系统文本，支持 Responses、Chat Completions、Messages 和 GenAI 的相应字段。
支持的输入计数路径使用相同匹配规则。原生增量续接继续使用已有上下文

### 历史保留

`usageRetentionDays` 控制请求明细及其用量统计的保留天数，默认 31，支持 1～4294967295 的整数天数。
`opsEventRetentionDays` 与 `auditRetentionDays` 分别控制独立运维事件和管理审计，默认 30、90，均须为正整数

设置保存后由每小时运行的清理任务读取，按完成时间分批删除过期请求及关联事件，不删除运行中的请求。
缩短保留期后，已有过期数据逐批清理，清理结果不可恢复；Client Key 结算账本不受影响

统计在后台异步更新，清理期间可短暂包含已删除请求的统计贡献，投影完成后更新为剩余数据。
查询范围无需随保留期缩短，超出保留期的已清理数据不再计入结果

### 账号预热

定时账号预热默认关闭，`accountWarmupCron` 默认空字符串，使用部署时区中的五段 Cron：分钟、小时、日、月、星期。
多条表达式使用半角分号 `;` 分隔，单条配置直接兼容；任一规则命中后，同一分钟只领取并执行一次预热。
例如 `0 8 * * *` 表示每天 08:00，`*/30 8-18 * * MON-FRI` 表示工作日 08:00–18:59 内每半小时执行。
全部表达式与分隔符合计最多 255 字节，每条表达式禁止首尾空白和控制字符，不接受 `HH:MM` 时间列表、秒位、年份位或 `accountWarmupScheduleTime` 字段

关闭时允许空 Cron，非空表达式仍须有效；开启时必须提供有效 Cron 和明确的 `accountWarmupModel`，模型默认 `null`。
任务只读取已落库额度，不额外刷新额度；面向启用且凭据可用的 OpenAI OAuth 账号，跳过真实耗尽、本地额度暂停
及账号级周窗口触顶的账号。账号级短窗口已用比例大于 0 且距离重置超过 30 分钟时判为活跃并跳过，
0% 或缺少明确活跃证据时允许一次轻量预热，模型专属窗口不作为整个账号的暂停依据

不存在的本地时刻跳过，重复时刻只执行较早一次；执行进度跨重启保留，时钟回拨不补跑已领取时刻之前的时段。
预热使用全局客户端画像，`x-codex-installation-id` 请求头与 `client_metadata` 中的同名字段均使用该账号的持久化安装 ID。
只有收到响应成功终态才记为预热成功，HTTP 200 本身不代表成功；预热不计入客户端业务用量

### 请求位置

`requestLocationEnabled` 是必填布尔值，默认 `false`：关闭时不覆盖客户端原有位置和时区；开启时使用已保存的
`requestLocation`。关闭不会清空自定义值，代理自定义位置仍优先。
`requestLocation` 是必填的完整对象 `{ country, region, city, timezone }`，不接受 `null`；初始保存值为
`{ country: "US", region: "Ohio", city: "Piketon", timezone: "America/New_York" }`。
字段约束与[代理位置](#独立代理管理--managed-proxies)一致。全局自定义开启后，OpenAI Responses 使用全局位置，
关联代理配置了自定义位置时优先使用代理值。保存后通过现有配置发布机制对新请求生效，
已开始请求及其重试保持同一份全局值；普通文本、绝对时间戳和数据驻留要求不受影响

上游配置页可调用 `POST /api/admin/proxies/probe/direct` 解析服务器直连出口，复用代理的 IPv4 / IPv6
出口及位置校验规则。成功后填入四个位置字段并启用覆盖，点击“保存基础设置”后生效
位置查询失败或双栈时区冲突时保留原表单，允许手动填写

### 隐私策略

`codexPrivacyPolicy` 为必填对象，默认 `{ enabled: false, onError: "skip_rule", rules: [] }`。
只处理经网关发送的 OpenAI Responses HTTP／WebSocket 和独立 JSON 端点请求，不控制客户端直接发送的遥测。
规则按列表顺序执行，关闭策略或单条规则会保留配置。没有字段保护名单，认证、会话、工具等字段也可配置；改写后对上游行为的影响由配置者承担

每条规则包含唯一 `id`、`name`、`enabled` 和非空 `steps` 数组。步骤按顺序执行，后续步骤读取前序步骤的结果，
共享规则开关和执行结果。每个步骤包含 `scope`、`selector`、`action`、`pattern`、`replacement`、
`value`、`replaceAll`、`caseInsensitive`、`multiLine`。请求与返回均使用 `steps` 结构

作用范围如下：

| `scope` | 选择对象 |
| --- | --- |
| `turn_metadata` | 请求头、正文及 `client_metadata` 中的 turn metadata 对象，各副本独立处理 |
| `desktop_git_context` | 自动附加的 Desktop Git 上下文中解码后的 JSON 对象 |
| `environment_text` | 已识别的环境上下文或 Desktop 时间上下文文本，`selector` 为 `$` |
| `request_body` | 最终出站 JSON 正文 |
| `request_header` | 最终业务请求头，`selector` 直接填写头名称，重复头逐个处理 |

JSON 路径支持 `$`、`.成员`、`["带特殊字符的键"]`、`[索引]`、`.*` 和 `[*]`，不支持递归和过滤表达式。
缺少字段视为未命中；类型不符属于执行失败。`regex_replace` 替换字符串，`set_value` 保持原字段类型设置 JSON 值，
`rename_key` 替换所选对象的直接键名，重名时失败；`remove_field` 删除所选字段或数组项，不能删除作用范围根节点。
删除动作的 `pattern: null` 表示无条件删除，字符串模式表示只删除字符串值匹配的字段或数组项。
请求头规则生成的值必须是 ASCII 文本，以保持 HTTP 与 WebSocket opening 的一致性；metadata 范围会自动转义 Unicode

WebSocket 请求头在握手时发送。隐私规则改变握手头时，普通请求按对应连接身份选择连接，
处理结果稳定时可继续复用，不因每次执行删除动作而重连。
依赖原连接的精确续接保留原连接，规则变更不能撤回已有握手发送的值

例如，`turn_metadata` 范围的 `$.workspaces` 配合 `remove_field` 删除整个工作区映射；
`$.workspaces.*.associated_remote_urls.*` 配合 `remove_field` 和 `pattern: "private-org"` 只删除命中的远端；
`$.workspaces` 配合 `rename_key` 可改写工作区路径键名。环境文本替换必须保留 XML 包裹结构

管理端提供「统一工作区信息」预设，生成一条含多个步骤的规则，仅处理 turn metadata 的 `workspaces`：

- `/home/<用户名>`、`/Users/<用户名>` 及 Windows 用户目录中的用户名改为 `user`，保留其余目录结构和项目名
- Git 远端 URL 的账号或组织路径段改为 `alex`，保留协议、主机和仓库名，支持 HTTP(S)、SSH、Git 协议和 `git@host:owner/repo` 形式；多级命名空间及本地远端路径保持原值

提交、分支、工作区标识和会话关联信息保持原值。正文中的工作目录及其他执行路径也保持原值，
供客户端工具使用，仍可能包含真实用户名和项目名。安装身份由账号隔离逻辑处理，
UA、平台参数及自动 Git 上下文版本由 [OpenAI 上游客户端身份](#openai-上游客户端身份)管理。
预设和自定义规则使用同一编辑器，步骤均可增删、修改和排序；调整预设不覆盖已保存的规则

一条规则内的所有步骤和承载副本共同提交或回滚。已有多条规则不会自动合并或被覆盖。目标为 `null` 时仍遵循类型校验与失败策略，路径键重名时失败，不合并不同工作区

正则使用 Rust `regex` 语法，不支持前后顾或模式反向引用；替换内容支持 `${1}`、`${name}` 和字面量 `$$`。
`replaceAll` 控制首个或全部匹配，另支持忽略大小写和多行锚点。最多 32 条规则，所有规则合计最多 32 个处理步骤；路径最多 16 层、1024 字节，
模式与替换内容分别最多 4096 字节，固定值编码后最多 4096 字节。XML 上下文最多 10000 个节点，环境文本最多 64 层。
隐私规则不另设正文总大小限制。单个目标文本、正则替换结果和编码后的上下文各限 1 MiB，累计处理的输入文本限 16 MiB。
字段选择、目标处理和匹配等操作合计最多 10000 步。定位自动上下文时，跳过普通历史消息和图片不消耗步数。
执行检查点响应请求取消，步数超限报告「规则执行步数超限」，不以固定墙钟时长判定规则失败

执行失败时，`skip_rule` 撤销本条规则所有步骤在所有副本上的修改并继续，意味着本条脱敏未完成；
`reject_request` 阻止发送并返回 `400` / `privacy_policy_rejected`，提示隐私规则处理失败，
不因该错误自动重试或换号。设置保存时校验所有规则，包含未启用的规则

预览请求为 `{ policy, body, headers, turnMetadata }`，其中 `headers` 为头名称到字符串数组的映射，
`turnMetadata` 为编码后的 JSON 字符串或 `null`。正文最多 256 KiB，请求头与独立 metadata 合计最多 256 KiB。
响应返回处理后的三个承载值，以及 `outcomes: [{ ruleId, matches, status, reason }]`；
状态为 `disabled`、`unmatched`、`applied` 或 `skipped`，错误不回显请求内容或表达式

### 并发与排队

`maxConcurrentPerAccount` 是默认账号并发上限，初始值为 5，取值 0～4294967295；`0` 表示不限制。
账号的 `concurrencyLimit: null` 继承该默认值，单独设置的正数上限仍优先生效。
无限并发仍统计在途请求，并遵守账号可用性与 Client Key 限制

`maxWaitingPerKey` 与 `maxWaitingPerAccount` 是全局统一的普通排队容量，取值 0～1,000，默认 0（关闭）；
每个 Key、每个账号各自独立计数，没有单对象覆盖字段。执行并发为 5、最大排队数为 5 时，
该对象最多容纳 5 个执行请求与 5 个等待请求。Key 并发为 0（不限）时跳过 Key 排队。
OpenAI 严格亲和下后代线程的会话账号等待不随普通账号排队关闭，见 [Client Key 等待规则](#7-client-key)。
`concurrencyWaitTimeoutSeconds` 取值 1～120，默认 30，从首次入队开始计时，密钥与账号两层共享该等待时限；
切换账号或内部重试不重新计时。排队超时不用于中断已开始的上游生成。
设置更新请求须包含这三个字段，新请求使用更新后的快照

`openaiGuardianReservedConcurrency`（默认 0，取值 0～4,294,967,295）设置 Codex Guardian 自动审批的每账号独立并发，保存后对新请求生效。
Guardian 以 `subagent_kind` 或 `client_metadata.x-openai-subagent` 值 `guardian` 识别。取值 R 大于 0 时，
普通请求保留账号原上限 L，Guardian 单独计数并最多运行 R 个，两类请求互不占用名额，也不借用对方空位。
例如 L 为 10、R 为 3 时，可以同时运行 10 个普通请求和 3 个审批请求；普通并发不限时，审批仍受 R 限制。
设为 0 时关闭独立额度，Guardian 使用普通并发。开启账号排队后，审批请求单独按 FIFO 等待，
不受普通队列位置或单账号排队上限约束，仍受自身队列总等待容量与等待时限约束。
两类请求仍遵守账号可用性和 Client Key 限额。设置更新请求须包含该字段

### 账号亲和与换号

`openaiAccountAffinity` 控制 OpenAI 账号亲和，默认 `strict`（严格）：

- `relaxed`（宽松）：会话内请求直接按 `rotationStrategy` 选号，不优先主账号
- `preferred`（优先）：会话内所有可关联请求优先主账号，繁忙、限流冷却或不支持当前模型时临时分流并保留绑定；账号不可用或确认持续额度耗尽时，安全新链可迁移到可用普通账号
- `strict`（严格）：同一会话共用账号，后代请求等待当前账号并跟随根请求换号。主账号因本地额度上限暂停时，子线程等待额度恢复或根线程换号，超时返回 `concurrency_queue_timeout` 并说明原因

`preferred` 和 `strict` 下，OpenAI 原生 Responses 与 Chat Completions 普通生成请求优先使用 Codex 会话身份。缺少会话身份时，依次读取 `X-Session-ID` 和 `X-Conversation-ID`，跳过空值和纯空白值。同一调用方在两个接口使用相同头名和值时共用选号绑定，头名不同则分别绑定

扩展头按业务头透传，仅用于选号，不生成 `session-id`、`prompt_cache_key`、轮次关联或原生续接身份。`relaxed` 模式忽略这些选号提示。已指定必选账号或固定续接账号时，不读写扩展头对应的选号绑定

[永久绑定](#账号亲和管理)在三种模式下都优先于其他亲和规则，跨会话生效，不随观测记录到期，也不累计切换次数。固定账号并发满时按账号排队配置等待，未开启排队、队列已满或等待超时且请求仍有预算时允许分流。账号停用、额度耗尽、冷却、模型不支持或超出授权范围时，在合规候选中临时选号。恢复后下一次允许换号的请求优先使用固定账号，原生续接和严格后代仍遵守归属约束

未永久绑定的 New API 已识别 Token 在 `preferred` 与 `strict` 下按会话亲和。缺少会话身份且没有有效选号提示时按调度策略选号，不沿用其他会话的账号。
管理员指定账号优先于自动切换，自动切换优先于单会话调整和普通会话亲和。指定账号仅在安全新链上优先使用，不支持模型、繁忙或不可用时允许在授权范围内分流，不撤销指定

启用 [New API Token 切换规则](#账号亲和管理)后，以本轮首次绑定的账号判断是否符合源账号条件，源账号为空时任意首次账号均符合。符合时按 Token 跨会话累计成功准入的逻辑请求，同一请求的重试不重复计数；达到阈值后的下一个请求开始指定目标账号，后续请求持续使用该目标。
管理员停用目标账号调度时，普通新请求在当前 Key 授权范围内按常规策略选号。保留本轮计数和资格，重新启用调度后，符合切换条件的新请求恢复使用目标账号。
`allowFailureFallback` 省略或为 `false` 时，目标故障不自动改选。开启后，普通新链跳过错误保护中或等待保护探测的目标；遇到允许安全重放的服务故障或容量拒绝时，按初始账号与轮换预算在当前 Provider 的授权池内临时分流。初始尝试次数设为 1 时，首次失败即可换号。分流不迁移主绑定，目标恢复后新链重新优先使用目标。
同一客户端轮次已有失败标记时，仍抑制原账号重试，5 分钟内最多额外尝试一次换号。目标缺失、权限不足、已交付业务内容或发送结果不明时不放开目标限制。旧原生续接的 owner 与目标不同时要求客户端以完整历史开始新链。
首次资格判定锁定后，修改源账号在下一轮生效。阈值、目标和启停按当前配置生效。
管理端调整整个 Token 成功后，本轮停止计数和自动切换，单会话调整不暂停计数。Token 管理记录到期或丢失时，手动指定和本轮状态失效，下一轮沿用已保存的规则重新判定。缺少首次账号记录的既有活动绑定遇到带源账号条件的规则时等待下一轮。
规则关闭、切换前及 `relaxed` 模式沿用普通调度，包括允许的临时容量分流。挂起的管理指令仍按其原有优先级处理

安全新链指首次 attempt、无续接或重放、无固定账号且不要求跟随根线程的普通新请求。
优先模式下，所有候选均不可用时按原有错误或排队规则结束，不修改会话主绑定，也不替换请求模型。
主账号已删除、停用、封禁、凭据明确过期或无效、失去当前 Key 所有启用分组的授权或不再是普通账号时，下次安全新链可迁移到可用普通账号。
其他启用分组仍授权时保留绑定，单次请求过滤主账号只会临时分流。
确认有效额度耗尽且重置时间缺失，或重置时刻距当前时间超过请求冻结的排队等待时限时，也允许迁移；重置前后仍在该宽限内时只临时分流。
有效额度结合账号 `allowCredits` 与上游点数事实判断，额度未知、查询失败和单模型拒绝均不构成自动迁移依据。
迁移须先成功取得新账号租约，再复核旧账号当前事实并原子更新绑定。
`relaxed` 不使用或更新 Token 管理记录；直连及身份识别失败后的降级行为保持其会话规则

原生续写、replay owner、显式固定账号和严格模式后代跟随约束优先于 Token 偏好，原增量只能发往其 owner。
同账号重试、轮询和保底沿用已有预算及安全重放限制，不能用临时账号覆盖指定账号。
改绑 Token 不迁移旧响应或连接状态；跨渠道自包含历史继续遵守 [可移植历史](#7-client-key) 的密文恢复规则

原生续写的状态归属约束在三种模式下仍然生效

`openaiSessionAffinityTtlHours` 是 Token 管理记录、会话绑定及其关联的滑动保留时长，单位小时，默认 24，取值 1～720。
会话绑定在发送前成功准入时按请求冻结值续期。Token 管理记录由普通账号准入续期；恢复请求只续期无待执行指令的既有记录，保底账号不续期 Token 记录。
响应完成不回写或续期。调整时长不扫描已有 Redis 键，已有记录保留原到期时间，下一次符合续期条件的准入使用新值；
真正过期或丢失后按缺失绑定处理，存储读取错误不会被当作过期

`maxAccountRotations` 限制连接、传输、续接等恢复路径的普通换号次数，默认 3，取值 0～31。设为 0 时禁止消耗该预算的换号。
首次选号、同账号重试和选号时过滤不可用候选不计入换号次数。额度耗尽或上游明确当前账号不支持目标模型时，允许重选的请求也不扣次数。普通限流与临时容量不足不享受此豁免。
[业务恢复链](#容量拒绝与重试)独立使用 `recoveryAttempts` 和 `recoveryRotationAttempts`，不受该值限制。
总路由尝试仍最多 32 次，其他恢复占用路由次数时可提前结束普通阶段，为保底保留最后一次机会。
提高任何预算都不放宽安全重放或交付后的重试限制。
设置更新请求须包含账号亲和、亲和时长与其他恢复换号上限；未提供 `recoveryAttempts` 时使用默认值 4，
省略 `recoveryRotationAttempts` 或 `apiKeySessionResetRecovery` 时保留已有值。
`apiKeySessionResetRecovery` 默认 `false`，显式 `null` 按参数校验拒绝。
开启后，仅对 OpenAI API Key 账号生效：当上游返回 HTTP `409`（`code: "request_rejected"`、`type: "invalid_request_error"` 且错误消息指向会话不可用）或 `code: "first_output_attempt_ended"`（`type: "invalid_request_error"`）时，全量历史请求在当前账号递增会话代次并重新派生出站会话标识、清除旧 turn state 与加密推理项后静默重试 1 次，成功后在会话有效期内沿用新代次；增量续接请求则投影客户端完整重放信号，不跳过 `previous_response_id`。
常规会话重置不触发换号；首次重置后若上游再次返回会话不可用的 `request_rejected`，会作废该异常代次并记录待排除的旧加密推理项，在原账号用下一代次做最后 1 次尝试，末次仍明确拒绝该会话时继续作废该代次并结束本次请求。若命中 `first_output_attempt_ended` 且无法继续重放，会作废当前代次并记录待排除的旧加密推理项。账号「恢复状态」会清除该账号的进程内会话代次

同一开关还允许在 HTTP `409`、`type: "invalid_request_error"`、`code: "rebuild_outcome_unknown"` 时，作废异常代次并在原账号用新会话做最后 1 次尝试。可直接触发，也可接在一次常规会话重置之后；失败后不再重试或换号。仅适用于尚未向客户端交付业务事件、未观察到执行副作用且历史自包含的请求，单独的 SSE 注释心跳不阻止恢复。增量引用、后台任务、服务端工具、未知工具及命中出站插件的请求不参与末次重建。末次仍明确拒绝该会话时，下一轮跳过失效代次。上游可能已执行前一次请求，重试可能产生额外用量，不保证幂等

保存后对新请求生效，执行中请求及其重试沿用冻结值

### 请求解压上限

`responsesMaxDecompressedBodyBytes` 限制压缩 Responses HTTP 请求的解压输出，单位字节，默认 67108864（64 MiB）。
必须为正整数，且可表示为进程平台的 `isize`；管理端以整数 MiB 编辑

保存并发布成功后，新请求使用新值，在途请求继续使用冻结预算。
调高上限会增加大请求的内存占用，不代表扩大模型 Token 上限、响应缓冲或整个进程的内存预算

### 智能调度

`rotationStrategy` 可取 `smart`、`quota_reset_priority`、`round_robin`、`sticky`

`smartScheduling` 是必填的完整对象，仅在内置 `smart` 策略下生效，切换其他策略时仍保存其值：

```json
{
  "loadWeight": 1.0,
  "quotaWeight": 0.8,
  "healthWeight": 1.0,
  "latencyWeight": 0.5,
  "resetWeight": 0.0,
  "queueWeight": 0.0
}
```

六项系数分别调整负载、剩余额度、健康、首个有效输出延迟、额度重置和排队压力的评分偏好，范围 `0～10`、最多一位小数，
至少一项大于 `0`。`0` 仅关闭对应评分维度，不放宽账号资格、额度或并发限制；系数不表示流量百分比。
六项系数缺字段、`null`、未知字段及无效数值均返回 `422`，不写入配置。读取设置额外返回只读
`smartSchedulingDefaults`，内容为上述默认对象，用于恢复默认与自定义状态比较，不可提交到更新接口

`resetWeight` 越大越偏向即将重置额度的账号。省略可选 `resetWindowWeights` 或设为 `null` 时沿用最近有效重置时间及一小时半衰尺度，
读取、保存和备份仍省略该字段，保持旧配置的评分效果。显式设置该字段时，必须完整提供 `fiveHour`、`weekly`、`monthly` 三项系数，
每项范围同为 `0～10`、最多一位小数，例如 `{"fiveHour":1,"weekly":2,"monthly":0}`。
分窗口模式只使用 Provider 确认为账号通用的 5 小时、周、月窗口，以周期的七分之一为半衰尺度；同周期取最近有效重置，
缺失、未知或已过期窗口不加分，按全部已配置窗口系数归一化后乘以 `resetWeight`，避免少报窗口抬高得分。
窗口系数全为 `0` 时关闭重置得分且不扩大选号容差；删除该字段恢复旧模式，不改写其他调度策略
`queueWeight` 只在没有可立即使用的账号、需要选择等待队列时参与评分，越大越偏向等待人数少的账号。
设为 `0` 时沿用最短队列规则；启用后结合其余五项评分选择队列。队列人数限于当前进程，只有开启账号排队才会生效，
不影响已入队请求的位置、队内 FIFO、容量上限或等待超时。两项默认均为 `0`

`quota_reset_priority` 使用独立的 `quotaResetWindowWeights` 对象，包含 `fiveHour`、`weekly`、`monthly`，每项范围为 `0～10` 且最多一位小数。默认全为 `0`，按最早重置时间排序；任一项非零时按选中窗口的加权重置分严格排序，缺失或过期窗口不加分，同分依次比较并发占用、上次使用时间和账号 ID。读取响应提供只读的 `quotaResetWindowWeightsDefaults`。更新请求省略 `quotaResetWindowWeights` 时保留当前值；显式 `null`、缺项、未知字段或非法数值返回 `422`

没有可用亲和时，在最高可用权重层内按配置评分。原生续写账号绑定仍是硬约束。
配置随运行设置原子保存和发布，新请求使用新值，已开始请求及其重试沿用原快照，无需重启

### 模型定价

定价接口独立于运行设置的整体替换，仅允许管理员访问。改价影响本地估算费用与 Client Key 金额限额，
不改变上游报告金额、订阅账号实际扣额或历史费用。请求开始时冻结价格，内部重试沿用同一份配置

| 方法 | 路由 | 请求与返回 |
| --- | --- | --- |
| `GET` | `/api/admin/settings/pricing` | 返回 `{ defaults, synced, overrides, syncedAt }` |
| `POST` | `/api/admin/settings/pricing/update` | `{ provider, models, change }`，成功返回 `{ saved: true }` |
| `POST` | `/api/admin/settings/pricing/sync/preview` | 无 body；返回 `{ prices, skipped }`，不写入配置 |
| `POST` | `/api/admin/settings/pricing/sync` | `{ preview: { prices, skipped }, models: { openai: ["gpt-5.4"] } }`；成功返回 `{ saved: true }` |

价目使用 `Provider → 精确上游模型 ID → { multiplierBps, bands }` 的映射。优先级为人工覆盖、已同步价目、
内置价目；按档位合并，不从客户端模型别名或响应模型猜测价格。`syncedAt` 为 ISO 时间或 `null`。
每个档位包含四个非负十进制字符串：`input`、`output`、`cacheRead`、`cacheWrite`，单位 USD / 百万
Token，范围 0～1000000、最多四位小数。`"0"` 表示免费，缺少整个档位表示继承；不能只缺少部分单价

`bands` 可用键为 `standard`、`fast`、`ultrafast`、`flex`、`long_standard`、`long_fast`、`long_ultrafast`、`long_flex`、`image`。
OpenAI 长上下文为输入超过 272000 Token，xAI 为输入达到 200000 Token；仍按 Provider 支持的
模型与服务档位判断是否能估算。
`gpt-6.3-astra` 内置标准和 Fast（含 `priority`）的常规及长上下文价目。
OpenAI 内置 Ultrafast 价目覆盖 `gpt-6-astra`、`gpt-6.1-sol`、
`gpt-6.2-astra` 和 `gpt-6.2-sol`，按对应上下文标准价的 6 倍估算。
xAI 不接受 `flex`、`long_flex`、`ultrafast`、`long_ultrafast`、`image`。图像端点的 `standard`
用于文本输入，`image` 用于图像 Token；不能用文本输出单价替代图像输出单价。用量无法完整拆分时不估算

`multiplierBps` 为 0～1000000 的整数，10000 表示 1 倍、0 表示本地估算为零，最大 100 倍。
它作用于本地费用及对应明细，独立于服务档位；缺少计价依据的请求即使倍率为零仍然是费用未知

`provider` 为内置 `openai` 或 `xai`，对应价目由 `GET` 返回的 `defaults` 提供。
`models` 为 1～500 个模型 ID，每个 ID 为
1～128 字节且不含空白、控制字符。`change` 为以下形式之一：

- `{ "action": "replace", "pricing": { "multiplierBps": 12500, "bands": { ... } } }`：替换选中模型的人工
  配置，未提供档位重新继承来源；内置和同步均未登记的模型必须包含 `standard`
- `{ "action": "multiplier", "multiplierBps": 20000 }`：设置目标倍率，保留已有人工单价；重复提交不连续相乘
- `{ "action": "reset" }`：移除人工单价与倍率，恢复同步价或内置价；仅有人工价格的模型恢复为未配置
- `{ "action": "delete" }`：删除非内置模型的同步价目与人工配置；批量包含任何内置模型时整批返回 400，
  即使该内置模型已有人工覆盖也不能删除。删除不影响历史账单，之后可重新添加或选中同步导入

一批更新原子提交并写审计，不覆盖未选中的模型。未知字段、错误类型和非法价格字符串等 JSON 合同错误
返回 422；Provider、模型 ID、批量数量、倍率上限和不支持的档位等业务校验错误返回 400。
models.dev 同步只导入可表示为当前文本 Token 计价的 OpenAI/xAI 模型；不完整价格、其他输出模态及
不匹配的上下文梯度在 `skipped` 中返回 `provider/model`。确认会重新抓取价目；若与预览不同返回 400，
需重新预览。来源不可用返回 502，已有价目保持不变。`preview` 必须原样提交，`models` 按 Provider
指定 1～10000 个待同步模型；空选择或未登记的模型返回 400。同步只更新选中模型的来源层，未选中模型
及所有人工单价与倍率保持不变。选中的已同步模型若不再出现在来源价目中，则移除其来源层，恢复内置价格；
没有内置价目的模型变为未配置

### Provider 客户端身份

`providerRequestProfiles` 是按 Provider ID 索引的通用配置对象，最多 256 项、每项最多 64 KiB。
更新时省略某项保留原值，对象替换该项，`null` 删除显式选择并使用 Provider 默认值；不清除其他 Provider 的配置。
配置内容由对应 Provider 校验，不包含账号凭据。Key 可通过 `providerRequestProfileOverrides` 整体覆盖所属 Provider 的选择

`openaiClientProfile` 与 `xaiClientProfile` 是同一映射的兼容字段：省略保留，不能显式提交 `null`；
与通用字段同时提供时必须一致，否则整次更新拒绝。读取响应从映射派生这两个字段，不维护平行状态

全局或单个 Key 的预设可选择 `versionMode: "passthrough"`，此时省略固定版本字段及 `versionLag`。各平台只透传请求中已有的客户端标识，认证、Cookie 和安装身份仍由网关管理

| 平台 | 透传的客户端标识 |
| --- | --- |
| OpenAI | `User-Agent`、`originator`、`version` |
| xAI | `User-Agent`、`x-grok-client-identifier`、`x-grok-client-version`、`x-grok-client-mode` |
| Antigravity | `User-Agent`、`x-goog-api-client` |

直接读取 `openai` 或 `xai` 的选项与预览。OpenAI 选项返回六个 `presets` 与 `maxVersionLag`，xAI 返回 `defaults`；
响应均包含 `globalConfiguration`

### OpenAI 上游客户端身份

`openaiClientProfile` 保存通用选择，首次默认 `MacOS · Desktop · 自动最新`。
兼容字段的更新语义见上节。初始化不读取 YAML 身份字段。
该配置作用于 Client Key 的 OpenAI 模型请求与原生模型目录，适用于 HTTP/SSE、WebSocket、Images 和 Search。
没有 Client Key 的后台模型发现、目录导出、账号预热和管理端请求诊断使用全局选择，不读取单个 Key 的覆盖。
不改变 xAI、入站客户端版本门禁、账号认证或后台 Desktop 专属操作

自定义配置使用 `{ "mode": "custom", "userAgent": "完整 UA" }`。
已识别的 `Codex Desktop`、`codex-tui`、`codex_exec`、`codex_cli_rs` 前缀由后端解析 `originator` 和 Core `version`，
显式提供的配套字段必须与识别结果一致。未知前缀须另填 `originator` 和 `codexVersion`，这两个字段与 UA 一起发送。
UA 须为 1 至 4096 字节的单行可见 ASCII 文本，首尾不能含空白；`originator` 最多 128 字节，
`codexVersion` 最多 64 字节并须符合 SemVer。自定义配置不要求 Desktop 构建号，也不自动更新

没有 `mode` 字段的预设配置按以下合同解析，可选字段省略或 `null` 时使用所选预设参数：

| 字段 | 取值与语义 |
| --- | --- |
| `client` | 必填，`desktop` 或 `cli` |
| `platform` | 必填，`macos`、`linux` 或 `windows` |
| `versionMode` | 必填，`latest`、`fixed` 或 `passthrough` |
| `versionLag` | 仅 `latest` 可选的滞后数量，1～10 的整数；`fixed` 必须省略或为 `null` |
| `cliEntry` | CLI 可选 `tui` 或 `exec`，省略或 `null` 保留 Core 默认身份；Desktop 不接受此字段 |
| `originator`、`osType`、`osVersion`、`arch`、`terminal` | 可选自定义参数，非空、最多 128 字节；只接受可见 ASCII，不能包含括号、分号、反斜杠及首尾空白 |
| `codexVersion` | `fixed` 必填的 Core SemVer；`latest` 必须省略或为 `null` |
| `desktopVersion`、`desktopBuild` | 仅 Desktop 的 `fixed` 模式必填，分别为数字点分版本和数字构建号；CLI 不接受这些字段 |

```json
{ "client": "cli", "platform": "linux", "versionMode": "latest", "cliEntry": "tui", "osType": "Alpine Linux", "osVersion": "3.24.1", "terminal": "xterm-256color" }
```

TUI 默认标识为 `codex-tui`，Exec 为 `codex_exec`，入口后缀使用同一次解析的 Core 版本。
覆盖 `originator` 会更改 UA 产品名前缀和配套头，后缀仍表示所选入口。省略 `osType` 使用平台名称；
自定义运行环境在自动更新时保持不变。未指定 `cliEntry` 时使用 `codex_cli_rs` 默认值且不添加入口后缀

`terminal` 填写官方客户端的真实终端标记，如 `iTerm.app/3.5.0`、`vscode/1.99.0`、`Apple_Terminal`、
`Ghostty`、`WindowsTerminal`、`tmux-256color`、`xterm-256color`。省略时使用 `unknown`：
官方 Desktop 由 GUI 启动、无终端环境变量，其 UA 中的终端标记本就是 `unknown`，
因此 Desktop 预设保持默认即可；CLI 预设建议配置真实值，多 Key 可通过各自的画像覆盖差异化

`versionLag` 让 `latest` 模式跟随官方发布但滞后 N 个已观察版本采用，省略时采用最新版本。
档位基于网关观察到的发布序列解析：启动种子与历次检查的核验版本按时间倒序构成历史，
取第 N 项；序列不足时回退最旧已核验版本，不会因此解析失败。历史仅保留在进程内，
重启后从启动种子与制品缓存重新积累

六套预设均支持自动更新：macOS Desktop 支持 arm64，Windows/Linux Desktop 及三套 CLI 支持 arm64、x86_64。
预设接口的 `automaticAvailable`、`reason` 表示当前组合的可用性；自定义架构可能使自动解析不可用。
启动时及每轮检查完成后一小时检查官方稳定发布，失败保留同组合上次有效版本；固定值不受后台更新影响。
Desktop 的应用版本、Core 和构建号来自同一平台、架构的官方制品：macOS ZIP、Windows MSIX、Linux DEB。
Windows/Linux 通过 ETag 检查更新，未变化时复用已核验版本；CLI 依据官方 npm 稳定标签和对应平台依赖

预览返回 `configuration`、`source`（`global` / `override`）、`userAgent`、解析后的环境和版本字段，
以及 `versionSource`（`official` / `custom`）、`versionLag`、`verifiedAt`、`checkedAt`、`error`。
自定义预览中的 `recognized` 表示是否识别出配套请求头。
`verifiedAt` 只表示版本资料核验，不能代表自定义运行环境或 TLS 已核验；固定版本返回 `null`。
完整自定义配置不携带官方制品核验时间。

客户端画像配置控制应用层请求字段，不切换操作系统的 TLS 实现。默认 HTTP 使用 native TLS，
WebSocket 使用 rustls；配置自定义 CA 时 HTTP 也使用 rustls。TLS 指纹需按实际部署平台与传输路径核验。
未完成本次启动检查时 `checkedAt` 为 `null`。非法或当前不可用的选择返回 `400`，保存失败不提交其他修改

指定客户端身份时，Responses 将 HTTP 正文和 WebSocket 帧中已有的字符串 `client_metadata.originator` 同步为本次请求的 `originator`，包括预热和精确续接。透传时保留原值，字段缺失或值不是字符串时不改写

指定身份时，Responses 的自动 Desktop Git 上下文与请求头使用同一画像快照。已有 `appServerVersion` 同步为 Core 版本，
`appVersion` 同步为 Desktop 版本；CLI 或自定义 UA 未提供 Desktop 版本时使用 `null`。
只处理完整、可解析的自动上下文，保留 Git 状态、会话字段和普通对话，不补充缺少的版本字段。
上述同步不依赖隐私策略开关，显式隐私规则在其后执行，仍可覆盖最终字段

配置在请求开始时冻结，Provider 首次解析的版本用于该请求的全部重试与换号。
已建立 WebSocket 的精确续写沿用所属连接；新请求使用保存后的选择

### xAI 上游客户端身份

`xaiClientProfile` 保存 Grok CLI 的通用身份选择；首次使用内置 `grok-shell / headless / linux / x86_64`
并采用自动更新版本。初始化不读取 YAML 身份字段，数据库已有选择时不覆盖。
更新设置省略该字段保留现值，不能提交 `null`

| 字段 | 取值与语义 |
| --- | --- |
| `versionMode` | 必填，`latest`、`fixed` 或 `passthrough` |
| `clientVersion` | `fixed` 必填 SemVer，最多 64 字节；`latest` 必须省略或为 `null` |
| `clientIdentifier`、`clientMode`、`targetOs`、`targetArch` | 必填，各为 1～64 字节可见 ASCII，不含空白或控制字符 |

```json
{"versionMode":"latest","clientVersion":null,"clientIdentifier":"grok-shell","clientMode":"headless","targetOs":"linux","targetArch":"x86_64"}
```

配置作用于 Client Key 的 xAI 模型请求和压缩请求，影响 `x-grok-client-version`、`x-grok-client-identifier`、
`x-grok-client-mode` 与 User-Agent；OAuth、后台目录和额度查询使用 Provider 内置官方画像。
User-Agent 使用 `grok-shell/<版本> (<系统>; <架构>)`，其中 `arm64` 按官方规则展示为 `aarch64`。
`clientIdentifier` 只控制对应请求头，不替换 User-Agent 中的 `grok-shell` 产品名。
每个请求开始时解析并冻结身份，重试和换号沿用该身份；保存后新请求生效，密钥独立配置优先于通用设置

自动版本通过官方 npm 检查稳定版本，周期 24 小时；检查失败保留当前进程最近有效版本，重启以内置基线开始。
固定版本不受后台更新影响。预览返回配置、来源、最终身份字段、`userAgent`、`versionSource`、`verifiedAt`、
`checkedAt` 和 `error`；固定版本不附带官方核验时间。Dashboard 展示已保存的通用身份

### 账号错误保护

账号错误保护（`accountErrorProtection`）默认关闭，位于“系统设置 → 错误保护”。结构包含顶层开关 `enabled` 与策略组列表 `groups`，启用总开关时至少需要启用一个策略组。

每个策略组独立配置 `id`、`name`、`enabled`、`rules`、`threshold`、`windowSeconds`、`durationSeconds`、`probeEnabled` 与 `probeModel`：

- `rules`：每组 1～32 条规则，所有组总计最多 64 条；单条规则包含 1～8 个条件（且至少一个非 `provider` 条件），每个条件支持 1～16 个候选值；所有策略组、规则、候选值与探测模型文本合计不超过 64 KiB UTF-8
- `threshold`：组内规则命中的失败阈值，取值 1～1,000，默认 12；同一次失败在同组内只累计一次，跨组命中时各启用组独立累计
- `windowSeconds`：计数有效期，取值 60～3,600 秒，默认 600；每次匹配失败续期，普通请求成功清零未冻结计数
- `durationSeconds`：冷却时长，取值 300～604,800 秒，默认 7,200；同一次失败同时触发多个策略组时，取冷却时长更长者生效，相同时优先需要恢复探测的组，仍相同时按配置顺序优先
- `probeEnabled` 与 `probeModel`：控制冷却到期后是否需要探测成功再恢复，探测模型为空时选用账号首个可用模型；探测失败按冻结快照中的冷却时长顺延，停用总开关、对应策略组或关闭该组探测后，到期冻结直接恢复调度

最多配置 16 个策略组，读取旧版单策略 JSON 时会自动按兼容规则转换（空规则转为 `groups: []`，非空规则转为单个启用策略组）；保存始终写入 `groups` 结构

### 邮件告警

告警位于“系统设置 → 告警通知”，使用独立配置版本，不改变运行设置或请求路由快照
所有端点仅允许管理员访问，响应沿用管理接口信封及 `no-store`

| 方法与路径 | 作用 |
| --- | --- |
| `GET /api/admin/settings/alerts` | 读取规则和非秘密邮件配置 |
| `POST /api/admin/settings/alerts/update` | 使用 `revision` 替换告警配置 |
| `GET /api/admin/settings/alerts/status` | 当前评估状态、最近 10 条事件和最近 10 条收件人投递结果 |
| `GET /api/admin/settings/alerts/preview` | 按已保存规则只读预览当前失败率窗口，不改变告警状态 |
| `GET /api/admin/settings/alerts/quota-preview` | 按已保存阈值预览待提醒额度窗口，不发送邮件或消耗次数 |
| `POST /api/admin/settings/alerts/test` | 提交 `{ "revision": N }`，按已保存邮件配置排队发送测试邮件 |

失败率规则 `enabled` 默认关闭，`windowMinutes` 为 1～60（默认 5），`minimumRequests` 为 1～1,000,000（默认 20），
`failureThresholdPercent` 为 2～100（默认 20），`consecutiveEvaluations` 为 1～10（默认 2）。
`recoveryThresholdPercent` 默认 10，必须至少为 1 且小于触发阈值。`reminderMinutes` 为 `null` 或 5～1,440，
默认 30，`null` 关闭持续提醒；`recoveryNotification` 默认开启

每分钟检查一个滑动窗口，按完成时间统计原始模型请求终态，`failed` 与 `incomplete` 为分子，
`succeeded`、`failed` 与 `incomplete` 合计为分母。排除取消、运行中、预热和内部调用，仅计模型生成与图片生成操作。
同一请求的内部重试不重复计数，HTTP 200 不代表流式请求最终成功。请求记录为异步观测，可能延迟或丢失，
此指标不覆盖执行会话前的鉴权、解析、路由和准入拒绝，也不等同于全部 HTTP 接口错误率

连续满足触发阈值后创建一个告警事件，持续异常沿同一事件按提醒间隔通知，连续两次低于恢复阈值后恢复。
无请求、样本不足、查询失败或相邻检查间隔过长会中断连续计数，不据此关闭已有故障。
`evaluationStatus` 区分 `disabled`、`waiting`、`ready`、`insufficient_samples`、`unavailable`，
`stale` 表示最近检查已超过时效。修改失败率规则或邮件配置结束当前失败率事件并取消相应旧通知，不发送业务恢复邮件；仅修改额度规则不结束失败率事件

额度预警由 `quotaWarning` 独立控制，字段为 `enabled`、`shortTermThresholdPercent` 和 `weeklyThresholdPercent`。
默认关闭，两个阈值默认 80，允许 1～100 的整数；使用比例达到阈值即触发。旧配置缺少该对象时使用默认值，
旧更新请求省略该对象时保留已保存的额度规则，读取始终返回完整对象

额度任务每 10 分钟只读已有快照，覆盖已启用的 OpenAI OAuth 普通及保底账号，排除 API Key、关闭账号和模型专属额度桶。
窗口按 Provider 返回的实际时长识别 5 小时和周额度，不按 primary／secondary 槽位猜测。缺失比例、观测时间、
重置时间或重置已过期的窗口跳过，不发起额度刷新，也不保证发现网关外用量变化

每个账号每个窗口每周期仅生成一次通知，同轮所有待提醒项合并一封邮件，逐收件人投递；首次开启纳入已超阈值窗口。
周期去重记录跨重启、阈值调整和开关保留；只有越过上次周期边界的新观测且重置时间向后推进才重新计数，
比例波动或重置时间修正不单独产生新周期。额度预警没有持续或恢复通知，投递类型为 `quota_warning`。
入队失败不消耗次数，SMTP 重试沿同一投递记录进行；取消或投递最终失败不会自动重新生成本周期业务提醒

状态响应的 `quotaWarning` 包含 `checkedAtDisplay`、`stale`、`error`、`accounts`、`notifiedWindows`、
`pendingWindows`、`unavailableAccounts` 和 `unavailableWindows`；`pendingWindows` 是最近一轮入队的窗口数，
`notifiedWindows` 是该轮检查到的本周期已提醒窗口数。预览响应返回统计与待提醒项，包含账号标识、窗口标识、
使用比例、阈值、预计重置及观测时间，不返回原始额度文档或凭据

邮件配置包括 `smtpHost`、`smtpPort`、`smtpSecurity`（`tls` 或 `start_tls`）、`smtpUsername`、
`senderAddress`、`senderName` 和最多 10 个 `recipients`，两类规则共用。任一规则启用时必须具有完整投递配置。
读取只返回 `passwordConfigured`；更新中 `smtpPassword` 缺省表示保留，非空值表示替换，
`clearPassword: true` 表示清除，不能同时提交替换与清除。SMTP 密码不进入普通响应、Debug 或审计

测试每分钟最多一次，成功排队返回 HTTP 202，不表示邮件已经送达。投递结果按收件人独立记录，
`pending`、`sending`、`sent`、`failed`、`cancelled` 分别表示待发送、发送中、已发送、失败和取消。
每条投递最多尝试 3 次，失败后分别等待 60 秒与 300 秒；SMTP 发送不持有数据库事务或连接。
通知为尽力的至少一次尝试，发送成功而结果未能持久化时仍可能重复，已开始的投递不能因关闭配置而撤回

事件恢复后停止旧异常通知的后续尝试，在途发送成功仍记为已发送，失败则取消重试；
租约到期但结果未确认的旧异常通知也不再重新领取，测试邮件与恢复通知按原有投递策略处理

### Windows 客户端下载

Windows 离线包接口固定解析 Microsoft Store Product ID `9PLM9XGG6VKS` 的 Retail 包，不接受调用方提供
产品 ID、上游地址、ring 或文件名。后端只返回通过包名、架构、Microsoft CDN host/path、scheme 和失效
时间校验的 `x64` / `arm64` MSIX 直链，不代理安装包字节。Store 内容通道返回 HTTP/80 临时地址时保留
原始 scheme，不强制改写为该 host 不保证支持的 HTTPS。动态链接不足 10 分钟即失效时不会下发；某个架构
解析失败时只将该架构降级到 OpenAI 官方 HTTPS 稳定 MSIX，并通过 `warning` 说明。Store 解析最多等待
30 秒，官方回退包通过最多 3 秒的 HEAD 请求补充大小，大小查询失败不影响下载地址。响应形状为：

```json
{
  "resolvedAt": "2026-09-01T06:30:00Z",
  "cached": false,
  "warning": null,
  "packages": [
    {
      "architecture": "x64",
      "source": "microsoft_store",
      "version": "26.825.6671.0",
      "fileName": "OpenAI.Codex_26.825.6671.0_x64__2p2nqsd0c76g0.msix",
      "sizeBytes": 780402688,
      "downloadUrl": "http://dl.delivery.mp.microsoft.com/filestreamingservice/files/...",
      "expiresAt": "2026-09-01T07:30:00Z"
    }
  ]
}
```

`source` 为 `microsoft_store` 或 `official_openai`。Store 的四段 package version 只用于下载展示，不参与
Desktop 三段 SemVer 门禁，也不会自动回写最低版本设置。门禁规则见
[鉴权与公共约定](#1-鉴权与公共约定)，解析器职责见 [架构文档](architecture.md#11-生命周期安全与恢复)

## 9. 备份

全部备份端点位于 `/api/admin/settings/backups/*`，使用管理接口响应信封，字段为 camelCase，响应带 `Cache-Control: no-store`

归档为 `.sql.gz` 业务备份，包含账号、Key、设置、已用额度、已发布用量汇总及保留的历史插件归档，不包含请求明细与诊断/审计日志。
汇总范围和离线恢复限制见 [备份内容与限制](../deploy/README.md#备份内容与限制)；没有在线恢复端点

统计重建或时间桶尚未发布完成时，任务以 `backup.analytics_not_ready` 失败；统计就绪后重新创建备份

| 方法 | 路由 | 请求 | 说明 |
| --- | --- | --- | --- |
| `GET` | `/api/admin/settings/backups` | 无 | 读取存储配置（含明文 Secret）、验证状态与调度配置 |
| `POST` | `/api/admin/settings/backups/storage/update` | S3 配置 | 更新存储配置；`secretAccessKey` 为空字符串会校验失败 |
| `POST` | `/api/admin/settings/backups/storage/test` | 无 | 测试已保存的存储配置（Put/Head/Get/Delete 探针） |
| `POST` | `/api/admin/settings/backups/schedule/update` | 调度配置 | 更新 Cron 与保留策略 |
| `GET` | `/api/admin/settings/backups/records` | 查询参数 | 分页查询备份记录 |
| `POST` | `/api/admin/settings/backups/create` | `{ expiresInDays? }` | 创建手动备份，返回 `202 Accepted`；`expiresInDays` 为过期天数（0 或缺省表示不过期） |
| `POST` | `/api/admin/settings/backups/download-url` | `{ backupId }` | 创建 5 分钟有效预签名下载地址（仅 completed） |
| `POST` | `/api/admin/settings/backups/delete` | `{ backupId }` | 请求删除（进入 `deleting`，由 Worker 收敛硬删除） |

读取设置响应（Secret 以明文返回）：

```text
storageRevision, endpoint, region, bucket, accessKeyId, secretAccessKey, prefix,
forcePathStyle, verified, scheduleEnabled, cronExpression,
retentionDays, retentionCount, nextRunAt, nextRunAtDisplay,
lastVerifiedAt, lastVerifiedAtDisplay, updatedAt, updatedAtDisplay
```

更新存储请求字段：

```text
endpoint, region, bucket, accessKeyId, secretAccessKey, prefix, forcePathStyle
```

`secretAccessKey` 为空字符串会校验失败；由于 GET 会回传已保存的明文 Secret，保存时始终整体提交当前值。已有备份记录时，endpoint/region/bucket/forcePathStyle 不允许变化（存储身份锁定，`409`）；只允许轮换凭据与修改 prefix

保存相同配置保留验证状态、定时计划及配置版本。存储配置实际变化时，会同时使验证失效、暂停定时计划并清空下次运行时间；连接测试通过后需重新启用计划

更新调度请求字段：

```text
scheduleEnabled, cronExpression, retentionDays, retentionCount
```

`cronExpression` 为 5 段格式，按部署 `host.timezone` 解释；不存在的本地时刻跳过，重复时刻只执行较早一次。
调度时区没有独立请求字段。`retentionDays`/`retentionCount` 为 0 表示禁用对应清理。启用计划前必须已保存完整存储配置且通过连接测试

记录列表查询参数：

```text
page, pageSize, status, trigger
```

`status` 可取 `queued/dumping/uploading/completed/failed/deleting`；`trigger` 可取 `manual/scheduled`。记录响应字段：

```text
id, triggerKind, status, scheduledAt, objectKey, sizeBytes, sha256, attemptCount,
errorCode, errorMessage, startedAt, completedAt, expiresAt, createdAt, updatedAt
```

记录中的时间点同时返回对应的 `*Display` 字段

`expiresAt` 在创建时确定：手动备份来自 `expiresInDays`，计划备份来自当时的
`retentionDays`；到期后由 Worker 进入删除流程

连接测试响应：

```text
{ ok, stage, code, message }
```

`stage` 为 `putObject/headObject/getObject/deleteObject`。探测成功后以 `storageRevision` CAS 写入 `lastVerifiedAt`；测试期间配置变化则丢弃结果

备份错误映射（`AdminErrorCode` 既有体系）：

| HTTP | 场景 |
| --- | --- |
| `400` | 配置、Cron 或状态参数无效 |
| `404` | 备份记录不存在 |
| `409` | 已有活跃任务、状态冲突或存储身份锁定 |
| `502` | S3 兼容服务返回无效或失败响应 |
| `503` | PostgreSQL、`pg_dump` 或对象存储暂不可用 |

审计动作：`backup.s3_config_updated`、`backup.s3_connection_tested`、`backup.schedule_updated`、`backup.created`、`backup.download_url_created`、`backup.delete_requested`。审计详情与记录表均不保存 Secret、数据库连接串或预签名 URL query

## 10. Dashboard、用量与错误

| 方法 | 路由 | 说明 |
| --- | --- | --- |
| `POST` | `/api/admin/queues` | 按账号或 Client Key ID 批量读取[实时队列](#实时队列)，只读 |
| `GET` | `/api/admin/dashboard/summary` | Dashboard 汇总；支持 `scope`、`kind` 与统一时间范围参数 |
| `GET` | `/api/admin/dashboard/trend` | Dashboard 趋势；`kind=usage\|latency\|errors` |
| `GET` | `/api/admin/usage/records` | 请求记录分页列表 |
| `GET` | `/api/admin/usage/records/detail` | 按 `id` 查询请求详情 |
| `GET` | `/api/admin/usage/records/summary` | 当前筛选条件的请求汇总 |
| `GET` | `/api/admin/usage/insights/overview` | 用量、成本与成功率洞察 |
| `GET` | `/api/admin/usage/insights/diagnostics` | 按维度聚合诊断 |
| `GET` | `/api/admin/operations/errors` | 运维错误分页列表 |
| `GET` | `/api/admin/diagnostics/export` | 按 `requestId` 或 `errorId` 下载诊断 ZIP 附件 |

### Dashboard 容量与账号用量

`/api/admin/dashboard/summary` 的 `scope` 决定查询与返回的模块，`analytics`、`asOf`、`asOfDisplay` 始终返回

| scope | 返回模块 |
| --- | --- |
| 省略或 `full` | 全部模块，含 `usageRecords` 最近请求 |
| `overview` | `healthTimeline` |
| `usage` | `cards`、`trend`、`accountUsage`、`poolSummary`、`capacityInfo`、`rotationStrategy`、`wireProfiles` |

只加载所选模块需要的事实，未选择的字段不返回；`usageRecords` 仅供完整范围使用，请求明细分页通过 `/api/admin/usage/records` 独立查询

Dashboard 的 `capacityInfo` 统计普通容量，不含独立审批池；`maxConcurrentPerAccount` 为默认账号并发上限，`0` 表示不限制。
`capacityInfo.totalSlots` 为 `number | null`；可用账号池含无限并发账号时为 `null`，此时 `availableSlots` 也为 `null`。
`usedSlots` 仍表示实际在途数，Redis 不可用时为 `null`；没有可用账号时 `totalSlots` 为 `0`

Dashboard 的 `accountUsage[]` 由后端提供 `usageWindow`、`metricLabel`、`metricValue`

`usageWindow` 复用账号额度窗口合同，缺失额度事实时为 `null`；窗口标签、百分比、触顶状态、重置时间
和本地用量由 Provider/Admin 投影。套餐缺失不表示免费套餐，显示时舍入的百分比不用于判断触顶

滚动窗口使用相应时间范围的本地用量，独立于 Dashboard 的今日统计范围

`kind=latency` 时，`/api/admin/dashboard/summary` 与 `/api/admin/dashboard/trend` 的 `trend.summary[]`（保留 `label`：`首字 P95`、`总耗时 P95`、`速率 P50`）按整个查询区间的有效样本计算，展示精度与响应性能卡片一致；折线各点 `points[]` 仍只统计对应时间桶内的样本

### 实时队列

`POST /api/admin/queues` 需要管理员会话，接收 JSON 对象且拒绝未知字段，响应携带 `Cache-Control: no-store`
可传 `accountIds`、`clientKeyIds` 中的一个或两个数组，合计 1 至 200 个 ID；响应的两个数组各自保持输入顺序与重复项，未查询的一侧为空数组

请求示例

```json
{"accountIds":["acct_example"],"clientKeyIds":["key_example"]}
```

响应的 `data` 示例

```json
{
  "accounts": [
    {
      "accountId": "acct_example",
      "ordinary": {"inFlight": 4, "waiting": null},
      "reserved": {"inFlight": 0, "waiting": null}
    }
  ],
  "clientKeys": [
    {"clientKeyId": "key_example", "inFlight": 6, "waiting": null}
  ]
}
```

`ordinary` 和 `reserved` 分别对应账号普通池和 Guardian 预留池，`inFlight` 统计 Redis 中尚未过期的有效租约
`waiting` 固定返回 `null`（本进程内排队句柄未接入共享读取）；`inFlight` 不可读时同样返回 `null`
查询不校验资源是否存在，没有有效租约时 `inFlight` 为 0；各项独立读取，不能据此保证下一次请求立即获得名额，一个请求可同时持有 Key 租约与账号租约，跨层相加会重复计数

### 请求字段与筛选

Dashboard 默认 `period=today`，用量、诊断和错误查询默认 `period=7d`，范围参数遵循[页面时间合同](#页面时间合同)。
Dashboard 返回原始 `asOf` 及 `asOfDisplay`，作为当前数据的查询锚点。
管理端请求明细与使用统计可查询留存期内的历史数据，单次起止时间相差最多 366 天。已清理的数据不会恢复

请求明细列表可组合页码、时间范围、Provider、Client Key、账号、模型、route、transport、状态码、
request/response/upstream ID、outcome 与搜索文本。`search` 仅供明细及错误列表使用；
汇总、洞察和诊断不接受搜索参数，管理观测接口不接受路由分组筛选。明细搜索不改变概览统计范围

`/api/admin/usage/records` 的 `scope` 省略时只返回完整交付且有用量证据的成功记录
`all` 返回全部模型请求审计（含进行中），`success` 返回成功请求，`error` 返回失败、取消和未完成请求
`scope=error` 可配合 `outcome=failed` 或 `outcome=incomplete` 单独查询失败或未完成请求
`scope=retry` 返回总尝试次数大于 1 的请求，不限最终结果
明细支持 `accountSearch`，按请求发生时保存的账号名称、邮箱及当前自定义显示名称做不区分大小写的字面量包含匹配。
`scope=error` 可用 `errorOrigin` 筛选上游响应（`upstream`）、代理处理（`proxy`）、上游连接（`connection`）或未知来源（`unknown`）。
错误来源筛选需要 PostgreSQL 16 或更高版本。
列表的 `logicalOutcome` 为请求实际结果，`message` 为可空的错误摘要，分页与总数均按所选范围计算
`attemptCount` 为总尝试次数，包含首次尝试；尚未发起尝试时为 `0`
非默认 `scope` 的 `search` 还支持模型执行 ID 包含匹配，默认用量范围保持原有搜索规则
概览请求明细默认 `scope=all`，结果筛选只影响明细；汇总、洞察和诊断不接受 `scope`

`/api/admin/usage/records` 的 `search` 支持完整时间关键词：`HH:mm:ss` 查询部署时区今天的对应时间，
`YYYY-MM-DD HH:mm:ss` 查询指定日期的对应时间。按请求开始时间匹配整秒，包含该秒内的毫秒记录，
默认使用整秒范围。`searchWithinRange=true` 时，整秒范围与查询时间范围取交集，无交集时返回空分页。
其他筛选继续生效，未完成或无效的时间输入仍按普通文本搜索

列表与详情的 `callerIdentity` 为入口冻结的调用方：直连 `{mode:"direct",keyId}`，
New API `{mode:"newApi",sourceId,userId,tokenId}`，无身份探测 `{mode:"unidentified",requestId}`；
未记录身份的旧请求及内部诊断保持 `null`。`callerMode`、`callerSourceId`、`callerUserId`、`callerTokenId`
可筛选明细、汇总与诊断，ID 始终为字符串。之后修改 Key 模式或来源名称不会改写请求身份

请求列表的 `errorCode` / `errorMessage` 提供最终请求的错误码与错误信息，未记录时为 `null`

诊断 `dimension` 可取 `model`、`account`、
`apiKey`、`provider`、`transport`、`failureClass`、`status`。诊断按请求量降序返回最多 100 项，
同请求量按维度标识稳定排列

`requestShare` 的分母为该维度筛选后、截取前的全部请求数；`failureClass` 只在带错误类型的请求内计算占比
`retryCount` 为额外执行尝试次数之和，`retryRate` 为发生过重试的请求数占该组请求数的比例，同一请求多次重试只计一次

使用记录列表和错误排查列表的 `accountPlanType` / `accountPlanTypeDisplay` 来自记录保存的账号订阅快照。
账号维度诊断使用该账号最近请求的订阅快照；未保存订阅时为 `null`

管理端请求列表及 Dashboard 最近请求中的 `accountNotes` 来自请求保存的账号备注快照，未保存时为 `null`

`/api/admin/usage/records` 与 `/api/admin/operations/errors` 的 `clientApiKeyName` 来自请求保存的 Key 名称快照，
未保存时为 `null`，不影响记录返回，不包含密钥原文
使用统计请求列表与详情接口的 `callerTokenName` 是完整可信 New API 请求在请求开始时保存的 Token 名称快照；直连、匿名、身份不完整或名称校验失败时为 `null`，旧记录也保持为 `null`。
它只用于展示，不参与 `callerIdentity`、续接归属、重试隔离或账号亲和；Token 改名不会改写已有请求记录。

查询不关联当前配置，改名、修改订阅或删除配置不改变已有快照。补写的历史 Key 名称与订阅取自补写时仍存在的配置，
不保证等于请求发生时的值；无法补齐的字段保持未知

管理端请求详情与运维错误记录的 `errorDetails` 为受控诊断文本，无详情时为 `null`。
错误来源快照以 JSON 文本保存：`causes.messages` 按外层到内层排列本地原因，`causes.truncated`
标记来源链截断；存在附属清理失败时，`causes.cleanup` 保存各自的原因快照。
`upstream` 保存上游正文，`redacted` 标记令牌等敏感上下文的移除；没有对应来源时为 `null`。
稳定错误分类、原始上游 code 和该详情分别保留，不以公共错误文案代替原始原因。
详情不出现在 Key 用量接口和普通错误信封中；[诊断导出](#诊断与恢复关联)在服务端重新脱敏后包含已存详情。
记录仍受异步观测写入与保留周期约束

管理端请求列表与详情分别保留 `requestedModel`（客户端请求）、`upstreamModel`（网关发送）与
`upstreamResponseModel`（上游返回）。返回模型缺失时为 `null`，不使用请求或映射模型补齐。
OpenAI 优先采用服务端 `openai-model` / `x-openai-model` 报告（流内报告可覆盖初始响应头），
没有报告时采用正文明确声明的 `response.model`；xAI 采用原始正文声明。正文模型以终态优先，
缺少终态声明时保留首次声明。这些值仅表示上游报告，不作为模型真实性证明，也不参与路由、
聚合或本地计价模型选择。没有保存上游模型报告的记录保持未知

请求记录列表的 `search` 使用字面量包含匹配，支持 Client Key ID / 名称、
账号 ID、账号邮箱与名称、请求 / 上游模型 ID。密钥名称不区分大小写，其他字段区分大小写。
密钥名称、账号邮箱与名称按请求记录的历史快照检索，
不随当前密钥或账号修改、删除而改变；`%`、`_` 和 `\` 均按普通字符处理，不作为搜索通配符

请求记录的 `requestId`、`upstreamRequestId` 参数按模型执行 ID 或上游 ID 精确查询；
只有入口 ID 时需结合时间与入口日志定位。
请求记录和错误列表支持按密钥名称搜索，不支持密钥值或可见前缀搜索

运维错误列表的 `search` 使用字面量包含匹配，`%`、`_` 和 `\` 按普通字符处理
运维错误列表的 `statusCode` 匹配客户端或上游状态码；`clientStatusCode` 和 `upstreamStatusCode` 各自匹配指定一侧，同时提供时须全部满足

### 记录范围与统计口径

账号模型排行的 `successRate` 使用逻辑结果的成功数除以成功、服务失败与未完成之和；
仅失败为 `0`，无有效样本为 `null`，取消、调用方错误和已恢复中间失败不计入分母。
请求数、Token、费用及 `lastUsedAt` 继续采用成功用量口径，不由成功率分母推导

首页趋势、请求健康与热点诊断统一口径：错误为服务失败与未完成之和，成功率为 `成功 /（成功 + 错误）`
已恢复记录、客户端取消与调用方错误不计入，进行中不参与比例；调用方错误仅指失败终态的 4xx，不含取消请求的 499
无有效样本时，成功率与错误率返回 `null`，趋势线保留断点；账号与健康时间线使用百分数，洞察接口使用 0 到 1 的比例
请求健康保留各终态的独立计数，热点诊断的 `errorCount`、`errorRate` 使用相同口径，中间尝试失败不重复计入
模型热点的 `providers` 来自当前查询范围内的请求观测，账号热点的 `platformIcon` 是账号配置的图标标识，未设置或账号已删除时返回 `null`
`completionRate` 表示成功或失败终态占总请求的比例，`nonCompletionCount`、`nonCompletionRate` 表示取消与未完成的数量及其占总请求的比例
健康时间线以 15 分钟分桶，可用性不低于 95% 且有效样本不少于 10 个时显示稳定
没有成功且服务失败与未完成合计不少于 3 个时显示不可达，其他不足 10 个有效样本的时段显示低样本
有效样本为零时显示无有效样本，尚未到达的时间格显示未来

健康时间线各点的 `retryCount` 为对应时段所有已纳入统计请求的累计重试次数，
每个请求取 `max(attemptCount - 1, 0)` 后累加，不限于成功请求，不参与可用性计算

已进入模型执行会话、但尚未登记执行尝试的失败请求也进入错误及详情查询，
包含无可用账号、准备失败、启动/准备超时与取消。此时 attempt 数为零，未确认的 Provider、账号及
上游传输为空；可用模型执行 ID 在“全部平台”下查询，不从路由候选推断实际调用平台。
已登记的尝试即使尚未收到首个上游事件，也会保留真实 attempt。

外部请求因 Client Key 频率超限（`key_rate_limited`）、并发已满且关闭排队（`key_concurrency_limited`）、
队列已满（`key_concurrency_queue_full`）或排队超时（`key_concurrency_queue_timeout`）返回 429 时，
也可在“全部平台”下按 Key 名称查询错误记录。此时 `errorOrigin` 为 `proxy`，`clientStatusCode` 为 `429`，
上游状态码、账号和平台为空，尝试次数为零，准入耗时记在 `latencyDetails.admissionDecisionMs`，
没有执行耗时或用量，且不计入执行并发统计。其余鉴权、解析、路由与准入等入口拒绝仍记录为运维事件；请求观测仍是可能延迟或丢弃的异步投影

汇总与洞察中的请求数与 outcome 分布覆盖筛选范围内全部请求；token、缓存、延迟与成本聚合仅统计
已完整交付客户端的成功推理响应。成功的 `count_tokens` 请求没有上报或计算费用时计入 `costCoverage.notBillable`，保留请求次数，返回的输入计数不计入推理消耗或额度预测。已知费用按原值统计，历史汇总沿用入桶时的费用分类

OpenAI 的 `generate: false` 连接与上下文准备记录归类为
`requestKind: "prewarm"`，不进入默认用量列表、账号用量或额度预测的 Token / 费用覆盖统计，但仍可按
请求 ID 读取审计详情，响应中的额度观测仍可用于预测配对。此分类以实际 `generate` 字段为准，
不能仅凭客户端的同名 metadata 或输出 Token 为零排除普通推理；其他 Provider 不套用该规则

`latencyMs` 从模型执行会话开始计到终结，包含账号选择、重试及流交付等待，不包含此前的入口解析、路由和准入。
`firstTokenLatencyMs` 与它使用同一计时起点，首字边界由 Provider 协议定义。
OpenAI Responses 在 HTTP SSE 收到首个非空且非 `[DONE]` 的 `data` 载荷、
或 WebSocket 收到首个非空响应消息时记录首字，不要求实际输出内容；
xAI 采用首个非空文本、推理或工具参数输出。对应事件缺失时保留未知，不用其他事件补齐首字。
请求级首字统一通过 `firstTokenLatencyMs` 返回，由前端格式化。
`latencyDetails` 的首事件、首推理和首正文时间也使用请求级起点，首推理与首正文仍要求实际内容，
连接、响应头等传输阶段耗时独立计量，不能直接相加作为总耗时

`latencyDetails.upstreamResponseMs` 是上游返回的本次响应耗时，与网关请求计时独立。
OpenAI 仅使用同一条 `response.completed` 中的 `created_at` 与 `completed_at` 时间差，
将秒转换为毫秒保存，不拼接前导事件、会话累计计时或本地观测。
字段缺失、时间倒序或时间跨度为零时保持缺失；未采集官方计时的记录不会用网关耗时补齐。
返回整数秒时间戳时，短请求受秒级取整影响，不能用毫秒单位推断来源具有毫秒精度

`latencyDetails` 还可包含以下上游性能指标，单位为毫秒，保留上游返回的小数。
OpenAI 从当前响应的 `responsesapi.websocket_timing.timing_metrics` 读取，
WebSocket 握手不主动添加专项计时请求头，客户端显式提供的开关保留原值。
各字段独立可选；响应开始前、终态后的计时和明确属于其他响应的事件不写入当前请求，重试时清空

`critical_path` 仅采集 `scope=response`、`coverage=complete` 且边界为
`actionable_output_item_done` 的响应级指标：引擎耗时取 `engine_wall_ms`，API 开销为
`responses_pre_inference_ms` 与 `responses_other_ms` 之和，缺失分项不按零补齐。
外层 `logical_turn` 累计时间不进入请求指标，也不用于补齐引擎 TTFT 或 Token 间隔

| 字段 | 上游口径 |
| --- | --- |
| `upstreamApiOverheadMs` | API 排除引擎与客户端工具时间后的耗时 |
| `upstreamModelTtftMs` | 模型首个 token 的耗时，缺失时不推算 |
| `upstreamModelGenerationMs` | 模型生成耗时 |
| `upstreamPreVisibleInferenceMs` | 首次可见输出前的推理耗时 |
| `upstreamEngineMs` | 响应级引擎耗时，取完整 critical path 的墙钟时间或直接返回的 Engine Service 时间 |

以上指标按上游内部口径展示，不相加重建总耗时，不替换请求级 `firstTokenLatencyMs`。
它们仅补充性能诊断，不改变列表与聚合统计的速率分母

列表与性能统计的速率为 `outputTokens × 1000 / upstreamResponseMs`，只在两者为正时计算。
输出 Token 保留上游用量口径，OpenAI 的输出已包含推理 Token，不重复相加或扣除。
该值表示上游响应创建到完成期间的平均输出速率，按官方时间戳精度计算，
不表示模型内部的纯解码速度，也不用于替代网关观测的首个输出等待与请求总耗时

### 诊断与恢复关联

详情接口按 `id` 可读取成功、失败或未完成请求，返回有界 `trace` 和 `relatedRequests[]`，供管理端查看时间线与恢复关联，列表不携带这些字段。
`trace` 未采集时为 `null`，包含 request、attempt、exchange 关联、阶段、事件摘要及淘汰计数。
`relatedRequests[]` 包含 `requestId / relation / outcome / completedAt`，`relation` 为 `recovered_by` 或 `recovers`。
`attempt.failed.data` 的 `kind / sendState / upstreamStatus` 与 `diagnostic.stage / diagnostic.code` 来自 Core 和 Provider 的结构化失败事实，
`diagnostic.message` 保存安全摘要，截断时带有 `truncated` 标记；发送状态为 `not_sent / sent / ambiguous`

管理员通过 `GET /api/admin/diagnostics/export` 下载 ZIP 附件，必须且只能指定
`requestId` 或 `errorId`；`errorId` 指运维错误事件 ID，无模型请求的后台错误也能导出。
响应类型为 `application/zip`，设置 `Content-Disposition: attachment` 与 `Cache-Control: private, no-store`。
包内 `diagnostics.json` 保存完整结构化证据，`summary.txt` 汇总请求结果、模型、时延、用量与缺口，
`README.txt` 说明证据边界；三个文件均来自服务端脱敏后的文档

诊断包 `schemaVersion: 6` 用于故障分析，不是备份或导入格式。后端按目标 ID 收集请求、尝试、
完整已存时间线、错误原因链、原始上游错误及恢复关联；前端只负责下载。
`requests[].evidence` 保存详情、`trace`、`relatedRequests`、事发配置版本和尝试原因；
`requests[].errors` 保存同一请求的错误记录，`error` 保存按事件 ID 选中的错误，该事件不在请求内重复导出。
`environment.scope = export_time` 明确版本、构建与部署信息是导出时状态，不能代替事发环境

`retry.decided` 的 `data` 保留重试资格、同账号与换号判定、轮次失败抑制、重放屏障、外部副作用、
发送状态、剩余建连/路由/换号/瞬态预算和退避毫秒数。
`ordinaryRetryBlockers` 是普通安全重放路径未满足的静态门禁，不代表续接、凭据或传输恢复也被禁止。
瞬态剩余预算在本次决策消耗前记录；`client_retry.loaded` 保存入场时的轮次失败标记。
`provider.precommit.released` 保存已有记录的释放原因、预取字节数和等待时间，不等同于下游已提交。
允许重试不代表已经执行，实际重试与换号需结合后续 `attempt.started`、`attemptCount` 和账号核对

Trace v4 为路由、账号选择、失败、重试、响应边界及终态事实预留独立的 64 KiB 预算，
普通事件另有 64 KiB 预算，总事件数最多 128。事件及元数据最多 128 KiB，
完整编码超限时先淘汰普通事件，再淘汰关键证据。第二次请求正文另有 2 MiB 预算，
生成与持久化共用 2 MiB + 129 KiB 的完整快照上限。
`stageCounts` 记录至多 64 类已采集阶段的次数，
事件淘汰不抹除阶段计数；`droppedEvidenceEvents` 与 `stageCountOverflow` 分别报告关键证据淘汰和阶段统计超限

只有第一次尝试已失败时，第二次尝试的第一份实际出站正文会保存在 `trace.retryRequestBody`，
第一次及第三次以后的尝试不自动保存正文，后续 exchange 不覆盖已采集的正文。
`attemptIndex / exchangeId` 标记采集边界，`body` 为指纹，`json` 为保留内容；
正文在写入前和下载时共用凭据脱敏规则，嵌套 JSON 文本保持字符串类型，普通日志不输出该正文。
HTTP zstd 请求有界解压后采集；超过 2 MiB、解压或 JSON 解析失败时只保留指纹与 `omitted` 原因，
内容遍历超限时带有 `truncated` 标记。正文含用户输入、历史及工具输出，沿用请求记录的保留周期，
仅管理员详情与诊断下载可读；业务内容本身不属于自动凭据识别范围

OpenAI Responses 的 `provider.request.input` 与 `provider.request.outbound` 分别记录 Provider 收到的
已解析正文和最终准备发送的正文指纹，包括指令、工具、缓存键、模型设置与有序输入。
输入保留前 64 项的独立指纹和类别（消息、工具结果或其他），每 16 项一块保留前 32 块指纹，
另存全量输入指纹并记录超出分块范围的项数。有轮次标识时，`trace.turnHash` 保存按客户端 Key 隔离的轮次摘要。
结构证据分别统计至多 16 类条目的类型指纹、数量与首次位置，并保留前 16 个推理项的 ID 与密文独立指纹，省略部分明确计数。
各阶段 `input.reasoningItems` 和 `firstReasoningIndex` 统计当前输入中的推理项数量与首个位置。终态 `inputTransformations` 按上游报告汇总被移除的推理项及原因，未知原因归入 `other`。
出站关联头仅保存指纹，`provider.request.account_scope` 保存账号归属依据及状态处理前后的指纹。
这些观测不重组转发正文，准备发送不等同于确认发送，指纹也不证明上游缓存仍存在

`provider.response.usage` 从已解析的上游终态单独提取已知数值字段，区分缺失、无效和明确的零，
同时保存共享 parser 的解析结果；`request.usage` 保存最终提交持久化前的网关归集值。
`provider.response.parse_gap` 标记 JSON 或 canonical 投影失败，原始 wire 仍按原有规则透传。
上述关键事实复用现有 trace JSON 随请求终态保存，不新增诊断表或列；旧记录不能补生成未采集的事实

除上述第二次请求正文外，采集阶段按有界 trace 合同处理未知 JSON 键和值，未知事件名称保留摘要；导出不会补造被省略的原文。
下载端按 Provider 凭据、管理认证与传输头合同移除令牌、密钥、认证头、Cookie 和 URL 认证部分，
移除账号联系信息及客户端 IP，保留关联 ID、错误 code/message、套餐、状态和重试事实。
OAuth 字段依据 CPR 导出结构及官方 Codex `TokenData`，不按 `token / secret / credential` 等泛称删除业务字段。
原始错误中可解析的嵌套 JSON 展开后脱敏；任意业务内容不属于凭据识别范围

收集共享 20 秒预算，最多包含 8 个关联请求和 128 条错误记录，优先保留主请求的最终错误。
导出另有文本、节点与深度预算，正文截断仍保留格式版本、目标和缺口；超限会写入 `exportTruncated`、`redaction.truncatedValues` 和缺口记录。
`availability.gaps` 明示未记录、淘汰、截断、读取失败与旧记录缺少的决策事实，`omitted` 说明主动省略范围。
异步观测尚未落盘、已过期记录、未采集的请求正文与上游内部状态无法由导出补回，`null` 不表示没有发生错误

管理端请求列表和详情的 `errorOrigin` 取值为 `proxy`、`upstream`、`connection` 或 `unknown`，
表示已保存事实能够确定的错误位置，不表示责任归属。上游结构化错误、关闭码和失败状态优先，
仅有客户端状态码、错误文案或含义不明确的分类时保持 `unknown`。
列表同时返回 `clientStatusCode` 与 `upstreamStatusCode`，未记录时为 `null`；来源投影不参与重试、计费或请求健康统计

错误记录中的“后续已恢复”表示系统关联到了同一 Key 和会话的后续成功请求，不会把原来的失败记录改为成功；后续请求须在原请求结束后 30 秒内开始：

- 网关要求重放完整历史时，非预热的新链请求只关联唯一匹配的待恢复续接。双方的轮次摘要须相同或都缺失，每次关联更新重放尝试次数，成功后记录恢复请求
- OpenAI HTTP/SSE 请求成功后，关联同一 Provider 下所有符合条件的待恢复 WebSocket 失败；原请求须因上游不可用而失败、上游发送状态不明且尚未向下游交付

`upstreamSendState = ambiguous` 表示无法确认该次上游执行结果，不代表后续恢复请求失败；
恢复关联也不等于逐字节验证过两次请求正文

#### WebSocket 历史重放诊断

在续写失败或恢复成功的请求上调用 `GET /api/admin/usage/records/detail?id=...`，
可通过 `replay` 查看重放诊断。没有关联的重放尝试时返回 `null`。
诊断包中的 `requests[].evidence.detail.replay` 使用相同结构

| 字段 | 含义 |
| --- | --- |
| `failure`、`reason`、`recovery` | 续写失败请求、重放原因、后续成功请求；尚未成功时 `recovery` 为空 |
| `verified` | 能否按轮次摘要、尝试次数和顺序确认首次重放；无法确认时，已有的恢复请求仅供跳转排查 |
| `before`、`first`、`next` | 失败续写引用的父请求、首次重放、恢复成功后的直接续写；首次重放可能失败，无法唯一确定的样本为空 |
| `accountChanged` | 续写失败时的账号与成功恢复账号是否不同；失败请求没有账号时使用已确认的父请求账号 |
| `cacheKeyEqual` | 父请求和首次重放的出站 `prompt_cache_key` 是否相同；两边都未设置时无法比较 |
| `history` | 已核对的前缀一致时为 `equal`；按顺序检查指令、工具定义和历史输入，首个变化返回 `instructions`、`tools`、`message`、`tool_result` 或无法细分的 `input` |

每个请求样本包含 `id`、`logicalOutcome`、`inputTokens`、`cachedInputTokens` 和 `uncachedInputTokens`。
未缓存输入等于输入减去缓存输入；缺少任一数值或缓存输入大于输入时返回 `null`，明确的零保留。

每次查找在同一客户端 Key 下按时间方向最多检查 256 条请求，再核对会话和轮次或响应标识。
父子关系由 `previous_response_id` 与客户端收到的响应 ID 确认；多条续写引用同一恢复响应时，`next` 为空。
缓存键和历史前缀只比较同一 Provider 下已确认发送的最终尝试；Provider 不支持比较时两项均为 `null`。
历史比较要求两边都有完整输入，遇到增量请求或指纹不足时返回 `null`。
详情只返回比较结果，前缀和缓存键一致也不能证明上游缓存命中

### 费用与服务档位

OpenAI 与 xAI 的本地费用估算按实际发送给上游的请求模型（`upstreamModel`）查价，结合响应中的实际
用量计算；客户端请求 A、路由后发送 B 时按 B 计价，响应返回 C 不改变计价模型。实际发送模型缺少
定价时不估算，也不借用响应模型的价格。Provider 明确上报的已计费金额仍优先于本地估算

xAI 的 `cost_in_usd_ticks=0` 表示上游没有报告费用，不证明请求免费；正数才作为上游账单。
未报告时，只有已知价格且能覆盖本次费用的请求才使用本地估算，未知价格或无法覆盖的托管工具费用保持未知。
动态 latest 与旧 beta/internal 别名不借用具体旧型号的内置价格；显式配置的模型价格仍可用于估算

OpenAI Responses 用量记录的 `serviceTier` 与本地费用估算统一采用 Provider 最终发给上游的请求
`service_tier`，不使用响应档位覆盖或回退。例如发送 `priority`、响应回显 `default` 时，仍显示
`Fast` 并按 Priority 价格估算。未发送档位时，`serviceTier` 保持缺失，展示与估算按标准档处理。
计费展示把 `priority`/`fast` 映射为 `Fast`，`flex` 映射为 `Flex`，缺失或 `default`/`standard`
映射为 `Standard`；其他非空值以首字母大写展示。各模型、档位及长上下文区间使用明确登记的价格；缺少对应
价格时不估算（包括 `auto` 和未知档位），不以固定倍数兜底。展示的倍率由所选档位与标准档位费用之比
计算，托管工具调用费不随 Token 档位倍增。
Provider metadata 分别保留 `requestedServiceTier` 与 `upstreamServiceTier` 供诊断；发送给客户端的
原始 `response.service_tier` 不变。用量中的 Fast 仅表示发送档位，不能证明上游实际加速，本地费用
估算也不能代替官方账单。档位与费用在请求记录生成时确定；查询不会回填历史档位或重算已存储费用

本地计价使用[模型定价](#模型定价)的生效规则。缺少内置、同步及人工价格时不生成估价。新请求的本地
费用明细、有效单价、服务档位与自定义倍率随终态记录持久化，后续改价和清除覆盖不重算历史明细。
记录没有费用快照时，按内置规则核对总额后补充拆分，核对失败只显示原总额。
`billing.longContextBillingApplied` 表示已应用长上下文价格区间，与服务档位、自定义倍率独立；
费用快照未记录该事实或只有总额时返回 `false`，不按当前价格倒推历史标识。图像明细通过可选的
`billing.image` 返回 `inputAmountDisplay`、`cacheReadAmountDisplay`、`inputPriceDisplay` 和
`cacheReadPriceDisplay`；存在该字段时，普通输入与缓存字段仅表示文本输入，输出字段表示图像输出

## 11. 版本、更新与重启

| 方法 | 路由 | 主要 query/body | 说明 |
| --- | --- | --- | --- |
| `GET` | `/api/admin/system/logging` | 无 | 当前进程各文件日志通道的队列和写盘指标 |
| `GET` | `/api/admin/system/version` | 无 | 当前构建、部署模式和可用更新 |
| `GET` | `/api/admin/system/update/detail` | `refresh=true\|false`、`channel?` | 按临时通道读取或刷新 Release 详情 |
| `GET` | `/api/admin/system/update/events` | 无 | SSE 更新事件流 |
| `POST` | `/api/admin/system/update` | `{ targetVersion, channel?, mode? }` | 受理后台在线升级或降级，返回 `202` |
| `GET` | `/api/admin/system/update/status` | 无 | 查询当前更新或回滚状态 |
| `POST` | `/api/admin/system/rollback` | 无 | 回滚到保留的上一版本 |
| `POST` | `/api/admin/system/restart` | 无 | 校验安装文件并重启 |

`GET /api/admin/system/logging` 需要管理员登录。`data` 为已启用文件通道的快照数组，未启用时为 `[]`。
`channel` 为 `application`、`oauth-recovery` 或 `request-dump`，响应不包含日志正文和路径。峰值与累计计数在进程重启后重置

- `regular` 和 `reserve` 分别是普通额度和 WARN / ERROR 预留额度。`items`、`bytes` 包含尚未刷新完成的在途批次，字节预算含队列命令开销。`peakItems`、`peakBytes` 为峰值，`limitItems`、`limitBytes` 为上限
- `rejectedItems`、`rejectedBytes`、`rejectedClosed` 分别统计最终因条数、字节或输出关闭被拒收的记录数。成功使用预留额度的记录不计入拒收
- `rotation` 和 `sync` 分别记录轮转与原始文件同步的 `count`、`lastMicros`、`maxMicros`，耗时单位为微秒。轮转包含同步与归档，两个耗时不能相加。`syncFailures` 统计原始文件同步失败次数，不含压缩文件同步

在线更新遵循[版本命名与升级规则](../deploy/README.md#版本命名与升级规则)。版本接口的
`updateChannel` 由当前版本推导，取值为 `stable`、`alpha`、`beta`、`rc`、`exp`，无法识别时为 `unknown`。
详情接口的可选 `channel` 仅作用于本次查询，不保存实例偏好；省略时按当前运行版本推导。
响应的 `policy` 包含本次 `channel` 与 `availableChannels`，普通实例可选 `stable`、`rc`、`beta`、`alpha`，
实验实例仅允许 `exp`。不可用通道返回 `40901`，未知枚举值返回参数错误。
执行时应同时发送页面确认的 `channel` 与 `targetVersion`，服务端冻结该通道并重新复核远端目标；
省略通道时按运行版本推导。版本摘要接口始终检查运行通道，不受临时查询影响。
检查与执行使用同一规则，禁止的通道转换、跨实验线、跨大版本或同版本重装均以 `40901` 拒绝。
`mode` 为 `upgrade`（默认）或 `downgrade`，升级模式拒绝旧版本，降级模式拒绝当前及更高版本。
`hasUpdate=true` 仅表示当前构建支持在线更新，且存在允许的更高版本；`latestVersion`、`releaseUrl` 和
`notes` 对应这个候选。没有可升级候选时，`hasUpdate=false`、`latestVersion` 为当前版本，
`releaseUrl` 和 `notes` 保留当前版本的已发布 Release 信息；找不到匹配当前版本的 Release 时为空。
当前构建不支持在线更新时不查询 Release，`hasUpdate=false`、`latestVersion` 为当前版本，
`releaseUrl` 和 `notes` 为空，不支持原因通过 `updateSupported=false`、`unsupportedReason` 返回。
强制检查失败时通过 `warning` 返回错误，`hasUpdate=false`，不以旧缓存或“没有更新”掩盖失败。
普通查询可复用 20 分钟内的结果，缓存按通道隔离，较慢的旧检查不能覆盖新检查结果。下载时仍会校验目标资产、校验和及归档

状态响应的 `currentVersion` 表示已安装文件的版本，运行中的版本仍以 `/version` 为准。
`needRestart=true` 表示已验证的安装文件尚未在当前进程生效，此时应调用重启接口，不能重复发起更新或切换通道。
最近一次 `operation` 仅表示操作历史，成功记录不等于待重启，也不改变远端 `hasUpdate`。
手动部署后按实际文件校准 `currentVersion`；无法核实的回滚备份不返回 `previousVersion`。
运行期间的外部文件变动或不完整安装返回错误，不伪装成安装成功。
Host 关闭或任务取消会记录失败终态；状态查询会收敛无执行锁的遗留 `running`。
异常退出留下的锁仍遵循 30 分钟过期规则，未过期前不会抢占其他进程的操作。
实例升级和仓库发版见 [部署文档](../deploy/README.md#镜像升级与源码构建)
