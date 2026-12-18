import type { AccountModelTestKind } from '@/api'
import { ref, shallowRef } from 'vue'

interface CustomTemplate {
  label: string
  kind: AccountModelTestKind
  prompt: string
}

const storageKey = 'codex-proxy:model-test-templates'

export function isPromptTooLong(prompt: string) {
  return new TextEncoder().encode(prompt).length > 32768
}

function isTemplate(item: unknown): item is CustomTemplate {
  return !!item && typeof item === 'object'
    && 'label' in item && typeof item.label === 'string' && !!item.label.trim()
    && 'kind' in item && (item.kind === 'text' || item.kind === 'animation' || item.kind === 'image')
    && 'prompt' in item && typeof item.prompt === 'string' && !!item.prompt.trim() && !isPromptTooLong(item.prompt)
}

export function useModelTestTemplates() {
  const customTemplates = shallowRef<CustomTemplate[]>([])
  const storageError = ref('')
  let snapshot: string | null | undefined
  try {
    const stored = localStorage.getItem(storageKey)
    const items: unknown = stored === null
      ? []
      : JSON.parse(stored)
    if (!Array.isArray(items) || !items.every(isTemplate))
      throw new Error('题目格式无效')
    snapshot = stored
    customTemplates.value = items
  }
  catch {
    storageError.value = '无法读取此浏览器的自定义题目'
  }

  function persist(items: CustomTemplate[]) {
    if (snapshot === undefined)
      return false
    try {
      // 其他标签页可能已修改题库，避免用旧列表覆盖新题目
      if (localStorage.getItem(storageKey) !== snapshot) {
        storageError.value = '题目已在其他页面修改，请重新打开降智测试'
        return false
      }
      const data = JSON.stringify(items)
      localStorage.setItem(storageKey, data)
      snapshot = data
      customTemplates.value = items
      storageError.value = ''
      return true
    }
    catch {
      storageError.value = '保存失败，请检查浏览器存储权限和剩余空间'
      return false
    }
  }

  return {
    customTemplates,
    storageError,
    persist,
    storageReadable: snapshot !== undefined,
  }
}
