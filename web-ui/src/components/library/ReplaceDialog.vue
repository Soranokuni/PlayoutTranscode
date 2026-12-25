<template>
  <Teleport to="body">
    <div v-if="step" class="scrim" @click.self="close">
      <div ref="panel" :class="['dialog', 'replace', step]" role="dialog" aria-modal="true" :aria-labelledby="titleId">
        <header>
          <h2 :id="titleId">{{ t(step === 'pick' ? 'replace.pick' : step === 'undo' ? 'replace.undoAsk' : 'replace.title') }}</h2>
          <p>{{ clipName(clip!) }}<template v-if="step === 'pick' && clip!.duration_ms > 0"> · {{ clock(clip!.duration_ms) }}</template></p>
        </header>

        <div v-if="step === 'pick'" class="body">
          <input v-model="typed" class="input" type="search" :aria-label="t('replace.search')" :placeholder="t('replace.search')" />
          <div class="choices">
            <button v-for="c in choices.slice(0, MOST)" :key="c.clip.uuid" type="button" @click="compare(c.clip)">
              <MediaImage :path="c.clip.analysis?.thumb" />
              <span>
                <b class="cut" :title="clipName(c.clip)">{{ clipName(c.clip) }}</b>
                <em>{{ c.at ? when(c.at) : c.clip.virtual_folder }}</em>
              </span>
              <i class="num">{{ clock(c.clip.duration_ms) }}<small>{{ apart(c.clip.duration_ms - clip!.duration_ms) }}</small></i>
            </button>
          </div>
          <p v-if="!choices.length" class="hint">{{ t(typed ? 'replace.noneFound' : 'replace.none') }}</p>
          <p v-else-if="choices.length > MOST" class="hint">{{ t('replace.moreOfThem', { n: choices.length - MOST }) }}</p>
          <p class="hint">{{ t('replace.howTo') }}<template v-if="inWork"> {{ t('replace.inWork', { n: inWork }) }}</template></p>
        </div>

        <div v-else-if="step === 'undo'" class="body">
          <FilePair v-if="back" :before="sideOf(back.now)" :after="sideOf(back.after)" />
          <p class="keep">{{ t('replace.undoBody') }}</p>
        </div>

        <div v-else class="body">
          <p v-if="!plan" class="hint" role="status">{{ t('common.working') }}</p>
          <template v-else>
            <FilePair :before="{ ...sideOf(plan.old), missing: !plan.old.file_present }" :after="{ name: fileName(plan.new.current_path), says: `${clock(plan.new.duration_ms)} · ${apart(plan.new.duration_ms - plan.old.duration_ms) || t('replace.same')}` }">
              <button type="button" class="btn btn--ghost btn--sm" :disabled="busy" @click="pick(clip!)">{{ t('replace.other') }}</button>
            </FilePair>

            <div class="frames">
              <section>
                <h3>{{ t('replace.first') }} <span>{{ t('trim.inShort') }}</span></h3>
                <div>
                  <FrameShot :label="t('replace.now')" :time="clock(plan.trim.in_ms)" :frames="oldFrames" :ms="plan.trim.in_ms" :none="lost" />
                  <FrameShot :label="t('replace.after')" :time="clock(willPlay?.[0] ?? plan.trim.in_ms)" :frames="newFrames" :ms="willPlay?.[0] ?? plan.trim.in_ms" :none="missing(plan.trim.in_ms)" :tone="black ? 'amb' : missing(plan.trim.in_ms) ? 'bad' : undefined" />
                </div>
              </section>
              <section>
                <h3>{{ t('replace.last') }} <span>{{ t('trim.outShort') }}</span></h3>
                <div>
                  <FrameShot :label="t('replace.now')" :time="clock(plan.trim.out_ms)" :frames="oldFrames" :ms="lastOf(plan.old, plan.trim.in_ms, plan.trim.out_ms)" :none="lost" />
                  <FrameShot :label="t('replace.after')" :time="clock(willPlay?.[1] ?? plan.trim.out_ms)" :frames="newFrames" :ms="willPlay ? lastOf(plan.new, ...willPlay) : 0" :none="willPlay ? undefined : notThere" :tone="willPlay ? undefined : 'bad'" />
                </div>
              </section>
            </div>
            <p class="hint">
              <template v-if="black"><b>{{ t('replace.black') }}</b> {{ t('replace.blackWhy') }}</template>
              <template v-else>{{ t(lost ? 'replace.lookAlone' : 'replace.look') }}</template>
            </p>

            <fieldset v-if="!plan.trim.fits" class="choice">
              <legend>{{ t('replace.trimNot', { out: ends[0], end: ends[1] }) }}</legend>
              <label v-if="plan.trim.can_clamp">
                <input v-model="policy" type="radio" value="clamp" />
                <span><b>{{ t('replace.clamp') }}</b><em class="num">{{ spanOf(plan.trim.in_ms, plan.new.duration_ms, true) }}</em></span>
              </label>
              <label>
                <input v-model="policy" type="radio" value="reset" />
                <span><b>{{ t('replace.reset') }}</b><em class="num">{{ spanOf(0, plan.new.duration_ms, true) }}</em></span>
              </label>
            </fieldset>
            <ul v-if="checks.length" class="checks">
              <li v-for="c in checks" :key="c.key" :class="c.tone">
                <AppIcon :name="c.tone === 'ok' ? 'check' : c.tone === 'no' ? 'alert' : 'info'" :size="16" />
                <b>{{ c.what }}</b><span v-if="c.says" class="num">{{ c.says }}</span>
              </li>
            </ul>

            <div v-if="stops.length" class="notice-box red">
              <b>{{ stops.length === 1 ? t('replace.stops', { name: stops[0]!.display_name }) : t('replace.stopsMany', { n: stops.length }) }}</b>
              <p>{{ stops.length === 1 ? t('replace.stopsWhy', { out: near(stops[0]!.out_ms, plan.new.duration_ms)[0], end: near(stops[0]!.out_ms, plan.new.duration_ms)[1] }) : t('replace.stopsManyWhy', { end: clock(plan.new.duration_ms) }) }}</p>
            </div>
            <div v-if="onAir" class="notice-box amb">
              <b>{{ t('replace.inList') }}</b>
              <p>{{ t('replace.inListWhy') }}</p>
            </div>
            <p v-else-if="notSure" class="hint">{{ t('replace.notSaid') }}</p>
            <p class="keep"><b>{{ t('replace.keeps') }}</b> {{ kept }}. {{ t('replace.newGoes', { name: clipName(other!) }) }}</p>
          </template>
        </div>

        <footer>
          <span v-if="step === 'compare' && plan" class="note"><AppIcon name="undo" :size="14" />{{ t(plan.old.file_present ? 'replace.canUndo' : 'replace.canUndoMissing') }}</span>
          <button ref="no" type="button" class="btn" @click="close">{{ t('common.cancel') }}</button>
          <button v-if="step === 'compare'" type="button" class="btn btn--primary" :disabled="busy || !plan || !willPlay" @click="replace">
            {{ busy ? t('replace.busy') : t(stops.length > 1 ? 'replace.okCutMany' : stops.length ? 'replace.okCut' : 'replace.ok') }}
          </button>
          <button v-else-if="step === 'undo'" type="button" class="btn btn--primary" :disabled="busy" @click="undo">
            {{ busy ? t('replace.busy') : t('replace.undoOk') }}
          </button>
        </footer>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
