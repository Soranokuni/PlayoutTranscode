# PlayoutTranscode — client integration guide for PlayOut

**Audience:** whoever is changing the PlayOut (Tauri/Vue) client.
**Service version:** 1.0.0, PR #1 (`remediation/tier-2-and-3`) @ `be843ad`,
2026-09-18.
**Status of this document:** complete and current. It supersedes
`docs/audit-2026-09-15/PLAYOUT-CLIENT-CHANGES.md`, which was written
incrementally as each remediation step landed and is now only useful as history.

---

## 0. Read this first

A security and reliability remediation landed on the whole of PlayoutTranscode.
None of it was done in the PlayOut repository. This document tells you exactly
what to change and what happens if you do not.

> **Update, 2026-09-18 — a second change set has landed.** It was speed and
> UI/UX work on PlayoutTranscode, and almost none of it reaches you. Two items
> do, and both are new in this document:
>
> - **§8.7 — a newly ingested asset is now unrated (`NONE`), not `K`.** A
>   behaviour change, not a wire change; nothing you parse moves. It does make
>   one existing PlayOut bug matter a great deal more, and that bug loses
>   operator data today: **§7.2.1**.
> - **§4.1 — `GET /api/assets` now carries an `ETag`.** Entirely optional.
>
> Items 1-6 in the table below are unchanged and still outstanding.

> **Update, 2026-09-22 - the reliability handoff has been implemented.** This is
> the transcoder's answer to `playouttranscodehandoff.md` (T-1 through T-7). It
> is written up in full in **§13**. The short version for you:
>
> - **Nothing you parse changes shape.** No endpoint, field, or type is removed
>   or renamed.
> - **`keyframe_safe_start_ms` is now correct**, and every existing asset has
>   been re-scanned. It was one GOP too late on every asset this service ever
>   produced. You have already stopped applying it as a floor on the IN point
>   (F-2), which was the right call and stays right.
> - **`ready` now always means `mezzanine_ok = true`.** A QC-failed mezzanine is
>   `error`. This is what your v2 mapping already assumed, so your
>   `apply_strict_readiness` workaround becomes redundant rather than wrong -
>   keep it, it costs nothing and it is defence in depth.
> - **`missing` is now a status the server writes.** Your `IngestorStatus` union
>   already has the branch. See §13.4.

**The short version.** There are **two mandatory one-line changes**, both in
`src-tauri/src/ingestor_api.rs`. Everything else is optional, informational, or
a mapping table. The document is long because it explains *why*, not because
there is a lot of work.

Two facts that bound the scope, both verified against your source:

- PlayOut calls **twelve** endpoints. They are listed in §1. Anything not on
  that list is not your problem, however much of this document discusses it.
- Of the eight endpoints that now require a confirmation header, PlayOut calls
  **one** (`purge`).

### The whole change set, ranked

| # | Change | Effort | If you skip it |
|---|---|---|---|
| 1 | `X-Confirm-Destructive: yes` on purge | 1 line | Purge returns 428 and does nothing |
| 2 | `X-Api-Token` on every call | 1 line + a settings field | Everything except health returns 401 — **only** if an operator sets a token |
| 3 | Page `GET /api/assets` | ~20 lines | Library silently truncates at 1000 assets |
| 4 | Map four new `error_category` values | A match arm | A skipped duplicate is shown as a red failure |
| 5 | Handle the `skipped` and `resync` SSE events | ~6 lines | Stale job list after a dropped connection |
| 6 | Handle 503 from regenerate-sidecar | error branch | A confusing error message |
| 7 | Send the **whole** rating string, not just the age token (§7.2.1) | ~3 lines, 3 call sites | Content type and the advisory timeline are silently lost on every save — **already happening** |
| 8 | Show "unrated" in the library (§8.7) | UI | Nobody can see which new ingests still need classifying |
| 9 | Patch one asset after a mutation instead of refetching the library (§4.1) | ~10 lines | ~1 MB re-downloaded per trim/rating/rename |

Changes 1 and 2 are the mandatory ones. Change 3 becomes mandatory the day a
station's library passes 1000 assets. **Change 7 is a data-loss bug and is the
most urgent thing in this table** — it predates both change sets, but §8.7 turns
it from rare into routine.

---

## 1. The endpoints PlayOut actually calls

From `src-tauri/src/ingestor_api.rs`:

| Endpoint | Method | Changed? |
|---|---|---|
| `/api/health` | GET | No. Still cheap, still exempt from auth |
| `/api/assets` | GET | **Yes — now paginated (§4)**; optional `ETag` (§4.1) |
| `/api/assets/{uuid}` | GET | No; optional `ETag` (§4.1) |
| `/api/assets/batch` | POST | No |
| `/api/assets/{uuid}/rating` | PUT | Bounded at 4 KiB (§7.2) |
| `/api/assets/{uuid}/tp` | PUT | Grammar-checked (§7.1) |
| `/api/assets/{uuid}/trim` | PUT | No |
| `/api/assets/{uuid}/subclip` | POST | No |
| `/api/assets/{uuid}/rename` | PUT | No |
| `/api/assets/{uuid}/move` | PUT | No |
| `/api/assets/{uuid}/purge` | DELETE | **Yes — needs a header (§2)** |
| `/api/folders/colors` | PUT | Allow-listed (§7.3) |

PlayOut does **not** call `/api/service/*`, `/api/jobs/*`, `/api/config`,
`/api/events`, `/api/db/*`, or any folder trash/restore/purge route. Those are
the web UI's. If you later add any of them, §8 is where their contracts are
written down.

---

## 2. Mandatory: the confirmation header on purge

**One line.** In `purge_ingestor_asset`:

```rust
let response_res = client
    .delete(&url)
    .header("X-Confirm-Destructive", "yes")   // <-- add this
    .send()
    .await;
```

### Why

Destructive routes now require `X-Confirm-Destructive: yes` and otherwise return
`428 Precondition Required` with `{"error":"confirmation_required"}`. The value
is matched case-insensitively with surrounding whitespace ignored; any other
value (including `no`) does not arm the operation.

The reason is not that anyone distrusts PlayOut. It is that an unauthenticated
`DELETE /api/assets/{uuid}/purge` was reachable from a malicious web page via a
simple form post, and a header that a cross-origin form cannot set is what
closes that. PlayOut already prompts the operator natively before a purge, so
the second factor costs you nothing.

### The full list of gated routes, for reference

`DELETE /api/assets/{uuid}/purge` (**yours**), `DELETE /api/folders/purge`,
`DELETE /api/recycle-bin/purge`, `POST /api/recycle-bin/auto-purge`,
`POST /api/folders/trash`, `POST /api/jobs/retry-failed`, `PUT /api/config`,
`POST /api/service/stop`. Both the `/api/...` and `/api/v2/...` forms are gated.

Reads and reversible operations — restore, rename, move, trim, subclip, rating,
tp — are **not** gated. Only purge affects you.

### Also worth knowing

Every request that changes something is written to
`<data_dir>\logs\audit.log.<date>` with the method, path, **caller address**,
resulting status and the values that were set (`detail`). `client` is the
`X-Aether-Client` header, when there is one:

```json
{"timestamp":"2026-09-16T18:21:41.252824Z","level":"WARN",
 "fields":{"message":"destructive operation","op":"DELETE",
 "path":"/api/recycle-bin/purge","remote_addr":"127.0.0.1:58051","status":200,
 "client":"","detail":""},
 "target":"audit"}
```

"Who emptied the recycle bin?" now has an answer, and if several clients share
one service the address in that line is PlayOut's.

---

## 3. Mandatory: the API token

**One line on the shared client, plus a settings field.**

```rust
fn build_client() -> Result<reqwest::Client, String> { ... }   // unchanged

// At each call site, or better: a helper that every request goes through.
req = req.header("X-Api-Token", &token);
// `req.bearer_auth(&token)` is accepted too. Pick one.
```

