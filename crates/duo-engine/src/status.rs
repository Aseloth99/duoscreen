//! What the UI sees: the session, the link numbers and the pairing dialog (JSON names = `src/lib/api.ts`).
//! Engines update a [`Status`]; the app turns it into `AppState` events.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use duo_core::link::{LinkGrade, LinkQuality, LinkSample, LinkWarning};
use duo_core::stages::Stages;
use duo_core::stats::Rolling;
use serde::Serialize;

pub fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Searching,
    Connecting,
    Pairing,
    Streaming,
    Paused,
    Error,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub phase: Phase,
    pub peer_id: String,
    pub peer_name: String,
    pub peer_addr: String,
    pub codec: String,
    pub codec_note: String,
    pub width: u32,
    pub height: u32,
    pub encoder: String,
    /// Sender: the picture is encoded on the CPU (Microsoft's software H.264 encoder: "Yazılımla Kodla", no hardware
    /// encoder, or the graphics card's kept failing in this run).
    pub encoder_software: bool,
    pub decoder: String,
    pub error: String,
    pub error_detail: String,
    pub since: u64,
    pub stream_hidden: bool,
    /// Sender: the monitor being shared and whether it is the virtual display (else a monitor is mirrored).
    pub source_name: String,
    pub source_virtual: bool,
    /// Sender: the shared monitor's size ("Genişletilmiş ekran (sanal, 2880×1620)").
    pub source_width: u32,
    pub source_height: u32,
    /// The receiver's mouse and keyboard may use the shared screen in this session (both sides show it).
    pub remote_input: bool,
    /// Copied text goes both ways in this session ("Panoyu Paylaş" on both computers).
    pub clipboard: bool,
    /// "Pilde Tasarruf" is limiting the picture: "" no, "local" this PC runs on its battery, "remote" the other one.
    pub power_saving: String,
    /// The stream's size when a bad link lowered it ("Bağlantı kötüyse çözünürlüğü düşür"); 0 x 0 = the full size
    /// (`width` x `height`).
    pub reduced_width: u32,
    pub reduced_height: u32,
    /// The receiver's touch screen works on the shared screen in this session (control on, both sides can).
    pub touch: bool,
    /// The receiver's pen works on the shared screen in this session.
    pub pen: bool,
    /// "Dosya Aktarımı" works in this session (both computers have it on).
    pub files: bool,
    /// "Pilde Tasarruf": the frame rate the picture is held at (0 = not held) and why: "low" (a battery under 30 %),
    /// "saver" (Windows' battery saver), "" (not held). `power_saving` says whose battery.
    pub power_fps: u32,
    pub power_reason: String,
    /// "Sesi Diğer Bilgisayarda Çal": the sender's sound goes to the receiver in this session.
    pub audio: bool,
    /// "Kablolu bağlantı": both computers wired at a gigabit or more; the slower side's speed (Mbit/s), 0 = no.
    pub cable_mbps: u32,
    /// When (clock::now_us) this session's first encoded frame went out, 0 = none yet. Not for the UI: the
    /// graphics card → software fallback counts only sessions whose encoder never got to stream for long.
    #[serde(skip)]
    pub first_frame_us: u64,
    /// How the two computers reach each other: "lan" (on the network), "codeLocal" / "codeDirect" ("Kodla Bağlan":
    /// a LAN address, or directly through the NATs); "" before a connection.
    pub path: String,
}

/// "Kodla Bağlan": the code this PC shows or was given, and where finding the other computer is (JSON names =
/// api.ts `CodeLink`). The code itself is here only while this PC shows it, never in the diagnostics.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodeLink {
    /// Code mode is on (a code is shown here, or one typed here is being used).
    pub active: bool,
    /// The code was made here (shown with its countdown) or typed here.
    pub mine: bool,
    /// "482-913-275" while this PC shows it, else "".
    pub code: String,
    /// Unix ms when the code stops being offered (0 while a session found by it runs).
    pub expires_at: u64,
    /// "" | "starting" | "published" | "found" | "trying" | "connected" | "failed"
    pub stage: String,
    /// The other computer's name as it gave it ("" until found).
    pub peer_name: String,
    /// i18n key of the probable cause when an attempt failed ("codeHintBlocked", ...); "" otherwise.
    pub hint: String,
    pub detail: String,
}

