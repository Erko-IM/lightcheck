//! What floats over the picture: buttons that go away when the pointer
//! rests, and a side with the settings, converting a photo, or the list of
//! all keys.
//!
//! All of it is grey, but for a thin line around the picture. A coloured
//! button next to a photo changes how the photo's colours look.

mod convert;
mod facts;
pub mod keys;
mod settings;

use crate::app::{Act, Core};
use crate::default_app::Standing;
use crate::files;
use crate::settings::Space;
use crate::view::{Frame as Room, Zoom};
use convert::List;
pub use convert::{Which, outcome};
use egui::epaint::text::{FallbackRequest, FontInsert, FontProvider};
use egui::{
    Align, Align2, Color32, Context, CornerRadius, FontFamily, FontId, Frame, Id, Layout, Margin,
    RichText, Sense, Stroke, TextStyle, Ui, vec2,
};
use egui_phosphor::regular as icon;
use egui_system_font_provider::SystemFontProvider;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use winit::keyboard::{Key, NamedKey};

/// Points across, for whichever side is open.
const SIDE: f32 = 320.0;
/// The pointer resting this long, the buttons go.
const REST: Duration = Duration::from_millis(1800);

const PANEL: Color32 = Color32::from_rgb(30, 30, 30);
const FLOATING: Color32 = Color32::from_rgba_premultiplied(26, 26, 26, 235);
const EDGE: Color32 = Color32::from_rgb(58, 58, 58);
const TEXT: Color32 = Color32::from_rgb(225, 225, 225);
const QUIET: Color32 = Color32::from_rgb(150, 150, 150);
/// Pale yellow, which neither a dark picture nor what is behind it has.
pub const LINE: Color32 = Color32::from_rgb(240, 228, 160);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Settings,
    Convert,
    Keys,
}

pub struct State {
    pub side: Option<Side>,
    pub dragging: bool,
    pub which: Which,
    pub list: List,
    /// Where the menu is, while there is one, in points.
    pub menu: Option<egui::Pos2>,
    /// The apps to choose from, which are then in the menu instead.
    #[cfg(target_os = "macos")]
    pub apps: Option<Vec<(String, PathBuf)>>,
    /// The finger that opened the menu by resting is still down.
    pub rests: bool,
    /// Which formats open with lightcheck, once asked for.
    pub standing: Option<Standing>,
    moved: Instant,
    message: Option<(String, Instant)>,
}

impl Default for State {
    fn default() -> State {
        State {
            side: None,
            dragging: false,
            which: Which::default(),
            list: List::default(),
            menu: None,
            #[cfg(target_os = "macos")]
            apps: None,
            rests: false,
            standing: None,
            moved: Instant::now(),
            message: None,
        }
    }
}

impl State {
    pub fn say(&mut self, message: String) {
        self.message = Some((message, Instant::now()));
    }

    #[cfg(test)]
    pub fn said(&self) -> Option<&str> {
        self.message.as_ref().map(|(text, _)| text.as_str())
    }

    /// Takes back what no longer holds.
    pub fn unsay(&mut self, these: &[&str]) {
        self.message
            .take_if(|(message, _)| these.contains(&message.as_str()));
    }

    /// The list first, and then what is at the side.
    pub fn close(&mut self) {
        if !std::mem::take(&mut self.list.open) {
            self.side = None;
        }
    }

    /// Space ticks the picture shown, and doesn't go on to the next one.
    pub fn chooses(&self) -> bool {
        self.side == Some(Side::Convert) && self.list.open
    }

    pub fn toggle(&mut self, side: Side) {
        self.list.open = false;
        self.side = if self.side == Some(side) {
            None
        } else {
            Some(side)
        };
    }

    /// With all there is to do in it, even where the apps were just now.
    pub fn open_menu(&mut self, at: egui::Pos2) {
        self.menu = Some(at);
        #[cfg(target_os = "macos")]
        (self.apps = None);
    }

    pub fn moved(&mut self) {
        self.moved = Instant::now();
    }

    /// The pointer went out of the window.
    pub fn left(&mut self) {
        self.moved = Instant::now().checked_sub(REST).unwrap_or(self.moved);
    }

    pub fn side_width(&self) -> f32 {
        if self.side.is_some() { SIDE } else { 0.0 }
    }

    /// Bytes, for people.
    pub fn size(bytes: u64) -> String {
        match bytes {
            0..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
            1_000_000..10_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
            _ => format!("{:.0} MB", bytes as f64 / 1e6),
        }
    }
}

pub fn space_name(space: &Space) -> String {
    match space {
        Space::Automatic => String::new(),
        Space::Named(named) => named.name().into(),
        Space::File(path) => path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
    }
}

fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// The system's own font for its windows, egui's where there is none, and for
/// a name in a script neither has, whatever font the system would take.
fn fonts(context: &Context) {
    let mut fonts = egui::FontDefinitions::default();
    let own = if cfg!(target_os = "macos") {
        "/System/Library/Fonts/SFNS.ttf"
    } else {
        r"C:\Windows\Fonts\segoeui.ttf"
    };
    if let Ok(font) = std::fs::read(own) {
        fonts
            .font_data
            .insert("system".into(), Arc::new(egui::FontData::from_owned(font)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "system".into());
    }
    fonts.font_data.insert(
        "icons".into(),
        Arc::new(egui_phosphor::Variant::Regular.font_data()),
    );
    fonts.families.insert(icons(), vec!["icons".into()]);
    context.set_fonts(fonts);
    context.add_font_provider(Arc::new(Others(OnceLock::new())));
}

/// Listing a system's fonts takes long, so only the first character that
/// needs it does.
struct Others(OnceLock<SystemFontProvider>);

impl FontProvider for Others {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        self.0
            .get_or_init(SystemFontProvider::new)
            .font_for(request)
    }
}

