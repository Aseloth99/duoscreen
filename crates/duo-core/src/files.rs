//! "Dosya Aktarımı": the rules of a file transfer that need no Windows API (the engine's `files` module does the
//! disk and the channel).
//!
//! - Names from the other computer are never trusted: every path component goes through [`sanitize_name`] (no
//!   separators, no "..", no reserved device names, no characters Windows refuses), and a name that is already
//!   taken becomes "ad (1).uzantı" ([`unique_name`]).
//! - An offer is checked as a whole before anything is written ([`check_offer`]): size cap, entry count, depth.
//! - [`Flow`] decides when the next chunk may go: at most [`WINDOW`] bytes unacknowledged, and while the picture is
//!   on screen a rate that backs off as soon as the link shows queueing or loss (the video comes first).
use crate::proto::{FileEntry, FileOffer};

/// Largest transfer (all files together): 20 GB.
pub const MAX_TOTAL: u64 = 20 * 1024 * 1024 * 1024;
/// Most files and folders in one transfer.
pub const MAX_ENTRIES: usize = 10_000;
/// Deepest folder nesting.
pub const MAX_DEPTH: usize = 32;
/// Longest name of one file or folder (characters).
pub const MAX_NAME: usize = 120;
/// Bytes in one `Ctrl::FileData`.
pub const CHUNK: usize = 64 * 1024;
/// Most bytes sent and not yet acknowledged.
pub const WINDOW: u64 = 512 * 1024;
/// The receiver acknowledges after this many bytes (and at the end of every file).
pub const ACK_EVERY: u64 = 128 * 1024;

/// Rate while the picture is on screen: starts here and adapts between the two bounds (bytes/s).
pub const START_RATE: f64 = 8.0 * 1024.0 * 1024.0;
pub const MIN_RATE: f64 = 1024.0 * 1024.0;
pub const MAX_RATE: f64 = 120.0 * 1024.0 * 1024.0;
/// The link counts as busy when the round trip is this much above its quietest value (µs) ...
pub const QUEUE_LIMIT_US: u64 = 15_000;
/// ... or when this share of the video's packets is lost (%).
pub const LOSS_LIMIT_PCT: f64 = 2.0;

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4",
    "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A name the other side sent, made safe to create in a folder of this PC: one component only (separators and the
/// characters Windows refuses become '_'), no control characters, no trailing dots or spaces, never "." / "..",
/// never a reserved device name ("CON", "nul.txt" -> "_CON", "_nul.txt"), at most [`MAX_NAME`] characters (the
/// extension kept), never empty ("dosya").
pub fn sanitize_name(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    // "." and ".." (any run of dots alone) would mean this folder or the one above it
    if !s.trim().is_empty() && s.trim().chars().all(|c| c == '.') {
        s = s.trim().replace('.', "_");
    }
    s = s.trim().trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        s = "dosya".into();
    }
    if s.chars().count() > MAX_NAME {
        let (stem, ext) = split_ext(&s);
        let ext: String = if ext.chars().count() <= 16 { ext.to_string() } else { String::new() };
        let keep = MAX_NAME.saturating_sub(ext.chars().count()).max(1);
        s = stem.chars().take(keep).collect::<String>().trim_end_matches(['.', ' ']).to_string() + &ext;
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        s = format!("_{s}");
    }
    s
}

/// ("rapor", ".pdf"); a leading dot is part of the name (".gitignore" has no extension).
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `name` itself when it is free, else "ad (1).uzantı", "ad (2).uzantı", ... (folders: "klasör (1)").
pub fn unique_name(name: &str, is_dir: bool, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = if is_dir { (name, "") } else { split_ext(name) };
    for n in 1..100_000u32 {
        let c = format!("{stem} ({n}){ext}");
        if !taken(&c) {
            return c;
        }
    }
    format!("{stem} (100000){ext}")
}

/// The components of an entry's relative path, each one sanitized. None for a path no honest sender produces: empty,
/// absolute, with "." or ".." or an empty component, or deeper than [`MAX_DEPTH`].
pub fn split_path(path: &str) -> Option<Vec<String>> {
    if path.is_empty() || path.starts_with(['/', '\\']) || path.contains(':') {
        return None;
    }
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    if parts.len() > MAX_DEPTH || parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return None;
    }
    Some(parts.into_iter().map(sanitize_name).collect())
}

