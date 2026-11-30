alter table provider_accounts
    add column platform_icon text
    check (platform_icon is null or platform_icon in ('openai', 'xai', 'antigravity'));
