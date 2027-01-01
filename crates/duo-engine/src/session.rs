//! What both sides of a session share: the context, how a session ends, waiting for control messages, the trust
//! check and the pairing dialog right after the handshake.
use duo_core::lang::t;
use duo_core::tf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use duo_core::config::Role;
use duo_core::crypto::{format_sas, Identity};
use duo_core::proto::{Ctrl, BYE_AGAIN};
use duo_core::trust::TrustStore;
use crate::clock::now_us;

use crate::channel::{send, Secured};
use crate::status::{unix_ms, Phase, Status};

pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(90);

/// A session whose picture is shown ends after this long without a single packet from the other side (both sides
/// ping several times a second, also while paused): the picture is frozen, a new connection is the way back.
pub const QUIET_US: u64 = 6_000_000;
/// While the picture is closed (Esc; the sender is paused) nothing is frozen on screen, so the session waits out a
/// much longer Wi-Fi stall (a roam, a background scan, the router's band steering) instead of ending and coming back
/// as a new session.
pub const PAUSED_QUIET_US: u64 = 45_000_000;

/// How long either side waits without a packet before it ends the session (`paused`: the picture is closed).
pub fn quiet_limit_us(paused: bool) -> u64 {
    if paused {
        PAUSED_QUIET_US
    } else {
        QUIET_US
    }
}

/// Everything a session needs from the app.
#[derive(Clone)]
pub struct Ctx {
    pub identity: Arc<Identity>,
    pub name: String,
    pub trust: Arc<Mutex<TrustStore>>,
    pub status: Arc<Status>,
    /// Set by the app to end the session (user stop, role change, quit).
    pub stop: Arc<AtomicBool>,
}

impl Ctx {
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// How a session ended. `key` is the UI's i18n key (`errNetwork`, ...); `retry` = worth reconnecting by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Stopped,
    Error { key: &'static str, detail: String, retry: bool },
}

impl End {
    pub fn err(key: &'static str, detail: impl Into<String>, retry: bool) -> End {
        End::Error { key, detail: detail.into(), retry }
    }

    /// For the history: "" = stopped, else the error key.
    pub fn key(&self) -> &'static str {
        match self {
            End::Stopped => "",
            End::Error { key, .. } => key,
        }
    }

    pub fn net(detail: impl std::fmt::Display) -> End {
        End::err("errNetwork", format!("{detail:#}"), true)
    }
}

/// The reason words in `Bye` / `StreamReject` and what the other side shows for them.
pub fn bye_key(reason: &str) -> (&'static str, bool) {
    match reason {
        "notPaired" => ("errNotPaired", false),
        "busy" => ("errPeerBusy", true),
        "rejected" => ("errPeerRejected", false),
        "timeout" => ("errTimeout", true),
        "decoder" => ("errDecoder", false),
        // the receiver's user ended the session: the sender waits for its own user
        "closedByPeer" => ("peerClosed", false),
        // (BYE_AGAIN: the same session starts again at once with other settings)
        "stopped" | "quit" | BYE_AGAIN => ("", false),
        _ => ("errUnknown", true),
    }
}

/// Waits up to `timeout` for a control message `want` accepts; Pings are answered on the way, other messages go
/// to `other`. `Bye` ends the wait with the peer's reason.
pub fn wait_for<T>(
    sec: &mut Secured,
    ctx: &Ctx,
    timeout: Duration,
    mut want: impl FnMut(&Ctrl) -> Option<T>,
    mut other: impl FnMut(Ctrl),
) -> Result<T, End> {
    let t_end = now_us() + timeout.as_micros() as u64;
    loop {
        if ctx.stopping() {
            return Err(End::Stopped);
        }
        if now_us() > t_end {
            return Err(End::err("errTimeout", t("karşı taraf yanıt vermedi", "the other side did not answer"), true));
        }
        match sec.reader.poll() {
            Ok(Some(Ctrl::Bye { reason })) => {
                sec.again = reason == BYE_AGAIN;
                let (key, retry) = bye_key(&reason);
                return Err(if key.is_empty() { End::Stopped } else { End::err(key, reason, retry) });
            }
            Ok(Some(Ctrl::Ping { t })) => {
                let _ = send(&sec.writer, &Ctrl::Pong { t });
            }
            Ok(Some(m)) => match want(&m) {
                Some(v) => return Ok(v),
                None => other(m),
            },
            Ok(None) => {}
            Err(e) => return Err(End::net(e)),
        }
    }
}

/// Sends `Bye` (best effort).
pub fn bye(sec: &Secured, reason: &str) {
    let _ = send(&sec.writer, &Ctrl::Bye { reason: reason.into() });
}

