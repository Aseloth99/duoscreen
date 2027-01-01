//! Self-update against macik.com.tr:
//!
//!   GET /api/updates/check?appName=SampleApp&currentVersion=x.y.z&...
//!   -> { updateAvailable, version, download_url, release_notes, isMandatory, fileSize, checksum, notice }
//!
//! The request carries the app's name and its version, nothing else. An app the server does not know yet answers
//! `{"updateAvailable":false,"notice":null}`, which is simply "up to date".
//!
//! Three separate steps: `check` only asks (it returns an `Offer` for the UI), `download` fetches the exe in the
//! background (progress, cancellable) and `install_and_relaunch` swaps the running exe for the new one. Nothing is
//! installed unless the download came from an allowed https host, is a Windows executable for this CPU and matches
//! the server's SHA-256 (when the server sent one: an install the user asked for may go without, then the announced
//! size must match; an automatic one never goes without, see lib.rs).
//!
//! The running exe can be renamed on Windows, so installing = write `<exe>.new`, rename the exe to `<exe>.old`, rename
//! `.new` to the exe, start it with the same arguments. Any failure leaves the working exe where it was. The previous
//! version then waits in `%LOCALAPPDATA%\SampleApp\update` until the new one has run for a minute
//! (`startup_guard`, `confirm_healthy`): a new version that keeps dying at start is rolled back. The folder and its
//! files (`previous.exe`, `boot`, `skip`) are the ones the 1.x versions use, so 2.0 started by a 1.x update is on the
//! same probation and a 2.0 that would not start puts 1.x back.
//!
//! The reply may also carry an announcement (`notice`, remote_notice.rs): it is kept for the window (`take_notice`).

use serde::Serialize;
use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CHECK_URL: &str = "https://macik.com.tr/api/updates/check";
const ALLOWED_HOSTS: [&str; 1] = ["macik.com.tr"];
/// The downloaded exe (the biggest of ours is ~75 MB; anything near this is not ours).
const MAX_PKG: u64 = 300 * 1024 * 1024;
/// Release notes are shown in a small box; a server that sends a book gets cut.
const MAX_NOTES: usize = 20_000;
const MAX_REDIRECTS: usize = 3;

// ------------------------------------------------------------------ errors

/// Everything that can go wrong between "the user pressed Update" and "the new exe is in place". The UI gets
/// `ui()` (`code` or `code: detail`) and puts the code into a sentence of the chosen language.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdErr {
    /// The user stopped the download.
    Cancelled,
    /// The file is not what the server announced (SHA-256).
    Checksum,
    /// No SHA-256 from the server and the size is not the announced one.
    Size,
    TooLarge,
    /// The download is not a Windows executable.
    Package(String),
    /// The exe is built for another CPU architecture.
    Arch,
    /// The folder of the exe can't be written to (read-only drive, Program Files, ...).
    NotWritable(String),
    /// A download address outside macik.com.tr.
    Url,
    Http(u16),
    Network(String),
    Io(String),
}

impl UpdErr {
    pub fn ui(&self) -> String {
        match self {
            UpdErr::Cancelled => "cancelled".into(),
            UpdErr::Checksum => "checksum".into(),
            UpdErr::Size => "size".into(),
            UpdErr::TooLarge => "too_large".into(),
            UpdErr::Package(d) => format!("package: {d}"),
            UpdErr::Arch => "arch".into(),
            UpdErr::NotWritable(d) => format!("not_writable: {d}"),
            UpdErr::Url => "url".into(),
            UpdErr::Http(c) => format!("http: {c}"),
            UpdErr::Network(d) => format!("network: {d}"),
            UpdErr::Io(d) => format!("io: {d}"),
        }
    }
}

impl std::fmt::Display for UpdErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdErr::Cancelled => write!(f, "cancelled"),
            UpdErr::Checksum => write!(f, "checksum mismatch"),
            UpdErr::Size => write!(f, "size mismatch"),
            UpdErr::TooLarge => write!(f, "download too large"),
            UpdErr::Package(d) => write!(f, "bad package: {d}"),
            UpdErr::Arch => write!(f, "update is built for another CPU architecture"),
            UpdErr::NotWritable(d) => write!(f, "cannot write next to the app: {d}"),
            UpdErr::Url => write!(f, "untrusted url"),
            UpdErr::Http(c) => write!(f, "http {c}"),
            UpdErr::Network(d) => write!(f, "{d}"),
            UpdErr::Io(d) => write!(f, "{d}"),
        }
    }
}

impl From<std::io::Error> for UpdErr {
    fn from(e: std::io::Error) -> Self {
        UpdErr::Io(e.to_string())
    }
}

// ------------------------------------------------------------------ the server's answer

/// What the server offers (what the UI shows in Settings > Updates). The address and the checksum stay in Rust.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub version: String,
    /// Release notes as the server wrote them: plain text, possibly several versions as "version\nnote" blocks
    /// separated by blank lines (the UI splits them, src/lib/updates.ts).
    pub notes: String,
    /// Download size in bytes, when the server said.
    pub size: Option<u64>,
    #[serde(skip)]
    pub url: String,
    /// SHA-256 of the exe (64 lower-case hex digits). None = the server sent none (or garbage).
    #[serde(skip)]
    pub sha256: Option<String>,
    pub mandatory: bool,
}

/// An exe that is on disk (`%TEMP%\SampleApp_Update.pkg`) and was checked while it came in.
#[derive(Debug, Clone, PartialEq)]
pub struct Downloaded {
    pub version: String,
    pub path: PathBuf,
    /// SHA-256 of the file as downloaded; checked again right before installing (it may wait for hours, until a
    /// sharing session ends).
    pub sha256: String,
}

#[derive(Debug)]
struct Reply {
    available: bool,
    version: Option<String>,
    url: Option<String>,
    notes: String,
    size: Option<u64>,
    sha256: Option<String>,
    mandatory: bool,
    /// Optional announcement (validated by `remote_notice::parse_notice`).
    notice: Option<Value>,
}

/// First of the names that is present and not null.
fn field<'a>(v: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|n| v.get(*n)).filter(|x| !x.is_null())
}

/// `true`, "true", "1", "yes", 1 ... anything else (also a missing / null / odd value) is false.
fn as_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => matches!(s.trim().to_lowercase().as_str(), "true" | "1" | "yes" | "evet"),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => false,
    }
}

fn as_text(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

/// A byte count that may come as a number, a decimal number or a string; 0, negative or garbage = unknown.
fn as_size(v: &Value) -> Option<u64> {
    let float = |f: f64| (f.is_finite() && f >= 1.0).then_some(f as u64);
    let n = match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().and_then(float)),
        Value::String(s) => {
            let t = s.trim();
            t.parse::<u64>().ok().or_else(|| t.parse::<f64>().ok().and_then(float))
        }
        _ => None,
    }?;
    (n > 0).then_some(n)
}

/// Release notes: a string, or a list of strings (one per line); anything else is no notes. Cut at `MAX_NOTES`.
fn as_notes(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    s.trim().chars().take(MAX_NOTES).collect()
}

/// A reply that is not a JSON object is not a reply at all (an error page, `null`, a list...).
fn parse_reply(v: &Value) -> Option<Reply> {
    if !v.is_object() {
        return None;
    }
    Some(Reply {
        available: field(v, &["updateAvailable", "update_available"]).is_some_and(as_bool),
        version: field(v, &["version"]).and_then(as_text),
        url: field(v, &["download_url", "downloadUrl"]).and_then(as_text),
        notes: field(v, &["release_notes", "releaseNotes"]).map(as_notes).unwrap_or_default(),
        size: field(v, &["fileSize", "file_size"]).and_then(as_size),
        sha256: field(v, &["checksum"]).and_then(Value::as_str).and_then(normalize_checksum),
        mandatory: field(v, &["isMandatory", "is_mandatory"]).is_some_and(as_bool),
        notice: v.get("notice").filter(|n| !n.is_null()).cloned(),
    })
}

/// The announcement of the last check that worked (None: there was none). The window shows it (remote_notice.rs).
static NOTICE: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

pub fn last_notice() -> Option<Value> {
    NOTICE.lock().ok().and_then(|n| n.clone())
}

/// The offer for this PC, or None (no update, not newer, no address, or a version that had to be rolled back).
/// The address is not judged here (`check` does, so the failure can be reported).
fn make_offer(reply: Reply, current: &str, skipped: Option<&str>) -> Option<Offer> {
    if !reply.available {
        return None;
    }
    let (version, url) = (reply.version?, reply.url?);
    let version = version.trim_start_matches(['v', 'V']).to_string();
    if !is_newer(&version, current) {
        return None;
    }
    // A version that already had to be rolled back (it kept dying here) is not offered again.
    if skipped == Some(version.as_str()) {
        return None;
    }
    Some(Offer { version, notes: reply.notes, size: reply.size, url, sha256: reply.sha256, mandatory: reply.mandatory })
}

/// https only, host must be an allowed domain or one of its subdomains, no credentials / odd ports.
pub fn validate_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw.trim()) else { return false };
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    if u.port().is_some_and(|p| p != 443) {
        return false;
    }
    let Some(host) = u.host_str().map(str::to_lowercase) else { return false };
    ALLOWED_HOSTS.iter().any(|a| host == *a || host.ends_with(&format!(".{a}")))
}