/// "Dosya Aktarımı": what is moving now and how the last transfer ended (JSON names = api.ts `FileTransfer`).
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileTransfer {
    pub active: Option<FileProgress>,
    pub last: Option<FileOutcome>,
    /// Where files from the other computer go (Downloads\DuoScreen).
    pub folder: String,
}

/// A transfer on its way.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileProgress {
    /// The files come from the other computer.
    pub incoming: bool,
    /// The first top-level file or folder ("rapor.pdf", "Tatil").
    pub name: String,
    /// Top-level files and folders, and the files among everything.
    pub items: u32,
    pub files: u32,
    pub done_files: u32,
    pub bytes: u64,
    pub total: u64,
    /// Bytes per second over the last moments.
    pub rate: f64,
    /// The list of files is still being made (a big folder).
    pub preparing: bool,
}

/// How a transfer ended.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileOutcome {
    pub incoming: bool,
    pub ok: bool,
    pub name: String,
    pub items: u32,
    /// Files that arrived (or went) whole.
    pub files: u32,
    pub bytes: u64,
    /// i18n key when it did not work ("fileErrIntegrity", "fileErrCancelled", ...).
    pub reason: String,
    /// Unix ms.
    pub at: u64,
    /// Counts outcomes: the app shows a toast once for each new one.
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkHistory {
    pub rtt_ms: Vec<f64>,
    pub loss_pct: Vec<f64>,
    pub bitrate_mbps: Vec<f64>,
    pub latency_ms: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkStats {
    pub grade: LinkGrade,
    pub warning: String,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub loss_pct: f64,
    pub residual_loss_pct: f64,
    pub bitrate_mbps: f64,
    pub target_mbps: f64,
    pub fps: f64,
    pub target_fps: f64,
    pub latency_ms: f64,
    pub fec_pct: f64,
    pub recovered: u64,
    pub retransmits: u64,
    pub keyframes: u64,
    /// Where the picture's delay comes from (the last second with a moving picture).
    pub stages: Stages,
    /// Pictures that came late enough to be seen as a hitch in the last minute.
    pub late_minute: u64,
    pub history: LinkHistory,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairingPrompt {
    pub active: bool,
    pub code: String,
    pub peer_name: String,
    pub peer_id: String,
    pub incoming: bool,
    pub local_confirmed: bool,
    pub expires_at: u64,
    pub result: String,
}

/// One second of link numbers from an engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkSecond {
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub loss_pct: f64,
    pub residual_loss_pct: f64,
    pub bitrate_mbps: f64,
    pub target_mbps: f64,
    pub fps: f64,
    pub target_fps: f64,
    pub latency_ms: f64,
    pub fec_pct: f64,
    pub recovered: u64,
    pub retransmits: u64,
    pub keyframes: u64,
    pub starved: bool,
    pub stages: Stages,
    pub late: u64,
}

struct LinkState {
    /// The running session's sums ("Son Oturumlar").
    totals: crate::history::Totals,
    stats: LinkStats,
    quality: LinkQuality,
    rtt: Rolling,
    loss: Rolling,
    rate: Rolling,
    lat: Rolling,
    late: Rolling,
}

/// Shared status of the running engine. Every change bumps `version` (the app sends an event when it moved).
/// "Bağlantıyı Test Et": running (with progress) or the last outcome, on both computers.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkTestState {
    pub running: bool,
    /// 0..1
    pub progress: f64,
    /// The other computer.
    pub peer_name: String,
    /// i18n key of a failure ("errNotPaired", "errPeerOld", ...) and its detail; "" when it worked.
    pub error: String,
    pub error_detail: String,
    pub result: Option<duo_core::proto::LinkTestResult>,
}

pub struct Status {
    session: Mutex<SessionStatus>,
    code: Mutex<CodeLink>,
    files: Mutex<FileTransfer>,
    link_test: Mutex<LinkTestState>,
    /// When the running test last moved (ms since the epoch): one that stops moving is ended (`link_test`).
    link_test_at: AtomicU64,
    link: Mutex<LinkState>,
    pairing: Mutex<PairingPrompt>,
    answer: (Mutex<Option<bool>>, Condvar),
    pub version: AtomicU64,
    /// Sessions that ended, not yet written to the history file.
    finished: Mutex<Vec<crate::history::SessionRecord>>,
}