/**
 * Gives a clip another file: which one, what changes, and back again. It shows
 * what the service would do and sends along what it showed, so nothing is
 * replaced that looks different by then.
 */
import { computed, nextTick, onUnmounted, ref, shallowRef, useId } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import MediaImage from '../ui/MediaImage.vue'
import FilePair from './FilePair.vue'
import FrameShot from './FrameShot.vue'
import { call } from '../../api/call'
import { t } from '../../i18n'
import { ageOf, clipName, tpOf } from '../../lib/clips'
import { apart, clock, exactClock, fileName, number, plain, when } from '../../lib/format'
import { framesOf, type Frames } from '../../lib/frames'
import { toast } from '../../lib/toast'
import { useModal } from '../../composables/useModal'
import { replacePath, whyNot, type FileSide, type Plan } from '../../composables/useReplace'
import { useStream, type AssetRecord } from '../../composables/useEventStream'

const emit = defineEmits<{ done: [] }>()
const { assets, jobs, refreshAsset } = useStream()

const step = ref<'' | 'pick' | 'compare' | 'undo'>('')
/** As it was when the question was asked: the list behind goes on changing. */
const clip = shallowRef<AssetRecord | null>(null)
const other = shallowRef<AssetRecord | null>(null)
const plan = shallowRef<Plan | null>(null)
const policy = ref<'' | 'clamp' | 'reset'>('')
const onAir = ref(false)
/** Aether has not said, or not all of it. */
const notSure = ref(false)
const busy = ref(false)
const back = shallowRef<{ now: Pick<FileSide, 'current_path' | 'duration_ms'>; after: Pick<FileSide, 'current_path' | 'duration_ms'> } | null>(null)
const oldFrames = shallowRef<Frames | null>(null)
const newFrames = shallowRef<Frames | null>(null)

