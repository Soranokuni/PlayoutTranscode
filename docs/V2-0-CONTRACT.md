# V2-0 Contract — Frozen V1 Wire, API, Database, Config, and Sidecar Contracts

- Baseline: commit `f1b86cc5428b02b3cb24762598b0a4909e5d599d` (`main`).
- Scope: this document freezes the observable V1 contracts. It is the reference for `tests/v1_wire_contract.rs` and the golden samples in `docs/contracts/`.
- V2 rule: **do not change any contract described here until a versioned V2 endpoint/config/schema is introduced.** Any deviation must be a deliberate, separate PR with its own migration story.

## 1. Conventions

- Base path: `/api`. JSON request/response bodies. Server binds `127.0.0.1:4353` by default (`src/config.rs:33-34`).
- CORS: permissive (`CorsLayer::permissive()`, `src/server.rs:89`).
- Non-API paths are served from `web-ui/dist` with SPA fallback to `index.html` (`src/server.rs:104-143`); on Windows the UI directory is `<exe_dir>/web-ui/dist` (`src/main.rs:136`).
- Primitive conventions across payloads: `duration_ms`, `trim_in_ms`, `trim_out_ms`, `keyframe_safe_start_ms`, `keyframe_offsets[]` are **milliseconds, absolute from the start of the media file**; `fps_num`/`fps_den` are the exact rational frame rate.

## 2. REST API surface

Status codes used: `200 OK`, `201 Created`, `404`, `409 Conflict`, `422 Unprocessable Entity`, `500` (DB failure → `{"error": "database error"}`).

| Route | Method | Request | Response |
|---|---|---|---|
| `/api/health` | GET | — | `HealthPayload` (see §3) |
| `/api/jobs` | GET | optional `?limit=&offset=` | `JobRecord[]` (all states, newest first). Whole list without the parameters; the total is always in `X-Total-Count`. The four lists below take the same parameters |
| `/api/jobs/active` | GET | — | `JobRecord[]` (state `Processing`) |
| `/api/jobs/completed` | GET | — | `JobRecord[]` (state `Completed`, newest `finished_at` first) |
| `/api/jobs/failed` | GET | — | `JobRecord[]` (state `Failed`) |
| `/api/jobs/pending` | GET | — | `JobRecord[]` (state `Pending`, oldest first) |
| `/api/jobs/{id}/retry` | POST | `optional {"input_path": string}` | `{"success": true}`; `404` unknown job; `422` no input; `409` service not running/queue full |
| `/api/jobs/retry-failed` | POST | — | `{"submitted": n, "source_missing": n, "errors": n}` |
| `/api/recycle-bin` | GET | optional `?limit=&offset=` | `AssetResponse[]`, latest deletion first. Whole list without the parameters; the total is always in `X-Total-Count` |
| `/api/config` | GET | — | `ConfigPayload` (§4) |
| `/api/config` | PUT | partial `ConfigPayload` sections | `{"success": true}`; `422` validation error; `409` (§6i); `500` save failure |
| `/api/toolchain` | GET | — | `ToolchainStatus` (§6) |
| `/api/events` | GET | — | SSE stream (§7) |
| `/api/stats` | GET | — | `{"pending","active","completed","failed","total": int}` |
| `/api/watchfolder` | GET | — | `{"watch_folder","target_folder","settle_secs","poll_secs","stable_polls_min","retry_policy","max_concurrency"}` |
| `/api/service/status` | GET | — | `{"running": bool, "state": string, "generation": int, "restart_required": bool, "start_error": string \| null, "waiting_for_folder": bool}` |
| `/api/service/start` | POST | — | `{"success": true}` or `{"success": false, "error": "..."}` with 400 (settings), 409 (a folder that does not answer, another start or stop) or 503 (FFmpeg) |
| `/api/service/stop` | POST | — | `{"success": true}` |
| `/api/download/start` | POST | — | `{"success": bool}` |
| `/api/download/status` | GET | — | `{"status": "idle"\|"downloading"\|"ok"\|"error: ..."}` |
| `/api/logs` | GET | — | `string[]` (in-memory ring, max 500 lines) |
| `/api/service/install` | POST | — | `{"success": true, "message"}` or `{"success": false, "error"}` |
| `/api/service/uninstall` | POST | — | `{"success": true, "message"}` or `{"success": false, "error"}` |
| `/api/assets?status=` | GET | optional `status` query | `AssetResponse[]` |
| `/api/assets/{uuid}/purge?delete_file=&only_binned=` | DELETE | `delete_file=true\|false`; `only_binned=true` deletes nothing when the asset is no longer in the recycle bin; `confirm_replaced=true`: see §6l | `StructuredPurgeResult`; `409` `not_in_bin`, `recently_replaced` |
| `/api/assets/{uuid}/clear-verdict` | POST | — | `{"cleared": bool, "detail": string}` |
| `/api/jobs/{id}` | DELETE | — | `{"dismissed": 1, "id": string}` |
| `/api/jobs/finished?state=` | DELETE | `failed\|completed\|cancelled`, comma-separated | `{"dismissed": n, "ids": string[]}` |
| `/api/assets/{uuid}` | GET | — | `AssetResponse`; `404` |
| `/api/assets/{uuid}/trim` | PUT | `{"trim_in_ms": int, "trim_out_ms": int}` | `AssetResponse`; `422` invalid (see §9) |
| `/api/assets/{uuid}/rating` | PUT | `{"rating": string}` | `AssetResponse`; `422` invalid rating |
| `/api/assets/{uuid}/tp` | PUT | `{"tp": string}` | `AssetResponse` |
| `/api/assets/{uuid}/rename` | PUT | `{"display_name": string}` | `AssetResponse`; `422` empty/>255 chars |
| `/api/assets/{uuid}/move` | PUT | `{"virtual_folder": string}` | `AssetResponse`; `422` invalid folder |
| `/api/assets/{uuid}/subclip` | POST | `{"display_name": string, "trim_in_ms": int, "trim_out_ms": int}` | `201` `AssetResponse` |
| `/api/assets/{uuid}/purge` | DELETE | — | `{"success": true, "purged_records": int, "file_removed": bool}`; `404` |
| `/api/assets/batch` | POST | `string[]` (uuids, max 500, no duplicates) | `{uuid: AssetResponse}` |
| `/api/folders/colors` | GET | — | `[{virtual_folder, color}]` |
| `/api/folders/colors` | PUT | `{"virtual_folder": string, "color": string}` | `200` |

Route definitions: `src/server.rs:52-84`. `PUT /trim` and `PUT /rating` (correct as implemented; README §API Surface shows POST — this document follows the code).

## 3. HealthPayload (`src/server.rs:145-155`)

```json
{ "status": "ok", "service": "PlayoutTranscode", "version": "1.0.0",
  "toolchain_ready": true, "service_running": false, "ingest_error": null, "uptime_ms": 12345 }
```

`air_guard` (additive, also in `/api/service/status` and `GET /api/v2/host-hint`) says what the on-air
limit does: `{"enabled": bool, "mode": "normal" | "guarded", "on_air": bool | null, "heard": bool, "headroom": "ok" |
"tight" | null, "contact_lost": bool, "off_air_now": bool, "cpu_percent": int | null, "cpu_limit": "applied" | "refused" | "stuck"
| null}`. `on_air` is null until a hint has ever come, and `heard` says whether one came since the service started; `off_air_now` is true only while an Aether on this computer is
heard and says that it is not on air (the installer asks before it stops the service, unless it is); `refused` means Windows did not take the CPU
share, and one job at a time with fewer threads is what is left. `stuck` means the
limit is over and Windows did not lift it; the service tries again at the next hint.

`ingest_error` is a short sentence when the ingest should be running and did not start, else `null`.
Health needs no token, so it names no folder: the full reason, with what to change, is `start_error`
in `/api/service/status`, in the log and at the top of the web UI. `status` stays `ok`; it means the
service can be reached.

`version` is the service's release as a full semver string, pre-release part included
(`4.0.0-alpha.0`). From 4.0.0 on, PlayOut and the service carry the same number when they were
tested together, so compare the whole string.

## 4. Config payload — `GET/PUT /api/config` (`src/server.rs:177-244`)

