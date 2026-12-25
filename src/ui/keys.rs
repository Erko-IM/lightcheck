//! All there is to press and to do with a hand, and what comes of it. The panel
//! that lists it, the menu, the settings and what a button says on pointing at
//! it have it from here.

use super::QUIET;
use super::settings::title;
use crate::app::{Act, Core};
use crate::files;
use crate::settings::Wheel;
use egui::{Grid, RichText, ScrollArea, Ui, vec2};

pub struct Way {
    /// The first is the one to name where there is room for one.
    pub by: &'static [&'static str],
    pub does: &'static str,
    /// What a key asks for.
    pub act: Option<Act>,
}

const fn key(by: &'static [&'static str], does: &'static str, act: Act) -> Way {
    Way {
        by,
        does,
        act: Some(act),
    }
}

const fn hand(by: &'static [&'static str], does: &'static str) -> Way {
    Way {
        by,
        does,
        act: None,
    }
}

#[cfg(target_os = "macos")]
macro_rules! command {
    ($key:literal) => {
        concat!("Cmd+", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! command {
    ($key:literal) => {
        concat!("Ctrl+", $key)
    };
}

pub static ALL: &[(&str, &[Way])] = &[
    (
        "Pictures",
        &[
            key(&["Right", "Down", "Space"], "Next picture", Act::Go(1)),
            // What other keyboards call backspace is delete on a Mac's.
            #[cfg(target_os = "macos")]
            key(&["Left", "Up", "Delete"], "Previous picture", Act::Go(-1)),
            #[cfg(not(target_os = "macos"))]
            key(
                &["Left", "Up", "Backspace"],
                "Previous picture",
                Act::Go(-1),
            ),
            key(&["Page down"], "Next page", Act::Page(1)),
            key(&["Page up"], "Previous page", Act::Page(-1)),
            key(&["Home"], "First picture", Act::First),
            key(&["End"], "Last picture", Act::Last),
            key(&["O"], "Open other pictures", Act::Open),
            key(&[command!("C")], "Copy the picture", Act::Copy),
            key(&["E"], "Convert to another format", Act::Convert),
            #[cfg(target_os = "macos")]
            key(&["Cmd+Delete", "Fn+Delete"], files::TO_TRASH, Act::Trash),
            #[cfg(not(target_os = "macos"))]
            key(&["Delete"], files::TO_TRASH, Act::Trash),
        ],
    ),
    (
        "Zoom",
        &[
            key(&["+"], "Larger", Act::ZoomIn),
            key(&["-"], "Smaller", Act::ZoomOut),
            key(&["0"], "Whole picture", Act::Fit),
            key(&["1"], "100%", Act::FullSize),
            key(
                &["Z"],
                "Keep the zoom and the place for the next pictures",
                Act::KeepView,
            ),
        ],
    ),
    (
        "View",
        &[
            key(&["F", "Enter", "F11"], "Full screen", Act::FullScreen),
            key(&["R"], "Rotate", Act::Rotate { clockwise: true }),
            key(
                &["Shift+R"],
                "Rotate the other way",
                Act::Rotate { clockwise: false },
            ),
            key(&["I"], "About this photo", Act::Info),
            key(
                &["P"],
                "See it as on another screen or in print",
                Act::Preview,
            ),
            key(&["G"], "Mark colours that don't fit", Act::Warn),
            key(&["T"], "Check for 10 bits", Act::Pattern),
            key(&["S", command!(",")], "Colours and settings", Act::Settings),
            key(&["F1", "?"], "Keys and gestures", Act::Keys),
            key(
                &["Esc"],
                "Close what is open, and last the window",
                Act::Close,
            ),
            key(
                &[command!("Q"), command!("W")],
                "Close the window",
                Act::Leave,
            ),
            #[cfg(target_os = "macos")]
            key(&["Cmd+M"], "Minimize the window", Act::Minimize),
        ],
    ),
    (
        "Mouse",
        &[
            hand(&["Drag"], "Move the picture"),
            hand(&["Double-click"], "Whole picture or 100%"),
            #[cfg(target_os = "macos")]
            hand(&["Right-click", "Ctrl+click"], "Menu"),
            #[cfg(not(target_os = "macos"))]
            hand(&["Right-click"], "Menu"),
            hand(&["Middle button"], "Full screen"),
            hand(
                &["Side buttons", "Tilted wheel"],
                "Previous or next picture",
            ),
        ],
    ),
    (
        "Touchpad",
        &[
            hand(&["Swipe sideways"], "Previous or next picture"),
            #[cfg(target_os = "macos")]
            hand(&["Pinch"], "Zoom"),
            #[cfg(target_os = "macos")]
            hand(&["Double tap with two fingers"], "Whole picture or 100%"),
            #[cfg(target_os = "macos")]
            hand(&["Two fingers"], "Move a picture larger than the window"),
            #[cfg(all(unix, not(target_os = "macos")))]
            hand(
                &["Two fingers"],
                "Move a picture larger than the window, under Wayland",
            ),
            #[cfg(all(unix, not(target_os = "macos")))]
            hand(
                &["Up and down"],
                "Zoom while all of the picture is in sight, under Wayland",
            ),
        ],
    ),
    #[cfg(not(target_os = "macos"))]
    (
        "Touch screen and pen",
        &[
            hand(&["Swipe"], "Previous or next picture"),
            hand(&["Drag"], "Move a picture larger than the window"),
            hand(&["Two fingers"], "Zoom"),
            hand(&["Double tap"], "Whole picture or 100%"),
            hand(&["Tap"], "Show the buttons"),
            hand(&["Hold"], "Menu"),
        ],
    ),
];

/// What the wheel does, which is set in the settings.
static ZOOMS: &[Way] = &[hand(&["Wheel"], "Zoom where the pointer is")];
static BROWSES: &[Way] = &[
    hand(&["Wheel"], "Previous or next picture"),
    hand(&[command!("Wheel")], "Zoom where the pointer is"),
];

/// The key for something, or nothing where there is none.
pub fn of(act: &Act) -> &'static str {
    way(act).map_or("", |way| way.by[0])
}

/// What a key does, and the key.
pub fn hint(act: &Act) -> String {
    way(act).map_or(String::new(), |way| with(way.does, act))
}

/// The key after what something else calls it.
pub fn with(text: &str, act: &Act) -> String {
    format!("{text}  ({})", of(act))
}

fn way(act: &Act) -> Option<&'static Way> {
    let mut all = ALL.iter().flat_map(|(_, ways)| *ways);
    all.find(|way| way.act.as_ref() == Some(act))
}

pub fn show(ui: &mut Ui, core: &Core) {
    ScrollArea::vertical().show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (name, ways) in ALL {
            title(ui, name);
            let wheel = match core.settings.wheel {
                _ if *name != "Mouse" => &[],
                Wheel::Zoom => ZOOMS,
                Wheel::Browse => BROWSES,
            };
            // As wide in every part of the list, for it to be in line.
            const KEYS: f32 = 116.0;
            let grid = Grid::new(name).num_columns(2).spacing(vec2(12.0, 5.0));
            grid.max_col_width(160.0).show(ui, |ui| {
                for way in wheel.iter().chain(*ways) {
                    ui.vertical(|ui| {
                        ui.set_width(KEYS);
                        ui.label(way.by.join(", "));
                    });
                    ui.vertical(|ui| ui.label(RichText::new(way.does).color(QUIET)));
                    ui.end_row();
                }
            });
        }
    });
}
