<template>
  <ConfirmDialog
    :open="asked !== null"
    :title="title"
    :body="body"
    :detail="detail"
    :confirm-label="t(asked?.kind === 'trash' ? 'lib.remove' : asked?.kind === 'purge' ? 'lib.askPurgeOk' : 'bin.emptyOk')"
    :busy="working"
    :blocked="looked !== 'yes' || !asked?.clips.length || (needsYes && !sure)"
    @cancel="cancel"
    @confirm="confirm"
  >
    <template #extra>
      <div v-if="looked === 'no'" class="notice-box amb replaced" role="alert">
        <b>{{ t('replace.notLooked') }}</b>
        <button type="button" class="btn btn--sm" @click="lookBack(asked!)">{{ t('player.again') }}</button>
      </div>
      <div v-if="needsYes" class="notice-box red replaced">
        <b>{{ replacedAt ? t('replace.purge', { ago: ago(replacedAt) }) : t('replace.refused') }}</b>
        <ul>
          <li>{{ t('replace.purgeUndo') }}</li>
          <li>{{ t('replace.purgeAir') }}</li>
        </ul>
      </div>
      <div v-if="staying.length" class="notice-box amb replaced">
        <b>{{ t('replace.stay', { n: staying.length }) }}</b>
        <p v-for="c in staying.slice(0, 3)" :key="c.uuid">{{ t('replace.stayOne', { name: c.name, ago: ago(c.at) }) }}</p>
        <p>{{ t('replace.stayWhy') }}</p>
      </div>
      <p v-if="use === null" class="muted" role="status">{{ t('use.asking') }}</p>
      <template v-else-if="used.length">
        <p class="warn-text">
          <b>{{ t('use.used', { n: usedCount }) }}</b>
        </p>
        <ul class="small">
          <li v-for="u in used.slice(0, 5)" :key="`${u.uuid} ${u.client}`">
            {{ nameOf(u) }}: {{ u.fresh ? t('use.now') : t('use.before', { at: when(u.at) }) }}
          </li>
        </ul>
        <p v-if="used.length > 5" class="small muted">{{ t('use.more', { n: used.length - 5 }) }}</p>
      </template>
      <p v-else-if="!use.known" class="warn-text">{{ t('use.unknown') }}</p>
      <p v-else-if="use.truncated" class="warn-text">{{ t('use.truncated') }}</p>
      <p v-else class="muted">{{ t('use.free') }}</p>

      <label v-if="asked?.kind === 'purge'" class="also">
        <input v-model="alsoFile" type="checkbox" />
        <span>
          {{ t('lib.alsoFile') }}
          <em v-if="asked.clips[0]!.shared">{{ t('lib.fileKept', { n: asked.clips[0]!.shared }) }}</em>
        </span>
      </label>
      <label v-if="needsYes" class="also">
        <input v-model="sure" type="checkbox" />
        <span>{{ t('replace.sure') }}</span>
      </label>
      <p v-if="asked?.kind === 'purge'" class="mono small muted file">{{ asked.clips[0]!.path }}</p>
      <ul v-if="asked?.kind === 'empty'" class="small muted names">
        <li v-for="c in asked.clips" :key="c.uuid" class="cut" :title="c.name">{{ c.name }}</li>
      </ul>
      <p v-if="working && asked?.kind === 'empty'" class="num" role="status">{{ t('bin.emptying', { n: done, all: asked.clips.length }) }}</p>
    </template>
  </ConfirmDialog>
</template>

<script setup lang="ts">
/**
 * Asks before a clip goes to the bin or away for good, and says whether Aether
 * has it in a rundown. What is asked about is kept as it was seen: the list
 * behind goes on changing, and nothing else is ever deleted.
 */
import { computed, ref } from 'vue'
import ConfirmDialog from '../ConfirmDialog.vue'
import { call } from '../../api/call'
import { t } from '../../i18n'
import { clipName } from '../../lib/clips'
import { ago, bytes, when } from '../../lib/format'
import { toast } from '../../lib/toast'
import { useStream, type AssetRecord } from '../../composables/useEventStream'

type Kind = 'trash' | 'purge' | 'empty'
interface Doomed {
  uuid: string
  name: string
  path: string
  binned: boolean
  /** How many other entries, such as sub-clips, play the same file. */
  shared: number
}
interface InUse {
  known: boolean
  truncated: boolean
  used: { uuid: string; by_uuid: string; display_name: string; client: string; at: string; fresh: boolean }[]
}

