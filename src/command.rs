//! Converting from a terminal.

use crate::color::Named;
use crate::convert::{Batch, Job, Work};
use crate::folder;
use crate::settings::Space;
use crate::write::{Colors, Depth, KINDS, Keep, Loss, Plan};
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{Write, stderr, stdout};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

pub const HELP: &str = "\
lightcheck shows and converts pictures in their true colours.

  lightcheck [files, or a folder]
  lightcheck --convert FORMAT [options] files or folders

  --quality N      1 to 100, where a format gives up detail; 90 if not given
  --lossless       every pixel exact, where a format can do both
  --bits N         8, 10, 12, 16 or float, of those the format has
  --space NAME     srgb, display-p3, dci-p3, adobe-rgb, rec2020, prophoto
                   or an ICC profile; the picture's own if not given
  --longest N      no more than N pixels along the longer side
  --details WHICH  all, no-place or none of what the photo says about itself
  --to FOLDER      where the new files go; next to the old ones if not given

  --formats        the formats to convert to
  --version";

/// A line for the terminal. Who reads it may have gone already, as `head` does,
/// which is no reason to stop working.
pub fn say(mut to: impl Write, line: impl Display) {
    let _ = writeln!(to, "{line}");
}

pub fn formats() {
    for kind in KINDS {
        let bits: Vec<&str> = kind.depths.iter().map(|depth| depth.name()).collect();
        let loss = match kind.loss {
            Loss::Always => "smaller files, less detail",
            Loss::Either => "smaller files or every pixel exact",
            Loss::Never if kind.id == "ico" => "an icon's sizes, 256 x 256 at most",
            // In numbers of fewer digits than the picture's may have.
            Loss::Never if kind.colors == Colors::Light => "light, rounded a little",
            Loss::Never => "every pixel exact",
        };
        let (id, name, bits) = (kind.id, kind.name, bits.join(", "));
        say(stdout(), format_args!("{id:10} {name:24} {bits}; {loss}"));
    }
}

/// What `--convert` is followed by.
fn parse(arguments: &[OsString]) -> Result<Work, String> {
    let mut words = arguments.iter();
    let format = words
        .next()
        .and_then(|w| w.to_str())
        .ok_or("--convert needs a format")?;
    // Also by how its files end, as in jpg.
    let kind = KINDS
        .iter()
        .find(|kind| kind.id.eq_ignore_ascii_case(format) || kind.end.eq_ignore_ascii_case(format));
    let kind =
        kind.ok_or_else(|| format!("{format} isn't a format it writes; --formats lists them"))?;
    let mut plan = Plan::new(kind.id);
    let (mut folder, mut files) = (None, Vec::new());
    while let Some(word) = words.next() {
        let mut value = || {
            words
                .next()
                .ok_or_else(|| format!("{} needs a value", word.to_string_lossy()))
        };
        let text = |value: &OsString| value.to_string_lossy().into_owned();
        let wrong = |value: &str| format!("{value} is not a value for {}", word.to_string_lossy());
        match word.to_str() {
            Some("--quality") if matches!(kind.loss, Loss::Never) => {
                return Err(format!("{} gives up no detail", kind.name));
            }
            Some("--quality") => {
                let value = text(value()?);
                plan.quality = value
                    .parse()
                    .ok()
                    .filter(|q| (1..=100).contains(q))
                    .ok_or_else(|| wrong(&value))?;
            }
            Some("--lossless") if matches!(kind.loss, Loss::Always) => {
                return Err(format!("{} can't keep every pixel exact", kind.name));
            }
            Some("--lossless") => plan.lossless = true,
            Some("--bits") => {
                let value = text(value()?);
                let depth = match value.as_str() {
                    "8" => Depth::Eight,
                    "10" => Depth::Ten,
                    "12" => Depth::Twelve,
                    "16" => Depth::Sixteen,
                    "float" => Depth::Float,
                    _ => return Err(wrong(&value)),
                };
                if !kind.depths.contains(&depth) {
                    return Err(format!("{} has no {}", kind.name, depth.name()));
                }
                plan.depth = Some(depth);
            }
            Some("--space") if kind.colors == Colors::Srgb => {
                return Err(format!("{} is always in sRGB", kind.name));
            }
            Some("--space") if kind.colors == Colors::Light => {
                return Err(format!("{} holds light, in a space of its own", kind.name));
            }
            Some("--space") => {
                let value = value()?;
                plan.space = match Named::find(&text(value)) {
                    Some(space) => Space::Named(space),
                    None if PathBuf::from(value).is_file() => Space::File(value.into()),
                    None => return Err(wrong(&text(value))),
                };
            }
            Some("--longest") => {
                let value = text(value()?);
                plan.longest = Some(
                    value
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| wrong(&value))?,
                );
            }
            Some("--details") => {
                let value = text(value()?);
                plan.keep = match value.as_str() {
                    "all" if !kind.details => {
                        return Err(format!("{} is written without them", kind.name));
                    }
                    "all" => Keep::Everything,
                    "no-place" => Keep::AllButPlace,
                    "none" => Keep::Nothing,
                    _ => return Err(wrong(&value)),
                };
            }
            Some("--to") => folder = Some(PathBuf::from(value()?)),
            Some(other) if other.starts_with("--") => {
                return Err(format!("{other} is not something it knows"));
            }
            _ => files.push(PathBuf::from(word)),
        }
    }
    let mut all = Vec::new();
    for path in files {
        if path.is_dir() {
            // One that can't be looked into isn't an empty one.
            std::fs::read_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            all.extend(folder::inside(&path));
        } else {
            all.push(path);
        }
    }
    let jobs: Vec<Job> = all
        .into_iter()
        .map(|from| Job {
            from,
            page: 0,
            quarters: 0,
        })
        .collect();
    if jobs.is_empty() {
        return Err("no pictures to convert".into());
    }
    Ok(Work {
        jobs,
        plan,
        folder,
        untagged: Named::Srgb,
    })
}

