//! Device identity, authenticated key exchange, pairing code and AEAD sealing.
//!
//! **Identity:** every install has a long-lived Ed25519 key pair. The device id is the first 8 bytes of
//! SHA-256(public key) in hex; the fingerprint shown in Settings is the first 10 bytes in groups.
//!
//! **Handshake** (over the TCP control connection, 4 messages, sender = initiator, receiver = responder):
//! 1. `ClientHello`: version, role, name, identity public key and a *commitment* SHA-256(eph_I || nonce_I).
//! 2. `ServerHello`: version, role, name, identity public key, ephemeral X25519 key eph_R and nonce_R.
//! 3. `ClientReveal`: eph_I, nonce_I (must match the commitment) and the initiator's signature over the transcript.
//! 4. `ServerFinish`: the responder's signature over the transcript.
//!
//! Both derive the keys with HKDF-SHA256(X25519(eph_I, eph_R), salt = transcript hash). A session found by a
//! "Kodla Bağlan" code mixes a value derived from the code into the transcript (`start_bound`): a side without the
//! code (someone who only saw the probes on the network) cannot finish the handshake. A plain session does not, so
//! its transcript is exactly the one of earlier versions. The signatures prove that
//! each side holds its identity key; a *paired* peer is recognised by its stored public key, so the session keys
//! are bound to the pairing. On the first pairing the identity keys are not yet trusted: both screens show a
//! 6-digit code derived from the transcript (short authentication string). The commitment stops a man in the
//! middle from trying keys until the codes match: the initiator's key is fixed before it sees the responder's,
//! and the responder's before it sees the initiator's, so a forged code matches with probability 1 in 10^6.
//!
//! **Sealing:** AES-256-GCM (hardware AES on every x64 CPU since 2010), one key per direction and channel,
//! 96-bit nonces from a counter that never repeats within a session. Media packets carry their counter in
//! the clear and the receiver drops replays with a 1024-packet window.
use crate::lang::t;
use crate::tf;
use std::sync::atomic::{AtomicU64, Ordering};

use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use ring::{agreement, digest, hkdf};

use crate::wire::{Reader, Writer};
use crate::PROTOCOL_VERSION;

pub type PublicKey = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    Malformed(&'static str),
    Version { ours: u16, theirs: u16 },
    BadCommitment,
    BadSignature,
    Random,
    KeyAgreement,
    KeyRejected,
    Decrypt,
    Replay,
    WrongSession,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // in the UI's language: these end up under "Ayrıntı / Details" of a failed connection
        let text = match self {
            CryptoError::Malformed(w) => tf!("bozuk el sıkışma mesajı ({w})", "malformed handshake message ({w})"),
            CryptoError::Version { ours, theirs } => tf!(
                "sürüm uyuşmuyor: bu bilgisayar {ours}, diğeri {theirs}; iki tarafı da güncelleyin",
                "version mismatch: this computer {ours}, the other {theirs}; update both"
            ),
            CryptoError::BadCommitment => {
                t("anahtar taahhüdü tutmuyor (araya giren biri olabilir)", "the key commitment does not match (someone may be in between)").into()
            }
            CryptoError::BadSignature => {
                t("imza doğrulanamadı (araya giren biri olabilir)", "the signature could not be verified (someone may be in between)").into()
            }
            CryptoError::Random => t("rastgele sayı üretilemedi", "no random numbers could be made").into(),
            CryptoError::KeyAgreement => t("anahtar anlaşması başarısız", "the key agreement failed").into(),
            CryptoError::KeyRejected => t("kimlik anahtarı okunamadı", "the identity key could not be read").into(),
            CryptoError::Decrypt => t("şifre çözülemedi", "decryption failed").into(),
            CryptoError::Replay => t("tekrar gönderilmiş paket", "replayed packet").into(),
            CryptoError::WrongSession => t("başka oturumun paketi", "a packet of another session").into(),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for CryptoError {}

impl From<crate::wire::WireError> for CryptoError {
    fn from(e: crate::wire::WireError) -> Self {
        CryptoError::Malformed(e.0)
    }
}

pub type CryptoResult<T> = Result<T, CryptoError>;

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut c = digest::Context::new(&digest::SHA256);
    for p in parts {
        c.update(p);
    }
    let d = c.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn random_bytes<const N: usize>() -> CryptoResult<[u8; N]> {
    let mut b = [0u8; N];
    SystemRandom::new().fill(&mut b).map_err(|_| CryptoError::Random)?;
    Ok(b)
}

/// 16 hex characters: how a device is named in the trust list and in discovery.
pub fn device_id(public: &PublicKey) -> String {
    hex(&sha256(&[public])[..8])
}

/// "A1B2 C3D4 E5F6 0718 293A": shown in Settings so the user can compare devices by eye.
pub fn fingerprint(public: &PublicKey) -> String {
    let h = sha256(&[public]);
    h[..10].chunks(2).map(|c| format!("{:02X}{:02X}", c[0], c[1])).collect::<Vec<_>>().join(" ")
}

pub fn verify(public: &PublicKey, msg: &[u8], sig: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ED25519, public).verify(msg, sig).is_ok()
}

/// The long-lived key pair of this install (PKCS#8 on disk, protected by the platform at the file boundary).
pub struct Identity {
    pkcs8: Vec<u8>,
    kp: Ed25519KeyPair,
    public: PublicKey,
}

impl Identity {
    pub fn generate() -> CryptoResult<Identity> {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| CryptoError::Random)?;
        Identity::from_pkcs8(doc.as_ref())
    }

    pub fn from_pkcs8(bytes: &[u8]) -> CryptoResult<Identity> {
        let kp = Ed25519KeyPair::from_pkcs8(bytes).map_err(|_| CryptoError::KeyRejected)?;
        let mut public = [0u8; 32];
        public.copy_from_slice(kp.public_key().as_ref());
        Ok(Identity { pkcs8: bytes.to_vec(), kp, public })
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    pub fn device_id(&self) -> String {
        device_id(&self.public)
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public)
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        let mut out = [0u8; 64];
        out.copy_from_slice(self.kp.sign(msg).as_ref());
        out
    }
}

