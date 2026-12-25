//! "Open with…": hands a picture's file to another app, which Windows and Linux
//! have a dialog of their own to choose, and a Mac a list of.
//!
//! All of it waits on a thread, so that the window stays alive meanwhile.

#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;
use winit::window::Window;

/// The apps that open a file, with their names, and the one it opens with by
/// itself first.
#[cfg(target_os = "macos")]
pub fn apps(file: &Path) -> Vec<(String, PathBuf)> {
    use objc2::rc::Retained;
    use objc2::runtime::NSObjectProtocol;
    use objc2::sel;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let Some(file) = NSURL::from_file_path(file) else {
        return Vec::new();
    };
    let own = std::env::current_exe().unwrap_or_default();
    let named = |app: Retained<NSURL>| {
        let path = app.to_file_path()?;
        let name = NSString::from_str(path.to_str()?);
        let name = NSFileManager::defaultManager().displayNameAtPath(&name);
        let name = name.to_string().trim_end_matches(".app").to_string();
        (!own.starts_with(&path)).then_some((name, path))
    };
    let workspace = NSWorkspace::sharedWorkspace();
    let first = workspace.URLForApplicationToOpenURL(&file).and_then(named);
    let mut all = Vec::new();
    // Before macOS 12 it names only that one.
    if workspace.respondsToSelector(sel!(URLsForApplicationsToOpenURL:)) {
        let others = workspace.URLsForApplicationsToOpenURL(&file);
        all.extend(others.iter().filter_map(named));
    }
    // One that is there twice opens as the one macOS names first.
    all.sort_by_key(|(name, _)| name.to_lowercase());
    all.dedup_by(|a, b| a.0 == b.0);
    all.retain(|(name, _)| first.as_ref().is_none_or(|first| first.0 != *name));
    first.into_iter().chain(all).collect()
}

/// Opens a file in this app, or in one that is picked among all there are.
#[cfg(target_os = "macos")]
pub fn open(
    window: &Window,
    file: PathBuf,
    app: Option<PathBuf>,
    say: impl Fn(String) + Send + 'static,
) {
    let picked = app.is_none().then(|| {
        let dialog = rfd::AsyncFileDialog::new()
            .add_filter("Apps", &["app"])
            .set_directory("/Applications");
        dialog.set_parent(window).pick_file()
    });
    std::thread::spawn(move || {
        let picked = picked.and_then(|picked| Some(pollster::block_on(picked)?.path().into()));
        let Some(app) = app.or(picked) else { return };
        let done = opening(&file, &app).output();
        if !done.is_ok_and(|done| done.status.success()) {
            let name = app.file_stem().unwrap_or_default().to_string_lossy();
            say(format!("{name} can't open it"));
        }
    });
}

/// The command for it, to which a name that starts with "-" would be an option.
#[cfg(target_os = "macos")]
fn opening(file: &Path, app: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("/usr/bin/open");
    let file = std::path::absolute(file).unwrap_or_else(|_| file.into());
    command.arg("-a").arg(app).arg(file);
    command
}

/// Has the system ask which app to open a file with, and open it.
#[cfg(not(target_os = "macos"))]
pub fn choose(window: &Window, file: PathBuf, say: impl Fn(String) + Send + 'static) {
    let parent = system::parent(window);
    std::thread::spawn(move || {
        let file = std::path::absolute(&file).unwrap_or(file);
        if let Err(why) = system::choose(&file, parent) {
            say(why);
        }
    });
}

#[cfg(windows)]
mod system {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{OAIF_EXEC, OPENASINFO, SHOpenWithDialog};
    use windows::core::PCWSTR;
    use winit::window::Window;

    /// A window that the dialog belongs to could do nothing until it is over.
    pub fn parent(_: &Window) -> Option<u32> {
        None
    }

    pub fn choose(file: &Path, _: Option<u32>) -> Result<(), String> {
        let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        let about = OPENASINFO {
            pcszFile: PCWSTR(name.as_ptr()),
            pcszClass: PCWSTR::null(),
            oaifInFlags: OAIF_EXEC,
        };
        // SAFETY: the name ends in a zero and outlives the dialog, and this
        // thread has used nothing of COM before.
        let done = unsafe {
            let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let done = SHOpenWithDialog(None, &raw const about);
            if ready.is_ok() {
                CoUninitialize();
            }
            done
        };
        match done {
            Err(why) if why.code() != ERROR_CANCELLED.to_hresult() => {
                Err(format!("Windows can't open it: {}", why.message()))
            }
            _ => Ok(()),
        }
    }
}

