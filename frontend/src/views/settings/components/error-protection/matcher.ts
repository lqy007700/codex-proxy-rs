import type { ProtectionDraft, ProtectionGroupDraft } from './form'
import type { ProtectionCondition, ProtectionField, ProtectionRule } from '@/api/modules/settings/protection'
import { trimProtectionText } from './form'

export interface ProtectionTestFacts {
  provider: string | null
  status: string | null
  code: string | null
  type: string | null
  message: string | null
}

export interface ProtectionGroupMatchResult {
  group: ProtectionGroupDraft
  enabled: boolean
  matchedRules: ProtectionRule[]
}

const fieldByteLimits: Record<ProtectionField, number> = {
  provider: 1024,
  status: 3,
  code: 1024,
  type: 1024,
  message: 8192,
}

const textEncoder = new TextEncoder()

// 与 Rust eq_ignore_ascii_case / to_ascii_lowercase 一致，仅折算 ASCII 字母
function toAsciiLowerCase(value: string): string {
  return value.replace(/[A-Z]/g, ch => String.fromCharCode(ch.charCodeAt(0) + 32))
}

// 按完整 Unicode 标量值截断至指定 UTF-8 字节上限，避免拆分多字节字符
function utf8Prefix(value: string, maxBytes: number): string {
  if (textEncoder.encode(value).byteLength <= maxBytes)
    return value
  let bytes = 0
  let result = ''
  for (const ch of value) {
    const chBytes = textEncoder.encode(ch).byteLength
    if (bytes + chBytes > maxBytes)
      break
    bytes += chBytes
    result += ch
  }
  return result
}

function matchCondition(
  condition: ProtectionCondition,
  full: Record<ProtectionField, string | null>,
  observed: Record<ProtectionField, string | null>,
): boolean {
  const actualFull = full[condition.field]
  const actualObserved = observed[condition.field]
  return condition.values.some((rawCandidate) => {
    if (rawCandidate === null)
      return actualObserved === null && condition.operator === 'equals'
    if (actualObserved === null || actualFull === null)
      return false
    const candidate = condition.ignoreCase
      ? toAsciiLowerCase(trimProtectionText(rawCandidate))
      : trimProtectionText(rawCandidate)
    if (condition.operator === 'equals') {
      const target = condition.ignoreCase
        ? toAsciiLowerCase(actualFull)
        : actualFull
      return target === candidate
    }
    if (!candidate)
      return false
    const target = condition.ignoreCase
      ? toAsciiLowerCase(actualObserved)
      : actualObserved
    return target.includes(candidate)
  })
}

export function matchProtectionRule(
  rule: ProtectionRule,
  full: Record<ProtectionField, string | null>,
  observed: Record<ProtectionField, string | null>,
): boolean {
  return rule.conditions.length > 0
    && rule.conditions.every(condition => matchCondition(condition, full, observed))
}

export function matchProtectionGroups(
  policy: ProtectionDraft,
  facts: ProtectionTestFacts,
): ProtectionGroupMatchResult[] {
  const fields: ProtectionField[] = [
    'provider',
    'status',
    'code',
    'type',
    'message',
  ]
  const full = {} as Record<ProtectionField, string | null>
  const observed = {} as Record<ProtectionField, string | null>
  for (const field of fields) {
    const raw = facts[field]
    full[field] = raw === null
      ? null
      : trimProtectionText(raw)
    observed[field] = raw === null
      ? null
      : trimProtectionText(utf8Prefix(raw, fieldByteLimits[field]))
  }
  return policy.groups.map(group => ({
    group,
    enabled: group.enabled,
    matchedRules: group.rules.filter(rule => matchProtectionRule(rule, full, observed)),
  }))
}
