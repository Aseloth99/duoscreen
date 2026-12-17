//! Frames <-> shards.
//!
//! **Sender** ([`packetize`], [`RetxBuffer`]): an encoded frame is cut into [`SHARD_LEN`]-byte data shards, grouped
//! into FEC blocks of at most [`MAX_BLOCK_DATA`] shards, and each block gets parity shards for the current ratio.
//! The plaintext packets of the last frames are kept so NACKed shards can be sent again.
//!
//! **Receiver** ([`Assembler`]): collects shards per frame, rebuilds lost data with the parity as soon as a block
//! has enough shards, asks for what is still missing once the frame's packets stopped arriving (NACK, at most twice
//! per shard), and delivers frames strictly in order (the decoder needs every reference). A frame that is still
//! incomplete at its deadline is given up: the stream then waits for a keyframe and asks the sender for one. A
//! complete keyframe ends any wait immediately (earlier frames are no longer needed).
use crate::lang::t;
use std::collections::BTreeMap;

use crate::fec;
use crate::proto::{
    Codec, NackItem, ShardHeader, F_KEY, F_PARITY, F_RETX, KEYREQ_LOST, KEYREQ_START, NACK_WHOLE_FRAME, SHARD_LEN,
};
use crate::wire::Writer;
use crate::Micros;

pub const MAX_BLOCK_DATA: usize = 48;
pub const MAX_FRAME_BYTES: usize = 16 << 20;
/// An incomplete frame is given up at the latest this long after its first shard.
pub const HARD_DEADLINE_US: Micros = 1_000_000;

/// Data shards per block for `n` shards: as even as possible.
pub fn block_layout(n: usize) -> Vec<usize> {
    if n == 0 {
        return vec![];
    }
    let blocks = n.div_ceil(MAX_BLOCK_DATA);
    (0..blocks).map(|b| n / blocks + usize::from(b < n % blocks)).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMeta {
    pub frame_id: u32,
    pub key: bool,
    pub codec: Codec,
    pub t_cap: Micros,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone)]