// ------------------------------------------------------------------------------------------------ messages

const T_CLIENT_HELLO: u8 = 0xA1;
const T_SERVER_HELLO: u8 = 0xA2;
const T_CLIENT_REVEAL: u8 = 0xA3;
const T_SERVER_FINISH: u8 = 0xA4;
const NAME_MAX: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHello {
    pub version: u16,
    pub role: u8,
    /// The initiator wants to pair (show the code) if the responder does not know it yet.
    pub want_pair: bool,
    pub name: String,
    pub id_pub: PublicKey,
    pub commit: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerHello {
    pub version: u16,
    pub role: u8,
    /// Already streaming with another device.
    pub busy: bool,
    pub name: String,
    pub id_pub: PublicKey,
    pub eph: [u8; 32],
    pub nonce: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientReveal {
    pub eph: [u8; 32],
    pub nonce: [u8; 32],
    pub sig: [u8; 64],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFinish {
    pub sig: [u8; 64],
}

impl ClientHello {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(128);
        w.u8(T_CLIENT_HELLO).u16(self.version).u8(self.role).u8(self.want_pair as u8);
        w.str(&self.name, NAME_MAX).bytes(&self.id_pub).bytes(&self.commit);
        w.into_vec()
    }
    pub fn decode(b: &[u8]) -> CryptoResult<Self> {
        let mut r = Reader::new(b);
        if r.u8()? != T_CLIENT_HELLO {
            return Err(CryptoError::Malformed(t("ClientHello bekleniyordu", "expected ClientHello")));
        }
        Ok(ClientHello {
            version: r.u16()?,
            role: r.u8()?,
            want_pair: r.u8()? != 0,
            name: r.str(NAME_MAX)?,
            id_pub: r.array()?,
            commit: r.array()?,
        })
    }
}

impl ServerHello {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(160);
        w.u8(T_SERVER_HELLO).u16(self.version).u8(self.role).u8(self.busy as u8);
        w.str(&self.name, NAME_MAX).bytes(&self.id_pub).bytes(&self.eph).bytes(&self.nonce);
        w.into_vec()
    }
    pub fn decode(b: &[u8]) -> CryptoResult<Self> {
        let mut r = Reader::new(b);
        if r.u8()? != T_SERVER_HELLO {
            return Err(CryptoError::Malformed(t("ServerHello bekleniyordu", "expected ServerHello")));
        }
        Ok(ServerHello {
            version: r.u16()?,
            role: r.u8()?,
            busy: r.u8()? != 0,
            name: r.str(NAME_MAX)?,
            id_pub: r.array()?,
            eph: r.array()?,
            nonce: r.array()?,
        })
    }
}

impl ClientReveal {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(132);
        w.u8(T_CLIENT_REVEAL).bytes(&self.eph).bytes(&self.nonce).bytes(&self.sig);
        w.into_vec()
    }
    pub fn decode(b: &[u8]) -> CryptoResult<Self> {
        let mut r = Reader::new(b);
        if r.u8()? != T_CLIENT_REVEAL {
            return Err(CryptoError::Malformed(t("ClientReveal bekleniyordu", "expected ClientReveal")));
        }
        Ok(ClientReveal { eph: r.array()?, nonce: r.array()?, sig: r.array()? })
    }
}

impl ServerFinish {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(68);
        w.u8(T_SERVER_FINISH).bytes(&self.sig);
        w.into_vec()
    }
    pub fn decode(b: &[u8]) -> CryptoResult<Self> {
        let mut r = Reader::new(b);
        if r.u8()? != T_SERVER_FINISH {
            return Err(CryptoError::Malformed(t("ServerFinish bekleniyordu", "expected ServerFinish")));
        }
        Ok(ServerFinish { sig: r.array()? })
    }
}

