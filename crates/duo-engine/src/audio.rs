//! "Sesi Diğer Bilgisayarda Çal" in a session: the sender's capture thread and the receiver's player thread.
//!
//! The sender reads what its speakers play (WASAPI loopback; its own speakers keep playing), encodes 10 ms Opus
//! frames and sends each one with a copy of the one before it over the session's encrypted media channel. The
//! receiver puts them in a small jitter buffer whose depth follows the network's jitter and, roughly, the picture's
//! delay (`duo_core::audio::target_ms`), decodes them and plays them on its default output device; a missing frame
//! is made up by the decoder. Tests use a sine instead of the loopback and a memory sink instead of the speakers: no
//! test ever plays a sound.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use duo_core::audio::{frames_for_ms, target_ms, JitterBuffer, JitterStats, Pull, CHANNELS, FRAME_MS, FRAME_SAMPLES, MAX_FRAME_BYTES, SAMPLE_RATE};
use duo_core::proto::Media;
use duo_media::audio::{LoopbackCapture, OpusDecoder, OpusEncoder, Player};
use duo_media::clock::{now_us, PreciseSleeper};

use crate::transport::MediaIo;

/// Where the sender's sound comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum AudioIn {
    /// What this PC's speakers play (WASAPI loopback of the default output device).
    Loopback,
    /// Tests: a stereo sine of this frequency and level (nothing is captured).
    Sine { freq: f64, amp: f32 },
}

/// Where the receiver's sound goes.
#[derive(Clone)]
pub enum AudioOut {
    /// It cannot play (tests that must stay silent, a PC without an output device): its caps say no.
    Off,
    /// The default output device.
    Device,
    /// Tests: kept in memory, never played.
    Memory(Arc<Mutex<AudioTap>>),
}

impl AudioOut {
    pub fn can_play(&self) -> bool {
        match self {
            AudioOut::Off => false,
            AudioOut::Device => duo_media::audio::has_output_device(),
            AudioOut::Memory(_) => true,
        }
    }
}

/// Tests: what the receiver would have played.
#[derive(Debug, Default)]
pub struct AudioTap {
    /// 48 kHz stereo, interleaved (at most [`TAP_MAX_SECONDS`]).
    pub samples: Vec<f32>,
    pub stats: JitterStats,
}

/// The tap keeps at most this much.
pub const TAP_MAX_SECONDS: usize = 30;

/// Shared between a session and its sound thread.
#[derive(Debug, Default)]
pub struct AudioCtl {
    pub stop: AtomicBool,
    /// Sender: the picture is closed over there (Esc): no sound either.
    pub paused: AtomicBool,
    /// Receiver: the picture's delay (capture -> shown) and the network's jitter now, for the buffer's depth.
    pub video_latency_us: AtomicU64,
    pub jitter_us: AtomicU64,
    /// Receiver: the session runs over a cable (shorter buffer).
    pub cable: AtomicBool,
    /// Frames sent (sender) / played from real data (receiver).
    pub frames: AtomicU64,
    /// Receiver: frames made up by the decoder, frames saved by the copy in the next packet, buffer depth (ms).
    pub concealed: AtomicU64,
    pub recovered: AtomicU64,
    pub depth_ms: AtomicU32,
    /// The device could not be opened (or went away and has not come back).
    pub device_error: AtomicBool,
}

/// One packet's frames on their way from the media thread to the player.
pub struct AudioPacket {
    pub seq: u32,
    pub frame: Vec<u8>,
    pub prev: Vec<u8>,
}

// ------------------------------------------------------------------------------------------------ sources and sinks

trait Source {
    /// Appends 48 kHz stereo; returns the capture time of the first sample (µs), None when nothing came.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<Option<u64>>;
}

impl Source for LoopbackCapture {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<Option<u64>> {
        LoopbackCapture::read(self, out)
    }
}

/// A sine made in real time (as fast as a device would deliver it).
struct SineSource {
    freq: f64,
    amp: f32,
    t0: u64,
    made: u64,
}

impl Source for SineSource {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<Option<u64>> {
        let due = (now_us() - self.t0) * SAMPLE_RATE as u64 / 1_000_000;
        if due <= self.made {
            return Ok(None);
        }
        let t = self.t0 + self.made * 1_000_000 / SAMPLE_RATE as u64;
        out.extend(duo_core::audio::sine(self.freq, self.amp, (due - self.made) as usize, self.made));
        self.made = due;
        Ok(Some(t))
    }
}

fn open_source(input: &AudioIn) -> Result<Box<dyn Source>> {
    Ok(match input {
        AudioIn::Loopback => Box::new(LoopbackCapture::open()?),
        AudioIn::Sine { freq, amp } => Box::new(SineSource { freq: *freq, amp: *amp, t0: now_us(), made: 0 }),
    })
}

trait Sink {
    /// Sound waiting to be heard (ms).
    fn queued_ms(&mut self) -> Result<f64>;
    fn write(&mut self, pcm: &[f32]) -> Result<()>;
}

