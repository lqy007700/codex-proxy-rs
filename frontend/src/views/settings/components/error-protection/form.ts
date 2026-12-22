import type {
  AccountErrorProtection,
  ProtectionCondition,
  ProtectionField,
  ProtectionGroup,
  ProtectionOperator,
  ProtectionRule,
} from '@/api/modules/settings/protection'
import { cloneDeep } from 'es-toolkit'
import { generateRequestId } from '@/utils/operation'

export type ProtectionGroupDraft = Omit<
  ProtectionGroup,
  'threshold' | 'windowSeconds' | 'durationSeconds' | 'probeModel'
> & {
  threshold: number | null
  windowSeconds: number | null
  durationSeconds: number | null
  probeModel: string
}

export interface ProtectionDraft {
  enabled: boolean
  groups: ProtectionGroupDraft[]
}

export const protectionLimits = {
  groups: 16,
  rules: 32,
  totalRules: 64,
  conditions: 8,
  values: 16,
  name: 128,
  probeModel: 128,
  thresholdMin: 1,
  thresholdMax: 1000,
  windowMin: 60,
  windowMax: 3600,
  durationMin: 300,
  durationMax: 604800,
  textBytes: 64 * 1024,
} as const

export const protectionFieldLabels: Record<ProtectionField, string> = {
  provider: '平台',
  status: '状态码',
  code: '错误码',
  type: '错误类型',
  message: '错误信息',
}

export const protectionOperatorLabels: Record<ProtectionOperator, string> = {
  equals: '等于',
  contains: '包含',
}

export const protectionWindowPresets = [
  { label: '1 分钟', value: 60 },
  { label: '5 分钟', value: 300 },
  { label: '10 分钟', value: 600 },
  { label: '30 分钟', value: 1800 },
  { label: '1 小时', value: 3600 },
] as const

export const protectionDurationPresets = [
  { label: '5 分钟', value: 300 },
  { label: '15 分钟', value: 900 },
  { label: '1 小时', value: 3600 },
  { label: '2 小时', value: 7200 },
  { label: '24 小时', value: 86400 },
] as const

const textEncoder = new TextEncoder()

function exceedsCharacters(value: string, max: number): boolean {
  let length = 0
  for (const _ of value) {
    if (++length > max)
      return true
  }
  return false
}

function truncateCharacters(value: string, max: number): string {
  const chars = Array.from(value)
  return chars.length > max
    ? chars.slice(0, max).join('')
    : value
}

// 与服务端 char::is_whitespace 使用同一 Unicode 空白集合
export function trimProtectionText(value: string): string {
  return value.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, '')
}

function isValidLabel(value: string, max: number): boolean {
  return Boolean(trimProtectionText(value))
    && value === trimProtectionText(value)
    && !/\p{Cc}/u.test(value)
    && !exceedsCharacters(value, max)
}

export function createProtectionCondition(): ProtectionCondition {
  return {
    field: 'code',
    operator: 'equals',
    values: [''],
    ignoreCase: false,
  }
}

export function createProtectionRule(): ProtectionRule {
  return {
    id: generateRequestId(),
    name: '',
    conditions: [
      createProtectionCondition(),
    ],
  }
}

export function createEmptyProtectionGroup(): ProtectionGroupDraft {
  return {
    id: generateRequestId(),
    name: '',
    enabled: true,
    rules: [
      createProtectionRule(),
    ],
    threshold: 12,
    windowSeconds: 600,
    durationSeconds: 7200,
    probeEnabled: true,
    probeModel: '',
  }
}

export function duplicateProtectionGroup(group: ProtectionGroupDraft): ProtectionGroupDraft {
  const suffix = ' 副本'
  const baseName = trimProtectionText(group.name) || '未命名策略组'
  const name = `${truncateCharacters(baseName, protectionLimits.name - suffix.length)}${suffix}`
  return {
    ...cloneDeep(group),
    id: generateRequestId(),
    name,
    rules: group.rules.map(rule => ({
      ...cloneDeep(rule),
      id: generateRequestId(),
    })),
  }
}

export function toProtectionDraft(policy: AccountErrorProtection): ProtectionDraft {
  return {
    enabled: policy.enabled,
    groups: policy.groups.map(group => ({
      ...cloneDeep(group),
      probeModel: group.probeModel ?? '',
    })),
  }
}

