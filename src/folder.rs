//! The other pictures in a picture's folder, in the order Explorer shows them,
//! by name as Explorer and Finder do, or by when they were last written to.

use crate::read;
use crate::settings::Order;
use std::cmp::{Ordering, Reverse};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Every picture next to `path`, itself among them.
pub fn around(path: &Path, order: Order) -> io::Result<Vec<PathBuf>> {
    let Some(folder) = path.parent().map(|p| {
        if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        }
    }) else {
        return Ok(vec![path.into()]);
    };
    listed(folder, Some(path), order)
}

/// The whole path, with the name its file has on the disk. Finder gives the two
/// parts of an "õ" one by one, whichever way it is stored.
pub fn as_stored(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    if path.is_symlink() {
        return path;
    }
    let stored = path.canonicalize().ok();
    match stored.as_deref().and_then(Path::file_name) {
        Some(name) => path.with_file_name(name),
        None => path,
    }
}

/// Every picture in a folder. One that can't be looked into isn't an empty
/// one.
pub fn inside(folder: &Path, order: Order) -> io::Result<Vec<PathBuf>> {
    listed(folder, None, order)
}

/// The same, and one that belongs to them whatever its name.
fn listed(folder: &Path, also: Option<&Path>, order: Order) -> io::Result<Vec<PathBuf>> {
    let found: Vec<DirEntry> = fs::read_dir(folder)?
        .flatten()
        .filter(|e| {
            // macOS leaves files that start so beside each on other disks.
            let hidden = e.file_name().to_string_lossy().starts_with('.');
            !hidden && e.file_type().is_ok_and(|kind| !kind.is_dir())
        })
        .filter(|e| {
            let path = e.path();
            read::known(&path) || path.extension().is_none() && read::looks_known(&path)
        })
        .collect();
    let mut all: Vec<(PathBuf, Option<SystemTime>)> = match order {
        Order::Shown | Order::Name => found.iter().map(|e| (e.path(), None)).collect(),
        Order::Oldest | Order::Newest => with_times(&found),
    };
    if let Some(also) = also
        && !all.iter().any(|(p, _)| p.file_name() == also.file_name())
    {
        let written = fs::metadata(also).and_then(|about| about.modified());
        all.push((also.into(), written.ok()));
    }
    all.sort_by_cached_key(|(p, _)| name(p));
    // Those of one time stay in the order of their names.
    match order {
        Order::Shown => as_shown(&mut all, shown(folder, also)),
        Order::Name => {}
        Order::Oldest => all.sort_by_key(|(_, written)| *written),
        Order::Newest => all.sort_by_key(|(_, written)| Reverse(*written)),
    }
    Ok(all.into_iter().map(|(p, _)| p).collect())
}

/// The names in a folder as its window shows them, which only Explorer tells.
fn shown(folder: &Path, picture: Option<&Path>) -> Option<Vec<OsString>> {
    #[cfg(windows)]
    return crate::explorer::shown(folder, picture.and_then(Path::file_name));
    #[cfg(not(windows))]
    {
        let _ = (folder, picture);
        None
    }
}

/// Puts files in the order of these names. Those that aren't among them come
/// last, as they are.
fn as_shown<T>(all: &mut [(PathBuf, T)], names: Option<Vec<OsString>>) {
    let names = names.unwrap_or_default();
    let place: HashMap<&OsStr, usize> = names.iter().map(|n| n.as_os_str()).zip(0..).collect();
    all.sort_by_key(|(path, _)| {
        let place = path.file_name().and_then(|name| place.get(name));
        place.copied().unwrap_or(usize::MAX)
    });
}

