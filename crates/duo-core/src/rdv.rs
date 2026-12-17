//! "Kodla Bağlan": two computers that cannot see each other on the network (school / campus Wi-Fi with client
//! isolation, two different networks) find each other with a short code and then connect directly (UDP hole
//! punching, see [`crate::punch`]). The picture never goes through any server.
//!
//! **The code** is 9 random digits ("482-913-275", from the OS CSPRNG), valid for 10 minutes. It only *finds* the
//! other computer: who it really is is still proven by the normal handshake and the trust list (a computer that was
//! never paired still gets the 6-digit pairing dialog on both screens).
//!
//! **Signalling without a server of our own:** both sides publish their address candidates on a public relay
//! (ntfy.sh over HTTPS 443, see `duo_engine::rendezvous`) and read the other side's. What is derived from the code:
//!
//! - `stretched` = PBKDF2-HMAC-SHA256(code, salt "duoscreen-rdv-v1", 100 000 rounds). A plain hash of a 9-digit
//!   code can be reversed by trying all 10^9 codes in seconds; the stretch makes that hours of work for anyone who
//!   sees the topic names (the relay's operator), longer than a code lives.
//! - topic = base32(SHA-256("duoscreen-rdv-v1" || stretched))[..26], lowercase;
//! - the message key, the probe key and the handshake binding: HKDF-SHA256(stretched, salt "duoscreen-rdv-key-v1")
//!   with one label each. Messages are sealed with ChaCha20-Poly1305 (random 96-bit nonce, the topic as AAD).
//!
//! Messages carry a random session nonce and the time they were sent: anything older than 2 minutes (or from the
//! future by as much) and our own messages are ignored. The code and the keys are never logged ([`RdvKeys`] has no
//! printable form).
use std::num::NonZeroU32;

use base64::Engine as _;
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::{digest, hkdf, pbkdf2};
use serde::{Deserialize, Serialize};

use crate::config::Role;
use crate::crypto::{random_bytes, CryptoError, CryptoResult};
use crate::punch::{CandKind, Candidate};

pub const CODE_DIGITS: usize = 9;
/// How long a code is offered (and, after a session that ran, how long the two sides keep coming back by it).
pub const CODE_TTL_MS: u64 = 10 * 60 * 1000;
/// Messages older than this (by their own clock) are ignored.
pub const MAX_AGE_MS: u64 = 120_000;
/// Format of the messages on the relay; a side that reads another version ignores it.
pub const RDV_VERSION: u16 = 1;
const STRETCH_ROUNDS: u32 = 100_000;
const TOPIC_LEN: usize = 26;
/// The largest sealed message we read (the relay's own limit is 4 KB).
pub const MAX_MESSAGE: usize = 3800;

/// A new code: 9 digits, uniform over 000000000..999999999 (rejection sampling on the CSPRNG).
pub fn new_code() -> CryptoResult<String> {
    loop {
        let v = u32::from_le_bytes(random_bytes::<4>()?);
        // 4 * 10^9 is the largest multiple of 10^9 below 2^32: no digit is more likely than another
        if v < 4_000_000_000 {
            return Ok(format!("{:09}", v % 1_000_000_000));
        }
    }
}

/// "482913275" -> "482-913-275" (anything that is not 9 digits is returned as it is).
pub fn format_code(digits: &str) -> String {
    if digits.len() != CODE_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return digits.to_string();
    }
    format!("{}-{}-{}", &digits[..3], &digits[3..6], &digits[6..])
}