/// Checks an offer before anything is written: Err(i18n key) refuses it.
pub fn check_offer(o: &FileOffer) -> Result<(), &'static str> {
    if o.entries.is_empty() {
        return Err("fileErrEmpty");
    }
    if o.entries.len() > MAX_ENTRIES {
        return Err("fileErrTooMany");
    }
    if o.total > MAX_TOTAL {
        return Err("fileErrTooBig");
    }
    let mut sum: u64 = 0;
    for e in &o.entries {
        if split_path(&e.path).is_none() {
            return Err("fileErrBadName");
        }
        if e.dir && e.size != 0 {
            return Err("fileErrBadName");
        }
        sum = sum.checked_add(e.size).ok_or("fileErrTooBig")?;
    }
    if sum != o.total {
        return Err("fileErrBadName");
    }
    Ok(())
}

/// The files of an offer (folders left out), as (index into `entries`, entry): the order the data comes in.
pub fn data_entries(entries: &[FileEntry]) -> impl Iterator<Item = (usize, &FileEntry)> {
    entries.iter().enumerate().filter(|(_, e)| !e.dir)
}

/// Lower-case hex of a hash.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// When the next chunk may go. `sent` / `acked` count the transfer's data bytes.
#[derive(Debug, Clone)]
pub struct Flow {
    pub window: u64,
    sent: u64,
    acked: u64,
    /// bytes/s while the picture is on screen.
    rate: f64,
    tokens: f64,
    last_us: u64,
    /// The picture is on screen (the video is moving): the rate applies. Off (paused, closed): only the window.
    live: bool,
    min_rtt_us: u64,
}

impl Flow {
    pub fn new(now_us: u64) -> Flow {
        Flow { window: WINDOW, sent: 0, acked: 0, rate: START_RATE, tokens: CHUNK as f64, last_us: now_us, live: true, min_rtt_us: u64::MAX }
    }

    pub fn in_flight(&self) -> u64 {
        self.sent - self.acked
    }

