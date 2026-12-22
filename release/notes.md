# v3.67.0+lqy007700.v8

## 联网搜索兼容

- 使用 Codex OAuth 时，若请求显式指定 `reasoning.effort=minimal` 且顶层 `tools` 包含 `web_search`，网关在发送前将推理强度调整为 `low`，保留联网搜索工具。请求记录仍显示客户端原始强度，公开 API Key 请求不受此调整影响

## 升级说明

- 从 v3.67.0+lqy007700.v7 升级无需新增数据库迁移或调整配置
