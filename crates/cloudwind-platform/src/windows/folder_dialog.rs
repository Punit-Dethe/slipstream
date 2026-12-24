//! The Explorer folder picker.

use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use windows::{
    core::{HRESULT, HSTRING},
    Win32::{
        Foundation::ERROR_CANCELLED,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
            FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        },
    },
};

use crate::{PlatformError, Result};

/// Ask for a folder, starting at `start` when it exists. `Ok(None)` means the user cancelled.
/// Blocks until the window closes; call it on a thread of its own.
pub fn pick_folder(title: &str, start: &Path) -> Result<Option<PathBuf>> {
    // SAFETY: COM is initialised for this thread and released again after the dialog is gone.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let picked = show(title, start).map_err(|error| PlatformError::Os {
        op: "IFileOpenDialog",
        code: i64::from(error.code().0),
    });
    if com.is_ok() {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    picked
}

fn show(title: &str, start: &Path) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: plain COM calls on this thread's apartment; the returned path is copied and freed.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        if start.is_dir() {
            let start: Vec<u16> = start.as_os_str().encode_wide().collect();
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from_wide(&start), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
        }
        if let Err(error) = dialog.Show(None) {
            return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(PathBuf::from(text?)))
    }
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

    /// Opens the real window for a moment and closes it again.
    #[test]
    #[ignore = "opens a window on the desktop"]
    fn closing_the_picker_is_a_cancel() {
        let title = "Slipstream folder picker test";
        let closer = thread::spawn(move || {
            let wide: Vec<u16> = title.encode_utf16().chain([0]).collect();
            for _ in 0..100 {
                thread::sleep(Duration::from_millis(100));
                // SAFETY: `wide` is null-terminated and outlives both calls.
                let window = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
                if !window.is_null() {
                    thread::sleep(Duration::from_millis(300));
                    unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
                    return true;
                }
            }
            false
        });
        let picked = super::pick_folder(title, &std::env::temp_dir()).unwrap();
        assert!(closer.join().unwrap(), "the window never appeared");
        assert_eq!(picked, None);
    }
}