Add `settings.ingestorApiToken: String` (default empty) to the settings model
and a field for it in the ingest settings UI. **Treat it as a secret:** mask it,
and never write it to the diagnostics log — note that several of your error
paths currently log the response body verbatim, which is fine because no error
body carries the token, but do not start logging request headers.

### When it matters

`server.api_token` in `config.toml` is empty by default, and while it is empty
the service behaves exactly as it does today. An operator generates one with:

```
PlayoutTranscode gen-token
```

The moment they do, every `/api/**` call without the token returns
`401 {"error":"unauthorized"}`.

They are *forced* to set one if they move the service off loopback:
a `bind_address` that is not loopback is **refused at startup** unless a token of
at least 32 characters is configured: the process exits before it opens the registry or a port, so a
client sees "connection refused", not an error response. That rule exists because the pre-remediation default bound
`0.0.0.0` with no authentication of any kind, which exposed purge and config
writes to the whole LAN.

### Exempt from the token

| Endpoint | Why |
|---|---|
| `GET /api/health` | Your 5 s liveness poll must work before configuration |
| `GET /api/v2/health` | same |
| `POST /api/v2/pair` | It gives the key: the code that somebody typed opens it |

### Or a key of its own (4.0.0)

`X-Api-Token` also takes a key (`ak_…`) that an operator made for this one Aether, with the role `aether`. It does all
that this document describes. Nothing changes in the client. It can be taken back alone, and then every call gets the
401 of a wrong token. `GET /api/v2/session` says which role a key has. See `V2-0-CONTRACT.md` §6m.

### From another computer: pairing (4.0.0)

The operator opens the encrypted port (`V2-0-CONTRACT.md` §6n), the page shows a code, and somebody types it into Aether.
Aether then has a key of its own, and knows the service by the fingerprint of its certificate. The steps, and numbers
to test them with, are in §6o. Three things matter most:

- Compare the fingerprint of the connection, not a name, an address or a date.
- Send nothing before the first four letters of the code fit that fingerprint, and never send the code.
- Whether Aether sees the media folder of this service is a question of its own: `POST /api/v2/media-root/check`, §6p.

Without any of this Aether works on the same computer as before.

### Refusals that are not about the token

| Status | `error` | Meaning | What the operator does |
|---|---|---|---|
| 403 | `role_not_allowed` | The key is good, but its role (`role`) does not allow this; `needs` is the one that does. | Give Aether a key with the role `aether` |
| 403 | `client_header_required` | A browser sent a change without `X-Aether-Client`. Only requests that carry `Origin` or `Sec-Fetch-Site` are asked, so a native client never sees this. | Reload the web UI |
| 421 | `misdirected_request` | The service does not answer to the host name in the URL. `message` says how to fix it. | Use the IP address, or add the name to `server.allowed_hosts` |
| 429 | `too_many_failed_attempts` | More than 30 wrong tokens from this address in a minute. `Retry-After` says how long it lasts. The right token is accepted at any time, so do not wait before trying a corrected one. | Correct the token |

**Not in the URL.** `?token=` is read only on `/api/events` and `/api/v2/events`,
because a browser's `EventSource` cannot set headers. On every other route it is
ignored and the call returns 401. The service logs request paths without their
query string, at every log level.

Static files (the bundled web UI) are also exempt. Sending the token to health
is harmless.

**Check order:** authentication runs before confirmation. A purge with the
confirmation header but no valid token returns 401, not 428, and does not
execute.

---

## 4. `GET /api/assets` is now paginated

This is the change most likely to bite silently.

### What changed

```
GET /api/assets?limit=1000&offset=0&fields=full
```

| | Before | Now |
|---|---|---|
| Rows returned | all of them | `limit`, default **1000**, max **5000** |
| `keyframe_offsets` | full array on every row | `[]` unless `?fields=full` |
| Total count | — | `X-Total-Count` response header |
| Applied paging | — | `X-Limit`, `X-Offset` response headers |

The body is still a bare JSON array and every field is still present, so
`serde_json::from_str::<Vec<AssetResponse>>(&body)` keeps working unchanged.
That is precisely the danger: **your current code will parse a 1000-row response
happily and show the operator a library missing everything after it.**

### Why

The listing fetched every live row and serialised all of it, including
`keyframe_offsets` — 400 offsets for a half-hour programme at a 4 s GOP, tens of
kilobytes per row. A library of a few thousand produced a response larger than
PlayOut's own 16 MiB cap, so the client failed to load the library it was
pointed at, and the failure looked like a network error rather than a size one.

### What to do

Page in `list_ingestor_assets`. Sketch:

```rust
const PAGE: usize = 1000;
let mut all: Vec<AssetResponse> = Vec::new();
let mut offset = 0usize;

loop {
    let url = format!("{}/api/assets?limit={}&offset={}", base_url, PAGE, offset);
    let response = client.get(&url).send().await.map_err(...)?;

    // A pre-T2-7 service sends no X-Total-Count and no limit: the first
    // response is already the whole library.
    let has_paging = response.headers().contains_key("X-Total-Count");

    let body = response.text().await.map_err(...)?;
    let batch: Vec<AssetResponse> = serde_json::from_str(&body).map_err(...)?;
    let n = batch.len();
    all.extend(batch);

    if !has_paging || n < PAGE { break; }
    offset += n;
}
```

Two details worth keeping:

- **Bound the loop.** A server that keeps reporting a total it never delivers
  should not spin forever. Cap it at, say, 100 iterations.
- **Do not send `?fields=full` on the listing.** That reinstates the response
  size this change exists to remove. Keyframe offsets belong on the per-asset
  hydration path, which already has them (below).

### What did *not* change

`GET /api/assets/{uuid}` and `POST /api/assets/batch` still return the **full**
`keyframe_offsets` array. That is deliberate: those are the calls PlayOut's
per-asset hydration uses to trim against keyframe boundaries, and breaking them
would break trimming. If your client currently reads `keyframe_offsets` off the
list response, move that read to the resolve response — it is the correct place
for it regardless of this change.

Ordering is by `uuid` and is stable across requests, so a concurrent ingest
cannot shuffle a row you have already seen onto the next page.

Out-of-range and unparseable values clamp rather than erroring: `?limit=0`
becomes 1, `?limit=999999` becomes 5000, `?limit=abc` becomes the default. A
request always returns data.

### 4.1 Optional: `ETag` and `If-None-Match`

`GET /api/assets` and `GET /api/assets/{uuid}` now send a weak `ETag` and
`Cache-Control: no-cache`. **Nothing is required of a client.** Ignore the
header and you get the same 200 and the same body as before.

If you do use it: keep the last `ETag` per request URL, send it back as
`If-None-Match`, and on `304 Not Modified` reuse the page you already have. The
304 carries no body but does carry `X-Total-Count`, `X-Limit` and `X-Offset`,
so paging still works from a cached page.

The validator is derived from the response body itself, so it changes exactly
when the bytes change -- a rating, trim, rename, move, trash or a finished
ingest all produce a new one. A different `limit`/`offset`/`status`/`fields`
combination is a different resource with its own validator; do not share one
across URLs.

This is worth wiring up where PlayOut force-refetches the whole library after
every single-asset mutation (`MediaLibrary.vue`, after trim/rating/rename/move).
Better still, patch that one asset from `GET /api/assets/{uuid}` and leave the
library listing alone.

---

## 5. Job records and `error_category`

PlayOut does not currently read `/api/jobs`, so this section is only relevant if
you surface ingest status. Skip to §6 if you do not.

### 5.1 A retry reuses the job id

`POST /api/jobs/{id}/retry` used to mark the old record re-queued and then
create a **brand-new** job for the same file. The old record stayed `Pending`
forever, so every retry permanently added a phantom pending job to the list and
to `/api/stats`.

