<template>
  <div class="card">
    <h2>{{ t('tell.windows') }}</h2>
    <label class="switch">
      <span>{{ t('tell.windowsOn') }}<small class="hint">{{ t(canNotify ? 'tell.windowsHint' : 'tell.windowsNot') }}</small></span>
      <input type="checkbox" role="switch" :checked="here" :disabled="!canNotify" @change="turn($event.target as HTMLInputElement)" />
      <i aria-hidden="true" />
    </label>
    <p v-if="refused" class="warn-text small" role="alert">{{ t('tell.windowsRefused') }}</p>
  </div>

  <p v-if="unknown" class="card muted">{{ t('tell.old') }}</p>
  <form v-else-if="form" ref="all" class="stack" tabindex="-1" @submit.prevent="stay(save)">
    <p v-if="form.broken" class="card warn-text" role="alert">{{ t('tell.broken') }}</p>
    <div class="card">
      <h2>{{ t('tell.when') }}</h2>
      <label v-for="k in KINDS" :key="k" class="switch">
        <span>{{ t(`tell.${k}`, { gb: form.low_space_gb }) }}<small v-if="k === 'stopped' || k === 'job_done'" class="hint">{{ t(`tell.${k}Hint`) }}</small></span>
        <input v-model="form.events[k]" type="checkbox" role="switch" />
        <i aria-hidden="true" />
      </label>
      <CheckField v-model="form.event_log" :label="t('tell.eventLog')" />
      <div class="grid">
        <NumberField v-if="form.events.low_space" v-model="form.low_space_gb" :label="t('tell.lowSpaceGb')" :min="1" :max="1000000" />
      </div>
    </div>

    <div class="card">
      <label class="switch first">
        <span><strong>{{ t('tell.email') }}</strong></span>
        <input v-model="form.email.enabled" type="checkbox" role="switch" />
        <i aria-hidden="true" />
      </label>
      <template v-if="form.email.enabled">
        <div class="grid">
          <TextField v-model="to" :label="t('tell.to')" :hint="t('tell.toHint')" />
          <TextField v-model="form.email.from" :label="t('tell.from')" />
          <TextField v-model="form.email.host" :label="t('tell.host')" />
          <NumberField v-model="form.email.port" :label="t('server.port')" :min="1" :max="65535" />
          <SelectField v-model="form.email.security" :label="t('tell.security')" :options="securities" />
          <TextField v-model="form.email.user" :label="t('tell.user')" />
          <SecretField v-model="password" :label="t('tell.password')" :kept="form.email.password_set" :forgets="forgets.email" @forget="stay(() => forget('email'))" />
        </div>
        <TestLine :last="last('email')" :busy="busy" channel="email" :why="why" @test="stay(() => test('email'))" />
      </template>
    </div>

    <div class="card">
      <label class="switch first">
        <span><strong>{{ t('tell.webhook') }}</strong><small class="hint">{{ t('tell.webhookHint') }}</small></span>
        <input v-model="form.webhook.enabled" type="checkbox" role="switch" />
        <i aria-hidden="true" />
      </label>
      <template v-if="form.webhook.enabled">
        <div class="grid">
          <div class="field">
            <label class="field-label" :for="urlId">{{ t('tell.url') }}</label>
            <div class="line">
              <input :id="urlId" v-model="url" class="input" spellcheck="false" autocomplete="off" :placeholder="form.webhook.url_set ? t('tell.kept') : 'https://'" />
              <button v-if="form.webhook.url_set" type="button" class="btn btn--sm btn--ghost" @click="stay(forgetWebhook)">{{ t('tell.forgetUrl') }}</button>
            </div>
            <p v-if="form.webhook.url_set" class="hint">{{ t('tell.urlKept', { host: form.webhook.host ?? '' }) }}</p>
            <p class="hint">{{ t('tell.where') }}</p>
          </div>
          <SecretField v-model="secret" :label="t('tell.secret')" :kept="form.webhook.secret_set" :forgets="forgets.webhook" @forget="stay(() => forget('webhook'))" />
        </div>
        <TestLine :last="last('webhook')" :busy="busy" channel="webhook" :why="why" @test="stay(() => test('webhook'))" />
      </template>
    </div>

    <div class="save">
      <span v-if="error" class="field-error" role="alert">{{ error }}</span>
      <span v-else :class="dirty ? 'warn-text' : 'muted'" role="status">{{ t(dirty ? 'settings.dirty' : 'settings.clean') }}</span>
      <span class="push" />
      <button v-if="dirty" type="button" class="btn btn--ghost" :disabled="!!busy" @click="stay(discard)">{{ t('settings.discard') }}</button>
      <button type="submit" class="btn btn--primary" :disabled="!!busy || !dirty">
        <AppIcon name="save" />{{ t(busy === 'save' ? 'settings.saving' : 'settings.save') }}
      </button>
    </div>
  </form>
  <p v-else class="card muted" role="status">{{ error || t('common.working') }}</p>
</template>

<script setup lang="ts">
/** Who is told, and by what, when something goes wrong while nobody looks. */
import { computed, onMounted, ref, useId } from 'vue'
import SecretField from './SecretField.vue'
import TestLine from './TestLine.vue'
import AppIcon from '../ui/AppIcon.vue'
import CheckField from '../ui/CheckField.vue'
import NumberField from '../ui/NumberField.vue'
import SelectField from '../ui/SelectField.vue'
import TextField from '../ui/TextField.vue'
import { t } from '../../i18n'
import { stayNear } from '../../lib/focus'
import { canNotify, notifying, setNotifying } from '../../lib/notify'
import { KINDS, useNotifications } from '../../composables/useNotifications'

const { form, to, password, url, secret, error, busy, unknown, dirty, forgets, load, discard, save, forget, forgetWebhook, test, last, why } = useNotifications()

const all = ref<HTMLElement | null>(null)
const stay = (work: () => unknown) => stayNear(work, () => all.value)

const urlId = useId()
const here = ref(notifying())
const refused = ref(false)
async function turn(box: HTMLInputElement) {
  const now = await setNotifying(box.checked)
  refused.value = now === 'refused'
  here.value = now === 'on'
  box.checked = here.value
}

const securities = computed(() => (['starttls', 'tls', 'none'] as const).map((value) => ({ value, label: t(`tell.security.${value}`) })))
onMounted(load)
</script>

<style scoped>
.stack {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}
.stack:focus {
  outline: none;
}
/* The field and what can be done with it. */
.field .line {
  display: flex;
  gap: var(--space-2);
}
.field .line .input {
  flex: 1;
  min-width: 0;
}
small {
  display: block;
}
.first {
  padding-top: 0;
  border-top: 0;
}
.grid {
  margin-top: var(--space-3);
}
.save {
  position: sticky;
  bottom: calc(-1 * var(--space-4));
  display: flex;
  align-items: center;
  gap: var(--space-2);
  margin: 0 calc(-1 * var(--space-4)) calc(-1 * var(--space-4));
  padding: var(--space-2) var(--space-4);
  border-top: 1px solid var(--border-subtle);
  background: var(--surface-panel-header);
  font-size: var(--fs-sm);
}
</style>
