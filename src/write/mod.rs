//! Turning pictures into files of another format.

mod bmp;
mod exr;
mod gif;
mod hdr;
mod heif;
mod icon;
mod jp2;
mod jpeg;
mod jxl;
mod palette;
mod png;
mod ppm;
mod psd;
mod qoi;
pub mod sheet;
mod tiff;

#[cfg(test)]
pub mod trial;
mod webp;

mod tga;

use crate::color::Named;
use crate::convert::{Job, Work};
use crate::picture::{Full, Picture};
use crate::read::{self, Ask, Input};
use crate::settings::Space;
use serde::{Deserialize, Serialize};
use sheet::Sheet;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A format pictures can be written in.
pub struct Kind {
    /// What the settings and the command line call it.
    pub id: &'static str,
    pub name: &'static str,
    /// What a new file's name ends in.
    pub end: &'static str,
    pub depths: &'static [Depth],
    pub loss: Loss,
    pub colors: Colors,
    /// Whether it can be of one channel.
    pub gray: bool,
    pub alpha: bool,
    /// Whether it has room for what the photo says about itself.
    pub details: bool,
    /// Whether it can hold a moving picture. One that can't gets the first
    /// of its frames.
    pub moves: bool,
    /// The whole file. Setting the flag stops one that takes long.
    pub encode: fn(&Sheet, &Plan, &AtomicBool) -> Result<Vec<u8>, String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Depth {
    Eight,
    Ten,
    Twelve,
    Sixteen,
    Float,
}

impl Depth {
    pub fn bits(self) -> u32 {
        match self {
            Depth::Eight => 8,
            Depth::Ten => 10,
            Depth::Twelve => 12,
            Depth::Sixteen => 16,
            Depth::Float => 32,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Depth::Eight => "8 bits",
            Depth::Ten => "10 bits",
            Depth::Twelve => "12 bits",
            Depth::Sixteen => "16 bits",
            Depth::Float => "Floating point",
        }
    }
}

/// Whether a format gives up detail to be small.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loss {
    Always,
    /// Only if asked to.
    Either,
    Never,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Colors {
    /// Those of whatever profile goes into it.
    Any,
    /// The same, and those for HDR, which it names by number.
    Hdr,
    /// It has no place to say, and everyone takes it for sRGB.
    Srgb,
    /// Light, in Rec. 709's primaries.
    Light,
}

pub static KINDS: &[Kind] = &[
    Kind {
        id: "jpeg",
        name: "JPEG",
        end: "jpg",
        depths: &[Depth::Eight],
        loss: Loss::Always,
        colors: Colors::Any,
        gray: true,
        alpha: false,
        details: true,
        moves: false,
        encode: jpeg::encode,
    },
    Kind {
        id: "png",
        name: "PNG",
        end: "png",
        depths: &[Depth::Eight, Depth::Sixteen],
        loss: Loss::Never,
        colors: Colors::Hdr,
        gray: true,
        alpha: true,
        details: true,
        moves: true,
        encode: png::encode,
    },
    Kind {
        id: "heic",
        name: "HEIC",
        end: "heic",
        depths: &[Depth::Eight, Depth::Ten],
        loss: Loss::Always,
        colors: Colors::Hdr,
        gray: false,
        alpha: true,
        details: true,
        moves: false,
        encode: heif::heic,
    },
    Kind {
        id: "avif",
        name: "AVIF",
        end: "avif",
        depths: &[Depth::Eight, Depth::Ten],
        loss: Loss::Either,
        colors: Colors::Hdr,
        gray: true,
        alpha: true,
        details: true,
        moves: false,
        encode: heif::avif,
    },
    Kind {
        id: "jxl",
        name: "JPEG XL",
        end: "jxl",
        // macOS 27 garbles those of 10 bits that are wide, unless their width
        // divides by four. Those of 12 it doesn't.
        depths: &[Depth::Eight, Depth::Twelve, Depth::Sixteen],
        loss: Loss::Either,
        colors: Colors::Hdr,
        gray: true,
        alpha: true,
        details: true,
        moves: false,
        encode: jxl::encode,
    },
    Kind {
        id: "webp",
        name: "WebP",
        end: "webp",
        depths: &[Depth::Eight],
        loss: Loss::Either,
        colors: Colors::Any,
        gray: false,
        alpha: true,
        details: true,
        moves: true,
        encode: webp::encode,
    },
    Kind {
        id: "tiff",
        name: "TIFF",
        end: "tif",
        depths: &[Depth::Eight, Depth::Sixteen, Depth::Float],
        loss: Loss::Never,
        colors: Colors::Any,
        gray: true,
        alpha: true,
        details: true,
        moves: false,
        encode: tiff::encode,
    },
    Kind {
        id: "psd",
        name: "Photoshop",
        end: "psd",
        depths: &[Depth::Eight, Depth::Sixteen],
        loss: Loss::Never,
        colors: Colors::Any,
        gray: true,
        alpha: true,
        details: true,
        moves: false,
        encode: psd::encode,
    },
    Kind {
        id: "gif",
        name: "GIF",
        end: "gif",
        depths: &[Depth::Eight],
        loss: Loss::Always,
        colors: Colors::Srgb,
        gray: false,
        alpha: true,
        details: false,
        moves: true,
        encode: gif::encode,
    },
    Kind {
        id: "jp2",
        name: "JPEG 2000",
        end: "jp2",
        depths: &[Depth::Eight, Depth::Ten, Depth::Twelve, Depth::Sixteen],
        loss: Loss::Either,
        colors: Colors::Any,
        gray: true,
        alpha: true,
        details: true,
        moves: false,
        encode: jp2::encode,
    },
    Kind {
        id: "exr",
        name: "OpenEXR",
        end: "exr",
        depths: &[Depth::Float],
        loss: Loss::Never,
        colors: Colors::Light,
        gray: false,
        alpha: true,
        details: false,
        moves: false,
        encode: exr::encode,
    },
    Kind {
        id: "hdr",
        name: "Radiance HDR",
        end: "hdr",
        depths: &[Depth::Float],
        loss: Loss::Never,
        colors: Colors::Light,
        gray: false,
        alpha: false,
        details: false,
        moves: false,
        encode: hdr::encode,
    },
    Kind {
        id: "bmp",
        name: "BMP",
        end: "bmp",
        depths: &[Depth::Eight],
        loss: Loss::Never,
        colors: Colors::Srgb,
        gray: true,
        alpha: true,
        details: false,
        moves: false,
        encode: bmp::encode,
    },
    Kind {
        id: "ico",
        name: "Windows icon",
        end: "ico",
        depths: &[Depth::Eight],
        loss: Loss::Never,
        colors: Colors::Srgb,
        gray: false,
        alpha: true,
        details: false,
        moves: false,
        encode: icon::encode,
    },
    Kind {
        id: "tga",
        name: "TGA",
        end: "tga",
        depths: &[Depth::Eight],
        loss: Loss::Never,
        colors: Colors::Srgb,
        gray: true,
        alpha: true,
        details: false,
        moves: false,
        encode: tga::encode,
    },
    Kind {
        id: "qoi",
        name: "QOI",
        end: "qoi",
        depths: &[Depth::Eight],
        loss: Loss::Never,
        colors: Colors::Srgb,
        gray: false,
        alpha: true,
        details: false,
        moves: false,
        encode: qoi::encode,
    },
    Kind {
        id: "ppm",
        name: "PPM",
        end: "ppm",
        depths: &[Depth::Eight, Depth::Sixteen],
        loss: Loss::Never,
        colors: Colors::Srgb,
        gray: true,
        alpha: false,
        details: false,
        moves: false,
        encode: ppm::encode,
    },
];

pub fn find(id: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.id == id)
}

