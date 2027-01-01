//! Receiver presentation: a native borderless full-screen window on the chosen monitor with a flip-model swap chain,
//! fed by the decode thread through a triple buffer, and the mouse pointer drawn on top by the GPU.
//!
//! Threads: the decode thread converts each decoded picture into a free slot of [`FrameSlots`] (BGRA, stream size)
//! and wakes the present thread; the present thread owns the window and the swap chain, always draws the newest
//! slot (an older one that was never shown is simply skipped: no queue builds up), scales it to the monitor with
//! the aspect ratio kept, draws the pointer, and presents. With vsync (default) it waits on the swap chain's
//! frame-latency object (one frame queued at most); with "allow tearing" it presents at once.
//!
//! An offscreen target renders the same way into a texture: the headless tests use it (no window on this desktop).
use duo_core::lang;
use duo_core::tf;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{anyhow, Context, Result};
use windows::core::{w, Interface, PCSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::PointerShape;
use duo_core::proto::InputEvent;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture};
use crate::clock::now_us;
use crate::gfx::{Gfx, BGRA, BIND_RT_SR};

const SHADER: &str = r#"
cbuffer C : register(b0) { float4 dst; float4 src; };
struct VO { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VO vs(uint id : SV_VertexID) {
    float2 t = float2((id & 1) ? 1.0 : 0.0, (id & 2) ? 1.0 : 0.0);
    VO o;
    o.pos = float4(lerp(dst.x, dst.z, t.x), lerp(dst.y, dst.w, t.y), 0.0, 1.0);
    o.uv = float2(lerp(src.x, src.z, t.x), lerp(src.y, src.w, t.y));
    return o;
}
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float4 ps(VO i) : SV_Target { return tex.Sample(smp, i.uv); }
"#;

/// Which picture slot holds what.
#[derive(Debug, Clone, Copy, Default)]
pub struct SlotMeta {
    pub frame_id: u32,
    /// Capture time translated to this PC's clock (0 = unknown), for the capture -> shown latency.
    pub t_cap_local: u64,
    /// When the whole frame had arrived (0 = unknown).
    pub t_arrived: u64,
    pub t_decoded: u64,
}

#[derive(Default)]
struct SlotState {
    latest: Option<usize>,
    reading: Option<usize>,
    seq: u64,
    meta: [SlotMeta; 3],
}

/// Three BGRA pictures of the stream's size: the decoder writes into one that is neither the newest nor the one
/// being drawn, so it never waits for the screen and the screen never shows half a picture.
pub struct FrameSlots {
    pub tex: [ID3D11Texture2D; 3],
    srv: [ID3D11ShaderResourceView; 3],
    pub width: u32,
    pub height: u32,
    state: Mutex<SlotState>,
}

unsafe impl Send for FrameSlots {}
unsafe impl Sync for FrameSlots {}

impl FrameSlots {
    pub fn new(g: &Gfx, width: u32, height: u32) -> Result<FrameSlots> {
        let mk = || -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
            let t = g.tex(width, height, BGRA, BIND_RT_SR)?;
            let mut v = None;
            unsafe { g.device.CreateShaderResourceView(&t, None, Some(&mut v))? };
            Ok((t, v.ok_or_else(|| anyhow!(lang::t("SRV yok", "no SRV")))?))
        };
        let (a, b, c) = (mk()?, mk()?, mk()?);
        Ok(FrameSlots { tex: [a.0, b.0, c.0], srv: [a.1, b.1, c.1], width, height, state: Mutex::new(SlotState::default()) })
    }

    /// A slot the decoder may write into now.
    pub fn begin_write(&self) -> usize {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (0..3).find(|i| Some(*i) != s.latest && Some(*i) != s.reading).unwrap_or(0)
    }

    pub fn publish(&self, slot: usize, meta: SlotMeta) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.latest = Some(slot);
        s.meta[slot] = meta;
        s.seq += 1;
    }

    /// The newest slot for drawing (and marks it as being read). Returns (slot, meta, sequence number).
    fn begin_read(&self) -> Option<(usize, SlotMeta, u64)> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let l = s.latest?;
        s.reading = Some(l);
        Some((l, s.meta[l], s.seq))
    }

    fn seq(&self) -> u64 {
        self.state.lock().map(|s| s.seq).unwrap_or(0)
    }

    /// The newest published slot (checks and tests read it back).
    pub fn latest_slot(&self) -> Option<usize> {
        self.state.lock().ok().and_then(|s| s.latest)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CursorState {
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub shape_id: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PresentStats {
    pub presented: u64,
    pub skipped: u64,
    pub last_present_us: u64,
    /// Capture -> shown (µs), last value and running sum/count for averages.
    pub last_latency_us: u64,
    pub latency_sum_us: u64,
    pub latency_n: u64,
    /// Capture -> shown histogram in 2 ms steps (the last bucket = 62 ms and more).
    pub latency_hist: [u32; 32],
    /// The parts of that latency, summed over `stage_n` pictures: until the frame had arrived, until it was decoded,
    /// until it was shown (µs).
    pub arrive_sum_us: u64,
    pub decode_sum_us: u64,
    pub show_sum_us: u64,
    pub stage_n: u64,
    /// Pictures that came late enough to be seen as a hitch (`duo_core::stages::LateWatch`).
    pub late: u64,
    /// Longest time between two new pictures, and how often it was over 100 ms (a visible freeze).
    pub max_gap_us: u64,
    pub freezes: u64,
    pub tearing: bool,
    /// How the picture opened (a new session, or again after Esc): on a frame decoded after the request, or after
    /// waiting `SHOW_WAIT_US` without one (then on the last frame, or empty when there never was one).
    pub opened_on_frame: u64,
    pub opened_without_frame: u64,
}

impl PresentStats {
    /// Latency below which `q` (0..1) of the pictures were shown, in ms (bucket resolution: 2 ms).
    pub fn latency_quantile_ms(&self, q: f64) -> f64 {
        let n: u64 = self.latency_hist.iter().map(|c| *c as u64).sum();
        if n == 0 {
            return 0.0;
        }
        let want = (q * n as f64).ceil() as u64;
        let mut acc = 0u64;
        for (i, c) in self.latency_hist.iter().enumerate() {
            acc += *c as u64;
            if acc >= want {
                return (i as f64 + 1.0) * 2.0;
            }
        }
        64.0
    }
}

/// Shared between the engine, the decode thread and the present thread.
pub struct PresentShared {
    pub slots: Mutex<Option<Arc<FrameSlots>>>,
    /// Position, known shapes, a counter of any change (redraw) and a counter of shape changes only (upload).
    cursor: Mutex<(CursorState, HashMap<u32, PointerShape>, u64, u64)>,
    /// Size of the sender's monitor in pixels (cursor coordinates are in it).
    pub source_size: Mutex<(u32, u32)>,
    wake: HANDLE,
    pub stop: AtomicBool,
    /// The user pressed Esc / closed the window: it is hidden until [`PresentShared::show`].
    pub hidden: AtomicBool,
    show_request: AtomicBool,
    hide_request: AtomicBool,
    pub stats: Mutex<PresentStats>,
    pub error: Mutex<Option<String>>,
    pub heartbeat: AtomicU64,
    /// Offscreen target: the last picture is saved here as PNG when the thread ends (the loopback check).
    pub snapshot: Mutex<Option<String>>,
    /// The statistics overlay: shown (F2 in the window), and its lines with a change counter.
    pub overlay_on: AtomicBool,
    overlay: Mutex<(u64, Vec<String>)>,
    /// "Diğer Bilgisayardan Kontrol": the window sends its mouse and keys here (the session passes them on).
    pub input_on: AtomicBool,
    input_tx: Mutex<Option<std::sync::mpsc::Sender<InputEvent>>>,
    /// Where the picture is drawn in the window (client pixels): mouse positions are taken relative to it.
    video_rect: Mutex<(f32, f32, f32, f32)>,
    /// A short note when the picture opens (which keys do what), shown until this time (µs) in the overlay's place.
    hint: Mutex<(u64, Vec<String>)>,
    /// With control: what a pressed Esc tells ("hold it to leave full screen") and a held one ("let go to leave").
    esc_notes: Mutex<(String, String)>,
    /// Touch and pen go to the other side (both sides can, control is allowed): the window takes its WM_POINTER
    /// messages for them instead of letting Windows turn them into mouse clicks.
    pub touch_on: AtomicBool,
    pub pen_on: AtomicBool,
    /// "Dosya Aktarımı": files dropped on the picture go to the other computer (the session takes them).
    pub files_on: AtomicBool,
    dropped: Mutex<Vec<Vec<std::path::PathBuf>>>,
}

unsafe impl Send for PresentShared {}
unsafe impl Sync for PresentShared {}

impl PresentShared {
    pub fn new() -> Result<Arc<PresentShared>> {
        let wake = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Arc::new(PresentShared {
            slots: Mutex::new(None),
            cursor: Mutex::new((CursorState::default(), HashMap::new(), 0, 0)),
            source_size: Mutex::new((0, 0)),
            wake,
            stop: AtomicBool::new(false),
            hidden: AtomicBool::new(false),
            show_request: AtomicBool::new(false),
            hide_request: AtomicBool::new(false),
            stats: Mutex::new(PresentStats::default()),
            error: Mutex::new(None),
            heartbeat: AtomicU64::new(now_us()),
            snapshot: Mutex::new(None),
            overlay_on: AtomicBool::new(false),
            overlay: Mutex::new((0, vec![])),
            input_on: AtomicBool::new(false),
            input_tx: Mutex::new(None),
            video_rect: Mutex::new((0.0, 0.0, 0.0, 0.0)),
            hint: Mutex::new((0, vec![])),
            esc_notes: Mutex::new(Default::default()),
            touch_on: AtomicBool::new(false),
            pen_on: AtomicBool::new(false),
            files_on: AtomicBool::new(false),
            dropped: Mutex::new(vec![]),
        }))
    }

    /// Files and folders dropped on the picture (each drop one list), for the session to send.
    pub fn drop_files(&self, paths: Vec<std::path::PathBuf>) {
        if let Ok(mut d) = self.dropped.lock() {
            d.push(paths);
        }
    }

    /// The drops not handled yet.
    pub fn take_dropped(&self) -> Vec<Vec<std::path::PathBuf>> {
        self.dropped.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default()
    }

    pub fn wake(&self) {
        unsafe {
            let _ = SetEvent(self.wake);
        }
    }

    pub fn set_slots(&self, s: Arc<FrameSlots>) {
        if let Ok(mut g) = self.slots.lock() {
            *g = Some(s);
        }
    }

    pub fn set_cursor(&self, c: CursorState) {
        if let Ok(mut g) = self.cursor.lock() {
            if g.0 != c {
                g.0 = c;
                g.2 += 1;
                drop(g);
                self.wake();
            }
        }
    }

    /// Adds a pointer image (bounded: the oldest ids go when more than 64 are known).
    pub fn add_shape(&self, id: u32, shape: PointerShape) {
        if let Ok(mut g) = self.cursor.lock() {
            if g.1.len() >= 64 {
                if let Some(old) = g.1.keys().copied().filter(|k| *k != g.0.shape_id).min() {
                    g.1.remove(&old);
                }
            }
            g.1.insert(id, shape);
            g.2 += 1;
            g.3 += 1;
            drop(g);
            self.wake();
        }
    }

    pub fn show(&self) {
        self.show_request.store(true, Ordering::Relaxed);
        self.wake();
    }

    pub fn hide(&self) {
        self.hide_request.store(true, Ordering::Relaxed);
        self.wake();
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake();
    }

    /// F2 in the full-screen window: the statistics on / off.
    /// F2. While the opening note shows, the first press only ends the note (the statistics were off and stay so;
    /// the press is not lost on something the user cannot see).
    pub fn toggle_overlay(&self) {
        let note_shown = self.hint.lock().map(|mut h| std::mem::replace(&mut h.0, 0) > now_us()).unwrap_or(false);
        if !note_shown || !self.overlay_on.load(Ordering::Relaxed) {
            self.overlay_on.fetch_xor(true, Ordering::Relaxed);
        }
        self.wake();
    }

    /// The overlay's lines (the session sets them once a second); redrawn only when they changed and are shown.
    pub fn set_overlay_lines(&self, lines: Vec<String>) {
        if let Ok(mut g) = self.overlay.lock() {
            if g.1 != lines {
                g.0 += 1;
                g.1 = lines;
                drop(g);
                if self.overlay_on.load(Ordering::Relaxed) {
                    self.wake();
                }
            }
        }
    }

    /// Control from this side on (the events go to `tx`) or off (None).
    pub fn set_input(&self, tx: Option<std::sync::mpsc::Sender<InputEvent>>) {
        if let Ok(mut t) = self.input_tx.lock() {
            self.input_on.store(tx.is_some(), Ordering::Relaxed);
            *t = tx;
        }
    }

    /// One mouse or key event for the other side (dropped when control is off).
    pub fn send_input(&self, ev: InputEvent) {
        if let Ok(t) = self.input_tx.lock() {
            if let Some(t) = t.as_ref() {
                let _ = t.send(ev);
            }
        }
    }

    fn video_rect(&self) -> (f32, f32, f32, f32) {
        self.video_rect.lock().map(|v| *v).unwrap_or_default()
    }

    /// What Esc says while it goes to the other computer: pressed, and held for a second.
    pub fn set_esc_notes(&self, pressed: String, held: String) {
        if let Ok(mut n) = self.esc_notes.lock() {
            *n = (pressed, held);
        }
    }

    /// Shows `lines` for `ms` milliseconds where the statistics go (the keys to know when the picture opens).
    pub fn show_hint(&self, lines: Vec<String>, ms: u64) {
        if let Ok(mut h) = self.hint.lock() {
            *h = (now_us() + ms * 1000, lines);
        }
        self.wake();
    }

    /// The note's end time while it shows.
    fn hint_until(&self, now: u64) -> Option<u64> {
        self.hint.lock().ok().and_then(|h| (now < h.0 && !h.1.is_empty()).then_some(h.0))
    }

    /// (shown, change counter). The opening note counts as its own content (high bit + its end time), so the box is
    /// drawn again when it ends.
    fn overlay_state(&self) -> (bool, u64) {
        if let Some(until) = self.hint_until(now_us()) {
            return (true, (1 << 63) | until);
        }
        (self.overlay_on.load(Ordering::Relaxed), self.overlay.lock().map(|g| g.0).unwrap_or(0))
    }

    fn overlay_lines(&self) -> Vec<String> {
        if self.hint_until(now_us()).is_some() {
            return self.hint.lock().map(|h| h.1.clone()).unwrap_or_default();
        }
        self.overlay.lock().map(|g| g.1.clone()).unwrap_or_default()
    }

    /// Position and the two change counters (any change, shape changes). Cheap: no shape is copied.
    fn cursor_snapshot(&self) -> (CursorState, u64, u64) {
        match self.cursor.lock() {
            Ok(g) => (g.0, g.2, g.3),
            Err(_) => (CursorState::default(), 0, 0),
        }
    }

    /// A copy of one shape (only fetched when the GPU copy is out of date).
    fn shape(&self, id: u32) -> Option<PointerShape> {
        self.cursor.lock().ok().and_then(|g| g.1.get(&id).cloned())
    }
}

impl Drop for PresentShared {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.wake);
        }
    }
}

