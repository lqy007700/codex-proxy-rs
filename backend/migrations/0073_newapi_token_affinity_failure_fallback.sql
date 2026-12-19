-- 为既有规则保留默认关闭的失败回退开关
alter table newapi_token_affinity_default add column allow_failure_fallback boolean not null default false;
alter table newapi_token_affinity_overrides add column allow_failure_fallback boolean not null default false;
