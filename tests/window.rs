//! The window itself, on Windows. All other tests draw without one, so only
//! this one shows that what they draw gets to the screen.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmFlush, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};

/// Asks for something again and again until it is there.
fn wait<T>(seconds: u64, mut ask: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(there) = ask() {
            return Some(there);
        }
        if start.elapsed() > Duration::from_secs(seconds) {
            return None;
        }
        sleep(Duration::from_millis(100));
    }
}

fn find(title: &str) -> Option<HWND> {
    // SAFETY: the title lives until the call is over.
    unsafe { FindWindowW(PCWSTR::null(), &HSTRING::from(title)) }.ok()
}

/// The picture: a quarter each of red, green, blue and white.
const FOUR: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255; 3]];

/// A file of it, larger than any window, so that it always fills one from top to
/// bottom.
fn four() -> Vec<u8> {
    let side = 2400;
    let quarter = |i: usize| i % side / (side / 2) + i / side / (side / 2) * 2;
    let mut picture = format!("P6\n{side} {side}\n255\n").into_bytes();
    picture.extend((0..side * side).flat_map(|i| FOUR[quarter(i)]));
    picture
}

/// What the screen shows of the inside of a window.
struct Shot {
    size: [usize; 2],
    /// Blue, green, red and a byte that means nothing, from the top down.
    pixels: Vec<u8>,
}

impl Shot {
    fn of(window: HWND) -> Shot {
        let (mut inside, mut corner) = (RECT::default(), POINT::default());
        // SAFETY: all that is made here is given back here, and there is as
        // much room for the pixels as the header says.
        unsafe {
            GetClientRect(window, &raw mut inside).expect("a window that is open");
            let _ = ClientToScreen(window, &raw mut corner);
            let (w, h) = (inside.right, inside.bottom);
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let before = SelectObject(memory, bitmap.into());
            let copied = BitBlt(
                memory,
                0,
                0,
                w,
                h,
                Some(screen),
                corner.x,
                corner.y,
                SRCCOPY,
            );
            SelectObject(memory, before);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let size = [w as usize, h as usize];
            let mut pixels = vec![0; size[0] * size[1] * 4];
            let to = Some(pixels.as_mut_ptr().cast());
            GetDIBits(
                memory,
                bitmap,
                0,
                h as u32,
                to,
                &raw mut info,
                DIB_RGB_COLORS,
            );
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            copied.expect("a screen that can be copied");
            Shot { size, pixels }
        }
    }

    /// Red, green and blue so far from the middle.
    fn at(&self, x: isize, y: isize) -> [u8; 3] {
        let [w, h] = self.size;
        let (x, y) = (
            (w / 2).saturating_add_signed(x),
            (h / 2).saturating_add_signed(y),
        );
        let p = &self.pixels[(y.min(h - 1) * w + x.min(w - 1)) * 4..][..3];
        [p[2], p[1], p[0]]
    }

    /// Where it isn't the picture in the middle, as high as the window: the
    /// place, what is there and what belongs there.
    fn wrong(&self) -> Vec<([isize; 2], [u8; 3], [u8; 3])> {
        let edge = self.size[1] as isize / 2;
        let row = |x: isize| [[-x, -50], [x, -50], [-x, 50], [x, 50]];
        let mut places: Vec<_> = row(50).into_iter().zip(FOUR).collect();
        places.extend(row(edge - 20).into_iter().zip(FOUR));
        places.extend([-1, 1].map(|side| ([side * (edge + 20), 0], [0; 3])));
        // A screen has colours of its own, but red stays more red than others.
        let right = |(got, want): (u8, u8)| if want > 0 { got > 160 } else { got < 110 };
        places
            .into_iter()
            .map(|(at, want)| (at, self.at(at[0], at[1]), want))
            .filter(|(_, got, want)| !got.iter().copied().zip(*want).all(right))
            .collect()
    }

