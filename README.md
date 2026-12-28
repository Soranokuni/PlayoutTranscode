# PlayoutTranscode

[![Author](https://img.shields.io/badge/author-Alex%20Fountas-blue.svg)](https://github.com/Soranokuni)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
[![Rust](https://img.shields.io/badge/Rust-1.77%2B-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Axum](https://img.shields.io/badge/Axum-0.8-9333ea.svg)](https://github.com/tokio-rs/axum)
[![FFmpeg](https://img.shields.io/badge/FFmpeg-Ready-green.svg)](https://ffmpeg.org/)
[![SQLite](https://img.shields.io/badge/SQLite-WAL-003B57?logo=sqlite&logoColor=white)](https://www.sqlite.org/)

**PlayoutTranscode** is an automated, broadcast-grade media ingestion, analysis, and mezzanine transcoding engine developed by **Alex Fountas** ([Soranokuni](https://github.com/Soranokuni)). Engineered in **Rust** as a resilient Windows service daemon, it monitors watch folders, performs rational FPS snapping, normalizes audio to **EBU R128 / ATSC A/85** loudness standards, transcodes incoming media into standardized frame-accurate mezzanine streams (Profiles A/B/C), writes JSON identity sidecars, and exposes a high-performance REST and Server-Sent Events (SSE) API to downstream clients like **[PlayOutVue](https://github.com/Soranokuni/PlayOutVue)**.

---

## Architecture & Ingest Pipeline

The pipeline guarantees zero partial-read hazards through atomic `.tmp` staging, strict FFprobe validation, two-pass loudness normalization, and deferred database publication.

```mermaid
graph TD
    WatchFolder[Watch Folder / Ingest Root]

    subgraph Ingest [PlayoutTranscode Ingestion Engine]
        Watcher[watcher.rs - Watcher & Settling Debounce]
        Queue[jobs.rs - In-Memory Job Queue]
        Processor[processor.rs - Pipeline Coordinator]
        Probe[probe.rs - FFprobe & Rational FPS Snapper]
        Loudness[probe.rs - Pass 1: EBU R128 Loudness Measurer]
        Fingerprint[fingerprint.rs - SHA-256 Deduplication]
        Encoder[encoder.rs - Pass 2: FFmpeg CFR & Loudnorm Transcoder]
        Validator[processor.rs - Mezzanine Quality Validation]
        Sidecar[identity.rs - Atomic JSON Sidecar Writer]
    end

    subgraph Storage [Storage Layer]
        StagingFile[Temporary Staging: .tmp_uuid_file]
        Mezzanine[Final Mezzanine: 1080p/1080i]
        JSONFile[.uuid.json Sidecar Metadata]
        SQLite[(SQLite DB: media_assets.db)]
    end

    subgraph API [REST & Real-Time Distribution]
        Axum[server.rs - Axum Web Server :4353]
        REST[REST API: /api/assets, /api/jobs, /api/folders]
        SSE[SSE Stream: /api/events]
        DBViewer[Embedded DB Viewer & UI]
    end

    Client[PlayOutVue MCR Client]

    WatchFolder -->|New File Detected| Watcher
    Watcher -->|Settling Confirmed| Queue
    Queue --> Processor
    Processor --> Probe --> Loudness --> Fingerprint --> Encoder
    Encoder -->|Write Transcode| StagingFile
    Processor -->|Validate Stream| Validator
    Validator --> StagingFile
    Processor -->|Atomic Rename| Mezzanine
    Processor -->|Write Sidecar| Sidecar --> JSONFile
    Processor -->|db::mark_ready| SQLite
    SQLite <--> REST
    Queue -->|Status Updates| SSE
    REST & SSE & DBViewer --> Axum
    Axum <--> Client
```

---

## Core Ingestion Features

1. **Active Settling & Debounce**: Detects file writes across network and local filesystems, applying file-settling heuristics to avoid reading partial files during copy operations.
2. **Rational FPS Snapping**: Snaps probed frame rates to exact broadcast rationals (e.g. `25/1`, `30000/1001`, `24000/1001`, `60000/1001`) instead of lossy float approximations.
3. **EBU R128 & ATSC A/85 Audio Normalization**: Automated two-pass loudness analysis and dynamic linear correction targeting statutory broadcast levels (-23 LUFS / -24 LUFS) with ITU-R BS.775 downmixing.
4. **Deterministic Transcoding**: Uses `libx264`, constant frame rate (CFR), 2.0-second closed GOPs, faststart `moov` atom placement, and 48 kHz stereo audio resampling.
5. **Zero Partial-Read Staging**: Encodes media directly into temporary files (`.tmp_{uuid}_{filename}`) on the target volume and atomically renames them only after complete validation.
6. **Mezzanine Contract Enforcement**: Never calls `db::mark_ready` until duration, closed GOP, audio rate, faststart header, and sidecar JSON are verified.
7. **Soft-Delete Recycle Bin & Reference Checking**: Allows soft-deleting media into a recycle bin, preventing physical deletion of assets that are actively scheduled in broadcast rundowns.
8. **Process Priority & Concurrency Throttling**: Limits simultaneous FFmpeg processes and sets OS thread priorities to `Below-Normal` to ensure playout machines remain responsive.

---

## Audio Loudness Normalization Engine

PlayoutTranscode provides professional, broadcast-standard audio normalization to eliminate loudness jumps between commercials, live shows, and legacy content:

### 1. Supported Loudness Standards
- **EBU R128 (European Broadcast Standard)**:
  - Integrated Loudness: **`-23.0 LUFS`** (configurable)
  - Maximum True Peak: **`-1.0 dBTP`**
  - Loudness Range (LRA): **`7.0 LU`**
- **ATSC A/85 (US / North American Standard)**:
  - Integrated Loudness: **`-24.0 LUFS`** (configurable)
  - Maximum True Peak: **`-2.0 dBTP`**
  - Loudness Range (LRA): **`11.0 LU`**
- **Legacy / Custom Mode** (`legacy_v1_encode`): no loudness processing; resampled to 48 kHz stereo with configurable bitrates (`aac`, `pcm_s16le`, `libmp3lame`). Kept only where a config names it explicitly.
- **Measure only** (`passthrough_validate`, `analyze_only`): the source is measured and the result recorded in the sidecar, but the level is not changed.

**Default: EBU R128** (-23 LUFS, -1 dBTP). With no `[audio_policy]` section, or one that omits `mode`, the service normalises; before this change it applied no loudness processing at all.

### 2. Two-Pass Measurement & Correction
- **Pass 1 (Analysis)**: `RealLoudnessMeasurer` (`probe.rs`) runs FFmpeg with the `loudnorm` filter in JSON output mode, extracting exact `input_i`, `input_tp`, `input_lra`, and `input_thresh`.
- **Pass 2 (Correction)**: `profiles.rs` injects the measured values into the encoding filterchain (`measured_I`, `measured_TP`, `measured_LRA`, `measured_thresh`, `offset`, `linear`). Linear (one static gain, no pumping) is requested whenever that gain keeps the projected true peak under target; otherwise loudnorm runs dynamically.
- **QC re-measure**: the encoded track is measured again; more than +/-1 LU off target, or a true peak more than 0.5 dB over it, fails QC (`output_loudness_off_target`, `output_true_peak_exceeded`).
- **Timing**: every path (AAC, PCM, MP3) resamples with `aresample=async=1:min_hard_comp=0.1:first_pts=0` to 48 kHz -- libsoxr when the ffmpeg build has it, swr otherwise.

### 3. Channel Mapping & ITU-R BS.775 Downmix
- **Several mono tracks (MXF / XDCAM)**: tracks 1 and 2 are joined into L/R. `dual_mono = true` instead plays track 1 on both channels.
- **Mono (1.0) $\rightarrow$ Dual Mono / Stereo**: `pan=stereo|c0=c0|c1=c0`
- **Known multichannel layouts** (3.0, quad, 5.0, 5.1, 6.1, 7.1, ...): matrix downmix, centre and surrounds at -3 dB, LFE dropped, normalised so neither side clips. 5.1:
  ```text
  pan=stereo|FL=0.4142*c0+0.2929*c2+0.2929*c4|FR=0.4142*c1+0.2929*c2+0.2929*c5
  ```
- **Unknown / discrete layouts** (any channel count): channels 1 and 2 are the programme, `pan=stereo|c0=c0|c1=c1`. No channel count fails a job.
- **Passthrough Mode**: Set `preserve_original = true` to preserve source multi-channel audio tracks.

---

## Broadcast Encoding Profiles

PlayoutTranscode provides three standard broadcast profiles configurable in `config.toml`:

The CasparCG channel is 1080i50, so the profile is chosen by how much motion the source carries (field rate for interlaced, frame rate for progressive -- after an `idet` pass over real frames, not the container flag alone):

| Profile | Chosen for | Output | Picture path |
|---|---|---|---|
| **Profile A** | HD progressive 25p (UHD 25p included) | 1080p25, BT.709 | DAR-fitted |
| **Profile B** | anything at ~50 motion samples/s: 1080i50, 1080p50, 720p50, 576i50, 59.94i/p; and progressive 23.976 / 24 / 29.97 / 30 at any size | 1080i50 TFF, BT.709 | 1080i50: fields kept as shot (BFF re-ordered). 50-motion sources: `bwdif` one frame per field, `fps=50`, scale, `interlace=scan=tff:lowpass=complex`. Film / 30p: scale, `fps=50` (pulldown: each frame held 2-3 fields), `interlace=scan=tff:lowpass=off` |
| **Profile C** | SD progressive 25p | 1080p25, BT.709 | upconverted, pillarboxed per DAR |

All three report **`fps_num/fps_den = 25/1`** (B: 25 interlaced frames = 50 fields). No source rate is preserved; that is deliberate, since everything plays on one 1080i50 channel. Film and 30p rates go out as 50i pulldown rather than 25p because decimating them to 25p repeats or drops a whole frame (a 40 ms hitch once a second for 24p, every sixth frame for 29.97p); spread over 50 fields the hitch is one field. It is repetition, not motion interpolation: no artefacts, and about 1.33x the 25p encode time.

### Common Stream Properties (All Profiles)
- **Video Codec**: `libx264` High@4.2 4:2:0 8-bit, CRF + VBV cap, closed GOP of 50 frames (2 s), no scene-cut keyframes. Defaults: `preset = "medium"`, CRF 22 / 21 / 18, caps 20M/30M, 20M/30M, 8M/12M (about 1.3x the size of the V1 defaults for +0.76 dB SSIM, 1.17x the encode time).
- **Geometry**: display aspect from SAR/DAR, fitted into 1920x1080 with lanczos: 4:3 SD -> 1440x1080 pillarbox, anamorphic 16:9 SD and HDV -> full 1920x1080. 608-line IMX and 1088-line sources are cropped to their active picture first.
- **Colour**: converted to BT.709 limited range from the source matrix (untagged SD is taken as BT.601, untagged HD as BT.709) and tagged bt709 on every profile. HDR (PQ / HLG) is tone-mapped with `zscale` + `tonemap=hable` when the ffmpeg build has libzimg; otherwise it is encoded untone-mapped and QC warns `hdr_not_tonemapped`.
- **Audio Codec**: AAC / PCM stereo at **48,000 Hz** (EBU R128 by default)
- **QC** also fails a mezzanine that is not 1920x1080 yuv420p, not tagged BT.709 limited, has the wrong field order for its profile, the wrong channel count, or a keyframe gap longer than one GOP.
- **Container**: MP4 with faststart enabled (`moov` atom at file beginning)

---

## API Surface

PlayoutTranscode exposes a RESTful API and SSE stream on port `4353`:

### Asset & Media Management
- `GET /api/assets`: List all registered, playable mezzanine assets.
- `GET /api/assets/{uuid}`: Retrieve detailed metadata for a specific asset.
- `PUT /api/assets/{uuid}/trim`: Update non-destructive in/out trim points (`trim_in_ms`, `trim_out_ms`).
- `PUT /api/assets/{uuid}/rating`: Update Greek NCRTV age rating (`K`, `8`, `12`, `16`, `18`) and timed advisory banner.
  Ingest never guesses one: a newly transcoded asset is stored as `NONE` (unrated) and stays that way until PlayOut sets it.
- `PUT /api/assets/{uuid}/tp`: Update Product Placement (`TP`) status.
- `POST /api/assets/{uuid}/subclip`: Create a virtual subclip without duplicating physical media.
- `POST /api/assets/{uuid}/trash`: Soft-delete an asset to the Recycle Bin.
- `POST /api/assets/{uuid}/restore`: Restore an asset from the Recycle Bin.
- `POST /api/v2/assets/{uuid}/previews`: Make the thumbnail, filmstrip and waveform of one asset, in any profile.
- `POST /api/v2/assets/{uuid}/play`: Get a short-lived address (`/api/v2/play/<ticket>`) that a browser can play the file from, without the API token in it.
- `PUT /api/v2/in-use`, `GET /api/v2/in-use`, `POST /api/v2/in-use/check`: What Aether's rundowns use, and whether a file is among it.
- `DELETE /api/assets/{uuid}/purge`: Permanently delete an asset from disk (reference-checked).
- `POST /api/assets/{uuid}/regenerate-sidecar`: Re-export `.uuid.json` metadata sidecar.

### Folders & Recycle Bin
- `GET /api/folders/colors`: Get color tags for virtual folder trees.
- `PUT /api/folders/colors`: Set folder color metadata.
- `POST /api/folders/trash`: Soft-delete an entire virtual folder tree.
- `POST /api/folders/restore`: Restore a trashed folder tree.
- `DELETE /api/folders/purge`: Permanently purge a trashed folder tree.
- `GET /api/recycle-bin`: List all trashed assets and folders.
- `DELETE /api/recycle-bin/purge`: Empty the Recycle Bin.
- `POST /api/recycle-bin/auto-purge`: Trigger background cleanup of expired trash items.

### Job Engine & Real-Time Monitoring
- `GET /api/jobs`: List live jobs and the last 5 days of job history (older records are pruned hourly; the assets themselves stay in the registry).
- `GET /api/jobs/active`: List currently running transcode jobs.
- `GET /api/jobs/pending`: List queued jobs waiting for execution.
- `GET /api/jobs/failed`: List failed jobs with error logs.
- `POST /api/jobs/{id}/retry`: Retry a failed job.
- `POST /api/jobs/{id}/cancel`: Cancel an active or pending job.
- `PUT /api/jobs/{id}/place`: Move a waiting job right before or after another one.
- `GET /api/events`: Server-Sent Events (SSE) stream emitting real-time job progress and completion events. With `?only=notice`, only the notifications.

### System & Diagnostics
- `GET /api/health`: Service health, uptime, and database status.
- `GET /api/v2/overview`: Room on the disks, how fast they fill, what the recycle bin holds, and the speed of the last 24 hours.
- `GET /api/toolchain`: Probed status of `ffmpeg` and `ffprobe` binaries.
- `GET /api/config`: Read current runtime configuration.
- `PUT /api/config`: Change settings. Writes only the keys that change to `config.toml`, after a backup; see [Changing settings](#changing-settings).
- `GET` / `PUT /api/v2/notifications`: What the service tells the operator, and where. `POST /api/v2/notifications/test` sends a test message.
- `GET` / `PUT /api/v2/tls`: The encrypted port. `POST /api/v2/tls/new-certificate` makes another certificate.
- `GET` / `POST /api/v2/keys`, `DELETE /api/v2/keys/{id}`: Keys with a role. `GET /api/v2/session`: whose request this is.
- `POST` / `GET` / `DELETE /api/v2/pairing`, `POST /api/v2/pair`: A code that gives an Aether its key.
- `POST /api/v2/media-root/check`: Whether another computer sees this very folder.
- `GET /api/diagnostics`: Export diagnostic package for troubleshooting.
- `GET /api/v2/media-root`: This registry's identity and media root (`registry_id`, `target_folder`, `host`, `layout`, `marker_file`, `claimed`), so PlayOut can check that the folder it and CasparCG see carries this registry's `.playouttranscode-registry.json` marker. Token-protected.
- `GET /api/db/overview`: Embedded database viewer and table row counts.

---

## Configuration (`config.toml`)

### Changing settings

On the settings page, or in `config.toml` with a text editor. The page (and
`PUT /api/config`) changes only the values that differ: comments, order and keys
it does not know stay. What you edited in the file since the service started
stays too, and is in force after the next change made on the page. If the file
cannot be read by then, the page says so and writes nothing.

Before each change the old file is copied to `config.<date>-<time>.bak.toml` in
the same folder, and the last five are kept. They hold the API token, as
`config.toml` does, and have the same access rights: with the installer, only
administrators and the service can read them.

`[server]` and `[logging]` are read when the service starts: a change there,
the token included, holds after a restart of the Windows service. `log_file`,
the ffmpeg paths and `download_sha256` can be changed only in the file.

### Notifications

All of them are off until you turn them on, on the settings page. With no page
open nothing appears on the screen; email, webhook and the Windows Event Log go
out all the same. Problems within one minute go in one message, and a message
that could not be sent is tried three times.

The password of the mail server, and the address and secret of the webhook, are
kept in the Windows Credential Manager of the account the service runs as. If
that account changes, or the data directory moves, type them again. They are
deleted when the server, port, security or user they belong to changes, also by
hand in `config.toml`.

### Where the service keeps its data

`config.toml`, the asset registry (`media_assets.db`), rotated logs and any
downloaded FFmpeg toolchain all live in the **data directory**, resolved once at
startup in this order:

| Order | Source | Result |
|---|---|---|
| 1 | `--data-dir <PATH>` | that path |
| 2 | `PLAYOUT_TRANSCODE_DATA` environment variable | that path |
| 3 | exe is under a `Program Files` tree | `%ProgramData%\PlayoutTranscode` |
| 4 | anything else | the executable's own directory (portable layout) |

The service refuses to start if the directory cannot be created. The resolved
path is logged at startup and reported as `system.data_dir` by
`GET /api/diagnostics`.

Rule 3 exists because the Windows service runs as `NT AUTHORITY\LocalService`,
which has no write access under `Program Files`. A portable or development
build is unaffected and keeps writing next to the executable, as before.

The data directory may not be used as the watch or target folder.

> **Security warning.** `bind_address` must be a loopback address (`127.0.0.1`,
> `::1` or `localhost`) unless `server.api_token` is set. Binding to `0.0.0.0`
> without a token would expose every mutating route — config changes, library
> purge, service stop — to the whole LAN, so the service refuses to start. The
> reason and the fix are in the log, and in the Windows Event Log (Application)
> when it runs as a service.
> Generate a token with `PlayoutTranscode gen-token` (as administrator, for the
> service that is installed); it is required on every
> `/api/**` call except `GET /api/health` and `GET /api/v2/health`.
>
> The token opens everything. For one more program or person, give a key with a
> role instead (`read`, `aether` or `admin`), which can be taken back alone:
> `docs/V2-0-CONTRACT.md`, section 6m.

```toml
# Every section and key below is real: `tests/config_docs.rs` parses this block
# and fails the build if it does not round-trip through the actual schema, or if
# it names a key the service does not read. Sections the service writes on a
# fresh install are shown with their defaults; the `*_policy` sections are
# optional and absent unless you add them.

version = 1
# Set true by the setup wizard. While false the service will not auto-start the
# processing loop, however complete the rest of this file looks.
initialized = false

[paths]
# Both must be set and must not nest inside one another.
watch_folder = "D:/Media/Ingest"
target_folder = "D:/Media/Mezzanine"
# NOTE: there is no database_path. The registry, the logs and the downloaded
# toolchain all live in the data directory (see above), not here.

# More folders files arrive in, or rules for a folder inside one. Everything but
# the path can be left out. Goes at the end of the file.
# [[input_folders]]
# path = "D:/media/spots"
# content_type = "spot"        # movie, show, documentary, news, kids, spot, promo, jingle, telemarketing
# folder = "/Spots"            # library folder
# priority = "high"            # low, normal, high

[server]
web_port = 4353
# An IP address of this computer, without a port. An IPv6 one may have brackets.
bind_address = "127.0.0.1"
# Extra browser origins allowed by CORS. Loopback origins on web_port are
# always allowed; this is only needed for the Vue dev server.
allowed_origins = []
# Extra names this service answers to when it is reached by name, e.g.
# ["media-pc.station.lan"]. IP addresses, localhost and this computer's own name
# always work. A request for any other name gets a 421.
allowed_hosts = []
# Shared secret required on every /api/** call except the health endpoints.
# Generate with `PlayoutTranscode gen-token`. Empty = loopback-only, no auth.
# A non-loopback bind_address requires this to be set.
api_token = ""

[tls]
# An encrypted port next to the one above, for an Aether or a browser on another
# computer. Off, it costs nothing. It opens and closes at once with
# PUT /api/v2/tls; what is changed here by hand holds after a restart. The
# certificate is made the first time, in <data_dir>/tls: other computers know
# this one by its fingerprint, so an address or name that changes does not matter.
enabled = false
port = 4354
# "*" = every address, IPv4 and IPv6, also one that this computer gets later.
# Any address but a loopback one requires server.api_token.
bind_address = "*"

[encoding]
# x264 preset. "medium" is the measured default (see Broadcast Encoding Profiles).
preset = "medium"
# 0 = derive from cpu_cores and ingestion.max_concurrency.
ffmpeg_threads = 0
# 0 = all logical cores.
cpu_cores = 0
audio_codec = "aac"
audio_bitrate = "320k"
tune = "film"
probesize = "500M"
analyzeduration = "500M"
# Keep the picture of a file that is already what this service would make: 1080p25
# or 1080i50 H.264 with closed 2 s GOPs, compared frame by frame afterwards. In
# any doubt it is encoded. The sound is always made again.
copy_conforming_video = false
# A graphics card for the encode: "off", "nvenc", "qsv" or "amf". It is used for
# 25p only, only after POST /api/v2/hardware-test passed on this computer, and
# never while Aether is on air or cannot say. Otherwise, and whenever the card
# fails, libx264 does the work.
hardware_encoder = "off"
# Also where no Aether ever reported to this service. Only for a computer that
# has no CasparCG: while a casparcg.exe runs, this does not count.
hardware_without_aether = false

# One section per broadcast profile. The profile is chosen automatically from
# the source probe; these set its rate control.
# A = HD progressive -> 1080p25. B = 1080i50 out (1080i50, 50p, 576i, 59.94).
# C = SD progressive -> 1080p25.
[profile_a]
enabled = true
crf = 22
maxrate = "20M"
bufsize = "30M"

[profile_b]
enabled = true
crf = 21
maxrate = "20M"
bufsize = "30M"

[profile_c]
enabled = true
crf = 18
maxrate = "8M"
bufsize = "12M"

[ingestion]
# Seconds a file must sit unchanged before it is considered complete. With
# poll_secs up to 10 and stable_polls_min up to 2, an MP4, MOV or MXF that is
# whole by its own structure and that nobody has open is taken right after them.
# Every other file also waits for its stable polls.
settle_secs = 5
poll_secs = 10
max_concurrency = 2
stable_polls_min = 2
# No effect. Kept so that a config.toml that has it still opens; how many times
# an encode is tried, the first one included, is max_attempts, below.
retry_policy = "once"
auto_retry_on_start = true
max_attempts = 2
retry_delay_ms = 2000
# Delete the source after a verified successful ingest.
clean_source_after_success = false
# Empty include list = every extension not excluded.
include_extensions = []
exclude_extensions = []
upload_max_gb = 200           # largest file POST /api/v2/ingest takes
# Lets a clip get the file of another one and keep its name, trim, rating and
# sub-clips. Only when Aether knows of it: an older one can play the old file
# while this service is down.
replace_file = false

[logging]
# Console level, and the level written to the rotated JSON files.
# RUST_LOG overrides this for a support session without editing config.toml.
level = "info"
# Base name inside <data_dir>/logs; the appender adds a .YYYY-MM-DD suffix.
log_file = "transcode.log"
# Rotated files older than this are deleted at startup. 0 disables pruning.
retain_days = 14

[air_guard]
# While Aether is on air on this computer (it says so by itself), one job runs
# at a time and all FFmpeg processes together get this share of the CPU. The
# second number is for when Aether reports that playout is short of time.
# Without an Aether that reports, nothing is limited.
enabled = true
cpu_percent = 40
cpu_percent_tight = 20

[performance]
# "light":  one job at a time, whatever max_concurrency says.
# "normal": a job that is alone takes every core while Aether reports that it is
#           off air. With an Aether that does not report, as many threads as the
#           settings above give.
# "full":   the same whenever Aether is not known to be on air, and looks for
#           black, silence and freeze.
# Every core only with the air guard enabled and its shares below 100, because it
# is what slows a running encode down when Aether goes on air.
# Every check of the file runs in all three. ffmpeg_threads and cpu_cores, when
# set, hold in all three.
profile = "normal"
# Look for black, silence and freeze during the encode: "auto" (only in the full
# profile), "on" or "off". They are shown, never a reason to refuse a file.
analysis = "auto"
# Thumbnail, filmstrip and waveform of every published file: "auto" (not in the
# light profile), "on" or "off". Made after the file is ready, and for older files
# only while nothing is ingested and Aether is not on air (never in the light
# profile). About 0.2 MB per file, in <data_dir>/previews.
previews = "auto"

[notifications]
# Tells when something goes wrong: in an open page, by email, to a webhook and in
# the Windows Event Log. Easier on the settings page, which also has a test. The
# password of the mail server, and the address and secret of the webhook, are not
# here: they are typed there, and kept in the Windows Credential Manager. A
# mistake in this section turns all of it off, and nothing else.
low_space_gb = 500            # free space of the target folder; 0 = never
language = "el"               # of the messages: "el" or "en"
event_log = false             # to the Windows Event Log (Application) too

[notifications.events]
job_failed = true             # a file failed or did not pass the check
low_space = true
stopped = true                # the ingest stopped or a folder is gone
job_done = false              # every finished file; in an open page only

[notifications.email]
enabled = false
host = ""
port = 587
security = "starttls"         # "starttls", "tls" (port 465) or "none"
user = ""
from = ""
to = []                       # up to 20

[notifications.webhook]
enabled = false

# ---------------------------------------------------------------------------
# Optional policy sections. Absent from a fresh config.toml; add them only to
# override the defaults shown.
# ---------------------------------------------------------------------------

[toolchain_policy]
# ffmpeg_path and ffprobe_path can be changed only here, never through the API.
# Stop the service, edit, start it: it reads this file at startup. A save from
# the web UI changes only its own lines, and keeps a copy of the file as it was.
# Absolute paths to the toolchain. Leave unset to search <data_dir>/bin, then
# <exe_dir>/bin, then <exe_dir>/Requirements/ffmpeg/bin. PATH is deliberately
# NOT searched: a writable directory earlier in PATH would let a local user
# supply the ffmpeg.exe this service runs.
# ffmpeg_path = "C:/PlayoutTranscode/bin/ffmpeg.exe"
# ffprobe_path = "C:/PlayoutTranscode/bin/ffprobe.exe"
# SHA-256 both binaries at startup. On a ~170 MB pair that costs ~25 s before
# the HTTP server binds. False skips it; the toolchain is still verified before
# the first encode, so nothing ever runs unverified either way.
verify_on_startup = true
# The in-app download fetches gyan.dev FFmpeg 9.0.2 essentials (x86_64; has
# libx264 and libzimg for HDR tone mapping, no libsoxr) and refuses any archive
# whose SHA-256 is not the one compiled into this build
# (60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba). It
# retries a failed transfer, and only replaces bin/ once the new ffmpeg has
# run and offered libx264. Empty = use that built-in digest; set a value to pin
# independently. Install manually if you prefer. Like the two paths above, it
# can be changed only here, not from the web UI or the API.
download_sha256 = ""

[validation_policy]
# Each enforce_* chooses the SEVERITY of its check, not whether it runs. Turning
# one off downgrades that finding from blocking to a warning; the finding is
# still recorded in the sidecar and the DB viewer, so "was this file actually
# faststart?" always has an answer.
enforce_closed_gop = true
enforce_faststart = true
enforce_48k_audio = true
# Maximum tolerated drift between the source duration and the mezzanine.
max_duration_delta_ms = 80
# Promote warnings to blocking, so an asset with any open question against it
# is not marked ready.
strict_ready_blocking = false

[storage_policy]
# Always true and not settable: publication stages to a temp name and renames.
atomic_publication = true
# No effect. Kept so that a config.toml that has it still opens; a file that a
# sub-clip still plays is never deleted.
preserve_subclips_on_purge = true
clean_source_after_success = false

[retry_policy_v2]
# Overrides the equivalent [ingestion] keys when present.
max_attempts = 2
retry_delay_ms = 2000
auto_retry_on_start = true

[audio_policy]
# Options: "ebu_r128" (default, also when this section or `mode` is absent),
# "atsc_a85", "passthrough_validate" / "analyze_only" (measure, do not
# change the level), "legacy_v1_encode" (no loudness processing).
mode = "ebu_r128"
codec = "aac"
bitrate = "320k"
# Output sample rate. QC's enforce_48k_audio flags anything but 48000.
sample_rate_hz = 48000
# 1 or 2. Ignored for a >2-channel source when preserve_original is true.
channels = 2
# Optional: "mono" / "stereo" (must agree with channels), or a multichannel
# layout ("5.1", "5.1(side)", "7.1") to tag a preserved track with.
# channel_layout = "stereo"
target_lufs = -23.0
true_peak_dbtp = -1.0
lra_target = 7.0
# Several mono source tracks: false joins tracks 1+2 into L/R, true plays
# track 1 on both channels.
dual_mono = false
# Keep a >2-channel source's channels instead of downmixing to stereo.
# (Also accepted under its old name, preserve_original_track.)
preserve_original = false
```

### Logs

A headless install used to discard every log line, so after an incident there
was nothing to read. There are now four sinks:

| Sink | Format | Contents |
|---|---|---|
| stdout | pretty | everything at `logging.level` (interactive runs) |
| `<data_dir>/logs/transcode.log.<date>` | JSON, rotated daily | everything at `logging.level` |
| `<data_dir>/logs/audit.log.<date>` | JSON, rotated daily | every change made through the API |
| the web UI log panel | plain text | `WARN` and `ERROR`, destructive operations included |

The audit log is the record of every API call that changes something, with the
method, path, caller address, resulting status and the values that were set.
Destructive ones (purge, trash, empty recycle bin, retry-all, config write,
service stop) are `WARN` and say `destructive operation`; the rest are `INFO` and
say `change`. A `status` of `499` means the caller hung up before the answer, so
the change may or may not have been made. It does not depend on `logging.level`,
and it never holds the token:

```json
{"timestamp":"2026-09-16T18:21:41.252824Z","level":"WARN","fields":{"message":"destructive operation","op":"DELETE","path":"/api/recycle-bin/purge","remote_addr":"127.0.0.1:58051","status":200,"client":"web-ui","detail":""},"target":"audit"}
```

---

## Installing, Upgrading and Removing

`PlayoutTranscode-Setup-<version>-x64.exe` does all three, for 64-bit Windows 10
and 11. It is made with `scripts\build-installer.ps1` (see
[Build & Run](#build--run)) and is not published anywhere. It is the only
installer: `installer/PlayoutTranscode.wxs` (MSI) is not built and not supported.

- **Upgrade:** run the new installer. It finds the folder of the service that is
  there. The new files are written and checked beside the old ones while the old
  version still works. Only then the service stops, the files change places, and
  the new version starts. If it does not stop in 90 seconds nothing is changed.
  If a file is locked, or the new version does not answer in two minutes, the old
  files go back and the old version starts again. If the PC goes down half way,
  running the installer again puts it right.
- **On air:** if FFmpeg is working, or Aether says that it is on air, or Aether or
  CasparCG runs on the same PC and nothing says that it is *not* on air, the
  installer asks first. Until the answer is yes, nothing has been stopped. An
  encode that is interrupted starts again from its beginning.
- **The data:** before the files change, with the service stopped, the database and
  `config.toml` are copied to `backups\upgrade-<date>-<time>` in the data directory.
  The five newest stay. If there is no room for the copy, nothing is stopped or
  changed; if it fails later, the old version starts again. Tokens and
  passwords are left out of the copy. An existing `config.toml` is never replaced.
  To go back to such a copy: stop the service, delete `media_assets.db`,
  `media_assets.db-wal` and `media_assets.db-shm`, copy the ones of the folder in
  their place, start the service. For `config.toml`, enter the token again.
- **Who can read the settings:** Windows lets every user of the PC read what is in
  `C:\ProgramData`, and `config.toml` holds the API token. Every install and upgrade
  takes that away: what is directly in the data directory is for the administrators
  and the account of the service, also what is saved or put back there later. So
  open `config.toml` with a text editor that runs as administrator, and make backups
  the same way. The folders in it (`logs`, `backups`, anything of yours) stay as they
  were, and so does every right that somebody has given by hand. If the data
  directory is any other than `C:\ProgramData\PlayoutTranscode`, or if a media folder
  is in it (Aether and CasparCG open the clips as an ordinary user), only
  `config.toml` and its copies are closed. `logs\installer.log` says what was done. After the first
  upgrade that does this, make a new token if other people use the PC: they could
  have read the old one. Off air, in a PowerShell of an administrator:

  ```powershell
  & "C:\Program Files\PlayoutTranscode\PlayoutTranscode.exe" gen-token
  Restart-Service PlayoutTranscode
  ```

  It is shown once; the same goes into the settings of Aether. The file is written
  anew, so comments in it are lost: on the settings page they stay.
- **Back to the version before:** it is kept in `previous\`. In a PowerShell of an
  administrator:

  ```powershell
  powershell -ExecutionPolicy Bypass -File "C:\Program Files\PlayoutTranscode\install.ps1" -Action Previous
  ```

  If it says that FFmpeg is working or that the channel may be on air, nothing was
  changed: wait, or add `-Yes`. The same command once more is forth again, also after
  going back to 1.0.0: `install.ps1` stays the new one then, and the one of 1.0.0 is
  beside it as `install.ps1.before`. Do not run this on a PC that has had nothing but
  1.0.0. Its own `install.ps1` looks at no `-Action`: it stops and deletes the service
  without asking. If that has happened, run the new installer: the service comes back
  with its settings and its database.
- **Remove:** from the Windows settings. Settings, database, sidecars and media
  stay where they are. It asks if the settings and the database should go too (the
  answer that is ready is No). Silent, with all of that, in a PowerShell of an
  administrator: `& "C:\Program Files\PlayoutTranscode\uninstall.exe" /S /PURGE`; without `/PURGE` they stay. Even then the
  media and their sidecars stay, and any file that the service did not make. The
  password of the mail server and the webhook are deleted by the service itself,
  which starts once more for only that; if it could not, the last message says so.
  `.playouttranscode-registry.json` in the target folder stays: a new installation
  refuses that folder, and says why, until this file is deleted.
- **Silent:** `/S`, and `/D=<folder>` last, without quotes. Exit codes: `0` done;
  `10` something would be interrupted, nothing changed (`/YES` goes on); `20` not
  done, nothing changed; `21` not done, the version before is back; `22` not done,
  look at `logs\installer.log` in the data directory.
- **Event Viewer:** the installer registers `PlayoutTranscode` as a source of the
  Application log, and the uninstaller removes it. A start that fails is there in
  words, and in the message of the installer too.
- It opens no port in the firewall, and the service listens only on this PC until
  somebody changes `bind_address`.

`scripts\test-installer.ps1` tries all of this without installing anything: it
runs the real program from a temporary folder, and only the parts that talk to
Windows are stand-ins. `scripts\verify-installer.ps1` installs for real, in CI.

---

## Running as a Windows Service

The installer registers the service against the `service-run` subcommand, which
is the Service Control Manager entry point. By hand, in a command prompt (`cmd`) of an
administrator:

```
sc.exe create PlayoutTranscode ^
  binPath= "\"C:\Program Files\PlayoutTranscode\PlayoutTranscode.exe\" service-run --data-dir \"C:\ProgramData\PlayoutTranscode\" --config \"C:\ProgramData\PlayoutTranscode\config.toml\"" ^
  start= auto obj= "NT AUTHORITY\LocalService"
sc.exe failure PlayoutTranscode reset= 86400 actions= restart/5000/restart/30000/restart/60000
```

- `service-run` is **only** for the SCM. From a console it exits immediately
  and tells you to use `run` instead. Registering `run` as the `binPath` is
  what made the service fail to start with error 1053.
- The account is `NT AUTHORITY\LocalService`, not LocalSystem. The service
  needs filesystem access to the media folders and nothing else.
- That account must be granted **Modify** on the data directory (the installer
  does this) and on the watch and target folders (the operator must):

  ```
  icacls "<watch folder>"  /grant "NT AUTHORITY\LocalService:(OI)(CI)M" /T
  icacls "<target folder>" /grant "NT AUTHORITY\LocalService:(OI)(CI)M" /T
  ```

A service stop drains in-flight HTTP requests, stops the watcher, kills any
running FFmpeg child and closes the database before reporting `STOPPED`.

`scripts\verify-service.ps1` proves all of this against a real SCM, under a
throwaway service name in a temp directory. Run it from an elevated prompt
before a release.

---

## Build & Run

### 1. Build from Source
With [rustup](https://rustup.rs); the version is pinned in `rust-toolchain.toml`:
```powershell
cargo check
cargo build --release
```

### 2. Run Interactively
```powershell
cargo run --release -- run --config config.toml
```

### 3. Build What Is Installed on a PC
```powershell
rustup target add x86_64-pc-windows-msvc   # once
.\scripts\build-installer.ps1
```
The result is `dist\PlayoutTranscode-Setup-<version>-x64.exe`, for x64 Windows
whatever computer builds it. It needs [NSIS](https://nsis.sourceforge.io) 3. What
it installs is in `dist\installer`,
whole: the exe with the VC++ runtime inside it, the page, FFmpeg
(the build and the SHA-256 that `src/bootstrap.rs` names), the licences of the
libraries, and `SHA256SUMS.txt`. Anything missing stops the build.
`.\scripts\check-payload.ps1 <folder>` says if such a folder is whole and all of
it x64. The debug symbols go to `dist\symbols`: keep them, they are what a crash
report is read with.

### 4. Run Automated Contract Tests
Verify contract boundary invariants against PlayOutVue:
```powershell
cargo test
cargo test --test contract_boundary
```

---

## Author & Project Information

- **Author**: **Alex Fountas** ([Soranokuni](https://github.com/Soranokuni))
- **Email**: [fountasalexandros@gmail.com](mailto:fountasalexandros@gmail.com) · [afountas@cretetv.gr](mailto:afountas@cretetv.gr)
- **Repository**: [https://github.com/Soranokuni/PlayoutTranscode](https://github.com/Soranokuni/PlayoutTranscode)

---

## License

This project is licensed under the **MIT License** — see [LICENSE](LICENSE).
Copyright © 2026 Alex Fountas.
