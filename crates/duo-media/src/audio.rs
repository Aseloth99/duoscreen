//! Sound for "Sesi Diğer Bilgisayarda Çal": the Opus codec and the two WASAPI ends.
//!
//! - **Opus**: `unsafe-libopus`, libopus 1.3.1 translated to Rust (no C compiler, no DLL, nothing installed on either
//!   PC). 48 kHz stereo, 10 ms frames, CELT only ("restricted low delay": 2.5 ms look-ahead), ~128 kbit/s VBR.
//! - **Capture** (sender): WASAPI loopback of the default output device in shared mode: what this PC's speakers play.
//!   It only listens; the speakers keep playing (muting them is not part of this).
//! - **Playback** (receiver): WASAPI shared mode on the default output device.
//!
//! Both ends ask Windows for 48 kHz stereo float and let it convert (AUTOCONVERTPCM); a device that refuses gets its own
//! mix format and [`duo_core::audio::Converter`] does the conversion.
use anyhow::{anyhow, bail, Result};
use duo_core::audio::{Converter, BITRATE, CHANNELS, FRAME_SAMPLES, MAX_FRAME_BYTES, SAMPLE_RATE};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

// ------------------------------------------------------------------------------------------------ Opus

/// An Opus encoder for 10 ms frames of 48 kHz stereo.
pub struct OpusEncoder {
    st: *mut unsafe_libopus::OpusEncoder,
}

// the encoder is plain memory, used by one thread at a time
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    pub fn new(bitrate: u32) -> Result<OpusEncoder> {
        use unsafe_libopus as o;
        let mut err = 0i32;
        let st = unsafe { o::opus_encoder_create(SAMPLE_RATE as i32, CHANNELS as i32, o::OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut err) };
        if st.is_null() || err != o::OPUS_OK {
            bail!("opus_encoder_create: {err}");
        }
        let e = OpusEncoder { st };
        unsafe {
            o::opus_encoder_ctl!(st, o::OPUS_SET_BITRATE_REQUEST, bitrate.min(510_000) as i32);
            o::opus_encoder_ctl!(st, o::OPUS_SET_COMPLEXITY_REQUEST, 8i32);
            o::opus_encoder_ctl!(st, o::OPUS_SET_SIGNAL_REQUEST, o::OPUS_SIGNAL_MUSIC);
            o::opus_encoder_ctl!(st, o::OPUS_SET_VBR_REQUEST, 1i32);
        }
        Ok(e)
    }

    pub fn default_bitrate() -> Result<OpusEncoder> {
        OpusEncoder::new(BITRATE)
    }

    /// One frame (`FRAME_SAMPLES` × 2 interleaved samples, -1..1) -> its Opus bytes in `out` (at most
    /// `MAX_FRAME_BYTES`); returns how many.
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize> {
        if pcm.len() != FRAME_SAMPLES * CHANNELS {
            bail!("opus: {} samples, not one frame", pcm.len());
        }
        let max = out.len().min(MAX_FRAME_BYTES) as i32;
        let n = unsafe { unsafe_libopus::opus_encode_float(self.st, pcm.as_ptr(), FRAME_SAMPLES as i32, out.as_mut_ptr(), max) };
        if n <= 0 {
            bail!("opus_encode: {n}");
        }
        Ok(n as usize)
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe { unsafe_libopus::opus_encoder_destroy(self.st) }
    }
}

/// An Opus decoder for 48 kHz stereo.
pub struct OpusDecoder {
    st: *mut unsafe_libopus::OpusDecoder,
}

unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    pub fn new() -> Result<OpusDecoder> {
        let mut err = 0i32;
        let st = unsafe { unsafe_libopus::opus_decoder_create(SAMPLE_RATE as i32, CHANNELS as i32, &mut err) };
        if st.is_null() || err != unsafe_libopus::OPUS_OK {
            bail!("opus_decoder_create: {err}");
        }
        Ok(OpusDecoder { st })
    }

    /// One frame into `out` (`FRAME_SAMPLES` × 2 interleaved); None = the frame is missing and the decoder makes it up
    /// from what came before (packet loss concealment). Returns samples per channel.
    pub fn decode(&mut self, data: Option<&[u8]>, out: &mut [f32]) -> Result<usize> {
        if out.len() < FRAME_SAMPLES * CHANNELS {
            bail!("opus: output too small");
        }
        let (ptr, len) = match data {
            Some(d) if !d.is_empty() => (d.as_ptr(), d.len() as i32),
            _ => (std::ptr::null(), 0),
        };
        let n = unsafe { unsafe_libopus::opus_decode_float(self.st, ptr, len, out.as_mut_ptr(), FRAME_SAMPLES as i32, 0) };
        if n < 0 {
            bail!("opus_decode: {n}");
        }
        Ok(n as usize)
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        unsafe { unsafe_libopus::opus_decoder_destroy(self.st) }
    }
}

