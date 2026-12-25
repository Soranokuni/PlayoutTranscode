<template>
  <div ref="root" :class="['table-wrap', { narrow }]">
    <table class="table">
      <thead>
        <tr>
          <th>{{ t('lib.name') }}</th>
          <th>{{ t('lib.status') }}</th>
          <th class="right">{{ t('lib.duration') }}</th>
          <template v-if="!narrow">
            <th>{{ t('lib.rating') }}</th>
            <th>{{ t('lib.folder') }}</th>
            <th>{{ t('lib.path') }}</th>
          </template>
          <th class="acts"><span class="sr">{{ t('lib.actions') }}</span></th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="a in visible" :key="a.uuid" :data-row="a.uuid" :class="{ 'is-active': a.uuid === selected }">
          <td class="name">
            <button type="button" class="open cut" :title="clipName(a)" :aria-current="a.uuid === selected || undefined" @click="$emit('select', a.uuid)">
              {{ clipName(a) }}
            </button>
          </td>
          <td class="states">
            <span :class="['chip', binned ? '' : TONE[a.status]]">{{ binned ? t('status.trashed') : statusOf(a) }}</span>
            <!-- Otherwise the file sits in the input folder, nothing happens,
                 and the service looks broken. -->
            <span v-if="a.retry_suppressed && !binned" class="chip tone-warn" :title="t('lib.heldHint', { why: verdict(a) })">
              {{ t('lib.held') }}
            </span>
          </td>
          <td class="right num">{{ a.duration_ms > 0 ? clock(a.duration_ms) : '—' }}</td>
          <template v-if="!narrow">
            <td>{{ ageOf(a) || '—' }}</td>
            <td class="cut folder" :title="folderOf(a)">{{ folderOf(a) }}</td>
            <td class="cut path muted" :title="a.current_path">{{ fileName(a.current_path) }}</td>
          </template>
          <td class="acts">
            <button
              v-if="a.retry_suppressed && !binned"
              type="button"
              class="btn btn--ghost btn--sm"
              :title="t('lib.tryAgainHint')"
              :disabled="busy.has(a.uuid)"
              @click="$emit('again', a)"
            >
              {{ t('lib.tryAgain') }}
            </button>
            <button v-if="binned" type="button" class="btn btn--ghost btn--sm" :disabled="busy.has(a.uuid)" @click="$emit('restore', a)">
              {{ t('db.restore') }}
            </button>
            <button v-else type="button" class="btn btn--ghost btn--sm" :title="t('lib.removeHint')" @click="$emit('remove', 'trash', a)">
              {{ t('lib.remove') }}
            </button>
            <button type="button" class="btn btn--ghost btn--sm" :title="t('lib.deleteHint')" @click="$emit('remove', 'purge', a)">
              {{ t('lib.delete') }}
            </button>
          </td>
        </tr>
      </tbody>
    </table>
    <div v-if="visible.length < clips.length" class="more">
      <button type="button" class="btn" @click="shown += STEP">{{ t('lib.more', { n: clips.length - visible.length }) }}</button>
      <span class="muted small num">{{ t('lib.shown', { n: visible.length, all: clips.length }) }}</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import { t } from '../../i18n'
import { ageOf, clipName, statusOf, TONE } from '../../lib/clips'
import { sayFinding } from '../../lib/findings'
import { clock, fileName } from '../../lib/format'
import { useKeptFocus } from '../../composables/useKeptFocus'
import type { AssetRecord } from '../../composables/useEventStream'

const props = defineProps<{
  clips: AssetRecord[]
  selected?: string
  of: string
  binned: boolean
  /** A clip is open beside the table, and says the rest. */
  narrow: boolean
  busy: Set<string>
}>()
defineEmits<{
  select: [uuid: string]
  again: [clip: AssetRecord]
  restore: [clip: AssetRecord]
  remove: [kind: 'trash' | 'purge', clip: AssetRecord]
}>()

const root = ref<HTMLElement | null>(null)
useKeptFocus(root)

const folderOf = (a: AssetRecord) => (props.binned ? a.original_virtual_folder || '/' : a.virtual_folder)

/** What the service recorded, without what says nothing about the file itself. */
function verdict(a: AssetRecord): string {
  const codes = (a.warnings ?? []).filter((w) => w !== 'keyframe_scan_failed')
  return codes.map((code) => sayFinding({ code }).what).join(' ') || t('lib.heldBefore')
}

/** Thousands of rows at once are slow, for a table nobody scrolls that far. */
const STEP = 100
const shown = ref(STEP)
watch(() => props.of, () => (shown.value = STEP))
const visible = computed(() => props.clips.slice(0, shown.value))
/** Opened by its address, it may be far down. */
onMounted(async () => {
  const at = props.clips.findIndex((c) => c.uuid === props.selected)
  if (at < 0) return
  shown.value = Math.max(STEP, at + 1)
  await nextTick()
  root.value?.querySelector('tr.is-active')?.scrollIntoView({ block: 'nearest' })
})
</script>

<style scoped>
.name {
  max-width: 280px;
}
.open {
  display: block;
  max-width: 100%;
  border: 0;
  background: none;
  font-weight: var(--fw-semibold);
  text-align: left;
  cursor: pointer;
}
.open:hover {
  text-decoration: underline;
}
.is-active {
  background: color-mix(in srgb, var(--accent-primary) 14%, transparent);
}
.folder {
  max-width: 160px;
}
.path {
  max-width: 220px;
}
@media (max-width: 1280px) {
  /* No room beside an open clip, which has the same buttons. */
  .narrow .acts {
    display: none;
  }
  .name {
    max-width: 215px;
  }
  .folder {
    max-width: 120px;
  }
  .path {
    max-width: 105px;
  }
}
.states .chip {
  margin: 1px var(--space-1) 1px 0;
}
.more {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: var(--space-3);
  padding-top: var(--space-3);
}
.sr {
  position: absolute;
  width: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
