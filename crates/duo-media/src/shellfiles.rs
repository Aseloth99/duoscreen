//! "Dosya Aktarımı" on the Windows side: where received files go (the Downloads folder) and the file / folder picker
//! of "Dosya Gönder…".
use std::path::PathBuf;

use windows::core::HSTRING;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, SHGetKnownFolderPath, FOLDERID_Downloads, FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};

/// The user's Downloads folder (where Windows says it is, also when it was moved to another drive).
pub fn downloads_dir() -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from).filter(|d| !d.as_os_str().is_empty())
    }
}

/// Where files from the other computer go: Downloads\DuoScreen (created when the first transfer comes in).
pub fn received_dir() -> PathBuf {
    let base = downloads_dir()
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("DuoScreen")
}

/// "Dosya Gönder…": Windows' own open dialog, several files (or folders with `folders`) at once. Runs on a thread of
/// its own (the dialog wants a single-threaded apartment); empty when the user cancelled. `owner`: the window the
/// dialog belongs to (0 = none, e.g. from the tray).
pub fn pick(folders: bool, title: &str, owner: isize) -> Vec<PathBuf> {
    let title = title.to_string();
    std::thread::Builder::new()
        .name("duo-pick".into())
        .spawn(move || unsafe {
            let inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
            let out = pick_inner(folders, &title, owner).unwrap_or_default();
            if inited {
                CoUninitialize();
            }
            out
        })
        .ok()
        .and_then(|h| h.join().ok())
        .unwrap_or_default()
}

unsafe fn pick_inner(folders: bool, title: &str, owner: isize) -> windows::core::Result<Vec<PathBuf>> {
    let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    let mut opts = dlg.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
    if folders {
        opts |= FOS_PICKFOLDERS;
    }
    dlg.SetOptions(opts)?;
    dlg.SetTitle(&HSTRING::from(title))?;
    let parent = (owner != 0).then_some(HWND(owner as *mut _));
    if dlg.Show(parent).is_err() {
        // cancelled (or no dialog could be shown)
        return Ok(vec![]);
    }
    let items = dlg.GetResults()?;
    let mut out = vec![];
    for i in 0..items.GetCount()? {
        let item = items.GetItemAt(i)?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        if let Ok(s) = name.to_string() {
            out.push(PathBuf::from(s));
        }
        CoTaskMemFree(Some(name.0 as *const _));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn received_files_go_under_downloads() {
        // read-only: asks Windows where Downloads is (nothing is created)
        let d = received_dir();
        assert!(d.ends_with("DuoScreen"), "{d:?}");
        if let Some(dl) = downloads_dir() {
            assert_eq!(d.parent(), Some(dl.as_path()));
            assert!(dl.is_absolute());
        }
    }
}