const titleId = useId()
const panel = ref<HTMLElement | null>(null)
const no = ref<HTMLButtonElement | null>(null)
useModal(() => !!step.value, panel, () => no.value, close)

function letGo() {
  oldFrames.value?.close()
  newFrames.value?.close()
  oldFrames.value = newFrames.value = null
}
onUnmounted(letGo)
function close() {
  // What was sent is done whatever this window does.
  if (busy.value) return
  letGo()
  step.value = ''
}

// --- With which file ----------------------------------------------------
const MOST = 60
const typed = ref('')
function pick(of: AssetRecord) {
  letGo()
  typed.value = ''
  clip.value = of
  step.value = 'pick'
}
const inWork = computed(() => [...jobs.value.values()].filter((j) => j.state === 'Processing').length)
const readyAt = computed(() => {
  const out = new Map<string, string>()
  for (const j of jobs.value.values()) {
    if (j.uuid && j.finished_at && j.state === 'Completed' && (out.get(j.uuid) ?? '') < j.finished_at) out.set(j.uuid, j.finished_at)
  }
  return out
})
/** The last ones to come in first: the corrected file is one of them. */
const choices = computed(() => {
  if (step.value !== 'pick') return []
  const parents = new Set(assets.value.map((a) => a.parent_uuid))
  const q = plain(typed.value.trim())
  return assets.value
    .filter(
      (a) =>
        a.status === 'ready' && !a.parent_uuid && !parents.has(a.uuid) && a.uuid !== clip.value?.uuid && a.duration_ms > 0 &&
        (!q || plain(`${a.display_name}\n${a.current_path}`).includes(q)),
    )
    .map((a) => ({ clip: a, at: readyAt.value.get(a.uuid) ?? '' }))
    .sort((a, b) => b.at.localeCompare(a.at) || clipName(a.clip).localeCompare(clipName(b.clip), 'el'))
})

// --- What changes -------------------------------------------------------
let seq = 0
async function compare(by: AssetRecord) {
  const of = clip.value!
  const mine = ++seq
  other.value = by
  plan.value = null
  policy.value = ''
  onAir.value = notSure.value = false
  step.value = 'compare'
  await nextTick()
  no.value?.focus()
  const [r] = await Promise.all([ask({ with_uuid: by.uuid, dry_run: true }), lookUp(of.uuid)])
  if (mine !== seq || step.value !== 'compare') return
  if (!r.ok) {
    toast('error', t('replace.notNow'), whyNot(r.error))
    return pick(of)
  }
  plan.value = r.data as Plan
  // On air the service lets two play, and the clip itself may be one of them.
  oldFrames.value = plan.value.old.file_present ? framesOf(of.uuid, { only: 2 }) : null
  newFrames.value = framesOf(by.uuid, { after: oldFrames.value?.over })
}
const ask = (body: object) => call<Plan>(replacePath(clip.value!.uuid), { method: 'POST', body })
async function lookUp(uuid: string) {
  const r = await call<{ known: boolean; truncated: boolean; used: unknown[] }>('/api/v2/in-use/check', { method: 'POST', body: { uuids: [uuid] } })
  if (clip.value?.uuid !== uuid) return
  onAir.value = !!r.data.used?.length
  notSure.value = !r.ok || r.data.known !== true || r.data.truncated === true
}

/** What it will play, or null while that is still to be decided. */
const willPlay = computed<[number, number] | null>(() => {
  const p = plan.value
  if (!p) return null
  if (p.trim.fits && p.trim.after_in_ms !== null && p.trim.after_out_ms !== null) return [p.trim.after_in_ms, p.trim.after_out_ms]
  if (policy.value === 'clamp') return [p.trim.in_ms, p.new.duration_ms]
  return policy.value === 'reset' ? [0, p.new.duration_ms] : null
})
/** Two moments that a person has to tell apart. */
const near = (a: number, b: number) => (a !== b && clock(a) === clock(b) ? [exactClock(a), exactClock(b)] : [clock(a), clock(b)])
const ends = computed(() => near(plan.value!.trim.out_ms, plan.value!.new.duration_ms))
const spanOf = (from: number, to: number, plays = false) =>
  t('clip.fromTo', { from: clock(from), to: clock(to) }) + (plays ? ` · ${t('replace.plays', { ms: clock(to - from) })}` : '')