// ------------------------------------------------------------------------------------------------ WASAPI

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_IEEE_FLOAT: windows::core::GUID = windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const SUBTYPE_PCM: windows::core::GUID = windows::core::GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
/// KSAUDIO_SPEAKER_STEREO
const SPEAKER_STEREO: u32 = 0x3;

/// The samples of a device buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    F32,
    I16,
    I32,
}

/// The format a stream runs at.
#[derive(Debug, Clone, Copy)]
struct Format {
    rate: u32,
    channels: usize,
    kind: SampleKind,
    /// Bytes per frame (all channels).
    block: usize,
}

fn stereo_float_48k() -> WAVEFORMATEXTENSIBLE {
    let block = (CHANNELS * 4) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * block as u32,
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: SPEAKER_STEREO,
        SubFormat: SUBTYPE_IEEE_FLOAT,
    }
}

/// Reads a device format (shared mode's mix format is float in practice; 16 and 32-bit integers are taken too).
unsafe fn read_format(p: *const WAVEFORMATEX) -> Result<Format> {
    let f = std::ptr::read_unaligned(p);
    let (tag, bits) = (f.wFormatTag, f.wBitsPerSample);
    let kind = if tag == WAVE_FORMAT_EXTENSIBLE {
        let x = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        let sub = x.SubFormat;
        match (sub, bits) {
            (s, 32) if s == SUBTYPE_IEEE_FLOAT => SampleKind::F32,
            (s, 16) if s == SUBTYPE_PCM => SampleKind::I16,
            (s, 32) if s == SUBTYPE_PCM => SampleKind::I32,
            _ => bail!("unsupported device format (extensible, {bits} bit)"),
        }
    } else {
        match (tag, bits) {
            (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleKind::F32,
            (WAVE_FORMAT_PCM, 16) => SampleKind::I16,
            (WAVE_FORMAT_PCM, 32) => SampleKind::I32,
            _ => bail!("unsupported device format (tag {tag}, {bits} bit)"),
        }
    };
    Ok(Format { rate: f.nSamplesPerSec, channels: f.nChannels.max(1) as usize, kind, block: f.nBlockAlign.max(1) as usize })
}

fn default_render_client() -> Result<IAudioClient> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        Ok(dev.Activate::<IAudioClient>(CLSCTX_ALL, None)?)
    }
}

/// Opens `client` in shared mode at 48 kHz stereo float (Windows converts), else at the device's own mix format.
/// Returns the format it runs at.
fn initialize(client: &IAudioClient, extra_flags: u32, buffer_hns: i64) -> Result<Format> {
    let want = stereo_float_48k();
    let flags = extra_flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe {
        if client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer_hns, 0, &want.Format, None).is_ok() {
            return Ok(Format { rate: SAMPLE_RATE, channels: CHANNELS, kind: SampleKind::F32, block: CHANNELS * 4 });
        }
    }
    // the automatic conversion was refused: the mix format (a new client: a failed Initialize leaves it unusable)
    Err(anyhow!("autoconvert refused"))
}

fn initialize_mix(client: &IAudioClient, extra_flags: u32, buffer_hns: i64) -> Result<Format> {
    unsafe {
        let mix = client.GetMixFormat()?;
        let fmt = read_format(mix);
        let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, extra_flags, buffer_hns, 0, mix, None);
        CoTaskMemFree(Some(mix as *const _));
        r?;
        fmt
    }
}

