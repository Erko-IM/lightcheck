//! What the system's own file manager does for a file: showing where it is,
//! and putting it in the trash.

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// What people call it there.
pub const MANAGER: &str = if cfg!(target_os = "macos") {
    "Finder"
} else if cfg!(windows) {
    "Explorer"
} else {
    "its folder"
};

pub const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

pub const TO_TRASH: &str = if cfg!(windows) {
    "Move to the Recycle Bin"
} else {
    "Move to the Trash"
};

/// A time as clocks here show it, to the minute.
pub fn local(at: SystemTime) -> Option<String> {
    let seconds = at.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let seconds = libc::time_t::try_from(seconds).ok()?;
    // SAFETY: zeros will do for its numbers, and for a pointer that nobody
    // follows here, until the call has filled it in.
    let at = unsafe {
        let mut at: libc::tm = std::mem::zeroed();
        #[cfg(unix)]
        let done = !libc::localtime_r(&raw const seconds, &raw mut at).is_null();
        #[cfg(windows)]
        let done = libc::localtime_s(&raw mut at, &raw const seconds) == 0;
        done.then_some(at)?
    };
    let (year, month) = (at.tm_year + 1900, at.tm_mon + 1);
    let (day, hour, minute) = (at.tm_mday, at.tm_hour, at.tm_min);
    Some(format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}"))
}

/// Opens the folder a file is in, with the file picked out.
pub fn reveal(path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    #[cfg(target_os = "macos")]
    let started = Command::new("/usr/bin/open").arg("-R").arg(&path).spawn();
    #[cfg(windows)]
    let started = {
        use std::os::windows::process::CommandExt;
        // Explorer reads its line by its own rules, with only the path in
        // quotes, which no path can have in it.
        Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let started = {
        let shown = Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--dest=org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
            ])
            .arg("org.freedesktop.FileManager1.ShowItems")
            .arg(format!("array:string:{}", address(&path)))
            .arg("string:")
            .output();
        if shown.is_ok_and(|done| done.status.success()) {
            return;
        }
        Command::new("xdg-open")
            .arg(path.parent().unwrap_or(&path))
            .spawn()
    };
    if let Ok(mut child) = started {
        // Waited for, or it stays in the list of processes after its end.
        std::thread::spawn(move || child.wait());
    }
}

/// As a `file:` address, which a list for D-Bus also can't have a comma in.
#[cfg(all(unix, not(target_os = "macos")))]
fn address(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            out.push(byte.into());
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Opens the page of Windows' settings where lightcheck can be made the app
/// for formats that somebody has picked another for. No app may do that itself.
#[cfg(windows)]
pub fn choose_as_default() {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::w;
    let page = w!("ms-settings:defaultapps?registeredAppUser=lightcheck");
    // SAFETY: both texts end in a zero, and nothing else is given.
    unsafe { ShellExecuteW(None, w!("open"), page, None, None, SW_SHOWNORMAL) };
}

/// Puts a file in the trash. Where there is none, as on some network disks,
/// it stays where it is.
#[cfg(target_os = "macos")]
pub fn trash(path: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSURL};
    let url = NSURL::from_file_path(path).ok_or("not a file")?;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|e| e.localizedDescription().to_string())
}

/// Windows asks before it deletes a file that is too large for the Recycle
/// Bin, or on a disk without one.
#[cfg(windows)]
pub fn trash(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    use windows::core::PCWSTR;
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    // A list of names, each ending in a zero, and one more for the list.
    let names: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(names.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING).0 as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut operation) };
    if operation.fAnyOperationsAborted.as_bool() {
        return Err("left where it is".into());
    }
    if result == 0 {
        Ok(())
    } else {
        Err(format!("Windows can't, with error {result:#x}"))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn trash(path: &Path) -> Result<(), String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let done = Command::new("gio")
        .arg("trash")
        .arg("--")
        .arg(path)
        .output()
        .map_err(|e| format!("gio: {e}"))?;
    if done.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&done.stderr).trim().into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_time_is_one_of_here() {
        // India's, five and a half hours ahead of London in winter. Windows takes
        // the first three letters for the name, however many there are.
        const HERE: &str = "IST-5:30";
        if std::env::var_os("TZ").is_some_and(|zone| zone == HERE) {
            // Noon in London in summer.
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_781_521_200);
            assert_eq!(super::local(at).unwrap(), "2026-06-15 16:30");
            return;
        }
        // A program has one zone from its start on, so this is one of its own.
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "files::tests::a_time_is_one_of_here"])
            .env("TZ", HERE)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(said.contains("1 passed"), "{said}");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn an_address_has_nothing_in_it_that_ends_it_early() {
        assert_eq!(
            super::address("/a b/ü,%.jpg".as_ref()),
            "file:///a%20b/%C3%BC%2C%25.jpg"
        );
    }
}
