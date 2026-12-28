use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// `config.toml` inside the resolved data directory (T2-2).
///
/// Before the data-directory split this was always `<exe_dir>/config.toml`;
/// for a portable or dev build it still resolves there, because that is what
/// [`crate::paths::data_dir`] falls back to.
pub fn default_config_path() -> PathBuf {
    crate::paths::config_path()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathsConfig {
    #[serde(default = "default_watch")]
    pub watch_folder: String,
    #[serde(default = "default_target")]
    pub target_folder: String,
}

fn default_watch() -> String {
    String::new()
}
fn default_target() -> String {
    String::new()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_web_port")]
    pub web_port: u16,
    #[serde(default = "default_bind_address")]
    pub bind_address: String,
    /// Extra browser origins allowed by CORS, e.g. the Vue dev server
    /// (`http://localhost:5173`). Loopback origins on `web_port` are always
    /// allowed; everything else is rejected.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Extra names the service answers to, e.g. `media-pc.station.lan`. IP
    /// addresses, loopback names and this computer's own name never need to be
    /// listed. A request for any other name gets a 421, which is what stops a
    /// web page from reaching the API through a DNS name of its own.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Shared secret required on every `/api/**` request except the health
    /// endpoints. Empty means "loopback-only, no auth", which is only legal
    /// when `bind_address` is a loopback address.
    ///
    /// Generate one with `PlayoutTranscode gen-token`. Never logged, and
    /// reported by `GET /api/config` as `api_token_set` only.
    #[serde(default)]
    pub api_token: String,
}

/// `true` when `s` is an FFmpeg size/rate literal: digits, optional decimal
/// part, optional `k`/`M`/`G` suffix. Anything else is passed straight to
/// FFmpeg on the command line and breaks every subsequent encode (F-03).
pub fn is_valid_ffmpeg_quantity(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.len() > 32 {
        return false;
    }
    let body = match s.chars().last() {
        Some(c) if matches!(c, 'k' | 'K' | 'm' | 'M' | 'g' | 'G') => &s[..s.len() - c.len_utf8()],
        _ => s,
    };
    if body.is_empty() {
        return false;
    }
    let mut seen_dot = false;
    for ch in body.chars() {
        if ch == '.' {
            if seen_dot {
                return false;
            }
            seen_dot = true;
        } else if !ch.is_ascii_digit() {
            return false;
        }
    }
    body.chars().any(|c| c.is_ascii_digit())
}

/// Lower-cased, separator-normalised form used for the "is this a forbidden
/// or overlapping directory" comparisons. Windows paths are case-insensitive
/// and accept either separator, so compare on a normalised form rather than
/// on the raw string.
fn normalize_dir(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

/// `true` when a normalised path is a drive root (`c:`) or the POSIX root
/// (which normalises to the empty string).
fn is_drive_or_fs_root(norm: &str) -> bool {
    norm.is_empty() || (norm.len() <= 2 && norm.ends_with(':'))
}

/// `true` when `child` is `parent` or lives underneath it.
fn is_within(child: &str, parent: &str) -> bool {
    child == parent || child.starts_with(&format!("{}/", parent))
}

/// Whether a file is in one of these, by name alone: for folders that do not
/// answer.
pub fn is_in_any(file: &Path, dirs: &[PathBuf]) -> bool {
    let name = normalize_dir(file);
    dirs.iter().any(|d| !d.as_os_str().is_empty() && is_within(&name, &normalize_dir(d)))
}

/// Directories the service must never be pointed at, as `(root, exact_only)`
/// pairs.
///
/// `PUT /api/config` is reachable without credentials, and
/// `clean_source_after_success` deletes sources after a successful encode, so
/// `watch_folder = C:\Users` was a remote-driven mass-deletion primitive
/// (F-03). System trees are forbidden outright; the profile containers are
/// forbidden only as exact roots, because `C:\Users\op\Media\Ingest` is a
/// perfectly ordinary place to put a watch folder.
///
/// Each is listed under the name it was found by and under its real path, so
/// that neither a short name nor a junction on either side hides a match.
fn forbidden_roots() -> Vec<(String, bool)> {
    let mut roots: Vec<(String, bool)> = Vec::new();
    for var in ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                roots.push((normalize_dir(Path::new(&v)), false));
            }
        }
    }
    // `HOME` is here for the same reason as `USERPROFILE`: `watch_folder=/home`
    // with `clean_source_after_success` is the same mass-deletion primitive as
    // `watch_folder=C:\Users`. This list was Windows-only, which left the rule
    // inert on any non-Windows host even though `forbidden_roots` already
    // carries a `/bin`, `/etc`, `/usr` branch -- inconsistent with its own
    // intent, and the reason `config_patch_pointing_at_a_system_root_is_rejected`
    // returned 200 on Linux CI.
    for var in ["ProgramData", "USERPROFILE", "PUBLIC", "HOME"] {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                let norm = normalize_dir(Path::new(&v));
                // Also forbid the container itself (`C:/Users`).
                if let Some(parent) = Path::new(&norm).parent() {
                    let parent = normalize_dir(parent);
                    if !is_drive_or_fs_root(&parent) {
                        roots.push((parent, true));
                    }
                }
                roots.push((norm, true));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push((normalize_dir(dir), false));
        }
    }
    // The data directory holds the registry, config and toolchain. Using it as
    // a watch or target folder would have the ingest loop walking over its own
    // database (T2-2).
    roots.push((normalize_dir(&crate::paths::data_dir()), false));
    if !cfg!(windows) {
        for r in ["/bin", "/boot", "/dev", "/etc", "/proc", "/sys", "/usr"] {
            roots.push((r.to_string(), false));
        }
    }
    let real: Vec<(String, bool)> = roots
        .iter()
        .map(|(root, exact)| (real_dir(Path::new(root)), *exact))
        .filter(|(root, _)| !is_drive_or_fs_root(root))
        .collect();
    roots.extend(real);
    roots.sort();
    roots.dedup();
    roots
}

/// Where a path really leads, normalised: short names, junctions, mapped and
/// substituted drives resolved, as far as the path exists.
fn real_dir(p: &Path) -> String {
    normalize_dir(&crate::paths::canonicalize_existing_prefix(p))
}

/// Reject a media root that is a drive/filesystem root, a system location, or
/// the exe directory.
fn validate_media_root(label: &str, raw: &str) -> Result<String, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("{} must be an absolute path: '{}'", label, raw));
    }
    let norm = normalize_dir(path);
    // A drive root normalises to "c:" and a POSIX root to "".
    if is_drive_or_fs_root(&norm) {
        return Err(format!("{} must not be a filesystem or drive root", label));
    }
    if path.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) {
        return Err(format!("{} must not contain '.' or '..': '{}'", label, raw));
    }
    // The name can look harmless and lead somewhere else (a junction, a short
    // name), and it is the real folder that gets watched, and emptied when
    // `clean_source_after_success` is on.
    let real = real_dir(path);
    let system_drive = std::env::var("SystemDrive")
        .map(|d| normalize_dir(Path::new(&d)))
        .unwrap_or_default();
    // Another drive reached through a mount folder is a normal place for media.
    if real == system_drive {
        return Err(format!("{label} '{raw}' leads to the root of the system drive"));
    }
    for (root, exact_only) in forbidden_roots() {
        let hit = [&norm, &real].into_iter().any(|dir| {
            if exact_only {
                *dir == root
            } else {
                is_within(dir, &root)
            }
        });
        if hit {
            return Err(format!(
                "{label} '{raw}' is not allowed: '{root}' belongs to Windows, to this program or \
                 to a user profile. Choose a folder outside it"
            ));
        }
    }
    Ok(norm)
}

/// Minimum length for `server.api_token`. `gen_api_token` produces 43
/// characters (32 random bytes, URL-safe base64, unpadded).
pub const MIN_API_TOKEN_LEN: usize = 32;

/// Generate a fresh API token: 32 bytes of OS randomness, URL-safe base64.
///
/// Hand-rolled rather than pulling in `rand`/`base64` for one call site; the
/// entropy comes from the OS via `getrandom`-equivalent APIs.
pub fn gen_api_token() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let bytes = os_random_bytes(32);
    let mut out = String::with_capacity(43);
    // Standard base64url over 32 bytes = 42 full chars + 1 from the remainder.
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        let chars = [(n >> 18) & 63, (n >> 12) & 63, (n >> 6) & 63, n & 63];
        let keep = match chunk.len() {
            1 => 2,
            2 => 3,
            _ => 4,
        };
        for &c in chars.iter().take(keep) {
            out.push(ALPHABET[c as usize] as char);
        }
    }
    out
}

pub(crate) fn os_random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    #[cfg(windows)]
    {
        // BCryptGenRandom via the documented "use system preferred RNG" flag.
        extern "system" {
            fn BCryptGenRandom(
                h_algorithm: *mut std::ffi::c_void,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        assert!(status >= 0, "BCryptGenRandom failed with status {}", status);
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut buf))
            .expect("read /dev/urandom");
    }
    buf
}

/// Constant-time comparison, so a wrong token cannot be recovered by timing
/// how far the comparison got.
pub fn tokens_match(expected: &str, provided: &str) -> bool {
    let a = expected.as_bytes();
    let b = provided.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// The address in `bind_address`, with or without the brackets of a v6 one.
/// `None` for a name, and for a v6 address with a scope (`fe80::1%5`).
pub fn listen_ip(bind_address: &str) -> Option<std::net::IpAddr> {
    let host = bind_address.trim();
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().ok().map(Into::into),
        None => host.parse().ok(),
    }
}

/// What the listener is given for `bind_address`, in front of `:port`.
///
/// `[127.0.0.1]` used to count as loopback and pass every check, and then
/// nothing could listen there: the service ended with "failed to bind", which
/// says nothing about the brackets. What the checks read and what the listener
/// opens is one reading now.
pub fn listen_host(bind_address: &str) -> Result<String, String> {
    let host = bind_address.trim();
    match listen_ip(host) {
        Some(ip @ std::net::IpAddr::V4(_)) => return Ok(ip.to_string()),
        Some(ip) => return Ok(format!("[{ip}]")),
        None => {}
    }
    let scoped = host.split_once('%').is_some_and(|(ip, scope)| {
        ip.parse::<std::net::Ipv6Addr>().is_ok() && !scope.is_empty() && scope.chars().all(char::is_alphanumeric)
    });
    let name = !host.is_empty() && host.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c));
    if scoped || name {
        return Ok(host.to_string());
    }
    Err(format!(
        "server.bind_address '{bind_address}' is not an address. Write an IP address of this computer without \
         a port, e.g. 127.0.0.1, ::1 or 0.0.0.0. Only an IPv6 address can have brackets, e.g. [::1]"
    ))
}

/// True when `bind_address` only accepts connections from this machine.
pub fn is_loopback_bind(bind_address: &str) -> bool {
    bind_address.trim().eq_ignore_ascii_case("localhost") || listen_ip(bind_address).is_some_and(|ip| ip.is_loopback())
}

/// Refuse a listener that would open the API to the network without a usable
/// token (F-02).
///
/// One rule with three callers: `validate()` for a config arriving through the
/// API, `app::run_service` before anything is opened, and the server right
/// before it binds. Only the first existed, and the service serves its API even
/// when `validate()` fails, so a hand-edited `0.0.0.0` was open to the LAN.
///
/// Never puts the token in the message.
pub fn check_exposed_bind(bind_address: &str, api_token: &str) -> Result<(), String> {
    listen_host(bind_address)?;
    if is_loopback_bind(bind_address) {
        return Ok(());
    }
    if api_token.trim().is_empty() {
        return Err(format!(
            "server.bind_address '{}' is not a loopback address, so other computers can reach \
             the service, and server.api_token is not set",
            bind_address
        ));
    }
    check_api_token(api_token)
}

/// The rules for a token that is set, on any bind address.
fn check_api_token(api_token: &str) -> Result<(), String> {
    let t = api_token.trim();
    if t.len() < MIN_API_TOKEN_LEN {
        return Err(format!(
            "server.api_token must be at least {} characters",
            MIN_API_TOKEN_LEN
        ));
    }
    if t.len() != api_token.len() {
        return Err("server.api_token must not have leading or trailing whitespace".into());
    }
    if !t.chars().all(|c| c.is_ascii_graphic()) {
        return Err("server.api_token must be printable ASCII with no spaces".into());
    }
    Ok(())
}

pub(crate) fn check_allowed_origin(origin: &str) -> Result<(), String> {
    if !origin.starts_with("http://") && !origin.starts_with("https://") {
        return Err(format!(
            "server.allowed_origins entry '{}' must be a full origin, e.g. http://localhost:5173",
            origin
        ));
    }
    if origin.ends_with('/') || origin.matches('/').count() != 2 {
        return Err(format!(
            "server.allowed_origins entry '{}' must be scheme://host[:port] with no path",
            origin
        ));
    }
    Ok(())
}

