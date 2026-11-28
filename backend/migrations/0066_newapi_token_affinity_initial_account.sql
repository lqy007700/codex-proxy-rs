-- 首次绑定账号条件与持久规则一起保存
alter table newapi_token_affinity_default add column initial_account text;
alter table newapi_token_affinity_overrides add column initial_account text;
