//! What is left of a crash for its report: a small log beside the settings.
//! People pass it on, so it never holds the name of a file or where one is.
//! Nothing is sent by itself.

use crate::{read, settings};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::panic::{Location, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::{Duration, SystemTime};

/// Where to report it.
pub const ISSUES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues");

const FILE: &str = "crash-log.txt";
/// Bytes from which on the log loses its older half. Folders full of damaged
/// files would have it grow for ever.
const MOST: u64 = 100_000;

/// The files being read, each with the thread that does.
static READING: Mutex<Vec<(ThreadId, PathBuf)>> = Mutex::new(Vec::new());
/// The graphics card and its driver, once there is a window.
static CARD: Mutex<String> = Mutex::new(String::new());

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Tells the log which file is being read, for as long as this lives.
pub struct Reading;

pub fn reading(path: &Path) -> Reading {
    lock(&READING).push((thread::current().id(), path.into()));
    Reading
}

impl Drop for Reading {
    fn drop(&mut self) {
        let here = thread::current().id();
        lock(&READING).retain(|(thread, _)| *thread != here);
    }
}

pub fn draws_with(card: &wgpu::AdapterInfo) {
    let all = [
        &card.name,
        card.backend.to_str(),
        &card.driver,
        &card.driver_info,
    ];
    let known: Vec<&str> = all.into_iter().filter(|part| !part.is_empty()).collect();
    *lock(&CARD) = known.join(", ");
}

/// Where the log is, if there is one.
pub fn log() -> Option<PathBuf> {
    let file = settings::folder()?.join(FILE);
    file.exists().then_some(file)
}

/// Has every panic leave its lines in the log from now on, also one of a
/// decoder that is caught and costs a file only.
pub fn keep() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if let Some(folder) = settings::folder() {
            let _ = add(&folder, &entry(panic));
        }
        before(panic);
    }));
}

fn entry(panic: &PanicHookInfo) -> String {
    let here = thread::current();
    let files = lock(&READING).clone();
    // One that helps with a file has none of its own, so it may be any.
    let own = files.iter().filter(|(thread, _)| *thread == here.id());
    let own: Vec<&PathBuf> = own.map(|(_, path)| path).collect();
    let files: Vec<&PathBuf> = files.iter().map(|(_, path)| path).collect();
    let mut ends: Vec<String> = if own.is_empty() { &files } else { &own }
        .iter()
        .map(|path| match path.extension() {
            Some(end) if read::known(path) => format!(".{}", end.to_string_lossy()),
            // What follows a dot may as well be a part of the name.
            _ => "a file without an ending it knows".into(),
        })
        .collect();
    ends.dedup();
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let time = date(since.unwrap_or_default());
    let version = env!("CARGO_PKG_VERSION");
    let mut text = format!(
        "{time}, version {version}, {}, {}\n",
        system(),
        std::env::consts::ARCH
    );
    let card = lock(&CARD).clone();
    if !card.is_empty() {
        text += &format!("Graphics: {card}\n");
    }
    text += &format!("Thread: {}", here.name().unwrap_or("without a name"));
    if !ends.is_empty() {
        text += &format!(", reading {}", ends.join(" or "));
    }
    let said = plain(panic.payload_as_str().unwrap_or("no message"), &files);
    text + &format!(
        "\n{}: {said}\n\n",
        panic.location().map(place).unwrap_or_default()
    )
}

/// A message without the names of these files, and without anything that looks
/// like a path. Where one ends can't be told, as it may have spaces in it, so
/// the rest of its line goes as well.
fn plain(message: &str, files: &[&PathBuf]) -> String {
    let mut message: String = message.chars().take(1000).collect();
    for file in files {
        for name in [Some(file.as_os_str()), file.file_name()] {
            let name = name.unwrap_or_default().to_string_lossy();
            if !name.is_empty() {
                message = message.replace(&*name, "(a file)");
            }
        }
    }
    let line = |line: &str| match line.find(['/', '\\']) {
        Some(at) => {
            let word = line[..at].rfind([' ', '"', '\'', '`', '(']);
            format!("{}(a path)", &line[..word.map_or(0, |at| at + 1)])
        }
        None => line.into(),
    };
    let lines: Vec<String> = message.trim().lines().map(line).collect();
    lines.join("\n")
}

/// Where in the code it was. In that of others the path starts on the computer
/// lightcheck was built on.
fn place(at: &Location) -> String {
    let file = at.file().replace('\\', "/");
    let short = file
        .split_once("/registry/src/")
        .and_then(|(_, rest)| Some(rest.split_once('/')?.1))
        .or_else(|| file.find("/library/").map(|at| &file[at + 1..]));
    format!("{}:{}", short.unwrap_or(&file), at.line())
}

/// Date and time in UTC.
fn date(since_1970: Duration) -> String {
    let seconds = since_1970.as_secs();
    let (mut day, time) = (seconds / 86400, seconds % 86400);
    let leap = |year: u64| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    let mut year = 1970;
    while day >= 365 + u64::from(leap(year)) {
        day -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for days in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30] {
        if day < days {
            break;
        }
        day -= days;
        month += 1;
    }
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    format!(
        "{year}-{month:02}-{:02} {hour:02}:{minute:02}:{second:02} UTC",
        day + 1
    )
}

/// The version of Windows, and its build, which alone tells 11 from 10.
#[cfg(windows)]
pub fn windows() -> [u32; 3] {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    let mut about = Default::default();
    // SAFETY: only fills in what it is given.
    let _ = unsafe { RtlGetVersion(&raw mut about) };
    [
        about.dwMajorVersion,
        about.dwMinorVersion,
        about.dwBuildNumber,
    ]
}