    /// Next to this test, for a person to look at.
    fn save(&self, name: &str) {
        let this = std::env::current_exe().unwrap();
        let file = fs::File::create(this.with_file_name(name)).unwrap();
        let mut png = png::Encoder::new(file, self.size[0] as u32, self.size[1] as u32);
        png.set_color(png::ColorType::Rgb);
        let pixels = self.pixels.as_chunks::<4>().0;
        let pixels: Vec<u8> = pixels.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        let mut png = png.write_header().unwrap();
        png.write_image_data(&pixels).unwrap();
    }
}

/// The windows of a program, the ones nobody sees included.
fn windows_of(program: u32) -> Vec<HWND> {
    unsafe extern "system" fn each(window: HWND, to: LPARAM) -> BOOL {
        let mut of = 0;
        // SAFETY: `to` is what `EnumWindows` was given below, and the rest is
        // numbers.
        unsafe {
            let (program, all) = &mut *(to.0 as *mut (u32, Vec<HWND>));
            GetWindowThreadProcessId(window, Some(&raw mut of));
            if of == *program {
                all.push(window);
            }
        }
        true.into()
    }
    let mut all = (program, Vec::new());
    // SAFETY: `all` is there until the call is over.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
    all.1
}

/// How many of them leave Windows without an answer. One is enough for the
/// program to hang when the keyboard changes its language, and for others to
/// wait on it.
fn deaf(program: u32) -> usize {
    let answers = |window: &HWND| {
        let mut said = 0;
        let to = Some(&raw mut said);
        // SAFETY: numbers, and room for one more.
        let answer = unsafe {
            SendMessageTimeoutW(
                *window,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_NORMAL,
                5000,
                to,
            )
        };
        answer.0 != 0
    };
    let all = windows_of(program);
    all.iter().filter(|window| !answers(window)).count()
}

/// Hears of every window that is shown or hidden from now on, however short.
struct Hears(HWINEVENTHOOK);

/// Whether one was shown, and which.
static HEARD: Mutex<Vec<(bool, usize)>> = Mutex::new(Vec::new());

impl Hears {
    fn new() -> Self {
        unsafe extern "system" fn each(
            _: HWINEVENTHOOK,
            event: u32,
            window: HWND,
            object: i32,
            _: i32,
            _: u32,
            _: u32,
        ) {
            if object == OBJID_WINDOW.0 {
                let shown = event == EVENT_OBJECT_SHOW;
                HEARD.lock().unwrap().push((shown, window.0 as usize));
            }
        }
        HEARD.lock().unwrap().clear();
        // Only a thread that has looked for a message is sent any.
        // SAFETY: room for a message.
        let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
        let (shown, hidden) = (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE);
        // SAFETY: a function that stays, and it is told on this thread alone.
        let hook = unsafe {
            SetWinEventHook(shown, hidden, None, Some(each), 0, 0, WINEVENT_OUTOFCONTEXT)
        };
        assert!(!hook.is_invalid(), "nothing is heard");
        Self(hook)
    }

    /// Each time this window was shown (`true`) or hidden, in turn.
    fn of(&self, window: HWND) -> Vec<bool> {
        let mut message = MSG::default();
        // SAFETY: room for a message. What there is to hear comes along.
        while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {}
        let heard = HEARD.lock().unwrap();
        let of = heard.iter().filter(|(_, of)| *of == window.0 as usize);
        of.map(|(shown, _)| *shown).collect()
    }
}

