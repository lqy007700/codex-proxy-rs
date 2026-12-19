import type { RequestOptions } from '../request'
import request from '../request'

export type CallerIdentityPolicy = { mode: 'direct' } | { mode: 'newApi', sourceId: string, allowUnidentified: boolean }
export type CallerIdentity = { mode: 'direct', keyId: string } | { mode: 'newApi', sourceId: string, userId: string, tokenId: string } | { mode: 'unidentified', requestId: string }
export type AffinityScope = 'session' | 'token'
export type BindingDirective = { action: 'clear' } | { action: 'reassign' } | { action: 'target', accountId: string }
export interface IdentitySource { id: string, name: string, enabled: boolean }
export interface NewApiTokenIdentity { sourceId: string, userId: string, tokenId: string }
export interface PermanentAffinity { identity: NewApiTokenIdentity, accountId: string, clientKeyId: string | null, updatedAt: string, updatedAtDisplay: string, accountName: string | null, accountEnabled: boolean }
export function getPermanentAffinity(options: RequestOptions = {}) {
  return request<{ items: PermanentAffinity[] }>({
    url: '/api/admin/affinity/permanent',
    method: 'GET',
    ...options,
  })
}
export function savePermanentAffinity(data: { identity: NewApiTokenIdentity, clientKeyId: string | null, accountId: string | null, expectedAccountId: string | null }) {
  return request<{ saved: boolean }>({
    url: '/api/admin/affinity/permanent',
    method: 'POST',
    data,
    retry: false,
  })
}
export interface NewApiAffinityConfig { enabled: boolean, requestLimit: number, targetAccount: string | null, initialAccount?: string | null, allowFailureFallback: boolean }
export interface NewApiAffinityView { default: NewApiAffinityConfig, overrideConfig: NewApiAffinityConfig | null }
type NewApiAffinityRuleResponse = Omit<NewApiAffinityConfig, 'allowFailureFallback'> & { allowFailureFallback?: boolean }
export interface AffinitySession {
  tokenName?: string | null
  reference: string
  provider: string
  observation: { bindingScope?: AffinityScope, caller: CallerIdentity, clientKeyId: string, requestId: string, actualAccountId: string }
  accountId: string
  revision: string
  directive: BindingDirective | null
  firstObservedAtDisplay: string
  lastAdmissionAtDisplay: string
  expiresAtDisplay: string
  firstObservedAt: string
  lastAdmissionAt: string
  expiresAt: string
  active?: boolean
  /** Token 管理记录由管理员手动指定的目标账号；缺省或 false 表示自动调度 */
  manualTarget?: boolean
}
export interface AffinityFilters {
  bindingScope?: AffinityScope
  mode?: string
  sourceId?: string
  clientKeyId?: string
  userId?: string
  tokenId?: string
  provider?: string
  accountId?: string
  reference?: string
  requestId?: string
  status?: string
}
export interface AffinityPage { items: AffinitySession[], nextCursor: string | null, coverage: 'observedOnly' }
export interface AffinityResult { provider: string, reference: string, status: 'applied' | 'conflict' | 'rejected' | 'failed', message: string, auditRecorded: boolean }
export interface AffinityOperation {
  plan: {
    operationId: string
    directive: BindingDirective
    items: { session: AffinitySession, nextRevision: string, rejection: string | null }[]
    createdAtDisplay: string
    expiresAtDisplay: string
    createdAt: string
    expiresAt: string
  }
  results: Record<string, AffinityResult>
}

export function getAffinitySessions(params: AffinityFilters & { cursor?: string }, options: RequestOptions = {}) {
  return request<AffinityPage>({
    url: '/api/admin/affinity/sessions',
    method: 'GET',
    params,
    ...options,
  })
}
export function getIdentitySources(options: RequestOptions = {}) {
  return request<IdentitySource[]>({
    url: '/api/admin/affinity/sources',
    method: 'GET',
    ...options,
  })
}
export function saveIdentitySource(data: IdentitySource) {
  return request<{ saved: boolean }>({
    url: '/api/admin/affinity/sources/save',
    method: 'POST',
    data,
  })
}
function normalizeNewApiAffinityConfig(config: NewApiAffinityRuleResponse): NewApiAffinityConfig {
  return { ...config, allowFailureFallback: config.allowFailureFallback ?? false }
}

export async function getNewApiAffinityRule(identity: NewApiTokenIdentity | null, options: RequestOptions = {}): Promise<NewApiAffinityView> {
  const response = await request<{ default: NewApiAffinityRuleResponse, overrideConfig: NewApiAffinityRuleResponse | null }>({
    url: '/api/admin/affinity/newapi-rule',
    method: 'GET',
    params: identity ?? undefined,
    ...options,
  })
  return {
    default: normalizeNewApiAffinityConfig(response.default),
    overrideConfig: response.overrideConfig && normalizeNewApiAffinityConfig(response.overrideConfig),
  }
}
export function saveNewApiAffinityRule(data: { identity: NewApiTokenIdentity | null, clientKeyId: string | null, config: NewApiAffinityConfig | null }) {
  return request<{ saved: boolean }>({
    url: '/api/admin/affinity/newapi-rule',
    method: 'POST',
    data,
    retry: false,
  })
}
export function previewAffinity(data: { operationId: string, directive: BindingDirective, selection: { provider: string, reference: string, revision: string }[] }) {
  return request<AffinityOperation>({
    url: '/api/admin/affinity/preview',
    method: 'POST',
    data,
  })
}
export function applyAffinity(data: { operationId: string }) {
  return request<AffinityOperation>({
    url: '/api/admin/affinity/apply',
    method: 'POST',
    data,
    retry: false,
  })
}
export function getAffinityOperations(options: RequestOptions = {}) {
  return request<AffinityOperation[]>({
    url: '/api/admin/affinity/operations',
    method: 'GET',
    ...options,
  })
}