```json
{
  "paths":    { "watch_folder": "D:/media/in", "target_folder": "D:/media/out" },
  "server":   { "web_port": 4353, "bind_address": "127.0.0.1" },
  "encoding": { "preset": "medium", "ffmpeg_threads": 0, "cpu_cores": 0,
                "audio_codec": "aac", "audio_bitrate": "320k", "tune": "film",
                "probesize": "500M", "analyzeduration": "500M",
                "effective_threads_per_encode": 1, "effective_total_threads": 2 },
  "profiles": { "a": { "enabled": true, "crf": 22, "maxrate": "20M", "bufsize": "30M" },
                "b": { "enabled": true, "crf": 21, "maxrate": "20M", "bufsize": "30M" },
                "c": { "enabled": true, "crf": 18, "maxrate": "8M",  "bufsize": "12M" } },
  "ingestion": { "settle_secs": 5, "poll_secs": 10, "max_concurrency": 2,
                 "stable_polls_min": 2, "retry_policy": "once",
                 "auto_retry_on_start": true, "max_attempts": 2,
                 "retry_delay_ms": 2000, "clean_source_after_success": false },
  "logging":  { "level": "info" },
  "system":   { "available_logical_cores": 8 },
  "initialized": true
}
```

- `PUT` accepts partial sections; missing fields are preserved. `initialized` is forced to `true` on any successful PUT (`src/server.rs:374`).
- `effective_threads_per_encode` / `effective_total_threads` are read-only derived values (`src/server.rs:179-181`); `available_logical_cores` is read-only (`src/server.rs:182`).
- Validation (`src/config.rs:351-401`): watch/target non-empty and watch exists; preset ∈ {ultrafast, veryfast, faster, fast, medium, slow, slower, veryslow}; audio_codec ∈ {aac, pcm_s16le, libmp3lame}; profile CRF ≤ 51; `max_concurrency ≥ 1`; `max_attempts ≥ 1`; `cpu_cores ≤ available logical cores` (oversubscription of the derived thread budget is a warning only).

## 5. AssetResponse (`src/db.rs:29-51`, `From<MediaAsset>` at `src/db.rs:53-80`)

```json
{ "uuid": "…", "playoutvue_id": "…", "current_path": "D:/media/out/videos/clip_<uuid>.mp4",
  "duration_ms": 10000, "trim_in_ms": 0, "trim_out_ms": 10000,
  "rating": "K", "tp": "None", "status": "ready",
  "display_name": "clip", "virtual_folder": "/",
  "mezzanine_ok": true, "fps": 25.0, "fps_num": 25, "fps_den": 1,
  "total_frames": 250, "gop_frames": 50, "keyframe_safe_start_ms": 0,
  "warnings": [], "keyframe_offsets": [0, 2000, 4000, 6000, 8000] }
```

Field invariants (PlayOutVue boundary — enforced by `tests/contract_boundary.rs`):

| Field | Invariant |
|---|---|
| `uuid` / `playoutvue_id` | identical strings; stable identity of the asset |
| `current_path` | final Caspar-playable file path on `ready` |
| `duration_ms` | exact, > 0 on `ready` |
| `trim_in_ms` / `trim_out_ms` | absolute ms from file start; on first publish `0` / `duration_ms` (`src/db.rs:312-313`); `trim_out > trim_in`, `trim_out ≤ duration_ms`. A published asset (`ready`/`error`/`missing`) is never served with `trim_out_ms = 0`: older rows with it are set to `duration_ms` at startup (C-14). A `PUT /trim` on a full-length asset is also written to its sidecar (C-12). |
| `fps_num` / `fps_den` | exact rational, both > 0 on `ready`; never float approximations (e.g. `30000/1001`, **never** `29970/1000`) |
| `mezzanine_ok` | false unless frame-accurate-safe. **A `ready` asset always has `mezzanine_ok=true`** — see §9. Earlier versions could publish `ready` with `mezzanine_ok=false`, which three consumers each resolved differently; that state is now refused by the schema. |
| `warnings` | `string[]` of documented warning codes (see encoding-profiles doc) |
| `keyframe_offsets` | `i64[]`, keyframe positions in ms |
| `retry_suppressed` | `bool`. The service has recorded that this media already failed under the current settings and will skip it rather than encode it again. Additive; see §9. |
| `parent_uuid` | `string`, only on a sub-clip: the full-length asset it was cut from. Absent on a full-length asset. A sub-clip shares its parent's `current_path`. Additive. |
| `qc_report` | `{ passed, blocking_errors, warnings_count, findings: [{ severity, code, message, measured?, expected? }] }`, the QC verdict behind `mezzanine_ok`. A sub-clip carries its parent's. Written in the same transaction as the publish, so a newly `ready` asset always has it; absent on older rows until they are filled from their sidecars at startup. Additive. |
| `loudness` | `{ integrated_lufs, true_peak_dbtp, lra_lu, mode }` of the **source**, before it was corrected. Absent when no loudness pass ran. Additive. `output_lufs?` (4.0.0): the finished file, as the check measured it; not on clips from before, nor when it was not measured. |
| `analysis` | Previews and findings, see §5a. Every key is absent when there is nothing to say, and `analysis` itself when all are. Additive. |
| `ingest_source` | Who sent the file over `POST /ingest`, in their own words. Absent otherwise. Additive. |
| `status` | `processing` → `ready` \| `error` \| `missing` (see §9) |

## 5a. `analysis` (4.0.0, additive)

```json
{ "thumb": "/api/v2/assets/<uuid>/thumb?v=2851307223",
  "filmstrip": "/api/v2/assets/<uuid>/filmstrip?v=1164413355", "waveform": "/api/v2/assets/<uuid>/waveform?v=1164413355",
  "black": [[0, 1040]], "silence": [], "freeze": [],
  "suggested_in_ms": 1040, "suggested_out_ms": 1799000 }
```

- `black`, `silence`, `freeze`: lists of `[in_ms, out_ms]` from the start of the file (black from 0.5 s,
  silence below -60 dB from 1 s, freeze from 2 s; at most 500 of each). Absent when nobody looked, which is
  not the same as an empty list. A source without audio is silent from start to end. A sub-clip carries its
  parent's, for the whole file. These three are also in the sidecar, under `analysis`.
- `suggested_in_ms`, `suggested_out_ms`: the file without black and silent ends. Both or neither, inside the
  bounds of a trim, on a frame. Not on a sub-clip. A suggestion: the service never applies it.
- `thumb`, `filmstrip`, `waveform`: addresses on this API, to be used as they are. They need the token like
  every GET (an `<img>` alone does not send it). The number at the end changes with the content, also when the
  asset gets another file (§6l), so an answer may be kept. 404 when the file is not there. They come seconds after `ready`, with an `assets_changed` event.
- `thumb`: a JPEG of at most 480x270 from inside the asset's own trim. A new trim that leaves it out makes a
  new one.
- `filmstrip`: a JPEG of 160x90 tiles in one row, N = width / 160, at most 60. Tile i shows the moment
  (i + 0.5) x duration / N, up to a second off. The whole file, also for a sub-clip.
- `waveform`: `{ "version": 1, "duration_ms", "step_ms", "floor_db": -72, "peaks": [0..255],
  "loudness_step_ms", "loudness": [LUFS or null] }`. Peak i covers `step_ms` from i x `step_ms`; 0 is
  -72 dBFS or less, 255 is 0 dBFS; at most 4000. `loudness` is short-term (3 s). Absent for a file without
  sound.

The files are in `<data>/previews/`, not beside the media, because CasparCG's scanner reads whatever it finds
there. They can be deleted at any time and are made again. `[performance] previews` is `auto` (on in Normal
and Full, off in Light), `on` or `off`. New files get theirs also while Aether is on air, unless it says it is
short of time; old files are caught up with only when nothing is on air, paused, or being ingested, and never
in Light. Where no `host-hint` was ever taken (`air_guard.on_air` is null) nobody knows what is on air, and old
files wait for the operator: `POST /api/previews/start` and `/api/previews/stop`, also under `/api/v2`. A start
holds until nothing is left to do or the ingest stops, and is not kept over a restart. 200
`{ "success": true, "previews": {..} }`; 409 with `error` `not_running` (or both are switched off) or `light`.

Health and `/api/service/status` have `previews: { active, backlog, waiting_for, asked }`. `backlog` counts what is
left for old files, previews and findings apart. `waiting_for` says why they wait: `light`, `start` (for the
operator), `on_air` (also when contact was lost on air), `paused`, `ingest`, or null.

## 6. ToolchainStatus (`src/bootstrap.rs:18-26`)

