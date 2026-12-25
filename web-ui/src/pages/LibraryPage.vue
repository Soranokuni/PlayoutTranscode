<template>
  <div
    :class="['library', { split: open }]"
    @dragenter="onDrag"
    @dragover="onDrag"
    @dragleave="onDragOut"
    @drop="onDrop"
  >
    <UploadPanel v-if="sending" ref="uploadPanel" class="upload" :folders="folders" @close="sending = false" @open="openClip" />
    <section class="card list" :aria-label="t('lib.title')">
      <div class="card-head">
        <h2>{{ t('lib.title') }}</h2>
        <SegControl :model-value="filter" :label="t('lib.status')" :options="filters" @update:model-value="show($event)" />
      </div>
      <div class="card-head tools">
        <input v-model="typed" class="input search" type="search" :aria-label="t('lib.search')" :placeholder="t('lib.searchShort')" />
        <select v-model="type" class="select" :aria-label="t('lib.type')">
          <option value="">{{ t('lib.anyType') }}</option>
          <option v-for="c in CONTENT_TYPES" :key="c" :value="c">{{ t(`type.${c}`) }}</option>
        </select>
        <select v-model="folder" class="select" :aria-label="t('lib.folder')">
          <option value="">{{ t('lib.anyFolder') }}</option>
          <option v-for="f in folders" :key="f" :value="f">{{ f }}</option>
        </select>
        <span class="muted small num" role="status">{{ t('lib.files', { n: found.length }) }}</span>
        <SegControl class="push" :model-value="view" :label="t('lib.view')" :options="views" @update:model-value="setView($event)" />
      </div>
      <div class="scroll">
        <p v-if="!found.length" class="empty">{{ binned && !bin.known.value ? t('home.counting') : t(binned && !narrowed ? 'bin.none' : 'lib.empty') }}</p>
        <ClipGrid v-else-if="view === 'cards'" :clips="found" :selected="open?.uuid" :of="listKey" @select="openClip" @menu="openMenu" />
        <ClipTable
          v-else
          :clips="found"
          :selected="open?.uuid"
          :of="listKey"
          :binned="binned"
          :narrow="!!open"
          :busy="busy"
          @select="openClip"
          @again="again"
          @restore="restore"
          @remove="remove"
        />
      </div>
      <p v-if="binned && bin.clips.value.length" class="emptying">
        <button type="button" class="btn btn--sm" @click="askEmpty">{{ t('bin.empty') }}</button>
      </p>
    </section>
    <ClipDetail
      v-if="open"
      :key="open.uuid"
      class="scroll"
      :clip="open"
      :closable="view === 'list'"
      @close="closeClip"
      @open="openClip"
      @again="again"
      @remove="remove"
      @replace="replacer?.pick($event)"
      @undo="replacer?.undo($event)"
      @open-binned="(uuid) => show('bin', uuid)"
    />
    <p v-if="over" class="drop">{{ t('upload.drop') }}</p>
    <DeleteDialog ref="dialog" :bin="bin.clips.value" @done="onDeleted" />
    <ReplaceDialog ref="replacer" @done="onDeleted" />
    <CardMenu ref="menu" @replace="replacer?.pick($event)" @trash="remove('trash', $event)" />
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import SegControl from '../components/ui/SegControl.vue'
import CardMenu from '../components/library/CardMenu.vue'
import ClipDetail from '../components/library/ClipDetail.vue'
import ClipGrid from '../components/library/ClipGrid.vue'
import ClipTable from '../components/library/ClipTable.vue'
import DeleteDialog from '../components/library/DeleteDialog.vue'
import ReplaceDialog from '../components/library/ReplaceDialog.vue'
import UploadPanel from '../components/library/UploadPanel.vue'
import { t } from '../i18n'
import { clipName, typeOf } from '../lib/clips'
import { CONTENT_TYPES } from '../lib/contentTypes'
import { plain } from '../lib/format'
import { item, part, show } from '../lib/route'
import { toast } from '../lib/toast'
import { setView, view } from '../lib/view'
import { useBin } from '../composables/useBin'
import { useBusy } from '../composables/useBusy'
import { useClips } from '../composables/useClips'
import { canReplace } from '../composables/useReplace'
import { useStream, type AssetRecord } from '../composables/useEventStream'
import { recallUploads, uploads, uploadsOpen as sending } from '../composables/useUploads'

