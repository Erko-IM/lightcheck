//! Reading pictures: which reader a file needs, by what is in it rather than
//! by its name.
//!
//! A reader gives the file's own numbers wherever a curve is all that is
//! between them and light, and makes light of anything else itself.

mod blend;
mod bmp;
mod bytes;
mod convert;
mod dds;
mod dicom;
mod dpx;
mod dwa;
mod exr;
mod fax;
mod film;
mod filters;
mod fits;
mod gif;
mod hdr;
mod heif;
mod icons;
mod inflate;
mod jls;
mod jp2;
mod jpeg;
mod jxl;
mod jxr;
mod lzw;
mod measured;
mod old;
mod piz;
mod png;
mod psd;
mod raw;
mod svg;
mod system;
mod tiff;
#[cfg(test)]
pub mod trial;
mod webp;
mod xcf;
mod zipped;

use crate::color::Named;
use crate::exif;
use crate::memory;
use crate::picture::Picture;
use rayon::prelude::*;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq)]
pub enum Error {
    /// Nothing here reads it.
    Unknown,
    /// Meant to be readable, but isn't.
    Broken(String),
    /// Its bytes can't be had, whatever they are.
    Closed(String),
    /// Another picture was asked for in the meantime.
    Stopped,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Unknown => f.write_str("not a picture lightcheck knows"),
            Error::Broken(why) => write!(f, "damaged or not supported: {why}"),
            Error::Closed(why) => write!(f, "can't be opened: {why}"),
            Error::Stopped => f.write_str("stopped"),
        }
    }
}

impl std::error::Error for Error {}

pub fn broken(why: impl fmt::Display) -> Error {
    Error::Broken(why.to_string())
}

/// How to read a file.
pub struct Ask<'a> {
    /// Of a file with several pictures, which.
    pub page: usize,
    /// What a picture that doesn't say its colour space is in.
    pub untagged: Named,
    /// Set once the picture is no longer wanted.
    pub stop: &'a AtomicBool,
}

impl Ask<'_> {
    pub fn go_on(&self) -> Result<(), Error> {
        if self.stop.load(Ordering::Relaxed) {
            Err(Error::Stopped)
        } else {
            Ok(())
        }
    }

    /// The same for a photo with this Exif, whose word on its colour space goes
    /// before what is set for pictures that don't say.
    pub fn told(&self, exif: Option<&[u8]>) -> Ask<'_> {
        Ask {
            untagged: exif.and_then(exif::space).unwrap_or(self.untagged),
            ..*self
        }
    }
}

/// More bytes than this decoded, and a file is taken for a broken one.
const MOST: usize = 16 << 30;

/// Room for a picture, already zero, `each` things a pixel. The size comes
/// from the file, so it can be anything.
pub fn room<T: bytemuck::Zeroable + Send>(
    width: usize,
    height: usize,
    each: usize,
) -> Result<Vec<T>, Error> {
    let count = width.checked_mul(height).and_then(|n| n.checked_mul(each));
    match count {
        Some(count) if count > 0 && count <= MOST / size_of::<T>() => memory::zeros(count)
            .ok_or_else(|| broken(format!("{width} by {height} pixels don't fit in memory"))),
        _ => Err(broken(format!("it says it is {width} by {height} pixels"))),
    }
}

/// Parts of a file in one piece.
pub fn joined<T: AsRef<[u8]> + Sync>(parts: &[T]) -> Vec<u8> {
    let mut out = vec![0; parts.iter().map(|part| part.as_ref().len()).sum()];
    let mut places = Vec::with_capacity(parts.len());
    let mut rest = &mut out[..];
    for part in parts {
        let (place, after) = rest.split_at_mut(part.as_ref().len());
        places.push(place);
        rest = after;
    }
    let pairs = places.into_par_iter().zip(parts).with_min_len(32);
    pairs.for_each(|(place, part)| place.copy_from_slice(part.as_ref()));
    out
}

/// Refuses a size that no file of so few bytes has. Even an empty picture
/// takes one for some thousands of pixels.
pub fn believable([width, height]: [usize; 2], bytes: usize) -> Result<(), Error> {
    let most = bytes.saturating_mul(1 << 13).saturating_add(1 << 24);
    if width.saturating_mul(height) > most {
        return Err(broken(format!("it says it is {width} by {height} pixels")));
    }
    Ok(())
}

