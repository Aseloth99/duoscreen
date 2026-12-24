//! The command line's plumbing (`--cli`, commands in cli.rs): JSON Lines output, argument parsing, exit codes, help.
//!
//! Scripts and AI agents run `SampleApp.exe --cli <command> [options]`; no window opens. Every line on stdout is one
//! JSON object: progress lines `{"event":"progress",...}`, then exactly ONE result line, `{"ok":true,...}` or
//! `{"ok":false,"error":{"code":"...","message":"..."}}`. Keys are English. Exit code 0 = success, 1 = the job failed,
//! 2 = wrong command, option or value. `--result FILE` also writes the result to a file (`--out` does the same for a
//! command without an `--out` of its own), a usage error's too. `help` describes every command, option and example
//! as JSON, `version` gives the version.
//!
//! The release exe has no console of its own (window subsystem), so stdout is found like this:
//! * the caller gave a pipe or a file (agents do): the lines go straight to that handle;
//! * started from a terminal: the parent's console is joined (`AttachConsole`). If the parent has none but is a copy
//!   of this exe that started before us (a launcher), one more step up is tried, and only to a process that started
//!   before the launcher: pids are reused, the start times prove it really is the parent;
//! * neither: the output is dropped; the exit code and the `--result` file still work.
//!
//! When the output is gone (the reader closed the pipe, or there was none to begin with), `Output::alive` says so: a
//! long-running command stops rather than measure on unseen (watch: `output_closed`).
//!
//! stdout lines are ASCII (other characters as `\uXXXX` escapes: Windows PowerShell 5.1 garbles UTF-8 read from a
//! pipe) and end in LF (CR LF on a console); the result file is UTF-8. Ctrl+C or Ctrl+Break in the terminal stops the
//! command cleanly, also while the output is redirected to a file (the console is then joined for its events only):
//! the result line says `cancelled`. Once the result is being written, interrupts are ignored, so the one result line
//! is never lost. A second Ctrl+C or Ctrl+Break ends the process at once (exit code 1; a `cancelled` result line with
//! `forced` if it can still be written). A crash (panic) of the command ends with a result line too,
//! `internal_error`.
//!
//! While a command runs, the process's own stdout handle points at stderr: a stray `println!` can't break the stream.

use serde::Serialize;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const EXIT_OK: i32 = 0;
pub const EXIT_JOB_ERROR: i32 = 1;
pub const EXIT_USAGE_ERROR: i32 = 2;

// ------------------------------------------------------------------------------------------------- errors

/// A job error (exit code 1) or, with `usage`, a wrong command, option or value (exit code 2). `data` goes into the
/// result line next to `error`.
#[derive(Debug, Clone)]
pub struct CliError {
    pub code: String,
    pub message: String,
    pub usage: bool,
    pub data: Fields,
}

impl CliError {
    pub fn job(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), usage: false, data: Fields::new() }
    }

    pub fn usage(code: &str, message: impl Into<String>) -> Self {
        Self { usage: true, ..Self::job(code, message) }
    }

    /// Ctrl+C (or Ctrl+Break) while the command ran.
    pub fn cancelled() -> Self {
        Self::job("cancelled", "The command was interrupted.")
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.data.set(key, value);
        self
    }

    pub fn exit_code(&self) -> i32 {
        if self.usage { EXIT_USAGE_ERROR } else { EXIT_JOB_ERROR }
    }
}

// ------------------------------------------------------------------------------------------------- ordered object

/// A JSON object that keeps its keys in the order they were set (serde_json's own map sorts them): a result line
/// starts with `ok` and `command`, a progress line with `event`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields(Vec<(String, Value)>);

impl Fields {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Sets `key`; an existing key keeps its place.
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        let value = value.into();
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.set(key, value);
        self
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn extend(&mut self, other: Fields) {
        for (k, v) in other.0 {
            self.set(&k, v);
        }
    }

    /// (for tests)
    pub fn keys(&self) -> Vec<&str> {
        self.0.iter().map(|(k, _)| k.as_str()).collect()
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.0.into_iter().collect::<Map<String, Value>>())
    }
}

impl Serialize for Fields {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

// ------------------------------------------------------------------------------------------------- encoding

/// serde_json's compact output with every non-ASCII character as a `\uXXXX` escape (UTF-16 units, lowercase hex,
/// like Python's `ensure_ascii`). Control characters, quotes and backslashes are escaped by serde_json itself.
struct AsciiFormatter;

impl serde_json::ser::Formatter for AsciiFormatter {
    fn write_string_fragment<W: ?Sized + std::io::Write>(&mut self, w: &mut W, fragment: &str) -> std::io::Result<()> {
        let mut start = 0;
        for (i, ch) in fragment.char_indices() {
            if ch.is_ascii() {
                continue;
            }
            w.write_all(&fragment.as_bytes()[start..i])?;
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                write!(w, "\\u{unit:04x}")?;
            }
            start = i + ch.len_utf8();
        }
        w.write_all(&fragment.as_bytes()[start..])
    }
}

/// One stdout line (without the line break): compact JSON, ASCII only.
pub fn encode_line(fields: &Fields) -> String {
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, AsciiFormatter);
    match fields.serialize(&mut ser) {
        // Only ASCII was written.
        Ok(()) => String::from_utf8(buf).unwrap_or_default(),
        // A `Value` always serializes; this keeps the one-result-line promise even if that ever changes.
        Err(e) => format!(
            "{{\"ok\":false,\"error\":{{\"code\":\"internal_error\",\"message\":{}}}}}",
            Value::from(format!("The result could not be encoded as JSON: {e}"))
        ),
    }
}

// ------------------------------------------------------------------------------------------------- output

/// Where the lines go: stdout (`Stdout`) or, in tests, a list (`Collected`).
pub trait Output: Sync {
    /// Finds the way to stdout before the command starts: a terminal is joined now, so Ctrl+C works from the start.
    fn prepare(&self) {}
    /// Writes one line (a line break is added) and sends it at once.
    fn line(&self, text: &str);
    /// Can the lines still reach someone? False once the reader closed the pipe, or when there was neither stdout
    /// nor a console to begin with: a long-running command then stops instead of measuring for nobody.
    fn alive(&self) -> bool {
        true
    }
}

/// For tests (the apps' too): keeps the lines.
#[derive(Default)]
pub struct Collected {
    lines: Mutex<Vec<String>>,
    /// `Some(n)`: the "reader" goes away after n lines (`alive` turns false; the lines are still kept for the test).
    closes_after: Option<usize>,
}

impl Collected {
    pub fn new() -> Self {
        Self::default()
    }

    /// An output whose reader goes away after `n` lines (0: there is none at all).
    pub fn closing_after(n: usize) -> Self {
        Self { closes_after: Some(n), ..Self::default() }
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn objects(&self) -> Vec<Value> {
        self.lines().iter().map(|l| serde_json::from_str(l).expect("every line is JSON")).collect()
    }
}

impl Output for Collected {
    fn line(&self, text: &str) {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).push(text.to_string());
    }

    fn alive(&self) -> bool {
        self.closes_after.is_none_or(|n| self.lines.lock().unwrap_or_else(|e| e.into_inner()).len() < n)
    }
}

/// The process's stdout, found as the module comment describes.
#[derive(Default)]
pub struct Stdout {
    sink: Mutex<Option<Sink>>,
}

