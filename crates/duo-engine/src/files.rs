//! "Dosya Aktarımı": files and folders between the two computers during a session, over the session's encrypted
//! control channel (the same authenticated connection as everything else; no port of its own).
//!
//! One thread per session (`FileXfer`) does both directions, one transfer at a time:
//!
//! - **sending**: the chosen paths become a list (folders walked, links and junctions skipped, at most 20 GB and
//!   10 000 entries), offered with `Ctrl::FileOffer`; once accepted the files go in 64 KB `Ctrl::FileData` chunks,
//!   each file closed by `Ctrl::FileEnd` with its SHA-256. `duo_core::files::Flow` keeps at most 512 KB
//!   unacknowledged and, while the picture is on screen, paces the chunks at a rate that halves as soon as the link
//!   shows queueing or video loss (the picture comes first) and climbs back when it is calm.
//! - **receiving**: the offer is checked (names, sizes, free disk) and answered at once; each file is written to a
//!   hidden ".…duopart" file beside its place, its size and SHA-256 checked, and only then renamed to its name
//!   (never over an existing file: "ad (1).uzantı"). A failed check deletes the partial file and ends the transfer.
//!   Files land in Downloads\DuoScreen; nothing received is ever opened or run.
//!
//! The user can cancel from either side; a session that ends cancels too (no resume). The app reaches the running
//! session through `FileHub` (the window, the tray, the picture's drop).
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use duo_core::files::{check_offer, hex, sanitize_name, split_path, unique_name, Flow, ACK_EVERY, CHUNK, MAX_DEPTH, MAX_ENTRIES, MAX_TOTAL};
use duo_core::proto::{Ctrl, FileEntry, FileOffer, PeerCaps, MAX_CTRL_FRAME};
use duo_media::clock::now_us;

use crate::status::{FileOutcome, FileProgress, Status};

/// This side moves files (its setting) and so does the other one (its caps; older versions never do).
pub fn active(own: bool, peer: &PeerCaps) -> bool {
    own && peer.files
}

/// How long an offer waits for its answer, and the last file for the receiver's "all done".
const ANSWER_WAIT: Duration = Duration::from_secs(20);
const DONE_WAIT: Duration = Duration::from_secs(60);
/// Progress goes to the UI at most this often.
const REPORT_EVERY: Duration = Duration::from_millis(250);
/// Free space the receiver keeps besides the files.
const DISK_SPARE: u64 = 64 * 1024 * 1024;

enum Msg {
    Net(Ctrl),
    Send(Vec<PathBuf>),
    Cancel,
    Link { live: bool, rtt_us: u64, loss_pct: f64 },
    Stop,
}

/// The app's way to the running session's file transfer. One per app; a session attaches itself while it runs.
pub struct FileHub {
    dir: PathBuf,
    tx: Mutex<Option<Sender<Msg>>>,
}

impl FileHub {
    /// `dir`: where files from the other computer go.
    pub fn new(dir: PathBuf) -> Arc<FileHub> {
        Arc::new(FileHub { dir, tx: Mutex::new(None) })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Sends files and folders to the other computer: Err("fileErrNoSession") when no session can take them.
    pub fn send(&self, paths: Vec<PathBuf>) -> Result<(), &'static str> {
        if paths.is_empty() {
            return Err("fileErrEmpty");
        }
        match self.tx.lock().ok().and_then(|t| t.clone()) {
            Some(t) if t.send(Msg::Send(paths)).is_ok() => Ok(()),
            _ => Err("fileErrNoSession"),
        }
    }

    /// Cancels the transfer on its way (either direction). False when no session runs.
    pub fn cancel(&self) -> bool {
        self.tx.lock().ok().and_then(|t| t.clone()).is_some_and(|t| t.send(Msg::Cancel).is_ok())
    }

    /// A session that moves files is running.
    pub fn connected(&self) -> bool {
        self.tx.lock().map(|t| t.is_some()).unwrap_or(false)
    }

    fn attach(&self, tx: Sender<Msg>) {
        if let Ok(mut t) = self.tx.lock() {
            *t = Some(tx);
        }
    }

    fn detach(&self) {
        if let Ok(mut t) = self.tx.lock() {
            *t = None;
        }
    }
}

/// A session's file transfer (its thread). Dropping it cancels what is on its way.
pub struct FileXfer {
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
    hub: Arc<FileHub>,
}

impl FileXfer {
    /// `out` sends a control message to the other side (false: the connection is gone).
    pub fn start(hub: Arc<FileHub>, status: Arc<Status>, out: impl Fn(&Ctrl) -> bool + Send + 'static) -> Option<FileXfer> {
        let (tx, rx) = mpsc::channel::<Msg>();
        let dir = hub.dir.clone();
        status.update_files(|f| f.folder = dir.display().to_string());
        let thread = std::thread::Builder::new()
            .name("duo-files".into())
            .spawn(move || {
                let mut w = Worker::new(dir, status, out);
                w.run(rx);
            })
            .ok()?;
        hub.attach(tx.clone());
        Some(FileXfer { tx, thread: Some(thread), hub })
    }

    /// A file message from the other side.
    pub fn incoming(&self, m: Ctrl) {
        let _ = self.tx.send(Msg::Net(m));
    }

    pub fn send(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Msg::Send(paths));
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(Msg::Cancel);
    }

    /// Once a second: the picture is on screen (`live`), the round trip (µs) and the video's loss (%).
    pub fn link(&self, live: bool, rtt_us: u64, loss_pct: f64) {
        let _ = self.tx.send(Msg::Link { live, rtt_us, loss_pct });
    }
}

impl Drop for FileXfer {
    fn drop(&mut self) {
        self.hub.detach();
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            let t0 = Instant::now();
            while !t.is_finished() && t0.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(10));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ the list to send

/// What goes: the entries of the offer and, for each file, where it is read from.
#[derive(Debug, Default)]
pub struct Manifest {
    pub entries: Vec<FileEntry>,
    pub sources: Vec<Option<PathBuf>>,
    pub total: u64,
}

impl Manifest {
    fn push(&mut self, e: FileEntry, src: Option<PathBuf>) -> Result<(), &'static str> {
        if self.entries.len() >= MAX_ENTRIES {
            return Err("fileErrTooMany");
        }
        self.total = self.total.saturating_add(e.size);
        if self.total > MAX_TOTAL {
            return Err("fileErrTooBig");
        }
        self.entries.push(e);
        self.sources.push(src);
        Ok(())
    }

