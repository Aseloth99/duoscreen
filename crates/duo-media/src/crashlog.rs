//! A last word when the process crashes in native code (a driver, a codec): which module and offset, the
//! exception code and the stack, appended to a log file the user can send. Never prevents the crash itself.
use std::io::Write;
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};

static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();

/// Installs the handler. `path` = file to append to (None = only standard error).
pub fn install(path: Option<std::path::PathBuf>) {
    let _ = PATH.set(path);
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}

/// "nvwgf2umx.dll+0x1234" for a code address.
pub fn describe_address(addr: usize) -> String {
    unsafe {
        let mut m = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut m).is_err() {
            return format!("0x{addr:x}");
        }
        let mut buf = [0u16; 260];
        let n = GetModuleFileNameW(Some(m), &mut buf) as usize;
        let full = String::from_utf16_lossy(&buf[..n]);
        let name = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
        format!("{name}+0x{:x}", addr - m.0 as usize)
    }
}

unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
    let mut text = String::new();
    if let Some(rec) = info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) {
        let addr = rec.ExceptionAddress as usize;
        text.push_str(&format!(
            "DuoScreen çöktü: kod 0x{:08X} adres {} iş parçacığı {:?}\n",
            rec.ExceptionCode.0 as u32,
            describe_address(addr),
            std::thread::current().name().unwrap_or("?")
        ));
        if rec.NumberParameters >= 2 {
            text.push_str(&format!("  erişim: tür {} adres 0x{:x}\n", rec.ExceptionInformation[0], rec.ExceptionInformation[1]));
        }
    }
    // raw frames as module+offset (driver and codec DLLs have no symbols here)
    let mut frames = [std::ptr::null_mut(); 48];
    let n = windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(0, &mut frames, None) as usize;
    for (i, f) in frames[..n].iter().enumerate() {
        text.push_str(&format!("  #{i:02} {}\n", describe_address(*f as usize)));
    }
    text.push_str(&format!("{}\n", std::backtrace::Backtrace::force_capture()));
    eprintln!("{text}");
    if let Some(Some(p)) = PATH.get() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = f.write_all(text.as_bytes());
        }
    }
    0 // EXCEPTION_CONTINUE_SEARCH: Windows ends the process as usual
}