/// A client of the default output device, initialized (see [`initialize`]).
fn open_client(extra_flags: u32, buffer_hns: i64) -> Result<(IAudioClient, Format)> {
    let c = default_render_client()?;
    if let Ok(f) = initialize(&c, extra_flags, buffer_hns) {
        return Ok((c, f));
    }
    let c = default_render_client()?;
    let f = initialize_mix(&c, extra_flags, buffer_hns)?;
    Ok((c, f))
}

/// Device bytes -> interleaved f32.
fn to_f32(bytes: &[u8], kind: SampleKind, out: &mut Vec<f32>) {
    match kind {
        SampleKind::F32 => out.extend(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
        SampleKind::I16 => out.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)),
        SampleKind::I32 => out.extend(bytes.chunks_exact(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0)),
    }
}

/// Interleaved f32 -> device bytes.
fn from_f32(samples: &[f32], kind: SampleKind, out: &mut [u8]) {
    match kind {
        SampleKind::F32 => {
            for (s, d) in samples.iter().zip(out.chunks_exact_mut(4)) {
                d.copy_from_slice(&s.to_le_bytes());
            }
        }
        SampleKind::I16 => {
            for (s, d) in samples.iter().zip(out.chunks_exact_mut(2)) {
                d.copy_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
            }
        }
        SampleKind::I32 => {
            for (s, d) in samples.iter().zip(out.chunks_exact_mut(4)) {
                d.copy_from_slice(&((s.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0) as i32).to_le_bytes());
            }
        }
    }
}

/// What this PC's speakers play (loopback of the default output device), as 48 kHz stereo.
pub struct LoopbackCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    fmt: Format,
    conv: Converter,
    scratch: Vec<f32>,
}

unsafe impl Send for LoopbackCapture {}

impl LoopbackCapture {
    pub fn open() -> Result<LoopbackCapture> {
        // 100 ms of buffer: read every few ms, so it never fills
        let (client, fmt) = open_client(AUDCLNT_STREAMFLAGS_LOOPBACK, 1_000_000)?;
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.Start()? };
        Ok(LoopbackCapture { client, capture, fmt, conv: Converter::new(fmt.rate, fmt.channels, SAMPLE_RATE, CHANNELS), scratch: vec![] })
    }

    /// Appends what was captured since the last call (48 kHz stereo) to `out`. Returns the capture time of the first
    /// sample read (µs on `clock::now_us`'s clock), or None when nothing came (nothing plays: Windows sends nothing).
    /// An error = the device went away (unplugged, the default changed): open a new one.
    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<Option<u64>> {
        let mut first: Option<u64> = None;
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    break;
                }
                let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                if first.is_none() && qpc > 0 {
                    // the performance counter in 100 ns units: the same clock as now_us
                    first = Some(qpc_100ns_to_us(qpc));
                }
                self.scratch.clear();
                let bytes = frames as usize * self.fmt.block;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.scratch.resize(frames as usize * self.fmt.channels, 0.0);
                } else {
                    to_f32(std::slice::from_raw_parts(data, bytes), self.fmt.kind, &mut self.scratch);
                }
                self.capture.ReleaseBuffer(frames)?;
                self.conv.process(&self.scratch, out);
            }
        }
        Ok(first)
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// `GetBuffer`'s QPC position (100 ns units) on `clock::now_us`'s scale (µs since the counter's origin).
fn qpc_100ns_to_us(v: u64) -> u64 {
    v / 10
}

/// Plays 48 kHz stereo on this PC's default output device.
pub struct Player {
    client: IAudioClient,
    render: IAudioRenderClient,
    fmt: Format,
    conv: Converter,
    buffer_frames: u32,
    scratch: Vec<f32>,
}

unsafe impl Send for Player {}

impl Player {
    pub fn open() -> Result<Player> {
        // 50 ms of device buffer; the player keeps ~20 ms in it
        let (client, fmt) = open_client(0, 500_000)?;
        let render: IAudioRenderClient = unsafe { client.GetService()? };
        let buffer_frames = unsafe { client.GetBufferSize()? };
        unsafe { client.Start()? };
        Ok(Player { client, render, fmt, conv: Converter::new(SAMPLE_RATE, CHANNELS, fmt.rate, fmt.channels), buffer_frames, scratch: vec![] })
    }

