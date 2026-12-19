# 数据库迁移

sqlx 在服务启动、监听请求之前按编号执行迁移，并把文件 checksum 记入 `_sqlx_migrations`。
已应用迁移的字节与记录不一致时，服务会拒绝启动

迁移按递增编号组织，完整清单以本目录 SQL 文件和 `.frozen-sha256` 为准

## 命名约定

- 表名使用小写 `snake_case`，实体集合使用复数，配置与单例状态使用自然语义，如 `runtime_settings`、`request_analytics_build_state`
- 业务归属使用领域前缀，同一实体统一使用 `client_api_key`、`account_group`、`provider` 等术语，不添加 `tbl_` 等对象类型前缀
- 统计时间粒度使用 `15m`、`1h`、`1d`；只保存计数的表保留 `_counts` 后缀
- 表名调整时同步查询、函数体及所属索引和约束名称，已冻结迁移仍保持原样

## 冻结规则

- 同一大版本内，已合入 main 的迁移文件**按字节永久冻结**，包括注释和空白。schema 变更及错误修正都须新增编号迁移，使用 `alter` 或回填补偿；修改原文件会导致已部署实例重启时 checksum 失配，且没有自动恢复路径
- 跨大版本不支持在线升级，目标版本必须使用全新数据目录部署；此时可将已完成升级的 schema 折叠为新的初始化基线
- 支持连续升级的预发行线从首次发布起同样冻结迁移。alpha、beta、rc 到对应正式版必须保留
  已发布迁移的编号与字节；同一轮 exp 的后续发行也只能追加迁移。发布前以该发行线已发布版本
  的数据库验证升级路径，不能只与上一正式版比较。不同 exp 实验线之间、exp 与正式版之间
  不保证迁移历史兼容
- `.frozen-sha256` 使用 `sha256sum` 格式。新增迁移时在同一提交执行 `sha256sum 000N_xxx.sql >> .frozen-sha256` 入册；CI 校验文件字节、SQL 登记完整性及 PR 中清单只增不改

从迁移目录检查已登记文件：

```bash
cd backend/migrations
sha256sum --check --strict .frozen-sha256
```

遇到 checksum 不一致，先核对运行版本和文件来源；不要修改数据库中的 checksum 来绕过校验

本发行线的连续升级保留 `0032_request_history_retention.sql`、`0033_table_naming.sql` 和
`0034_group_image_and_scheduling.sql`，代理 WS 容量与重置卡自动化结构由 `0035_proxy_and_reset_credits.sql` 追加
不要把其他发行线相同编号的迁移文件放入此目录，也不要覆盖已有冻结记录

## 升级与回退

`0043_cpr_link.sql` 及其 checksum 保持冻结，`peer_sharing_json` 为历史保留列，运行时不读取或写入。
账号额度 JSON 存储上限为 8 MiB，原生额度和真实请求反馈继续使用现有存储合同。
旧互联快照不参与额度展示或调度，不自动清除已保存的耗尽状态；确认额度恢复后使用账号原有管理操作处理

已有 `0001`–`0043` 的本发行线通过 `0044_retry_after_wait_limit.sql` 增加单次上游建议等待上限，
现有设置默认 240 秒，其他设置保持原值

已有 `0001`–`0044` 的本发行线通过 `0045_account_model_mappings.sql` 增加账号模型映射，
已有账号默认无映射，继续使用原有全局映射和账号模型权限

已有 `0001`–`0045` 的本发行线通过 `0046_recovery_rotation_attempts.sql` 增加业务换号预算，
默认 1；已有初始账号尝试次数为 31 时初始化为 0，保留初始值并满足两项之和不超过 31 的约束。
其他设置保持原值，旧管理端省略新增字段时保留当前业务换号预算

已有 `0001`–`0046` 的本发行线通过 `0047_caller_identity.sql` 增加身份来源、Key 身份策略、
亲和操作日志及请求身份快照。既有 Key 默认直连，既有请求身份保持未知；启用可信转发须显式配置来源。
业务备份包含来源与 Key 策略，不包含可过期的亲和操作日志；Redis 会话及操作回执不属于数据库备份

`0048_retired_plugin_proxies.sql` 保留已有插件归档表，但运行时不读取或执行其中的代码与配置。
删除出站代理时，旧插件来源与制品上的代理引用自动清空，不删除原生账号、分组、Key 或用量数据。
已发布迁移与 checksum 继续保留，不能删除历史迁移或据此承诺旧二进制可以直接回退

`0049_preserve_client_key_ledger.sql` 解除预算窗口与费用事件对 Key 的级联删除，
删除凭据保留账本并支持已准入请求的迟到结算，其他 Key 与既有费用不变。
迁移前应排空或核对在途结算，保留一致性的全库备份；精简业务备份不包含费用事件，不能代替账本回退备份。

已有 `0001`–`0051` 的本发行线通过 `0052_account_quota_limits.sql` 保存账号通用额度窗口上限与本地暂停状态。
既有账号默认无上限且不暂停，点数支出、普通／保底用途、模型映射和会话设置保持原值。
阈值配置和已观测额度分别保存，业务备份包含两者；暂停状态不能代替上游真实额度事实