const props = defineProps<{ bin: AssetRecord[] }>()
const emit = defineEmits<{ done: [] }>()
const { assets, trashAsset, purgeAsset, refreshAsset } = useStream()

const asked = ref<{ kind: Kind; clips: Doomed[]; bytes: number | null } | null>(null)
const alsoFile = ref(false)
const use = ref<InUse | null>(null)
/** The files that clips played until a short time ago, and since when not. */
const recent = ref(new Map<string, string>())
const replacedAt = computed(() => (asked.value?.kind === 'purge' ? recent.value.get(asked.value.clips[0]!.uuid) : undefined))
/** The service would not, because of a replacement that was not known here. */
const refused = ref(false)
const needsYes = computed(() => !!replacedAt.value || refused.value)
const staying = ref<(Doomed & { at: string })[]>([])
const sure = ref(false)
/** Nothing goes before it is known what has to stay. */
const looked = ref<'' | 'yes' | 'no'>('')
const working = ref(false)
const done = ref(0)

function ask(kind: Kind, clips: AssetRecord[]) {
  // An open question never turns into another one under the pointer.
  if (!clips.length || asked.value) return
  const going = new Set(clips.map((c) => c.uuid))
  const others = [...assets.value, ...props.bin].filter((x) => !going.has(x.uuid))
  // Off each time: the choice that can be undone is the one a stray Return finds.
  alsoFile.value = false
  done.value = 0
  sure.value = false
  refused.value = false
  recent.value = new Map()
  staying.value = []
  asked.value = {
    kind,
    bytes: null,
    clips: clips.map((c) => ({
      uuid: c.uuid,
      name: clipName(c),
      path: c.current_path,
      binned: !!c.deleted_at,
      shared: c.current_path ? others.filter((x) => x.current_path === c.current_path).length : 0,
    })),
  }
  void lookUp(asked.value)
  if (kind === 'empty') void weigh(asked.value)
  if (kind === 'trash') looked.value = 'yes'
  else void lookBack(asked.value)
}

/** The service keeps these for a day: they may be on air, and undo needs them. */
async function lookBack(about: NonNullable<typeof asked.value>) {
  looked.value = ''
  const r = await call<{ kept: { uuid: string; replaced_at: string }[] }>('/api/v2/recycle-bin/replaced')
  if (asked.value !== about) return
  // No answer is not a no.
  if (!r.ok || !r.data.kept) return void (looked.value = 'no')
  looked.value = 'yes'
  recent.value = new Map(r.data.kept.map((k) => [k.uuid, k.replaced_at]))
  if (about.kind !== 'empty') return
  staying.value = about.clips.flatMap((c) => (recent.value.has(c.uuid) ? [{ ...c, at: recent.value.get(c.uuid)! }] : []))
  if (!staying.value.length) return
  about.clips = about.clips.filter((c) => !recent.value.has(c.uuid))
  // That was the size of them all.
  about.bytes = null
}

/** The folders may take seconds to answer, so the size comes when it comes. */
async function weigh(about: NonNullable<typeof asked.value>) {
  const r = await call<{ bin: { assets: number; bytes: number | null } }>('/api/v2/overview')
  if (!staying.value.length && r.data.bin?.assets === about.clips.length) about.bytes = r.data.bin.bytes
}
/** The service takes this many in one question. */
const MOST = 5000

async function lookUp(about: NonNullable<typeof asked.value>) {
  use.value = null
  const r = await call<InUse>('/api/v2/in-use/check', {
    method: 'POST',
    body: { uuids: about.clips.slice(0, MOST).map((c) => c.uuid) },
  })
  if (asked.value !== about) return
  // No answer is not a no.
  use.value = { known: r.data.known === true, truncated: r.data.truncated === true || about.clips.length > MOST, used: r.data.used ?? [] }
}

/** A sub-clip of the same file is called by its own name. */
const nameOf = (u: InUse['used'][number]) =>
  (u.by_uuid === u.uuid && asked.value?.clips.find((c) => c.uuid === u.uuid)?.name) || u.display_name