/// Accepts `sha256:` prefix, spaces, upper case; anything that isn't 64 hex digits is None.
pub fn normalize_checksum(v: &str) -> Option<String> {
    let t = v.trim().to_lowercase();
    let t = t.strip_prefix("sha256:").unwrap_or(&t).trim().to_string();
    (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())).then_some(t)
}

fn parse_version(v: &str) -> Option<Vec<u64>> {
    v.trim().trim_start_matches(['v', 'V']).split('.').map(|p| p.parse().ok()).collect()
}

/// `latest` is a higher version than `current` ("1.0.10" > "1.0.9", "1.1" > "1.0.9", "1.0.0" == "1.0").
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

// ------------------------------------------------------------------ talking to the server

/// The check reply is a few hundred bytes; the download is ~10 MB and may come over a slow link.
const CHECK_BODY: Duration = Duration::from_secs(30);
const DOWNLOAD_BODY: Duration = Duration::from_secs(20 * 60);

/// `body` = time allowed for receiving the response body (connecting and the headers have their own limits).
fn agent(body: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(body))
        // Redirects are followed by hand so every hop can be validated.
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(format!("AppUpp/1.0 {}-UpdateChecker", crate::app().name))
        .build()
        .into()
}

/// Which addresses may be fetched: `validate_url` in the app; the tests allow their local mock server.
type Allow<'a> = &'a dyn Fn(&str) -> bool;

/// GET with manual, validated redirects.
fn get(agent: &ureq::Agent, start: &str, allow: Allow) -> Result<ureq::http::Response<ureq::Body>, UpdErr> {
    let mut url = start.to_string();
    for _ in 0..=MAX_REDIRECTS {
        if !allow(&url) {
            return Err(UpdErr::Url);
        }
        let resp = agent.get(&url).call().map_err(|e| UpdErr::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|h| h.to_str().ok())
                .ok_or_else(|| UpdErr::Network("redirect without location".into()))?;
            url = url::Url::parse(&url)
                .and_then(|base| base.join(loc))
                .map_err(|e| UpdErr::Network(e.to_string()))?
                .to_string();
            continue;
        }
        if status != 200 {
            return Err(UpdErr::Http(status));
        }
        return Ok(resp);
    }
    Err(UpdErr::Network("too many redirects".into()))
}

/// Pauses before the second and third attempt of a check. Some networks lose DNS or the connection for a few
/// seconds (measured Nov 2026 on the user's PC: one host name failed instantly for 6-18 s, then resolved again); a
/// check that lands in such a moment asks again instead of reporting "could not check" at once.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(8)];

/// Worth asking again in a few seconds: a network failure (DNS, connection, timeout) or the server's 5xx / 408 /
/// 429. Never an untrusted address or another 4xx.
fn is_transient(e: &UpdErr) -> bool {
    match e {
        UpdErr::Network(_) => true,
        UpdErr::Http(c) => *c == 408 || *c == 429 || (500..=599).contains(c),
        _ => false,
    }
}

/// Runs `attempt`; after a transient failure waits the next delay and tries again. Returns the last result.
fn with_retry<T>(
    delays: &[Duration],
    mut sleep: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Result<T, UpdErr>,
) -> Result<T, UpdErr> {
    let mut waits = delays.iter();
    loop {
        match attempt() {
            Err(e) if is_transient(&e) => match waits.next() {
                Some(d) => sleep(*d),
                None => return Err(e),
            },
            done => return done,
        }
    }
}

/// Ask the server whether there is a newer version. Only asks: nothing is downloaded. Ok(None) = up to date (also
/// the answer for an app the server does not know yet).
pub fn check(current: &str) -> Result<Option<Offer>, String> {
    let skipped = skipped_version();
    check_at(CHECK_URL, current, &agent(CHECK_BODY), &validate_url, &RETRY_DELAYS, std::thread::sleep, skipped.as_deref())
}

/// `check` against any server (`base` = the check address without the query).
#[allow(clippy::too_many_arguments)]
fn check_at(
    base: &str,
    current: &str,
    agent: &ureq::Agent,
    allow: Allow,
    delays: &[Duration],
    sleep: impl FnMut(Duration),
    skipped: Option<&str>,
) -> Result<Option<Offer>, String> {
    // The app's name and its version, nothing else.
    let url = format!("{base}?appName={}&currentVersion={current}", crate::app().name);
    let text = with_retry(delays, sleep, || {
        let mut resp = get(agent, &url, allow)?;
        resp.body_mut().read_to_string().map_err(|e| UpdErr::Network(e.to_string()))
    })
    .map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_str(&text).map_err(|_| "the update server sent an unexpected reply".to_string())?;
    let mut reply = parse_reply(&body).ok_or("the update server sent an unexpected reply")?;
    if let Ok(mut n) = NOTICE.lock() {
        *n = reply.notice.take();
    }
    let offer = make_offer(reply, current, skipped);
    if let Some(o) = &offer
        && !allow(&o.url) {
            return Err(format!("server offered an untrusted download url: {}", o.url));
        }
    Ok(offer)
}

// ------------------------------------------------------------------ downloading

/// Lets an action through at most once per `every` (the download reports its progress to the UI ~5 times a second).
pub struct Throttle {
    every: Duration,
    last: Option<Instant>,
}

impl Throttle {
    pub fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    pub fn due(&mut self, now: Instant) -> bool {
        if self.last.is_none_or(|l| now.saturating_duration_since(l) >= self.every) {
            self.last = Some(now);
            return true;
        }
        false
    }
}

/// A Windows executable starts with `MZ`. Anything else (an HTML error page with status 200, say) is refused at the
/// first bytes.
fn looks_like_exe(head: &[u8]) -> bool {
    head.starts_with(b"MZ")
}

fn package_path() -> PathBuf {
    package_path_for(crate::app().env("HOME"))
}

/// A copy started with `SAMPLEAPP_HOME` keeps its download there: its clean-up at the start must not take away what
/// the SampleApp installed on the same PC has downloaded and holds ready.
fn package_path_for(home: Option<std::ffi::OsString>) -> PathBuf {
    home.map_or_else(std::env::temp_dir, PathBuf::from).join(format!("{}_Update.pkg", crate::app().name))
}

/// A download (or half of one) that an earlier run left in %TEMP% (the app was quit while it waited for the session
/// to end, or while it was coming in) is no use to anybody. Called once at start-up.
pub fn remove_stale_download() {
    remove_package_files(&package_path());
}

fn remove_package_files(pkg: &Path) {
    let _ = std::fs::remove_file(pkg);
    let _ = std::fs::remove_file(with_suffix(pkg, ".part"));
}

fn sha_hex(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Limits<'a> {
    /// The server's SHA-256, if it sent one.
    sha256: Option<&'a str>,
    /// The announced size; only judged when there is no SHA-256 (a matching hash says it all).
    size: Option<u64>,
    /// What the UI gets as the total (Content-Length, else the announced size, else 0 = unknown).
    total_hint: u64,
    max: u64,
}

/// Copies `reader` into `part`, hashing on the way. Stops at once for a stop request, a file that is not an exe (an
/// error page, say: no point in downloading the rest), or more than `max` bytes. Returns the SHA-256.
fn stream_to_file(
    reader: &mut dyn Read,
    part: &Path,
    lim: &Limits,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<String, UpdErr> {
    let mut file = std::fs::File::create(part)?;
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let (mut buf, mut total) = (vec![0u8; 64 * 1024], 0u64);
    let mut head: Vec<u8> = Vec::with_capacity(2);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(UpdErr::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(|e| UpdErr::Network(e.to_string()))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > lim.max {
            return Err(UpdErr::TooLarge);
        }
        if head.len() < 2 {
            head.extend_from_slice(&buf[..n.min(2 - head.len())]);
            if head.len() == 2 && !looks_like_exe(&head) {
                return Err(UpdErr::Package("not an exe".into()));
            }
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])?;
        progress(total, lim.total_hint);
    }
    file.flush()?;
    if !looks_like_exe(&head) {
        return Err(UpdErr::Package(if total == 0 { "empty".into() } else { "not an exe".into() }));
    }
    progress(total, total);
    let actual = hex(hasher.finish().as_ref());
    match (lim.sha256, lim.size) {
        (Some(expect), _) if actual != expect => Err(UpdErr::Checksum),
        (Some(_), _) => Ok(actual),
        (None, Some(size)) if size != total => Err(UpdErr::Size),
        (None, _) => Ok(actual),
    }
}

/// Fetches the offered exe into `%TEMP%\SampleApp_Update.pkg` (written as `.part` first). `progress(done, total)` is
/// called for every chunk (the caller thins it out); `cancel` stops it. Total is 0 when nobody knows the size.
pub fn download(offer: &Offer, cancel: &AtomicBool, progress: impl FnMut(u64, u64)) -> Result<Downloaded, UpdErr> {
    download_to(offer, &package_path(), &agent(DOWNLOAD_BODY), &validate_url, cancel, progress)
}