```json
{ "ffmpeg_found": true, "ffprobe_found": true,
  "ffmpeg_version": "ffmpeg version 7.1.1 …", "ffprobe_version": "ffprobe version 7.1.1 …",
  "bundled": false, "bin_dir": "D:/app/bin" }
```

## 6a. The queue (4.0.0, additive)

| Route (also under `/api`) | What |
|---|---|
| `GET /api/v2/queue` | `{ "paused", "paused_since", "waiting", "order" }`. `paused_since` is RFC 3339 or null; `order` has the ids of the waiting jobs as they will start |
| `POST /api/v2/queue/pause`, `/resume` | `{ "success": true, "queue": { … } }`. What runs goes on to its end. The pause is saved before it is confirmed and holds after a restart; 500 when it cannot be saved, and then nothing changed |
| `PUT /api/v2/jobs/{id}/priority` | `{ "priority": "low" \| "normal" \| "high" \| "now" }`. `now` takes the next free slot, also while the queue is paused, but never a slot above `max_concurrency` or above the one job at a time while Aether is on air. 404 no such job, 409 it does not wait, 422 another word |

| `PUT /api/v2/jobs/{id}/place` | `{ "before": "<job id>" }` or `{ "after": "<job id>" }`. Puts a waiting job next to another one, with the priority of that one. Next to a `now` it becomes the first of the `high` ones, so that a move never starts a job. 200 `{ "success": true, "order": [ids] }`. 404 no such job; 409 `not_waiting` with the `order` of this moment, when either has started, has ended, or waits for the end of its twin; 422 `one_of_before_or_after`, `next_to_itself`, or an id that is none |

The same object without `order` is `queue` in `/api/health`, `/api/v2/health` and `/api/service/status`, and
the SSE event `queue` at each change, a `place` included. A waiting job that is not `normal` carries `priority`. It is not kept over
a restart.

## 6b. Uploads (4.0.0, additive)

Files sent over the API into the watch folder. Same token, client header and audit log as every change. Only
under `/api/v2`. No route takes a path.

| Route | What |
|---|---|
| `POST /ingest` | `{ "filename", "size_bytes", "content_type"?, "folder"?, "source"?, "sha256"? }` → 201 `{ "upload_id", "offset": 0, "size_bytes", "state": "receiving", "expires_at", "expires_in_secs" }`. 400 `bad_filename`, `empty_file`; 413 `too_large` (`max_bytes`); 415 `extension_not_accepted`; 422 `bad_content_type`, `bad_folder`, `bad_source`, `bad_sha256`; 429 `too_many_uploads`: four others moved in the last 10 minutes; 503 `watch_folder_unavailable`; 507 `not_enough_space` (`needed_bytes`, `free_bytes`) |
| `PUT /ingest/{upload_id}?offset=N` | The body is the bytes from N on, as many as the client likes, streamed. 200 `{ "offset", "size_bytes", "state" }`: `receiving` while bytes are missing, `accepted` when the file is whole, has a picture, and is in the watch folder. 400 `more_than_announced` (none of that body is kept), `connection_lost`; 408 `nothing_sent` after 30 s of silence; 409 `offset_mismatch` (`offset` is the right one), `upload_busy` (`state`), `already_accepted`, `name_taken`; 422 `not_media`, `checksum_mismatch` (the upload is gone); 429 `too_many_uploads`, at most 4 send at once; 503 `check_unavailable`, `watch_folder_unavailable` and 500 `database_error`: try again later; 507 `not_enough_space` (what arrived stays); 404 `upload_not_found` |
| `GET /ingest/{upload_id}` | `{ "offset", "size_bytes", "state", "job_id"?, "asset_uuid"? }`. 404 `upload_not_found`; 503 `watch_folder_unavailable`: the folder does not answer, which says nothing about the upload |
| `DELETE /ingest/{upload_id}` | 200, and what arrived is gone. 409 `already_accepted`: cancel the job instead; 409 `upload_busy` while a `PUT` is open or the file is being checked: try again; 404 and 503 as for `GET` |

- After a lost connection or a restart of either side: `GET`, then `PUT` from `offset`. That is what is known to
  be on the disk: after a crash or a power cut up to 64 MB are sent again.
- The check and the move end even when the client has left. Meanwhile `state` is `checking`. An empty body at
  `offset = size_bytes` answers `accepted` again, and starts the check again where it did not end (`receiving` with
  all bytes there).
- `sha256` is of the whole file, in hex, and is compared before `accepted`.
- If the bytes are an asset already, `asset_uuid` is that one, and it keeps its own type, folder and mark.
- `accepted` stays readable for 90 days. The other free space is kept for the uploads that are open.
- `filename` is a name and nothing else. If it is taken in the watch folder, the file becomes `name (2).ext`.
- `content_type` is one of Aether's ids (`movie show documentary news kids spot promo jingle telemarketing`)
  and goes into the third part of the asset's `rating`. `folder` is the library folder (`virtual_folder`).
  `source`, up to 64 characters, comes back on the asset as `ingest_source`.
- What arrived is in `<watch>/.playout-upload/`, which the watcher does not look into. An upload that nobody
  touches for 24 hours is removed. Largest file: `[ingestion] upload_max_gb`, 200 GB unless changed.

## 6c. Input folders (4.0.0, additive)

`GET /api/config` has `paths.input_folders`: `[{ "path", "content_type"?, "folder"?, "priority"? }]`, folders
beside `watch_folder` or rules for a folder inside one. `PUT` takes the whole list, and leaves it alone when the
key is absent. `content_type` and `folder` as in §6b, `priority` is `low`, `normal` or `high`. The closest folder
around a file decides, and what an upload says about its file goes before the rule. A change needs a restart of
the ingest, like `watch_folder`. `GET /api/watchfolder` has `input_folders` and `missing_folders`, the names of
those that could not be reached at the last look (every 30 s).

## 6d. Overview (4.0.0, additive)

`GET /api/v2/overview`, for the front page of the web UI:

```
{ "at": "<RFC 3339>",
  "target": { "free_bytes", "total_bytes" } | null,
  "watch":  { "free_bytes", "total_bytes", "same_volume": bool } | null,
  "fill":   { "bytes": n | null, "days": n, "per_day": n | null, "days_left": n | null },
  "bin":    { "assets": n, "bytes": n | null },
  "hours":  [ { "start": "<RFC 3339>", "media_ms": n, "work_ms": n, "speed": 3.2 | null }, … 24 ] }
```

- Worked out when it is asked for, and then the same answer for 60 s to everybody, or until the target or the watch
  folder is changed. `at` says from when it is.
- Null in `target` and `watch`: not set, or it did not answer. All the questions to the folders have 3 s together
  and are asked in the order of the fields, the sizes of the files last. There is never a second question while an
  earlier one still hangs. What was not answered by then is as the last question that came back found it, however
  late, if that was within the hour and about the same folders; otherwise, and always for the free space, it is null.
- `fill`: the size of the files that came out in the job history (5 days) and are still in the target folder.
  `days` are the whole days that history goes back, `per_day` is null under one. `days_left` is the free room of
  the target through `per_day`; null when either is unknown or `per_day` is 0. It does not know what is deleted.
  Removing completed jobs from the history takes their files out of `bytes`, so `days_left` is then too optimistic.
- `bin.bytes`: what emptying the recycle bin would free. A file that an asset outside it still plays is not counted.
- `hours`: by the clock, the oldest first, the current one last. The media and the work (probe, encode and QC) of
  each job are spread over the hours it ran in, a running job with what it has done so far. The time a job waits does
  not count, nor do skipped, failed and cancelled jobs. `speed` is media through work.

## 6e. Previews of one asset (4.0.0, additive)

`POST /api/v2/assets/{uuid}/previews` → 202 `{ "success": true }`: makes the `thumb`, `filmstrip` and `waveform` of
§5a that this asset lacks, also in the light profile, where none are made by themselves. Nobody else's are made for
it. `assets_changed` tells when they are there. They are made like those of a new file: during an ingest and while
Aether is on air, but not while Aether reports `tight` or the queue is paused. Asking again does no harm, and is how
to try once more after a failure. A file without sound has no waveform to make, which is no failure. 404;
409 `previews_off` (`[performance] previews = "off"`), `not_ready`, `not_running` (the ingest is stopped, and with it the worker).

## 6f. Playing a file in a page (4.0.0, additive)

A `<video>` cannot send the token, and the token must not be in an address. So it gets a ticket.