pub struct PacketOut {
    pub block: u8,
    pub idx: u8,
    /// Plaintext (header + shard), ready to be sealed.
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub enum PacketizeError {
    Empty,
    TooBig(usize),
    Fec(fec::FecError),
}

impl std::fmt::Display for PacketizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacketizeError::Empty => f.write_str(t("boş kare", "empty frame")),
            PacketizeError::TooBig(n) => f.write_str(&crate::tf!("kare çok büyük ({n} bayt)", "frame too big ({n} bytes)")),
            PacketizeError::Fec(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PacketizeError {}

/// All packets of one frame in send order (each block: data, then parity).
pub fn packetize(meta: &FrameMeta, data: &[u8], fec_ratio: f32) -> Result<Vec<PacketOut>, PacketizeError> {
    if data.is_empty() {
        return Err(PacketizeError::Empty);
    }
    if data.len() > MAX_FRAME_BYTES {
        return Err(PacketizeError::TooBig(data.len()));
    }
    let n = data.len().div_ceil(SHARD_LEN);
    let layout = block_layout(n);
    let mut out = Vec::with_capacity(n + n / 4 + 1);
    let mut first = 0usize;
    for (b, &k) in layout.iter().enumerate() {
        let m = fec::parity_count(k, fec_ratio);
        let shard = |j: usize| -> Vec<u8> {
            let a = (first + j) * SHARD_LEN;
            let e = (a + SHARD_LEN).min(data.len());
            let mut s = data[a..e].to_vec();
            s.resize(SHARD_LEN, 0);
            s
        };
        let shards: Vec<Vec<u8>> = (0..k).map(shard).collect();
        let parity = if m > 0 {
            let refs: Vec<&[u8]> = shards.iter().map(|s| s.as_slice()).collect();
            fec::encode(&refs, m).map_err(PacketizeError::Fec)?
        } else {
            vec![]
        };
        for (idx, (payload, is_parity)) in
            shards.into_iter().map(|s| (s, false)).chain(parity.into_iter().map(|p| (p, true))).enumerate()
        {
            let h = ShardHeader {
                flags: if meta.key { F_KEY } else { 0 } | if is_parity { F_PARITY } else { 0 },
                codec: meta.codec.code(),
                frame_id: meta.frame_id,
                frame_len: data.len() as u32,
                t_cap: meta.t_cap,
                width: meta.width,
                height: meta.height,
                shard_len: SHARD_LEN as u16,
                data_shards: n as u16,
                block: b as u8,
                blocks: layout.len() as u8,
                k: k as u8,
                m: m as u8,
                idx: idx as u8,
            };
            let mut w = Writer::with_capacity(crate::proto::SHARD_HDR + SHARD_LEN);
            h.write(&mut w);
            w.bytes(&payload);
            out.push(PacketOut { block: b as u8, idx: idx as u8, bytes: w.into_vec() });
        }
        first += k;
    }
    Ok(out)
}

/// The sender's copy of recent frames for retransmission. Bounded by frame count and bytes.
pub struct RetxBuffer {
    frames: std::collections::VecDeque<(u32, Vec<PacketOut>, usize)>,
    bytes: usize,
    max_frames: usize,
    max_bytes: usize,
}

impl RetxBuffer {
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        RetxBuffer { frames: Default::default(), bytes: 0, max_frames, max_bytes }
    }

    pub fn push(&mut self, frame_id: u32, packets: Vec<PacketOut>) {
        let size: usize = packets.iter().map(|p| p.bytes.len()).sum();
        self.frames.push_back((frame_id, packets, size));
        self.bytes += size;
        while self.frames.len() > self.max_frames || (self.bytes > self.max_bytes && self.frames.len() > 1) {
            if let Some((_, _, s)) = self.frames.pop_front() {
                self.bytes -= s;
            }
        }
    }

    fn frame(&self, frame_id: u32) -> Option<&Vec<PacketOut>> {
        self.frames.iter().find(|(id, _, _)| *id == frame_id).map(|(_, p, _)| p)
    }

    /// Copies of the requested packets with the RETX flag set. `idx == NACK_WHOLE_FRAME` = all data shards.
    pub fn lookup(&self, item: &NackItem) -> Vec<Vec<u8>> {
        let Some(pk) = self.frame(item.frame_id) else { return vec![] };
        let mark = |p: &PacketOut| {
            let mut v = p.bytes.clone();
            v[1] |= F_RETX;
            v
        };
        if item.idx == NACK_WHOLE_FRAME {
            return pk.iter().filter(|p| p.bytes[1] & F_PARITY == 0).map(mark).collect();
        }
        pk.iter().filter(|p| p.block == item.block && p.idx == item.idx).map(mark).collect()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

// ------------------------------------------------------------------------------------------------ receiver

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblerConfig {
    /// Ask for lost shards again (off = FEC only).
    pub nack: bool,
    /// Quiet time after the last shard of a frame before its gaps count as lost (pacing gaps are shorter).
    pub reorder_us: Micros,
    pub max_nacks_per_shard: u8,
    /// A frame is given up when nothing new arrived for it for clamp(3 x RTT + 8 ms, min, max).
    pub min_deadline_us: Micros,
    pub max_deadline_us: Micros,
    /// Frames tracked at most (memory bound).
    pub max_frames: usize,
}

impl Default for AssemblerConfig {
    fn default() -> Self {
        AssemblerConfig {
            nack: true,
            reorder_us: 2_000,
            max_nacks_per_shard: 3,
            min_deadline_us: 25_000,
            max_deadline_us: 150_000,
            max_frames: 96,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assembled {
    pub frame_id: u32,
    pub key: bool,
    pub codec: Option<Codec>,
    pub t_cap: Micros,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
    pub first_us: Micros,
    pub done_us: Micros,
    pub fec_used: bool,
    pub retx_used: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Frame(Assembled),
    Nack(Vec<NackItem>),
    KeyRequest { frame_id: u32, reason: u8 },
    Lost(u32),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AssemblerStats {
    pub frames_done: u64,
    pub frames_fec: u64,
    pub frames_retx: u64,
    pub frames_lost: u64,
    /// Complete frames thrown away while waiting for a keyframe (they reference a lost frame).
    pub frames_skipped: u64,
    pub shards: u64,
    pub duplicates: u64,
    pub nacked: u64,
    pub key_requests: u64,
}

struct Block {
    k: usize,
    m: usize,
    shards: Vec<Option<Vec<u8>>>,
    have: usize,
    done: bool,
    nacks: Vec<(u8, Micros)>,
}

struct Partial {
    hdr: Option<ShardHeader>,
    blocks: Vec<Option<Block>>,
    blocks_done: usize,
    data: Vec<u8>,
    first_us: Micros,
    last_us: Micros,
    fec_used: bool,
    retx_used: bool,
    whole_nacks: (u8, Micros),
    /// Per block nothing of which arrived: NACK count and time (each lost block is asked for on its own).
    block_nacks: Vec<(u8, Micros)>,
    complete: bool,
}

impl Partial {
    fn placeholder(now: Micros) -> Partial {
        Partial {
            hdr: None,
            blocks: vec![],
            blocks_done: 0,
            data: vec![],
            first_us: now,
            last_us: now,
            fec_used: false,
            retx_used: false,
            whole_nacks: (0, 0),
            block_nacks: vec![],
            complete: false,
        }
    }
}

pub struct Assembler {
    cfg: AssemblerConfig,
    frames: BTreeMap<u32, Partial>,
    /// Next frame to deliver; None until the first keyframe.
    next: Option<u32>,
    highest: Option<u32>,
    waiting_key: bool,
    last_keyreq_us: Micros,
    started_us: Option<Micros>,
    pub stats: AssemblerStats,
}

impl Assembler {
    pub fn new(cfg: AssemblerConfig) -> Self {
        Assembler {
            cfg,
            frames: BTreeMap::new(),
            next: None,
            highest: None,
            waiting_key: true,
            last_keyreq_us: 0,
            started_us: None,
            stats: AssemblerStats::default(),
        }
    }

    pub fn waiting_for_keyframe(&self) -> bool {
        self.waiting_key
    }

    /// Next frame id to deliver (None before the first keyframe).
    pub fn next_frame(&self) -> Option<u32> {
        self.next
    }

    fn deadline(&self, rtt_us: Micros) -> Micros {
        (3 * rtt_us + 8_000).clamp(self.cfg.min_deadline_us, self.cfg.max_deadline_us)
    }

    /// One shard arrived. Returns frames that became deliverable (in order).
    pub fn on_shard(&mut self, h: &ShardHeader, payload: &[u8], now: Micros) -> Vec<Event> {
        self.stats.shards += 1;
        self.started_us.get_or_insert(now);
        if self.next.is_some_and(|n| h.frame_id < n) {
            self.stats.duplicates += 1;
            return vec![];
        }
        if h.frame_len as usize > MAX_FRAME_BYTES || payload.len() != h.shard_len as usize {
            return vec![];
        }
        let layout = block_layout(h.data_shards as usize);
        if layout.len() != h.blocks as usize || layout[h.block as usize] != h.k as usize {
            return vec![];
        }
        // frames that should exist between the highest seen and this one: placeholders, so a fully lost frame
        // is noticed (and asked for) instead of silently waited on
        if let Some(hi) = self.highest {
            if h.frame_id > hi + 1 {
                let gap = (h.frame_id - hi - 1).min(64);
                for id in h.frame_id - gap..h.frame_id {
                    self.frames.entry(id).or_insert_with(|| Partial::placeholder(now));
                }
            }
        }
        self.highest = Some(self.highest.map_or(h.frame_id, |hi| hi.max(h.frame_id)));
        let p = self.frames.entry(h.frame_id).or_insert_with(|| Partial::placeholder(now));
        if p.complete {
            self.stats.duplicates += 1;
            return self.drain(now, None);
        }
        match &p.hdr {
            None => {
                p.hdr = Some(*h);
                p.blocks = (0..h.blocks).map(|_| None).collect();
                p.block_nacks = vec![(0, 0); h.blocks as usize];
                p.data = vec![0u8; h.data_shards as usize * h.shard_len as usize];
                p.first_us = p.first_us.min(now);
            }
            Some(f) => {
                if f.frame_len != h.frame_len || f.data_shards != h.data_shards || f.shard_len != h.shard_len {
                    return vec![];
                }
            }
        }
        p.last_us = now;
        if h.flags & F_RETX != 0 {
            p.retx_used = true;
        }
        let b = p.blocks[h.block as usize].get_or_insert_with(|| Block {
            k: h.k as usize,
            m: h.m as usize,
            shards: vec![None; h.k as usize + h.m as usize],
            have: 0,
            done: false,
            nacks: vec![(0, 0); h.k as usize + h.m as usize],
        });
        if b.done {
            self.stats.duplicates += 1;
            return vec![];
        }
        if b.m != h.m as usize || h.idx as usize >= b.shards.len() {
            return vec![];
        }
        if b.shards[h.idx as usize].is_some() {
            self.stats.duplicates += 1;
            return vec![];
        }
        b.shards[h.idx as usize] = Some(payload.to_vec());
        b.have += 1;
        if b.have >= b.k {
            let used_fec = (0..b.k).any(|j| b.shards[j].is_none());
            if fec::reconstruct(&mut b.shards, b.k).is_ok() {
                let start: usize = layout[..h.block as usize].iter().sum();
                let sl = h.shard_len as usize;
                for j in 0..b.k {
                    if let Some(s) = &b.shards[j] {
                        let a = (start + j) * sl;
                        p.data[a..a + sl].copy_from_slice(s);
                    }
                }
                b.done = true;
                b.shards = vec![];
                p.blocks_done += 1;
                p.fec_used |= used_fec;
                if p.blocks_done == p.blocks.len() {
                    p.complete = true;
                    p.data.truncate(h.frame_len as usize);
                }
            }
        }
        self.drain(now, None)
    }

    /// Timers: NACKs for gaps, deadlines, keyframe requests. Call every few milliseconds.
    pub fn poll(&mut self, now: Micros, rtt_us: Micros) -> Vec<Event> {
        let mut ev = self.drain(now, Some(rtt_us));
        let nack_gap = (rtt_us + rtt_us / 2).max(4_000);
        let mut items = vec![];
        if self.cfg.nack {
            let reorder = self.cfg.reorder_us;
            let later_seen = self.highest;
            let from = self.next.unwrap_or(0);
            for (&id, p) in self.frames.range_mut(from..) {
                if p.complete {
                    continue;
                }
                let quiet = now.saturating_sub(p.last_us) >= reorder
                    || (later_seen.is_some_and(|hi| hi > id) && now.saturating_sub(p.last_us) >= reorder / 4);
                if !quiet {
                    continue;
                }
                let Some(h) = p.hdr else {
                    // nothing of this frame arrived: ask for all of it
                    let (count, at) = p.whole_nacks;
                    if count < self.cfg.max_nacks_per_shard && (count == 0 || now.saturating_sub(at) >= nack_gap) {
                        items.push(NackItem { frame_id: id, block: 0, idx: NACK_WHOLE_FRAME });
                        p.whole_nacks = (count + 1, now);
                    }
                    continue;
                };
                let layout = block_layout(h.data_shards as usize);
                for (bi, blk) in p.blocks.iter_mut().enumerate() {
                    match blk {
                        None => {
                            // a whole block lost: its data shards. Each lost block has its own count (with one per
                            // frame, a second lost block was never asked for); one that does not fit into this NACK
                            // waits for the next poll instead of being counted without being sent
                            let (count, at) = p.block_nacks[bi];
                            if count < self.cfg.max_nacks_per_shard
                                && (count == 0 || now.saturating_sub(at) >= nack_gap)
                                && items.len() + layout[bi] <= crate::proto::NACK_MAX_ITEMS
                            {
                                for j in 0..layout[bi] {
                                    items.push(NackItem { frame_id: id, block: bi as u8, idx: j as u8 });
                                }
                                p.block_nacks[bi] = (count + 1, now);
                            }
                        }
                        Some(b) if !b.done => {
                            let mut need = b.k - b.have;
                            // data shards first (no FEC needed for them), then parity
                            for i in 0..b.k + b.m {
                                if need == 0 {
                                    break;
                                }
                                if b.shards[i].is_some() {
                                    continue;
                                }
                                let (count, at) = b.nacks[i];
                                if count >= self.cfg.max_nacks_per_shard {
                                    continue;
                                }
                                if count > 0 && now.saturating_sub(at) < nack_gap {
                                    need -= 1;
                                    continue;
                                }
                                items.push(NackItem { frame_id: id, block: bi as u8, idx: i as u8 });
                                b.nacks[i] = (count + 1, now);
                                need -= 1;
                            }
                        }
                        _ => {}
                    }
                }
                if items.len() >= crate::proto::NACK_MAX_ITEMS {
                    break;
                }
            }
        }
        if !items.is_empty() {
            items.truncate(crate::proto::NACK_MAX_ITEMS);
            self.stats.nacked += items.len() as u64;
            ev.push(Event::Nack(items));
        }
        // keyframe requests: while waiting (after a loss, or at the start when nothing decodable came)
        let interval = (2 * rtt_us).max(60_000);
        // at the very start the sender's first frame is a keyframe anyway: only ask if none came within 200 ms
        let may_ask = self.next.is_some() || self.started_us.is_some_and(|s| now.saturating_sub(s) >= 200_000);
        if self.waiting_key && may_ask && now.saturating_sub(self.last_keyreq_us) >= interval {
            self.last_keyreq_us = now;
            self.stats.key_requests += 1;
            let reason = if self.next.is_none() { KEYREQ_START } else { KEYREQ_LOST };
            ev.push(Event::KeyRequest { frame_id: self.next.unwrap_or(0).saturating_sub(1), reason });
        }
        ev
    }

    /// Delivers what can be delivered in order; with `rtt` also gives up frames past their deadline.
    fn drain(&mut self, now: Micros, rtt: Option<Micros>) -> Vec<Event> {
        let mut ev = vec![];
        // a complete keyframe ahead of the next frame makes everything before it unnecessary
        let key_ahead = self
            .frames
            .iter()
            .filter(|(id, p)| p.complete && p.hdr.is_some_and(|h| h.is_key()) && self.next.is_none_or(|n| **id >= n))
            .map(|(id, _)| *id)
            .next_back();
        if let Some(k) = key_ahead {
            let n = self.next.unwrap_or(k);
            if k > n || self.next.is_none() {
                let skipped: Vec<u32> = self.frames.range(..k).map(|(id, _)| *id).collect();
                for id in skipped {
                    if let Some(p) = self.frames.remove(&id) {
                        if self.next.is_some_and(|n| id >= n) {
                            if p.complete {
                                self.stats.frames_skipped += 1;
                            } else {
                                self.stats.frames_lost += 1;
                                ev.push(Event::Lost(id));
                            }
                        }
                    }
                }
                self.next = Some(k);
            }
        }
        let Some(mut n) = self.next else {
            // no keyframe delivered yet. While keyframes keep failing the memory bound must hold here too, and frames
            // before the first one that may still be a keyframe (one being assembled, or one nothing of which came)
            // can never be decoded: dropped, so they are neither kept nor scanned and asked for on every poll
            self.forget_oldest();
            let first = self.frames.iter().find(|(_, p)| p.hdr.is_none_or(|h| h.is_key())).map(|(id, _)| *id);
            self.frames.retain(|&id, _| first.is_some_and(|k| id >= k));
            return ev;
        };
        loop {
            let ready = match self.frames.get(&n) {
                Some(p) if p.complete => true,
                Some(p) => {
                    // incomplete: give it up only when nothing new came for a deadline (a big keyframe is paced
                    // over tens of milliseconds and must not be cut off while it is still arriving), and at the
                    // latest a second after its first shard
                    let Some(rtt) = rtt else { break };
                    if now.saturating_sub(p.last_us) < self.deadline(rtt) && now.saturating_sub(p.first_us) < HARD_DEADLINE_US {
                        break;
                    }
                    false
                }
                None => {
                    // never seen: only a gap if something later exists
                    if self.highest.is_none_or(|hi| hi <= n) {
                        break;
                    }
                    if rtt.is_none() {
                        break;
                    }
                    false
                }
            };
            let p = self.frames.remove(&n);
            if ready {
                let p = p.unwrap_or_else(|| Partial::placeholder(now));
                let h = p.hdr.unwrap_or_default();
                if self.waiting_key && !h.is_key() {
                    self.stats.frames_skipped += 1;
                } else {
                    self.waiting_key = false;
                    self.stats.frames_done += 1;
                    self.stats.frames_fec += p.fec_used as u64;
                    self.stats.frames_retx += p.retx_used as u64;
                    ev.push(Event::Frame(Assembled {
                        frame_id: n,
                        key: h.is_key(),
                        codec: Codec::from_code(h.codec),
                        t_cap: h.t_cap,
                        width: h.width,
                        height: h.height,
                        data: p.data,
                        first_us: p.first_us,
                        done_us: now,
                        fec_used: p.fec_used,
                        retx_used: p.retx_used,
                    }));
                }
            } else {
                self.stats.frames_lost += 1;
                ev.push(Event::Lost(n));
                if !self.waiting_key {
                    // first loss of a run: ask right away
                    self.last_keyreq_us = 0;
                }
                self.waiting_key = true;
            }
            n += 1;
            self.next = Some(n);
        }
        self.forget_oldest();
        ev
    }

    /// Memory bound: forgets the oldest frames beyond the limit.
    fn forget_oldest(&mut self) {
        while self.frames.len() > self.cfg.max_frames {
            if let Some((&id, _)) = self.frames.iter().next() {
                self.frames.remove(&id);
                if self.next.is_some_and(|n| id >= n) {
                    self.stats.frames_lost += 1;
                    self.waiting_key = true;
                    self.next = Some(id + 1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Media;

    fn meta(id: u32, key: bool) -> FrameMeta {
        FrameMeta { frame_id: id, key, codec: Codec::H264, t_cap: 1000 + id as u64, width: 1920, height: 1080 }
    }

    fn frame_bytes(id: u32, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u32 * 31 + id * 7) as u8).collect()
    }

    fn feed(a: &mut Assembler, pkts: &[Vec<u8>], now: Micros) -> Vec<Event> {
        let mut ev = vec![];
        for p in pkts {
            if let Media::Shard(h, pl) = Media::parse(p).unwrap() {
                ev.extend(a.on_shard(&h, pl, now));
            }
        }
        ev
    }

    fn frames(ev: &[Event]) -> Vec<u32> {
        ev.iter().filter_map(|e| if let Event::Frame(f) = e { Some(f.frame_id) } else { None }).collect()
    }

    fn bytes_of(p: &[PacketOut]) -> Vec<Vec<u8>> {
        p.iter().map(|x| x.bytes.clone()).collect()
    }

    #[test]
    fn layout_is_even_and_bounded() {
        assert_eq!(block_layout(0), Vec::<usize>::new());
        assert_eq!(block_layout(1), vec![1]);
        assert_eq!(block_layout(48), vec![48]);
        assert_eq!(block_layout(49), vec![25, 24]);
        let l = block_layout(1000);
        assert_eq!(l.iter().sum::<usize>(), 1000);
        assert!(l.iter().all(|&k| k <= MAX_BLOCK_DATA));
        assert!(l.iter().max().unwrap() - l.iter().min().unwrap() <= 1);
    }

    #[test]
    fn packet_count_follows_fec_ratio() {
        let data = frame_bytes(1, 40 * SHARD_LEN);
        assert_eq!(packetize(&meta(1, true), &data, 0.0).unwrap().len(), 40);
        assert_eq!(packetize(&meta(1, true), &data, 0.2).unwrap().len(), 48);
        let tiny = packetize(&meta(1, false), &[1, 2, 3], 0.1).unwrap();
        assert_eq!(tiny.len(), 2, "1 data + 1 parity");
        assert!(packetize(&meta(1, false), &[], 0.1).is_err());
        assert!(matches!(packetize(&meta(1, false), &vec![0; MAX_FRAME_BYTES + 1], 0.0), Err(PacketizeError::TooBig(_))));
    }

    #[test]
    fn clean_frames_arrive_in_order_and_intact() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let mut got = vec![];
        for id in 0..5u32 {
            let len = 500 + id as usize * 3000;
            let data = frame_bytes(id, len);
            let pk = packetize(&meta(id, id == 0), &data, 0.1).unwrap();
            for e in feed(&mut a, &bytes_of(&pk), id as u64 * 16_000) {
                if let Event::Frame(f) = e {
                    assert_eq!(f.data, data, "frame {id}");
                    assert!(!f.fec_used);
                    got.push(f.frame_id);
                }
            }
        }
        assert_eq!(got, vec![0, 1, 2, 3, 4]);
        assert_eq!(a.stats.frames_done, 5);
    }

    /// A big keyframe paced over 60 ms (longer than the 25 ms deadline) is not given up while it keeps
    /// arriving; a frame that stops arriving is.
    #[test]
    fn a_slowly_paced_frame_is_not_cut_off() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let data = frame_bytes(1, 300 * SHARD_LEN);
        let pk = bytes_of(&packetize(&meta(1, true), &data, 0.0).unwrap());
        let mut got = vec![];
        for (i, p) in pk.iter().enumerate() {
            let now = i as u64 * 200; // 300 packets over 60 ms
            let mut ev = feed(&mut a, std::slice::from_ref(p), now);
            ev.extend(a.poll(now, 100));
            assert!(!ev.iter().any(|e| matches!(e, Event::Lost(_))), "cut off at packet {i}");
            got.extend(frames(&ev));
        }
        assert_eq!(got, vec![1]);
        // frame 2 stops after half of it: lost once nothing came for the deadline
        let pk2 = bytes_of(&packetize(&meta(2, false), &frame_bytes(2, 40 * SHARD_LEN), 0.0).unwrap());
        let t0 = 100_000;
        feed(&mut a, &pk2[..20], t0);
        assert!(!a.poll(t0 + 20_000, 100).iter().any(|e| matches!(e, Event::Lost(_))));
        assert!(a.poll(t0 + 30_000, 100).iter().any(|e| matches!(e, Event::Lost(2))));
    }

    #[test]
    fn nothing_before_the_first_keyframe_is_delivered() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let p = packetize(&meta(3, false), &frame_bytes(3, 2000), 0.0).unwrap();
        assert!(frames(&feed(&mut a, &bytes_of(&p), 0)).is_empty());
        // after 200 ms the receiver asks for a keyframe
        let ev = a.poll(250_000, 5_000);
        assert!(ev.iter().any(|e| matches!(e, Event::KeyRequest { reason: KEYREQ_START, .. })), "{ev:?}");
        let k = packetize(&meta(4, true), &frame_bytes(4, 2000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&k), 260_000)), vec![4]);
        let n = packetize(&meta(5, false), &frame_bytes(5, 2000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&n), 270_000)), vec![5]);
    }

    /// Keyframes keep failing: the P-frames (and the placeholders of frames lost entirely) that come meanwhile must
    /// not pile up, and the keyframe that finally arrives is still delivered.
    #[test]
    fn frames_before_the_first_keyframe_stay_bounded() {
        let cfg = AssemblerConfig::default();
        let max = cfg.max_frames;
        let mut a = Assembler::new(cfg);
        let mut now = 0;
        for id in 0..500u32 {
            now += 16_000;
            // every third frame is lost entirely
            if id % 3 != 2 {
                let p = packetize(&meta(id, false), &frame_bytes(id, 3000), 0.0).unwrap();
                assert!(frames(&feed(&mut a, &bytes_of(&p), now)).is_empty());
            }
            assert!(frames(&a.poll(now + 3_000, 5_000)).is_empty());
            if id < 2 {
                // nothing before them may be a keyframe: P-frames are not kept at all
                assert_eq!(a.frames.len(), 0, "frame {id}");
            }
            assert!(a.frames.len() <= max, "frame {id}: {} frames tracked", a.frames.len());
        }
        now += 16_000;
        let k = packetize(&meta(500, true), &frame_bytes(500, 3000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&k), now)), vec![500]);
        let n = packetize(&meta(501, false), &frame_bytes(501, 3000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&n), now + 16_000)), vec![501]);
        assert_eq!(a.stats.frames_lost, 0, "frames before the first keyframe are not counted as lost");
    }

    /// The first keyframe misses a shard: the P-frames that come while it is asked for again reference it, so they
    /// are kept (not dropped as undecodable) and delivered once it is complete.
    #[test]
    fn frames_after_a_first_keyframe_still_arriving_are_kept() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let mut retx = RetxBuffer::new(64, 8 << 20);
        let p0 = packetize(&meta(0, true), &frame_bytes(0, 5 * SHARD_LEN), 0.0).unwrap();
        retx.push(0, p0.clone());
        let mut first = bytes_of(&p0);
        first.remove(3);
        assert!(frames(&feed(&mut a, &first, 0)).is_empty());
        for id in 1..3u32 {
            let p = packetize(&meta(id, false), &frame_bytes(id, 3000), 0.0).unwrap();
            assert!(frames(&feed(&mut a, &bytes_of(&p), id as u64 * 1_000)).is_empty());
        }
        let ev = a.poll(5_000, 5_000);
        let items = ev.iter().find_map(|e| if let Event::Nack(i) = e { Some(i.clone()) } else { None }).unwrap();
        assert_eq!(items, vec![NackItem { frame_id: 0, block: 0, idx: 3 }]);
        let again: Vec<Vec<u8>> = items.iter().flat_map(|i| retx.lookup(i)).collect();
        assert_eq!(frames(&feed(&mut a, &again, 8_000)), vec![0, 1, 2]);
    }

    /// Two whole blocks of one frame lost: both are asked for in the first round, each at most 3 times.
    #[test]
    fn every_lost_block_is_asked_for() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let p0 = packetize(&meta(0, true), &frame_bytes(0, 1000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&p0), 0)), vec![0]);
        assert_eq!(block_layout(120), vec![40, 40, 40]);
        let p1 = packetize(&meta(1, false), &frame_bytes(1, 120 * SHARD_LEN), 0.0).unwrap();
        let block0: Vec<Vec<u8>> = p1.iter().filter(|p| p.block == 0).map(|p| p.bytes.clone()).collect();
        assert!(frames(&feed(&mut a, &block0, 1_000)).is_empty());
        let nacks = |ev: &[Event]| -> Vec<NackItem> {
            ev.iter().filter_map(|e| if let Event::Nack(i) = e { Some(i.clone()) } else { None }).flatten().collect()
        };
        let whole = |b: u8| -> Vec<NackItem> { (0..40).map(|j| NackItem { frame_id: 1, block: b, idx: j }).collect() };
        // rtt 1 ms: NACK gap 4 ms, deadline 25 ms after the last shard
        let first = nacks(&a.poll(3_000, 1_000));
        assert_eq!(first.iter().filter(|i| i.block == 0).count(), 0);
        for b in 1..3u8 {
            assert!(whole(b).iter().all(|w| first.contains(w)), "block {b} in the first round: {first:?}");
        }
        let mut rounds = [0u32; 3];
        rounds[1] = 1;
        rounds[2] = 1;
        for t in (4_000..25_000).step_by(1_000) {
            let items = nacks(&a.poll(t, 1_000));
            for b in 1..3u8 {
                let got: Vec<NackItem> = items.iter().filter(|i| i.block == b).copied().collect();
                if !got.is_empty() {
                    assert_eq!(got, whole(b), "block {b} at {t}");
                    rounds[b as usize] += 1;
                }
            }
        }
        assert_eq!(rounds, [0, 3, 3], "requests per block");
    }

    #[test]
    fn fec_repairs_losses_without_asking() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let data = frame_bytes(0, 30 * SHARD_LEN - 17);
        let pk = bytes_of(&packetize(&meta(0, true), &data, 0.2).unwrap());
        // drop 6 of 36 (= the parity count): still complete
        let kept: Vec<Vec<u8>> = pk.iter().enumerate().filter(|(i, _)| ![0, 3, 7, 11, 20, 29].contains(i)).map(|(_, p)| p.clone()).collect();
        let ev = feed(&mut a, &kept, 0);
        match &ev[..] {
            [Event::Frame(f)] => {
                assert_eq!(f.data, data);
                assert!(f.fec_used);
            }
            e => panic!("{e:?}"),
        }
        assert!(a.poll(10_000, 5_000).is_empty(), "no NACK needed");
        assert_eq!(a.stats.frames_fec, 1);
    }

    #[test]
    fn nack_then_retransmission_completes_the_frame() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let mut retx = RetxBuffer::new(64, 8 << 20);
        let d0 = frame_bytes(0, 5 * SHARD_LEN);
        let p0 = packetize(&meta(0, true), &d0, 0.0).unwrap();
        retx.push(0, p0.clone());
        let mut lost = bytes_of(&p0);
        lost.remove(2);
        assert!(frames(&feed(&mut a, &lost, 0)).is_empty());
        // too early: the frame may still be arriving
        assert!(a.poll(500, 5_000).iter().all(|e| !matches!(e, Event::Nack(_))));
        let ev = a.poll(3_000, 5_000);
        let items = ev
            .iter()
            .find_map(|e| if let Event::Nack(i) = e { Some(i.clone()) } else { None })
            .expect("a NACK after the quiet time");
        assert_eq!(items, vec![NackItem { frame_id: 0, block: 0, idx: 2 }]);
        // not asked again right away
        assert!(a.poll(4_000, 5_000).iter().all(|e| !matches!(e, Event::Nack(_))));
        let again: Vec<Vec<u8>> = items.iter().flat_map(|i| retx.lookup(i)).collect();
        assert_eq!(again.len(), 1);
        let ev = feed(&mut a, &again, 9_000);
        match &ev[..] {
            [Event::Frame(f)] => {
                assert_eq!(f.data, d0);
                assert!(f.retx_used && !f.fec_used);
            }
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn a_frame_lost_entirely_is_asked_for_whole() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let mut retx = RetxBuffer::new(64, 8 << 20);
        for id in 0..3u32 {
            let p = packetize(&meta(id, id == 0), &frame_bytes(id, 3000), 0.0).unwrap();
            retx.push(id, p.clone());
            if id != 1 {
                feed(&mut a, &bytes_of(&p), id as u64 * 16_000);
            }
        }
        let ev = a.poll(40_000, 5_000);
        let items = ev.iter().find_map(|e| if let Event::Nack(i) = e { Some(i.clone()) } else { None }).unwrap();
        assert_eq!(items, vec![NackItem { frame_id: 1, block: 0, idx: NACK_WHOLE_FRAME }]);
        let again: Vec<Vec<u8>> = items.iter().flat_map(|i| retx.lookup(i)).collect();
        assert_eq!(again.len(), 3, "the data shards of frame 1");
        assert_eq!(frames(&feed(&mut a, &again, 41_000)), vec![1, 2]);
    }

    #[test]
    fn unrecoverable_loss_waits_for_a_keyframe() {
        let cfg = AssemblerConfig { nack: false, ..AssemblerConfig::default() };
        let mut a = Assembler::new(cfg);
        let p0 = packetize(&meta(0, true), &frame_bytes(0, 2000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&p0), 0)), vec![0]);
        let mut p1 = bytes_of(&packetize(&meta(1, false), &frame_bytes(1, 3 * SHARD_LEN), 0.0).unwrap());
        p1.remove(1);
        feed(&mut a, &p1, 16_000);
        let p2 = packetize(&meta(2, false), &frame_bytes(2, 2000), 0.0).unwrap();
        assert!(frames(&feed(&mut a, &bytes_of(&p2), 32_000)).is_empty(), "frame 2 waits behind frame 1");
        // deadline of frame 1 = 16 ms + 25 ms
        let ev = a.poll(60_000, 1_000);
        assert!(ev.contains(&Event::Lost(1)), "{ev:?}");
        assert!(ev.iter().any(|e| matches!(e, Event::KeyRequest { reason: KEYREQ_LOST, .. })), "{ev:?}");
        assert!(frames(&ev).is_empty(), "frame 2 references the lost frame: skipped");
        assert!(a.waiting_for_keyframe());
        let p3 = packetize(&meta(3, false), &frame_bytes(3, 2000), 0.0).unwrap();
        assert!(frames(&feed(&mut a, &bytes_of(&p3), 64_000)).is_empty());
        let p4 = packetize(&meta(4, true), &frame_bytes(4, 2000), 0.0).unwrap();
        assert_eq!(frames(&feed(&mut a, &bytes_of(&p4), 70_000)), vec![4]);
        assert!(!a.waiting_for_keyframe());
        assert_eq!(a.stats.frames_lost, 1);
        assert_eq!(a.stats.frames_skipped, 2);
    }

    #[test]
    fn a_keyframe_ends_the_wait_without_the_deadline() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let p0 = packetize(&meta(0, true), &frame_bytes(0, 1000), 0.0).unwrap();
        feed(&mut a, &bytes_of(&p0), 0);
        let mut p1 = bytes_of(&packetize(&meta(1, false), &frame_bytes(1, 3 * SHARD_LEN), 0.0).unwrap());
        p1.pop();
        feed(&mut a, &p1, 1_000);
        let p2 = packetize(&meta(2, true), &frame_bytes(2, 1000), 0.0).unwrap();
        let ev = feed(&mut a, &bytes_of(&p2), 2_000);
        assert_eq!(frames(&ev), vec![2]);
        assert!(ev.contains(&Event::Lost(1)));
    }

    #[test]
    fn duplicates_and_stale_shards_are_ignored() {
        let mut a = Assembler::new(AssemblerConfig::default());
        let p0 = bytes_of(&packetize(&meta(0, true), &frame_bytes(0, 3000), 0.1).unwrap());
        assert_eq!(frames(&feed(&mut a, &p0, 0)), vec![0]);
        assert!(frames(&feed(&mut a, &p0, 1)).is_empty());
        assert!(a.stats.duplicates >= p0.len() as u64);
    }

    #[test]
    fn retx_buffer_is_bounded() {
        let mut r = RetxBuffer::new(4, 1 << 30);
        for id in 0..10 {
            r.push(id, packetize(&meta(id, false), &[1; 100], 0.0).unwrap());
        }
        assert_eq!(r.len(), 4);
        assert!(r.lookup(&NackItem { frame_id: 0, block: 0, idx: 0 }).is_empty());
        assert_eq!(r.lookup(&NackItem { frame_id: 9, block: 0, idx: 0 }).len(), 1);
        let mut r = RetxBuffer::new(100, 5000);
        for id in 0..10 {
            r.push(id, packetize(&meta(id, false), &[1; 2000], 0.0).unwrap());
        }
        assert!(r.len() <= 3, "byte limit: {}", r.len());
        let p = r.lookup(&NackItem { frame_id: 9, block: 0, idx: 1 });
        assert_eq!(p[0][1] & F_RETX, F_RETX);
    }

    #[test]
    fn random_loss_with_fec_and_nack_delivers_everything() {
        // 300 frames, 5 % random loss on first sends and on retransmissions, FEC 10 %
        let mut seed = 99u64;
        let mut rnd = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let mut a = Assembler::new(AssemblerConfig::default());
        let mut retx = RetxBuffer::new(64, 32 << 20);
        let mut now = 0u64;
        let mut delivered = vec![];
        for id in 0..300u32 {
            let len = if id % 60 == 0 { 120_000 } else { 9_000 + (id as usize % 7) * 1000 };
            let p = packetize(&meta(id, id % 60 == 0), &frame_bytes(id, len), 0.1).unwrap();
            retx.push(id, p.clone());
            for pk in p {
                now += 100;
                if rnd() > 0.05 {
                    for e in feed(&mut a, &[pk.bytes], now) {
                        if let Event::Frame(f) = e {
                            delivered.push(f.frame_id);
                        }
                    }
                }
            }
            // a few polls per frame interval; NACKed shards come back after 4 ms
            for _ in 0..4 {
                now += 4_000;
                let ev = a.poll(now, 4_000);
                for e in ev {
                    match e {
                        Event::Frame(f) => delivered.push(f.frame_id),
                        Event::Nack(items) => {
                            for it in items {
                                for pk in retx.lookup(&it) {
                                    if rnd() > 0.05 {
                                        for e in feed(&mut a, &[pk], now + 2_000) {
                                            if let Event::Frame(f) = e {
                                                delivered.push(f.frame_id);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let lost = 300 - delivered.len();
        assert!(lost <= 3, "delivered {} of 300 (lost {lost}), stats {:?}", delivered.len(), a.stats);
        let mut sorted = delivered.clone();
        sorted.sort();
        assert_eq!(sorted, delivered, "always in order");
    }
}