/// How stdout is written. Handles are kept as integers (a raw handle is not `Send`).
enum Sink {
    /// A pipe or a file: UTF-8 bytes. `char_device`: a character device that is not our console (NUL, or a console
    /// of someone else): if writing to it fails, the parent's console is joined instead.
    Bytes { handle: isize, char_device: bool },
    /// A console: UTF-16 through `WriteConsoleW`. `prefix`: the shell has printed its prompt already (it doesn't wait
    /// for a window-subsystem program), so the first line starts on a fresh line.
    Console { handle: isize, prefix: bool },
    None,
}

impl Stdout {
    pub fn new() -> Self {
        Self::default()
    }

    fn with_sink<R>(&self, f: impl FnOnce(&mut Sink) -> R) -> R {
        let mut guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        let sink = guard.get_or_insert_with(open_sink);
        f(sink)
    }

    /// The same as `line`, for the panic hook: never waits for the lock (the panicking thread may hold it).
    fn line_now(&self, text: &str) {
        if let Ok(mut guard) = self.sink.try_lock() {
            let sink = guard.get_or_insert_with(open_sink);
            write_sink(sink, text);
        }
    }
}

impl Output for Stdout {
    fn prepare(&self) {
        self.with_sink(|_| ());
    }

    fn line(&self, text: &str) {
        self.with_sink(|sink| write_sink(sink, text));
    }

    fn alive(&self) -> bool {
        self.with_sink(|sink| !matches!(sink, Sink::None))
    }
}

#[cfg(windows)]
fn open_sink() -> Sink {
    let sink = match win::std_output() {
        Some(h) => match win::file_type(h) {
            win::Kind::DiskOrPipe => {
                win::listen_for_ctrl_c();
                Sink::Bytes { handle: h, char_device: false }
            }
            win::Kind::Char if win::is_console(h) => {
                win::install_ctrl_handler();
                Sink::Console { handle: h, prefix: false }
            }
            win::Kind::Char => {
                win::listen_for_ctrl_c();
                Sink::Bytes { handle: h, char_device: true }
            }
            win::Kind::Other => attach(),
        },
        None => attach(),
    };
    // From now on our handle is the only way to the real stdout: stray prints go to stderr (or nowhere).
    win::point_stdout_at_stderr();
    sink
}

#[cfg(not(windows))]
fn open_sink() -> Sink {
    Sink::Bytes { handle: 1, char_device: false }
}

/// Joins the parent's console and writes there.
#[cfg(windows)]
fn attach() -> Sink {
    if win::attach_console()
        && let Some(h) = win::open_console_output()
    {
        win::install_ctrl_handler();
        return Sink::Console { handle: h, prefix: true };
    }
    Sink::None
}

/// Pipes and files get LF line ends (what JSON Lines readers expect); a console gets CR LF, which starts the next
/// line at its left edge also where the terminal turned off the automatic carriage return.
#[cfg(windows)]
fn write_sink(sink: &mut Sink, text: &str) {
    if let Sink::Bytes { handle, char_device } = *sink {
        if win::write_bytes(handle, format!("{text}\n").as_bytes()) {
            return;
        }
        // NUL or a console that isn't ours refused: the parent's console. Otherwise the reader went away (e.g.
        // `| Select-Object -First 1`): nothing is written any more, and `alive` tells the command so.
        *sink = if char_device { attach() } else { Sink::None };
    }
    if let Sink::Console { handle, prefix } = *sink {
        let line = if prefix { format!("\r\n{text}\r\n") } else { format!("{text}\r\n") };
        *sink = if win::write_console(handle, &line) { Sink::Console { handle, prefix: false } } else { Sink::None };
    }
}

#[cfg(not(windows))]
fn write_sink(sink: &mut Sink, text: &str) {
    use std::io::Write;
    if let Sink::Bytes { .. } = sink {
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{text}").and_then(|_| out.flush()).is_err() {
            *sink = Sink::None;
        }
    }
}

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_CHAR, FILE_TYPE_DISK,
        FILE_TYPE_PIPE, GetFileType, OPEN_EXISTING, WriteFile,
    };
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, CTRL_BREAK_EVENT, CTRL_C_EVENT, GetConsoleCP,
        GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetStdHandle,
        WriteConsoleW,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::core::{BOOL, PWSTR, w};

    pub enum Kind {
        DiskOrPipe,
        Char,
        Other,
    }

    fn h(v: isize) -> HANDLE {
        HANDLE(v as *mut core::ffi::c_void)
    }

    pub fn std_output() -> Option<isize> {
        unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.ok().map(|h| h.0 as isize)
    }

    pub fn file_type(handle: isize) -> Kind {
        let t = unsafe { GetFileType(h(handle)) };
        if t == FILE_TYPE_DISK || t == FILE_TYPE_PIPE {
            Kind::DiskOrPipe
        } else if t == FILE_TYPE_CHAR {
            Kind::Char
        } else {
            Kind::Other
        }
    }

    pub fn is_console(handle: isize) -> bool {
        let mut mode = CONSOLE_MODE::default();
        unsafe { GetConsoleMode(h(handle), &mut mode) }.is_ok()
    }

    /// Is this process attached to a console (a console program, or joined earlier)?
    pub fn has_console() -> bool {
        unsafe { GetConsoleCP() != 0 }
    }

    /// The parent's console. If the parent has none but is our own launcher (this exe, started before us), its
    /// parent's console, if that one really started before the launcher (pids are reused).
    pub fn attach_console() -> bool {
        match unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } {
            Ok(()) => return true,
            // Attached to a console already.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return true,
            Err(_) => {}
        }
        match launcher_parent() {
            Some(shell) => unsafe { AttachConsole(shell) }.is_ok(),
            None => false,
        }
    }

    fn launcher_parent() -> Option<u32> {
        let list = crate::procs::list_now()?;
        let find = |pid: u32| list.iter().find(|p| p.0 == pid);
        let (_, launcher, my_start, _) = find(std::process::id())?;
        let (_, shell, launcher_start, _) = find(*launcher)?;
        let (_, _, shell_start, _) = find(*shell)?;
        let chain = super::is_launcher_chain(*my_start, *launcher_start, *shell_start, *shell);
        (chain && is_own_image(*launcher)).then_some(*shell)
    }

    /// Is `pid` running this very exe?
    fn is_own_image(pid: u32) -> bool {
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
        let _ = unsafe { CloseHandle(process) };
        if !ok {
            return false;
        }
        let theirs = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        let canonical = |p: &std::path::Path| std::fs::canonicalize(p).ok().map(|p| p.to_string_lossy().to_lowercase());
        match (std::env::current_exe().ok().as_deref().and_then(canonical), canonical(&theirs)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    pub fn open_console_output() -> Option<isize> {
        let handle = unsafe {
            CreateFileW(
                w!("CONOUT$"),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        handle.ok().map(|h| h.0 as isize)
    }

    pub fn write_bytes(handle: isize, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let chunk = &data[..data.len().min(65536)];
            let mut written = 0u32;
            if unsafe { WriteFile(h(handle), Some(chunk), Some(&mut written), None) }.is_err() || written == 0 {
                return false;
            }
            data = &data[written as usize..];
        }
        true
    }

    pub fn write_console(handle: isize, text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().collect();
        units.chunks(4096).all(|chunk| {
            let mut written = 0u32;
            unsafe { WriteConsoleW(h(handle), chunk, Some(&mut written), None) }.is_ok()
        })
    }

    /// The output goes to a pipe or a file (e.g. `> result.jsonl` in a terminal): the terminal's console is joined
    /// only to get Ctrl+C; the lines still go to the pipe or file. A caller without a console (an agent) is not
    /// affected.
    pub fn listen_for_ctrl_c() {
        if has_console() || attach_console() {
            install_ctrl_handler();
        }
    }

    unsafe extern "system" fn on_ctrl(kind: u32) -> BOOL {
        if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
            match super::PRESSES.press() {
                // Handled: the process is not ended, the command stops and writes its result line.
                super::Press::Stop => super::interrupt_current(),
                // The command did not stop (stuck in a slow call, or its output blocks): end the process now.
                super::Press::Force => super::force_stop(),
            }
            return BOOL(1);
        }
        // Closing the console, logging off, shutting down: the default handling.
        BOOL(0)
    }

    /// Ctrl+C / Ctrl+Break of the console this process is attached to stop the running command. Installed once.
    pub fn install_ctrl_handler() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| unsafe {
            // NULL + false clears an inherited "ignore Ctrl+C" flag.
            let _ = SetConsoleCtrlHandler(None, false);
            let _ = SetConsoleCtrlHandler(Some(on_ctrl), true);
        });
    }

    pub fn point_stdout_at_stderr() {
        let err = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.unwrap_or_default();
        let _ = unsafe { SetStdHandle(STD_OUTPUT_HANDLE, err) };
    }
}