export function toProtectionPayload(draft: ProtectionDraft): AccountErrorProtection {
  return {
    enabled: draft.enabled,
    groups: draft.groups.map(group => ({
      id: group.id,
      name: group.name,
      enabled: group.enabled,
      rules: cloneDeep(group.rules),
      threshold: group.threshold!,
      windowSeconds: group.windowSeconds!,
      durationSeconds: group.durationSeconds!,
      probeEnabled: group.probeEnabled,
      probeModel: trimProtectionText(group.probeModel) || null,
    })),
  }
}

export function protectionConditionError(condition: ProtectionCondition): string {
  if (!condition.values.length || condition.values.length > protectionLimits.values)
    return `每个条件需有 1～${protectionLimits.values} 个候选值`
  if (condition.operator === 'contains' && (condition.field !== 'message' || condition.values.some(value => value === null || !trimProtectionText(value))))
    return '包含匹配需填写非空白错误信息，不能选择字段缺失'
  const max = condition.field === 'message'
    ? 1024
    : 256
  if (condition.values.some(value => value !== null && exceedsCharacters(value, max)))
    return `候选值不能超过 ${max} 个字符`
  if (condition.field === 'status' && condition.values.some(value => value !== null && !/^[1-5]\d{2}$/.test(value)))
    return '状态码需为 100～599，或选择字段缺失'
  return ''
}

export function protectionRuleNameError(name: string): string {
  if (!isValidLabel(name, protectionLimits.name))
    return `名称需为 1～${protectionLimits.name} 个字符，不能包含首尾空白或控制字符`
  return ''
}

export function protectionGroupNameError(name: string): string {
  if (!isValidLabel(name, protectionLimits.name))
    return `策略组名称需为 1～${protectionLimits.name} 个字符，不能包含首尾空白或控制字符`
  return ''
}

export function protectionRuleConditionsError(conditions: ProtectionCondition[]): string {
  if (!conditions.length || conditions.length > protectionLimits.conditions)
    return `每条规则需有 1～${protectionLimits.conditions} 个条件`
  if (conditions.every(condition => condition.field === 'provider'))
    return '请添加状态码、错误码、错误类型或错误信息条件'
  return ''
}

export function protectionRuleError(rule: ProtectionRule): string {
  if (!isValidLabel(rule.id, protectionLimits.name))
    return '规则标识无效'
  const error = protectionRuleNameError(rule.name) || protectionRuleConditionsError(rule.conditions)
  if (error)
    return error
  for (const condition of rule.conditions) {
    const conditionError = protectionConditionError(condition)
    if (conditionError)
      return conditionError
  }
  return ''
}

export function protectionGroupError(
  group: ProtectionGroupDraft,
  existingGroupIds?: ReadonlySet<string>,
): string {
  if (!isValidLabel(group.id, protectionLimits.name))
    return '策略组标识无效'
  if (existingGroupIds?.has(group.id))
    return '策略组标识重复'
  const nameError = protectionGroupNameError(group.name)
  if (nameError)
    return nameError
  const { threshold, windowSeconds, durationSeconds } = group
  if (threshold === null || windowSeconds === null || durationSeconds === null)
    return '请完整填写策略组降级参数'
  if (!Number.isInteger(threshold) || threshold < protectionLimits.thresholdMin || threshold > protectionLimits.thresholdMax)
    return `失败阈值应为 ${protectionLimits.thresholdMin}～${protectionLimits.thresholdMax} 的整数`
  if (!Number.isInteger(windowSeconds) || windowSeconds < protectionLimits.windowMin || windowSeconds > protectionLimits.windowMax)
    return `计数有效期应为 ${protectionLimits.windowMin}～${protectionLimits.windowMax} 秒的整数`
  if (!Number.isInteger(durationSeconds) || durationSeconds < protectionLimits.durationMin || durationSeconds > protectionLimits.durationMax)
    return `冷却时长应为 ${protectionLimits.durationMin}～${protectionLimits.durationMax} 秒的整数`
  const probeModel = trimProtectionText(group.probeModel)
  if (exceedsCharacters(probeModel, protectionLimits.probeModel) || /\p{Cc}/u.test(group.probeModel))
    return `探测模型最多 ${protectionLimits.probeModel} 个字符，不能包含控制字符`
  if (!group.rules.length)
    return '每个策略组需至少包含 1 条匹配规则'
  if (group.rules.length > protectionLimits.rules)
    return `单个策略组最多添加 ${protectionLimits.rules} 条规则`
  const ruleIds = new Set<string>()
  for (const [index, rule] of group.rules.entries()) {
    if (ruleIds.has(rule.id))
      return `规则 ${trimProtectionText(rule.name) || index + 1} 标识重复`
    ruleIds.add(rule.id)
    const error = protectionRuleError(rule)
    if (error)
      return `${trimProtectionText(rule.name) || `规则 ${index + 1}`}：${error}`
  }
  return ''
}