    fn walk(&mut self, dir: &Path, rel: &str, depth: usize) -> Result<(), &'static str> {
        let mut items: Vec<std::fs::DirEntry> = std::fs::read_dir(dir).map_err(|_| "fileErrRead")?.filter_map(|e| e.ok()).collect();
        items.sort_by_key(|e| e.file_name());
        for it in items {
            let Ok(md) = std::fs::symlink_metadata(it.path()) else { return Err("fileErrRead") };
            // links and junctions are not followed (a loop, or a whole other drive)
            if md.file_type().is_symlink() {
                continue;
            }
            let name = it.file_name().to_string_lossy().to_string();
            let path = format!("{rel}/{name}");
            if md.is_dir() {
                if depth + 1 >= MAX_DEPTH {
                    return Err("fileErrTooDeep");
                }
                self.push(FileEntry { path: path.clone(), size: 0, dir: true }, None)?;
                self.walk(&it.path(), &path, depth + 1)?;
            } else if md.is_file() {
                self.push(FileEntry { path, size: md.len(), dir: false }, Some(it.path()))?;
            }
        }
        Ok(())
    }
}

/// The offer for `paths` (files and folders the user chose); Err(i18n key) when it cannot go.
pub fn manifest(paths: &[PathBuf]) -> Result<Manifest, &'static str> {
    let mut m = Manifest::default();
    for p in paths {
        let md = std::fs::metadata(p).map_err(|_| "fileErrRead")?;
        // a drive's root has no name of its own: its letter
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| p.to_string_lossy().chars().filter(|c| c.is_alphanumeric()).collect());
        let name = if name.is_empty() { "dosya".to_string() } else { name };
        if md.is_dir() {
            m.push(FileEntry { path: name.clone(), size: 0, dir: true }, None)?;
            m.walk(p, &name, 1)?;
        } else {
            m.push(FileEntry { path: name, size: md.len(), dir: false }, Some(p.clone()))?;
        }
    }
    if m.entries.is_empty() {
        return Err("fileErrEmpty");
    }
    Ok(m)
}

/// (name of the first top-level item, top-level items, files) of a list.
fn summary(entries: &[FileEntry]) -> (String, u32, u32) {
    let tops: Vec<&str> = entries.iter().filter(|e| !e.path.contains('/')).map(|e| e.path.as_str()).collect();
    let files = entries.iter().filter(|e| !e.dir).count() as u32;
    (tops.first().map(|s| sanitize_name(s)).unwrap_or_default(), tops.len() as u32, files)
}

// ------------------------------------------------------------------------------------------------ the thread

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Offered,
    Sending,
    Finishing,
}

struct Outgoing {
    id: u32,
    m: Manifest,
    stage: Stage,
    since: Instant,
    cur: usize,
    file: Option<File>,
    offset: u64,
    hasher: Option<ring::digest::Context>,
    flow: Flow,
    done_files: u32,
    name: String,
    items: u32,
    files: u32,
}

struct Incoming {
    id: u32,
    entries: Vec<FileEntry>,
    /// Where each entry's folder is (files: the folder it goes in; folders: themselves).
    parent: Vec<PathBuf>,
    names: Vec<String>,
    /// Indexes of the files, in the order their data comes.
    order: Vec<usize>,
    next: usize,
    file: Option<(File, PathBuf)>,
    written: u64,
    hasher: ring::digest::Context,
    received: u64,
    last_ack: u64,
    done_files: u32,
    /// Folders made for this transfer (removed again when it fails and they stayed empty).
    created: Vec<PathBuf>,
    total: u64,
    name: String,
    items: u32,
    files: u32,
}

struct Worker<O: Fn(&Ctrl) -> bool> {
    dir: PathBuf,
    status: Arc<Status>,
    out: O,
    next_id: u32,
    tx: Option<Outgoing>,
    rx: Option<Incoming>,
    /// The link's last numbers (a transfer that starts mid-second takes them).
    link: (bool, u64, f64),
    /// The rate limit holds the next chunk back this long.
    wait_hint: Option<Duration>,
    last_report: Instant,
    rate: RateMeter,
}

/// Bytes per second over the last couple of seconds (for the UI).
#[derive(Default)]
struct RateMeter {
    samples: std::collections::VecDeque<(Instant, u64)>,
}

impl RateMeter {
    fn push(&mut self, bytes: u64) -> f64 {
        let now = Instant::now();
        self.samples.push_back((now, bytes));
        while self.samples.len() > 2 && now.duration_since(self.samples[0].0) > Duration::from_secs(3) {
            self.samples.pop_front();
        }
        let (t0, b0) = self.samples[0];
        let dt = now.duration_since(t0).as_secs_f64();
        if dt < 0.2 {
            0.0
        } else {
            bytes.saturating_sub(b0) as f64 / dt
        }
    }
}

fn digest() -> ring::digest::Context {
    ring::digest::Context::new(&ring::digest::SHA256)
}

/// The peer's reason as this side says it: the other user's cancel is "cancelled over there".
fn peer_reason(r: &str) -> String {
    match r {
        "fileErrCancelled" => "fileErrPeerCancelled".into(),
        "" => "fileErrUnknown".into(),
        r if r.starts_with("fileErr") && r.len() < 40 && r.chars().all(|c| c.is_ascii_alphanumeric()) => r.into(),
        _ => "fileErrUnknown".into(),
    }
}

impl<O: Fn(&Ctrl) -> bool> Worker<O> {
    fn new(dir: PathBuf, status: Arc<Status>, out: O) -> Self {
        Worker {
            dir,
            status,
            out,
            next_id: (now_us() as u32) | 1,
            tx: None,
            rx: None,
            link: (true, 0, 0.0),
            wait_hint: None,
            last_report: Instant::now() - REPORT_EVERY,
            rate: RateMeter::default(),
        }
    }

    fn run(&mut self, rx: mpsc::Receiver<Msg>) {
        loop {
            let wait = if self.tx.as_ref().is_some_and(|o| o.stage == Stage::Sending) {
                self.wait_hint.unwrap_or(Duration::from_millis(20)).min(Duration::from_millis(20))
            } else {
                Duration::from_millis(200)
            };
            match rx.recv_timeout(wait) {
                Ok(m) => {
                    if !self.handle(m) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.handle(Msg::Stop);
                    return;
                }
            }
            while let Ok(m) = rx.try_recv() {
                if !self.handle(m) {
                    return;
                }
            }
            self.pump();
            self.timeouts();
            self.report(false);
        }
    }

