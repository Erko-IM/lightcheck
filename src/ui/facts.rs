//! About the photo, and about how its colours get to the screen.

use super::{EDGE, FLOATING, QUIET, State};
use crate::app::Core;
use crate::color::{ASSUMED, Said};
use crate::display::Managed;
use crate::exif;
use crate::files;
use crate::picture::{Full, Picture, Sample};
use crate::settings::Space;
use crate::view::Frame as Room;
use egui::{Context, Frame, Grid, Id, Margin, RichText, Stroke, Ui, vec2};
use wgpu::TextureFormat;

pub fn show(context: &Context, core: &Core, frame: Room, room: egui::Rect) {
    // Next to what is open at the side, a narrow window has less for it, or none.
    let wide = (room.width() - 56.0).min(340.0);
    if wide < 160.0 {
        return;
    }
    let area = egui::Area::new(Id::unique("facts"))
        .fixed_pos(room.left_top() + vec2(14.0, 14.0))
        .interactable(true);
    area.show(context, |ui| {
        let panel = Frame::new()
            .fill(FLOATING)
            .stroke(Stroke::new(1.0, EDGE))
            .corner_radius(12)
            .inner_margin(Margin::same(14));
        panel.show(ui, |ui| {
            ui.set_max_width(wide);
            Grid::new("facts")
                .num_columns(2)
                .max_col_width(wide - 70.0)
                .spacing(vec2(12.0, 5.0))
                .show(ui, |ui| rows(ui, core, frame));
        });
    });
}

fn rows(ui: &mut Ui, core: &Core, frame: Room) {
    let Some(shown) = &core.shown else { return };
    let picture = &shown.picture;
    let mut row = |name: &str, value: String| {
        ui.label(RichText::new(name).color(QUIET));
        ui.label(value);
        ui.end_row();
    };
    row(
        "Name",
        shown
            .key
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
    );
    let [w, h] = shown.upright();
    row("Size", format!("{w} x {h}, {:.1} MP", (w * h) as f64 / 1e6));
    let kind = if picture.float {
        "bits, floating point"
    } else {
        "bits"
    };
    row(
        "Format",
        format!("{}, {} {kind}", picture.format, picture.bits),
    );
    if let Some((at, length)) = core.loader.stamp(&shown.key) {
        let at = files::local(at).map(|at| format!(", modified {at}"));
        row("File", State::size(length) + &at.unwrap_or_default());
    }
    row("Colours", colours(picture));
    if picture.gain.is_some() {
        let here = if core.past_white { "" } else { "not " };
        row("HDR", format!("In a gain map, {here}shown here"));
    }
    if let Some(why) = &shown.only {
        row(
            "Preview",
            format!("Only the one kept in the file. The picture itself is {why}"),
        );
    }
    if picture.short {
        row(
            "Missing",
            "Part of it, as the file is damaged or ends early".into(),
        );
    }
    if picture.cut {
        let count = picture.frames();
        row(
            "Missing",
            format!("All frames after the first {count}, as more don't fit in memory"),
        );
    }
    if picture.pages > 1 {
        row(
            "Page",
            format!("{} of {}", shown.key.page + 1, picture.pages),
        );
    }
    let facts = &picture.facts;
    let exposure: Vec<&str> = [&facts.exposure, &facts.aperture, &facts.iso, &facts.focal]
        .into_iter()
        .flatten()
        .map(|s| s.as_str())
        .collect();
    for (name, value) in [
        ("Camera", facts.camera.clone()),
        ("Lens", facts.lens.clone()),
        (
            "Exposure",
            (!exposure.is_empty()).then(|| exposure.join("  ")),
        ),
        ("Taken", facts.taken.clone()),
        (
            "Place",
            facts.place.map(|[lat, lon]| format!("{lat:.5}, {lon:.5}")),
        ),
        ("By", facts.author.clone()),
        ("Rights", facts.copyright.clone()),
    ] {
        if let Some(value) = value {
            row(name, value);
        }
    }
    if let Some(value) = under_pointer(core, frame) {
        row("Pixel", value);
    }
    row("Screen", screen(core));
}

