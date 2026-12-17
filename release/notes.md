# v3.65.0+lqy007700.v11

## 新功能与改进

- OpenAI WebSocket 降级自动冷却恢复：普通传输失败耗尽重试预算后暂用 HTTP/SSE 并在 5 分钟（或上游更长 `Retry-After`）后由新请求重新尝试 WebSocket，握手 `426` 保持会话级 HTTP/SSE 降级，继续保留按账号与逻辑会话隔离及管理端手动恢复代次
- OpenAI 官方 Responses API 中断保护：API Key 连接官方 `api.openai.com/v1/responses` 时，网关在发送前本地拒绝生成期 `discard_partial_items` 中断并保持当前响应正常完成，避免上游断连；Codex OAuth 与第三方地址仍正常转发中断
- Codex OAuth 缓存断点兼容：在 HTTP 与 WebSocket 出站请求中自动省略 Codex OAuth 不支持的 `input` 级 `prompt_cache_breakpoint` 标记，同时保留 API Key 请求、深层工具／业务字段与出站插件写入的内容
- 账号列表增强与生图预设更新：支持按账号分组名称排序，新增默认隐藏的可选「代理」列（展示代理启用状态、出口地区国旗与悬停详情，保留未绑定或禁用时的直连语义），并更新常用生图模型快捷预设
- 前端构建依赖安全修复：升级 `vite` 至 `8.4.4`（修复 `GHSA-p4f5-76q4-ffq7`），保持 `@codex-proxy/ui` 锁定 `v0.11.0`

## 上游同步与兼容性

- 基于上游稳定版 `v3.65.0`（`11fe2359ebc75bc03c1ff7227e5ef9c3146d6a29`），核对至候选版 `v3.66.0-rc.4`（`78bf2ec46a6deb7a10c8ecc7164683da81134c77`）与 `upstream/main`（`f19b3c6b37fbbabc66afac32de264c6ed2e6a863`），选择性移植 `09036cc72`、`6d6d6b6c0`、`f157dbf95`、`302fef8af`、`59ecf765e` 及 `c227acfef` 的生图模型预设
- 保留本仓库的请求恢复预算、保底账号、账号亲和、API Key 会话失效重置、Chat Completions API 层转换、账号列表 `email` 排序、中文管理端定制布局及 UI `v0.11.0` 锁定

## 数据库与升级

- 无新增数据库迁移或配置变更，沿用 `v3.65.0+lqy007700.v5` 的数据库结构与运行设置