/// `download` into any file, from any server `allow` lets through. On any error neither `pkg` nor its `.part` is left.
fn download_to(
    offer: &Offer,
    pkg: &Path,
    agent: &ureq::Agent,
    allow: Allow,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> Result<Downloaded, UpdErr> {
    if !allow(&offer.url) {
        return Err(UpdErr::Url);
    }
    if offer.size.is_some_and(|s| s > MAX_PKG) {
        return Err(UpdErr::TooLarge);
    }
    let part = with_suffix(pkg, ".part");
    // A fresh address every time: no cache between us and the server may hand out an older exe.
    let url = format!("{}{}_t={}", offer.url, if offer.url.contains('?') { "&" } else { "?" }, now_secs());
    let mut resp = get(agent, &url, allow)?;
    let total_hint = resp.body().content_length().or(offer.size).unwrap_or(0);
    if total_hint > MAX_PKG {
        return Err(UpdErr::TooLarge);
    }
    let lim = Limits { sha256: offer.sha256.as_deref(), size: offer.size, total_hint, max: MAX_PKG };
    let sha = {
        let mut reader = resp.body_mut().as_reader();
        stream_to_file(&mut reader, &part, &lim, cancel, &mut progress)
    };
    let sha = match sha {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    let _ = std::fs::remove_file(pkg);
    if let Err(e) = std::fs::rename(&part, pkg) {
        let _ = std::fs::remove_file(&part);
        return Err(e.into());
    }
    Ok(Downloaded { version: offer.version.clone(), path: pkg.to_path_buf(), sha256: sha })
}

/// The folder of the exe must take the new exe (`.new` next to it): better to find out before downloading.
pub fn check_writable(exe: &Path) -> Result<(), UpdErr> {
    let dir = exe.parent().ok_or_else(|| UpdErr::NotWritable("no folder".into()))?;
    let probe = dir.join(format!("{}.write-test", crate::app().name));
    let result = std::fs::File::create(&probe).and_then(|mut f| f.write_all(b"x"));
    let _ = std::fs::remove_file(&probe);
    result.map_err(|e| UpdErr::NotWritable(e.to_string()))
}

// ------------------------------------------------------------------ installing

/// The CPU architecture a Windows executable was built for (IMAGE_FILE_HEADER.Machine):
/// 0x8664 = x64, 0xAA64 = ARM64, 0x014C = x86. `None` when the bytes are not a PE file.
pub fn pe_machine(head: &[u8]) -> Option<u16> {
    if head.len() < 0x40 || &head[..2] != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(head[0x3C..0x40].try_into().ok()?) as usize;
    if head.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let m = head.get(pe + 4..pe + 6)?;
    Some(u16::from_le_bytes([m[0], m[1]]))
}

/// The downloaded bytes, if they are a real Windows executable ("MZ" alone is not enough).
fn exe_from_package(bytes: Vec<u8>) -> Result<Vec<u8>, UpdErr> {
    if !looks_like_exe(&bytes) {
        return Err(UpdErr::Package("not an exe".into()));
    }
    if bytes.len() as u64 > MAX_PKG {
        return Err(UpdErr::TooLarge);
    }
    if pe_machine(&bytes).is_none() {
        return Err(UpdErr::Package("the file is not a Windows executable".into()));
    }
    Ok(bytes)
}

/// A running exe can be renamed on Windows, so: write `.new`, move current to `.old`, move `.new` in.
/// Rolls back if the final rename fails.
fn swap_exe(current: &Path, data: &[u8]) -> Result<(), UpdErr> {
    swap_exe_with(current, data, |from, to| std::fs::rename(from, to))
}

/// `swap_exe` with the renaming handed in (the tests make it fail on purpose). On any error `current` is the old,
/// working exe again (or, if even putting it back failed, `.old` and `.new` both stay, so no copy is lost).
fn swap_exe_with(
    current: &Path,
    data: &[u8],
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), UpdErr> {
    let new = with_suffix(current, ".new");
    let old = with_suffix(current, ".old");
    std::fs::write(&new, data).map_err(|e| UpdErr::NotWritable(e.to_string()))?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = rename(current, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(e.into());
    }
    if let Err(e) = rename(&new, current) {
        // Put the old one back; if even that fails, keep `.new` too, so at least one copy survives.
        if rename(&old, current).is_ok() {
            let _ = std::fs::remove_file(&new);
        }
        return Err(e.into());
    }
    Ok(())
}

/// After an update the previous version is kept (out of the exe's folder, see `keep_dir`) until the new one has run
/// for a while (`confirm_healthy`). Starts in between are counted; if the new version dies before that twice, the
/// previous version comes back and the broken one is remembered so it isn't installed again.
#[derive(Debug, PartialEq)]
pub enum Guard {
    /// Not the first starts after an update.
    Normal,
    /// Start number `n` since the update, still on probation.
    Probation(u32),
    /// The previous version was restored; the caller starts it and exits.
    RolledBack,
}

/// Starts before the new version counts as broken (the first one is the restart right after installing).
const MAX_PROBATION_STARTS: u32 = 2;

/// Where the previous version and the start count wait out the probation: not beside the exe, which a portable app
/// keeps on the desktop or in Downloads, where a `SampleApp.exe.old` is just clutter. None: beside the exe after all.
/// A copy started with `SAMPLEAPP_HOME` (a test or a developer's build) keeps them under that folder: it must never
/// count the probation starts of, or roll back, the SampleApp installed on the same PC.
fn keep_dir() -> Option<PathBuf> {
    let dir = keep_dir_for(crate::app().env("HOME"), std::env::var_os("LOCALAPPDATA"))?;
    std::fs::create_dir_all(&dir).ok().map(|_| dir)
}

fn keep_dir_for(home: Option<std::ffi::OsString>, local_app_data: Option<std::ffi::OsString>) -> Option<PathBuf> {
    match home {
        Some(h) => Some(PathBuf::from(h).join("update")),
        None => {
            let app = crate::app();
            Some(PathBuf::from(local_app_data?).join(if app.folder.is_empty() { app.name } else { app.folder }).join("update"))
        }
    }
}

/// The previous version and the start count: in `keep` if there is one, else beside the exe.
fn probation_files(exe: &Path, keep: Option<&Path>) -> (PathBuf, PathBuf) {
    match keep {
        Some(k) => (k.join("previous.exe"), k.join("boot")),
        None => (with_suffix(exe, ".old"), with_suffix(exe, ".boot")),
    }
}

/// Moves `from` to `to`; on another drive by copying (the original then goes with the clean-up, if it is still held).
fn relocate(from: &Path, to: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(to);
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// What `swap_exe` and a rollback left beside the exe goes into `keep` at start-up. The `.skip` of a rollback moves
/// too: it is written beside the exe because the restored, older version looks there.
fn move_out(exe: &Path, keep: &Path) {
    let (previous, boot) = probation_files(exe, Some(keep));
    for (from, to) in [(".old", previous), (".boot", boot), (".skip", keep.join("skip"))] {
        let from = with_suffix(exe, from);
        if from.exists() {
            let _ = relocate(&from, &to);
        }
    }
}

/// The running exe is still on probation after an update (its previous version is kept).
pub fn on_probation(exe: &Path) -> bool {
    probation_files(exe, keep_dir().as_deref()).0.exists() || with_suffix(exe, ".old").exists()
}

/// Called first thing at start-up by an app that lives in the tray. True = this version was rolled back and the previous
/// one started instead (hidden): exit.
///
/// Only one start at a time counts: a second one (the app is running, or several files were opened at once) hands over
/// to the first and says nothing about the new version. `identifier`: this app's, a test copy has its own.
pub fn startup_guard(identifier: &str) -> bool {
    #[cfg(windows)]
    if !alone(identifier) {
        return false;
    }
    guard(&["--minimized".into()])
}

/// The same for an app that shows files and ends with its last window; `args` = this process's. Called only by the
/// process that stays (not by one that hands its files to it). What was to be opened is opened by the version that
/// came back.
pub fn startup_guard_showing(args: &[String]) -> bool {
    let files: Vec<String> = args.iter().skip(1).filter(|a| !a.starts_with("--") && Path::new(a).exists()).cloned().collect();
    guard(&files)
}

fn guard(again: &[String]) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    if guard_at(&exe, keep_dir().as_deref(), crate::app().version) != Guard::RolledBack {
        return false;
    }
    let _ = start(&exe, again);
    true
}

/// How the new version (or the one that came back) is started, where it is not to run with this process's rights.
static STARTER: OnceLock<fn(&Path, &[String]) -> std::io::Result<()>> = OnceLock::new();

/// An app that may run as administrator says how an ordinary process is started: nobody consented to more than the
/// version that runs.
pub fn start_with(starter: fn(&Path, &[String]) -> std::io::Result<()>) {
    let _ = STARTER.set(starter);
}

/// Starts an exe that has nothing to do with this process's console.
fn start(exe: &Path, args: &[String]) -> std::io::Result<()> {
    if let Some(starter) = STARTER.get() {
        return starter(exe, args);
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    cmd.spawn().map(|_| ())
}

/// True for the first process of this app, as long as it lives.
#[cfg(windows)]
fn alone(identifier: &str) -> bool {
    use windows::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    let name = windows::core::HSTRING::from(format!("{identifier}-start"));
    // SAFETY: a zero-terminated name; the handle stays open until the process ends, on purpose.
    match unsafe { CreateMutexW(None, false, &name) } {
        Ok(_) => unsafe { GetLastError() != ERROR_ALREADY_EXISTS },
        // it is there and belongs to one that runs as administrator
        Err(e) => e.code() != ERROR_ACCESS_DENIED.to_hresult(),
    }
}

fn guard_at(exe: &Path, keep: Option<&Path>, version: &str) -> Guard {
    if let Some(k) = keep {
        move_out(exe, k);
    }
    let (kept, boot) = probation_files(exe, keep);
    // A copy that could not leave the exe's folder is still the previous version.
    let Some(old) = [kept, with_suffix(exe, ".old")].into_iter().find(|p| p.exists()) else {
        return Guard::Normal;
    };
    let starts = std::fs::read_to_string(&boot).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0) + 1;
    if starts <= MAX_PROBATION_STARTS {
        let _ = std::fs::write(&boot, starts.to_string());
        return Guard::Probation(starts);
    }
    // This version kept dying: the running exe can be renamed, so swap the previous one back in. `.bad` and `.skip`
    // go beside the exe: the restored version may be an older one that only knows them there.
    let bad = with_suffix(exe, ".bad");
    let _ = std::fs::remove_file(&bad);
    if std::fs::rename(exe, &bad).is_err() {
        return Guard::Probation(starts);
    }
    if relocate(&old, exe).is_err() {
        let _ = std::fs::rename(&bad, exe);
        return Guard::Probation(starts);
    }
    let _ = std::fs::write(with_suffix(exe, ".skip"), version);
    let _ = std::fs::remove_file(&boot);
    Guard::RolledBack
}

/// The version that had to be rolled back on this PC (never offered again).
fn skipped_version() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let kept = keep_dir().map(|k| k.join("skip"));
    let v = [kept, Some(with_suffix(&exe, ".skip"))].into_iter().flatten().find_map(|p| std::fs::read_to_string(p).ok())?;
    Some(v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The running version has proven itself: drop what the last update left behind. False while something of it is
/// still there (a file another program holds, an antivirus scanning it): the caller tries again later.
pub fn confirm_healthy() -> bool {
    match std::env::current_exe() {
        Ok(exe) => clean_at(&exe, keep_dir().as_deref()),
        Err(_) => true,
    }
}

/// A clean exit also proves the version (the user quit it after it had been up for a while) — but not the exit that
/// installs an update: by then the exe on disk is already the NEW one and its `.old` / `.boot` must stay.
pub fn healthy_on_exit(uptime: Duration, exiting_for_update: bool) -> bool {
    !exiting_for_update && uptime >= Duration::from_secs(10)
}

/// A clean end before anything could be seen proves nothing, but it is no failure either: this start is not counted.
pub fn not_a_start() {
    if let Ok(exe) = std::env::current_exe() {
        uncount(&probation_files(&exe, keep_dir().as_deref()).1);
    }
}

fn uncount(boot: &Path) {
    if let Some(n) = std::fs::read_to_string(boot).ok().and_then(|s| s.trim().parse::<u32>().ok()).filter(|n| *n > 0) {
        let _ = std::fs::write(boot, (n - 1).to_string());
    }
}

fn clean_at(exe: &Path, keep: Option<&Path>) -> bool {
    let mut files: Vec<PathBuf> = [".old", ".new", ".boot", ".bad"].iter().map(|s| with_suffix(exe, s)).collect();
    if let Some(k) = keep {
        let (previous, boot) = probation_files(exe, Some(k));
        files.extend([previous, boot]);
    }
    for f in &files {
        let _ = std::fs::remove_file(f);
    }
    !files.iter().any(|f| f.exists())
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ------------------------------------------------------------------ "Later"

/// The file (in the app's data folder) that remembers the version the user said "Later" to.
pub const DECLINED_FILE: &str = "update_declined.txt";

/// A version as it may stand in that file: digits and dots only.
fn plain_version(v: &str) -> Option<String> {
    let v = v.trim().trim_start_matches('v');
    let ok = !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    ok.then(|| v.to_string())
}

/// The version put off in an earlier run. Nothing when the file is missing or damaged, and nothing once the running
/// version has caught up with it (the record is of no use then).
pub fn read_declined(file: &Path, current: &str) -> Option<String> {
    let v = plain_version(&std::fs::read_to_string(file).ok()?)?;
    is_newer(&v, current).then_some(v)
}

/// Remembers the declined version (None: forget it, the user pressed "Update" after all).
pub fn write_declined(file: &Path, version: Option<&str>) {
    match version.and_then(plain_version) {
        Some(v) => {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, v);
        }
        None => {
            let _ = std::fs::remove_file(file);
        }
    }
}

// ------------------------------------------------------------------ command line

/// The value after `flag` (`--wait-pid 123`).
pub fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

/// The version a fresh update came from (`--updated 1.0.0`): digits and dots only.
pub fn updated_from(args: &[String]) -> Option<String> {
    plain_version(&arg_value(args, "--updated")?)
}

/// How the new exe is started: with the arguments this process got (without the exe name and without what an
/// earlier update added), hidden in the tray if the window is hidden now (`--minimized`; shown again if the user is
/// looking at it), after our process (`--wait-pid`, otherwise the single-instance guard would hand its launch to us
/// and swallow it), and told what it was updated from.
pub fn relaunch_args(original: &[String], pid: u32, from_version: &str, minimized: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = original.iter().skip(1);
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--wait-pid" | "--updated" => {
                rest.next();
            }
            "--minimized" => {}
            _ => out.push(a.clone()),
        }
    }
    if minimized {
        out.push("--minimized".into());
    }
    out.extend(["--wait-pid".into(), pid.to_string(), "--updated".into(), from_version.into()]);
    out
}

