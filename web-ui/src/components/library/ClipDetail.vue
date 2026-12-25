<template>
  <section ref="root" class="card detail" tabindex="-1" :aria-label="clipName(clip)" @keydown="onKey">
    <div>
      <div class="top">
        <input
          v-model="name"
          class="name"
          :aria-label="t('clip.name')"
          :title="binned ? name : t('clip.renameHint')"
          :readonly="binned"
          maxlength="255"
          spellcheck="false"
          @keydown.enter.prevent="root?.focus()"
          @keydown.esc.stop="undoName"
          @blur="saveName"
        />
        <button v-if="closable" type="button" class="btn btn--icon btn--sm" :aria-label="t('common.close')" :title="t('common.close')" @click="$emit('close')">
          <AppIcon name="close" :size="14" />
        </button>
      </div>
      <p class="small muted">
        <span v-if="clip.status !== 'ready' || binned" :class="['chip', binned ? '' : TONE[clip.status]]">{{ binned ? t('status.trashed') : statusOf(clip) }}</span>
        {{ about }}
      </p>
      <p v-if="newer" class="small newer">
        {{ t('clip.newer') }}
        <button type="button" class="btn btn--sm" @click="$emit('open', newer)">{{ t('clip.seeNewer') }}</button>
      </p>
    </div>

    <div v-if="replacement && isOld" class="notice-box amb">
      <b>{{ t('replace.isOld') }}</b>
      <p>{{ replacement.undo.possible ? t('replace.isOldWhy') : why }}</p>
    </div>
    <div v-else-if="replacement" :class="['notice-box', replacement.undo.possible ? 'blue' : '']">
      <b>{{ t(today(replacement.replaced_at) ? 'replace.sinceToday' : 'replace.since', { at: when(replacement.replaced_at) }) }}</b>
      <p>{{ replacement.undo.possible ? t('replace.sinceWhy') : why }}</p>
      <div v-if="replacement.undo.reason !== 'old_file_missing'" class="trim">
        <button v-if="replacement.undo.possible" type="button" class="btn btn--sm" @click="$emit('undo', clip)">
          <AppIcon name="undo" :size="14" />{{ t('replace.undo') }}
        </button>
        <button type="button" class="btn btn--ghost btn--sm" @click="$emit('openBinned', replacement.old_uuid)">{{ t('replace.seeOld') }}</button>
      </div>
    </div>

    <template v-if="clip.duration_ms > 0">
      <!-- Another file is another film: nothing of the one before may stay. -->
      <ClipPlayer :key="clip.current_path" ref="player" v-model:at="at" :clip="clip" />
      <FilmTrim v-model:from="from" v-model:to="to" :clip="clip" :at="at" @seek="seek" />
      <div class="trim">
        <span>{{ t('trim.inShort') }} <b>{{ exactClock(from) }}</b></span>
        <span>{{ t('trim.outShort') }} <b>{{ exactClock(to) }}</b></span>
        <span>{{ t('trim.plays') }} <b>{{ clock(to - from) }}</b></span>
        <button v-if="!wholeFile" type="button" class="btn btn--ghost btn--sm push" @click="setTrim(0, clip.duration_ms)">{{ t('trim.whole') }}</button>
      </div>
      <div v-if="!binned" class="trim">
        <button type="button" class="btn btn--sm" :title="t('trim.inHint')" @click="cutAt('from')">{{ t('trim.inHere') }}</button>
        <button type="button" class="btn btn--sm" :title="t('trim.outHint')" @click="cutAt('to')">{{ t('trim.outHere') }}</button>
        <button type="button" class="btn btn--sm" :disabled="saving || !!naming" @click="startSubclip">
          <AppIcon name="plus" :size="14" />{{ t('trim.subclip') }}
        </button>
        <template v-if="draft">
          <span class="pair push">
            <button type="button" class="btn btn--ghost btn--sm" @click="forget">{{ t('common.cancel') }}</button>
            <button type="button" class="btn btn--primary btn--sm" :disabled="saving" @click="save">{{ t('trim.save') }}</button>
          </span>
        </template>
      </div>
      <p v-if="movedElsewhere" class="small warn-text" role="status">{{ t('trim.elsewhere') }}</p>
      <form v-if="naming" class="trim" @submit.prevent="makeIt">
        <input ref="subName" v-model="naming.name" class="input" :aria-label="t('trim.subName')" maxlength="255" @keydown.esc.stop="naming = null" />
        <button type="button" class="btn btn--ghost btn--sm" @click="naming = null">{{ t('common.cancel') }}</button>
        <button class="btn btn--primary btn--sm" :disabled="saving || !naming.name.trim()">{{ t('trim.make') }}</button>
      </form>
    </template>
    <p v-else class="muted small">{{ t('clip.noLength') }}</p>

    <SegControl v-model="tab" class="tabs" :label="t('clip.tabs')" :options="tabs" />
    <QcReport v-if="tab === 'qc'" :clip="clip" :can-trim="!binned" @seek="seek" @trim="setTrim" />
    <div v-else-if="tab === 'sub'" class="rows">
      <button v-if="parent" type="button" class="row" @click="$emit('open', parent.uuid)">
        <AppIcon name="undo" :size="14" /><b class="cut">{{ clipName(parent) }}</b><em>{{ t('clip.parent') }}</em>
      </button>
      <button v-for="s in subclips" :key="s.uuid" type="button" class="row" @click="$emit('open', s.uuid)">
        <AppIcon name="film" :size="14" /><b class="cut">{{ clipName(s) }}</b>
        <em class="num">{{ t('clip.fromTo', { from: clock(s.trim_in_ms), to: clock(s.trim_out_ms) }) }}</em>
      </button>
      <p v-if="!subclips.length && !parent" class="small muted">{{ t('clip.noSubs') }}</p>
    </div>
    <dl v-else class="facts">
      <template v-for="f in facts" :key="f.label">
        <dt>{{ f.label }}</dt>
        <dd :class="{ mono: f.mono }">{{ f.value }}</dd>
      </template>
    </dl>
    <div v-if="tab === 'facts'" class="trim">
      <button type="button" class="btn btn--sm" @click="copyPath">{{ t('fix.copy') }}</button>
      <button v-if="lacksPictures" type="button" class="btn btn--sm" :disabled="saving" @click="run(() => clips.makePreviews(clip))">{{ t('clip.makePreviews') }}</button>
    </div>

    <div class="foot">
      <template v-if="binned">
        <button v-if="isOld && replacement?.undo.possible" type="button" class="btn btn--primary btn--sm" @click="$emit('undo', clip)">
          <AppIcon name="undo" :size="14" />{{ t('replace.undoLong') }}
        </button>
        <button type="button" :class="['btn', 'btn--sm', { 'btn--primary': !isOld }]" :disabled="saving" @click="run(() => clips.restore(clip))">
          <AppIcon name="restore" :size="14" />{{ t('db.restore') }}
        </button>
        <span class="small muted">{{ t('db.restoreTo', { folder: clip.original_virtual_folder || '/' }) }}</span>
      </template>
      <template v-else>
        <button
          v-if="clip.retry_suppressed"
          type="button"
          class="btn btn--sm"
          :title="t('lib.tryAgainHint')"
          :disabled="saving"
          @click="$emit('again', clip)"
        >
          {{ t('lib.tryAgain') }}
        </button>
        <button v-if="replaceable" type="button" class="btn btn--sm" :title="t('replace.startHint')" @click="$emit('replace', clip)">
          <AppIcon name="refresh" :size="14" />{{ t('replace.start') }}
        </button>
        <button type="button" class="btn btn--sm" :title="t('lib.removeHint')" @click="$emit('remove', 'trash', clip)">
          <AppIcon name="trash" :size="14" />{{ t('lib.remove') }}
        </button>
      </template>
      <button type="button" class="btn btn--ghost btn--sm push" :title="t('lib.deleteHint')" @click="$emit('remove', 'purge', clip)">{{ t('lib.delete') }}</button>
    </div>
  </section>