struct Reader {
    /// What the names of its files end in, for listing a folder.
    ends: &'static [&'static str],
    /// Whether a file is one of its own, by its bytes. Its name's end is
    /// there too, for kinds with nothing inside to tell them by.
    knows: fn(&[u8], &str) -> bool,
    read: fn(Arc<Vec<u8>>, &Ask) -> Result<Picture, Error>,
    /// For files that take long, a picture that is there much sooner, to look
    /// at until then.
    early: Option<Early>,
}

type Early = fn(&[u8], &Ask) -> Option<Picture>;

/// The first of them that knows a file reads it.
static READERS: &[Reader] = &[
    Reader {
        ends: &["jpg", "jpeg", "jpe", "jif", "jfif", "jfi", "mpo", "jps"],
        knows: jpeg::knows,
        read: jpeg::read,
        early: None,
    },
    Reader {
        ends: &["png", "apng"],
        knows: png::knows,
        read: png::read,
        early: Some(png::early),
    },
    Reader {
        ends: &["heic", "heif", "hif", "heics", "heifs", "avif", "avifs"],
        knows: heif::knows,
        read: heif::read,
        early: Some(heif::early),
    },
    Reader {
        ends: &["jxl"],
        knows: jxl::knows,
        read: jxl::read,
        early: Some(jxl::early),
    },
    Reader {
        ends: &["webp"],
        knows: webp::knows,
        read: webp::read,
        early: Some(webp::early),
    },
    Reader {
        ends: &["gif"],
        knows: gif::knows,
        read: gif::read,
        early: Some(gif::early),
    },
    // Most of them are TIFFs inside, which is why they come before it.
    Reader {
        ends: raw::ENDS,
        knows: raw::knows,
        read: raw::read,
        early: Some(raw::early),
    },
    Reader {
        ends: &["tif", "tiff"],
        knows: tiff::knows,
        read: tiff::read,
        early: None,
    },
    Reader {
        ends: &["bmp", "dib", "rle"],
        knows: bmp::knows,
        read: bmp::read,
        early: None,
    },
    Reader {
        ends: &["ico", "cur", "icns", "ani"],
        knows: icons::knows,
        read: icons::read,
        early: None,
    },
    Reader {
        ends: &["svg", "svgz"],
        knows: svg::knows,
        read: svg::read,
        early: None,
    },
    Reader {
        ends: &["psd", "psb", "pdd"],
        knows: psd::knows,
        read: psd::read,
        early: None,
    },
    Reader {
        ends: &["exr"],
        knows: exr::knows,
        read: exr::read,
        early: None,
    },
    Reader {
        ends: &["hdr", "rgbe", "xyze", "pic"],
        knows: hdr::knows,
        read: hdr::read,
        early: None,
    },
    Reader {
        ends: &["dpx", "cin"],
        knows: dpx::knows,
        read: dpx::read,
        early: None,
    },
    Reader {
        ends: &["jp2", "j2k", "j2c", "jpc", "jpf", "jpx", "jph", "jhc"],
        knows: jp2::knows,
        read: jp2::read,
        early: Some(jp2::early),
    },
    Reader {
        ends: &["jxr", "wdp", "hdp"],
        knows: jxr::knows,
        read: jxr::read,
        early: None,
    },
    Reader {
        ends: &["dds"],
        knows: dds::knows,
        read: dds::read,
        early: None,
    },
    Reader {
        ends: &["xcf"],
        knows: xcf::knows,
        read: xcf::read,
        early: None,
    },
    Reader {
        ends: &["kra", "ora", "cbz"],
        knows: zipped::knows,
        read: zipped::read,
        early: None,
    },
    Reader {
        ends: &["qoi"],
        knows: old::qoi::knows,
        read: old::qoi::read,
        early: None,
    },
    Reader {
        ends: &["ff", "farbfeld"],
        knows: old::farbfeld::knows,
        read: old::farbfeld::read,
        early: None,
    },
    Reader {
        ends: &["pbm", "pgm", "ppm", "pnm", "pam", "pfm", "phm"],
        knows: old::pnm::knows,
        read: old::pnm::read,
        early: None,
    },
    Reader {
        ends: &["sgi", "rgb", "rgba", "bw"],
        knows: old::sgi::knows,
        read: old::sgi::read,
        early: None,
    },
    Reader {
        ends: &["ras", "sun"],
        knows: old::sun::knows,
        read: old::sun::read,
        early: None,
    },
    Reader {
        ends: &["iff", "lbm", "ilbm"],
        knows: old::iff::knows,
        read: old::iff::read,
        early: None,
    },
    Reader {
        ends: &["fits", "fit", "fts"],
        knows: fits::knows,
        read: fits::read,
        early: None,
    },
    // Some can be opened as a TIFF as well, but only this has the window that
    // makes their greys worth looking at.
    Reader {
        ends: &["dcm", "dic", "dicom"],
        knows: dicom::knows,
        read: dicom::read,
        early: None,
    },
    Reader {
        ends: &["jls"],
        knows: jls::knows,
        read: jls::read,
        early: None,
    },
    Reader {
        ends: &["pcx", "dcx"],
        knows: old::pcx::knows,
        read: old::pcx::read,
        early: None,
    },
    Reader {
        ends: &["xpm"],
        knows: old::xpm::knows,
        read: old::xpm::read,
        early: None,
    },
    Reader {
        ends: &["xbm"],
        knows: old::xbm::knows,
        read: old::xbm::read,
        early: None,
    },
    // These have no signature, and only their names tell.
    Reader {
        ends: &["wbmp"],
        knows: old::wbmp::knows,
        read: old::wbmp::read,
        early: None,
    },
    Reader {
        ends: &["tga", "icb", "vda", "vst"],
        knows: old::tga::knows,
        read: old::tga::read,
        early: None,
    },
];