/// What the user typed -> the 9 digits. Spaces, dashes, dots and underscores between the digits are fine; any other
/// character, or a different number of digits, is not a code.
pub fn parse_code(text: &str) -> Option<String> {
    let mut out = String::with_capacity(CODE_DIGITS);
    for c in text.trim().chars() {
        match c {
            '0'..='9' => out.push(c),
            ' ' | '-' | '.' | '_' | '\u{a0}' => {}
            _ => return None,
        }
        if out.len() > CODE_DIGITS {
            return None;
        }
    }
    (out.len() == CODE_DIGITS).then_some(out)
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut c = digest::Context::new(&digest::SHA256);
    for p in parts {
        c.update(p);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(c.finish().as_ref());
    out
}

/// RFC 4648 base32 (no padding), lowercase: a relay topic may hold letters and digits only.
pub fn base32_lower(b: &[u8]) -> String {
    const A: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::with_capacity(b.len() * 8 / 5 + 1);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &x in b {
        acc = (acc << 8) | x as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(A[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(A[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

struct Len32;
impl hkdf::KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

/// Everything derived from a code. Deliberately not `Debug`: nothing of it may end up in a log.
pub struct RdvKeys {
    /// The relay topic (not secret by itself, but it identifies the code: never logged either).
    pub topic: String,
    msg_key: [u8; 32],
    /// Mixed into the handshake transcript of a session found by this code (`crypto::Initiator::start_bound`).
    pub bind: [u8; 32],
    /// Authenticates the hole-punching probes and the keepalives ([`crate::punch`]).
    pub probe: [u8; 32],
}

impl RdvKeys {
    /// `digits`: the 9 digits ([`parse_code`]). Takes ~50 ms (the stretch), so do it once per code.
    pub fn derive(digits: &str) -> RdvKeys {
        let mut stretched = [0u8; 32];
        let rounds = NonZeroU32::new(STRETCH_ROUNDS).unwrap_or(NonZeroU32::MIN);
        pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, b"duoscreen-rdv-v1", digits.as_bytes(), &mut stretched);
        let topic = base32_lower(&sha256(&[b"duoscreen-rdv-v1", &stretched]))[..TOPIC_LEN].to_string();
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"duoscreen-rdv-key-v1").extract(&stretched);
        let expand = |label: &'static [u8]| -> [u8; 32] {
            let mut out = [0u8; 32];
            let info = [label];
            // 32 bytes from HKDF-SHA256 cannot fail (the limit is 255 * 32)
            if let Ok(okm) = prk.expand(&info, Len32) {
                let _ = okm.fill(&mut out);
            }
            out
        };
        RdvKeys { topic, msg_key: expand(b"aead"), bind: expand(b"handshake-bind"), probe: expand(b"probe-mac") }
    }

    fn aead(&self) -> CryptoResult<LessSafeKey> {
        UnboundKey::new(&CHACHA20_POLY1305, &self.msg_key).map(LessSafeKey::new).map_err(|_| CryptoError::KeyAgreement)
    }

    fn aad(&self) -> Vec<u8> {
        [b"duoscreen-rdv-msg-v1".as_slice(), self.topic.as_bytes()].concat()
    }

    /// The message as the relay carries it: base64(nonce || ciphertext || tag).
    pub fn seal(&self, offer: &Offer) -> CryptoResult<String> {
        let mut data = serde_json::to_vec(offer).map_err(|_| CryptoError::Malformed("json"))?;
        let nonce = random_bytes::<12>()?;
        self.aead()?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(self.aad()), &mut data)
            .map_err(|_| CryptoError::Decrypt)?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&data);
        Ok(base64::engine::general_purpose::STANDARD_NO_PAD.encode(out))
    }

    /// A relay message -> the offer inside, if it was sealed with this code's key.
    pub fn open(&self, text: &str) -> CryptoResult<Offer> {
        let text = text.trim();
        if text.len() > MAX_MESSAGE {
            return Err(CryptoError::Malformed("size"));
        }
        let raw = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(text.trim_end_matches('='))
            .map_err(|_| CryptoError::Malformed("base64"))?;
        if raw.len() < 12 + aead::MAX_TAG_LEN {
            return Err(CryptoError::Malformed("short"));
        }
        let (n, body) = raw.split_at(12);
        let mut body = body.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(n).map_err(|_| CryptoError::Malformed("nonce"))?;
        let plain = self.aead()?.open_in_place(nonce, Aad::from(self.aad()), &mut body).map_err(|_| CryptoError::Decrypt)?;
        serde_json::from_slice(plain).map_err(|_| CryptoError::Malformed("json"))
    }
}

/// A side's address candidates on the relay ("here I am, try these").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub v: u16,
    /// Random per attempt (hex, 16 bytes): tells two attempts and the two sides apart.
    pub nonce: String,
    /// The other side's nonce this offer answers ("" = nobody's yet).
    #[serde(default)]
    pub answer_to: String,
    /// Unix ms, by the sender's clock.
    pub sent_ms: u64,
    pub role: Role,
    /// The device name (a hint for the UI; the handshake says who it really is).
    pub name: String,
    /// Candidates of the control socket and of the media socket.
    pub ctrl: Vec<Candidate>,
    pub media: Vec<Candidate>,
    /// The public relay address (STUN) of this side is known.
    #[serde(default)]
    pub stun: bool,
    /// Two STUN servers saw different ports from the same socket: this side's NAT maps every destination anew
    /// (symmetric NAT / CGNAT), so a hole punched toward one address does not open for the other side.
    #[serde(default)]
    pub varies: bool,
}

impl Offer {
    pub fn has_reflexive(&self) -> bool {
        self.ctrl.iter().any(|c| c.kind == CandKind::Reflexive)
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Why a message from the relay is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    Own,
    Stale,
    Version,
    Malformed,
}

/// Our own messages, other versions, and anything sent more than 2 minutes ago (or ahead) are left out.
pub fn check(o: &Offer, own_nonce: &str, now_ms: u64) -> Result<(), Skip> {
    if o.v != RDV_VERSION {
        return Err(Skip::Version);
    }
    if o.nonce == own_nonce {
        return Err(Skip::Own);
    }
    if o.nonce.len() != 32 || !o.nonce.bytes().all(|b| b.is_ascii_hexdigit()) || o.ctrl.len() > 16 || o.media.len() > 16 {
        return Err(Skip::Malformed);
    }
    if now_ms.abs_diff(o.sent_ms) > MAX_AGE_MS {
        return Err(Skip::Stale);
    }
    Ok(())
}

/// What the exchange asks the driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Publish our offer again, answering this nonce.
    Answer(String),
    /// (Re)start punching toward this offer.
    Punch(Offer),
    /// The other computer has the same role (two senders or two receivers): nothing will work, say so.
    SameRole(Offer),
}

/// Who we punch toward, from the offers read on the relay. Both sides run the same rules:
/// - an offer that answers *our* nonce is the definitive one (the other side already punches toward us);
/// - otherwise the first (or a newer) offer is taken while nobody has answered us, and we answer it.
///
/// So a side that reads stale offers of an earlier attempt still ends up with the other side's current one.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub own_nonce: String,
    pub role: Role,
    peer: Option<Offer>,
    /// The current peer answered our nonce.
    confirmed: bool,
}

