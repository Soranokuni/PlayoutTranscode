<template>
  <section ref="root" class="card" :aria-label="t('lib.title')">
    <div class="card-head">
      <h2>{{ t('lib.title') }}</h2>
      <SegControl v-model="filter" :label="t('lib.status')" :options="filters" />
      <input
        v-model="typed"
        class="input search"
        type="search"
        :aria-label="t('lib.search')"
        :placeholder="t('lib.search')"
      />
    </div>

    <p v-if="!found.length" class="empty">{{ t('lib.empty') }}</p>
    <div v-else class="table-wrap">
      <table class="table">
        <thead>
          <tr>
            <th>{{ t('lib.name') }}</th>
            <th>{{ t('lib.status') }}</th>
            <th class="right">{{ t('lib.duration') }}</th>
            <th>{{ t('lib.rating') }}</th>
            <th>{{ t('lib.folder') }}</th>
            <th>{{ t('lib.path') }}</th>
            <th class="acts"><span class="sr">{{ t('lib.actions') }}</span></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="a in visible" :key="a.uuid" :data-row="a.uuid">
            <td class="cut name" :title="label(a)">{{ label(a) }}</td>
            <td class="states">
              <span :class="['chip', TONE[a.status]]">{{ status(a.status) }}</span>
              <!-- Otherwise the file sits in the input folder, nothing happens,
                   and the service looks broken. -->
              <span v-if="a.retry_suppressed" class="chip tone-warn" :title="t('lib.heldHint', { why: verdict(a) })">
                {{ t('lib.held') }}
              </span>
            </td>
            <td class="right num">{{ a.duration_ms > 0 ? clock(a.duration_ms) : '—' }}</td>
            <td>{{ a.rating || '—' }}</td>
            <td class="cut folder" :title="a.virtual_folder">{{ a.virtual_folder }}</td>
            <td class="cut path muted" :title="a.current_path">{{ fileName(a.current_path) }}</td>
            <td class="acts">
              <button
                v-if="a.retry_suppressed"
                class="btn btn--sm"
                :disabled="busy.has(a.uuid)"
                :title="t('lib.tryAgainHint')"
                @click="tryAgain(a)"
              >
                {{ t('lib.tryAgain') }}
              </button>
              <button class="btn btn--sm btn--ghost" :disabled="busy.has(a.uuid)" :title="t('lib.removeHint')" @click="askTrash(a)">
                {{ t('lib.remove') }}
              </button>
              <button class="btn btn--sm btn--ghost" :disabled="busy.has(a.uuid)" :title="t('lib.deleteHint')" @click="askPurge(a)">
                {{ t('lib.delete') }}
              </button>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-if="visible.length < found.length" class="more">
        <button class="btn" @click="shown += PAGE">{{ t('lib.more', { n: found.length - visible.length }) }}</button>
        <span class="muted small num">{{ t('lib.shown', { n: visible.length, all: found.length }) }}</span>
      </div>
    </div>

    <ConfirmDialog
      :open="pending !== null"
      :title="pending ? t(pending.purge ? 'lib.askPurge' : 'lib.askTrash', { name: pending.name }) : ''"
      :body="t(pending?.purge ? 'lib.askPurgeBody' : 'lib.askTrashBody')"
      :detail="pending?.purge ? (pending.shared ? t('lib.askPurgeShared') : undefined) : t('lib.askTrashDetail')"
      :confirm-label="t(pending?.purge ? 'lib.askPurgeOk' : 'lib.remove')"
      :busy="pending !== null && busy.has(pending.uuid)"
      @cancel="pending = null"
      @confirm="runPending"
    >
      <template v-if="pending?.purge" #extra>
        <label class="also">
          <input v-model="alsoFile" type="checkbox" />
          <span>
            {{ t('lib.alsoFile') }}
            <em v-if="pending.shared">{{ t('lib.fileKept', { n: pending.shared }) }}</em>
          </span>
        </label>
        <p class="mono small muted file">{{ pending.path }}</p>
      </template>
    </ConfirmDialog>
  </section>
</template>

<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import ConfirmDialog from './ConfirmDialog.vue'
import SegControl from './ui/SegControl.vue'
import { isKey, t } from '../i18n'
import { sayFinding } from '../lib/findings'
import { clock, fileName, plain } from '../lib/format'
import { toast } from '../lib/toast'
import { useBusy } from '../composables/useBusy'
import { useKeptFocus } from '../composables/useKeptFocus'
import { useStream, type AssetRecord } from '../composables/useEventStream'

const props = defineProps<{ show?: string }>()
const { assets, trashAsset, purgeAsset, clearAssetVerdict, refreshAsset } = useStream()

const root = ref<HTMLElement | null>(null)
useKeptFocus(root)

const TONE: Record<string, string> = {
  ready: 'tone-ok',
  processing: 'tone-busy',
  error: 'tone-bad',
  missing: 'tone-warn',
}

function status(code: string): string {
  const key = `status.${code}`
  return isKey(key) ? t(key) : code
}

const label = (a: AssetRecord) => a.display_name || a.uuid.slice(0, 8)

