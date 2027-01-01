//! Wire formats.
//!
//! **Media channel** (UDP, every packet sealed by [`crate::crypto::MediaSealer`]): the plaintext starts with a kind
//! byte. Video shards and parity share one header; cursor moves, pings, NACKs, reports and keyframe requests are
//! small fixed messages. Every packet stays under [`MAX_MEDIA_PACKET`] bytes, so with the IPv4 and UDP headers it
//! fits a 1280-byte IP packet (safe on Ethernet, Wi-Fi and VPN tunnels such as WireGuard) without fragmentation.
//!
//! **Control channel** (TCP, length-prefixed, sealed after the handshake): JSON messages ([`Ctrl`]). They are rare
//! and small except cursor shapes, which need reliable delivery anyway.
use crate::lang::t;
use serde::{Deserialize, Serialize};

use crate::crypto::MEDIA_OVERHEAD;
use crate::wire::{Reader, WireError, WireResult, Writer};

/// Data bytes per video shard.
pub const SHARD_LEN: usize = 1180;
/// Header of a video shard (see [`ShardHeader`]).
pub const SHARD_HDR: usize = 34;
/// Largest sealed media packet (UDP payload).
pub const MAX_MEDIA_PACKET: usize = SHARD_HDR + SHARD_LEN + MEDIA_OVERHEAD;
/// Largest control frame (a 256x256 colour cursor in base64 fits easily).
pub const MAX_CTRL_FRAME: usize = 1 << 20;

pub const K_VIDEO: u8 = 1;
pub const K_CURSOR: u8 = 2;
pub const K_PING: u8 = 3;
pub const K_PONG: u8 = 4;
pub const K_NACK: u8 = 5;
pub const K_REPORT: u8 = 6;
pub const K_KEYREQ: u8 = 7;
pub const K_PROBE: u8 = 8;
pub const K_HELLO: u8 = 9;
/// "Sesi Diğer Bilgisayarda Çal": a 10 ms Opus frame and a copy of the one before it (only when both sides' caps
/// say `audio` and the offer does; an older receiver never gets one).
pub const K_AUDIO: u8 = 10;

pub const F_KEY: u8 = 1;
pub const F_PARITY: u8 = 2;
pub const F_RETX: u8 = 4;

/// Video codec of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
    Hevc444,
}

impl Codec {
    pub fn code(self) -> u8 {
        match self {
            Codec::H264 => 1,
            Codec::Hevc => 2,
            Codec::Hevc444 => 3,
        }
    }
    pub fn from_code(c: u8) -> Option<Codec> {
        match c {
            1 => Some(Codec::H264),
            2 => Some(Codec::Hevc),
            3 => Some(Codec::Hevc444),
            _ => None,
        }
    }
    /// The label the UI shows.
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264 4:2:0",
            Codec::Hevc => "HEVC 4:2:0",
            Codec::Hevc444 => "HEVC 4:4:4",
        }
    }
}

/// Header of every video data / parity shard. A frame of `frame_len` bytes is cut into `data_shards` shards of
/// `shard_len` bytes (the last one zero-padded), grouped into `blocks` FEC blocks; each block has `k` data and `m`
/// parity shards and `idx` is the shard's place in its block (parity after data).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShardHeader {
    pub flags: u8,
    pub codec: u8,
    pub frame_id: u32,
    pub frame_len: u32,
    /// Capture time on the sender's clock (µs).
    pub t_cap: u64,
    pub width: u16,
    pub height: u16,
    pub shard_len: u16,
    pub data_shards: u16,
    pub block: u8,
    pub blocks: u8,
    pub k: u8,
    pub m: u8,
    pub idx: u8,
}

impl ShardHeader {
    pub fn write(&self, w: &mut Writer) {
        w.u8(K_VIDEO).u8(self.flags).u8(self.codec).u8(0);
        w.u32(self.frame_id).u32(self.frame_len).u64(self.t_cap);
        w.u16(self.width).u16(self.height).u16(self.shard_len).u16(self.data_shards);
        w.u8(self.block).u8(self.blocks).u8(self.k).u8(self.m).u8(self.idx).u8(0);
    }

    /// Reads the header after the kind byte; checks the shape so the assembler can trust the numbers.
    pub fn read(r: &mut Reader) -> WireResult<ShardHeader> {
        let flags = r.u8()?;
        let codec = r.u8()?;
        let _ = r.u8()?;
        let h = ShardHeader {
            flags,
            codec,
            frame_id: r.u32()?,
            frame_len: r.u32()?,
            t_cap: r.u64()?,
            width: r.u16()?,
            height: r.u16()?,
            shard_len: r.u16()?,
            data_shards: r.u16()?,
            block: r.u8()?,
            blocks: r.u8()?,
            k: r.u8()?,
            m: r.u8()?,
            idx: r.u8()?,
        };
        let _ = r.u8()?;
        let sl = h.shard_len as usize;
        if sl == 0
            || sl > SHARD_LEN
            || h.blocks == 0
            || h.block >= h.blocks
            || h.k == 0
            || h.k as usize + h.m as usize > crate::fec::MAX_SHARDS
            || h.idx as usize >= h.k as usize + h.m as usize
            || h.data_shards == 0
            || h.frame_len as usize > h.data_shards as usize * sl
            || (h.frame_len as usize) <= (h.data_shards as usize - 1) * sl
            || h.blocks as usize > h.data_shards as usize
        {
            return Err(WireError(t("bozuk parça başlığı", "bad shard header")));
        }
        Ok(h)
    }

    pub fn is_key(&self) -> bool {
        self.flags & F_KEY != 0
    }
}

/// Cursor position (relative to the shared monitor's top-left, in its pixels) and which shape to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorPos {
    pub seq: u32,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub shape_id: u32,
}

/// Receiver -> sender: shards to send again. `idx == 0xFF` asks for the whole frame (none of it arrived).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Nack {
    pub items: Vec<NackItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NackItem {
    pub frame_id: u32,
    pub block: u8,
    pub idx: u8,
}

pub const NACK_WHOLE_FRAME: u8 = 0xFF;
pub const NACK_MAX_ITEMS: usize = 160;