pub fn style(context: &Context) {
    fonts(context);
    // Control and plus is for the picture. egui would make all of its own
    // things larger with it.
    context.options_mut(|options| options.zoom_with_keyboard = false);
    context.set_theme(egui::Theme::Dark);
    context.all_styles_mut(|style| {
        let visuals = &mut style.visuals;
        visuals.panel_fill = PANEL;
        visuals.window_fill = PANEL;
        visuals.window_stroke = Stroke::new(1.0, EDGE);
        visuals.override_text_color = Some(TEXT);
        visuals.selection.bg_fill = Color32::from_rgb(96, 96, 96);
        visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.hyperlink_color = TEXT;
        for widget in [
            &mut visuals.widgets.noninteractive,
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            widget.corner_radius = CornerRadius::same(6);
        }
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(8.0, 4.0);
    });
}

/// How wide and high the picture with all the letters may get.
pub const LETTERS: usize = 8192;

/// What the panels of a window of this scale are laid out by, with the letters
/// drawn that most of them are made of, which any thread can do.
pub fn ready(scale: f32) -> (Context, egui::TexturesDelta) {
    let context = Context::default();
    style(&context);
    let mut input = egui::RawInput {
        max_texture_side: Some(LETTERS),
        ..Default::default()
    };
    let window = input.viewports.entry(egui::ViewportId::ROOT).or_default();
    window.native_pixels_per_point = Some(scale);
    let output = context.run_ui(input, |ui| {
        let letters: String = (' '..='~').collect();
        let body = egui::TextStyle::Body.resolve(ui.style());
        let painter = ui.painter();
        let _ = painter.layout_no_wrap(letters, body, TEXT);
        let icon = FontId::new(18.0, icons());
        let _ = painter.layout_no_wrap(icon::GEAR_SIX.into(), icon, TEXT);
    });
    (context, output.textures_delta)
}

/// Whether a key is for what has the focus in the panels, or for a list that is
/// open there, and not for the picture and the window.
pub fn takes(context: &Context, key: &Key) -> bool {
    context.text_edit_focused()
        || match key {
            // Tab gives a button the focus, and then these two press it.
            Key::Named(NamedKey::Space | NamedKey::Enter) => context.egui_wants_keyboard_input(),
            // It closes the list, and no more than that.
            Key::Named(NamedKey::Escape) => egui::Popup::is_any_open(context),
            _ => false,
        }
}

pub fn show(ui: &mut Ui, core: &mut Core, frame: Room, acts: &mut Vec<Act>) {
    let context = ui.ctx().clone();
    if let Some(side) = core.ui.side {
        let panel = egui::Panel::right("side")
            .resizable(false)
            .exact_size(SIDE)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::same(16)));
        panel.show(ui, |ui| {
            let corner = ui.max_rect().right_top();
            match side {
                Side::Settings => settings::show(ui, core, acts),
                Side::Convert => convert::show(ui, core, acts),
                Side::Keys => keys::show(ui, core),
            }
            let place = egui::Rect::from_center_size(corner + vec2(-9.0, 21.0), vec2(34.0, 34.0));
            let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(place));
            if button(
                &mut corner,
                icon::X,
                false,
                &keys::with("Close", &Act::Close),
            ) {
                core.ui.close();
            }
        });
    }
    let scale = context.pixels_per_point();
    let room = egui::Rect::from_min_size(
        egui::pos2(frame.x as f32 / scale, frame.y as f32 / scale),
        vec2(frame.w as f32 / scale, frame.h as f32 / scale),
    );

    if core.pattern.is_some() {
        return pattern(&context, core, room, acts);
    }
    if let Some(place) = core.place(frame) {
        // Not over what is open at the side.
        outline(&ui.painter_at(room), place.edges(), scale);
    } else {
        nothing(&context, core, room, acts);
    }
    if core.settings.info && core.shown.is_some() {
        facts::show(&context, core, frame, room);
    }

    // The buttons are there while the pointer moves, or is on them.
    let rested = core.ui.moved.elapsed();
    let over = context.is_pointer_over_egui();
    let wanted =
        !core.ui.dragging && (!core.settings.fade || over || rested < REST || core.shown.is_none());
    let there = context.animate_bool_with_time(Id::unique("buttons"), wanted, 0.12);
    if there > 0.0 && !core.files.is_empty() {
        buttons(&context, core, frame, room, there, acts);
    }
    // With nothing to see they stay, and there is nothing to wait for.
    if wanted && core.settings.fade && !over && rested < REST {
        context.request_repaint_after(REST - rested + Duration::from_millis(10));
    }
    if core.ui.dragging {
        context.set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if core.full_screen && !wanted && !over {
        context.set_cursor_icon(egui::CursorIcon::None);
    }
    menu(&context, core, acts);
    message(&context, core, frame, room);
}

/// The four sides of a line that shows where the picture ends, right beside it
/// and on none of its pixels. All are in the screen's.
pub fn sides(edges: [f64; 4], scale: f32) -> [[f32; 4]; 4] {
    let [left, top, right, bottom] = edges.map(|v| v.round() as f32);
    // One of a single pixel gets lost on a screen with small ones.
    let wide = scale.round().max(2.0);
    [
        [left - wide, top - wide, right + wide, top],
        [left - wide, bottom, right + wide, bottom + wide],
        [left - wide, top, left, bottom],
        [right, top, right + wide, bottom],
    ]
}

fn outline(painter: &egui::Painter, edges: [f64; 4], scale: f32) {
    // Not as rectangles, whose sides egui softens into what is next to them.
    let mut line = egui::Mesh::default();
    for [x, y, to_x, to_y] in sides(edges, scale) {
        let [from, to] = [[x, y], [to_x, to_y]].map(|at| egui::Pos2::from(at) / scale);
        line.add_colored_rect(egui::Rect::from_min_max(from, to), LINE);
    }
    painter.add(line);
}