/// The launcher check of `attach_console` (start times as FILETIME): we started after the launcher, the launcher
/// after its parent, and that parent is a real process (not the idle or system process).
pub(crate) fn is_launcher_chain(me: i64, launcher: i64, shell: i64, shell_pid: u32) -> bool {
    shell_pid > 4 && shell > 0 && launcher >= shell && me >= launcher
}

// ------------------------------------------------------------------------------------------------- interrupts

/// Ctrl+C of one run. `accepting` while the command runs; `finishing` (the result is being prepared) ends it.
#[derive(Default)]
pub struct Interrupts {
    accepting: AtomicBool,
    cancelled: AtomicBool,
}

impl Interrupts {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ctrl+C: the command stops at its next check. Ignored once the result is being prepared.
    pub fn interrupt(&self) {
        if self.accepting.load(Ordering::SeqCst) {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn start(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
        self.accepting.store(true, Ordering::SeqCst);
    }

    fn block(&self) {
        self.accepting.store(false, Ordering::SeqCst);
    }
}

/// The run the console's Ctrl+C belongs to (one per process: `main`).
static CURRENT: Mutex<Option<Arc<Interrupts>>> = Mutex::new(None);

#[cfg_attr(not(windows), allow(dead_code))]
fn interrupt_current() {
    if let Some(i) = CURRENT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        i.interrupt();
    }
}

/// What a Ctrl+C / Ctrl+Break of the console does.
#[derive(Debug, PartialEq)]
enum Press {
    /// The first one: the command stops at its next check and writes its result line.
    Stop,
    /// Any later one: the process ends at once.
    Force,
}

/// The Ctrl+C / Ctrl+Break presses of this process (each arrives on a thread of its own).
#[derive(Default)]
struct Presses(AtomicU32);

#[cfg_attr(not(windows), allow(dead_code))]
impl Presses {
    fn press(&self) -> Press {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 { Press::Stop } else { Press::Force }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
static PRESSES: Presses = Presses(AtomicU32::new(0));

/// The second Ctrl+C: exit code 1 at once. The result line (`cancelled`, `forced`) and the result file are written
/// only if nothing else is writing them (never waits for a lock), and only if the command has not written its own.
#[cfg_attr(not(windows), allow(dead_code))]
fn force_stop() -> ! {
    if let Ok(mut state) = STATE.try_lock()
        && !std::mem::replace(&mut state.finished, true)
    {
        let err = CliError::job("cancelled", "The command was ended at once by a second Ctrl+C or Ctrl+Break.").with("forced", true);
        let obj = failure(state.name.as_deref(), &err);
        if let Some(path) = &state.result_path {
            let _ = write_result_file(path, &obj);
        }
        if let Some(out) = STDOUT.get() {
            out.line_now(&encode_line(&obj));
        }
    }
    std::process::exit(EXIT_JOB_ERROR)
}

// ------------------------------------------------------------------------------------------------- commands

/// The value an option takes.
#[derive(Debug, Clone)]
pub enum Kind {
    /// No value: present = true.
    #[cfg_attr(not(test), allow(dead_code))]
    Flag,
    /// A number from `min` to `max`.
    Number { min: f64, max: f64 },
    /// A whole number from `min` to `max`.
    Integer { min: u64, max: u64 },
    /// One of these words (case does not matter).
    Choice(&'static [&'static str]),
    /// Any text (a name, a path); no default.
    Text,
}

#[derive(Debug, Clone)]
pub struct Opt {
    pub name: &'static str,
    pub help: &'static str,
    pub metavar: &'static str,
    pub kind: Kind,
    pub default: Option<Value>,
}

impl Opt {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn flag(name: &'static str, help: &'static str) -> Self {
        Self { name, help, metavar: "", kind: Kind::Flag, default: None }
    }

    pub fn number(name: &'static str, metavar: &'static str, help: &'static str, min: f64, max: f64, default: f64) -> Self {
        Self { name, help, metavar, kind: Kind::Number { min, max }, default: Some(json!(default)) }
    }

    pub fn integer(name: &'static str, metavar: &'static str, help: &'static str, min: u64, max: u64, default: u64) -> Self {
        Self { name, help, metavar, kind: Kind::Integer { min, max }, default: Some(json!(default)) }
    }

    pub fn choice(
        name: &'static str,
        metavar: &'static str,
        help: &'static str,
        choices: &'static [&'static str],
        default: &'static str,
    ) -> Self {
        Self { name, help, metavar, kind: Kind::Choice(choices), default: Some(json!(default)) }
    }

    /// Free text (a trigger, a path, an id): the command checks it.
    pub fn text(name: &'static str, metavar: &'static str, help: &'static str) -> Self {
        Self { name, help, metavar, kind: Kind::Text, default: None }
    }

    /// `--sort-by` -> `sort_by`.
    pub fn key(&self) -> String {
        self.name.trim_start_matches('-').replace('-', "_")
    }

    fn is_flag(&self) -> bool {
        matches!(self.kind, Kind::Flag)
    }

    fn parse_value(&self, text: &str) -> Result<Value, CliError> {
        let invalid = |what: String| CliError::usage("invalid_value", format!("Invalid value for {}: {what} (got '{text}')", self.name));
        match &self.kind {
            Kind::Flag => Ok(Value::Bool(true)),
            Kind::Text => Ok(json!(text)),
            Kind::Choice(choices) => {
                let word = text.trim().to_lowercase();
                match choices.iter().find(|c| **c == word) {
                    Some(c) => Ok(json!(c)),
                    None => Err(CliError::usage(
                        "invalid_value",
                        format!("{} must be one of: {} (got '{text}')", self.name, choices.join(", ")),
                    )),
                }
            }
            Kind::Number { min, max } => match text.trim().parse::<f64>() {
                Ok(v) if v.is_finite() && v >= *min && v <= *max => Ok(json!(v)),
                _ => Err(invalid(format!("expected a number from {min} to {max}"))),
            },
            Kind::Integer { min, max } => match text.trim().parse::<u64>() {
                Ok(v) if v >= *min && v <= *max => Ok(json!(v)),
                _ => Err(invalid(format!("expected a whole number from {min} to {max}"))),
            },
        }
    }