/// Where the picture goes.
#[derive(Debug, Clone)]
pub enum Target {
    /// Borderless full-screen window covering this monitor rectangle (physical pixels).
    Window { x: i32, y: i32, width: u32, height: u32, allow_tearing: bool, title: String },
    /// An offscreen texture (tests). The last rendered picture is in [`Renderer::offscreen`].
    Offscreen { width: u32, height: u32 },
}

struct GpuCursor {
    id: u32,
    gen: u64,
    w: u32,
    h: u32,
    color: ID3D11ShaderResourceView,
    invert: Option<ID3D11ShaderResourceView>,
}

/// Shaders and states; renders a picture slot plus the pointer into a render target.
pub struct Renderer {
    g: Arc<Gfx>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    linear: ID3D11SamplerState,
    point: ID3D11SamplerState,
    blend_alpha: ID3D11BlendState,
    blend_invert: ID3D11BlendState,
    cursor: Option<GpuCursor>,
    pub offscreen: Option<ID3D11Texture2D>,
    /// The statistics box: (change counter, texture, width, height) and whether it is drawn.
    overlay: Option<(u64, ID3D11ShaderResourceView, u32, u32)>,
    pub show_overlay: bool,
    /// Where the last picture was drawn (client pixels).
    pub video_rect: (f32, f32, f32, f32),
}

unsafe impl Send for Renderer {}

pub(crate) fn compile(entry: &str, target: &str) -> Result<Vec<u8>> {
    compile_src(SHADER, entry, target)
}

/// Compiles one entry point of `src` (HLSL).
pub(crate) fn compile_src(src: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        let e = std::ffi::CString::new(entry)?;
        let t = std::ffi::CString::new(target)?;
        let r = D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            PCSTR(e.as_ptr() as *const u8),
            PCSTR(t.as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut err),
        );
        if let Err(x) = r {
            let msg = err
                .map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).to_string())
                .unwrap_or_default();
            return Err(anyhow!(tf!("gölgelendirici derlenemedi: {} {msg}", "the shader could not be compiled: {} {msg}", crate::win_err(&x))));
        }
        let b = code.ok_or_else(|| anyhow!(lang::t("gölgelendirici boş", "the shader is empty")))?;
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

fn blend(g: &Gfx, src: D3D11_BLEND, dst: D3D11_BLEND) -> Result<ID3D11BlendState> {
    let rt = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: src,
        DestBlend: dst,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let d = D3D11_BLEND_DESC { AlphaToCoverageEnable: false.into(), IndependentBlendEnable: false.into(), RenderTarget: [rt; 8] };
    let mut s = None;
    unsafe { g.device.CreateBlendState(&d, Some(&mut s))? };
    s.ok_or_else(|| anyhow!(lang::t("karışım durumu yok", "no blend state")))
}

pub(crate) fn sampler(g: &Gfx, filter: D3D11_FILTER) -> Result<ID3D11SamplerState> {
    let d = D3D11_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut s = None;
    unsafe { g.device.CreateSamplerState(&d, Some(&mut s))? };
    s.ok_or_else(|| anyhow!(lang::t("örnekleyici yok", "no sampler")))
}

/// Destination rectangle (pixels) of a `sw` x `sh` picture fitted into `tw` x `th`, aspect kept, centred.
pub fn fit_rect(sw: u32, sh: u32, tw: u32, th: u32) -> (f32, f32, f32, f32) {
    if sw == 0 || sh == 0 || tw == 0 || th == 0 {
        return (0.0, 0.0, tw as f32, th as f32);
    }
    let s = (tw as f32 / sw as f32).min(th as f32 / sh as f32);
    let (w, h) = ((sw as f32 * s).round(), (sh as f32 * s).round());
    let (x, y) = (((tw as f32 - w) / 2.0).floor(), ((th as f32 - h) / 2.0).floor());
    (x, y, w, h)
}

