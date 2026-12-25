<template>
  <section ref="root" class="card queue" :aria-label="t('queue.title')">
    <div class="card-head">
      <h2>{{ t('queue.title') }}<span class="count">{{ active }}</span></h2>
      <span class="push" />
      <button v-if="failed.length" class="btn btn--sm" :disabled="retryingAll" @click="askRetryAll">
        <AppIcon name="refresh" :size="14" />{{ t(retryingAll ? 'queue.retryingAll' : 'queue.retryAll', { n: failed.length }) }}
      </button>
      <button
        v-if="failed.length"
        class="btn btn--sm btn--ghost"
        :disabled="clearing"
        :title="t('queue.clearAllHint')"
        @click="clearAll"
      >
        <AppIcon name="broom" :size="14" />{{ t('queue.clearAll', { n: failed.length }) }}
      </button>
    </div>

    <p v-if="!active" class="empty">{{ t('queue.empty') }}</p>
    <p v-else-if="queued.length > 1" class="muted small lead">{{ t('queue.lead') }}</p>
    <p class="sr" role="status">{{ said }}</p>

    <ul class="rows">
      <li v-for="job in processing" :key="job.id" :data-row="job.id" class="row">
        <div class="line">
          <span class="name cut" :title="job.input_path">{{ fileName(job.input_path) }}</span>
          <span v-if="attempt(job)" class="chip tone-warn">{{ attempt(job) }}</span>
          <span :class="['chip', cancelling(job) ? 'tone-warn' : 'tone-busy']">
            {{ phaseOf(job) }}
          </span>
          <span class="push" />
          <!-- Publishing is one rename and one write. It cannot be stopped, and
               the service would refuse. -->
          <button
            v-if="job.phase !== 'publishing'"
            class="btn btn--icon btn--sm"
            :disabled="busy.has(job.id) || cancelling(job)"
            :aria-label="t('queue.cancelRunning', { name: fileName(job.input_path) })"
            :title="t('queue.cancelRunning', { name: fileName(job.input_path) })"
            @click="run(job.id, () => cancel(job.id))"
          >
            <AppIcon name="close" :size="14" />
          </button>
        </div>
        <ProgressBar
          :label="fileName(job.input_path)"
          :percent="job.progress"
          :determinate="(job.duration_ms || 0) > 0 || job.duration_secs > 0 || job.source_frame_count > 0"
          :speed="job.encode_speed"
          :duration-ms="job.duration_ms || (job.duration_secs || 0) * 1000"
          :current-time-ms="job.current_time_ms || 0"
        />
        <p class="muted small num">{{ facts(job) }}</p>
      </li>

      <li
        v-for="(job, i) in waitingShown"
        :key="job.id"
        :data-row="job.id"
        :data-place="job.priority === 'now' ? undefined : job.id"
        :class="['row', 'line', {
          dragged: drag.dragged.value === job.id,
          over: target?.id === job.id && !target.after,
          under: target?.id === job.id && target.after,
        }]"
      >
        <button
          type="button"
          class="handle"
          :disabled="job.priority === 'now'"
          :aria-label="t('queue.moveOf', { name: fileName(job.input_path) })"
          :title="t('queue.moveHint')"
          @pointerdown="drag.down($event, job.id)"
          @keydown="onMoveKey($event, job.id)"
        >
          <AppIcon name="more-vertical" :size="16" /><AppIcon name="more-vertical" :size="16" />
        </button>
        <span class="muted num place">{{ i + 1 }}</span>
        <span class="name cut" :title="job.input_path">{{ fileName(job.input_path) }}</span>
        <span v-if="attempt(job)" class="chip tone-warn">{{ attempt(job) }}</span>
        <span :class="['chip', { 'tone-busy': job.priority === 'now' }]">{{ waits(job) }}</span>
        <span class="muted small cut stage">
          {{ job.priority === 'now' ? stage(job.current_stage) : waitsFor(job, paused) }}
        </span>
        <span class="push" />
        <select
          class="select order"
          :value="job.priority ?? 'normal'"
          :disabled="busy.has(job.id)"
          :aria-label="t('queue.priorityOf', { name: fileName(job.input_path) })"
          @change="onPriority(job.id, $event)"
        >
          <option value="high">{{ t('priority.high') }}</option>
          <option value="normal">{{ t('priority.normal') }}</option>
          <option value="low">{{ t('priority.low') }}</option>
          <option v-if="job.priority === 'now'" value="now">{{ t('priority.now') }}</option>
        </select>
        <button
          class="btn btn--sm btn--ghost"
          :disabled="job.priority === 'now' || job.id === firstMovable"
          :aria-label="t('queue.firstOf', { name: fileName(job.input_path) })"
          @click="moveTo(job.id, 0), stay(job.id)"
        >
          {{ t('queue.first') }}
        </button>
        <button
          class="btn btn--sm"
          :disabled="busy.has(job.id) || job.priority === 'now'"
          :aria-label="t('queue.nowOf', { name: fileName(job.input_path) })"
          :title="t('queue.nowHint')"
          @click="run(job.id, () => setPriority(job.id, 'now')).then(() => stay(job.id))"
        >
          {{ t('queue.now') }}
        </button>
        <button
          class="btn btn--icon btn--sm"
          :disabled="busy.has(job.id)"
          :aria-label="t('queue.cancelWaiting', { name: fileName(job.input_path) })"
          :title="t('queue.cancelWaiting', { name: fileName(job.input_path) })"
          @click="run(job.id, () => cancel(job.id))"
        >
          <AppIcon name="close" :size="14" />
        </button>
      </li>

      <li v-if="queued.length > waitingShown.length" class="row more">
        <button type="button" class="btn btn--sm" @click="shown += STEP">{{ t('lib.more', { n: queued.length - waitingShown.length }) }}</button>
      </li>

      <li v-for="{ job, why } in failed" :key="job.id" :data-row="job.id" class="row bad">
        <div class="line">
          <span class="name cut" :title="job.input_path">{{ fileName(job.input_path) }}</span>
          <span class="chip tone-bad" :title="job.error_category">{{ why.label }}</span>
          <span v-if="attempt(job)" class="muted small">{{ attempt(job) }}</span>
          <span class="push" />
          <button
            class="btn btn--sm"
            :disabled="busy.has(job.id)"
            :aria-label="t('queue.retryOf', { name: fileName(job.input_path) })"
            @click="run(job.id, () => retry(job.id))"
          >
            {{ t('queue.retry') }}
          </button>
          <button
            class="btn btn--icon btn--sm"
            :disabled="busy.has(job.id)"
            :aria-label="t('queue.dismissOf', { name: fileName(job.input_path) })"
            :title="t('queue.dismissHint')"
            @click="run(job.id, () => dismiss(job.id))"
          >
            <AppIcon name="close" :size="14" />
          </button>
        </div>
        <p v-if="why.hint">{{ why.hint }}</p>
        <!-- As the service wrote it: the sentence above may not cover it. -->
        <p v-if="job.error" class="muted small raw">{{ firstLine(job.error) }}</p>
        <p v-if="why.quarantined" class="small">{{ t('queue.quarantine') }}</p>
        <details v-if="job.stderr_log?.length">
          <summary>{{ t('queue.stderr', { n: job.stderr_log.length }) }}</summary>
          <pre>{{ job.stderr_log.join('\n') }}</pre>
        </details>
      </li>
    </ul>

    <!-- Files the operator cancelled, found again at a start. The service asks
         once, and "leave it" keeps them out until they change. -->
    <div v-if="held.length" class="held" role="region" :aria-label="t('queue.heldRegion')">
      <h3>{{ t('queue.heldTitle') }}</h3>
      <p class="muted small">{{ t('queue.heldBody') }}</p>
      <ul class="rows">
        <li v-for="job in held" :key="job.id" :data-row="job.id" class="row line">
          <span class="name cut" :title="job.input_path">{{ fileName(job.input_path) }}</span>
          <span class="muted small">{{ when(job.finished_at) }}</span>
          <span class="push" />
          <button
            class="btn btn--sm"
            :disabled="busy.has(job.id)"
            :aria-label="t('queue.ingestOf', { name: fileName(job.input_path) })"
            @click="run(job.id, () => retry(job.id))"
          >
            {{ t('queue.ingest') }}
          </button>
          <button
            class="btn btn--sm btn--ghost"
            :disabled="busy.has(job.id)"
            :aria-label="t('queue.leaveOf', { name: fileName(job.input_path) })"
            :title="t('queue.leaveHint')"
            @click="run(job.id, () => dismiss(job.id))"
          >
            {{ t('queue.leave') }}
          </button>
        </li>
      </ul>
    </div>

    <details v-if="history.length" class="history">
      <summary>{{ t('queue.history', { n: history.length }) }}</summary>
      <ul class="rows">
        <li v-for="job in historyPage" :key="job.id" :data-row="job.id" class="row line">
          <span :class="['chip', job.state === 'Cancelled' ? '' : noGood(job) ? 'tone-bad' : job.phase === 'skipped' ? 'tone-busy' : 'tone-ok']">
            {{ outcome(job) }}
          </span>
          <span class="name cut" :title="job.input_path">{{ fileName(job.input_path) }}</span>
          <button
            v-if="heldBack(job)"
            type="button"
            class="btn btn--sm btn--ghost"
            :disabled="busy.has(job.id)"
            :aria-label="t('queue.ingestOf', { name: fileName(job.input_path) })"
            :title="t(`error.${heldBack(job) ?? 'in_recycle_bin'}.hint`)"
            @click="run(job.id, () => retry(job.id))"
          >
            {{ t('queue.ingest') }}
          </button>
          <span v-else-if="job.phase === 'skipped' && job.uuid" class="muted small">
            {{ t('queue.duplicateOf', { id: job.uuid.slice(0, 8) }) }}
          </span>
          <button v-if="noGood(job) && readyOf(job)" type="button" class="btn btn--sm btn--ghost" @click="go('library', `all/${readyOf(job)}`)">
            {{ t('clip.newer') }}
          </button>
          <span class="push" />
          <span v-if="job.duration_secs" class="muted small num">{{ clock(job.duration_secs * 1000) }}</span>
          <span class="muted small num">{{ when(job.finished_at) }}</span>
          <button
            class="btn btn--icon btn--sm"
            :disabled="busy.has(job.id)"
            :aria-label="t('queue.dismissOf', { name: fileName(job.input_path) })"
            :title="t('queue.dismissHint')"
            @click="run(job.id, () => dismiss(job.id))"
          >
            <AppIcon name="close" :size="14" />
          </button>
        </li>
      </ul>
      <div v-if="pageCount > 1" class="line pager">
        <button class="btn btn--sm" :disabled="currentPage === 0" @click="page = currentPage - 1">
          {{ t('queue.newer') }}
        </button>
        <span class="num small">{{ currentPage + 1 }} / {{ pageCount }}</span>
        <button class="btn btn--sm" :disabled="currentPage >= pageCount - 1" @click="page = currentPage + 1">
          {{ t('queue.older') }}
        </button>
      </div>
      <p class="hint">{{ t('queue.historyOlder') }}</p>
    </details>
  </section>
