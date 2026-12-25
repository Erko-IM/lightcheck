//! The other pictures in a picture's folder, in the order Explorer and
//! Finder show them by name.

use crate::read;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Every picture next to `path`, itself among them.
pub fn around(path: &Path) -> Vec<PathBuf> {
    let Some(folder) = path.parent().map(|p| {
        if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        }
    }) else {
        return vec![path.into()];
    };
    let mut all = inside(folder);
    if !all.iter().any(|p| p.file_name() == path.file_name()) {
        all.push(path.into());
        sort(&mut all);
    }
    all
}

/// A path with the name its file has on the disk. Finder gives the two parts of
/// an "õ" one by one, whichever way it is stored.
pub fn as_stored(path: &Path) -> PathBuf {
    if path.is_symlink() {
        return path.into();
    }
    let stored = path.canonicalize().ok();
    match stored.as_deref().and_then(Path::file_name) {
        Some(name) => path.with_file_name(name),
        None => path.into(),
    }
}

/// Every picture in a folder.
pub fn inside(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut all: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            // macOS leaves files that start so beside each on other disks.
            let hidden = e.file_name().to_string_lossy().starts_with('.');
            !hidden && e.file_type().is_ok_and(|kind| !kind.is_dir())
        })
        .map(|e| e.path())
        .filter(|p| read::known(p) || p.extension().is_none() && read::looks_known(p))
        .collect();
    sort(&mut all);
    all
}

fn sort(all: &mut [PathBuf]) {
    all.sort_by_cached_key(|p| Name::new(&p.file_name().unwrap_or_default().to_string_lossy()));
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
            names(around(&folder.join("2.png"))),
            ["1.jpg", "2.png", "10.TIF"]
        );
        assert_eq!(
            names(around(&folder.join("odd"))),
            ["1.jpg", "2.png", "10.TIF", "odd"]
        );
        std::fs::remove_dir_all(&folder).unwrap();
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
        let found = inside(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
        let names: Vec<_> = found.iter().filter_map(|p| p.file_name()).collect();
        assert_eq!(names, ["b.jpg", "IM000001", "IM000002"]);
    }
}