</template>

<script setup lang="ts">
import { computed, nextTick, reactive, ref, watch } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import SegControl from '../ui/SegControl.vue'
import ClipPlayer from './ClipPlayer.vue'
import FilmTrim from './FilmTrim.vue'
import QcReport from './QcReport.vue'
import { t } from '../../i18n'
import { ageOf, clipName, frameAt, frameMs, onFrame, statusOf, TONE, typeOf, worries } from '../../lib/clips'
import { copyText } from '../../lib/clipboard'
import { clock, exactClock, number, when } from '../../lib/format'
import { toast } from '../../lib/toast'
import { useKeptFocus } from '../../composables/useKeptFocus'
import { useClips } from '../../composables/useClips'
import { canReplace, useReplacement, whyNot } from '../../composables/useReplace'
import { useSameFile } from '../../composables/useSameFile'
import { useStream, type AssetRecord } from '../../composables/useEventStream'

const props = defineProps<{ clip: AssetRecord; closable: boolean }>()
const emit = defineEmits<{
  close: []
  open: [uuid: string]
  again: [clip: AssetRecord]
  remove: [kind: 'trash' | 'purge', clip: AssetRecord]
  replace: [clip: AssetRecord]
  undo: [clip: AssetRecord]
  openBinned: [uuid: string]
}>()
const { assets, refreshAsset } = useStream()
const root = ref<HTMLElement | null>(null)
useKeptFocus(root, true)
const clips = useClips()
const binned = computed(() => !!props.clip.deleted_at)
const { newerThan } = useSameFile()
/** This one failed and stays until somebody deletes it. */
const newer = computed(() => (props.clip.status === 'error' ? newerThan(props.clip.uuid) : undefined))