/// What there is to do with the file, where the picture was clicked.
fn menu(context: &Context, core: &mut Core, acts: &mut Vec<Act>) {
    let Some(at) = core.ui.menu else {
        #[cfg(target_os = "macos")]
        (core.ui.apps = None);
        return;
    };
    let shown = core.shown.as_ref();
    let seen = core.seen().map(|key| key.path.clone());
    let reveal = format!("Show in {}", files::MANAGER);
    let all = [
        ("Open…", Some(Act::Open)),
        ("Copy", shown.map(|_| Act::Copy)),
        ("Convert…", shown.map(|_| Act::Convert)),
        ("Open with…", seen.clone().map(Act::OpenWith)),
        (&reveal, seen.clone().map(Act::Reveal)),
        (files::TO_TRASH, seen.as_ref().map(|_| Act::Trash)),
        ("Settings…", Some(Act::Settings)),
    ];
    let all = all.into_iter();
    let all: Vec<_> = all
        .filter_map(|(text, act)| Some((text.to_string(), act?)))
        .collect();
    #[cfg(target_os = "macos")]
    let all = match (&core.ui.apps, seen) {
        (Some(apps), Some(file)) => {
            let other = ("Other…".into(), Act::OpenIn(file.clone(), None));
            let apps = apps.iter().map(|(name, app)| {
                let act = Act::OpenIn(file.clone(), Some(app.clone()));
                (name.clone(), act)
            });
            apps.chain([other]).collect()
        }
        _ => all,
    };
    // Away from the edges, so that a corner of it is at the pointer, and not
    // an entry that a second click would then hit.
    let middle = context.content_rect().center();
    let side = |past: bool| if past { Align::Max } else { Align::Min };
    let pivot = Align2([side(at.x > middle.x), side(at.y > middle.y)]);
    let area = egui::Area::new(Id::unique("menu"))
        .pivot(pivot)
        .fixed_pos(at)
        .order(egui::Order::Foreground);
    let menu = area.show(context, |ui| {
        Frame::menu(ui.style()).show(ui, |ui| {
            ui.set_width(220.0);
            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    #[cfg(target_os = "macos")]
                    if core.ui.apps.is_some() {
                        ui.add_enabled(false, egui::Button::selectable(false, "Open with"));
                    }
                    for (text, act) in all {
                        let entry = egui::Button::selectable(false, text).truncate();
                        let entry = ui.add(entry.shortcut_text(keys::of(&act)));
                        // The second click of two would be on what the first
                        // one has put there.
                        if entry.clicked() && !entry.double_clicked() {
                            let stays =
                                cfg!(target_os = "macos") && matches!(act, Act::OpenWith(_));
                            acts.push(act);
                            core.ui.menu = core.ui.menu.filter(|_| stays);
                        }
                    }
                });
            });
        });
    });
    // The click that opens it may be over before it is there: a tap is. And
    // lifting the finger that opened it is a click for egui.
    let layer = menu.response.layer_id;
    let there = context.memory(|memory| memory.areas().visible_last_frame(&layer));
    let rests = core.ui.rests;
    core.ui.rests &= context.input(|i| i.pointer.any_down());
    if there && !rests && menu.response.clicked_elsewhere() {
        core.ui.menu = None;
    }
}

/// A button that is an icon, and says what it does, with its key, on pointing
/// at it.
fn button(ui: &mut Ui, text: &str, on: bool, hint: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
    let fill = if on {
        Color32::from_gray(74)
    } else if response.is_pointer_button_down_on() {
        Color32::from_gray(66)
    } else if response.hovered() {
        Color32::from_gray(52)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(18.0, icons()),
        TEXT,
    );
    response.on_hover_text(hint).clicked()
}

/// One whose act has a key, and is called there what it is in the list of them.
fn asks(ui: &mut Ui, text: &str, on: bool, act: Act, acts: &mut Vec<Act>) {
    if button(ui, text, on, &keys::hint(&act)) {
        acts.push(act);
    }
}

fn gap(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 34.0), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range().shrink(8.0),
        Stroke::new(1.0, EDGE),
    );
}