impl Renderer {
    pub fn new(g: Arc<Gfx>) -> Result<Renderer> {
        let vsb = compile("vs", "vs_4_0")?;
        let psb = compile("ps", "ps_4_0")?;
        unsafe {
            let mut vs = None;
            g.device.CreateVertexShader(&vsb, None, Some(&mut vs))?;
            let mut ps = None;
            g.device.CreatePixelShader(&psb, None, Some(&mut ps))?;
            let bd = D3D11_BUFFER_DESC {
                ByteWidth: 32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cb = None;
            g.device.CreateBuffer(&bd, None, Some(&mut cb))?;
            Ok(Renderer {
                vs: vs.ok_or_else(|| anyhow!(lang::t("VS yok", "no VS")))?,
                ps: ps.ok_or_else(|| anyhow!(lang::t("PS yok", "no PS")))?,
                cb: cb.ok_or_else(|| anyhow!(lang::t("sabit arabellek yok", "no constant buffer")))?,
                linear: sampler(&g, D3D11_FILTER_MIN_MAG_MIP_LINEAR)?,
                point: sampler(&g, D3D11_FILTER_MIN_MAG_MIP_POINT)?,
                blend_alpha: blend(&g, D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_ALPHA)?,
                // result = src * (1 - dst) + dst * (1 - src): white inverts, black keeps the screen
                blend_invert: blend(&g, D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?,
                cursor: None,
                offscreen: None,
                overlay: None,
                show_overlay: false,
                video_rect: (0.0, 0.0, 0.0, 0.0),
                g,
            })
        }
    }

    /// The statistics box as a texture, made again only when its lines changed (`gen`). `scale` = 1.0 at 1080 lines.
    pub fn update_overlay(&mut self, gen: u64, lines: &[String], scale: f32) -> Result<()> {
        if self.overlay.as_ref().is_some_and(|o| o.0 == gen) {
            return Ok(());
        }
        let Some((w, h, px)) = crate::overlay::text_bitmap(lines, scale) else {
            self.overlay = None;
            return Ok(());
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: BGRA,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as *const c_void, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
        unsafe {
            let mut t = None;
            self.g.device.CreateTexture2D(&desc, Some(&init), Some(&mut t))?;
            let t = t.ok_or_else(|| anyhow!("overlay texture"))?;
            let mut v = None;
            self.g.device.CreateShaderResourceView(&t, None, Some(&mut v))?;
            self.overlay = v.map(|v| (gen, v, w, h));
        }
        Ok(())
    }

    /// Whether the pointer image on the GPU is not the one for `id` at shape generation `gen`.
    fn cursor_stale(&self, id: u32, gen: u64) -> bool {
        !self.cursor.as_ref().is_some_and(|c| c.id == id && c.gen == gen)
    }

    fn upload_cursor(&mut self, id: u32, gen: u64, s: &PointerShape) -> Result<()> {
        if !self.cursor_stale(id, gen) {
            return Ok(());
        }
        let mk = |data: &[u8]| -> Result<ID3D11ShaderResourceView> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: s.width,
                Height: s.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: BGRA,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const c_void, SysMemPitch: s.width * 4, SysMemSlicePitch: 0 };
            let mut t = None;
            unsafe {
                self.g.device.CreateTexture2D(&desc, Some(&init), Some(&mut t))?;
                let t = t.ok_or_else(|| anyhow!(lang::t("imleç dokusu yok", "no cursor texture")))?;
                let mut v = None;
                self.g.device.CreateShaderResourceView(&t, None, Some(&mut v))?;
                v.ok_or_else(|| anyhow!(lang::t("imleç SRV yok", "no cursor SRV")))
            }
        };
        if s.bgra.len() != (s.width * s.height * 4) as usize || s.width == 0 || s.height == 0 {
            self.cursor = None;
            return Ok(());
        }
        let color = mk(&s.bgra)?;
        let invert = if s.invert.len() == (s.width * s.height) as usize {
            let px: Vec<u8> = s.invert.iter().flat_map(|&m| if m != 0 { [255u8; 4] } else { [0u8; 4] }).collect();
            Some(mk(&px)?)
        } else {
            None
        };
        self.cursor = Some(GpuCursor { id, gen, w: s.width, h: s.height, color, invert });
        Ok(())
    }

    unsafe fn quad(&self, rect: (f32, f32, f32, f32), tw: u32, th: u32, srv: &ID3D11ShaderResourceView, smp: &ID3D11SamplerState) -> Result<()> {
        let ctx = &self.g.ctx;
        let (x, y, w, h) = rect;
        let ndc = [x / tw as f32 * 2.0 - 1.0, 1.0 - y / th as f32 * 2.0, (x + w) / tw as f32 * 2.0 - 1.0, 1.0 - (y + h) / th as f32 * 2.0];
        let data: [f32; 8] = [ndc[0], ndc[1], ndc[2], ndc[3], 0.0, 0.0, 1.0, 1.0];
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
        std::ptr::copy_nonoverlapping(data.as_ptr() as *const u8, m.pData as *mut u8, 32);
        ctx.Unmap(&self.cb, 0);
        ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
        ctx.PSSetSamplers(0, Some(&[Some(smp.clone())]));
        ctx.Draw(4, 0);
        Ok(())
    }

    /// Draws `slot` (or black) and the pointer into `rtv` of size `tw` x `th`.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        rtv: &ID3D11RenderTargetView,
        tw: u32,
        th: u32,
        frame: Option<(&FrameSlots, usize)>,
        cursor: CursorState,
        shape: Option<(&PointerShape, u64)>,
        source: (u32, u32),
    ) -> Result<()> {
        if let Some((s, gen)) = shape {
            self.upload_cursor(cursor.shape_id, gen, s)?;
        }
        unsafe {
            let ctx = self.g.ctx.clone();
            ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0]);
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: tw as f32, Height: th as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            ctx.RSSetViewports(Some(&[vp]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.PSSetShader(&self.ps, None);
            ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            let mut video_rect = (0.0, 0.0, tw as f32, th as f32);
            if let Some((slots, i)) = frame {
                video_rect = fit_rect(slots.width, slots.height, tw, th);
                self.video_rect = video_rect;
                let exact = video_rect.2 as u32 == slots.width && video_rect.3 as u32 == slots.height;
                self.quad(video_rect, tw, th, &slots.srv[i], if exact { &self.point } else { &self.linear })?;
            }
            if let (true, Some(c)) = (cursor.visible, self.cursor.as_ref()) {
                let (sw, sh) = if source.0 > 0 { source } else { frame.map(|(s, _)| (s.width, s.height)).unwrap_or((tw, th)) };
                let sx = video_rect.2 / sw.max(1) as f32;
                let sy = video_rect.3 / sh.max(1) as f32;
                let r = (video_rect.0 + cursor.x as f32 * sx, video_rect.1 + cursor.y as f32 * sy, c.w as f32 * sx, c.h as f32 * sy);
                let smp = if (sx - 1.0).abs() < 0.01 { &self.point } else { &self.linear };
                ctx.OMSetBlendState(&self.blend_alpha, None, 0xFFFF_FFFF);
                self.quad(r, tw, th, &c.color, smp)?;
                if let Some(inv) = &c.invert {
                    ctx.OMSetBlendState(&self.blend_invert, None, 0xFFFF_FFFF);
                    self.quad(r, tw, th, inv, smp)?;
                }
                ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            }
            if let (true, Some((_, srv, w, h))) = (self.show_overlay, self.overlay.as_ref()) {
                // top left, a margin from the edge, pixel for pixel
                let m = (16.0 * (th as f32 / 1080.0).clamp(1.0, 2.0)).round();
                ctx.OMSetBlendState(&self.blend_alpha, None, 0xFFFF_FFFF);
                self.quad((m, m, *w as f32, *h as f32), tw, th, srv, &self.point)?;
                ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            }
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------------ window

/// How long an opening picture waits for a fresh frame before the window shows anyway. The sender makes a keyframe
/// at once when the picture opens (Resume), so on a working link it is there in a small part of this.
pub const SHOW_WAIT_US: u64 = 1_000_000;
/// The same for a picture that has no frame at all yet (a new session): there is nothing to open on but black, and
/// the connection's measurements and the first keyframe can take longer than a second on a slow link.
pub const FIRST_WAIT_US: u64 = 10_000_000;

/// The full-screen picture opens on a picture, never on black: a show (a new session, "Görüntüyü Yeniden Aç", the
/// tray, Ctrl+Alt+D) keeps the window hidden until a frame decoded after the request is there, or `SHOW_WAIT_US`
/// went by (then it opens on the last frame it has). The window used to open at once, and after Esc the sender is
/// paused: the window stayed black until the first new frame came. Pure, so it is tested on its own.
#[derive(Debug, Default, Clone, Copy)]
pub struct ShowGate {
    /// The frame counter when the show was asked for, and until when to wait.
    waiting: Option<(u64, u64)>,
}

impl ShowGate {
    /// The picture should open; `seq` = the frame counter now (0 = no frame yet).
    pub fn request(&mut self, seq: u64, now: u64) {
        self.waiting = Some((seq, now + if seq == 0 { FIRST_WAIT_US } else { SHOW_WAIT_US }));
    }

    /// Closed again before it opened (Esc right after the show).
    pub fn cancel(&mut self) {
        self.waiting = None;
    }

    pub fn waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// Asked while waiting: Some(true) = open now on a new frame, Some(false) = open now without one (waited long
    /// enough), None = keep waiting (or nothing was asked).
    pub fn poll(&mut self, seq: u64, now: u64) -> Option<bool> {
        let (asked_at, until) = self.waiting?;
        let fresh = seq != 0 && seq != asked_at;
        if fresh || now >= until {
            self.waiting = None;
            return Some(fresh);
        }
        None
    }
}

/// How long this PC's own pointer stays over the picture without moving before it goes away.
pub const POINTER_IDLE_US: u64 = 2_500_000;

/// This PC's own mouse pointer over the full-screen picture: it goes away after [`POINTER_IDLE_US`] without a move
/// (like a video player) and comes back with the next real move. It is only hidden while it is over the picture
/// itself: over a menu, a dialog or another window on top (the app's own window, the tray menu) it always shows.
/// Pure (no window), so it is tested on its own; the window's thread owns it.
#[derive(Debug, Default)]
pub struct PointerIdle {
    last_pos: Option<(i32, i32)>,
    last_move_us: u64,
    hidden: bool,
}

impl PointerIdle {
    /// The picture just opened: the pointer shows, the wait starts now.
    pub fn shown(&mut self, now: u64) {
        self.last_move_us = now;
        self.hidden = false;
    }

    /// A mouse message at `pos` (client pixels). True when the pointer was hidden and must show again. A message for
    /// the position it already had is not a move: Windows sends one when a window appears or goes away under a
    /// still pointer, and that must not bring the pointer back.
    pub fn moved(&mut self, pos: (i32, i32), now: u64) -> bool {
        if self.last_pos == Some(pos) {
            return false;
        }
        self.last_pos = Some(pos);
        self.last_move_us = now;
        std::mem::replace(&mut self.hidden, false)
    }

    /// Asked a few times a second. True when the pointer should be hidden now: it has not moved for a while and
    /// it is over the picture (`over_picture`), not over something on top of it.
    pub fn should_hide(&mut self, now: u64, over_picture: bool) -> bool {
        if self.hidden || !over_picture || now.saturating_sub(self.last_move_us) < POINTER_IDLE_US {
            return false;
        }
        self.hidden = true;
        true
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }
}

/// How long the other PC's pointer, drawn on the picture, stays without moving before it goes away.
pub const REMOTE_POINTER_IDLE_US: u64 = 3_000_000;

/// The other PC's pointer drawn on the picture: gone after [`REMOTE_POINTER_IDLE_US`] without a move or a new shape
/// (a still pointer in the middle of a video or a slide is in the way), back with the next move. While this side
/// controls the other PC (the pointer is the user's own here) it always shows. Pure, tested on its own.
#[derive(Debug, Default)]
pub struct RemotePointerIdle {
    last: Option<(i32, i32, u32, bool)>,
    last_move_us: u64,
}

impl RemotePointerIdle {
    /// Whether the pointer is drawn now.
    pub fn drawn(&mut self, c: CursorState, now: u64, controlling: bool) -> bool {
        let key = (c.x, c.y, c.shape_id, c.visible);
        if self.last != Some(key) {
            self.last = Some(key);
            self.last_move_us = now;
        }
        c.visible && (controlling || now.saturating_sub(self.last_move_us) < REMOTE_POINTER_IDLE_US)
    }
}

/// Esc held this long (and let go) leaves full screen while it otherwise goes to the other computer.
const ESC_HOLD_US: u64 = 1_000_000;
/// How long the notes about it stay.
const ESC_NOTE_MS: u64 = 3_000;

/// With control from here a plain Esc goes to the other computer, and whoever wants to leave full screen presses just
/// that: a note then says how, the first few times and whenever it is pressed twice in a row. Held for
/// [`ESC_HOLD_US`] it leaves full screen once it is let go (not before: the window behind would get the rest of the
/// held key).
#[derive(Debug, Default)]
struct EscKey {
    down_at: u64,
    pressed_at: u64,
    told: u32,
    ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscDoes {
    Nothing,
    /// The note: hold it to leave.
    Tell,
    /// Held long enough: the note says to let go.
    Ready,
    Leave,
}

impl EscKey {
    /// A key-down message; `repeat`: Windows repeats it while the key is held (if not, it is a new press, also when the
    /// last key-up never came here).
    fn down(&mut self, now: u64, repeat: bool) -> EscDoes {
        if self.down_at == 0 || !repeat {
            let twice = self.pressed_at > 0 && now.saturating_sub(self.pressed_at) < 1_000_000;
            (self.down_at, self.pressed_at, self.ready) = (now.max(1), now.max(1), false);
            if twice || self.told < 3 {
                self.told += 1;
                return EscDoes::Tell;
            }
        } else if !self.ready && now.saturating_sub(self.down_at) >= ESC_HOLD_US {
            self.ready = true;
            return EscDoes::Ready;
        }
        EscDoes::Nothing
    }

    fn up(&mut self, now: u64) -> EscDoes {
        // (also without the repeats, which can be turned off in Windows)
        let leave = self.ready || (self.down_at > 0 && now.saturating_sub(self.down_at) >= ESC_HOLD_US);
        self.lost();
        if leave { EscDoes::Leave } else { EscDoes::Nothing }
    }

    /// The window is not in front any more: the key-up goes elsewhere.
    fn lost(&mut self) {
        (self.down_at, self.ready) = (0, false);
    }
}

struct WindowCtx {
    shared: Arc<PresentShared>,
    resized: AtomicBool,
    /// This PC's own pointer: hidden after a while without moving.
    pointer: Mutex<PointerIdle>,
    /// The last mouse position seen (x, y packed; u64::MAX = none yet): Windows also sends WM_MOUSEMOVE when the
    /// window merely appears under a still pointer, which must not pull the other PC's pointer over.
    last_point: AtomicU64,
    /// Win / Alt pressed alone are not sent (see `ModifierGate`); only this window's thread touches it.
    gate: std::sync::Mutex<crate::input::ModifierGate>,
    /// Touch contacts that are down, by Windows' pointer id.
    slots: std::sync::Mutex<crate::input::TouchSlots>,
    /// Esc while it goes to the other computer.
    esc: std::sync::Mutex<EscKey>,
}

/// A finger or the pen on the picture (control on, both sides can): Some(result) = handled here (no mouse clicks
/// made of it); None = Windows does what it always does (an old sender: touches become mouse clicks).
unsafe fn forward_pointer(hwnd: HWND, msg: u32, wp: WPARAM, c: &WindowCtx) -> Option<LRESULT> {
    use crate::input::{pen_event, pen_phase, PF_INCONTACT};
    use duo_core::proto::PointerPhase;
    use windows::Win32::UI::Input::Pointer::{GetPointerPenInfo, GetPointerTouchInfo, GetPointerType, POINTER_PEN_INFO, POINTER_TOUCH_INFO};
    let sh = &c.shared;
    let id = (wp.0 & 0xFFFF) as u32;
    let mut kind = POINTER_INPUT_TYPE::default();
    GetPointerType(id, &mut kind).ok()?;
    let to_picture = |p: windows::Win32::Foundation::POINT| -> Option<(u16, u16)> {
        let mut p = p;
        if sh.video_rect().2 < 1.0 || !windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p).as_bool() {
            return None;
        }
        Some(crate::input::picture_point(p.x, p.y, sh.video_rect()))
    };
    if kind == PT_TOUCH && sh.touch_on.load(Ordering::Relaxed) {
        let mut ti = POINTER_TOUCH_INFO::default();
        if GetPointerTouchInfo(id, &mut ti).is_err() {
            return Some(LRESULT(0));
        }
        let flags = ti.pointerInfo.pointerFlags.0;
        let phase = match msg {
            WM_POINTERDOWN => PointerPhase::Down,
            WM_POINTERUP | WM_POINTERCAPTURECHANGED => PointerPhase::Up,
            WM_POINTERUPDATE if flags & PF_INCONTACT != 0 => PointerPhase::Move,
            _ => return Some(LRESULT(0)),
        };
        let slot = c.slots.lock().ok().and_then(|mut s| s.slot(id, phase == PointerPhase::Down));
        if let (Some(slot), Some((x, y))) = (slot, to_picture(ti.pointerInfo.ptPixelLocation)) {
            if phase == PointerPhase::Down {
                // Win / Alt held for this touch go first (like for a click)
                for ev in c.gate.lock().map(|mut g| g.flush()).unwrap_or_default() {
                    sh.send_input(ev);
                }
            }
            sh.send_input(InputEvent::Touch { id: slot, phase, x, y });
        }
        if phase == PointerPhase::Up {
            if let Ok(mut s) = c.slots.lock() {
                s.free(id);
            }
        }
        return Some(LRESULT(0));
    }
    if kind == PT_PEN && sh.pen_on.load(Ordering::Relaxed) {
        let mut pi = POINTER_PEN_INFO::default();
        if GetPointerPenInfo(id, &mut pi).is_err() {
            return Some(LRESULT(0));
        }
        let m = match msg {
            WM_POINTERDOWN => 0,
            WM_POINTERUPDATE => 1,
            WM_POINTERUP => 2,
            _ => 3,
        };
        let phase = pen_phase(m, pi.pointerInfo.pointerFlags.0);
        if let Some((x, y)) = to_picture(pi.pointerInfo.ptPixelLocation) {
            if phase == PointerPhase::Down {
                for ev in c.gate.lock().map(|mut g| g.flush()).unwrap_or_default() {
                    sh.send_input(ev);
                }
            }
            sh.send_input(pen_event(phase, x, y, pi.pressure, pi.tiltX, pi.tiltY, pi.rotation, pi.penFlags));
        }
        return Some(LRESULT(0));
    }
    None
}

/// The paths of a WM_DROPFILES drop.
unsafe fn dropped_paths(wp: WPARAM) -> Vec<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::UI::Shell::{DragFinish, DragQueryFileW, HDROP};
    let h = HDROP(wp.0 as *mut c_void);
    let n = DragQueryFileW(h, u32::MAX, None);
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let len = DragQueryFileW(h, i, None) as usize;
        let mut buf = vec![0u16; len + 1];
        let got = DragQueryFileW(h, i, Some(&mut buf)) as usize;
        if got > 0 {
            out.push(std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..got.min(len)])));
        }
    }
    DragFinish(h);
    out
}