impl Exchange {
    pub fn new(own_nonce: &str, role: Role) -> Exchange {
        Exchange { own_nonce: own_nonce.to_string(), role, peer: None, confirmed: false }
    }

    pub fn peer(&self) -> Option<&Offer> {
        self.peer.as_ref()
    }

    pub fn on_offer(&mut self, o: Offer, now_ms: u64) -> Vec<Step> {
        if check(&o, &self.own_nonce, now_ms).is_err() {
            return vec![];
        }
        if o.role == self.role || o.role == Role::None {
            return vec![Step::SameRole(o)];
        }
        let answers_us = o.answer_to == self.own_nonce;
        let same = self.peer.as_ref().is_some_and(|p| p.nonce == o.nonce);
        if answers_us {
            if same && self.confirmed {
                // a repeat (or a refresh with the same candidates): keep going
                let changed = self.peer.as_ref().is_some_and(|p| p.ctrl != o.ctrl || p.media != o.media);
                self.peer = Some(o.clone());
                return if changed { vec![Step::Punch(o)] } else { vec![] };
            }
            self.peer = Some(o.clone());
            self.confirmed = true;
            return vec![Step::Punch(o)];
        }
        if self.confirmed || same {
            return vec![];
        }
        let newer = self.peer.as_ref().is_none_or(|p| o.sent_ms > p.sent_ms);
        if !newer {
            return vec![];
        }
        self.peer = Some(o.clone());
        vec![Step::Answer(o.nonce.clone()), Step::Punch(o)]
    }
}

