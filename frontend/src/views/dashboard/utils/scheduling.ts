import type { RequestTraceEvent, UsageRecordDetail } from '@/api'
import { usageAccountText } from '@/components/usage/shared/presenter'
import { isRecord } from '@/utils/data'

const blockers: Record<string, string> = {
  connection_budget_exhausted: '建连预算已用尽',
  connection_retry_requested: '已请求连接恢复',
  execution_effect_observed: '已发生外部副作用',
  required_account: '必须使用指定账号',
  continuation_active: '正在续接原请求',
  replay_barrier_reached: '已越过安全重放边界',
  delivery_pending: '有待交付的响应',
  ambiguous_send: '无法确认上游是否收到请求',
  provider_replay_unproven: '无法确认可安全重放',
  routing_budget_exhausted: '路由尝试次数已用尽',
}

const failures: Record<string, string> = {
  upstream_capacity_unavailable: '上游繁忙',
  unavailable: '服务不可用',
  no_eligible_account: '没有符合条件的账号',
  account_capacity_unavailable: '账号并发已满',
  concurrency_queue_full: '并发队列已满',
  concurrency_queue_timeout: '排队超时',
  quota_exhausted: '额度已用尽',
  rate_limited: '触发限流',
  transport: '上游传输异常',
  timeout: '请求超时',
  session_policy_restricted: '会话策略限制',
  invalid_request: '请求参数无效',
  permission_denied: '权限不足',
  unauthorized: '认证失败',
}

type Facts = RequestTraceEvent['data']

// 普通重放受限不代表续接、凭据或传输恢复也被禁止。这里只解释本次决策，不预测下一次执行。
function decisionText(data: Facts) {
  const target = isRecord(data.newapiTarget)
    ? data.newapiTarget
    : null
  if (data.retryable === true) {
    if (target?.rotating === true)
      return '允许故障临时分流'
    if (data.rotationRetry === true || (data.phase === 'prepare' && data.accountRotationRetry === true))
      return '允许换号重试'
    if (data.continuationRetry === true)
      return '允许续接恢复'
    if (data.requestRecovery === true)
      return '允许请求恢复'
    if (data.transportRecovery === true || data.connectionFallback === true)
      return '允许传输恢复'
    if (data.sameAccountRetry === true || data.transientRetry === true)
      return '允许原账号重试'
    return '允许重试'
  }
  if (data.retryable !== false)
    return '重试决策无法确认'

  const reasons: string[] = []
  if (data.retryProhibited === true)
    reasons.push('该错误禁止重试')
  if (data.middlewareRetrySuppressed === true)
    reasons.push('策略复核未通过')
  if (target?.failureFallbackAllowed === false)
    reasons.push('绑定目标不允许故障临时分流')
  if (data.clientRetrySuppressed === true)
    reasons.push('同轮失败已抑制瞬态重试')
  if (data.retryAfterExceeded === true)
    reasons.push('上游要求的等待时间超过上限')
  if (data.sameAccountRetryBlocked === true)
    reasons.push('原账号重试受限')
  if (data.boundedTransientRetriesRemaining === 0)
    reasons.push('瞬态重试预算已用尽')
  if (data.phase === 'prepare' && data.routingAttemptsRemaining === 0)
    reasons.push('路由尝试次数已用尽')
  if (data.downstreamCommitted === true)
    reasons.push('已提交下游响应')
  if (Array.isArray(data.ordinaryRetryBlockers)) {
    const labels = data.ordinaryRetryBlockers
      .filter((key): key is string => typeof key === 'string' && Object.hasOwn(blockers, key))
      .map(key => blockers[key])
    if (labels.length)
      reasons.push(`普通重试受限：${labels.join('、')}`)
  }
  return `不重试 · ${reasons.join('；') || '具体原因无法确认'}`
}

function failureText(kind: unknown) {
  return typeof kind === 'string' && Object.hasOwn(failures, kind)
    ? failures[kind]
    : ''
}

export function schedulingSummary(detail: UsageRecordDetail) {
  const events = detail.trace?.events ?? []
  const attempts = new Map((detail.attempts ?? []).map(attempt => [attempt.attemptIndex, attempt]))
  const selected = new Map<number, string>()
  const bindings = new Map<number, string>()
  const failed = new Map<number, string>()
  const decisions = new Map<number, string>()
  const preparation: { sequence: number, index: number, text: string }[] = []
  for (const { stage, attemptIndex, data, sequence } of events) {
    if (stage === 'account.selected' && typeof data.accountId === 'string')
      selected.set(attemptIndex, data.accountId)
    if (stage === 'account.affinity.permanent' && typeof data.targetAccountId === 'string')
      bindings.set(attemptIndex, data.targetAccountId)
    if (stage === 'attempt.started')
      failed.delete(attemptIndex)
    if (stage === 'attempt.failed')
      failed.set(attemptIndex, failureText(data.kind))
    if (stage !== 'retry.decided')
      continue
    // 准备失败不消耗实际尝试序号，后续选号可能复用同一序号。
    if (data.phase === 'prepare') {
      const text = [
        failed.get(attemptIndex),
        decisionText(data),
      ].filter(Boolean).join(' · ')
      preparation.push({ sequence, index: attemptIndex, text })
      failed.delete(attemptIndex)
    }
    else {
      decisions.set(attemptIndex, decisionText(data))
    }
  }

  const indices = new Set([
    ...attempts.keys(),
    ...selected.keys(),
    ...decisions.keys(),
    ...failed.keys(),
  ])
  const rows = [...indices].filter(index => index > 0 && index <= detail.attemptCount).sort((a, b) => a - b).map((index) => {
    const attempt = attempts.get(index)
    const accountId = selected.get(index) || attempt?.accountId
    const account = attempt && attempt.accountId === accountId
      ? usageAccountText(attempt)
      : accountId
    const outcome = attempt?.outcome ?? (failed.has(index)
      ? 'failed'
      : '')
    const failure = outcome === 'failed' || outcome === 'incomplete'
      ? failed.get(index) || failureText(attempt?.failureClass)
      : ''
    const target = bindings.get(index)
    const binding = target === accountId
      ? account
      : target
    return {
      index,
      accountId,
      account,
      binding,
      outcome,
      failure,
      decision: decisions.get(index),
    }
  })

  // 尝试明细为尽力采集。只比较连续序号的实际账号，不用绑定目标、换号许可或剩余预算补全缺口。
  let switches = 0
  const steps = rows.map((row, i) => {
    const next = rows[i + 1]
    let action = ''
    if (row.accountId && next?.index === row.index + 1 && next.accountId) {
      if (row.accountId === next.accountId) {
        action = '原账号重试'
      }
      else {
        switches++
        action = `换号至 ${next.account}`
      }
    }
    return { ...row, action }
  })
  const complete = rows.length === detail.attemptCount && rows.every(row => row.accountId)
  const cancelled = detail.logicalOutcome === 'cancelled'
  const terminal = cancelled
    ? detail.upstreamConnectionExitReason === 'client_cancelled'
      ? '客户端取消'
      : '请求已取消'
    : failureText(detail.errorKind)
  return {
    steps,
    preparation,
    switches,
    complete,
    terminal,
  }
}