    /// Sound waiting in the device's buffer (ms).
    pub fn queued_ms(&self) -> Result<f64> {
        let pad = unsafe { self.client.GetCurrentPadding()? };
        Ok(pad as f64 * 1000.0 / self.fmt.rate as f64)
    }

    /// Queues 48 kHz stereo (whatever does not fit is dropped: the caller keeps the buffer at ~20 ms).
    pub fn write(&mut self, pcm: &[f32]) -> Result<()> {
        self.scratch.clear();
        self.conv.process(pcm, &mut self.scratch);
        let frames = (self.scratch.len() / self.fmt.channels) as u32;
        let free = self.buffer_frames.saturating_sub(unsafe { self.client.GetCurrentPadding()? });
        let n = frames.min(free);
        if n == 0 {
            return Ok(());
        }
        unsafe {
            let p = self.render.GetBuffer(n)?;
            let out = std::slice::from_raw_parts_mut(p, n as usize * self.fmt.block);
            from_f32(&self.scratch[..n as usize * self.fmt.channels], self.fmt.kind, out);
            self.render.ReleaseBuffer(n, 0)?;
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// This PC has a default output device (it can play the other computer's sound). Read only.
pub fn has_output_device() -> bool {
    crate::com_init();
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return false };
        en.GetDefaultAudioEndpoint(eRender, eConsole).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duo_core::audio::{frequency, rms, sine};

    #[test]
    fn a_sine_goes_through_opus_and_keeps_its_frequency_and_level() {
        let mut enc = OpusEncoder::default_bitrate().unwrap();
        let mut dec = OpusDecoder::new().unwrap();
        let (mut out, mut buf, mut frame) = (vec![], [0u8; MAX_FRAME_BYTES], vec![0f32; FRAME_SAMPLES * CHANNELS]);
        let mut bytes = 0;
        for i in 0..100u64 {
            let pcm = sine(1000.0, 0.5, FRAME_SAMPLES, i * FRAME_SAMPLES as u64);
            let n = enc.encode(&pcm, &mut buf).unwrap();
            assert!(n > 0 && n <= MAX_FRAME_BYTES);
            bytes += n;
            assert_eq!(dec.decode(Some(&buf[..n]), &mut frame).unwrap(), FRAME_SAMPLES);
            out.extend_from_slice(&frame);
        }
        // the codec's first frames ramp up: judge the last 0.8 s
        let tail = &out[20 * FRAME_SAMPLES * CHANNELS..];
        let f = frequency(tail, 0);
        assert!((f - 1000.0).abs() < 2.0, "{f} Hz");
        let level = rms(tail, 1);
        assert!((level - 0.5 / 2f64.sqrt()).abs() < 0.03, "rms {level}");
        // about 128 kbit/s
        let kbps = bytes as f64 * 8.0 / 1.0 / 1000.0;
        assert!((80.0..=180.0).contains(&kbps), "{kbps} kbit/s");
        // a lost frame is made up (no error, a full frame)
        assert_eq!(dec.decode(None, &mut frame).unwrap(), FRAME_SAMPLES);
        assert!(enc.encode(&[0.0; 10], &mut buf).is_err(), "not one frame");
    }

    #[test]
    fn sample_conversions() {
        let mut v = vec![];
        to_f32(&16384i16.to_le_bytes(), SampleKind::I16, &mut v);
        to_f32(&0.25f32.to_le_bytes(), SampleKind::F32, &mut v);
        assert_eq!(v, [0.5, 0.25]);
        let mut b = [0u8; 4];
        from_f32(&[-2.0, 0.5], SampleKind::I16, &mut b);
        assert_eq!(i16::from_le_bytes([b[0], b[1]]), -32767);
        assert_eq!(i16::from_le_bytes([b[2], b[3]]), 16383);
        let w = stereo_float_48k();
        let f = unsafe { read_format(&w.Format) }.unwrap();
        assert_eq!((f.rate, f.channels, f.kind, f.block), (48_000, 2, SampleKind::F32, 8));
        assert_eq!(qpc_100ns_to_us(123_450), 12_345);
    }

    #[test]
    fn looking_for_an_output_device_only_reads() {
        // a PC without speakers says no; either way the call works and nothing is played
        let _ = has_output_device();
    }
}