| Route | What |
|---|---|
| `POST /api/v2/assets/{uuid}/play` | With the token, as every change. 201 `{ "url": "/api/v2/play/<ticket>", "expires_at", "expires_in_secs" }`. 404; 409 `file_missing`: there is no file, or it is not inside the target folder |
| `GET`, `HEAD /api/v2/play/<ticket>` | Without the token. 200, or 206 for one range (`a-b`, `a-`, `-n`); several ranges get the whole file; 416. 404 `ticket_not_found`: unknown, expired, or the asset is purged. 429 `too_many_failed_attempts` after 30 wrong tickets from one address in a minute, which the right one passes and which has nothing to do with wrong tokens. 503 `too_many_players`. The last two with `Retry-After` |

- A ticket is for one asset and for reading. It ends 10 minutes after its last use and at most 4 hours after it was
  given; `expires_at` is the first of these if it is never used, and `expires_in_secs` the same for a client whose clock is another. It also ends with a restart of the service, which is
  also when another `api_token` begins to hold, and when 32 newer or more recently used ones exist. The page then asks for a new one.
- An open response that nobody reads, as of a `<video>` that is paused, ends with its ticket too.
- An asset in the recycle bin plays. A file that plays can be renamed, binned and purged. When the last asset of a
  file is purged, the responses that play it break off first, so that its room on the disk is free.
- Four tickets play at once, with three open responses each; a fourth response ends the oldest. While Aether is on
  air (`air_guard` is `guarded`) it is two, the ones with the latest request go on and the rest break off, and all
  of them together read at most 8 MB/s, also those that were running.
- No log has a ticket: the path is written as `/api/v2/play/…`.

## 6g. What the rundowns use (4.0.0, additive)

Aether says which assets its rundowns have, so that a page can warn before a deletion. It never prevents one.

```
PUT  /api/v2/in-use        { "client": "<id>", "uuids": ["…"], "truncated": false }   → 200 { "success": true }
GET  /api/v2/in-use        → { "clients": [ { "client", "at", "fresh": bool } ], "uuids": […], "truncated": bool }
POST /api/v2/in-use/check  { "uuids": ["…"] }   → { "known": bool, "truncated": bool,
                             "used": [ { "uuid", "by_uuid", "display_name", "client", "at", "fresh" } ] }
```

- `client` is 1 to 64 of `A-Za-z0-9._-`, and each has one list, which the next `PUT` replaces. Eight are kept; a ninth
  takes the place of the one not heard for longest. At most 5,000 uuids in either body. 422 `bad_client`,
  `bad_uuid`, `too_many_uuids`, and then nothing changed.
- `fresh`: heard within the last 3 minutes. An old list stays. In memory only: after a restart `known` is false until
  somebody speaks.
- `check` looks at the file, because that is what a deletion takes: an asset is used when any asset with the same
  file is in a list, a sub-clip too, in the recycle bin or not. One entry for each `client`. `by_uuid` and
  `display_name` are of the asset in the list, which is the asked one if that is there itself.
- For 24 hours after a replacement (§6l) the old file counts as used by the asset that played it: the row on air keeps
  it to its end.

## 6h. The page

Every HTML answer has a `Content-Security-Policy` that allows only what comes from the service itself (inline
styles, and `blob:` for pictures and media, excepted) and no frames around it, `X-Content-Type-Options: nosniff` and
`Referrer-Policy: no-referrer`. To end the wait for a folder that is away (`waiting_for_folder`), use
`POST /api/service/stop`: the ingest then does not start by itself when the folder is back.

## 6i. Changing the settings (4.0.0, additive)

`PUT /api/config` writes only the keys that change. Comments, order, unknown keys and line endings of `config.toml`
stay, and so does what somebody edited in it meanwhile, which is in force after the call. Before that the old file
is copied to `config.<yyyymmdd-hhmmss>.bak.toml` beside it, with the same access rights; the newest five are kept.
If nothing changes, nothing is written. A file that is not there is written whole.
A policy that is not in the file and is sent as `GET` showed it is no change. If one of its keys changes, the whole
section is written, and so is a new `profile_*`. `toolchain_policy.ffmpeg_path`, `ffprobe_path` and `download_sha256`
are never written into a file that is there.

New optional fields. All that is not sent stays as it is.

| Section | Fields |
|---|---|
| `server` | `web_port`, `bind_address`, `allowed_origins`, `allowed_hosts`, `api_token` |
| `logging` | `level`, `retain_days` |
| `ingestion` | `include_extensions`, `exclude_extensions` (`.MXF` and `*.mxf` become `mxf`), `upload_max_gb` |

- `server` and `logging` hold from the next start of the Windows service, all of it together. Until then the old token,
  port and names are the ones that work.
- `bind_address` is an IP address. A v6 one may have brackets and is saved without them; one with a scope
  (`fe80::1%5`) or a name is refused.
- `api_token` is only written: no answer, log or audit line has it. `""` removes it, with a loopback address only.
- `GET /api/config` also has these fields (not the token), `server.restart_needed` (something in `server` or
  `logging` is saved and not in force) and `server.running` `{ "web_port", "bind_address" }`, where the service
  listens now.

| Refusal | When |
|---|---|
| 422 `{ "error", "errors": [{ "key": "server.web_port", "code" }] }` | A new field is wrong. All of them are listed. Codes: `bad_port`, `port_taken`, `address_not_here`, `token_needed`, `token_too_short`, `token_bad_characters`, `bad_host`, `bad_origin`, `bad_level`, `bad_extension`, `bad_size` |
| 422 `{ "error" }` | Any other setting is wrong |
| 409 `{ "error": "confirm_needed", "lockout": ["web_port", "api_token"] }` | `web_port`, `bind_address`, `allowed_hosts` or `api_token` would change, after which the page may not be found. Send it again with `"confirm_lockout": true` at the top of the body |
| 409 `{ "error": "config_file_changed", "detail" }` | `config.toml` cannot be read any more, or what is in it now does not go with the change, or the change cannot be written without changing something else |
| 500 `{ "error": "config_backup_failed" }` | No copy, so no change |
| 500 `{ "error": "config_save_failed" }` | As before |

After each of them the file and the settings are as they were. A client that leaves, or gets the `504` after 30 s,
does not stop the change: the audit log then has a second line, with what was saved.

## 6j. The film of a running job (4.0.0, additive)

`GET /api/v2/jobs/{id}/film` → 200 `image/bmp`, `Cache-Control: private, no-store`: ten tiles of 160x90 side by side,
from the middle of each tenth of the **source** of a job that is processed now, to lay its progress over. Otherwise
404 `{ "error": "no_film" }`, whatever the reason: the page then shows its plain bar.

- Made when the first page asks, which waits for it, 20 s at most and usually one to four. Everybody who asks gets the
  same one. It is kept in memory only, until the job ends.
- One try for each `attempt`: a source it cannot be made from is not read again for it. One at a time over the whole
  service; a job whose turn did not come within the 20 s can be asked for again.
- None before the probe is done (`duration_ms` is 0), under 2 s, while Aether is on air or was when contact was lost,
  in the `light` profile and with `[performance] previews = "off"`. With `[air_guard]` off nothing counts as on air, as for
  the previews. Going on air and the end of the job stop one that
  is being made.

## 6k. Notifications (4.0.0, additive)

```
GET  /api/v2/notifications → { "events": { "job_failed", "low_space", "stopped", "job_done" }, "low_space_gb", "language": "el"|"en",
                               "event_log": bool,
                               "email": { "enabled", "host", "port", "security": "starttls"|"tls"|"none", "user", "from", "to": […], "password_set" },
                               "webhook": { "enabled", "host": string|null, "url_set", "secret_set" },
                               "last": [ { "channel": "email"|"webhook", "at", "ok", "error"? } ], "broken"?: true }
PUT  /api/v2/notifications   the same shape, all optional, + email.password, webhook.url, webhook.secret → 200, the body of GET
POST /api/v2/notifications/test  { "channel": "email"|"webhook" } → 200 { "ok": bool, "error"?, "status"?: number }
```

- **Kinds.** `job_failed`: a file failed for good, or was published with status `error`. `low_space`: less than
  `low_space_gb` (10^9 bytes; 0 is never) free for the target folder, looked at every 5 minutes, and again only after
  there was a tenth more than that. `stopped`: the ingest ended by itself or did not start, a watch or the target folder
  has been away for 5 minutes, or nobody had ended the last run of the service (once in an
  hour); again only after it worked in between. When a channel is turned on, what is wrong then is told again.
  `job_done`: for an open page only. What a person cancelled or stopped is not told, nor what failed while the event was off.
