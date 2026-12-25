//! About the photo, and about how its colours get to the screen.

use super::{EDGE, FLOATING, QUIET};
use crate::app::Core;
use crate::display::Managed;
use crate::picture::{Full, Sample};
use crate::settings::Space;
use crate::view::Frame as Room;
use egui::{Context, Frame, Grid, Id, Margin, RichText, Stroke, Ui, vec2};
use wgpu::TextureFormat;

pub fn show(context: &Context, core: &Core, frame: Room, room: egui::Rect) {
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
            ui.set_max_width(340.0);
            Grid::new("facts")
                .num_columns(2)
                .max_col_width(270.0)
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
    row("Colours", picture.source.name.clone());
    if let Some(why) = &shown.only {
        row(
            "Preview",
            format!("Only the one kept in the file. The picture itself is {why}"),
        );
    }
    if picture.short {
        row("Missing", "Part of it, as the file ends early".into());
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
        let hdr = if matches!(display.managed, Managed::Hdr { .. }) {
            ", HDR"
        } else {
            ""
        };
        return format!("{name}{hdr}, 16 bits, colours matched by {system}");
    }
    let profile = match &core.settings.screen {
        Space::Automatic if display.unknown() => "sRGB, as it has no profile".into(),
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
    format!("{name}, {bits} bits, colours matched to {profile}")
}