/// What names of files it reads end in.
pub fn ends() -> impl Iterator<Item = &'static str> {
    let ours = READERS.iter().flat_map(|reader| reader.ends);
    ours.chain(system::ENDS).copied()
}

pub fn known(path: &Path) -> bool {
    let end = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    ends().any(|known| known.eq_ignore_ascii_case(end))
}

/// Whether all there is of a file is its name, as of those that OneDrive, iCloud
/// and others keep on their own computers. Reading one has it fetched.
pub fn is_away(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|about| only_named(&about))
}

fn only_named(about: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::*;
        let away = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        about.file_attributes() & away.0 != 0
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        /// SF_DATALESS, which libc doesn't have.
        const DATALESS: u32 = 0x4000_0000;
        about.st_flags() & DATALESS != 0
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = about;
        false
    }
}

/// By how the file starts, for one whose name doesn't end in anything, as
/// those on the discs hospitals hand out.
pub fn looks_known(path: &Path) -> bool {
    let mut start = Vec::new();
    let found = std::fs::metadata(path).is_ok_and(|about| about.is_file() && !only_named(&about))
        && File::open(path)
            .and_then(|file| file.take(1024).read_to_end(&mut start))
            .is_ok();
    found && READERS.iter().any(|reader| (reader.knows)(&start, ""))
}

/// A file in memory.
pub struct Input {
    pub bytes: Arc<Vec<u8>>,
    /// What its name ends in, in small letters.
    pub end: String,
}

impl Input {
    pub fn open(path: &Path, stop: &AtomicBool) -> Result<Input, Error> {
        let bytes = whole(path, stop).map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => Error::Stopped,
            _ => Error::Closed(e.to_string()),
        })?;
        Ok(Input {
            bytes: Arc::new(bytes),
            end: path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase(),
        })
    }

    fn reader(&self) -> Option<&'static Reader> {
        READERS
            .iter()
            .find(|reader| (reader.knows)(&self.bytes, &self.end))
    }

    /// Why no reader takes it. A copy that broke off, or a card that lost what
    /// it had, leaves files of the right name with nothing in them.
    fn unknown(&self) -> Error {
        if self.bytes.is_empty() {
            broken("the file is empty")
        } else if self.bytes.iter().all(|&byte| byte == 0) {
            broken("the file has nothing but zeros in it")
        } else {
            Error::Unknown
        }
    }

    /// A picture to look at until the file is read, where that takes long.
    pub fn early(&self, ask: &Ask) -> Option<Picture> {
        catch_unwind(AssertUnwindSafe(|| self.early_here(ask))).ok()?
    }

    /// By a reader of ours, and if none can, by the system's.
    pub fn read(&self, ask: &Ask) -> Result<Picture, Error> {
        // One that panics on a broken file costs that file only.
        let ours = catch_unwind(AssertUnwindSafe(|| self.read_here(ask)))
            .unwrap_or_else(|_| Err(broken("it can't be made sense of")));
        match ours {
            Ok(_) | Err(Error::Stopped) => ours,
            Err(why) => match system::read(&self.bytes, ask) {
                Err(Error::Stopped) => Err(Error::Stopped),
                Err(_) => Err(why),
                Ok(mut picture) => {
                    // The system shows what there is without a word.
                    let why = why.to_string();
                    let ends = [
                        "ends early",
                        "ends too soon",
                        "unexpected end",
                        "truncated",
                        "cut off",
                    ];
                    picture.short = ends.iter().any(|end| why.contains(end));
                    Ok(picture)
                }
            },
        }
    }

    pub fn early_here(&self, ask: &Ask) -> Option<Picture> {
        self.reader()?
            .early
            .and_then(|early| early(&self.bytes, ask))
    }

    pub fn read_here(&self, ask: &Ask) -> Result<Picture, Error> {
        ask.go_on()?;
        let reader = self.reader().ok_or_else(|| self.unknown())?;
        (reader.read)(Arc::clone(&self.bytes), ask).map(Picture::share_peak)
    }
}