/// What one attempt learned, for the hint when it fails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attempt {
    /// The relay answered (publish and read worked).
    pub relay_ok: bool,
    /// An offer of the other side was read.
    pub peer_found: bool,
    pub same_role: bool,
    /// This side / the other side learned its public address (STUN worked: UDP leaves the network).
    pub stun_ok: bool,
    pub peer_stun_ok: bool,
    /// This side's / the other side's NAT maps every destination anew.
    pub varies: bool,
    pub peer_varies: bool,
    /// Authentic probes of the other side arrived here.
    pub heard: bool,
    /// The other side answered our probes.
    pub answered: bool,
}

/// The i18n key of the hint for a failed attempt (the probable cause and what to do).
pub fn hint(a: &Attempt) -> &'static str {
    if !a.relay_ok {
        // no HTTPS to the relay: no internet, or a filter that blocks it
        "codeHintRelay"
    } else if a.same_role {
        "codeHintSameRole"
    } else if !a.peer_found {
        // a mistyped code, or the other side is not showing / no longer waiting with it
        "codeHintNotFound"
    } else if a.heard && !a.answered {
        // packets come in but ours do not get through: a firewall on one side
        "codeHintOneWay"
    } else if !a.stun_ok || !a.peer_stun_ok {
        // UDP does not leave one of the networks (only web traffic passes)
        "codeHintUdp"
    } else if a.varies || a.peer_varies {
        // a NAT that maps every destination anew (CGNAT, some mobile and campus networks)
        "codeHintSymmetric"
    } else {
        // the network keeps devices apart (client isolation) or a firewall drops the packets
        "codeHintBlocked"
    }
}