/// The portal of the desktop takes the file as an open one, which no command
/// can hand it. So this speaks to it through the library that all of D-Bus's
/// own commands use.
#[cfg(all(unix, not(target_os = "macos")))]
mod system {
    use libloading::{Library, Symbol};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    const NO_PORTAL: &str = "This desktop has no list of apps to choose from";

    /// How D-Bus marks what each value is.
    const STRING: c_int = b's' as c_int;
    const BOOLEAN: c_int = b'b' as c_int;
    const NUMBER: c_int = b'u' as c_int;
    const OPEN_FILE: c_int = b'h' as c_int;
    const PATH: c_int = b'o' as c_int;
    const ARRAY: c_int = b'a' as c_int;
    const VARIANT: c_int = b'v' as c_int;
    const ENTRY: c_int = b'e' as c_int;

    /// Where in a message it reads or writes, for the library alone. Its own
    /// takes 14 words at most.
    type At = [usize; 16];
    type Pointer = *mut c_void;

    /// Calls a function of the library by its name.
    macro_rules! dbus {
        ($library:ident.$name:ident($($value:expr => $kind:ty),*) $(-> $gives:ty)?) => {{
            let name = concat!(stringify!($name), "\0");
            let function: Symbol<unsafe extern "C" fn($($kind),*) $(-> $gives)?> =
                $library.get(name.as_bytes()).map_err(|e| e.to_string())?;
            function($($value),*)
        }};
    }

    /// The window for the dialog to be over. Wayland would have it named in a
    /// way that winit has no part in.
    pub use crate::display::x11_id as parent;

    pub fn choose(file: &Path, parent: Option<u32>) -> Result<(), String> {
        let parent = parent.map(|id| format!("x11:{id:x}")).unwrap_or_default();
        let parent = CString::new(parent).unwrap_or_default();
        // One that may be written to can also be saved by an app in a sandbox.
        let whole = OpenOptions::new().read(true).write(true).open(file);
        let writable = whole.is_ok();
        let file = whole.or_else(|_| File::open(file));
        let file = file.map_err(|e| e.to_string())?;
        // SAFETY: the functions are declared here as in the library's header, every
        // text ends in a zero, and what it gave is given back once, at the end.
        unsafe {
            // It keeps things of its own, and so is never let go of.
            let library = Library::new("libdbus-1.so.3").map_err(|_| NO_PORTAL)?;
            let library = &*Box::leak(Box::new(library));
            let bus =
                dbus!(library.dbus_bus_get_private(0 => c_int, null_mut() => Pointer) -> Pointer);
            if bus.is_null() {
                return Err(NO_PORTAL.into());
            }
            // By itself it would end the app along with the desktop's session.
            dbus!(library.dbus_connection_set_exit_on_disconnect(bus => Pointer, 0 => c_int));
            let answer = ask(library, bus, &file, writable, &parent);
            dbus!(library.dbus_connection_close(bus => Pointer));
            dbus!(library.dbus_connection_unref(bus => Pointer));
            match answer? {
                // Opened, or thought better of.
                0 | 1 => Ok(()),
                _ => Err("The desktop couldn't open it".into()),
            }
        }
    }