/// How to write pictures.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Plan {
    /// A `Kind`'s id.
    pub format: String,
    /// 1 to 100, for a format that loses detail.
    pub quality: u8,
    /// For one that needn't.
    pub lossless: bool,
    /// `None` for what suits the picture.
    pub depth: Option<Depth>,
    /// `Automatic` for the picture's own.
    pub space: Space,
    /// Pixels along the longer side, if it is longer.
    pub longest: Option<u32>,
    pub keep: Keep,
}

/// What of a photo's details goes along.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Keep {
    #[default]
    Everything,
    AllButPlace,
    Nothing,
}

impl Keep {
    fn anything(self) -> bool {
        self != Keep::Nothing
    }

    fn place(self) -> bool {
        self == Keep::Everything
    }
}

impl Plan {
    pub fn new(format: &str) -> Plan {
        Plan {
            format: format.into(),
            quality: 90,
            lossless: false,
            depth: None,
            space: Space::Automatic,
            longest: None,
            keep: Keep::Everything,
        }
    }

    /// The setting of another scale that looks as good as a JPEG of this
    /// quality, in between pairs of both that do.
    fn quality_by(&self, pairs: &[[f32; 2]]) -> f32 {
        let quality = f32::from(self.quality);
        let next = pairs.partition_point(|[jpeg, _]| *jpeg < quality);
        let next = next.clamp(1, pairs.len() - 1);
        let ([from, low], [to, high]) = (pairs[next - 1], pairs[next]);
        low + (high - low) * ((quality - from) / (to - from)).clamp(0.0, 1.0)
    }
}