/** What the service recorded, without what says nothing about the file itself. */
function verdict(a: AssetRecord): string {
  const codes = (a.warnings ?? []).filter((w) => w !== 'keyframe_scan_failed')
  return codes.map((code) => sayFinding({ code }).what).join(' ') || t('lib.heldBefore')
}

type Filter = 'all' | 'ready' | 'error' | 'missing' | 'processing'
const FILTERS: Filter[] = ['all', 'ready', 'error', 'missing', 'processing']
const filter = ref<Filter>('all')
watch(() => props.show, (to) => (filter.value = FILTERS.find((f) => f === to) ?? 'all'), { immediate: true })
const typed = ref('')
const search = ref('')
let searchTimer = 0
watch(typed, (value) => {
  window.clearTimeout(searchTimer)
  searchTimer = window.setTimeout(() => (search.value = plain(value.trim())), 250)
})
onUnmounted(() => window.clearTimeout(searchTimer))

const counts = computed(() => {
  const out: Record<string, number> = { ready: 0, error: 0, missing: 0, processing: 0 }
  for (const a of assets.value) if (a.status in out) out[a.status]!++
  return out
})
const filters = computed(() => [
  { value: 'all' as Filter, label: t('lib.all'), count: assets.value.length },
  { value: 'ready' as Filter, label: t('lib.ready'), count: counts.value.ready },
  { value: 'error' as Filter, label: t('lib.error'), count: counts.value.error },
  { value: 'missing' as Filter, label: t('lib.missing'), count: counts.value.missing },
  { value: 'processing' as Filter, label: t('lib.processing'), count: counts.value.processing },
])

/** Made once for a list, and only when somebody searches. */
const searchable = computed(() => new Map(assets.value.map((a) => [a.uuid, plain(`${a.display_name}\n${a.current_path}`)])))
const found = computed(() => {
  const q = search.value
  return assets.value.filter(
    (a) =>
      (filter.value === 'all' || a.status === filter.value) && (!q || searchable.value.get(a.uuid)?.includes(q)),
  )
})

/** Thousands of rows at once are slow, for a table nobody scrolls that far. */
const PAGE = 100
const shown = ref(PAGE)
watch([filter, search], () => (shown.value = PAGE))
const visible = computed(() => found.value.slice(0, shown.value))

/** What was asked about, kept as it was seen: the list goes on changing. */
interface Pending {
  purge: boolean
  uuid: string
  name: string
  path: string
  /** How many other entries, such as sub-clips, play the same file. */
  shared: number
}
const pending = ref<Pending | null>(null)
const alsoFile = ref(false)

function ask(a: AssetRecord, purge: boolean) {
  const shared = a.current_path
    ? assets.value.filter((x) => x.uuid !== a.uuid && x.current_path === a.current_path).length
    : 0
  // Off each time: the choice that can be undone is the one a stray Return finds.
  alsoFile.value = false
  pending.value = { purge, uuid: a.uuid, name: label(a), path: a.current_path, shared }
}
const askTrash = (a: AssetRecord) => ask(a, false)
const askPurge = (a: AssetRecord) => ask(a, true)

const { busy, run } = useBusy()

const tryAgain = (a: AssetRecord) =>
  run(a.uuid, async () => {
    const r = await clearAssetVerdict(a.uuid)
    if (!r.success) return void toast('error', t('common.failed'), r.error)
    void refreshAsset(a.uuid)
    toast('success', t('lib.tryAgainDone', { name: label(a) }))
  })

async function runPending() {
  const p = pending.value
  if (!p) return
  const withFile = alsoFile.value
  await run(p.uuid, async () => {
    if (!p.purge) {
      const r = await trashAsset(p.uuid)
      if (!r.success) return void toast('error', t('common.failed'), r.error)
      toast('success', t('lib.trashed'), p.name)
    } else {
      const r = await purgeAsset(p.uuid, withFile)
      if (!r.success) return void toast('error', t('common.failed'), r.error)
      // Never a plain "deleted" for a file that is still there.
      if (withFile && !r.mediaRemoved) toast('warning', t('lib.purgedKept'), r.warnings[0] || t('lib.purgedKeptWhy'))
      else toast('success', t(r.mediaRemoved ? 'lib.purgedFile' : 'lib.purged'), p.name)
    }
    void refreshAsset(p.uuid)
  })
  pending.value = null
}
</script>

<style scoped>
.search {
  width: min(280px, 100%);
  margin-left: auto;
}
.name {
  max-width: 280px;
  font-weight: var(--fw-semibold);
}
.folder {
  max-width: 160px;
}
.path {
  max-width: 220px;
}
@media (max-width: 1280px) {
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
.also {
  display: flex;
  align-items: flex-start;
  gap: var(--space-2);
  cursor: pointer;
}
.also input {
  margin-top: 4px;
}
.also em {
  display: block;
  color: var(--text-secondary);
  font-style: normal;
}
.file {
  margin-top: var(--space-2);
  overflow-wrap: anywhere;
}
.sr {
  position: absolute;
  width: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
