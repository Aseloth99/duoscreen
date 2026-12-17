//! "Diğer Bilgisayardan Kontrol": the receiver's mouse and keyboard on the shared screen.
//!
//! Receiver: the full-screen window turns its mouse and key messages into `InputEvent`s, positions as 0..=65535
//! across the picture (`picture_point`), so neither side's resolution or scaling matters.
//! Sender: `Injector` plays them with SendInput, positions mapped onto the shared monitor (`source_pixel`, then
//! `desktop_abs`). It remembers what the other side holds down and lets go of all of it when told so (the picture
//! lost the focus) and when it is dropped (the session ended), so a lost connection never leaves a key or a button
//! stuck. Windows' own rules stay: injected input does not reach programs running as administrator (unless DuoScreen
//! does too) nor the secure desktop (UAC prompt, lock screen, Ctrl+Alt+Del).
//!
//! Touch and pen (when both sides can, `PeerCaps::touch` / `pen`): the receiver's window takes WM_POINTER messages
//! for its fingers and its pen (`TouchSlots`, `pen_event`), the sender plays them with Windows' synthetic pointer
//! devices (`SystemPointers`: CreateSyntheticPointerDevice + InjectSyntheticPointerInput, Windows 10 1809+; touch
//! falls back to InjectTouchInput). `PointerMapper` keeps every contact that is down and the pen's state, so a lost
//! focus or the end of the session lifts every finger and takes the pen away, like held keys.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use duo_core::proto::{InputEvent, PointerPhase, MAX_TOUCHES};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::{HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT, POINTER_FEEDBACK_MODE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAGS, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO, TOUCH_FEEDBACK_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, PEN_MASK_PRESSURE, PEN_MASK_ROTATION, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_DIGITIZER, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION,
    TOUCH_MASK_PRESSURE,
};

/// A desktop rectangle in physical pixels: (x, y, width, height).
pub type Rect = (i32, i32, u32, u32);

/// Marks the input DuoScreen plays (dwExtraInfo), "DUOS".
pub const EXTRA_INFO: usize = 0x4455_4F53;

/// Receiver: the client pixel (x, y) as 0..=65535 across the picture drawn at `video` (x, y, w, h in client pixels);
/// outside the picture (black bars) it sticks to the nearest edge.
pub fn picture_point(x: i32, y: i32, video: (f32, f32, f32, f32)) -> (u16, u16) {
    let f = |p: i32, o: f32, size: f32| -> u16 {
        if size < 1.0 {
            return 0;
        }
        let v = ((p as f32 + 0.5 - o) / size * 65536.0).floor();
        v.clamp(0.0, 65535.0) as u16
    };
    (f(x, video.0, video.2), f(y, video.1, video.3))
}

/// Sender: the pixel of the shared monitor `rect` that (x, y) (0..=65535 across the picture) points at.
pub fn source_pixel(x: u16, y: u16, rect: Rect) -> (i32, i32) {
    (rect.0 + ((x as u64 * rect.2 as u64) >> 16) as i32, rect.1 + ((y as u64 * rect.3 as u64) >> 16) as i32)
}

/// A desktop pixel as SendInput's absolute position over the virtual desktop `virt` (MOUSEEVENTF_VIRTUALDESK): the
/// smallest value Windows maps back to exactly this pixel (it scales by size / 65536, floored or rounded).
pub fn desktop_abs(px: i32, py: i32, virt: Rect) -> (i32, i32) {
    let f = |p: i32, o: i32, size: u32| -> i32 {
        let size = size.max(1) as i64;
        let rel = (p as i64 - o as i64).clamp(0, size - 1);
        ((rel * 65536 + size - 1) / size).min(65535) as i32
    };
    (f(px, virt.0, virt.2), f(py, virt.1, virt.3))
}

/// One input as SendInput (or, for touch and the pen, the pointer injection) takes it (kept apart from the API for
/// the tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// To normalised virtual-desktop coordinates (0..=65535).
    MoveAbs { x: i32, y: i32 },
    Button { b: u8, down: bool },
    Wheel { delta: i16, h: bool },
    Key { scan: u16, ext: bool, down: bool },
    /// One frame of touch contacts or of the pen.
    Pointer(PtrFrame),
}

/// POINTER_FLAG_* values (winuser.h), kept here so the frames can be checked without the API.
pub const PF_NEW: u32 = 0x1;
pub const PF_INRANGE: u32 = 0x2;
pub const PF_INCONTACT: u32 = 0x4;
pub const PF_PRIMARY: u32 = 0x2000;
pub const PF_CONFIDENCE: u32 = 0x4000;
pub const PF_CANCELED: u32 = 0x8000;
pub const PF_DOWN: u32 = 0x1_0000;
pub const PF_UPDATE: u32 = 0x2_0000;
pub const PF_UP: u32 = 0x4_0000;

/// One touch contact or the pen in a frame, at a desktop pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Contact {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    /// POINTER_FLAG_* bits.
    pub flags: u32,
    /// Pen only: 0..=1024, degrees, PEN_FLAG_* bits.
    pub pressure: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub rotation: u32,
    pub pen_flags: u32,
}

/// What one injection call plays: every finger that touches (touch frames carry them all) or the pen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtrFrame {
    pub pen: bool,
    pub contacts: Vec<Contact>,
}

const TOUCH_HELD: u32 = PF_INRANGE | PF_INCONTACT | PF_UPDATE;

/// The pen while it is in range of the receiver's screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PenState {
    at: (i32, i32),
    contact: bool,
}

/// Touch contacts and the pen from the other side, as frames for the injection API, and what is held.
#[derive(Debug, Default)]
pub struct PointerMapper {
    /// Contacts that touch now: id -> desktop pixel.
    touches: BTreeMap<u8, (i32, i32)>,
    /// The contact that went down first while no other touched (Windows' primary pointer).
    primary: Option<u8>,
    pen: Option<PenState>,
}

impl PointerMapper {
    fn touch_frame(&self, id: u8, own: u32) -> PtrFrame {
        let contacts = self
            .touches
            .iter()
            .map(|(&i, &(x, y))| {
                let mut flags = if i == id { own } else { TOUCH_HELD };
                if self.primary == Some(i) {
                    flags |= PF_PRIMARY;
                }
                Contact { id: i as u32, x, y, flags: flags | PF_CONFIDENCE, ..Default::default() }
            })
            .collect();
        PtrFrame { pen: false, contacts }
    }

    fn touch(&mut self, id: u8, phase: PointerPhase, at: (i32, i32)) -> Vec<PtrFrame> {
        if id >= MAX_TOUCHES {
            return vec![];
        }
        match phase {
            PointerPhase::Down if !self.touches.contains_key(&id) => {
                if self.touches.is_empty() {
                    self.primary = Some(id);
                }
                self.touches.insert(id, at);
                vec![self.touch_frame(id, PF_DOWN | PF_INRANGE | PF_INCONTACT)]
            }
            // a second "down" of a contact that already touches is a move
            PointerPhase::Down | PointerPhase::Move if self.touches.contains_key(&id) => {
                self.touches.insert(id, at);
                vec![self.touch_frame(id, TOUCH_HELD)]
            }
            PointerPhase::Up if self.touches.contains_key(&id) => {
                self.touches.insert(id, at);
                let f = self.touch_frame(id, PF_UP);
                self.touches.remove(&id);
                if self.primary == Some(id) {
                    self.primary = None;
                }
                vec![f]
            }
            // a move or a lift of a contact this side never saw go down, hover / leave (touch has none): dropped
            _ => vec![],
        }
    }