impl Default for Plan {
    fn default() -> Plan {
        Plan::new("jpeg")
    }
}

impl Kind {
    /// Whether a file read as this format is of this kind.
    fn reads(&self, format: &str) -> bool {
        match self.id {
            "psd" => format.starts_with("PSD") || format.starts_with("PSB"),
            "ppm" => matches!(format, "PPM" | "PGM"),
            _ => format == self.name,
        }
    }

    /// Whether a file written so has other values than went in.
    pub fn loses(&self, plan: &Plan) -> bool {
        match self.loss {
            Loss::Always => true,
            Loss::Either => !plan.lossless,
            Loss::Never => false,
        }
    }
}

/// What a new file made of this one is called, before the dot.
pub fn stem(from: &Path) -> String {
    // What follows the last dot can be a part of the name itself, as in those
    // that scanners number.
    let stem = if read::known(from) {
        from.file_stem()
    } else {
        from.file_name()
    };
    stem.unwrap_or_default().to_string_lossy().into_owned()
}

/// Writes a picture as another file called `name`, next to it or in the folder
/// for all, and says where, and what was left out. No file is ever written
/// over, and one that doesn't read back as it should isn't kept. `None` for
/// one that is left as it is.
pub fn convert(
    job: &Job,
    name: &str,
    work: &Work,
    stop: &AtomicBool,
) -> Result<Option<(PathBuf, Option<String>)>, String> {
    let plan = &work.plan;
    let kind = find(&plan.format).ok_or_else(|| format!("no format is called {}", plan.format))?;
    let from = &job.from;
    let ask = Ask {
        page: job.page,
        untagged: work.untagged,
        stop,
    };
    let picture = Input::open(from, stop)
        .and_then(|input| input.read(&ask))
        .map_err(|e| e.to_string())?;
    if work.spares && kind.reads(picture.format) && sheet::stays(&picture, plan, kind, job.quarters)
    {
        return Ok(None);
    }
    if kind.moves && picture.cut {
        return Err("it moves for longer than fits in memory".into());
    }
    // Writing a large one takes several times its memory and keeps every core
    // busy, so they go one after the other.
    static ALONE: Mutex<()> = Mutex::new(());
    let large = picture.weight() > 256 << 20;
    let _alone = large.then(|| ALONE.lock().unwrap_or_else(|e| e.into_inner()));
    let sheet = Sheet::new(&picture, plan, kind, job.quarters, stop)?;
    let left_out = left_out(&picture, kind, job.page);
    drop(picture);
    let bytes = (kind.encode)(&sheet, plan, stop)?;
    if stop.load(Ordering::Relaxed) {
        return Err("stopped".into());
    }
    let bytes = Arc::new(bytes);
    let folder = work.folder.as_deref().or(from.parent());
    let folder = folder.unwrap_or(Path::new("."));
    let folder = if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    };
    // A disk takes about as long for a large file as reading it back does.
    let part = std::thread::scope(|threads| {
        let part = threads.spawn(|| Part::write(folder, &bytes));
        check(&bytes, &sheet, kind, plan, &ask)?;
        let part = part.join().unwrap_or_else(|panic| resume_unwind(panic));
        part.map_err(|e| format!("{}: {e}", folder.display()))
    })?;
    let path = part
        .keep(name, kind.end)
        .map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(Some((path, left_out)))
}

