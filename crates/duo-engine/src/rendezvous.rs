//! Where the two sides of "Kodla Bağlan" leave their (sealed) address lists for each other: a public relay, no
//! server of our own. The relay only ever sees a topic name and ciphertext (`duo_core::rdv`); the picture never
//! goes through it. Behind a trait so another backend (our own site later, an in-process one for tests) can be used.
//!
//! The default is ntfy.sh over HTTPS 443 (which school and campus firewalls let through): publish = POST to
//! `{base}/{topic}`, read = the JSON stream of `{base}/{topic}/json?since=2m` (the last two minutes first, then live
//! messages as they come). The base address is [`NTFY_BASE`] unless the settings carry another one
//! (`rendezvousUrl`, hidden; tests and a self-hosted relay).
use std::collections::HashMap;
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

pub const NTFY_BASE: &str = "https://ntfy.sh";

/// A place to leave short text messages under a topic and read them back.
pub trait Rendezvous: Send + Sync {
    /// Leaves one message (a sealed offer, < 4 KB of base64) on `topic`.
    fn publish(&self, topic: &str, body: &str) -> Result<()>;
    /// Reads `topic`: the messages of the last two minutes first, then new ones as they arrive.
    fn subscribe(&self, topic: &str) -> Result<Box<dyn Subscription>>;
    /// For the UI's details ("ntfy.sh").
    fn label(&self) -> String;
}

pub trait Subscription: Send {
    /// The next message within `wait` (None: nothing yet). An error = the subscription broke (subscribe again).
    fn next(&mut self, wait: Duration) -> Result<Option<String>>;
}

/// A relay topic holds letters, digits, '-' and '_' only (what `rdv` derives always does).
fn check_topic(topic: &str) -> Result<()> {
    if topic.is_empty() || topic.len() > 64 || !topic.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        bail!("bad topic");
    }
    Ok(())
}

/// The relay address from the settings: "" = ntfy.sh; otherwise an https:// address, or http:// on this PC
/// (a relay for tests). Anything else falls back to ntfy.sh.
pub fn relay_base(setting: &str) -> String {
    let s = setting.trim().trim_end_matches('/');
    let local_http = ["http://127.0.0.1", "http://localhost"].iter().any(|p| s == *p || s.starts_with(&format!("{p}:")) || s.starts_with(&format!("{p}/")));
    let ok = (s.starts_with("https://") && s.len() > 8 || local_http) && s.len() <= 200 && !s.contains(char::is_whitespace) && !s.contains(['?', '#']);
    if ok {
        s.to_string()
    } else {
        NTFY_BASE.to_string()
    }
}

// ------------------------------------------------------------------ ntfy

pub struct Ntfy {
    base: String,
    agent: ureq::Agent,
}

impl Ntfy {
    pub fn new(base: &str) -> Ntfy {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_recv_response(Some(Duration::from_secs(10)))
            .timeout_send_body(Some(Duration::from_secs(10)))
            // the stream stays open; ntfy sends a keepalive event every 45 s
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent("DuoScreen")
            .build()
            .into();
        Ntfy { base: relay_base(base), agent }
    }
}

/// One line of ntfy's JSON stream: only "message" events carry a message.
fn ntfy_message(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("event")?.as_str()? != "message" {
        return None;
    }
    Some(v.get("message")?.as_str()?.to_string())
}

struct NtfySub {
    rx: Receiver<Result<String>>,
    stop: Arc<AtomicBool>,
}

impl Subscription for NtfySub {
    fn next(&mut self, wait: Duration) -> Result<Option<String>> {
        match self.rx.recv_timeout(wait) {
            Ok(Ok(m)) => Ok(Some(m)),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(anyhow!("relay stream closed")),
        }
    }
}