impl Drop for Hears {
    fn drop(&mut self) {
        // SAFETY: what was set above.
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

/// Whether there is anything of a window on the screen. One may be shown and
/// be kept out of sight all the same.
fn seen(window: HWND) -> bool {
    let (mut place, mut cloaked) = (RECT::default(), 0u32);
    // SAFETY: a window, and as much room as is said.
    unsafe {
        let _ = GetWindowRect(window, &raw mut place);
        let size = size_of::<u32>() as u32;
        let to = (&raw mut cloaked).cast();
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, to, size);
        IsWindowVisible(window).as_bool() && cloaked == 0 && place.right - place.left > 200
    }
}

/// One test at a time has the screen.
static SCREEN: Mutex<()> = Mutex::new(());

fn nobody_sees() -> bool {
    // SAFETY: a call without anything of ours in it.
    let nobody = unsafe { GetPixel(GetDC(None), 0, 0) }.0 == CLR_INVALID;
    if nobody {
        eprintln!("nobody is logged in to see a window, so there is none to test");
    }
    nobody
}

/// Pressed and never let go: a release sent like this would overtake the
/// letter that Windows makes of the press.
fn press(window: HWND, key: usize, place: isize) {
    let place = LPARAM(place << 16 | 1);
    // SAFETY: a message with no more than numbers in it.
    unsafe { PostMessageW(Some(window), WM_KEYDOWN, WPARAM(key), place) }.unwrap();
}

/// The one an installer put there, if told where, or else the one just built.
fn lightcheck() -> Command {
    let program = std::env::var_os("LIGHTCHECK_EXE");
    Command::new(program.unwrap_or(env!("CARGO_BIN_EXE_lightcheck").into()))
}

/// Started as Explorer starts what is double-clicked, which it tells to show its
/// window as any other. Windows takes that for what a program says itself when it
/// first shows one. Gone with the test, however that ends.
struct DoubleClicked(PROCESS_INFORMATION);

impl DoubleClicked {
    fn new(file: &Path, data: &Path) -> Self {
        let program = lightcheck().get_program().to_owned();
        let line = format!("\"{}\" \"{}\"", program.display(), file.display());
        let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
        // In the order Windows wants them in.
        let mut all: BTreeMap<OsString, OsString> = std::env::vars_os()
            .map(|(name, value)| (name.to_ascii_uppercase(), value))
            .collect();
        all.insert("APPDATA".into(), data.into());
        let mut variables = Vec::new();
        for (name, value) in all {
            variables.extend(name.encode_wide().chain([b'='.into()]));
            variables.extend(value.encode_wide().chain([0]));
        }
        variables.push(0);
        let how = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: SW_SHOWNORMAL.0 as u16,
            ..Default::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        // SAFETY: a line to write in and variables, both of which end in a zero and
        // live until the call is over, as do the others.
        unsafe {
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_UNICODE_ENVIRONMENT,
                Some(variables.as_ptr().cast()),
                PCWSTR::null(),
                &raw const how,
                &raw mut started,
            )
        }
        .unwrap();
        Self(started)
    }
}

impl Drop for DoubleClicked {
    fn drop(&mut self) {
        // SAFETY: a program started above, and its thread.
        unsafe {
            let _ = TerminateProcess(self.0.hProcess, 1);
            let _ = WaitForSingleObject(self.0.hProcess, 10_000);
            let _ = (CloseHandle(self.0.hThread), CloseHandle(self.0.hProcess));
        }
    }
}

/// Gone with the test, however that ends.
struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_picture_gets_to_the_screen() {
    gets_to_the_screen("automatic", "");
}

/// Asked for by hand, 10 bits in a window are tried on any Windows, with
/// OpenGL. Without a driver that has them, it is the same as ever.
#[test]
fn a_picture_gets_to_the_screen_in_ten_bits() {
    gets_to_the_screen("ten", "ten-");
}