/// What of a file doesn't go into the new one, where that isn't all of it.
fn left_out(picture: &Picture, kind: &Kind, page: usize) -> Option<String> {
    let (pages, frames) = (picture.pages, picture.frames());
    if picture.short {
        return Some("part of the picture is missing, as the file is damaged or ends early".into());
    }
    if pages > 1 {
        return Some(format!("only picture {} of the {pages} in it", page + 1));
    }
    if kind.moves && picture.cut {
        return Some(format!(
            "only its first {frames} frames, as no more fit in memory"
        ));
    }
    (frames > 1 && !kind.moves).then(|| "only the first picture of those that move".into())
}

/// Reads a file back before it is kept: the same size, and in a format that
/// loses nothing the same values.
fn check(
    bytes: &Arc<Vec<u8>>,
    sheet: &Sheet,
    kind: &Kind,
    plan: &Plan,
    ask: &Ask,
) -> Result<(), String> {
    let ask = Ask {
        page: 0,
        untagged: Named::Srgb,
        stop: ask.stop,
    };
    let new = Input {
        bytes: Arc::clone(bytes),
        end: kind.end.into(),
    };
    let back = new
        .read_here(&ask)
        .map_err(|e| format!("the new file is wrong: {e}"))?;
    if kind.id == "ico" {
        // It has sizes of its own.
        return Ok(());
    }
    if back.upright() != sheet.size {
        return Err("the new file has another size".into());
    }
    if kind.moves && back.frames() != 1 + sheet.next.len() {
        return Err("the new file has another number of frames".into());
    }
    let same = Plan {
        longest: None,
        ..plan.clone()
    };
    // Through a profile's tables there is no way back to the very same values.
    let exact = matches!(back.full(), Full::Coded(..));
    if exact && !kind.loses(plan) && kind.colors != Colors::Light && sheet.bits <= 16 {
        let same = match sheet.is_in(&back) {
            Some(same) => same,
            None => {
                let again = Sheet::back(&back, &same, kind, ask.stop)?;
                let comparable = again.bits == sheet.bits && again.channels == sheet.channels;
                let mut frames = again.frames().zip(sheet.frames());
                !comparable || frames.all(|(new, old)| new.samples == old.samples)
            }
        };
        if !same {
            return Err("the new file reads back different".into());
        }
    }
    Ok(())
}

/// Has a disk take in all of a file. macOS asks it in a way that disks on the
/// network don't know, which leaves the usual one.
fn flush(file: &fs::File) -> std::io::Result<()> {
    let done = file.sync_all();
    #[cfg(target_os = "macos")]
    if done.is_err() {
        use std::ffi::c_int;
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn fsync(file: c_int) -> c_int;
        }
        // SAFETY: the file is open.
        return match unsafe { fsync(file.as_raw_fd()) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        };
    }
    done
}

/// A new file, whole and on the disk, but not under its name yet. It is gone
/// again unless it is kept.
struct Part(PathBuf);