    fn pen_frame(at: (i32, i32), flags: u32, ev: &InputEvent) -> PtrFrame {
        let (pressure, tilt_x, tilt_y, rotation, buttons) = match *ev {
            InputEvent::Pen { pressure, tilt_x, tilt_y, rotation, buttons, .. } => (pressure, tilt_x, tilt_y, rotation, buttons),
            _ => (0, 0, 0, 0, 0),
        };
        let touching = flags & PF_INCONTACT != 0;
        let c = Contact {
            id: 0,
            x: at.0,
            y: at.1,
            flags: flags | PF_PRIMARY | PF_CONFIDENCE,
            pressure: if touching { pressure.min(1024) as u32 } else { 0 },
            tilt_x: (tilt_x as i32).clamp(-90, 90),
            tilt_y: (tilt_y as i32).clamp(-90, 90),
            rotation: (rotation % 360) as u32,
            pen_flags: (buttons & 0x7) as u32,
        };
        PtrFrame { pen: true, contacts: vec![c] }
    }

    fn pen(&mut self, ev: &InputEvent, phase: PointerPhase, at: (i32, i32)) -> Vec<PtrFrame> {
        let mut out = vec![];
        match phase {
            PointerPhase::Hover => {
                if self.pen.is_some_and(|p| p.contact) {
                    // the lift was lost: the pen comes up first
                    out.push(Self::pen_frame(at, PF_INRANGE | PF_UP, ev));
                }
                self.pen = Some(PenState { at, contact: false });
                out.push(Self::pen_frame(at, PF_INRANGE | PF_UPDATE, ev));
            }
            PointerPhase::Down | PointerPhase::Move => {
                let down = !self.pen.is_some_and(|p| p.contact);
                self.pen = Some(PenState { at, contact: true });
                out.push(Self::pen_frame(at, PF_INRANGE | PF_INCONTACT | if down { PF_DOWN } else { PF_UPDATE }, ev));
            }
            PointerPhase::Up => {
                if let Some(p) = self.pen.as_mut().filter(|p| p.contact) {
                    p.contact = false;
                    p.at = at;
                    out.push(Self::pen_frame(at, PF_INRANGE | PF_UP, ev));
                }
            }
            PointerPhase::Leave => out = self.pen_away(Some(at), 0),
        }
        out
    }

    /// The pen goes out of range (lifted first if it touched); `extra` is added to the lift (PF_CANCELED).
    fn pen_away(&mut self, at: Option<(i32, i32)>, extra: u32) -> Vec<PtrFrame> {
        let Some(p) = self.pen.take() else { return vec![] };
        let at = at.unwrap_or(p.at);
        let none = InputEvent::Release;
        let mut out = vec![];
        if p.contact {
            out.push(Self::pen_frame(at, PF_INRANGE | PF_UP | extra, &none));
        }
        // a frame without "in range" takes the pen away
        out.push(Self::pen_frame(at, PF_UPDATE, &none));
        out
    }

    /// Every finger up (cancelled: an app drops the gesture) and the pen away.
    pub fn release_all(&mut self) -> Vec<PtrFrame> {
        let mut out = vec![];
        if !self.touches.is_empty() {
            let primary = self.primary;
            let contacts = self
                .touches
                .iter()
                .map(|(&i, &(x, y))| Contact {
                    id: i as u32,
                    x,
                    y,
                    flags: PF_UP | PF_CANCELED | PF_CONFIDENCE | if primary == Some(i) { PF_PRIMARY } else { 0 },
                    ..Default::default()
                })
                .collect();
            out.push(PtrFrame { pen: false, contacts });
            self.touches.clear();
            self.primary = None;
        }
        out.extend(self.pen_away(None, PF_CANCELED));
        out
    }

    /// A finger touches or the pen is down / in range.
    pub fn holding(&self) -> bool {
        !self.touches.is_empty() || self.pen.is_some()
    }
}

/// Turns the receiver's events into inputs and keeps track of what is held down.
pub struct Mapper {
    rect: Rect,
    virt: Rect,
    keys: BTreeSet<(u16, bool)>,
    buttons: u8,
    last_move: Option<(i32, i32)>,
    ptr: PointerMapper,
}

impl Mapper {
    pub fn new(rect: Rect, virt: Rect) -> Mapper {
        Mapper { rect, virt, keys: BTreeSet::new(), buttons: 0, last_move: None, ptr: PointerMapper::default() }
    }

    /// The shared monitor or the desktop around it changed (a monitor added, moved, a new resolution): positions
    /// are mapped onto the new layout from now on.
    pub fn set_area(&mut self, rect: Rect, virt: Rect) {
        self.rect = rect;
        self.virt = virt;
        self.last_move = None;
    }

    pub fn area(&self) -> (Rect, Rect) {
        (self.rect, self.virt)
    }

    /// `force`: also when the position did not change. A click or a wheel turn must land where the other side's
    /// pointer is, and this PC's own mouse may have moved the pointer since the last position was played.
    fn move_to(&mut self, x: u16, y: u16, force: bool, out: &mut Vec<Out>) {
        let (px, py) = source_pixel(x, y, self.rect);
        let (ax, ay) = desktop_abs(px, py, self.virt);
        if force || self.last_move != Some((ax, ay)) {
            self.last_move = Some((ax, ay));
            out.push(Out::MoveAbs { x: ax, y: ay });
        }
    }

    pub fn map(&mut self, ev: &InputEvent) -> Vec<Out> {
        let mut out = vec![];
        match *ev {
            InputEvent::Move { x, y } => self.move_to(x, y, false, &mut out),
            InputEvent::Button { b, down, x, y } => {
                if b > 4 {
                    return out;
                }
                let bit = 1u8 << b;
                // a press seen twice is one press; a release of a button this side never pressed is dropped
                let held = self.buttons & bit != 0;
                self.move_to(x, y, down && !held, &mut out);
                if down != held {
                    self.buttons ^= bit;
                    out.push(Out::Button { b, down });
                }
            }
            InputEvent::Wheel { delta, h } => {
                if delta != 0 {
                    // the wheel turns what is under the pointer: put it back where the other side left it
                    if let Some((x, y)) = self.last_move {
                        out.push(Out::MoveAbs { x, y });
                    }
                    out.push(Out::Wheel { delta, h });
                }
            }
            InputEvent::Key { scan, ext, down } => {
                if scan == 0 || scan > 0xFF {
                    return out;
                }
                // key repeat = more presses; a release of a key this side never pressed is dropped
                if down {
                    self.keys.insert((scan, ext));
                } else if !self.keys.remove(&(scan, ext)) {
                    return out;
                }
                out.push(Out::Key { scan, ext, down });
            }
            InputEvent::Release => out = self.release_all(),
            InputEvent::Touch { id, phase, x, y } => {
                let at = source_pixel(x, y, self.rect);
                out.extend(self.ptr.touch(id, phase, at).into_iter().map(Out::Pointer));
            }
            InputEvent::Pen { phase, x, y, .. } => {
                let at = source_pixel(x, y, self.rect);
                out.extend(self.ptr.pen(ev, phase, at).into_iter().map(Out::Pointer));
            }
        }
        out
    }