fn buttons(
    context: &Context,
    core: &Core,
    frame: Room,
    room: egui::Rect,
    there: f32,
    acts: &mut Vec<Act>,
) {
    // Where the window is narrow, those give way that a key or the wheel does
    // as well.
    let mut left = room.width() - 210.0;
    if left < 0.0 {
        return;
    }
    let mut fits = |wide: f32| {
        let fits = left >= wide;
        left -= if fits { wide } else { 0.0 };
        fits
    };
    // Room for the longest there will be, or the arrows would move about.
    let count = core.files.len();
    let longest = format!("{count} / {count}").replace(|c: char| c.is_ascii_digit(), "0");
    let font = TextStyle::Body.resolve(&context.global_style());
    let longest = context.fonts_mut(|fonts| fonts.layout_no_wrap(longest, font, QUIET).size().x);
    let counts = (longest.ceil() + 8.0).max(64.0);
    let browses = count > 1 && fits(86.0 + counts);
    let page = core
        .shown
        .as_ref()
        .map(|s| (s.key.page + 1, s.picture.pages));
    let page = page.filter(|&(_, pages)| pages > 1 && fits(190.0));
    let zooms = fits(140.0);
    let bar = egui::Area::new(Id::unique("bar"))
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(room.center_bottom() - vec2(0.0, 18.0))
        .constrain(false)
        .order(egui::Order::Foreground);
    bar.show(context, |ui| {
        ui.set_opacity(there);
        let panel = Frame::new()
            .fill(FLOATING)
            .stroke(Stroke::new(1.0, EDGE))
            .corner_radius(14)
            .inner_margin(Margin::symmetric(8, 5));
        panel.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if browses {
                    asks(ui, icon::CARET_LEFT, false, Act::Go(-1), acts);
                    ui.allocate_ui_with_layout(
                        vec2(counts, 34.0),
                        Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            let text = format!("{} / {count}", core.index + 1);
                            ui.label(RichText::new(text).color(QUIET));
                        },
                    );
                    asks(ui, icon::CARET_RIGHT, false, Act::Go(1), acts);
                    gap(ui);
                }
                if let Some((page, pages)) = page {
                    asks(ui, icon::CARET_UP, false, Act::Page(-1), acts);
                    ui.allocate_ui_with_layout(
                        vec2(104.0, 34.0),
                        Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            ui.label(RichText::new(format!("Page {page} / {pages}")).color(QUIET));
                        },
                    );
                    asks(ui, icon::CARET_DOWN, false, Act::Page(1), acts);
                    gap(ui);
                }
                if zooms {
                    asks(ui, icon::MINUS, false, Act::ZoomOut, acts);
                    let percent = core.place(frame).map_or(100.0, |place| place.scale * 100.0);
                    let text = if percent < 10.0 {
                        format!("{percent:.1}%")
                    } else {
                        format!("{percent:.0}%")
                    };
                    let label = egui::Button::new(RichText::new(text))
                        .frame(false)
                        .min_size(vec2(52.0, 34.0));
                    let act = if core.view.zoom == Zoom::Fit {
                        Act::FullSize
                    } else {
                        Act::Fit
                    };
                    let hint = keys::hint(&act);
                    if ui.add(label).on_hover_text(hint).clicked() {
                        acts.push(act);
                    }
                    asks(ui, icon::PLUS, false, Act::ZoomIn, acts);
                    gap(ui);
                }
                let turns = [true, false].map(|clockwise| Act::Rotate { clockwise });
                let hint = turns.each_ref().map(keys::hint).join("\n");
                if button(ui, icon::ARROW_CLOCKWISE, false, &hint) {
                    acts.extend(turns.into_iter().next());
                }
                asks(ui, icon::INFO, core.settings.info, Act::Info, acts);
                let open = |side| core.ui.side == Some(side);
                asks(ui, icon::EXPORT, open(Side::Convert), Act::Convert, acts);
                gap(ui);
                asks(
                    ui,
                    icon::GEAR_SIX,
                    open(Side::Settings),
                    Act::Settings,
                    acts,
                );
                if !core.full_screen {
                    asks(ui, icon::CORNERS_OUT, false, Act::FullScreen, acts);
                } else if button(
                    ui,
                    icon::CORNERS_IN,
                    false,
                    &keys::with("Back to a window", &Act::FullScreen),
                ) {
                    acts.push(Act::FullScreen);
                }
            });
        });
    });
}

/// What the test for 10 bits shows, and what to make of it.
fn pattern(context: &Context, core: &Core, room: egui::Rect, acts: &mut Vec<Act>) {
    let area = egui::Area::new(Id::unique("pattern"))
        .pivot(Align2::CENTER_BOTTOM)
        .constrain_to(room)
        .fixed_pos(room.center_bottom() - vec2(0.0, 18.0));
    area.show(context, |ui| {
        let panel = Frame::new().fill(FLOATING).stroke(Stroke::new(1.0, EDGE)).corner_radius(12).inner_margin(Margin::same(14));
        panel.show(ui, |ui| {
            ui.set_max_width((room.width() - 30.0).min(460.0));
            ui.label("Each colour has two ramps. The upper one has the steps 8 bits give, the lower one those of 10.");
            ui.label("If the steps in the lower one are finer, a quarter as wide and hard to see, 10 bits reach your eyes. If both have the same steps, something on the way cuts them to 8.");
            ui.label("Photos come out smoother than either with \"Smooth gradients\" on in the settings.");
            ui.label(RichText::new(facts::screen(core)).color(QUIET));
            if core.display.manageable {
                settings::manage(ui, core, acts);
            } else if !core.full_screen {
                settings::narrow(ui, core);
            }
            ui.horizontal(|ui| {
                if ui.button("Close").clicked() {
                    acts.push(Act::Pattern);
                }
                if ui.button(if core.full_screen { "Back to a window" } else { "Full screen" }).clicked() {
                    acts.push(Act::FullScreen);
                }
            });
        });
    });
}

/// Without a picture: what to do about it.
fn nothing(context: &Context, core: &Core, room: egui::Rect, acts: &mut Vec<Act>) {
    let area = egui::Area::new(Id::unique("nothing"))
        .pivot(Align2::CENTER_CENTER)
        .constrain_to(room)
        .fixed_pos(room.center())
        // What is said of a picture that can't be read lets a swipe through.
        .interactable(core.asked.is_none());
    area.show(context, |ui| {
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.set_width(room.width().min(420.0));
            if let Some((key, why)) = &core.failed {
                let name = key.path.file_name().unwrap_or_default().to_string_lossy();
                ui.label(RichText::new(name).size(17.0));
                ui.label(RichText::new(why).color(QUIET));
            } else if core.asked.is_none() {
                ui.label(
                    RichText::new(icon::IMAGE)
                        .font(FontId::new(56.0, icons()))
                        .color(EDGE),
                );
                let text = if core.drops {
                    "Drop a picture or a folder here"
                } else {
                    "No picture is open"
                };
                ui.label(RichText::new(text).size(17.0));
                ui.add_space(6.0);
                // As wide as each other, so that the gap is in the middle.
                const EACH: f32 = 90.0;
                let both = vec2(
                    EACH * 2.0 + ui.spacing().item_spacing.x,
                    ui.spacing().interact_size.y,
                );
                let mut buttons = |ui: &mut Ui| {
                    for (text, act) in [("Open…", Act::Open), ("Settings…", Act::Settings)] {
                        let button = egui::Button::new(text).min_size(vec2(EACH, 0.0));
                        if ui.add(button).clicked() {
                            acts.push(act);
                        }
                    }
                };
                // Next to a panel a small window has room for one only.
                if ui.available_width() < both.x {
                    buttons(ui);
                } else {
                    let beside = Layout::left_to_right(Align::Center);
                    ui.allocate_ui_with_layout(both, beside, buttons);
                }
                let standing = core.ui.standing.as_ref();
                if standing.is_some_and(|s| !s.taken && !s.left.is_empty())
                    && ui.button("Open pictures with lightcheck").clicked()
                {
                    acts.push(Act::OpenPictures(true));
                }
            }
        });
    });
}

