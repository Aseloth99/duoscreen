//! "Son Oturumlar": one line per finished session (when, with whom, how long, how it went), newest first, kept in
//! `sessions.json` next to the settings (at most `MAX_RECORDS`). Numbers only: no addresses, no keys. The diagnostics
//! zip takes the file along.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const FILE: &str = "sessions.json";
pub const MAX_RECORDS: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionRecord {
    /// Start of the picture (Unix ms).
    pub started: u64,
    pub seconds: u64,
    /// "sender" (this PC shared its screen) or "receiver".
    pub role: String,
    pub peer_name: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// Averages over the session's seconds.
    pub fps: f64,
    pub latency_ms: f64,
    pub loss_pct: f64,
    pub mbps: f64,
    /// How it ended: "" = stopped by a user, else the error key ("errNetwork", ...).
    pub end: String,
}

/// Sums of the per-second link numbers of the running session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    /// When the first second was counted (Unix ms): the session's start (a pause in between does not move it).
    pub started: u64,
    pub seconds: u32,
    pub fps: f64,
    pub latency_ms: f64,
    pub latency_n: u32,
    pub loss_pct: f64,
    pub mbps: f64,
}

impl Totals {
    pub fn add(&mut self, now_ms: u64, fps: f64, latency_ms: f64, loss_pct: f64, mbps: f64) {
        if self.seconds == 0 {
            self.started = now_ms.saturating_sub(1000);
        }
        self.seconds += 1;
        self.fps += fps;
        if latency_ms > 0.0 {
            self.latency_ms += latency_ms;
            self.latency_n += 1;
        }
        self.loss_pct += loss_pct;
        self.mbps += mbps;
    }

    /// (fps, latency, loss, Mbps) averages, rounded to one decimal.
    pub fn averages(&self) -> (f64, f64, f64, f64) {
        let r1 = |v: f64| (v * 10.0).round() / 10.0;
        let n = self.seconds.max(1) as f64;
        let lat = if self.latency_n > 0 { self.latency_ms / self.latency_n as f64 } else { 0.0 };
        (r1(self.fps / n), r1(lat), r1(self.loss_pct / n), r1(self.mbps / n))
    }
}

pub struct History {
    path: PathBuf,
    pub records: Vec<SessionRecord>,
}

impl History {
    /// Reads the file (a missing or damaged one = no history).
    pub fn load(dir: &Path) -> History {
        let path = dir.join(FILE);
        let records = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Vec<SessionRecord>>(&b).ok()).unwrap_or_default();
        History { path, records }
    }

    /// Adds sessions (oldest first) at the top and writes the file.
    pub fn add(&mut self, new: Vec<SessionRecord>) -> std::io::Result<()> {
        if new.is_empty() {
            return Ok(());
        }
        for r in new {
            self.records.insert(0, r);
        }
        self.records.truncate(MAX_RECORDS);
        self.save()
    }

    pub fn clear(&mut self) -> std::io::Result<()> {
        self.records.clear();
        self.save()
    }

    fn save(&self) -> std::io::Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.records).unwrap_or_default())?;
        std::fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(i: u64) -> SessionRecord {
        SessionRecord { started: i, seconds: 60, role: "sender".into(), peer_name: format!("PC {i}"), ..Default::default() }
    }

    #[test]
    fn newest_first_bounded_and_back_from_the_file() {
        let dir = std::env::temp_dir().join(format!("duo-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = History::load(&dir);
        assert!(h.records.is_empty(), "no file yet");
        h.add(vec![rec(1), rec(2)]).unwrap();
        assert_eq!(h.records.iter().map(|r| r.started).collect::<Vec<_>>(), [2, 1]);
        h.add((3..=150).map(rec).collect()).unwrap();
        assert_eq!(h.records.len(), MAX_RECORDS);
        assert_eq!(h.records[0].started, 150);
        let again = History::load(&dir);
        assert_eq!(again.records, h.records);
        h.clear().unwrap();
        assert!(History::load(&dir).records.is_empty());
        // a damaged file is no history, not an error
        std::fs::write(dir.join(FILE), b"{oops").unwrap();
        assert!(History::load(&dir).records.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn averages_skip_seconds_without_a_latency() {
        let mut t = Totals::default();
        t.add(10_000, 60.0, 12.0, 0.5, 20.0);
        t.add(11_000, 58.0, 0.0, 1.5, 22.0);
        assert_eq!(t.averages(), (59.0, 12.0, 1.0, 21.0));
        assert_eq!(t.started, 9_000, "the first counted second began a second earlier");
        assert_eq!(Totals::default().averages(), (0.0, 0.0, 0.0, 0.0));
    }
}
