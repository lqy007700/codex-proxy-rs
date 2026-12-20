import type { AccountModelMappings } from '@/api'
import { isEqual } from 'es-toolkit'
import { accountModelIdError } from './modelAccess'

export interface AccountModelMappingRow {
  requestedModel: string
  upstreamModel: string
  enabled: boolean
}

export function accountMappingRows(mappings: AccountModelMappings): AccountModelMappingRow[] {
  return Object.entries(mappings).map(([requestedModel, value]) => ({
    requestedModel,
    upstreamModel: typeof value === 'string'
      ? value
      : value.target,
    enabled: typeof value === 'string',
  }))
}

export function changedAccountMappings(rows: AccountModelMappingRow[], original: AccountModelMappings): AccountModelMappings | undefined {
  const mappings: AccountModelMappings = Object.fromEntries(rows.map(({ requestedModel, upstreamModel, enabled }) => [
    requestedModel,
    enabled
      ? upstreamModel
      : { target: upstreamModel, enabled: false as const },
  ]))
  return isEqual(mappings, original)
    ? undefined
    : mappings
}

export function accountModelMappingsError(rows: AccountModelMappingRow[]): string | undefined {
  if (rows.length > 256)
    return '最多配置 256 条模型映射'
  const sources = new Set<string>()
  for (const row of rows) {
    if (!row.requestedModel || !row.upstreamModel)
      return '请完整填写请求模型和上游模型'
    if (accountModelIdError(row.requestedModel) || accountModelIdError(row.upstreamModel))
      return '模型映射需要有效的精确模型 ID，最多 256 字节，不支持通配符'
    if (sources.has(row.requestedModel))
      return '同一个请求模型只能配置一条映射'
    sources.add(row.requestedModel)
  }
}