const { assets, clearAssetVerdict, refreshAsset } = useStream()
const clips = useClips()

// --- What is listed -----------------------------------------------------
const FILTERS = ['all', 'ready', 'error', 'missing', 'processing', 'bin'] as const
type Filter = (typeof FILTERS)[number]
const filter = computed<Filter>(() => FILTERS.find((f) => f === part.value) ?? 'all')
const binned = computed(() => filter.value === 'bin')
const bin = useBin(binned)

const typed = ref('')
const search = ref('')
const type = ref('')
const folder = ref('')
let searchTimer = 0
watch(typed, (value) => {
  window.clearTimeout(searchTimer)
  searchTimer = window.setTimeout(() => (search.value = plain(value.trim())), 250)
})
onUnmounted(() => window.clearTimeout(searchTimer))
const narrowed = computed(() => !!(search.value || type.value || folder.value))
const listKey = computed(() => [filter.value, search.value, type.value, folder.value].join('\n'))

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
  { value: 'bin' as Filter, label: t('db.bin'), count: bin.known.value ? bin.clips.value.length : undefined },
])
const views = computed(() => [
  { value: 'cards' as const, label: t('lib.cards') },
  { value: 'list' as const, label: t('lib.list') },
])

const source = computed(() => (binned.value ? bin.clips.value : assets.value))
const folderOf = (a: AssetRecord) => (a.deleted_at ? a.original_virtual_folder || '/' : a.virtual_folder)
const folders = computed(() => [...new Set(assets.value.map((a) => a.virtual_folder))].sort((a, b) => a.localeCompare(b, 'el')))
/** Made once for a list, and only when somebody searches. */
const searchable = computed(() => new Map(source.value.map((a) => [a.uuid, plain(`${a.display_name}\n${a.current_path}`)])))
const found = computed(() => {
  const q = search.value
  return source.value.filter(
    (a) =>
      (filter.value === 'all' || binned.value || a.status === filter.value) &&
      (!type.value || typeOf(a) === type.value) &&
      (!folder.value || folderOf(a) === folder.value) &&
      (!q || searchable.value.get(a.uuid)?.includes(q)),
  )
})

// --- What is open -------------------------------------------------------
/** The first one, until somebody picks. It then stays, whatever comes into the
 *  list above it: a button must not end up under another clip. */
const first = ref('')
const wanted = computed(() => item.value || (view.value === 'cards' ? first.value : ''))
const open = computed(() => source.value.find((a) => a.uuid === wanted.value))
watch(
  [found, item, open],
  () => {
    if (!item.value && !open.value) first.value = found.value[0]?.uuid ?? ''
  },
  { immediate: true },
)
watch(filter, () => (first.value = ''))
/** The clip that is open left the list, by this page or by another. */
watch(open, (now, before) => {
  if (!now && before && item.value === before.uuid) show(part.value || 'all')
})

/** The panel is another one for each clip. Whoever was in it with the keyboard
 *  goes on in the new one, or in the list when nothing is open. */
async function keepPlace() {
  await nextTick()
  await nextTick()
  if (document.activeElement && document.activeElement !== document.body) return
  const next = document.querySelector<HTMLElement>('.library > .detail') ??
    document.querySelector<HTMLElement>('.library [data-clip][tabindex="0"], .library tbody button') ??
    document.querySelector<HTMLElement>('.library .card-head [aria-pressed="true"]')
  next?.focus({ preventScroll: true })
}
watch(open, (now, before) => {
  if (now?.uuid !== before?.uuid && document.querySelector('.library > .detail')?.contains(document.activeElement)) void keepPlace()
})
function onDeleted() {
  if (binned.value) void bin.load()
  void keepPlace()
}

const openClip = (uuid: string) => {
  // A clip of an upload, or a parent, may not be in this list.
  const here = source.value.some((a) => a.uuid === uuid)
  show(here ? part.value || 'all' : 'all', uuid)
}
const closeClip = () => {
  first.value = ''
  show(part.value || 'all')
}