fn gets_to_the_screen(depth: &str, name: &str) {
    let _screen = SCREEN.lock();
    if nobody_sees() {
        return;
    }
    let folder = format!("lightcheck-window-{name}{}", std::process::id());
    let folder = std::env::temp_dir().join(folder);
    let settings_file = folder.join("lightcheck").join("settings.toml");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(&settings_file, format!("depth = \"{depth}\"\n")).unwrap();
    fs::write(folder.join("four.ppm"), four()).unwrap();

    let start = lightcheck()
        .arg(folder.join("four.ppm"))
        // Where it keeps its settings, as nobody's own are to matter.
        .env("APPDATA", &folder)
        .spawn();
    let mut app = App(start.unwrap());
    let window = wait(60, || {
        assert!(find("lightcheck has to close").is_none(), "it can't");
        find("four.ppm - lightcheck")
    });
    let window = window.expect("a window with the picture's name");
    // The screen itself is looked at, so nothing may lie on the window.
    let still = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // SAFETY: a window and numbers.
    unsafe { SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, still) }.unwrap();

    let fills = |not: [usize; 2], shot: &str| {
        let name = &format!("{name}{shot}");
        let there = wait(30, || {
            Some(Shot::of(window)).filter(|shot| shot.size != not && shot.wrong().is_empty())
        });
        let shot = there.unwrap_or_else(|| {
            let shot = Shot::of(window);
            shot.save(name);
            panic!("{name}, {:?}, shows {:?}", shot.size, shot.wrong());
        });
        shot.save(name);
        shot.size
    };
    let size = fills([0; 2], "window.png");

    // Lower and wider, so that the picture before stretched onto it, which
    // Windows shows until there is a new one, isn't taken for the new one.
    let in_place = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: a window and numbers.
    unsafe { SetWindowPos(window, None, 0, 0, 700, 300, in_place) }.unwrap();
    fills(size, "window-flat.png");

    let press_s = || press(window, 0x53, 0x1f);
    let settings = |shot: &str| {
        let name = &format!("{name}{shot}");
        press_s();
        // The picture makes room for them, while a window that isn't drawn on
        // has nothing red.
        let open = wait(30, || {
            let shot = Shot::of(window);
            let red = |p: &[u8; 4]| p[2] > 160 && p[1] < 110 && p[0] < 110;
            let there = shot.pixels.as_chunks::<4>().0.iter().any(red);
            (there && !shot.wrong().is_empty()).then_some(())
        });
        assert!(open.is_some(), "the settings don't open: {name}");
        sleep(Duration::from_secs(1));
        Shot::of(window).save(name);
        press_s();
    };
    settings("window-settings.png");
    fills([0; 2], "window-again.png");

    // F23, which a release doesn't have. It has the graphics device lost, as
    // when its driver restarts. Only something new on the screen shows that it
    // is drawn on.
    if cfg!(debug_assertions) {
        press(window, 0x86, 0x6e);
        settings("window-lost.png");
        fills([0; 2], "window-renewed.png");
    }

    assert_eq!(deaf(app.0.id()), 0, "windows that answer nothing");

    // What another window saves in the meantime stays, as nothing was changed
    // in this one.
    fs::write(&settings_file, "dither = false\n").unwrap();
    // SAFETY: a message without anything in it.
    unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    let end = wait(20, || app.0.try_wait().unwrap());
    assert!(end.expect("a closed window ends it").success());
    let kept = fs::read_to_string(&settings_file).unwrap();
    assert!(
        kept.contains("dither = false") && kept.contains("[window]"),
        "{kept}"
    );
    let _ = fs::remove_dir_all(&folder);
}