/// `--convert`: every picture named, and a line for each as it gets ready.
pub fn convert(arguments: &[OsString]) -> ExitCode {
    let work = match parse(arguments) {
        Ok(work) => work,
        Err(why) => {
            eprintln!("lightcheck: {why}");
            return ExitCode::from(2);
        }
    };
    if let Some(folder) = &work.folder
        && let Err(why) = std::fs::create_dir_all(folder)
    {
        eprintln!("lightcheck: {}: {why}", folder.display());
        return ExitCode::FAILURE;
    }
    let (send, news) = mpsc::channel();
    let batch = Batch::start(work, move || {
        let _ = send.send(());
    });
    let (mut made, mut part, mut failed) = (0, 0, 0);
    on_ctrl_c();
    while !matches!(
        news.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Disconnected)
    ) {
        if GIVEN_UP.load(Ordering::Relaxed) && !batch.stopped() {
            batch.stop();
            // Some formats can't be left halfway through a picture.
            let how = "stopping once what is under way is done, Ctrl-C again stops at once";
            say(stderr(), how);
        }
        let over = batch.over();
        let done = batch.done();
        for path in &done.made[made..] {
            say(stdout(), path.display());
        }
        for (path, why) in done.part[part..].iter().chain(&done.failed[failed..]) {
            say(stderr(), format_args!("{}: {why}", path.display()));
        }
        (made, part, failed) = (done.made.len(), done.part.len(), done.failed.len());
        if over {
            break;
        }
    }
    if GIVEN_UP.load(Ordering::Relaxed) {
        // What a shell calls a program that Ctrl-C ended.
        ExitCode::from(130)
    } else if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// Has Ctrl-C give up what is under way, so that nothing half-written stays
/// behind. Pressed again it ends the program at once.
fn on_ctrl_c() {
    #[cfg(unix)]
    {
        use std::ffi::c_int;
        const SIGINT: c_int = 2;
        unsafe extern "C" {
            fn signal(number: c_int, then: usize) -> usize;
        }
        extern "C" fn pressed(_: c_int) {
            GIVEN_UP.store(true, Ordering::Relaxed);
            // SAFETY: a handler may call this, and 0 is the usual way.
            unsafe { signal(SIGINT, 0) };
        }
        let pressed: extern "C" fn(c_int) = pressed;
        // SAFETY: the handler does nothing one may not do.
        unsafe { signal(SIGINT, pressed as usize) };
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::SetConsoleCtrlHandler;
        use windows::core::BOOL;
        unsafe extern "system" fn pressed(_: u32) -> BOOL {
            (!GIVEN_UP.swap(true, Ordering::Relaxed)).into()
        }
        // SAFETY: the handler does nothing one may not do.
        let _ = unsafe { SetConsoleCtrlHandler(Some(pressed), true) };
    }
}

/// Lets a program made for a window, which Windows gives no terminal, print
/// to the one it was started from.
pub fn attach_terminal() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<OsString> {
        line.split_whitespace().map(Into::into).collect()
    }

    #[test]
    fn a_line_says_all_there_is_to_a_conversion() {
        let work = parse(&words(
            "PNG --bits 16 --space AdobeRGB --longest 3000 --details no-place --to out a.tif b.nef",
        ))
        .unwrap();
        assert_eq!(work.plan.format, "png");
        assert_eq!(work.plan.depth, Some(Depth::Sixteen));
        assert_eq!(work.plan.space, Space::Named(Named::AdobeRgb));
        assert_eq!(
            (work.plan.longest, work.plan.keep),
            (Some(3000), Keep::AllButPlace)
        );
        assert_eq!(work.folder, Some("out".into()));
        assert_eq!(
            work.jobs
                .iter()
                .map(|j| j.from.to_str().unwrap())
                .collect::<Vec<_>>(),
            ["a.tif", "b.nef"]
        );
    }

    #[test]
    fn a_mistake_is_said_and_not_guessed_around() {
        for line in [
            "",
            "gibberish a.tif",
            "png",
            "png --bits 9 a.tif",
            "png --quality 0 a.tif",
            "png --colour a.tif",
            "heic --lossless a.tif",
            "png --quality 80 a.tif",
            "gif --space display-p3 a.tif",
            "exr --space display-p3 a.tif",
            "bmp --details all a.tif",
            "png a.tif --to",
        ] {
            assert!(parse(&words(line)).is_err(), "{line}");
        }
    }

    #[test]
    fn every_format_is_found_by_its_id_and_by_how_its_files_end() {
        for kind in KINDS {
            assert_eq!(
                parse(&words(&format!("{} a.tif", kind.id)))
                    .unwrap()
                    .plan
                    .format,
                kind.id
            );
            assert!(parse(&words(&format!("{} a.tif", kind.end))).is_ok());
        }
    }
}