/// The address to remember for the other computer: its IP on the network; for a session found by a code the one
/// remembered before stays (a public address behind a NAT is no use for connecting on the network).
fn trust_addr(ctx: &Ctx, sec: &Secured) -> String {
    if sec.via_code() {
        return ctx.trust.lock().ok().and_then(|t| t.find_key(&sec.peer.public).map(|p| p.last_addr.clone())).unwrap_or_default();
    }
    sec.peer_addr.ip().to_string()
}

/// Remembers where a paired computer was reached and its current name.
pub fn remember(ctx: &Ctx, sec: &Secured) {
    let addr = trust_addr(ctx, sec);
    if let Ok(mut t) = ctx.trust.lock() {
        let _ = t.touch(&sec.peer.public, &sec.peer.name, &addr);
    }
}

/// After the handshake: are both sides already paired? If not and the sender asked for it, both users compare
/// the 6-digit code; then both sides store each other. `incoming` = this is the receiver.
pub fn establish_trust(ctx: &Ctx, sec: &mut Secured, sender_wants_pair: bool, incoming: bool) -> Result<(), End> {
    let known = ctx.trust.lock().map(|t| t.is_trusted(&sec.peer.public)).unwrap_or(false);
    send(&sec.writer, &Ctrl::Trust { known }).map_err(End::net)?;
    let peer_known = wait_for(sec, ctx, Duration::from_secs(8), |m| if let Ctrl::Trust { known } = m { Some(*known) } else { None }, |_| {})?;
    let addr = trust_addr(ctx, sec);
    if known && peer_known {
        remember(ctx, sec);
        return Ok(());
    }
    if !sender_wants_pair {
        bye(sec, "notPaired");
        crate::channel::close_gracefully(sec);
        return Err(End::err("errNotPaired", t("eşleştirme gerekli", "pairing is needed"), false));
    }
    ctx.status.update_session(|s| {
        s.phase = Phase::Pairing;
        s.peer_id = sec.peer.id();
        s.peer_name = sec.peer.name.clone();
        s.peer_addr = sec.peer_addr.ip().to_string();
    });
    let ok = pairing_dialog(ctx, sec, incoming)?;
    if !ok {
        return Err(End::err("errPeerRejected", t("eşleştirme onaylanmadı", "the pairing was not confirmed"), false));
    }
    let role = Role::from_code(sec.peer.role);
    if let Ok(mut t) = ctx.trust.lock() {
        if let Err(e) = t.add(&sec.peer.public, &sec.peer.name, &addr, role, unix_ms()) {
            return Err(End::err("errUnknown", tf!("eşleşme kaydedilemedi: {e}", "the pairing could not be saved: {e}"), false));
        }
    }
    Ok(())
}

