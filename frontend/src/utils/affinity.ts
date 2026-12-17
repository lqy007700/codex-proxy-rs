import type { Account } from '@/api'

export function keyAffinityHint(clear: boolean) {
  return clear
    ? '新会话恢复自动调度，已有会话保留当前绑定，本轮切换规则暂停'
    : '后续可换号的请求优先使用指定账号，目标不可用时可分流，本轮切换规则暂停'
}

export function affinityTargetDisabled(account: Account) {
  return !account.enabled || account.schedulingRole === 'fallback'
    || ['credential_invalid', 'account_banned'].includes(account.errorReason ?? '')
}
