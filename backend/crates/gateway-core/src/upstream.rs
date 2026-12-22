//! 上游调用跨 Engine、Event、Error 与 Provider 共享的中立边界事实

use std::{fmt, num::NonZeroU32};

use crate::validation::{IdentifierError, validate_text};

#[derive(Clone, Copy)]
enum RecoveryStage {
    Initial,
    FinalBeforeDelivery,
    FinalAfterReplayablePrelude,
}

/// 仅在当前逻辑请求内搬运的 Provider 私有恢复数据，不进入诊断快照或持久化
#[derive(Clone)]
pub struct RequestRecoveryData {
    data: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    stage: RecoveryStage,
}

impl RequestRecoveryData {
    #[must_use]
    pub fn new<T: Send + Sync + 'static>(data: T) -> Self {
        Self {
            data: std::sync::Arc::new(data),
            stage: RecoveryStage::Initial,
        }
    }

    /// 允许同一 Provider 在普通请求恢复后再转换一次，失败后不再重试或换号
    #[must_use]
    pub const fn into_final_attempt(mut self) -> Self {
        self.stage = RecoveryStage::FinalBeforeDelivery;
        self
    }

    #[must_use]
    pub const fn is_final_attempt(&self) -> bool {
        !matches!(self.stage, RecoveryStage::Initial)
    }

    /// 仅用于上游明确拒绝输入的末次修复，仍受执行副作用与不可重放事件屏障约束
    #[must_use]
    pub const fn into_final_attempt_after_prelude(mut self) -> Self {
        self.stage = RecoveryStage::FinalAfterReplayablePrelude;
        self
    }

    pub(crate) const fn allows_committed_prelude(&self) -> bool {
        matches!(self.stage, RecoveryStage::FinalAfterReplayablePrelude)
    }

    #[must_use]
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.data.downcast_ref()
    }
}

impl fmt::Debug for RequestRecoveryData {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RequestRecoveryData(<provider-owned>)")
    }
}

/// 拨号目标只按主机与端口识别；认证、协议与连接上限不改变 TCP 入口
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyEndpoint {
    host: String,
    port: u16,
}

impl ProxyEndpoint {
    pub(crate) fn new(host: &str, port: u16) -> Self {
        Self {
            host: host.to_ascii_lowercase(),
            port,
        }
    }

    pub(crate) fn matches(&self, host: &str, port: u16) -> bool {
        self.port == port && host.eq_ignore_ascii_case(&self.host)
    }
}

impl fmt::Debug for ProxyEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ProxyEndpoint(<redacted>)")
    }
}

/// 上游是否可能已经收到业务 payload
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpstreamSendState {
    NotSent,
    Sent,
    Ambiguous,
}

impl UpstreamSendState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotSent => "not_sent",
            Self::Sent => "sent",
            Self::Ambiguous => "ambiguous",
        }
    }
}

/// 上游 transport 注册名称
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UpstreamTransport(String);

impl UpstreamTransport {
    /// 校验 transport 名称
    ///
    /// # Errors
    ///
    /// 名称无效时返回错误
    pub fn new(value: impl Into<String>) -> Result<Self, IdentifierError> {
        let value = value.into();
        validate_text(&value, 64, true, None)?;
        Ok(Self(value))
    }

    /// 返回 transport 名称
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Adapter 已明确分类为非 bearer 的不透明上游值
///
/// Core 不解释或校验内容，只通过自定义 [`Debug`] 避免它意外进入日志
/// 协议 adapter
/// 可在原客户端响应中读取原值
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct OpaqueUpstreamValue(String);

impl OpaqueUpstreamValue {
    /// 原样保存上游值
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 返回已经由 adapter 安全分类的原值
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for OpaqueUpstreamValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OpaqueUpstreamValue(<redacted-from-Debug>)")
    }
}

/// Provider 可为当前 attempt 选择的请求局部传输档位
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AttemptTransport {
    /// 使用 Provider 的默认传输策略
    #[default]
    Default,
    /// 固定账号重试 Provider 的首选传输；序号由 Provider 的独立预算驱动
    Retry(NonZeroU32),
    /// 使用 Provider 定义的备用传输
    Fallback,
}

/// Provider 从实际失败响应或错误事件提取的原始结构化字段
/// 不承载本地错误、状态推导、客户端文案改写或非结构化正文
#[derive(Clone, PartialEq, Eq)]
pub struct UpstreamFailureFields {
    pub status: Option<u16>,
    pub code: Option<String>,
    pub error_type: Option<String>,
    pub message: Option<String>,
}

impl fmt::Debug for UpstreamFailureFields {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UpstreamFailureFields")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}
