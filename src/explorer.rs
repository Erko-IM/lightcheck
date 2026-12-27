//! The order in which Explorer shows a folder, as an open window of it tells.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::*;
use windows::core::{Interface, PWSTR, Result};

/// The names of all that is in a folder, in the order Explorer shows them. Of
/// two windows with the folder it is the one in which `picture` is selected.
///
/// The last order goes on for its folder where no window shows it any more.
pub fn shown(folder: &Path, picture: Option<&OsStr>) -> Option<Vec<OsString>> {
    // More than enough for thousands of files, and an Explorer that hangs
    // would never answer.
    const MOST: Duration = Duration::from_secs(2);
    static LAST: Mutex<Option<(PathBuf, Vec<OsString>)>> = Mutex::new(None);

    let (send, answer) = mpsc::channel();
    let asked = (folder.to_path_buf(), picture.map(OsStr::to_os_string));
    std::thread::spawn(move || {
        // SAFETY: this thread is new, and all that `ask` holds is gone before
        // the second call.
        let names = unsafe {
            let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let names = ask(&asked.0, asked.1.as_deref());
            if ready.is_ok() {
                CoUninitialize();
            }
            names
        };
        let _ = send.send(names);
    });
    let names = answer.recv_timeout(MOST).ok().and_then(Result::ok);
    let mut last = LAST.lock().unwrap_or_else(|broken| broken.into_inner());
    if let Some(names) = names.flatten() {
        *last = Some((folder.into(), names));
    }
    let same = last.as_ref().filter(|(of, _)| of == folder);
    same.map(|(_, names)| names.clone())
}

/// # Safety
///
/// COM must be ready on this thread.
unsafe fn ask(folder: &Path, picture: Option<&OsStr>) -> Result<Option<Vec<OsString>>> {
    let mut first = None;
    // SAFETY: as the caller says.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
        // Each tab counts, and so do windows of other kinds.
        let all = (0..windows.Count()?).filter_map(|i| view(&windows, i).ok());
        let all: Vec<_> = all.filter_map(|v| Some((path(&v).ok()?, v))).collect();
        for view in of_folder(folder, all) {
            let selected = view.GetSelection(false).and_then(|items| names(&items));
            let here = picture
                .is_some_and(|picture| selected.is_ok_and(|all| all.iter().any(|n| n == picture)));
            if here || first.is_none() {
                let all = _SVGIO(SVGIO_ALLVIEW.0 | SVGIO_FLAG_VIEWORDER.0);
                first = Some(names(&view.Items::<IShellItemArray>(all)?)?);
            }
            if here {
                break;
            }
        }
    }
    Ok(first)
}

/// Those of the windows, each with what it shows, that show this folder.
///
/// It may have two names, as one on another computer does that has a letter,
/// too. Only the disk tells, and that of some other window may be long gone or
/// asleep, so it is asked only where no window has the folder by its own name.
fn of_folder<T>(folder: &Path, windows: Vec<(PathBuf, T)>) -> Vec<T> {
    let name = folder.as_os_str();
    let named = |path: &Path| path.as_os_str().eq_ignore_ascii_case(name);
    let by_name = windows.iter().any(|(path, _)| named(path));
    let whole = if by_name {
        None
    } else {
        folder.canonicalize().ok()
    };
    let same = |path: &Path| match &whole {
        Some(whole) => path.canonicalize().is_ok_and(|path| path == *whole),
        None => named(path),
    };
    let all = windows.into_iter().filter(|(path, _)| same(path));
    all.map(|(_, window)| window).collect()
}

/// # Safety
///
/// COM must be ready on this thread.
unsafe fn view(windows: &IShellWindows, i: i32) -> Result<IFolderView2> {
    // SAFETY: as the caller says.
    unsafe {
        let window = windows.Item(&VARIANT::from(i))?;
        let browser: IShellBrowser = window
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        browser.QueryActiveShellView()?.cast()
    }
}