/// Receiver -> sender, every ~100 ms: what arrived since the previous report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    pub seq: u32,
    pub interval_us: u32,
    /// Media packets the sender sent in the interval, from the packet counters seen (incl. lost ones).
    pub pkts_expected: u32,
    pub pkts_received: u32,
    pub bytes_received: u32,
    pub frames_done: u16,
    pub frames_fec: u16,
    pub frames_retx: u16,
    pub frames_lost: u16,
    /// RFC 3550 interarrival jitter of the sender's pings (µs).
    pub jitter_us: u32,
    /// Queuing delay estimate: average one-way delay now minus its minimum over the last seconds (µs).
    pub queue_us: u32,
    /// Capture -> shown, average over the interval (receiver clock, offset-corrected), 0 = unknown.
    pub latency_us: u32,
    pub decode_us: u32,
    pub shown_fps_x10: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Media<'a> {
    Shard(ShardHeader, &'a [u8]),
    Cursor(CursorPos),
    /// `t` = sender's clock when sent; `seq` counts pings.
    Ping { seq: u32, t: u64 },
    /// `t_echo` = the ping's `t`, `t_peer` = the answering side's clock when it answered.
    Pong { seq: u32, t_echo: u64, t_peer: u64 },
    Nack(Nack),
    Report(Report),
    KeyRequest { frame_id: u32, reason: u8 },
    /// Connect-time measuring train: `idx` of `count`, padded to full size.
    Probe { train: u16, idx: u16, count: u16, t: u64 },
    /// First packet of the receiver so the sender learns its UDP address (NAT-free LAN, but the port may differ).
    Hello { session_id: u32 },
    /// Sender -> receiver: sound frame `seq` (Opus, 10 ms of 48 kHz stereo) captured at `t_cap` (sender's clock, µs),
    /// and `prev`, the frame `seq - 1` again (empty when there is none): one lost packet costs nothing.
    Audio { seq: u32, t_cap: u64, frame: &'a [u8], prev: &'a [u8] },
}

pub const KEYREQ_LOST: u8 = 1;
pub const KEYREQ_DECODER: u8 = 2;
pub const KEYREQ_START: u8 = 3;

impl<'a> Media<'a> {
    pub fn parse(b: &'a [u8]) -> WireResult<Media<'a>> {
        let mut r = Reader::new(b);
        match r.u8()? {
            K_VIDEO => {
                let h = ShardHeader::read(&mut r)?;
                let p = r.rest();
                if p.len() != h.shard_len as usize {
                    return Err(WireError(t("parça uzunluğu", "shard length")));
                }
                Ok(Media::Shard(h, p))
            }
            K_CURSOR => Ok(Media::Cursor(CursorPos {
                seq: r.u32()?,
                x: r.i32()?,
                y: r.i32()?,
                visible: r.u8()? != 0,
                shape_id: r.u32()?,
            })),
            K_PING => Ok(Media::Ping { seq: r.u32()?, t: r.u64()? }),
            K_PONG => Ok(Media::Pong { seq: r.u32()?, t_echo: r.u64()?, t_peer: r.u64()? }),
            K_NACK => {
                let n = r.u8()? as usize;
                if n > NACK_MAX_ITEMS {
                    return Err(WireError(t("çok fazla NACK ögesi", "too many NACK items")));
                }
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(NackItem { frame_id: r.u32()?, block: r.u8()?, idx: r.u8()? });
                }
                Ok(Media::Nack(Nack { items }))
            }
            K_REPORT => Ok(Media::Report(Report {
                seq: r.u32()?,
                interval_us: r.u32()?,
                pkts_expected: r.u32()?,
                pkts_received: r.u32()?,
                bytes_received: r.u32()?,
                frames_done: r.u16()?,
                frames_fec: r.u16()?,
                frames_retx: r.u16()?,
                frames_lost: r.u16()?,
                jitter_us: r.u32()?,
                queue_us: r.u32()?,
                latency_us: r.u32()?,
                decode_us: r.u32()?,
                shown_fps_x10: r.u16()?,
            })),
            K_KEYREQ => Ok(Media::KeyRequest { frame_id: r.u32()?, reason: r.u8()? }),
            K_PROBE => Ok(Media::Probe { train: r.u16()?, idx: r.u16()?, count: r.u16()?, t: r.u64()? }),
            K_HELLO => Ok(Media::Hello { session_id: r.u32()? }),
            K_AUDIO => {
                let _flags = r.u8()?;
                let seq = r.u32()?;
                let t_cap = r.u64()?;
                let n = r.u16()? as usize;
                if n == 0 || n > crate::audio::MAX_FRAME_BYTES {
                    return Err(WireError(t("bozuk ses paketi", "bad audio packet")));
                }
                let frame = r.bytes(n)?;
                let prev = r.rest();
                if prev.len() > crate::audio::MAX_FRAME_BYTES {
                    return Err(WireError(t("bozuk ses paketi", "bad audio packet")));
                }
                Ok(Media::Audio { seq, t_cap, frame, prev })
            }
            _ => Err(WireError(t("bilinmeyen paket türü", "unknown media kind"))),
        }
    }

    /// Serialises everything but shards (those are built by [`crate::frame::Packetizer`]). Probes are padded to
    /// `pad_to` bytes.
    pub fn encode(&self, pad_to: usize) -> Vec<u8> {
        let mut w = Writer::with_capacity(64);
        match self {
            Media::Shard(h, p) => {
                h.write(&mut w);
                w.bytes(p);
            }
            Media::Cursor(c) => {
                w.u8(K_CURSOR).u32(c.seq).i32(c.x).i32(c.y).u8(c.visible as u8).u32(c.shape_id);
            }
            Media::Ping { seq, t } => {
                w.u8(K_PING).u32(*seq).u64(*t);
            }
            Media::Pong { seq, t_echo, t_peer } => {
                w.u8(K_PONG).u32(*seq).u64(*t_echo).u64(*t_peer);
            }
            Media::Nack(n) => {
                let items = &n.items[..n.items.len().min(NACK_MAX_ITEMS)];
                w.u8(K_NACK).u8(items.len() as u8);
                for it in items {
                    w.u32(it.frame_id).u8(it.block).u8(it.idx);
                }
            }
            Media::Report(r) => {
                w.u8(K_REPORT).u32(r.seq).u32(r.interval_us).u32(r.pkts_expected).u32(r.pkts_received);
                w.u32(r.bytes_received).u16(r.frames_done).u16(r.frames_fec).u16(r.frames_retx).u16(r.frames_lost);
                w.u32(r.jitter_us).u32(r.queue_us).u32(r.latency_us).u32(r.decode_us).u16(r.shown_fps_x10);
            }
            Media::KeyRequest { frame_id, reason } => {
                w.u8(K_KEYREQ).u32(*frame_id).u8(*reason);
            }
            Media::Probe { train, idx, count, t } => {
                w.u8(K_PROBE).u16(*train).u16(*idx).u16(*count).u64(*t);
                while w.len() < pad_to {
                    w.u8(0);
                }
            }
            Media::Hello { session_id } => {
                w.u8(K_HELLO).u32(*session_id);
            }
            Media::Audio { seq, t_cap, frame, prev } => {
                w.u8(K_AUDIO).u8(0).u32(*seq).u64(*t_cap).u16(frame.len() as u16);
                w.bytes(frame).bytes(prev);
            }
        }
        w.into_vec()
    }
}