/** Of those that go: the ones that stay were asked about too. */
const used = computed(() => {
  const stay = new Set(staying.value.map((c) => c.uuid))
  return use.value?.used.filter((u) => !stay.has(u.uuid)) ?? []
})
const usedCount = computed(() => new Set(used.value.map((u) => u.uuid)).size)
const title = computed(() => {
  const a = asked.value
  if (!a) return ''
  if (a.kind === 'empty') return a.clips.length ? t('bin.ask', { n: a.clips.length }) : t('replace.nothing')
  if (replacedAt.value) return t('replace.askPurge')
  return t(a.kind === 'purge' ? 'lib.askPurge' : 'lib.askTrash', { name: a.clips[0]!.name })
})
const body = computed(() => {
  const a = asked.value
  if (a?.kind === 'empty' && !a.clips.length) return ''
  if (a?.kind === 'empty') return a.bytes === null ? t('bin.askBody') : t('bin.askBodySize', { size: bytes(a.bytes) })
  return t(a?.kind === 'purge' ? 'lib.askPurgeBody' : 'lib.askTrashBody')
})
const detail = computed(() => {
  const a = asked.value
  if (a?.kind === 'trash') return t('lib.askTrashDetail')
  if (a?.kind === 'purge') return a.clips[0]!.shared ? t('lib.askPurgeShared') : replacedAt.value && a.clips[0]!.name
  if (!a?.clips.length) return undefined
  return t('bin.askDetail')
})

function cancel() {
  // Emptying stops after the clip it is at.
  stopped = true
  if (!working.value) asked.value = null
}
let stopped = false

async function confirm() {
  const a = asked.value
  if (!a || working.value) return
  working.value = true
  stopped = false
  refused.value = false
  try {
    if (a.kind === 'trash') await trash(a.clips[0]!)
    else if (a.kind === 'purge') await purge(a.clips[0]!, alsoFile.value)
    else await empty(a.clips)
  } finally {
    working.value = false
    // Asked again, with what was not known the first time.
    if (!refused.value) asked.value = null
    emit('done')
  }
}

async function trash(c: Doomed) {
  const r = await trashAsset(c.uuid)
  if (!r.success) return void toast('error', t('common.failed'), r.error)
  toast('success', t('lib.trashed'), c.name)
  await refreshAsset(c.uuid)
}

async function purge(c: Doomed, withFile: boolean) {
  const r = await purgeAsset(c.uuid, withFile, c.binned, sure.value)
  if (r.error === 'recently_replaced') return void (refused.value = true)
  if (r.error === 'not_in_bin') return void toast('warning', t('bin.spared'), c.name)
  if (!r.success) return void toast('error', t('common.failed'), r.error)
  // Never a plain "deleted" for a file that is still there.
  if (withFile && !r.mediaRemoved) toast('warning', t('lib.purgedKept'), r.warnings[0] || t('lib.purgedKeptWhy'))
  else toast('success', t(r.mediaRemoved ? 'lib.purgedFile' : 'lib.purged'), sure.value ? t('replace.purgeUndo') : c.name)
  await refreshAsset(c.uuid)
}

/** One by one, by name: whatever went into the bin meanwhile stays there. */
async function empty(clips: Doomed[]) {
  let why = ''
  /** The last one that uses a file takes it along. */
  const kept = new Map<string, string>()
  let spared = 0
  for (const c of clips) {
    if (stopped) break
    const r = await purgeAsset(c.uuid, true, true)
    if (r.error === 'not_in_bin') spared++
    else if (r.error === 'recently_replaced') why = t('replace.keptNow')
    else if (!r.success) why = r.error ?? t('common.noAnswer')
    else {
      done.value++
      if (r.mediaRemoved) kept.delete(c.path)
      else if (r.warnings.length) kept.set(c.path, r.warnings[0]!)
    }
  }
  if (spared) toast('warning', t('bin.spared'), t('bin.sparedCount', { n: spared }))
  // Never a plain "deleted" for files that are still there.
  if (kept.size) toast('warning', t('bin.kept', { n: kept.size }), [...kept.values()][0])
  if (done.value) toast(why ? 'warning' : 'success', t('bin.emptied', { n: done.value }), why || undefined)
  else if (why) toast('error', t('common.failed'), why)
}

defineExpose({ ask })
</script>

<style scoped>
ul {
  margin: var(--space-1) 0 0 var(--space-4);
}
.replaced {
  margin-bottom: var(--space-3);
}
.replaced ul {
  margin: 4px 0 0;
  padding-left: 18px;
}
.names {
  max-height: 140px;
  margin-top: var(--space-2);
  overflow: auto;
}
.also {
  display: flex;
  align-items: flex-start;
  gap: var(--space-2);
  margin-top: var(--space-3);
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
</style>
