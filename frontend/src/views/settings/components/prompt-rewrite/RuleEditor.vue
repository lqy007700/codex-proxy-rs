<script setup lang="ts">
import type { PromptRewritePreviewResult, PromptRewriteRule } from '@/api'
import { ZButton, ZDialog, ZFormItem, ZInput, ZSelect, ZTextarea } from '@codex-proxy/ui'
import { ref, shallowRef, watch } from 'vue'
import { previewPromptRewrite } from '@/api'
import { useRequestState } from '@/composables/useRequestState'

const props = defineProps<{ rule?: PromptRewriteRule, disabled: boolean }>()
const emit = defineEmits<{ apply: [rule: PromptRewriteRule] }>()
const open = defineModel<boolean>({ required: true })
const draft = ref<PromptRewriteRule>({
  name: '',
  providers: [],
  matchMode: 'prefix',
  pattern: '',
  replacement: '',
})
const providers = ref('')
const sample = ref('')
const result = shallowRef<PromptRewritePreviewResult>()
const localError = shallowRef('')
const requestState = useRequestState()
const { loading, error } = requestState
const modes = [
  { value: 'prefix', label: '前缀' },
  { value: 'regex', label: '正则表达式' },
]
watch(open, (value) => {
  requestState.invalidate()
  error.value = ''
  localError.value = ''
  result.value = undefined
  if (value) {
    draft.value = props.rule
      ? {
          ...props.rule,
          providers: [...props.rule.providers],
        }
      : {
          name: '',
          providers: [],
          matchMode: 'prefix',
          pattern: '',
          replacement: '',
        }
    providers.value = draft.value.providers.join(', ')
    sample.value = ''
  }
})
watch([
  draft,
  providers,
  sample,
  () => props.disabled,
], () => {
  requestState.invalidate()
  result.value = undefined
  error.value = ''
  localError.value = ''
}, { deep: true, flush: 'sync' })
function prepared(): PromptRewriteRule | undefined {
  if (!draft.value.name.trim() || !draft.value.pattern) {
    localError.value = '请填写规则名称和匹配内容'
    return
  }
  return {
    ...draft.value,
    name: draft.value.name.trim(),
    providers: providers.value.split(',').map(value => value.trim()).filter(Boolean),
  }
}
async function test() {
  const rule = prepared()
  if (!rule || loading.value || props.disabled)
    return
  const id = requestState.start()
  try {
    const response = await previewPromptRewrite(rule, sample.value, { signal: requestState.signal, silent: true })
    if (requestState.isCurrent(id))
      result.value = response
  }
  catch (cause) { requestState.fail(id, cause) }
  finally { requestState.finish(id) }
}
function apply() {
  const rule = prepared()
  if (!rule || props.disabled || loading.value)
    return
  emit('apply', rule)
  open.value = false
}
</script>

<template>
  <ZDialog v-model="open" destroy-on-close :title="rule ? '编辑改写规则' : '添加改写规则'" width="52rem">
    <div class="grid gap-4">
      <ZFormItem label="规则名称">
        <ZInput v-model="draft.name" aria-label="规则名称" :disabled="disabled" />
      </ZFormItem>
      <ZFormItem label="上游范围">
        <ZInput v-model="providers" aria-label="上游范围" placeholder="留空表示所有上游，多个上游用英文逗号分隔" :disabled="disabled" />
      </ZFormItem>
      <ZFormItem label="匹配方式">
        <ZSelect v-model="draft.matchMode" aria-label="匹配方式" :options="modes" :disabled="disabled" />
      </ZFormItem>
      <div class="grid gap-4 sm:grid-cols-2">
        <ZFormItem label="匹配内容">
          <ZTextarea v-model="draft.pattern" aria-label="匹配内容" :rows="4" :disabled="disabled" />
        </ZFormItem>
        <ZFormItem label="替换内容（可留空）">
          <ZTextarea v-model="draft.replacement" aria-label="替换内容" :rows="4" :disabled="disabled" />
        </ZFormItem>
      </div>
      <ZFormItem label="测试文本">
        <ZTextarea v-model="sample" aria-label="测试文本" :rows="3" :disabled="disabled" />
      </ZFormItem>
      <ZFormItem v-if="result" :label="result.matched ? '已匹配，改写结果' : '未匹配，原文'">
        <ZTextarea :model-value="result.output" aria-label="测试结果" :rows="3" readonly />
      </ZFormItem>
      <p v-if="localError || error" role="alert" class="m-0 text-z-sm text-z-error">
        {{ localError || error }}
      </p>
    </div>
    <template #footer>
      <ZButton class="mr-auto" :loading="loading" :disabled="disabled || loading" @click="test">
        测试规则
      </ZButton>
      <ZButton @click="open = false">
        取消
      </ZButton>
      <ZButton type="primary" :disabled="disabled || loading" @click="apply">
        确定
      </ZButton>
    </template>
  </ZDialog>
</template>