// ------------------------------------------------------------------------------------------------ control messages

/// One decoder or encoder a side has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodecSupport {
    pub codec: Codec,
    /// Runs on the GPU (false = software MFT, slower but works everywhere).
    pub hardware: bool,
    pub max_width: u32,
    pub max_height: u32,
    /// "NVIDIA H.264 Encoder MFT", "Microsoft H264 Video Decoder MFT (D3D11)", ...
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub primary: bool,
}

/// Sent by both sides right after the handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PeerCaps {
    pub app_version: String,
    pub os: String,
    pub gpu: String,
    /// Encoders (sender) or decoders (receiver).
    pub codecs: Vec<CodecSupport>,
    /// Receiver: the monitor it will show the picture on.
    pub display: Option<DisplayInfo>,
    /// Receiver: its network cards' hardware addresses, so the sender can wake it later ("Uyandır"). Absent in
    /// older versions.
    #[serde(default)]
    pub macs: Vec<String>,
    /// This side's user shares the clipboard ("Panoyu Paylaş"). Text goes over only when both sides say so; older
    /// versions say nothing (= no) and never get a `Ctrl::Clipboard` they could not read.
    #[serde(default)]
    pub clipboard: bool,
    /// This side answers "Bağlantıyı Test Et" (`Ctrl::LinkTest`); older versions do not.
    #[serde(default)]
    pub link_test: bool,
    /// How this side is connected: "ethernet", "wifi24", "wifi5", "wifi" (band unknown) or "" (unknown).
    #[serde(default)]
    pub link: String,
    /// Receiver: it follows a change of the stream's size mid-stream (a keyframe whose shards carry the new width and
    /// height; the picture is scaled back up to the offered size), so the sender may lower the size on a bad link.
    /// Absent from 1.1.4 and older (= no): they always get the offered size.
    #[serde(default)]
    pub stream_resize: bool,
    /// Touch: the receiver has a touch screen; the sender can play touch contacts (synthetic pointer injection).
    /// Contacts go over only when both say so and the offer allows control (`StreamConfig::input`); a receiver
    /// whose sender is older (absent = no) keeps turning touches into mouse clicks, as before.
    #[serde(default)]
    pub touch: bool,
    /// Pen: the receiver has a pen digitizer; the sender can play pen input (pressure, tilt, barrel button, eraser,
    /// hover). Same rules as `touch`.
    #[serde(default)]
    pub pen: bool,
    /// "Dosya Aktarımı": this side takes and sends files during a session (its setting). Files go only when both
    /// sides say so; older versions say nothing (= no) and never get a file message they could not read.
    #[serde(default)]
    pub files: bool,
    /// "Sesi Diğer Bilgisayarda Çal": sender = its user wants its sound played on the receiver; receiver = it can
    /// play sound (it has an output device). Sound goes only when both say so; older versions say nothing (= no).
    #[serde(default)]
    pub audio: bool,
    /// "Kablolu bağlantı": the speed (Mbit/s) of the wired card of at least 1 Gbit/s this side's route to the other
    /// goes through (`duo_core::cable`); 0 = Wi-Fi, slower, or not known. Absent from older versions (= 0).
    #[serde(default)]
    pub cable_mbps: u32,
    /// Receiver: "Ekran Boyutu": the extended screen its user wants (smaller than `display`, same shape; the
    /// picture is scaled up to the monitor); 0 x 0 = the monitor's own size. Absent from 1.2.0 and older (= 0).
    #[serde(default)]
    pub want_width: u32,
    #[serde(default)]
    pub want_height: u32,
    /// This side knows the goodbye [`BYE_AGAIN`] ("the same session starts again with other settings"): the receiver
    /// keeps its last picture on the screen until the new one is there, the sender comes back at once. Absent from
    /// 1.4.6 and older (= no): they get "stopped", as before.
    #[serde(default)]
    pub comes_back: bool,
}

/// The reason in `Ctrl::Bye` of a session that starts again at once (see `PeerCaps::comes_back`).
pub const BYE_AGAIN: &str = "again";

/// Sound goes over in a session when the sender's user wants it and the receiver can play it.
pub fn audio_on(sender: &PeerCaps, receiver: &PeerCaps) -> bool {
    sender.audio && receiver.audio
}

/// Touch and pen go over in a session when control is allowed and both sides can (see `PeerCaps::touch`, `pen`):
/// (touch, pen).
pub fn pointer_input(control: bool, sender: &PeerCaps, receiver: &PeerCaps) -> (bool, bool) {
    (control && sender.touch && receiver.touch, control && sender.pen && receiver.pen)
}

/// The outcome of "Bağlantıyı Test Et". The computer that ran it sends it to the other one at the end, so both
/// show it; `link_local` / `link_remote` and `peer_name` are always from the point of view of whoever shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LinkTestResult {
    pub rtt_p50_ms: f64,
    pub rtt_p99_ms: f64,
    pub jitter_ms: f64,
    pub loss_pct: f64,
    pub throughput_mbps: f64,
    pub link_local: String,
    pub link_remote: String,
    /// "excellent" | "good" | "fair" | "poor"
    pub grade: String,
    /// The quality preset that suits the link: "text" | "balanced" | "motion"
    pub preset: String,
    /// Why it is "fair" or "poor" (`duo_core::link::verdict_reasons`); empty from 1.1.2 and older.
    #[serde(default)]
    pub reasons: Vec<String>,
    pub peer_name: String,
    /// Unix ms.
    pub at: u64,
    /// How the two computers reached each other: "lan", "codeLocal", "codeDirect" ("" from 1.1.5 and older).
    #[serde(default)]
    pub path: String,
}

/// What the sender is about to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// i18n key for the UI explaining the codec choice ("sharpActive", "sharpPeerCannot", ...).
    pub codec_note: String,
    pub encoder: String,
    /// Size of the captured monitor (cursor coordinates are in these pixels).
    pub source_width: u32,
    pub source_height: u32,
    /// The sender's user allows control from the receiver ("Diğer Bilgisayardan Kontrol"): the receiver sends its
    /// mouse and keyboard while its full-screen picture has the focus. Absent (older senders) = no.
    #[serde(default)]
    pub input: bool,
    /// The sender's user started this share just now (Paylaşımı Başlat, the tray, Ctrl+Alt+D, a new pairing): a
    /// picture closed with Esc on the receiver opens again for it. False for a session that came back by itself (a
    /// dropped connection, a settings change, the connection test), and absent from 1.1.3 and older: the closed
    /// picture then stays closed.
    #[serde(default)]
    pub user_started: bool,
    /// The sender sends its sound in this session (`Media::Audio`): the receiver starts its player. Absent from older
    /// senders (= no sound).
    #[serde(default)]
    pub audio: bool,
}

