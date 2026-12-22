# v3.67.0+lqy007700.v9

## API Key 渠道联网搜索兼容

- 通过 API Key 向 Responses 上游发送请求时，若顶层 `reasoning.effort` 为 `minimal` 且 `tools` 包含 `type=web_search`，网关将出站推理强度调整为 `low`，保留工具列表和原始请求记录
- 此规则适用于 HTTP 和 WebSocket，不调整 Codex OAuth 或 Messages 上游的推理强度

## 升级说明

- 从 v3.67.0+lqy007700.v7 升级无需新增数据库迁移或调整配置