const saving = ref(false)
async function run<T>(work: () => Promise<T>): Promise<T | undefined> {
  if (saving.value) return undefined
  saving.value = true
  try {
    return await work()
  } finally {
    saving.value = false
  }
}

// --- Name ---------------------------------------------------------------
const name = ref(clipName(props.clip))
let typing = false
watch(() => props.clip.display_name, () => { if (!typing) name.value = clipName(props.clip) })
watch(name, (now) => (typing = now !== clipName(props.clip)))
function undoName() {
  name.value = clipName(props.clip)
}
let renaming = ''
async function saveName() {
  const wanted = name.value.trim()
  if (binned.value || !wanted || wanted === clipName(props.clip)) return undoName()
  if (wanted === renaming) return
  renaming = wanted
  await clips.rename(props.clip, wanted)
  renaming = ''
  // Also when it was refused: what stands there is what the service has.
  if (name.value.trim() === wanted) undoName()
}

// --- Player and trim ----------------------------------------------------
const player = ref<InstanceType<typeof ClipPlayer> | null>(null)
const at = ref(props.clip.trim_in_ms)
const seek = (ms: number) => void player.value?.seek(ms)

/** A trim that is not saved yet stays while another clip is looked at. */
const draft = computed(() => {
  const d = drafts.get(props.clip.uuid)
  // Cut on another film, before the clip got this file.
  return d?.path === props.clip.current_path ? d : undefined
})
const from = computed({ get: () => draft.value?.from ?? props.clip.trim_in_ms, set: (v) => setTrim(v, to.value) })
const to = computed({ get: () => draft.value?.to ?? props.clip.trim_out_ms, set: (v) => setTrim(from.value, v) })
const wholeFile = computed(() => from.value === 0 && to.value === props.clip.duration_ms)
const movedElsewhere = computed(
  () => !!draft.value && (draft.value.was[0] !== props.clip.trim_in_ms || draft.value.was[1] !== props.clip.trim_out_ms),
)
function setTrim(a: number, b: number) {
  const c = props.clip
  if (binned.value || !(a >= 0 && a < b && b <= c.duration_ms)) return
  // While a save is on its way, back to the old value is a change too.
  if (a === c.trim_in_ms && b === c.trim_out_ms && !saving.value) drafts.delete(c.uuid)
  else drafts.set(c.uuid, { from: a, to: b, was: draft.value?.was ?? [c.trim_in_ms, c.trim_out_ms], path: c.current_path })
}
const forget = () => drafts.delete(props.clip.uuid)
function cutAt(edge: 'from' | 'to') {
  const frame = frameMs(props.clip)
  const here = frameAt(at.value, props.clip)
  if (edge === 'from') setTrim(here, to.value > here ? to.value : props.clip.duration_ms)
  // The frame on screen is the last one that plays.
  else setTrim(from.value < here ? from.value : 0, onFrame(here + frame, props.clip))
}
/** What was moved while the answer was on its way is not saved yet. */
function saved(d: NonNullable<typeof draft.value>) {
  if (draft.value === d) forget()
  else if (draft.value) draft.value.was = [d.from, d.to]
}
async function save() {
  const d = draft.value
  if (!d) return
  const { uuid, trim_in_ms, trim_out_ms, current_path } = props.clip
  await run(async () => {
    // Aether may have cut it while this page was not told of it. Asked of the
    // library, because this panel may be gone when the answer comes.
    await refreshAsset(uuid)
    const now = assets.value.find((a) => a.uuid === uuid)
    if (now?.trim_in_ms !== trim_in_ms || now.trim_out_ms !== trim_out_ms || now.current_path !== current_path || !drafts.has(uuid)) return
    if (await clips.saveTrim(props.clip, d.from, d.to)) saved(d)
  })
}

