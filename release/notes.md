# v3.65.0+lqy007700.v5

## 功能新增

- 在运行设置「亲和策略」新增 `apiKeySessionResetRecovery`（API Key 会话失效重置）开关，默认关闭，支持在管理端随时启停
- 开启后，当 OpenAI API Key 账号收到上游 HTTP `409`、`code: "request_rejected"`、`type: "invalid_request_error"` 且错误消息指向会话不可用时，网关按 `(账号, 逻辑会话)` 递增会话代次重新派生出站会话标识，并在同一账号上静默重试 1 次，同时清除旧 `turn_state` 与加密推理项、保留可读消息与工具历史
- 恢复成功后同一窗口的后续轮次自动沿用新会话代次并保持 WebSocket 连接池隔离，增量续接请求则投影客户端完整重放信号；账号「恢复状态」会同步清除该账号的进程内会话代次

## 数据库与升级

- 包含迁移 `0069_api_key_session_reset_recovery.sql`，为 `runtime_settings` 增加 `api_key_session_reset_recovery` 字段（默认 `false`），既有部署无须手动调整配置，旧管理端省略该字段时保留当前设置值