/// When each was last written to. Only Windows says so while it lists a
/// folder. Elsewhere it is one question a file, which a disk on the network
/// answers after a moment each, and so several are asked at once.
fn with_times(found: &[DirEntry]) -> Vec<(PathBuf, Option<SystemTime>)> {
    const AT_ONCE: usize = 16;
    let one = |e: &DirEntry| {
        let path = e.path();
        // Of a link, what counts is the picture it leads to.
        let about = if e.file_type().is_ok_and(|kind| kind.is_symlink()) {
            fs::metadata(&path)
        } else {
            e.metadata()
        };
        (path, about.and_then(|about| about.modified()).ok())
    };
    std::thread::scope(|threads| {
        let parts = found.chunks(found.len().div_ceil(AT_ONCE).max(64));
        let parts: Vec<_> = parts
            .map(|part| threads.spawn(move || part.iter().map(one).collect::<Vec<_>>()))
            .collect();
        let parts = parts.into_iter().map(|part| part.join());
        parts
            .flat_map(|part| part.expect("asking doesn't panic"))
            .collect()
    })
}

/// Why nothing in a folder can be listed, and where to change that.
pub fn closed(folder: &Path, why: &io::Error) -> String {
    /// EPERM, which is what an app gets that macOS keeps out of a folder.
    const KEPT_OUT: i32 = 1;
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    let name = name.to_string_lossy();
    if cfg!(target_os = "macos") && why.raw_os_error() == Some(KEPT_OUT) {
        format!(
            "macOS doesn't let lightcheck see which pictures are in {name}. You can allow it in System Settings, Privacy & Security, Files & Folders"
        )
    } else if why.kind() == io::ErrorKind::PermissionDenied {
        format!("The permissions of {name} don't let you see which pictures are in it")
    } else {
        format!("The pictures in {name} can't be listed: {why}")
    }
}

fn name(path: &Path) -> Name {
    Name::new(&path.file_name().unwrap_or_default().to_string_lossy())
}

/// By name, whatever the order in a folder is.
#[cfg(any(windows, test))]
pub fn sort(all: &mut [PathBuf]) {
    all.sort_by_cached_key(|p| name(p));
}

/// A name in the parts it is compared by, so that IMG_10 comes after IMG_9.
#[derive(PartialEq, Eq)]
struct Name {
    parts: Vec<Part>,
    whole: String,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// Its digits without the zeros in front, shorter being smaller.
    Number(usize, String),
    Text(String),
}