pub(crate) fn check_allowed_host(host: &str) -> Result<(), String> {
    let plain = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !plain {
        return Err(format!(
            "server.allowed_hosts entry '{}' must be a plain host name, e.g. media-pc.lan \
             (no http://, port, path or wildcard)",
            host
        ));
    }
    Ok(())
}

pub(crate) fn check_log_level(level: &str) -> Result<(), String> {
    let valid_levels = ["error", "warn", "info", "debug", "trace"];
    if !valid_levels.contains(&level.trim().to_lowercase().as_str()) {
        return Err(format!(
            "Invalid logging.level '{}'. Valid: {:?}",
            level, valid_levels
        ));
    }
    Ok(())
}

fn default_web_port() -> u16 {
    4353
}
fn default_bind_address() -> String {
    "127.0.0.1".to_string()
}

/// Hand-written so it agrees with the `#[serde(default = "...")]` on each field.
///
/// `#[derive(Default)]` is a trap here, and it bit for real. `AppConfig` marks
/// this field `#[serde(default)]`, so a `config.toml` with **no `[server]`
/// section** builds the struct through `Default` — and a derived `Default`
/// ignores the per-field serde defaults entirely, yielding `web_port: 0` and an
/// empty `bind_address`. `validate()` then rejects the config ("web_port must
/// not be 0"), and because the auto-start path only runs when `validate()`
/// succeeds, the service came up, served its API, and silently never started
/// ingesting. The operator saw a stopped service after every restart with
/// nothing in the log to explain it.
///
/// If you add a field here with a serde default, add it below too.
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            web_port: default_web_port(),
            bind_address: default_bind_address(),
            allowed_origins: Vec::new(),
            allowed_hosts: Vec::new(),
            api_token: String::new(),
        }
    }
}