fn commitment(eph: &[u8; 32], nonce: &[u8; 32]) -> [u8; 32] {
    sha256(&[b"ds1-commit", eph, nonce])
}

fn transcript(msg1: &[u8], msg2: &[u8], eph_i: &[u8; 32], nonce_i: &[u8; 32], bind: Option<&[u8; 32]>) -> [u8; 32] {
    let len1 = (msg1.len() as u32).to_le_bytes();
    let len2 = (msg2.len() as u32).to_le_bytes();
    let mut parts: Vec<&[u8]> = vec![b"ds1-th", &len1, msg1, &len2, msg2, eph_i, nonce_i];
    // only a code-found session adds this: a plain one hashes exactly what earlier versions hash
    if let Some(b) = bind {
        parts.push(b"ds1-code-bind");
        parts.push(b);
    }
    sha256(&parts)
}

fn signed_part(label: &[u8], th: &[u8; 32]) -> Vec<u8> {
    let mut v = label.to_vec();
    v.extend_from_slice(th);
    v
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

/// The keys of one session, already split by direction.
pub struct SessionKeys {
    pub ctrl_send: LessSafeKey,
    pub ctrl_recv: LessSafeKey,
    pub media_send: LessSafeKey,
    pub media_recv: LessSafeKey,
    /// 0..999999, shown as "482 913".
    pub sas: u32,
    /// Random-looking id carried in every media packet header of this session.
    pub session_id: u32,
}

fn derive(shared: &[u8], th: &[u8; 32], initiator: bool) -> CryptoResult<SessionKeys> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, th).extract(shared);
    let key = |label: &'static [u8]| -> CryptoResult<LessSafeKey> {
        let info = [label];
        let okm = prk.expand(&info, &AES_256_GCM).map_err(|_| CryptoError::KeyAgreement)?;
        Ok(LessSafeKey::new(UnboundKey::from(okm)))
    };
    let mut small = [0u8; 8];
    prk.expand(&[b"ds1 sas+sid"], Len(8))
        .and_then(|o| o.fill(&mut small))
        .map_err(|_| CryptoError::KeyAgreement)?;
    let sas = u32::from_le_bytes(small[..4].try_into().unwrap_or([0; 4])) % 1_000_000;
    let session_id = u32::from_le_bytes(small[4..].try_into().unwrap_or([0; 4])) | 1;
    let (ci, cr, mi, mr) = (key(b"ds1 ctrl i2r")?, key(b"ds1 ctrl r2i")?, key(b"ds1 media i2r")?, key(b"ds1 media r2i")?);
    Ok(if initiator {
        SessionKeys { ctrl_send: ci, ctrl_recv: cr, media_send: mi, media_recv: mr, sas, session_id }
    } else {
        SessionKeys { ctrl_send: cr, ctrl_recv: ci, media_send: mr, media_recv: mi, sas, session_id }
    })
}

/// "482 913"
pub fn format_sas(sas: u32) -> String {
    format!("{:03} {:03}", sas / 1000 % 1000, sas % 1000)
}

/// What a finished handshake knows about the other side.
pub struct Established {
    pub keys: SessionKeys,
    pub peer_public: PublicKey,
    pub peer_name: String,
    pub peer_role: u8,
    pub peer_busy: bool,
    pub want_pair: bool,
}

impl std::fmt::Debug for Established {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Established").field("peer", &self.peer_id()).field("name", &self.peer_name).finish_non_exhaustive()
    }
}

impl Established {
    pub fn peer_id(&self) -> String {
        device_id(&self.peer_public)
    }
}

fn new_ephemeral() -> CryptoResult<(agreement::EphemeralPrivateKey, [u8; 32])> {
    let priv_key = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &SystemRandom::new())
        .map_err(|_| CryptoError::Random)?;
    let pubk = priv_key.compute_public_key().map_err(|_| CryptoError::KeyAgreement)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(pubk.as_ref());
    Ok((priv_key, out))
}

fn agree(priv_key: agreement::EphemeralPrivateKey, peer: &[u8; 32]) -> CryptoResult<Vec<u8>> {
    agreement::agree_ephemeral(priv_key, &agreement::UnparsedPublicKey::new(&agreement::X25519, peer), |k| k.to_vec())
        .map_err(|_| CryptoError::KeyAgreement)
}

/// Initiator after message 1.
pub struct Initiator {
    msg1: Vec<u8>,
    eph_priv: agreement::EphemeralPrivateKey,
    eph: [u8; 32],
    nonce: [u8; 32],
    want_pair: bool,
    bind: Option<[u8; 32]>,
}