/// Receiver -> sender: mouse and keyboard on the full-screen picture (only when the offer allowed it). Positions are
/// 0..=65535 across the shared picture, so they do not depend on either side's resolution or scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "camelCase")]
pub enum InputEvent {
    Move { x: u16, y: u16 },
    /// `b`: 0 left, 1 right, 2 middle, 3 back (X1), 4 forward (X2).
    Button { b: u8, down: bool, x: u16, y: u16 },
    /// 120 = one notch; `h` = the horizontal wheel.
    Wheel { delta: i16, h: bool },
    /// A key by its scan code (layout independent); `ext` = an extended key (E0 prefix: arrows, right Ctrl, ...).
    Key { scan: u16, ext: bool, down: bool },
    /// The picture lost the focus: let go of every key and button held from here (touch contacts and the pen too).
    Release,
    /// A finger on a touch screen (only when both sides' caps say `touch`). `id` 0..=9 names the contact while it
    /// touches (the receiver hands them out); every contact goes down, moves, and comes up.
    Touch {
        id: u8,
        #[serde(rename = "ph")]
        phase: PointerPhase,
        x: u16,
        y: u16,
    },
    /// The pen (only when both sides' caps say `pen`). `pressure` 0..=1024 while it touches, tilt -90..=90 degrees,
    /// `rotation` 0..=359 degrees, `buttons` the PEN_FLAG bits: 1 barrel button, 2 inverted (the eraser end, in the
    /// air), 4 eraser (the eraser end, touching).
    Pen {
        #[serde(rename = "ph")]
        phase: PointerPhase,
        x: u16,
        y: u16,
        #[serde(rename = "p", default)]
        pressure: u16,
        #[serde(rename = "tx", default)]
        tilt_x: i8,
        #[serde(rename = "ty", default)]
        tilt_y: i8,
        #[serde(rename = "r", default)]
        rotation: u16,
        #[serde(rename = "b", default)]
        buttons: u8,
    },
}

/// What a touch contact or the pen does. Touch uses Down / Move / Up; the pen also Hover (in range, not touching)
/// and Leave (out of range).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PointerPhase {
    Down,
    Move,
    Up,
    Hover,
    Leave,
}

/// Most touch contacts the receiver hands out (ids 0..MAX_TOUCHES).
pub const MAX_TOUCHES: u8 = 10;

/// Pen buttons (`InputEvent::Pen::buttons`), the same bits as Windows' PEN_FLAG values.
pub const PEN_BARREL: u8 = 1;
pub const PEN_INVERTED: u8 = 2;
pub const PEN_ERASER: u8 = 4;

// ------------------------------------------------------------------------------------------------ files

/// One file or folder of a transfer. `path` is relative, '/'-separated, under the transfer's top-level items
/// ("rapor.pdf", "Tatil/foto 1.jpg"); folders are listed too, so empty ones arrive as well.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub dir: bool,
}

/// What one side offers to send ("Dosya Aktarımı"). The data follows in `Ctrl::FileData` chunks, file by file in
/// the order of `entries`, each closed by `Ctrl::FileEnd` with its SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOffer {
    pub id: u32,
    pub entries: Vec<FileEntry>,
    /// Sum of the files' sizes.
    pub total: u64,
}

/// The first byte of a binary control message: a file chunk. (JSON messages start with '{'.)
pub const FILE_DATA_TAG: u8 = 0x01;
/// Header of a file chunk after the tag: id (u32), index (u32), offset (u64).
const FILE_DATA_HDR: usize = 1 + 4 + 4 + 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorShape {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    /// Premultiplied BGRA, width*height*4 bytes, base64.
    pub bgra: String,
    /// One byte per pixel, non-zero = invert the screen there (monochrome / masked pointers), base64; "" = none.
    #[serde(default)]
    pub invert_mask: String,
}