/// The folder a view shows, if it is one on a disk.
///
/// # Safety
///
/// COM must be ready on this thread.
unsafe fn path(view: &IFolderView2) -> Result<PathBuf> {
    // SAFETY: as the caller says, and what Windows gives is given back.
    unsafe {
        let folder = view.GetFolder::<IPersistFolder2>()?.GetCurFolder()?;
        let item = SHCreateItemFromIDList::<IShellItem>(folder);
        CoTaskMemFree(Some(folder.cast()));
        taken(item?.GetDisplayName(SIGDN_FILESYSPATH)?).map(PathBuf::from)
    }
}

/// # Safety
///
/// COM must be ready on this thread.
unsafe fn names(items: &IShellItemArray) -> Result<Vec<OsString>> {
    // SAFETY: as the caller says.
    unsafe {
        let all = 0..items.GetCount()?;
        // With its ending, also where Explorer hides that.
        all.map(|i| {
            taken(
                items
                    .GetItemAt(i)?
                    .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?,
            )
        })
        .collect()
    }
}

/// # Safety
///
/// It must be a text that Windows made for the caller, which is given back.
unsafe fn taken(text: PWSTR) -> Result<OsString> {
    // SAFETY: as the caller says.
    unsafe {
        let own = OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        Ok(own)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::core::GUID;

    const SIZE: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
        pid: 12,
    };

    /// Asks for something again and again until it is there.
    fn wait<T>(mut ask: impl FnMut() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            if let Some(there) = ask() {
                return Some(there);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        None
    }

    #[test]
    fn a_window_is_found_by_the_name_of_its_folder_and_else_by_the_folder() {
        let windows = |names: &[&str]| -> Vec<(PathBuf, usize)> {
            names.iter().map(PathBuf::from).zip(0..).collect()
        };
        // On a disk that isn't there, which nobody has to wait for.
        let gone = windows(&[r"\\gone\Photos", r"Q:\PHOTOS\May", r"Q:\Photos"]);
        assert_eq!(of_folder(Path::new(r"Q:\Photos\may"), gone), [1]);
        let here = std::env::temp_dir().canonicalize().unwrap();
        let other = here.join(r"..").join(here.file_name().unwrap());
        let names = [r"Q:\Photos", here.to_str().unwrap()];
        assert_eq!(of_folder(&other, windows(&names)), [1]);
    }

    #[test]
    #[ignore = "opens a window of Explorer"]
    fn pictures_come_in_the_order_of_their_window() {
        let folder = std::env::temp_dir().join(format!("lightcheck-shown-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (name, size) in [("a.png", 3000), ("b.png", 90_000), ("c.png", 20_000)] {
            std::fs::write(folder.join(name), vec![0; size]).unwrap();
        }
        assert_eq!(shown(&folder, None), None, "no window shows it");
        let _ = std::process::Command::new("explorer.exe")
            .arg(&folder)
            .spawn();
        if wait(|| shown(&folder, None).filter(|all| all.len() == 3)).is_none() {
            println!("there is no Explorer here to ask");
            return;
        }
        // SAFETY: this thread ends with the test.
        let find = || unsafe {
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
            let all = 0..windows.Count().ok()?;
            let here = folder.canonicalize().ok()?;
            all.filter_map(|i| Some((i, view(&windows, i).ok()?)))
                .find(|(_, view)| {
                    path(view).is_ok_and(|at| at.canonicalize().is_ok_and(|at| at == here))
                })
                .map(|(i, view)| (windows.Item(&VARIANT::from(i)), view))
        };
        let expect = |want: [&str; 3]| {
            let same = |all: &Vec<OsString>| all.iter().eq(want.iter());
            assert!(
                wait(|| shown(&folder, None).filter(same)).is_some(),
                "{want:?}"
            );
        };
        // SAFETY: as above.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let (window, view) = find().unwrap();
            for (direction, want) in [
                (SORT_DESCENDING, ["b.png", "c.png", "a.png"]),
                (SORT_ASCENDING, ["a.png", "c.png", "b.png"]),
            ] {
                view.SetSortColumns(&[SORTCOLUMN {
                    propkey: SIZE,
                    direction,
                }])
                .unwrap();
                expect(want);
            }
            window
                .unwrap()
                .cast::<IWebBrowser2>()
                .unwrap()
                .Quit()
                .unwrap();
        }
        // The order goes on once the window is closed.
        assert!(wait(|| find().is_none().then_some(())).is_some());
        expect(["a.png", "c.png", "b.png"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
