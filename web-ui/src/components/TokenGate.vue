<template>
  <form class="card gate" @submit.prevent="connect">
    <h2>{{ t('token.title') }}</h2>
    <p class="muted">{{ t('token.explain') }}</p>
    <input
      ref="input"
      v-model="value"
      type="password"
      class="input"
      autocomplete="off"
      :aria-label="t('token.label')"
      :placeholder="t('token.label')"
    />
    <p v-if="error" class="field-error" role="alert">{{ error }}</p>
    <button class="btn btn--primary" type="submit" :disabled="!value.trim() || checking">
      {{ t(checking ? 'token.checking' : 'token.connect') }}
    </button>
    <p class="hint">{{ t('token.onlyHere') }}</p>
  </form>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { t } from '../i18n'
import { useStream } from '../composables/useEventStream'

const emit = defineEmits<{ accepted: [] }>()
const { applyApiToken } = useStream()
const input = ref<HTMLInputElement | null>(null)
const value = ref('')
const error = ref('')
const checking = ref(false)

async function connect() {
  if (!value.value.trim() || checking.value) return
  error.value = ''
  checking.value = true
  try {
    const r = await applyApiToken(value.value)
    if (r === 'ok') {
      value.value = ''
      emit('accepted')
    }
    // What was typed stays: it is usually a paste that lost a character.
    else if (typeof r === 'number') error.value = t('token.status', { status: r })
    else error.value = t(r === 'rejected' ? 'token.rejected' : 'token.unreachable')
  } finally {
    checking.value = false
  }
}

onMounted(() => input.value?.focus())
</script>

<style scoped>
.gate {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--space-3);
  width: min(520px, 100%);
  margin: 8vh auto 0;
}
.gate h2 {
  margin: 0;
}
</style>
