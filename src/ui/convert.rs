//! Converting the picture on the screen, all in its folder, or some of them.

use super::settings::{pick, space, title};
use super::{QUIET, State, icons, keys};
use crate::app::{Act, Core};
use crate::convert::{Batch, Done};
use crate::files;
use crate::settings::Space;
use crate::write::sheet::{fitted, own_space, raw_space};
use crate::write::{Colors, Depth, KINDS, Keep, Kind, Loss, Plan, find};
use egui::{
    Align, AtomExt, Button, ComboBox, DragValue, FontId, Layout, ProgressBar, Rect, RichText,
    ScrollArea, Slider, TextStyle, Ui, style::ScrollAnimation, vec2,
};
use egui_phosphor::regular as icon;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Which images are converted.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Which {
    #[default]
    Shown,
    All,
    Chosen,
}

/// The list to choose images from.
#[derive(Default)]
pub struct List {
    /// It is there, in place of the rest of the panel.
    pub open: bool,
    chosen: HashSet<PathBuf>,
    /// The one ticked or unticked last, from where shift goes on.
    last: Option<PathBuf>,
    /// The image shown when the list was last drawn.
    shown: Option<PathBuf>,
}

impl List {
    pub fn has(&self, file: &Path) -> bool {
        self.chosen.contains(file)
    }

    /// Ticks one, or takes its tick away.
    pub fn tick(&mut self, file: &Path) {
        self.set(file, !self.has(file));
        self.last = Some(file.into());
    }

    fn set(&mut self, file: &Path, on: bool) {
        if on {
            self.chosen.insert(file.into());
        } else {
            self.chosen.remove(file);
        }
    }

    /// Does with one, and all from the last one to it, what a click does with
    /// one.
    fn tick_up_to(&mut self, files: &[PathBuf], to: usize) {
        let last = self.last.as_ref();
        let from = files.iter().position(|file| Some(file) == last);
        self.tick(&files[to]);
        let (from, on) = (from.unwrap_or(to), self.has(&files[to]));
        for file in &files[from.min(to)..=from.max(to)] {
            self.set(file, on);
        }
    }
}