    /// False: stop the thread.
    fn handle(&mut self, m: Msg) -> bool {
        match m {
            Msg::Stop => {
                // the session ends: whatever is on its way is over (no resume)
                if let Some(o) = self.tx.take() {
                    let _ = (self.out)(&Ctrl::FileCancel { id: o.id, reason: "fileErrEnded".into() });
                    self.end_out(o, false, "fileErrEnded");
                }
                if let Some(i) = self.rx.take() {
                    let _ = (self.out)(&Ctrl::FileCancel { id: i.id, reason: "fileErrEnded".into() });
                    self.end_in(i, false, "fileErrEnded");
                }
                return false;
            }
            Msg::Cancel => {
                if let Some(o) = self.tx.take() {
                    let _ = (self.out)(&Ctrl::FileCancel { id: o.id, reason: "fileErrCancelled".into() });
                    self.end_out(o, false, "fileErrCancelled");
                }
                if let Some(i) = self.rx.take() {
                    let _ = (self.out)(&Ctrl::FileCancel { id: i.id, reason: "fileErrCancelled".into() });
                    self.end_in(i, false, "fileErrCancelled");
                }
            }
            Msg::Link { live, rtt_us, loss_pct } => {
                self.link = (live, rtt_us, loss_pct);
                if let Some(o) = self.tx.as_mut() {
                    o.flow.on_second(live, rtt_us, loss_pct);
                }
            }
            Msg::Send(paths) => self.start_send(paths),
            Msg::Net(c) => self.net(c),
        }
        true
    }

    // -------------------------------------------------------------------------------------------- sending

    fn start_send(&mut self, paths: Vec<PathBuf>) {
        let first = paths.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if self.tx.is_some() || self.rx.is_some() {
            let o = FileOutcome { incoming: false, ok: false, name: first, items: paths.len() as u32, reason: "fileErrBusy".into(), ..Default::default() };
            self.status.file_outcome(o, false);
            return;
        }
        self.status.update_files(|f| {
            f.active = Some(FileProgress { incoming: false, name: first.clone(), items: paths.len() as u32, preparing: true, ..Default::default() })
        });
        let m = match manifest(&paths) {
            Ok(m) => m,
            Err(key) => {
                let o = FileOutcome { incoming: false, ok: false, name: first, items: paths.len() as u32, reason: key.into(), ..Default::default() };
                self.status.file_outcome(o, true);
                return;
            }
        };
        let (name, items, files) = summary(&m.entries);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(2);
        let offer = Ctrl::FileOffer(FileOffer { id, entries: m.entries.clone(), total: m.total });
        if offer.to_bytes().len() + 4096 > MAX_CTRL_FRAME {
            let o = FileOutcome { incoming: false, ok: false, name, items, files, reason: "fileErrTooMany".into(), ..Default::default() };
            self.status.file_outcome(o, true);
            return;
        }
        let mut flow = Flow::new(now_us());
        flow.on_second(self.link.0, self.link.1, self.link.2);
        let o = Outgoing {
            id,
            m,
            stage: Stage::Offered,
            since: Instant::now(),
            cur: 0,
            file: None,
            offset: 0,
            hasher: None,
            flow,
            done_files: 0,
            name,
            items,
            files,
        };
        self.rate = RateMeter::default();
        if !(self.out)(&offer) {
            self.end_out(o, false, "fileErrEnded");
            return;
        }
        self.tx = Some(o);
        self.report(true);
    }

