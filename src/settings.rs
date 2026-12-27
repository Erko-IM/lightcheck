//! What is kept from one run to the next, in a file made to be read and
//! edited by hand too.

use crate::color::Named;
use crate::write::Plan;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::{fs, io};

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// The colour space the screen is taken to have.
    pub screen: Space,
    /// Whether the system turns colours into the screen's, or lightcheck.
    pub converter: Converter,
    pub depth: Depth,
    /// Spread rounding over neighbouring pixels, so that skies stay smooth.
    pub dither: bool,
    /// The space to preview pictures in when previewing is on.
    pub preview: Space,
    /// What a picture that doesn't say is taken to be in.
    pub untagged: Named,
    /// Of the pictures in a folder. Not under its own name, as version 0.2.0
    /// wrote that down with every other setting, whether it was picked or not.
    #[serde(rename = "folder-order")]
    pub order: Order,
    pub background: Background,
    pub wheel: Wheel,
    /// Buttons that go away when the pointer rests.
    pub fade: bool,
    /// Started with a picture, it fills the screen.
    pub full_screen: bool,
    pub info: bool,
    /// lightcheck was made the app that pictures open with.
    pub opens_pictures: bool,
    pub window: Option<Placed>,
    /// What was last picked for converting.
    pub convert: Plan,
    /// The folder converted pictures go to, if not next to the originals.
    pub convert_to: Option<PathBuf>,
}

/// A colour space chosen by the user.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Space {
    /// The one the system has for the screen.
    #[default]
    Automatic,
    Named(Named),
    /// An ICC profile.
    File(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Converter {
    #[default]
    Automatic,
    System,
    Lightcheck,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Depth {
    #[default]
    Automatic,
    Eight,
    Ten,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Background {
    Black,
    #[default]
    Dark,
    Grey,
    White,
}

impl Background {
    /// As light.
    pub fn light(self) -> f32 {
        match self {
            Background::Black => 0.0,
            Background::Dark => 0.012,
            Background::Grey => 0.18,
            Background::White => 1.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Wheel {
    #[default]
    Zoom,
    Browse,
}

/// As the window they were opened from shows them, by their names, or by when
/// their files were last written to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Order {
    #[cfg_attr(windows, default)]
    Shown,
    #[cfg_attr(not(windows), default)]
    Name,
    Oldest,
    Newest,
}

/// Where the window is, in points on a Mac and in pixels elsewhere, and how
/// large, in points.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Placed {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub maximized: bool,
    /// The pixels in it, across and down, and how many of them make a point.
    #[serde(default)]
    pub inside: Option<([u32; 2], f64)>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            screen: Space::Automatic,
            converter: Converter::Automatic,
            depth: Depth::Automatic,
            dither: true,
            preview: Space::Named(Named::Srgb),
            untagged: Named::Srgb,
            order: Order::default(),
            background: Background::Dark,
            wheel: Wheel::Zoom,
            fade: true,
            full_screen: false,
            info: false,
            opens_pictures: false,
            window: None,
            convert: Plan::default(),
            convert_to: None,
        }
    }
}

const FILE: &str = "settings.toml";

/// Where each system keeps an app's settings.
pub fn folder() -> Option<PathBuf> {
    let from = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(target_os = "macos") {
        Some(from("HOME")?.join("Library/Application Support/lightcheck"))
    } else if cfg!(windows) {
        Some(from("APPDATA")?.join("lightcheck"))
    } else {
        Some(
            from("XDG_CONFIG_HOME")
                .or_else(|| Some(from("HOME")?.join(".config")))?
                .join("lightcheck"),
        )
    }
}

impl Settings {
    /// Those saved, or the defaults for a first run and for a file that can't
    /// be read. One that can't is kept under another name, being edited by
    /// hand perhaps.
    pub fn load() -> Settings {
        let Some(file) = folder().map(|f| f.join(FILE)) else {
            return Settings::default();
        };
        let Ok(text) = fs::read_to_string(&file) else {
            return Settings::default();
        };
        toml::from_str(&text).unwrap_or_else(|_| {
            let _ = fs::rename(&file, file.with_extension("broken.toml"));
            Settings::default()
        })
    }

    /// Those on the disk by now, where another window may have saved its own.
    pub fn saved() -> io::Result<Settings> {
        Settings::saved_in(&folder().ok_or(io::ErrorKind::NotFound)?)
    }

    fn saved_in(folder: &Path) -> io::Result<Settings> {
        let text = fs::read_to_string(folder.join(FILE))?;
        toml::from_str(&text).map_err(io::Error::other)
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_in(&folder().ok_or(io::ErrorKind::NotFound)?)
    }

    fn save_in(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        let text = toml::to_string(self).map_err(io::Error::other)?;
        // Whole or not at all, also when two windows close at once.
        let new = folder.join(format!("settings.{}.new", std::process::id()));
        fs::write(&new, text)?;
        fs::rename(&new, folder.join(FILE))
    }

    /// Saves where the window is and nothing else, as the rest may be out of
    /// date: every window has read the settings for itself.
    pub fn save_place(&self) -> io::Result<()> {
        self.save_place_in(&folder().ok_or(io::ErrorKind::NotFound)?)
    }

    fn save_place_in(&self, folder: &Path) -> io::Result<()> {
        let saved = match Settings::saved_in(folder) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.clone(),
            // One being edited by hand perhaps is left as it is.
            saved => saved?,
        };
        let window = self.window;
        Settings { window, ..saved }.save_in(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_closes_saves_its_place_and_nothing_else() {
        let folder = std::env::temp_dir().join(format!("lightcheck-set-{}", std::process::id()));
        let at = |x| {
            Some(Placed {
                x,
                y: 7,
                w: 800,
                h: 600,
                maximized: false,
                inside: Some(([3840, 2071], 1.5)),
            })
        };
        let first = Settings {
            window: at(1),
            ..Settings::default()
        };
        first.save_place_in(&folder).unwrap();
        assert_eq!(Settings::saved_in(&folder).unwrap(), first);

        let second = Settings {
            screen: Space::Named(Named::AdobeRgb),
            window: at(2),
            ..first.clone()
        };
        second.save_in(&folder).unwrap();
        first.save_place_in(&folder).unwrap();
        let both = Settings {
            window: at(1),
            ..second
        };
        assert_eq!(Settings::saved_in(&folder).unwrap(), both);

        let half = "screen = { named = ";
        fs::write(folder.join(FILE), half).unwrap();
        assert!(first.save_place_in(&folder).is_err());
        assert_eq!(fs::read_to_string(folder.join(FILE)).unwrap(), half);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn settings_survive_a_round_trip_and_an_older_file() {
        let settings = Settings {
            screen: Space::File("/profiles/XG320U.icc".into()),
            preview: Space::Named(Named::AdobeRgb),
            window: Some(Placed {
                x: -5,
                y: 7,
                w: 800,
                h: 600,
                maximized: true,
                inside: None,
            }),
            convert: Plan {
                longest: Some(3000),
                space: Space::Named(Named::DisplayP3),
                ..Plan::new("heic")
            },
            convert_to: Some("/converted".into()),
            ..Settings::default()
        };
        let text = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
        let older: Settings = toml::from_str("dither = false").unwrap();
        assert_eq!(
            older,
            Settings {
                dither: false,
                ..Settings::default()
            }
        );
    }
}