impl Part {
    fn write(folder: &Path, bytes: &[u8]) -> std::io::Result<Part> {
        // Of its own for each, as IMG_1.CR2 and IMG_1.JPG convert side by side,
        // and without the picture's name, which may be as long as names can be.
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let part = folder.join(format!(".lightcheck-{}-{count}.part", std::process::id()));
        let part = Part(part);
        let mut file = fs::File::create(&part.0)?;
        file.write_all(bytes)?;
        flush(&file)?;
        Ok(part)
    }

    /// Puts it under a name nothing has yet. It shows up there whole.
    fn keep(self, stem: &str, end: &str) -> std::io::Result<PathBuf> {
        for i in 1.. {
            let name = if i == 1 {
                format!("{stem}.{end}")
            } else {
                format!("{stem} {i}.{end}")
            };
            let path = self.0.with_file_name(name);
            // Made only if it isn't there, it keeps others off the name.
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    // Windows renames over a file that's open on some disks
                    // only, and on a memory card not.
                    drop(file);
                    return fs::rename(&self.0, &path)
                        .inspect_err(|_| {
                            let _ = fs::remove_file(&path);
                        })
                        .map(|()| path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        unreachable!("names don't run out")
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // One that was kept isn't here any more.
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(folder: &Path, stem: &str, end: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        Part::write(folder, bytes)?.keep(stem, end)
    }

    #[test]
    fn a_new_file_never_takes_anothers_name() {
        let folder = std::env::temp_dir().join(format!("lightcheck-keep-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.png"), b"mine").unwrap();
        assert_eq!(
            keep(&folder, "a", "png", b"new").unwrap(),
            folder.join("a 2.png")
        );
        assert_eq!(
            keep(&folder, "a", "png", b"newer").unwrap(),
            folder.join("a 3.png")
        );
        assert_eq!(fs::read(folder.join("a.png")).unwrap(), b"mine");
        assert_eq!(fs::read(folder.join("a 2.png")).unwrap(), b"new");
        assert_eq!(
            fs::read_dir(&folder).unwrap().count(),
            3,
            "nothing half-written stays behind"
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_new_file_that_is_not_kept_leaves_nothing_behind() {
        let folder = std::env::temp_dir().join(format!("lightcheck-part-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let there = || fs::read_dir(&folder).unwrap().count();
        let part = Part::write(&folder, b"new").unwrap();
        assert_eq!(there(), 1);
        drop(part);
        assert_eq!(there(), 0);
        fs::remove_dir_all(&folder).unwrap();
        assert!(Part::write(&folder, b"new").is_err());
    }

    #[test]
    fn a_single_wrong_value_in_a_new_file_is_found() {
        let stop = AtomicBool::new(false);
        let ask = Ask {
            page: 0,
            untagged: Named::Srgb,
            stop: &stop,
        };
        let size = [40, 30];
        for kind in KINDS.iter().filter(|kind| kind.colors != Colors::Light) {
            let plan = trial::plan(kind.id, true);
            if kind.loses(&plan) || kind.id == "ico" {
                continue;
            }
            for depth in kind.depths.iter().filter(|depth| **depth != Depth::Float) {
                for channels in [1, 3, 4] {
                    if channels == 1 && !kind.gray || channels == 4 && !kind.alpha {
                        continue;
                    }
                    let mut sheet = trial::sheet(size, channels, depth.bits(), |i| i * 977);
                    let bytes = Arc::new((kind.encode)(&sheet, &plan, &stop).unwrap());
                    check(&bytes, &sheet, kind, &plan, &ask).unwrap();
                    match &mut sheet.samples {
                        sheet::Samples::Eight(all) => *all.last_mut().unwrap() ^= 1,
                        sheet::Samples::Sixteen(all) => *all.last_mut().unwrap() ^= 1,
                        sheet::Samples::Float(_) => {}
                    }
                    let found = check(&bytes, &sheet, kind, &plan, &ask);
                    let name = kind.name;
                    assert!(found.is_err(), "{name} {depth:?} {channels}");
                }
            }
        }
    }

    #[test]
    fn new_files_of_one_name_made_at_once_stay_apart() {
        let folder = std::env::temp_dir().join(format!("lightcheck-pair-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let makes: Vec<Vec<u8>> = (0..16u8)
            .map(|i| vec![i; 300_000 + usize::from(i)])
            .collect();
        std::thread::scope(|scope| {
            for bytes in &makes {
                scope.spawn(|| keep(&folder, "IMG_1", "png", bytes).unwrap());
            }
        });
        let mut kept: Vec<Vec<u8>> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| fs::read(entry.unwrap().path()).unwrap())
            .collect();
        kept.sort();
        assert!(kept == makes, "16 files, each with its own bytes");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn what_is_written_is_of_its_kind_and_would_stay_so() {
        let stop = AtomicBool::new(false);
        let written = |kind: &Kind, plan: &Plan| {
            let depth = plan.depth.unwrap_or(kind.depths[0]);
            let sheet = if depth == Depth::Float {
                let mut sheet = Sheet::of([16, 16], 3, sheet::Samples::Float(vec![0.5; 768]));
                sheet.icc = Named::Srgb.profile().encode().ok();
                sheet
            } else {
                trial::sheet([16, 16], 3, depth.bits(), |i| i * 7)
            };
            let input = Input {
                bytes: Arc::new((kind.encode)(&sheet, plan, &stop).unwrap()),
                end: kind.end.into(),
            };
            let ask = Ask {
                page: 0,
                untagged: Named::Srgb,
                stop: &stop,
            };
            input.read_here(&ask).unwrap()
        };
        for kind in KINDS {
            for depth in kind.depths.iter().copied().map(Some).chain([None]) {
                for keep in [Keep::Everything, Keep::Nothing] {
                    let plan = Plan {
                        depth,
                        keep,
                        ..Plan::new(kind.id)
                    };
                    let picture = written(kind, &plan);
                    assert!(kind.reads(picture.format), "{}", picture.format);
                    assert!(sheet::stays(&picture, &plan, kind, 0), "{plan:?}");
                    let others = KINDS.iter().filter(|other| other.reads(picture.format));
                    assert_eq!(others.count(), 1, "{}", kind.name);
                }
            }
        }
    }

    #[test]
    fn a_space_picked_for_few_bits_reads_back_as_it_went_in() {
        let folder = std::env::temp_dir().join(format!("lightcheck-wide-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let mut sheet = trial::sheet([40, 30], 3, 16, |i| i * 977);
        sheet.icc = Named::ProPhoto.profile().encode().ok();
        let stop = AtomicBool::new(false);
        let from = folder.join("wide.tif");
        let wide = tiff::encode(&sheet, &Plan::new("tiff"), &stop).unwrap();
        fs::write(&from, wide).unwrap();
        let job = Job {
            from,
            page: 0,
            quarters: 0,
        };
        let plan = Plan {
            space: Space::Named(Named::ProPhoto),
            depth: Some(Depth::Eight),
            ..Plan::new("png")
        };
        let work = Work {
            jobs: Vec::new(),
            plan,
            folder: None,
            untagged: Named::Srgb,
            spares: false,
        };
        let made = convert(&job, "wide", &work, &stop);
        fs::remove_dir_all(&folder).unwrap();
        assert!(made.unwrap().is_some());
    }

    #[test]

    fn a_quality_between_two_known_ones_is_between_what_they_are() {
        let pairs = [[1.0, 9.0], [50.0, 2.0], [90.0, 1.0]];
        let of = |quality| Plan {
            quality,
            ..Plan::default()
        };
        let got = [0, 1, 50, 70, 90, 100].map(|q| of(q).quality_by(&pairs));
        assert_eq!(got, [9.0, 9.0, 2.0, 1.5, 1.0, 1.0]);
    }

    #[test]
    fn every_kind_can_be_found_by_its_id() {
        for kind in KINDS {
            assert!(std::ptr::eq(find(kind.id).unwrap(), kind));
            assert!(!kind.depths.is_empty());
        }
    }
}