/// Hand-written for the same reason as [`ServerConfig::default`]: a
/// `config.toml` with no `[encoding]` section would otherwise get an empty
/// `preset`, which `validate()` rejects.
impl Default for EncodingConfig {
    fn default() -> Self {
        Self {
            preset: default_preset(),
            ffmpeg_threads: default_threads(),
            cpu_cores: default_cpu_cores(),
            audio_codec: default_audio_codec(),
            audio_bitrate: default_audio_bitrate(),
            tune: default_tune(),
            probesize: default_probesize(),
            analyzeduration: default_analyzeduration(),
            copy_conforming_video: false,
            hardware_encoder: Default::default(),
            hardware_without_aether: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncodingConfig {
    #[serde(default = "default_preset")]
    pub preset: String,
    /// Per-encode ffmpeg/x264 threads. 0 = "auto" (computed from `cpu_cores` / `max_concurrency`).
    #[serde(default = "default_threads")]
    pub ffmpeg_threads: usize,
    /// Total CPU core budget shared across all concurrent encodes. 0 = "auto" (half of physical cores).
    #[serde(default = "default_cpu_cores")]
    pub cpu_cores: usize,
    #[serde(default = "default_audio_codec")]
    pub audio_codec: String,
    #[serde(default = "default_audio_bitrate")]
    pub audio_bitrate: String,
    #[serde(default = "default_tune")]
    pub tune: String,
    #[serde(default = "default_probesize")]
    pub probesize: String,
    #[serde(default = "default_analyzeduration")]
    pub analyzeduration: String,
    /// Keep the picture of a file that is already what the encoder would make
    /// (`conform.rs`). The sound is made again either way.
    ///
    /// Left out while it is off: `processor::qc_verdict_key` is a hash of all of
    /// these, and a new key would encode every failed file once more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub copy_conforming_video: bool,
    /// The graphics card that may encode, where it passed the test of
    /// `card.rs` on this computer. Left out while off, like the one above.
    #[serde(default, skip_serializing_if = "crate::card::Card::is_off")]
    pub hardware_encoder: crate::card::Card,
    /// Use it as well where no Aether ever reported to this service. Only for a
    /// computer without CasparCG: nobody would say that it is on air. While one
    /// runs, this does not count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hardware_without_aether: bool,
}

/// `medium`, chosen in slice 6a over `slow`. Measured on five station clips
/// (1080p50 sport and commercials, UHD 30p, XDCAM 1080i50, 50p -> 1080i50)
/// against lossless references, together with CRF -2 per profile: 1.30x the
/// bytes of the V1 defaults (medium, CRF 24/23/20) for +0.76 dB SSIM and
/// +1.04 dB XPSNR at 1.17x the encode time. `slow` bought +0.05 dB more at
/// 1.27x the bytes but 1.55x the encode time -- not worth a third more wall
/// clock per ingest.
fn default_preset() -> String {
    "medium".into()
}
fn default_threads() -> usize {
    0
}
fn default_cpu_cores() -> usize {
    0
}
fn default_audio_codec() -> String {
    "aac".into()
}
fn default_audio_bitrate() -> String {
    "320k".into()
}
fn default_tune() -> String {
    "film".into()
}
fn default_probesize() -> String {
    "500M".into()
}
fn default_analyzeduration() -> String {
    "500M".into()
}

/// Number of physical/logical cores available on this machine.
pub fn available_logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

impl EncodingConfig {
    /// Returns the per-encode thread count that should be passed to ffmpeg:
    /// - If `ffmpeg_threads > 0`, that value is honored directly (operator override).
    /// - Otherwise, derived from `cpu_cores / max_concurrency`:
    ///     * `cpu_cores == 0` (auto) -> half of available logical cores
    /// - Result is always >= 1.
    pub fn effective_threads_per_encode(&self, max_concurrency: usize) -> usize {
        if self.ffmpeg_threads > 0 {
            return self.ffmpeg_threads;
        }
        let cores = if self.cpu_cores > 0 {
            self.cpu_cores
        } else {
            (available_logical_cores() / 2).max(1)
        };
        if max_concurrency == 0 {
            cores
        } else {
            (cores / max_concurrency).max(1)
        }
    }

    /// The threads of an encode that has the computer for itself.
    ///
    /// A core budget the operator set is kept. Otherwise every
    /// logical core: against 3 threads that takes less than half the time, with the
    /// picture the same or a hair better (SSIM, VMAF) and 2% more bytes. Measured
    /// up to 12; x264 begins to lose quality at far higher numbers, hence the cap.
    pub fn threads_for_one_encode(&self) -> usize {
        if self.cpu_cores > 0 {
            return self.cpu_cores;
        }
        available_logical_cores().min(16)
    }

    /// Total thread usage across all concurrent encodes — for display and validation.
    pub fn effective_total_threads(&self, max_concurrency: usize) -> usize {
        let per = self.effective_threads_per_encode(max_concurrency);
        per.saturating_mul(max_concurrency.max(1))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub crf: u8,
    pub maxrate: String,
    pub bufsize: String,
}

fn default_enabled() -> bool {
    true
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self::profile_a_default()
    }
}

/// Slice 6a defaults: CRF 2 lower than V1 (24/23/20) with the `medium` preset,
/// ~1.2-1.3x V1's file size (see `default_preset`). The HD caps go from
/// 15M/16M to 20M/30M: the 16 Mbit buffer was barely one second at the cap,
/// so hard cuts were starved to hold it, and 20 Mb/s is still a third of
/// High@4.2's 62.5 Mb/s. C goes from 5M/6M to 8M/12M: at CRF 18 the 5M cap
/// bound on busy SD (1.17-1.31x V1 measured against it), and the output is a
/// 1920x1080 raster, not SD. 12M keeps the same 1.5 s buffer as A and B.
impl ProfileConfig {
    pub fn profile_a_default() -> Self {
        Self {
            enabled: true,
            crf: 22,
            maxrate: "20M".into(),
            bufsize: "30M".into(),
        }
    }
    pub fn profile_b_default() -> Self {
        Self {
            enabled: true,
            crf: 21,
            maxrate: "20M".into(),
            bufsize: "30M".into(),
        }
    }
    pub fn profile_c_default() -> Self {
        Self {
            enabled: true,
            crf: 18,
            maxrate: "8M".into(),
            bufsize: "12M".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestionConfig {
    #[serde(default = "default_settle")]
    pub settle_secs: u64,
    #[serde(default = "default_poll")]
    pub poll_secs: u64,
    #[serde(default = "default_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_stable_polls")]
    pub stable_polls_min: u32,
    #[serde(default = "default_retry_policy")]
    pub retry_policy: String,
    /// On startup, purge error rows whose source file is still in the watch folder so the
    /// watcher will re-queue them automatically. Rows whose source no longer exists are kept
    /// for operator inspection.
    #[serde(default = "default_auto_retry_on_start")]
    pub auto_retry_on_start: bool,
    /// How many times to retry an encode before giving up and marking the asset `error`.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// Delay (ms) between retry attempts for the same input.
    #[serde(default = "default_retry_delay_ms")]
    pub retry_delay_ms: u64,
    #[serde(default)]
    pub clean_source_after_success: bool,
    #[serde(default)]
    pub include_extensions: Vec<String>,
    #[serde(default)]
    pub exclude_extensions: Vec<String>,
    /// Largest file `POST /api/v2/ingest` takes, in GB.
    #[serde(default = "default_upload_max_gb")]
    pub upload_max_gb: u64,
    /// Lets an asset get the file of another one. Off until every Aether takes
    /// the uuid of a sidecar that changed.
    #[serde(default)]
    pub replace_file: bool,
}

fn default_upload_max_gb() -> u64 {
    200
}

fn default_settle() -> u64 {
    5
}
fn default_poll() -> u64 {
    10
}
fn default_concurrency() -> usize {
    2
}
fn default_stable_polls() -> u32 {
    2
}
fn default_retry_policy() -> String {
    "once".into()
}
fn default_auto_retry_on_start() -> bool {
    true
}
fn default_max_attempts() -> u32 {
    2
}
fn default_retry_delay_ms() -> u64 {
    2000
}

impl Default for IngestionConfig {
    fn default() -> Self {
        Self {
            settle_secs: 5,
            poll_secs: 10,
            max_concurrency: 2,
            stable_polls_min: 2,
            retry_policy: "once".into(),
            auto_retry_on_start: true,
            max_attempts: 2,
            retry_delay_ms: 2000,
            clean_source_after_success: false,
            include_extensions: Vec::new(),
            exclude_extensions: Vec::new(),
            upload_max_gb: default_upload_max_gb(),
            replace_file: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoggingConfig {
    #[serde(default = "default_log_level")]
    pub level: String,
    /// Base name of the rotated log inside `<data_dir>/logs`. The date suffix
    /// is appended by the appender.
    #[serde(default = "default_log_file")]
    pub log_file: String,
    /// Rotated log files older than this are deleted at startup. 0 disables
    /// pruning, which on a long-running service means unbounded growth -- so
    /// it is opt-in, not the default.
    #[serde(default = "default_log_retain_days")]
    pub retain_days: u16,
}

fn default_log_level() -> String {
    "info".into()
}
fn default_log_file() -> String {
    "transcode.log".into()
}
fn default_log_retain_days() -> u16 {
    14
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".into(),
            log_file: "transcode.log".into(),
            retain_days: default_log_retain_days(),
        }
    }
}

// ============================================================================
// V2 Typed Policy Model Structs (Additive)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMode {
    LegacyV1Encode,
    EbuR128,
    AtscA85,
    PassthroughValidate,
    AnalyzeOnly,
}

/// EBU R128 since slice 6d (-23 LUFS, -1 dBTP, two-pass, linear gain when
/// the peak allows). An `[audio_policy]` that names `mode` keeps it, so a
/// station that chose `legacy_v1_encode` stays on it.
impl Default for AudioMode {
    fn default() -> Self {
        AudioMode::EbuR128
    }
}

impl AudioMode {
    /// Runs the loudness analysis pass (and records it in the sidecar).
    pub fn measures(self) -> bool {
        !matches!(self, AudioMode::LegacyV1Encode)
    }

    /// Applies loudnorm. `passthrough_validate` and `analyze_only` measure
    /// and report but leave the level alone (slice 5 #9: both used to reach
    /// loudnorm through a `_ =>` fallback).
    pub fn normalizes(self) -> bool {
        matches!(self, AudioMode::EbuR128 | AudioMode::AtscA85)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AudioPolicy {
    #[serde(default)]
    pub mode: AudioMode,
    #[serde(default = "default_audio_codec")]
    pub codec: String,
    #[serde(default = "default_audio_bitrate")]
    pub bitrate: String,
    #[serde(default = "default_sample_rate")]
    pub sample_rate_hz: u32,
    #[serde(default = "default_channels")]
    pub channels: u32,
    #[serde(default)]
    pub channel_layout: Option<String>,
    #[serde(default)]
    pub target_lufs: Option<f64>,
    #[serde(default)]
    pub true_peak_dbtp: Option<f64>,
    #[serde(default)]
    pub lra_target: Option<f64>,
    /// With two or more mono source tracks, `false` (default) joins tracks 1
    /// and 2 into L/R; `true` treats track 1 as the programme and plays it on
    /// both channels (for stations whose track 2 is a second language).
    #[serde(default)]
    pub dual_mono: bool,
    /// Keep a >2-channel source's channels instead of downmixing to stereo.
    #[serde(default, alias = "preserve_original_track")]
    pub preserve_original: bool,
}

fn default_sample_rate() -> u32 {
    48000
}
fn default_channels() -> u32 {
    2
}

impl Default for AudioPolicy {
    fn default() -> Self {
        Self {
            mode: AudioMode::EbuR128,
            codec: "aac".into(),
            bitrate: "320k".into(),
            sample_rate_hz: 48000,
            channels: 2,
            channel_layout: None,
            target_lufs: None,
            true_peak_dbtp: None,
            lra_target: None,
            dual_mono: false,
            preserve_original: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ValidationPolicy {
    #[serde(default = "default_true")]
    pub enforce_closed_gop: bool,
    #[serde(default = "default_true")]
    pub enforce_faststart: bool,
    #[serde(default = "default_true")]
    pub enforce_48k_audio: bool,
    #[serde(default = "default_dur_tolerance")]
    pub max_duration_delta_ms: i64,
    #[serde(default)]
    pub strict_ready_blocking: bool,
}

fn default_true() -> bool {
    true
}
fn default_dur_tolerance() -> i64 {
    80
}

impl Default for ValidationPolicy {
    fn default() -> Self {
        Self {
            enforce_closed_gop: true,
            enforce_faststart: true,
            enforce_48k_audio: true,
            max_duration_delta_ms: 80,
            strict_ready_blocking: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoragePolicy {
    #[serde(default)]
    /// Always true, and not settable (T3-3, F-29).
    ///
    /// Publication is a write to `.tmp_<uuid>_<name>` followed by a rename onto
    /// the final path — there is no non-atomic code path to fall back to, and
    /// there should not be: a half-written mezzanine appearing in the library is
    /// the thing this design exists to prevent. The field defaulted to `false`
    /// and `GET /api/config` reported it as `false`, so the API told operators
    /// that publication was *not* atomic while it always was. Retained so an
    /// existing `config.toml` still parses, and forced true on read.
    pub atomic_publication: bool,
    #[serde(default = "default_true")]
    pub preserve_subclips_on_purge: bool,
    #[serde(default)]
    pub clean_source_after_success: bool,
}

impl Default for StoragePolicy {
    fn default() -> Self {
        Self {
            atomic_publication: true,
            preserve_subclips_on_purge: true,
            clean_source_after_success: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RetryPolicyV2 {
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_retry_delay_ms")]
    pub retry_delay_ms: u64,
    #[serde(default = "default_true")]
    pub auto_retry_on_start: bool,
}

impl Default for RetryPolicyV2 {
    fn default() -> Self {
        Self {
            max_attempts: 2,
            retry_delay_ms: 2000,
            auto_retry_on_start: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolchainPolicy {
    #[serde(default)]
    pub ffmpeg_path: Option<String>,
    #[serde(default)]
    pub ffprobe_path: Option<String>,
    /// Run the toolchain audit at startup (T1-2).
    ///
    /// The audit resolves ffmpeg/ffprobe, runs each with `-version` and
    /// SHA-256s both binaries. On a ~170 MB pair that costs around 25 s before
    /// the HTTP server binds, which on a broadcast host that has just rebooted
    /// is 25 s of PlayOut showing a red light. Setting this false skips the
    /// audit; the toolchain is still resolved and still verified lazily the
    /// first time an encode needs it, so nothing runs unverified — the check
    /// just stops blocking startup.
    #[serde(default = "default_true")]
    pub verify_on_startup: bool,
    /// Expected SHA-256 (64 hex chars) of the FFmpeg release archive.
    ///
    /// Empty disables the automatic download entirely: fetching an executable
    /// that the service then runs, with no integrity pin, is not acceptable on
    /// a broadcast host (F-04).
    #[serde(default)]
    pub download_sha256: String,
}

impl Default for ToolchainPolicy {
    fn default() -> Self {
        Self {
            ffmpeg_path: None,
            ffprobe_path: None,
            verify_on_startup: true,
            download_sha256: String::new(),
        }
    }
}

fn default_config_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_config_version")]
    pub version: u32,

    pub paths: PathsConfig,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub encoding: EncodingConfig,
    #[serde(default = "ProfileConfig::profile_a_default")]
    pub profile_a: ProfileConfig,
    #[serde(default = "ProfileConfig::profile_b_default")]
    pub profile_b: ProfileConfig,
    #[serde(default = "ProfileConfig::profile_c_default")]
    pub profile_c: ProfileConfig,
    #[serde(default)]
    pub ingestion: IngestionConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    #[serde(default = "default_initialized")]
    pub initialized: bool,

    // Optional V2 Policy Sections (additive, initialized with V1 migration defaults when version == 1)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_policy: Option<AudioPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_policy: Option<ValidationPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_policy: Option<StoragePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy_v2: Option<RetryPolicyV2>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain_policy: Option<ToolchainPolicy>,
    #[serde(default)]
    pub air_guard: AirGuardConfig,
    #[serde(default)]
    pub performance: PerformanceConfig,
    #[serde(default)]
    pub notifications: crate::notify::Notifications,
    /// The encrypted port. `PUT /api/v2/tls` changes it, and nothing else does.
    #[serde(default)]
    pub tls: crate::tls::Tls,
    /// Last, because TOML wants a list of tables after everything else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_folders: Vec<InputFolder>,
    /// What [`Self::find_other_names`] found.
    #[serde(skip)]
    other_names: OtherNames,
}

/// The name an input folder has inside a watched one, and its own.
type OtherNames = std::sync::Arc<parking_lot::Mutex<Vec<(String, String)>>>;

/// One more folder files arrive in, or a rule for a folder that is inside one
/// already. What is not said stays as for any other file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InputFolder {
    pub path: String,
    /// One of Aether's content types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Library folder of the new assets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Place in the queue: `low`, `normal` or `high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<crate::air_guard::Priority>,
}

const MAX_INPUT_FOLDERS: usize = 50;

/// How much of the computer the ingest may take. No profile leaves out a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerformanceProfile {
    /// One job at a time, never more threads than the settings give.
    Light,
    /// A job that is alone takes every core while Aether says it is off air.
    #[default]
    Normal,
    /// The same whenever Aether is not known to be on air.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Switch {
    /// As the profile has it.
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, Default, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceConfig {
    pub profile: PerformanceProfile,
    /// Look for black, silence and freeze during the encode (`analysis.rs`).
    pub analysis: Switch,
    /// Thumbnail, filmstrip and waveform of each published file (`previews.rs`).
    pub previews: Switch,
}

impl PerformanceConfig {
    pub fn makes_previews(&self) -> bool {
        match self.previews {
            Switch::On => true,
            Switch::Off => false,
            Switch::Auto => self.profile != PerformanceProfile::Light,
        }
    }

    pub fn finds_black_silence_freeze(&self) -> bool {
        match self.analysis {
            Switch::On => true,
            Switch::Off => false,
            Switch::Auto => self.profile == PerformanceProfile::Full,
        }
    }

    /// `max_concurrency` stays as the operator set it; the light profile only
    /// does not use all of it.
    pub fn jobs_at_once(&self, max_concurrency: usize) -> usize {
        match self.profile {
            PerformanceProfile::Light => max_concurrency.min(1),
            _ => max_concurrency,
        }
    }
}

/// What the service leaves to playout while Aether is on air (`air_guard.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AirGuardConfig {
    pub enabled: bool,
    /// Share of the whole CPU for all FFmpeg children together.
    pub cpu_percent: u32,
    /// The same when Aether says playout itself is short of time.
    pub cpu_percent_tight: u32,
}

impl Default for AirGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu_percent: 40,
            cpu_percent_tight: 20,
        }
    }
}

fn default_initialized() -> bool {
    false
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            paths: PathsConfig {
                watch_folder: String::new(),
                target_folder: String::new(),
            },
            server: ServerConfig {
                web_port: 4353,
                bind_address: "127.0.0.1".into(),
                allowed_origins: Vec::new(),
                allowed_hosts: Vec::new(),
                api_token: String::new(),
            },
            encoding: EncodingConfig {
                preset: default_preset(),
                ffmpeg_threads: 0,
                cpu_cores: 0,
                audio_codec: "aac".into(),
                audio_bitrate: "320k".into(),
                tune: "film".into(),
                probesize: "500M".into(),
                analyzeduration: "500M".into(),
                copy_conforming_video: false,
                hardware_encoder: Default::default(),
                hardware_without_aether: false,
            },
            profile_a: ProfileConfig::profile_a_default(),
            profile_b: ProfileConfig::profile_b_default(),
            profile_c: ProfileConfig::profile_c_default(),
            ingestion: IngestionConfig::default(),
            logging: LoggingConfig::default(),
            initialized: false,
            audio_policy: None,
            validation_policy: None,
            storage_policy: None,
            retry_policy_v2: None,
            toolchain_policy: None,
            notifications: Default::default(),
            tls: Default::default(),
            input_folders: Vec::new(),
            other_names: Default::default(),
            air_guard: AirGuardConfig::default(),
            performance: PerformanceConfig::default(),
        }
    }
}

/// A `toml` error without the source line it quotes.
///
/// That line can be the one with the API token, for instance when the quotes
/// around it were forgotten, and this text reaches the console and the Windows
/// Event Log. For the token's own line even the short message is left out: it
/// may name the value it did not like.
fn describe_parse_error(content: &str, e: &toml::de::Error) -> String {
    let Some(span) = e.span() else {
        return e.message().to_string();
    };
    let before = &content.as_bytes()[..span.start.min(content.len())];
    let line = before.iter().filter(|b| **b == b'\n').count() + 1;
    let source = content.lines().nth(line - 1).unwrap_or("");
    if source.contains("api_token") {
        format!("line {line}: the value of api_token must be text in double quotes, on one line")
    } else {
        format!("line {line}: {}", e.message().replace('\n', ", "))
    }
}

impl AppConfig {
    /// Returns effective AudioPolicy derived in-memory or from explicit V2 settings.
    pub fn effective_audio_policy(&self) -> AudioPolicy {
        if let Some(ref ap) = self.audio_policy {
            if ap.codec != self.encoding.audio_codec || ap.bitrate != self.encoding.audio_bitrate {
                tracing::warn!(
                    "Audio policy configuration conflict: explicit audio_policy codec/bitrate ({}/{}) differs from legacy encoding settings ({}/{})",
                    ap.codec, ap.bitrate, self.encoding.audio_codec, self.encoding.audio_bitrate
                );
            }
            ap.clone()
        } else {
            // No `[audio_policy]` section: EBU R128 (slice 6d). Was
            // LegacyV1Encode, i.e. no loudness processing at all.
            AudioPolicy {
                mode: AudioMode::EbuR128,
                codec: self.encoding.audio_codec.clone(),
                bitrate: self.encoding.audio_bitrate.clone(),
                sample_rate_hz: 48000,
                channels: 2,
                channel_layout: None,
                target_lufs: Some(-23.0),
                true_peak_dbtp: Some(-1.0),
                lra_target: Some(7.0),
                dual_mono: false,
                preserve_original: false,
            }
        }
    }

    /// Returns effective ValidationPolicy derived in-memory or from explicit V2 settings.
    pub fn effective_validation_policy(&self) -> ValidationPolicy {
        self.validation_policy.clone().unwrap_or_default()
    }

    /// Returns effective StoragePolicy derived in-memory or from explicit V2 settings.
    ///
    /// `atomic_publication` is forced true regardless of what is stored: the
    /// publisher stages to a temp name and renames, unconditionally (T3-3).
    pub fn effective_storage_policy(&self) -> StoragePolicy {
        let mut policy = if let Some(ref sp) = self.storage_policy {
            if sp.clean_source_after_success != self.ingestion.clean_source_after_success {
                tracing::warn!(
                    "Storage policy configuration conflict: explicit storage_policy.clean_source_after_success ({}) differs from legacy ingestion setting ({})",
                    sp.clean_source_after_success, self.ingestion.clean_source_after_success
                );
            }
            sp.clone()
        } else {
            StoragePolicy {
                atomic_publication: true,
                preserve_subclips_on_purge: true,
                clean_source_after_success: self.ingestion.clean_source_after_success,
            }
        };
        policy.atomic_publication = true;
        policy
    }

    /// Returns effective RetryPolicyV2 derived in-memory or from explicit V2 settings.
    pub fn effective_retry_policy(&self) -> RetryPolicyV2 {
        if let Some(ref rp) = self.retry_policy_v2 {
            rp.clone()
        } else {
            RetryPolicyV2 {
                max_attempts: self.ingestion.max_attempts,
                retry_delay_ms: self.ingestion.retry_delay_ms,
                auto_retry_on_start: self.ingestion.auto_retry_on_start,
            }
        }
    }

    /// Returns effective ToolchainPolicy derived in-memory or from explicit V2 settings.
    pub fn effective_toolchain_policy(&self) -> ToolchainPolicy {
        self.toolchain_policy.clone().unwrap_or_default()
    }

    /// Every `[section]` and key this schema accepts.
    ///
    /// Maintained by hand next to the struct because serde gives no runtime
    /// reflection. The `config_docs` test walks the README's TOML block against
    /// it, so a section added to the struct and forgotten here shows up as a
    /// documentation failure rather than silently at an operator's site.
    pub fn known_keys() -> &'static [(&'static str, &'static [&'static str])] {
        &[
            ("", &["version", "initialized", "input_folders"]),
            ("paths", &["watch_folder", "target_folder"]),
            (
                "server",
                &[
                    "web_port",
                    "bind_address",
                    "allowed_origins",
                    "allowed_hosts",
                    "api_token",
                ],
            ),
            (
                "encoding",
                &[
                    "preset",
                    "ffmpeg_threads",
                    "cpu_cores",
                    "audio_codec",
                    "audio_bitrate",
                    "tune",
                    "probesize",
                    "analyzeduration",
                    "copy_conforming_video",
                    "hardware_encoder",
                    "hardware_without_aether",
                ],
            ),
            ("profile_a", &["enabled", "crf", "maxrate", "bufsize"]),
            ("profile_b", &["enabled", "crf", "maxrate", "bufsize"]),
            ("profile_c", &["enabled", "crf", "maxrate", "bufsize"]),
            (
                "ingestion",
                &[
                    "settle_secs",
                    "poll_secs",
                    "max_concurrency",
                    "stable_polls_min",
                    "retry_policy",
                    "auto_retry_on_start",
                    "max_attempts",
                    "retry_delay_ms",
                    "clean_source_after_success",
                    "include_extensions",
                    "exclude_extensions",
                    "upload_max_gb",
                    "replace_file",
                ],
            ),
            ("logging", &["level", "log_file", "retain_days"]),
            ("air_guard", &["enabled", "cpu_percent", "cpu_percent_tight"]),
            ("performance", &["profile", "analysis", "previews"]),
            (
                "notifications",
                &["low_space_gb", "language", "event_log", "events", "email", "webhook"],
            ),
            ("tls", &["enabled", "port", "bind_address"]),
            ("notifications.events", &["job_failed", "low_space", "stopped", "job_done"]),
            (
                "notifications.email",
                &["enabled", "host", "port", "security", "user", "from", "to"],
            ),
            ("notifications.webhook", &["enabled"]),
            (
                "audio_policy",
                &[
                    "mode",
                    "codec",
                    "bitrate",
                    "sample_rate_hz",
                    "channels",
                    "channel_layout",
                    "target_lufs",
                    "true_peak_dbtp",
                    "lra_target",
                    "dual_mono",
                    "preserve_original",
                    // Accepted alias; the key the README used to document.
                    "preserve_original_track",
                ],
            ),
            (
                "validation_policy",
                &[
                    "enforce_closed_gop",
                    "enforce_faststart",
                    "enforce_48k_audio",
                    "max_duration_delta_ms",
                    "strict_ready_blocking",
                ],
            ),
            (
                "storage_policy",
                &[
                    "atomic_publication",
                    "preserve_subclips_on_purge",
                    "clean_source_after_success",
                ],
            ),
            (
                "retry_policy_v2",
                &["max_attempts", "retry_delay_ms", "auto_retry_on_start"],
            ),
            (
                "toolchain_policy",
                &[
                    "ffmpeg_path",
                    "ffprobe_path",
                    "verify_on_startup",
                    "download_sha256",
                ],
            ),
        ]
    }

    /// Report keys in `value` that this schema does not recognise.
    ///
    /// serde silently ignores unknown fields, so a typo — `[transcode]` instead
    /// of `[encoding]`, `max_concurrency` at the top level instead of under
    /// `[ingestion]` — left the operator with a config file that looked applied
    /// and was not. That is F-25 from the operator's side: the README described
    /// sections that never existed, and nothing told anyone who copied them.
    ///
    /// Returns dotted paths, e.g. `transcode.max_concurrency`.
    pub fn unknown_keys(value: &toml::Value) -> Vec<String> {
        let known = Self::known_keys();
        let mut out = Vec::new();

        let Some(table) = value.as_table() else {
            return out;
        };

        let root_scalars: &[&str] = known
            .iter()
            .find(|(s, _)| s.is_empty())
            .map(|(_, k)| *k)
            .unwrap_or(&[]);

        for (key, val) in table {
            if val.is_table() {
                match known.iter().find(|(section, _)| section == key) {
                    Some((_, allowed)) => {
                        if let Some(inner) = val.as_table() {
                            for k in inner.keys() {
                                if !allowed.contains(&k.as_str()) {
                                    out.push(format!("{}.{}", key, k));
                                }
                                let section = format!("{}.{}", key, k);
                                let below = known.iter().find(|(s, _)| *s == section);
                                if let (Some((_, allowed)), Some(t)) = (below, inner[k].as_table()) {
                                    let odd = t.keys().filter(|k| !allowed.contains(&k.as_str()));
                                    out.extend(odd.map(|k| format!("{section}.{k}")));
                                }
                            }
                        }
                    }
                    None => out.push(key.clone()),
                }
            } else if !root_scalars.contains(&key.as_str()) {
                out.push(key.clone());
            } else if key == "input_folders" {
                let folders = val.as_array().into_iter().flatten().filter_map(|f| f.as_table());
                let known = ["path", "content_type", "folder", "priority"];
                let odd = folders.flat_map(|f| f.keys()).filter(|k| !known.contains(&k.as_str()));
                out.extend(odd.map(|k| format!("input_folders.{k}")));
            }
        }

        out.sort();
        out
    }

    /// Log a warning for every unrecognised key. Called from [`Self::load`].
    pub fn warn_unknown_keys(value: &toml::Value) {
        for key in Self::unknown_keys(value) {
            tracing::warn!(
                "Unknown config key '{}' -- it is ignored. Check the spelling \
                 against the Configuration section of the README.",
                key
            );
        }
    }

    /// What the text of a `config.toml` says. A mistake in `[notifications]`,
    /// also one that breaks the file, switches only those off.
    pub(crate) fn read(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text).or_else(|e| {
            let rest = crate::config_file::without_notifications(text);
            let mut config: Self = toml::from_str(&rest).map_err(|_| e)?;
            config.notifications = crate::notify::Notifications::unreadable();
            Ok(config)
        })
    }

    pub fn load(path: Option<&str>) -> Result<(Self, PathBuf), String> {
        let config_path = path.map(PathBuf::from).unwrap_or_else(default_config_path);

        // Settings that this account may not read are not settings that are not
        // there: new ones would look like a new installation.
        let content = match fs::read_to_string(&config_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let defaults = Self::default();
                defaults.save_to(&config_path)?;
                tracing::info!("Created default config at {}", config_path.display());
                return Ok((defaults, config_path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(format!(
                    "This account may not read '{}'. The API token is in it, so only the \
                     administrators and the Windows service can. Run this as administrator, or \
                     use the service that is installed. ({e})",
                    config_path.display()
                ));
            }
            Err(e) => {
                return Err(format!("Failed to read config '{}': {}", config_path.display(), e));
            }
        };

        let config = Self::read(&content).map_err(|e| {
            format!(
                "Failed to parse config '{}': {}",
                config_path.display(),
                describe_parse_error(&content, &e)
            )
        })?;

        // serde ignores unknown fields silently, so a typo or a section copied
        // from out-of-date documentation left an operator with a config file
        // that looked applied and was not (T3-4, F-25). Warn, do not fail: an
        // extra key is not worth refusing to start a broadcast service over.
        if let Ok(raw) = toml::from_str::<toml::Value>(&content) {
            Self::warn_unknown_keys(&raw);
        }

        Ok((config, config_path))
    }

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        let serialized = toml::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {}", e))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config dir: {}", e))?;
        }
        crate::config_file::replace(path, &serialized)
            .map_err(|e| format!("Failed to write config '{}': {}", path.display(), e))
    }

    pub fn run_wizard() -> Result<Self, String> {
        println!("\n=== PlayoutTranscode Configuration Wizard ===\n");
        println!("This wizard will guide you through first-time setup.\n");

        let mut config = Self::default();

        config.paths.watch_folder = prompt(
            "Watch Folder (source media directory)",
            &config.paths.watch_folder,
        )?;
        config.paths.target_folder = prompt(
            "Target Folder (output transcoded media directory)",
            &config.paths.target_folder,
        )?;

        let port_str =
            prompt_with_default("Web Monitor Port", &config.server.web_port.to_string())?;
        if let Ok(p) = port_str.parse::<u16>() {
            config.server.web_port = p;
        }

        let preset_opts = "ultrafast|veryfast|faster|fast|medium|slow|slower|veryslow";
        config.encoding.preset = prompt_with_default(
            &format!("x264 preset ({})", preset_opts),
            &config.encoding.preset,
        )?;

        let crf_a = prompt_with_default(
            "Profile A (HD Progressive) CRF",
            &config.profile_a.crf.to_string(),
        )?;
        if let Ok(c) = crf_a.parse() {
            config.profile_a.crf = c;
        }

        let crf_b = prompt_with_default(
            "Profile B (HD Interlaced) CRF",
            &config.profile_b.crf.to_string(),
        )?;
        if let Ok(c) = crf_b.parse() {
            config.profile_b.crf = c;
        }

        let crf_c =
            prompt_with_default("Profile C (SD PAL) CRF", &config.profile_c.crf.to_string())?;
        if let Ok(c) = crf_c.parse() {
            config.profile_c.crf = c;
        }

        let audio_opts = "aac|pcm_s16le";
        config.encoding.audio_codec = prompt_with_default(
            &format!("Audio codec ({})", audio_opts),
            &config.encoding.audio_codec,
        )?;

        let tune_opts = "film|grain|animation|none";
        config.encoding.tune =
            prompt_with_default(&format!("x264 tune ({})", tune_opts), &config.encoding.tune)?;

        let concurrency = prompt_with_default(
            "Max concurrent encodes",
            &config.ingestion.max_concurrency.to_string(),
        )?;
        if let Ok(c) = concurrency.parse() {
            config.ingestion.max_concurrency = c;
        }

        config.initialized = true;
        let path = default_config_path();
        config.save_to(&path)?;
        println!("\nConfiguration saved to {}\n", path.display());
        println!("Run 'PlayoutTranscode run' to start the service.\n");

        Ok(config)
    }

    /// Everything a configuration has to satisfy, including a watch folder that
    /// is there now.
    pub fn validate(&self) -> Result<(), String> {
        self.check_settings()?;
        self.check_watch_folder()
    }

    /// Apart from [`Self::check_settings`] because the answer can change by
    /// itself: a NAS that is still starting is not a wrong setting.
    ///
    /// One of several is enough: a folder that is away must not stop the others.
    pub fn check_watch_folder(&self) -> Result<(), String> {
        let more = self.input_folders.iter().map(|f| f.path.as_str());
        let mut all = std::iter::once(self.paths.watch_folder.as_str()).chain(more);
        if all.any(|f| Path::new(f.trim()).is_dir()) {
            Ok(())
        } else {
            Err(format!(
                "Watch folder does not exist: {}",
                self.paths.watch_folder
            ))
        }
    }

    /// The folders to watch: all input folders but those inside another one,
    /// which is walked with its subfolders.
    pub fn watch_roots(&self) -> Vec<PathBuf> {
        let more = self.input_folders.iter().map(|f| PathBuf::from(f.path.trim()));
        let all: Vec<PathBuf> = std::iter::once(PathBuf::from(&self.paths.watch_folder)).chain(more).collect();
        // By where they really are: a link inside a watched folder is not walked
        // into. One that leads nowhere now looks as if it were in that folder.
        let real: Vec<String> = all.iter().map(|p| real_dir(p)).collect();
        let is_link = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink());
        let lost: Vec<bool> = all.iter().map(|p| p.canonicalize().is_err() && p.ancestors().any(is_link)).collect();
        let mut roots: Vec<usize> = Vec::new();
        for i in 0..all.len() {
            let covered = (0..all.len()).any(|k| {
                // Two names of one folder cover each other: the first stays.
                k != i && !lost[i] && is_within(&real[i], &real[k]) && (k < i || !is_within(&real[k], &real[i]))
            });
            if !covered {
                roots.push(i);
            }
        }
        roots.into_iter().map(|i| all[i].clone()).collect()
    }

    /// An input folder can be inside a watched one and be written another way:
    /// `//nas/in/spots`, where the watched one is `Z:/in`. Its files arrive by the
    /// name of the outer one, and the rules have to know that. Asks the disks, so
    /// it is for the start of a run and for a folder that is back.
    pub fn find_other_names(&self) {
        let roots: Vec<_> = self.watch_roots().iter().map(|r| (normalize_dir(r), real_dir(r))).collect();
        let names = self.input_folders.iter().flat_map(|f| {
            let path = Path::new(f.path.trim());
            let (own, real) = (normalize_dir(path), real_dir(path));
            let inside = roots.iter().filter(|(_, root)| is_within(&real, root));
            let names: Vec<_> = inside.map(|(name, root)| (format!("{name}{}", &real[root.len()..]), own.clone())).collect();
            names.into_iter().filter(|(name, own)| name != own)
        });
        // More than one folder can come back at a time, and each may still see
        // the other away: nothing that was found is dropped.
        let names: Vec<_> = names.collect();
        let mut known = self.other_names.lock();
        for name in names {
            if !known.contains(&name) {
                known.push(name);
            }
        }
    }

    /// For one run: what it finds is not told to the copies the settings page has.
    pub fn for_a_run(mut self) -> Self {
        self.other_names = Default::default();
        self.find_other_names();
        self
    }

    /// Every input folder by the name it was given, the main one first.
    pub fn input_dirs(&self) -> Vec<PathBuf> {
        let more = self.input_folders.iter().map(|f| f.path.trim());
        std::iter::once(self.paths.watch_folder.trim()).chain(more).map(PathBuf::from).collect()
    }

    /// The input folder that has this file, by where both really are. `None`
    /// for a file outside of all.
    pub fn watch_root_of(&self, file: &Path) -> Option<PathBuf> {
        let name = normalize_dir(file);
        // A folder that does not answer can take long. The one the watcher found
        // the file in is asked first, and is mostly the only one.
        let mut roots = std::iter::once(PathBuf::from(&self.paths.watch_folder))
            .chain(self.input_folders.iter().map(|f| PathBuf::from(f.path.trim())))
            .collect::<Vec<_>>();
        roots.sort_by_key(|r| !is_within(&name, &normalize_dir(r)));
        let real = crate::paths::canonicalize_existing_prefix(file);
        roots
            .into_iter()
            .find(|r| !r.as_os_str().is_empty() && real.starts_with(crate::paths::canonicalize_existing_prefix(r)))
    }

    /// The rule for a file: of the input folders around it, the closest one. By
    /// name, as the watcher found it, so it asks no disk.
    pub fn rule_by_name(&self, file: &Path) -> Option<&InputFolder> {
        let name = normalize_dir(file);
        let others = self.other_names.lock();
        let around = self.input_folders.iter().filter_map(|f| {
            let own = normalize_dir(Path::new(f.path.trim()));
            let also = others.iter().filter(|(_, of)| *of == own).map(|(name, _)| name);
            let around = also.chain([&own]).filter(|dir| is_within(&name, dir));
            around.map(|dir| dir.len()).max().map(|len| (len, f))
        });
        around.max_by_key(|(len, _)| *len).map(|(_, f)| f)
    }

    /// As [`Self::rule_by_name`], also for a file that came by another name of
    /// the same place. Can wait for a folder that does not answer.
    pub fn rule_for(&self, file: &Path) -> Option<&InputFolder> {
        let name = normalize_dir(file);
        if self.input_folders.is_empty() || is_within(&name, &normalize_dir(Path::new(self.paths.watch_folder.trim()))) {
            return self.rule_by_name(file);
        }
        self.rule_by_name(file).or_else(|| self.closest_rule(real_dir(file), real_dir))
    }

    fn closest_rule(&self, name: String, dir: fn(&Path) -> String) -> Option<&InputFolder> {
        let around = self.input_folders.iter().filter_map(|f| {
            let dir = dir(Path::new(f.path.trim()));
            is_within(&name, &dir).then_some((dir.len(), f))
        });
        around.max_by_key(|(len, _)| *len).map(|(_, f)| f)
    }

    fn check_input_folders(&self, target: &[String; 2]) -> Result<(), String> {
        if self.input_folders.len() > MAX_INPUT_FOLDERS {
            return Err(format!("input_folders: at most {MAX_INPUT_FOLDERS}"));
        }
        let mut seen = std::collections::HashSet::new();
        for f in &self.input_folders {
            let path = f.path.trim();
            let norm = validate_media_root("input_folders", path)?;
            let real = real_dir(Path::new(path));
            for (a, b) in [(&norm, &target[0]), (&real, &target[1])] {
                if is_within(a, b) || is_within(b, a) {
                    return Err(format!("input_folders: '{path}' and target_folder must not overlap"));
                }
            }
            if !seen.insert(norm) {
                return Err(format!("input_folders: '{path}' is there twice"));
            }
            if let Some(c) = f.content_type.as_deref().filter(|c| crate::upload::rating_for(c).is_none()) {
                return Err(format!("input_folders: '{c}' is not a content type"));
            }
            if let Some(v) = f.folder.as_deref().filter(|v| !crate::db::is_valid_virtual_folder(v)) {
                return Err(format!("input_folders: '{v}' is not a library folder, e.g. /Spots"));
            }
            if f.priority == Some(crate::air_guard::Priority::Now) {
                return Err("input_folders: priority is low, normal or high".into());
            }
        }
        Ok(())
    }

    /// The settings themselves, whether or not the folders answer right now.
    pub fn check_settings(&self) -> Result<(), String> {
        listen_host(&self.server.bind_address)?;
        // Binding anywhere other than loopback exposes every mutating route to
        // the LAN, so it is allowed only with an API token set (F-02).
        check_exposed_bind(&self.server.bind_address, &self.server.api_token)
            .map_err(|e| format!("{e} (run `PlayoutTranscode gen-token`)"))?;
        if !self.server.api_token.is_empty() {
            check_api_token(&self.server.api_token)?;
        }
        for origin in &self.server.allowed_origins {
            check_allowed_origin(origin)?;
        }
        for host in &self.server.allowed_hosts {
            check_allowed_host(host)?;
        }
        if self.paths.watch_folder.trim().is_empty() {
            return Err("Watch folder is not configured".into());
        }
        if self.paths.target_folder.trim().is_empty() {
            return Err("Target folder is not configured".into());
        }
        let watch_norm = validate_media_root("watch_folder", self.paths.watch_folder.trim())?;
        let target_norm = validate_media_root("target_folder", self.paths.target_folder.trim())?;

        // Overlap makes every published mezzanine look like a new source, so
        // the service re-ingests its own output forever (F-14).
        if is_within(&target_norm, &watch_norm) || is_within(&watch_norm, &target_norm) {
            return Err(
                "watch_folder and target_folder must not overlap; publishing into the watch \
                 folder causes an endless re-ingest loop"
                    .into(),
            );
        }
        // The real paths too, so symlinks and 8.3 short names cannot hide the
        // overlap.
        let cw = real_dir(Path::new(self.paths.watch_folder.trim()));
        let ct = real_dir(Path::new(self.paths.target_folder.trim()));
        if is_within(&ct, &cw) || is_within(&cw, &ct) {
            return Err("watch_folder and target_folder resolve to overlapping directories".into());
        }
        self.check_input_folders(&[target_norm, ct])?;
        // `validate()` is pure: the target directory is created by
        // `start_processing_loop`, not as a side effect of validating an
        // unauthenticated `PUT /api/config` body.

        let valid_presets = [
            "ultrafast",
            "veryfast",
            "faster",
            "fast",
            "medium",
            "slow",
            "slower",
            "veryslow",
        ];
        if !valid_presets.contains(&self.encoding.preset.as_str()) {
            return Err(format!(
                "Invalid preset '{}'. Valid: {:?}",
                self.encoding.preset, valid_presets
            ));
        }
        let valid_audio = ["aac", "pcm_s16le", "libmp3lame"];
        if !valid_audio.contains(&self.encoding.audio_codec.as_str()) {
            return Err(format!(
                "Invalid audio codec '{}'. Valid: {:?}",
                self.encoding.audio_codec, valid_audio
            ));
        }

        if self.profile_a.crf > 51 {
            return Err("Profile A CRF must be 0-51".into());
        }
        if self.profile_b.crf > 51 {
            return Err("Profile B CRF must be 0-51".into());
        }
        if self.profile_c.crf > 51 {
            return Err("Profile C CRF must be 0-51".into());
        }


        // Every string below is handed to FFmpeg on the command line. An
        // unvalidated value does not fail here, it fails on every encode from
        // then on (F-03).
        let valid_tunes = [
            "film",
            "animation",
            "grain",
            "stillimage",
            "fastdecode",
            "zerolatency",
            "none",
            "",
        ];
        if !valid_tunes.contains(&self.encoding.tune.trim()) {
            return Err(format!(
                "Invalid encoding.tune '{}'. Valid: {:?}",
                self.encoding.tune, valid_tunes
            ));
        }
        for (label, value) in [
            ("encoding.probesize", &self.encoding.probesize),
            ("encoding.analyzeduration", &self.encoding.analyzeduration),
            ("encoding.audio_bitrate", &self.encoding.audio_bitrate),
            ("profile_a.maxrate", &self.profile_a.maxrate),
            ("profile_a.bufsize", &self.profile_a.bufsize),
            ("profile_b.maxrate", &self.profile_b.maxrate),
            ("profile_b.bufsize", &self.profile_b.bufsize),
            ("profile_c.maxrate", &self.profile_c.maxrate),
            ("profile_c.bufsize", &self.profile_c.bufsize),
        ] {
            if !is_valid_ffmpeg_quantity(value) {
                return Err(format!(
                    "{} '{}' is not a valid FFmpeg quantity (e.g. 15M, 320k, 5000000)",
                    label, value
                ));
            }
        }

        for (key, percent) in [
            ("cpu_percent", self.air_guard.cpu_percent),
            ("cpu_percent_tight", self.air_guard.cpu_percent_tight),
        ] {
            // Under 5% the longest timeouts would have to become hours.
            if !(5..=100).contains(&percent) {
                return Err(format!("air_guard.{key} must be between 5 and 100"));
            }
        }

        if self.ingestion.settle_secs > 3600 {
            return Err("ingestion.settle_secs must be <= 3600".into());
        }
        if self.ingestion.poll_secs == 0 || self.ingestion.poll_secs > 3600 {
            return Err("ingestion.poll_secs must be between 1 and 3600".into());
        }
        if self.ingestion.max_concurrency > 64 {
            return Err("ingestion.max_concurrency must be <= 64".into());
        }
        if self.ingestion.max_attempts > 10 {
            return Err("ingestion.max_attempts must be <= 10".into());
        }
        if self.ingestion.retry_delay_ms > 600_000 {
            return Err("ingestion.retry_delay_ms must be <= 600000".into());
        }
        if self.ingestion.stable_polls_min > 100 {
            return Err("ingestion.stable_polls_min must be <= 100".into());
        }

        if self.server.web_port == 0 {
            return Err("server.web_port must not be 0".into());
        }

        check_log_level(&self.logging.level)?;

        if self.ingestion.max_concurrency == 0 {
            return Err("max_concurrency must be at least 1".into());
        }
        if self.ingestion.max_attempts == 0 {
            return Err("max_attempts must be at least 1".into());
        }
        let max_cores = available_logical_cores();
        if self.encoding.cpu_cores > max_cores {
            return Err(format!(
                "cpu_cores ({}) exceeds available logical cores ({})",
                self.encoding.cpu_cores, max_cores
            ));
        }
        // Warn (not fail) if the configured budget can oversubscribe the host.
        let total = self
            .encoding
            .effective_total_threads(self.ingestion.max_concurrency);
        if total > max_cores {
            tracing::warn!(
                "Thread budget oversubscription: effective {} threads across {} encodes on {} logical cores",
                total, self.ingestion.max_concurrency, max_cores
            );
        }

        // Validate V2 AudioPolicy when mode is EbuR128 or AtscA85
        let audio_pol = self.effective_audio_policy();
        if audio_pol.mode == AudioMode::EbuR128 || audio_pol.mode == AudioMode::AtscA85 {
            if let Some(lufs) = audio_pol.target_lufs {
                if !(-70.0..=0.0).contains(&lufs) {
                    return Err(format!(
                        "AudioPolicy target_lufs ({}) must be between -70.0 and 0.0",
                        lufs
                    ));
                }
            }
            if let Some(tp) = audio_pol.true_peak_dbtp {
                if !(-10.0..=0.0).contains(&tp) {
                    return Err(format!(
                        "AudioPolicy true_peak_dbtp ({}) must be between -10.0 and 0.0",
                        tp
                    ));
                }
            }
        }
        if audio_pol.sample_rate_hz == 0 {
            return Err("AudioPolicy sample_rate_hz must be > 0".into());
        }
        let valid_audio_codecs = ["aac", "pcm_s16le", "libmp3lame"];
        if !valid_audio_codecs.contains(&audio_pol.codec.trim()) {
            return Err(format!(
                "Invalid audio_policy.codec '{}'. Valid: {:?}",
                audio_pol.codec, valid_audio_codecs
            ));
        }
        if !is_valid_ffmpeg_quantity(&audio_pol.bitrate) {
            return Err(format!(
                "audio_policy.bitrate '{}' is not a valid FFmpeg quantity",
                audio_pol.bitrate
            ));
        }
        if let Some(layout) = audio_pol.channel_layout.as_deref() {
            let valid_layouts = ["mono", "stereo", "5.1", "5.1(side)", "7.1"];
            if !valid_layouts.contains(&layout.trim()) {
                return Err(format!(
                    "Invalid audio_policy.channel_layout '{}'. Valid: {:?}",
                    layout, valid_layouts
                ));
            }
        }

        // Output channel count when not preserving a multichannel source.
        // Mono or stereo only: a CasparCG 1080i50 channel is stereo, and
        // anything wider is what `preserve_original` is for.
        if !(1..=2).contains(&audio_pol.channels) {
            return Err(format!(
                "AudioPolicy channels ({}) must be 1 or 2; set preserve_original = true to keep a multichannel source",
                audio_pol.channels
            ));
        }
        if let Some(layout) = audio_pol.channel_layout.as_deref().map(str::trim) {
            let expected = match layout {
                "mono" => Some(1),
                "stereo" => Some(2),
                _ => None,
            };
            match expected {
                Some(n) if n != audio_pol.channels => {
                    return Err(format!(
                        "audio_policy.channel_layout '{}' contradicts channels = {}",
                        layout, audio_pol.channels
                    ));
                }
                None if !audio_pol.preserve_original => {
                    return Err(format!(
                        "audio_policy.channel_layout '{}' describes a multichannel track and needs preserve_original = true",
                        layout
                    ));
                }
                _ => {}
            }
        }

        // Validate V2 ValidationPolicy
        let val_pol = self.effective_validation_policy();
        if val_pol.max_duration_delta_ms < 0 {
            return Err("ValidationPolicy max_duration_delta_ms must be >= 0".into());
        }

        Ok(())
    }
}

fn prompt(label: &str, default: &str) -> Result<String, String> {
    print!("{}", label);
    if !default.is_empty() {
        print!(" [{}]", default);
    }
    print!(": ");
    io::stdout()
        .flush()
        .map_err(|e| format!("IO error: {}", e))?;

    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|e| format!("IO error: {}", e))?;
    let trimmed = input.trim().to_string();
    if trimmed.is_empty() && !default.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed)
    }
}

fn prompt_with_default(label: &str, default: &str) -> Result<String, String> {
    prompt(label, default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_without_performance_works_as_before() {
        let mut v = toml::Value::try_from(AppConfig::default()).unwrap();
        v.as_table_mut().unwrap().remove("performance").unwrap();
        let c: AppConfig = v.try_into().unwrap();
        assert_eq!(c.performance.profile, PerformanceProfile::Normal);
        assert!(!c.performance.finds_black_silence_freeze());
        assert_eq!(c.performance.jobs_at_once(3), 3);
    }

    #[test]
    fn the_light_profile_runs_one_job_and_the_switch_beats_the_profile() {
        let mut p = PerformanceConfig { profile: PerformanceProfile::Light, ..Default::default() };
        assert_eq!((p.jobs_at_once(3), p.jobs_at_once(1)), (1, 1));
        assert!(!p.finds_black_silence_freeze());
        p.analysis = Switch::On;
        assert!(p.finds_black_silence_freeze());
        p.profile = PerformanceProfile::Full;
        p.analysis = Switch::Auto;
        assert!(p.finds_black_silence_freeze());
        p.analysis = Switch::Off;
        assert!(!p.finds_black_silence_freeze());
    }

    #[test]
    fn test_v1_config_load_and_derive_v2_policies() {
        let v1_toml = r#"
initialized = true

[paths]
watch_folder = "C:/test/in"
target_folder = "C:/test/out"

[server]
web_port = 4353

[encoding]
preset = "fast"
audio_codec = "aac"
audio_bitrate = "320k"

[ingestion]
max_concurrency = 4
auto_retry_on_start = true
clean_source_after_success = true
"#;

        let cfg: AppConfig = toml::from_str(v1_toml).expect("V1 TOML must parse without error");

        assert_eq!(
            cfg.version, 1,
            "Unversioned config must default to version 1"
        );
        assert_eq!(cfg.paths.watch_folder, "C:/test/in");
        assert_eq!(cfg.encoding.preset, "fast");
        assert!(
            cfg.audio_policy.is_none(),
            "Unversioned config must have None for explicit audio_policy"
        );

        // Slice 6d: no [audio_policy] means EBU R128, not V1's untouched level.
        let effective_audio = cfg.effective_audio_policy();
        assert_eq!(effective_audio.mode, AudioMode::EbuR128);
        assert_eq!(effective_audio.codec, "aac");
        assert_eq!(effective_audio.bitrate, "320k");
        assert_eq!(effective_audio.sample_rate_hz, 48000);
        assert_eq!(effective_audio.channels, 2);
        assert_eq!(effective_audio.target_lufs, Some(-23.0));
        assert_eq!(effective_audio.true_peak_dbtp, Some(-1.0));

        let effective_val = cfg.effective_validation_policy();
        assert_eq!(effective_val.enforce_closed_gop, true);
        assert_eq!(effective_val.max_duration_delta_ms, 80);

        let effective_storage = cfg.effective_storage_policy();
        assert_eq!(effective_storage.clean_source_after_success, true);
        // Forced true since T3-3: the publisher stages and renames
        // unconditionally, so reporting `false` told operators publication was
        // not atomic when it always was (F-29).
        assert_eq!(effective_storage.atomic_publication, true);

        let effective_retry = cfg.effective_retry_policy();
        assert_eq!(effective_retry.auto_retry_on_start, true);
        assert_eq!(effective_retry.max_attempts, 2);
    }

    #[test]
    fn test_explicit_v2_config_wins_over_derived_legacy() {
        let v2_toml = r#"
version = 2
initialized = true

[paths]
watch_folder = "C:/test/in"
target_folder = "C:/test/out"

[encoding]
preset = "medium"
audio_codec = "aac"
audio_bitrate = "320k"

[audio_policy]
mode = "ebu_r128"
codec = "pcm_s16le"
bitrate = "1536k"
sample_rate_hz = 48000
channels = 2
target_lufs = -23.0
true_peak_dbtp = -1.0

[storage_policy]
atomic_publication = true
preserve_subclips_on_purge = true
clean_source_after_success = false
"#;

        let cfg: AppConfig = toml::from_str(v2_toml).expect("V2 TOML must parse without error");

        assert_eq!(cfg.version, 2);
        let effective_audio = cfg.effective_audio_policy();
        assert_eq!(effective_audio.mode, AudioMode::EbuR128);
        assert_eq!(effective_audio.codec, "pcm_s16le");
        assert_eq!(effective_audio.target_lufs, Some(-23.0));

        let effective_storage = cfg.effective_storage_policy();
        assert_eq!(effective_storage.atomic_publication, true);
    }

    #[test]
    fn test_validation_rules_for_v2_audio_policy() {
        let mut cfg = AppConfig::default();
        // Distinct, non-overlapping roots: T0-6 rejects watch == target.
        let base = std::env::temp_dir().join("pt-audio-policy-validate");
        let watch = base.join("watch");
        fs::create_dir_all(&watch).unwrap();
        cfg.paths.watch_folder = watch.to_string_lossy().to_string();
        cfg.paths.target_folder = base.join("target").to_string_lossy().to_string();

        cfg.audio_policy = Some(AudioPolicy {
            mode: AudioMode::EbuR128,
            codec: "aac".into(),
            bitrate: "320k".into(),
            sample_rate_hz: 48000,
            channels: 2,
            channel_layout: None,
            target_lufs: Some(-90.0), // Invalid (< -70.0)
            true_peak_dbtp: Some(-1.0),
            lra_target: None,
            dual_mono: false,
            preserve_original: false,
        });

        assert!(
            cfg.validate().is_err(),
            "Invalid target_lufs (-90) must fail validation"
        );

        cfg.audio_policy.as_mut().unwrap().target_lufs = Some(-23.0);
        assert!(
            cfg.validate().is_ok(),
            "Valid LUFS (-23) must pass validation"
        );
    }

    #[test]
    fn test_toml_serialization_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.version = 2;
        cfg.paths.watch_folder = "D:/in".into();
        cfg.paths.target_folder = "D:/out".into();
        cfg.audio_policy = Some(AudioPolicy {
            mode: AudioMode::AtscA85,
            codec: "aac".into(),
            bitrate: "320k".into(),
            sample_rate_hz: 48000,
            channels: 2,
            channel_layout: Some("stereo".into()),
            target_lufs: Some(-24.0),
            true_peak_dbtp: Some(-2.0),
            lra_target: Some(7.0),
            dual_mono: false,
            preserve_original: false,
        });

        let serialized = toml::to_string_pretty(&cfg).expect("Serialization must succeed");
        let deserialized: AppConfig =
            toml::from_str(&serialized).expect("Deserialization must succeed");

        assert_eq!(deserialized.version, 2);
        assert_eq!(deserialized.paths.watch_folder, "D:/in");
        assert_eq!(
            deserialized.effective_audio_policy().mode,
            AudioMode::AtscA85
        );
        assert_eq!(
            deserialized.effective_audio_policy().target_lufs,
            Some(-24.0)
        );
    }

    #[test]
    fn test_unknown_future_fields_ignored() {
        let future_toml = r#"
version = 3
future_unknown_field = "some_value"

[paths]
watch_folder = "C:/test/in"
target_folder = "C:/test/out"

[future_unknown_section]
feature_x = true
"#;

        let cfg: AppConfig =
            toml::from_str(future_toml).expect("Unknown future fields must be ignored");
        assert_eq!(cfg.version, 3);
        assert_eq!(cfg.paths.watch_folder, "C:/test/in");
    }
}

#[cfg(test)]
mod bind_tests {
    use super::*;