/// A whole file, a large one by several threads at once, which an SSD and
/// memory give back faster than to one. They take its steps in turn, as a hard
/// disk is slow at anything but going on from where it was. It isn't mapped into
/// memory instead, because a memory card pulled out would then take the app
/// down.
pub fn whole(path: &Path, stop: &AtomicBool) -> io::Result<Vec<u8>> {
    const THREADS: usize = 8;
    // How much of one no longer wanted each of them still reads before the next
    // one gets its turn, which on a slow disk takes a moment.
    const STEP: usize = 1 << 20;
    // A device or a pipe by a picture's name may have no end.
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::other("it isn't a file"));
    }
    let file = File::open(path)?;
    let size = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
    if size <= STEP * 2 {
        return std::fs::read(path);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size)?;
    let steps = bytes.spare_capacity_mut()[..size].chunks_mut(STEP);
    let threads = steps.len().min(THREADS);
    let steps = Mutex::new(steps.enumerate());
    let next = || steps.lock().ok()?.next();
    let read = |file: &File| {
        while let Some((i, step)) = next() {
            if stop.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Just before, so that it is still near the processor.
            step.fill(MaybeUninit::new(0));
            // SAFETY: that is what it holds now.
            let step = unsafe { step.assume_init_mut() };
            if let Err(why) = read_at(file, step, (i * STEP) as u64) {
                // The others needn't go on, which on a failing disk takes long.
                if let Ok(mut steps) = steps.lock() {
                    steps.by_ref().for_each(drop);
                }
                return Err(why);
            }
        }
        Ok(())
    };
    // Threads of its own: those that unpack pictures aren't to wait for a disk.
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads)
            .map(|_| scope.spawn(|| read(own(&file).as_ref().unwrap_or(&file))))
            .collect();
        let first = read(&file);
        let others = others.into_iter().map(|other| other.join());
        others.fold(first, |all, one| {
            all.and(one.unwrap_or_else(|_| Err(io::Error::other("a thread failed"))))
        })
    })?;
    // SAFETY: each step has been read into, or there was an error.
    unsafe { bytes.set_len(size) };
    Ok(bytes)
}

/// The same file for a thread alone. Windows lets those that share one read one
/// after the other only. Where it has none to give, sharing does as well.
#[cfg(windows)]
fn own(file: &File) -> Option<File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::Foundation::{GENERIC_READ, HANDLE};
    use windows::Win32::Storage::FileSystem::*;
    let shared = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    // SAFETY: the file is open, and what is given back is nobody else's.
    unsafe {
        let own = ReOpenFile(
            HANDLE(file.as_raw_handle()),
            GENERIC_READ.0,
            shared,
            Default::default(),
        );
        own.ok().map(|own| File::from_raw_handle(own.0))
    }
}

#[cfg(not(windows))]
fn own(_: &File) -> Option<File> {
    None
}

#[cfg(unix)]
fn read_at(file: &File, to: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, to, at)
}