const sideOf = (f: Pick<FileSide, 'current_path' | 'duration_ms'>) => ({ name: fileName(f.current_path), says: clock(f.duration_ms) })
const lastOf = (f: FileSide, from: number, to: number) => Math.max(from, Math.floor(to - (f.fps_num > 0 ? (1000 * f.fps_den) / f.fps_num : 40)))

const lost = computed(() => (plan.value?.old.file_present ? undefined : t('replace.gone')))
const notThere = computed(() => t('replace.notThere', { end: clock(plan.value!.new.duration_ms) }))
/** Only before somebody has decided: then it shows what that would play. */
const missing = (ms: number) => (!willPlay.value && ms >= plan.value!.new.duration_ms ? notThere.value : undefined)
const black = computed(() => {
  const from = willPlay.value?.[0]
  return from !== undefined && !!other.value?.analysis?.black?.some(([a, b]) => a <= from && from < b)
})

const subs = computed(() => plan.value?.subclips.filter((s) => !s.in_bin) ?? [])
const stops = computed(() => subs.value.filter((s) => !s.fits))
const rate = (f: FileSide) => f.fps_num / (f.fps_den || 1)
const rateText = (f: FileSide) => number(rate(f), Number.isInteger(rate(f)) ? 0 : 2)
/** The marks a person gave, in short. */
const marks = (f: FileSide) => [ageOf(f), tpOf(f)].filter(Boolean).join(' + ')

const checks = computed(() => {
  const p = plan.value
  if (!p) return []
  const out: { key: string; tone: 'ok' | 'no' | 'note-line'; what: string; says?: string }[] = []
  if (p.trim.fits) out.push({ key: 'trim', tone: 'ok', what: t('replace.trimFits'), says: p.trim.whole_file ? t('replace.whole') : spanOf(...willPlay.value!) })
  for (const s of subs.value) {
    out.push({
      key: s.uuid,
      tone: s.fits ? 'ok' : 'no',
      what: t('replace.sub', { name: s.display_name }),
      says: s.fits ? spanOf(s.after_in_ms ?? s.in_ms, s.after_out_ms ?? s.out_ms) : `${spanOf(s.in_ms, s.out_ms)} · ${t('replace.fitsNot')}`,
    })
  }
  const [was, brings] = [marks(p.old), marks(p.new)]
  if (brings && brings !== was) {
    out.push({ key: 'marks', tone: 'note-line', what: was ? t('replace.marks', { was, brings }) : t('replace.marksNone', { brings }) })
  }
  if (p.old.fps_num > 0 && p.old.fps_num * p.new.fps_den !== p.new.fps_num * p.old.fps_den) {
    out.push({ key: 'fps', tone: 'note-line', what: t('replace.fps'), says: `${rateText(p.old)} → ${rateText(p.new)} fps` })
  }
  return out
})
const kept = computed(() =>
  [t('replace.keepName'), t('replace.keepFolder'), t('replace.keepMarks'), plan.value?.trim.fits && 'trim', subs.value.length && 'sub-clips'].filter(Boolean).join(', '),
)

// --- Do it, and back ----------------------------------------------------
async function replace() {
  const [of, by, p] = [clip.value!, other.value!, plan.value!]
  busy.value = true
  const tail = ` ${t('replace.oldName')}`
  const r = await ask({
    with_uuid: by.uuid,
    seen: p.seen,
    old_name: [...clipName(of)].slice(0, 100).join('') + tail,
    ...(p.trim.fits ? {} : { if_trim_does_not_fit: policy.value }),
  })
  busy.value = false
  if (r.error === 'changed') {
    toast('warning', t('replace.changed'))
    letGo()
    return void compare(by)
  }
  if (!r.ok) return void toast('error', t('common.failed'), whyNot(r.error))
  toast('success', t('replace.done'), t('replace.doneWhy'), { label: t('replace.undo'), run: () => void askUndo(of) })
  close()
  await Promise.all([refreshAsset(of.uuid), refreshAsset(by.uuid), ...p.subclips.map((s) => refreshAsset(s.uuid))])
  emit('done')
}