/// Initiator after message 3, waiting for the responder's signature.
pub struct InitiatorWait {
    th: [u8; 32],
    keys: SessionKeys,
    peer: ServerHello,
    want_pair: bool,
}

impl Initiator {
    pub fn start(id: &Identity, role: u8, name: &str, want_pair: bool) -> CryptoResult<(Initiator, Vec<u8>)> {
        Initiator::start_bound(id, role, name, want_pair, None)
    }

    /// `bind`: the value both sides derived from the "Kodla Bağlan" code (`rdv::RdvKeys::bind`), None for a plain
    /// session. Both sides must use the same, or the signatures do not check out.
    pub fn start_bound(id: &Identity, role: u8, name: &str, want_pair: bool, bind: Option<[u8; 32]>) -> CryptoResult<(Initiator, Vec<u8>)> {
        let (eph_priv, eph) = new_ephemeral()?;
        let nonce = random_bytes::<32>()?;
        let hello = ClientHello {
            version: PROTOCOL_VERSION,
            role,
            want_pair,
            name: name.to_string(),
            id_pub: *id.public(),
            commit: commitment(&eph, &nonce),
        };
        let msg1 = hello.encode();
        Ok((Initiator { msg1: msg1.clone(), eph_priv, eph, nonce, want_pair, bind }, msg1))
    }

    /// Message 2 in, message 3 out.
    pub fn on_server_hello(self, id: &Identity, msg2: &[u8]) -> CryptoResult<(InitiatorWait, Vec<u8>)> {
        let sh = ServerHello::decode(msg2)?;
        if sh.version != PROTOCOL_VERSION {
            return Err(CryptoError::Version { ours: PROTOCOL_VERSION, theirs: sh.version });
        }
        let th = transcript(&self.msg1, msg2, &self.eph, &self.nonce, self.bind.as_ref());
        let shared = agree(self.eph_priv, &sh.eph)?;
        let keys = derive(&shared, &th, true)?;
        let reveal = ClientReveal { eph: self.eph, nonce: self.nonce, sig: id.sign(&signed_part(b"ds1-init", &th)) };
        Ok((InitiatorWait { th, keys, peer: sh, want_pair: self.want_pair }, reveal.encode()))
    }
}

impl InitiatorWait {
    /// The responder's identity as claimed in its hello (useful to look up trust before the last message).
    pub fn peer_hello(&self) -> &ServerHello {
        &self.peer
    }

    /// Message 4 in: the session is established once the responder's signature checks out.
    pub fn on_finish(self, msg4: &[u8]) -> CryptoResult<Established> {
        let fin = ServerFinish::decode(msg4)?;
        if !verify(&self.peer.id_pub, &signed_part(b"ds1-resp", &self.th), &fin.sig) {
            return Err(CryptoError::BadSignature);
        }
        Ok(Established {
            keys: self.keys,
            peer_public: self.peer.id_pub,
            peer_name: self.peer.name,
            peer_role: self.peer.role,
            peer_busy: self.peer.busy,
            want_pair: self.want_pair,
        })
    }
}

/// Responder after message 2.
pub struct ResponderWait {
    msg1: Vec<u8>,
    msg2: Vec<u8>,
    hello: ClientHello,
    eph_priv: agreement::EphemeralPrivateKey,
    busy: bool,
    bind: Option<[u8; 32]>,
}

impl ResponderWait {
    /// Message 1 in, message 2 out.
    pub fn start(id: &Identity, role: u8, name: &str, busy: bool, msg1: &[u8]) -> CryptoResult<(ResponderWait, Vec<u8>)> {
        ResponderWait::start_bound(id, role, name, busy, msg1, None)
    }

    /// See [`Initiator::start_bound`].
    pub fn start_bound(id: &Identity, role: u8, name: &str, busy: bool, msg1: &[u8], bind: Option<[u8; 32]>) -> CryptoResult<(ResponderWait, Vec<u8>)> {
        let hello = ClientHello::decode(msg1)?;
        if hello.version != PROTOCOL_VERSION {
            return Err(CryptoError::Version { ours: PROTOCOL_VERSION, theirs: hello.version });
        }
        let (eph_priv, eph) = new_ephemeral()?;
        let sh = ServerHello {
            version: PROTOCOL_VERSION,
            role,
            busy,
            name: name.to_string(),
            id_pub: *id.public(),
            eph,
            nonce: random_bytes::<32>()?,
        };
        let msg2 = sh.encode();
        Ok((ResponderWait { msg1: msg1.to_vec(), msg2: msg2.clone(), hello, eph_priv, busy, bind }, msg2))
    }

    pub fn peer_hello(&self) -> &ClientHello {
        &self.hello
    }