    pub fn acked(&self) -> u64 {
        self.acked
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn live(&self) -> bool {
        self.live
    }

    /// The receiver has written `bytes` in all (acks only move forward, never past what was sent).
    pub fn on_ack(&mut self, bytes: u64) {
        self.acked = self.acked.max(bytes.min(self.sent));
    }

    fn refill(&mut self, now_us: u64) {
        let dt = now_us.saturating_sub(self.last_us) as f64 / 1e6;
        self.last_us = now_us.max(self.last_us);
        // a short burst at most (50 ms of the rate, at least one chunk): pacing, not a pile-up after an idle spell
        let cap = (self.rate * 0.05).max(CHUNK as f64);
        self.tokens = (self.tokens + dt * self.rate).min(cap);
    }

    /// How long until `n` more bytes may go: Some(0) = now, Some(µs) = the rate holds them back, None = the window
    /// is full (an ack frees it).
    pub fn wait_us(&mut self, now_us: u64, n: usize) -> Option<u64> {
        if self.in_flight() + n as u64 > self.window && self.in_flight() > 0 {
            return None;
        }
        if !self.live {
            return Some(0);
        }
        self.refill(now_us);
        if self.tokens >= n as f64 {
            return Some(0);
        }
        Some((((n as f64 - self.tokens) / self.rate) * 1e6).ceil().max(1.0) as u64)
    }

    pub fn on_sent(&mut self, now_us: u64, n: usize) {
        if self.live {
            self.refill(now_us);
            self.tokens -= n as f64;
        }
        self.sent += n as u64;
    }

    /// Once a second from the session: whether the picture is on screen, the round trip now (µs, 0 = unknown) and
    /// the video's packet loss (%). Busy link: half the rate; calm: a quarter more (to `MAX_RATE`).
    pub fn on_second(&mut self, live: bool, rtt_us: u64, loss_pct: f64) {
        self.live = live;
        if rtt_us > 0 {
            self.min_rtt_us = self.min_rtt_us.min(rtt_us);
        }
        let queued = rtt_us > 0 && self.min_rtt_us != u64::MAX && rtt_us > self.min_rtt_us + QUEUE_LIMIT_US;
        if queued || loss_pct > LOSS_LIMIT_PCT {
            self.rate = (self.rate * 0.5).max(MIN_RATE);
        } else {
            self.rate = (self.rate * 1.25).min(MAX_RATE);
        }
        self.tokens = self.tokens.min((self.rate * 0.05).max(CHUNK as f64));
    }

    /// Tests: the rate in use.
    #[cfg(test)]
    fn set_rate(&mut self, r: f64) {
        self.rate = r;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_the_other_side_are_made_safe() {
        assert_eq!(sanitize_name("rapor.pdf"), "rapor.pdf");
        assert_eq!(sanitize_name("ğüşıöç ÇĞÜŞİÖ.txt"), "ğüşıöç ÇĞÜŞİÖ.txt");
        assert_eq!(sanitize_name("..\\..\\Windows\\win.ini"), ".._.._Windows_win.ini");
        assert_eq!(sanitize_name("a/b"), "a_b");
        assert_eq!(sanitize_name("C:evil"), "C_evil");
        assert_eq!(sanitize_name(".."), "__");
        assert_eq!(sanitize_name("."), "_");
        assert_eq!(sanitize_name("..."), "___");
        assert_eq!(sanitize_name(""), "dosya");
        assert_eq!(sanitize_name("   "), "dosya");
        assert_eq!(sanitize_name("ad. . ."), "ad");
        assert_eq!(sanitize_name("x\u{7}y\r\n"), "x_y__");
        assert_eq!(sanitize_name("what?<>|*\".txt"), "what______.txt");
        // reserved device names, also with an extension or another case
        for (raw, want) in [("CON", "_CON"), ("nul.txt", "_nul.txt"), ("Com1.tar.gz", "_Com1.tar.gz"), ("lpt9", "_lpt9"), ("aux ", "_aux")] {
            assert_eq!(sanitize_name(raw), want, "{raw}");
        }
        assert_eq!(sanitize_name("CONSOLE.txt"), "CONSOLE.txt", "only the exact device names");
        assert_eq!(sanitize_name(".gitignore"), ".gitignore");
        // too long: cut, the extension kept
        let long = format!("{}.docx", "ş".repeat(300));
        let s = sanitize_name(&long);
        assert_eq!(s.chars().count(), MAX_NAME);
        assert!(s.ends_with(".docx"));
        for raw in ["a/b", "..", "CON", "x:y", "a\\b\\c", "\u{0}"] {
            let s = sanitize_name(raw);
            assert!(!s.contains(['/', '\\', ':']) && s != "." && s != "..", "{raw} -> {s}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let taken = ["rapor.pdf", "rapor (1).pdf", "Tatil", "Tatil (1)", ".gitignore", "arşiv.tar.gz"];
        let t = |n: &str| taken.contains(&n);
        assert_eq!(unique_name("yeni.txt", false, t), "yeni.txt");
        assert_eq!(unique_name("rapor.pdf", false, t), "rapor (2).pdf");
        assert_eq!(unique_name("Tatil", true, t), "Tatil (2)");
        assert_eq!(unique_name(".gitignore", false, t), ".gitignore (1)");
        assert_eq!(unique_name("arşiv.tar.gz", false, t), "arşiv.tar (1).gz");
        assert_eq!(unique_name("v1.2", true, |n| n == "v1.2"), "v1.2 (1)", "a folder's dot is not an extension");
    }

    #[test]
    fn relative_paths_stay_inside_their_folder() {
        assert_eq!(split_path("Tatil/foto 1.jpg"), Some(vec!["Tatil".into(), "foto 1.jpg".into()]));
        assert_eq!(split_path("a\\b"), Some(vec!["a".into(), "b".into()]));
        assert_eq!(split_path("Tatil/CON/x?.txt"), Some(vec!["Tatil".into(), "_CON".into(), "x_.txt".into()]));
        for bad in ["", "/etc/passwd", "\\\\server\\share", "C:\\Windows", "a/../b", "../x", "a/./b", "a//b", "a/", "x:y"] {
            assert_eq!(split_path(bad), None, "{bad}");
        }
        let deep = vec!["d"; MAX_DEPTH + 1].join("/");
        assert_eq!(split_path(&deep), None);
        assert!(split_path(&vec!["d"; MAX_DEPTH].join("/")).is_some());
    }

    #[test]
    fn offers_are_checked_as_a_whole() {
        let e = |p: &str, size: u64, dir: bool| FileEntry { path: p.into(), size, dir };
        let ok = FileOffer { id: 1, entries: vec![e("Tatil", 0, true), e("Tatil/a.jpg", 10, false), e("b.txt", 5, false)], total: 15 };
        assert_eq!(check_offer(&ok), Ok(()));
        assert_eq!(check_offer(&FileOffer { entries: vec![], total: 0, ..ok.clone() }), Err("fileErrEmpty"));
        assert_eq!(check_offer(&FileOffer { total: 16, ..ok.clone() }), Err("fileErrBadName"), "the sizes must add up");
        assert_eq!(check_offer(&FileOffer { entries: vec![e("../x", 1, false)], total: 1, ..ok.clone() }), Err("fileErrBadName"));
        assert_eq!(check_offer(&FileOffer { entries: vec![e("d", 3, true)], total: 3, ..ok.clone() }), Err("fileErrBadName"));
        let big = FileOffer { entries: vec![e("film.mkv", MAX_TOTAL + 1, false)], total: MAX_TOTAL + 1, ..ok.clone() };
        assert_eq!(check_offer(&big), Err("fileErrTooBig"));
        let at_cap = FileOffer { entries: vec![e("film.mkv", MAX_TOTAL, false)], total: MAX_TOTAL, ..ok.clone() };
        assert_eq!(check_offer(&at_cap), Ok(()), "20 GB exactly is allowed");
        let overflow = FileOffer { entries: vec![e("a", u64::MAX, false), e("b", 2, false)], total: 1, ..ok.clone() };
        assert_eq!(check_offer(&overflow), Err("fileErrTooBig"));
        let many = FileOffer { entries: (0..=MAX_ENTRIES).map(|i| e(&format!("f{i}"), 0, false)).collect(), total: 0, ..ok.clone() };
        assert_eq!(check_offer(&many), Err("fileErrTooMany"));
        assert_eq!(data_entries(&ok.entries).map(|(i, _)| i).collect::<Vec<_>>(), [1, 2], "folders carry no data");
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn the_window_holds_back_data_until_it_is_acknowledged() {
        let mut f = Flow::new(0);
        f.on_second(false, 0, 0.0); // picture closed: only the window counts
        let mut t = 0;
        let mut chunks = 0;
        while f.wait_us(t, CHUNK) == Some(0) {
            f.on_sent(t, CHUNK);
            chunks += 1;
            t += 10;
            assert!(chunks < 100, "the window must close");
        }
        assert_eq!(chunks as u64, WINDOW / CHUNK as u64);
        assert_eq!(f.wait_us(t, CHUNK), None, "full: wait for an ack");
        f.on_ack(CHUNK as u64 * 2);
        assert_eq!(f.in_flight(), WINDOW - 2 * CHUNK as u64);
        assert_eq!(f.wait_us(t, CHUNK), Some(0));
        // acks never go back nor past what was sent
        f.on_ack(1);
        assert_eq!(f.acked(), 2 * CHUNK as u64);
        f.on_ack(u64::MAX);
        assert_eq!(f.acked(), WINDOW);
        assert_eq!(f.in_flight(), 0);
        // a chunk bigger than the window still goes when nothing is in flight
        assert_eq!(f.wait_us(t, WINDOW as usize * 2), Some(0));
    }

    #[test]
    fn while_the_picture_shows_the_rate_paces_the_chunks() {
        let mut f = Flow::new(0);
        f.set_rate(1024.0 * 1024.0); // 1 MB/s = 16 chunks a second
        let mut t = 0u64;
        let mut sent = 0u64;
        while t < 2_000_000 {
            match f.wait_us(t, CHUNK) {
                Some(0) => {
                    f.on_sent(t, CHUNK);
                    sent += CHUNK as u64;
                    f.on_ack(sent); // a fast receiver: only the rate holds it back
                }
                Some(w) => t += w,
                None => panic!("the window is never full here"),
            }
        }
        let mbps = sent as f64 / 2.0 / (1024.0 * 1024.0);
        assert!((0.9..=1.1).contains(&mbps), "{mbps} MB/s");
        // closed picture: no pacing
        f.on_second(false, 0, 0.0);
        assert_eq!(f.wait_us(t, CHUNK), Some(0));
    }

    #[test]
    fn the_rate_backs_off_when_the_video_suffers_and_climbs_back() {
        let mut f = Flow::new(0);
        let r0 = f.rate();
        f.on_second(true, 2_000, 0.0); // quietest round trip so far
        assert!(f.rate() > r0, "calm: more");
        let r1 = f.rate();
        f.on_second(true, 2_000 + QUEUE_LIMIT_US + 1_000, 0.0);
        assert_eq!(f.rate(), r1 * 0.5, "queueing: half");
        f.on_second(true, 3_000, LOSS_LIMIT_PCT + 1.0);
        assert_eq!(f.rate(), r1 * 0.25, "loss: half again");
        for _ in 0..50 {
            f.on_second(true, 100_000, 50.0);
        }
        assert_eq!(f.rate(), MIN_RATE, "never below the floor");
        for _ in 0..60 {
            f.on_second(true, 2_500, 0.0);
        }
        assert_eq!(f.rate(), MAX_RATE, "and never above the cap");
        // an unknown round trip is not taken for queueing
        f.on_second(true, 0, 0.0);
        assert_eq!(f.rate(), MAX_RATE);
    }
}
