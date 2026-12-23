import type { UsageErrorFacts } from '@/api/modules/usage'

export type UsageErrorRecord = UsageErrorFacts & {
  provider: string | null
  logicalOutcome: string
}

// 只解释已记录的分类和关闭码，原始上游文案由详情保留
export function usageErrorSummary(record: UsageErrorRecord): string | null {
  if (record.websocketCloseCode != null) {
    if (record.websocketCloseCode === 1012)
      return '上游关闭连接（服务重启）'
    if (record.websocketCloseCode === 1013)
      return '上游关闭连接（稍后重试）'
    if (record.websocketCloseCode === 1009)
      return '上游因消息过大关闭连接'
    return '上游在响应完成前关闭连接'
  }

  if (record.errorOrigin === 'upstream' && record.errorCode?.trim().toLowerCase() === 'cyber_policy')
    return '上游检测到潜在网络安全风险'

  if (record.errorKind === 'process_interrupted')
    return '请求执行中断，未记录到最终结果'

  if (record.errorKind === 'continuation_recovery_required') {
    if (record.continuationUnavailableReason === 'reused_connection_lost'
      && record.upstreamConnectionExitReason === 'max_age_expired') {
      return '续接连接已到期，需要完整重发'
    }
    return '续接状态不可用，需要完整重发'
  }

  if (record.provider === 'openai') {
    switch (record.errorCode) {
      case 'previous_response_not_found':
        return '续接状态不可用，需要完整重发'
      case 'websocket_connection_limit_reached':
        return '上游连接已到时限，需要重新连接'
      case 'context_length_exceeded':
        return '上下文超过模型限制'
      case 'insufficient_quota':
        return '上游可用额度不足'
      case 'rate_limit_exceeded':
        return '上游请求频率受限'
      case 'server_is_overloaded':
        return '上游服务负载过高'
    }
  }

  for (const code of [record.errorKind, record.errorCode]) {
    switch (code) {
      case 'no_available_provider': return '没有可用的上游服务'
      case 'account_pool_quota_exhausted':
      case 'quota_exhausted': return '额度已耗尽'
      case 'upstream_capacity_unavailable': return '上游容量不足'
      case 'rate_limit_exceeded': return '请求频率受限'
      case 'invalid_request': return '请求参数无效'
      case 'upstream_connection_closed': return '上游连接已关闭'
      case 'upstream_timeout': return '上游请求超时'
      case 'timeout':
      case 'request_timeout': return '请求超时'
      case 'concurrency_queue_timeout': return '并发队列等待超时'
      case 'concurrency_queue_full': return '并发队列已满'
      case 'message_too_big': return '请求内容过大'
      case 'cancelled':
      case 'request_cancelled': return '请求已取消'
      case 'internal_error': return '内部错误'
    }
  }

  if (record.errorKind === 'rate_limited' || record.errorCode === 'rate_limited')
    return '请求受限'

  if (record.upstreamConnectionExitReason === 'upstream_close' || record.upstreamConnectionExitReason === 'normal_close')
    return '上游在响应完成前关闭连接'
  return null
}

export function usageErrorCode(record: UsageErrorFacts): string | null {
  return record.websocketCloseCode != null
    ? `WS ${record.websocketCloseCode}`
    : record.errorCode || record.errorKind
}