    /// Sends chunks while the window and the rate allow (at most ~20 ms at a time, so acks and a cancel are seen).
    fn pump(&mut self) {
        self.wait_hint = None;
        let t_end = Instant::now() + Duration::from_millis(20);
        let mut fail: Option<&'static str> = None;
        {
            let Some(o) = self.tx.as_mut() else { return };
            if o.stage != Stage::Sending {
                return;
            }
            let mut buf = vec![0u8; CHUNK];
            loop {
                if o.cur >= o.m.entries.len() {
                    o.stage = Stage::Finishing;
                    o.since = Instant::now();
                    break;
                }
                let e = &o.m.entries[o.cur];
                if e.dir {
                    o.cur += 1;
                    continue;
                }
                if o.file.is_none() {
                    let Some(src) = o.m.sources[o.cur].as_ref() else {
                        fail = Some("fileErrRead");
                        break;
                    };
                    match File::open(src) {
                        Ok(f) => {
                            o.file = Some(f);
                            o.offset = 0;
                            o.hasher = Some(digest());
                        }
                        Err(_) => {
                            fail = Some("fileErrRead");
                            break;
                        }
                    }
                }
                let left = e.size - o.offset;
                if left == 0 {
                    // the whole file went: it must end here (a file that shrank meanwhile fails below)
                    let hash = o.hasher.take().map(|h| hex(h.finish().as_ref())).unwrap_or_default();
                    o.file = None;
                    if !(self.out)(&Ctrl::FileEnd { id: o.id, index: o.cur as u32, sha256: hash }) {
                        fail = Some("fileErrEnded");
                        break;
                    }
                    o.done_files += 1;
                    o.cur += 1;
                    continue;
                }
                let n = (left as usize).min(CHUNK);
                match o.flow.wait_us(now_us(), n) {
                    Some(0) => {}
                    Some(w) => {
                        self.wait_hint = Some(Duration::from_micros(w));
                        break;
                    }
                    None => break,
                }
                let f = o.file.as_mut().expect("opened above");
                let mut got = 0;
                while got < n {
                    match f.read(&mut buf[got..n]) {
                        Ok(0) => break,
                        Ok(k) => got += k,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                if got < n {
                    // shorter than when it was listed (changed while sending, or unreadable now)
                    fail = Some("fileErrChanged");
                    break;
                }
                if let Some(h) = o.hasher.as_mut() {
                    h.update(&buf[..n]);
                }
                let msg = Ctrl::FileData { id: o.id, index: o.cur as u32, offset: o.offset, data: buf[..n].to_vec() };
                if !(self.out)(&msg) {
                    fail = Some("fileErrEnded");
                    break;
                }
                o.flow.on_sent(now_us(), n);
                o.offset += n as u64;
                if Instant::now() >= t_end {
                    break;
                }
            }
        }
        if let Some(key) = fail {
            if let Some(o) = self.tx.take() {
                if key != "fileErrEnded" {
                    let _ = (self.out)(&Ctrl::FileCancel { id: o.id, reason: key.into() });
                }
                self.end_out(o, false, key);
            }
        }
    }

    fn end_out(&mut self, o: Outgoing, ok: bool, reason: &str) {
        let bytes = if ok { o.m.total } else { o.flow.acked() };
        let out = FileOutcome {
            incoming: false,
            ok,
            name: o.name,
            items: o.items,
            files: if ok { o.files } else { o.done_files },
            bytes,
            reason: if ok { String::new() } else { reason.into() },
            ..Default::default()
        };
        self.status.file_outcome(out, true);
    }

    // -------------------------------------------------------------------------------------------- messages

    fn net(&mut self, c: Ctrl) {
        match c {
            Ctrl::FileOffer(o) => self.offer(o),
            Ctrl::FileAnswer { id, accept, reason } => {
                if self.tx.as_ref().is_some_and(|o| o.id == id && o.stage == Stage::Offered) {
                    if accept {
                        if let Some(o) = self.tx.as_mut() {
                            o.stage = Stage::Sending;
                            o.since = Instant::now();
                        }
                    } else if let Some(o) = self.tx.take() {
                        let r = if reason.is_empty() { "fileErrRejected".to_string() } else { peer_reason(&reason) };
                        self.end_out(o, false, &r);
                    }
                }
            }
            Ctrl::FileAck { id, bytes } => {
                if let Some(o) = self.tx.as_mut().filter(|o| o.id == id) {
                    o.flow.on_ack(bytes);
                }
            }
            Ctrl::FileDone { id } => {
                if self.tx.as_ref().is_some_and(|o| o.id == id && o.stage != Stage::Offered) {
                    if let Some(mut o) = self.tx.take() {
                        o.flow.on_ack(o.m.total);
                        self.end_out(o, true, "");
                    }
                }
            }
            Ctrl::FileCancel { id, reason } => {
                if self.tx.as_ref().is_some_and(|o| o.id == id) {
                    if let Some(o) = self.tx.take() {
                        self.end_out(o, false, &peer_reason(&reason));
                    }
                } else if self.rx.as_ref().is_some_and(|i| i.id == id) {
                    if let Some(i) = self.rx.take() {
                        self.end_in(i, false, &peer_reason(&reason));
                    }
                }
            }
            Ctrl::FileData { id, index, offset, data } => {
                if self.rx.as_ref().is_some_and(|i| i.id == id) {
                    if let Err(key) = self.write(index, offset, &data) {
                        self.fail_in(key);
                    }
                }
            }
            Ctrl::FileEnd { id, index, sha256 } => {
                if self.rx.as_ref().is_some_and(|i| i.id == id) {
                    if let Err(key) = self.end_file(index, &sha256) {
                        self.fail_in(key);
                    }
                }
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------------------------------------- receiving

    fn offer(&mut self, o: FileOffer) {
        let answer = |w: &Self, accept: bool, reason: &str| (w.out)(&Ctrl::FileAnswer { id: o.id, accept, reason: reason.into() });
        if self.tx.is_some() || self.rx.is_some() {
            answer(self, false, "fileErrBusy");
            return;
        }
        let (name, items, files) = summary(&o.entries);
        let refuse = |w: &mut Self, key: &str| {
            answer(w, false, key);
            let out = FileOutcome { incoming: true, ok: false, name: name.clone(), items, files, reason: key.into(), ..Default::default() };
            w.status.file_outcome(out, false);
        };
        if let Err(key) = check_offer(&o) {
            refuse(self, key);
            return;
        }
        if std::fs::create_dir_all(&self.dir).is_err() {
            refuse(self, "fileErrWrite");
            return;
        }
        if free_space(&self.dir).is_some_and(|free| free < o.total.saturating_add(DISK_SPARE)) {
            refuse(self, "fileErrDisk");
            return;
        }
        match self.plan(&o) {
            Ok(mut inc) => {
                inc.name = name;
                inc.items = items;
                inc.files = files;
                if !answer(self, true, "") {
                    self.end_in(inc, false, "fileErrEnded");
                    return;
                }
                self.rate = RateMeter::default();
                let only_folders = inc.order.is_empty();
                self.rx = Some(inc);
                self.report(true);
                if only_folders {
                    // nothing but (empty) folders: they are there already
                    self.complete_in();
                }
            }
            Err(key) => refuse(self, key),
        }
    }

    /// Where every entry goes. Top-level folders get a free name now ("Tatil (1)"); top-level files get theirs when
    /// they are complete.
    fn plan(&mut self, o: &FileOffer) -> Result<Incoming, &'static str> {
        let mut created: Vec<PathBuf> = vec![];
        let mut tops: HashMap<String, PathBuf> = HashMap::new();
        let mut parent = Vec::with_capacity(o.entries.len());
        let mut names = Vec::with_capacity(o.entries.len());
        let result = (|| {
            for e in &o.entries {
                let parts = split_path(&e.path).ok_or("fileErrBadName")?;
                let (top, rest) = parts.split_first().ok_or("fileErrBadName")?;
                if rest.is_empty() && !e.dir {
                    parent.push(self.dir.clone());
                    names.push(top.clone());
                    continue;
                }
                let root = match tops.get(top) {
                    Some(r) => r.clone(),
                    None => {
                        let r = make_unique_dir(&self.dir, top)?;
                        created.push(r.clone());
                        tops.insert(top.clone(), r.clone());
                        r
                    }
                };
                if rest.is_empty() {
                    parent.push(root.clone());
                    names.push(String::new());
                    continue;
                }
                let mut p = root.clone();
                for d in &rest[..rest.len() - 1] {
                    p.push(d);
                }
                if e.dir {
                    p.push(&rest[rest.len() - 1]);
                    if !p.exists() {
                        std::fs::create_dir_all(&p).map_err(|_| "fileErrWrite")?;
                        created.push(p.clone());
                    }
                    names.push(String::new());
                } else {
                    names.push(rest[rest.len() - 1].clone());
                }
                parent.push(p);
            }
            Ok::<(), &'static str>(())
        })();
        if let Err(k) = result {
            remove_empty(&created);
            return Err(k);
        }
        let order = duo_core::files::data_entries(&o.entries).map(|(i, _)| i).collect();
        Ok(Incoming {
            id: o.id,
            entries: o.entries.clone(),
            parent,
            names,
            order,
            next: 0,
            file: None,
            written: 0,
            hasher: digest(),
            received: 0,
            last_ack: 0,
            done_files: 0,
            created,
            total: o.total,
            name: String::new(),
            items: 0,
            files: 0,
        })
    }

    fn write(&mut self, index: u32, offset: u64, data: &[u8]) -> Result<(), &'static str> {
        let i = self.rx.as_mut().ok_or("fileErrIntegrity")?;
        let Some(&want) = i.order.get(i.next) else { return Err("fileErrIntegrity") };
        if index as usize != want || offset != i.written || i.written + data.len() as u64 > i.entries[want].size {
            return Err("fileErrIntegrity");
        }
        if i.file.is_none() {
            i.file = Some(open_part(&i.parent[want], &i.names[want])?);
            i.hasher = digest();
        }
        let (f, _) = i.file.as_mut().expect("opened above");
        f.write_all(data).map_err(|e| if e.raw_os_error() == Some(112) { "fileErrDisk" } else { "fileErrWrite" })?;
        i.hasher.update(data);
        i.written += data.len() as u64;
        i.received += data.len() as u64;
        if i.received - i.last_ack >= ACK_EVERY {
            i.last_ack = i.received;
            let _ = (self.out)(&Ctrl::FileAck { id: i.id, bytes: i.received });
        }
        Ok(())
    }

    fn end_file(&mut self, index: u32, sha256: &str) -> Result<(), &'static str> {
        let i = self.rx.as_mut().ok_or("fileErrIntegrity")?;
        let Some(&want) = i.order.get(i.next) else { return Err("fileErrIntegrity") };
        if index as usize != want {
            return Err("fileErrIntegrity");
        }
        if i.file.is_none() {
            // an empty file: no data came
            i.file = Some(open_part(&i.parent[want], &i.names[want])?);
            i.hasher = digest();
        }
        let (f, part) = i.file.take().expect("opened above");
        let hash = hex(std::mem::replace(&mut i.hasher, digest()).finish().as_ref());
        let flushed = f.sync_data().is_ok();
        drop(f);
        if i.written != i.entries[want].size || !hash.eq_ignore_ascii_case(sha256) {
            let _ = std::fs::remove_file(&part);
            return Err("fileErrIntegrity");
        }
        if !flushed {
            let _ = std::fs::remove_file(&part);
            return Err("fileErrWrite");
        }
        if place(&part, &i.parent[want], &i.names[want]).is_none() {
            let _ = std::fs::remove_file(&part);
            return Err("fileErrWrite");
        }
        i.done_files += 1;
        i.written = 0;
        i.next += 1;
        i.last_ack = i.received;
        let _ = (self.out)(&Ctrl::FileAck { id: i.id, bytes: i.received });
        if i.next >= i.order.len() {
            self.complete_in();
        }
        Ok(())
    }

    fn complete_in(&mut self) {
        if let Some(i) = self.rx.take() {
            let _ = (self.out)(&Ctrl::FileDone { id: i.id });
            self.end_in(i, true, "");
        }
    }

    /// This side found a problem with the incoming transfer: the other side is told, the partial file goes.
    fn fail_in(&mut self, key: &str) {
        if let Some(i) = self.rx.take() {
            let _ = (self.out)(&Ctrl::FileCancel { id: i.id, reason: key.into() });
            self.end_in(i, false, key);
        }
    }

    fn end_in(&mut self, mut i: Incoming, ok: bool, reason: &str) {
        if let Some((f, part)) = i.file.take() {
            drop(f);
            let _ = std::fs::remove_file(&part);
        }
        if !ok {
            remove_empty(&i.created);
        }
        let out = FileOutcome {
            incoming: true,
            ok,
            name: i.name,
            items: i.items,
            files: i.done_files,
            bytes: if ok { i.total } else { i.received },
            reason: if ok { String::new() } else { reason.into() },
            ..Default::default()
        };
        self.status.file_outcome(out, true);
    }

    // -------------------------------------------------------------------------------------------- upkeep

    fn timeouts(&mut self) {
        let expired = self.tx.as_ref().is_some_and(|o| match o.stage {
            Stage::Offered => o.since.elapsed() > ANSWER_WAIT,
            Stage::Finishing => o.since.elapsed() > DONE_WAIT,
            Stage::Sending => false,
        });
        if expired {
            if let Some(o) = self.tx.take() {
                let _ = (self.out)(&Ctrl::FileCancel { id: o.id, reason: "fileErrTimeout".into() });
                self.end_out(o, false, "fileErrTimeout");
            }
        }
    }

    fn report(&mut self, force: bool) {
        if !force && self.last_report.elapsed() < REPORT_EVERY {
            return;
        }
        self.last_report = Instant::now();
        let p = if let Some(o) = &self.tx {
            let bytes = o.flow.acked();
            Some(FileProgress {
                incoming: false,
                name: o.name.clone(),
                items: o.items,
                files: o.files,
                done_files: o.done_files,
                bytes,
                total: o.m.total,
                rate: self.rate.push(bytes),
                preparing: false,
            })
        } else if let Some(i) = &self.rx {
            Some(FileProgress {
                incoming: true,
                name: i.name.clone(),
                items: i.items,
                files: i.files,
                done_files: i.done_files,
                bytes: i.received,
                total: i.total,
                rate: self.rate.push(i.received),
                preparing: false,
            })
        } else {
            return;
        };
        self.status.update_files(|f| f.active = p);
    }
}

/// Free bytes for this user on the drive of `dir`.
fn free_space(dir: &Path) -> Option<u64> {
    use windows::core::HSTRING;
    let mut free = 0u64;
    unsafe { windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// A new folder `name` in `parent`, "name (1)" when taken.
fn make_unique_dir(parent: &Path, name: &str) -> Result<PathBuf, &'static str> {
    for _ in 0..1000 {
        let n = unique_name(name, true, |c| parent.join(c).exists());
        match std::fs::create_dir(parent.join(&n)) {
            Ok(()) => return Ok(parent.join(n)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("fileErrWrite"),
        }
    }
    Err("fileErrWrite")
}

/// A hidden-by-name partial file beside where `name` will go (never over anything).
fn open_part(parent: &Path, name: &str) -> Result<(File, PathBuf), &'static str> {
    std::fs::create_dir_all(parent).map_err(|_| "fileErrWrite")?;
    for n in 0..1000u32 {
        let part = parent.join(if n == 0 { format!(".{name}.duopart") } else { format!(".{name}.{n}.duopart") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(f) => return Ok((f, part)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("fileErrWrite"),
        }
    }
    Err("fileErrWrite")
}

/// Renames a checked partial file to `name` in `parent`, or "name (1)" ... when taken (never replaces a file).
fn place(part: &Path, parent: &Path, name: &str) -> Option<PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    for _ in 0..1000 {
        let n = unique_name(name, false, |c| parent.join(c).exists());
        let target = parent.join(&n);
        // no MOVEFILE_REPLACE_EXISTING: a file that appeared meanwhile is never overwritten, the next number is taken
        if unsafe { MoveFileExW(&HSTRING::from(part.as_os_str()), &HSTRING::from(target.as_os_str()), MOVE_FILE_FLAGS(0)) }.is_ok() {
            return Some(target);
        }
        if !target.exists() {
            return None;
        }
    }
    None
}

/// Removes the folders a failed transfer made, deepest first, as long as they are empty.
fn remove_empty(created: &[PathBuf]) {
    let mut v = created.to_vec();
    v.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for d in v {
        let _ = std::fs::remove_dir(&d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    /// A folder of its own under the temp directory, removed at the end.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("duo-files-{tag}-{}-{}", std::process::id(), now_us()));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(p: &Path, len: usize, seed: u8) -> PathBuf {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let data: Vec<u8> = (0..len).map(|i| (i as u32).wrapping_mul(2654435761).rotate_left(seed as u32) as u8 ^ seed).collect();
        std::fs::write(p, data).unwrap();
        p.to_path_buf()
    }

    fn sha(p: &Path) -> String {
        hex(ring::digest::digest(&ring::digest::SHA256, &std::fs::read(p).unwrap()).as_ref())
    }

    fn wait(what: &str, secs: u64, f: impl Fn() -> bool) {
        let t0 = Instant::now();
        while !f() {
            assert!(t0.elapsed() < Duration::from_secs(secs), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Two sides joined by a fake channel: what one sends goes to the other's `incoming` (a pump thread), and a
    /// tap may change or drop messages on the way to B (None = dropped).
    struct Pair {
        a: Option<FileXfer>,
        b: Option<FileXfer>,
        sa: Arc<Status>,
        sb: Arc<Status>,
        ha: Arc<FileHub>,
        hb: Arc<FileHub>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        pumps: Vec<JoinHandle<()>>,
        sent_to_b: Arc<Mutex<Vec<String>>>,
    }

    type Tap = Box<dyn FnMut(Ctrl) -> Option<Ctrl> + Send>;

    impl Pair {
        fn new(dir_a: &Path, dir_b: &Path, tap: Tap) -> Pair {
            Self::with_taps(dir_a, dir_b, tap, Box::new(Some))
        }

        /// `tap`: on the way to B; `back`: on the way to A.
        fn with_taps(dir_a: &Path, dir_b: &Path, tap: Tap, back: Tap) -> Pair {
            let (ta, ra) = mpsc::channel::<Ctrl>();
            let (tb, rb) = mpsc::channel::<Ctrl>();
            let (sa, sb) = (Arc::new(Status::default()), Arc::new(Status::default()));
            let (ha, hb) = (FileHub::new(dir_a.to_path_buf()), FileHub::new(dir_b.to_path_buf()));
            // both go over the wire as bytes, like the real channel
            let wire = |m: &Ctrl| Ctrl::from_bytes(&m.to_bytes()).unwrap();
            let a = FileXfer::start(ha.clone(), sa.clone(), move |m| tb.send(wire(m)).is_ok()).unwrap();
            let b = FileXfer::start(hb.clone(), sb.clone(), move |m| ta.send(wire(m)).is_ok()).unwrap();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let sent_to_b = Arc::new(Mutex::new(vec![]));
            let pump = |rx: Receiver<Ctrl>, to: Sender<Msg>, stop: Arc<std::sync::atomic::AtomicBool>, mut tap: Tap, log: Option<Arc<Mutex<Vec<String>>>>| {
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        if let Ok(m) = rx.recv_timeout(Duration::from_millis(20)) {
                            if let Some(l) = &log {
                                let kind = match &m {
                                    Ctrl::FileData { .. } => "data".to_string(),
                                    m => String::from_utf8_lossy(&m.to_bytes()).split('"').nth(3).unwrap_or("?").to_string(),
                                };
                                l.lock().unwrap().push(kind);
                            }
                            if let Some(m) = tap(m) {
                                let _ = to.send(Msg::Net(m));
                            }
                        }
                    }
                })
            };
            let pumps = vec![pump(rb, b.tx.clone(), stop.clone(), tap, Some(sent_to_b.clone())), pump(ra, a.tx.clone(), stop.clone(), back, None)];
            Pair { a: Some(a), b: Some(b), sa, sb, ha, hb, stop, pumps, sent_to_b }
        }

        fn last(&self, b: bool) -> Option<FileOutcome> {
            if b { self.sb.files().last } else { self.sa.files().last }
        }
    }

    impl Drop for Pair {
        fn drop(&mut self) {
            self.a.take();
            self.b.take();
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            for p in self.pumps.drain(..) {
                let _ = p.join();
            }
        }
    }

    #[test]
    fn files_and_a_folder_tree_arrive_whole_with_safe_names() {
        let (src, a, b) = (Tmp::new("src"), Tmp::new("a"), Tmp::new("b"));
        let one = write(&src.0.join("rapor ğüş.pdf"), 300_000, 1);
        let empty = write(&src.0.join("boş.txt"), 0, 2);
        let tree = src.0.join("Tatil");
        write(&tree.join("foto 1.jpg"), 70_000, 3);
        write(&tree.join("alt/derin/not.md"), 5, 4);
        std::fs::create_dir_all(tree.join("boş klasör")).unwrap();
        // something already has the names over there: nothing is overwritten
        std::fs::write(b.0.join("rapor ğüş.pdf"), b"eski").unwrap();
        std::fs::create_dir_all(b.0.join("Tatil")).unwrap();
        let p = Pair::new(&a.0, &b.0, Box::new(Some));
        assert!(p.ha.connected());
        p.ha.send(vec![one.clone(), empty.clone(), tree.clone()]).unwrap();
        wait("the transfer ends on both sides", 20, || p.last(false).is_some() && p.last(true).is_some());
        let (sent, got) = (p.last(false).unwrap(), p.last(true).unwrap());
        assert!(sent.ok && got.ok, "{sent:?} {got:?}");
        assert_eq!((got.incoming, got.items, got.files, got.bytes), (true, 3, 4, 300_000 + 70_000 + 5));
        assert_eq!((sent.incoming, sent.files, sent.name.as_str()), (false, 4, "rapor ğüş.pdf"));
        assert_eq!(std::fs::read(b.0.join("rapor ğüş.pdf")).unwrap(), b"eski", "the old file is still there");
        assert_eq!(sha(&b.0.join("rapor ğüş (1).pdf")), sha(&one));
        assert_eq!(std::fs::metadata(b.0.join("boş.txt")).unwrap().len(), 0);
        let t = b.0.join("Tatil (1)");
        assert_eq!(sha(&t.join("foto 1.jpg")), sha(&tree.join("foto 1.jpg")));
        assert_eq!(std::fs::read(t.join("alt/derin/not.md")).unwrap(), std::fs::read(tree.join("alt/derin/not.md")).unwrap());
        assert!(t.join("boş klasör").is_dir(), "empty folders come too");
        // no partial files left anywhere
        let mut left = vec![];
        fn find(d: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() {
                    find(&e.path(), out);
                } else if e.path().to_string_lossy().ends_with(".duopart") {
                    out.push(e.path());
                }
            }
        }
        find(&b.0, &mut left);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(p.sb.files().folder, b.0.display().to_string());
        assert!(p.sa.files().active.is_none() && p.sb.files().active.is_none());
        // the chunks went in order, at most a window ahead of the acknowledgements, and every file closed with its hash
        let log = p.sent_to_b.lock().unwrap().clone();
        assert_eq!(log.first().map(|s| s.as_str()), Some("fileOffer"));
        assert_eq!(log.iter().filter(|k| *k == "fileEnd").count(), 4);
        assert_eq!(log.iter().filter(|k| *k == "data").count(), 300_000usize.div_ceil(CHUNK) + 70_000usize.div_ceil(CHUNK) + 1);
    }

    #[test]
    fn without_acknowledgements_at_most_one_window_is_in_flight() {
        let (src, a, b) = (Tmp::new("src6"), Tmp::new("a6"), Tmp::new("b6"));
        let f = write(&src.0.join("pencere.bin"), 3 * 1024 * 1024, 8);
        // the receiver's acks are held back until `open`
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let held: Arc<Mutex<Vec<Ctrl>>> = Arc::default();
        let (o2, h2) = (open.clone(), held.clone());
        let back: Tap = Box::new(move |m| match m {
            Ctrl::FileAck { .. } if !o2.load(std::sync::atomic::Ordering::Relaxed) => {
                h2.lock().unwrap().push(m);
                None
            }
            m => Some(m),
        });
        let p = Pair::with_taps(&a.0, &b.0, Box::new(Some), back);
        p.ha.send(vec![f.clone()]).unwrap();
        wait("the window fills", 10, || p.sb.files().active.is_some_and(|x| x.bytes >= duo_core::files::WINDOW));
        std::thread::sleep(Duration::from_millis(600));
        let got = p.sb.files().active.unwrap().bytes;
        assert_eq!(got, duo_core::files::WINDOW, "exactly one window went, then the sender waited");
        assert!(!held.lock().unwrap().is_empty(), "the receiver did acknowledge");
        assert_eq!(p.sa.files().active.unwrap().bytes, 0, "the sender counts only acknowledged bytes");
        // the acks get through: the rest follows and arrives whole
        open.store(true, std::sync::atomic::Ordering::Relaxed);
        for m in held.lock().unwrap().drain(..) {
            p.a.as_ref().unwrap().incoming(m);
        }
        wait("done", 20, || p.last(false).is_some() && p.last(true).is_some());
        assert!(p.last(false).unwrap().ok && p.last(true).unwrap().ok);
        assert_eq!(sha(&b.0.join("pencere.bin")), sha(&f));
    }

    #[test]
    fn a_wrong_hash_deletes_the_partial_file_and_ends_the_transfer() {
        let (src, a, b) = (Tmp::new("src2"), Tmp::new("a2"), Tmp::new("b2"));
        let f = write(&src.0.join("bozuk.bin"), 200_000, 9);
        // one bit flips on the way (the size stays right): only the hash can tell
        let mut flipped = false;
        let tap: Tap = Box::new(move |m| match m {
            Ctrl::FileData { id, index, offset, mut data } if !flipped && offset > 0 => {
                flipped = true;
                data[10] ^= 1;
                Some(Ctrl::FileData { id, index, offset, data })
            }
            m => Some(m),
        });
        let p = Pair::new(&a.0, &b.0, tap);
        p.ha.send(vec![f]).unwrap();
        wait("both sides see the failure", 20, || p.last(false).is_some() && p.last(true).is_some());
        let (sent, got) = (p.last(false).unwrap(), p.last(true).unwrap());
        assert_eq!((sent.ok, sent.reason.as_str()), (false, "fileErrIntegrity"), "the sender is told why");
        assert_eq!((got.ok, got.reason.as_str(), got.files), (false, "fileErrIntegrity", 0));
        let left: Vec<_> = std::fs::read_dir(&b.0).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "neither the file nor its partial copy stays: {left:?}");
    }

    #[test]
    fn a_cancel_on_either_side_stops_it_and_cleans_up() {
        let (src, a, b) = (Tmp::new("src3"), Tmp::new("a3"), Tmp::new("b3"));
        let big = write(&src.0.join("Klasör/büyük.bin"), 8 * 1024 * 1024, 5);
        // a slow link: every chunk takes a while, so there is time to cancel in the middle
        let tap: Tap = Box::new(|m| {
            if matches!(m, Ctrl::FileData { .. }) {
                std::thread::sleep(Duration::from_millis(3));
            }
            Some(m)
        });
        let p = Pair::new(&a.0, &b.0, tap);
        p.ha.send(vec![big.parent().unwrap().to_path_buf()]).unwrap();
        wait("data flows", 10, || p.sb.files().active.is_some_and(|x| x.bytes > 0));
        // a second request while one runs is refused, the running one goes on
        p.ha.send(vec![big.clone()]).unwrap();
        wait("busy", 5, || p.last(false).is_some_and(|o| o.reason == "fileErrBusy"));
        assert!(p.sa.files().active.is_some(), "still on its way");
        // the receiver's user cancels
        assert!(p.hb.cancel());
        wait("both ended", 10, || p.sa.files().active.is_none() && p.last(true).is_some());
        assert_eq!(p.last(true).unwrap().reason, "fileErrCancelled");
        wait("sender told", 10, || p.last(false).is_some_and(|o| o.reason != "fileErrBusy"));
        assert_eq!(p.last(false).unwrap().reason, "fileErrPeerCancelled");
        let left: Vec<_> = std::fs::read_dir(&b.0).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "the partial file and the empty folder went: {left:?}");
        // the sender cancels its own next one, and a session that ends cancels too
        p.ha.send(vec![big.clone()]).unwrap();
        wait("data flows again", 10, || p.sb.files().active.is_some_and(|x| x.bytes > 0));
        assert!(p.ha.cancel());
        wait("cancelled", 10, || p.last(false).is_some_and(|o| o.reason == "fileErrCancelled"));
        wait("told", 10, || p.last(true).is_some_and(|o| o.reason == "fileErrPeerCancelled"));
        assert!(std::fs::read_dir(&b.0).unwrap().next().is_none());
    }

    #[test]
    fn the_session_ending_ends_the_transfer() {
        let (src, a, b) = (Tmp::new("src4"), Tmp::new("a4"), Tmp::new("b4"));
        let big = write(&src.0.join("x.bin"), 4 * 1024 * 1024, 6);
        let tap: Tap = Box::new(|m| {
            if matches!(m, Ctrl::FileData { .. }) {
                std::thread::sleep(Duration::from_millis(3));
            }
            Some(m)
        });
        let mut p = Pair::new(&a.0, &b.0, tap);
        p.ha.send(vec![big]).unwrap();
        wait("data flows", 10, || p.sb.files().active.is_some_and(|x| x.bytes > 0));
        p.b.take(); // the receiver's session ends
        assert!(!p.hb.connected(), "the app sees no session any more");
        assert_eq!(p.hb.send(vec![PathBuf::from("x")]), Err("fileErrNoSession"));
        assert_eq!(p.last(true).unwrap().reason, "fileErrEnded");
        wait("the sender hears it", 10, || p.last(false).is_some());
        assert_eq!(p.last(false).unwrap().reason, "fileErrEnded");
        assert!(std::fs::read_dir(&b.0).unwrap().next().is_none(), "no partial file");
    }

    #[test]
    fn folders_are_listed_recursively_without_following_links() {
        let src = Tmp::new("walk");
        write(&src.0.join("A/b.txt"), 3, 1);
        write(&src.0.join("A/C/d.txt"), 4, 1);
        std::fs::create_dir_all(src.0.join("A/E")).unwrap();
        // a junction back to the folder itself would be a loop: it is skipped (made only where mklink works)
        let _ = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(src.0.join("A/loop")).arg(src.0.join("A")).output();
        let m = manifest(&[src.0.join("A")]).unwrap();
        let paths: Vec<(&str, bool)> = m.entries.iter().map(|e| (e.path.as_str(), e.dir)).collect();
        assert_eq!(paths, [("A", true), ("A/C", true), ("A/C/d.txt", false), ("A/E", true), ("A/b.txt", false)]);
        assert_eq!(m.total, 7);
        assert!(m.sources[2].as_ref().unwrap().ends_with("d.txt") && m.sources[0].is_none());
        assert_eq!(manifest(&[]).err(), Some("fileErrEmpty"));
        assert_eq!(manifest(&[src.0.join("yok")]).err(), Some("fileErrRead"));
        assert_eq!(summary(&m.entries), ("A".to_string(), 1, 2));
        // the offer of this list passes the receiver's check
        assert_eq!(check_offer(&FileOffer { id: 1, entries: m.entries, total: m.total }), Ok(()));
    }

    #[test]
    fn hostile_offers_are_refused_before_anything_is_written() {
        let (a, b) = (Tmp::new("a5"), Tmp::new("b5"));
        let p = Pair::new(&a.0, &b.0, Box::new(Some));
        let bx = p.b.as_ref().unwrap();
        let e = |path: &str, size: u64| FileEntry { path: path.into(), size, dir: false };
        for (entries, total, want) in [
            (vec![e("../../evil.exe", 4)], 4, "fileErrBadName"),
            (vec![e("C:\\Windows\\evil.dll", 4)], 4, "fileErrBadName"),
            (vec![e("big.iso", MAX_TOTAL + 1)], MAX_TOTAL + 1, "fileErrTooBig"),
            (vec![e("a.txt", 4)], 5, "fileErrBadName"),
        ] {
            bx.incoming(Ctrl::FileOffer(FileOffer { id: 99, entries, total }));
            wait(want, 5, || p.last(true).is_some_and(|o| o.reason == want));
            p.sb.update_files(|f| f.last = None);
        }
        // a chunk for a transfer nobody offered goes nowhere
        bx.incoming(Ctrl::FileData { id: 5, index: 0, offset: 0, data: vec![1, 2, 3] });
        std::thread::sleep(Duration::from_millis(100));
        assert!(std::fs::read_dir(&b.0).unwrap().next().is_none());
        // a device name and a path in a name arrive as plain, safe names
        bx.incoming(Ctrl::FileOffer(FileOffer { id: 100, entries: vec![FileEntry { path: "CON".into(), size: 0, dir: false }], total: 0 }));
        bx.incoming(Ctrl::FileEnd { id: 100, index: 0, sha256: hex(ring::digest::digest(&ring::digest::SHA256, b"").as_ref()) });
        wait("arrived", 5, || p.last(true).is_some_and(|o| o.ok));
        assert!(b.0.join("_CON").is_file());
    }

    #[test]
    fn only_when_both_sides_move_files() {
        let mut peer = PeerCaps::default();
        assert!(!active(true, &peer), "an older version never gets a file message");
        peer.files = true;
        assert!(active(true, &peer));
        assert!(!active(false, &peer));
        assert_eq!(peer_reason("fileErrCancelled"), "fileErrPeerCancelled");
        assert_eq!(peer_reason("fileErrDisk"), "fileErrDisk");
        assert_eq!(peer_reason("<script>"), "fileErrUnknown", "only our own keys reach the UI");
    }
}