/// Candidates of an offer, kind by kind (for tests and the UI).
pub fn count_kinds(c: &[Candidate]) -> (usize, usize) {
    (c.iter().filter(|x| x.kind == CandKind::Local).count(), c.iter().filter(|x| x.kind == CandKind::Reflexive).count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn offer(nonce: u8, role: Role, sent_ms: u64, answer_to: &str) -> Offer {
        Offer {
            v: RDV_VERSION,
            nonce: hex(&[nonce; 16]),
            answer_to: answer_to.into(),
            sent_ms,
            role,
            name: "Salon-Laptop".into(),
            ctrl: vec![
                Candidate { addr: "192.168.1.23:50000".parse().unwrap(), kind: CandKind::Local },
                Candidate { addr: "203.0.113.7:41000".parse().unwrap(), kind: CandKind::Reflexive },
            ],
            media: vec![Candidate { addr: "192.168.1.23:50001".parse().unwrap(), kind: CandKind::Local }],
            stun: true,
            varies: false,
        }
    }

    #[test]
    fn codes_are_nine_random_digits_shown_in_groups() {
        let mut seen = std::collections::HashSet::new();
        let mut digit_counts: HashMap<char, usize> = HashMap::new();
        for _ in 0..2000 {
            let c = new_code().unwrap();
            assert_eq!(c.len(), CODE_DIGITS);
            assert!(c.bytes().all(|b| b.is_ascii_digit()), "{c}");
            for ch in c.chars() {
                *digit_counts.entry(ch).or_default() += 1;
            }
            seen.insert(c);
        }
        assert!(seen.len() >= 1995, "codes repeat: {} distinct of 2000", seen.len());
        // 18 000 digits: every digit ~1800 times (a broken generator shows a skew far outside this)
        for d in '0'..='9' {
            let n = digit_counts.get(&d).copied().unwrap_or(0);
            assert!((1500..=2100).contains(&n), "digit {d}: {n}");
        }
        assert_eq!(format_code("482913275"), "482-913-275");
        assert_eq!(format_code("007000001"), "007-000-001");
        assert_eq!(format_code("12345"), "12345");
    }

    #[test]
    fn typed_codes_are_read_with_any_grouping() {
        for ok in ["482-913-275", "482913275", " 482 913 275 ", "482.913.275", "482_913-275"] {
            assert_eq!(parse_code(ok).as_deref(), Some("482913275"), "{ok:?}");
        }
        assert_eq!(parse_code("007-000-001").as_deref(), Some("007000001"), "leading zeros stay");
        for bad in ["", "48291327", "4829132751", "482-913-27a", "482/913/275", "４８２９１３２７５", "482-913-2755"] {
            assert_eq!(parse_code(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn topic_and_keys_are_stable_and_differ_per_code() {
        assert_eq!(base32_lower(b""), "");
        assert_eq!(base32_lower(b"f"), "my");
        assert_eq!(base32_lower(b"foobar"), "mzxw6ytboi", "RFC 4648 test vector (lowercase, no padding)");
        let a = RdvKeys::derive("482913275");
        let b = RdvKeys::derive("482913275");
        let c = RdvKeys::derive("482913276");
        assert_eq!(a.topic, b.topic);
        assert_eq!((a.msg_key, a.bind, a.probe), (b.msg_key, b.bind, b.probe));
        assert_ne!(a.topic, c.topic);
        assert_ne!(a.msg_key, c.msg_key);
        assert_eq!(a.topic.len(), 26);
        assert!(a.topic.bytes().all(|x| x.is_ascii_lowercase() || (b'2'..=b'7').contains(&x)), "{}", a.topic);
        // the three keys are separate
        assert!(a.msg_key != a.bind && a.bind != a.probe && a.msg_key != a.probe);
        // fixed vectors: a change of the derivation would strand every older version
        assert_eq!(a.topic, TOPIC_482913275);
        assert_eq!(hex(&a.bind[..8]), BIND_482913275);
        let z = RdvKeys::derive("000000000");
        assert_eq!(z.topic, TOPIC_000000000);
    }

    // stable vectors, checked against an independent implementation (Python hashlib / hmac / base64)
    const TOPIC_482913275: &str = "6aa3sbkqhglrv6tsm23uzd3dpq";
    const BIND_482913275: &str = "6fd68f472a626b4e";
    const TOPIC_000000000: &str = "s6dkde2ecea7tumgnvz6q2upzy";

    #[test]
    fn messages_open_only_with_the_same_code_and_topic() {
        let k = RdvKeys::derive("482913275");
        let o = offer(1, Role::Receiver, 1_000, "");
        let sealed = k.seal(&o).unwrap();
        assert!(sealed.len() < MAX_MESSAGE);
        assert!(!sealed.contains("192.168"), "the candidates are not in the clear");
        assert_eq!(k.open(&sealed).unwrap(), o);
        // two seals of the same offer differ (random nonce)
        assert_ne!(k.seal(&o).unwrap(), sealed);
        // another code cannot read it
        assert!(k.open(&sealed).is_ok());
        assert_eq!(RdvKeys::derive("482913276").open(&sealed), Err(CryptoError::Decrypt));
        // a flipped byte fails the tag
        let mut raw = base64::engine::general_purpose::STANDARD_NO_PAD.decode(&sealed).unwrap();
        let i = raw.len() / 2;
        raw[i] ^= 1;
        let bad = base64::engine::general_purpose::STANDARD_NO_PAD.encode(raw);
        assert_eq!(k.open(&bad), Err(CryptoError::Decrypt));
        for junk in ["", "####", "aGVsbG8"] {
            assert!(k.open(junk).is_err(), "{junk:?}");
        }
        assert!(k.open(&"A".repeat(MAX_MESSAGE + 10)).is_err(), "oversized");
    }

    #[test]
    fn own_stale_and_foreign_versions_are_ignored() {
        let now = 10_000_000;
        let me = hex(&[9; 16]);
        assert_eq!(check(&offer(1, Role::Sender, now, ""), &me, now), Ok(()));
        assert_eq!(check(&offer(9, Role::Sender, now, ""), &me, now), Err(Skip::Own));
        assert_eq!(check(&offer(1, Role::Sender, now - MAX_AGE_MS - 1, ""), &me, now), Err(Skip::Stale));
        assert_eq!(check(&offer(1, Role::Sender, now + MAX_AGE_MS + 1, ""), &me, now), Err(Skip::Stale), "from the future");
        assert_eq!(check(&offer(1, Role::Sender, now - MAX_AGE_MS + 1, ""), &me, now), Ok(()), "just inside");
        let mut v2 = offer(1, Role::Sender, now, "");
        v2.v = 2;
        assert_eq!(check(&v2, &me, now), Err(Skip::Version));
        let mut bad = offer(1, Role::Sender, now, "");
        bad.nonce = "xyz".into();
        assert_eq!(check(&bad, &me, now), Err(Skip::Malformed));
    }

    #[test]
    fn the_exchange_settles_on_the_answer_to_our_own_offer() {
        let now = 50_000_000;
        let me = hex(&[7; 16]);
        // the joiner reads two cached offers of the host: an older attempt and the current one
        let mut x = Exchange::new(&me, Role::Sender);
        let old = offer(1, Role::Receiver, now - 60_000, "");
        let cur = offer(2, Role::Receiver, now - 5_000, "");
        assert_eq!(x.on_offer(old.clone(), now), vec![Step::Answer(old.nonce.clone()), Step::Punch(old.clone())]);
        assert_eq!(x.on_offer(cur.clone(), now), vec![Step::Answer(cur.nonce.clone()), Step::Punch(cur.clone())], "a newer one wins");
        assert_eq!(x.on_offer(old.clone(), now), vec![], "an older one does not come back");
        assert_eq!(x.on_offer(cur.clone(), now), vec![], "the same one again changes nothing");
        // the host answers our nonce from another attempt: that is the one
        let answer = offer(3, Role::Receiver, now, &me);
        assert_eq!(x.on_offer(answer.clone(), now), vec![Step::Punch(answer.clone())]);
        assert_eq!(x.peer().unwrap().nonce, answer.nonce);
        // from now on unsolicited offers are ignored, repeats of the answer too
        assert_eq!(x.on_offer(offer(4, Role::Receiver, now + 1, ""), now), vec![]);
        assert_eq!(x.on_offer(answer.clone(), now), vec![]);
        // the answer's candidates changed (the other side refreshed them): punch again
        let mut moved = answer.clone();
        moved.ctrl[1].addr = "203.0.113.7:42000".parse().unwrap();
        assert_eq!(x.on_offer(moved.clone(), now), vec![Step::Punch(moved)]);
        // own, stale and same-role offers
        assert_eq!(x.on_offer(offer(7, Role::Receiver, now, ""), now), vec![], "own");
        assert_eq!(x.on_offer(offer(5, Role::Receiver, now - 200_000, &me), now), vec![], "stale");
        let twin = offer(6, Role::Sender, now, "");
        assert_eq!(x.on_offer(twin.clone(), now), vec![Step::SameRole(twin)]);
    }

    #[test]
    fn failure_hints_name_the_probable_cause() {
        let ok = Attempt { relay_ok: true, peer_found: true, stun_ok: true, peer_stun_ok: true, ..Default::default() };
        assert_eq!(hint(&Attempt::default()), "codeHintRelay");
        assert_eq!(hint(&Attempt { relay_ok: true, ..Default::default() }), "codeHintNotFound");
        assert_eq!(hint(&Attempt { same_role: true, ..ok }), "codeHintSameRole");
        assert_eq!(hint(&ok), "codeHintBlocked", "everything looked fine and still nothing got through");
        assert_eq!(hint(&Attempt { stun_ok: false, ..ok }), "codeHintUdp");
        assert_eq!(hint(&Attempt { peer_stun_ok: false, ..ok }), "codeHintUdp");
        assert_eq!(hint(&Attempt { varies: true, ..ok }), "codeHintSymmetric");
        assert_eq!(hint(&Attempt { peer_varies: true, ..ok }), "codeHintSymmetric");
        assert_eq!(hint(&Attempt { heard: true, ..ok }), "codeHintOneWay");
        assert_eq!(hint(&Attempt { heard: true, answered: true, ..ok }), "codeHintBlocked");
        assert_eq!(count_kinds(&offer(1, Role::Sender, 0, "").ctrl), (1, 1));
    }
}