The retry now reuses the same record: the `id` you retried is the `id` that
runs, and `created_at` is preserved. Two consequences:

- If anything keys off "a retry produces a new job id", it now sees the same id
  transition `Pending → Processing → …` again.
- **Pending counts will drop on upgrade** for any installation that has been
  retrying. That is phantom work disappearing, not lost work.

### 5.2 The `error_category` values to map

Four of these are new. Map them to operator-facing wording:

| `error_category` | Meaning | Suggested wording |
|---|---|---|
| `source_missing_on_recovery` | Job was pending across a restart; source file is gone | "Source file no longer available" |
| `fingerprint_failure` | Source could not be read | "Could not read the source file" |
| `path_outside_watch_folder` | Input resolved outside the watch folder | "File is not in the watch folder" |
| `db_insert_failed` | Registry entry could not be created; nothing was transcoded | "Could not register the file — check the service log" |
| `db_mark_ready_failed` | Encoded successfully, registry would not record it; **the mezzanine is in `<target>\quarantine\`** | "Transcode finished but could not be saved — see quarantine" |
| `sidecar_write_failed` | Encoded successfully, sidecar could not be written; also quarantined | as above |
| `io_disk_full` | Not enough free space | "Not enough disk space" |
| `probe_failure` | ffprobe could not read the stream layout | "Could not probe the file" |
| `audio_measurement_failure` | The loudness pass did not complete | "Audio measurement failed" |
| `profile_disabled` | The profile this file maps to is turned off | "Profile disabled in configuration" |
| `validation_failure` | The encode finished but failed output QC | "Failed quality checks" |
| `transcode_failure` | FFmpeg exited with an error | "Encode failed" |
| `publish_failure` | The encoded file could not be moved into the target folder | "Could not publish the encoded file" |
| `retryable_error` | Transient; the job will be attempted again | "Retrying" |
| `cancelled` | An operator cancelled the job; nothing was published | "Cancelled" |
| `held_after_cancel` | Phase `skipped` (state `Completed`). The file was offered again after an operator cancelled it, so it was **not** ingested; `POST /api/jobs/{id}/retry` ingests it. Asked once per cancel: later offers of the unchanged file create no record | "Cancelled earlier — retry to ingest" |
| `in_recycle_bin` | Phase `skipped` (state `Completed`), `uuid` = the clip in the recycle bin. Its source is still in the watch folder, so a start offered it again, and it was **not** ingested. `POST /api/jobs/{id}/retry` ingests it, and so does a new copy in the folder, if Windows gave it a new creation date (a copy over the old file keeps the old one). A restart does not say it again while this job is listed | "In the recycle bin — restore it, or retry to ingest" |
| `source_replaced` | The same for a source whose clip plays another file now (`V2-0-CONTRACT.md` §6l) and whose old file is not in the recycle bin any more. `uuid` = that clip | "Replaced — retry to ingest it as a new clip" |
| `duplicate_skipped` | **Legacy — see 5.3.** No longer produced | — |

The web UI renders this same table from `web-ui/src/lib/errorCategories.ts`.
If a category is added on the server, update both in the same commit; an
unknown token falls back to being shown raw in both places.

The three `db_*` / `sidecar_*` categories mean an encoded file exists in
`<target>\quarantine\` that nothing references. An operator needs to know that,
because the work was done and only the bookkeeping failed.

> **If you have ever seen `path_outside_watch_folder` for a file that was
> plainly inside the watch folder, that was a bug and it is fixed.** The
> containment check compared the input path against the watch root, and a file
> deleted between the watcher offering it and the worker picking it up could not
> be resolved to the same spelling — so it was reported as a path-traversal
> attempt rather than a missing source. It only misfired where the environment's
> spelling of a directory differs from its canonical one (8.3 short names,
> junctions, mapped drives), which is why it survived so long. Those cases now
> correctly report `fingerprint_failure`. If you special-cased or suppressed
> `path_outside_watch_folder`, you can stop.

### 5.3 A duplicate is no longer reported as a failure

An earlier step reported a skipped duplicate as `state: "Failed"` with
`error_category: "duplicate_skipped"`, because the job phase machine had no
non-error terminal state reachable from a queued job. **That is fixed.** There
is now a `Skipped` phase:

```json
{ "state": "Completed", "phase": "skipped",
  "uuid": "<the asset that already holds this content>",
  "error": "Skipped: an identical asset is already ingested" }