    /// Lets go of every key and button held from the other side, lifts every finger and takes the pen away.
    pub fn release_all(&mut self) -> Vec<Out> {
        let mut out: Vec<Out> = std::mem::take(&mut self.keys).into_iter().rev().map(|(scan, ext)| Out::Key { scan, ext, down: false }).collect();
        for b in 0..5u8 {
            if self.buttons & (1 << b) != 0 {
                out.push(Out::Button { b, down: false });
            }
        }
        self.buttons = 0;
        out.extend(self.ptr.release_all().into_iter().map(Out::Pointer));
        out
    }

    pub fn holding(&self) -> bool {
        self.buttons != 0 || !self.keys.is_empty() || self.ptr.holding()
    }
}

/// The virtual desktop (all monitors) in physical pixels, as SendInput's absolute positions see it.
pub fn virtual_desktop() -> Rect {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
        )
    }
}

/// Plays the receiver's input on this PC (or, in tests, writes down what it would play).
pub struct Injector {
    map: Mapper,
    log: Option<Arc<Mutex<Vec<Out>>>>,
    /// Touch and pen frames go here.
    sink: Box<dyn PointerSink>,
    pub played: u64,
}

impl Injector {
    /// `rect`: the shared monitor. With `log`, nothing is played: the inputs are only written down (the loopback
    /// test, which shares a synthetic picture, must never move this PC's mouse).
    pub fn new(rect: Rect, log: Option<Arc<Mutex<Vec<Out>>>>) -> Injector {
        let sink: Box<dyn PointerSink> = if log.is_some() { Box::new(NoPointers) } else { Box::new(SystemPointers::default()) };
        Self::with_sink(rect, log, sink)
    }

    /// Touch and pen frames go to `sink` (tests: a fake that writes them down); with `log` nothing else is played.
    pub fn with_sink(rect: Rect, log: Option<Arc<Mutex<Vec<Out>>>>, sink: Box<dyn PointerSink>) -> Injector {
        let virt = if log.is_some() { rect } else { virtual_desktop() };
        Injector { map: Mapper::new(rect, virt), log, sink, played: 0 }
    }

    pub fn handle(&mut self, ev: &InputEvent) {
        let out = self.map.map(ev);
        self.play(&out);
    }

    /// Lets go of every key and button held from the other side now (the link went quiet, the picture was hidden).
    pub fn release_all(&mut self) {
        let out = self.map.release_all();
        self.play(&out);
    }

    pub fn holding(&self) -> bool {
        self.map.holding()
    }

    /// The shared monitor is now at `rect` (capture opened again, the layout changed); the desktop around it is read
    /// again too. True when anything moved.
    pub fn set_area(&mut self, rect: Rect) -> bool {
        let virt = if self.log.is_some() { rect } else { virtual_desktop() };
        if self.map.area() == (rect, virt) {
            return false;
        }
        self.map.set_area(rect, virt);
        true
    }

    fn play(&mut self, out: &[Out]) {
        if out.is_empty() {
            return;
        }
        self.played += out.len() as u64;
        if let Some(l) = &self.log {
            if let Ok(mut l) = l.lock() {
                l.extend_from_slice(out);
            }
            for o in out {
                if let Out::Pointer(f) = o {
                    self.sink.inject(f);
                }
            }
            return;
        }
        // in order: mouse and keys in one SendInput up to each touch / pen frame
        let mut inputs: Vec<INPUT> = vec![];
        let flush = |inputs: &mut Vec<INPUT>| {
            if !inputs.is_empty() {
                unsafe {
                    SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
                }
                inputs.clear();
            }
        };
        for o in out {
            match o {
                Out::Pointer(f) => {
                    flush(&mut inputs);
                    self.sink.inject(f);
                }
                o => inputs.extend(to_input(o)),
            }
        }
        flush(&mut inputs);
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        let out = self.map.release_all();
        self.play(&out);
    }
}

fn to_input(o: &Out) -> Option<INPUT> {
    let mouse = |dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: EXTRA_INFO } },
    };
    Some(match *o {
        Out::Pointer(_) => return None,
        Out::MoveAbs { x, y } => mouse(x, y, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        Out::Button { b, down } => {
            let (flags, data) = match (b, down) {
                (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                (0, false) => (MOUSEEVENTF_LEFTUP, 0),
                (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
                (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                (3, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 1),
                (_, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 2),
            };
            mouse(0, 0, data, flags)
        }
        Out::Wheel { delta, h } => mouse(0, 0, delta as i32, if h { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL }),
        Out::Key { scan, ext, down } => {
            let mut flags = KEYEVENTF_SCANCODE;
            if ext {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: EXTRA_INFO } },
            }
        }
    })
}

// ------------------------------------------------------------------------------------------------ touch and pen

/// Where touch and pen frames are played: Windows' pointer injection, or (tests) a fake that writes them down.
pub trait PointerSink: Send {
    /// Plays one frame; false = Windows refused it (the session goes on, mouse and keys still work).
    fn inject(&mut self, frame: &PtrFrame) -> bool;
}

/// Plays nothing (the loopback check, which must never touch this PC's input).
pub struct NoPointers;

impl PointerSink for NoPointers {
    fn inject(&mut self, _: &PtrFrame) -> bool {
        true
    }
}

type CreateDeviceFn = unsafe extern "system" fn(POINTER_INPUT_TYPE, u32, POINTER_FEEDBACK_MODE) -> HSYNTHETICPOINTERDEVICE;
type InjectFn = unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE, *const POINTER_TYPE_INFO, u32) -> windows::core::BOOL;
type DestroyDeviceFn = unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE);

/// The synthetic pointer API (Windows 10 1809+), looked up at run time: on an older Windows it is simply missing
/// (an import would stop the whole app from starting there).
struct SyntheticApi {
    create: CreateDeviceFn,
    inject: InjectFn,
    destroy: DestroyDeviceFn,
}

fn synthetic_api() -> Option<&'static SyntheticApi> {
    static API: std::sync::OnceLock<Option<SyntheticApi>> = std::sync::OnceLock::new();
    API.get_or_init(|| unsafe {
        let user32 = GetModuleHandleW(windows::core::w!("user32.dll")).ok()?;
        let create = GetProcAddress(user32, windows::core::s!("CreateSyntheticPointerDevice"))?;
        let inject = GetProcAddress(user32, windows::core::s!("InjectSyntheticPointerInput"))?;
        let destroy = GetProcAddress(user32, windows::core::s!("DestroySyntheticPointerDevice"))?;
        Some(SyntheticApi {
            create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDeviceFn>(create),
            inject: std::mem::transmute::<unsafe extern "system" fn() -> isize, InjectFn>(inject),
            destroy: std::mem::transmute::<unsafe extern "system" fn() -> isize, DestroyDeviceFn>(destroy),
        })
    })
    .as_ref()
}

/// Sender: what this PC can play: (touch, pen). Touch always (InjectTouchInput is there since Windows 8); the pen
/// needs the synthetic pointer API.
pub fn can_inject() -> (bool, bool) {
    (true, synthetic_api().is_some())
}

