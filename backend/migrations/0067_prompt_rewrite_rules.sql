ALTER TABLE runtime_settings
    ADD COLUMN prompt_rewrite_rules_json JSONB NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(prompt_rewrite_rules_json) = 'array');
