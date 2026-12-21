# v3.67.0+lqy007700.v6

## 历史兼容恢复

- OAuth 在 `store: false` 下因未持久化明文 `reasoning` ID 触发同账号恢复并成功完成后，会在容量上限内整批缓存本次移除的明文推理 ID 摘要（超限时仅保留上游点名 ID），避免长会话包含多条失效明文 ID 时在后续每轮重复触发 404 与重试
- `provider.request.portable_history` 诊断事件新增 `removedInlineReasoningIds` 计数，并在 `provider.history_cache` 的 `merge_inline` 事件中如实记录本批写入条目数，便于排查明文推理 ID 预过滤与恢复缓存命中情况

## 升级说明

- 从 v3.67.0+lqy007700.v5 升级无需新增数据库迁移或调整配置，原有 `portableHistory` 开关、会话隔离作用域与 4096 项缓存上限保持不变