impl Sink for Player {
    fn queued_ms(&mut self) -> Result<f64> {
        Player::queued_ms(self)
    }
    fn write(&mut self, pcm: &[f32]) -> Result<()> {
        Player::write(self, pcm)
    }
}

/// A device that plays in real time and keeps what it got.
struct MemorySink {
    tap: Arc<Mutex<AudioTap>>,
    t0: u64,
    written: u64,
}

impl Sink for MemorySink {
    fn queued_ms(&mut self) -> Result<f64> {
        let played = (now_us() - self.t0) as f64 * SAMPLE_RATE as f64 / 1e6;
        if played > self.written as f64 {
            // ran dry: the clock goes on from now (like a device that played silence)
            self.t0 = now_us() - self.written * 1_000_000 / SAMPLE_RATE as u64;
            return Ok(0.0);
        }
        Ok((self.written as f64 - played) * 1000.0 / SAMPLE_RATE as f64)
    }
    fn write(&mut self, pcm: &[f32]) -> Result<()> {
        self.written += (pcm.len() / CHANNELS) as u64;
        if let Ok(mut t) = self.tap.lock() {
            if t.samples.len() < TAP_MAX_SECONDS * SAMPLE_RATE as usize * CHANNELS {
                t.samples.extend_from_slice(pcm);
            }
        }
        Ok(())
    }
}

fn open_sink(out: &AudioOut) -> Result<Option<Box<dyn Sink>>> {
    Ok(match out {
        AudioOut::Off => None,
        AudioOut::Device => Some(Box::new(Player::open()?)),
        AudioOut::Memory(tap) => Some(Box::new(MemorySink { tap: tap.clone(), t0: now_us(), written: 0 })),
    })
}

// ------------------------------------------------------------------------------------------------ the threads