impl Drop for NtfySub {
    fn drop(&mut self) {
        // the reading thread ends with the next line (a message or the 45 s keepalive) or the stream's end
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Rendezvous for Ntfy {
    fn publish(&self, topic: &str, body: &str) -> Result<()> {
        check_topic(topic)?;
        let url = format!("{}/{}", self.base, topic);
        let resp = self.agent.post(&url).send(body).map_err(|e| anyhow!("{e}"))?;
        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            bail!("HTTP {code}");
        }
        Ok(())
    }

    fn subscribe(&self, topic: &str) -> Result<Box<dyn Subscription>> {
        check_topic(topic)?;
        let url = format!("{}/{}/json?since=2m", self.base, topic);
        let resp = self.agent.get(&url).call().map_err(|e| anyhow!("{e}"))?;
        let code = resp.status().as_u16();
        if code != 200 {
            bail!("HTTP {code}");
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::Builder::new().name("duo-rdv-read".into()).spawn(move || {
            let mut resp = resp;
            let reader = std::io::BufReader::new(resp.body_mut().as_reader());
            for line in reader.lines() {
                if stop2.load(Ordering::Relaxed) {
                    return;
                }
                match line {
                    Ok(l) => {
                        if let Some(m) = ntfy_message(&l) {
                            if tx.send(Ok(m)).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(anyhow!("{e}")));
                        return;
                    }
                }
            }
            let _ = tx.send(Err(anyhow!("relay stream ended")));
        })?;
        Ok(Box::new(NtfySub { rx, stop }))
    }

    fn label(&self) -> String {
        self.base.trim_start_matches("https://").trim_start_matches("http://").to_string()
    }
}

// ------------------------------------------------------------------ in memory (tests, the command line's loopback)

#[derive(Default)]
struct Board {
    topics: HashMap<String, Vec<(Instant, String)>>,
}

/// A relay inside this process: what one side publishes, the other reads (with the same "last two minutes"
/// rule). `fail` makes every call fail (a relay that cannot be reached).
#[derive(Clone, Default)]
pub struct MemoryRendezvous {
    board: Arc<(Mutex<Board>, Condvar)>,
    pub fail: Arc<AtomicBool>,
    pub published: Arc<AtomicUsize>,
}

struct MemSub {
    board: Arc<(Mutex<Board>, Condvar)>,
    topic: String,
    next: usize,
    since: Instant,
}

impl Subscription for MemSub {
    fn next(&mut self, wait: Duration) -> Result<Option<String>> {
        let t_end = Instant::now() + wait;
        let (m, cv) = &*self.board;
        let mut b = m.lock().map_err(|_| anyhow!("lock"))?;
        loop {
            let list = b.topics.get(&self.topic).map(|l| l.as_slice()).unwrap_or(&[]);
            while self.next < list.len() {
                let (t, msg) = &list[self.next];
                self.next += 1;
                if *t >= self.since {
                    return Ok(Some(msg.clone()));
                }
            }
            let now = Instant::now();
            if now >= t_end {
                return Ok(None);
            }
            b = cv.wait_timeout(b, t_end - now).map_err(|_| anyhow!("lock"))?.0;
        }
    }
}

impl Rendezvous for MemoryRendezvous {
    fn publish(&self, topic: &str, body: &str) -> Result<()> {
        check_topic(topic)?;
        if self.fail.load(Ordering::Relaxed) {
            bail!("relay unreachable (test)");
        }
        let (m, cv) = &*self.board;
        m.lock().map_err(|_| anyhow!("lock"))?.topics.entry(topic.to_string()).or_default().push((Instant::now(), body.to_string()));
        self.published.fetch_add(1, Ordering::Relaxed);
        cv.notify_all();
        Ok(())
    }

    fn subscribe(&self, topic: &str) -> Result<Box<dyn Subscription>> {
        check_topic(topic)?;
        if self.fail.load(Ordering::Relaxed) {
            bail!("relay unreachable (test)");
        }
        let since = Instant::now().checked_sub(Duration::from_secs(120)).unwrap_or_else(Instant::now);
        Ok(Box::new(MemSub { board: self.board.clone(), topic: topic.to_string(), next: 0, since }))
    }

    fn label(&self) -> String {
        "memory".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_relay_address_is_ntfy_unless_a_valid_one_is_set() {
        assert_eq!(relay_base(""), NTFY_BASE);
        assert_eq!(relay_base("https://relay.example.org/"), "https://relay.example.org");
        assert_eq!(relay_base("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(relay_base("http://localhost:9"), "http://localhost:9");
        for bad in ["http://relay.example.org", "ftp://x", "https://", "https://a b", "http://127.0.0.1.evil.com", "https://x/?a", "javascript:alert(1)"] {
            assert_eq!(relay_base(bad), NTFY_BASE, "{bad}");
        }
    }

    #[test]
    fn ntfy_stream_lines() {
        assert_eq!(ntfy_message(r#"{"id":"a","time":1,"event":"message","topic":"t","message":"abc"}"#).as_deref(), Some("abc"));
        assert_eq!(ntfy_message(r#"{"id":"a","time":1,"event":"keepalive","topic":"t"}"#), None);
        assert_eq!(ntfy_message(r#"{"event":"open"}"#), None);
        assert_eq!(ntfy_message("garbage"), None);
    }

    #[test]
    fn memory_relay_delivers_old_and_new_messages_per_topic() {
        let r = MemoryRendezvous::default();
        r.publish("abc", "one").unwrap();
        r.publish("other", "x").unwrap();
        let mut s = r.subscribe("abc").unwrap();
        assert_eq!(s.next(Duration::from_millis(10)).unwrap().as_deref(), Some("one"), "the recent past first");
        assert_eq!(s.next(Duration::from_millis(10)).unwrap(), None);
        let r2 = r.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            r2.publish("abc", "two").unwrap();
        });
        assert_eq!(s.next(Duration::from_secs(2)).unwrap().as_deref(), Some("two"), "live");
        t.join().unwrap();
        assert!(r.publish("bad topic!", "x").is_err());
        r.fail.store(true, Ordering::Relaxed);
        assert!(r.publish("abc", "x").is_err());
        assert!(r.subscribe("abc").is_err());
    }
}