    #[test]
    fn loopback_detection() {
        assert!(is_loopback_bind("127.0.0.1"));
        assert!(is_loopback_bind("127.1.2.3"));
        assert!(is_loopback_bind("::1"));
        assert!(is_loopback_bind("[::1]"));
        assert!(is_loopback_bind("localhost"));
        assert!(is_loopback_bind(" LocalHost "));

        assert!(!is_loopback_bind("0.0.0.0"));
        assert!(!is_loopback_bind("192.168.1.10"));
        assert!(!is_loopback_bind("::"));
        assert!(!is_loopback_bind(""));
        for never in ["[127.0.0.1]", "[localhost]", "[[::1]]", "[::1", "::1]", "127.0.0.1:4353", "127.0.0.1.lan"] {
            assert!(!is_loopback_bind(never), "{never}");
        }
    }

    /// What passes is what a listener can be opened on, and as the same thing.
    #[test]
    fn the_address_is_read_once_for_the_checks_and_the_listener() {
        for (written, opened) in [
            ("127.0.0.1", "127.0.0.1"),
            (" 127.0.0.1 ", "127.0.0.1"),
            ("0.0.0.0", "0.0.0.0"),
            ("::1", "[::1]"),
            ("[::1]", "[::1]"),
            (" [::1]\t", "[::1]"),
            ("::", "[::]"),
            ("localhost", "localhost"),
            ("media-pc.lan", "media-pc.lan"),
            ("fe80::1%5", "fe80::1%5"),
        ] {
            assert_eq!(listen_host(written).as_deref(), Ok(opened), "{written:?}");
        }
        for wrong in [
            "", "  ", "[127.0.0.1]", "[0.0.0.0]", "[localhost]", "[]", "[[::1]]", "[::1", "::1]", "[ ::1 ]", "[::1]:4353",
            "127.0.0.1:4353", "127.0.0. 1", "http://127.0.0.1", "[fe80::1%5]", "fe80::1%", "127.0.0.1,0.0.0.0",
        ] {
            let said = listen_host(wrong).expect_err(wrong);
            assert!(said.contains(&format!("'{wrong}'")) && said.contains("e.g. 127.0.0.1"), "{said}");
            // A token makes no address out of it.
            assert_eq!(check_exposed_bind(wrong, &gen_api_token()), Err(said), "{wrong:?}");
        }
        let dir = tmp_dir("brackets");
        let mut cfg = base_config(&dir);
        cfg.server.bind_address = "[127.0.0.1]".into();
        assert!(cfg.validate().unwrap_err().contains("brackets"));
        let _ = fs::remove_dir_all(&dir);
    }