/// The colour space, and how it is known where no profile says it.
fn colours(picture: &Picture) -> String {
    let told = || picture.exif.as_deref().and_then(exif::space);
    let name = picture.source.name.clone();
    let how = match picture.source.said {
        // Ink has a name of its own, which says that there is no profile.
        Said::Nothing(space) if name != space.name() => "",
        Said::Nothing(space) if told() == Some(space) => ", by its Exif",
        Said::Nothing(_) => ASSUMED,
        _ => "",
    };
    name + how
}

/// The file's own values under the pointer.
fn under_pointer(core: &Core, frame: Room) -> Option<String> {
    let shown = core.shown.as_ref()?;
    let place = core.place(frame)?.of(shown.picture.size);
    let [x, y] = place.stored_pixel(core.pointer)?;
    let picture = &shown.picture;
    match picture.full() {
        Full::Coded(coded, _) => {
            let raw = coded.raw(x, y, 1);
            let value = |c: usize| match coded.sample {
                Sample::U8 => raw[c].into(),
                Sample::U16 => u16::from_le_bytes([raw[c * 2], raw[c * 2 + 1]]),
                Sample::U16Swapped => u16::from_be_bytes([raw[c * 2], raw[c * 2 + 1]]),
            };
            let values: Vec<String> = (0..coded.channels.min(4))
                .map(|c| value(c).to_string())
                .collect();
            Some(values.join("  "))
        }
        Full::Light(_) => {
            let mut light = [[0f32; 4]];
            picture.row(x, y, &mut light);
            Some(
                light[0][..3]
                    .iter()
                    .map(|v| format!("{v:.4}"))
                    .collect::<Vec<_>>()
                    .join("  "),
            )
        }
    }
}

/// How the colours get to the screen, in a line or two.
pub fn screen(core: &Core) -> String {
    let display = &core.display;
    let name = display.name.as_deref().unwrap_or("This screen");
    let Some(route) = &core.route else {
        return name.into();
    };
    if route.system {
        let system = if cfg!(target_os = "macos") {
            "macOS"
        } else if cfg!(windows) {
            "Windows"
        } else {
            "the desktop"
        };
        let hdr = if core.past_white || matches!(display.managed, Managed::Hdr { .. }) {
            ", HDR"
        } else {
            ""
        };
        return format!("{name}{hdr}, 16 bits, colours matched by {system}");
    }
    let profile = match &core.settings.screen {
        Space::Automatic if display.unknown() => {
            match display.nearest().filter(|_| display.own().is_some()) {
                Some(space) => format!("what it says it shows, about {}", space.name()),
                None => "sRGB, as it has no profile".into(),
            }
        }
        Space::Automatic => match &display.title {
            Some(title) => format!("its profile, {title}"),
            None => "its profile".into(),
        },
        Space::Named(space) => space.name().into(),
        Space::File(path) => path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
    };
    let bits = if route.format == TextureFormat::Rgb10a2Unorm {
        10
    } else {
        8
    };
    let way = if core.canvas { " through OpenGL" } else { "" };
    format!("{name}, {bits} bits{way}, colours matched to {profile}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Named, Source};
    use crate::exif::{Block, Value};
    use crate::picture::{About, Level};

    #[test]
    fn a_space_is_told_from_one_that_is_only_assumed() {
        let told = |number| {
            let photo = Block(vec![(0xa001, Value::short(number))]);
            Some(Block(vec![(0x8769, Value::Block(photo))]).file())
        };
        let adobe = || Source::assumed(Named::AdobeRgb);
        let ink = Source {
            name: "CMYK without a profile".into(),
            ..Source::assumed(Named::Srgb)
        };
        for (source, exif, want) in [
            (Source::named(Named::Srgb), None, "sRGB"),
            (Source::named(Named::Srgb), told(1), "sRGB"),
            (adobe(), told(2), "Adobe RGB, by its Exif"),
            (adobe(), None, "Adobe RGB, assumed, as the file doesn't say"),
            (ink.clone(), None, "CMYK without a profile"),
            (ink, told(1), "CMYK without a profile"),
        ] {
            let light = vec![Default::default()];
            let full = Full::Light(Level {
                size: [1, 1],
                light,
            });
            let about = About {
                exif,
                ..About::default()
            };
            assert_eq!(colours(&Picture::new([1, 1], source, full, about)), want);
        }
    }
}