    fn describe(&self) -> Value {
        let mut info = Fields::new().with("name", self.name);
        if !self.is_flag() {
            info.set("value", self.metavar);
        }
        if let Kind::Choice(choices) = &self.kind {
            info.set("choices", choices.to_vec());
        }
        if let Some(d) = &self.default {
            info.set("default", d.clone());
        }
        info.set("help", self.help);
        info.into_value()
    }
}

pub type Handler = fn(&Context) -> Result<Fields, CliError>;

pub struct Command {
    pub name: &'static str,
    pub summary: &'static str,
    /// The arguments' syntax, e.g. "<path>..." (empty: no positional arguments).
    pub arguments: &'static str,
    pub arguments_help: &'static str,
    pub min_args: usize,
    /// `None`: any number.
    pub max_args: Option<usize>,
    pub options: Vec<Opt>,
    pub examples: Vec<String>,
    /// A short description of the result line's fields.
    pub result: &'static str,
    pub handler: Handler,
}

impl Command {
    /// A command without positional arguments.
    pub fn new(name: &'static str, summary: &'static str, handler: Handler) -> Self {
        Self {
            name,
            summary,
            arguments: "",
            arguments_help: "",
            min_args: 0,
            max_args: Some(0),
            options: Vec::new(),
            examples: Vec::new(),
            result: "",
            handler,
        }
    }

    fn describe(&self) -> Value {
        let mut info = Fields::new().with("name", self.name).with("summary", self.summary);
        if !self.arguments.is_empty() {
            info.set("arguments", self.arguments);
            if !self.arguments_help.is_empty() {
                info.set("arguments_help", self.arguments_help);
            }
        }
        info.set("options", self.options.iter().map(Opt::describe).collect::<Vec<_>>());
        if !self.result.is_empty() {
            info.set("result", self.result);
        }
        info.set("examples", self.examples.clone());
        info.into_value()
    }
}

/// Everything a command gets: its arguments, the option values and the progress line writer.
pub struct Context<'a> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub args: Vec<String>,
    pub opts: Map<String, Value>,
    out: &'a dyn Output,
    interrupts: &'a Interrupts,
    /// `--result FILE` (or the global `--out`) was given.
    result_file: bool,
}

impl Context<'_> {
    /// Writes `{"event":"progress", ...fields}`.
    pub fn progress(&self, fields: Fields) {
        let mut line = Fields::new().with("event", "progress");
        line.extend(fields);
        self.out.line(&encode_line(&line));
    }

    /// Can the output still reach someone (see `Output::alive`)?
    pub fn output_alive(&self) -> bool {
        self.out.alive()
    }

    /// Is the result also written to a file? Then it is worth finishing without anyone reading stdout.
    pub fn has_result_file(&self) -> bool {
        self.result_file
    }

    /// `Err(cancelled)` once Ctrl+C was pressed.
    pub fn check(&self) -> Result<(), CliError> {
        if self.interrupts.is_cancelled() { Err(CliError::cancelled()) } else { Ok(()) }
    }

    /// Waits, and stops early (with `Err(cancelled)`) on Ctrl+C.
    pub fn sleep(&self, d: Duration) -> Result<(), CliError> {
        self.sleep_until(Instant::now() + d)
    }

    pub fn sleep_until(&self, until: Instant) -> Result<(), CliError> {
        loop {
            self.check()?;
            let now = Instant::now();
            if now >= until {
                return Ok(());
            }
            std::thread::sleep((until - now).min(Duration::from_millis(25)));
        }
    }

    /// The part that may be interrupted is over: from now on Ctrl+C doesn't cut the result short.
    pub fn finishing(&self) {
        self.interrupts.block();
    }

    pub fn number(&self, key: &str) -> f64 {
        self.opts.get(key).and_then(Value::as_f64).unwrap_or(0.0)
    }

    pub fn integer(&self, key: &str) -> u64 {
        self.opts.get(key).and_then(Value::as_u64).unwrap_or(0)
    }

    pub fn text(&self, key: &str) -> &str {
        self.opts.get(key).and_then(Value::as_str).unwrap_or("")
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn flag(&self, key: &str) -> bool {
        self.opts.get(key).and_then(Value::as_bool).unwrap_or(false)
    }
}

pub struct App {
    pub name: &'static str,
    pub version: &'static str,
    /// How the exe is called in examples ("SampleApp.exe").
    pub program: &'static str,
    pub description: &'static str,
    pub commands: Vec<Command>,
    pub notes: Vec<&'static str>,
}

// ------------------------------------------------------------------------------------------------- arguments

#[derive(Debug, Default)]
pub struct Parsed {
    pub args: Vec<String>,
    pub opts: Map<String, Value>,
    pub result_path: Option<String>,
    pub want_help: bool,
}

/// `--name value`, `--name=value` and flags; options may come before or after the positional arguments; everything
/// after `--` is a positional argument. An option given twice: the last one counts.
pub fn parse_args(command: &Command, tokens: &[String]) -> Result<Parsed, CliError> {
    let mut parsed = Parsed::default();
    for opt in &command.options {
        let value = if opt.is_flag() { Value::Bool(false) } else { opt.default.clone().unwrap_or(Value::Null) };
        parsed.opts.insert(opt.key(), value);
    }
    let has_out = command.options.iter().any(|o| o.name == "--out");
    let mut i = 0;
    let mut only_args = false;
    while i < tokens.len() {
        let token = &tokens[i];
        i += 1;
        if only_args || token == "-" || !token.starts_with('-') {
            parsed.args.push(token.clone());
            continue;
        }
        if token == "--" {
            only_args = true;
            continue;
        }
        let (name, inline) = match token.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (token.as_str(), None),
        };
        if name == "--help" || name == "-h" {
            parsed.want_help = true;
            continue;
        }
        let is_result = name == "--result" || (name == "--out" && !has_out);
        let opt = command.options.iter().find(|o| o.name == name);
        if opt.is_none() && !is_result {
            return Err(CliError::usage(
                "unknown_option",
                format!(
                    "Unknown option {name} for '{}'. Run '--cli help {}' to list its options.",
                    command.name, command.name
                ),
            ));
        }
        if let Some(opt) = opt.filter(|o| o.is_flag()) {
            if inline.is_some() {
                return Err(CliError::usage("invalid_value", format!("{name} is a flag and takes no value")));
            }
            parsed.opts.insert(opt.key(), Value::Bool(true));
            continue;
        }
        let metavar = if is_result { "FILE" } else { opt.map_or("VALUE", |o| o.metavar) };
        let value = match inline {
            Some(v) => v.to_string(),
            None => {
                if i >= tokens.len() || (tokens[i].starts_with("--") && tokens[i] != "--") {
                    return Err(CliError::usage("missing_value", format!("{name} needs a value ({metavar})")));
                }
                i += 1;
                tokens[i - 1].clone()
            }
        };
        // `--out ""` or `--out=`: a usage error rather than silently falling back to the default.
        if value.trim().is_empty() {
            return Err(CliError::usage("missing_value", format!("{name} needs a value ({metavar})")));
        }
        match opt {
            Some(opt) if !is_result => {
                parsed.opts.insert(opt.key(), opt.parse_value(&value)?);
            }
            _ => parsed.result_path = Some(value),
        }
    }
    if parsed.want_help {
        return Ok(parsed);
    }
    let count = parsed.args.len();
    if count < command.min_args {
        let what = if command.arguments.is_empty() { "an argument" } else { command.arguments };
        return Err(CliError::usage("missing_argument", format!("'{}' needs {what}", command.name)));
    }
    if let Some(max) = command.max_args.filter(|max| count > *max) {
        let extra = &parsed.args[max];
        let message = if max == 0 {
            format!("'{}' takes no arguments (got '{extra}')", command.name)
        } else {
            format!("'{}' takes at most {max} argument(s) (unexpected '{extra}')", command.name)
        };
        return Err(CliError::usage("too_many_arguments", message));
    }
    Ok(parsed)
}