```

`state` is `Completed`, so a client reading only `state` sees a job that
finished — the v1 wire contract is unchanged. `phase` is `"skipped"` if you want
to distinguish it, and `uuid` points at the existing asset so you can link
straight to it.

If you already special-cased `duplicate_skipped` on the strength of the earlier
document: you can remove it, or leave it, but `phase == "skipped"` is the right
check now.

### 5.4 Startup can move a Pending job to Failed

A job left `Pending` whose source file no longer exists is now failed at startup
with `source_missing_on_recovery`. Previously those sat `Pending` forever.

---

## 6. SSE events

Only relevant if PlayOut subscribes to `/api/events`. It currently does not.

Two new event types. **An unknown SSE event must be a no-op** in any client — if
yours is not, fix that first, because more will be added.

### `resync`

```
event: resync
data: {"dropped": 37}
```

Emitted when your subscriber fell behind and the server dropped messages for it
— a throttled background tab, a laptop that slept. Previously those events were
lost silently and the client went on displaying a stale job list forever with no
way to know.

**Handle it by refetching, not by ignoring it.** Applying further deltas to a
baseline you know is wrong is worse than a full refresh.

### `connected`

```
event: connected
data: {"server_time":"2026-09-18T09:14:02.881Z","version":"1.0.0"}
```

Now guaranteed to be the **first** event on every stream. Use it to
(re)synchronise after the connection is established; `server_time` distinguishes
a fresh connection from a replayed one.

### `skipped`

New terminal event for a confirmed duplicate (§5.3), carrying the uuid of the
asset that already holds the content. Treat it like `completed`.

### `job_update` (extended)

Now sent on **every** job push, phase transition and cancel request — before,
only once per job, at Probing. The documented `{ "id", "stage" }` fields are
unchanged; `phase`, `state` and the full `job` record (the same shape as
`GET /api/jobs`) are added, so a client can apply it without refetching.

```
event: job_update
data: {"id":"…","stage":"Cancel requested","phase":"cancel_requested","state":"Processing","job":{…}}
```

### `assets_changed`

```
event: assets_changed
data: {"uuid":"0b7e3c1a-5d2f-4e8b-9a61-3c4d5e6f7a8b"}
```

Sent after any successful asset, folder or recycle-bin mutation over the API
(trim, rating, tp, rename, move, sub-clip, trash, restore, purge, batch,
clear-verdict, regenerate-sidecar). `uuid` names the one asset that changed, or
is `null` for an operation that can touch many (folders, batch, recycle bin) —
refetch the list then. A refused request (4xx/5xx) is not announced.

### Unchanged

`progress` still arrives at the same 250 ms throttle with the same fields, plus
an additive `current_frame`.
`completed` and `failed` are unchanged. What changed internally is only how
often the *database* is written, which you never see; `GET /api/jobs` still
serves the live in-memory record.

---

## 7. Input validation you may already be hitting

### 7.1 `tp` — answered, no action needed

Earlier documents asked what values `tp` takes. **We read your code and the
answer is in `src/stores/mediaLibrary.ts`:**

```ts
tp: tp ? 'TP' : 'None'
```

uppercased to `"TP"` / `"NONE"` by `update_ingestor_tp`. So it is a two-value
enumeration, maximum 4 characters, ASCII only.

The server currently enforces:

```
^[A-Za-z0-9 _\-|:\[\]{}",.]{0,512}$
```

Both your values pass comfortably. Nothing to do.

> If you ever want `tp` to carry Greek or free text, **tell us before you ship
> it** — the current grammar rejects non-ASCII and the call would fail with
> `422 {"error":"invalid tp"}`. We would rather tighten this to a strict
> `TP|NONE` allow-list, which is safer still; say so if that is acceptable.

### 7.2 `rating` is bounded

`PUT /api/assets/{uuid}/rating` caps the whole value at 4 KiB and rejects
control characters. The broadcast-metadata tail after the first `|` is still
free text, **except** that a tail beginning with `[` or `{` must be valid JSON.
PlayOut already sends JSON there, so this should be a no-op.

### 7.2.1 PlayOut is not actually sending that tail — and is losing data

**This is a bug in PlayOut, it is live today, and it loses operator work.** We
found it while checking what §8.7 would affect. It is not caused by anything on
the server side; the server stores faithfully whatever it is given.

> **On the line numbers below.** They come from the copy of PlayOut we hold for
> reference, which is **older than your tree** — it still builds a `reqwest`
> client per call and has no pagination in `list_ingestor_assets`, both of which
> we understand you have since fixed. Grep for the symbol names rather than
> trusting the line numbers, and confirm the bug is still present before
> changing anything. If it is already fixed on your side, tell us and we will
> strike this section.

The rating column holds four `|`-separated fields:

```
age | TP or NONE | CONTENT TYPE | [advisory timeline JSON]
16|NONE|MOVIE|[{"start":0,"end":120000,"text":"ΠΕΡΙΕΧΕΙ ΣΚΗΝΕΣ ΒΙΑΣ"}]
```

`serializeBroadcastRating` builds exactly that string, and
`parseBroadcastRating` reads it back. But **no call site ever sends it.** All
three rating writers build the full string and then hand the Tauri command only
the bare age token:

| Call site | Sends |
|---|---|
| `src/stores/mediaLibrary.ts:582` (`updateAssetMetadata`) | `rating: age` |
| `src/stores/rundown.ts:1587` (`updateItemMetadata`) | `rating: age` |
| `src/components/MediaInspector.vue:79` (`pushRatingToIngestor`) | `rating: rating.toUpperCase()` |

`mediaLibrary.ts` is the clearest case. It computes

```ts
const serialized = serializeBroadcastRating({ ageRating: age, tpFlag: tp, contentType: content, timeline });
```

then sends `rating: age` to the server (line 582) and writes `serialized` into
the **local** store (line 601). So the two disagree immediately: locally the
asset is `16|NONE|MOVIE|[…]`, on the server it is `16`. The next
`fetchAssets({ force: true })` — which runs after *every* mutation — overwrites
local state with the server's value, and the content type and the advisory
timeline are gone.

The TP flag survives, but only by accident: it is pushed separately through
`update_ingestor_tp` to its own column. Content type and timeline exist
**only** in the rating tail, so they have nowhere else to survive.

**The fix, in all three places:** send the serialised string.

```ts
await invoke('update_ingestor_rating', {
    uuid,
    rating: serializeBroadcastRating({ ageRating: age, tpFlag: tp, contentType: content, timeline }),
    apiBaseUrlOverride: null,
});
```

`MediaInspector.pushRatingToIngestor` needs the same treatment: read the current
metadata with `parseBroadcastRating(asset.rating)`, replace the age, re-serialise.
Changing an age rating must not clear a compliance banner.

Two things to check while you are in there:

- **`update_ingestor_rating` uppercases the whole value** (`ingestor_api.rs:314`,
  `rating.to_ascii_uppercase()`). That is harmless for `16|NONE|MOVIE|[]` but it
  will uppercase the JSON tail too — including Greek advisory text, which
  `to_ascii_uppercase` leaves alone, but also any lowercase JSON keys you add
  later. Uppercase the age token only.
- **The server accepts all of this.** The whole value is capped at 4 KiB, control
  characters are rejected, and a tail starting with `[` or `{` must be valid
  JSON — which `JSON.stringify` guarantees. Nothing here needs a server change.

### 7.3 `folder_color` is an allow-list

`PUT /api/folders/colors` accepts `#rrggbb` or one of: `default`, `red`,
`orange`, `yellow`, `green`, `teal`, `blue`, `purple`, `pink`, `grey`, `gray`.
Anything else is 422. This closed a CSS-injection path in the DB viewer.

### 7.4 Ids are validated server-side

Every `{uuid}`/`{id}` path segment, and every element of the
`POST /api/assets/batch` body, must be a canonical hyphenated UUID. Anything
else returns `422 {"error":"invalid asset id"}`. This is the server-side
guarantee behind your client-side validation.

### 7.5 `folder_path` is validated and `LIKE`-escaped

`/%` returns 422 instead of matching the entire library.

### 7.6 Media roots cannot be system or profile directories

Not a PlayOut concern today — you do not call `PUT /api/config` — but if you
ever add an ingest-settings screen that writes the watch or target folder, know
that `C:\`, `C:\Users`, `C:\Users\<name>`, `C:\Windows`, `C:\Program Files`,
`%ProgramData%` and the service's own data directory are all refused with 422.
A folder *inside* a profile (`C:\Users\op\Media\Ingest`) is fine — that is
where most people keep media.

The reason is blunt: `clean_source_after_success` deletes sources after a
successful encode, so a watch folder pointed at a profile container was a
remote-driven mass-deletion primitive (F-03).

---

## 8. Behaviour changes that are not new endpoints

### 8.1 `restore` with an invalid folder is now 422

`POST /api/assets/{uuid}/restore` with an invalid `target_folder` returns **422**
instead of silently restoring the asset to `/`. If you relied on the silent
fallback, handle the 422 — but sending a valid folder path is the correct fix.

### 8.2 Purging a non-ready asset retains the file

Purging an asset whose status is not `ready` deletes the registry row but
**keeps the file on disk**, with a warning in the result. For a `processing` or
`error` row the stored path is still the *source* file in the watch folder, and
deleting it was a real data-loss path. If you showed "media removed" based on
the row disappearing, read `media_removed` from the response instead.

### 8.3 Error bodies no longer contain paths

No response body carries a filesystem path or an OS error string. Sidecar
failures return `mezzanine_missing` / `probe_unavailable` /
`sidecar_write_failed`, config-save failures return `config_save_failed`, and
the SPA 404 is a bare message. Details go to the service log only.

This matters to you because several of your error paths embed the response body
into a user-visible string. Those strings are now short codes rather than
sentences — map them if you surface them.

### 8.4 `regenerate-sidecar` can return 503

`POST /api/assets/{uuid}/regenerate-sidecar` now **re-probes the mezzanine**
rather than reconstructing the sidecar from the registry row. The old code
hard-coded `1920x1080`, `h264`, `aac`, `48000 Hz`, stereo, progressive for every
asset it rebuilt — correct for a 1080p25 stereo mezzanine, confidently wrong for
a legacy SD asset, a 720p promo or a 5.1 feature, and indistinguishable from a
real sidecar downstream.

| Status | Body | Meaning |
|---|---|---|
| 200 | `{"ok":true,"uuid":"…"}` | Rebuilt from a fresh probe |
| 404 | `{"error":"mezzanine_missing"}` | The media file is gone |
| **503** | `{"error":"probe_unavailable"}` | **New.** ffprobe is unavailable or could not read the file |
| 500 | `{"error":"sidecar_write_failed"}` | Could not write the file |

On 503 **nothing was written.** Say "could not read the media file — check that
FFmpeg is installed on the ingest host" and offer a retry. The service
deliberately refuses to write a plausible-but-wrong sidecar; a missing sidecar
is recoverable, a wrong one is not.

### 8.5 Two distinct programmes are no longer deduplicated

Dedup used to key on a sampled hash: file size plus the first, middle and last
64 KiB. Two distinct programmes cut from the same master — same size, same
leader, same tail — collide under that, and the second was silently dropped. In
a broadcast library, promos and versioned cuts are produced exactly that way.

A duplicate now requires a **full SHA-256 match** as well. If a station has been
quietly losing versioned cuts, they will start ingesting correctly. Nothing to
do on your side; expect asset counts to go *up* slightly on some libraries.

### 8.6 Re-ingest no longer destroys subclips

A subclip carries its **parent's** fingerprint, and re-ingesting a programme
used to run `DELETE FROM media_assets WHERE fingerprint = ?` — destroying every
subclip cut from it, with their ratings, virtual folders and compliance
metadata. None of that is recoverable from the source file.

Subclips are now never touched by a re-ingest, and a `ready` parent whose
mezzanine has vanished is demoted to `error` rather than deleted, so its
metadata survives. Nothing to do on your side.

### 8.7 A newly ingested asset is unrated, not `K`

**What changed.** Ingest used to write `rating: "K"` on every newly transcoded
file, because the database column defaulted to `'K'` and the insert did not name
it. Ingest has no way to know a programme's NCRTV suitability mark, so it was
asserting one it had no basis for: every file arrived in PlayOut already
claiming it was suitable for all audiences, and somebody had to notice and
correct it. Ingest now writes `NONE`.

**Nothing you parse moves.**

- `NONE` was already in the server's accepted set for this field, alongside
  `K`, `8`, `12`, `16`, `18`, an optional `+`, and the empty string.
  `PUT /api/assets/{uuid}/rating` accepts and rejects exactly what it did before.
- `mapApiRatingToCompliance` lowercases and tests membership in
  `['k','8','12','16','18']`, so `"NONE"` already falls through to `'none'` —
  the value PlayOut uses for "unrated".
- `applyComplianceForItem` plays no badge for `'none'`, so an unrated item has
  no on-screen mark. That is the correct output for a file nobody has
  classified.

**Existing rows are untouched.** Everything already ingested keeps the rating it
has, including the `K` it was given automatically. Expect a mixed library for a
long time. Subclips still inherit their parent's rating.

**What this asks of PlayOut.**

1. **Fix §7.2.1 first.** Operators are about to set ratings far more often than
   before, because files no longer arrive pre-rated. Every one of those saves
   currently discards the content type and the advisory timeline.

2. **Make "unrated" visible, not merely absent.** A `'none'` asset renders as
   nothing almost everywhere in the UI. While the default was `K`, "no badge"
   effectively never occurred; it is now the normal state of every fresh ingest.
   An explicit "Unrated" chip in `MediaLibrary`, and a filter for it, turns
   "nobody has classified this yet" into something an operator can see and work
   through — rather than something they discover at transmission.

3. **Consider a pre-transmission check.** `ageRating === 'none'` is now a
   meaningful signal: *nobody has classified this item*, as distinct from
   *somebody decided it is K*. That distinction did not previously exist. If
   anything in PlayOut gates or warns before air, this is worth surfacing there.

**No migration is needed or wanted.** If you want a particular import to carry
`K`, set it explicitly through `PUT /api/assets/{uuid}/rating`; the server has
no opinion about which mark is correct, only that ingest should not invent one.

---

## 9. Deployment: what changed under the operator's feet

No client code, but this is what support calls will be about.

### 9.1 It is a real Windows service now

The documented production deployment did not work. The installer registered
`PlayoutTranscode run`, which is a console program: the Service Control Manager
waited for a status report that never arrived and failed the start with **error
1053** after 30 seconds. The only way to keep ingest running was to leave
someone logged in with a console window open, and a logoff killed it.

The installer now registers a real SCM entry point (`service-run`) running as
`NT AUTHORITY\LocalService`, with auto-restart on crash. A stop drains in-flight
HTTP requests, stops the watcher, kills any running FFmpeg child, flushes the
job persister and closes the database before reporting `STOPPED`.

**For PlayOut:** the ingest service is now expected to be up whether or not
anyone is logged in. If your status light was red after a server reboot until
someone logged in and started the app, that should stop happening.

> Verified end to end on a real host via `scripts\verify-service.ps1`: the SCM
> reports `RUNNING`, `/api/health` answers 200 under the SCM, `sc stop` reaches
> `STOPPED`, no process survives, and `LocalService` writes its registry.

### 9.2 Everything mutable moved to a data directory

`LocalService` cannot write under `Program Files`, so `config.toml`,
`media_assets.db`, `logs\`, `backups\` and any downloaded FFmpeg moved to a
**data directory**, resolved at startup as:

| Order | Source | Result |
|---|---|---|
| 1 | `--data-dir <PATH>` | that path |
| 2 | `PLAYOUT_TRANSCODE_DATA` | that path |
| 3 | exe under a `Program Files` tree | `%ProgramData%\PlayoutTranscode` |
| 4 | anything else | next to the exe (portable/dev builds, unchanged) |

> **Upgrade note for operators:** on an installed build, a `config.toml`
> previously edited next to the executable is **no longer read**. It must be
> moved to `%ProgramData%\PlayoutTranscode\config.toml`. Nothing migrates it
> automatically — silently moving an operator's file is worse than a loud
> default — so this belongs in the release notes.

`GET /api/diagnostics` gained `system.data_dir`. If you have a diagnostics
panel, showing it saves a support round-trip.

### 9.3 One instance per data directory

The service holds a lock file, `playout-transcode.lock`, in its data
directory for as long as it runs, and a second one refuses to start:

```
another PlayoutTranscode instance (pid 1234) is already using this data
directory; its lock is C:\ProgramData\PlayoutTranscode\playout-transcode.lock.
Stop that instance, or start this one with a different --data-dir.
```

Two processes on one data directory meant two watchers on one folder and two
writers on one registry, and the symptom was a stream of unexplained ingest
failures with no obvious cause. The way operators reached it was starting the
portable build while the Windows service was already running — which, now that
the service actually works, is *easier* to do by accident.

Two installs with **separate** data directories are unaffected. A lock left by a
crash or a power cut is taken over by the next start, with a warning; nobody
has to delete a file by hand. Windows holds the lock and lets go of it with the
process. The process id in the file is only there to be read. (In 1.0.0 it
decided: when Windows had given that number to another program, the service did
not start until the file was deleted.)

### 9.4 There are real logs now

A headless install used to discard every log line. Four sinks:

| Sink | Format | Contents |
|---|---|---|
| stdout | pretty | everything at `logging.level` (interactive runs only) |
| `<data_dir>\logs\transcode.log.<date>` | JSON, daily rotation | everything at `logging.level` |
| `<data_dir>\logs\audit.log.<date>` | JSON, daily rotation | every change made through the API |
| the web UI log panel | plain text | `WARN` and `ERROR`, destructive operations included |

`logging.retain_days` (default 14) prunes at startup. Panics are captured with
their location and backtrace, so a worker thread dying no longer leaves an empty
log.

**Consequence for you:** the web UI log panel now shows service-wide
`WARN`/`ERROR`, not just a handful of hand-written lines. An operator looking at
it will see failures PlayOut reported as generic errors, which may change what
they report to you.

### 9.5 The registry is backed up

`VACUUM INTO <data_dir>\backups\media_assets-<date>.db` runs daily, keeping 7.
It is the playout source of truth — every uuid, virtual folder, rating, trim
window and compliance flag an operator has ever set, none of it reconstructible
from the media files.

`POST /api/db/backup` takes one on demand (token required, no confirmation
header). `GET /api/db/overview` lists them.

### 9.6 A green status light does not prove ingest is running

Worth knowing because it is a support call PlayOut fields, not the service.

`/api/health` answers 200 as soon as the HTTP server is up. That is deliberate —
it is how PlayOut's status light works before anything is configured — but it
means a **green light only says the service is reachable**, not that the
processing loop is running. The two are separate, and
`GET /api/service/status` is what distinguishes them:

```json
{ "running": true, "state": "running", "generation": 1, "restart_required": false, "start_error": null, "waiting_for_folder": false }
```

From 4.0.0, `start_error` says why the ingest is not running although it was asked to (for example a
folder inside the program's own folder), with what to change, and `ingest_error` in `/api/health` is
not `null` at the same time. Both are additive.

`waiting_for_folder` (additive) is true while the only thing missing is the watch or the target
folder, as after a power cut when the NAS comes up later than the PC. `state` is `stopped` and
`start_error` names the folder; the service looks again every 5 to 30 seconds and starts by itself.
`POST /api/service/start` in that situation answers `409` with the same reason and keeps looking;
`POST /api/service/stop` ends the wait. A target folder that does not answer no longer keeps the
whole service from starting.

This mattered because of a bug now fixed: a `config.toml` missing an optional
section (`[server]` or `[encoding]`) failed validation, and the auto-start path
only runs when validation succeeds — and reported the failure to the web UI's
log panel rather than the service log. So the service started, answered health,
showed green, and silently ingested nothing, with nothing in the log to explain
it. Any partial config file could trigger it, and the README documents which
sections are optional, so partial files are normal.

**If you surface ingest status at all, read `state` from
`/api/service/status`, not just `/api/health`.** An operator reporting "it says
it is running but nothing is being transcoded" is answered instantly by that
field, and not at all by the health endpoint.

### 9.6a Telling the service that playout is on air

```
PUT /api/v2/host-hint   { "on_air": true, "headroom": "ok" | "tight" }     (headroom optional)
-> 200 { "applied": true, "mode": "guarded" | "normal", "reason": null | "different_host" | "disabled" }
```

Send it every 5 s and at each change, with `on_air: false` too. While on air the service runs one job
at a time and holds all its FFmpeg processes, the running ones included, to a share of the CPU (40%,
20% with `tight`). It kills nothing.

- An Aether that never sends it leaves everything as it was.
- After 15 s without a hint the limit **stays**. It ends with `on_air: false`, or with the operator's
  "Full speed" button (`POST /api/v2/host-hint/release`, which answers `409 aether_is_on_air` while
  hints keep coming). It also survives a restart of the service.
- `different_host`: the request came from another computer, so nothing changes in either direction.
  The service decides from the address of the connection.
- SSE event `air_guard` at each change, with the object that `/api/v2/health` has under `air_guard`.

### 9.6b Telling the service what the rundowns use

```
PUT /api/v2/in-use   { "client": "<id of this installation>", "uuids": ["…"], "truncated": false }
-> 200 { "success": true }
```

The web UI warns before it deletes a file that is in a rundown, and only you know that. Nothing is ever refused
because of it, and without it the page says that it does not know.

- **When:** 2 s after the last change of a rundown, every 60 s, and after every reconnection. The list is in memory
  only, so the one every 60 s is also what brings it back after a restart of the service.
- `client`: 1 to 64 of `A-Za-z0-9._-`, the same after a restart of Aether. Each client has its own list, and each
  `PUT` replaces the whole of it. An empty list is a list: it says that nothing is used.
- `uuids`: the asset ids as the service gave them, sub-clips with their own, at most 5,000. If there are more, send
  the 5,000 that air first with `truncated: true`.
- After 3 minutes without a word the list counts as old. It stays, and the page says how old it is.
- 422 `bad_client`, `bad_uuid` or `too_many_uuids`: nothing was taken, the previous list holds. Any other
  answer than the JSON above, a 200 with a web page too, is a service before 4.0.0: do not send it again until the
  next connection.

### 9.7 Disk preflight is sized from the job

The preflight was a flat 500 MB for every job. A two-hour feature at 15 Mbit/s
needs about 16.5 GB; it passed the check, encoded for an hour, and died on
`No space left on device`. It is now sized from duration x bitrate, so that
failure happens in the first second with a message saying what it needed.

---

## 10. Config knobs an operator may ask you about

Three that were previously inert and now work. All optional, all in
`config.toml` under `[validation_policy]`:

| Key | Default | Effect |
|---|---|---|
| `enforce_closed_gop` | `true` | `false` downgrades the finding to a warning |
| `enforce_faststart` | `true` | same |
| `enforce_48k_audio` | `true` | same |
| `max_duration_delta_ms` | `80` | Mezzanine/source drift beyond this fails the asset |
| `strict_ready_blocking` | `false` | `true` makes any warning block `mezzanine_ok` |

Each `enforce_*` chooses the **severity** of its check, not whether it runs — the
finding is always recorded in the sidecar, so "was this file actually faststart?"
always has an answer. Before this remediation all five were accepted, stored,
rendered in the UI and read by nothing.

`max_duration_delta_ms` had no check behind it at all. A mezzanine a second
short of its source is the failure an as-run log catches at transmission and
nothing caught before it.

The README's configuration section is now generated from the real schema and
has a test that fails the build if it drifts. An operator who mistypes a key
gets `WARN Unknown config key 'ingestion.max_concurrancy' -- it is ignored` at
startup instead of silence.

---

## 11. Suggested order of work

1. **Purge header** (§2). One line, unblocks the operation entirely.
2. **API token** (§3). One line plus a masked settings field. Do it before any
   operator turns a token on, not after.
3. **Pagination** (§4). The only change with real design in it. Do it before a
   station's library passes 1000 assets.
4. **`error_category` mapping** (§5.2) and the `skipped` phase (§5.3), if you
   surface ingest status.
5. **SSE `resync`** (§6), if you subscribe to events.
6. **503 from regenerate-sidecar** (§8.4) and the shorter error bodies (§8.3).

Items 1–3 are worth doing in one pass through `ingestor_api.rs`; they all live
in the same file and 1 and 2 are single lines.

Added by the 2026-09-18 change set, in priority order:

0. **Send the whole rating string** (§7.2.1). This is losing operator data right
   now, and it is three call sites. It belongs *above* everything else in this
   list, including the mandatory items, because those merely fail loudly.
7. **Show "unrated" in the library** (§8.7), once §7.2.1 is fixed — otherwise
   you are making a workflow visible that still corrupts data when used.
8. **Patch one asset after a mutation** instead of `fetchAssets({ force: true })`
   (§4.1), and optionally send `If-None-Match`. Pure optimisation; do it last.

## 12. Questions back to you

1. **`tp` as a strict allow-list.** We can tighten the grammar to exactly
   `TP|NONE`, which is stricter and safer. It would 422 anything else. Is that
   acceptable, or do you want the freedom the current grammar allows?
2. **A dedicated phase for skipped duplicates.** §5.3 maps `Skipped` onto the v1
   `Completed` state to preserve the wire contract. If you would rather have a
   distinct `state`, say so and we will widen it — it is a breaking change, so
   it needs to be a decision rather than a default.
3. **Was the rating tail ever meant to reach us?** §7.2.1 shows PlayOut builds
   the four-field string and then sends only the age token. We have assumed the
   tail is meant to be persisted and the omission is a bug. If instead the
   content type and timeline are deliberately local-only state, tell us — we
   would then document the rating field as age-only and you can stop
   round-tripping the rest.
4. **Does PlayOut want the job stream at all?** Several of the improvements
   above (SSE `resync`, `error_category`, the retry semantics) only pay off if
   PlayOut surfaces ingest progress. If it never will, we can stop documenting
   them for you.

---

## 13. The reliability handoff, implemented (2026-09-22)

This section answers `playouttranscodehandoff.md` item by item. **No wire
contract changes shape.** Read §13.4 if you read nothing else — it is the only
item that puts a value on the wire you were not seeing before.

### 13.1 T-1 — `keyframe_safe_start_ms` was wrong on every asset. Fixed and backfilled.

The keyframe scan parsed each line of ffprobe's CSV as a float. ffprobe appends
an empty section — a bare trailing comma — to any frame carrying side data, and
the first frame of a real mezzanine usually does, so the first line was
`0.000000,`, which is not a valid float. The keyframe at pts 0 was dropped from
every asset, `keyframe_safe_start_ms` became 2000 on 1080i50, and the station
cut the first two seconds off every clip.

Three things changed:

- The parse reads the **first CSV field**, not the whole line.
- The scan now asks for `packet=pts_time,flags` rather than `-skip_frame nokey
  frame=pts_time`. It is ~3.5x faster on an 84-second mezzanine and the flag
  lives in its own field, so the trailing-comma class of bug cannot recur.
  Packets arrive in *decode* order, so the offsets are sorted before they are
  stored or served.
- A one-shot startup backfill re-scans every affected mezzanine and rewrites
  `keyframe_safe_start_ms`, `keyframe_offsets_json` and the sidecar. It is
  idempotent and its result is on `/api/v2/diagnostics` under
  `keyframe_backfill`.

Measured on this station's registry: 35 files, 36 rows (the extra is a
sub-clip), every safe start now 0, second pass a no-op.

**What this means for you:** nothing to change. `keyframe_safe_start_ms` is now
a number you *could* trust, but you should still not raise an IN point with it —
see §13.7.

**One visible consequence:** every `trim_in_not_keyframe_aligned` warning
currently attached to a sub-clip whose IN is 0 was false, because 0 was not in
the parent's keyframe list. Those stop.

### 13.2 T-2 / T-2b — the re-ingest loops are closed.

Two distinct loops, both fixed together because the fix for one makes the other
worse if applied alone.

**The QC loop.** A QC-failed mezzanine was never recognised as a duplicate, so
the same source was re-transcoded on every service start, failed the same check,
and landed as another row. Eleven rows for three sources by the time it was
caught.

Now a QC verdict is *recorded* rather than rediscovered. Each failed row stores a
`qc_verdict_key` — a hash of the source SHA-256 together with the encoding
configuration and the validation policy — and a source whose key matches an
existing failure is **skipped**, with the reason, exactly as a
byte-identical-and-ready source already was. You will see these as `skipped`
jobs, which you already handle.

It is a re-checkable conclusion, not a blacklist: replacing the file, or changing
any encoding or validation setting, invalidates every stored verdict and the
media is judged again. An operator who widens `max_duration_delta_ms`
specifically to accept the files that keep failing on it gets exactly that.

A third loop, found while implementing this and **not** in the handoff, worked
the same way one layer down: media that ffmpeg or ffprobe refuses outright fails
with no QC findings at all, and the startup recovery sweep *deleted* its row so
the watcher would re-offer the file — spending a full encode attempt on every
restart. Three such files sit in this station's watch folder. The sweep now
respects the same verdict key. Nothing about this reaches your side; it is
visible as `metrics.permanently_failed_assets` on `/api/v2/diagnostics`.

**The sub-clip loop.** A sub-clip carries its parent's fingerprint and its
parent's `current_path` with a NULL `source_sha256`. The dedupe lookup could
return it as the candidate duplicate of its own parent's source, read the NULL
hash as "cannot confirm", and re-ingest the whole programme. Making a sub-clip
re-encoded the thing it was cut from. There is now a real `parent_uuid` column,
and the lookup excludes sub-clips and orders deterministically.

`parent_uuid` is populated on the v2 `DbAssetSummary`, where the field already
existed and was always `null`. Existing sub-clips were adopted onto their
parents at migration.

### 13.3 T-5 — `ready` with `mezzanine_ok = false` is now impossible.

The recommended option was taken: **a QC-failed mezzanine is `status = "error"`**.
This is what your v2 library mapping already assumed, so nothing on your side
has to change and the `IngestorStatus` union does not grow.

It is enforced at the schema, by a pair of `BEFORE INSERT`/`BEFORE UPDATE`
triggers, not just on the publish path — the contradiction was reachable by hand
from the DB viewer.

Such a row keeps all of its metadata: real duration, geometry, keyframes, and a
`warnings` array naming what it failed on. That is how an operator finds out
why, and it is how the dedupe in §13.2 knows not to try again. It is also how
you tell a QC failure (`duration_ms > 0`, file on disk) from a failed ingest
(`duration_ms = 0`).

Your `apply_strict_readiness` is now belt and braces. Keep it.

### 13.4 T-4 — `missing` is a real status. **This is the one to read.**

The server now stats every published mezzanine at startup and every 120 s, and
moves rows between `ready` and `missing` in both directions — a file that comes
back, on a remounted share, returns to `ready`.

**You will start seeing `status: "missing"` on the wire** for assets you
previously saw as `ready`. Your `IngestorStatus` union already has the branch
and your v2 mapping already routes it, so this should be transparent — but it is
a value that genuinely was not being sent before, so it is worth one look.

Treat it as not airable. Your own `verify_paths_exist` (F-1) stays useful: it is
faster than a 120 s tick and it is authoritative for your own rundown.

Counted on `/api/v2/diagnostics` as `metrics.missing_assets` (`-1` means the
count could not be read, not "none missing").

### 13.5 T-3 — a media folder can have only one owner.

The service stamps its `target_folder` with its own registry identity and
**refuses to start** against a stamp belonging to a different registry. This is
the guard that would have made the two-registry incident impossible rather than
merely survivable.

The claim is made on every start of the processing loop, not only at process
boot (W-4): after `PUT /api/config` changes `target_folder`,
`POST /api/service/start` claims the new folder, or answers `409` with the
ownership error if another registry holds it.

Marker file: `.playouttranscode-registry.json` in the target folder. Deleting it
is the documented way to hand a folder over deliberately.

Nothing on your side changes. If a station's service will not start and the log
says the media folder is owned by another registry, that is this, and the
message names the file and both registries.

### 13.6 T-7 — a mezzanine with no keyframes is no longer "verified".

`verify_closed_gop` returns `true` when there is nothing to check, so a scan that
produced no offsets passed the GOP test by default and the asset was published
`mezzanine_ok = 1` with an empty keyframe list — a mezzanine nobody verified,
flagged as verified. A failed scan is now a blocking `keyframe_scan_failed`
finding, so such an asset is `error`, not `ready`.

Assets published **before** this change are not demoted: the keyframe backfill
re-scans them at startup and fills in the list. One whose re-scan keeps failing
stays `ready` with an empty list, and is counted on `/api/v2/diagnostics` as
`metrics.unverified_keyframe_assets` (W-5; `-1` means the count could not be
read). They are not pulled because `keyframe_scan_failed` is environmental — a
busy or missing ffprobe at startup — and demoting on it would take assets
already in rundowns off air. Non-zero is a reason to look, not an outage.

Re-running the backfill also re-judges `trim_in_not_keyframe_aligned` on every
sub-clip of a corrected file, so a warning computed from the old offsets does
not outlive them.

A related bug in the opposite direction: the sub-clip alignment check guarded on
`!keyframe_offsets_json.is_empty()`, which tests the **string**, and the column's
default is the two characters `[]`. So for a parent with no keyframes the guard
passed, the parsed list was empty, and every sub-clip of it was stamped
`trim_in_not_keyframe_aligned` on no evidence. It now tests the parsed list.

(The handoff described this the other way round — as the check "silently
skipping". It was warning, not skipping. The fix is the same.)

### 13.7 T-6 — `If-None-Match` on the asset list is still yours.

Unchanged and correct: the server sends a weak `ETag` on `GET /api/v2/assets`
and honours `If-None-Match`. Nothing was added or removed. At 39 assets it does
not matter; at 5000 it is the operator's UI stalling every 30 s. Build against
the server's existing support.

### 13.8 What did not change

Confirmed against your consuming code, and left alone deliberately:

- `POST /api/assets/{uuid}/subclip` — response shape and semantics unchanged. It
  still does **not** snap the IN point, and should not: CasparCG's FFmpeg
  producer seeks to the preceding keyframe and decodes forward, so a
  non-keyframe IN is frame-accurate anyway, and raising it would silently cut
  programme. The warning is advisory. (The reliability audit said the transcoder
  already snapped. It never did, and nobody should go looking for the code.)
- `POST /api/assets/batch` — shape, uuid validation, `MAX_BATCH_UUIDS = 500`, and
  the 422 on duplicate uuids are all unchanged.
- The v2 asset DTO — no field removed or renamed. `parent_uuid` now carries a
  value where it was always `null`.

### 13.9 New endpoints and one additive field (2026-09-22, operator UI work)

Nothing here is required of PlayOut. Listed so the two sides agree on what the
service now offers.

| Endpoint | Purpose |
|---|---|
| `DELETE /api/jobs/{id}` | Dismiss one finished job record. `409` while it is still running. |
| `DELETE /api/jobs/finished?state=failed` | Clear finished job records in bulk. |
| `DELETE /api/assets/{uuid}/purge?delete_file=true\|false` | Choose per call whether the mezzanine goes with the row. Omitted = today's behaviour. |
| `POST /api/assets/{uuid}/clear-verdict` | Release one asset from the known-bad-media skip. |

**One additive field on the asset payload:** `retry_suppressed` (bool) — the
service has recorded that this media already failed under the current settings
and will skip it rather than encode it again. Ignore it if you have no use for
it; if you ever want to surface "this will not be retried" in the rundown, read
that field rather than inferring it from `status` and `warnings`, which do not
change when the verdict is cleared.

**One new SSE event:** `job_removed`, carrying `{ "ids": [...] }`. An unknown
event is already a no-op for you, so nothing breaks either way.

**Job list changes (no contract change).** `GET /api/jobs` now also lists a
file that is waiting for a concurrency slot (`phase: "queued"`,
`current_stage: "Waiting for a free slot"`); it can be cancelled like any
queued job, and if it turns out to need no work (a re-offered duplicate) it is
removed with `job_removed`. Finished job records are kept for **5 days**
(memory and `transcode_jobs`); older ones are removed hourly, announced with
`job_removed`. Assets are unaffected: an older ingest is still in the registry.

## 14. Trim-contract follow-ups (2026-10-23)

From PlayOut's TRIM-CONTRACT-AUDIT, the findings that were the transcoder's.

### 14.1 C-18 — `parent_uuid` on the asset

A sub-clip's asset payload now carries `parent_uuid`, the full-length asset it
was cut from. It is absent on a full-length asset. Use it instead of guessing
from the trim window which of two rows on one `current_path` is the parent.

### 14.2 C-11 — `regenerate-sidecar` refuses a sub-clip

A sub-clip has no sidecar of its own: its file is its parent's. The route
answers **409** `{"error":"subclip_has_no_sidecar","parent_uuid":"…"}` and
writes nothing; regenerate the parent's sidecar instead.

### 14.3 C-17 — a re-transcode keeps the trim and moves the sub-clips

A re-transcode publishes under the same uuid. It used to reset the trim to the
whole file and leave the sub-clips on the old path.

- The asset keeps its trim when the new file still contains it. When it does
  not, the trim becomes the whole file and the warning
  `trim_reset_after_reencode` is added.
- Every live sub-clip moves to the new `current_path` with the new duration,
  geometry, keyframes and `mezzanine_ok`, and its keyframe alignment is
  re-judged. A sub-clip whose window is not inside the new file is `error`
  with the warning `subclip_outside_reencoded_parent` until it is re-cut.

### 14.4 C-13 — `qc_report` and `loudness` are on the asset now

Your `V2AssetDto` has read `qc_report` and `loudness` all along with
`#[serde(default)]`, and the server never sent them, so your blocking-QC gate
always saw 0 and the loudness view was always empty. Both are now served, in
the field names you already use: `qc_report { passed, blocking_errors,
warnings_count, findings[] }` and `loudness { integrated_lufs, true_peak_dbtp,
lra_lu, mode }`. A sub-clip carries its parent's. Rows published before this
are filled from their sidecars on the next start; until then the fields are
absent, as before. Since T-5 a QC failure is already `status = "error"`, so
the gate agrees with the status rather than adding a second verdict.

These loudness figures are of the **source**, before it was corrected. Since
4.0.0 `loudness` may also carry `output_lufs`, the finished file as the check
measured it. Optional: absent on older clips and where it was not measured.

### 14.5 C-19 — the boundary test now tests the boundary

`tests/contract_boundary.rs` used to carry its own copies of `AssetResponse`,
`hydrate_item` and `compute_frame_trim` and test those, so it passed whatever
the server did. It now publishes assets through the real `db` functions,
fetches them through the real router (v1, v2 and batch), and decodes them into
a mirror of your DTOs with your required fields required. If you change what
you require from an asset, change the mirror there too.

## 15. Aether alignment (2026-10-26)

Nothing renamed, removed or added to the payload; no new status.

### 15.0 `analysis` (4.0.0)

An asset can carry `analysis`, with any of these keys; the shapes are in `V2-0-CONTRACT.md` §5a.

- `black`, `silence`, `freeze`: lists of `[in_ms, out_ms]` from the start of the file, the same milliseconds
  as the trims. Absent when the service did not look for them (`[performance] analysis`). An empty list means
  looked for and not found. Nothing in it says the file is bad.
- `suggested_in_ms`, `suggested_out_ms`: valid as a trim, both or neither. Offer it, do not apply it.
- `thumb`, `filmstrip`, `waveform`: addresses relative to the service. Fetch them with the token, as you do
  the asset. They come after `ready`; `assets_changed` tells. Keep what you fetched under its whole address.

An asset without `analysis`, or with only some of it, is as good as any other.

### 15.0a Sending a file (4.0.0)

`POST /api/v2/ingest` announces a file, `PUT /api/v2/ingest/{upload_id}?offset=N` sends it in pieces of any
size, and `GET` on the same address says where to go on after a lost connection. Routes and errors are in
`V2-0-CONTRACT.md` §6b. After `accepted` it is an ingest like any other: follow `job_id` or `asset_uuid`.

### 15.1 `qc_report` arrives with `ready`

The QC report and loudness are written in the same transaction that makes an
asset `ready`. Before, they followed in a second write, so a poll in between
(or a failed second write, until the next start) showed a `ready` asset with
no `qc_report`, which your blocking-QC gate reads as nothing blocking.

### 15.2 C-14 — no published asset has `trim_out_ms = 0`

Older rows stored `trim_out_ms = 0` for "unset", which your v2 library path
reads as invalid bounds (`processing`) and your v1/batch path as the whole
file. The next service start sets it to `duration_ms` on every `ready`,
`error` and `missing` row, sub-clips included (their IN stays as it was, so
`0` there meant "to the end of the file" and still does). Both of your readings
now agree. Your `> 0` fallbacks are harmless and can stay.

### 15.3 C-12 — a saved trim reaches the sidecar

`PUT /trim` on a full-length asset now also writes `trim_in_ms` /
`trim_out_ms` into its existing sidecar (`sidecars/<stem>.uuid.json`, stage
and rename; no other key changes). Your scanner and offline fallback see the
trimmed window with the transcoder down. A sub-clip still has no sidecar
(§14.2), and a sidecar whose `playoutvue_id` is not the trimmed asset is left
alone. The registry stays the authority: a failed sidecar write is logged and
the trim is still saved. The per-uuid sidecar layout of your audit's §5 is not
implemented; this is the minimal fix for the layout you read today.
