# v3.70.0+lqy007700.v4

## 新增功能

- 管理 API 新增 `GET /api/admin/accounts/subscription`，支持按 `expectedProxyId` 独立查询 OpenAI 账号的订阅套餐、活跃/欠费状态与宽限截止时间，无需拉取个人资料
- 管理 API 新增 `POST /api/admin/queues`，支持批量查询账号（普通池与 Guardian 预留池）及 Client Key 的实时并发占用数（`inFlight`；单机进程内排队数 `waiting` 返回 `null`）

## 优化改进

- 长对话 Responses 请求按实际到达字节与发送字段控制上传缓冲扩容和编码容量，减少正文复制与内存峰值
- Linux 网关默认启用调优后的 `tikv-jemallocator`，加快请求结束后空闲内存回收
- 账号列表的周期用量（`CompletedAt` 口径）改为按快照与共享分桶计划批量查询，缩短不同重置时间账号并存时的加载耗时

## 问题修复

- Responses 出站边界（HTTP 成功/错误响应头、`response.metadata`、`codex.response.metadata` 与 WebSocket 错误事件）过滤单账号 `x-models-etag` / `x-model-etag`，修复官方 Codex 客户端因跨账号 ETag 不一致反复全量刷新模型列表导致的多会话并发等待问题；网关内部仍保留按账号 ETag 刷新目录
- 复用 OpenAI WebSocket 时隔离上一轮迟到的中断回执，并在前导事件已交付后保留客户端可见上游错误与重试头，避免账号额度耗尽后阻断客户端重放重试
- 并发更新 Codex 额度时保留已生效的调度上限与更新后的账号事实，写冲突时按最新策略重估，并拦截周额度提前重置后旧连接迟到的回退读数
- OpenAI 账号池全部耗尽时，本地额度上限暂停不再掩盖网关返回的 429 与池内最早已知重置时间提示
- 首页延迟摘要（首字 P95、总耗时 P95、输出速率 P50）改为基于所选时段全部有效样本分布计算，保留既有 `label` 线协议与 `retry_count` 趋势口径

## 升级说明

- 从 `v3.70.0+lqy007700.v2` 升级无需数据库迁移或新增必填配置
- Linux 镜像和二进制已内置 jemalloc 回收参数，原先仅用于调节网关堆回收的 `GLIBC_TUNABLES` 可移除；如需自定义回收策略请改用 `_RJEM_MALLOC_CONF`
- 选择性整合上游 `6e7b7729f..11fd864f0`（覆盖 `v3.70.1-rc.2` 至 `v3.70.1-rc.4`）的全部适用项，剥离插件运行时与集群中继改动；保留本仓库二开恢复预算、保底账号、Cron 预热、`allowCredits` 点数解耦、`DashboardScope`、`AccountUsageWindowBasis`、UI `v0.11.0` 与 Linux amd64 发行渠道