</template>

<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import AppIcon from './ui/AppIcon.vue'
import ProgressBar from './ProgressBar.vue'
import { t } from '../i18n'
import { clock, fileName, number, stage, when } from '../lib/format'
import { describeErrorCategory } from '../lib/errorCategories'
import { cancelling, phaseOf, waitsFor } from '../lib/jobs'
import { go } from '../lib/route'
import { useActions } from '../composables/useActions'
import { useBusy } from '../composables/useBusy'
import { useJobLists } from '../composables/useJobLists'
import { useKeptFocus } from '../composables/useKeptFocus'
import { useQueueOrder } from '../composables/useQueueOrder'
import { useSameFile } from '../composables/useSameFile'
import { useRowDrag } from '../composables/useRowDrag'
import { useStream, type JobPriority, type JobRecord } from '../composables/useEventStream'

const { jobs } = useStream()
const { noGood, readyOf } = useSameFile()
const { paused, retryingAll, setPriority, retry, cancel, dismiss, clearFailed, askRetryAll } = useActions()

const root = ref<HTMLElement | null>(null)
useKeptFocus(root)

const { processing, queued, held, failed: failedJobs, finished: history, order, moving } = useJobLists()
const { said, move, moveTo, moveBeside } = useQueueOrder(queued, order, moving)
const drag = useRowDrag(moveBeside)
const target = drag.target
const firstMovable = computed(() => queued.value.find((j) => j.priority !== 'now')?.id)
function onMoveKey(e: KeyboardEvent, id: string) {
  const by = { ArrowUp: -1, ArrowDown: 1, Home: -Infinity, End: Infinity }[e.key]
  if (by === undefined) return
  e.preventDefault()
  if (Number.isFinite(by)) move(id, by)
  else moveTo(id, by < 0 ? 0 : queued.value.length)
  void nextTick(() => rowOf(id)?.scrollIntoView({ block: 'nearest' }))
}
const rowOf = (id: string) => root.value?.querySelector<HTMLElement>(`[data-row="${CSS.escape(id)}"]`)
/** The button has nothing more to do and goes grey: the focus stays in its row. */
async function stay(id: string) {
  await nextTick()
  const on = document.activeElement
  if (on && on !== document.body && !(on as HTMLButtonElement).disabled) return
  rowOf(id)?.querySelector<HTMLElement>('button:not([disabled]), select:not([disabled])')?.focus()
}

