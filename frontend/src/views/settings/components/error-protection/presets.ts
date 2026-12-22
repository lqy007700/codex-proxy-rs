import type { ProtectionGroupDraft } from './form'
import { cloneDeep } from 'es-toolkit'
import { generateRequestId } from '@/utils/operation'

export type ProtectionPresetKey = 'capacity_overload' | 'upstream_5xx' | 'account_ban' | 'claude_overload'

export interface ProtectionPreset {
  key: ProtectionPresetKey
  name: string
  description: string
  group: Omit<ProtectionGroupDraft, 'id'>
}

export const protectionPresets: ProtectionPreset[] = [
  {
    key: 'capacity_overload',
    name: '容量过载保护',
    description: 'OpenAI 过载或限速错误，冷却 2 小时后探测恢复',
    group: {
      name: '容量过载保护',
      enabled: true,
      threshold: 12,
      windowSeconds: 600,
      durationSeconds: 7200,
      probeEnabled: true,
      probeModel: '',
      rules: [
        {
          id: 'preset-capacity-overload-rule',
          name: 'OpenAI 容量过载',
          conditions: [
            {
              field: 'provider',
              operator: 'equals',
              values: ['openai'],
              ignoreCase: true,
            },
            {
              field: 'code',
              operator: 'equals',
              values: ['server_is_overloaded', 'slow_down'],
              ignoreCase: true,
            },
          ],
        },
      ],
    },
  },
  {
    key: 'upstream_5xx',
    name: '上游 5xx 抖动保护',
    description: '连续 5xx 服务端错误时短时冷却，到期自动恢复',
    group: {
      name: '上游 5xx 抖动保护',
      enabled: true,
      threshold: 15,
      windowSeconds: 300,
      durationSeconds: 600,
      probeEnabled: false,
      probeModel: '',
      rules: [
        {
          id: 'preset-upstream-5xx-rule',
          name: '上游 5xx 错误',
          conditions: [
            {
              field: 'status',
              operator: 'equals',
              values: ['500', '502', '503', '504'],
              ignoreCase: false,
            },
          ],
        },
      ],
    },
  },
  {
    key: 'account_ban',
    name: '账号风控速冻',
    description: '403 且含停用或封禁提示时立即冻结 24 小时',
    group: {
      name: '账号风控速冻',
      enabled: true,
      threshold: 1,
      windowSeconds: 600,
      durationSeconds: 86400,
      probeEnabled: false,
      probeModel: '',
      rules: [
        {
          id: 'preset-account-ban-rule',
          name: '403 账号停用或封禁',
          conditions: [
            {
              field: 'status',
              operator: 'equals',
              values: ['403'],
              ignoreCase: false,
            },
            {
              field: 'message',
              operator: 'contains',
              values: ['account_deactivated', 'suspended', 'banned'],
              ignoreCase: true,
            },
          ],
        },
      ],
    },
  },
  {
    key: 'claude_overload',
    name: 'Claude 过载保护',
    description: 'Anthropic 529 或过载错误，冷却 15 分钟后探测恢复',
    group: {
      name: 'Claude 过载保护',
      enabled: true,
      threshold: 8,
      windowSeconds: 300,
      durationSeconds: 900,
      probeEnabled: true,
      probeModel: '',
      rules: [
        {
          id: 'preset-claude-overload-status',
          name: 'Claude 529 状态码',
          conditions: [
            {
              field: 'provider',
              operator: 'equals',
              values: ['anthropic'],
              ignoreCase: true,
            },
            {
              field: 'status',
              operator: 'equals',
              values: ['529'],
              ignoreCase: false,
            },
          ],
        },
        {
          id: 'preset-claude-overload-type',
          name: 'Claude 过载错误类型',
          conditions: [
            {
              field: 'provider',
              operator: 'equals',
              values: ['anthropic'],
              ignoreCase: true,
            },
            {
              field: 'type',
              operator: 'equals',
              values: ['overloaded_error'],
              ignoreCase: true,
            },
          ],
        },
      ],
    },
  },
]

export function createProtectionGroupFromPreset(key: ProtectionPresetKey): ProtectionGroupDraft {
  const preset = protectionPresets.find(item => item.key === key)
  if (!preset)
    throw new Error(`未知错误保护预设：${key}`)
  const group = cloneDeep(preset.group)
  return {
    ...group,
    id: generateRequestId(),
    rules: group.rules.map(rule => ({
      ...rule,
      id: generateRequestId(),
    })),
  }
}