export function protectionTextBytes(policy: ProtectionDraft): number {
  let bytes = 0
  for (const group of policy.groups) {
    bytes += textEncoder.encode(group.id).byteLength
    bytes += textEncoder.encode(group.name).byteLength
    bytes += textEncoder.encode(trimProtectionText(group.probeModel)).byteLength
    for (const rule of group.rules) {
      bytes += textEncoder.encode(rule.id).byteLength
      bytes += textEncoder.encode(rule.name).byteLength
      for (const condition of rule.conditions) {
        for (const value of condition.values) {
          if (value !== null)
            bytes += textEncoder.encode(value).byteLength
        }
      }
    }
  }
  return bytes
}

export function protectionTotalRules(policy: ProtectionDraft): number {
  return policy.groups.reduce((sum, group) => sum + group.rules.length, 0)
}

export function protectionSettingsError(policy: ProtectionDraft): string {
  if (policy.groups.length > protectionLimits.groups)
    return `最多添加 ${protectionLimits.groups} 个策略组`
  if (policy.enabled && !policy.groups.some(group => group.enabled))
    return '启用错误保护前，请至少启用一个策略组'
  const groupIds = new Set<string>()
  let totalRules = 0
  for (const [index, group] of policy.groups.entries()) {
    const error = protectionGroupError(group, groupIds)
    if (error)
      return `${trimProtectionText(group.name) || `策略组 ${index + 1}`}：${error}`
    groupIds.add(group.id)
    totalRules += group.rules.length
    if (totalRules > protectionLimits.totalRules)
      return `所有策略组规则总数不能超过 ${protectionLimits.totalRules} 条`
  }
  if (protectionTextBytes(policy) > protectionLimits.textBytes)
    return '所有策略组与规则文本合计超过 64 KiB UTF-8，请缩短内容或删减规则'
  return ''
}

export function formatProtectionDuration(seconds: number | null): string {
  if (seconds === null || !Number.isFinite(seconds) || seconds < 0)
    return ''
  const total = Math.floor(seconds)
  if (total >= 86400) {
    if (total % 86400 === 0)
      return `${total / 86400} 天`
    if (total % 3600 === 0)
      return `${Math.floor(total / 86400)} 天 ${(total % 86400) / 3600} 小时`
    return `${total} 秒`
  }
  if (total >= 3600) {
    if (total % 3600 === 0)
      return `${total / 3600} 小时`
    if (total % 60 === 0)
      return `${Math.floor(total / 3600)} 小时 ${(total % 3600) / 60} 分钟`
    return `${total} 秒`
  }
  if (total >= 60) {
    if (total % 60 === 0)
      return `${total / 60} 分钟`
    return `${Math.floor(total / 60)} 分 ${total % 60} 秒`
  }
  return `${total} 秒`
}

export function protectionRecoveryLabel(group: Pick<ProtectionGroupDraft, 'probeEnabled' | 'probeModel'>): string {
  if (!group.probeEnabled)
    return '到期自动恢复'
  const model = trimProtectionText(group.probeModel)
  return model
    ? `探测恢复（${model}）`
    : '探测恢复（自动选模）'
}

export function protectionGroupSummary(group: ProtectionGroupDraft): string {
  const threshold = group.threshold === null
    ? '-'
    : `${group.threshold} 次`
  const windowText = formatProtectionDuration(group.windowSeconds) || '-'
  const durationText = formatProtectionDuration(group.durationSeconds) || '-'
  return `${threshold} / ${windowText} · 冷却 ${durationText} · ${protectionRecoveryLabel(group)}`
}

export function protectionRuleSummary(rule: ProtectionRule): string {
  return rule.conditions.map((condition) => {
    const candidates = condition.values.slice(0, 2).map(value => value === null
      ? '字段缺失'
      : trimProtectionText(value) === ''
        ? '空文本'
        : `“${value.length > 60
          ? `${Array.from(value.slice(0, 120)).slice(0, 60).join('')}…`
          : value}”`).join(' 或 ')
    const values = condition.values.length > 2
      ? `${candidates} 或其他 ${condition.values.length - 2} 项`
      : candidates
    const summary = `${protectionFieldLabels[condition.field]}${protectionOperatorLabels[condition.operator]}${condition.values.length > 1
      ? `(${values})`
      : values}`
    return condition.ignoreCase
      ? `${summary}（忽略大小写）`
      : summary
  }).join(' 且 ')
}