/// The same for an app that shows files: the new exe opens what is open now.
pub fn relaunch_args_showing(shown: &[String], pid: u32, from_version: &str) -> Vec<String> {
    let mut out: Vec<String> = ["--wait-pid".into(), pid.to_string(), "--updated".into(), from_version.into()].into();
    out.extend(shown.iter().cloned());
    out
}

/// Puts the verified download in place of `exe` (the running one). On any error `exe` is still the old, working one.
fn install_into(exe: &Path, pkg: &Downloaded) -> Result<(), UpdErr> {
    // The file may have waited in %TEMP% for hours (until a session ended): check it is still exactly what came in.
    let mut bytes = Vec::new();
    std::fs::File::open(&pkg.path)?.take(MAX_PKG + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PKG {
        return Err(UpdErr::TooLarge);
    }
    if sha_hex(&bytes) != pkg.sha256 {
        let _ = std::fs::remove_file(&pkg.path);
        return Err(UpdErr::Checksum);
    }
    let data = exe_from_package(bytes)?;

    // An exe for another CPU architecture would leave this PC without a working SampleApp.
    let mut head = vec![0u8; 4096];
    let n = std::fs::File::open(exe).and_then(|mut f| f.read(&mut head))?;
    if let (Some(mine), Some(theirs)) = (pe_machine(&head[..n]), pe_machine(&data))
        && mine != theirs {
            return Err(UpdErr::Arch);
        }

    swap_exe(exe, &data)?;
    let _ = std::fs::remove_file(&pkg.path);
    Ok(())
}

/// Install the verified download over the running exe, then start the new one (see `relaunch_args`).
pub fn install_and_relaunch(pkg: &Downloaded, from_version: &str, minimized: bool) -> Result<(), UpdErr> {
    let exe = std::env::current_exe()?;
    install_into(&exe, pkg)?;
    start_new(&exe, &relaunch_args(&std::env::args().collect::<Vec<_>>(), std::process::id(), from_version, minimized))
}

/// Install the verified download, then start the new exe with these files (None: nobody waits for it).
pub fn install_and_show(pkg: &Downloaded, from_version: &str, back: Option<&[String]>) -> Result<(), UpdErr> {
    let exe = std::env::current_exe()?;
    install_into(&exe, pkg)?;
    match back {
        Some(shown) => start_new(&exe, &relaunch_args_showing(shown, std::process::id(), from_version)),
        None => Ok(()),
    }
}

fn start_new(exe: &Path, args: &[String]) -> Result<(), UpdErr> {
    if let Err(e) = start(exe, args) {
        // The new exe is in place but would not start: put the old one back, so this PC keeps an app that runs.
        let old = with_suffix(exe, ".old");
        let new = with_suffix(exe, ".new");
        if std::fs::rename(exe, &new).is_ok() && std::fs::rename(&old, exe).is_err() {
            let _ = std::fs::rename(&new, exe);
        }
        let _ = std::fs::remove_file(&new);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_test_copy_keeps_its_probation_files_in_its_own_folder() {
        use std::ffi::OsString;
        let home = keep_dir_for(Some(OsString::from(r"C:\t\fk")), Some(OsString::from(r"C:\Users\u\AppData\Local")));
        assert_eq!(home, Some(PathBuf::from(r"C:\t\fk").join("update")));
        let real = keep_dir_for(None, Some(OsString::from(r"C:\Users\u\AppData\Local")));
        assert_eq!(real, Some(PathBuf::from(r"C:\Users\u\AppData\Local").join("SampleApp").join("update")));
        assert_eq!(keep_dir_for(None, None), None);
        // the download, too: the test copy's clean-up once took away the one the installed app held ready
        assert_eq!(package_path_for(Some(OsString::from(r"C:\t\fk"))), PathBuf::from(r"C:\t\fk").join("SampleApp_Update.pkg"));
        assert_eq!(package_path_for(None), std::env::temp_dir().join("SampleApp_Update.pkg"));
    }
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    // ---------------------------------------------------------------- versions, addresses, checksums

    #[test]
    fn version_comparison() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("1.0.10", "1.0.9"), "numbers, not text");
        assert!(is_newer("1.1", "1.0.9"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(is_newer("v1.0.1", "1.0.0"), "a v prefix");
        assert!(is_newer("V1.0.1", "v1.0.0"));
        assert!(is_newer("0.1.1", "0.1"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("1.0", "1.0.0"), "missing parts count as 0");
        assert!(!is_newer("1.0.0", "1.0.1"));
        assert!(!is_newer("0.9.9", "1.0.0"));
        for garbage in ["", "abc", "1.0.x", "1..0", "1.0.0-beta", " "] {
            assert!(!is_newer(garbage, "1.0.0"), "{garbage:?}");
            assert!(!is_newer("9.9.9", garbage), "{garbage:?}");
        }
    }

    #[test]
    fn url_policy() {
        for ok in [
            "https://macik.com.tr/d/SampleApp.exe",
            "https://cdn.macik.com.tr/a.exe",
            "https://macik.com.tr:443/a.exe",
            "https://macik.com.tr/Pages/AppDownload?slug=sampleapp&file=SampleApp.exe",
        ] {
            assert!(validate_url(ok), "{ok}");
        }
        for bad in [
            "http://macik.com.tr/a.exe",
            "https://macik.com.tr.evil.example/a.exe",
            "https://evilmacik.com.tr/a.exe",
            "https://user:pw@macik.com.tr/a.exe",
            "https://macik.com.tr@evil.com/a.exe",
            "https://macik.com.tr:8443/a.exe",
            "ftp://macik.com.tr/a.exe",
            "file:///C:/a.exe",
            "macik.com.tr/a.exe",
            "http://127.0.0.1:39508/a.exe",
            "",
        ] {
            assert!(!validate_url(bad), "{bad}");
        }
    }

    #[test]
    fn checksums_are_normalised_or_refused() {
        let h = "A".repeat(64);
        assert_eq!(normalize_checksum(&format!(" sha256:{h} ")), Some("a".repeat(64)));
        assert_eq!(normalize_checksum("abc"), None);
        assert_eq!(normalize_checksum(&"g".repeat(64)), None);
        assert_eq!(sha_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "ring's SHA-256");
    }

    /// The updater compares Cargo's version; the UI and the publishing script read tauri.conf.json / the exe's
    /// FileVersion and package.json. If they ever disagree the same build would be "updated" to itself again and again.
    fn offer_json() -> Value {
        json!({
            "updateAvailable": true,
            "version": "1.2.0",
            "download_url": "https://macik.com.tr/Pages/AppDownload?slug=sampleapp&file=SampleApp.exe",
            "release_notes": "1.2.0\n- Yeni\n\n1.1.0\n- Eski",
            "isMandatory": false,
            "fileSize": 10_455_552u64,
            "checksum": "A".repeat(64),
        })
    }

    fn offer_of(v: &Value, current: &str) -> Option<Offer> {
        make_offer(parse_reply(v).unwrap(), current, None)
    }

    #[test]
    fn the_answer_for_an_app_the_server_does_not_know_is_just_up_to_date() {
        // What macik.com.tr answers for SampleApp today (read Dec 10 2026).
        let v: Value = serde_json::from_str(r#"{"updateAvailable":false,"notice":null}"#).unwrap();
        let r = parse_reply(&v).expect("a valid reply");
        assert!(!r.available);
        assert_eq!(make_offer(r, "1.0.0", None), None);
        // an empty object: no update either
        assert_eq!(offer_of(&json!({}), "1.0.0"), None);
    }

    #[test]
    fn a_complete_reply_becomes_an_offer() {
        let o = offer_of(&offer_json(), "1.0.0").unwrap();
        assert_eq!(o.version, "1.2.0");
        assert_eq!(o.notes, "1.2.0\n- Yeni\n\n1.1.0\n- Eski", "several versions' notes stay as they came");
        assert_eq!(o.size, Some(10_455_552));
        assert_eq!(o.sha256, Some("a".repeat(64)));
        assert!(!o.mandatory);
        assert!(o.url.ends_with("file=SampleApp.exe"));
        // what the UI gets: no address, no checksum
        let ui = serde_json::to_value(&o).unwrap();
        assert_eq!(
            ui,
            json!({"version": "1.2.0", "notes": "1.2.0\n- Yeni\n\n1.1.0\n- Eski", "size": 10_455_552u64, "mandatory": false})
        );
    }

    #[test]
    fn odd_field_types_do_not_break_the_reply() {
        let mut v = offer_json();
        v["updateAvailable"] = json!("false");
        assert!(offer_of(&v, "1.0.0").is_none());
        v["updateAvailable"] = json!("True");
        assert!(offer_of(&v, "1.0.0").is_some());
        v["updateAvailable"] = json!(1);
        assert!(offer_of(&v, "1.0.0").is_some());

        let mut v = offer_json();
        v["isMandatory"] = json!("true");
        assert!(offer_of(&v, "1.0.0").unwrap().mandatory);
        v["isMandatory"] = json!([1]);
        assert!(!offer_of(&v, "1.0.0").unwrap().mandatory);

        for (given, want) in [
            (json!("7654321"), Some(7_654_321)),
            (json!(" 12 "), Some(12)),
            (json!(1.5e6), Some(1_500_000)),
            (json!(null), None),
            (json!(-5), None),
            (json!(0), None),
            (json!("big"), None),
            (json!({"a": 1}), None),
            (json!(true), None),
        ] {
            let mut v = offer_json();
            v["fileSize"] = given.clone();
            assert_eq!(offer_of(&v, "1.0.0").unwrap().size, want, "fileSize {given}");
        }

        for given in [json!(null), json!(""), json!("abc"), json!(12345), json!("z".repeat(64)), json!(["a"])] {
            let mut v = offer_json();
            v["checksum"] = given.clone();
            assert_eq!(offer_of(&v, "1.0.0").unwrap().sha256, None, "checksum {given}");
        }

        let o = offer_of(&json!({"updateAvailable": true, "version": "1.2.0", "download_url": "https://macik.com.tr/x"}), "1.0.0").unwrap();
        assert_eq!((o.notes.as_str(), o.size, o.sha256, o.mandatory), ("", None, None, false));
        let o = offer_of(&json!({"updateAvailable": true, "version": "v1.5.1", "downloadUrl": "https://macik.com.tr/x", "releaseNotes": ["a", "b"]}), "1.0.0").unwrap();
        assert_eq!((o.version.as_str(), o.notes.as_str()), ("1.5.1", "a\nb"));
        // cut at a char boundary
        let mut v = offer_json();
        v["release_notes"] = json!("ğ".repeat(MAX_NOTES + 500));
        assert_eq!(offer_of(&v, "1.0.0").unwrap().notes.chars().count(), MAX_NOTES);
    }

    #[test]
    fn who_gets_an_offer() {
        let v = offer_json();
        assert!(offer_of(&v, "1.0.0").is_some());
        assert!(offer_of(&v, "1.2.0").is_none(), "same version");
        assert!(offer_of(&v, "1.3.0").is_none(), "older than ours");
        for missing in ["version", "download_url"] {
            let mut m = offer_json();
            m.as_object_mut().unwrap().remove(missing);
            assert!(offer_of(&m, "1.0.0").is_none(), "{missing}");
        }
        // a version that had to be rolled back on this PC is not offered again
        assert!(make_offer(parse_reply(&v).unwrap(), "1.0.0", Some("1.2.0")).is_none());
        assert!(make_offer(parse_reply(&v).unwrap(), "1.0.0", Some("1.1.0")).is_some());
        // a reply that is not an object is no reply
        for bad in [json!(null), json!([1, 2]), json!("<html>"), json!(7)] {
            assert!(parse_reply(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_passing_failures_are_retried() {
        assert!(is_transient(&UpdErr::Network("dns error: host not found".into())));
        for code in [408, 429, 500, 502, 503, 522] {
            assert!(is_transient(&UpdErr::Http(code)), "{code}");
        }
        for e in [UpdErr::Http(400), UpdErr::Http(404), UpdErr::Url, UpdErr::Checksum, UpdErr::Cancelled] {
            assert!(!is_transient(&e), "{e:?}");
        }
    }

    #[test]
    fn a_check_that_hits_a_dns_hiccup_asks_again_after_3_and_8_seconds() {
        assert_eq!(RETRY_DELAYS, [Duration::from_secs(3), Duration::from_secs(8)]);
        let mut slept = Vec::new();
        let mut calls = 0;
        let r = with_retry(&RETRY_DELAYS, |d| slept.push(d), || {
            calls += 1;
            if calls < 3 { Err(UpdErr::Network("dns error".into())) } else { Ok(calls) }
        });
        assert_eq!(r, Ok(3));
        assert_eq!(slept, RETRY_DELAYS.to_vec());
        // gives up after the last delay; a lasting error is not retried at all
        let mut calls = 0;
        let r: Result<(), UpdErr> = with_retry(&RETRY_DELAYS, |_| {}, || {
            calls += 1;
            Err(UpdErr::Http(503))
        });
        assert_eq!((r, calls), (Err(UpdErr::Http(503)), 3));
        let mut calls = 0;
        let r: Result<(), UpdErr> = with_retry(&RETRY_DELAYS, |_| panic!("no wait"), || {
            calls += 1;
            Err(UpdErr::Http(404))
        });
        assert_eq!((r, calls), (Err(UpdErr::Http(404)), 1));
    }

    #[test]
    fn errors_reach_the_ui_as_a_code_and_a_detail() {
        assert_eq!(UpdErr::Checksum.ui(), "checksum");
        assert_eq!(UpdErr::Http(503).ui(), "http: 503");
        assert_eq!(UpdErr::Network("timed out".into()).ui(), "network: timed out");
        assert_eq!(UpdErr::NotWritable("denied".into()).ui(), "not_writable: denied");
        assert_eq!(UpdErr::Cancelled.ui(), "cancelled");
        assert_eq!(UpdErr::Arch.ui(), "arch");
    }

    // ---------------------------------------------------------------- a local mock server (no real network in tests)

    /// One scripted answer: status, extra headers, body.
    #[derive(Clone)]
    struct Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }
    fn ok(body: impl Into<Vec<u8>>) -> Answer {
        Answer { status: 200, headers: vec![], body: body.into() }
    }
    fn status(code: u16) -> Answer {
        Answer { status: code, headers: vec![], body: b"<html>error</html>".to_vec() }
    }
    fn redirect(to: &str) -> Answer {
        Answer { status: 302, headers: vec![("Location".into(), to.into())], body: vec![] }
    }

    /// A tiny HTTP/1.1 server on 127.0.0.1: answers each request with the next answer queued for its path (the last
    /// one repeats) and records the request lines it saw. Runs until the test process ends.
    struct Mock {
        base: String,
        seen: Arc<Mutex<Vec<String>>>,
    }

    fn mock(routes: Vec<(&str, Vec<Answer>)>) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let routes: Vec<(String, Vec<Answer>)> = routes.into_iter().map(|(p, a)| (p.to_string(), a)).collect();
        let hits = Arc::new(Mutex::new(vec![0usize; routes.len()]));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                // the rest of the head
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                log.lock().unwrap().push(target.clone());
                let path = target.split('?').next().unwrap_or("").to_string();
                let answer = match routes.iter().position(|(p, _)| *p == path) {
                    Some(i) => {
                        let mut h = hits.lock().unwrap();
                        let a = routes[i].1[h[i].min(routes[i].1.len() - 1)].clone();
                        h[i] += 1;
                        a
                    }
                    None => status(404),
                };
                let mut head = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n", answer.status, answer.body.len());
                for (k, v) in &answer.headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&answer.body);
                let _ = stream.flush();
            }
        });
        Mock { base, seen }
    }

    impl Mock {
        fn url(&self, path: &str) -> String {
            format!("{}{path}", self.base)
        }
        fn requests(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    /// The tests' agent: short timeouts, never a proxy from the environment.
    fn test_agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into()
    }
    /// Only the local mock server (the app itself allows https://macik.com.tr only).
    fn local(u: &str) -> bool {
        u.starts_with("http://127.0.0.1:")
    }
    const NO_WAIT: [Duration; 2] = [Duration::ZERO, Duration::ZERO];

    #[test]
    fn the_check_sends_only_the_app_name_and_version_and_reads_the_unknown_app_answer_quietly() {
        let m = mock(vec![("/api/updates/check", vec![ok(r#"{"updateAvailable":false,"notice":null}"#)])]);
        let got = check_at(&m.url("/api/updates/check"), "1.0.0", &test_agent(), &local, &NO_WAIT, |_| {}, None);
        assert_eq!(got, Ok(None));
        assert_eq!(m.requests(), ["/api/updates/check?appName=SampleApp&currentVersion=1.0.0"], "nothing else");
    }

    #[test]
    fn the_check_through_the_mock_server_returns_the_offer() {
        let reply = json!({
            "updateAvailable": true, "version": "1.0.1", "download_url": "http://127.0.0.1:1/dl/SampleApp.exe",
            "release_notes": "1.0.1\nDüzeltmeler", "checksum": "b".repeat(64), "fileSize": 123,
        });
        let m = mock(vec![("/check", vec![ok(reply.to_string())])]);
        let offer = check_at(&m.url("/check"), "1.0.0", &test_agent(), &local, &NO_WAIT, |_| {}, None).unwrap().unwrap();
        assert_eq!((offer.version.as_str(), offer.size, offer.sha256.as_deref()), ("1.0.1", Some(123), Some("b".repeat(64).as_str())));
        // the same offer from an address the app would not trust is an error, not an offer
        let bad = json!({"updateAvailable": true, "version": "1.0.1", "download_url": "https://evil.example/x.exe"});
        let m = mock(vec![("/check", vec![ok(bad.to_string())])]);
        let got = check_at(&m.url("/check"), "1.0.0", &test_agent(), &local, &NO_WAIT, |_| {}, None);
        assert!(got.unwrap_err().contains("untrusted"));
    }

    #[test]
    fn the_check_retries_a_server_error_and_reports_garbage() {
        let m = mock(vec![("/check", vec![status(503), status(502), ok(r#"{"updateAvailable":false}"#)])]);
        let mut slept = 0;
        let got = check_at(&m.url("/check"), "1.0.0", &test_agent(), &local, &NO_WAIT, |_| slept += 1, None);
        assert_eq!(got, Ok(None));
        assert_eq!((m.requests().len(), slept), (3, 2), "asked three times, waited twice");
        // an HTML page with status 200 is not a reply
        let m = mock(vec![("/check", vec![ok("<html>maintenance</html>")])]);
        assert!(check_at(&m.url("/check"), "1.0.0", &test_agent(), &local, &NO_WAIT, |_| {}, None).is_err());
        // a 404 is not retried
        let m = mock(vec![]);
        assert!(check_at(&m.url("/nothing"), "1.0.0", &test_agent(), &local, &NO_WAIT, |_| panic!("no retry"), None).is_err());
        assert_eq!(m.requests().len(), 1);
    }

    fn offer_for(url: String, data: &[u8]) -> Offer {
        Offer { version: "1.0.1".into(), notes: String::new(), size: Some(data.len() as u64), url, sha256: Some(sha_hex(data)), mandatory: false }
    }

    #[test]
    fn a_download_from_the_mock_server_is_verified_and_lands_in_the_package_file() {
        let dir = temp("dl_ok");
        let exe = fake_pe(0x8664, &vec![9u8; 300_000]);
        let m = mock(vec![("/dl/SampleApp.exe", vec![ok(exe.clone())])]);
        let pkg = dir.join("SampleApp_Update.pkg");
        let mut seen = Vec::new();
        let got = download_to(&offer_for(m.url("/dl/SampleApp.exe"), &exe), &pkg, &test_agent(), &local, &AtomicBool::new(false), |d, t| seen.push((d, t)))
            .unwrap();
        assert_eq!((got.version.as_str(), got.path.as_path(), got.sha256.clone()), ("1.0.1", pkg.as_path(), sha_hex(&exe)));
        assert_eq!(std::fs::read(&pkg).unwrap(), exe);
        assert!(!with_suffix(&pkg, ".part").exists());
        assert_eq!(*seen.last().unwrap(), (exe.len() as u64, exe.len() as u64), "ends at 100 %");
        assert!(m.requests()[0].starts_with("/dl/SampleApp.exe?_t="), "a cache-busting query: {:?}", m.requests());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_with_the_wrong_checksum_is_refused_and_nothing_stays() {
        let dir = temp("dl_sha");
        let exe = fake_pe(0x8664, b"-the-real-one");
        let m = mock(vec![("/dl", vec![ok(fake_pe(0x8664, b"-tampered"))])]);
        let pkg = dir.join("SampleApp_Update.pkg");
        let got = download_to(&offer_for(m.url("/dl"), &exe), &pkg, &test_agent(), &local, &AtomicBool::new(false), |_, _| {});
        assert_eq!(got, Err(UpdErr::Checksum));
        assert!(!pkg.exists() && !with_suffix(&pkg, ".part").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_follows_only_trusted_redirects_and_refuses_what_is_not_an_exe() {
        let dir = temp("dl_redirect");
        let exe = fake_pe(0x8664, b"-moved");
        let m = mock(vec![("/a", vec![redirect("/b")]), ("/b", vec![ok(exe.clone())]), ("/evil", vec![redirect("https://evil.example/x.exe")]), ("/page", vec![ok("<html>login</html>")])]);
        let pkg = dir.join("p.pkg");
        let run = |path: &str, data: &[u8]| download_to(&offer_for(m.url(path), data), &pkg, &test_agent(), &local, &AtomicBool::new(false), |_, _| {});
        assert!(run("/a", &exe).is_ok(), "a relative redirect on the same server");
        assert_eq!(run("/evil", &exe), Err(UpdErr::Url), "a redirect to another host");
        assert!(matches!(run("/page", b"<html>login</html>"), Err(UpdErr::Package(_))), "an error page with status 200");
        assert_eq!(run("/missing", &exe), Err(UpdErr::Http(404)));
        // the offered address itself must be allowed
        let offer = offer_for("http://localhost:1/x".into(), &exe);
        assert_eq!(download_to(&offer, &pkg, &test_agent(), &local, &AtomicBool::new(false), |_, _| {}), Err(UpdErr::Url));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn download_install_and_swap_end_to_end_in_a_temp_folder() {
        let dir = temp("e2e");
        let exe_path = dir.join("SampleApp.exe");
        let old = fake_pe(0x8664, b"-1.0.0");
        std::fs::write(&exe_path, &old).unwrap();
        let new = fake_pe(0x8664, b"-1.0.1");
        let m = mock(vec![("/dl", vec![ok(new.clone())])]);
        check_writable(&exe_path).unwrap();
        let pkg = download_to(&offer_for(m.url("/dl"), &new), &dir.join("SampleApp_Update.pkg"), &test_agent(), &local, &AtomicBool::new(false), |_, _| {}).unwrap();
        install_into(&exe_path, &pkg).unwrap();
        assert_eq!(std::fs::read(&exe_path).unwrap(), new);
        assert_eq!(std::fs::read(with_suffix(&exe_path, ".old")).unwrap(), old, "the previous version waits for the guard");
        assert!(!pkg.path.exists(), "the download is used up");
        // the next start moves .old out of the exe's folder, and a healthy run removes it
        let keep = dir.join("keep");
        std::fs::create_dir_all(&keep).unwrap();
        assert_eq!(guard_at(&exe_path, Some(&keep), "1.0.1"), Guard::Probation(1));
        assert!(!with_suffix(&exe_path, ".old").exists());
        assert!(clean_at(&exe_path, Some(&keep)));
        assert!(!keep.join("previous.exe").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    // ---------------------------------------------------------------- the stream itself

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kit_upd_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Smallest byte string that `pe_machine` accepts: DOS header, e_lfanew = 0x80, "PE\0\0", Machine.
    fn fake_pe(machine: u16, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8; 0x80];
        v[..2].copy_from_slice(b"MZ");
        v[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        v.extend_from_slice(b"PE\0\0");
        v.extend_from_slice(&machine.to_le_bytes());
        v.extend_from_slice(payload);
        v
    }

    /// A reader that hands out `data` in pieces of `step` bytes (like a network body).
    struct Pieces<'a> {
        data: &'a [u8],
        step: usize,
        on_read: Option<Box<dyn FnMut(usize) + 'a>>,
        reads: usize,
    }
    impl Read for Pieces<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if let Some(f) = self.on_read.as_mut() {
                f(self.reads);
            }
            let n = self.step.min(self.data.len()).min(out.len());
            out[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }
    fn pieces(data: &[u8], step: usize) -> Pieces<'_> {
        Pieces { data, step, on_read: None, reads: 0 }
    }

    fn run_stream(data: &[u8], lim: &Limits, dir: &Path) -> Result<String, UpdErr> {
        stream_to_file(&mut pieces(data, 100_000), &dir.join("x.part"), lim, &AtomicBool::new(false), &mut |_, _| {})
    }

    #[test]
    fn a_wrong_checksum_is_refused_and_a_missing_one_falls_back_to_the_size() {
        let dir = temp("stream_sha");
        let data = fake_pe(0x8664, b"payload");
        let wrong = "0".repeat(64);
        let lim = Limits { sha256: Some(wrong.as_str()), size: None, total_hint: 0, max: MAX_PKG };
        assert_eq!(run_stream(&data, &lim, &dir), Err(UpdErr::Checksum));
        let lim = Limits { sha256: None, size: None, total_hint: 0, max: MAX_PKG };
        assert_eq!(run_stream(&data, &lim, &dir).unwrap(), sha_hex(&data));
        let lim = Limits { sha256: None, size: Some(data.len() as u64 + 1), total_hint: 0, max: MAX_PKG };
        assert_eq!(run_stream(&data, &lim, &dir), Err(UpdErr::Size));
        let good = sha_hex(&data);
        let lim = Limits { sha256: Some(good.as_str()), size: Some(1), total_hint: 0, max: MAX_PKG };
        assert!(run_stream(&data, &lim, &dir).is_ok(), "a matching hash makes a stale size harmless");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_is_not_an_exe_stops_at_the_first_bytes_and_a_big_one_at_the_limit() {
        let dir = temp("stream_kind");
        let lim = Limits { sha256: None, size: None, total_hint: 0, max: MAX_PKG };
        let page = b"<html>not found</html>".repeat(10_000);
        let mut r = pieces(&page, 5);
        let got = stream_to_file(&mut r, &dir.join("p.part"), &lim, &AtomicBool::new(false), &mut |_, _| {});
        assert!(matches!(got, Err(UpdErr::Package(_))), "{got:?}");
        assert_eq!(r.reads, 1, "the rest was not downloaded");
        for data in [&b"PK\x03\x04zip"[..], &b""[..], &b"M"[..]] {
            assert!(matches!(run_stream(data, &lim, &dir), Err(UpdErr::Package(_))), "{data:?}");
        }
        let small = Limits { sha256: None, size: None, total_hint: 0, max: 1000 };
        assert_eq!(run_stream(&fake_pe(0x8664, &vec![0u8; 5000]), &small, &dir), Err(UpdErr::TooLarge));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stop_request_ends_the_download_between_two_chunks() {
        let dir = temp("stream_cancel");
        let data = fake_pe(0x8664, &vec![1u8; 1_000_000]);
        let cancel = AtomicBool::new(false);
        let lim = Limits { sha256: None, size: None, total_hint: data.len() as u64, max: MAX_PKG };
        let chunks = AtomicUsize::new(0);
        let mut r = Pieces { data: &data, step: 50_000, on_read: Some(Box::new(|n| if n == 3 { cancel.store(true, Ordering::SeqCst) })), reads: 0 };
        let got = stream_to_file(&mut r, &dir.join("c.part"), &lim, &cancel, &mut |_, _| {
            chunks.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(got, Err(UpdErr::Cancelled));
        assert!(chunks.load(Ordering::SeqCst) <= 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn progress_is_thinned_out() {
        let mut t = Throttle::new(Duration::from_millis(200));
        let t0 = Instant::now();
        assert!(t.due(t0), "the first one always goes");
        assert!(!t.due(t0 + Duration::from_millis(199)));
        assert!(t.due(t0 + Duration::from_millis(200)));
        let sent = (0..1000).filter(|i| t.due(t0 + Duration::from_millis(400 + i * 10))).count();
        assert!((45..=51).contains(&sent), "10 s of chunks every 10 ms -> about 5 per second: {sent}");
    }

    // ---------------------------------------------------------------- installing, swapping, rolling back

    fn fake_download(dir: &Path, data: &[u8]) -> Downloaded {
        let path = dir.join("SampleApp_Update.pkg");
        std::fs::write(&path, data).unwrap();
        Downloaded { version: "2.0.0".into(), path, sha256: sha_hex(data) }
    }

    #[test]
    fn pe_machine_reads_the_architecture() {
        assert_eq!(pe_machine(&fake_pe(0x8664, b"")), Some(0x8664));
        assert_eq!(pe_machine(&fake_pe(0xAA64, b"x")), Some(0xAA64));
        assert_eq!(pe_machine(b"MZ"), None);
        let mut far = fake_pe(0x8664, b"");
        far[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(pe_machine(&far), None, "e_lfanew outside the buffer must not panic");
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(pe_machine(&me[..4096.min(me.len())]).is_some(), "the test binary itself");
        assert!(matches!(exe_from_package(b"MZ-not-really".to_vec()), Err(UpdErr::Package(_))));
        assert!(matches!(exe_from_package(b"<html>".to_vec()), Err(UpdErr::Package(_))));
    }

    #[test]
    fn swap_replaces_and_keeps_old() {
        let dir = temp("swap");
        let exe = dir.join("SampleApp.exe");
        std::fs::write(&exe, b"MZ-old").unwrap();
        swap_exe(&exe, b"MZ-new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ-new");
        assert_eq!(std::fs::read(with_suffix(&exe, ".old")).unwrap(), b"MZ-old");
        assert!(!with_suffix(&exe, ".new").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_swap_that_fails_halfway_puts_the_working_exe_back() {
        let dir = temp("swap_fail");
        let exe = dir.join("SampleApp.exe");
        let failing_at = |n: usize| {
            let mut calls = 0;
            move |from: &Path, to: &Path| {
                calls += 1;
                if calls == n { Err(std::io::Error::other("denied")) } else { std::fs::rename(from, to) }
            }
        };
        // the exe can't be moved aside: nothing changes, the .new is gone
        std::fs::write(&exe, b"MZ-old").unwrap();
        assert!(matches!(swap_exe_with(&exe, b"MZ-new", failing_at(1)), Err(UpdErr::Io(_))));
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ-old");
        assert!(!with_suffix(&exe, ".new").exists() && !with_suffix(&exe, ".old").exists());
        // the new one can't be moved in: the old one is renamed back
        assert!(matches!(swap_exe_with(&exe, b"MZ-new", failing_at(2)), Err(UpdErr::Io(_))));
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ-old", "rolled back");
        assert!(!with_suffix(&exe, ".new").exists() && !with_suffix(&exe, ".old").exists());
        // ... and if even that fails, both copies stay
        let mut calls = 0;
        let r = swap_exe_with(&exe, b"MZ-new", |from, to| {
            calls += 1;
            if calls >= 2 { Err(std::io::Error::other("denied")) } else { std::fs::rename(from, to) }
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read(with_suffix(&exe, ".old")).unwrap(), b"MZ-old");
        assert_eq!(std::fs::read(with_suffix(&exe, ".new")).unwrap(), b"MZ-new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unwritable_folder_is_found_before_downloading_and_stops_the_install() {
        let dir = temp("writable");
        assert!(check_writable(&dir.join("SampleApp.exe")).is_ok());
        assert!(!dir.join("SampleApp.write-test").exists(), "the probe file is gone again");
        let missing = dir.join("no-such-folder").join("SampleApp.exe");
        assert!(matches!(check_writable(&missing), Err(UpdErr::NotWritable(_))));
        // swap into a folder that can't take the .new: NotWritable, nothing else touched
        assert!(matches!(swap_exe(&missing, b"MZ-new"), Err(UpdErr::NotWritable(_))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn an_exe_another_program_holds_is_not_replaced_and_keeps_working() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("held");
        let exe = dir.join("SampleApp.exe");
        let old = fake_pe(0x8664, b"-old");
        std::fs::write(&exe, &old).unwrap();
        let pkg = fake_download(&dir, &fake_pe(0x8664, b"-new"));
        {
            // FILE_SHARE_READ only: renaming it fails (an antivirus scan, a backup program...)
            let _held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&exe).unwrap();
            assert!(matches!(install_into(&exe, &pkg), Err(UpdErr::Io(_))));
        }
        assert_eq!(std::fs::read(&exe).unwrap(), old, "the working exe is where it was");
        assert!(!with_suffix(&exe, ".new").exists() && !with_suffix(&exe, ".old").exists());
        assert!(pkg.path.exists(), "the verified download stays for the next try");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_that_changed_on_disk_or_does_not_fit_this_pc_is_not_installed() {
        let dir = temp("inst_bad");
        let exe = dir.join("SampleApp.exe");
        let old = fake_pe(0x8664, b"-old");
        std::fs::write(&exe, &old).unwrap();
        let pkg = fake_download(&dir, &fake_pe(0x8664, b"-new"));
        std::fs::write(&pkg.path, fake_pe(0x8664, b"-evil")).unwrap(); // swapped in %TEMP% while it waited
        assert_eq!(install_into(&exe, &pkg), Err(UpdErr::Checksum));
        assert!(!pkg.path.exists(), "the bad file is dropped");
        assert_eq!(install_into(&exe, &fake_download(&dir, &fake_pe(0xAA64, b"-arm"))), Err(UpdErr::Arch));
        assert!(matches!(install_into(&exe, &fake_download(&dir, b"<html>")), Err(UpdErr::Package(_))));
        let gone = Downloaded { version: "2.0.0".into(), path: dir.join("missing.pkg"), sha256: "0".repeat(64) };
        assert!(matches!(install_into(&exe, &gone), Err(UpdErr::Io(_))));
        assert_eq!(std::fs::read(&exe).unwrap(), old);
        assert!(!with_suffix(&exe, ".old").exists() && !with_suffix(&exe, ".new").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    // ---------------------------------------------------------------- leftovers and the start-up guard

    #[test]
    fn leftovers_of_an_earlier_run_are_removed() {
        let dir = temp("stale");
        let pkg = dir.join("SampleApp_Update.pkg");
        std::fs::write(&pkg, b"MZ").unwrap();
        std::fs::write(with_suffix(&pkg, ".part"), b"MZ").unwrap();
        remove_package_files(&pkg);
        assert!(!pkg.exists() && !with_suffix(&pkg, ".part").exists());
        remove_package_files(&pkg); // nothing there: no error, no panic
        // what an interrupted swap left beside the exe goes too, once the running version is proven
        let exe = dir.join("SampleApp.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        for s in [".old", ".new", ".boot", ".bad"] {
            std::fs::write(with_suffix(&exe, s), b"x").unwrap();
        }
        assert!(clean_at(&exe, None));
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        left.sort();
        assert_eq!(left, ["SampleApp.exe"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_previous_version_waits_outside_the_exes_folder_and_a_dying_one_is_rolled_back() {
        let dir = temp("guard_keep");
        let (app, keep) = (dir.join("Desktop"), dir.join("keep"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        let exe = app.join("SampleApp.exe");
        std::fs::write(&exe, b"new").unwrap();
        let listing = || {
            let mut v: Vec<String> = std::fs::read_dir(&app).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
            v.sort();
            v
        };
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::Normal, "no update happened");
        std::fs::write(with_suffix(&exe, ".old"), b"old").unwrap();
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::Probation(1), "the restart right after installing");
        assert_eq!(listing(), ["SampleApp.exe"], "only the exe is left beside the exe");
        assert_eq!(std::fs::read(keep.join("previous.exe")).unwrap(), b"old");
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::Probation(2), "it died once; started again");
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::RolledBack, "died again: the previous version comes back");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(std::fs::read_to_string(with_suffix(&exe, ".skip")).unwrap(), "2.0.0");
        // the restored version tidies up: the skip moves out and is still honoured from there
        assert_eq!(guard_at(&exe, Some(&keep), "1.0.0"), Guard::Normal);
        assert_eq!(std::fs::read_to_string(keep.join("skip")).unwrap(), "2.0.0");
        assert!(with_suffix(&exe, ".bad").exists(), "the broken version is kept until the clean-up");
        assert!(clean_at(&exe, Some(&keep)));
        assert_eq!(listing(), ["SampleApp.exe"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_previous_version_something_still_holds_is_tried_again_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("guard_held");
        let keep = dir.join("keep");
        std::fs::create_dir_all(&keep).unwrap();
        let exe = dir.join("SampleApp.exe");
        std::fs::write(&exe, b"new").unwrap();
        std::fs::write(keep.join("previous.exe"), b"old").unwrap();
        {
            let _held = std::fs::OpenOptions::new().read(true).share_mode(1).open(keep.join("previous.exe")).unwrap();
            assert!(!clean_at(&exe, Some(&keep)), "reported, so the caller retries");
        }
        assert!(clean_at(&exe, Some(&keep)), "once it is let go");
        assert!(!keep.join("previous.exe").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_clean_exit_confirms_the_version_unless_it_is_the_update_exit_or_too_early() {
        assert!(healthy_on_exit(Duration::from_secs(10), false));
        assert!(!healthy_on_exit(Duration::from_secs(9), false), "died young: no proof yet");
        assert!(!healthy_on_exit(Duration::from_secs(3600), true), "the exit that installs an update must keep .old");
    }

    #[test]
    fn short_looks_are_not_counted_as_failed_starts() {
        let dir = temp("guard_looks");
        let keep = dir.join("keep");
        std::fs::create_dir_all(&keep).unwrap();
        let exe = dir.join("Lumina.exe");
        std::fs::write(&exe, b"new").unwrap();
        std::fs::write(keep.join("previous.exe"), b"old").unwrap();
        let (_, boot) = probation_files(&exe, Some(&keep));
        uncount(&boot);
        for _ in 0..5 {
            assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::Probation(1));
            uncount(&boot);
        }
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::Probation(1));
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::Probation(2));
        assert_eq!(guard_at(&exe, Some(&keep), "2.0.0"), Guard::RolledBack, "two that died are two");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_declined_version_survives_a_restart_until_it_is_overtaken() {
        let dir = temp("declined");
        let file = dir.join("sub").join(DECLINED_FILE);
        assert_eq!(read_declined(&file, "1.0.0"), None);
        write_declined(&file, Some("1.1.0"));
        assert_eq!(read_declined(&file, "1.0.0"), Some("1.1.0".into()));
        assert_eq!(read_declined(&file, "1.1.0"), None, "that version runs now");
        write_declined(&file, Some("1.3.0\"; rm"));
        assert!(!file.exists(), "a bad value clears the record instead of being stored");
        std::fs::write(&file, "<html>").unwrap();
        assert_eq!(read_declined(&file, "1.0.0"), None);
        write_declined(&file, None);
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    // ---------------------------------------------------------------- command line

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_new_exe_shows_what_was_open() {
        let a = relaunch_args_showing(&args(&[r"D:\a b.jpg"]), 7, "1.0.0");
        assert_eq!(a, args(&["--wait-pid", "7", "--updated", "1.0.0", r"D:\a b.jpg"]));
    }

    #[test]
    fn the_new_exe_gets_the_same_arguments() {
        // started by "Açılışta Başlat", updated while hidden: still hidden
        let a = relaunch_args(&args(&["C:\\SampleApp.exe", "--minimized"]), 4242, "1.0.0", true);
        assert_eq!(a, args(&["--minimized", "--wait-pid", "4242", "--updated", "1.0.0"]));
        // other arguments stay; what an earlier update added does not pile up
        let a = relaunch_args(&args(&["x", "--minimized", "--wait-pid", "1", "--updated", "0.9.0", "--other"]), 7, "1.0.0", true);
        assert_eq!(a, args(&["--other", "--minimized", "--wait-pid", "7", "--updated", "1.0.0"]));
        // the user pressed Update in the open window: the window comes back
        let a = relaunch_args(&args(&["x", "--minimized"]), 7, "1.0.0", false);
        assert_eq!(a, args(&["--wait-pid", "7", "--updated", "1.0.0"]));
        // what the new process reads back
        let mut full = args(&["C:\\Apps\\SampleApp.exe"]);
        full.extend(relaunch_args(&args(&["x"]), 4242, "1.0.0", true));
        assert_eq!(arg_value(&full, "--wait-pid").and_then(|p| p.parse::<u32>().ok()), Some(4242));
        assert_eq!(updated_from(&full), Some("1.0.0".into()));
        for bad in ["", "abc", "1.0.0; calc", "<b>1</b>"] {
            assert_eq!(updated_from(&args(&["x", "--updated", bad])), None, "{bad}");
        }
        assert_eq!(updated_from(&args(&["x", "--updated"])), None, "no value");
    }

    #[cfg(windows)]
    #[test]
    fn a_second_process_is_no_start_of_its_own() {
        let id = format!("test.guard.{}", std::process::id());
        assert!(alone(&id));
        assert!(!alone(&id), "the first one still runs");
        assert!(alone(&format!("{id}.other")));
    }
}