fn pack_point(lp: LPARAM) -> u64 {
    (lp.0 as u64) & 0xFFFF_FFFF
}

/// Control on: the window's mouse and keys go to the other side. Some(result) = handled here.
unsafe fn forward_input(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, c: &WindowCtx) -> Option<LRESULT> {
    let sh = &c.shared;
    // no picture drawn yet: a position would mean nothing (and pull the other pointer into a corner)
    let no_picture = sh.video_rect().2 < 1.0;
    let point = || {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        crate::input::picture_point(x, y, sh.video_rect())
    };
    match msg {
        WM_MOUSEMOVE => {
            let p = pack_point(lp);
            let before = c.last_point.swap(p, Ordering::Relaxed);
            if before != u64::MAX && before != p && !no_picture {
                let (x, y) = point();
                sh.send_input(InputEvent::Move { x, y });
            }
            None
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let x2 = ((wp.0 >> 16) & 0xFFFF) == 2;
            let (b, down) = match msg {
                WM_LBUTTONDOWN => (0, true),
                WM_LBUTTONUP => (0, false),
                WM_RBUTTONDOWN => (1, true),
                WM_RBUTTONUP => (1, false),
                WM_MBUTTONDOWN => (2, true),
                WM_MBUTTONUP => (2, false),
                WM_XBUTTONDOWN => (if x2 { 4 } else { 3 }, true),
                _ => (if x2 { 4 } else { 3 }, false),
            };
            c.last_point.store(pack_point(lp), Ordering::Relaxed);
            if no_picture {
                return Some(LRESULT(0));
            }
            let (x, y) = point();
            if down {
                SetCapture(hwnd);
                for ev in c.gate.lock().map(|mut g| g.flush()).unwrap_or_default() {
                    sh.send_input(ev);
                }
            }
            sh.send_input(InputEvent::Button { b, down, x, y });
            // MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2: nothing held any more
            if !down && wp.0 & 0x73 == 0 {
                let _ = ReleaseCapture();
            }
            Some(LRESULT(if matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP) { 1 } else { 0 }))
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
            for ev in c.gate.lock().map(|mut g| g.flush()).unwrap_or_default() {
                sh.send_input(ev);
            }
            sh.send_input(InputEvent::Wheel { delta, h: msg == WM_MOUSEHWHEEL });
            Some(LRESULT(0))
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let vk = wp.0 as u32;
            // F2 stays here (the statistics)
            if vk != 0x71 {
                let (scan, ext) = crate::input::key_scan(vk, lp.0);
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let evs = c.gate.lock().map(|mut g| g.key(scan, ext, down)).unwrap_or_else(|_| vec![InputEvent::Key { scan, ext, down }]);
                for ev in evs {
                    sh.send_input(ev);
                }
            }
            // not here: no Alt menu, no Alt+F4 closing this window, no beeps
            Some(LRESULT(0))
        }
        WM_SYSCHAR | WM_CHAR => Some(LRESULT(0)),
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERLEAVE | WM_POINTERCAPTURECHANGED => forward_pointer(hwnd, msg, wp, c),
        WM_KILLFOCUS => {
            if let Ok(mut g) = c.gate.lock() {
                g.clear();
            }
            if let Ok(mut s) = c.slots.lock() {
                s.clear();
            }
            sh.send_input(InputEvent::Release);
            None
        }
        WM_ACTIVATE if wp.0 & 0xFFFF == 0 => {
            // WA_INACTIVE
            if let Ok(mut g) = c.gate.lock() {
                g.clear();
            }
            if let Ok(mut s) = c.slots.lock() {
                s.clear();
            }
            sh.send_input(InputEvent::Release);
            None
        }
        _ => None,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ctx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowCtx;
    if let Some(c) = ctx.as_ref() {
        if c.shared.input_on.load(Ordering::Relaxed) {
            let plain_esc = msg == WM_KEYDOWN && wp.0 == 0x1B && GetKeyState(0x10) >= 0;
            // bit 30: the key was down already
            let repeat = lp.0 & (1 << 30) != 0;
            let does = match msg {
                WM_KEYDOWN if plain_esc => c.esc.lock().map_or(EscDoes::Nothing, |mut e| e.down(now_us(), repeat)),
                // (WM_SYSKEYUP: Alt went down meanwhile)
                WM_KEYUP | WM_SYSKEYUP if wp.0 == 0x1B => c.esc.lock().map_or(EscDoes::Nothing, |mut e| e.up(now_us())),
                WM_KILLFOCUS => {
                    if let Ok(mut e) = c.esc.lock() {
                        e.lost();
                    }
                    EscDoes::Nothing
                }
                _ => EscDoes::Nothing,
            };
            match does {
                EscDoes::Nothing => {}
                EscDoes::Tell | EscDoes::Ready => {
                    let line = c.shared.esc_notes.lock().map(|n| if does == EscDoes::Tell { n.0.clone() } else { n.1.clone() }).unwrap_or_default();
                    if !line.is_empty() {
                        c.shared.show_hint(vec![line], ESC_NOTE_MS);
                    }
                }
                EscDoes::Leave => {
                    c.shared.send_input(InputEvent::Release);
                    c.shared.hidden.store(true, Ordering::Relaxed);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    return LRESULT(0);
                }
            }
            // one press is one Esc over there: a held one would close one window after the other
            if plain_esc && repeat {
                return LRESULT(0);
            }
        }
        let esc_hides = wp.0 == 0x1B && (!c.shared.input_on.load(Ordering::Relaxed) || GetKeyState(0x10) < 0);
        if c.shared.input_on.load(Ordering::Relaxed) && !(msg == WM_KEYDOWN && (wp.0 == 0x71 || esc_hides)) {
            if let Some(r) = forward_input(hwnd, msg, wp, lp, c) {
                return r;
            }
        }
        match msg {
            WM_KEYDOWN if wp.0 == 0x71 => {
                // F2: the statistics overlay on / off
                c.shared.toggle_overlay();
                return LRESULT(0);
            }
            // Esc: hide the picture (the engine tells the sender to pause). With control from here, Esc goes to the
            // other PC; Shift+Esc hides, and a plain one held for a second (`EscKey`, above).
            WM_KEYDOWN if wp.0 == 0x1B && (!c.shared.input_on.load(Ordering::Relaxed) || GetKeyState(0x10) < 0) => {
                c.shared.send_input(InputEvent::Release);
                c.shared.hidden.store(true, Ordering::Relaxed);
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            WM_CLOSE => {
                c.shared.hidden.store(true, Ordering::Relaxed);
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            WM_SIZE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
                c.resized.store(true, Ordering::Relaxed);
                c.shared.wake();
            }
            WM_MOUSEMOVE => {
                let pos = ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32);
                let back = c.pointer.lock().map(|mut p| p.moved(pos, now_us())).unwrap_or(false);
                // moved after it went away: it shows at once (WM_SETCURSOR came just before and still hid it)
                if back && !c.shared.input_on.load(Ordering::Relaxed) {
                    SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                }
            }
            // control from here: the other PC's pointer is the one drawn, this PC's own stays hidden over the picture
            WM_SETCURSOR if c.shared.input_on.load(Ordering::Relaxed) && (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                SetCursor(None);
                return LRESULT(1);
            }
            // this PC's own pointer, hidden after a while without moving (the present loop decides when)
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT && c.pointer.lock().map(|p| p.hidden()).unwrap_or(false) => {
                SetCursor(None);
                return LRESULT(1);
            }
            WM_ERASEBKGND => return LRESULT(1),
            // "Dosya Aktarımı": files dropped on the picture go to the other computer (never opened here)
            WM_DROPFILES => {
                let paths = dropped_paths(wp);
                if c.shared.files_on.load(Ordering::Relaxed) && !paths.is_empty() {
                    c.shared.drop_files(paths);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

struct SwapTarget {
    hwnd: HWND,
    swap: IDXGISwapChain2,
    rtv: Option<ID3D11RenderTargetView>,
    waitable: HANDLE,
    tearing: bool,
    w: u32,
    h: u32,
    ctx: Box<WindowCtx>,
}

unsafe fn tearing_supported(f: &IDXGIFactory2) -> bool {
    let Ok(f5) = f.cast::<IDXGIFactory5>() else { return false };
    let mut v = windows::core::BOOL(0);
    f5.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &mut v as *mut _ as *mut c_void, 4).is_ok() && v.as_bool()
}

fn swap_flags(tearing: bool) -> u32 {
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32 | if tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32 } else { 0 }
}

impl SwapTarget {
    #[allow(clippy::too_many_arguments)]
    unsafe fn create(g: &Gfx, shared: &Arc<PresentShared>, x: i32, y: i32, w: u32, h: u32, allow_tearing: bool, title: &str) -> Result<SwapTarget> {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hm = GetModuleHandleW(None)?;
        let cls = w!("DuoScreenPresent");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hm.into(),
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let title_w = windows::core::HSTRING::from(title);
        let hwnd = CreateWindowExW(
            // above everything on that monitor (it is the "display"); Esc hides it
            WS_EX_TOPMOST,
            cls,
            &title_w,
            WS_POPUP,
            x,
            y,
            w as i32,
            h as i32,
            None,
            None,
            Some(hm.into()),
            None,
        )
        .context(lang::t("görüntü penceresi açılamadı", "the picture window could not be opened"))?;
        let ctx = Box::new(WindowCtx {
            shared: shared.clone(),
            resized: AtomicBool::new(false),
            pointer: Mutex::new(PointerIdle::default()),
            last_point: AtomicU64::new(u64::MAX),
            gate: std::sync::Mutex::new(crate::input::ModifierGate::default()),
            slots: std::sync::Mutex::new(crate::input::TouchSlots::default()),
            esc: std::sync::Mutex::new(EscKey::default()),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*ctx as *const WindowCtx as isize);
        if shared.files_on.load(Ordering::Relaxed) {
            // a drop target for Explorer's files (no OLE needed: the shell hands them over as WM_DROPFILES)
            windows::Win32::UI::Shell::DragAcceptFiles(hwnd, true);
        }
        let factory: IDXGIFactory2 = g.adapter.GetParent()?;
        let tearing = allow_tearing && tearing_supported(&factory);
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: swap_flags(tearing),
            ..Default::default()
        };
        let swap1 = factory.CreateSwapChainForHwnd(&g.device, hwnd, &desc, None, None).context(lang::t("takas zinciri oluşturulamadı", "the swap chain could not be created"))?;
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        let swap: IDXGISwapChain2 = swap1.cast()?;
        let _ = swap.SetMaximumFrameLatency(1);
        let waitable = swap.GetFrameLatencyWaitableObject();
        // the window starts hidden: the present loop shows it on its first picture (`ShowGate`), and a session that
        // came back by itself after the user closed the picture (Esc) keeps it hidden until the user asks
        let mut t = SwapTarget { hwnd, swap, rtv: None, waitable, tearing, w, h, ctx };
        t.make_rtv(g)?;
        Ok(t)
    }

    /// Hides this PC's pointer once it has been still over the picture for a while. Only when the picture itself is
    /// under it (`WindowFromPoint`): a menu, a dialog or the app's window on top keeps it. With control from here
    /// the pointer is hidden over the picture anyway (WM_SETCURSOR).
    unsafe fn hide_idle_pointer(&self) {
        if self.ctx.shared.input_on.load(Ordering::Relaxed) {
            return;
        }
        let mut pt = windows::Win32::Foundation::POINT::default();
        let over = GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == self.hwnd;
        let hide = self.ctx.pointer.lock().map(|mut p| p.should_hide(now_us(), over)).unwrap_or(false);
        if hide {
            // this thread owns the window under the pointer, so the change shows at once
            SetCursor(None);
        }
    }

    unsafe fn make_rtv(&mut self, g: &Gfx) -> Result<()> {
        let bb: ID3D11Texture2D = self.swap.GetBuffer(0)?;
        let mut v = None;
        g.device.CreateRenderTargetView(&bb, None, Some(&mut v))?;
        self.rtv = v;
        Ok(())
    }

    unsafe fn resize_if_needed(&mut self, g: &Gfx) -> Result<()> {
        if !self.ctx.resized.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        let mut r = RECT::default();
        GetClientRect(self.hwnd, &mut r)?;
        let (w, h) = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
        if (w, h) == (self.w, self.h) {
            return Ok(());
        }
        self.rtv = None;
        g.ctx.OMSetRenderTargets(None, None);
        g.ctx.Flush();
        self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(swap_flags(self.tearing) as i32))?;
        self.w = w;
        self.h = h;
        self.make_rtv(g)
    }
}

impl Drop for SwapTarget {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            let _ = CloseHandle(self.waitable);
        }
    }
}

