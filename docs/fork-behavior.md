# 二开行为与维护索引

本文面向本仓库维护者，集中列出相对已合并上游基线仍然存在的行为差异、维护入口和回归重点。
接口字段、部署步骤与架构不变量仍以各自文档为准；这里提供摘要和定位入口，不另建一套完整合同

## 范围与阅读方式

| 项目 | 核对范围 |
| --- | --- |
| 核对日期 | 2026-11-26 |
| 本仓库源码 | 当前 `main` 源码，发行版本以 [`release/version.yaml`](../release/version.yaml) 为准 |
| 最近完整合并的上游基线 | `v3.29.7`，`78bc57c5cf24b01a38e985cdd739bb4ae89ce11f` |
| 差异依据 | 上述上游基线到当前源码的最终文件差异，结合调用链和现有测试 |
| 上游主题移植 | 已采用能力与暂缓项分别记录于[上游同步清单](upstream-sync.md) |

源码版本、发布完成和运行实例升级是不同事实，本文不代表某个实例已部署该版本。
这里的“二开”包含主动定制和为保留本发行线而存在的兼容适配，不表示相关基础能力都由本仓库原创

| 维护任务 | 入口 |
| --- | --- |
| 失败后为什么重试、换号或停止 | [请求恢复与保底](#请求恢复与保底) |
| 日常选号、点数支出和临时传输状态 | [账号调度与额度](#账号调度与额度)、[WebSocket 降级与恢复](#websocket-降级与恢复) |
| 三方接入和 Chat 客户端 | [协议与模型目录](#协议与模型目录) |
| 请求筛选、排障和页面布局 | [请求记录与诊断](#请求记录与诊断)、[管理端交互](#管理端交互) |
| 合并升级、数据恢复和发版 | [迁移与备份](#迁移与备份)、[发行与协作](#发行与协作) |

## 请求恢复与保底

### 可恢复错误与共享预算

额度耗尽或上游明确拒绝当前账号使用目标模型时，允许重选的请求不扣普通故障换号次数。总尝试上限、禁止重试、指定账号、原生续接和交付限制仍然生效，普通限流与临时容量不足不享受豁免

OpenAI 容量拒绝与可恢复服务故障使用 `RetryThenRotateAccountWithBudget`。
服务故障包括 HTTP `500` / `503`、无 HTTP 状态码的 `server_error` / `server_busy`，以及符合[通用 HTTP `400` 拒绝合同](api.md#容量拒绝与重试)的请求。
Core 统一负责退避、阶段推进和安全重放，Provider 负责错误分类及重放资格，不将所有 `5xx` 一概换号

中断读取后恢复同一请求时，[执行协调器](../backend/crates/gateway-core/src/engine/coordinator.rs)保留原账号约束、传输方式和剩余退避时间，不重置恢复预算。回归覆盖[重试准备与退避](../backend/crates/gateway-core/tests/engine/coordinator.rs)和[断连结算](../backend/crates/gateway-api/tests/openai/responses/http.rs)

原生 TLS 握手期间的瞬时网络错误仅在 HTTP 请求尚未发送时进入建连恢复，沿用共享建连预算和原账号优先策略，见[恢复回归](../backend/crates/providers/openai/tests/provider/contract/recovery.rs)

容量错误、普通服务错误和通用 HTTP `400` 拒绝共用请求预算，切换错误码、账号或传输方式不重新获得一份业务重试次数。
普通服务错误和通用 HTTP `400` 拒绝保留同轮次失败抑制，容量拒绝不受该失败标记抑制。
上游 `Retry-After` 在请求冻结的等待上限内优先；超限默认提前结束原账号阶段，按既有预算尝试其他普通账号及保底。
OpenAI 过载可改为直接返回或在初始账号剩余预算内按自定义间隔重试，原生增量续接仍受连接归属限制。工具级限流只结束当前请求，不触发账号冷却或换号
无有效提示时初始账号的业务重试间隔 1 秒，换号和保底立即尝试，完整配置合同见[容量拒绝与重试](api.md#容量拒绝与重试)

初始账号尝试次数由 `recoveryAttempts=N` 控制，默认 4，包含首次尝试。
其他普通账号合计尝试 `recoveryRotationAttempts=M` 次，默认 1，0 表示直接保底，保底最多尝试 1 次。
例如 N=3、M=0 时为 `A-A-A-D`，N=2、M=1 时为 `A-A-B-D`，次数与完整示例见 [API 合同](api.md#容量拒绝与重试)

明确的 OpenAI API 支出上限拒绝直接结束本次请求，详见[额度耗尽与续写](api.md#额度耗尽与续写)。

开启 `apiKeySessionResetRecovery` 时，OpenAI API Key 账号可在会话不可用或首轮输出已结束时重置上游会话，保留客户端窗口与可读历史。重置后再次收到会话不可用或遇到 `rebuild_outcome_unknown` 时，符合条件的请求还可在同一账号作废该代次并用新会话做最后一次尝试（`rebuild_outcome_unknown` 可能产生额外用量）。触发条件与限制见[账号亲和与换号](api.md#账号亲和与换号)

上述顺序是预算允许且候选可用时的恢复路径，不保证每次请求走满次数。
任意一次成功即结束；原账号明确不可用可提前换号，没有其他普通账号时可进入保底，没有保底时返回最后一次上游错误。
同账号退避后若原账号已不可用，允许在原有安全门禁和预算内重新选号，不因固定重试账号失效直接丢失恢复机会。
普通 Responses 错误的等待提示按 [API 合同](api.md#容量拒绝与重试) 交付；容量错误和原生续接完整重放信号屏蔽旧账号等待头

### 必须保留的限制

- 日常首次选号沿用既有调度策略、权重、账号范围和会话亲和；恢复轮询遍历其他合格普通池，不被日常权重层截断
- 恢复和保底保留根会话主绑定，下一条普通请求按亲和规则复核主账号；仅安全新链确认账号不可用或持续额度耗尽时允许自动改绑，见 [账号亲和与换号](api.md#账号亲和与换号)；会话关联依赖调用方身份与逻辑会话，不依赖 User-Agent
- 严格亲和跟随请求、原生增量续接、外部指定账号、已交付输出、外部副作用约束继续限制跨账号重放
- 发送结果不明、Provider 无法证明重放安全、取消、截止时间及连接和路由预算仍可终止恢复
- `maxAccountRotations` 仅限制其他恢复路径的换号，业务重试与保底使用各自预算，见 [API 合同](api.md#账号亲和与换号)
- 两个业务预算和账号用途按请求快照冻结，保存配置不改变执行中请求的恢复策略

完整行为见[容量拒绝与重试](api.md#容量拒绝与重试)及[数据面请求生命周期](architecture.md#4-数据面请求生命周期)

| 职责 | 代码与回归入口 |
| --- | --- |
| 错误分类和重放资格 | [diagnostics.rs](../backend/crates/providers/openai/src/transport/diagnostics/mod.rs)、[failure.rs](../backend/crates/providers/openai/src/provider/failure.rs)、[Provider 恢复测试](../backend/crates/providers/openai/tests/provider/contract/selection_retry.rs) |
| API Key 会话代次重置 | [session_reset.rs](../backend/crates/providers/openai/src/session_reset.rs)、[portable_history.rs](../backend/crates/providers/openai/src/provider/portable_history.rs)、[correlation.rs](../backend/crates/providers/openai/src/transport/correlation.rs)、[会话重置测试](../backend/crates/providers/openai/tests/provider/contract/portable_history/session_reset.rs) |
| 共享预算、退避、换号和终态 | [coordinator.rs](../backend/crates/gateway-core/src/engine/coordinator.rs)、[recovery.rs](../backend/crates/gateway-core/src/engine/recovery.rs)、[协调器测试](../backend/crates/gateway-core/tests/engine/coordinator.rs) |

## 账号调度与额度

### 普通账号与保底账号

账号 `schedulingRole` 分为 `regular` 与 `fallback`，默认 `regular`，与 OAuth / API Key 认证方式独立。
保底账号不参与正常首次分配，只在恢复阶段使用；账号自身仍需满足启用、权限、模型、额度、冷却和并发条件。
编辑和批量编辑均可设置用途，账号表显示保底标识，诊断指定账号测试沿用其显式目标

角色属于账号配置，通过 Store、配置 revision 和 Core 冻结账号范围传递；OpenAI 与 xAI 选号共用阶段过滤。
配置入口见[配置保底账号](../deploy/README.md#配置保底账号)，字段见[查询与账号字段](api.md#查询与账号字段)

### New API Token 切换规则

[单个 Token 的永久绑定](api.md#账号亲和管理)优先于临时指定和切换规则，临时分流后保留目标。回归入口见[可信身份选号测试](../backend/crates/providers/openai/tests/provider/contract/trusted_identity.rs)

未指定账号时同一 Token 的会话独立调度，切换规则跨会话计数，按本轮首次绑定账号判断资格。停用目标账号调度时，普通新请求恢复常规选号，保留本轮资格与计数。
全局及单 Token 规则均可开启[目标故障临时分流](../backend/crates/providers/openai/tests/provider/contract/newapi_failure_fallback/mod.rs)，默认关闭。错误保护期间绕行，安全重试不改变主绑定。
缺少原生会话时，Chat 和 Responses 可按扩展头提示选号，沿用调用方隔离与指定账号优先级。无提示时保持普通轮换，提示本身不授权复用 WebSocket 历史，见[传输与亲和测试](../backend/crates/providers/openai/tests/provider/contract/transport.rs)
管理端调整整个 Key 时暂停本轮计数和自动切换，调整单个会话不影响其他会话或计数。
完整合同见[账号亲和与换号](api.md#账号亲和与换号)，回归入口为 [Token 选号测试](../backend/crates/providers/openai/tests/credential/contract/token_count.rs)和 [Redis 绑定测试](../backend/crates/gateway-store/tests/redis/provider_session_affinity.rs)

### 点数支出开关

OpenAI OAuth 账号的 `allowCredits` 默认关闭，在账号“额度重置”面板中单独设置。
关闭时套餐额度耗尽即暂停调度；开启仅允许上游已确认可用的点数，不绕过账号或工作区支出限制。
它与自动使用重置卡相互独立，额度刷新、重新导入和重新授权不重置该设置

重新授权切换真实用户或工作区时，本地账号的普通／保底用途、模型映射、代理及会话／New API 绑定保留。
上游身份状态和自动重置卡计划按新身份隔离，未决自动消费的保护见[账号授权合同](api.md#openai-身份额度与状态)

上游额度事实与本地点数支出策略分别保存，调度可用性在读取时组合，不能把本地放行写成新的上游额度事实。
配置无法撤回已经发出的请求，上游额度同步也可能延迟，不能用开关保证点数绝不产生支出

| 职责 | 代码与回归入口 |
| --- | --- |
| 角色、点数策略与原始额度事实 | [account/model.rs](../backend/crates/gateway-core/src/account/model.rs)、[account/scope.rs](../backend/crates/gateway-core/src/account/scope.rs) |
| 配置持久化与请求快照 | [provider_accounts](../backend/crates/gateway-store/src/postgres/provider_accounts/repository.rs)、[snapshot.rs](../backend/crates/gateway-store/src/postgres/snapshot.rs)、[账号存储测试](../backend/crates/gateway-store/tests/postgres/provider_accounts/mod.rs) |
| 点数事实解释与策略保留 | [quota/snapshot.rs](../backend/crates/providers/openai/src/credential/quota/snapshot.rs)、[quota/service.rs](../backend/crates/providers/openai/src/credential/quota/service.rs)、[点数测试](../backend/crates/providers/openai/tests/credential/quota/credits.rs) |
| 设置界面 | [AccountSettingsFields.vue](../frontend/src/views/accounts/components/AccountSettingsFields.vue)、[CreditsPolicy.vue](../frontend/src/views/accounts/components/account-quota-panel/CreditsPolicy.vue) |

### 通用额度窗口上限

账号可在额度面板设置通用窗口的使用率上限，默认不限制；达到上限时暂停新请求，不终止在途请求。
暂停与真实耗尽、点数支出开关分别保存，普通／保底用途、可信调用方管理记录及恢复预算保持原合同。
字段、恢复与配置边界见 [通用额度窗口使用率上限](api.md#通用额度窗口使用率上限)

## WebSocket 降级与恢复

OpenAI 路由与连接池运行覆盖沿用现有请求快照。缺省字段继承 YAML，连接池启用状态沿用部署配置。
连接池共享状态与代理容量预算保持进程级生命周期；新增连接冻结自己的寿命与空闲回收期限

HTTP 请求通过上游 WS 执行时，确认换号后在新账号上全量重放，实际出站清除旧会话标识。后续轮次仅在新连接的调用方、工作区、隐私配置与完整历史前缀匹配时自动续接。出站中间件或任意请求正文隐私规则生效时停用自动缩减。已有加密历史仍按可移植历史设置和上游拒绝结果处理

上传分片大包（大于 1 MiB）中途若在首条上游响应文本前收到上游无状态码 `Close` 帧，允许回退的请求同样直接以原账号改走 HTTP/SSE，跳过无效 WebSocket 重试，也不写入账号会话降级；小包请求、上传完成后关闭、显式预热、收到响应文本后关闭及无关闭帧断连继续按原 WebSocket 错误处理

允许回退的请求按握手连续停滞时间决定是否转 HTTP/SSE。共享建连的等待者沿用同一份进度，持续收到握手数据时等待可能超过默认的 800 毫秒，仍受 15 秒建连上限和请求期限约束

OpenAI 临时传输恢复状态按“账号 + 逻辑会话”隔离，同一个会话在一个账号上失败，不会把其他账号一起降级。
账号 `websocketDegraded` 表示至少有一个保留中的会话暂时使用 HTTP/SSE，不代表该账号所有请求都固定走 HTTP

状态保存在进程内：普通 WS 失败耗尽重试预算后进入冷却（默认 5 分钟，上游给出更长 `Retry-After` 时按该值等待），到期后新的默认请求会重新尝试 WS，期间的 HTTP 流量不推迟到期、同一次请求的重试不触发恢复；握手 `426` 保持会话级 HTTP/SSE，空闲超过 8 小时后清除。
账号“恢复状态”会清除目标账号的全部临时降级与冷却，并推进状态代次，防止恢复前的在途失败重新写回旧降级。
该操作不修改其他账号，也不把显式配置为 `http` 的账号改成 WS 优先

业务重试、传输恢复和临时降级是三个不同事实：客户端 HTTP/SSE 可以连接上游 WebSocket；
实际传输需看 `transport.selected` 和 exchange 记录，不能仅凭页面接入类型或某次连接失败判断

下游 Responses WS 的慢上传保活只更新客户端链路活动，不改变上游业务空闲期限、恢复预算或账号降级状态；
[上游传输合同](api.md#websocket-与上游传输)与[心跳配置](../deploy/README.md#公网访问)分别说明两段链路的边界

字段与恢复接口见[查询与账号字段](api.md#查询与账号字段)和[OpenAI 身份、额度与状态](api.md#openai-身份额度与状态)

| 职责 | 代码与回归入口 |
| --- | --- |
| 换号首帧、隐私与历史匹配 | [出站投影](../backend/crates/providers/openai/src/transport/client_stream.rs)、[隐私回归](../backend/crates/providers/openai/tests/provider/contract/privacy.rs)、[长字段摘要](../backend/crates/gateway-protocol/src/string_digests.rs) |
| 分片上传与流式交付 | [上传与心跳](../backend/crates/providers/openai/tests/transport/websocket/fingerprint.rs)、[下游帧队列](../backend/crates/gateway-api/tests/openai/responses/websocket/connection/mod.rs)、[SSE 分帧](../backend/crates/gateway-protocol/tests/openai/sse.rs) |
| 建连进度与回退 | [握手进度](../backend/crates/providers/openai/src/transport/websocket/progress.rs)、[延迟回归](../backend/crates/providers/openai/tests/transport/latency.rs) |
| 状态隔离、有效期和代次 | [session_transport.rs](../backend/crates/providers/openai/src/session_transport.rs)、[Admin 测试](../backend/crates/providers/openai/tests/admin/mod.rs) |
| 生成路径和失败反馈 | [execution.rs](../backend/crates/providers/openai/src/provider/execution.rs)、[failure.rs](../backend/crates/providers/openai/src/provider/failure.rs) |
| 管理投影与恢复入口 | [Provider admin.rs](../backend/crates/providers/openai/src/admin/mod.rs)、[账号用例](../backend/crates/gateway-admin/src/use_case/accounts/mod.rs)、[降级提示](../frontend/src/views/accounts/components/AccountWebSocketDegradedIndicator.vue) |

## 协议与模型目录

### 客户端模型名称

Responses、Chat 与 Messages 文本生成统一向客户端投影入口请求模型名，内部仍保留实际发送模型和上游报告。
字段范围、中间件优先级与不透明帧边界见 [OpenAI 透传](api.md#openai-透传)

| 职责 | 代码与回归入口 |
| --- | --- |
| 模型字段、响应头与原文跨度投影 | [response_model.rs](../backend/crates/gateway-api/src/openai/response_model.rs)、[投影回归](../backend/crates/gateway-api/tests/openai/responses/response_model.rs) |
| HTTP、SSE 与逐轮 WS 交付 | [共享生成 HTTP](../backend/crates/gateway-api/src/openai/generation/http.rs)、[WS forward](../backend/crates/gateway-api/src/openai/responses/websocket/forward.rs) |

### Chat Completions

`POST /v1/chat/completions` 在 API 层转为已有 Responses 执行，支持 JSON 与流式 Chat 输出，
复用 Client Key、模型映射、账号范围、并发、额度和费用结算，不维护独立的推理调度链。
请求中间件看到 Chat 合同，Provider 和 attempt 中间件使用选中账号的上游协议合同

消息、图片、文件、音频输入、函数与自定义工具、拒答、JSON 输出和公开推理的范围见 [Chat Completions](api.md#chat-completions)。
Chat 空指令和匿名工具结果按[请求字段](api.md#请求字段)处理。工具结果的配对与校验由转换层负责，`stop` 沿用 Responses 兼容入口的语义。
`max_tokens` 和 `max_completion_tokens` 映射为 `max_output_tokens`，同时提供时后者优先，Codex 路径按自身合同移除该字段，不能把它当成费用上限。
明确不支持的执行模式按字段返回 `400`；无对应 Responses 控制的选项按协议说明处理，Chat 响应 ID 不用于 Responses 原生续接。
SSE 等待复用注释心跳，流开始后的错误保留 Chat 错误表达，不补造成功终态。
[Chat 转换器](../backend/crates/gateway-protocol/src/openai/chat/stream.rs)仅在协调器切换尝试时重置上游 ID 校验，客户端看到的响应 ID 和创建时间保持不变，角色帧只发送一次，见 [HTTP 回归](../backend/crates/gateway-api/tests/openai/chat/http.rs)

### Antigravity 工具历史与轨迹标识

[原生生成出站](../backend/crates/providers/antigravity/src/transport/client.rs)可按 AGY 轨迹补齐标识，不把派生值送回[账号亲和](../backend/crates/providers/antigravity/src/provider/affinity.rs)。[传输回归](../backend/crates/providers/antigravity/tests/transport/client.rs)覆盖显式会话、重复标签、跨步骤重试和转换入口隔离

缺失工具 ID 的补齐仅用于 Claude 原生生成，保留工具参数、结果和思考签名的原始表达。
配对合同见 [Antigravity 原生生成](api.md#antigravity-原生生成)，回归覆盖同名并行顺序、重试稳定性和转换入口隔离，见 [tool_ids.rs](../backend/crates/providers/antigravity/tests/transport/tool_ids.rs)

### Messages 与上游协议

`POST /v1/messages` 与输入计数复用既有 Client Key、冻结账号范围、模型映射、并发、额度及结算，不另建 Claude 调度链。
API Key 在原 OpenAI Provider 中选择 Responses 或 Messages 上游；同协议保留原生载荷，跨协议转换不更改普通／保底用途、
亲和主绑定、恢复预算和发送安全边界。缺失用量保持未知，不能通过补 0 形成完整费用事实

入口、转换和计数的字段与边界见 [Messages 请求](api.md#messages-请求)；原生续接和账号身份隔离仍遵循本节既有约束。
Claude 会话标识沿用调用方隔离范围，可信 Token 管理记录、恢复和保底不因接入协议变化而重建

回归入口为 [Messages API](../backend/crates/gateway-api/tests/openai/messages.rs)、
[协议转换](../backend/crates/gateway-protocol/tests/anthropic/mod.rs)和[上游合同](../backend/crates/providers/openai/tests/provider/contract/messages/mod.rs)

### 出站安装身份

保留 `x-codex-installation-id` 请求头，与正文使用同一生效身份；账号持久身份、Key 安装种子与固定覆盖继续参与解析。
定时预热使用当前账号的持久化安装 ID，见[账号预热](api.md#账号预热)与[预热回归](../backend/crates/providers/openai/tests/credential/quota/warmup.rs)。
Responses 预测来源线程按客户端 Key、账号和生效安装身份隔离，来源轮次保持原值。关联 ID 的映射边界见 [OpenAI 透传](api.md#openai-透传)，回归入口为[关联身份合同](../backend/crates/providers/openai/tests/provider/contract/correlation.rs)

### 三方模型目录格式

API Key 上游支持标准 OpenAI `data[].id` 列表和完整 Codex `models[]` 对象。
同时出现两个字段时，通过 `models` 条目中的原生身份字段识别格式；只有 `name` 等扩展元数据、空列表或 `null`
不会遮蔽标准 `data`。已声明原生身份的目录仍完整校验，不因条目错误回退为普通 ID 列表

原生目录保留推理能力、上下文限制、未知字段及显式空值；普通 ID 列表使用通用画像，不推断缺失能力。
完整对外合同见[模型目录](api.md#模型目录)

| 职责 | 代码与回归入口 |
| --- | --- |
| Chat 入口、校验和交付 | [API chat](../backend/crates/gateway-api/src/openai/chat/http.rs)、[入口测试](../backend/crates/gateway-api/tests/openai/chat/http.rs) |
| 纯协议转换 | [Chat request](../backend/crates/gateway-protocol/src/openai/chat/request.rs)、[response](../backend/crates/gateway-protocol/src/openai/chat/response.rs)、[stream](../backend/crates/gateway-protocol/src/openai/chat/stream.rs)、[协议测试](../backend/crates/gateway-protocol/tests/openai/chat/request.rs) |
| 上游目录判别及校验 | [transport/catalog.rs](../backend/crates/providers/openai/src/transport/catalog.rs)、[credential/catalog 测试](../backend/crates/providers/openai/tests/credential/catalog/mod.rs) |

### 原生模型资格

账号级模型映射与全局映射共同冻结在路由计划中，重试和保底使用各自账号的目标模型与能力，
账号映射按左侧请求模型检查本地模型政策，实际目标仍受 Provider 能力与权限约束，目录例外遵循[账号模型限制](api.md#账号模型限制)。
配置 revision 竞争时完整重读，不将旧授权与新模型映射混用，详见 [路由与账号范围](architecture.md#6-路由账号范围与-continuation)。
同轮全量请求在缺少本地记录时保留客户端 turn state，确认换轮或换号时清除，不放宽原生续接或跨账号状态复用；
客户端 trace 在未确认换号时保持原值，安装身份默认由选中账号持有，Key 可显式固定安装 ID 或按 Key 与账号派生 Seed，见 [请求头与身份](api.md#请求头与身份)

原生账号先满足本地模型政策，再参与权重、亲和或固定账号选择。
OpenAI 精确白名单可授权目录外模型；账号映射复用同账号冻结的请求名授权与目标，其他 OpenAI 账号及 xAI 仍按有效目录过滤。
OpenAI OAuth 按已知套餐隔离目录，API Key 按账号及凭据版本隔离；未知套餐或没有有效目录时交由上游验证。
明确拒绝模型只冷却该账号与模型 30 分钟，凭据变化后旧冷却失效，不扩大为账号级冻结或放宽续接换号限制

| 职责 | 代码与回归入口 |
| --- | --- |
| 原生模型资格 | [OpenAI selector](../backend/crates/providers/openai/src/credential/selector.rs)、[资格回归](../backend/crates/providers/openai/tests/provider/contract/model_account_eligibility.rs) |

## 请求记录与诊断

### 请求审计与用量范围

概览页的请求明细默认显示全部请求审计。
管理列表 `scope` 区分默认用量、全部、成功、错误和重试。错误包含失败、未完成与取消，可单独筛选失败或未完成。
概览请求明细与使用统计共用[日期选择](../frontend/src/composables/useUsageTimeRange.ts)，历史范围与 Key 用量页的上限分开维护。
Key 用量页的错误范围仅包含失败与未完成，不能将两类页面的错误谓词合并。
分页、总数和定位页复用同一范围条件；统计概览继续使用其用量口径，明细筛选不改动概览

结果列显示真实请求结果、必要的尝试次数和错误摘要，未完成错误支持悬浮或点击查看。
尝试次数包含首次，不把“允许重试”的决策当作已经发生的重试。
明细支持模型执行 ID 包含匹配和完整时间关键词，`HH:mm:ss` 使用部署时区今天，
`YYYY-MM-DD HH:mm:ss` 使用指定日期，整秒匹配覆盖该秒内毫秒，时间关键词优先于日期选择器。
无效或未完成时间保持普通文本搜索

免费输入计数与真实缺价分别统计，撤销已投影的跨界请求时沿用入桶分类。保留按开始时间和完成时间查询的两种口径，见[统计回归](../backend/crates/gateway-store/tests/postgres/analytics.rs)和[账号窗口回归](../backend/crates/gateway-store/tests/postgres/provider_accounts/mod.rs)

查询字段与统计边界见[请求字段与筛选](api.md#请求字段与筛选)和[记录范围与统计口径](api.md#记录范围与统计口径)

### 页面诊断与下载

详情保留页面时间线、关联失败或恢复请求、WebSocket 历史重放诊断及实际尝试链，下载由服务端导出，格式为 `schemaVersion: 6`。
传输失败提示区分底层错误类别，并在已有证据下显示连接复用、年龄、最近活动及最后事件。
旧记录缺少底层分类时提示证据不足，不补造精确根因

重试诊断保留门禁阻断原因、预算和退避；`retry.decided` 与后续 `attempt.started` 分开解释。
导出时环境不能代替事发配置，`availability.gaps` 和 best-effort 尝试投影必须保留。
凭据、认证头和账号联系信息由现有后端规则脱敏，任意业务内容不能视为已经自动安全处理

接口与脱敏边界见[诊断与恢复关联](api.md#诊断与恢复关联)

| 职责 | 代码与回归入口 |
| --- | --- |
| 查询范围与时间关键词 | [observability/query.rs](../backend/crates/gateway-api/src/admin/observability/query.rs)、[Store 查询](../backend/crates/gateway-store/src/postgres/observability/queries/usage.rs)、[API 测试](../backend/crates/gateway-api/tests/admin/observability/response.rs)、[分页测试](../backend/crates/gateway-store/tests/postgres/usage_paging.rs) |
| Key 侧范围隔离 | [key_usage.rs](../backend/crates/gateway-admin/src/use_case/key_usage.rs)、[Key API 测试](../backend/crates/gateway-api/tests/key_usage/mod.rs) |
| 导出与页面证据 | [export/mod.rs](../backend/crates/gateway-api/src/admin/observability/export/mod.rs)、[UsageDetailModal.vue](../frontend/src/views/dashboard/components/UsageDetailModal.vue)、[UsageReplayDiagnosis.vue](../frontend/src/views/dashboard/components/UsageReplayDiagnosis.vue)、[RequestDiagnosticsPanel.vue](../frontend/src/views/dashboard/components/RequestDiagnosticsPanel.vue)、[RequestTransportFailure.vue](../frontend/src/views/dashboard/components/RequestTransportFailure.vue) |

## 管理端交互

下表只描述本仓库当前的页面选择；视觉主题和基础组件约束仍以[管理端主题](theme.md)为准

| 页面 | 当前选择 | 维护入口 |
| --- | --- | --- |
| 使用统计 | 当日指标与账号运行状态在前，请求健康、热点诊断、响应性能与成本效率直接展开，使用趋势和通用上游身份在底部 | [usage/index.vue](../frontend/src/views/usage/index.vue) |
| 表格列宽 | 点击标尺后拖动表头分隔线，也可聚焦分隔线后用左右键调整。保存后按表格和列标识在当前浏览器记忆，Esc 放弃草稿。单独恢复列宽保留显隐与顺序，列设置的重置同时清除宽度偏好 | [useTableWidths.ts](../frontend/src/composables/useTableWidths.ts)、[TableWidthControl.vue](../frontend/src/components/TableWidthControl.vue) |
| 请求表格 | 请求时间靠前，收紧列宽；客户端列显示原始 User-Agent，最多两行，悬浮查看完整值 | [columns.ts](../frontend/src/components/usage/shared/columns.ts)、[UsageRecordsTable.vue](../frontend/src/components/usage/UsageRecordsTable.vue) |
| 账号 | 桌面账号列表占据页面剩余高度，批量编辑、导出和删除收纳到更多操作，启停调度开关紧邻状态，保留 WS 降级提示。列表、编辑和重新授权共用带保底标识的账号信息 | [accounts/index.vue](../frontend/src/views/accounts/index.vue)、[AccountSchedulingSwitch.vue](../frontend/src/views/accounts/components/AccountSchedulingSwitch.vue)、[AccountIdentityCell.vue](../frontend/src/views/accounts/components/AccountIdentityCell.vue)、[AccountIdentityCard.vue](../frontend/src/views/accounts/components/AccountIdentityCard.vue) |
| 账号连接测试 | 状态旁的心电图只从当前账号显式勾选的模型中随机选择一个，不回退到完整目录或其他账号。允许不同行并行测试，同一账号与手动测试共用防重复检查 | [useAccountConnectionTest.ts](../frontend/src/views/accounts/composables/useAccountConnectionTest.ts) |
| 并发明细 | 显示当前占用与并发上限，提供手动刷新并保留每 5 秒自动刷新 | [AccountConcurrencyModal.vue](../frontend/src/views/accounts/components/AccountConcurrencyModal.vue)、[useAccountConcurrency.ts](../frontend/src/views/accounts/composables/useAccountConcurrency.ts) |
| Dashboard | 请求健康时间线下方直接展示请求明细，明细筛选与分页独立于统计刷新 | [DashboardContent.vue](../frontend/src/views/dashboard/components/DashboardContent.vue) |
| 列表与表单 | 账号及 API Key 排序偏好保存在当前浏览器；密钥表单按字段校验，校验失败时滚动并聚焦错误字段 | [useTableSort.ts](../frontend/src/composables/useTableSort.ts)、[ApiKeyFormModal.vue](../frontend/src/views/keys/components/ApiKeyFormModal.vue) |
| 设置草稿 | 基础设置与备份草稿有未保存改动时，离开设置区域需要确认，取消离开保留输入，关闭或刷新页面使用浏览器原生提醒 | [useSettingsLeaveGuard.ts](../frontend/src/views/settings/composables/useSettingsLeaveGuard.ts)、[useBackupSettings.ts](../frontend/src/views/settings/composables/useBackupSettings.ts) |
| 导航 | 侧边栏隐藏主题设置入口，保留主题页面和路由；移动端侧栏支持 Tab 焦点循环、Esc 关闭及关闭后恢复焦点 | [布局](../frontend/src/layout/index.vue)、[AppSidebar.vue](../frontend/src/layout/components/AppSidebar.vue) |

出口检测区分显式代理和直连的失败文案，显式代理连接失败不能偷偷改为直连。
管理员 API 保留 `/api/admin/proxies/probe/direct`，返回网关直连出口与地区；前端 API 封装不代表页面已有独立按钮。
批量代理创建、测试等上游能力仍使用逐项结果，不能仅看批次 HTTP `200`

出口实现与测试见 [proxy_probe.rs](../backend/crates/gateway-host/src/proxy_probe.rs)、[proxies.rs](../backend/crates/gateway-api/src/admin/proxies.rs)及[出口探测测试](../backend/crates/gateway-host/tests/proxy_probe.rs)

## 迁移与备份

本发行线保留自己的迁移编号及已发布文件，不能用上游同编号文件覆盖，也不能修改数据库 checksum 绕过校验

| 文件 | 当前责任 |
| --- | --- |
| `0032_request_history_retention.sql` | 请求历史保留与统计维护结构 |
| `0033_table_naming.sql` | 既有表命名适配 |
| `0034_group_image_and_scheduling.sql` | 分组生图权限与调度默认值适配 |
| `0035_proxy_and_reset_credits.sql` | 代理 WS 容量和重置卡自动化结构 |
| `0036_account_credits_policy.sql` | `allow_credits` 与条件额度事实 |
| `0037_account_scheduling_role.sql` | `scheduling_role`，既有账号默认常规用途 |
| `0038_recovery_attempts.sql`、`0046_recovery_rotation_attempts.sql` | 初始尝试默认 4，其他普通账号合计尝试默认 1，两项之和最多 31 |
| `0039_email_alerts.sql` | 邮件告警设置与可靠投递状态 |
| `0040_quota_alerts.sql` | OAuth 额度预警检查进度与周期去重 |
| `0041_account_error_protection.sql` | 账号错误保护设置、规则和保护 revision；移除旧容量冻结设置列 |
| `0042_client_key_portable_history.sql` | Client Key 可移植历史开关，默认关闭 |
| `0043_cpr_link.sql` | 历史保留列与 8 MiB 账号额度 JSON 上限，兼容约束见 [升级与回退](../backend/migrations/README.md#升级与回退) |
| `0044_retry_after_wait_limit.sql` | 单次上游建议等待上限，默认 240 秒 |
| `0065_newapi_token_affinity.sql`、`0066_newapi_token_affinity_initial_account.sql` | New API Token 切换规则与首次账号条件，上游同编号迁移不能覆盖 |
| `0067_prompt_rewrite_rules.sql`、`0068_account_platform_icons.sql` | 提示词改写规则与账号图标，沿用本发行线的编号 |
| `0071_newapi_token_account_bindings.sql` | New API Token 永久绑定，独立于 Redis 观测与计数轮次 |
| `0072_overload_retry.sql` | OpenAI 过载等待超限策略与同账号间隔，旧客户端省略时保留现值 |
| `0073_newapi_token_affinity_failure_fallback.sql` | New API Token 全局和独立规则的目标故障分流开关 |

实际文件和冻结摘要见[迁移目录](../backend/migrations/README.md#冻结规则)。
业务备份沿用当前精简归档合同；下载已有 PostgreSQL custom 归档时保留 `.dump` 扩展，不将其误标为 `.sql.gz`。
恢复必须按真实格式选择 `pg_restore` 或 gzip 解压后 `psql`，步骤见[人工恢复数据库](../deploy/README.md#人工恢复数据库)

人工创建备份、请求删除和连接测试的审计分类沿用统一的变更审计模型；创建或状态迁移与审计事件在同一数据库事务内提交，失败时一起回滚。
保留策略触发的自动删除不伪造管理员审计上下文。更新、回滚和自重启操作共用主机级互斥状态，受理自重启后继续持有跨进程锁，避免更新产物处于替换中时启动新进程

归档命名入口为 [build_download_file_name](../backend/crates/gateway-admin/src/model/backup/mod.rs)，回归见[备份用例测试](../backend/crates/gateway-admin/tests/use_case/backup.rs)

## 发行与协作

### 发行身份和恢复

- 安装、Compose、管理端在线更新及 GHCR 使用 `lqy007700/codex-proxy-rs`，维护和常规发行在 `main`
- 发行采用上游基线加 `+lqy007700.vN`，同基线递增迭代号，升级基线后重置为 `v1`；排序与旧格式兼容见[版本规则](../deploy/README.md#版本命名与升级规则)
- 当前平台清单仅发布 Linux amd64，不据此推断源码不支持其他平台
- Release 工作流绑定 tag 中的版本和源码，完整检查通过后发布；同 tag 失败恢复只复用已核验、身份匹配且未过期的原始构建产物
- 单平台 Buildx 镜像配置与多平台配置集合分别读取，读取镜像版本时沿用发行版本校验
- 发行不会自动部署运行实例；只触发工作流不能报告 Release 或镜像已经可用

操作合同见[版本与发布](development.md#版本与发布)，源码入口为 [release/publish](../release/publish)、
[release.yml](../.github/workflows/release.yml)、[publish-release.rb](../.github/scripts/publish-release.rb)和[发行测试](../release/tests/recovery.test.cjs)

### 协作规则

本仓库保留自己的 `AGENTS.md`、`CONTRIBUTING.md` 和 `.agents` 技能入口，按当前任务加载，规则差异单独评估。
审查默认只读，修复、提交推送、发版和部署分别按用户授权执行；未采用 Dependabot 对受保护工作流的修改豁免。
开发与审查保留问题依据、自审、实际界面证据、中文解释及 AI 实际模型披露要求

规则入口见[贡献与审查](../CONTRIBUTING.md)、[仓库协作说明](../AGENTS.md)和[规则保护工作流](../.github/workflows/rules.yml)

## 维护与验证

维护本清单时对照已合并上游基线的最终差异，而非把所有历史提交标题都当成现有功能。
当前行为若已撤回、被新实现替代或与上游一致，应从二开清单移除；上游新提交只有合并并验证后才能计入当前能力。
接口细节就地更新 API 文档，状态所有权更新架构，操作更新部署文档，本索引只保留必要摘要和入口

| 改动范围 | 回归重点 |
| --- | --- |
| 恢复与调度 | 默认和边界次数、普通池轮询、保底、无候选、原账号不可用、共享预算、原生续接、取消与截止时间 |
| 点数和角色 | 默认值、更新与导入保留、备份恢复、Store 映射及冻结快照 |
| WebSocket 状态 | 账号隔离、空闲清除、手动恢复和旧在途写入 |
| 协议兼容 | Chat JSON/SSE/工具/错误、输出预算边界、混合模型列表及原生元数据完整性 |
| 审计与界面 | Admin/Key 范围差异、分页与计数、时间关键词、错误与关联请求，以及页面实际截图和交互 |
| 发行与迁移 | 冻结摘要、升级和真实归档恢复、单平台产物、同 tag 恢复身份及 Latest 规则 |

验证命令见[修改与验收](architecture.md#12-修改与验收)。现有测试入口不代表本次文档整理重新运行了全部测试，
具体执行结果、跳过项与运行证据留在对应任务报告中