/** A long queue in parts: every change draws all that is on the page. */
const STEP = 200
const shown = ref(STEP)
const waitingShown = computed(() => queued.value.slice(0, shown.value))
const failed = computed(() => failedJobs.value.map((job) => ({ job, why: describeErrorCategory(job.error_category) })))
const active = computed(
  () => processing.value.length + queued.value.length + failed.value.length + held.value.length,
)

const PAGE = 12
const page = ref(0)
const pageCount = computed(() => Math.max(1, Math.ceil(history.value.length / PAGE)))
// Held inside the range, not reset: a file that finishes must not throw a
// reader of page 3 back to page 1.
const currentPage = computed(() => Math.min(page.value, pageCount.value - 1))
const historyPage = computed(() => history.value.slice(currentPage.value * PAGE, (currentPage.value + 1) * PAGE))

function waits(job: JobRecord): string {
  if (job.priority === 'now') return t('queue.next')
  return t(paused.value ? 'queue.paused' : 'queue.waiting')
}

function attempt(job: JobRecord): string {
  if (!job.attempt || job.attempt < 2) return ''
  return t('queue.attempt', { n: job.attempt, max: job.max_attempts ?? '?' })
}

function facts(job: JobRecord): string {
  return [
    // Until it was looked at.
    job.profile === 'pending' ? '' : job.profile,
    job.source_frame_count
      ? t('queue.frame', { now: number(job.current_frame), all: number(job.source_frame_count) })
      : '',
    job.duration_secs ? clock(job.duration_secs * 1000) : '',
    job.encode_fps ? `${number(job.encode_fps)} fps` : '',
    job.encode_bitrate,
    job.uuid?.slice(0, 8),
  ]
    .filter(Boolean)
    .join(' · ')
}

