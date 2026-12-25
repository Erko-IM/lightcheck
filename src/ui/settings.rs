//! The settings, colours first.

use super::{QUIET, facts, keys};
use crate::app::{Act, Core};
use crate::color::Named;
use crate::default_app::Standing;
use crate::display::Managed;
use crate::settings::{Background, Converter, Depth, Order, Settings, Space, Wheel};
use egui::{ComboBox, OpenUrl, RichText, ScrollArea, Ui};

pub fn show(ui: &mut Ui, core: &mut Core, acts: &mut Vec<Act>) {
    let mut new = core.settings.clone();
    ScrollArea::vertical().show(ui, |ui| {
        ui.set_width(ui.available_width());
        title(ui, "Screen");
        ui.label(RichText::new(facts::screen(core)).color(QUIET));
        // Windows, where it matches the colours itself, does so whatever is
        // set here, and so does another system that is told to.
        let choice = core.system_converts && !cfg!(windows);
        if !core.system_converts || choice && new.converter != Converter::System {
            space(
                ui,
                "screen",
                "Colour space",
                &mut new.screen,
                "Automatic, from the system",
            );
        }
        if new.screen == Space::Named(Named::DciP3) {
            ui.label("DCI-P3 is for cinema projectors. For a monitor sold as DCI-P3, Automatic or Display P3 is right.");
        }
        let ours = core.route.is_none_or(|route| !route.system);
        let unknown = new.screen == Space::Automatic && ours && core.display.unknown();
        let own = unknown && core.display.own().is_some();
        if own {
            ui.label("The system gives no profile for this screen, so the colours are matched to what the screen says it shows. If you have switched it to a mode for sRGB, pick sRGB above.");
        } else if unknown {
            let more = if core.display.nearest().is_none() {
                "If it shows more colours than that, pick what it is above."
            } else {
                "The screen says that is about what it shows."
            };
            ui.label(format!("The system gives no profile for this screen, so it is taken for sRGB. {more}"));
        }
        if let Some(covers) = core.covers.filter(|_| own || !unknown) {
            let part = |(space, part): (Named, f64)| format!("{:.0}% of {}", part * 100.0, space.name());
            let [a, b, c] = covers.map(part);
            ui.label(RichText::new(format!("Shows {a}, {b} and {c}.")).color(QUIET));
        }
        if let Some(problem) = &core.problem {
            ui.label(problem);
        }
        // The system takes 16, and rounds them for the screen itself.
        if ours {
            pick(
                ui,
                "Bits per colour",
                &mut new.depth,
                &[
                    (Depth::Automatic, "Automatic"),
                    (Depth::Eight, "8"),
                    (Depth::Ten, "10"),
                ],
            );
            narrow(ui, core);
        }
        manage(ui, core, acts);
        if choice {
            pick(
                ui,
                "Colours matched by",
                &mut new.converter,
                &[
                    (Converter::Automatic, "Automatic"),
                    (Converter::System, "The system"),
                    (Converter::Lightcheck, "lightcheck"),
                ],
            );
        }
        if ours {
            ui.checkbox(&mut new.dither, "Smooth gradients");
        }
        if ui.button(keys::hint(&Act::Pattern)).clicked() {
            acts.push(Act::Pattern);
        }

        title(ui, "Preview");
        let mut on = core.preview;
        if ui
            .checkbox(&mut on, keys::hint(&Act::Preview))
            .changed()
        {
            acts.push(Act::Preview);
        }
        space(ui, "preview", "As", &mut new.preview, "");
        let mut warn = core.warn;
        if ui
            .checkbox(&mut warn, keys::hint(&Act::Warn))
            .changed()
        {
            acts.push(Act::Warn);
        }

        title(ui, "Pictures");
        ui.label("Without a colour space, take them as");
        ComboBox::from_id_salt("untagged")
            .selected_text(new.untagged.name())
            .show_ui(ui, |ui| {
                for named in Named::ALL {
                    ui.selectable_value(&mut new.untagged, named, named.name());
                }
            });

        pick(
            ui,
            "Order in a folder",
            &mut new.order,
            &[
                #[cfg(windows)]
                (Order::Shown, "As in Explorer"),
                (Order::Name, "By name"),
                (Order::Oldest, "Oldest first"),
                (Order::Newest, "Newest first"),
            ],
        );

        if let Some(standing) = &core.ui.standing {
            opens_pictures(ui, standing, acts);
        }

        title(ui, "Window");
        pick(
            ui,
            "Background",
            &mut new.background,
            &[
                (Background::Black, "Black"),
                (Background::Dark, "Dark"),
                (Background::Grey, "Grey"),
                (Background::White, "White"),
            ],
        );
        pick(
            ui,
            "Mouse wheel",
            &mut new.wheel,
            &[(Wheel::Zoom, "Zooms"), (Wheel::Browse, "Next picture")],
        );
        ui.checkbox(&mut new.fade, "Hide the buttons when the pointer rests");
        ui.checkbox(&mut new.full_screen, "Open pictures in full screen");
        ui.add_space(12.0);
        if ui.button("Back to the defaults").clicked() {
            let Settings {
                opens_pictures,
                window,
                convert,
                convert_to,
                ..
            } = new.clone();
            new = Settings {
                opens_pictures,
                window,
                convert,
                convert_to,
                ..Settings::default()
            };
        }

        title(ui, "About");
        if ui.button(keys::hint(&Act::Keys)).clicked() {
            acts.push(Act::Keys);
        }
        ui.label(RichText::new(concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"))).color(QUIET));
        let hint = "Opens the page with all versions in your browser. By itself nothing ever looks for one.";
        if ui.button("Look for a newer version…").on_hover_text(hint).clicked() {
            ui.ctx().open_url(OpenUrl::new_tab(concat!(env!("CARGO_PKG_REPOSITORY"), "/releases")));
        }
        let hint = "Opens the page for it in your browser, and shows the log of crashes if there is one. Nothing is sent by itself.";
        if ui.button("Report a problem…").on_hover_text(hint).clicked() {
            acts.push(Act::Report);
        }
    });
    if new != core.settings {
        acts.push(Act::Apply(Box::new(new)));
    }
}

/// Why 10 bits don't get to the screen from a window, where that is so.
pub fn narrow(ui: &mut Ui, core: &Core) {
    // Nobody sets that on a Mac, which says 8 of screens that take 10.
    if cfg!(windows)
        && let Some(bits) = core.display.bits.filter(|&bits| bits < 10)
    {
        ui.label(format!("The graphics card sends this screen {bits} bits a colour. If the screen takes 10, that is set in the card's own control panel."));
    }
    if let Some(why) = &core.narrow {
        ui.label(RichText::new(why).color(QUIET));
    }
}

/// Windows' own switch that lets 10 bits through from windows, where there is
/// one and HDR doesn't do so already.
pub fn manage(ui: &mut Ui, core: &Core, acts: &mut Vec<Act>) {
    if !core.display.manageable || matches!(core.display.managed, Managed::Hdr { .. }) {
        return;
    }
    let mut on = core.display.managed == Managed::Yes;
    if ui.checkbox(&mut on, "10 bits in windows too").changed() {
        acts.push(Act::Manage(on));
    }
    ui.label(RichText::new("Windows lets only 8 bits through from a window, even a maximized one. This turns on its \u{201c}Automatically manage colour for apps\u{201d} for this screen, which goes for every app. Programs that match colours themselves may then show no more than sRGB.").color(QUIET));
}

/// Which formats open with lightcheck, and the way to change that. Those that
/// somebody has picked an app for, Windows lets only them change, in its own
/// settings.
fn opens_pictures(ui: &mut Ui, standing: &Standing, acts: &mut Vec<Act>) {
    let Standing { all, left, taken } = standing;
    ui.add_space(4.0);
    ui.label(match all - left.len() {
        0 => "Pictures open with other apps.".into(),
        ours if ours == *all => "Pictures open with lightcheck.".into(),
        ours => format!("{ours} of {all} formats open with lightcheck."),
    });
    let theirs = cfg!(windows) && !left.is_empty();
    if *taken && theirs {
        const MOST: usize = 30;
        let more = left.len().saturating_sub(MOST);
        let names = left[..left.len() - more].join(" ");
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        ui.label(
            RichText::new(format!(
                "Windows lets only you change the app for {names}{more}."
            ))
            .color(QUIET),
        );
    }
    ui.horizontal_wrapped(|ui| {
        if !taken && !left.is_empty() {
            let hint = "Makes lightcheck the app for every picture format, but for those that programs for editing keep their work in, like PSD, XCF and SVG. You can undo it here.";
            if ui.button("Open pictures with lightcheck").on_hover_text(hint).clicked() {
                acts.push(Act::OpenPictures(true));
            }
        }
        #[cfg(windows)]
        if (*taken && theirs || !taken && left.len() < *all)
            && ui.button("Windows' settings…").clicked()
        {
            crate::files::choose_as_default();
        }
        if *taken && ui.button("Undo").clicked() {
            acts.push(Act::OpenPictures(false));
        }
    });
}

pub fn title(ui: &mut Ui, text: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(text).size(16.0).strong());
}

pub fn pick<T: PartialEq + Copy>(ui: &mut Ui, name: &str, value: &mut T, all: &[(T, &str)]) {
    ui.label(name);
    ui.horizontal_wrapped(|ui| {
        for (one, text) in all {
            ui.selectable_value(value, *one, *text);
        }
    });
}

/// A colour space out of the built-in ones, or an ICC profile.
pub fn space(ui: &mut Ui, id: &str, name: &str, value: &mut Space, automatic: &str) {
    ui.label(name);
    let text = match &*value {
        Space::Automatic => automatic.to_string(),
        Space::Named(named) => named.name().into(),
        Space::File(path) => path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
    };
    ComboBox::from_id_salt(id)
        .selected_text(text)
        .truncate()
        .width(ui.available_width())
        .height(300.0)
        .show_ui(ui, |ui| {
            if !automatic.is_empty() {
                ui.selectable_value(value, Space::Automatic, automatic);
            }
            for named in Named::ALL {
                ui.selectable_value(value, Space::Named(named), named.name());
            }
            if ui
                .selectable_label(matches!(value, Space::File(_)), "An ICC profile…")
                .clicked()
                && let Some(file) = rfd::FileDialog::new()
                    .add_filter("ICC profiles", &["icc", "icm", "ICC", "ICM"])
                    .pick_file()
            {
                *value = Space::File(file);
            }
        });
}
