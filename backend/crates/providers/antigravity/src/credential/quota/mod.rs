//! Antigravity 账号额度文档、刷新与调度投影入口

mod document;
mod service;

pub(crate) use service::{QuotaService, QuotaTask};

// agy 1.6.1 按这两个 ID 识别 Gemini Team
pub(crate) fn team_plan_display(id: &str) -> Option<&'static str> {
    match id.trim() {
        "ws-gemini-teams-standard-tier" => Some("Team Standard"),
        "ws-gemini-teams-premium-tier" => Some("Team Premium"),
        _ => None,
    }
}
