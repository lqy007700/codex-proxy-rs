<script setup lang="ts">
import type { PromptRewriteRule } from '@/api'
import { ZButton, ZCard, ZEmpty, ZIconButton } from '@codex-proxy/ui'
import { ArrowDown, ArrowUp, Pencil, Plus, Trash2 } from '@lucide/vue'
import { shallowRef } from 'vue'
import RuleEditor from './RuleEditor.vue'

defineProps<{ disabled: boolean }>()
const rules = defineModel<PromptRewriteRule[]>({ required: true })
const open = shallowRef(false)
const editing = shallowRef<number | null>(null)
function edit(index: number | null) {
  editing.value = index
  open.value = true
}
function apply(rule: PromptRewriteRule) {
  const next = [...rules.value]
  if (editing.value === null)
    next.push(rule)
  else
    next[editing.value] = rule
  rules.value = next
}
function move(index: number, offset: number) {
  const next = [...rules.value]
  const target = index + offset
  if (target < 0 || target >= next.length) {
    return
  }
  const rule = next[index]!
  next[index] = next[target]!
  next[target] = rule
  rules.value = next
}
</script>

<template>
  <ZCard title="提示词改写" description="按列表顺序匹配并改写提示词">
    <template #actions>
      <ZButton :disabled="disabled" @click="edit(null)">
        <template #icon>
          <Plus class="size-4" />
        </template>添加规则
      </ZButton>
    </template>
    <template #body>
      <ZEmpty v-if="!rules.length" title="暂无改写规则" size="small" surface="none" />
      <ol v-else class="m-0 grid list-none gap-2 p-0">
        <li v-for="(rule, index) in rules" :key="index" class="flex min-w-0 items-center gap-3 rounded-z-lg bg-z-fill-quaternary px-3 py-2">
          <span class="text-z-sm text-z-text-secondary">{{ index + 1 }}</span>
          <div class="min-w-0 flex-1">
            <div class="truncate text-z-sm font-medium">
              {{ rule.name }}
            </div>
            <div class="truncate text-z-xs text-z-text-secondary">
              {{ rule.providers.length ? rule.providers.join('、') : '所有上游' }} · {{ rule.matchMode === 'prefix' ? '前缀' : '正则' }}
            </div>
          </div>
          <ZIconButton :disabled="disabled || index === 0" :aria-label="`上移 ${rule.name}`" @click="move(index, -1)">
            <ArrowUp class="size-4" />
          </ZIconButton>
          <ZIconButton :disabled="disabled || index === rules.length - 1" :aria-label="`下移 ${rule.name}`" @click="move(index, 1)">
            <ArrowDown class="size-4" />
          </ZIconButton>
          <ZIconButton :disabled="disabled" :aria-label="`编辑 ${rule.name}`" @click="edit(index)">
            <Pencil class="size-4" />
          </ZIconButton>
          <ZIconButton :disabled="disabled" :aria-label="`删除 ${rule.name}`" @click="rules = rules.filter((_, i) => i !== index)">
            <Trash2 class="size-4 text-z-error" />
          </ZIconButton>
        </li>
      </ol>
    </template>
  </ZCard>
  <RuleEditor v-model="open" :rule="editing === null ? undefined : rules[editing]" :disabled="disabled" @apply="apply" />
</template>