/// Shows the code on this side and exchanges the answers. Ok(true) = both sides confirmed.
fn pairing_dialog(ctx: &Ctx, sec: &mut Secured, incoming: bool) -> Result<bool, End> {
    let code = format_sas(sec.sas);
    let status = ctx.status.clone();
    let (peer_name, peer_id) = (sec.peer.name.clone(), sec.peer.id());
    let (tx, rx) = mpsc::channel();
    // opened here, waited for on the helper thread (see `Status::open_pairing`)
    status.open_pairing(&code, &peer_name, &peer_id, incoming, PAIRING_TIMEOUT);
    let asker = std::thread::spawn(move || {
        let a = status.wait_pairing(PAIRING_TIMEOUT);
        let _ = tx.send(a);
    });
    let t_end = now_us() + PAIRING_TIMEOUT.as_micros() as u64 + 2_000_000;
    let mut local: Option<bool> = None;
    let mut remote: Option<bool> = None;
    let result: Result<&'static str, End> = loop {
        if ctx.stopping() {
            break Err(End::Stopped);
        }
        if local.is_none() {
            if let Ok(a) = rx.try_recv() {
                let accept = a == Some(true);
                local = Some(accept);
                if send(&sec.writer, &Ctrl::PairConfirm { accept }).is_err() {
                    break Err(End::net(t("bağlantı koptu", "the connection dropped")));
                }
                if !accept {
                    break Ok(if a.is_none() { "timeout" } else { "rejected" });
                }
            }
        }
        if remote == Some(false) {
            break Ok("rejected");
        }
        if local == Some(true) && remote == Some(true) {
            break Ok("done");
        }
        if now_us() > t_end {
            break Ok("timeout");
        }
        match sec.reader.poll() {
            Ok(Some(Ctrl::PairConfirm { accept })) => remote = Some(accept),
            Ok(Some(Ctrl::Bye { .. })) => break Ok("rejected"),
            Ok(Some(_)) | Ok(None) => {}
            Err(e) => break Err(End::net(e)),
        }
    };
    let outcome = match &result {
        Ok(r) => *r,
        Err(_) => "rejected",
    };
    // closes the dialog (and wakes the asking thread if the user never answered)
    ctx.status.end_pairing(outcome);
    let _ = asker.join();
    match result {
        Ok("done") => Ok(true),
        Ok("timeout") => Err(End::err("errTimeout", t("eşleştirme süresi doldu", "the pairing timed out"), false)),
        Ok(_) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{handshake_initiator, handshake_responder};
    use std::net::{TcpListener, TcpStream};

    fn ctx(name: &str) -> Ctx {
        Ctx {
            identity: Arc::new(Identity::generate().unwrap()),
            name: name.into(),
            trust: Arc::new(Mutex::new(TrustStore::memory())),
            status: Arc::new(Status::default()),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Runs the trust step on both sides; `answer` = what each user presses in the dialog.
    fn run(a: &Ctx, b: &Ctx, want_pair: bool, answer: (bool, bool)) -> (Result<(), End>, Result<(), End>) {
        let l = TcpListener::bind("127.0.0.1:39646").unwrap();
        let bc = b.clone();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut sec = handshake_responder(s, &bc.identity, 2, "Alıcı", false).unwrap();
            let want = sec.peer.want_pair;
            establish_trust(&bc, &mut sec, want, true)
        });
        // the "users": answer the dialogs as soon as they open
        let (sa, sb) = (a.status.clone(), b.status.clone());
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        let clicker = std::thread::spawn(move || {
            let t0 = now_us();
            let (mut da, mut db) = (false, false);
            while now_us() - t0 < 3_000_000 && !(da && db) && !done2.load(Ordering::Relaxed) {
                if !da && sa.pairing().active {
                    da = sa.answer_pairing(answer.0);
                }
                if !db && sb.pairing().active {
                    db = sb.answer_pairing(answer.1);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let s = TcpStream::connect("127.0.0.1:39646").unwrap();
        let mut sec = handshake_initiator(s, &a.identity, 1, "Gönderici", want_pair).unwrap();
        let ra = establish_trust(a, &mut sec, want_pair, false);
        let rb = t.join().unwrap();
        done.store(true, Ordering::Relaxed);
        clicker.join().unwrap();
        (ra, rb)
    }

    #[test]
    fn pairing_then_reconnect_without_dialog_then_forgotten() {
        let _ports = crate::port_lock();
        let (a, b) = (ctx("A"), ctx("B"));
        // not paired and not asking: refused on both sides
        let (ra, rb) = run(&a, &b, false, (true, true));
        assert!(matches!(ra, Err(End::Error { key: "errNotPaired", .. })), "{ra:?}");
        assert!(matches!(rb, Err(End::Error { key: "errNotPaired", .. })), "{rb:?}");
        // first pairing: both confirm
        let (ra, rb) = run(&a, &b, true, (true, true));
        assert_eq!((ra, rb), (Ok(()), Ok(())));
        assert_eq!(a.status.pairing().result, "done");
        assert!(a.trust.lock().unwrap().is_trusted(b.identity.public()));
        assert!(b.trust.lock().unwrap().is_trusted(a.identity.public()));
        // next time: no dialog
        let v = a.status.version.load(Ordering::Relaxed);
        let (ra, rb) = run(&a, &b, false, (false, false));
        assert_eq!((ra, rb), (Ok(()), Ok(())));
        assert!(!a.status.pairing().active);
        let _ = v;
        // the receiver forgets the sender: a plain connect is refused again
        let id = a.identity.device_id();
        assert!(b.trust.lock().unwrap().remove(&id).unwrap());
        let (ra, _) = run(&a, &b, false, (true, true));
        assert!(matches!(ra, Err(End::Error { key: "errNotPaired", .. })));
    }

    #[test]
    fn one_side_says_no() {
        let _ports = crate::port_lock();
        let (a, b) = (ctx("A"), ctx("B"));
        let (ra, rb) = run(&a, &b, true, (true, false));
        assert!(ra.is_err() && rb.is_err());
        assert!(!a.trust.lock().unwrap().is_trusted(b.identity.public()));
        assert!(!b.trust.lock().unwrap().is_trusted(a.identity.public()));
        assert_eq!(b.status.pairing().result, "rejected");
    }
}
