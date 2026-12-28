# Notes for the manual

What changed for the operator, newest first. One or two lines each; the manual (package M1) is
written from this list.

## 4.0.0

- **Installer.** One file, `PlayoutTranscode-Setup-<version>-x64.exe`, also over an older version. It
  asks before it interrupts an encode or while the channel may be on air, copies the database and
  the settings first (`backups\upgrade-<date>-<time>` in the data folder, the last five), and puts
  the old version back by itself if the new one does not start. Run it off air: the service is down
  for some seconds, and an interrupted encode starts again from its beginning.
- **Back to the version before:** the README has the command. The database stays as it is.
- **Uninstall** keeps settings and database. It asks if they should go too; the media and their
  sidecars are never touched.
- **Upgrade note.** If the service is open to the network (`bind_address` is not `127.0.0.1`,
  `::1` or `localhost`) and there is no valid API token (at least 32 characters, no spaces), it no
  longer starts. The log and the Windows Event Log (Application) say why. Either run
  `PlayoutTranscode gen-token` and enter the token in Aether and in the web UI, or set
  `bind_address = "127.0.0.1"` when everything is on one PC.
- When the service is on the network, it answers to its IP address and to the PC's own name. If
  Aether or a browser reaches it by another name and gets error 421, add that name to
  `allowed_hosts` under `[server]` in `config.toml` and restart the service.
- `logs/audit.log.<date>` now records every change made through the service (trim, rating, rename,
  move, settings), not only deletions: when, from which computer, and what was set. It is written
  whatever `logging.level` says.
- The ffmpeg and ffprobe paths can be changed only in `config.toml` on the service's PC. Stop the
  service, edit the file, start the service. A change made by hand while it runs stays, and is in
  force after the next change saved in the web UI.
- When the ingest cannot start with the service (a folder that is missing, or inside the program's
  own folder, or FFmpeg not there), an orange line at the top of the web UI and an error in the log
  say why and what to change. It used to stay stopped without a word.
- When the PC starts before the NAS (after a power cut), the ingest waits for the watch and target
  folders and starts by itself when they answer. The orange line in the web UI names the folder it is
  waiting for. **Start** looks again at once.
- **Start** now checks the folders the same way as the start with the service, and a folder that is
  only another name (junction, short name) for a system folder is refused too.
- The checksum of the ffmpeg download (`download_sha256`) can be changed only in `config.toml`, like
  the ffmpeg paths.
- While Aether is on air on the same PC, the service holds back by itself: one file at a time and at
  most 40% of the CPU (20% when Aether says playout is short of time). It holds for the encode that is
  already running too, and nothing is stopped. An amber line at the top of the web UI says so. If
  Aether goes away without saying it is off air (a crash), the limit stays, also after a restart of
  the service, until Aether comes back or somebody presses **Full speed** there. Settings:
  `[air_guard]` in `config.toml`. An older Aether does not report, and nothing changes for it.
- When one file is ingested and Aether is open and off air, the encode uses the whole computer and takes less
  than half the time, with the same picture. It holds back by itself when Aether goes on air. If
  "Threads per encode" or "CPU cores budget" is set in the settings, that number stands.
- An MP4, MOV or MXF that arrived whole starts about 6 seconds after the copy ends; it used to take 12 to 15.
  A copy that is slow or stops half-way is not taken early. A longer wait set in the settings stays as it is.
- Settings, Service: **Performance** has three choices. Light encodes one file at a time, whatever "Max
  concurrent" says, and never takes the whole computer. Normal is the default. Full takes the whole computer
  for a single file even when Aether does not report, and also looks for black, silence and freeze. **Full is
  only for a computer that puts no programme on air, or with an Aether that reports when it is on air.** The
  page says so next to the choice, and says when no Aether has reported since the service started. Every
  check of a file is made in all three. While Aether reports that it is on air, all three hold back the same way.
- **Black, silence, freeze** can be switched on or off by itself in the same place. What is found is kept with
  the clip, for Aether to show. A file is never refused for it. While it is on, old clips are looked at too,
  the newest first, when nothing is on air and no file is being ingested; not in Light.
- **Older clips wait for you when Aether has never reported on this computer** (an older Aether does not). The
  service then cannot know what is on air, so it does not read the library by itself. Configuration, below
  **Thumbnails, filmstrips, waveforms**: **Start now** and **Stop**. It reads a lot from the disk, so better outside
  the programme. It goes on until it is done or the service restarts.
- Every new clip gets a thumbnail, a filmstrip and a waveform a few seconds after it is ready, for Aether to
  show. A new trim gets a new thumbnail by itself. Clips from before the upgrade get theirs when nothing is on
  air and no file is being ingested, and the pause of the queue stops that too. They take about 0.2 MB per clip
  in the data folder of the service. Configuration:
  **Thumbnails, filmstrips, waveforms** (Light has them off unless switched on).
- Aether and other programs can send a file to the service over the network, without access to the watch folder.
  An upload that broke goes on where it stopped; one that nobody finishes is removed after a day. The largest
  file is 200 GB (`upload_max_gb` under `[ingestion]` in `config.toml`). While a file arrives it is in the hidden
  folder `.playout-upload` in the watch folder: leave that alone.
- Settings, File paths: **More input folders**. Each can be a folder of its own or one inside the watch folder,
  and can give its files a content type, a library folder and a place in the queue. One that cannot be reached
  does not stop the others: the page names it, and it goes on by itself when it is back.