/// Nothing empty comes up before the picture does, and the window doesn't go
/// again once it is there.
#[test]
fn a_window_is_first_seen_with_its_picture_in_it() {
    let _screen = SCREEN.lock();
    if nobody_sees() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("lightcheck-first-{}", std::process::id()));
    fs::create_dir_all(folder.join("lightcheck")).unwrap();
    fs::write(folder.join("four.ppm"), four()).unwrap();
    let all = ["automatic", "ten"].map(|depth| [(depth, false), (depth, true)]);
    for (depth, maximized) in all.into_iter().flatten() {
        let window =
            format!("[window]\nx = 40\ny = 40\nw = 600\nh = 400\nmaximized = {maximized}\n");
        let left = format!("depth = \"{depth}\"\n\n{window}");
        fs::write(folder.join("lightcheck").join("settings.toml"), left).unwrap();
        let hears = Hears::new();
        let app = DoubleClicked::new(&folder.join("four.ppm"), &folder);
        let began = Instant::now();
        let window = loop {
            let all = windows_of(app.0.dwProcessId);
            if let Some(window) = all.into_iter().find(|&window| seen(window)) {
                break window;
            }
            assert!(began.elapsed() < Duration::from_secs(60), "no window");
            sleep(Duration::from_millis(1));
        };
        let still = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        // SAFETY: a window and numbers. The screen has what is new on it from
        // its next frame on.
        unsafe {
            SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, still).unwrap();
            let _ = (DwmFlush(), DwmFlush());
        }
        let shot = Shot::of(window);
        shot.save(&format!("window-first-{depth}-{maximized}.png"));
        assert_eq!(shot.wrong(), [], "{depth}, maximized: {maximized}");
        // SAFETY: a window.
        assert_eq!(unsafe { IsZoomed(window) }.as_bool(), maximized);
        // What draws it from then on takes over without a trace.
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(3) {
            assert!(seen(window), "gone after {:?}", began.elapsed());
            let shot = Shot::of(window);
            if !shot.wrong().is_empty() {
                shot.save(&format!("window-later-{depth}-{maximized}.png"));
                panic!("{:?} after {:?}", shot.wrong(), began.elapsed());
            }
            sleep(Duration::from_millis(1));
        }
        // One that comes up empty for a moment and is hidden again may be gone
        // before anybody looks.
        assert_eq!(hears.of(window), [true], "{depth}, maximized: {maximized}");
    }
    let _ = fs::remove_dir_all(&folder);
}

/// Someone who opens a picture and turns the wheel right away, with the mouse
/// where it was, sees more of what is under the pointer.
#[test]
fn a_wheel_that_turns_before_the_mouse_moves_zooms_to_the_pointer() {
    let _screen = SCREEN.lock();
    if nobody_sees() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("lightcheck-wheel-{}", std::process::id()));
    fs::create_dir_all(folder.join("lightcheck")).unwrap();
    fs::write(folder.join("four.ppm"), four()).unwrap();
    let left = "[window]\nx = 40\ny = 40\nw = 600\nh = 400\nmaximized = false\n";
    fs::write(folder.join("lightcheck").join("settings.toml"), left).unwrap();
    // On the white quarter, as the window comes up around it.
    // SAFETY: numbers.
    unsafe { SetCursorPos(450, 350) }.unwrap();
    let start = lightcheck()
        .arg(folder.join("four.ppm"))
        .env("APPDATA", &folder)
        .spawn();
    let app = App(start.unwrap());
    let window = wait(60, || {
        let all = windows_of(app.0.id());
        all.into_iter().find(|&window| seen(window))
    });
    let window = window.expect("a window");
    let still = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // SAFETY: a window and numbers.
    unsafe { SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, still) }.unwrap();
    for _ in 0..3 {
        let turn = (4 * WHEEL_DELTA as usize) << 16;
        // SAFETY: a message with no more than numbers in it.
        unsafe { PostMessageW(Some(window), WM_MOUSEWHEEL, WPARAM(turn), LPARAM(0)) }.unwrap();
    }
    let places = [[0, 0], [-200, -100], [200, -100], [-200, 100], [200, 100]];
    let look = |shot: &Shot| places.map(|[x, y]| shot.at(x, y));
    let white = wait(20, || {
        let shot = Shot::of(window);
        let all = look(&shot).iter().flatten().all(|&v| v > 160);
        all.then_some(())
    });
    let shot = Shot::of(window);
    shot.save("window-wheel.png");
    assert!(white.is_some(), "{:?}", look(&shot));
    drop(app);
    let _ = fs::remove_dir_all(&folder);
}