const naming = ref<{ name: string } | null>(null)
const subName = ref<HTMLInputElement | null>(null)
async function startSubclip() {
  naming.value = { name: `${clipName(props.clip)} (${subclips.value.length + 1})`.slice(0, 255) }
  await nextTick()
  subName.value?.select()
}
async function makeIt() {
  const wanted = naming.value?.name.trim()
  if (!wanted) return
  const d = draft.value
  const made = await run(() => clips.makeSubclip(props.clip, wanted, from.value, to.value))
  if (typeof made !== 'string') return
  naming.value = null
  // The two ends were for the sub-clip, not for the file.
  if (draft.value === d) forget()
  tab.value = 'sub'
}

/** Space, I, O and the arrows, wherever in the panel nothing else wants them. */
function onKey(e: KeyboardEvent) {
  const on = e.target as HTMLElement
  if (e.ctrlKey || e.altKey || e.metaKey || on.closest('input, select, textarea')) return
  const step = e.shiftKey ? 1000 : frameMs(props.clip)
  const move = (ms: number) => {
    player.value?.pause()
    seek(onFrame(at.value + ms, props.clip))
  }
  if (e.key === ' ' && !on.closest('button')) void player.value?.toggle()
  else if (e.code === 'KeyI') cutAt('from')
  else if (e.code === 'KeyO') cutAt('to')
  else if (e.key === 'ArrowLeft') move(-step)
  else if (e.key === 'ArrowRight') move(step)
  else return
  e.preventDefault()
}

// --- Below --------------------------------------------------------------
const parent = computed(() => (props.clip.parent_uuid ? assets.value.find((a) => a.uuid === props.clip.parent_uuid) : undefined))
const subclips = computed(() => assets.value.filter((a) => a.parent_uuid === props.clip.uuid))

// --- Another file -------------------------------------------------------
const { replacement } = useReplacement(
  () => props.clip,
  // Whatever can end the way back, or open it.
  () => JSON.stringify([props.clip, ...subclips.value].map((c) => [c.uuid, c.current_path, c.trim_in_ms, c.trim_out_ms, c.status, c.deleted_at])),
)
const isOld = computed(() => binned.value && replacement.value?.old_uuid === props.clip.uuid)
const today = (iso: string) => new Date(iso).toDateString() === new Date().toDateString()
const why = computed(() => whyNot(`undo.${replacement.value?.undo.reason}`))
const replaceable = computed(() => canReplace.value && !binned.value && !props.clip.parent_uuid && props.clip.status !== 'processing')
/** A cut that was not saved was made on the file before. */
watch(() => props.clip.current_path, () => {
  forget()
  at.value = props.clip.trim_in_ms
})

