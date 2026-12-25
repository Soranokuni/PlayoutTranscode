<template>
  <div class="card">
    <div class="card-head">
      <SegControl v-model="tab" :label="t('settings.database')" :options="tabs" />
      <button class="btn btn--sm push" :disabled="loading" @click="refresh">
        <AppIcon name="refresh" :size="14" :class="{ spin: loading }" />{{ t('common.refresh') }}
      </button>
    </div>

    <template v-if="tab === 'assets'">
      <div class="filters">
        <SegControl
          :model-value="clips.filter.value"
          :label="t('log.filter')"
          :options="clipFilters"
          @update:model-value="pick(clips, $event)"
        />
        <input
          v-model="clips.search.value"
          class="input"
          type="search"
          :aria-label="t('db.searchClips')"
          :placeholder="t('db.searchClips')"
          @input="clips.typed"
        />
      </div>
      <div class="table-wrap">
        <table class="table">
          <thead>
            <tr>
              <th>{{ t('db.colClip') }}</th>
              <th>{{ t('lib.folder') }}</th>
              <th>{{ t('db.colType') }}</th>
              <th>{{ t('db.colTrim') }}</th>
              <th>{{ t('db.colRating') }}</th>
              <th>{{ t('lib.status') }}</th>
              <th>{{ t('db.colFps') }}</th>
              <th>{{ t('db.colMezz') }}</th>
              <th>{{ t('db.colKeys') }}</th>
              <th>{{ t('db.colSidecar') }}</th>
              <th class="acts" />
            </tr>
          </thead>
          <tbody>
            <tr v-if="!clips.rows.value.length">
              <td colspan="11" class="empty">{{ t(clips.loading.value ? 'db.loading' : 'db.nothing') }}</td>
            </tr>
            <tr v-for="a in clips.rows.value" :key="a.uuid">
              <td>
                <b class="cut wide" :title="a.display_name">{{ a.display_name || t('db.untitled') }}</b>
                <span class="mono small muted cut wide" :title="a.uuid">{{ a.uuid }}</span>
              </td>
              <td class="cut" :title="a.virtual_folder">{{ a.virtual_folder }}</td>
              <td>{{ t(a.is_subclip ? 'db.subclip' : 'db.master') }}</td>
              <td class="num nowrap">
                {{ exactClock(a.duration_ms) }}
                <span v-if="a.trim_in_ms > 0 || a.trim_out_ms < a.duration_ms" class="sub muted">
                  {{ exactClock(a.trim_in_ms) }} – {{ exactClock(a.trim_out_ms) }}
                </span>
              </td>
              <td class="nowrap">{{ a.rating || '—' }}<template v-if="a.tp && a.tp !== 'None'">, {{ a.tp }}</template></td>
              <td><span :class="['chip', clipTone(a)]">{{ clipStatus(a) }}</span></td>
              <td class="num">{{ a.fps_num > 0 ? `${a.fps_num}/${a.fps_den}` : number(a.fps ?? 0, 2) }}</td>
              <td>
                <span v-if="a.mezzanine_ok" class="chip tone-ok" :title="t('db.mezzOkHint')">{{ t('db.mezzOk') }}</span>
                <span v-else class="chip tone-warn">{{ t('db.mezzBad') }}</span>
              </td>
              <td class="num">{{ number(a.keyframe_count) }}</td>
              <td class="nowrap">
                {{ t(a.sidecar_exists ? 'db.sidecarOk' : 'db.sidecarMissing') }}
                <button v-if="canRebuild(a)" class="btn btn--sm" :disabled="busy === a.uuid" @click="rebuild(a.uuid)">
                  {{ t('db.rebuild') }}
                </button>
              </td>
              <td class="acts">
                <button
                  v-if="a.deleted_at"
                  class="btn btn--sm"
                  :disabled="busy !== null"
                  :title="t('db.restoreTo', { folder: a.original_virtual_folder || '/' })"
                  @click="restore(a.uuid)"
                >
                  {{ t('db.restore') }}
                </button>
                <button class="btn btn--sm btn--ghost" @click="openClip(a.uuid)">{{ t('db.inspect') }}</button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <TablePager
        v-model:limit="clips.limit.value"
        :from="clips.from.value"
        :to="clips.to.value"
        :total="clips.total.value"
        @update:limit="clips.first"
        @step="clips.step"
      />
    </template>

    <template v-else-if="tab === 'jobs'">
      <div class="filters">
        <SegControl
          :model-value="work.filter.value"
          :label="t('log.filter')"
          :options="jobFilters"
          @update:model-value="pick(work, $event)"
        />
        <input
          v-model="work.search.value"
          class="input"
          type="search"
          :aria-label="t('db.searchJobs')"
          :placeholder="t('db.searchJobs')"
          @input="work.typed"
        />
      </div>
      <p class="hint">
        {{ t('db.jobsKept') }} <button class="link" type="button" @click="tab = 'assets'">{{ t('db.clips') }}</button>.
      </p>
      <div class="table-wrap">
        <table class="table">
          <thead>
            <tr>
              <th>{{ t('db.colJob') }}</th>
              <th>{{ t('db.colFiles') }}</th>
              <th>{{ t('db.colProfile') }}</th>
              <th>{{ t('db.colState') }}</th>
              <th>{{ t('db.colPhase') }}</th>
              <th>{{ t('db.colAttempts') }}</th>
              <th>{{ t('db.colWhen') }}</th>
              <th>{{ t('db.colSpeed') }}</th>
              <th>{{ t('db.colError') }}</th>
              <th class="acts" />
            </tr>
          </thead>
          <tbody>
            <tr v-if="!work.rows.value.length">
              <td colspan="10" class="empty">{{ t(work.loading.value ? 'db.loading' : 'db.nothing') }}</td>
            </tr>
            <tr v-for="j in work.rows.value" :key="j.id">
              <td class="mono small">
                {{ j.id.slice(0, 8) }}
                <span class="sub muted" :title="j.uuid">{{ j.uuid?.slice(0, 8) ?? '—' }}</span>
              </td>
              <td>
                <span class="cut wide" :title="j.input_path">{{ j.input_path_display }}</span>
                <span v-if="j.output_path_display" class="cut wide small muted" :title="j.output_path">
                  {{ j.output_path_display }}
                </span>
              </td>
              <td>{{ j.profile }}</td>
              <td class="nowrap">
                <span :class="['chip', JOB_TONE[j.state]]">{{ jobState(j.state) }}</span>
                <span class="small num">&nbsp;{{ Math.round(j.progress) }}%</span>
              </td>
              <td>
                {{ named('phase', j.phase) }}
                <span class="sub small muted">{{ stage(j.current_stage) }}</span>
              </td>
              <td class="num">{{ j.attempt }} / {{ j.max_attempts }}</td>
              <td class="num nowrap">
                {{ when(j.created_at) || '—' }}
                <span v-if="j.duration_secs > 0" class="sub small muted">{{ clock(j.duration_secs * 1000) }}</span>
              </td>
              <td class="num small nowrap">
                {{ j.encode_fps > 0 ? `${number(j.encode_fps, 1)} fps` : '—' }}
                <span v-if="j.encode_speed" class="sub muted">{{ speed(j.encode_speed) }} {{ j.encode_bitrate }}</span>
              </td>
              <td>
                <template v-if="j.error">
                  <span class="cut wide" :title="j.error_category">{{ describeErrorCategory(j.error_category).label }}</span>
                  <span class="cut wide small muted" :title="j.error">{{ j.error }}</span>
                </template>
                <template v-else>—</template>
              </td>
              <td class="acts">
                <button class="btn btn--sm btn--ghost" @click="openJob(j.id)">{{ t('db.inspect') }}</button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <TablePager
        v-model:limit="work.limit.value"
        :from="work.from.value"
        :to="work.to.value"
        :total="work.total.value"
        @update:limit="work.first"
        @step="work.step"
      />
    </template>

    <div v-else-if="tab === 'folders'" class="table-wrap">
      <table class="table">
        <thead>
          <tr>
            <th>{{ t('db.colFolder') }}</th>
            <th>{{ t('db.colColor') }}</th>
            <th class="right">{{ t('db.colCount') }}</th>
            <th class="right">{{ t('db.colReady') }}</th>
            <th class="right">{{ t('db.colBin') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-if="!folders.length">
            <td colspan="5" class="empty">{{ t(loading ? 'db.loading' : 'db.noFolders') }}</td>
          </tr>
          <tr v-for="f in folders" :key="f.virtual_folder">
            <td>{{ f.virtual_folder }}</td>
            <td class="mono small">
              <i v-if="f.color" class="swatch" :style="{ backgroundColor: f.color }" />{{ f.color || t('db.noColor') }}
            </td>
            <td class="right num">{{ number(f.asset_count) }}</td>
            <td class="right num">{{ number(f.ready_count) }}</td>
            <td class="right num">{{ number(f.trashed_count) }}</td>
          </tr>
        </tbody>
      </table>
    </div>

    <template v-else>
      <dl class="sums">
        <div>
          <dt>{{ t('db.sumClips') }}</dt>
          <dd>{{ overview ? number(overview.total_assets) : '—' }}</dd>
          <p class="hint">{{ t('db.sumClipsSub', { masters: overview?.master_clips ?? 0, subs: overview?.subclips ?? 0 }) }}</p>
        </div>
        <div>
          <dt>{{ t('db.bin') }}</dt>
          <dd>{{ overview ? number(overview.trashed_assets) : '—' }}</dd>
          <p class="hint">{{ t('db.sumBinSub') }}</p>
        </div>
        <div>
          <dt>{{ t('db.jobs') }}</dt>
          <dd>{{ overview ? number(overview.total_jobs) : '—' }}</dd>
          <p class="hint">{{ t('db.sumJobsSub', { ok: overview?.completed_jobs ?? 0, failed: overview?.failed_jobs ?? 0 }) }}</p>
        </div>
        <div>
          <dt>{{ t('db.sumSize') }}</dt>
          <dd>{{ overview ? bytes(overview.db_size_bytes) : '—' }}</dd>
          <p class="hint">{{ t('db.journal', { mode: overview?.wal_mode ? 'WAL' : 'default' }) }}</p>
        </div>
      </dl>
      <details v-for="s in schema" :key="s.table_name" class="schema">
        <summary>
          <b class="mono">{{ s.table_name }}</b> <span class="muted small">{{ t('db.rowsOf', { n: s.row_count }) }}</span>
        </summary>
        <table class="table">
          <thead>
            <tr>
              <th>{{ t('db.colColumn') }}</th>
              <th>{{ t('db.colSqlType') }}</th>
              <th>{{ t('db.colKey') }}</th>
              <th>{{ t('db.colNull') }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="c in s.columns" :key="c.name">
              <td class="mono">{{ c.name }}</td>
              <td class="mono muted">{{ c.col_type || 'ANY' }}</td>
              <td>{{ c.is_pk ? t('db.yes') : '—' }}</td>
              <td>{{ t(c.not_null ? 'db.no' : 'db.yes') }}</td>
            </tr>
          </tbody>
        </table>
      </details>
    </template>

    <DetailsDialog :details="details" @close="details = null" />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import AppIcon from './ui/AppIcon.vue'
import DetailsDialog, { type Details } from './DetailsDialog.vue'
import SegControl from './ui/SegControl.vue'
import TablePager from './TablePager.vue'
import { apiFetch } from '../api/auth'
import { isKey, t } from '../i18n'
import { describeErrorCategory } from '../lib/errorCategories'
import { bytes, clock, exactClock, number, speed, stage, when } from '../lib/format'
import { toast } from '../lib/toast'
import { usePagedTable } from '../composables/usePagedTable'

interface Clip {
  uuid: string
  current_path: string
  duration_ms: number
  trim_in_ms: number
  trim_out_ms: number
  rating: string
  tp: string
  status: string
  display_name: string
  virtual_folder: string
  original_virtual_folder?: string
  mezzanine_ok: boolean
  fps: number
  fps_num: number
  fps_den: number
  total_frames: number
  gop_frames: number
  keyframe_safe_start_ms: number
  keyframe_count: number
  warnings: string[]
  is_subclip: boolean
  deleted_at?: string
  sidecar_exists: boolean
}
interface Work {
  id: string
  input_path: string
  input_path_display: string
  output_path?: string
  output_path_display?: string
  profile: string
  uuid?: string
  state: string
  phase: string
  progress: number
  current_stage: string
  duration_secs: number
  error?: string
  error_category?: string
  attempt: number
  max_attempts: number
  created_at: string
  worker_id?: string
  encode_fps: number
  encode_bitrate: string
  encode_speed: string
}
interface Overview {
  total_assets: number
  master_clips: number
  subclips: number
  trashed_assets: number
  total_jobs: number
  completed_jobs: number
  failed_jobs: number
  db_size_bytes: number
  wal_mode: boolean
}
interface Folder {
  virtual_folder: string
  color?: string
  asset_count: number
  ready_count: number
  trashed_count: number
}
interface TableSchema {
  table_name: string
  row_count: number
  columns: { name: string; col_type: string; not_null: boolean; is_pk: boolean }[]
}

const loadFailed = (why: string) => toast('error', t('db.loadFailed', { why }))
const clips = usePagedTable<Clip>('/api/v2/db/assets', 'filter', loadFailed)
const work = usePagedTable<Work>('/api/v2/db/jobs', 'state', loadFailed)
const overview = ref<Overview | null>(null)
const folders = ref<Folder[]>([])
const schema = ref<TableSchema[]>([])
const loading = ref(false)

type Tab = 'assets' | 'jobs' | 'folders' | 'schema'
const tab = ref<Tab>('assets')
const tabs = computed<{ value: Tab; label: string; count?: number }[]>(() => [
  { value: 'assets', label: t('db.clips'), count: overview.value?.total_assets },
  { value: 'jobs', label: t('db.jobs'), count: overview.value?.total_jobs },
  { value: 'folders', label: t('db.folders'), count: folders.value.length || undefined },
  { value: 'schema', label: t('db.schema') },
])
const clipFilters = computed(() => [
  { value: 'all', label: t('db.all') },
  { value: 'master', label: t('db.masters') },
  { value: 'subclip', label: t('db.subclips') },
  { value: 'ready', label: t('lib.ready') },
  { value: 'processing', label: t('lib.processing') },
  { value: 'error', label: t('lib.error') },
  { value: 'trashed', label: t('db.bin') },
])
const jobFilters = computed(() => [
  { value: 'all', label: t('db.all') },
  { value: 'Pending', label: t('db.pending') },
  { value: 'Processing', label: t('db.running') },
  { value: 'Completed', label: t('db.done') },
  { value: 'Failed', label: t('db.failed') },
  { value: 'Cancelled', label: t('db.cancelled') },
])

function pick(table: { filter: { value: string }; first: () => unknown }, value: string) {
  table.filter.value = value
  void table.first()
}

const JOB_TONE: Record<string, string> = { Completed: 'tone-ok', Processing: 'tone-busy', Failed: 'tone-bad' }
const TONE: Record<string, string> = { ready: 'tone-ok', processing: 'tone-busy', error: 'tone-bad', missing: 'tone-warn' }
const clipTone = (a: Clip) => (a.deleted_at ? '' : TONE[a.status])
const clipStatus = (a: Clip) => (a.deleted_at ? t('status.trashed') : named('status', a.status))
const jobState = (state: string) => named('db.state', state)

/** The text of a code, or the code itself where there is none. */
function named(group: string, code: string): string {
  const key = `${group}.${code}`
  return isKey(key) ? t(key) : code
}

async function read<T>(path: string): Promise<T> {
  const r = await apiFetch(`/api/v2/db/${path}`)
  if (!r.ok) throw new Error(`HTTP ${r.status}`)
  return (await r.json()) as T
}
const reason = (e: unknown) => (e instanceof Error ? e.message : String(e))

async function loadOverview() {
  overview.value = await read<Overview>('overview')
}

async function refresh() {
  loading.value = true
  try {
    await Promise.all([
      loadOverview(),
      clips.load(),
      work.load(),
      read<Folder[]>('folders').then((x) => (folders.value = x)),
      read<TableSchema[]>('schema').then((x) => (schema.value = x)),
    ])
  } catch (e) {
    loadFailed(reason(e))
  } finally {
    loading.value = false
  }
}
onMounted(refresh)

/** The clip with a request on its way. */
const busy = ref<string | null>(null)
async function act(uuid: string, action: string, failed: 'db.restoreFailed' | 'db.rebuildFailed') {
  busy.value = uuid
  try {
    const r = await apiFetch(`/api/v2/assets/${encodeURIComponent(uuid)}/${action}`, { method: 'POST' })
    if (!r.ok) {
      const body = (await r.json().catch(() => ({}))) as { error?: string }
      throw new Error(body.error || `HTTP ${r.status}`)
    }
    await Promise.all([clips.load(), loadOverview()])
  } catch (e) {
    toast('error', t(failed, { why: reason(e) }))
  } finally {
    busy.value = null
  }
}
const restore = (uuid: string) => act(uuid, 'restore', 'db.restoreFailed')
const rebuild = (uuid: string) => act(uuid, 'regenerate-sidecar', 'db.rebuildFailed')
const canRebuild = (a: Clip) => !a.sidecar_exists && a.status === 'ready' && !a.deleted_at

const details = ref<Details | null>(null)
async function open(path: string, make: (data: never) => Details) {
  try {
    details.value = make(await read<never>(path))
  } catch (e) {
    toast('error', t('db.openFailed', { why: reason(e) }))
  }
}

const openClip = (uuid: string) =>
  open(`assets/${encodeURIComponent(uuid)}`, (d: { summary: Clip; keyframe_sample: number[] }) => {
    const s = d.summary
    return {
      title: t('db.clipDetails', { name: s.display_name || t('db.untitled') }),
      facts: [
        [t('db.fUuid'), s.uuid],
        [t('db.fPath'), s.current_path],
        [t('lib.folder'), s.virtual_folder],
        [t('db.fDuration'), t('db.fDurationValue', { ms: s.duration_ms, frames: s.total_frames })],
        [t('db.fFps'), `${s.fps_num}/${s.fps_den} (${s.fps})`],
        [t('db.fGop'), t('db.fGopValue', { gop: s.gop_frames, ms: s.keyframe_safe_start_ms })],
        [t('db.colMezz'), t(s.mezzanine_ok ? 'db.mezzOk' : 'db.mezzBad')],
        [t('db.colSidecar'), t(s.sidecar_exists ? 'db.sidecarOk' : 'db.sidecarMissing')],
        [t('db.fWarnings'), s.warnings.join(', ') || t('db.noWarnings')],
      ],
      blocks: [[t('db.fKeys', { n: d.keyframe_sample.length }), d.keyframe_sample.join(', ') || t('common.none')]],
    }
  })

const openJob = (id: string) =>
  open(`jobs/${encodeURIComponent(id)}`, (d: { summary: Work; stderr_log_tail: string[] }) => {
    const s = d.summary
    const log = d.stderr_log_tail
    return {
      title: t('db.jobDetails', { name: s.input_path_display }),
      facts: [
        [t('db.colJob'), s.id],
        [t('db.fUuid'), s.uuid || '—'],
        [t('db.fInput'), s.input_path],
        [t('db.fOutput'), s.output_path || '—'],
        [t('db.fStep'), `${jobState(s.state)}, ${named('phase', s.phase)}, ${stage(s.current_stage)}`],
        [t('db.colAttempts'), `${s.attempt} / ${s.max_attempts}`],
        [t('db.colProfile'), s.profile],
        [t('db.fProgress'), `${Math.round(s.progress)}%`],
        [t('db.colWhen'), [when(s.created_at), s.duration_secs > 0 && clock(s.duration_secs * 1000)].filter(Boolean).join(', ') || '—'],
        [t('db.colSpeed'), [s.encode_fps > 0 && `${number(s.encode_fps, 1)} fps`, s.encode_speed && speed(s.encode_speed), s.encode_bitrate].filter(Boolean).join(', ') || '—'],
        [t('db.fCategory'), s.error_category || '—'],
        [t('db.fWorker'), s.worker_id || t('db.unassigned')],
      ],
      blocks: [
        ...(s.error ? [[t('db.colError'), s.error] as [string, string]] : []),
        [t('db.fStderr', { n: log.length }), log.join('\n') || t('db.noStderr')],
      ],
    }
  })
</script>

<style scoped>
.filters {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2) var(--space-3);
  margin-bottom: var(--space-3);
}
.filters .input {
  width: min(320px, 100%);
  margin-left: auto;
}
.wide {
  display: block;
  max-width: 260px;
}
td.cut {
  max-width: 160px;
}
@media (max-width: 1280px) {
  .wide {
    max-width: 150px;
  }
  td.cut {
    max-width: 90px;
  }
}
.nowrap {
  white-space: nowrap;
}
.sub {
  display: block;
}
.link {
  border: 0;
  background: none;
  color: var(--accent-primary);
  text-decoration: underline;
  cursor: pointer;
}
.swatch {
  display: inline-block;
  width: 12px;
  height: 12px;
  margin-right: var(--space-2);
  border-radius: var(--radius-sm);
  vertical-align: -2px;
}
.sums {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
  gap: var(--space-3);
  margin-bottom: var(--space-4);
}
.sums > div {
  padding: var(--space-3);
  border-radius: var(--radius-lg);
  background: var(--surface-inset);
}
.sums dt {
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
.sums dd {
  font-size: var(--fs-xl);
  font-weight: var(--fw-bold);
}
.schema {
  padding: var(--space-2) 0;
  border-top: 1px solid var(--border-subtle);
}
summary {
  cursor: pointer;
}
</style>