/// What there is to say, and which picture is still being read.
fn message(context: &Context, core: &mut Core, frame: Room, room: egui::Rect) {
    // Most pictures are there before this could be read.
    const SOON: Duration = Duration::from_millis(250);
    let again = |left: Duration| context.request_repaint_after(left + Duration::from_millis(10));
    // A long one takes longer to read.
    let stays = |text: &str| Duration::from_millis((text.len() as u64 * 60).max(4000));
    let over = |(text, since): &mut (String, Instant)| since.elapsed() > stays(text);
    core.ui.message.take_if(over);
    if let Some((text, since)) = &core.ui.message {
        again(stays(text).saturating_sub(since.elapsed()));
    }
    let mut awaited = core.awaited(frame);
    if awaited.is_some() && core.since.elapsed() < SOON {
        again(SOON.saturating_sub(core.since.elapsed()));
        awaited = None;
    }
    if awaited.is_none() && core.ui.message.is_none() {
        return;
    }
    egui::Area::new(Id::unique("message"))
        .pivot(Align2::CENTER_TOP)
        .constrain_to(room)
        .fixed_pos(room.center_top() + vec2(0.0, 18.0))
        .interactable(false)
        .show(context, |ui| {
            let panel = Frame::new()
                .fill(FLOATING)
                .corner_radius(10)
                .inner_margin(Margin::symmetric(14, 9));
            panel.show(ui, |ui| {
                ui.set_max_width(room.width() - 60.0);
                if let Some(key) = awaited {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        let name = key.path.file_name().unwrap_or_default().to_string_lossy();
                        ui.add(egui::Label::new(name).truncate());
                    });
                }
                if let Some((text, _)) = &core.ui.message {
                    ui.label(text);
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect, Shape};
    use std::path::PathBuf;

    fn find(shape: &Shape, text: &str) -> Option<Rect> {
        match shape {
            Shape::Vec(all) => all.iter().find_map(|shape| find(shape, text)),
            Shape::Text(said) if said.galley.text() == text => Some(shape.visual_bounding_rect()),
            _ => None,
        }
    }

    /// What comes of a click on this text, which has to be there, with room
    /// for a button around it.
    fn press(core: &mut Core, size: [u32; 2], text: &str) -> Vec<Act> {
        let [wide, high] = size.map(|side| side as f32);
        let room = Rect::from_min_size(Pos2::ZERO, vec2(wide - core.ui.side_width(), high));
        let (there, acts) = click(core, size, text);
        assert!(room.contains_rect(there.expand2(vec2(8.0, 4.0))), "{there}");
        acts
    }

    /// Clicks on this text, and gives where it is and what comes of it.
    fn click(core: &mut Core, size: [u32; 2], text: &str) -> (Rect, Vec<Act>) {
        let context = Context::default();
        style(&context);
        let frame = core.frame(size, 1.0);
        let [wide, high] = size.map(|side| side as f32);
        let mut acts = Vec::new();
        let mut pass = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(wide, high))),
                events,
                ..Default::default()
            };
            let mut output = context.run_ui(input, |ui| show(ui, core, frame, &mut acts));
            output.textures_delta.clear();
            let mut shapes = output.shapes.iter();
            shapes.find_map(|clipped| find(&clipped.shape, text))
        };
        // The first few find out how large everything is.
        let there = (0..4).filter_map(|_| pass(Vec::new())).last();
        let there = there.expect(text);
        let at = there.center();
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        pass(vec![Event::PointerMoved(at)]);
        pass(vec![button(true)]);
        pass(vec![button(false)]);
        (there, acts)
    }

    #[test]
    fn what_takes_long_is_named_and_what_failed_before_it_is_not() {
        let mut core = Core::new(Settings::default(), || {});
        let context = Context::default();
        style(&context);
        // Whether a text is there, and the sign that turns, the only line here
        // with bends in it.
        let drawn = |core: &mut Core, text: &str| {
            let frame = core.frame([900, 700], 1.0);
            let pass = |_| {
                let mut output = context.run_ui(RawInput::default(), |ui| {
                    show(ui, core, frame, &mut Vec::new())
                });
                output.textures_delta.clear();
                let has = |has: &dyn Fn(&Shape) -> bool| {
                    output.shapes.iter().any(|clipped| has(&clipped.shape))
                };
                (
                    has(&|shape| find(shape, text).is_some()),
                    has(&|shape| matches!(shape, Shape::Path(_))),
                )
            };
            (0..4).map(pass).last().unwrap()
        };
        let seen = |core: &mut Core, text: &str| drawn(core, text).0;
        core.files = ["1.jpg", "2.jpg"].map(PathBuf::from).to_vec();
        core.go_to(0, 0);
        // These files aren't there, which the loader may have found already.
        core.failed = None;
        // A busy machine draws this for longer than people wait.
        let hour = Duration::from_secs(3600);
        core.since += hour;
        assert_eq!(drawn(&mut core, "1.jpg"), (false, false));
        let long = Duration::from_secs(1);
        core.since -= hour + long;
        assert_eq!(drawn(&mut core, "1.jpg"), (true, true));
        // As its folder being listed does.
        core.go_to(0, 0);
        assert!(core.since.elapsed() >= long);

        core.failed = core.asked.clone().map(|key| (key, "Not a picture".into()));
        assert!(seen(&mut core, "Not a picture"));
        assert_eq!(core.awaited(core.frame([900, 700], 1.0)), None);
        core.go(1);
        assert!(!seen(&mut core, "Not a picture"));
        core.failed = None;
        core.since -= long;
        core.ui.say("Copied".into());
        assert!(seen(&mut core, "2.jpg") && seen(&mut core, "Copied"));
    }

    #[test]
    fn a_swipe_gets_through_what_is_said_of_a_picture_that_cannot_be_read() {
        let mut core = Core::new(Settings::default(), || {});
        let context = Context::default();
        style(&context);
        let frame = core.frame([900, 700], 1.0);
        let whole = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let over = |core: &mut Core, text: &str| {
            let pass = |_| {
                let input = RawInput {
                    screen_rect: Some(whole),
                    ..Default::default()
                };
                let mut output = context.run_ui(input, |ui| show(ui, core, frame, &mut Vec::new()));
                output.textures_delta.clear();
                let mut shapes = output.shapes.iter();
                shapes.find_map(|clipped| find(&clipped.shape, text))
            };
            let there = (0..4).filter_map(pass).last().expect(text);
            let layer = context.layer_id_at(there.center());
            layer.is_some_and(|layer| layer.order != egui::Order::Background)
        };
        assert!(over(&mut core, "Open…"));
        core.files = vec!["1.jpg".into()];
        core.go_to(0, 0);
        core.failed = core.asked.clone().map(|key| (key, "Not a picture".into()));
        assert!(!over(&mut core, "Not a picture"));
    }

    #[test]
    fn a_menu_stays_when_the_finger_that_opened_it_is_lifted() {
        let mut core = Core::new(Settings::default(), || {});
        let context = Context::default();
        style(&context);
        let size = [900, 700];
        let frame = core.frame(size, 1.0);
        let pass = |core: &mut Core, events: Vec<Event>| {
            let whole = vec2(size[0] as f32, size[1] as f32);
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, whole)),
                events,
                ..Default::default()
            };
            let mut output = context.run_ui(input, |ui| show(ui, core, frame, &mut Vec::new()));
            output.textures_delta.clear();
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for at in [[100.0, 90.0], [601.3, 400.7], [899.0, 3.0], [2.0, 698.6]] {
            let at = Pos2::from(at);
            pass(&mut core, vec![Event::PointerMoved(at), button(at, true)]);
            (core.ui.menu, core.ui.rests) = (Some(at), true);
            pass(&mut core, Vec::new());
            pass(&mut core, vec![button(at, false), Event::PointerGone]);
            pass(&mut core, Vec::new());
            assert_eq!(core.ui.menu, Some(at));
            // A tap elsewhere closes it.
            let away = Pos2::new(450.0, 350.0);
            pass(
                &mut core,
                vec![Event::PointerMoved(away), button(away, true)],
            );
            pass(&mut core, vec![button(away, false), Event::PointerGone]);
            pass(&mut core, Vec::new());
            assert_eq!(core.ui.menu, None, "opened at {at}");
        }
    }

    #[test]
    fn a_folder_that_is_shut_is_said_once_and_to_the_arrow_keys() {
        let mut core = Core::new(Settings::default(), || {});
        let mut said = |act: &dyn Fn(&mut Core)| {
            act(&mut core);
            core.ui.message.take().map(|(text, _)| text)
        };
        let picture = |name: &str| std::path::Path::new("/a/shut").join(name);
        let why = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let text = crate::folder::closed("/a/shut".as_ref(), &why);
        said(&|core| core.files = vec![picture("1.jpg")]);
        assert_eq!(said(&|core| core.go(1)), None);
        let list = |core: &mut Core| core.shut(&picture("1.jpg"), &why);
        assert_eq!(said(&list), Some(text.clone()));
        assert_eq!(said(&list), None);
        assert_eq!(said(&|core| core.go(1)), Some(text));
        said(&|core| core.files.push(picture("2.jpg")));
        assert_eq!(said(&|core| core.go(1)), None);
    }

    #[test]
    fn the_settings_are_a_click_away_without_a_picture() {
        const SIZE: [u32; 2] = [900, 700];
        let mut core = Core::new(Settings::default(), || {});
        for side in [None, Some(Side::Settings)] {
            core.ui.side = side;
            for size in [SIZE, [480, 360]] {
                assert_eq!(press(&mut core, size, "Open…"), [Act::Open]);
                assert_eq!(press(&mut core, size, "Settings…"), [Act::Settings]);
            }
        }
        let (_, acts) = click(&mut core, [900, 1500], &keys::hint(&Act::Keys));
        assert_eq!(acts, [Act::Keys]);
        core.ui.menu = Some(Pos2::new(20.0, 20.0));
        core.asked = Some(crate::loader::Key {
            path: "one.jpg".into(),
            page: 0,
        });
        assert_eq!(press(&mut core, SIZE, "Settings…"), [Act::Settings]);
        assert_eq!(core.ui.menu, None);
        core.ui.side = Some(Side::Settings);
        let whole = [900, 1400];
        let (_, acts) = click(&mut core, whole, "Report a problem…");
        assert_eq!(acts, [Act::Report]);
    }

    #[test]
    fn images_to_convert_are_chosen_from_a_list() {
        const SIZE: [u32; 2] = [900, 700];
        let mut core = Core::new(Settings::default(), || {});
        let files = ["one.tif", "two.TIF", "three.jpg", "four.tif"];
        core.files = files.map(PathBuf::from).to_vec();
        core.index = 1;
        core.ui.side = Some(Side::Convert);
        let jobs = |core: &Core| -> Vec<PathBuf> {
            let jobs = core.jobs().into_iter();
            jobs.map(|job| job.from).collect()
        };
        click(&mut core, SIZE, "JPEG (.jpg)");
        click(&mut core, SIZE, "Select…");
        assert!(core.ui.list.open && core.ui.which == Which::Chosen);
        // One that is clicked is shown as well.
        for (name, by) in [("three", 1), ("one", -1), ("three", 1)] {
            assert_eq!(click(&mut core, SIZE, name).1, [Act::Go(by)]);
        }
        for _ in 0..2 {
            assert_eq!(click(&mut core, SIZE, "two").1, []);
        }
        assert_eq!(jobs(&core), [PathBuf::from("one.tif")]);
        // Those of a kind get a tick, all of them, and then none.
        click(&mut core, SIZE, ".tif (3)");
        assert_eq!(
            jobs(&core),
            ["one.tif", "two.TIF", "four.tif"].map(PathBuf::from)
        );
        click(&mut core, SIZE, "Done, 3 selected");
        assert!(!core.ui.list.open);
        click(&mut core, SIZE, "Convert 3 images");
        click(&mut core, SIZE, "3 selected…");
        click(&mut core, SIZE, ".tif (3)");
        assert!(jobs(&core).is_empty());
        click(&mut core, SIZE, "All");
        assert_eq!(jobs(&core).len(), 4);
        click(&mut core, SIZE, "None");
        // Without any, it is the one shown again.
        click(&mut core, SIZE, "Done");
        click(&mut core, SIZE, "Select…");
        core.ui.close();
        click(&mut core, SIZE, "Convert");
        assert_eq!(core.ui.which, Which::Shown);
    }

    #[test]
    fn a_list_that_is_open_has_the_escape_key_for_itself() {
        let mut core = Core::new(Settings::default(), || {});
        core.ui.side = Some(Side::Convert);
        let context = Context::default();
        style(&context);
        let frame = core.frame([900, 700], 1.0);
        let mut pass = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut output =
                context.run_ui(input, |ui| show(ui, &mut core, frame, &mut Vec::new()));
            output.textures_delta.clear();
            let mut shapes = output.shapes.iter();
            shapes.find_map(|clipped| find(&clipped.shape, "JPEG (.jpg)"))
        };
        let escape = Key::Named(NamedKey::Escape);
        let there = (0..4).filter_map(|_| pass(Vec::new())).last().unwrap();
        assert!(!takes(&context, &escape));
        pass(vec![Event::PointerMoved(there.center())]);
        for pressed in [true, false] {
            pass(vec![Event::PointerButton {
                pos: there.center(),
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        pass(Vec::new());
        assert!(takes(&context, &escape));
        assert!(!takes(&context, &Key::Named(NamedKey::ArrowRight)));
        pass(vec![Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        pass(Vec::new());
        assert!(!takes(&context, &escape));
    }

    #[test]
    fn however_many_pictures_there_are_their_count_is_in_one_line() {
        let mut core = Core::new(Settings::default(), || {});
        for count in [9, 1500, 34_567] {
            core.files = (0..count).map(|i| format!("{i}.tif").into()).collect();
            core.index = count - 1;
            let text = format!("{count} / {count}");
            // Between the two arrows, in the narrowest that has room for them.
            for size in [[900, 700], [470, 360]] {
                let (there, _) = click(&mut core, size, &text);
                assert!(there.height() < 20.0, "{text}: {there}");
            }
        }
    }

    #[test]
    fn about_the_photo_is_beside_what_is_open_at_the_side() {
        let mut core = Core::new(Settings::default(), || {});
        core.files = ["1.tif", "2.tif", "3.tif"].map(PathBuf::from).to_vec();
        core.settings.info = true;
        core.show_blank("The one with the scratch, scanned again, and once more.tif");
        for size in [[640, 480], [480, 480], [360, 480]] {
            core.ui.side = Some(Side::Convert);
            for (text, which) in [("All 3", Which::All), ("Current image", Which::Shown)] {
                click(&mut core, size, text);
                assert_eq!(core.ui.which, which, "{size:?}");
            }
            core.ui.side = None;
            click(&mut core, size, "TIFF, 8 bits");
        }
    }

    #[test]
    fn the_list_of_images_has_the_one_shown_in_sight() {
        let mut core = Core::new(Settings::default(), || {});
        core.files = (0..3000).map(|i| format!("{i}.tif").into()).collect();
        core.ui.side = Some(Side::Convert);
        core.ui.list.open = true;
        for shown in [0, 2999, 1500, 1501, 7] {
            core.index = shown;
            let (row, _) = click(&mut core, [900, 700], &shown.to_string());
            let (done, _) = {
                core.ui.list.tick(core.files[shown].clone().as_ref());
                let there = click(&mut core, [900, 700], "Done");
                core.ui.list.open = true;
                there
            };
            assert!(
                row.top() > 80.0 && row.bottom() < done.top(),
                "{shown}: {row}"
            );
        }
    }

    /// With nothing to see, as at the start or where a picture can't be read,
    /// the buttons stay. Drawing them again and again would keep the processor
    /// and the graphics card busy for as long as the window is open.
    #[test]
    fn a_window_that_nothing_happens_in_comes_to_rest() {
        let mut core = Core::new(Settings::default(), || {});
        let rests = |core: &mut Core| {
            let context = Context::default();
            style(&context);
            let frame = core.frame([900, 700], 1.0);
            core.ui.moved = Instant::now().checked_sub(REST * 2).unwrap();
            let pass = |_| {
                let mut output = context.run_ui(RawInput::default(), |ui| {
                    show(ui, core, frame, &mut Vec::new());
                });
                output.textures_delta.clear();
                // For what fades in to be there.
                std::thread::sleep(Duration::from_millis(20));
                let all = output.viewport_output.values();
                all.map(|view| view.repaint_delay).min().unwrap()
            };
            (0..20).map(pass).last().unwrap()
        };
        assert_eq!(rests(&mut core), Duration::MAX, "without a file");
        core.files = vec!["1.jpg".into()];
        core.go_to(0, 0);
        core.failed = core.asked.clone().map(|key| (key, "Not a picture".into()));
        assert_eq!(
            rests(&mut core),
            Duration::MAX,
            "with one that can't be read"
        );
    }

    #[test]
    fn the_line_around_a_picture_is_beside_it_and_on_whole_pixels() {
        for (scale, wide) in [(1.0, 2.0), (1.5, 2.0), (2.0, 2.0), (3.0, 3.0)] {
            // A picture's sides end anywhere, and it fills pixels by halves.
            let edges = [215.0, 10.0, 424.6, 300.4];
            let context = Context::default();
            let mut output = context.run_ui(RawInput::default(), |ui| {
                outline(ui.painter(), edges, scale);
            });
            output.textures_delta.clear();
            let line = output.shapes.into_iter().find_map(|clipped| {
                let Shape::Mesh(mesh) = clipped.shape else {
                    return None;
                };
                Some(mesh)
            });
            let line = line.expect("a line");
            let sides = line.vertices.chunks(4).map(|corners| {
                let mut side = Rect::NOTHING;
                for corner in corners {
                    side.extend_with(corner.pos * scale);
                }
                side
            });
            let [left, top, right, bottom] = [215.0, 10.0, 425.0, 300.0];
            let at = |x, y, to_x, to_y| Rect::from_min_max(Pos2::new(x, y), Pos2::new(to_x, to_y));
            let want = [
                at(left - wide, top - wide, right + wide, top),
                at(left - wide, bottom, right + wide, bottom + wide),
                at(left - wide, top, left, bottom),
                at(right, top, right + wide, bottom),
            ];
            assert_eq!(sides.len(), want.len());
            for (side, want) in sides.zip(want) {
                let near = |a: Pos2, b: Pos2| a.distance(b) < 0.01;
                assert!(
                    near(side.min, want.min) && near(side.max, want.max),
                    "{scale}: {side} {want}"
                );
            }
        }
    }

    #[test]
    fn nothing_is_cut_off_at_the_side_of_the_settings() {
        let mut core = Core::new(Settings::default(), || {});
        core.display.bits = Some(8);
        core.narrow = Some("Only 8 bits get through from a window here.".into());
        core.ui.standing = Some(Standing {
            all: 113,
            left: vec![".jpg".into(), ".png".into()],
            taken: true,
        });
        let long = "The one with the scratch, scanned again, and once more ".repeat(3);
        let file = |i| PathBuf::from(format!("{long}{i}.tiff"));
        core.files = (0..1234).map(file).collect();
        core.files.push("four.jpg".into());
        for file in &core.files {
            core.ui.list.tick(file);
        }
        core.ui.which = Which::Chosen;
        let frame = core.frame([900, 700], 1.0);
        for (side, list) in [
            (Side::Settings, false),
            (Side::Convert, false),
            (Side::Convert, true),
            (Side::Keys, false),
        ] {
            let context = Context::default();
            style(&context);
            core.ui.side = Some(side);
            core.ui.list.open = list;
            let pass = |_| {
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                    ..Default::default()
                };
                let mut output = context.run_ui(input, |ui| {
                    show(ui, &mut core, frame, &mut Vec::new());
                });
                output.textures_delta.clear();
                output.shapes
            };
            for clipped in (0..4).map(pass).last().unwrap() {
                if let Shape::Text(text) = clipped.shape {
                    let right = text.visual_bounding_rect().right();
                    assert!(right <= 900.0, "{side:?}: {}", text.galley.text());
                }
            }
        }
    }

    #[test]
    fn a_right_click_that_is_over_at_once_opens_the_menu() {
        let mut core = Core::new(Settings::default(), || {});
        let context = Context::default();
        style(&context);
        let frame = core.frame([900, 700], 1.0);
        let click = |core: &mut Core, pos: Pos2| {
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Default::default(),
            };
            let click = vec![Event::PointerMoved(pos), button(true), button(false)];
            for events in [click, Vec::new(), Vec::new()] {
                let input = RawInput {
                    events,
                    ..Default::default()
                };
                let mut output = context.run_ui(input, |ui| show(ui, core, frame, &mut Vec::new()));
                output.textures_delta.clear();
            }
        };
        let at = Pos2::new(300.0, 200.0);
        core.ui.menu = Some(at);
        click(&mut core, at);
        assert_eq!(core.ui.menu, Some(at));
        click(&mut core, Pos2::new(700.0, 500.0));
        assert_eq!(core.ui.menu, None);
    }

    /// Nothing is opened on a Mac before an app is chosen from the list that
    /// comes in place of the menu.
    #[test]
    fn another_app_can_have_the_file() {
        const SIZE: [u32; 2] = [900, 700];
        let mut core = Core::new(Settings::default(), || {});
        let file = PathBuf::from("/a/one.jpg");
        core.files = vec![file.clone()];
        let key = crate::loader::Key {
            path: file.clone(),
            page: 0,
        };
        core.failed = Some((key, "no".into()));
        core.ui.menu = Some(Pos2::new(20.0, 20.0));
        let asks = [Act::OpenWith(file.clone())];
        assert_eq!(press(&mut core, SIZE, "Open with…"), asks);
        assert_eq!(core.ui.menu.is_some(), cfg!(target_os = "macos"));
        #[cfg(target_os = "macos")]
        for (text, app) in [("Preview", Some(PathBuf::from("/a.app"))), ("Other…", None)] {
            core.ui.menu = Some(Pos2::new(20.0, 20.0));
            core.ui.apps = Some(vec![("Preview".into(), "/a.app".into())]);
            let opens = [Act::OpenIn(file.clone(), app)];
            assert_eq!(press(&mut core, SIZE, text), opens);
            assert_eq!(core.ui.menu, None);
        }
        // A right click elsewhere has the menu again, and not what is in it.
        #[cfg(target_os = "macos")]
        {
            core.ui.apps = Some(Vec::new());
            core.ui.open_menu(Pos2::new(60.0, 40.0));
            assert_eq!(press(&mut core, SIZE, "Open with…"), asks);
        }
    }
}