pub fn show(ui: &mut Ui, core: &mut Core, acts: &mut Vec<Act>) {
    let several = core.files.len() > 1;
    core.ui.list.open &= several;
    if core.ui.list.open {
        return list(ui, core, acts);
    }
    let has = |file: &&PathBuf| core.ui.list.has(file);
    let chosen = core.files.iter().filter(has).count();
    if !several || core.ui.which == Which::Chosen && chosen == 0 {
        core.ui.which = Which::Shown;
    }
    let mut new = core.settings.clone();
    ScrollArea::vertical().show(ui, |ui| {
        ui.set_width(ui.available_width());
        title(ui, "Convert");
        if several {
            ui.horizontal_wrapped(|ui| {
                let which = &mut core.ui.which;
                ui.selectable_value(which, Which::Shown, "Current image");
                ui.selectable_value(which, Which::All, format!("All {}", core.files.len()));
                let text = match chosen {
                    0 => "Select…".into(),
                    _ => format!("{chosen} selected…"),
                };
                if ui
                    .selectable_label(*which == Which::Chosen, text)
                    .clicked()
                {
                    *which = Which::Chosen;
                    core.ui.list.open = true;
                }
            });
        }
        let one = core.ui.which == Which::Shown;
        let page = core
            .shown
            .as_ref()
            .map(|s| (s.key.page + 1, s.picture.pages));
        let gain = core.shown.as_ref().is_some_and(|s| s.picture.gain.is_some());
        let some = match page {
            _ if !one => {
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
        if core.ui.which == Which::All && made > 0 {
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
                let ready = core.shown.is_some() || !one;
                let text = match count {
                    _ if one => "Convert".into(),
                    1 => "Convert 1 image".into(),
                    _ => format!("Convert {count} images"),
                };
                let button = Button::new(RichText::new(text).size(15.0));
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

/// All in the folder, to tick those to convert. A click on one shows it as well.
fn list(ui: &mut Ui, core: &mut Core, acts: &mut Vec<Act>) {
    title(ui, "Select images");
    let (files, list) = (&core.files, &mut core.ui.list);
    let end = |file: &Path| {
        file.extension()
            .map(|end| end.to_string_lossy().into_owned())
    };
    let kind = |file: &Path| end(file).map(|end| end.to_lowercase());
    // How many there are of each, and how many of them have a tick.
    let mut kinds: BTreeMap<_, [usize; 2]> = BTreeMap::new();
    for file in files {
        let [all, ticked] = kinds.entry(kind(file)).or_default();
        *all += 1;
        *ticked += usize::from(list.has(file));
    }
    ui.horizontal_wrapped(|ui| {
        for (text, on) in [("All", true), ("None", false)] {
            if ui.button(text).clicked() {
                files.iter().for_each(|file| list.set(file, on));
            }
        }
        for (one, [all, ticked]) in kinds.iter().filter(|_| kinds.len() > 1) {
            let text = match one {
                Some(end) => format!(".{end} ({all})"),
                None => format!("No extension ({all})"),
            };
            let on = ticked < all;
            if ui.add(Button::new(text).selected(!on)).clicked() {
                let same = files.iter().filter(|file| kind(file) == *one);
                same.for_each(|file| list.set(file, on));
            }
        }
    });

    const DONE: f32 = 34.0;
    let shown = files.get(core.index);
    let goes = list.shown.as_ref() != shown;
    list.shown = shown.cloned();
    ui.spacing_mut().item_spacing.y = 2.0;
    let text = ui.text_style_height(&TextStyle::Button);
    let high = text + 2.0 * ui.spacing().button_padding.y;
    ScrollArea::vertical()
        .auto_shrink(false)
        .max_height(ui.available_height() - DONE - 10.0)
        .show_rows(ui, high, files.len(), |ui, rows| {
            if goes {
                // The next one comes in at the edge, and one from afar is seen
                // with those around it.
                let near = rows.start <= core.index + 1 && core.index <= rows.end;
                let place = (!near).then_some(Align::Center);
                let to = core.index as f32 - rows.start as f32;
                let to = ui.max_rect().top() + to * (high + ui.spacing().item_spacing.y);
                let row = Rect::from_x_y_ranges(ui.max_rect().x_range(), to..=to + high);
                ui.scroll_to_rect_animation(row, place, ScrollAnimation::none());
            }
            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                for i in rows {
                    let file = &files[i];
                    let sign = if list.has(file) {
                        icon::CHECK_SQUARE
                    } else {
                        icon::SQUARE
                    };
                    let sign = RichText::new(sign).font(FontId::new(text, icons()));
                    let name = file.file_stem().unwrap_or_default().to_string_lossy();
                    let name = RichText::new(name).atom_shrink(true);
                    let row = Button::selectable(i == core.index, (sign, name)).truncate();
                    let end = end(file).map_or(String::new(), |end| format!(".{end}"));
                    let full = file.file_name().unwrap_or_default().to_string_lossy();
                    if ui.add(row.shortcut_text(end)).on_hover_text(full).clicked() {
                        if ui.input(|input| input.modifiers.shift) {
                            list.tick_up_to(files, i);
                        } else {
                            list.tick(file);
                        }
                        // The one shown stays at its page.
                        if i != core.index {
                            acts.push(Act::Go(i as isize - core.index as isize));
                        }
                    }
                }
            });
        });

    ui.add_space(8.0);
    let text = match files.iter().filter(|file| list.has(file)).count() {
        0 => "Done".into(),
        chosen => format!("Done, {chosen} selected"),
    };
    let wide = vec2(ui.available_width(), DONE);
    let done = Button::new(RichText::new(text).size(15.0));
    if ui.add_sized(wide, done).clicked() {
        list.open = false;
    }
}

/// What a format is called, and what the names of its files end in.
fn called(kind: &Kind) -> String {
    format!("{} (.{})", kind.name, kind.end)
}

fn plan(ui: &mut Ui, plan: &mut Plan, core: &Core) {
    let one = core.ui.which == Which::Shown;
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
            if !one && plan.space == Space::Automatic {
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
        .filter(|_| plan.longest.is_some() && one)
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

/// An image's own colour space by the name of what is written: not all have one
/// that a file can hold. It is known once the image itself is there, and not only
/// one to look at until then.
fn own(core: &Core, plan: &Plan, kind: &Kind) -> String {
    let shown = core.shown.as_ref().map(|shown| &shown.picture);
    match shown.filter(|picture| picture.real.is_none()) {
        _ if core.ui.which != Which::Shown => "Each image's own".into(),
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

/// What came of a batch, in a line.
pub fn outcome(done: &Done) -> String {
    let all = [
        (done.made.len(), "saved"),
        (done.left, "in that format already"),
        (done.part.len(), "only in part"),
        (done.failed.len(), "not converted"),
    ];
    let some = all.into_iter().filter(|(count, _)| *count > 0);
    let some: Vec<String> = some.map(|(n, what)| format!("{n} {what}")).collect();
    match &some[..] {
        [] => "Nothing was converted".into(),
        some if done.part.is_empty() && done.failed.is_empty() => {
            format!("Converting is over: {}", some.join(", "))
        }
        some => format!(
            "Converting is over: {}. The panel says why  ({})",
            some.join(", "),
            keys::of(&Act::Convert)
        ),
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
            let text = "To have them compressed again, select them.";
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_went_wrong_is_not_left_out() {
        let file = |name: &str| (PathBuf::from(name), PathBuf::from(name));
        let mut done = Done {
            made: vec![file("1.png"), file("2.png")],
            left: 1,
            ..Done::default()
        };
        let all = "Converting is over: 2 saved, 1 in that format already";
        assert_eq!(outcome(&done), all);
        done.failed = vec![("3.png".into(), "no".into())];
        let all = format!("{all}, 1 not converted. The panel says why  (E)");
        assert_eq!(outcome(&done), all);
        assert_eq!(outcome(&Done::default()), "Nothing was converted");
    }

    #[test]
    fn with_shift_all_in_between_get_what_the_one_clicked_gets() {
        let files: Vec<PathBuf> = (0..6).map(|i| i.to_string().into()).collect();
        let mut list = List::default();
        let ticks = |list: &List| -> String {
            let sign = |file: &PathBuf| if list.has(file) { 'x' } else { '.' };
            files.iter().map(sign).collect()
        };
        list.tick_up_to(&files, 1);
        assert_eq!(ticks(&list), ".x....");
        list.tick_up_to(&files, 4);
        assert_eq!(ticks(&list), ".xxxx.");
        list.tick(&files[3]);
        assert_eq!(ticks(&list), ".xx.x.");
        list.tick_up_to(&files, 1);
        assert_eq!(ticks(&list), "....x.");
        // The last one is no longer in the folder.
        list.last = Some("9".into());
        list.tick_up_to(&files, 5);
        assert_eq!(ticks(&list), "....xx");
    }
}
