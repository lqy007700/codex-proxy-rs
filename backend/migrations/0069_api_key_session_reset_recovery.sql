-- 第三方 API Key 上游明确拒收旧会话时，允许按账号与会话重置标识同账号恢复，默认关闭
alter table runtime_settings
  add column api_key_session_reset_recovery boolean not null default false;