- What happens within 60 s of the first goes in one message for each kind, with at most 10 names. File names only, no
  folders. Three tries, after 1 and 5 minutes; a refused login is not tried again. A message that waits when the
  service closes is sent after the start. `last` is the newest result of each channel, a test message included.
- **PUT** needs `X-Confirm-Destructive: yes`. It holds at once and changes only `[notifications]` in `config.toml`, as in
  §6i, with the same `409` and `500` refusals. Of what somebody edited in the file meanwhile, only this section comes in
  force. `PUT /api/config` never touches the section.
- `password`, `url` and `secret` are only written, and `""` deletes. They are in the Windows Credential Manager of the
  account the service runs as, never in a file, log or answer; the audit line has their names. A change of `email.host`,
  `port`, `security` or `user` without a new password deletes the old one, and a new `url` without a `secret` its secret.
  Also when `config.toml` was edited by hand the password goes to no other server: `password_set` is then false.
- 422 `{ "error": "invalid", "errors": [{ "key": "email.host", "code" }] }`, all of them listed. Codes: `required` (a
  channel that is on lacks it), `bad_address`, `bad_value`, `needs_security` (a password or secret would cross the
  network in the clear). 500 `{ "error": "credential_store" }`: nothing was changed.
- `broken`: the section cannot be read, or is not complete. All of it is off, the rest of the file holds, and the next
  `PUT` puts it right.
- **Test** sends with what is saved, also when the channel is off. `error`: `unreachable`, `timeout`, `tls`, `login`,
  `rejected`, `not_set_up`. 429 with `busy`: one at a time, and one in 5 s.
- **Webhook**: `POST`, JSON `{ "kind", "at", "title", "message", "items": [{ "name", "reason" }] }`, with the secret as
  `Authorization: Bearer`. Any 2xx is taken as received; redirects are not followed. `kind` is `test` for a test.
- `GET /api/events?only=notice` has nothing but `notice` events, not even `connected`.

## 6l. Another file for an asset (4.0.0, additive)

A corrected master is ingested as an asset of its own. Then the two swap files: the old uuid keeps its name, folder,
rating, `tp`, trim and sub-clips and plays the new file, so no rundown changes. No file is moved, renamed or deleted.
Off unless `[ingestion] replace_file = true`, because an Aether that does not know of it can play the old file while
this service is down.

```
GET  /api/v2/assets/{uuid}/replace        → { "enabled": bool, "replacement": null | { "asset_uuid", "old_uuid",
                                              "replaced_at", "undo": { "possible": bool, "reason": code | null } } }
POST /api/v2/assets/{uuid}/replace        { "with_uuid", "dry_run"?, "if_trim_does_not_fit"?, "old_name"?, "seen"? }
                                          → { "applied", "seen", "old", "new", "trim", "subclips",
                                              "also_on_old_file", "replaced_at" }
POST /api/v2/assets/{uuid}/replace/undo   { "dry_run"? }   → { "applied", "asset_uuid", "back_uuid" }, and of a dry
                                              run "now" and "after": { "duration_ms", "current_path" }
GET  /api/v2/recycle-bin/replaced         → { "hours": 24, "kept": [{ "uuid", "replaced_at" }] }
```

- `old` and `new`: `duration_ms`, `fps_num`, `fps_den`, `rating`, `tp`, `status`, `current_path`, `file_present`. The
  marks of the clip stay, whatever the new one had.
- `trim`: `fits`, `whole_file`, `in_ms`, `out_ms`, `after_in_ms`, `after_out_ms` (`null` when refused), `can_clamp`.
  An OUT that is exactly the old end follows the new end, in the sub-clips too. At least one frame has to be left.
- `subclips`: `uuid`, `display_name`, `in_ms`, `out_ms`, `fits`, `after_in_ms`, `after_out_ms`, `in_bin`. One that does
  not fit becomes `error` with `subclip_outside_reencoded_parent`, until `PUT /trim` puts it inside the file.
- `if_trim_does_not_fit`: `refuse` (default), `clamp` (keep the IN, play to the new end) or `reset` (the whole file).
- `seen` of a dry run makes the real call answer 409 `changed` when the assets are not what was shown.
- The old asset may be `ready`, `error` or `missing`; the new one is `ready`. 409: `replace_disabled`, `same_asset`,
  `is_subclip`, `in_bin`, `old_busy`, `new_not_ready`, `new_has_subclips`, `new_file_missing`, `changed`, and with the
  whole answer beside `error`: `trim_does_not_fit`, `clamp_not_possible`. 404 `asset_not_found`. 422 `bad_with_uuid`,
  `bad_if_trim_does_not_fit`, `bad_old_name`.
- The uuid that brought the file has the old one now and goes to the recycle bin as `<name> (before replacement)`.
  Purging it within 24 hours answers 409 `recently_replaced`, without `confirm_replaced=true`, also with
  `delete_file=false`: undo needs the asset as well as the file. Emptying the bin leaves
  it there with the warning `recently_replaced:<uuid>`. `GET /recycle-bin/replaced` tells beforehand which those are.
- Undo works from either uuid, also when the setting is off. It is a new check: 409 `nothing_to_undo`,
  `old_file_missing`, or `changed_since` when a trim, a file, a sub-clip or the recycle bin changed after it. Names and
  marks that a person changed since stay.
- `assets_changed` is sent for each asset that changed. The sidecars follow the registry; if the service ends before
  that, the next start writes them.
- The replaced source is not ingested again by itself (`source_replaced`).

## 6m. Keys with a role (4.0.0, additive)

`server.api_token` opens everything, as before. A key is one more way in, for one program or one person: it does what
its role allows, and is taken back without touching the others. It goes where the token goes: `X-Api-Token`,
`Authorization: Bearer`, and `?token=` on the two event streams. Without keys nothing is different.

```
GET    /api/v2/keys       → { "keys": [ { "id", "name", "role", "made_by": "page"|"pairing", "created_at", "last_used_at": string|null } ] }
POST   /api/v2/keys       { "name", "role": "admin"|"aether"|"read" } → 201 { "id", "name", "role", "key" }
DELETE /api/v2/keys/{id}  with X-Confirm-Destructive: yes → 200 { "success": true }
GET    /api/v2/session    → { "role", "key_id": string|null, "name": string|null, "https": bool }
```

- `key` is `ak_` and 43 more characters. This answer is the only place that ever has it: the database has its SHA-256.
- 422 `bad_name` (1 to 64 characters, no control characters), `bad_role`; 409 `too_many_keys` (32); 409 `token_needed`: no
  `api_token` is set, and then there are no keys with the role `admin`; 404 `key_not_found`.
- **Roles.** `read`: what only reads, `assets/batch`, `in-use/check` and `play` included. `aether`: that, and all that
  Aether does with assets, folders, the recycle bin, colours, uploads, replacements, `host-hint` and `in-use`, and
  `diagnostics`. `admin`: also settings, notifications, keys, logs, `/db/*`, the queue and the jobs, start and stop.
  The list by route is `ROUTES` in `src/keys.rs`. A route that is not in it is for `admin`.
- 403 `{ "error": "role_not_allowed", "role", "needs" }`: the key is good and may not do this. Asking for another key
  does not help, one with the role `needs` does. A path that does not exist answers a key as it answers the token.
- **Taken back** holds from the next request on, which gets 401. Open events and a player break off, and so does an
  upload, which another key can go on with from its `offset`. A change that had begun is done to its end.
- A key goes on working when the `api_token` changes, so that a new token does not cut off every Aether. Whoever changes
  the token because somebody else had it has to look through the keys too.
- A key that does not hold gets 401 also where no `api_token` is set. There a request with no key, or with some other
  text for a token, stays open on the PC itself as before.
- 503 `database_unavailable`: the keys could not be read. The token is not looked up there and goes on working.
- `last_used_at` is written at most every 10 minutes. `session` tells a client who it is: `admin` with the token or
  where none is needed. `https` is whether this request came encrypted.
- The audit log has `key="<name>"` for each change made with one.
- A backup of the database has the keys of its day. One that was taken back after it holds again when that backup is
  restored, and one that was made after it is gone. So look through the list after every restore.
- An older version does not know the keys, leaves them where they are, and lets only the token in.

