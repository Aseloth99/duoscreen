//! Windows' libraries come from Windows' own folder, never from beside the program. An exe that is run from Downloads
//! would otherwise take a `version.dll` or `dxgi.dll` lying there (what game mods are made of) for Windows' own: it breaks,
//! or it runs somebody else's code.
//!
//! Two halves, and both are needed: what the exe itself names is loaded before its first line runs, so the linker is told
//! (`/DEPENDENTLOADFLAG:0x800` in the app's build.rs); everything loaded later is settled here.

/// The first line of `main`. A library named by its whole path still loads from there (the player's, a file chooser's).
pub fn from_windows_only() {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
    // SAFETY: a setting of this process. If it is refused the program works as it did without.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::core::HSTRING;

    /// Loads the library and lets it go again: whether it was found.
    fn found(name: &str) -> bool {
        unsafe { LoadLibraryW(&HSTRING::from(name)).map(|l| _ = FreeLibrary(l)).is_ok() }
    }

    #[test]
    fn a_library_beside_the_program_is_not_taken() {
        let name = format!("beside-{}.dll", std::process::id());
        let beside = std::env::current_exe().unwrap().with_file_name(&name);
        std::fs::copy(r"C:\Windows\System32\version.dll", &beside).unwrap();
        let before = found(&name);
        super::from_windows_only();
        let (after, whole_path, windows_own) = (found(&name), found(&beside.to_string_lossy()), found("version.dll"));
        std::fs::remove_file(&beside).unwrap();
        assert!(before, "this is what happens without it");
        assert!(!after, "{name} came from beside the program");
        assert!(whole_path && windows_own);
    }
}
