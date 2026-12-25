<template>
  <div class="player">
    <video
      v-show="src"
      ref="video"
      playsinline
      :muted="muted"
      @timeupdate="tell"
      @seeked="onSeeked"
      @play="playing = true"
      @pause="onPause"
      @error="onError"
    />
    <MediaImage v-if="!src" :path="clip.analysis?.thumb" />
    <p v-if="trouble" class="trouble" role="status">
      {{ trouble }}
      <button type="button" class="btn btn--sm" @click="tryAgain">{{ t('player.again') }}</button>
    </p>
    <button
      v-else
      type="button"
      :class="['play', { quiet: playing }]"
      :aria-label="t(playing ? 'player.pause' : 'player.play')"
      :title="t(playing ? 'player.pause' : 'player.play')"
      :disabled="asking"
      @click="toggle"
    >
      <AppIcon :name="playing ? 'pause' : 'play'" :size="20" />
    </button>
    <button
      type="button"
      class="sound"
      :aria-pressed="muted"
      :aria-label="t('player.mute')"
      :title="t(muted ? 'player.muted' : 'player.mute')"
      @click="muted = !muted"
    >
      <AppIcon :name="muted ? 'volume-off' : 'volume'" :size="16" />
    </button>
    <span class="clock">{{ exactClock(at) }}</span>
  </div>
</template>

<script setup lang="ts">
/**
 * Plays a finished file. A `<video>` cannot send the token, so it gets a ticket
 * for this one file, asked for when somebody first plays it or looks inside.
 */
import { onMounted, onUnmounted, ref } from 'vue'
import { call } from '../../api/call'
import { t } from '../../i18n'
import { exactClock } from '../../lib/format'
import { useStream, type AssetRecord } from '../../composables/useEventStream'
import AppIcon from '../ui/AppIcon.vue'
import MediaImage from '../ui/MediaImage.vue'

const props = defineProps<{ clip: AssetRecord }>()
/** Where the picture is, in milliseconds of the file. */
const at = defineModel<number>('at', { required: true })
const { serviceStatus } = useStream()

const video = ref<HTMLVideoElement | null>(null)
const src = ref('')
const playing = ref(false)
const asking = ref(false)
const trouble = ref('')
/** On the computer of Aether the sound of this page could go on air. */
const muted = ref(serviceStatus.value?.air_guard?.on_air === true)
let gone = false
let renewed = false

async function open(): Promise<boolean> {
  if (src.value) return true
  if (asking.value) return false
  asking.value = true
  trouble.value = ''
  const r = await call<{ url: string }>(`/api/v2/assets/${encodeURIComponent(props.clip.uuid)}/play`, { method: 'POST' })
  asking.value = false
  if (gone || !video.value) return false
  const url = r.data.url ?? ''
  if (!r.ok || !url.startsWith('/api/v2/play/')) {
    trouble.value = r.error === 'file_missing' ? t('player.missing') : t('player.failed', { why: r.error })
    return false
  }
  src.value = url
  video.value.src = url
  // Never exactly 0: that is no seek, and nothing would tell that it is done.
  video.value.currentTime = at.value / 1000 + 0.001
  next = null
  return true
}

async function toggle() {
  const v = video.value
  if (!v) return
  if (playing.value) return v.pause()
  if (await open()) await v.play().catch(() => undefined)
}

async function tryAgain() {
  trouble.value = ''
  renewed = false
  await open()
}

/** Dragging asks for far more pictures than can be read: only the last counts. */
let next: number | null = null
async function seek(ms: number) {
  at.value = ms
  next = ms
  if (trouble.value || !(await open())) return
  const v = video.value
  if (!v || v.seeking || next === null) return
  // A hair inside the frame: at its very edge the one before it may show.
  v.currentTime = next / 1000 + 0.001
  next = null
}
function onSeeked() {
  renewed = false
  if (next !== null) void seek(next)
}
function tell() {
  const v = video.value
  if (v && src.value && !v.seeking && next === null) at.value = Math.round(v.currentTime * 1000)
}
function onPause() {
  playing.value = false
  tell()
}

/** The element does not say why, so ask with the same address. */
async function onError() {
  const url = src.value
  if (!url || gone) return
  const was = playing.value
  playing.value = false
  const r = await fetch(url, { method: 'HEAD' }).catch(() => null)
  if (gone || src.value !== url) return
  src.value = ''
  if (r?.status === 404 && !renewed) {
    // The ticket ended: after a rest, or a restart of the service.
    renewed = true
    if ((await open()) && was) await video.value?.play().catch(() => undefined)
    return
  }
  trouble.value = !r ? t('common.noAnswer') : r.ok ? t('player.unplayable') : r.status === 503 ? t('player.busy') : t('player.missing')
}

function onVisibility() {
  if (document.visibilityState === 'hidden') video.value?.pause()
}
onMounted(() => {
  document.addEventListener('visibilitychange', onVisibility)
  video.value?.addEventListener('playing', () => (renewed = false))
})
onUnmounted(() => {
  gone = true
  document.removeEventListener('visibilitychange', onVisibility)
  // Lets go of the open response: the service counts who plays.
  if (video.value) {
    video.value.removeAttribute('src')
    video.value.load()
  }
})

defineExpose({ toggle, seek, pause: () => video.value?.pause() })
</script>

<style scoped>
.player {
  position: relative;
  overflow: hidden;
  aspect-ratio: 16 / 9;
  border-radius: var(--radius-lg);
  background: #000;
}
video,
.player :deep(.pic) {
  width: 100%;
  height: 100%;
}
video {
  display: block;
}
.play,
.sound {
  position: absolute;
  display: grid;
  place-items: center;
  border: 0;
  border-radius: 50%;
  background: rgb(0 0 0 / 0.65);
  color: #fff;
  cursor: pointer;
}
.play {
  inset: 0;
  width: 52px;
  height: 52px;
  margin: auto;
}
.play.quiet {
  opacity: 0;
}
.player:hover .play.quiet,
.play.quiet:focus-visible {
  opacity: 1;
}
.sound {
  bottom: 8px;
  left: 8px;
  width: 28px;
  height: 28px;
}
.clock {
  position: absolute;
  right: 8px;
  bottom: 8px;
  padding: 4px 7px;
  border-radius: var(--radius-sm);
  background: rgb(0 0 0 / 0.7);
  color: #fff;
  font: 500 12px / 1 var(--font-mono);
}
.trouble {
  position: absolute;
  inset: auto 0 0;
  padding: var(--space-3) var(--space-3) 44px;
  background: rgb(0 0 0 / 0.75);
  color: #fff;
  font-size: var(--fs-sm);
  text-align: center;
}
</style>