    /// Message 3 in, message 4 out.
    pub fn on_reveal(self, id: &Identity, msg3: &[u8]) -> CryptoResult<(Established, Vec<u8>)> {
        let rv = ClientReveal::decode(msg3)?;
        if commitment(&rv.eph, &rv.nonce) != self.hello.commit {
            return Err(CryptoError::BadCommitment);
        }
        let th = transcript(&self.msg1, &self.msg2, &rv.eph, &rv.nonce, self.bind.as_ref());
        if !verify(&self.hello.id_pub, &signed_part(b"ds1-init", &th), &rv.sig) {
            return Err(CryptoError::BadSignature);
        }
        let shared = agree(self.eph_priv, &rv.eph)?;
        let keys = derive(&shared, &th, false)?;
        let fin = ServerFinish { sig: id.sign(&signed_part(b"ds1-resp", &th)) };
        let _ = self.busy;
        Ok((
            Established {
                keys,
                peer_public: self.hello.id_pub,
                peer_name: self.hello.name,
                peer_role: self.hello.role,
                peer_busy: false,
                want_pair: self.hello.want_pair,
            },
            fin.encode(),
        ))
    }
}

// ------------------------------------------------------------------------------------------------ control channel

fn nonce_for(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_le_bytes());
    Nonce::assume_unique_for_key(n)
}

/// Seals control frames (TCP: in order, so the counter is implicit on both sides).
pub struct FrameSealer {
    key: LessSafeKey,
    counter: u64,
}

pub struct FrameOpener {
    key: LessSafeKey,
    counter: u64,
}

impl FrameSealer {
    pub fn new(key: LessSafeKey) -> Self {
        FrameSealer { key, counter: 0 }
    }
    pub fn seal(&mut self, plain: &[u8]) -> CryptoResult<Vec<u8>> {
        self.counter += 1;
        let mut v = Vec::with_capacity(plain.len() + aead::MAX_TAG_LEN);
        v.extend_from_slice(plain);
        self.key
            .seal_in_place_append_tag(nonce_for(self.counter), Aad::from(b"ds1-ctrl"), &mut v)
            .map_err(|_| CryptoError::Decrypt)?;
        Ok(v)
    }
}

impl FrameOpener {
    pub fn new(key: LessSafeKey) -> Self {
        FrameOpener { key, counter: 0 }
    }
    pub fn open(&mut self, mut data: Vec<u8>) -> CryptoResult<Vec<u8>> {
        self.counter += 1;
        let n = self
            .key
            .open_in_place(nonce_for(self.counter), Aad::from(b"ds1-ctrl"), &mut data)
            .map_err(|_| CryptoError::Decrypt)?
            .len();
        data.truncate(n);
        Ok(data)
    }
}

// ------------------------------------------------------------------------------------------------ media packets

/// Clear header of every media packet: "DS", version, reserved, session id, counter. It is the AEAD's
/// additional data, so it cannot be changed without the tag failing.
pub const MEDIA_HDR: usize = 16;
pub const TAG_LEN: usize = 16;
pub const MEDIA_OVERHEAD: usize = MEDIA_HDR + TAG_LEN;
const MEDIA_MAGIC: [u8; 2] = *b"DS";
const MEDIA_VERSION: u8 = 1;

/// The session id of a media packet without decrypting it (to drop stale sessions cheaply).
pub fn peek_session(pkt: &[u8]) -> Option<u32> {
    if pkt.len() < MEDIA_OVERHEAD || pkt[..2] != MEDIA_MAGIC || pkt[2] != MEDIA_VERSION {
        return None;
    }
    Some(u32::from_le_bytes(pkt[4..8].try_into().ok()?))
}

/// Shared by the threads that send media: the counter is atomic, the key is read-only.
pub struct MediaSealer {
    key: LessSafeKey,
    session_id: u32,
    counter: AtomicU64,
}

impl MediaSealer {
    pub fn new(key: LessSafeKey, session_id: u32) -> Self {
        MediaSealer { key, session_id, counter: AtomicU64::new(0) }
    }

    /// Writes header + ciphertext + tag into `out` (cleared first). Returns the packet counter.
    pub fn seal(&self, plain: &[u8], out: &mut Vec<u8>) -> CryptoResult<u64> {
        let c = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        out.clear();
        out.extend_from_slice(&MEDIA_MAGIC);
        out.push(MEDIA_VERSION);
        out.push(0);
        out.extend_from_slice(&self.session_id.to_le_bytes());
        out.extend_from_slice(&c.to_le_bytes());
        out.extend_from_slice(plain);
        let (hdr, body) = out.split_at_mut(MEDIA_HDR);
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce_for(c), Aad::from(&*hdr), body)
            .map_err(|_| CryptoError::Decrypt)?;
        out.extend_from_slice(tag.as_ref());
        Ok(c)
    }

    pub fn sent(&self) -> u64 {
        self.counter.load(Ordering::Relaxed)
    }
}