/// The value of `--result` (or of the global `--out`, for a command without an `--out` of its own), found before
/// anything is checked, so that a wrong option or value is written to the file too (and an older result there is not
/// left behind). Reads the tokens the way `parse_args` does: everything after `--` is an argument, an option's value
/// is not mistaken for an option. `None`: not given, or without a value.
fn result_path_of(options: &[Opt], tokens: &[String]) -> Option<String> {
    let has_out = options.iter().any(|o| o.name == "--out");
    let mut found = None;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        i += 1;
        if token == "--" {
            break;
        }
        if token == "-" || !token.starts_with('-') {
            continue;
        }
        let (name, inline) = match token.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (token.as_str(), None),
        };
        let is_result = name == "--result" || (name == "--out" && !has_out);
        let takes_value = is_result || options.iter().any(|o| o.name == name && !o.is_flag());
        let value = match inline {
            Some(v) => Some(v.to_string()),
            None if takes_value && i < tokens.len() && !(tokens[i].starts_with("--") && tokens[i] != "--") => {
                i += 1;
                Some(tokens[i - 1].clone())
            }
            None => None,
        };
        if is_result {
            found = value;
        }
    }
    found.filter(|v| !v.trim().is_empty())
}

// ------------------------------------------------------------------------------------------------- result file

/// The `--result` path made absolute; a usage error if it is a folder or its folder does not exist.
pub fn check_result_path(path: &str) -> Result<PathBuf, CliError> {
    let expanded = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => match std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            Some(home) => PathBuf::from(home).join(rest.trim_start_matches(['/', '\\'])),
            None => PathBuf::from(path),
        },
        _ => PathBuf::from(path),
    };
    let full = std::path::absolute(&expanded).unwrap_or(expanded);
    if full.is_dir() {
        return Err(CliError::usage("invalid_value", format!("--result must be a file path, not a folder: {}", full.display())));
    }
    match full.parent() {
        Some(folder) if folder.is_dir() => Ok(full),
        folder => Err(CliError::usage(
            "invalid_value",
            format!("The folder for --result does not exist: {}", folder.map(|f| f.display().to_string()).unwrap_or_default()),
        )),
    }
}

/// Writes the result as UTF-8 JSON (indented) to a temporary file next to `path` and moves it into place: no
/// half-written file is ever left behind.
pub fn write_result_file(path: &Path, fields: &Fields) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(fields).map_err(std::io::Error::other)?;
    text.push('\n');
    let folder = path.parent().unwrap_or(Path::new("."));
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = folder.join(format!(".cli-{}-{stamp}.json.tmp", std::process::id()));
    let done = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

// ------------------------------------------------------------------------------------------------- help

pub const GLOBAL_OPTIONS: [(&str, Option<&str>, &str); 3] = [
    ("--result", Some("FILE"), "Also write the final result object to this JSON file (UTF-8). Its folder must exist."),
    ("--out", Some("FILE"), "Same as --result, for commands that have no --out option of their own."),
    ("--help", None, "Describe this command (same as: help <command>)."),
];

const OUTPUT_TEXT: &str = "JSON Lines on stdout (ASCII: other characters are written as \\uXXXX escapes, which every JSON parser \
decodes): zero or more progress lines {\"event\":\"progress\",...} and exactly one final result line, {\"ok\":true,...} or \
{\"ok\":false,\"error\":{\"code\":\"...\",\"message\":\"...\"}}. Keys are English. No window, tray icon or notification is \
shown, and it works while the app is open.";

/// `help` and `version`: the same in every app; their handlers are never called (`run` answers them).
fn builtin_commands(program: &str, first: &str) -> Vec<Command> {
    fn never(_: &Context) -> Result<Fields, CliError> {
        Ok(Fields::new())
    }
    vec![
        Command {
            arguments: "[command]",
            min_args: 0,
            max_args: Some(1),
            examples: vec![format!("{program} --cli help"), format!("{program} --cli help {first}")],
            result: "Fields: app, version, syntax, description, output, exit_codes, global_options, commands, notes.",
            ..Command::new("help", "Describe every command, option and example as JSON (or only the given command).", never)
        },
        Command {
            examples: vec![format!("{program} --cli version")],
            result: "Fields: app, version.",
            ..Command::new("version", "Print the program name and version.", never)
        },
    ]
}

pub fn help_fields(app: &App, only: Option<&Command>) -> Fields {
    let first = app.commands.first().map_or("help", |c| c.name);
    let builtin = builtin_commands(app.program, first);
    let listed: Vec<Value> = match only {
        Some(c) => vec![c.describe()],
        None => app.commands.iter().chain(builtin.iter()).map(Command::describe).collect(),
    };
    let globals: Vec<Value> = GLOBAL_OPTIONS
        .iter()
        .map(|(name, value, help)| {
            let mut o = Fields::new().with("name", *name);
            if let Some(v) = value {
                o.set("value", *v);
            }
            o.with("help", *help).into_value()
        })
        .collect();
    let mut info = Fields::new()
        .with("app", app.name)
        .with("version", app.version)
        .with("syntax", format!("{} --cli <command> [arguments] [options]", app.program))
        .with("description", app.description)
        .with("output", OUTPUT_TEXT)
        .with(
            "exit_codes",
            Fields::new()
                .with(&EXIT_OK.to_string(), "success")
                .with(&EXIT_JOB_ERROR.to_string(), "the job failed (see error.code)")
                .with(&EXIT_USAGE_ERROR.to_string(), "wrong command, option or value (see error.code)")
                .into_value(),
        )
        .with("global_options", globals)
        .with("commands", listed);
    if !app.notes.is_empty() {
        info.set("notes", app.notes.clone());
    }
    info
}

// ------------------------------------------------------------------------------------------------- running

/// What the panic hook needs to know about the run.
#[derive(Default)]
pub struct RunState {
    name: Option<String>,
    result_path: Option<PathBuf>,
    /// The result line is written, or being written (by `run`, the panic hook or a forced stop): set once, under
    /// the lock, by whoever writes it, so there is never a second one.
    finished: bool,
}