impl Name {
    fn new(name: &str) -> Name {
        let mut parts = Vec::new();
        let mut rest = name;
        while !rest.is_empty() {
            let digits = rest.starts_with(|c: char| c.is_ascii_digit());
            let end = rest
                .find(|c: char| c.is_ascii_digit() != digits)
                .unwrap_or(rest.len());
            let (part, after) = rest.split_at(end);
            parts.push(if digits {
                let number = part.trim_start_matches('0');
                Part::Number(number.len(), number.into())
            } else {
                Part::Text(part.to_lowercase())
            });
            rest = after;
        }
        Name {
            parts,
            whole: name.into(),
        }
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Name) -> Ordering {
        self.parts
            .cmp(&other.parts)
            .then_with(|| self.whole.cmp(&other.whole))
    }
}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Name) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_in_names_count_as_numbers() {
        let mut names = [
            "b.jpg",
            "IMG_10.jpg",
            "img_9.jpg",
            "IMG_009.jpg",
            "a 2.png",
            "a 12.png",
            "a.png",
        ];
        names.sort_by_key(|n| Name::new(n));
        assert_eq!(
            names,
            [
                "a 2.png",
                "a 12.png",
                "a.png",
                "b.jpg",
                "IMG_009.jpg",
                "img_9.jpg",
                "IMG_10.jpg"
            ]
        );
    }

    #[test]
    fn pictures_come_as_a_window_shows_them_and_new_ones_last() {
        let files = |names: &[&str]| -> Vec<(PathBuf, ())> {
            let path = |name: &&str| (Path::new("a").join(name), ());
            names.iter().map(path).collect()
        };
        let names = |names: &[&str]| Some(names.iter().map(OsString::from).collect());
        let by_name = files(&["1.jpg", "2.jpg", "3.jpg", "10.jpg"]);
        let mut all = by_name.clone();
        as_shown(&mut all, names(&["sub", "10.jpg", "notes.txt", "2.jpg"]));
        assert_eq!(all, files(&["10.jpg", "2.jpg", "1.jpg", "3.jpg"]));
        let mut all = by_name.clone();
        as_shown(&mut all, None);
        assert_eq!(all, by_name);
    }

    #[test]
    fn a_picture_is_among_its_neighbours_whatever_its_name() {
        let folder = std::env::temp_dir().join(format!("lightcheck-folder-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for name in [
            "2.png",
            "10.TIF",
            "1.jpg",
            "notes.txt",
            ".hidden.jpg",
            "odd",
        ] {
            std::fs::write(folder.join(name), b"").unwrap();
        }
        let names = |all: Vec<PathBuf>| -> Vec<String> {
            all.iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into())
                .collect()
        };
        assert_eq!(
            names(around(&folder.join("2.png"), Order::Name).unwrap()),
            ["1.jpg", "2.png", "10.TIF"]
        );
        assert_eq!(
            names(around(&folder.join("odd"), Order::Name).unwrap()),
            ["1.jpg", "2.png", "10.TIF", "odd"]
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn pictures_come_by_name_or_by_their_time() {
        let folder = std::env::temp_dir().join(format!("lightcheck-order-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let day = |n: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(n * 86400);
        // More than one thread is asked for, all of one time but for a few.
        let many = (0..200).map(|i| (format!("IMG_{i}.jpg"), day(5)));
        let few = [("b.png", 9), ("c.png", 2), ("odd", 7)].map(|(name, n)| (name.into(), day(n)));
        let all: Vec<(String, SystemTime)> = many.chain(few).collect();
        for (name, written) in &all {
            let file = fs::File::create(folder.join(name)).unwrap();
            file.set_modified(*written).unwrap();
        }
        let names = |order| -> Vec<String> {
            let all = around(&folder.join("odd"), order).unwrap();
            let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into();
            all.iter().map(name).collect()
        };
        let images: Vec<String> = (0..200).map(|i| format!("IMG_{i}.jpg")).collect();
        let order = |before: &[&str], after: &[&str]| -> Vec<String> {
            let [before, after] = [before, after].map(|some| some.iter().map(|s| s.to_string()));
            before.chain(images.clone()).chain(after).collect()
        };
        assert_eq!(names(Order::Name), order(&["b.png", "c.png"], &["odd"]));
        assert_eq!(names(Order::Oldest), order(&["c.png"], &["odd", "b.png"]));
        assert_eq!(names(Order::Newest), order(&["b.png", "odd"], &["c.png"]));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn pictures_whose_names_end_in_nothing_are_found_by_what_is_in_them() {
        let folder = std::env::temp_dir().join(format!("lightcheck-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let scan = [&[0; 128][..], b"DICM\x02\0\0\0"].concat();
        for (name, bytes) in [
            ("IM000002", &scan[..]),
            ("IM000001", &scan[..]),
            ("LICENSE", b"Permission is hereby granted"),
            ("run", b"#!/bin/sh\n"),
            ("empty", b""),
            ("notes.txt", &scan[..]),
            ("b.jpg", b""),
        ] {
            std::fs::write(folder.join(name), bytes).unwrap();
        }
        let found = inside(&folder, Order::Name).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let names: Vec<_> = found.iter().filter_map(|p| p.file_name()).collect();
        assert_eq!(names, ["b.jpg", "IM000001", "IM000002"]);
    }

    #[test]
    fn a_folder_that_is_shut_says_so_and_where_to_open_it() {
        let nowhere = std::env::temp_dir().join("lightcheck-nowhere");
        let why = around(&nowhere.join("one.jpg"), Order::Name).unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::NotFound);
        assert!(closed(&nowhere, &why).contains("lightcheck-nowhere can't be listed"));
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(closed(&nowhere, &denied).contains("permissions of lightcheck-nowhere"));
        let kept_out = closed(Path::new("/a/Downloads"), &io::Error::from_raw_os_error(1));
        assert!(kept_out.contains("Downloads"));
        assert_eq!(
            kept_out.contains("Files & Folders"),
            cfg!(target_os = "macos")
        );
    }
}