/// Receiver: what this PC's screen has: (touch, pen) digitizers.
pub fn digitizers() -> (bool, bool) {
    let d = unsafe { GetSystemMetrics(SM_DIGITIZER) } as u32;
    // NID_INTEGRATED_TOUCH | NID_EXTERNAL_TOUCH, NID_INTEGRATED_PEN | NID_EXTERNAL_PEN
    (d & 0x3 != 0, d & 0xC != 0)
}

struct Device(HSYNTHETICPOINTERDEVICE);

impl Drop for Device {
    fn drop(&mut self) {
        if let Some(api) = synthetic_api() {
            unsafe { (api.destroy)(self.0) };
        }
    }
}

fn pointer_info(kind: POINTER_INPUT_TYPE, c: &Contact) -> POINTER_INFO {
    POINTER_INFO {
        pointerType: kind,
        pointerId: c.id,
        pointerFlags: POINTER_FLAGS(c.flags),
        ptPixelLocation: windows::Win32::Foundation::POINT { x: c.x, y: c.y },
        ..Default::default()
    }
}

fn touch_info(c: &Contact) -> POINTER_TOUCH_INFO {
    POINTER_TOUCH_INFO {
        pointerInfo: pointer_info(PT_TOUCH, c),
        touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_ORIENTATION | TOUCH_MASK_PRESSURE,
        rcContact: windows::Win32::Foundation::RECT { left: c.x - 2, top: c.y - 2, right: c.x + 2, bottom: c.y + 2 },
        orientation: 90,
        pressure: 32000,
        ..Default::default()
    }
}

fn pen_info(c: &Contact) -> POINTER_PEN_INFO {
    POINTER_PEN_INFO {
        pointerInfo: pointer_info(PT_PEN, c),
        penFlags: c.pen_flags,
        penMask: PEN_MASK_PRESSURE | PEN_MASK_ROTATION | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
        pressure: c.pressure,
        rotation: c.rotation,
        tiltX: c.tilt_x,
        tiltY: c.tilt_y,
    }
}

/// Windows' pointer injection. The devices are made on the first frame that needs them (on the thread that plays
/// the input) and removed when this is dropped.
#[derive(Default)]
pub struct SystemPointers {
    touch: Option<Device>,
    pen: Option<Device>,
    /// No synthetic touch device: InjectTouchInput (set up once).
    legacy_touch: bool,
    /// Making a device failed: not tried again in this session.
    touch_failed: bool,
    pen_failed: bool,
}

// SAFETY: the device handles are only used by the thread that owns this (the sender's session loop).
unsafe impl Send for SystemPointers {}

impl SystemPointers {
    fn device(api: &SyntheticApi, kind: POINTER_INPUT_TYPE, max: u32) -> Option<Device> {
        let h = unsafe { (api.create)(kind, max, POINTER_FEEDBACK_DEFAULT) };
        (!h.is_invalid()).then_some(Device(h))
    }