/** From either of the two. */
async function askUndo(of: AssetRecord) {
  if (step.value) return
  const r = await call<{ now: FileSide; after: FileSide }>(`${replacePath(of.uuid)}/undo`, { method: 'POST', body: { dry_run: true } })
  // Meanwhile another window may have been opened.
  if (step.value) return
  if (!r.ok) return void toast('warning', t('replace.undoNot'), whyNot(r.error))
  clip.value = of
  back.value = r.data.now && r.data.after ? { now: r.data.now, after: r.data.after } : null
  step.value = 'undo'
}
async function undo() {
  busy.value = true
  const r = await call<{ asset_uuid: string; back_uuid: string }>(`${replacePath(clip.value!.uuid)}/undo`, { method: 'POST' })
  busy.value = false
  close()
  if (!r.ok) return void toast('warning', t('replace.undoNot'), whyNot(r.error))
  toast('success', t('replace.undone'), t('replace.undoneWhy'))
  const touched = [r.data.asset_uuid!, r.data.back_uuid!]
  touched.push(...assets.value.filter((a) => a.parent_uuid === r.data.asset_uuid).map((a) => a.uuid))
  await Promise.all(touched.map((u) => refreshAsset(u)))
  emit('done')
}

defineExpose({ pick: (of: AssetRecord) => { if (!step.value) pick(of) }, undo: askUndo })
</script>

<style scoped>
.replace {
  display: flex;
  flex-direction: column;
  width: min(940px, 100%);
  padding: 0;
  overflow: hidden;
  font-size: var(--fs-sm);
}
.replace.pick {
  width: min(600px, 100%);
}
.replace.undo {
  width: min(560px, 100%);
}
header {
  flex: none;
  padding: var(--space-4) var(--space-5) var(--space-3);
}
header h2 {
  margin: 0;
}
header p {
  overflow-wrap: anywhere;
}
.body {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  min-height: 0;
  overflow-y: auto;
  padding: 2px var(--space-5) var(--space-3);
}
.body > * {
  flex: none;
}
footer {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: var(--space-2);
  padding: var(--space-3) var(--space-5);
  border-top: 1px solid var(--border-subtle);
}
.note {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-right: auto;
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
.hint {
  font-size: var(--fs-xs);
  line-height: 1.5;
}
.hint b,
.keep b {
  color: var(--text-primary);
}
.keep {
  line-height: 1.5;
}
.frames {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--space-4);
}
.frames h3 {
  margin: 0 0 6px;
  font-size: var(--fs-sm);
}
.frames h3 span {
  margin-left: 4px;
  color: var(--text-muted);
  font: 500 11px / 1 var(--font-mono);
}
.frames section > div {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
}
@media (max-width: 760px) {
  .frames {
    grid-template-columns: 1fr;
  }
}
.choice {
  min-width: 0;
  margin: 0;
  padding: 4px 12px 10px;
  border: 1px solid var(--status-warning);
  border-radius: var(--radius-lg);
}
.choice legend {
  padding: 0 6px;
  font-weight: var(--fw-semibold);
}
.choice label {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 7px 4px;
  cursor: pointer;
}
.choice input {
  flex: none;
  width: 15px;
  height: 15px;
  margin: 3px 0 0;
  accent-color: var(--accent-primary);
}
.choice b {
  display: block;
  font-weight: var(--fw-semibold);
}
.choice em {
  color: var(--text-secondary);
  font-style: normal;
}
.checks {
  margin: 0;
  padding: 0;
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  list-style: none;
}
.checks li {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 12px;
}
.checks li + li {
  border-top: 1px solid var(--border-subtle);
}
.checks b {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
  font-weight: var(--fw-semibold);
}
.checks span {
  color: var(--text-secondary);
}
.checks .ok :deep(svg) {
  color: var(--status-ready);
}
.checks .note-line :deep(svg) {
  color: var(--accent-primary);
}
.checks .no :deep(svg),
.checks .no span {
  color: var(--status-error);
}
.choices {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.choices button {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 6px;
  border: 1px solid transparent;
  border-radius: var(--radius-lg);
  background: var(--surface-row);
  text-align: left;
  cursor: pointer;
}
.choices button:hover {
  border-color: var(--accent-primary);
}
.choices .pic {
  flex: none;
  width: 92px;
}
.choices button > span:not(.pic) {
  flex: 1;
  min-width: 0;
}
.choices b,
.choices em {
  display: block;
}
.choices em,
.choices i {
  color: var(--text-secondary);
  font-size: var(--fs-xs);
  font-style: normal;
}
.choices i {
  padding-right: 6px;
  font-family: var(--font-mono);
  text-align: right;
}
.choices small {
  display: block;
  color: var(--text-muted);
}
</style>