fn system() -> String {
    #[cfg(target_os = "macos")]
    let version = objc2_foundation::NSProcessInfo::processInfo()
        .operatingSystemVersionString()
        .to_string();
    #[cfg(windows)]
    let version = windows().map(|part| part.to_string()).join(".");
    #[cfg(all(unix, not(target_os = "macos")))]
    let version = {
        let about = fs::read_to_string("/etc/os-release").unwrap_or_default();
        let name = about.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="));
        let desktop = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        format!("{} {desktop}", name.unwrap_or_default().trim_matches('"'))
    };
    format!("{} {}", std::env::consts::OS, version.trim())
}

fn add(folder: &Path, entry: &str) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let file = folder.join(FILE);
    if fs::metadata(&file).is_ok_and(|about| about.len() > MOST) {
        let all = fs::read(&file)?;
        let newer = &all[all.len() / 2..];
        let start = newer.windows(2).position(|two| two == b"\n\n");
        fs::write(&file, start.map_or(&[][..], |at| &newer[at + 2..]))?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(file)?;
    file.write_all(entry.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_loses_names_and_paths_and_nothing_else() {
        let files = [
            PathBuf::from("/Users/mari/Pulm 2026/IMG_1.CR2"),
            PathBuf::from("tilk.jpg"),
        ];
        let files: Vec<&PathBuf> = files.iter().collect();
        for (message, left) in [
            (
                "index out of bounds: the len is 3 but the index is 5",
                "index out of bounds: the len is 3 but the index is 5",
            ),
            (
                "can't read /Users/mari/Pulm 2026/IMG_1.CR2: too short",
                "can't read (a file): too short",
            ),
            (
                "IMG_1.CR2 and tilk.jpg\nboth",
                "(a file) and (a file)\nboth",
            ),
            (
                "no \"C:\\\\Users\\\\Mari Maasikas\\\\a b.tif\" here\nnext",
                "no \"(a path)\nnext",
            ),
            ("no ~/Pulm 2026/x", "no (a path)"),
            ("\\\\server\\share", "(a path)"),
        ] {
            assert_eq!(plain(message, &files), left);
        }
    }

    #[test]
    fn a_time_is_the_date_it_was() {
        for (seconds, said) in [
            (0, "1970-01-01 00:00:00 UTC"),
            (951_782_399, "2000-02-28 23:59:59 UTC"),
            (951_782_400, "2000-02-29 00:00:00 UTC"),
            (1_798_675_199, "2026-12-30 23:59:59 UTC"),
            (1_798_761_600, "2027-01-01 00:00:00 UTC"),
        ] {
            assert_eq!(date(Duration::from_secs(seconds)), said);
        }
    }

    #[test]
    fn the_log_stays_small_and_starts_with_a_whole_entry() {
        let folder = std::env::temp_dir().join(format!("lightcheck-log-{}", std::process::id()));
        for i in 0..5000 {
            add(&folder, &format!("entry {i}\nõ and what it said\n\n")).unwrap();
        }
        let text = fs::read_to_string(folder.join(FILE)).unwrap();
        fs::remove_dir_all(&folder).unwrap();
        assert!(text.len() as u64 <= MOST + 100, "{}", text.len());
        assert!(text.starts_with("entry ") && text.contains("entry 4999\n"));
        assert!(text.len() as u64 > MOST / 3, "{}", text.len());
    }

    /// The hook is there for the whole program, so this runs one of its own.
    #[test]
    fn a_decoder_that_panics_leaves_its_lines_and_no_name() {
        const INSIDE: &str = "LIGHTCHECK_TEST_HOME";
        let name = "report::tests::a_decoder_that_panics_leaves_its_lines_and_no_name";
        if std::env::var_os(INSIDE).is_some() {
            keep();
            let named = Path::new("/Users/mari/Dr. secret mari");
            let of_a_name = reading(named);
            let _ = std::panic::catch_unwind(|| panic!("nor here"));
            drop(of_a_name);
            let path = Path::new("/Users/mari/secret place/IMG_1.CR2");
            let _reading = reading(path);
            let _ = std::panic::catch_unwind(|| panic!("no sense in {}", path.display()));
            // Another thread that helps knows only what is being read.
            let _ = thread::spawn(|| panic!("nor in IMG_1.CR2, {}", 7)).join();
            return;
        }
        let home = std::env::temp_dir().join(format!("lightcheck-home-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", name]).env(INSIDE, "yes");
        for own in ["HOME", "APPDATA", "XDG_CONFIG_HOME"] {
            run.env(own, &home);
        }
        let done = run.output().unwrap();
        assert!(done.status.success(), "{done:?}");
        let found = ["Library/Application Support/lightcheck", "lightcheck"]
            .map(|folder| home.join(folder).join(FILE));
        let text = found.iter().find_map(|file| fs::read_to_string(file).ok());
        fs::remove_dir_all(&home).unwrap();
        let text = text.expect("a log beside the settings");
        assert_eq!(
            text.matches("reading .CR2\nsrc/report.rs:").count(),
            2,
            "{text}"
        );
        assert!(text.contains("reading a file without"), "{text}");
        assert!(text.contains(": no sense in (a file)\n"), "{text}");
        assert!(text.contains(": nor in (a file), 7\n"), "{text}");
        assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
        for secret in ["mari", "secret", "IMG_1"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}
