#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Fast photo viewer that shows and converts pictures in their true colours.

mod app;
#[cfg(any(test, feature = "lab"))]
mod broken;
mod color;
mod command;
#[cfg(windows)]
mod compiled;
mod convert;
#[cfg_attr(
    target_os = "macos",
    allow(dead_code, reason = "macOS asks about each format one by one")
)]
mod default_app;
mod display;
mod draw;
#[cfg(test)]
mod drawtest;
mod exif;
#[cfg(windows)]
mod explorer;
mod files;
mod finder;
mod folder;
mod gain;
mod gpu;
mod loader;
mod memory;
mod open_with;
#[cfg(windows)]
mod opengl;
mod pattern;
mod picture;
#[cfg(feature = "lab")]
mod pixels;
#[cfg(any(windows, test))]
mod quick;
#[cfg(test)]
mod rawtest;
mod read;
mod report;
mod settings;
#[cfg(feature = "lab")]
mod shot;
mod strips;
mod table;
mod tags;
mod times;
#[cfg(windows)]
mod together;
mod touch;
mod ui;
mod unpack;
mod view;
mod write;
mod xmp;

use app::{App, Event};
use std::cell::RefCell;
use std::ffi::OsString;
use std::io::stdout;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use winit::event_loop::EventLoop;

fn main() -> ExitCode {
    report::keep();
    // Windows also looks for libraries in the folder an app is started in, which
    // is that of the photo, whoever put what else there.
    // SAFETY: the name is empty, which takes that folder out, and ends in a zero.
    #[cfg(windows)]
    let _ =
        unsafe { windows::Win32::System::LibraryLoader::SetDllDirectoryW(windows::core::w!("")) };
    // Of a memory card that was pulled out Windows says "There is no disk in the
    // drive", in a box that holds the thread that asked until it is answered.
    // SAFETY: a call with nothing but a number.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
        SetErrorMode(SEM_FAILCRITICALERRORS)
    };
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let first = arguments
        .first()
        .and_then(|first| first.to_str())
        .unwrap_or_default();
    if first.starts_with('-') {
        command::attach_terminal();
    }
    let rest = arguments.get(1..).unwrap_or_default();
    match first {
        "--version" => command::say(stdout(), concat!("lightcheck ", env!("CARGO_PKG_VERSION"))),
        "--help" => command::say(stdout(), command::HELP),
        "--formats" => command::formats(),
        "--convert" => return command::convert(rest),
        "--time" => return timed(rest),
        "--start" if !rest.is_empty() => {
            times::begin();
            return window(rest.iter().map(PathBuf::from).collect());
        }
        #[cfg(feature = "lab")]
        "--shot" => return shot::command(rest),
        #[cfg(feature = "lab")]
        "--break" => return broken::command(rest),
        #[cfg(feature = "lab")]
        "--pixels" => return pixels::command(rest),
        _ if first.starts_with('-') && !first.starts_with("-psn") => {
            eprintln!("lightcheck: {first} is not something it knows, --help says what is");
            return ExitCode::from(2);
        }
        _ => {
            // Launched from Finder, macOS may add its own number for the process.
            let files = arguments
                .iter()
                .filter(|a| !a.to_string_lossy().starts_with("-psn"));
            return window(files.map(PathBuf::from).collect());
        }
    }
    ExitCode::SUCCESS
}

fn window(files: Vec<PathBuf>) -> ExitCode {
    let why = match catch_unwind(AssertUnwindSafe(|| run(files))) {
        Ok(Ok(())) => return ExitCode::SUCCESS,
        Ok(Err(why)) => why,
        Err(_) => {
            let mut why = String::from("Something went wrong in lightcheck itself.");
            if let Some(log) = report::log() {
                why += &format!("\n\nWhat is known about it is in {}", log.display());
            }
            why + &format!("\n\nYou can report it at {}", report::ISSUES)
        }
    };
    eprintln!("lightcheck: {why}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("lightcheck has to close")
        .set_description(&why)
        .show();
    ExitCode::FAILURE
}

fn run(files: Vec<PathBuf>) -> Result<(), String> {
    #[cfg(windows)]
    let first = match &files[..] {
        [file] if !file.is_dir() && !times::on() => match together::start(file) {
            together::Start::First(pipe) => Some(pipe),
            together::Start::Shown => return Ok(()),
            together::Start::Alone => None,
        },
        _ => None,
    };
    let settings = settings::Settings::load();
    #[cfg(windows)]
    {
        gpu::begin(&settings);
        display::begin(settings.window.as_ref());
    }
    let events = EventLoop::<Event>::with_user_event()
        .build()
        .map_err(|e| format!("It can't open a window: {e}"))?;
    let proxy = events.create_proxy();
    let early = Rc::new(RefCell::new(Some(Vec::new())));
    let _listener = finder::Listener::new({
        let (proxy, early) = (proxy.clone(), Rc::clone(&early));
        move |files| match &mut *early.borrow_mut() {
            Some(early) => early.extend(files),
            None => {
                let _ = proxy.send_event(Event::Open(files));
            }
        }
    });
    times::step("ready for windows");
    let mut app = App::new(settings, proxy, early);
    // Reading starts now, so that the picture and the window are ready about
    // the same time.
    app.open(files);
    #[cfg(windows)]
    if let Some(pipe) = first {
        app.listen(pipe);
    }
    events.run_app(&mut app).map_err(|e| e.to_string())?;
    app.trouble().map_or(Ok(()), |why| Err(why.into()))
}

/// `--time`: how long each file takes to be ready to draw, the first time and
/// at best in five.
fn timed(files: &[OsString]) -> ExitCode {
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut fine = true;
    for path in files.iter().map(Path::new) {
        let ask = read::Ask {
            page: 0,
            untagged: color::Named::Srgb,
            stop: &stop,
        };
        let mut times = Vec::new();
        let mut said = String::new();
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let picture = read::Input::open(path, &stop).and_then(|input| input.read(&ask));
            let picture = picture.map(picture::Picture::ready);
            times.push(start.elapsed().as_secs_f64() * 1e3);
            said = match picture {
                Ok(p) => {
                    let [w, h] = p.upright();
                    let more = [(p.pages, "pages"), (p.frames(), "frames")]
                        .iter()
                        .filter(|(count, _)| *count > 1)
                        .map(|(count, what)| format!(", {count} {what}"))
                        .collect::<String>();
                    format!(
                        "{w} x {h}, {}, {} bits, {}{more}",
                        p.format, p.bits, p.source.name
                    )
                }
                Err(why) => {
                    fine = false;
                    why.to_string()
                }
            };
        }
        let (first, best) = (times[0], times.iter().copied().fold(f64::MAX, f64::min));
        let path = path.display();
        let line = format_args!("{first:6.0} ms first, {best:4.0} at best  {path}  {said}");
        command::say(std::io::stdout(), line);
    }
    if fine {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
