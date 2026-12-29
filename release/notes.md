# v3.70.0+lqy007700.v2

## OpenAI 与 WebSocket 传输

- 修复大体积分片上传（大于 1 MiB）在 WebSocket 发送中途被上游无状态码 `Close` 帧打断时重复尝试 WebSocket 导致数十秒延迟的问题；可回退请求改为同账号直接切换 HTTP/SSE，不触发账号会话降级
- 修复 `/v1/responses` HTTP 流式自动续接被上游 WebSocket 以 400 `unsupported_persisted_item_context` 拒绝时直接报错的问题，在允许重试范围内以原账号重发一次本轮完整输入
- OpenAI Responses 走上游 HTTP/SSE 时，连接、上传、等待响应头和读取错误正文共用 300 秒期限，收到成功响应头后按 300 秒流空闲重新计时
- 对齐 Codex OAuth Responses 的 HTTP 与 WebSocket 请求头顺序并保留重复扩展头
- 语音听写（`POST /v1/audio/transcriptions`）改为按原始 `multipart/form-data` 表单流式转发，并原样保留上游成功响应正文与 `Content-Type`
- 支持按 Responses HTTP 响应头及 WebSocket `codex.response.metadata` 的 `x-model-etag` 触发单账号模型目录刷新
- 确认 OpenAI 账号套餐变更且上游返回 `allowed=true` 与非触顶通用窗口时，立即解除旧套餐耗尽限制，无需等待旧窗口重置

## 观测、入口与排障修复

- 外部请求在 Client Key 频率、并发或排队阶段返回 429 时写入请求错误记录（`errorOrigin: proxy`，含准入耗时与空平台/账号信息），并排除出执行并发统计与单机启动 RPM 恢复
- 运维错误列表区分 `statusCode`（匹配客户端或上游）、`clientStatusCode` 与 `upstreamStatusCode` 独立筛选
- Codex Desktop 的 `version` 请求头与 User-Agent 中的 Core 版本重复时，改为按 User-Agent 中的应用版本后缀校验最低版本

## 升级说明

- 从 `v3.70.0+lqy007700.v1` 升级无需数据库迁移或新增必填配置
- 选择性整合上游 `v3.70.0..6e7b7729f`（含 `v3.70.1-rc.1`）的稳定修复，并补充超大 WebSocket 分片上传空关闭帧立即回退 HTTP/SSE 修复；保留二开恢复预算、保底账号、会话重置代次、`allowCredits` 策略、UI `v0.11.0` 与本仓库发行渠道