/// A release has no key for crashing.
#[cfg(debug_assertions)]
#[test]
fn a_crash_says_where_its_log_is() {
    let _screen = SCREEN.lock();
    if nobody_sees() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("lightcheck-crash-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("secret.ppm"), "P6\n1 1\n255\nabc").unwrap();
    let start = Command::new(env!("CARGO_BIN_EXE_lightcheck"))
        .arg(folder.join("secret.ppm"))
        .env("APPDATA", &folder)
        .spawn();
    let mut app = App(start.unwrap());
    let window = wait(60, || find("secret.ppm - lightcheck")).expect("a window");
    // F24, which has it panic.
    press(window, 0x87, 0x76);
    let said = wait(20, || find("lightcheck has to close")).expect("a word about it");
    let gone = wait(10, || {
        find("secret.ppm - lightcheck").is_none().then_some(())
    });
    assert!(gone.is_some(), "the window is still there");
    // SAFETY: a message without anything in it.
    unsafe { PostMessageW(Some(said), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    let end = wait(20, || app.0.try_wait().unwrap());
    assert!(!end.expect("it ends once that is read").success());
    let log = fs::read_to_string(folder.join("lightcheck").join("crash-log.txt")).unwrap();
    let _ = fs::remove_dir_all(&folder);
    assert!(log.contains("asked for by a key"), "{log}");
    assert!(log.contains("Graphics: "), "{log}");
    assert!(!log.contains("secret"), "{log}");
}

/// Explorer starts lightcheck once for each picture that is picked.
#[test]
fn pictures_opened_at_once_share_a_window() {
    let _screen = SCREEN.lock();
    if nobody_sees() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("lightcheck-many-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let picked: Vec<String> = (1..=5).map(|i| format!("{i}.ppm")).collect();
    for name in picked.iter().map(String::as_str).chain(["3b.ppm"]) {
        fs::write(folder.join(name), "P6\n1 1\n255\nabc").unwrap();
    }
    let start = |name: &String| {
        let start = lightcheck()
            .arg(folder.join(name))
            .env("APPDATA", &folder)
            .spawn();
        App(start.unwrap())
    };
    // From the middle on, as one of the others may well be the first there.
    // Only those started within a second of each other belong together, which
    // may take a busy computer more than one try.
    let (before, after) = picked.split_at(3);
    let at_once = || {
        let mut times = vec![Instant::now()];
        let all: Vec<App> = after
            .iter()
            .chain(before)
            .map(|name| {
                let app = start(name);
                times.push(Instant::now());
                app
            })
            .collect();
        let quick = |three: &[Instant]| three[2] - three[0] < Duration::from_secs(1);
        times.windows(3).all(quick).then_some(all)
    };
    let mut all = wait(120, at_once).expect("a computer that starts them fast enough");
    let ended = wait(120, || {
        let ends = all.iter_mut().filter_map(|app| app.0.try_wait().unwrap());
        let ends: Vec<_> = ends.collect();
        (ends.len() == picked.len() - 1).then_some(ends)
    });
    let ended = ended.expect("all but one end");
    assert!(ended.iter().all(|end| end.success()), "{ended:?}");

    let shows = |name: &String| find(&format!("{name} - lightcheck"));
    let window = wait(60, || picked.iter().find_map(shows)).expect("a window");
    // Home, and then on through what was picked, and nothing else.
    press(window, 0x24, 0x147);
    for name in picked.iter().chain(&picked[..1]) {
        assert!(wait(10, || shows(name)).is_some(), "{name} isn't next");
        press(window, 0x27, 0x14d);
    }

    // A wheel tilted by a step goes on by one, and so does all of a swipe on a
    // touchpad, which is a wheel turned by parts of a step.
    let tilt = |parts: usize| {
        // SAFETY: a message with no more than a number in it.
        unsafe { PostMessageW(Some(window), WM_MOUSEHWHEEL, WPARAM(parts << 16), LPARAM(0)) }
            .unwrap();
    };
    tilt(120);
    assert!(wait(10, || shows(&picked[2])).is_some(), "tilted");
    sleep(Duration::from_millis(500));
    (0..9).for_each(|_| tilt(40));
    assert!(wait(10, || shows(&picked[3])).is_some(), "swiped");
    sleep(Duration::from_millis(500));

    // One opened later has a window of its own.
    sleep(Duration::from_secs(1));
    let later = start(&picked[0]);
    assert!(wait(60, || shows(&picked[0])).is_some());
    assert!(shows(&picked[3]).is_some(), "swiped further");
    drop((all, later));
    let _ = fs::remove_dir_all(&folder);
}