/// Sliding window over the last 1024 packet counters: each counter is accepted once.
#[derive(Clone, Default)]
pub struct ReplayWindow {
    top: u64,
    bits: [u64; 16],
}

impl ReplayWindow {
    const SIZE: u64 = 1024;

    fn bit(c: u64) -> (usize, u64) {
        let i = (c % Self::SIZE) as usize;
        (i / 64, 1u64 << (i % 64))
    }

    /// True if `c` is new (and records it).
    pub fn accept(&mut self, c: u64) -> bool {
        if c == 0 {
            return false;
        }
        if c > self.top {
            if c - self.top >= Self::SIZE {
                self.bits = [0; 16];
            } else {
                for k in self.top + 1..c {
                    let (w, m) = Self::bit(k);
                    self.bits[w] &= !m;
                }
            }
            self.top = c;
            let (w, m) = Self::bit(c);
            self.bits[w] |= m;
            return true;
        }
        if self.top - c >= Self::SIZE {
            return false;
        }
        let (w, m) = Self::bit(c);
        if self.bits[w] & m != 0 {
            return false;
        }
        self.bits[w] |= m;
        true
    }

    pub fn top(&self) -> u64 {
        self.top
    }
}

pub struct MediaOpener {
    key: LessSafeKey,
    session_id: u32,
    window: ReplayWindow,
}

impl MediaOpener {
    pub fn new(key: LessSafeKey, session_id: u32) -> Self {
        MediaOpener { key, session_id, window: ReplayWindow::default() }
    }