## 6n. The encrypted port (4.0.0, additive)

A second port with TLS 1.3, for an Aether or a page on another computer, while the plain one stays on this computer.
Off by default, and then there is no port, no certificate and no timer. Both ports are the same service.

```
GET  /api/v2/tls  → { "enabled", "port", "bind_address", "state": "off"|"on"|"failed", "error": string|null,
                      "fingerprint": string|null, "names": [string], "addresses": [string],
                      "http": { "port", "bind_address", "on_network": bool } }
PUT  /api/v2/tls  { "enabled"?, "port"?, "bind_address"?, "confirm_lockout"? } → 200, the body of GET
POST /api/v2/tls/new-certificate   with X-Confirm-Destructive: yes → 200, the body of GET
```

- `PUT` holds at once, without a restart, and answers when the port is open, closed or has failed. The same settings
  again mean "try now" when it is not open. It changes only `[tls]` in `config.toml`, as in §6i, with the same `409`
  and `500` refusals; `PUT /api/config` never touches the section. 422 `bad_port`, `bad_address`. 409 `{ "error":
  "confirm_needed", "lockout": ["tls"] }` when the change comes through the encrypted port itself: send it again with
  `"confirm_lockout": true`. What is open on the old port has 5 s to end.
- `bind_address` is `*` for every address, IPv4 and IPv6, also those the computer gets later, or one address.
- `error`, with `state` `failed`: `port_taken` (also when it is the number of the plain port), `address_not_here`, `token_needed` (it would be open to the network
  without an `api_token`), `certificate_missing`, `certificate_unreadable`, `certificate_changed`. The rest of the
  service goes on, and it is tried again every 30 s.
- **The certificate** is self-signed, ECDSA P-256, and is made when the port opens for the first time. `fingerprint` is
  the SHA-256 of the whole certificate (DER), 64 lower-case hex digits. A client compares that, and has the signature
  of the handshake checked; it does not look at names or dates, which say nothing here. No address or name of the
  computer is in it, so none that changes makes a new one necessary. When the file is lost or is another, nothing new is made by
  itself, and one that the service did not make is not taken: that is what `new-certificate` is for, after which every client has to be told the new fingerprint.
- `names` and `addresses` are how this computer can be found now, to pick one from. They are not kept.
- The checks of the plain port hold here too: the token or a key, `X-Aether-Client` for a browser, the `Host` name. With one
  difference: a request with a token or key that holds is accepted under any `Host`, so a DNS alias needs no
  `allowed_hosts`.
- A handshake has 10 s, and there are at most 32 at once and 8 from one address (in IPv6 one /64).
- `<data_dir>/tls/identity.pem` holds the private key. Only the system, the administrators and the account of the
  service can open it. It is in no backup: on a new disk the clients pair again. After a change of that account it is
  `certificate_unreadable` until the installer has run once more, which gives the new account its right to the file. The
  fingerprint stays the same.

## 6o. Pairing (4.0.0, additive)

How an Aether gets its key (§6m, role `aether`) without anybody copying it. The page shows a code, somebody types it
into Aether, and nothing secret is ever sent.

```
POST   /api/v2/pairing   (admin) → 201 { "code": "XXXX-XXXX-XXXX", "expires_in_secs": 300, "port", "fingerprint": string|null }
GET    /api/v2/pairing   (admin) → { "open": bool, "expires_in_secs", "last": null|"paired"|"expired"|"too_many_attempts"|"cancelled", "key_id": string|null }
DELETE /api/v2/pairing   (admin) → 200 { "success": true }
POST   /api/v2/pair      (no key) { "proof": "<64 hex digits>", "name" } → 201 { "key", "key_id", "role": "aether", "registry_id", "fingerprint": string|null }
```

- **The code** holds for 5 minutes, which only the service counts, and for one pairing. A new one ends the one before,
  and so does a restart. Its letters are `0123456789ABCDEFGHJKMNPQRSTVWXYZ`, five bits each, the highest first. The last
  eight are the secret `S`, 5 bytes. The first four are the check: the first 20 bits of
  `HMAC-SHA256(S, "aether-pair-check-v1" 00 F)`. `00` is one zero byte, and `F` the 32 bytes of the fingerprint (§6n).
- **What a client does**, in this order:
  1. It opens a TLS connection, keeps the fingerprint of the certificate it sees, and sends nothing.
  2. It computes the check with that. If it differs from the first four letters, this is not the service that showed
     the code: stop.
  3. It sends `proof` = `HMAC-SHA256(S, "aether-pair-proof-v1" 00 F)` over that same certificate, with `X-Aether-Client`.
     Never the code or a part of it.
  4. From then on it accepts only the fingerprint it saw. If the one in the answer is another, stop, and forget the key.
- **On the same computer**, over the plain port at a loopback address, `F` is 32 zero bytes and there is no check. Never
  as a way out when TLS fails: over TLS such a proof is refused.
- 403 `code_not_accepted`: wrong, over, used, or there is none. 403 `tls_required`: over the plain port from another
  computer. 403 `client_header_required`. 422 `bad_name`. 409 `too_many_keys`, also from `POST /pairing`; the code holds
  on. 429 `too_many_attempts`: 5 wrong ones came from this address (in IPv6, this /64). After 20 from everywhere the
  code is over. This count has nothing to do with wrong tokens.
- `pair` is accepted under any `Host` over the encrypted port.
- `open: false` with `last: null` means that there was no code since the start, or that its key is being made just now.
  A `DELETE` in that moment ends the code, but not a key that is made: then `last` is `paired`.
- When the answer is lost on the way, a key that was never used stays in the list. Take it back and pair again.
- To test a client: `S` = `0123456789`, all bytes of `F` = `ab`: code `TGPG-04HM-ASW9`, proof
  `011579a8a879636ddff97afa9903a79631bcedb11889726a241a3fa818740638`. All bytes of `F` zero: code `WX1T-04HM-ASW9`, proof
  `b5398ce8bae0b77746d340c47361949f7af47e4197abc5634bda004eee60fd98`.

## 6p. The same folder from another computer (4.0.0, additive)

`GET /api/v2/media-root` tells which marker the folder has. A copy of the folder has the same one. This tells the two
apart, by whatever path the other computer sees the folder:

`POST /api/v2/media-root/check` (`aether`) → 200 `{ "file", "content", "expires_in_secs": 60 }`

- The service writes `file` into the target folder, with `content` in it, and removes it after a minute. Who reads the same
  through its own path is at the same folder. Reading is all it takes.
- Not found does not always mean another folder: a share can show a new file late. It means "not confirmed", and is
  worth another try.
- 503 `target_folder_unavailable`: the folder is not there, is not this registry's, or cannot be written. 429
  `too_many_checks`: four are being written now, or 32 lie there. A minute later there is room,
  unless the four hang on a share that does not answer: then it lasts until Windows gives up on that share.

## 7. SSE event stream (`GET /api/events`, `src/server.rs:412-424`)

Wire format is a JSON envelope string broadcast on a tokio broadcast channel (`src/jobs.rs:167-170`), re-emitted as an SSE `event`/`data` pair:

```json
{ "event": "<type>", "data": { "...": "..." } }
```

Event types actually emitted by the server:

| type | data payload |
|---|---|
| `job_update` | `{ "id": string, "stage": string, "phase": string, "state": string, "job": JobRecord }` — emitted on every push, transition and cancel request (`JobQueue::announce`, UI-01); `phase`/`state`/`job` are additive |
| `assets_changed` | `{ "uuid": string \| null }` — emitted after any 2xx asset/folder/recycle-bin mutation (`announce_asset_mutations`, UI-02); `null` = refetch the list |
| `progress` | `{ "id", "percent": f64, "current_time_ms": i64, "duration_ms": i64, "determinate": bool, "current_frame": i64 (additive), "fps": f64, "bitrate": string, "speed": string, "stage": string }` (`src/processor.rs:178-188`) |
| `completed` | `{ "id": string, "uuid": string }` (`src/processor.rs:353`) |
| `notice` | `{ "id": number, "kind": string, "title": string, "message": string }` — something the operator is told (§6k); additive |
| `failed` | `{ "id": string, "error": string }` (`src/processor.rs:129,143,365`; panic path `src/processor.rs:31-34`) |

Observed delivery characteristics (frozen as behavior, not guarantees):