impl Default for Status {
    fn default() -> Self {
        Status {
            session: Mutex::new(SessionStatus::default()),
            code: Mutex::new(CodeLink::default()),
            files: Mutex::new(FileTransfer::default()),
            link_test: Mutex::new(LinkTestState::default()),
            link_test_at: AtomicU64::new(0),
            link: Mutex::new(LinkState {
                totals: Default::default(),
                stats: LinkStats::default(),
                quality: LinkQuality::default(),
                rtt: Rolling::new(60),
                loss: Rolling::new(60),
                rate: Rolling::new(60),
                lat: Rolling::new(60),
                late: Rolling::new(60),
            }),
            pairing: Mutex::new(PairingPrompt::default()),
            answer: (Mutex::new(None), Condvar::new()),
            version: AtomicU64::new(1),
            finished: Mutex::new(vec![]),
        }
    }
}

impl Status {
    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn session(&self) -> SessionStatus {
        self.session.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// "Dosya Aktarımı": the transfer on its way and the last outcome.
    pub fn code(&self) -> CodeLink {
        self.code.lock().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn update_code(&self, f: impl FnOnce(&mut CodeLink)) {
        if let Ok(mut c) = self.code.lock() {
            let before = c.clone();
            f(&mut c);
            if *c != before {
                self.bump();
            }
        }
    }

    pub fn files(&self) -> FileTransfer {
        self.files.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update_files(&self, f: impl FnOnce(&mut FileTransfer)) {
        if let Ok(mut s) = self.files.lock() {
            let before = s.clone();
            f(&mut s);
            if *s != before {
                self.bump();
            }
        }
    }

    /// A transfer ended (`ends_active`: the one in progress; false for a request refused while another one runs):
    /// `o` is the last outcome, with the next sequence number.
    pub fn file_outcome(&self, mut o: FileOutcome, ends_active: bool) {
        self.update_files(|f| {
            o.seq = f.last.as_ref().map(|l| l.seq).unwrap_or(0) + 1;
            o.at = unix_ms();
            if ends_active {
                f.active = None;
            }
            f.last = Some(o);
        });
    }

    /// The test's state. A test that has not moved for [`LINK_TEST_STALL_MS`] is over ("the other computer did not
    /// answer"): whatever went wrong, the button never stays disabled.
    pub fn link_test(&self) -> LinkTestState {
        let Ok(mut s) = self.link_test.lock() else { return LinkTestState::default() };
        if s.running && unix_ms().saturating_sub(self.link_test_at.load(Ordering::Relaxed)) > LINK_TEST_STALL_MS {
            s.running = false;
            s.error = "errTimeout".into();
            s.error_detail = "no progress for 30 s".into();
            drop(s);
            self.bump();
            return self.link_test.lock().map(|s| s.clone()).unwrap_or_default();
        }
        s.clone()
    }

    pub fn update_link_test(&self, f: impl FnOnce(&mut LinkTestState)) {
        if let Ok(mut s) = self.link_test.lock() {
            let before = s.clone();
            f(&mut s);
            if s.running {
                self.link_test_at.store(unix_ms(), Ordering::Relaxed);
            }
            if *s != before {
                self.bump();
            }
        }
    }

    /// A test starts (the sender asked for it): running, no result yet.
    pub fn begin_link_test(&self, peer_name: &str) {
        self.update_link_test(|l| *l = LinkTestState { running: true, peer_name: peer_name.to_string(), ..Default::default() });
    }

    /// No test can run any more (the role stopped): one still marked running is over, without a result.
    pub fn end_link_test(&self) {
        self.update_link_test(|l| l.running = false);
    }

    #[cfg(test)]
    fn age_link_test(&self, ms: u64) {
        self.link_test_at.fetch_sub(ms, Ordering::Relaxed);
    }

    pub fn link(&self) -> LinkStats {
        self.link.lock().map(|s| s.stats.clone()).unwrap_or_default()
    }

    pub fn pairing(&self) -> PairingPrompt {
        self.pairing.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Changes the session status; a phase change restarts the "since" clock.
    pub fn update_session(&self, f: impl FnOnce(&mut SessionStatus)) {
        if let Ok(mut s) = self.session.lock() {
            let before = s.clone();
            f(&mut s);
            if s.phase != before.phase {
                s.since = unix_ms();
            }
            if *s != before {
                self.bump();
            }
        }
    }

    pub fn set_phase(&self, p: Phase) {
        self.update_session(|s| {
            s.phase = p;
            if p != Phase::Error {
                s.error.clear();
                s.error_detail.clear();
            }
        });
    }

    /// Error state with an i18n key (`errNetwork`, ...) and the raw detail for the tooltip.
    pub fn set_error(&self, key: &str, detail: &str) {
        self.update_session(|s| {
            s.phase = Phase::Error;
            s.error = key.to_string();
            s.error_detail = detail.chars().take(400).collect();
        });
    }

    /// Back to idle; the peer and stream fields are cleared, link numbers too.
    pub fn reset(&self, phase: Phase) {
        self.update_session(|s| {
            let keep_err = (phase == Phase::Error).then(|| (s.error.clone(), s.error_detail.clone()));
            *s = SessionStatus { phase, ..Default::default() };
            if let Some((e, d)) = keep_err {
                s.error = e;
                s.error_detail = d;
            }
        });
        if let Ok(mut guard) = self.link.lock() {
            let l = &mut *guard;
            l.stats = LinkStats::default();
            l.quality = LinkQuality::default();
            l.totals = Default::default();
            for r in [&mut l.rtt, &mut l.loss, &mut l.rate, &mut l.lat, &mut l.late] {
                r.clear();
            }
        }
        self.bump();
    }

    /// Engines call this once a second.
    pub fn push_second(&self, now_us: u64, s: &LinkSecond) {
        if let Ok(mut l) = self.link.lock() {
            let sample = LinkSample { rtt_ms: s.rtt_ms, jitter_ms: s.jitter_ms, loss_pct: s.loss_pct, starved: s.starved };
            let (grade, warning) = l.quality.update(now_us, &sample);
            if s.fps > 0.0 {
                l.totals.add(unix_ms(), s.fps, s.latency_ms, s.loss_pct, s.bitrate_mbps);
            }
            l.rtt.push(s.rtt_ms);
            l.loss.push(s.loss_pct);
            l.rate.push(s.bitrate_mbps);
            l.lat.push(s.latency_ms);
            l.late.push(s.late as f64);
            // a still picture sends no frames: the parts measured last stay (the bar must not blink)
            let stages = if s.stages.known { s.stages.rounded() } else { l.stats.stages };
            let r2 = |v: f64| (v * 100.0).round() / 100.0;
            l.stats = LinkStats {
                grade,
                warning: if warning == LinkWarning::None { String::new() } else { warning.key().to_string() },
                rtt_ms: r2(s.rtt_ms),
                jitter_ms: r2(s.jitter_ms),
                loss_pct: r2(s.loss_pct),
                residual_loss_pct: r2(s.residual_loss_pct),
                bitrate_mbps: r2(s.bitrate_mbps),
                target_mbps: r2(s.target_mbps),
                fps: r2(s.fps),
                target_fps: s.target_fps,
                latency_ms: r2(s.latency_ms),
                fec_pct: r2(s.fec_pct),
                recovered: s.recovered,
                retransmits: s.retransmits,
                keyframes: s.keyframes,
                stages,
                late_minute: l.late.to_vec().iter().sum::<f64>() as u64,
                history: LinkHistory { rtt_ms: l.rtt.to_vec(), loss_pct: l.loss.to_vec(), bitrate_mbps: l.rate.to_vec(), latency_ms: l.lat.to_vec() },
            };
        }
        self.bump();
    }

    /// The session ended (`end`: "" or the error key): one line for "Son Oturumlar" if a picture ran.
    pub fn finish_session(&self, role: &str, end: &str) {
        let s = self.session();
        let totals = self.link.lock().map(|l| l.totals).unwrap_or_default();
        if totals.seconds == 0 {
            return;
        }
        let (fps, latency_ms, loss_pct, mbps) = totals.averages();
        let rec = crate::history::SessionRecord {
            started: totals.started,
            seconds: unix_ms().saturating_sub(totals.started) / 1000,
            role: role.into(),
            peer_name: s.peer_name.clone(),
            codec: s.codec.clone(),
            width: s.width,
            height: s.height,
            fps,
            latency_ms,
            loss_pct,
            mbps,
            end: end.into(),
        };
        if let Ok(mut f) = self.finished.lock() {
            f.push(rec);
        }
        // the totals belong to this session only
        if let Ok(mut l) = self.link.lock() {
            l.totals = Default::default();
        }
    }

    /// Sessions ended since the last call (oldest first).
    pub fn take_finished(&self) -> Vec<crate::history::SessionRecord> {
        self.finished.lock().map(|mut f| std::mem::take(&mut *f)).unwrap_or_default()
    }

    // -------------------------------------------------------------- pairing dialog

    /// Opens the dialog and waits for the local user's answer (true = codes match) or the timeout.
    pub fn ask_pairing(&self, code: &str, peer_name: &str, peer_id: &str, incoming: bool, timeout: Duration) -> Option<bool> {
        self.open_pairing(code, peer_name, peer_id, incoming, timeout);
        self.wait_pairing(timeout)
    }

    /// Opens the dialog (and forgets any earlier answer). Called on the session's own thread, before the wait is
    /// handed to a helper thread: opened there, a dialog could open after the session had already closed it with
    /// `end_pairing` (peer gone at once) and then stay open for good.
    pub fn open_pairing(&self, code: &str, peer_name: &str, peer_id: &str, incoming: bool, timeout: Duration) {
        if let Ok(mut a) = self.answer.0.lock() {
            *a = None;
        }
        if let Ok(mut p) = self.pairing.lock() {
            *p = PairingPrompt {
                active: true,
                code: code.to_string(),
                peer_name: peer_name.to_string(),
                peer_id: peer_id.to_string(),
                incoming,
                local_confirmed: false,
                expires_at: unix_ms() + timeout.as_millis() as u64,
                result: String::new(),
            };
        }
        self.bump();
    }

    /// Waits for the answer to the open dialog: Some(true/false) from the user, `end_pairing` (Some(false)) or None
    /// after the timeout.
    pub fn wait_pairing(&self, timeout: Duration) -> Option<bool> {
        let (m, cv) = &self.answer;
        let deadline = std::time::Instant::now() + timeout;
        let mut g = m.lock().ok()?;
        while g.is_none() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            g = cv.wait_timeout(g, left).ok()?.0;
        }
        *g
    }

    /// The UI's "Kodlar Aynı" / "Vazgeç".
    pub fn answer_pairing(&self, accept: bool) -> bool {
        let active = self.pairing.lock().map(|p| p.active).unwrap_or(false);
        if !active {
            return false;
        }
        if let Ok(mut p) = self.pairing.lock() {
            p.local_confirmed = accept;
        }
        let (m, cv) = &self.answer;
        if let Ok(mut a) = m.lock() {
            *a = Some(accept);
        }
        cv.notify_all();
        self.bump();
        true
    }

    /// Closes the dialog with a result ("done", "rejected", "timeout", "mismatch") shown for a moment.
    pub fn end_pairing(&self, result: &str) {
        if let Ok(mut p) = self.pairing.lock() {
            p.active = false;
            p.result = result.to_string();
        }
        // a late answer must not leak into the next dialog
        if let Ok(mut a) = self.answer.0.lock() {
            *a = Some(false);
        }
        self.answer.1.notify_all();
        self.bump();
    }

    pub fn clear_pairing_result(&self) {
        if let Ok(mut p) = self.pairing.lock() {
            if !p.active && !p.result.is_empty() {
                p.result.clear();
                drop(p);
                self.bump();
            }
        }
    }
}

/// A running connection test that has not moved for this long is over (see [`Status::link_test`]).
pub const LINK_TEST_STALL_MS: u64 = 30_000;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_link_test_never_stays_running() {
        let s = Status::default();
        s.begin_link_test("Salon");
        let l = s.link_test();
        assert!(l.running && l.peer_name == "Salon" && l.result.is_none() && l.error.is_empty());
        // progress keeps it alive
        s.age_link_test(LINK_TEST_STALL_MS - 1_000);
        s.update_link_test(|l| l.progress = 0.5);
        s.age_link_test(LINK_TEST_STALL_MS - 1_000);
        assert!(s.link_test().running, "it moved less than 30 s ago");
        // a test nobody runs any more (its request was dropped, the other side vanished) ends by itself
        s.age_link_test(2_000);
        let l = s.link_test();
        assert!(!l.running && l.error == "errTimeout", "{l:?}");
        assert!(!s.link_test().running);
        // the role stopped before the test began: over at once, no error
        s.begin_link_test("Salon");
        s.end_link_test();
        let l = s.link_test();
        assert!(!l.running && l.error.is_empty(), "{l:?}");
    }

    #[test]
    fn json_names_match_the_ui() {
        let s = Status::default();
        s.update_session(|x| {
            x.phase = Phase::Streaming;
            x.stream_hidden = true;
        });
        let v = serde_json::to_value(s.session()).unwrap();
        assert_eq!(v["phase"], "streaming");
        assert_eq!(v["streamHidden"], true);
        assert!(v.get("errorDetail").is_some() && v.get("codecNote").is_some());
        for k in ["powerSaving", "powerFps", "powerReason", "audio", "cableMbps"] {
            assert!(v.get(k).is_some(), "{k}");
        }
        s.push_second(0, &LinkSecond { rtt_ms: 2.345, loss_pct: 0.5, ..Default::default() });
        let l = serde_json::to_value(s.link()).unwrap();
        assert_eq!(l["rttMs"], 2.35);
        assert_eq!(l["grade"], "good");
        assert_eq!(l["warning"], "");
        assert_eq!(l["history"]["rttMs"].as_array().unwrap().len(), 1);
        let p = serde_json::to_value(s.pairing()).unwrap();
        for k in ["active", "code", "peerName", "peerId", "incoming", "localConfirmed", "expiresAt", "result"] {
            assert!(p.get(k).is_some(), "{k}");
        }
    }

    #[test]
    fn the_parts_of_the_delay_stay_while_nothing_moves() {
        let s = Status::default();
        let stages = Stages::new(6.0, 10.52, 4.0, 7.5);
        s.push_second(0, &LinkSecond { stages, late: 2, ..Default::default() });
        s.push_second(1_000_000, &LinkSecond { late: 1, ..Default::default() });
        let l = s.link();
        assert_eq!((l.stages.network_ms, l.late_minute), (4.5, 3));
        assert!(l.stages.known, "a still second keeps the last measurement");
        let v = serde_json::to_value(&l).unwrap();
        assert_eq!(v["stages"]["prepareMs"], 6.0);
        assert_eq!(v["lateMinute"], 3);
        s.reset(Phase::Idle);
        assert!(!s.link().stages.known && s.link().late_minute == 0);
    }

    #[test]
    fn errors_and_reset() {
        let s = Status::default();
        let v0 = s.version.load(Ordering::Relaxed);
        s.set_error("errNetwork", "bağlantı koptu");
        assert!(s.version.load(Ordering::Relaxed) > v0);
        assert_eq!(s.session().error, "errNetwork");
        s.set_phase(Phase::Connecting);
        assert_eq!(s.session().error, "");
        s.update_session(|x| x.peer_name = "X".into());
        s.reset(Phase::Idle);
        assert_eq!(s.session().peer_name, "");
    }

    #[test]
    fn pairing_dialog_answers_and_times_out() {
        let s = Arc::new(Status::default());
        let s2 = s.clone();
        let t = std::thread::spawn(move || s2.ask_pairing("123 456", "Laptop", "abcd", true, Duration::from_secs(5)));
        // wait until the dialog is open
        while !s.pairing().active {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(s.pairing().code, "123 456");
        assert!(s.answer_pairing(true));
        assert_eq!(t.join().unwrap(), Some(true));
        assert!(s.pairing().local_confirmed);
        s.end_pairing("done");
        assert!(!s.pairing().active);
        assert!(!s.answer_pairing(true), "no dialog open");
        assert_eq!(s.ask_pairing("1", "x", "y", false, Duration::from_millis(50)), None, "timeout");
    }

    /// The session opens the dialog itself and only the wait runs on a helper thread: a session that ends at once
    /// (the peer left) closes the dialog for good, and the late waiter returns at once instead of after 90 s.
    #[test]
    fn a_dialog_closed_before_the_wait_starts_stays_closed() {
        let s = Status::default();
        s.open_pairing("123 456", "Laptop", "abcd", true, Duration::from_secs(90));
        assert!(s.pairing().active);
        s.end_pairing("rejected");
        let t0 = std::time::Instant::now();
        assert_eq!(s.wait_pairing(Duration::from_secs(90)), Some(false));
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert!(!s.pairing().active, "nothing reopened it");
        // the next dialog starts without the old answer
        s.open_pairing("654 321", "Laptop", "abcd", true, Duration::from_millis(60));
        assert_eq!(s.wait_pairing(Duration::from_millis(60)), None);
    }
}
