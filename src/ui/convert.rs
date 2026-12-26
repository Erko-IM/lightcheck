//! Converting the picture on the screen, or all in its folder.

use super::settings::{pick, space, title};
use super::{QUIET, State};
use crate::app::{Act, Core};
use crate::convert::Batch;
use crate::files;
use crate::settings::Space;
use crate::write::sheet::{fitted, own_space, raw_space};
use crate::write::{Colors, Depth, KINDS, Keep, Kind, Loss, Plan, find};
use egui::{ComboBox, DragValue, ProgressBar, RichText, ScrollArea, Slider, Ui, vec2};

pub fn show(ui: &mut Ui, core: &mut Core, acts: &mut Vec<Act>) {
    let mut new = core.settings.clone();
    ScrollArea::vertical().show(ui, |ui| {
        ui.set_width(ui.available_width());
        title(ui, "Convert");
        core.ui.all &= core.files.len() > 1;
        if core.files.len() > 1 {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut core.ui.all, false, "Current image");
                ui.selectable_value(
                    &mut core.ui.all,
                    true,
                    format!("All {}", core.files.len()),
                );
            });
        }
        let page = core
            .shown
            .as_ref()
            .map(|s| (s.key.page + 1, s.picture.pages));
        let gain = core.shown.as_ref().is_some_and(|s| s.picture.gain.is_some());
        let some = match page {
            _ if core.ui.all => {
                "Of a file with several pages, the first, and of a phone's HDR photo the normal image."
                    .into()
            }
            Some((page, pages)) if pages > 1 => format!("Page {page} of its {pages}."),
            _ if gain => "The normal image. Its HDR part is left behind.".into(),
            _ => String::new(),
        };
        if !some.is_empty() {
            ui.label(RichText::new(some).color(QUIET));
        }
        let count = core.jobs().len();
        let made = core.files.len().saturating_sub(count);
        if core.ui.all && made > 0 {
            let text = match made {
                1 => "1 that lightcheck just made from another is left out.".into(),
                _ => format!("{made} that lightcheck just made from others are left out."),
            };
            ui.label(RichText::new(text).color(QUIET));
        }
        plan(ui, &mut new.convert, core);

        ui.label("Save");
        ui.horizontal(|ui| {
            if ui
                .selectable_label(new.convert_to.is_none(), "Next to the original")
                .clicked()
            {
                new.convert_to = None;
            }
            let name = new
                .convert_to
                .as_ref()
                .map(|to| to.file_name().unwrap_or(to.as_os_str()).to_string_lossy());
            let text = name.map_or("In a folder…".into(), |name| format!("In {name}"));
            if ui
                .selectable_label(new.convert_to.is_some(), text)
                .clicked()
                && let Some(folder) = rfd::FileDialog::new().pick_folder()
            {
                new.convert_to = Some(folder);
            }
        });

        ui.add_space(10.0);
        match &core.batch {
            Some(batch) if !batch.over() => running(ui, batch, acts),
            over => {
                let ready = core.shown.is_some() || core.ui.all;
                let text = match count {
                    _ if !core.ui.all => "Convert".into(),
                    1 => "Convert 1 image".into(),
                    _ => format!("Convert {count} images"),
                };
                let button = egui::Button::new(RichText::new(text).size(15.0));
                let wide = vec2(ui.available_width(), 34.0);
                if ui
                    .add_enabled_ui(ready, |ui| ui.add_sized(wide, button))
                    .inner
                    .clicked()
                {
                    acts.push(Act::StartConverting);
                }
                if let Some(batch) = over {
                    result(ui, batch, acts);
                }
            }
        }
    });
    if new != core.settings {
        acts.push(Act::Apply(Box::new(new)));
    }
}

/// What a format is called, and what the names of its files end in.
fn called(kind: &Kind) -> String {
    format!("{} (.{})", kind.name, kind.end)
}