- Broadcast channel capacity 256 (`src/main.rs:119`); a slow consumer that falls behind is dropped with **no replay** (`msg.ok()?` at `src/server.rs:414`).
- No event IDs, no `Last-Event-ID`, no replay endpoint.
- Default axum SSE keep-alive.
- **The event name `connected` is never emitted by the server.** (Both `src/web/index.html:150` and `web-ui/src/composables/useEventStream.ts:309` listen for it; the UI relies on its 2 s polling for state recovery.)
- On connection, no state is sent; clients must fetch `/api/jobs`, `/api/assets`, `/api/stats` etc.
- Server does not send job state for `pending` transitions except via `job_update`.

## 8. JobRecord (`src/jobs.rs:16-45`)

```json
{ "id": "…", "input_path": "D:/media/in/clip.mov", "output_path": null,
  "profile": "ProfileA", "uuid": null, "state": "Pending",
  "progress": 0.0, "current_stage": "Queued", "duration_secs": 0.0,
  "error": null, "stderr_log": null, "attempt": 0,
  "created_at": "2026-08-12T10:00:00Z", "finished_at": null,
  "source_frame_count": 0, "current_frame": 0, "encode_fps": 0.0,
  "encode_bitrate": "", "encode_speed": "", "current_time_ms": 0, "duration_ms": 0 }
```

- `state` ∈ `"Pending" | "Processing" | "Completed" | "Failed"` (`src/jobs.rs:8-14`).
- `stderr_log` is present only on failure (max 50 lines, `src/encoder.rs:284`).
- `attempt` increments per manual retry, in-memory only (`src/server.rs:551,578`).
- Jobs are **in-memory only**; they do not survive a restart (see §10).

## 9. Database schema and status semantics

DB file: `<exe_dir>/media_assets.db`, WAL, pool max 5 (`src/db.rs:148-155`, `src/main.rs:110`).

`media_assets` (DDL as executed, `src/db.rs:156-178`, plus additive ALTERs at 192-216):

```sql
CREATE TABLE IF NOT EXISTS media_assets (
    uuid         TEXT PRIMARY KEY,
    fingerprint  INTEGER NOT NULL,
    current_path TEXT NOT NULL,
    duration_ms  INTEGER NOT NULL DEFAULT 0,
    trim_in_ms   INTEGER NOT NULL DEFAULT 0,
    trim_out_ms  INTEGER NOT NULL DEFAULT 0,
    rating       TEXT NOT NULL DEFAULT 'NONE',
    tp           TEXT NOT NULL DEFAULT 'None',
    status       TEXT NOT NULL DEFAULT 'processing',
    display_name TEXT NOT NULL DEFAULT '',
    virtual_folder TEXT NOT NULL DEFAULT '/',
    mezzanine_ok BOOLEAN NOT NULL DEFAULT 0,
    fps REAL NOT NULL DEFAULT 0.0,
    fps_num INTEGER NOT NULL DEFAULT 0,
    fps_den INTEGER NOT NULL DEFAULT 0,
    total_frames INTEGER NOT NULL DEFAULT 0,
    gop_frames INTEGER NOT NULL DEFAULT 0,
    keyframe_safe_start_ms INTEGER NOT NULL DEFAULT 0,
    warnings TEXT NOT NULL DEFAULT '[]',          -- JSON string[]
    keyframe_offsets_json TEXT NOT NULL DEFAULT '[]', -- JSON i64[]
    deleted_at TEXT DEFAULT NULL,
    original_virtual_folder TEXT DEFAULT NULL,
    parent_uuid TEXT DEFAULT NULL   -- the full-length asset a sub-clip was cut from
);
-- `ready` is a promise the asset can go to air now, so it may not be written
-- against a mezzanine that failed QC. Enforced for every writer, not just the
-- publish path, because the contradiction was reachable by hand.
CREATE TRIGGER IF NOT EXISTS trg_media_assets_ready_requires_mezzanine_insert
  BEFORE INSERT ON media_assets FOR EACH ROW
  WHEN NEW.status = 'ready' AND NEW.mezzanine_ok = 0
  BEGIN SELECT RAISE(ABORT, 'status ready requires mezzanine_ok'); END;
CREATE TRIGGER IF NOT EXISTS trg_media_assets_ready_requires_mezzanine_update
  BEFORE UPDATE ON media_assets FOR EACH ROW
  WHEN NEW.status = 'ready' AND NEW.mezzanine_ok = 0
  BEGIN SELECT RAISE(ABORT, 'status ready requires mezzanine_ok'); END;
CREATE TABLE IF NOT EXISTS registry_meta (   -- this registry's stable identity
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS virtual_folder_colors (
    virtual_folder TEXT PRIMARY KEY,
    color          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_media_assets_fingerprint ON media_assets(fingerprint);
```

- `warnings` / `keyframe_offsets_json` are JSON arrays stored as TEXT; `AssetResponse` unpacks them (`src/db.rs:55-56`).
- Status semantics:
  - `processing` — inserted before encode (`src/db.rs:273-290`); on crash **flipped to `error` at next startup** (`src/db.rs:247-257`).
  - `ready` — a successful encode that also **passed QC**. `mezzanine_ok` is
    always true here; the schema refuses any other combination.
  - `error` — an encode/probe failure (`mark_error`), **or** a mezzanine that
    encoded cleanly and then failed QC. The two are distinguishable: a QC
    failure has a real `duration_ms`, geometry, keyframes and a populated
    `warnings` array naming what it failed on, and its `current_path` points at
    a published mezzanine that is still on disk. A failed ingest has
    `duration_ms = 0` and a `current_path` that is still the source file.

    Earlier versions published a QC-failed mezzanine as `ready` with
    `mezzanine_ok=false`. The contract never defined that combination and its
    three readers each chose differently — PlayOut's v2 library mapping said
    `error`, its v1 and batch paths said `ready`, and this service's own dedupe
    read it as "not usable" and re-transcoded the source on every start. One
    asset was red in the library and green in the rundown at the same time.
  - `missing` — a `ready` asset whose mezzanine is no longer on disk. Set and
    cleared by a reconcile pass at startup and every 120 s, in both directions:
    a file that comes back (a remounted share) returns to `ready`. Counted on
    `/api/v2/diagnostics` as `metrics.missing_assets`. Alongside it,
    `metrics.unverified_keyframe_assets` counts `ready` assets published before
    T-7 whose keyframe list is still empty; they stay `ready` (W-5).

    Clients must treat `missing` as not airable. It exists because the registry
    could previously say `ready` about a file that was not there, and the first
    thing to notice was the client's pre-flight check at TAKE.
- Startup recovery (`src/db.rs:110-142`, driven from `src/service_handle.rs:165`): with `auto_retry_on_start=true`, rows in `error`/`processing` whose `current_path` (the stored source path on those states) still exists inside the watch folder are **purged** so the watcher re-queues the file; rows whose source no longer exists are purged; otherwise kept.
- Trim/rating/tp/rename/move/subclip/purge all key on `uuid`. Subclips copy
  parent metadata and share the parent's `current_path` file, and record the
  parent in `parent_uuid`.
- **Deduplication only ever considers full-length rows with a known source
  hash** (`parent_uuid IS NULL AND source_sha256 IS NOT NULL`), ordered
  `mezzanine_ok DESC, (status='ready') DESC, rowid DESC LIMIT 1`. A sub-clip
  carries its parent's fingerprint and path with a NULL `source_sha256`, so
  without the exclusion the dedupe read it as an unconfirmable legacy row and
  re-ingested the programme it was cut from.