function firstLine(text: string): string {
  const line = (text.split('\n')[0] ?? '').trim()
  return line.length > 220 ? `${line.slice(0, 217)}…` : line
}

/** Not ingested again, because its clip is in the recycle bin or got another file. */
const heldBack = (job: JobRecord) =>
  job.phase === 'skipped' ? (['in_recycle_bin', 'source_replaced'] as const).find((c) => c === job.error_category) : undefined

function outcome(job: JobRecord): string {
  const held = heldBack(job)
  if (held) return t(`error.${held}`)
  if (job.state === 'Cancelled') return t('queue.historyCancelled')
  if (noGood(job)) return t(job.phase === 'skipped' ? 'queue.historyFailed' : 'error.validation_failure')
  return t(job.phase === 'skipped' ? 'queue.historySkipped' : 'queue.historyDone')
}

const { busy, run } = useBusy()

function onPriority(id: string, e: Event) {
  const select = e.target as HTMLSelectElement
  void run(id, async () => {
    await setPriority(id, select.value as JobPriority)
    // A refusal leaves the job as it was, and the list must say so.
    select.value = jobs.value.get(id)?.priority ?? 'normal'
  })
}

const clearing = ref(false)
async function clearAll() {
  clearing.value = true
  await clearFailed().finally(() => (clearing.value = false))
}
</script>

<style scoped>
.queue {
  max-width: 1180px;
  margin: 0 auto;
}
.lead {
  margin-bottom: var(--space-2);
}
.handle {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 32px;
  border: 0;
  border-radius: var(--radius-sm);
  background: none;
  color: var(--text-muted);
  cursor: grab;
  touch-action: none;
}
.handle svg + svg {
  margin-left: -10px;
}
.handle:disabled {
  visibility: hidden;
}
.place {
  flex: none;
  min-width: 20px;
  text-align: right;
}
.dragged {
  opacity: 0.45;
}
.over {
  box-shadow: inset 0 2px 0 var(--accent-primary);
}
.under {
  box-shadow: inset 0 -2px 0 var(--accent-primary);
}
.more {
  text-align: center;
}
.sr {
  position: absolute;
  width: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
.rows {
  list-style: none;
}
.row {
  scroll-margin: var(--space-6) 0;
  padding: var(--space-2) 0;
  border-top: 1px solid var(--border-subtle);
}
.row:not(.line) {
  display: grid;
  gap: var(--space-1);
}
.line {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  min-width: 0;
}
.name {
  min-width: 60px;
  font-weight: var(--fw-semibold);
}
.stage {
  flex: 0 1 auto;
}
.order {
  width: auto;
  height: var(--control-h-sm);
  font-size: var(--fs-xs);
}
.bad {
  padding-left: var(--space-3);
  border-left: var(--border-accent-w) solid var(--status-error);
}
.raw {
  overflow-wrap: anywhere;
}
summary {
  width: fit-content;
  color: var(--text-secondary);
  font-size: var(--fs-xs);
  cursor: pointer;
}
pre {
  max-height: 240px;
  margin-top: var(--space-2);
  padding: var(--space-2);
  overflow: auto;
  border-radius: var(--radius-md);
  background: var(--surface-inset);
  font: var(--fs-xs) / 1.5 var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.held {
  margin-top: var(--space-3);
  padding: var(--space-3);
  border: 1px solid color-mix(in srgb, var(--status-warning) 45%, transparent);
  border-radius: var(--radius-lg);
}
.held h3 {
  font-size: var(--fs-md);
}
.history {
  margin-top: var(--space-3);
}
.history .rows {
  margin-top: var(--space-2);
}
.pager {
  justify-content: center;
  margin: var(--space-2) 0;
}
</style>