    /// Decrypts in place; returns the counter and the plaintext slice.
    pub fn open<'a>(&mut self, pkt: &'a mut [u8]) -> CryptoResult<(u64, &'a [u8])> {
        let sid = peek_session(pkt).ok_or(CryptoError::Malformed(t("görüntü paketi başlığı", "media header")))?;
        if sid != self.session_id {
            return Err(CryptoError::WrongSession);
        }
        let c = u64::from_le_bytes(pkt[8..16].try_into().map_err(|_| CryptoError::Malformed("counter"))?);
        if c == 0 || (c <= self.window.top() && self.window.top() - c >= ReplayWindow::SIZE) {
            return Err(CryptoError::Replay);
        }
        let (hdr, body) = pkt.split_at_mut(MEDIA_HDR);
        let plain = self
            .key
            .open_in_place(nonce_for(c), Aad::from(&*hdr), body)
            .map_err(|_| CryptoError::Decrypt)?;
        // only an authentic packet may move the window
        if !self.window.accept(c) {
            return Err(CryptoError::Replay);
        }
        Ok((c, plain))
    }

    pub fn highest_counter(&self) -> u64 {
        self.window.top()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Identity, Identity) {
        (Identity::generate().unwrap(), Identity::generate().unwrap())
    }

    /// Runs the four messages and returns both ends.
    fn handshake(a: &Identity, b: &Identity) -> (Established, Established) {
        let (init, m1) = Initiator::start(a, 1, "Masaüstü", true).unwrap();
        let (resp, m2) = ResponderWait::start(b, 2, "Laptop", false, &m1).unwrap();
        let (wait, m3) = init.on_server_hello(a, &m2).unwrap();
        let (eb, m4) = resp.on_reveal(b, &m3).unwrap();
        let ea = wait.on_finish(&m4).unwrap();
        (ea, eb)
    }

    #[test]
    fn identity_survives_pkcs8_roundtrip() {
        let id = Identity::generate().unwrap();
        let back = Identity::from_pkcs8(id.pkcs8()).unwrap();
        assert_eq!(id.public(), back.public());
        assert_eq!(id.device_id().len(), 16);
        assert_eq!(id.fingerprint().len(), 24, "five groups of four plus spaces: {}", id.fingerprint());
        let sig = back.sign(b"hello");
        assert!(verify(id.public(), b"hello", &sig));
        assert!(!verify(id.public(), b"hellO", &sig));
        assert!(Identity::from_pkcs8(&[1, 2, 3]).is_err());
    }

    #[test]
    fn both_sides_derive_the_same_keys_and_code() {
        let (a, b) = pair();
        let (ea, eb) = handshake(&a, &b);
        assert_eq!(ea.keys.sas, eb.keys.sas);
        assert!(ea.keys.sas < 1_000_000);
        assert_eq!(ea.keys.session_id, eb.keys.session_id);
        assert_eq!(ea.peer_public, *b.public());
        assert_eq!(eb.peer_public, *a.public());
        assert_eq!(ea.peer_name, "Laptop");
        assert_eq!(eb.peer_name, "Masaüstü");
        assert!(eb.want_pair);
        // initiator's send key = responder's receive key, per channel
        let mut s = FrameSealer::new(ea.keys.ctrl_send);
        let mut o = FrameOpener::new(eb.keys.ctrl_recv);
        for msg in [&b"one"[..], b"", &[0u8; 5000][..]] {
            assert_eq!(o.open(s.seal(msg).unwrap()).unwrap(), msg);
        }
        let ms = MediaSealer::new(eb.keys.media_send, eb.keys.session_id);
        let mut mo = MediaOpener::new(ea.keys.media_recv, ea.keys.session_id);
        let mut pkt = vec![];
        ms.seal(b"video", &mut pkt).unwrap();
        assert_eq!(pkt.len(), 5 + MEDIA_OVERHEAD);
        let mut copy = pkt.clone();
        let (c, plain) = mo.open(&mut copy).unwrap();
        assert_eq!((c, plain), (1, &b"video"[..]));
    }

    /// "Kodla Bağlan": the code's binding goes into the transcript. Same code on both sides: the session works (and
    /// has its own pairing code); a side without it (or with another code) fails the signature check, so someone who
    /// only saw the probes cannot take the session. A plain handshake is unchanged.
    #[test]
    fn a_code_bound_handshake_needs_the_same_code_on_both_sides() {
        let (a, b) = pair();
        let run = |ba: Option<[u8; 32]>, bb: Option<[u8; 32]>| -> Result<(Established, Established), CryptoError> {
            let (init, m1) = Initiator::start_bound(&a, 1, "A", true, ba)?;
            let (resp, m2) = ResponderWait::start_bound(&b, 2, "B", false, &m1, bb)?;
            let (wait, m3) = init.on_server_hello(&a, &m2)?;
            let (eb, m4) = resp.on_reveal(&b, &m3)?;
            Ok((wait.on_finish(&m4)?, eb))
        };
        let (ea, eb) = run(Some([7; 32]), Some([7; 32])).unwrap();
        assert_eq!(ea.keys.sas, eb.keys.sas);
        let mut s = FrameSealer::new(ea.keys.ctrl_send);
        let mut o = FrameOpener::new(eb.keys.ctrl_recv);
        assert_eq!(o.open(s.seal(b"hi").unwrap()).unwrap(), b"hi");
        assert_eq!(run(Some([7; 32]), Some([8; 32])).err(), Some(CryptoError::BadSignature), "another code");
        assert_eq!(run(Some([7; 32]), None).err(), Some(CryptoError::BadSignature), "the responder has no code");
        assert_eq!(run(None, Some([7; 32])).err(), Some(CryptoError::BadSignature), "the initiator has no code");
        assert!(run(None, None).is_ok(), "plain");
        // the plain transcript is the one of earlier versions (no extra bytes hashed)
        let m = [1u8; 3];
        assert_eq!(transcript(&m, &m, &[2; 32], &[3; 32], None), sha256(&[b"ds1-th", &3u32.to_le_bytes(), &m, &3u32.to_le_bytes(), &m, &[2; 32], &[3; 32]]));
    }

    #[test]
    fn sessions_differ_every_time() {
        let (a, b) = pair();
        let (e1, _) = handshake(&a, &b);
        let (e2, _) = handshake(&a, &b);
        assert_ne!(e1.keys.session_id, e2.keys.session_id);
        // a packet of session 1 is refused by session 2
        let ms = MediaSealer::new(e1.keys.media_send, e1.keys.session_id);
        let mut mo2 = MediaOpener::new(e2.keys.media_send, e2.keys.session_id);
        let mut pkt = vec![];
        ms.seal(b"x", &mut pkt).unwrap();
        assert_eq!(mo2.open(&mut pkt).unwrap_err(), CryptoError::WrongSession);
    }

    #[test]
    fn a_wrong_reveal_is_refused() {
        let (a, b) = pair();
        let (init, m1) = Initiator::start(&a, 1, "A", false).unwrap();
        let (resp, m2) = ResponderWait::start(&b, 2, "B", false, &m1).unwrap();
        let (_wait, m3) = init.on_server_hello(&a, &m2).unwrap();
        // swap the ephemeral key after the commitment: a man in the middle trying keys
        let mut rv = ClientReveal::decode(&m3).unwrap();
        rv.eph[0] ^= 1;
        assert_eq!(resp.on_reveal(&b, &rv.encode()).unwrap_err(), CryptoError::BadCommitment);
    }

    #[test]
    fn a_signature_from_another_key_is_refused() {
        let (a, b) = pair();
        let mallory = Identity::generate().unwrap();
        // Mallory claims to be A (A's public key in the hello) but can only sign with its own key
        let (init, mut m1) = Initiator::start(&mallory, 1, "A", false).unwrap();
        let mut hello = ClientHello::decode(&m1).unwrap();
        hello.id_pub = *a.public();
        m1 = hello.encode();
        let init = Initiator { msg1: m1.clone(), ..init };
        let (resp, m2) = ResponderWait::start(&b, 2, "B", false, &m1).unwrap();
        let (_wait, m3) = init.on_server_hello(&mallory, &m2).unwrap();
        assert_eq!(resp.on_reveal(&b, &m3).unwrap_err(), CryptoError::BadSignature);
    }

    #[test]
    fn the_initiator_refuses_a_forged_finish() {
        let (a, b) = pair();
        let (init, m1) = Initiator::start(&a, 1, "A", false).unwrap();
        let (resp, m2) = ResponderWait::start(&b, 2, "B", false, &m1).unwrap();
        let (wait, m3) = init.on_server_hello(&a, &m2).unwrap();
        let (_eb, m4) = resp.on_reveal(&b, &m3).unwrap();
        let mut fin = ServerFinish::decode(&m4).unwrap();
        fin.sig[10] ^= 0x40;
        assert_eq!(wait.on_finish(&fin.encode()).err().map(|e| e.to_string()), Some(CryptoError::BadSignature.to_string()));
    }

    #[test]
    fn version_mismatch_is_a_clear_error() {
        let (a, b) = pair();
        let (_init, m1) = Initiator::start(&a, 1, "A", false).unwrap();
        let mut hello = ClientHello::decode(&m1).unwrap();
        hello.version = 99;
        let e = ResponderWait::start(&b, 2, "B", false, &hello.encode()).err().unwrap();
        assert_eq!(e, CryptoError::Version { ours: PROTOCOL_VERSION, theirs: 99 });
        let text = e.to_string();
        assert!(text.contains("güncelleyin") || text.contains("update both"), "{text}");
        assert!(ClientHello::decode(&m1[..10]).is_err(), "truncated");
        assert!(ServerHello::decode(&m1).is_err(), "wrong type byte");
    }

    #[test]
    fn sas_format() {
        assert_eq!(format_sas(482913), "482 913");
        assert_eq!(format_sas(7), "000 007");
    }

    #[test]
    fn control_frames_detect_tampering_and_reordering() {
        let (a, b) = pair();
        // frame 2 where frame 1 is expected: TCP never reorders, so this can only be tampering
        let (ea, eb) = handshake(&a, &b);
        let mut s = FrameSealer::new(ea.keys.ctrl_send);
        let _f1 = s.seal(b"first").unwrap();
        let f2 = s.seal(b"second").unwrap();
        assert!(FrameOpener::new(eb.keys.ctrl_recv).open(f2).is_err());
        // a flipped bit
        let (ea, eb) = handshake(&a, &b);
        let mut s = FrameSealer::new(ea.keys.ctrl_send);
        let mut bad = s.seal(b"first").unwrap();
        bad[0] ^= 1;
        assert!(FrameOpener::new(eb.keys.ctrl_recv).open(bad).is_err());
    }

    #[test]
    fn media_replays_and_tampering_are_dropped() {
        let (a, b) = pair();
        let (ea, eb) = handshake(&a, &b);
        let ms = MediaSealer::new(ea.keys.media_send, ea.keys.session_id);
        let mut mo = MediaOpener::new(eb.keys.media_recv, eb.keys.session_id);
        let mut pkts = vec![];
        for i in 0..5u8 {
            let mut p = vec![];
            ms.seal(&[i; 100], &mut p).unwrap();
            pkts.push(p);
        }
        // out of order is fine
        assert_eq!(mo.open(&mut pkts[2].clone()).unwrap().0, 3);
        assert_eq!(mo.open(&mut pkts[0].clone()).unwrap().0, 1);
        // the same packet twice is not
        assert_eq!(mo.open(&mut pkts[2].clone()).unwrap_err(), CryptoError::Replay);
        // a changed header byte fails authentication (and does not move the window)
        let mut t = pkts[4].clone();
        t[8] ^= 0x01; // counter 5 -> 4
        assert_eq!(mo.open(&mut t).unwrap_err(), CryptoError::Decrypt);
        assert_eq!(mo.open(&mut pkts[3].clone()).unwrap().0, 4);
        let mut t = pkts[4].clone();
        let n = t.len();
        t[n - 1] ^= 0x80;
        assert_eq!(mo.open(&mut t).unwrap_err(), CryptoError::Decrypt);
        assert_eq!(mo.open(&mut pkts[4].clone()).unwrap().0, 5);
        assert_eq!(peek_session(&[0u8; 8]), None);
    }

    #[test]
    fn replay_window_edges() {
        let mut w = ReplayWindow::default();
        assert!(!w.accept(0));
        assert!(w.accept(1));
        assert!(!w.accept(1));
        assert!(w.accept(2000));
        assert!(!w.accept(976), "older than the window");
        assert!(w.accept(977), "the oldest counter still inside the window");
        assert!(!w.accept(977));
        assert!(w.accept(1999));
        assert!(w.accept(2001));
        assert!(!w.accept(2000));
        // a jump bigger than the window clears it
        assert!(w.accept(10_000));
        assert!(w.accept(9_999));
        assert!(!w.accept(9_999));
    }
}
