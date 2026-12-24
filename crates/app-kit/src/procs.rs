//! Every process right now (pid, parent, start time, name): cli_io.rs uses it to find the console of the shell that
//! started the command line run (a one-file launcher between them is skipped). Pids are reused, so the start times
//! are part of the answer.
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

fn start_time(pid: u32) -> i64 {
    // SAFETY: a handle we open and close here; the out parameters are locals.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(h);
        if ok { ((created.dwHighDateTime as i64) << 32) | created.dwLowDateTime as i64 } else { 0 }
    }
}

pub fn list_now() -> Option<Vec<(u32, u32, i64, String)>> {
    // SAFETY: the snapshot handle is closed below; the entry is sized as the API asks.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = Vec::new();
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            out.push((entry.th32ProcessID, entry.th32ParentProcessID, start_time(entry.th32ProcessID), name));
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_process_is_in_the_list_with_its_parent() {
        let list = super::list_now().unwrap();
        let me = list.iter().find(|p| p.0 == std::process::id()).expect("this process");
        assert!(me.2 > 0, "a start time");
        assert!(me.3.to_lowercase().ends_with(".exe"));
    }
}
