create table newapi_token_account_bindings (
  source_id text not null references caller_identity_sources(id) on delete cascade,
  user_id text not null,
  token_id text not null,
  account_id text not null,
  client_key_id text not null,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now(),
  primary key (source_id, user_id, token_id)
);