    fn base_config(dir: &std::path::Path) -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.paths.watch_folder = dir.join("watch").to_string_lossy().to_string();
        cfg.paths.target_folder = dir.join("target").to_string_lossy().to_string();
        fs::create_dir_all(&cfg.paths.watch_folder).unwrap();
        cfg
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("pt-bind-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn non_loopback_bind_is_rejected() {
        let dir = tmp_dir("nonloop");
        let mut cfg = base_config(&dir);
        cfg.server.bind_address = "0.0.0.0".into();
        let err = cfg.validate().expect_err("0.0.0.0 must not validate");
        assert!(err.contains("loopback"), "unexpected message: {}", err);

        cfg.server.bind_address = "127.0.0.1".into();
        assert!(cfg.validate().is_ok(), "loopback bind must validate");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Loopback installs start as they always did: a token the API would now
    /// refuse to store is still theirs to use.
    #[test]
    fn a_loopback_bind_is_never_refused_at_startup() {
        for bind in ["127.0.0.1", "::1", "localhost"] {
            for token in ["", "short", " padded token "] {
                assert!(check_exposed_bind(bind, token).is_ok(), "{bind} {token:?}");
            }
        }
        for bind in ["0.0.0.0", " 0.0.0.0 ", "::", "[::]", "192.168.1.10", "media-pc"] {
            assert!(check_exposed_bind(bind, "").is_err(), "{bind:?}");
            assert!(check_exposed_bind(bind, "short").is_err(), "{bind:?}");
            assert!(check_exposed_bind(bind, &gen_api_token()).is_ok(), "{bind:?}");
        }
    }

    #[test]
    fn allowed_origins_must_be_bare_origins() {
        let dir = tmp_dir("origins");
        let mut cfg = base_config(&dir);
        cfg.server.allowed_origins = vec!["localhost:5173".into()];
        assert!(cfg.validate().is_err());

        cfg.server.allowed_origins = vec!["http://localhost:5173/admin".into()];
        assert!(cfg.validate().is_err());

        cfg.server.allowed_origins = vec!["http://localhost:5173".into()];
        assert!(cfg.validate().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn allowed_hosts_must_be_plain_names() {
        let dir = tmp_dir("hosts");
        let mut cfg = base_config(&dir);
        for bad in ["", "http://media-pc", "media-pc:4353", "media-pc/", "*.lan", "a b"] {
            cfg.server.allowed_hosts = vec![bad.into()];
            assert!(cfg.validate().is_err(), "{bad:?}");
        }
        cfg.server.allowed_hosts = vec!["media-pc".into(), "media-pc.station.lan".into()];
        assert!(cfg.validate().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pt-val-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A config that validates cleanly, so each negative test below changes
    /// exactly one thing.
    fn good_config(dir: &Path) -> AppConfig {
        let mut cfg = AppConfig::default();
        let watch = dir.join("watch");
        fs::create_dir_all(&watch).unwrap();
        cfg.paths.watch_folder = watch.to_string_lossy().to_string();
        cfg.paths.target_folder = dir.join("target").to_string_lossy().to_string();
        cfg
    }

    #[test]
    fn baseline_config_is_valid() {
        let dir = tmp_dir("baseline");
        assert_eq!(good_config(&dir).validate(), Ok(()));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The profile container must be refused on every platform.
    ///
    /// `PUT /api/config` reaches `validate_media_root`, and
    /// `clean_source_after_success` deletes sources after a successful encode,
    /// so `watch_folder` pointed at the directory that holds every user's home
    /// is a remote-driven mass-deletion primitive (F-03). The rule existed but
    /// consulted only Windows environment variables, so it did nothing on a
    /// non-Windows host -- caught by CI, not by any local run.
    #[test]
    fn the_profile_container_is_refused_on_this_platform() {
        let profile = std::env::var("USERPROFILE")
            .ok()
            .or_else(|| std::env::var("HOME").ok());
        let Some(profile) = profile else {
            // Neither variable set (a bare container). Nothing to assert.
            return;
        };
        let Some(container) = Path::new(&profile).parent() else {
            return;
        };
        let container = container.to_string_lossy().to_string();
        if container.trim().is_empty() {
            return;
        }

        assert!(
            validate_media_root("watch_folder", &container).is_err(),
            "the profile container ({}) must be refused as a media root",
            container
        );
        assert!(
            validate_media_root("watch_folder", &profile).is_err(),
            "the profile directory itself ({}) must be refused too",
            profile
        );

        // ...but an ordinary folder inside the profile is fine. That is where
        // most people actually keep media, and refusing it would be useless.
        let inside = Path::new(&profile).join("Media").join("Ingest");
        assert!(
            validate_media_root("watch_folder", &inside.to_string_lossy()).is_ok(),
            "a folder inside the profile must still be allowed: {}",
            inside.display()
        );
    }

    #[test]
    fn ffmpeg_quantity_grammar() {
        for ok in ["15M", "320k", "5000000", "1.5M", "2G", "8m", "512K"] {
            assert!(is_valid_ffmpeg_quantity(ok), "{} should be valid", ok);
        }
        for bad in [
            "",
            "M",
            "15 M",
            "15MB",
            "-5M",
            "1.2.3M",
            "15M; rm -rf /",
            "$(whoami)",
            "0x10",
            "abc",
        ] {
            assert!(!is_valid_ffmpeg_quantity(bad), "{} should be invalid", bad);
        }
    }

    #[test]
    fn relative_and_root_media_paths_are_rejected() {
        let dir = tmp_dir("paths");

        let mut cfg = good_config(&dir);
        cfg.paths.watch_folder = "media/in".into();
        assert!(cfg.validate().is_err(), "relative watch_folder");

        let mut cfg = good_config(&dir);
        cfg.paths.watch_folder = if cfg!(windows) { "C:\\" } else { "/" }.into();
        assert!(cfg.validate().is_err(), "drive root watch_folder");

        let mut cfg = good_config(&dir);
        cfg.paths.target_folder = if cfg!(windows) { "D:\\" } else { "/" }.into();
        assert!(cfg.validate().is_err(), "drive root target_folder");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_and_profile_roots_are_rejected() {
        let dir = tmp_dir("system");

        if let Ok(sysroot) = std::env::var("SystemRoot") {
            let mut cfg = good_config(&dir);
            cfg.paths.watch_folder = sysroot.clone();
            assert!(cfg.validate().is_err(), "SystemRoot watch_folder");

            let mut cfg = good_config(&dir);
            cfg.paths.target_folder = format!("{}\\Temp\\out", sysroot);
            assert!(cfg.validate().is_err(), "inside SystemRoot target_folder");
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let mut cfg = good_config(&dir);
            cfg.paths.watch_folder = profile.clone();
            assert!(cfg.validate().is_err(), "user profile root watch_folder");

            // C:\Users — the F-03 mass-deletion example.
            if let Some(parent) = Path::new(&profile).parent() {
                let mut cfg = good_config(&dir);
                cfg.paths.watch_folder = parent.to_string_lossy().to_string();
                assert!(cfg.validate().is_err(), "profile container watch_folder");
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    /// A folder link: a junction on Windows (no privilege needed), a symlink
    /// elsewhere.
    fn link_dir(link: &Path, to: &Path) {
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(to)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(to, link).unwrap();
    }

    /// The rule is about the folder that gets watched and emptied, not about
    /// what it is called.
    #[test]
    fn a_link_does_not_hide_a_forbidden_folder() {
        let dir = tmp_dir("links");
        let system = if cfg!(windows) {
            PathBuf::from(std::env::var("SystemRoot").unwrap())
        } else {
            PathBuf::from("/etc")
        };
        let root = system.ancestors().last().unwrap().to_path_buf();
        link_dir(&dir.join("to_system"), &system);
        link_dir(&dir.join("to_root"), &root);
        fs::create_dir_all(dir.join("media")).unwrap();
        link_dir(&dir.join("to_media"), &dir.join("media"));

        for bad in ["to_system", "to_system/not/there/yet", "to_root"] {
            let mut cfg = good_config(&dir);
            cfg.paths.target_folder = dir.join(bad).to_string_lossy().to_string();
            assert!(cfg.check_settings().is_err(), "{bad}");
        }
        let mut cfg = good_config(&dir);
        cfg.paths.target_folder = dir.join("to_media").to_string_lossy().to_string();
        assert_eq!(cfg.check_settings(), Ok(()), "a link to an ordinary folder is fine");
        // The target does not exist yet, and still it is inside the watch folder.
        cfg.paths.watch_folder = dir.join("media").to_string_lossy().to_string();
        cfg.paths.target_folder = dir.join("to_media/out").to_string_lossy().to_string();
        assert!(cfg.check_settings().is_err(), "overlap through a link");

        // The links first: removing a tree must not go through them.
        for link in ["to_system", "to_root", "to_media"] {
            let link = dir.join(link);
            let _ = if cfg!(windows) { fs::remove_dir(&link) } else { fs::remove_file(&link) };
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The program's own folder under its 8.3 name, where the volume has them.
    #[cfg(windows)]
    #[test]
    fn a_short_name_does_not_hide_a_forbidden_folder() {
        for short in ["C:/PROGRA~1/Media", "C:/PROGRA~2/Media"] {
            if !Path::new(short).parent().unwrap().exists() {
                continue;
            }
            assert!(validate_media_root("watch_folder", short).is_err(), "{short}");
        }
    }

    /// A NAS that is still starting is not a wrong setting.
    #[test]
    fn a_missing_watch_folder_is_told_apart_from_a_wrong_setting() {
        let dir = tmp_dir("missing_watch");
        let mut cfg = good_config(&dir);
        cfg.paths.watch_folder = dir.join("nas").to_string_lossy().to_string();
        assert_eq!(cfg.check_settings(), Ok(()));
        assert!(cfg.check_watch_folder().is_err());
        assert!(cfg.validate().is_err(), "saving it is still refused");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlapping_watch_and_target_are_rejected() {
        let dir = tmp_dir("overlap");

        // Equal.
        let mut cfg = good_config(&dir);
        cfg.paths.target_folder = cfg.paths.watch_folder.clone();
        assert!(cfg.validate().is_err(), "watch == target");

        // Target inside watch — the F-14 re-ingest loop.
        let mut cfg = good_config(&dir);
        cfg.paths.target_folder = Path::new(&cfg.paths.watch_folder)
            .join("out")
            .to_string_lossy()
            .to_string();
        assert!(cfg.validate().is_err(), "target inside watch");

        // Watch inside target.
        let mut cfg = good_config(&dir);
        let nested = dir.join("target").join("in");
        fs::create_dir_all(&nested).unwrap();
        cfg.paths.watch_folder = nested.to_string_lossy().to_string();
        assert!(cfg.validate().is_err(), "watch inside target");

        // Sibling prefixes must still be allowed: /media/in vs /media/input.
        let mut cfg = good_config(&dir);
        let sibling = dir.join("watchx");
        fs::create_dir_all(&sibling).unwrap();
        cfg.paths.watch_folder = sibling.to_string_lossy().to_string();
        cfg.paths.target_folder = dir.join("watch").to_string_lossy().to_string();
        assert!(cfg.validate().is_ok(), "sibling prefix must be allowed");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ffmpeg_bound_strings_are_validated() {
        let dir = tmp_dir("ffstrings");

        let mut cfg = good_config(&dir);
        cfg.encoding.tune = "nonsense".into();
        assert!(cfg.validate().is_err(), "tune");

        let mut cfg = good_config(&dir);
        cfg.encoding.tune = "film".into();
        assert!(cfg.validate().is_ok(), "valid tune");

        let mut cfg = good_config(&dir);
        cfg.encoding.probesize = "lots".into();
        assert!(cfg.validate().is_err(), "probesize");

        let mut cfg = good_config(&dir);
        cfg.encoding.analyzeduration = "-1".into();
        assert!(cfg.validate().is_err(), "analyzeduration");

        let mut cfg = good_config(&dir);
        cfg.encoding.audio_bitrate = "320 kbps".into();
        assert!(cfg.validate().is_err(), "audio_bitrate");

        let mut cfg = good_config(&dir);
        cfg.profile_a.maxrate = "15M -f null -".into();
        assert!(cfg.validate().is_err(), "profile_a.maxrate");

        let mut cfg = good_config(&dir);
        cfg.profile_c.bufsize = "".into();
        assert!(cfg.validate().is_err(), "profile_c.bufsize");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingestion_and_logging_bounds() {
        let dir = tmp_dir("bounds");

        let mut cfg = good_config(&dir);
        cfg.ingestion.settle_secs = 3601;
        assert!(cfg.validate().is_err(), "settle_secs");

        let mut cfg = good_config(&dir);
        cfg.ingestion.poll_secs = 0;
        assert!(cfg.validate().is_err(), "poll_secs 0");

        let mut cfg = good_config(&dir);
        cfg.ingestion.max_concurrency = 65;
        assert!(cfg.validate().is_err(), "max_concurrency");

        let mut cfg = good_config(&dir);
        cfg.ingestion.max_attempts = 11;
        assert!(cfg.validate().is_err(), "max_attempts");

        let mut cfg = good_config(&dir);
        cfg.ingestion.retry_delay_ms = 600_001;
        assert!(cfg.validate().is_err(), "retry_delay_ms");

        let mut cfg = good_config(&dir);
        cfg.ingestion.stable_polls_min = 101;
        assert!(cfg.validate().is_err(), "stable_polls_min");

        let mut cfg = good_config(&dir);
        cfg.server.web_port = 0;
        assert!(cfg.validate().is_err(), "web_port 0");

        let mut cfg = good_config(&dir);
        cfg.logging.level = "verbose".into();
        assert!(cfg.validate().is_err(), "logging.level");

        let mut cfg = good_config(&dir);
        cfg.logging.level = "DEBUG".into();
        assert!(cfg.validate().is_ok(), "logging.level is case-insensitive");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_explicit_legacy_mode_is_kept_and_the_old_key_still_parses() {
        let cfg: AppConfig = toml::from_str(
            r#"
[paths]
watch_folder = "C:/in"
target_folder = "C:/out"

[audio_policy]
mode = "legacy_v1_encode"
preserve_original_track = true
"#,
        )
        .unwrap();
        let pol = cfg.effective_audio_policy();
        assert_eq!(pol.mode, AudioMode::LegacyV1Encode);
        assert!(pol.preserve_original, "the alias must land on the real field");

        // A section that omits `mode` gets the new default.
        let cfg: AppConfig = toml::from_str(
            "[paths]
watch_folder = \"C:/in\"
target_folder = \"C:/out\"
[audio_policy]
codec = \"aac\"
",
        )
        .unwrap();
        assert_eq!(cfg.effective_audio_policy().mode, AudioMode::EbuR128);
        assert!(AudioMode::EbuR128.normalizes() && AudioMode::AtscA85.normalizes());
        assert!(!AudioMode::PassthroughValidate.normalizes() && AudioMode::PassthroughValidate.measures());
        assert!(!AudioMode::AnalyzeOnly.normalizes() && AudioMode::AnalyzeOnly.measures());
        assert!(!AudioMode::LegacyV1Encode.measures());
    }

    #[test]
    fn audio_policy_strings_are_validated() {
        let dir = tmp_dir("audiopol");

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.codec = "flac".into();
        cfg.audio_policy = Some(pol);
        assert!(cfg.validate().is_err(), "codec");

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.bitrate = "loud".into();
        cfg.audio_policy = Some(pol);
        assert!(cfg.validate().is_err(), "bitrate");

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.channel_layout = Some("quadraphonic".into());
        cfg.audio_policy = Some(pol);
        assert!(cfg.validate().is_err(), "channel_layout");

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.channel_layout = Some("5.1(side)".into());
        cfg.audio_policy = Some(pol);
        assert!(
            cfg.validate().is_err(),
            "a multichannel layout without preserve_original is never honoured"
        );

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.channel_layout = Some("5.1(side)".into());
        pol.preserve_original = true;
        cfg.audio_policy = Some(pol);
        assert!(cfg.validate().is_ok(), "valid channel_layout");

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.channel_layout = Some("mono".into());
        cfg.audio_policy = Some(pol);
        assert!(cfg.validate().is_err(), "mono layout with channels = 2");

        let mut cfg = good_config(&dir);
        let mut pol = cfg.effective_audio_policy();
        pol.channels = 6;
        cfg.audio_policy = Some(pol);
        assert!(cfg.validate().is_err(), "channels must be 1 or 2");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_does_not_create_the_target_directory() {
        let dir = tmp_dir("noside");
        let cfg = good_config(&dir);
        let target = PathBuf::from(&cfg.paths.target_folder);
        assert!(!target.exists());
        assert!(cfg.validate().is_ok());
        assert!(
            !target.exists(),
            "validate() must be pure; directory creation belongs to start_processing_loop"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_to_writes_atomically_and_leaves_no_temp_file() {
        let dir = tmp_dir("save");
        let cfg = good_config(&dir);
        let path = dir.join("config.toml");
        cfg.save_to(&path).unwrap();
        assert!(path.exists());
        assert!(!dir.join("config.toml.tmp").exists());
        let reloaded: AppConfig = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(reloaded.paths.watch_folder, cfg.paths.watch_folder);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn several_input_folders_with_rules() {
        let dir = std::env::temp_dir().join(format!("pt-inputs-{}", uuid::Uuid::new_v4()));
        let mut cfg = good_config(&dir);
        let folder = |path: PathBuf| InputFolder { path: path.to_string_lossy().into_owned(), ..Default::default() };
        let main = PathBuf::from(&cfg.paths.watch_folder);
        let nas = dir.join("nas");
        assert_eq!(cfg.watch_roots(), std::slice::from_ref(&main));
        assert_eq!(cfg.rule_for(&main.join("a.mov")), None);

        cfg.input_folders = vec![
            InputFolder { content_type: Some("spot".into()), ..folder(main.join("spots")) },
            InputFolder { priority: Some(crate::air_guard::Priority::High), ..folder(main.join("spots").join("urgent")) },
            InputFolder { folder: Some("/Series".into()), ..folder(nas.clone()) },
        ];
        cfg.check_settings().unwrap();
        assert_eq!(cfg.watch_roots(), [main.clone(), nas.clone()], "a subfolder is walked already");
        let rule = |p: PathBuf| cfg.rule_for(&p).map(|r| r.path.clone());
        assert_eq!(rule(main.join("a.mov")), None);
        assert_eq!(rule(main.join("spots").join("x").join("a.mov")).as_ref(), Some(&cfg.input_folders[0].path));
        assert_eq!(rule(main.join("spots").join("urgent").join("a.mov")).as_ref(), Some(&cfg.input_folders[1].path));
        assert_eq!(rule(main.join("spots2").join("a.mov")), None);
        assert_eq!(rule(nas.join("a.mov")).as_ref(), Some(&cfg.input_folders[2].path));
        assert_eq!(cfg.watch_root_of(&nas.join("a.mov")).as_ref(), Some(&nas));
        assert_eq!(cfg.watch_root_of(&main.join("spots").join("a.mov")).as_ref(), Some(&main));
        assert_eq!(cfg.watch_root_of(&dir.join("else").join("a.mov")), None);

        // One that is away does not stop the others, the main one included.
        assert!(!nas.exists());
        cfg.check_watch_folder().unwrap();
        std::fs::create_dir_all(&nas).unwrap();
        std::fs::remove_dir_all(&main).unwrap();
        cfg.check_watch_folder().unwrap();
        std::fs::remove_dir_all(&nas).unwrap();
        cfg.check_watch_folder().unwrap_err();

        // It survives the file, and a file without it reads as before.
        let toml = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&toml).unwrap();
        assert_eq!(back.input_folders, cfg.input_folders);
        assert!(AppConfig::unknown_keys(&toml::from_str(&toml).unwrap()).is_empty());
        let typo = toml::from_str("[[input_folders]]\npath = 'D:/a'\ncontent-type = 'spot'\n").unwrap();
        assert_eq!(AppConfig::unknown_keys(&typo), ["input_folders.content-type"]);
        cfg.input_folders.clear();
        assert!(!toml::to_string_pretty(&cfg).unwrap().contains("input_folders"));

        let target = PathBuf::from(&cfg.paths.target_folder);
        for bad in [
            folder(target.join("in")),
            folder(target.parent().unwrap().to_path_buf()),
            folder("relative".into()),
            InputFolder { content_type: Some("SPOT".into()), ..folder(nas.clone()) },
            InputFolder { folder: Some("Spots".into()), ..folder(nas.clone()) },
            InputFolder { priority: Some(crate::air_guard::Priority::Now), ..folder(nas.clone()) },
        ] {
            cfg.input_folders = vec![bad.clone()];
            assert!(cfg.check_settings().is_err(), "{bad:?}");
        }
        cfg.input_folders = vec![folder(nas.clone()), folder(nas)];
        assert!(cfg.check_settings().is_err(), "twice");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The walk of a folder does not enter a junction in it, which is how a
    /// share or another disk gets a place inside the watch folder.
    #[cfg(windows)]
    #[test]
    fn a_junction_inside_a_watched_folder_is_watched_by_itself() {
        let dir = std::env::temp_dir().join(format!("pt-junction-{}", uuid::Uuid::new_v4()));
        let mut cfg = good_config(&dir);
        let main = PathBuf::from(&cfg.paths.watch_folder);
        let (far, link, again) = (dir.join("far"), main.join("nas"), main.join("again"));
        std::fs::create_dir_all(&far).unwrap();
        for l in [&link, &again] {
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(l).arg(&far).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        let folder = |path: &Path| InputFolder { path: path.to_string_lossy().into_owned(), ..Default::default() };
        cfg.input_folders = vec![folder(&link), folder(&again)];
        assert_eq!(cfg.watch_roots(), [main.clone(), link.clone()], "two names of one folder are one");
        assert_eq!(cfg.rule_by_name(&link.join("a.mov")), Some(&cfg.input_folders[0]));
        assert!(cfg.rule_for(&far.join("a.mov")).is_some(), "by its own name");

        // The folder the watched one leads to, by its own name: its files arrive as
        // files of the watched one, and the closest rule is still the one.
        cfg.input_folders = vec![folder(&link), folder(&far.join("spots"))];
        std::fs::create_dir(far.join("spots")).unwrap();
        let file = link.join("spots").join("a.mov");
        assert_eq!(cfg.rule_by_name(&file), Some(&cfg.input_folders[0]), "nobody has looked yet");
        let run = cfg.clone().for_a_run();
        assert_eq!(run.watch_roots(), [main.clone(), link.clone()]);
        assert_eq!(run.rule_by_name(&file), Some(&cfg.input_folders[1]));
        assert_eq!(run.rule_by_name(&link.join("b.mov")), Some(&cfg.input_folders[0]));
        assert_eq!(run.rule_by_name(&link.join("spots2").join("b.mov")), Some(&cfg.input_folders[0]));
        assert_eq!(cfg.rule_by_name(&file), Some(&cfg.input_folders[0]), "the settings page has its own copy");
        std::fs::remove_dir(far.join("spots")).unwrap();
        cfg.input_folders.pop();
        std::fs::remove_dir(&far).unwrap();
        assert_eq!(cfg.watch_roots(), [main.clone(), link.clone()], "away now");

        // Another way to write a folder is no second one.
        cfg.input_folders = vec![folder(&PathBuf::from(main.to_string_lossy().to_uppercase().replace('\\', "/") + "/"))];
        assert_eq!(cfg.watch_roots(), [main]);
        for l in [link, again] {
            std::fs::remove_dir(l).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

    #[test]
    fn generated_tokens_are_long_unique_and_url_safe() {
        let a = gen_api_token();
        let b = gen_api_token();
        assert_ne!(a, b, "tokens must not repeat");
        assert!(
            a.len() >= MIN_API_TOKEN_LEN,
            "token too short: {} chars",
            a.len()
        );
        assert!(
            a.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "token must be URL-safe: {}",
            a
        );
    }

    #[test]
    fn token_comparison_rejects_mismatches() {
        let t = gen_api_token();
        assert!(tokens_match(&t, &t));
        assert!(!tokens_match(&t, ""));
        assert!(!tokens_match(&t, &t[..t.len() - 1]));
        let mut wrong = t.clone();
        wrong.pop();
        wrong.push(if t.ends_with('A') { 'B' } else { 'A' });
        assert!(!tokens_match(&t, &wrong), "same length, different content");
    }

    fn token_config(dir: &Path) -> AppConfig {
        let mut cfg = AppConfig::default();
        let watch = dir.join("watch");
        fs::create_dir_all(&watch).unwrap();
        cfg.paths.watch_folder = watch.to_string_lossy().to_string();
        cfg.paths.target_folder = dir.join("target").to_string_lossy().to_string();
        cfg
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pt-tok-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn non_loopback_bind_requires_a_token() {
        let dir = tmp("bind");
        let mut cfg = token_config(&dir);
        cfg.server.bind_address = "0.0.0.0".into();
        let err = cfg.validate().expect_err("0.0.0.0 without a token");
        assert!(err.contains("api_token"), "unexpected message: {}", err);

        cfg.server.api_token = gen_api_token();
        assert!(
            cfg.validate().is_ok(),
            "0.0.0.0 with a token must be allowed"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn weak_or_malformed_tokens_are_rejected() {
        let dir = tmp("weak");

        let mut cfg = token_config(&dir);
        cfg.server.api_token = "short".into();
        assert!(cfg.validate().is_err(), "too short");

        let mut cfg = token_config(&dir);
        cfg.server.api_token = format!(" {} ", gen_api_token());
        assert!(cfg.validate().is_err(), "surrounding whitespace");

        let mut cfg = token_config(&dir);
        cfg.server.api_token = "a b".repeat(20);
        assert!(cfg.validate().is_err(), "contains spaces");

        let mut cfg = token_config(&dir);
        cfg.server.api_token = gen_api_token();
        assert!(cfg.validate().is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