- **Known-bad media is not re-encoded.** A QC verdict is reproducible: the
  pipeline probes a finished encode against its source under a fixed policy, so
  identical bytes under identical settings reach an identical verdict. Each
  failed row therefore stores a `qc_verdict_key` — a hash of the source SHA-256
  together with the encoding configuration and the validation policy — and a new
  ingest whose key matches is recorded as `Skipped` with the reason instead of
  being encoded again.

  This holds across two separate paths, which used to loop independently:

  - **a QC failure** (encoded cleanly, failed validation): caught by the dedupe
    before any work is done.
  - **an ingest failure** (ffmpeg or ffprobe refused the media), which the retry
    classifier judged `Permanent`: caught by the startup recovery sweep, which
    no longer purges such a row for retry. Previously it deleted the row, the
    watcher re-offered the file, and a full encode attempt was spent reaching
    the same conclusion on every restart.

  The key is what makes the skip safe to make permanent rather than a blacklist.
  It is re-examined whenever anything that could change the answer changes:

  | Change | Effect |
  |---|---|
  | Replace or re-copy the file | different source hash → judged afresh |
  | Change the encoding config or validation policy | no stored key matches → every failed asset gets another hearing |
  | Delete the asset | the verdict goes with it |
  | Nothing | skipped, with the reason on the job |

  A failure whose findings are **all** environmental (`keyframe_scan_failed` —
  ffprobe could not be run) is never treated as permanent, and neither is a
  failure with no recorded findings. A failure that never reached QC -- the
  source would not probe, or the output did not match it -- records one code
  in `warnings` beside its key, so it is recognised on re-ingest too:
  `output_duration_mismatch`, `output_missing_video`, `no_video_stream`,
  `no_audio_stream`, `unsupported_audio_channel_layout`,
  `audio_measurement_failed`, `unsupported_codec`, `source_unreadable`,
  `profile_disabled`, `source_probe_failed`, `output_validation_failed`,
  `ingest_failed_permanently`. Rows published before `qc_verdict_key`
  existed have no record of the settings that judged them, so a much narrower
  test applies to them (`duration_delta_exceeded` only) until a skip stamps the
  current key onto them.

  Held-back assets are counted on `/api/v2/diagnostics` as
  `metrics.permanently_failed_assets` (operator-cleared verdicts are not
  counted: they are no longer held back), and the startup log says how many were
  not queued and what to change to have them re-examined.
- Purge (`purge_asset_completely`, `src/db.rs:487-514`): deletes the row; deletes the physical file **only when no remaining row references the path** — subclips sharing the mezzanine are preserved.
- Folder color upsert: `ON CONFLICT(virtual_folder) DO UPDATE` (`src/db.rs:625-639`).

Validation rules at the API layer:
- `trim`: `trim_in_ms ≥ 0`; `trim_out_ms` ≤ 0 means "full duration"; `trim_out > trim_in`; `trim_out ≤ duration_ms` (`src/server.rs:716-776`).
- `rating`: `K, 8, 12, 16, 18` with optional `+`; also `NONE`/empty accepted (`src/db.rs:522-527`).
  A newly ingested asset is written as `NONE` (unrated): ingest cannot know a
  programme's suitability mark, so it does not assert one. PlayOut is where an
  operator sets it, via `PUT /api/assets/{uuid}/rating`. Subclips inherit the
  parent's rating unchanged.
- `virtual_folder`: starts with `/`, no `..`, no trailing `/` except root (`src/db.rs:557-571`).
- `display_name`: 1–255 chars (`src/server.rs:978-996`).
- subclip: same trim rules vs parent + non-empty name. If the parent is
  `mezzanine_ok` **and its parsed keyframe list is non-empty**, `trim_in_ms`
  must land within half a frame of a keyframe, else the warning
  `trim_in_not_keyframe_aligned`. A parent with no keyframes yields no warning:
  it knows nothing about alignment and must not pretend to.

  The IN point is **not** snapped. CasparCG's FFmpeg producer seeks to the
  preceding keyframe and decodes forward, so a non-keyframe IN is frame-accurate
  anyway; raising it would silently cut programme. The warning is advisory.

## 9b. Housekeeping: dismissing jobs and deleting assets

Four operations an operator reaches for, and what each one leaves behind:

| Operation | Endpoint | job record | registry row | media file |
|---|---|---|---|---|
| Dismiss a job | `DELETE /api/jobs/{id}` | **gone** | kept | kept |
| Clear finished jobs | `DELETE /api/jobs/finished?state=failed` | **gone** | kept | kept |
| Remove from library | `POST /api/assets/{uuid}/trash` | kept | recycle bin | kept |
| Delete permanently | `DELETE /api/assets/{uuid}/purge?delete_file=false` | kept | **gone** | kept |
| Delete permanently + media | `DELETE /api/assets/{uuid}/purge?delete_file=true` | kept | **gone** | **gone** |

- **Dismissing a job clears a record, never media.** It is refused with `409` for
  a job that is still pending or running — cancel it first, so an encoder is
  never left with nothing tracking it. Not behind `X-Confirm-Destructive`: it
  destroys nothing an operator could miss. Removal is broadcast as a
  `job_removed` SSE event carrying `{ "ids": [...] }`, so other clients drop the
  rows without refetching.
- **`delete_file` is per call.** Omitted, it keeps the historical behaviour, so
  existing callers are unaffected. `purge` stays behind
  `X-Confirm-Destructive` whatever the parameter says.
- **The reference count is not negotiable.** A media file that another row still
  plays — a sub-clip — is kept even under `delete_file=true`, and the response
  says so in `warnings` with `media_removed: false`. Reporting a deletion that
  did not happen would be worse than refusing.
- **`preserve_subclips_on_purge` never did anything.** It chose between two
  `PurgeMode` variants that evaluated to the identical rule. Sub-clips were
  always protected, by the reference count. The enum now means something
  (`KeepMedia` / `DeleteMediaIfUnreferenced`) and the setting is redundant.

### Overriding a skip

`POST /api/assets/{uuid}/clear-verdict` releases one asset from the
"known-bad media" rule in §9, so its source is examined again on the next
offer. It writes a sentinel rather than `NULL`, because a `NULL` key drops the
row into the *legacy* branch of the lookup — which matches on the source hash
alone and would have re-caught exactly the rows an operator is most likely to be
overruling. The override would have appeared to work and changed nothing.

`retry_suppressed` on the asset payload is the single source of truth for
"the service will skip this": it is true exactly when a live verdict is
recorded. A client must not infer it from `status` and `warnings` — neither
changes when a verdict is cleared.

## 10. Persistence boundaries (frozen)

- Jobs: in-memory only (`src/jobs.rs`). Asset rows: SQLite. Sidecar: `.<stem>_<uuid>.uuid.json` next to the mezzanine (`src/identity.rs:59-61`), written before `mark_ready` (`src/processor.rs:309-326`).
- Logs endpoint: in-memory 500-line ring (`src/service_handle.rs:53-60`).
- `config.toml`: plain TOML next to the executable (`src/config.rs:6-12`), created with defaults when absent (`src/config.rs:261-266`). `initialized: false` until wizard or first PUT.

## 11. Sidecar schema (`src/identity.rs:7-57`)

```json
{ "playoutvue_id": "…", "id": "…", "path": "D:/media/out/videos/clip_<uuid>.mp4",
  "duration_ms": 10000, "trim_in_ms": 0, "trim_out_ms": 10000,
  "fps_num": 25, "fps_den": 1, "mezzanine_ok": true,
  "filename": "clip_<uuid>.mp4", "filepath": "D:/media/out/videos/clip_<uuid>.mp4",
  "transcoded_at": "2026-08-12T10:00:00Z", "profile_used": "ProfileA",
  "original_source": { "path": "D:/media/in/clip.mov", "codec": "h264",
    "duration_secs": 10.0, "frame_count": 250, "width": 1920, "height": 1080,
    "fps": 25.0, "fps_num": 25, "fps_den": 1, "field_order": "progressive" },
  "output_media": { "duration_secs": 10.0, "frame_count": 250, "width": 1920,
    "height": 1080, "codec": "h264", "audio_codec": "aac",
    "audio_sample_rate": 48000, "audio_channels": 2, "fps_num": 25, "fps_den": 1 },
  "fps": 25.0, "total_frames": 250, "gop_frames": 50,
  "keyframe_safe_start_ms": 0, "warnings": [] }
```

## 12. Output naming (`src/processor.rs:375-404`, `src/identity.rs:144-157`)

- Layout: `<target_folder>/videos/<safe_stem>_<uuid>.mp4`.
- `safe_stem` = source file stem passed through `sanitize_filename`: ASCII alphanumerics, `-`, `_`, `.` kept; all other characters (incl. spaces and non-ASCII) become `_`; leading/trailing `_` trimmed; lowercased (`src/identity.rs:144-157`).
- UUID is v4, generated at job start (`src/processor.rs:90`). Collision avoidance is existence-check plus re-roll with a fresh UUID (up to 3 tries, then timestamp suffix) (`src/processor.rs:384-403`).

## 13. Out of scope for this document (future PRs)

Durable jobs, per-job cancellation, versioned `/api/v2` routes, event IDs/replay, loudness/audio policy, atomic output publication (`.tmp` → rename), schema versioning, and toolchain integrity — all deferred per the V2 roadmap; none may silently change the contracts above.