#[cfg(windows)]
fn read_at(file: &File, mut to: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !to.is_empty() {
        match file.seek_read(to, at) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                to = &mut to[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Source;
    use crate::exif::{Block, Value};
    use crate::write;
    use std::collections::BTreeSet;

    #[test]
    fn a_file_with_nothing_in_it_says_so() {
        let said = |bytes: &[u8]| {
            let input = Input {
                bytes: Arc::new(bytes.into()),
                end: "tif".into(),
            };
            let ask = Ask {
                page: 0,
                untagged: Named::Srgb,
                stop: &AtomicBool::new(false),
            };
            input.read(&ask).err().unwrap().to_string()
        };
        assert!(said(&[]).ends_with("the file is empty"));
        assert!(said(&[0; 5000]).ends_with("nothing but zeros in it"));
        assert_eq!(said(b"some notes"), Error::Unknown.to_string());
    }

    #[test]
    fn what_exif_says_of_the_colours_goes_before_what_is_set() {
        let stop = &AtomicBool::new(false);
        let told = |number| {
            let photo = Block(vec![(0xa001, Value::short(number))]);
            Block(vec![(0x8769, Value::Block(photo))]).file()
        };
        for kind in write::KINDS.iter().filter(|kind| kind.details) {
            let plan = write::Plan::new(kind.id);
            let space = |exif, untagged| {
                let mut sheet = write::trial::sheet([16, 16], 3, 8, |i| i * 7);
                sheet.exif = exif;
                // With a profile a HEIC or AVIF says it only there, and without
                // one once more within the picture.
                if ["heic", "avif"].contains(&kind.id) {
                    sheet.icc = Source::named(Named::AdobeRgb).rgb_icc();
                }
                let mut bytes = (kind.encode)(&sheet, &plan, stop).unwrap();
                // Without what a HEIC, AVIF or JPEG 2000 says of them itself.
                while let Some(at) = bytes.windows(4).position(|name| name == b"colr") {
                    bytes[at..at + 4].copy_from_slice(b"free");
                }
                let input = Input {
                    bytes: Arc::new(bytes),
                    end: kind.end.into(),
                };
                let ask = Ask {
                    page: 0,
                    untagged,
                    stop,
                };
                input.read_here(&ask).unwrap().source.name
            };
            let name = kind.name;
            assert_eq!(space(Some(told(1)), Named::AdobeRgb), "sRGB", "{name}");
            // Some always say themselves what they are in.
            if space(None, Named::ProPhoto) == "ProPhoto RGB" {
                assert_eq!(space(Some(told(2)), Named::Srgb), "Adobe RGB", "{name}");
                assert_eq!(space(Some(told(0xffff)), Named::ProPhoto), "ProPhoto RGB");
            }
        }
    }

    #[test]
    fn a_file_is_read_whole_however_long_it_is() {
        let path = format!("lightcheck-whole-{}", std::process::id());
        let path = std::env::temp_dir().join(path);
        let step = 1 << 20;
        let go = AtomicBool::new(false);
        for size in [0, 1, step, 2 * step, 2 * step + 1, 9 * step, 12 * step + 7] {
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            std::fs::write(&path, &bytes).unwrap();
            assert!(whole(&path, &go).unwrap() == bytes, "of {size} bytes");
        }
        let stopped = whole(&path, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(stopped.kind(), io::ErrorKind::Interrupted);
        #[cfg(windows)]
        assert!(own(&File::open(&path).unwrap()).is_some());
        std::fs::remove_file(&path).unwrap();
        assert!(whole(&path, &go).is_err());
    }

    /// Finder and Explorer offer lightcheck for the files these lists name,
    /// which are not made from the readers.
    #[test]
    fn systems_are_told_of_every_ending() {
        let told = |list: &'static str, before: &str, after: &str| -> BTreeSet<&str> {
            let end = |line: &'static str| line.trim().strip_prefix(before)?.strip_suffix(after);
            list.lines().filter_map(end).collect()
        };
        let finder = include_str!("../../packaging/Info.plist");
        let (_, finder) = finder.split_once("CFBundleTypeExtensions").unwrap();
        let (finder, _) = finder.split_once("</array>").unwrap();
        let explorer = include_str!("../../packaging/associations.nsh");

        let mut read: BTreeSet<&str> = READERS.iter().flat_map(|r| r.ends).copied().collect();
        assert_eq!(told(explorer, "!insertmacro ${Do} \"", "\""), read);
        read.extend(system::OF_MACOS);
        assert_eq!(told(finder, "<string>", "</string>"), read);
    }
}