/// Sender: captures, encodes and sends until `ctl.stop`. A device that goes away (unplugged, the default output
/// changed) is opened again every second; the session goes on without sound meanwhile.
pub fn send_thread(ctl: Arc<AudioCtl>, input: AudioIn, io: Arc<MediaIo>) {
    duo_media::com_init();
    let _mm = duo_media::sched::MmcssGuard::join("Audio");
    let Ok(mut enc) = OpusEncoder::default_bitrate() else {
        ctl.device_error.store(true, Ordering::Relaxed);
        return;
    };
    let sleeper = PreciseSleeper::new();
    let mut src: Option<Box<dyn Source>> = None;
    let mut next_open = 0u64;
    let mut pcm: Vec<f32> = Vec::with_capacity(SAMPLE_RATE as usize);
    let mut t_first = 0u64;
    let mut last_data = 0u64;
    let (mut seq, mut prev, mut buf) = (0u32, Vec::<u8>::new(), [0u8; MAX_FRAME_BYTES]);
    let frame_len = FRAME_SAMPLES * CHANNELS;
    while !ctl.stop.load(Ordering::Relaxed) {
        sleeper.sleep_for(5_000);
        let now = now_us();
        if src.is_none() {
            if now < next_open {
                continue;
            }
            match open_source(&input) {
                Ok(s) => {
                    src = Some(s);
                    ctl.device_error.store(false, Ordering::Relaxed);
                }
                Err(_) => {
                    ctl.device_error.store(true, Ordering::Relaxed);
                    next_open = now + 1_000_000;
                    continue;
                }
            }
        }
        let Some(s) = src.as_mut() else { continue };
        let was_empty = pcm.is_empty();
        match s.read(&mut pcm) {
            Ok(Some(t)) => {
                if was_empty {
                    t_first = t;
                }
                last_data = now;
            }
            Ok(None) => {}
            Err(_) => {
                src = None;
                pcm.clear();
                next_open = now + 1_000_000;
                continue;
            }
        }
        if ctl.paused.load(Ordering::Relaxed) {
            pcm.clear();
            prev.clear();
            continue;
        }
        // a pause in the sound (nothing plays on this PC): the next frame's copy of an old one would only be late
        if now.saturating_sub(last_data) > 100_000 {
            prev.clear();
        }
        while pcm.len() >= frame_len {
            let n = match enc.encode(&pcm[..frame_len], &mut buf) {
                Ok(n) => n,
                Err(_) => 0,
            };
            pcm.drain(..frame_len);
            if n == 0 {
                continue;
            }
            let _ = io.send_media(&Media::Audio { seq, t_cap: t_first, frame: &buf[..n], prev: &prev });
            prev.clear();
            prev.extend_from_slice(&buf[..n]);
            seq = seq.wrapping_add(1);
            t_first += FRAME_MS as u64 * 1000;
            ctl.frames.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// How much sound the player keeps queued at the device (ms): the rest waits in the jitter buffer.
const DEVICE_FILL_MS: f64 = 20.0;

/// Receiver: plays what arrives until `ctl.stop`.
pub fn play_thread(ctl: Arc<AudioCtl>, out: AudioOut, rx: Receiver<AudioPacket>) {
    duo_media::com_init();
    let _mm = duo_media::sched::MmcssGuard::join("Audio");
    let Ok(mut dec) = OpusDecoder::new() else {
        ctl.device_error.store(true, Ordering::Relaxed);
        return;
    };
    let tap = match &out {
        AudioOut::Memory(t) => Some(t.clone()),
        _ => None,
    };
    let depth = |ctl: &AudioCtl| {
        target_ms(
            ctl.video_latency_us.load(Ordering::Relaxed) as f64 / 1000.0,
            ctl.jitter_us.load(Ordering::Relaxed) as f64 / 1000.0,
            ctl.cable.load(Ordering::Relaxed),
        )
    };
    let mut jb = JitterBuffer::new(frames_for_ms(depth(&ctl)));
    let mut sink: Option<Box<dyn Sink>> = None;
    let mut next_open = 0u64;
    let mut last_depth = 0u64;
    let mut pcm = vec![0f32; FRAME_SAMPLES * CHANNELS];
    while !ctl.stop.load(Ordering::Relaxed) {
        // packets: wait a little for the next one (the loop also runs on its own every few ms)
        match rx.recv_timeout(Duration::from_millis(4)) {
            Ok(p) => {
                push(&mut jb, p);
                while let Ok(p) = rx.try_recv() {
                    push(&mut jb, p);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let now = now_us();
        if now - last_depth >= 1_000_000 {
            last_depth = now;
            let ms = depth(&ctl);
            jb.set_target(frames_for_ms(ms));
            ctl.depth_ms.store(ms, Ordering::Relaxed);
        }
        if sink.is_none() {
            if now < next_open {
                continue;
            }
            match open_sink(&out) {
                Ok(Some(s)) => {
                    sink = Some(s);
                    ctl.device_error.store(false, Ordering::Relaxed);
                }
                Ok(None) => return,
                Err(_) => {
                    ctl.device_error.store(true, Ordering::Relaxed);
                    next_open = now + 1_000_000;
                    continue;
                }
            }
        }
        let Some(s) = sink.as_mut() else { continue };
        let mut failed = false;
        for _ in 0..10 {
            match s.queued_ms() {
                Ok(q) if q < DEVICE_FILL_MS => {}
                Ok(_) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
            match jb.pull() {
                Pull::Frame(d) => {
                    if dec.decode(Some(&d), &mut pcm).is_err() {
                        let _ = dec.decode(None, &mut pcm);
                    }
                    ctl.frames.fetch_add(1, Ordering::Relaxed);
                }
                Pull::Conceal => {
                    if dec.decode(None, &mut pcm).is_err() {
                        pcm.fill(0.0);
                    }
                }
                Pull::Silence => pcm.fill(0.0),
            }
            if s.write(&pcm).is_err() {
                failed = true;
                break;
            }
        }
        if failed {
            // the device went away: a new one in a second (what was buffered is stale by then)
            sink = None;
            next_open = now + 1_000_000;
            jb = JitterBuffer::new(jb.target());
        }
        ctl.concealed.store(jb.stats.concealed, Ordering::Relaxed);
        ctl.recovered.store(jb.stats.recovered, Ordering::Relaxed);
        if let Some(t) = &tap {
            if let Ok(mut t) = t.lock() {
                t.stats = jb.stats;
            }
        }
    }
}

fn push(jb: &mut JitterBuffer, p: AudioPacket) {
    jb.push(p.seq, &p.frame, false);
    if !p.prev.is_empty() && p.seq > 0 {
        jb.push(p.seq - 1, &p.prev, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_sink_plays_in_real_time() {
        let tap = Arc::new(Mutex::new(AudioTap::default()));
        let mut s = MemorySink { tap: tap.clone(), t0: now_us(), written: 0 };
        assert_eq!(s.queued_ms().unwrap(), 0.0);
        s.write(&vec![0.0; FRAME_SAMPLES * CHANNELS * 3]).unwrap();
        let q = s.queued_ms().unwrap();
        assert!(q > 20.0 && q <= 30.0, "{q}");
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(s.queued_ms().unwrap(), 0.0, "played out");
        assert_eq!(tap.lock().unwrap().samples.len(), FRAME_SAMPLES * CHANNELS * 3);
        assert!(!AudioOut::Off.can_play() && AudioOut::Memory(tap).can_play());
    }

    #[test]
    fn the_sine_source_delivers_real_time_with_its_capture_times() {
        let mut s = SineSource { freq: 440.0, amp: 0.5, t0: now_us(), made: 0 };
        std::thread::sleep(Duration::from_millis(30));
        let mut v = vec![];
        let t = s.read(&mut v).unwrap().unwrap();
        assert!(v.len() >= 2 * 1200, "{}", v.len());
        assert_eq!(t, s.t0);
        let mut w = vec![];
        std::thread::sleep(Duration::from_millis(5));
        let t2 = s.read(&mut w).unwrap().unwrap();
        assert_eq!(t2, s.t0 + (v.len() / 2) as u64 * 1_000_000 / 48_000, "the next block starts where the last ended");
    }
}