type Tab = 'qc' | 'sub' | 'facts'
const tab = ref<Tab>('qc')
const tabs = computed(() => [
  { value: 'qc' as Tab, label: t('clip.qc'), count: worries(props.clip) || undefined },
  { value: 'sub' as Tab, label: t('clip.subs'), count: subclips.value.length || undefined },
  { value: 'facts' as Tab, label: t('clip.facts') },
])

const fps = computed(() => (props.clip.fps_num && props.clip.fps_den ? props.clip.fps_num / props.clip.fps_den : 0))
const about = computed(() => {
  const type = typeOf(props.clip)
  return [
    type && t(`type.${type}`),
    props.clip.duration_ms > 0 && clock(props.clip.duration_ms),
    fps.value && `${number(fps.value, Number.isInteger(fps.value) ? 0 : 2)} fps`,
    ageOf(props.clip),
  ].filter(Boolean).join(' · ')
})
const facts = computed(() => {
  const c = props.clip
  return [
    { label: t('lib.folder'), value: binned.value ? c.original_virtual_folder || '/' : c.virtual_folder },
    { label: t('lib.path'), value: c.current_path, mono: true },
    c.ingest_source && { label: t('clip.source'), value: c.ingest_source },
    c.deleted_at && { label: t('clip.binnedAt'), value: when(c.deleted_at) },
    { label: 'uuid', value: c.uuid, mono: true },
  ].filter((f): f is { label: string; value: string; mono?: boolean } => !!f)
})
const lacksPictures = computed(() => !binned.value && props.clip.status === 'ready' && !props.clip.analysis?.filmstrip)

async function copyPath() {
  const ok = await copyText(props.clip.current_path)
  toast(ok ? 'success' : 'warning', t(ok ? 'fix.copied' : 'fix.notCopied'), props.clip.current_path)
}
</script>

<script lang="ts">
const drafts = reactive(new Map<string, { from: number; to: number; was: [number, number]; path: string }>())
</script>

<style scoped>
.newer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  margin-top: var(--space-1);
}
.detail {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
}
.detail > * {
  flex: none;
}
.tabs {
  align-self: flex-start;
}
.top {
  display: flex;
  gap: var(--space-2);
}
.name {
  flex: 1;
  min-width: 0;
  padding: 0 4px;
  margin-left: -4px;
  overflow: hidden;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  background: none;
  font: var(--fw-bold) var(--fs-lg) / 1.5 var(--font-ui);
  text-overflow: ellipsis;
}
.name:not([readonly]):is(:hover, :focus) {
  border-color: var(--border-medium);
  background: var(--bg-input);
}
.trim,
.foot {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
.trim span {
  margin-right: var(--space-2);
}
.trim .pair {
  display: flex;
  gap: var(--space-2);
  margin-right: 0;
}
.trim b {
  color: var(--text-primary);
  font-family: var(--font-mono);
}
.trim .input {
  flex: 1;
  min-width: 160px;
}
.foot {
  margin-top: auto;
  padding-top: var(--space-3);
  border-top: 1px solid var(--border-subtle);
}
.rows {
  display: grid;
  gap: var(--space-1);
}
.row {
  display: grid;
  grid-template-columns: auto 1fr auto;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-2);
  border: 0;
  border-radius: var(--radius-md);
  background: var(--surface-row);
  font-size: var(--fs-xs);
  text-align: left;
  cursor: pointer;
}
.row:hover {
  background: var(--bg-hover);
}
.row em {
  color: var(--text-secondary);
  font-style: normal;
}
.facts {
  display: grid;
  grid-template-columns: auto 1fr;
  gap: var(--space-1) var(--space-3);
  font-size: var(--fs-xs);
}
.facts dt {
  color: var(--text-secondary);
}
.facts dd {
  overflow-wrap: anywhere;
}
</style>