    fn inject_touch(&mut self, f: &PtrFrame) -> bool {
        let infos: Vec<POINTER_TOUCH_INFO> = f.contacts.iter().map(touch_info).collect();
        if self.touch.is_none() && !self.legacy_touch && !self.touch_failed {
            self.touch = synthetic_api().and_then(|api| Self::device(api, PT_TOUCH, MAX_TOUCHES as u32));
            if self.touch.is_none() {
                self.legacy_touch = unsafe { InitializeTouchInjection(MAX_TOUCHES as u32, TOUCH_FEEDBACK_DEFAULT).is_ok() };
                self.touch_failed = !self.legacy_touch;
            }
        }
        if let (Some(d), Some(api)) = (&self.touch, synthetic_api()) {
            let types: Vec<POINTER_TYPE_INFO> =
                infos.iter().map(|t| POINTER_TYPE_INFO { r#type: PT_TOUCH, Anonymous: POINTER_TYPE_INFO_0 { touchInfo: *t } }).collect();
            return unsafe { (api.inject)(d.0, types.as_ptr(), types.len() as u32).as_bool() };
        }
        self.legacy_touch && unsafe { InjectTouchInput(&infos).is_ok() }
    }

    fn inject_pen(&mut self, f: &PtrFrame) -> bool {
        if self.pen.is_none() && !self.pen_failed {
            self.pen = synthetic_api().and_then(|api| Self::device(api, PT_PEN, 1));
            self.pen_failed = self.pen.is_none();
        }
        let (Some(d), Some(api)) = (&self.pen, synthetic_api()) else { return false };
        let types: Vec<POINTER_TYPE_INFO> =
            f.contacts.iter().map(|c| POINTER_TYPE_INFO { r#type: PT_PEN, Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info(c) } }).collect();
        unsafe { (api.inject)(d.0, types.as_ptr(), types.len() as u32).as_bool() }
    }
}

impl PointerSink for SystemPointers {
    fn inject(&mut self, f: &PtrFrame) -> bool {
        if f.contacts.is_empty() {
            return true;
        }
        let _ = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if f.pen {
            self.inject_pen(f)
        } else {
            self.inject_touch(f)
        }
    }
}

/// `duoscreen-cli input selftest`: makes the synthetic pen, plays one hover-only move where the mouse pointer
/// already is (no touch, no click: nothing on the desktop reacts) and takes the pen away again, then removes the
/// device. Ok(what happened) or Err(what failed).
pub fn pen_selftest() -> Result<String, String> {
    let api = synthetic_api().ok_or_else(|| {
        duo_core::lang::t("CreateSyntheticPointerDevice yok (Windows 10 1809 ve sonrası gerekir)", "no CreateSyntheticPointerDevice (needs Windows 10 1809 or later)").to_string()
    })?;
    let _ = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut pt = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut pt) }.map_err(|e| format!("GetCursorPos: {e}"))?;
    let dev = SystemPointers::device(api, PT_PEN, 1).ok_or_else(|| format!("CreateSyntheticPointerDevice(PT_PEN): {}", windows::core::Error::from_thread()))?;
    let frame = |flags: u32| {
        let c = Contact { id: 0, x: pt.x, y: pt.y, flags: flags | PF_PRIMARY | PF_CONFIDENCE, ..Default::default() };
        POINTER_TYPE_INFO { r#type: PT_PEN, Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info(&c) } }
    };
    let hover = frame(PF_INRANGE | PF_UPDATE);
    let ok = unsafe { (api.inject)(dev.0, &hover, 1).as_bool() };
    let err = (!ok).then(windows::core::Error::from_thread);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let away = frame(PF_UPDATE);
    let ok2 = unsafe { (api.inject)(dev.0, &away, 1).as_bool() };
    drop(dev);
    match (ok, ok2) {
        (true, true) => Ok(duo_core::tf!(
            "kalem cihazı oluşturuldu, ({}, {}) üzerinde havada bir hareket oynatıldı, kalem kaldırıldı, cihaz silindi",
            "pen device made, one hover move played at ({}, {}), the pen taken away, the device removed",
            pt.x,
            pt.y
        )),
        _ => Err(duo_core::tf!(
            "InjectSyntheticPointerInput reddedildi: {}",
            "InjectSyntheticPointerInput refused: {}",
            err.map(|e| e.to_string()).unwrap_or_else(|| duo_core::lang::t("kaldırma çerçevesi", "the lift frame").to_string())
        )),
    }
}

/// Receiver: hands out the contact ids 0..MAX_TOUCHES for Windows' pointer ids (which are large and reused).
#[derive(Debug, Default)]
pub struct TouchSlots {
    slots: [Option<u32>; MAX_TOUCHES as usize],
}

impl TouchSlots {
    /// The id of `pointer`; a new one only for a contact going down (None when all ten are in use).
    pub fn slot(&mut self, pointer: u32, down: bool) -> Option<u8> {
        if let Some(i) = self.slots.iter().position(|s| *s == Some(pointer)) {
            return Some(i as u8);
        }
        if !down {
            return None;
        }
        let i = self.slots.iter().position(|s| s.is_none())?;
        self.slots[i] = Some(pointer);
        Some(i as u8)
    }

    /// The contact came up: its id is free again.
    pub fn free(&mut self, pointer: u32) {
        for s in self.slots.iter_mut().filter(|s| **s == Some(pointer)) {
            *s = None;
        }
    }

    /// The window lost the focus: every contact is gone.
    pub fn clear(&mut self) {
        self.slots = Default::default();
    }
}

/// Receiver: a WM_POINTER message of the pen -> what the pen does. `msg`: 0 down, 1 update, 2 up, 3 leave;
/// `flags`: the message's POINTER_FLAG bits.
pub fn pen_phase(msg: u8, flags: u32) -> PointerPhase {
    match msg {
        0 => PointerPhase::Down,
        2 => PointerPhase::Up,
        3 if flags & PF_INRANGE == 0 => PointerPhase::Leave,
        _ if flags & PF_INCONTACT != 0 => PointerPhase::Move,
        _ if flags & PF_INRANGE != 0 => PointerPhase::Hover,
        _ => PointerPhase::Leave,
    }
}

/// Receiver: the pen's numbers from Windows (pressure 0..=1024, tilt -90..=90, rotation 0..=359, PEN_FLAG bits) as
/// an event at picture point (x, y).
pub fn pen_event(phase: PointerPhase, x: u16, y: u16, pressure: u32, tilt_x: i32, tilt_y: i32, rotation: u32, pen_flags: u32) -> InputEvent {
    InputEvent::Pen {
        phase,
        x,
        y,
        pressure: pressure.min(1024) as u16,
        tilt_x: tilt_x.clamp(-90, 90) as i8,
        tilt_y: tilt_y.clamp(-90, 90) as i8,
        rotation: (rotation % 360) as u16,
        buttons: (pen_flags & 0x7) as u8,
    }
}

/// Receiver: the scan code of a key message (lParam bits 16-23, bit 24 = extended); from the virtual key when the
/// message carries none.
/// Receiver: holds back a Win or Alt key pressed on its own until another key or a click comes with it. Windows acts
/// on these keys on the receiver itself (Start menu, Alt+Tab, Win+D...): sent at once, the other PC would see the
/// press and, when this window loses the focus, the release, i.e. a tap (its Start menu opens, its menu bar takes
/// the keyboard). Alone they are never sent; with another key (Alt+F4, Win+Shift+S, AltGr+Q = @) or a click they go
/// first, in the order pressed.
#[derive(Debug, Default)]
pub struct ModifierGate {
    /// Pressed here, not sent yet.
    pending: Vec<(u16, bool)>,
    /// Sent down to the other side (their release goes too).
    sent: Vec<(u16, bool)>,
}

impl ModifierGate {
    /// Left/right Windows key and left/right Alt (AltGr), as (scan, extended).
    pub fn gated(scan: u16, ext: bool) -> bool {
        matches!((scan, ext), (0x5B, true) | (0x5C, true) | (0x38, _))
    }

    /// A key on the receiver -> what goes to the other side.
    pub fn key(&mut self, scan: u16, ext: bool, down: bool) -> Vec<InputEvent> {
        let k = (scan, ext);
        let mut out = vec![];
        if Self::gated(scan, ext) {
            if down {
                if self.sent.contains(&k) {
                    out.push(InputEvent::Key { scan, ext, down: true }); // key repeat of one already sent
                } else if !self.pending.contains(&k) {
                    self.pending.push(k);
                }
            } else if let Some(i) = self.pending.iter().position(|p| *p == k) {
                self.pending.remove(i); // a lone tap: never sent
            } else if let Some(i) = self.sent.iter().position(|p| *p == k) {
                self.sent.remove(i);
                out.push(InputEvent::Key { scan, ext, down: false });
            }
            return out;
        }
        if down {
            out.extend(self.flush());
        }
        out.push(InputEvent::Key { scan, ext, down });
        out
    }

    /// A click or a wheel turn: Win / Alt held for it go first.
    pub fn flush(&mut self) -> Vec<InputEvent> {
        let out = self.pending.iter().map(|&(scan, ext)| InputEvent::Key { scan, ext, down: true }).collect();
        self.sent.append(&mut self.pending);
        out
    }

    /// The window lost the focus / everything was let go: nothing is held any more.
    pub fn clear(&mut self) {
        self.pending.clear();
        self.sent.clear();
    }
}

pub fn key_scan(vk: u32, lparam: isize) -> (u16, bool) {
    let scan = ((lparam >> 16) & 0xFF) as u16;
    let ext = (lparam >> 24) & 1 == 1;
    if scan != 0 {
        return (scan, ext);
    }
    let v = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
    ((v & 0xFF) as u16, v & 0xFF00 == 0xE000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_on_the_picture_lands_on_the_same_pixel_of_the_shared_monitor() {
        // 1:1, no bars: every client pixel is the same source pixel
        let video = (0.0, 0.0, 1920.0, 1080.0);
        for (x, y) in [(0, 0), (1, 1), (959, 540), (1919, 1079)] {
            let (u, v) = picture_point(x, y, video);
            assert_eq!(source_pixel(u, v, (0, 0, 1920, 1080)), (x, y), "{x},{y}");
            // a monitor left of the primary one
            assert_eq!(source_pixel(u, v, (-1920, 0, 1920, 1080)), (x - 1920, y));
        }
        // a 2560x1440 picture shown on a 1920x1080 screen: the middle stays the middle
        let (u, v) = picture_point(960, 540, video);
        assert_eq!(source_pixel(u, v, (0, 0, 2560, 1440)), (1280, 720));
        // black bars: a 4:3 picture in the middle of a 16:9 screen; clicks on the bars stick to the edge
        let video = (240.0, 0.0, 1440.0, 1080.0);
        assert_eq!(picture_point(100, 500, video).0, 0);
        assert_eq!(picture_point(1800, 500, video).0, 65535);
        assert_eq!(source_pixel(picture_point(240, 0, video).0, 0, (0, 0, 1024, 768)).0, 0);
        assert_eq!(picture_point(0, 0, (0.0, 0.0, 0.0, 0.0)), (0, 0), "no picture yet");
    }

    #[test]
    fn absolute_positions_map_back_to_the_pixel() {
        // what Windows does with them: size / 65536, floored or rounded
        for virt in [(0, 0, 1920u32, 1080u32), (-1920, 0, 3840, 1080), (0, -600, 4480, 2040), (0, 0, 7680, 4320)] {
            for p in [0i64, 1, 2, 17, 500, virt.2 as i64 / 2, virt.2 as i64 - 2, virt.2 as i64 - 1] {
                let px = virt.0 + p as i32;
                let (a, _) = desktop_abs(px, virt.1, virt);
                assert!((0..=65535).contains(&a));
                let floor = (a as i64 * virt.2 as i64) >> 16;
                let round = (a as i64 * virt.2 as i64 + 32768) >> 16;
                assert_eq!((floor, round), (p, p), "virt {virt:?} p {p} a {a}");
            }
        }
        assert_eq!(desktop_abs(-5000, 0, (0, 0, 1920, 1080)).0, 0, "outside: clamped");
        assert_eq!(desktop_abs(9000, 0, (0, 0, 1920, 1080)).0, desktop_abs(1919, 0, (0, 0, 1920, 1080)).0);
    }

    #[test]
    fn held_keys_and_buttons_are_let_go() {
        let mut m = Mapper::new((0, 0, 1920, 1080), (0, 0, 1920, 1080));
        let k = |scan, down| InputEvent::Key { scan, ext: false, down };
        assert_eq!(m.map(&k(0x1D, true)), [Out::Key { scan: 0x1D, ext: false, down: true }]);
        assert_eq!(m.map(&k(0x1D, true)).len(), 1, "key repeat goes through");
        assert!(m.map(&k(0x2A, false)).is_empty(), "a release without a press is dropped");
        let press = m.map(&InputEvent::Button { b: 0, down: true, x: 32768, y: 32768 });
        assert_eq!(press, [Out::MoveAbs { x: 32768, y: 32768 }, Out::Button { b: 0, down: true }]);
        assert_eq!(m.map(&InputEvent::Button { b: 0, down: true, x: 32768, y: 32768 }), [], "same place, already down");
        assert!(m.map(&InputEvent::Button { b: 9, down: true, x: 0, y: 0 }).is_empty(), "no such button");
        assert!(m.holding());
        // the picture lost the focus: everything up, keys last-pressed first
        m.map(&k(0x38, true));
        assert_eq!(
            m.map(&InputEvent::Release),
            [Out::Key { scan: 0x38, ext: false, down: false }, Out::Key { scan: 0x1D, ext: false, down: false }, Out::Button { b: 0, down: false }]
        );
        assert!(!m.holding());
        assert!(m.map(&InputEvent::Release).is_empty());
        assert!(m.map(&k(0, true)).is_empty() && m.map(&k(0x1E0, true)).is_empty(), "invalid scan codes");
        assert!(m.map(&InputEvent::Wheel { delta: 0, h: false }).is_empty());
        assert_eq!(m.map(&InputEvent::Wheel { delta: -120, h: true }), [Out::MoveAbs { x: 32768, y: 32768 }, Out::Wheel { delta: -120, h: true }]);
    }

    #[test]
    fn a_click_and_a_wheel_turn_land_where_the_other_side_points() {
        // this PC's own mouse may have moved the pointer since: the position goes again even when it is unchanged
        let mut m = Mapper::new((0, 0, 1920, 1080), (0, 0, 1920, 1080));
        assert!(m.map(&InputEvent::Wheel { delta: 120, h: false }) == [Out::Wheel { delta: 120, h: false }], "no position known yet");
        assert_eq!(m.map(&InputEvent::Move { x: 1000, y: 2000 }).len(), 1);
        assert!(m.map(&InputEvent::Move { x: 1000, y: 2000 }).is_empty(), "plain moves are not repeated");
        let at = m.map(&InputEvent::Move { x: 1000, y: 2000 });
        assert!(at.is_empty());
        let down = m.map(&InputEvent::Button { b: 0, down: true, x: 1000, y: 2000 });
        assert!(matches!(down[..], [Out::MoveAbs { .. }, Out::Button { b: 0, down: true }]), "{down:?}");
        let up = m.map(&InputEvent::Button { b: 0, down: false, x: 1000, y: 2000 });
        assert_eq!(up, [Out::Button { b: 0, down: false }], "a release stays where the drag is");
        let wheel = m.map(&InputEvent::Wheel { delta: -120, h: false });
        assert!(matches!(wheel[..], [Out::MoveAbs { .. }, Out::Wheel { delta: -120, h: false }]), "{wheel:?}");
        assert_eq!(wheel[0], down[0], "the same spot");
    }

    #[test]
    fn a_lone_win_or_alt_never_reaches_the_other_pc() {
        let k = |scan, ext, down| InputEvent::Key { scan, ext, down };
        let mut g = ModifierGate::default();
        // Win tapped on the receiver (its own Start menu): nothing goes over
        assert!(g.key(0x5B, true, true).is_empty());
        assert!(g.key(0x5B, true, true).is_empty(), "key repeat");
        assert!(g.key(0x5B, true, false).is_empty());
        // Alt+Tab on the receiver: Alt down, then the window loses the focus (Tab never reaches it)
        assert!(g.key(0x38, false, true).is_empty());
        g.clear();
        assert!(g.key(0x38, false, false).is_empty(), "the release after the focus came back");
        // Alt+F4 for the other PC: Alt goes first, then F4, and both come up
        assert!(g.key(0x38, false, true).is_empty());
        assert_eq!(g.key(0x3E, false, true), [k(0x38, false, true), k(0x3E, false, true)]);
        assert_eq!(g.key(0x3E, false, false), [k(0x3E, false, false)]);
        assert_eq!(g.key(0x38, false, true), [k(0x38, false, true)], "repeat of a sent Alt");
        assert_eq!(g.key(0x38, false, false), [k(0x38, false, false)]);
        // AltGr+Q (@ on a Turkish keyboard): right Alt, then Q
        assert_eq!(g.key(0x1D, false, true), [k(0x1D, false, true)], "Ctrl is not held back");
        assert!(g.key(0x38, true, true).is_empty());
        assert_eq!(g.key(0x10, false, true), [k(0x38, true, true), k(0x10, false, true)]);
        // Win + click: Win goes with the click
        let mut g = ModifierGate::default();
        g.key(0x5C, true, true);
        assert_eq!(g.flush(), [k(0x5C, true, true)]);
        assert!(g.flush().is_empty());
        assert_eq!(g.key(0x5C, true, false), [k(0x5C, true, false)]);
        assert!(!ModifierGate::gated(0x1D, true) && ModifierGate::gated(0x38, true));
    }

    #[test]
    fn a_new_layout_moves_the_mapping() {
        // the shared monitor moved from the right of the main one to its left: the same point maps to the new place
        let log = Arc::new(Mutex::new(vec![]));
        let mut inj = Injector::new((1920, 0, 1920, 1080), Some(log.clone()));
        inj.handle(&InputEvent::Move { x: 32768, y: 32768 });
        assert!(!inj.set_area((1920, 0, 1920, 1080)), "same place: nothing changes");
        assert!(inj.set_area((0, 0, 1280, 720)));
        inj.handle(&InputEvent::Move { x: 32768, y: 32768 });
        let l = log.lock().unwrap().clone();
        assert_eq!(l.len(), 2, "the position goes again after the change: {l:?}");
        assert_eq!(l[1], Out::MoveAbs { x: 32768, y: 32768 }, "the middle of the new area (log mode: the area is the desktop)");
        // release_all lets go at once, before the session ends
        inj.handle(&InputEvent::Key { scan: 0x2A, ext: false, down: true });
        assert!(inj.holding());
        inj.release_all();
        assert!(!inj.holding());
        assert_eq!(log.lock().unwrap().last(), Some(&Out::Key { scan: 0x2A, ext: false, down: false }));
    }

    #[test]
    fn the_injector_lets_go_when_the_session_ends() {
        let log = Arc::new(Mutex::new(vec![]));
        {
            let mut inj = Injector::new((0, 0, 1920, 1080), Some(log.clone()));
            inj.handle(&InputEvent::Key { scan: 0x2A, ext: false, down: true });
            inj.handle(&InputEvent::Button { b: 1, down: true, x: 0, y: 65535 });
        }
        let l = log.lock().unwrap().clone();
        assert_eq!(l.len(), 5, "{l:?}");
        assert_eq!(&l[3..], [Out::Key { scan: 0x2A, ext: false, down: false }, Out::Button { b: 1, down: false }]);
    }

    #[test]
    fn the_virtual_desktop_holds_every_monitor() {
        // read-only: the same rectangle DXGI reports for the monitors (no input is played here)
        let v = virtual_desktop();
        for m in crate::monitors::list_monitors() {
            assert!(m.x >= v.0 && m.y >= v.1, "{} at {},{} outside {v:?}", m.name, m.x, m.y);
            assert!(m.x + m.width as i32 <= v.0 + v.2 as i32 && m.y + m.height as i32 <= v.1 + v.3 as i32, "{} {v:?}", m.name);
        }
    }

    fn frames(out: &[Out]) -> Vec<PtrFrame> {
        out.iter()
            .map(|o| match o {
                Out::Pointer(f) => f.clone(),
                o => panic!("not a pointer frame: {o:?}"),
            })
            .collect()
    }

    /// (id, x, y, flags without PF_CONFIDENCE) of each contact.
    fn brief(f: &PtrFrame) -> Vec<(u32, i32, i32, u32)> {
        f.contacts.iter().map(|c| (c.id, c.x, c.y, c.flags & !PF_CONFIDENCE)).collect()
    }

    #[test]
    fn touches_land_on_the_shared_monitor_and_every_frame_carries_every_finger() {
        // the shared monitor right of a 1920-wide main one
        let mut m = Mapper::new((1920, 0, 1920, 1080), (0, 0, 3840, 1080));
        let t = |id, phase, x, y| InputEvent::Touch { id, phase, x, y };
        let f = frames(&m.map(&t(0, PointerPhase::Down, 32768, 32768)));
        assert_eq!(f.len(), 1);
        assert!(!f[0].pen);
        assert_eq!(brief(&f[0]), [(0, 2880, 540, PF_DOWN | PF_INRANGE | PF_INCONTACT | PF_PRIMARY)], "the middle of the shared monitor");
        assert!(f[0].contacts[0].flags & PF_CONFIDENCE != 0);
        // a second finger: both in the frame, the first one held where it is
        let f = frames(&m.map(&t(1, PointerPhase::Down, 0, 0)));
        assert_eq!(brief(&f[0]), [(0, 2880, 540, TOUCH_HELD | PF_PRIMARY), (1, 1920, 0, PF_DOWN | PF_INRANGE | PF_INCONTACT)]);
        let f = frames(&m.map(&t(1, PointerPhase::Move, 65535, 65535)));
        assert_eq!(brief(&f[0]), [(0, 2880, 540, TOUCH_HELD | PF_PRIMARY), (1, 3839, 1079, TOUCH_HELD)]);
        // the first finger comes up: its last frame says so, then it is gone from the frames
        let f = frames(&m.map(&t(0, PointerPhase::Up, 32768, 32768)));
        assert_eq!(brief(&f[0]), [(0, 2880, 540, PF_UP | PF_PRIMARY), (1, 3839, 1079, TOUCH_HELD)]);
        let f = frames(&m.map(&t(1, PointerPhase::Move, 65535, 0)));
        assert_eq!(brief(&f[0]), [(1, 3839, 0, TOUCH_HELD)], "no primary any more: that one is up");
        assert!(m.holding());
        let f = frames(&m.map(&t(1, PointerPhase::Up, 65535, 0)));
        assert_eq!(brief(&f[0]), [(1, 3839, 0, PF_UP)]);
        assert!(!m.holding());
        // nonsense from the other side is dropped, never played
        assert!(m.map(&t(5, PointerPhase::Move, 1, 1)).is_empty(), "a move of a finger that never went down");
        assert!(m.map(&t(5, PointerPhase::Up, 1, 1)).is_empty(), "a lift of a finger that never went down");
        assert!(m.map(&t(MAX_TOUCHES, PointerPhase::Down, 1, 1)).is_empty(), "id out of range");
        assert!(m.map(&t(2, PointerPhase::Hover, 1, 1)).is_empty(), "fingers do not hover");
        // a repeated "down" is a move, not a second contact
        m.map(&t(3, PointerPhase::Down, 0, 0));
        let f = frames(&m.map(&t(3, PointerPhase::Down, 65535, 0)));
        assert_eq!(brief(&f[0]), [(3, 3839, 0, TOUCH_HELD | PF_PRIMARY)]);
    }

    fn pen(phase: PointerPhase, x: u16, y: u16, pressure: u16, buttons: u8) -> InputEvent {
        InputEvent::Pen { phase, x, y, pressure, tilt_x: -30, tilt_y: 45, rotation: 400, buttons }
    }

    #[test]
    fn the_pen_hovers_touches_lifts_and_leaves() {
        let mut m = Mapper::new((0, 0, 1000, 1000), (0, 0, 1000, 1000));
        let f = frames(&m.map(&pen(PointerPhase::Hover, 0, 0, 900, 0)));
        assert!(f[0].pen);
        assert_eq!(brief(&f[0]), [(0, 0, 0, PF_INRANGE | PF_UPDATE | PF_PRIMARY)]);
        let c = f[0].contacts[0];
        assert_eq!((c.pressure, c.tilt_x, c.tilt_y, c.rotation), (0, -30, 45, 40), "no pressure in the air; 400 degrees = 40");
        assert!(m.holding(), "a pen in range counts: it must be taken away at the end");
        let f = frames(&m.map(&pen(PointerPhase::Down, 6554, 6554, 2000, duo_core::proto::PEN_BARREL)));
        assert_eq!(brief(&f[0]), [(0, 100, 100, PF_INRANGE | PF_INCONTACT | PF_DOWN | PF_PRIMARY)]);
        assert_eq!((f[0].contacts[0].pressure, f[0].contacts[0].pen_flags), (1024, 1), "pressure capped at 1024, barrel button");
        let f = frames(&m.map(&pen(PointerPhase::Move, 13108, 6554, 512, duo_core::proto::PEN_ERASER)));
        assert_eq!(brief(&f[0]), [(0, 200, 100, PF_INRANGE | PF_INCONTACT | PF_UPDATE | PF_PRIMARY)]);
        assert_eq!(f[0].contacts[0].pen_flags, 4, "eraser");
        let f = frames(&m.map(&pen(PointerPhase::Up, 13108, 6554, 0, 0)));
        assert_eq!(brief(&f[0]), [(0, 200, 100, PF_INRANGE | PF_UP | PF_PRIMARY)]);
        assert!(m.map(&pen(PointerPhase::Up, 13108, 6554, 0, 0)).is_empty(), "a second lift is nothing");
        let f = frames(&m.map(&pen(PointerPhase::Leave, 13108, 6554, 0, 0)));
        assert_eq!(brief(&f[0]), [(0, 200, 100, PF_UPDATE | PF_PRIMARY)], "out of range: a frame without in-range");
        assert!(!m.holding());
        assert!(m.map(&pen(PointerPhase::Leave, 0, 0, 0, 0)).is_empty(), "already away");
        // a move without a down (the down got lost) starts the stroke; a hover while touching lifts it first
        let f = frames(&m.map(&pen(PointerPhase::Move, 0, 0, 100, 0)));
        assert!(f[0].contacts[0].flags & PF_DOWN != 0);
        let f = frames(&m.map(&pen(PointerPhase::Hover, 0, 0, 0, 0)));
        assert_eq!(f.len(), 2);
        assert!(f[0].contacts[0].flags & PF_UP != 0 && f[1].contacts[0].flags & PF_INRANGE != 0);
    }

    #[test]
    fn focus_loss_lifts_every_finger_and_takes_the_pen_away() {
        let mut m = Mapper::new((0, 0, 1000, 1000), (0, 0, 1000, 1000));
        m.map(&InputEvent::Touch { id: 2, phase: PointerPhase::Down, x: 0, y: 0 });
        m.map(&InputEvent::Touch { id: 7, phase: PointerPhase::Down, x: 65535, y: 65535 });
        m.map(&pen(PointerPhase::Down, 32768, 32768, 300, 0));
        m.map(&InputEvent::Key { scan: 0x1D, ext: false, down: true });
        let out = m.map(&InputEvent::Release);
        assert_eq!(out[0], Out::Key { scan: 0x1D, ext: false, down: false }, "keys first, as before");
        let f = frames(&out[1..]);
        assert_eq!(f.len(), 3, "{f:?}");
        assert_eq!(brief(&f[0]), [(2, 0, 0, PF_UP | PF_CANCELED | PF_PRIMARY), (7, 999, 999, PF_UP | PF_CANCELED)], "every finger in one frame");
        assert_eq!(brief(&f[1]), [(0, 500, 500, PF_INRANGE | PF_UP | PF_CANCELED | PF_PRIMARY)], "the pen's stroke is cancelled");
        assert_eq!(brief(&f[2]), [(0, 500, 500, PF_UPDATE | PF_PRIMARY)], "and the pen goes out of range");
        assert!(!m.holding());
        assert!(m.map(&InputEvent::Release).is_empty(), "nothing twice");
    }

    /// A fake pointer injection: writes the frames down.
    struct FakeSink(Arc<Mutex<Vec<PtrFrame>>>);

    impl PointerSink for FakeSink {
        fn inject(&mut self, f: &PtrFrame) -> bool {
            self.0.lock().unwrap().push(f.clone());
            true
        }
    }

    #[test]
    fn the_injector_lifts_fingers_and_the_pen_when_the_session_ends() {
        let played = Arc::new(Mutex::new(vec![]));
        let log = Arc::new(Mutex::new(vec![]));
        {
            let mut inj = Injector::with_sink((0, 0, 1920, 1080), Some(log.clone()), Box::new(FakeSink(played.clone())));
            inj.handle(&InputEvent::Touch { id: 0, phase: PointerPhase::Down, x: 100, y: 100 });
            inj.handle(&pen(PointerPhase::Hover, 200, 200, 0, 0));
            assert!(inj.holding());
            assert_eq!(played.lock().unwrap().len(), 2, "every frame reaches the injection");
            // the picture lost the focus: everything goes now, not only at the end
            inj.release_all();
            assert!(!inj.holding());
            assert_eq!(played.lock().unwrap().len(), 4, "the finger's lift and the pen's leave");
            inj.handle(&InputEvent::Touch { id: 4, phase: PointerPhase::Down, x: 100, y: 100 });
        }
        // dropped (the session ended) with a finger down: it is lifted
        let p = played.lock().unwrap().clone();
        assert_eq!(p.len(), 6, "{p:?}");
        assert_eq!(brief(&p[5]), [(4, 2, 1, PF_UP | PF_CANCELED | PF_PRIMARY)]);
        // the log (the loopback check) has the same frames, in order with the mouse and keys
        assert_eq!(log.lock().unwrap().iter().filter(|o| matches!(o, Out::Pointer(_))).count(), 6);
    }

    #[test]
    fn the_receiver_hands_out_ten_contact_ids() {
        let mut s = TouchSlots::default();
        assert_eq!(s.slot(1234, true), Some(0));
        assert_eq!(s.slot(1234, false), Some(0), "the same contact keeps its id");
        assert_eq!(s.slot(77, false), None, "an update of an unknown contact gets none");
        assert_eq!(s.slot(77, true), Some(1));
        s.free(1234);
        assert_eq!(s.slot(9000, true), Some(0), "freed ids are used again");
        for p in 100..108 {
            assert!(s.slot(p, true).is_some());
        }
        assert_eq!(s.slot(555, true), None, "the eleventh finger is not sent");
        s.clear();
        assert_eq!(s.slot(555, true), Some(0));
    }

    #[test]
    fn pen_messages_become_pen_events() {
        assert_eq!(pen_phase(0, PF_INRANGE | PF_INCONTACT), PointerPhase::Down);
        assert_eq!(pen_phase(1, PF_INRANGE | PF_INCONTACT), PointerPhase::Move);
        assert_eq!(pen_phase(1, PF_INRANGE), PointerPhase::Hover);
        assert_eq!(pen_phase(1, 0), PointerPhase::Leave);
        assert_eq!(pen_phase(2, PF_INRANGE), PointerPhase::Up);
        assert_eq!(pen_phase(3, 0), PointerPhase::Leave);
        assert_eq!(pen_phase(3, PF_INRANGE), PointerPhase::Hover, "left the window, still over the screen");
        let e = pen_event(PointerPhase::Move, 1, 2, 5000, -120, 100, 725, 0xFF);
        assert_eq!(e, InputEvent::Pen { phase: PointerPhase::Move, x: 1, y: 2, pressure: 1024, tilt_x: -90, tilt_y: 90, rotation: 5, buttons: 7 });
    }

    #[test]
    fn what_this_pc_can_play_and_has() {
        // read-only: an API lookup and a system metric (nothing is injected)
        let (touch, pen) = can_inject();
        assert!(touch, "InjectTouchInput is always there");
        let build: u32 = std::process::Command::new("cmd").args(["/c", "ver"]).output().ok().and_then(|o| {
            let t = String::from_utf8_lossy(&o.stdout).to_string();
            t.split('.').nth(2).and_then(|b| b.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok())
        }).unwrap_or(0);
        if build >= 17763 {
            assert!(pen, "Windows 10 1809+ has the synthetic pointer API (build {build})");
        }
        let _ = digitizers();
    }

    #[test]
    fn key_scan_codes() {
        // Enter: scan 0x1C; numpad Enter: the same with the extended bit
        assert_eq!(key_scan(0x0D, 0x001C_0001), (0x1C, false));
        assert_eq!(key_scan(0x0D, 0x011C_0001), (0x1C, true));
        // no scan code in the message: from the virtual key (A = 0x1E on every layout's physical key)
        assert_eq!(key_scan(0x41, 1).0, 0x1E);
    }
}