- Web UI, ingest queue: **Pause queue** lets what runs finish and starts no other file. It stays paused after
  a restart, and an amber line on every tab says since when, with **Resume** next to it. A waiting file can be
  given a high or low priority, and **Now** makes it the next one, also while the queue is paused.
- A file that was cut without re-encoding can hold a few more frames than its container says. Such a file
  used to end as `error` with `duration_delta_exceeded`, although nothing was wrong with it. Now the service
  looks where the picture really ends. For one that failed before the upgrade, press **Try again** in the
  library. An output shorter than the container says still fails.
- Web UI, Database, Recycle Bin: a **Restore** button puts a clip back in the folder it came from.
- The "Retry policy" choice left the settings page: it never did anything. How many times an encode
  is tried, the first one included, is "Max attempts". A `config.toml` that still has the old key opens as before.
- When the service is started with `--config <file>`, settings saved from the web UI now go to that
  file. They used to go to `config.toml` in the data folder, and were gone at the next start.
- A web UI tab that has no token, or a wrong one, now stops asking the service and waits for you to
  enter it.
- A web page from another site can no longer change anything in the service. Reload web UI tabs that
  were open during the upgrade.
- Scripts that put the API token in the URL (`?token=`) stop working, except for the event stream:
  send it in the `X-Api-Token` header. The token is never written to the log.

- The service version is shown at the top of the web UI, next to the name. The transcoder and
  Aether carry the same number when they were tested together.
- The same file twice at the same time, from two folders or as an upload: the second waits ("Waiting: the same file
  is being ingested") and is skipped when the first is ready. If the first is cancelled or breaks off, the second is
  ingested; if something in the file itself is wrong, that counts for both. Before, the first could disappear from
  the library.
- The web UI is in Greek, with English next to it at the top right, and has dark and light colours (Settings, Look).
  Both are remembered by the browser of each computer. The pages are now **Home** (queue and library) and
  **Settings**; what used to be the tabs Configuration, Database and Logs is under Settings.
- Start and stop of the ingest, the version, the folders in use and the ffmpeg download moved from the top line to
  Settings, Service. A click on the state at the top right opens it.
- **Home** says first what needs somebody: what failed and why, with the button that helps, then what runs, what
  waits, the free space and whether Aether is on air. The cards can be switched off and on.
- A file that is being processed shows ten small pictures of itself with the progress over them. While Aether is
  on air, in the Light profile, or with the previews off, it is a plain bar.
- **Library.** Clips as cards or as a list. Pick one to play it, cut it on the film with the mouse, the
  arrow keys, or I and O, rename it, make sub-clips, and see what the check found, with marks on the
  film. A cut goes to Aether only with **Save**. Deleting goes to the bin and says first whether Aether
  has the clip in a rundown. Emptying the bin deletes only what was listed, and never a clip that
  somebody took back meanwhile.
- **Uploads.** Files can be dropped on the page, also from another PC. They go on by themselves after a
  lost connection. After the page was closed, pick the same file again and it goes on from there.
- **Queue.** Drag a waiting file by its handle, or focus the handle and use the arrow keys. **Now**
  lets a file start next, also during a pause.
- **Settings.** Port, address, API key, names, log level, accepted file types and the upload limit are
  on the page too. What could lock you out asks first and says the new address. These hold after a
  restart of the Windows service, and a line at the top says so until then. A new API key is shown
  only until it is saved: copy it into Aether first.
- Every change of the settings keeps a copy of the old file next to `config.toml`
  (`config.<date>-<time>.bak.toml`, the last five). Comments in the file stay.
- **Notifications.** Settings, Notifications: the service can say that a file failed, that there is little free space,
  or that the ingest stopped or a folder is gone, by email, to a webhook and in the Windows Event Log. All of it is off
  at the start. **Send a test** tries what is saved.
- An open page can also show them in Windows, on the computer where the service runs. With the page closed nothing
  appears on the screen; email, webhook and Event Log still go out.
- Problems within the same minute go in one message. Low space is said once, and again only after there was clearly
  more. If the whole service dies, that is said when it is back, and
  once in an hour if it keeps dying. A channel that is switched on is told what is wrong at that time.
- **Keys.** Besides the one API key that opens everything, each Aether, page or program can have its own, with a role:
  only looking, what Aether needs, or everything. One that is taken back stops working at once, also in the middle of
  an upload or a film, and the others do not notice. Going back to an older version, only the old API key works.
- **Another computer.** The service can have a second, encrypted port for an Aether or a browser on another PC. It opens
  and closes without a restart, so nothing that is being encoded stops. **The port has to be opened by hand** in the
  Windows Firewall of this PC, as an inbound rule for TCP 4354, or the number it was given: a service has no screen to
  ask on, and the installer makes no rule. A browser warns about the certificate the first time, because no company has signed it: compare the
  fingerprint with the one on the page.
- **Pairing.** A code of twelve letters gives an Aether its key. It holds for five minutes and for one Aether; for the
  next one, make another. If Aether says that this is not the service that showed the code, stop: something between the
  two computers answers in its place, or the code is of another service.
- **After the service gets another account**, for example for a NAS, run the installer once more. It gives the new
  account the settings and the key of the encrypted port. No new certificate and no new pairing is needed.
- **After restoring an old copy of the database**, open the list of keys. A key that was taken back after that copy was
  made works again, and has to be taken back once more. If the copy is from before the encrypted port was first opened,
  the port says `certificate_changed`: make a new certificate, and pair again.
- The passwords are in the Credential Manager of the account the service runs as, not in a file. When that account
  changes they have to be typed again, and so has the password after a change of server, port, security or user.