/// Receiver -> sender for the sender's UI (the receiver-side half of the numbers).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStats {
    pub decoded_fps: f32,
    pub shown_fps: f32,
    pub decode_ms: f32,
    pub latency_ms: f32,
    pub hardware_decode: bool,
    /// The receiver runs on its battery and its user wants power saving: the sender lowers the frame rate.
    /// Absent (older receivers) = no.
    #[serde(default)]
    pub save_power: bool,
    /// With `save_power`: the frame rate and bitrate (Mbit/s) the receiver asks for, and why (`power::Reason` code: 1 a
    /// low battery, 2 Windows' battery saver). Absent from older receivers (0): 30 fps, the bitrate scaled with it.
    #[serde(default)]
    pub power_fps: u32,
    #[serde(default)]
    pub power_mbps: u32,
    #[serde(default)]
    pub power_reason: u8,
    /// Where the delay comes from (see `stages::Stages`), 0 = not measured (an older version). From the receiver:
    /// capture -> the whole frame is here, -> decoded, -> on the screen.
    #[serde(default)]
    pub arrive_ms: f32,
    #[serde(default)]
    pub unpack_ms: f32,
    #[serde(default)]
    pub show_ms: f32,
    /// Pictures of this second that came late enough to be seen as a hitch.
    #[serde(default)]
    pub late: u32,
    /// From the sender (its only number here; receivers before 1.3 skip the message): capture -> encoded.
    #[serde(default)]
    pub encode_ms: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub sent: u32,
    pub received: u32,
    /// Throughput the train arrived at (bits/s); 0 = not measurable.
    pub capacity_bps: u64,
    pub jitter_us: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Ctrl {
    /// Both directions, first message after the handshake: whether this side already trusts the other one.
    /// Both true = go on; otherwise the pairing dialog runs (if the sender asked for it) or the session ends.
    Trust { known: bool },
    Caps(PeerCaps),
    /// Both directions during a first pairing: the user pressed "Kodlar Aynı" (or "Vazgeç").
    PairConfirm { accept: bool },
    /// Both directions: the pairing is complete (both confirmed) or refused.
    PairResult { ok: bool, reason: String },
    StreamOffer(StreamConfig),
    /// Receiver -> sender: media port it listens on.
    StreamAccept { media_port: u16 },
    StreamReject { reason: String },
    StreamStop { reason: String },
    /// Receiver -> sender: the user closed the full-screen picture (Esc) / opened it again.
    Pause,
    Resume,
    CursorShape(CursorShape),
    /// Receiver -> sender: see `InputEvent`.
    Input(InputEvent),
    /// Both directions, only when both sides' `PeerCaps::clipboard`: text the user copied.
    Clipboard { text: String },
    /// Sender -> receiver instead of a stream offer (only when the receiver's caps say `link_test`): answer pings and
    /// measure probe trains on a media socket for about `seconds`. The receiver answers `StreamAccept`.
    LinkTest { seconds: u32 },
    /// Sender -> receiver at the end of a link test.
    LinkTestResult(LinkTestResult),
    Stats(RemoteStats),
    ProbeResult(ProbeResult),
    Ping { t: u64 },
    Pong { t: u64 },
    Bye { reason: String },
    /// Both directions, only when both sides' `PeerCaps::files`: files and folders to send ("Dosya Aktarımı").
    FileOffer(FileOffer),
    /// The answer to an offer: `reason` is an i18n key when refused ("fileErrBusy", "fileErrDisk", ...).
    FileAnswer { id: u32, accept: bool, #[serde(default)] reason: String },
    /// A piece of file `index` of transfer `id` at `offset` (binary on the wire, see `FILE_DATA_TAG`).
    #[serde(skip)]
    FileData { id: u32, index: u32, offset: u64, data: Vec<u8> },
    /// File `index` is complete: its SHA-256 (hex). The receiver checks size and hash before keeping it.
    FileEnd { id: u32, index: u32, sha256: String },
    /// Receiver -> sender: bytes written so far (the sender keeps at most a window of unacknowledged data in flight).
    FileAck { id: u32, bytes: u64 },
    /// Either side ends the transfer (the user cancelled, a check failed, a disk error): `reason` is an i18n key.
    FileCancel { id: u32, reason: String },
    /// Receiver -> sender: every file arrived and was checked.
    FileDone { id: u32 },
}

impl Ctrl {
    pub fn to_bytes(&self) -> Vec<u8> {
        if let Ctrl::FileData { id, index, offset, data } = self {
            let mut v = Vec::with_capacity(FILE_DATA_HDR + data.len());
            v.push(FILE_DATA_TAG);
            v.extend_from_slice(&id.to_le_bytes());
            v.extend_from_slice(&index.to_le_bytes());
            v.extend_from_slice(&offset.to_le_bytes());
            v.extend_from_slice(data);
            return v;
        }
        serde_json::to_vec(self).unwrap_or_default()
    }
    pub fn from_bytes(b: &[u8]) -> Result<Ctrl, serde_json::Error> {
        if b.first() == Some(&FILE_DATA_TAG) {
            use serde::de::Error;
            if b.len() < FILE_DATA_HDR {
                return Err(serde_json::Error::custom("short file chunk"));
            }
            let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            let mut off = [0u8; 8];
            off.copy_from_slice(&b[9..17]);
            return Ok(Ctrl::FileData { id: u32_at(1), index: u32_at(5), offset: u64::from_le_bytes(off), data: b[FILE_DATA_HDR..].to_vec() });
        }
        serde_json::from_slice(b)
    }

    /// A "Dosya Aktarımı" message (the session hands these to its file transfer).
    pub fn is_file(&self) -> bool {
        matches!(
            self,
            Ctrl::FileOffer(_)
                | Ctrl::FileAnswer { .. }
                | Ctrl::FileData { .. }
                | Ctrl::FileEnd { .. }
                | Ctrl::FileAck { .. }
                | Ctrl::FileCancel { .. }
                | Ctrl::FileDone { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shard() -> ShardHeader {
        ShardHeader {
            flags: F_KEY,
            codec: Codec::H264.code(),
            frame_id: 77,
            frame_len: 3000,
            t_cap: 123456789,
            width: 1920,
            height: 1080,
            shard_len: SHARD_LEN as u16,
            data_shards: 3,
            block: 0,
            blocks: 1,
            k: 3,
            m: 1,
            idx: 3,
        }
    }

    #[test]
    fn packet_budget_fits_the_minimum_mtu() {
        let mut w = Writer::new();
        shard().write(&mut w);
        assert_eq!(w.len(), SHARD_HDR);
        const { assert!(MAX_MEDIA_PACKET + 8 + 20 <= 1280, "UDP + IPv4 headers included") };
    }

    #[test]
    fn shard_roundtrip_and_validation() {
        let h = shard();
        let mut w = Writer::new();
        h.write(&mut w);
        w.bytes(&[9u8; SHARD_LEN]);
        let b = w.into_vec();
        match Media::parse(&b).unwrap() {
            Media::Shard(back, p) => {
                assert_eq!(back, h);
                assert_eq!(p.len(), SHARD_LEN);
                assert!(back.is_key());
            }
            m => panic!("{m:?}"),
        }
        // wrong payload length
        assert!(Media::parse(&b[..b.len() - 1]).is_err());
        // shapes that would make the assembler misbehave are refused
        for bad in [
            ShardHeader { idx: 4, ..h },
            ShardHeader { block: 1, ..h },
            ShardHeader { frame_len: 3 * SHARD_LEN as u32 + 1, ..h },
            ShardHeader { frame_len: 2 * SHARD_LEN as u32, ..h },
            ShardHeader { shard_len: 0, ..h },
            ShardHeader { k: 0, ..h },
            ShardHeader { blocks: 4, block: 0, ..h },
        ] {
            let mut w = Writer::new();
            bad.write(&mut w);
            w.bytes(&vec![0u8; bad.shard_len as usize]);
            assert!(Media::parse(&w.into_vec()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn small_messages_roundtrip() {
        let msgs = vec![
            Media::Cursor(CursorPos { seq: 5, x: -3, y: 1079, visible: true, shape_id: 12 }),
            Media::Ping { seq: 1, t: 99 },
            Media::Pong { seq: 1, t_echo: 99, t_peer: 1234 },
            Media::Nack(Nack {
                items: vec![NackItem { frame_id: 9, block: 0, idx: 2 }, NackItem { frame_id: 10, block: 0, idx: NACK_WHOLE_FRAME }],
            }),
            Media::Report(Report { seq: 3, pkts_expected: 100, pkts_received: 97, jitter_us: 1500, ..Default::default() }),
            Media::KeyRequest { frame_id: 44, reason: KEYREQ_LOST },
            Media::Hello { session_id: 0xABCD },
        ];
        for m in msgs {
            let b = m.encode(0);
            assert_eq!(Media::parse(&b).unwrap(), m);
        }
        let probe = Media::Probe { train: 1, idx: 2, count: 50, t: 7 };
        let b = probe.encode(1000);
        assert_eq!(b.len(), 1000);
        assert_eq!(Media::parse(&b).unwrap(), probe);
        assert!(Media::parse(&[200]).is_err());
        assert!(Media::parse(&[]).is_err());
        assert!(Media::parse(&[K_NACK, 255]).is_err(), "more items than allowed");
    }

    #[test]
    fn audio_packets_roundtrip_and_fit() {
        let frame = [7u8; crate::audio::MAX_FRAME_BYTES];
        let prev = [9u8; crate::audio::MAX_FRAME_BYTES];
        for (f, p) in [(&frame[..], &prev[..]), (&frame[..160], &[][..]), (&frame[..1], &prev[..3])] {
            let m = Media::Audio { seq: 0xDEAD_BEEF, t_cap: 1 << 40, frame: f, prev: p };
            let b = m.encode(0);
            assert_eq!(Media::parse(&b).unwrap(), m);
            assert!(b.len() + MEDIA_OVERHEAD <= MAX_MEDIA_PACKET, "two of the largest frames fit one packet");
        }
        // an empty or oversized frame, a cut packet: refused
        let ok = Media::Audio { seq: 1, t_cap: 2, frame: &[1, 2, 3], prev: &[] }.encode(0);
        assert!(Media::parse(&ok[..ok.len() - 1]).is_err());
        let mut zero = ok.clone();
        zero[14] = 0;
        zero[15] = 0;
        assert!(Media::parse(&zero).is_err());
        let mut big = Media::Audio { seq: 1, t_cap: 2, frame: &[1], prev: &[] }.encode(0);
        big.extend_from_slice(&[0u8; crate::audio::MAX_FRAME_BYTES + 1]);
        assert!(Media::parse(&big).is_err());
    }

    #[test]
    fn sound_power_and_cable_fields_from_older_versions_say_no() {
        // caps of 1.1.5 have no "audio" and no "cableMbps"
        let old = br#"{"type":"caps","appVersion":"1.1.5","os":"Windows","gpu":"x","codecs":[],"display":null}"#;
        let Ctrl::Caps(old) = Ctrl::from_bytes(old).unwrap() else { panic!() };
        assert!(!old.audio && old.cable_mbps == 0);
        let new = PeerCaps { audio: true, cable_mbps: 2500, ..Default::default() };
        let txt = String::from_utf8(Ctrl::Caps(new.clone()).to_bytes()).unwrap();
        assert!(txt.contains("\"audio\":true") && txt.contains("\"cableMbps\":2500"), "{txt}");
        assert!(audio_on(&new, &new));
        assert!(!audio_on(&new, &old) && !audio_on(&old, &new), "an older peer never gets sound");
        // an older sender's offer has no "audio"
        let o = br#"{"type":"streamOffer","codec":"h264","width":1920,"height":1080,"fps":60,"bitrate":1,"codecNote":"sharpOff","encoder":"x","sourceWidth":1920,"sourceHeight":1080,"input":false,"userStarted":true}"#;
        let Ctrl::StreamOffer(o) = Ctrl::from_bytes(o).unwrap() else { panic!() };
        assert!(!o.audio);
        // an older receiver's stats: only "savePower"
        let s = br#"{"type":"stats","decodedFps":60.0,"shownFps":60.0,"decodeMs":2.0,"latencyMs":20.0,"hardwareDecode":true,"savePower":true}"#;
        let Ctrl::Stats(s) = Ctrl::from_bytes(s).unwrap() else { panic!() };
        assert!(s.save_power && s.power_fps == 0 && s.power_mbps == 0 && s.power_reason == 0);
        let n = Ctrl::Stats(RemoteStats { save_power: true, power_fps: 30, power_mbps: 20, power_reason: 2, ..Default::default() });
        assert_eq!(Ctrl::from_bytes(&n.to_bytes()).unwrap(), n);
    }

    #[test]
    fn control_messages_are_tagged_json() {
        let m = Ctrl::StreamOffer(StreamConfig {
            codec: Codec::Hevc444,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate: 30_000_000,
            codec_note: "sharpActive".into(),
            encoder: "NVIDIA".into(),
            source_width: 1920,
            source_height: 1080,
            input: true,
            user_started: true,
            audio: true,
        });
        let b = m.to_bytes();
        let txt = String::from_utf8(b.clone()).unwrap();
        assert!(txt.contains("\"type\":\"streamOffer\"") && txt.contains("\"codec\":\"hevc444\""), "{txt}");
        assert_eq!(Ctrl::from_bytes(&b).unwrap(), m);
        assert_eq!(Ctrl::from_bytes(br#"{"type":"pause"}"#).unwrap(), Ctrl::Pause);
        assert_eq!(Ctrl::from_bytes(br#"{"type":"ping","t":5}"#).unwrap(), Ctrl::Ping { t: 5 });
        assert!(Ctrl::from_bytes(br#"{"type":"launchMissiles"}"#).is_err());
        assert_eq!(Codec::from_code(Codec::Hevc.code()), Some(Codec::Hevc));
        assert_eq!(Codec::from_code(0), None);
    }

    #[test]
    fn input_events_and_offers_from_older_senders() {
        for ev in [
            InputEvent::Move { x: 0, y: 65535 },
            InputEvent::Button { b: 1, down: true, x: 100, y: 200 },
            InputEvent::Wheel { delta: -240, h: false },
            InputEvent::Key { scan: 0x1C, ext: true, down: false },
            InputEvent::Release,
        ] {
            let m = Ctrl::Input(ev);
            assert_eq!(Ctrl::from_bytes(&m.to_bytes()).unwrap(), m);
        }
        let txt = String::from_utf8(Ctrl::Input(InputEvent::Move { x: 1, y: 2 }).to_bytes()).unwrap();
        assert_eq!(txt, r#"{"type":"input","k":"move","x":1,"y":2}"#, "small: mouse moves are frequent");
        // a 1.0 sender's offer has no "input": no control
        let old = br#"{"type":"streamOffer","codec":"h264","width":1920,"height":1080,"fps":60,"bitrate":1,"codecNote":"sharpOff","encoder":"x","sourceWidth":1920,"sourceHeight":1080}"#;
        let Ctrl::StreamOffer(o) = Ctrl::from_bytes(old).unwrap() else { panic!() };
        assert!(!o.input);
        assert!(!o.user_started, "an older sender's session counts as one that came back by itself");
    }

    #[test]
    fn link_test_messages() {
        let m = Ctrl::LinkTest { seconds: 10 };
        assert_eq!(Ctrl::from_bytes(&m.to_bytes()).unwrap(), m);
        let r = LinkTestResult { rtt_p50_ms: 2.5, grade: "good".into(), preset: "balanced".into(), link_local: "wifi5".into(), ..Default::default() };
        let m = Ctrl::LinkTestResult(r);
        assert_eq!(Ctrl::from_bytes(&m.to_bytes()).unwrap(), m);
        // with its reasons; and a 1.1.2 tester's result has none (the other side shows it without them)
        let r = LinkTestResult { grade: "poor".into(), reasons: vec!["spikesPoor".into(), "lossFair".into()], ..Default::default() };
        let m = Ctrl::LinkTestResult(r);
        assert_eq!(Ctrl::from_bytes(&m.to_bytes()).unwrap(), m);
        let old = br#"{"type":"linkTestResult","rttP50Ms":3.0,"rttP99Ms":519.0,"jitterMs":6.0,"lossPct":4.0,"throughputMbps":87.0,"linkLocal":"ethernet","linkRemote":"wifi5","grade":"poor","preset":"text","peerName":"WIN","at":1}"#;
        let Ctrl::LinkTestResult(o) = Ctrl::from_bytes(old).unwrap() else { panic!() };
        assert!(o.reasons.is_empty() && o.grade == "poor");
    }

    #[test]
    fn clipboard_text_and_caps_from_older_versions() {
        let m = Ctrl::Clipboard { text: "satır 1\r\nsatır 2 · ğüşıöç".into() };
        assert_eq!(Ctrl::from_bytes(&m.to_bytes()).unwrap(), m);
        // a 1.0 side's caps have no "clipboard": it does not share
        let old = br#"{"type":"caps","appVersion":"1.0.6","os":"Windows","gpu":"x","codecs":[],"display":null}"#;
        let Ctrl::Caps(c) = Ctrl::from_bytes(old).unwrap() else { panic!() };
        assert!(!c.clipboard && c.macs.is_empty() && !c.link_test && c.link.is_empty());
        assert!(!c.stream_resize, "an older receiver never gets a size change");
        let m = Ctrl::Caps(PeerCaps { stream_resize: true, ..c });
        let b = m.to_bytes();
        assert!(String::from_utf8(b.clone()).unwrap().contains("\"streamResize\":true"));
        assert_eq!(Ctrl::from_bytes(&b).unwrap(), m);
    }

    #[test]
    fn touch_and_pen_events_roundtrip_small() {
        let evs = [
            InputEvent::Touch { id: 0, phase: PointerPhase::Down, x: 0, y: 65535 },
            InputEvent::Touch { id: 9, phase: PointerPhase::Move, x: 32768, y: 100 },
            InputEvent::Touch { id: 3, phase: PointerPhase::Up, x: 1, y: 2 },
            InputEvent::Pen { phase: PointerPhase::Hover, x: 10, y: 20, pressure: 0, tilt_x: -90, tilt_y: 90, rotation: 359, buttons: PEN_INVERTED },
            InputEvent::Pen { phase: PointerPhase::Down, x: 10, y: 20, pressure: 1024, tilt_x: 12, tilt_y: -7, rotation: 0, buttons: PEN_BARREL },
            InputEvent::Pen { phase: PointerPhase::Move, x: 11, y: 21, pressure: 512, tilt_x: 0, tilt_y: 0, rotation: 45, buttons: PEN_ERASER },
            InputEvent::Pen { phase: PointerPhase::Leave, x: 11, y: 21, pressure: 0, tilt_x: 0, tilt_y: 0, rotation: 0, buttons: 0 },
        ];
        for ev in evs {
            let m = Ctrl::Input(ev);
            assert_eq!(Ctrl::from_bytes(&m.to_bytes()).unwrap(), m, "{ev:?}");
        }
        let txt = String::from_utf8(Ctrl::Input(evs[1]).to_bytes()).unwrap();
        assert_eq!(txt, r#"{"type":"input","k":"touch","id":9,"ph":"move","x":32768,"y":100}"#);
        let txt = String::from_utf8(Ctrl::Input(evs[4]).to_bytes()).unwrap();
        assert_eq!(txt, r#"{"type":"input","k":"pen","ph":"down","x":10,"y":20,"p":1024,"tx":12,"ty":-7,"r":0,"b":1}"#);
        // the optional pen numbers may be left out
        let m = Ctrl::from_bytes(br#"{"type":"input","k":"pen","ph":"hover","x":5,"y":6}"#).unwrap();
        assert_eq!(m, Ctrl::Input(InputEvent::Pen { phase: PointerPhase::Hover, x: 5, y: 6, pressure: 0, tilt_x: 0, tilt_y: 0, rotation: 0, buttons: 0 }));
        // nonsense is refused, not guessed
        assert!(Ctrl::from_bytes(br#"{"type":"input","k":"touch","id":1,"ph":"pinch","x":1,"y":1}"#).is_err());
        assert!(Ctrl::from_bytes(br#"{"type":"input","k":"pen","ph":"down","x":1,"y":1,"p":70000}"#).is_err(), "pressure is a u16");
    }

    #[test]
    fn touch_pen_and_files_need_both_sides_and_older_peers_say_no() {
        // caps of 1.1.5 (and older) have none of the new fields: no touch, no pen, no files
        let old = br#"{"type":"caps","appVersion":"1.1.5","os":"Windows","gpu":"x","codecs":[],"display":null,"clipboard":true,"linkTest":true,"link":"","streamResize":true}"#;
        let Ctrl::Caps(old) = Ctrl::from_bytes(old).unwrap() else { panic!() };
        assert!(!old.touch && !old.pen && !old.files);
        let new = PeerCaps { touch: true, pen: true, files: true, ..Default::default() };
        let b = Ctrl::Caps(new.clone()).to_bytes();
        let txt = String::from_utf8(b.clone()).unwrap();
        assert!(txt.contains("\"touch\":true") && txt.contains("\"pen\":true") && txt.contains("\"files\":true"), "{txt}");
        assert_eq!(Ctrl::from_bytes(&b).unwrap(), Ctrl::Caps(new.clone()));
        // a new receiver with an old sender (or the other way round): touches stay mouse clicks
        assert_eq!(pointer_input(true, &old, &new), (false, false));
        assert_eq!(pointer_input(true, &new, &old), (false, false));
        // both new, but control is not allowed: nothing
        assert_eq!(pointer_input(false, &new, &new), (false, false));
        assert_eq!(pointer_input(true, &new, &new), (true, true));
        // a laptop with a touch screen and no pen
        let touch_only = PeerCaps { touch: true, ..Default::default() };
        assert_eq!(pointer_input(true, &new, &touch_only), (true, false));
    }

    /// 1.3 against 1.2.0, both ways: "Ekran Boyutu" (`wantWidth` / `wantHeight`) is the only new message field; the
    /// software encoder and the tray's mode switch change nothing on the wire.
    #[test]
    fn version_1_3_and_1_2_0_understand_each_other() {
        // the caps a 1.2.0 receiver sends (every field it has, none of 1.3's): the sender reads 0 x 0 = its own size
        let old = br#"{"type":"caps","appVersion":"1.2.0","os":"Windows","gpu":"Intel","codecs":[{"codec":"h264","hardware":true,"maxWidth":4096,"maxHeight":2304,"name":"x"}],"display":{"id":"d","name":"Dahili","width":2880,"height":1620,"hz":120,"primary":true},"macs":[],"clipboard":false,"linkTest":true,"link":"wifi5","streamResize":true,"touch":true,"pen":false,"files":true,"audio":true,"cableMbps":0}"#;
        let Ctrl::Caps(c) = Ctrl::from_bytes(old).unwrap() else { panic!() };
        assert_eq!((c.want_width, c.want_height), (0, 0));
        let disp = c.display.as_ref().map(|d| (d.width, d.height, d.hz));
        assert_eq!(crate::negotiate::target_screen(disp, (c.want_width, c.want_height)), Some((2880, 1620, 120)), "an older receiver gets its own size");
        // a 1.3 receiver asking for 1080p: a 1.3 sender makes that screen
        let new = PeerCaps { want_width: 1920, want_height: 1080, ..c.clone() };
        let b = Ctrl::Caps(new.clone()).to_bytes();
        let txt = String::from_utf8(b.clone()).unwrap();
        assert!(txt.contains("\"wantWidth\":1920") && txt.contains("\"wantHeight\":1080"), "{txt}");
        assert_eq!(Ctrl::from_bytes(&b).unwrap(), Ctrl::Caps(new.clone()));
        assert_eq!(crate::negotiate::target_screen(disp, (new.want_width, new.want_height)), Some((1920, 1080, 120)));
        // a 1.2.0 sender reading 1.3's caps: serde skips what it does not know (no deny_unknown_fields), so the
        // session goes on at the monitor's own size. Its PeerCaps, as it was:
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        #[allow(dead_code)]
        struct Caps120 {
            app_version: String,
            os: String,
            gpu: String,
            codecs: Vec<CodecSupport>,
            display: Option<DisplayInfo>,
            #[serde(default)]
            macs: Vec<String>,
            #[serde(default)]
            clipboard: bool,
            #[serde(default)]
            link_test: bool,
            #[serde(default)]
            link: String,
            #[serde(default)]
            stream_resize: bool,
            #[serde(default)]
            touch: bool,
            #[serde(default)]
            pen: bool,
            #[serde(default)]
            files: bool,
            #[serde(default)]
            audio: bool,
            #[serde(default)]
            cable_mbps: u32,
        }
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "camelCase")]
        #[allow(dead_code)]
        enum Ctrl120 {
            Caps(Caps120),
        }
        let Ctrl120::Caps(o) = serde_json::from_slice::<Ctrl120>(&b).expect("1.2.0 reads 1.3's caps");
        assert_eq!(o.display.unwrap().width, 2880);
        assert!(o.stream_resize && o.touch && o.files && o.audio);
        // a 1.3 sender's caps (encoders: the software one is a codec entry 1.2.0 already knew: hardware false)
        let sender = PeerCaps {
            codecs: vec![CodecSupport { codec: Codec::H264, hardware: false, max_width: 1920, max_height: 1080, name: "Microsoft H.264 (yazılım, işlemcide)".into() }],
            ..Default::default()
        };
        let Ctrl120::Caps(o) = serde_json::from_slice::<Ctrl120>(&Ctrl::Caps(sender).to_bytes()).unwrap();
        assert!(!o.codecs[0].hardware && o.codecs[0].codec == Codec::H264);
        // the video packets are unchanged: a shard of today parses with 1.2.0's layout (34-byte header)
        let mut w = Writer::new();
        shard().write(&mut w);
        assert_eq!(w.len(), SHARD_HDR);
        assert_eq!(SHARD_HDR, 34);
    }

    #[test]
    fn file_messages_roundtrip_and_chunks_are_binary() {
        let offer = FileOffer {
            id: 7,
            entries: vec![
                FileEntry { path: "Tatil".into(), size: 0, dir: true },
                FileEntry { path: "Tatil/foto 1.jpg".into(), size: 123, dir: false },
                FileEntry { path: "rapor ğüş.pdf".into(), size: 5, dir: false },
            ],
            total: 128,
        };
        for m in [
            Ctrl::FileOffer(offer),
            Ctrl::FileAnswer { id: 7, accept: false, reason: "fileErrBusy".into() },
            Ctrl::FileEnd { id: 7, index: 1, sha256: "ab".repeat(32) },
            Ctrl::FileAck { id: 7, bytes: 1 << 40 },
            Ctrl::FileCancel { id: 7, reason: "fileErrCancelled".into() },
            Ctrl::FileDone { id: 7 },
        ] {
            let b = m.to_bytes();
            assert_eq!(b[0], b'{');
            assert_eq!(Ctrl::from_bytes(&b).unwrap(), m);
            assert!(m.is_file());
        }
        // a chunk is 17 bytes of header and the data itself (no JSON, no base64)
        let data: Vec<u8> = (0..65536u32).map(|i| (i * 7) as u8).collect();
        let m = Ctrl::FileData { id: 0xA1B2_C3D4, index: 3, offset: (5u64 << 32) + 9, data: data.clone() };
        let b = m.to_bytes();
        assert_eq!(b.len(), 17 + data.len());
        assert_eq!(b[0], FILE_DATA_TAG);
        assert_eq!(Ctrl::from_bytes(&b).unwrap(), m);
        assert!(m.is_file() && !Ctrl::Pause.is_file());
        assert!(Ctrl::from_bytes(&b[..10]).is_err(), "a cut header");
        let empty = Ctrl::FileData { id: 1, index: 0, offset: 0, data: vec![] };
        assert_eq!(Ctrl::from_bytes(&empty.to_bytes()).unwrap(), empty);
        // an older peer reading a file message fails to parse it: that is why they only go when its caps say `files`
        assert!(serde_json::from_slice::<serde_json::Value>(&b).is_err());
        // a chunk always fits a control frame
        assert!(Ctrl::FileData { id: 1, index: 0, offset: 0, data: vec![0; 256 * 1024] }.to_bytes().len() < MAX_CTRL_FRAME);
    }
}