/// Starts the present thread. It runs until [`PresentShared::request_stop`].
pub fn spawn(g: Arc<Gfx>, target: Target, shared: Arc<PresentShared>) -> Result<JoinHandle<Option<Renderer>>> {
    let h = std::thread::Builder::new().name("duo-present".into()).spawn(move || {
        crate::com_init();
        let _mm = crate::sched::MmcssGuard::join("Games");
        match run(g, target, &shared) {
            Ok(r) => r,
            Err(e) => {
                if let Ok(mut s) = shared.error.lock() {
                    *s = Some(format!("{e:#}"));
                }
                None
            }
        }
    })?;
    Ok(h)
}

fn run(g: Arc<Gfx>, target: Target, shared: &Arc<PresentShared>) -> Result<Option<Renderer>> {
    let mut r = Renderer::new(g.clone())?;
    let mut swap = None;
    let mut off_rtv = None;
    let (mut tw, mut th) = match &target {
        Target::Window { x, y, width, height, allow_tearing, title } => unsafe {
            let s = SwapTarget::create(&g, shared, *x, *y, *width, *height, *allow_tearing, title)?;
            if let Ok(mut st) = shared.stats.lock() {
                st.tearing = s.tearing;
            }
            let size = (s.w, s.h);
            swap = Some(s);
            size
        },
        Target::Offscreen { width, height } => unsafe {
            let t = g.tex(*width, *height, BGRA, BIND_RT_SR)?;
            let mut v = None;
            g.device.CreateRenderTargetView(&t, None, Some(&mut v))?;
            off_rtv = v;
            r.offscreen = Some(t);
            (*width, *height)
        },
    };
    let mut last_seq = u64::MAX;
    let mut last_cursor_gen = u64::MAX;
    let mut remote_idle = RemotePointerIdle::default();
    let mut last_drawn = false;
    let mut last_overlay = (false, u64::MAX);
    let mut last_draw_us = 0u64;
    let mut last_new_us = 0u64;
    let mut late = duo_core::stages::LateWatch::default();
    // the picture was drawn before its window showed: once more, now that Windows composes it
    let mut again = false;
    let frame_seq = || shared.slots.lock().ok().and_then(|s| s.as_ref().map(|s| s.seq())).unwrap_or(0);
    // a new window opens on its first frame (unless the session starts with the picture closed)
    let mut gate = ShowGate::default();
    if !shared.hidden.load(Ordering::Relaxed) {
        gate.request(frame_seq(), now_us());
    }
    loop {
        unsafe {
            // while a show waits for its frame, its time limit is looked at often (new frames wake the loop anyway)
            let wait_ms = if gate.waiting() { 20 } else { 250 };
            let _ = MsgWaitForMultipleObjectsEx(Some(&[shared.wake]), wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        shared.heartbeat.store(now_us(), Ordering::Relaxed);
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        // show / hide also for the offscreen target (the tests close and open its "picture" like Esc would)
        if shared.show_request.swap(false, Ordering::Relaxed) {
            if shared.hidden.load(Ordering::Relaxed) {
                // not hidden any more: the session sends Resume and the sender a keyframe; the window waits for it
                shared.hidden.store(false, Ordering::Relaxed);
                gate.request(frame_seq(), now_us());
            } else if let Some(s) = swap.as_ref().filter(|_| !gate.waiting()) {
                // already open (behind something): to the front again
                unsafe {
                    let _ = SetForegroundWindow(s.hwnd);
                }
            }
        }
        if shared.hide_request.swap(false, Ordering::Relaxed) {
            shared.hidden.store(true, Ordering::Relaxed);
            gate.cancel();
            if let Some(s) = &swap {
                unsafe {
                    let _ = ShowWindow(s.hwnd, SW_HIDE);
                }
            }
        }
        if shared.hidden.load(Ordering::Relaxed) {
            // closed (also straight from the session, a session that starts closed): nothing to wait for
            gate.cancel();
            continue;
        }
        let mut opening = false;
        if gate.waiting() {
            let Some(on_frame) = gate.poll(frame_seq(), now_us()) else { continue };
            if let Ok(mut st) = shared.stats.lock() {
                if on_frame {
                    st.opened_on_frame += 1;
                } else {
                    st.opened_without_frame += 1;
                }
            }
            // drawn in this same round, and the window appears right after it: with its picture, not a black blink
            opening = true;
            last_seq = u64::MAX;
        }
        // this PC's own pointer goes away over the picture after a while without moving (like a video player)
        if let Some(s) = &swap {
            unsafe { s.hide_idle_pointer() };
        }
        if let Some(s) = swap.as_mut() {
            unsafe { s.resize_if_needed(&g)? };
            (tw, th) = (s.w, s.h);
        }
        let slots = shared.slots.lock().ok().and_then(|s| s.clone());
        let seq = slots.as_ref().map(|s| s.seq()).unwrap_or(0);
        let (mut cursor, cgen, sgen) = shared.cursor_snapshot();
        // the other PC's pointer goes away after a while without moving (unless this side controls it)
        let drawn = remote_idle.drawn(cursor, now_us(), shared.input_on.load(Ordering::Relaxed));
        cursor.visible = drawn;
        let new_frame = seq != last_seq;
        let cursor_moved = cgen != last_cursor_gen || drawn != last_drawn;
        let overlay = shared.overlay_state();
        // toggled, or new numbers while shown
        let overlay_changed = overlay.0 != last_overlay.0 || (overlay.0 && overlay.1 != last_overlay.1);
        if !new_frame && !cursor_moved && !overlay_changed && !again {
            continue;
        }
        if overlay_changed {
            last_overlay = overlay;
            r.show_overlay = overlay.0;
            if overlay.0 {
                let _ = r.update_overlay(overlay.1, &shared.overlay_lines(), (th as f32 / 1080.0).clamp(1.0, 2.0));
            }
        }
        // a pointer-only change is drawn at most every 4 ms (a 1000 Hz mouse must not mean 1000 frames/s)
        if !new_frame && !again && now_us().saturating_sub(last_draw_us) < 4_000 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            shared.wake();
            continue;
        }
        if let Some(s) = &swap {
            unsafe {
                let _ = WaitForSingleObject(s.waitable, 100);
            }
        }
        let read = slots.as_ref().and_then(|s| s.begin_read());
        let frame = match (&slots, read) {
            (Some(s), Some((i, _, _))) => Some((s.as_ref(), i)),
            _ => None,
        };
        let meta = read.map(|r| r.1);
        let source = shared.source_size.lock().map(|s| *s).unwrap_or((0, 0));
        let rtv = match (&swap, &off_rtv) {
            (Some(s), _) => s.rtv.clone(),
            (None, Some(v)) => Some(v.clone()),
            _ => None,
        };
        let Some(rtv) = rtv else { continue };
        // the shape is copied and uploaded only when it changed, not on every pointer move
        let shape = if r.cursor_stale(cursor.shape_id, sgen) { shared.shape(cursor.shape_id) } else { None };
        r.render(&rtv, tw, th, frame, cursor, shape.as_ref().map(|s| (s, sgen)), source)?;
        if let Ok(mut v) = shared.video_rect.lock() {
            *v = r.video_rect;
        }
        if let Some(s) = &swap {
            unsafe {
                let (interval, flags) = if s.tearing { (0, DXGI_PRESENT_ALLOW_TEARING) } else { (1, DXGI_PRESENT(0)) };
                let hr = s.swap.Present(interval, flags);
                if hr.is_err() {
                    return Err(anyhow!(tf!(
                        "görüntü gösterilemedi: {}",
                        "the picture could not be shown: {}",
                        crate::win_err(&windows::core::Error::from_hresult(hr))
                    )));
                }
            }
        } else {
            unsafe { g.ctx.Flush() };
        }
        again = false;
        if let Some(s) = swap.as_ref().filter(|_| opening) {
            unsafe {
                let _ = ShowWindow(s.hwnd, SW_SHOW);
                let _ = SetForegroundWindow(s.hwnd);
            }
            if let Ok(mut p) = s.ctx.pointer.lock() {
                p.shown(now_us());
            }
            again = true;
            shared.wake();
        }
        let t = now_us();
        last_draw_us = t;
        if let Ok(mut st) = shared.stats.lock() {
            // (a redraw before the first picture arrived is not a picture)
            if new_frame && meta.is_some() {
                if last_seq != u64::MAX && seq > last_seq + 1 {
                    st.skipped += seq - last_seq - 1;
                }
                st.presented += 1;
                if let Some(m) = meta.filter(|m| m.t_cap_local > 0 && t > m.t_cap_local) {
                    let l = t - m.t_cap_local;
                    st.last_latency_us = l;
                    st.latency_sum_us += l;
                    st.latency_n += 1;
                    st.latency_hist[((l / 2_000) as usize).min(31)] += 1;
                    st.late += late.is_late(l) as u64;
                    if m.t_arrived > 0 && m.t_arrived <= m.t_decoded && m.t_decoded <= t {
                        st.arrive_sum_us += m.t_arrived.saturating_sub(m.t_cap_local);
                        st.decode_sum_us += m.t_decoded - m.t_arrived;
                        st.show_sum_us += t - m.t_decoded;
                        st.stage_n += 1;
                    }
                }
                if last_new_us > 0 {
                    let gap = t - last_new_us;
                    st.max_gap_us = st.max_gap_us.max(gap);
                    st.freezes += (gap > 100_000) as u64;
                }
                last_new_us = t;
            }
            st.last_present_us = t;
        }
        last_seq = seq;
        last_cursor_gen = cgen;
        last_drawn = drawn;
    }
    if let (Some(t), Some(path)) = (&r.offscreen, shared.snapshot.lock().ok().and_then(|p| p.clone())) {
        if let Err(e) = g.save_png(t, &path) {
            if let Ok(mut s) = shared.error.lock() {
                *s = Some(tf!("PNG kaydedilemedi: {e:#}", "the PNG could not be saved: {e:#}"));
            }
        }
    }
    Ok(Some(r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::arrow_pointer;

    #[test]
    fn fit_keeps_aspect_and_centres() {
        assert_eq!(fit_rect(1920, 1080, 1920, 1080), (0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(fit_rect(1920, 1080, 2560, 1440), (0.0, 0.0, 2560.0, 1440.0));
        assert_eq!(fit_rect(1920, 1080, 1920, 1200), (0.0, 60.0, 1920.0, 1080.0), "letterbox");
        assert_eq!(fit_rect(2560, 1080, 1920, 1080), (0.0, 135.0, 1920.0, 810.0));
        assert_eq!(fit_rect(0, 0, 100, 50), (0.0, 0.0, 100.0, 50.0));
    }

    #[test]
    fn triple_buffer_never_hands_out_the_slot_being_read() {
        let Ok(g) = Gfx::best() else { return };
        let s = FrameSlots::new(&g, 64, 32).unwrap();
        let a = s.begin_write();
        s.publish(a, SlotMeta { frame_id: 1, ..Default::default() });
        let (r, m, _) = s.begin_read().unwrap();
        assert_eq!((r, m.frame_id), (a, 1));
        let b = s.begin_write();
        assert_ne!(b, a);
        s.publish(b, SlotMeta { frame_id: 2, ..Default::default() });
        let c = s.begin_write();
        assert!(c != a && c != b, "neither the newest nor the one on screen");
    }

    /// Renders a red picture and the arrow pointer offscreen and checks the pixels (no window involved).
    #[test]
    fn offscreen_render_draws_picture_and_pointer() {
        let Ok(g) = Gfx::best() else { return };
        let g = Arc::new(g);
        let mut r = match Renderer::new(g.clone()) {
            Ok(r) => r,
            Err(e) => panic!("{e:#}"),
        };
        let slots = FrameSlots::new(&g, 160, 90).unwrap();
        let red: Vec<u8> = (0..160 * 90).flat_map(|_| [0u8, 0, 255, 255]).collect();
        unsafe { g.ctx.UpdateSubresource(&slots.tex[0], 0, None, red.as_ptr() as *const c_void, 160 * 4, 0) };
        slots.publish(0, SlotMeta::default());
        let target = g.tex(320, 200, BGRA, BIND_RT_SR).unwrap();
        let mut rtv = None;
        unsafe { g.device.CreateRenderTargetView(&target, None, Some(&mut rtv)).unwrap() };
        let rtv = rtv.unwrap();
        let arrow = arrow_pointer();
        let cur = CursorState { x: 40, y: 20, visible: true, shape_id: 7 };
        r.render(&rtv, 320, 200, Some((&slots, 0)), cur, Some((&arrow, 1)), (160, 90)).unwrap();
        let (w, _, px) = g.read_bgra(&target).unwrap();
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * w as usize + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };
        // 160x90 scaled x2 into 320x180, letterboxed by 10 px top and bottom
        assert_eq!(at(160, 5)[..3], [0, 0, 0], "letterbox is black");
        assert!(at(300, 150)[2] > 240 && at(300, 150)[0] < 15, "picture is red: {:?}", at(300, 150));
        // pointer top-left at (40,20) source px -> (80, 10 + 40) target px; its outline is black, body white
        assert!(at(80, 51)[..3].iter().all(|c| *c < 40), "outline at the pointer position: {:?}", at(80, 51));
        assert!(at(84, 62)[..3].iter().all(|c| *c > 200), "white body: {:?}", at(84, 62));
        // moving the pointer keeps the uploaded image: only a new shape (generation) is uploaded again
        assert!(!r.cursor_stale(7, 1));
        r.render(&rtv, 320, 200, Some((&slots, 0)), CursorState { x: 60, ..cur }, None, (160, 90)).unwrap();
        assert!(!r.cursor_stale(7, 1), "a move needs no upload");
        assert!(r.cursor_stale(7, 2) && r.cursor_stale(8, 1));
    }

    #[test]
    fn the_opening_note_takes_the_overlay_place_for_a_while() {
        let ps = PresentShared::new().unwrap();
        ps.set_overlay_lines(vec!["stats".into()]);
        assert!(!ps.overlay_state().0, "statistics off by default");
        ps.show_hint(vec!["Esc".into()], 150);
        let (on, gen) = ps.overlay_state();
        assert!(on && gen >> 63 == 1);
        assert_eq!(ps.overlay_lines(), ["Esc"]);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(ps.overlay_state(), (false, 1), "gone by itself; the statistics count again");
        ps.toggle_overlay();
        assert_eq!(ps.overlay_lines(), ["stats"]);
        // F2 during the note: the statistics come at once
        ps.toggle_overlay();
        ps.show_hint(vec!["Esc".into()], 5000);
        ps.toggle_overlay();
        assert_eq!(ps.overlay_state(), (true, 1));
        assert_eq!(ps.overlay_lines(), ["stats"]);
        // F2 during the note with the statistics already on: the note ends, the statistics stay
        ps.show_hint(vec!["Esc".into()], 5000);
        ps.toggle_overlay();
        assert_eq!(ps.overlay_state(), (true, 1));
    }

    #[test]
    fn the_picture_opens_on_a_new_frame_or_after_a_short_wait() {
        let mut g = ShowGate::default();
        assert_eq!(g.poll(5, 0), None, "nothing asked");
        // reopened after Esc: frame 7 was the last one before; nothing newer yet
        g.request(7, 1_000);
        assert!(g.waiting());
        assert_eq!(g.poll(7, 200_000), None, "the old frame alone does not open it");
        assert_eq!(g.poll(8, 300_000), Some(true), "the keyframe after Resume does");
        assert!(!g.waiting());
        // no new frame: opens anyway (on the last frame) after the wait, not before
        g.request(8, 0);
        assert_eq!(g.poll(8, SHOW_WAIT_US - 1), None);
        assert_eq!(g.poll(8, SHOW_WAIT_US), Some(false));
        // a new session: no frame at all yet, and nothing to open on but black: a longer wait
        g.request(0, 0);
        assert_eq!(g.poll(0, 10), None);
        assert_eq!(g.poll(0, SHOW_WAIT_US * 3), None);
        assert_eq!(g.poll(1, SHOW_WAIT_US * 3), Some(true));
        g.request(0, 0);
        assert_eq!(g.poll(0, FIRST_WAIT_US), Some(false));
        // closed again before it opened
        g.request(3, 0);
        g.cancel();
        assert_eq!(g.poll(4, 10), None);
        const { assert!(SHOW_WAIT_US <= 1_500_000, "a short wait") };
    }

    /// A real window (small; run it on a desktop nobody sees): hidden until the first frame, then open with it; a second
    /// one over it, as when a session starts again, and the first one goes.
    #[test]
    #[ignore = "opens a window"]
    fn a_real_window_opens_with_its_picture() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, IsWindowVisible};
        let Ok(g) = Gfx::best() else { return };
        let g = Arc::new(g);
        let windows_now = || unsafe {
            let (mut all, mut last) = (vec![], None);
            while let Ok(w) = FindWindowExW(None, last, w!("DuoScreenPresent"), None) {
                all.push(IsWindowVisible(w).as_bool());
                last = Some(w);
            }
            all
        };
        let open = || {
            let (ps, slots) = (PresentShared::new().unwrap(), Arc::new(FrameSlots::new(&g, 320, 180).unwrap()));
            ps.set_slots(slots.clone());
            let t = Target::Window { x: 10, y: 10, width: 320, height: 200, allow_tearing: false, title: "test".into() };
            let h = spawn(g.clone(), t, ps.clone()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1_500));
            (ps, slots, h)
        };
        let check = |ps: &PresentShared| {
            let (st, e) = (*ps.stats.lock().unwrap(), ps.error.lock().unwrap().clone());
            assert!(e.is_none() && st.presented >= 1 && (st.opened_on_frame, st.opened_without_frame) == (1, 0), "{e:?} {st:?}");
        };
        let frame = |slots: &FrameSlots| {
            let i = slots.begin_write();
            slots.publish(i, SlotMeta::default());
        };
        let (a, sa, ha) = open();
        assert_eq!(windows_now(), [false], "nothing to show yet, also after more than a second");
        frame(&sa);
        a.wake();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(windows_now(), [true]);
        check(&a);
        let (b, sb, hb) = open();
        assert_eq!(windows_now().iter().filter(|v| **v).count(), 1, "the new one waits behind the scenes");
        frame(&sb);
        b.wake();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(windows_now(), [true, true]);
        check(&b);
        a.request_stop();
        ha.join().unwrap();
        assert_eq!(windows_now(), [true], "only the new one is left");
        b.request_stop();
        hb.join().unwrap();
        assert!(windows_now().is_empty());
    }

    /// Messages to a real window (run on the hidden desktop): what the other computer gets, the note, and the way out.
    #[test]
    #[ignore = "opens a window"]
    fn esc_on_a_real_window() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, IsWindowVisible, SendMessageW};
        let Ok(g) = Gfx::best() else { return };
        let g = Arc::new(g);
        let (ps, slots) = (PresentShared::new().unwrap(), Arc::new(FrameSlots::new(&g, 320, 180).unwrap()));
        ps.set_slots(slots.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        ps.set_input(Some(tx));
        ps.set_esc_notes("hold".into(), "let go".into());
        let t = Target::Window { x: 10, y: 10, width: 320, height: 200, allow_tearing: false, title: "test".into() };
        let h = spawn(g.clone(), t, ps.clone()).unwrap();
        let i = slots.begin_write();
        slots.publish(i, SlotMeta::default());
        ps.wake();
        std::thread::sleep(std::time::Duration::from_millis(1_500));
        let w = unsafe { FindWindowExW(None, None, w!("DuoScreenPresent"), None) }.unwrap();
        let seen = || unsafe { IsWindowVisible(w).as_bool() };
        assert!(seen());
        let key = |msg, bits: isize| unsafe { SendMessageW(w, msg, Some(WPARAM(0x1B)), Some(LPARAM((1 << 16) | 1 | bits))) };
        let (first, again, up) = (0, 1 << 30, (1 << 30) | (1 << 31));
        while rx.try_recv().is_ok() {}
        let got = || rx.try_iter().filter(|e| matches!(e, InputEvent::Key { .. })).collect::<Vec<_>>();
        // short: one press and one release go over, and the note shows
        key(WM_KEYDOWN, first);
        key(WM_KEYUP, up);
        assert_eq!(got(), [InputEvent::Key { scan: 1, ext: false, down: true }, InputEvent::Key { scan: 1, ext: false, down: false }]);
        assert!(seen() && ps.overlay_lines() == ["hold"]);
        // held: still one press, then the other note, and letting go leaves
        key(WM_KEYDOWN, first);
        for _ in 0..12 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            key(WM_KEYDOWN, again);
        }
        assert_eq!(got(), [InputEvent::Key { scan: 1, ext: false, down: true }]);
        assert!(seen() && ps.overlay_lines() == ["let go"]);
        key(WM_KEYUP, up);
        assert!(!seen() && ps.hidden.load(Ordering::Relaxed));
        assert!(rx.try_iter().any(|e| e == InputEvent::Release), "nothing stays pressed over there");
        ps.request_stop();
        h.join().unwrap();
    }

    #[test]
    fn esc_goes_over_and_leaves_when_held() {
        use EscDoes::*;
        let (mut e, s) = (EscKey::default(), 1_000_000u64);
        // a short press: a note, nothing else, the first three times
        for i in 0..3u64 {
            let t = (1 + i * 10) * s;
            assert_eq!(e.down(t, false), Tell);
            assert_eq!(e.down(t + 500_000, true), Nothing, "Windows repeats a held key");
            assert_eq!(e.up(t + 600_000), Nothing);
        }
        assert_eq!((e.down(40 * s, false), e.up(40 * s + 90_000)), (Nothing, Nothing), "known by now");
        // pressed again at once: whoever wants out does that
        assert_eq!((e.down(40 * s + 400_000, false), e.up(40 * s + 500_000)), (Tell, Nothing));
        // held: told to let go, once, and then it leaves
        assert_eq!(e.down(60 * s, false), Nothing);
        assert_eq!(e.down(60 * s + ESC_HOLD_US - 1, true), Nothing);
        assert_eq!(e.down(60 * s + ESC_HOLD_US, true), Ready);
        assert_eq!(e.down(63 * s, true), Nothing);
        assert_eq!(e.up(63 * s), Leave);
        assert_eq!(e.up(64 * s), Nothing, "a key-up without its key-down (Shift+Esc)");
        // without the repeats it leaves as well
        assert_eq!((e.down(65 * s, false), e.up(65 * s + ESC_HOLD_US)), (Nothing, Leave));
        // the window lost the front meanwhile: the next press is a new one
        e.down(70 * s, false);
        e.down(72 * s, true);
        e.lost();
        assert_eq!(e.up(72 * s), Nothing);
        // the key-up never came: a new press later is short again, not held since then
        assert_eq!(e.down(80 * s, false), Nothing);
        assert_eq!((e.down(90 * s, false), e.up(90 * s + 100_000)), (Nothing, Nothing));
    }

    #[test]
    fn this_pcs_pointer_goes_away_when_still_and_comes_back_when_moved() {
        let mut p = PointerIdle::default();
        p.shown(1_000_000);
        assert!(!p.should_hide(1_000_000 + POINTER_IDLE_US - 1, true), "not yet");
        assert!(!p.should_hide(1_000_000 + POINTER_IDLE_US, false), "never over a menu or a window on top");
        assert!(p.should_hide(1_000_000 + POINTER_IDLE_US, true));
        assert!(p.hidden());
        assert!(!p.should_hide(9_000_000, true), "hidden once, not again and again");
        // a move brings it back and the wait starts again
        assert!(p.moved((10, 10), 9_000_000));
        assert!(!p.hidden());
        assert!(!p.should_hide(9_000_000 + POINTER_IDLE_US - 1, true));
        assert!(p.should_hide(9_000_000 + POINTER_IDLE_US, true));
        // Windows' message for a still pointer (a window appeared under it) is not a move
        assert!(!p.moved((10, 10), 20_000_000));
        assert!(p.hidden(), "stays hidden");
        assert!(p.moved((11, 10), 20_000_000), "one pixel is a move");
        // a move while shown keeps it shown and restarts the wait
        assert!(!p.moved((12, 10), 21_000_000));
        assert!(!p.should_hide(21_000_000 + POINTER_IDLE_US - 1, true));
        // the picture opened again (after Esc): it shows, the wait starts again
        assert!(p.should_hide(30_000_000, true));
        p.shown(30_000_000);
        assert!(!p.hidden() && !p.should_hide(30_000_000 + 1_000_000, true));
    }

    #[test]
    fn the_shape_counter_changes_only_with_shapes() {
        let s = PresentShared::new().unwrap();
        let (_, g0, s0) = s.cursor_snapshot();
        // (the other PC's pointer: see `the_remote_pointer_goes_away_when_still`)
        s.set_cursor(CursorState { x: 5, y: 5, visible: true, shape_id: 1 });
        let (_, g1, s1) = s.cursor_snapshot();
        assert!(g1 > g0 && s1 == s0, "a move redraws but uploads nothing");
        s.add_shape(1, arrow_pointer());
        let (_, g2, s2) = s.cursor_snapshot();
        assert!(g2 > g1 && s2 > s1);
        assert!(s.shape(1).is_some() && s.shape(2).is_none());
    }

    #[test]
    fn the_remote_pointer_goes_away_when_still() {
        let mut p = RemotePointerIdle::default();
        let c = CursorState { x: 10, y: 10, visible: true, shape_id: 1 };
        assert!(p.drawn(c, 0, false));
        assert!(p.drawn(c, REMOTE_POINTER_IDLE_US - 1, false));
        assert!(!p.drawn(c, REMOTE_POINTER_IDLE_US, false), "still for 3 s: gone");
        assert!(p.drawn(c, REMOTE_POINTER_IDLE_US * 5, true), "this side controls: always drawn");
        let moved = CursorState { x: 11, ..c };
        assert!(p.drawn(moved, REMOTE_POINTER_IDLE_US * 6, false), "a move brings it back");
        assert!(p.drawn(CursorState { shape_id: 2, ..moved }, REMOTE_POINTER_IDLE_US * 7 + 10, false), "a new shape too");
        assert!(!p.drawn(CursorState { visible: false, ..moved }, REMOTE_POINTER_IDLE_US * 8, false), "off that screen: not drawn");
    }
}