fn failure(name: Option<&str>, err: &CliError) -> Fields {
    let mut obj = Fields::new().with("ok", false);
    if let Some(n) = name {
        obj.set("command", n);
    }
    obj.set("error", Fields::new().with("code", err.code.as_str()).with("message", err.message.as_str()).into_value());
    obj.extend(err.data.clone());
    obj
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

fn lock(state: &Mutex<RunState>) -> std::sync::MutexGuard<'_, RunState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn dispatch(argv: &[String], app: &App, out: &dyn Output, interrupts: &Interrupts, state: &Mutex<RunState>) -> Result<Fields, CliError> {
    let Some(first) = argv.first() else {
        return Err(CliError::usage("missing_command", format!("No command given. Run '{} --cli help' for the list.", app.program)));
    };
    let name = match first.as_str() {
        "--help" | "-h" => "help",
        "--version" => "version",
        other => other,
    };
    let builtin = builtin_commands(app.program, app.commands.first().map_or("help", |c| c.name));
    let find = |n: &str| app.commands.iter().chain(builtin.iter()).find(|c| c.name == n);
    let known = || app.commands.iter().chain(builtin.iter()).map(|c| c.name).collect::<Vec<_>>().join(", ");
    // The result file is known before anything is checked: a usage error is written there too.
    let remember_result_file = |options: &[Opt]| {
        if let Some(path) = result_path_of(options, &argv[1..]).and_then(|p| check_result_path(&p).ok()) {
            lock(state).result_path = Some(path);
        }
    };
    let Some(command) = find(name) else {
        remember_result_file(&[]);
        return Err(CliError::usage("unknown_command", format!("Unknown command '{name}'. Commands: {}", known())));
    };
    lock(state).name = Some(command.name.to_string());
    remember_result_file(&command.options);
    let parsed = parse_args(command, &argv[1..])?;
    if let Some(p) = &parsed.result_path {
        lock(state).result_path = Some(check_result_path(p)?);
    }
    let result_file = lock(state).result_path.is_some();
    let fields = if command.name == "help" || parsed.want_help {
        let target = match (command.name, parsed.args.first()) {
            ("help", Some(arg)) => Some(
                find(arg).ok_or_else(|| CliError::usage("unknown_command", format!("Unknown command '{arg}'. Commands: {}", known())))?,
            ),
            ("help", None) => None,
            _ => Some(command),
        };
        help_fields(app, target)
    } else if command.name == "version" {
        Fields::new().with("app", app.name).with("version", app.version)
    } else {
        let ctx = Context { args: parsed.args, opts: parsed.opts, out, interrupts, result_file };
        let fields = (command.handler)(&ctx)?;
        // Ctrl+C came while the command was still interruptible, after its last check.
        if interrupts.accepting.load(Ordering::SeqCst) && interrupts.is_cancelled() {
            return Err(CliError::cancelled());
        }
        fields
    };
    Ok(Fields::new().with("ok", true).with("command", command.name).merged(fields))
}

impl Fields {
    fn merged(mut self, other: Fields) -> Self {
        self.extend(other);
        self
    }
}

/// Runs the arguments after `--cli`, writes the one result line and returns the exit code.
pub fn run(argv: &[String], app: &App, out: &dyn Output, interrupts: &Interrupts, state: &Mutex<RunState>) -> i32 {
    out.prepare();
    interrupts.start();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(argv, app, out, interrupts, state)));
    // The result is ready: from now on no interrupt can cost the result line.
    interrupts.block();
    let name = lock(state).name.clone();
    let (mut obj, mut code) = match outcome {
        Ok(Ok(fields)) => (fields, EXIT_OK),
        Ok(Err(e)) => (failure(name.as_deref(), &e), e.exit_code()),
        Err(payload) => {
            let e = CliError::job("internal_error", format!("panic: {}", panic_text(payload.as_ref())));
            (failure(name.as_deref(), &e), EXIT_JOB_ERROR)
        }
    };
    // Check and claim in one step: if the panic hook or a forced stop has written the result line already (and is
    // ending the process), nothing more is written.
    let (result_path, already) = {
        let mut s = lock(state);
        (s.result_path.clone(), std::mem::replace(&mut s.finished, true))
    };
    if already {
        return EXIT_JOB_ERROR;
    }
    if let Some(path) = result_path
        && let Err(e) = write_result_file(&path, &obj)
    {
        let message = format!("Could not write the result file {}: {e}", path.display());
        if obj.get("ok") == Some(&Value::Bool(true)) {
            obj.set("ok", false);
            obj.set("error", Fields::new().with("code", "result_write_failed").with("message", message).into_value());
            code = EXIT_JOB_ERROR;
        } else {
            obj.set("result_file_error", message);
        }
    }
    out.line(&encode_line(&obj));
    code
}

/// The process's stdout and run state, for the panic hook.
static STDOUT: OnceLock<Stdout> = OnceLock::new();
static STATE: Mutex<RunState> = Mutex::new(RunState { name: None, result_path: None, finished: false });
/// The thread the command runs on (`main`'s): only its panic ends the run.
static COMMAND_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

/// The `--cli` entry point of the exe: stdout as the module comment describes, Ctrl+C, and a result line even after
/// a crash. Returns the exit code.
pub fn main(argv: &[String], app: &App) -> i32 {
    let out = STDOUT.get_or_init(Stdout::new);
    let interrupts = Arc::new(Interrupts::new());
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(interrupts.clone());
    let _ = COMMAND_THREAD.set(std::thread::current().id());
    install_panic_hook(out);
    run(argv, app, out, &interrupts, &STATE)
}

/// What the release build's panic hook does.
#[derive(Debug, PartialEq)]
enum OnPanic {
    /// The command's own thread, result not written yet: write `internal_error`, exit code 1.
    WriteAndExit,
    /// The command's thread while (or after) the result is written: exit code 1 without a second line.
    Exit,
    /// A helper thread (e.g. the WMI reader): it stops for good and its answer never comes, the way a panicking
    /// thread that unwinds just disconnects. The command goes on and writes its own result line.
    Park,
}

fn on_panic(command_thread: bool, finished: bool) -> OnPanic {
    match (command_thread, finished) {
        (false, _) => OnPanic::Park,
        (true, false) => OnPanic::WriteAndExit,
        (true, true) => OnPanic::Exit,
    }
}

