//! A session's clipboard sharing ("Panoyu Paylaş"): a thread of its own watches this PC's clipboard, sends the
//! text the user copies and puts the other side's text on the clipboard. Runs only when both sides share it
//! (`active`) and ends with the session. The decisions are in `duo_media::clipboard::ClipSync`.
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use duo_core::proto::{Ctrl, PeerCaps, MAX_CTRL_FRAME};
use duo_media::clipboard::{serve, system_seq, wake, Board, SharedBoard, SystemBoard};

use crate::channel::{send, SharedWriter};

/// This side shares (its setting) and so does the other one (its caps; older versions never do).
pub fn active(own: bool, peer: &PeerCaps) -> bool {
    own && peer.clipboard
}

pub struct ClipShare {
    tx: Option<Sender<String>>,
    thread: Option<JoinHandle<()>>,
    thread_id: Arc<AtomicU32>,
}

impl ClipShare {
    /// `memory`: a clipboard in memory instead of this PC's (the loopback check).
    pub fn start(memory: Option<SharedBoard>, writer: SharedWriter) -> Option<ClipShare> {
        let out = move |text: String| -> bool {
            let m = Ctrl::Clipboard { text };
            // escaping can grow a text full of control characters past a control message: it stays here
            if m.to_bytes().len() + 1024 > MAX_CTRL_FRAME {
                return true;
            }
            send(&writer, &m).is_ok()
        };
        Self::start_with(memory, out)
    }

    fn start_with(mut memory: Option<SharedBoard>, out: impl Fn(String) -> bool + Send + 'static) -> Option<ClipShare> {
        let (tx, rx) = mpsc::channel::<String>();
        // "from now on" is now, not whenever the thread gets going
        let seq = match memory.as_mut() {
            Some(b) => b.seq(),
            None => system_seq(),
        };
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid = thread_id.clone();
        let thread = std::thread::Builder::new()
            .name("duo-clip".into())
            .spawn(move || match memory {
                Some(b) => serve(b, seq, rx, out, &tid),
                // the window behind the clipboard belongs to this thread
                None => {
                    if let Some(b) = SystemBoard::new() {
                        serve(b, seq, rx, out, &tid)
                    }
                }
            })
            .ok()?;
        Some(ClipShare { tx: Some(tx), thread: Some(thread), thread_id })
    }

    /// Text from the other side.
    pub fn incoming(&self, text: String) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(text);
            wake(self.thread_id.load(Ordering::Acquire));
        }
    }
}

impl Drop for ClipShare {
    /// Ends the thread (within one poll). A send stuck on a dead connection is not waited for longer than a second.
    fn drop(&mut self) {
        self.tx.take();
        wake(self.thread_id.load(Ordering::Acquire));
        if let Some(t) = self.thread.take() {
            let t0 = Instant::now();
            while !t.is_finished() && t0.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(10));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duo_media::clipboard::MemoryBoard;
    use std::sync::{Arc, Mutex};

    fn wait(what: &str, f: impl Fn() -> bool) {
        let t0 = Instant::now();
        while !f() {
            assert!(t0.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn only_when_both_sides_share() {
        let mut peer = PeerCaps::default();
        assert!(!active(true, &peer));
        peer.clipboard = true;
        assert!(active(true, &peer));
        assert!(!active(false, &peer));
    }

    #[test]
    fn two_threads_trade_copies_and_stop_with_the_session() {
        let (ba, bb): (SharedBoard, SharedBoard) = (Arc::new(Mutex::new(MemoryBoard::default())), Arc::new(Mutex::new(MemoryBoard::default())));
        // what one sends goes to the other, like over the control channel
        let (fwd_b_tx, fwd_b_rx) = mpsc::channel::<String>();
        let (fwd_a_tx, fwd_a_rx) = mpsc::channel::<String>();
        let a = ClipShare::start_with(Some(ba.clone()), move |t| fwd_b_tx.send(t).is_ok()).unwrap();
        let b = ClipShare::start_with(Some(bb.clone()), move |t| fwd_a_tx.send(t).is_ok()).unwrap();
        let pump = |a: &ClipShare, b: &ClipShare| {
            while let Ok(t) = fwd_b_rx.try_recv() {
                b.incoming(t);
            }
            while let Ok(t) = fwd_a_rx.try_recv() {
                a.incoming(t);
            }
        };
        ba.lock().unwrap().copy("Gönderici: merhaba");
        wait("a's copy reaches b", || {
            pump(&a, &b);
            bb.lock().unwrap().text.as_deref() == Some("Gönderici: merhaba")
        });
        bb.lock().unwrap().copy("Alıcı: dünya");
        wait("b's copy reaches a", || {
            pump(&a, &b);
            ba.lock().unwrap().text.as_deref() == Some("Alıcı: dünya")
        });
        // a few more polls: nothing bounces
        for _ in 0..8 {
            pump(&a, &b);
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(bb.lock().unwrap().writes, ["Gönderici: merhaba"]);
        assert_eq!(ba.lock().unwrap().writes, ["Alıcı: dünya"]);
        let t0 = Instant::now();
        drop(a);
        drop(b);
        assert!(t0.elapsed() < Duration::from_secs(1), "both threads end, none is left behind: {:?}", t0.elapsed());
    }
}