fn plan(ui: &mut Ui, plan: &mut Plan, core: &Core) {
    let kind = find(&plan.format).unwrap_or(&KINDS[0]);
    ui.label("To");
    ComboBox::from_id_salt("format")
        .selected_text(called(kind))
        .width(ui.available_width())
        .height(420.0)
        .show_ui(ui, |ui| {
            for kind in KINDS {
                ui.selectable_value(&mut plan.format, kind.id.into(), called(kind));
            }
        });
    if kind.loss == Loss::Either {
        ui.checkbox(&mut plan.lossless, "Every pixel exact, in a larger file");
    }
    if kind.loses(plan) {
        ui.label("Quality");
        ui.spacing_mut().slider_width = ui.available_width() - 60.0;
        ui.add(Slider::new(&mut plan.quality, 1..=100));
    }
    if kind.depths.len() > 1 {
        ui.label("Bits per colour");
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut plan.depth, None, "As the image has");
            for &depth in kind.depths {
                let text = if depth == Depth::Float {
                    "Float".into()
                } else {
                    depth.bits().to_string()
                };
                ui.selectable_value(&mut plan.depth, Some(depth), text);
            }
        });
    }
    match kind.colors {
        Colors::Any | Colors::Hdr => {
            let own = own(core, plan, kind);
            space(ui, "into", "Colour space", &mut plan.space, &own);
            if core.ui.all && plan.space == Space::Automatic {
                let raw = raw_space(plan, kind);
                let text = format!("Raw files have none and go into {raw}.");
                ui.label(RichText::new(text).color(QUIET));
            }
        }
        Colors::Srgb => {
            ui.label(RichText::new("In sRGB, as this format can't say otherwise.").color(QUIET));
        }
        Colors::Light => {
            let text = if kind.id == "hdr" {
                "As light in sRGB's colours, with room above white."
            } else {
                "As light, with room above white."
            };
            ui.label(RichText::new(text).color(QUIET));
        }
    }

    ui.label("Size");
    ui.horizontal(|ui| {
        if ui
            .selectable_label(plan.longest.is_none(), "Full")
            .clicked()
        {
            plan.longest = None;
        }
        if ui
            .selectable_label(plan.longest.is_some(), "At most")
            .clicked()
        {
            plan.longest = plan.longest.or(Some(3000));
        }
        if let Some(longest) = &mut plan.longest {
            ui.add(
                DragValue::new(longest)
                    .range(16..=100_000)
                    .speed(10.0)
                    .suffix(" pixels long"),
            );
        }
    });
    if let Some(shown) = core
        .shown
        .as_ref()
        .filter(|_| plan.longest.is_some() && !core.ui.all)
    {
        let [w, h] = fitted(shown.upright(), plan.longest);
        ui.label(RichText::new(format!("{w} x {h}")).color(QUIET));
    }
    if kind.id == "ico" {
        ui.label(RichText::new("In an icon's sizes, 256 x 256 at most.").color(QUIET));
    }

    if !kind.details {
        ui.label("Photo details");
        ui.label(RichText::new("None: this format is written without them.").color(QUIET));
        return;
    }
    pick(
        ui,
        "Photo details",
        &mut plan.keep,
        &[
            (Keep::Everything, "Keep"),
            (Keep::AllButPlace, "Without the place"),
            (Keep::Nothing, "None"),
        ],
    );
}

/// A picture's own colour space by the name of what is written: not all have
/// one that a file can hold. It is known once the picture itself is there, and
/// not only one to look at until then.
fn own(core: &Core, plan: &Plan, kind: &Kind) -> String {
    let shown = core.shown.as_ref().map(|shown| &shown.picture);
    match shown.filter(|picture| picture.real.is_none()) {
        _ if core.ui.all => "Each image's own".into(),
        Some(picture) => format!("Current image: {}", own_space(picture, plan, kind)),
        None => "Current image".into(),
    }
}

fn running(ui: &mut Ui, batch: &Batch, acts: &mut Vec<Act>) {
    let (count, total) = (batch.done().count(), batch.total());
    if total > 1 {
        ui.add(ProgressBar::new(count as f32 / total as f32).text(format!("{count} of {total}")));
    } else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Converting");
        });
    }
    if batch.stopped() {
        ui.label(RichText::new("Stopping").color(QUIET));
    } else if ui.button("Stop").clicked() {
        acts.push(Act::StopConverting);
    }
}

fn result(ui: &mut Ui, batch: &Batch, acts: &mut Vec<Act>) {
    let done = batch.done();
    ui.add_space(6.0);
    match &done.made[..] {
        [] => {}
        [(_, one)] => {
            let size = std::fs::metadata(one)
                .map_or(String::new(), |m| format!(", {}", State::size(m.len())));
            ui.label(format!(
                "Saved as {}{size}",
                one.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        many => {
            ui.label(format!("{} saved", many.len()));
        }
    }
    if let (left @ 1.., Some(kind)) = (done.left, find(&batch.plan().format)) {
        let format = kind.name;
        ui.label(match left {
            1 => format!("1 is in {format} format already and left as it is"),
            _ => format!("{left} are in {format} format already and left as they are"),
        });
        if kind.loses(batch.plan()) {
            let text = "To have one compressed again, pick \"Current image\".";
            ui.label(RichText::new(text).color(QUIET));
        }
    }
    if let Some((_, last)) = done.made.last()
        && ui.button(format!("Show in {}", files::MANAGER)).clicked()
    {
        acts.push(Act::Reveal(last.clone()));
    }
    if batch.stopped() {
        ui.label(RichText::new("Stopped").color(QUIET));
    }
    // The rest would only make the panel slow.
    const LISTED: usize = 50;
    for (all, what) in [
        (&done.part, "only in part"),
        (&done.failed, "not converted"),
    ] {
        if !all.is_empty() {
            ui.label(format!("{} {what}:", all.len()));
        }
        for (path, why) in all.iter().take(LISTED) {
            ui.label(path.file_name().unwrap_or_default().to_string_lossy());
            ui.label(RichText::new(why).color(QUIET));
        }
        if all.len() > LISTED {
            ui.label(format!("and {} more", all.len() - LISTED));
        }
    }
}