/// The release build aborts on a panic (nothing unwinds to `run`, nor out of a helper thread). A panic of the
/// command's thread: the hook writes the one result line itself and leaves with exit code 1. A helper thread's: it is
/// noted on stderr and the thread is parked instead of taking the process down (its work just never arrives; the
/// command's own waits for it are bounded). Where panics unwind (debug builds), `run` turns them into the result line.
fn install_panic_hook(out: &'static Stdout) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if cfg!(panic = "abort") {
            let text = format!("panic: {}", panic_text(info.payload()));
            let command_thread = COMMAND_THREAD.get().is_none_or(|t| *t == std::thread::current().id());
            let mut state = STATE.try_lock().ok();
            // Without the lock (the panicking thread holds it), the result counts as being written.
            let finished = state.as_ref().is_none_or(|s| s.finished);
            match on_panic(command_thread, finished) {
                OnPanic::Park => {
                    drop(state);
                    use std::io::Write;
                    let name = std::thread::current().name().unwrap_or("unnamed").to_string();
                    let _ = writeln!(std::io::stderr(), "{} --cli: helper thread '{name}' stopped ({text}); the command goes on without it.", crate::app().name);
                    loop {
                        std::thread::park();
                    }
                }
                OnPanic::WriteAndExit => {
                    if let Some(state) = state.as_mut() {
                        state.finished = true;
                        let obj = failure(state.name.as_deref(), &CliError::job("internal_error", text));
                        if let Some(path) = &state.result_path {
                            let _ = write_result_file(path, &obj);
                        }
                        out.line_now(&encode_line(&obj));
                    }
                }
                OnPanic::Exit => {}
            }
            std::process::exit(EXIT_JOB_ERROR);
        }
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo(ctx: &Context) -> Result<Fields, CliError> {
        ctx.progress(Fields::new().with("stage", "working").with("text", "çğış"));
        Ok(Fields::new()
            .with("args", ctx.args.clone())
            .with("seconds", ctx.number("seconds"))
            .with("count", ctx.integer("count"))
            .with("mode", ctx.text("mode"))
            .with("loud", ctx.flag("loud")))
    }

    fn fail(_: &Context) -> Result<Fields, CliError> {
        Err(CliError::job("no_luck", "It did not work.").with("tried", 3))
    }

    fn boom(_: &Context) -> Result<Fields, CliError> {
        panic!("kaboom")
    }

    fn slow(ctx: &Context) -> Result<Fields, CliError> {
        for i in 0..400 {
            ctx.progress(Fields::new().with("step", i));
            ctx.sleep(Duration::from_millis(10))?;
        }
        Ok(Fields::new())
    }

    fn app() -> App {
        App {
            name: "Demo",
            version: "1.2.3",
            program: "Demo.exe",
            description: "A demo.",
            commands: vec![
                Command {
                    arguments: "[word]...",
                    max_args: None,
                    options: vec![
                        Opt::number("--seconds", "S", "How long.", 0.2, 60.0, 0.5),
                        Opt::integer("--count", "N", "How many.", 0, 100, 10),
                        Opt::choice("--mode", "MODE", "Which way.", &["fast", "slow"], "fast"),
                        Opt::flag("--loud", "Louder."),
                    ],
                    examples: vec!["Demo.exe --cli echo a b".into()],
                    result: "Fields: args.",
                    ..Command::new("echo", "Echo.", echo)
                },
                Command::new("fail", "Fails.", fail),
                Command::new("boom", "Panics.", boom),
                Command::new("slow", "Takes a while.", slow),
            ],
            notes: vec!["A note."],
        }
    }

    fn go(args: &[&str]) -> (i32, Vec<String>, Vec<Value>) {
        let out = Collected::new();
        let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let code = run(&argv, &app(), &out, &Interrupts::new(), &Mutex::new(RunState::default()));
        (code, out.lines(), out.objects())
    }

    fn last(lines: &[Value]) -> &Value {
        lines.last().expect("a result line")
    }

    #[test]
    fn a_command_writes_progress_then_exactly_one_result_line() {
        let (code, raw, lines) = go(&["echo", "a", "--seconds", "1.5", "b", "--count=7", "--mode", "SLOW", "--loud"]);
        assert_eq!(code, EXIT_OK);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["event"], "progress");
        assert!(raw[0].starts_with("{\"event\":\"progress\","), "{}", raw[0]);
        let r = last(&lines);
        assert!(raw[1].starts_with("{\"ok\":true,\"command\":\"echo\","), "{}", raw[1]);
        assert_eq!(r["args"], json!(["a", "b"]));
        assert_eq!(r["seconds"], 1.5);
        assert_eq!(r["count"], 7);
        assert_eq!(r["mode"], "slow");
        assert_eq!(r["loud"], true);
        assert_eq!(lines.iter().filter(|l| l.get("ok").is_some()).count(), 1);
    }

    #[test]
    fn defaults_apply_and_the_last_repeat_wins() {
        let (_, _, lines) = go(&["echo", "--count", "1", "--count", "2"]);
        let r = last(&lines);
        assert_eq!((r["seconds"].as_f64(), r["count"].as_u64(), r["mode"].as_str(), r["loud"].as_bool()), (Some(0.5), Some(2), Some("fast"), Some(false)));
    }

    #[test]
    fn lines_are_ascii_with_python_style_escapes() {
        let (_, raw, lines) = go(&["echo", "Ünlü çay", "--", "--not-an-option", "😀"]);
        for l in &raw {
            assert!(l.is_ascii(), "{l}");
            assert!(!l.contains('\n'));
        }
        assert!(raw[0].contains("\\u00e7\\u011f\\u0131\\u015f"), "{}", raw[0]);
        assert!(raw[1].contains("\\ud83d\\ude00"), "{}", raw[1]);
        assert_eq!(last(&lines)["args"], json!(["Ünlü çay", "--not-an-option", "😀"]));
    }

    #[test]
    fn usage_errors_exit_with_2_and_name_the_problem() {
        let cases: &[(&[&str], &str)] = &[
            (&[], "missing_command"),
            (&["nope"], "unknown_command"),
            (&["echo", "--what"], "unknown_option"),
            (&["echo", "--seconds"], "missing_value"),
            (&["echo", "--seconds", "--count", "1"], "missing_value"),
            (&["echo", "--seconds="], "missing_value"),
            (&["echo", "--seconds", "abc"], "invalid_value"),
            (&["echo", "--seconds", "0.1"], "invalid_value"),
            (&["echo", "--seconds", "NaN"], "invalid_value"),
            (&["echo", "--count", "-1"], "invalid_value"),
            (&["echo", "--count", "1.5"], "invalid_value"),
            (&["echo", "--mode", "medium"], "invalid_value"),
            (&["echo", "--loud=yes"], "invalid_value"),
            (&["fail", "extra"], "too_many_arguments"),
            (&["help", "nope"], "unknown_command"),
            (&["help", "a", "b"], "too_many_arguments"),
        ];
        for (args, code) in cases {
            let (exit, raw, lines) = go(args);
            assert_eq!(exit, EXIT_USAGE_ERROR, "{args:?}");
            assert_eq!(lines.len(), 1, "{args:?}");
            assert_eq!(lines[0]["ok"], false);
            assert_eq!(lines[0]["error"]["code"], *code, "{args:?}: {}", raw[0]);
            assert!(!lines[0]["error"]["message"].as_str().unwrap().is_empty());
        }
    }

    #[test]
    fn a_job_error_exits_with_1_and_carries_its_data() {
        let (code, raw, lines) = go(&["fail"]);
        assert_eq!(code, EXIT_JOB_ERROR);
        assert!(raw[0].starts_with("{\"ok\":false,\"command\":\"fail\",\"error\":{"), "{}", raw[0]);
        assert_eq!(lines[0]["error"]["code"], "no_luck");
        assert_eq!(lines[0]["tried"], 3);
    }

    #[test]
    fn a_panic_becomes_an_internal_error_result_line() {
        let (code, _, lines) = go(&["boom"]);
        assert_eq!(code, EXIT_JOB_ERROR);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["error"]["code"], "internal_error");
        assert!(lines[0]["error"]["message"].as_str().unwrap().contains("kaboom"));
    }

    #[test]
    fn help_lists_every_command_with_options_and_examples() {
        let (code, _, lines) = go(&["help"]);
        assert_eq!(code, EXIT_OK);
        let h = last(&lines);
        assert_eq!(h["app"], "Demo");
        assert_eq!(h["syntax"], "Demo.exe --cli <command> [arguments] [options]");
        let names: Vec<&str> = h["commands"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["echo", "fail", "boom", "slow", "help", "version"]);
        let echo = &h["commands"][0];
        assert_eq!(echo["options"][0], json!({"name": "--seconds", "value": "S", "default": 0.5, "help": "How long."}));
        assert_eq!(echo["options"][2]["choices"], json!(["fast", "slow"]));
        assert!(echo["options"][3].get("value").is_none());
        assert_eq!(h["exit_codes"]["2"], "wrong command, option or value (see error.code)");
        assert_eq!(h["global_options"][0]["name"], "--result");
        assert_eq!(h["notes"], json!(["A note."]));
        for one in [go(&["help", "echo"]), go(&["echo", "--help"]), go(&["--help"])] {
            assert_eq!(one.0, EXIT_OK);
        }
        let (_, _, only) = go(&["echo", "-h"]);
        assert_eq!(last(&only)["commands"].as_array().unwrap().len(), 1);
        assert_eq!(last(&only)["command"], "echo");
    }

    #[test]
    fn version_answers_with_name_and_version() {
        for args in [&["version"][..], &["--version"][..]] {
            let (code, raw, _) = go(args);
            assert_eq!(code, EXIT_OK);
            assert_eq!(raw, ["{\"ok\":true,\"command\":\"version\",\"app\":\"Demo\",\"version\":\"1.2.3\"}"]);
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kit-cli-io-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_result_file_is_utf8_and_matches_the_result_line() {
        let dir = scratch("result");
        let file = dir.join("sonuç.json");
        for flag in ["--result", "--out"] {
            let (code, _, lines) = go(&["echo", "Ünlü", flag, file.to_str().unwrap()]);
            assert_eq!(code, EXIT_OK);
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("Ünlü") && text.ends_with("}\n") && text.contains("\n  \"ok\": true"), "{text}");
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), *last(&lines));
            std::fs::remove_file(&file).unwrap();
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
        // A failed job writes its result file too.
        let (code, _, _) = go(&["fail", "--result", file.to_str().unwrap()]);
        assert_eq!(code, EXIT_JOB_ERROR);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved["error"]["code"], "no_luck");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_usage_error_is_written_to_the_result_file_too_and_replaces_an_older_result() {
        let dir = scratch("usage-result");
        let file = dir.join("r.json");
        let path = file.to_str().unwrap();
        let saved = || serde_json::from_str::<Value>(&std::fs::read_to_string(&file).unwrap()).unwrap();
        for (args, code) in [
            (vec!["echo", "--what", "--result", path], "unknown_option"),
            (vec!["echo", "--result", path, "--seconds", "0.1"], "invalid_value"),
            (vec!["echo", "--count", "-1", "--out", path], "invalid_value"),
            (vec!["echo", "--mode", "--result", path], "missing_value"),
            (vec!["fail", "extra", "--result", path], "too_many_arguments"),
            (vec!["echo", "--seconds=", "--result", path], "missing_value"),
            (vec!["nope", "--result", path], "unknown_command"),
            (vec!["help", "nope", "--result", path], "unknown_command"),
        ] {
            // An older, successful result sits in the file.
            let (ok, _, _) = go(&["version", "--result", path]);
            assert_eq!((ok, saved()["ok"].as_bool()), (EXIT_OK, Some(true)));
            let (exit, _, lines) = go(&args);
            assert_eq!(exit, EXIT_USAGE_ERROR, "{args:?}");
            assert_eq!(saved(), *last(&lines), "{args:?}: the file holds this run's failure");
            assert_eq!(saved()["error"]["code"], code, "{args:?}");
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n != "r.json").collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_result_file_is_found_before_the_arguments_are_checked() {
        let options = app().commands.remove(0).options;
        let find = |tokens: &[&str]| result_path_of(&options, &tokens.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(find(&["--result", "a.json"]), Some("a.json".into()));
        assert_eq!(find(&["--out=b.json", "word"]), Some("b.json".into()), "--out stands for --result here");
        assert_eq!(find(&["--result", "a.json", "--result", "c.json"]), Some("c.json".into()), "the last one counts");
        assert_eq!(find(&["--", "--result", "a.json"]), None, "after -- it is an argument");
        assert_eq!(find(&["--mode", "--result", "a.json"]), Some("a.json".into()), "a value never starts with --");
        assert_eq!(find(&["--count", "--", "--result", "a.json"]), Some("a.json".into()), "-- as a value, as parse_args takes it");
        assert_eq!(find(&["--loud", "--result", "a.json"]), Some("a.json".into()));
        assert_eq!(find(&["--result"]), None);
        assert_eq!(find(&["--result="]), None);
        assert_eq!(find(&["--result", "--loud"]), None);
        assert_eq!(find(&["--seconds", "1"]), None);
        // A command with an --out of its own: that one is not the result file.
        let own_out = [Opt::choice("--out", "FILE", "Its own.", &["x"], "x")];
        assert_eq!(result_path_of(&own_out, &["--out".into(), "x".into()]), None);
    }

    #[test]
    fn nothing_more_is_written_once_the_result_line_is_out() {
        // The panic hook or a forced stop wrote the result line while the command was still running.
        let out = Collected::new();
        let state = Mutex::new(RunState { finished: true, ..RunState::default() });
        let code = run(&["version".to_string()], &app(), &out, &Interrupts::new(), &state);
        assert_eq!(code, EXIT_JOB_ERROR);
        assert!(out.lines().is_empty(), "a second result line: {:?}", out.lines());
    }

    #[test]
    fn only_a_panic_of_the_command_itself_ends_the_run() {
        assert_eq!(on_panic(true, false), OnPanic::WriteAndExit);
        assert_eq!(on_panic(true, true), OnPanic::Exit, "never a second result line");
        assert_eq!(on_panic(false, false), OnPanic::Park, "a helper thread: the command goes on");
        assert_eq!(on_panic(false, true), OnPanic::Park, "after the result line: the process ends with the command's exit code");
    }

    #[test]
    fn the_second_ctrl_c_ends_the_process() {
        let presses = Presses::default();
        assert_eq!(presses.press(), Press::Stop);
        assert_eq!(presses.press(), Press::Force);
        assert_eq!(presses.press(), Press::Force);
    }

    #[test]
    fn an_output_without_a_reader_is_not_alive() {
        let out = Collected::new();
        out.line("a");
        assert!(out.alive());
        let closing = Collected::closing_after(1);
        assert!(closing.alive());
        closing.line("a");
        assert!(!closing.alive());
        assert!(!Collected::closing_after(0).alive());
    }

    #[test]
    fn a_bad_result_path_is_a_usage_error() {
        let dir = scratch("badpath");
        let (code, _, lines) = go(&["echo", "--result", dir.to_str().unwrap()]);
        assert_eq!((code, lines[0]["error"]["code"].as_str()), (EXIT_USAGE_ERROR, Some("invalid_value")));
        let missing = dir.join("no").join("such").join("r.json");
        let (code, _, lines) = go(&["echo", "--result", missing.to_str().unwrap()]);
        assert_eq!((code, lines[0]["error"]["code"].as_str()), (EXIT_USAGE_ERROR, Some("invalid_value")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ctrl_c_stops_the_command_and_still_writes_one_result_line() {
        let out = Collected::new();
        let interrupts = Arc::new(Interrupts::new());
        let i2 = interrupts.clone();
        let presser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            i2.interrupt();
        });
        let t0 = Instant::now();
        let code = run(&["slow".to_string()], &app(), &out, &interrupts, &Mutex::new(RunState::default()));
        presser.join().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        let lines = out.objects();
        assert_eq!(code, EXIT_JOB_ERROR);
        assert_eq!(last(&lines)["error"]["code"], "cancelled");
        assert_eq!(lines.iter().filter(|l| l.get("ok").is_some()).count(), 1);
        assert!(lines.len() > 2, "some progress came first");
        // After the run, a late Ctrl+C changes nothing.
        interrupts.interrupt();
        assert!(!interrupts.accepting.load(Ordering::SeqCst));
    }

    #[test]
    fn the_launcher_walk_only_climbs_to_real_older_parents() {
        // me, launcher, shell start times; the shell must be a real process that started before the launcher.
        assert!(is_launcher_chain(300, 200, 100, 1234));
        assert!(!is_launcher_chain(300, 200, 250, 1234), "the 'shell' is younger: a reused pid");
        assert!(!is_launcher_chain(150, 200, 100, 1234), "the 'launcher' is younger than us");
        assert!(!is_launcher_chain(300, 200, 0, 1234));
        assert!(!is_launcher_chain(300, 200, 100, 4), "never the system process");
    }

    #[test]
    fn fields_keep_their_order_and_replace_in_place() {
        let mut f = Fields::new().with("ok", true).with("command", "x").with("b", 1);
        f.set("ok", false);
        f.set("a", 2);
        assert_eq!(f.keys(), ["ok", "command", "b", "a"]);
        assert_eq!(encode_line(&f), "{\"ok\":false,\"command\":\"x\",\"b\":1,\"a\":2}");
        let nan = Fields::new().with("v", f64::NAN);
        assert_eq!(encode_line(&nan), "{\"v\":null}");
    }
}
