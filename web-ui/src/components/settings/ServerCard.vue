<template>
  <div class="card">
    <h2>{{ t('server.head') }}</h2>
    <p v-if="server?.restart_needed" class="warn-text small" role="status">{{ t('server.pending', { url: runningAt }) }}</p>
    <p v-else class="hint">{{ t('server.later') }}</p>

    <div class="grid">
      <NumberField v-model="form.web_port" :label="t('server.port')" :hint="t('server.portHint')" :min="1" :max="65535" />
      <TextField v-if="!onlyHere" v-model="form.bind_address" :label="t('server.address')" :hint="t('server.addressHint')" />
    </div>
    <CheckField v-model="onlyHere" :label="t('server.onlyHere')" :hint="t('server.onlyHereHint')" />

    <div class="field key">
      <label class="field-label" :for="form.api_token ? keyId : undefined">{{ t('server.key') }}</label>
      <div ref="keyLine" class="line">
        <input v-if="form.api_token" :id="keyId" class="input mono" readonly :value="form.api_token" @focus="($event.target as HTMLInputElement).select()" />
        <span v-else class="small">{{ t(form.api_token === '' ? 'server.keyGone' : server?.api_token_set ? 'server.keySet' : 'server.keyNone') }}</span>
        <button v-if="form.api_token" type="button" class="btn btn--sm" @click="copyKey">{{ t('server.keyCopy') }}</button>
        <button v-if="form.api_token === undefined" type="button" class="btn btn--sm" @click="setKey(newKey())">{{ t('server.keyMake') }}</button>
        <button v-if="form.api_token === undefined && server?.api_token_set" type="button" class="btn btn--sm btn--ghost" @click="setKey('')">
          {{ t('server.keyRemove') }}
        </button>
        <button v-if="form.api_token !== undefined" type="button" class="btn btn--sm btn--ghost" @click="setKey(undefined)">
          {{ t('server.keyUndo') }}
        </button>
      </div>
      <p v-if="form.api_token" class="warn-text small">{{ t('server.keyNew') }}</p>
    </div>

    <details>
      <summary>{{ t('server.tech') }}</summary>
      <div class="grid">
        <div class="field">
          <label class="field-label" :for="hostsId">{{ t('server.hosts') }}</label>
          <textarea :id="hostsId" v-model="form.allowed_hosts" class="input mono" rows="3" spellcheck="false" />
          <p class="hint">{{ t('server.hostsHint') }}</p>
        </div>
        <div class="field">
          <label class="field-label" :for="originsId">{{ t('server.origins') }}</label>
          <textarea :id="originsId" v-model="form.allowed_origins" class="input mono" rows="3" spellcheck="false" />
          <p class="hint">{{ t('server.originsHint') }}</p>
        </div>
        <SelectField v-model="form.log_level" :label="t('server.logLevel')" :options="levels" />
        <NumberField v-model="form.retain_days" :label="t('server.logDays')" :hint="t('server.logDaysHint')" :min="0" :max="3650" />
      </div>
    </details>
  </div>
</template>

<script setup lang="ts">
/** The settings that decide who gets to the page at all. */
import { computed, ref, useId } from 'vue'
import CheckField from '../ui/CheckField.vue'
import NumberField from '../ui/NumberField.vue'
import SelectField from '../ui/SelectField.vue'
import TextField from '../ui/TextField.vue'
import { t } from '../../i18n'
import { isLoopback, newKey } from '../../lib/address'
import { stayNear } from '../../lib/focus'
import { copyText } from '../../lib/clipboard'
import { toast } from '../../lib/toast'
import { useConfigForm } from '../../composables/useConfigForm'
import { useStream } from '../../composables/useEventStream'

const { form } = useConfigForm()
const { config } = useStream()
const server = computed(() => config.value?.server)
const runningAt = computed(() => `${server.value?.running?.bind_address ?? ''}:${server.value?.running?.web_port ?? ''}`)

const [keyId, hostsId, originsId] = [useId(), useId(), useId()]

const saved = () => server.value?.bind_address ?? '127.0.0.1'
const onlyHere = computed({
  get: () => isLoopback(form.value.bind_address),
  // Back and forth ends where it began.
  set: (on) => {
    const mine = saved()
    form.value.bind_address = isLoopback(mine) === on ? mine : on ? '127.0.0.1' : '0.0.0.0'
  },
})

const levels = computed(() =>
  (['error', 'warn', 'info', 'debug', 'trace'] as const).map((value) => ({ value: value as string, label: t(`server.level.${value}`) })),
)

const keyLine = ref<HTMLElement | null>(null)
/** The button that was pressed is gone after it. */
const setKey = (key: string | undefined) =>
  stayNear(() => (form.value.api_token = key), () => keyLine.value?.querySelector<HTMLElement>('input, button'))
async function copyKey() {
  const ok = await copyText(form.value.api_token ?? '')
  toast(ok ? 'success' : 'error', t(ok ? 'server.keyCopied' : 'common.failed'))
}
</script>

<style scoped>
.grid {
  margin-top: var(--space-3);
}
.key {
  margin-top: var(--space-4);
}
.line {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.line .input {
  flex: 1 1 380px;
}
textarea {
  height: auto;
  resize: vertical;
}
details {
  margin-top: var(--space-4);
}
summary {
  width: fit-content;
  color: var(--text-secondary);
  font-size: var(--fs-sm);
  cursor: pointer;
}
</style>