含 `account_warmup_schedule_time` 的数据库执行 `0053_account_warmup_cron.sql` 时删除旧时间计划并关闭预热，
已选模型和 UTC 执行游标保留。需要预热时，在运行设置中填写单条五段 Cron 并重新启用，旧时间表不自动转换

`0054_account_model_catalogs.sql` 保存各账号最后一次成功目录及凭据版本、套餐、ETag 与观测时间。
既有账号由后台任务逐步发现目录；新表不修改账号模型映射、额度、亲和或恢复设置。
账号删除时级联清理目录，身份变更后旧观测不参与恢复与选号，失败刷新不清除上次成功结果

已有 `0001`–`0054` 的本发行线追加 `0055` 和 `0056` 后，原有请求保留设置保持不变；额度重置优先的独立窗口系数默认为全零，保留原有排序

`0059_account_fast_mode.sql` 为账号增加 `fast_mode`，存量账号初始化为跟随客户端。
旧分组值保留但不再生效，不复制到账号。升级前请盘点依赖分组关闭 Fast 的流量，升级后应先为相关账号设置关闭，再恢复这部分流量

`0061_account_group_policies_and_openai_request_settings.sql` 为账号分组增加协作子代理开关与模型限制规则，为账号 `fast_mode` 扩展 `ultrafast` 选项，并在运行设置中增加 Codex 专用审核模型开关与 Codex OAuth 请求国家策略

`0062_quota_limit_window_and_settings_revision.sql` 为账号额度状态记录 `quota_limit_window_minutes`，并为运行设置增加独立乐观锁版本 `settings_revision`

`0063_request_plan_display.sql` 增加请求和运维事件的套餐展示快照，既有记录继续使用保存的套餐代码

`0064_openai_transport_settings.sql` 追加 OpenAI 路由头与 WebSocket 参数运行覆盖，既有部署无覆盖，继续使用 YAML 的启动值

`0065_newapi_token_affinity.sql` 保存 New API Token 的全局默认与独立覆盖，既有部署默认关闭、阈值为 50。规则随业务备份保存，与 Redis 绑定及其 TTL 独立

`0066_newapi_token_affinity_initial_account.sql` 为规则增加可选源账号，既有规则默认不限制首次账号。缺少首次账号记录的活动绑定遇到带源账号条件的规则时等待绑定 TTL 到期后重新判定

`0067_prompt_rewrite_rules.sql` 保存按顺序应用的提示词改写规则，既有设置默认空数组。
`0068_account_platform_icons.sql` 保存可选账号图标，既有账号默认沿用所属 Provider 图标
`0069_api_key_session_reset_recovery.sql` 保存 `api_key_session_reset_recovery` 开关，既有部署默认关闭，旧管理端省略该字段时保留当前值

`0070_response_model_timings.sql` 扩展请求观测校验，允许在 `timings.upstream.extensions` 保存可选的模型耗时。历史记录无需回填，包含扩展字段的记录需在应用该迁移后导入

`0071_newapi_token_account_bindings.sql` 保存单个 New API Token 的永久绑定，既有部署默认空表，临时指定不会自动转为永久绑定。恢复含此表的业务备份时须使用支持该迁移的版本

`0072_overload_retry.sql` 为运行设置追加过载处理方式与重试间隔，旧数据默认尝试换号，自定义间隔初值为 `[30, 60, 120]` 秒

上游 `v3.60.4` 的 `0053_openai_request_defaults.sql` 与本发行线的 `0053_account_warmup_cron.sql` 编号相同、校验和不同。已有本发行线迁移记录的数据库应继续使用本发行线的镜像

升级前停止写入并制作一致性备份。应用迁移后，旧二进制可能因迁移清单或数据合同拒绝启动，
不能把替换二进制视为完整回退，也不能修改 checksum 或删除迁移记录绕过检查。
需要回退时恢复匹配应用版本与数据库备份；恢复流量后产生的数据需另行处理，优先评估前向修复

## 本地测试库

`gateway-store` 的 PG/Redis 集成测试需要以下环境变量，未设置时在本地
静默跳过（CI 缺失则直接失败）：

```bash
export CPR_TEST_DATABASE_URL='postgres://<user>:<password>@127.0.0.1:5432/<db>'
export CPR_TEST_REDIS_URL='redis://:<password>@127.0.0.1:6379'
```

测试自建随机 schema / key 前缀做隔离，但仍应使用专用开发或测试实例，不要连接生产库。
凭据从自己的部署配置或 CI Secret 中读取，不要粘贴未脱敏的 `docker inspect` 输出。
环境变量未设置导致的跳过不算数据库测试通过

PostgreSQL 的临时 schema 测试连接使用异步提交，保留事务可见性、回滚和完整迁移检查
需要验证数据库崩溃后的持久性时，使用独立数据库与生产连接配置，不复用这类 fixture

运行包含 `StoreBundle` 初始化的完整集成测试时，两条测试 URL 都须包含密码，原始密码须满足
[Store 密码要求](../../deploy/README.md#手动安装)，在测试 URL 中按 URL 规则编码。
仅能连接数据库并不代表该初始化合同通过。专用服务使用对应测试密码，
并在测试进程中清除 `CPR_DATABASE_URL`、`CPR_REDIS_URL`、`CPR_DATABASE_PASSWORD` 和
`CPR_REDIS_PASSWORD`，避免启动配置被部署环境覆盖
