//! DuoScreen core: everything that does not touch Windows APIs, so it can be unit-tested anywhere.
//!
//! - [`wire`]: little-endian byte writer/reader used by every binary format.
//! - [`crypto`]: device identity (Ed25519), the authenticated key exchange (X25519 + commitment + signatures),
//!   the 6-digit pairing code (SAS) and AEAD sealing for the control channel and the media packets.
//! - [`trust`]: the list of paired devices.
//! - [`config`]: the settings file (validated, clamped) and the app folder.
//! - [`lang`]: Turkish or English for the few texts the engine writes itself (error details, decoder names).
//! - [`proto`]: media packet formats (video shards, cursor, ping, NACK, report...) and control messages.
//! - [`fec`]: Reed-Solomon erasure code over GF(256) (Cauchy matrix).
//! - [`frame`]: frame -> shards + parity (sender) and shards -> frames with FEC, NACK and deadlines (receiver).
//! - [`pacing`]: spreading packets over time so Wi-Fi does not see line-rate bursts.
//! - [`rate`]: bitrate / fps / FEC adaptation from the receiver's reports.
//! - [`link`]: RTT, jitter, loss, clock offset, link grade and the weak-link warning.
//! - [`files`]: "Dosya Aktarımı" rules: safe names, the offer check, the flow (window + rate) of a transfer.
//! - [`negotiate`]: codec and size choice from both sides' capabilities.
//! - [`discovery`]: LAN discovery messages and the table of found devices.
//! - [`stats`]: percentiles for measurements.
//! - [`audio`]: "Sesi Diğer Bilgisayarda Çal": frames, the jitter buffer, format conversion, test tones.
//! - [`power`]: "Pilde Güç Tasarrufu": when a computer saves power and the cap it asks for.
//! - [`cable`]: "Kablolu bağlantı": a wired gigabit link and the limits it lifts.
//! - [`rdv`]: "Kodla Bağlan": the pairing code, what is derived from it and the messages on the public relay.
//! - [`stun`]: the STUN Binding request and response (the public address a NAT gives a socket).
//! - [`punch`]: UDP hole punching between two NATs (candidates, probes, the state machine).
pub mod audio;
pub mod cable;
pub mod config;
pub mod crypto;
pub mod discovery;
pub mod fec;
pub mod files;
pub mod frame;
pub mod lang;
pub mod link;
pub mod negotiate;
pub mod pacing;
pub mod power;
pub mod proto;
pub mod punch;
pub mod rate;
pub mod rdv;
pub mod stages;
pub mod stats;
pub mod stun;
pub mod trust;
pub mod wire;

/// Protocol version carried by discovery, the handshake and the media header. Peers with another major
/// version are shown but refused with a clear message.
pub const PROTOCOL_VERSION: u16 = 1;

/// Microseconds since an arbitrary origin; every timing function takes the clock as a parameter so tests can
/// drive time by hand.
pub type Micros = u64;