    /// Asks for the dialog, and waits for what came of it.
    unsafe fn ask(
        library: &Library,
        bus: Pointer,
        file: &File,
        writable: bool,
        parent: &CStr,
    ) -> Result<u32, String> {
        type Text = *const c_char;
        const REQUEST: &CStr = c"org.freedesktop.portal.Request";
        // SAFETY: as above, and each value is given and taken by a pointer to one
        // of the kind that is named with it.
        unsafe {
            let rule = c"type='signal',interface='org.freedesktop.portal.Request'";
            dbus!(library.dbus_bus_add_match(bus => Pointer, rule.as_ptr() => Text, null_mut() => Pointer));
            let message = dbus!(library.dbus_message_new_method_call(
                c"org.freedesktop.portal.Desktop".as_ptr() => Text,
                c"/org/freedesktop/portal/desktop".as_ptr() => Text,
                c"org.freedesktop.portal.OpenURI".as_ptr() => Text,
                c"OpenFile".as_ptr() => Text
            ) -> Pointer);
            macro_rules! add {
                ($to:ident, $kind:ident, $value:expr) => {{
                    let value = $value;
                    dbus!(library.dbus_message_iter_append_basic(
                        &mut $to => *mut At, $kind => c_int, (&raw const value).cast() => *const c_void) -> c_int);
                }};
            }
            let open = |to: &mut At, kind: c_int, holds: Text| {
                let mut inner: At = [0; 16];
                dbus!(library.dbus_message_iter_open_container(
                    to => *mut At, kind => c_int, holds => Text, &mut inner => *mut At) -> c_int);
                Ok::<_, String>(inner)
            };
            let close = |to: &mut At, mut inner: At| {
                dbus!(library.dbus_message_iter_close_container(
                    to => *mut At, &mut inner => *mut At) -> c_int);
                Ok::<_, String>(())
            };
            let mut at: At = [0; 16];
            dbus!(library.dbus_message_iter_init_append(message => Pointer, &mut at => *mut At));
            add!(at, STRING, parent.as_ptr());
            add!(at, OPEN_FILE, file.as_raw_fd());
            let mut options = open(&mut at, ARRAY, c"{sv}".as_ptr())?;
            for (name, on) in [(c"ask", true), (c"writable", writable)] {
                let mut entry = open(&mut options, ENTRY, null())?;
                add!(entry, STRING, name.as_ptr());
                let mut value = open(&mut entry, VARIANT, c"b".as_ptr())?;
                add!(value, BOOLEAN, u32::from(on));
                close(&mut entry, value)?;
                close(&mut options, entry)?;
            }
            close(&mut at, options)?;
            let reply = dbus!(library.dbus_connection_send_with_reply_and_block(
                bus => Pointer, message => Pointer, -1 => c_int, null_mut() => Pointer) -> Pointer);
            dbus!(library.dbus_message_unref(message => Pointer));
            if reply.is_null() {
                return Err(NO_PORTAL.into());
            }

            /// The first value in a message, if it is of this kind.
            macro_rules! first {
                ($message:expr, $kind:expr, $value:ident) => {{
                    let mut at: At = [0; 16];
                    let there = dbus!(library.dbus_message_iter_init(
                        $message => Pointer, &mut at => *mut At) -> c_int) != 0
                        && dbus!(library.dbus_message_iter_get_arg_type(&mut at => *mut At) -> c_int) == $kind;
                    if there {
                        dbus!(library.dbus_message_iter_get_basic(
                            &mut at => *mut At, (&raw mut $value).cast() => Pointer));
                    }
                    there
                }};
            }
            let mut request: Text = null();
            let known = first!(reply, PATH, request);
            let mut answer = None;
            while known && answer.is_none() {
                let message = dbus!(library.dbus_connection_pop_message(bus => Pointer) -> Pointer);
                if message.is_null() {
                    if dbus!(library.dbus_connection_read_write(bus => Pointer, -1 => c_int) -> c_int)
                        == 0
                    {
                        break;
                    }
                    continue;
                }
                let mut response = 0u32;
                if dbus!(library.dbus_message_is_signal(
                    message => Pointer, REQUEST.as_ptr() => Text, c"Response".as_ptr() => Text) -> c_int)
                    != 0
                    && dbus!(library.dbus_message_has_path(message => Pointer, request => Text) -> c_int)
                        != 0
                    && first!(message, NUMBER, response)
                {
                    answer = Some(response);
                }
                dbus!(library.dbus_message_unref(message => Pointer));
            }
            dbus!(library.dbus_message_unref(reply => Pointer));
            answer.ok_or_else(|| NO_PORTAL.into())
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn no_name_of_a_file_is_an_option() {
        let command = super::opening("-b.jpg".as_ref(), "/a.app".as_ref());
        let file = std::env::current_dir().unwrap().join("-b.jpg");
        assert_eq!(command.get_args().last(), Some(file.as_os_str()));
    }

    #[test]
    fn the_app_that_opens_a_file_by_itself_comes_first_and_none_twice() {
        let icon = concat!(env!("CARGO_MANIFEST_DIR"), "/packaging/icon.png");
        let all = super::apps(icon.as_ref());
        let names: Vec<_> = all.iter().map(|(name, _)| name.to_lowercase()).collect();
        assert!(names.contains(&"preview".into()), "{names:?}");
        assert!(names[1..].is_sorted(), "{names:?}");
        assert!(!names[1..].contains(&names[0]), "{names:?}");
    }
}