// --- What can be done ---------------------------------------------------
const { busy, run } = useBusy()
const dialog = ref<InstanceType<typeof DeleteDialog> | null>(null)
const remove = (kind: 'trash' | 'purge', clip: AssetRecord) => dialog.value?.ask(kind, [clip])
const replacer = ref<InstanceType<typeof ReplaceDialog> | null>(null)
const menu = ref<InstanceType<typeof CardMenu> | null>(null)
function openMenu(clip: AssetRecord, e: MouseEvent) {
  // What is in the bin has its own buttons.
  if (clip.deleted_at) return
  openClip(clip.uuid)
  void menu.value?.open(clip, e, canReplace.value && !clip.parent_uuid && clip.status !== 'processing')
}
const restore = (clip: AssetRecord) => run(clip.uuid, () => clips.restore(clip))
const again = (clip: AssetRecord) =>
  run(clip.uuid, async () => {
    const r = await clearAssetVerdict(clip.uuid)
    if (!r.success) return void toast('error', t('common.failed'), r.error)
    void refreshAsset(clip.uuid)
    toast('success', t('lib.tryAgainDone', { name: clipName(clip) }))
  })
const askEmpty = () => dialog.value?.ask('empty', bin.clips.value)

// --- Uploads ------------------------------------------------------------
const uploadPanel = ref<InstanceType<typeof UploadPanel> | null>(null)
onMounted(async () => {
  await recallUploads()
  if (uploads.value.length) sending.value = true
})

const over = ref(false)
const carriesFiles = (e: DragEvent) => e.dataTransfer?.types.includes('Files') ?? false
function onDrag(e: DragEvent) {
  if (!carriesFiles(e)) return
  e.preventDefault()
  over.value = true
}
function onDragOut(e: DragEvent) {
  if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) over.value = false
}
async function onDrop(e: DragEvent) {
  over.value = false
  if (!carriesFiles(e)) return
  e.preventDefault()
  // Read now: the list is empty once this event is over.
  const all = [...(e.dataTransfer?.items ?? [])].filter((i) => i.kind === 'file')
  const files = all.filter((i) => !i.webkitGetAsEntry?.()?.isDirectory).map((i) => i.getAsFile()).filter((f) => f !== null)
  if (files.length < all.length) toast('warning', t('upload.noFolders'))
  if (!files.length) return
  sending.value = true
  await nextTick()
  uploadPanel.value?.add(files)
}
</script>

<style scoped>
.library {
  position: relative;
  display: grid;
  grid-template-rows: minmax(0, 1fr);
  gap: var(--space-3);
  height: 100%;
}
.library:has(> .upload) {
  grid-template-rows: auto minmax(0, 1fr);
}
.split {
  grid-template-columns: minmax(0, 1fr) minmax(430px, 38%);
}
.upload {
  grid-column: 1 / -1;
}
.list {
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.card-head {
  flex: none;
}
.tools .search {
  flex: 1 1 110px;
  min-width: 110px;
  max-width: 340px;
}
.tools .select {
  width: auto;
  max-width: 156px;
}
.emptying {
  flex: none;
  padding-top: var(--space-3);
}
/* The bar above already says where we are, and a clip is open beside it. */
@media (max-width: 1280px) {
  .split .tools {
    flex-wrap: nowrap;
  }
  .split .tools .search {
    min-width: 84px;
  }
  .split .tools .num {
    white-space: nowrap;
  }
  .split .card-head {
    gap: var(--space-2);
  }
  .split h2 {
    position: absolute;
    width: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }
  .split .tools .select {
    max-width: 140px;
    padding-left: var(--space-2);
  }
}
.scroll {
  min-height: 0;
  overflow: auto;
}
.list .scroll {
  flex: 1;
}
.drop {
  position: absolute;
  z-index: 5;
  inset: 0;
  display: grid;
  place-items: center;
  border: 3px dashed var(--accent-primary);
  border-radius: var(--radius-xl);
  background: color-mix(in srgb, var(--surface-panel) 88%, transparent);
  font-size: var(--fs-xl);
  font-weight: var(--fw-bold);
  pointer-events: none;
}
@media (max-width: 900px) {
  .library {
    height: auto;
  }
  .split {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
