//! The app: what is open, what is on the screen, and what each key, click
//! and turn of the wheel does.
//!
//! `Core` knows nothing of windows, so that all of it can also be drawn into
//! memory. `App` puts it in one.

use crate::color::{Kind, Named, Source};
use crate::convert::{Batch, Job, Work};
use crate::default_app::{self, Standing};
use crate::display::{Display, Managed};
use crate::draw::{self, Look};
use crate::files;
use crate::folder;
use crate::gpu::{self, Drawn, Gpu, On, Panels, Route, Wish};
use crate::loader::{self, Key, Loaded, Loader};
use crate::open_with;
use crate::pattern;
use crate::picture::Picture;
#[cfg(windows)]
use crate::quick;
use crate::report;
use crate::settings::{Order, Placed, Settings, Space, Wheel};
use crate::times;
#[cfg(windows)]
use crate::together::{Brought, Pipe};
use crate::touch::{Climb, Does, SWIPE, Tilts, Touches, Turned};
use crate::ui::{self, Which};
use crate::view::{Frame, Place, View, Zoom};
use crate::write::sheet::Sheet;
use crate::write::{self, Depth, Plan};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position};
use winit::event::{
    ElementState, MouseButton, MouseScrollDelta, StartCause, Touch, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key as Pressed, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, Theme, Window, WindowId};

/// What happens away from the window.
pub enum Event {
    Loaded,
    Open(Vec<PathBuf>),
    Found(Found),
    /// The pictures in a folder, listed for this one of them.
    Listed(PathBuf, Order, io::Result<Vec<PathBuf>>),
    /// Which formats open with lightcheck, where that can be told.
    Standing(Option<Standing>),
    /// One more picture is converted, or none will be any more.
    Converted,
    Say(String),
    /// macOS is done with taking the window out of full screen.
    #[cfg(target_os = "macos")]
    Windowed,
    /// Others started together with this one have brought their files.
    #[cfg(windows)]
    Brought,
    /// Windows has taken this finger away from the window.
    #[cfg(windows)]
    Taken(u64),
    /// The screens are not what they were.
    #[cfg(target_os = "macos")]
    Screens,
    /// What the screen is, as Windows has answered this many questions.
    #[cfg(windows)]
    Screen(Display, u64),
}

/// The pictures among all that was to be opened.
pub struct Found {
    files: Vec<PathBuf>,
    /// They are all there is in a folder.
    whole: bool,
    /// Why there are none of a folder's.
    closed: Option<String>,
}

/// What a key, a button or a menu asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Open,
    Go(isize),
    First,
    Last,
    Page(isize),
    Fit,
    FullSize,
    ZoomIn,
    ZoomOut,
    Rotate {
        clockwise: bool,
    },
    FullScreen,
    Preview,
    Warn,
    Pattern,
    /// Whether Windows is to manage colour on this screen.
    Manage(bool),
    Settings,
    /// Makes lightcheck the app that pictures open with, or undoes that.
    OpenPictures(bool),
    Info,
    Convert,
    /// Has the picture shown be one of those to convert, or not any more.
    Choose,
    StartConverting,
    StopConverting,
    Copy,
    Keys,
    Reveal(PathBuf),
    /// Asks which app is to have this file.
    OpenWith(PathBuf),
    /// This app, or one picked from all there are.
    #[cfg(target_os = "macos")]
    OpenIn(PathBuf, Option<PathBuf>),
    Trash,
    Apply(Box<Settings>),
    Report,
    Close,
    Leave,
    /// Only a Mac has a key for it that isn't the desktop's own.
    #[cfg(target_os = "macos")]
    Minimize,
}

/// The first look at a picture, and what it was drawn for.
#[cfg(windows)]
struct Sketch {
    id: u64,
    inside: ([u32; 2], f64),
    place: Place,
    display: Display,
    pixels: Vec<quick::Pixel>,
}

/// One that is being drawn, for as long as there is somebody to look at it.
#[cfg(windows)]
struct Sketching {
    done: mpsc::Receiver<Sketch>,
    _wanted: Arc<()>,
}

/// The picture on the screen.
pub struct OnScreen {
    pub key: Key,
    pub picture: Arc<Picture>,
    pub id: u64,
    /// Why the picture itself can't be read, where this is only the small one
    /// its file has for a quick look.
    pub only: Option<String>,
    /// Of a moving picture, which one is on, and since when.
    pub frame: usize,
    since: Instant,
}

const PREVIEW_ONLY: &str =
    "Only the preview kept in this file. The picture itself can't be read, see the info  (I)";
/// Said when a file ends before its picture does, or some of it is no use.
const CUT_SHORT: &str = "Part of this picture is missing, as its file is damaged or ends early";

impl OnScreen {
    fn new(key: Key, picture: Arc<Picture>, id: u64) -> OnScreen {
        OnScreen {
            key,
            picture,
            id,
            only: None,
            frame: 0,
            since: Instant::now(),
        }
    }

    /// A window with it, as the processor draws it. `others` are read at the same
    /// time.
    #[cfg(windows)]
    fn sketched(
        &self,
        place: Place,
        wish: &Wish,
        (size, scale): ([u32; 2], f64),
        others: bool,
    ) -> Option<Vec<quick::Pixel>> {
        let (picture, _) = self.now();
        let size = size.map(|v| v as usize);
        let draws = || {
            let look = gpu::look_at_first(wish, picture)?;
            let pixels = quick::drawn(picture, place.of(picture.size), &look, size)?;
            Some((look, pixels))
        };
        // The threads that everything shares are there already, and free unless
        // there is more to read, be it the rest of what moves.
        let more = others || self.stands_in() || !self.picture.stays.is_zero();
        let (look, mut pixels) = if more {
            draw::hands().install(draws)?
        } else {
            draws()?
        };
        let [r, g, b, _] = egui::Rgba::from(ui::LINE).to_array().map(f64::from);
        for side in ui::sides(place.edges(), scale as f32) {
            quick::fill(&mut pixels, size[0], &look, side, [r, g, b]);
        }
        times::step("the picture drawn by the processor");
        Some(pixels)
    }

    /// Whether this is only one to look at until the real one is there.
    fn stands_in(&self) -> bool {
        self.picture.real.is_some() && self.only.is_none()
    }

    /// How large the picture is as stored, which it is from the start: one to
    /// look at until the real one is there stands in for it.
    pub fn size(&self) -> [usize; 2] {
        match self.picture.real {
            Some(real) if self.stands_in() => real,
            _ => self.picture.size,
        }
    }

    /// The same as it is meant to be seen.
    pub fn upright(&self) -> [usize; 2] {
        self.picture.turn.turned(self.size())
    }

    /// What is to be drawn now, and its number.
    pub fn now(&self) -> (&Picture, u64) {
        (self.picture.frame(self.frame), self.id + self.frame as u64)
    }

    /// Moves a moving picture on to where it is by now. Gives how long until
    /// it moves again.
    fn play(&mut self) -> Option<Duration> {
        if self.picture.frames() == 1 {
            return None;
        }
        loop {
            let stays = self
                .picture
                .frame(self.frame)
                .stays
                .max(Duration::from_millis(5));
            let left = stays.saturating_sub(self.since.elapsed());
            if !left.is_zero() {
                return Some(left);
            }
            self.frame = (self.frame + 1) % self.picture.frames();
            self.since += stays;
            // Out of sight for a while, it goes on from where it was.
            if self.since.elapsed() > stays + Duration::from_secs(1) {
                self.since = Instant::now();
            }
        }
    }
}

pub struct Core {
    pub settings: Settings,
    pub display: Display,
    pub files: Vec<PathBuf>,
    pub index: usize,
    /// The list is all there is in a folder, rather than what was picked.
    pub whole: bool,
    /// What was picked, as far as is known, while more of it may come.
    #[cfg(any(windows, test))]
    picked: Vec<PathBuf>,
    /// The last folder that couldn't be listed, and why.
    closed: Option<(PathBuf, String)>,
    /// Asked for, and there once it has loaded.
    pub asked: Option<Key>,
    /// How many pages the last file seen has, which one that can't be read
    /// among them doesn't say.
    pages: Option<(PathBuf, usize)>,
    pub shown: Option<OnScreen>,
    /// The test for 10 bits, over whatever is open.
    pub pattern: Option<(Picture, [u32; 2])>,
    pub failed: Option<(Key, String)>,
    pub view: View,
    /// Turned by hand, for as long as the app runs.
    quarters: HashMap<PathBuf, u8>,
    /// The files made here, and what each was made from.
    made: HashMap<PathBuf, PathBuf>,
    pub preview: bool,
    pub warn: bool,
    pub full_screen: bool,
    /// Files were asked for that are still being looked for.
    looking: bool,
    /// Files can be dropped on the window, which winit can't take on Wayland.
    pub drops: bool,
    pub route: Option<Route>,
    /// How much of these spaces the screen shows, 0 to 1, if that is known.
    pub covers: Option<[(Named, f64); 3]>,
    pub system_converts: bool,
    /// The window is drawn on a canvas, by OpenGL.
    pub canvas: bool,
    /// Why only 8 bits a colour get through from a window, where it is Windows
    /// that is in the way.
    pub narrow: Option<String>,
    /// Why the graphics driver has none that 10 bits would get through from.
    no_canvas: Option<String>,
    /// The picture is shown brighter than white.
    pub past_white: bool,
    pub problem: Option<String>,
    pub ui: ui::State,
    pub batch: Option<Batch>,
    pub loader: Loader,
    /// When the picture asked for was.
    pub since: Instant,
    /// It has been on the screen, or why there is none.
    drawn: bool,
    /// A key held down goes on through the list.
    rushes: bool,
    /// Where that key has asked to go on to while the picture before wasn't on
    /// the screen yet.
    owed: isize,
    pub pointer: [f64; 2],
    /// The first look, while it is being drawn for a window yet to be made.
    #[cfg(windows)]
    sketch: Option<Sketching>,
    /// The window was just made the one that keys go to, and will hear of it.
    #[cfg(windows)]
    fronted: bool,
}

impl Core {
    pub fn new(settings: Settings, wake: impl Fn() + Send + Sync + 'static) -> Core {
        Core {
            loader: Loader::new(settings.untagged, wake),
            settings,
            display: Display::default(),
            files: Vec::new(),
            index: 0,
            whole: false,
            #[cfg(any(windows, test))]
            picked: Vec::new(),
            closed: None,
            asked: None,
            pages: None,
            drawn: false,
            rushes: false,
            owed: 0,
            shown: None,
            pattern: None,
            failed: None,
            view: View::default(),
            quarters: HashMap::new(),
            made: HashMap::new(),
            preview: false,
            warn: false,
            full_screen: false,
            looking: false,
            drops: true,
            route: None,
            covers: None,
            system_converts: false,
            canvas: false,
            narrow: None,
            no_canvas: None,
            past_white: false,
            problem: None,
            ui: ui::State::default(),
            batch: None,
            since: Instant::now(),
            pointer: [0.0; 2],
            #[cfg(windows)]
            sketch: None,
            #[cfg(windows)]
            fronted: false,
        }
    }

    /// Takes on other settings, and gives those there were.
    fn set(&mut self, new: Settings) -> Settings {
        let old = std::mem::replace(&mut self.settings, new);
        if self.settings.untagged != old.untagged {
            self.loader.again(self.settings.untagged);
        }
        old
    }

    pub fn wish(&self) -> Wish<'_> {
        Wish {
            settings: &self.settings,
            display: &self.display,
            full_screen: self.full_screen,
        }
    }

    /// Notes what becomes of the colours by way of this.
    fn drawn_with(&mut self, gpu: &Gpu) {
        self.system_converts = gpu.system_converts(&self.display);
        self.canvas = gpu.has_canvas();
        self.narrow = self.why_narrow();
    }

    /// What to say of 10 bits in a window on Windows, unless they get through,
    /// or it is the graphics card that sends fewer.
    fn why_narrow(&self) -> Option<String> {
        if !cfg!(windows) {
            return None;
        }
        let display = &self.display;
        let sends = display.bits.is_none_or(|bits| bits >= 10);
        let settled = self.canvas || display.managed != Managed::No || display.manageable;
        if settled || !sends || self.settings.depth == crate::settings::Depth::Eight {
            return None;
        }
        Some(if let Some(why) = &self.no_canvas {
            format!("Only 8 bits get through from a window here, and all 10 in full screen: {why}.")
        } else if gpu::canvas_wanted(&self.wish()) {
            "10 bits get through from a window once lightcheck is closed and opened again.".into()
        } else {
            "Windows only lets 10 bits through in full screen, or with HDR or automatic colour management on.".into()
        })
    }

    pub fn look(&mut self, route: &Route) -> Look {
        let wish = self.wish();
        let (preview, warn) = (self.preview, self.warn);
        let (mut look, problem) = draw::hands().install(|| gpu::look(&wish, route, preview, warn));
        self.route = Some(*route);
        self.problem = problem;
        self.covers = look.gamut.as_ref().map(|gamut| {
            [Named::AdobeRgb, Named::DisplayP3, Named::Srgb]
                .map(|space| (space, gamut.covers(space)))
        });
        if self.pattern.is_some() {
            // Spread out, the steps it is about would be gone.
            (look.levels, look.proof, look.warn) = (None, None, false);
        }
        look
    }

    /// Whether the window begins in full screen, which is for pictures.
    fn begins_full(&self) -> bool {
        self.settings.full_screen && (self.looking || !self.files.is_empty())
    }

    /// Says why a picture's folder can't be listed. The folder is listed again
    /// and again, and it is said only the first time.
    pub fn shut(&mut self, picture: &Path, why: &io::Error) {
        let Some(folder) = picture.parent() else {
            return;
        };
        let text = folder::closed(folder, why);
        let before = self.closed.replace((folder.into(), text.clone()));
        if before.is_none_or(|(before, _)| before != folder) {
            self.ui.say(text);
        }
    }

    /// Has the list be all that was picked, now that more of it is there, and
    /// no longer the folder. The picture shown stays on.
    #[cfg(any(windows, test))]
    fn join(&mut self, more: Vec<PathBuf>) {
        let before = self.picked.len();
        for file in more {
            // The same one twice is a double-click too many.
            if !self.picked.contains(&file) {
                self.picked.push(file);
            }
        }
        if self.picked.len() == before {
            return;
        }
        let current = self.files.get(self.index);
        let mut files = self.picked.clone();
        folder::sort(&mut files);
        let index = files.iter().position(|file| Some(file) == current);
        let page = self.asked.as_ref().filter(|_| index.is_some());
        let page = page.map_or(0, |key| key.page);
        (self.files, self.whole) = (files, false);
        self.index = index.unwrap_or(0);
        self.go_to(self.index, page);
    }

    /// Has the list be the whole folder, with the picture shown staying on. Gives
    /// the one to list it for once more, where one has gone on since, thrown one
    /// away or asked for another order.
    fn listed(
        &mut self,
        path: PathBuf,
        order: Order,
        files: io::Result<Vec<PathBuf>>,
    ) -> Option<PathBuf> {
        let current = self.files.get(self.index).filter(|_| self.whole)?;
        if *current != path || order != self.settings.order {
            return Some(current.clone());
        }
        let files = match files {
            Ok(files) => files,
            Err(why) => {
                self.shut(&path, &why);
                return None;
            }
        };
        self.closed = None;
        if let Some(index) = files.iter().position(|p| same(p, &path)) {
            let page = self.asked.as_ref().map_or(0, |key| key.page);
            self.files = files;
            self.files[index] = path;
            self.index = index;
            self.go_to(index, page);
        }
        None
    }

    /// Goes on through the list, and from its end to its start.
    pub fn go(&mut self, by: isize) {
        let count = self.files.len() as isize;
        if count == 0 {
            return;
        }
        if let ([one], Some((folder, why))) = (&self.files[..], &self.closed)
            && one.parent() == Some(folder)
        {
            self.ui.say(why.clone());
        }
        self.go_to((self.index as isize + by).rem_euclid(count) as usize, 0);
    }

    /// The page `by` further on in the file asked for, if it has one. Until
    /// that is there, nobody knows how many it has.
    fn page(&self, by: isize) -> Option<usize> {
        let ((path, pages), asked) = (self.pages.as_ref()?, self.asked.as_ref()?);
        let page = asked.page.checked_add_signed(by)?;
        (*path == asked.path && page < *pages).then_some(page)
    }

    /// Which page of its file is seen, or couldn't be read, and how many it has.
    pub fn page_seen(&self) -> Option<(usize, usize)> {
        let seen = self.shown.as_ref().map(|on| (&on.key, on.picture.pages));
        let failed = || {
            let ((key, _), (path, pages)) = (self.failed.as_ref()?, self.pages.as_ref()?);
            (*path == key.path).then_some((key, *pages))
        };
        let (key, pages) = seen.or_else(failed)?;
        Some((key.page + 1, pages))
    }

    /// Goes to another page of the same file.
    fn turn_page(&mut self, by: isize) {
        if let Some(page) = self.page(by) {
            self.go_to(self.index, page);
        }
    }

    /// The picture shown, if its folder is in another order than it should be.
    fn out_of_order(&self, order: Order) -> Option<PathBuf> {
        let other = self.whole && self.settings.order != order;
        self.files.get(self.index).filter(|_| other).cloned()
    }

    /// Asks for picture `index` of the list, and its neighbours after it.
    pub fn go_to(&mut self, index: usize, page: usize) {
        let Some(path) = self.files.get(index) else {
            return;
        };
        // The one in the direction of travel is the likelier next.
        let forward = index >= self.index;
        self.index = index;
        let key = Key {
            path: path.clone(),
            page,
        };
        let mut keys = vec![key.clone()];
        let count = self.files.len();
        let (one, other) = if forward {
            (1, count - 1)
        } else {
            (count - 1, 1)
        };
        // With a key held down, those after it come up in no time.
        let steps = if self.rushes {
            [one, one * 2]
        } else {
            [one, other]
        };
        for step in steps {
            let near = Key {
                path: self.files[(index + step) % count].clone(),
                page: 0,
            };
            if !keys.contains(&near) {
                keys.push(near);
            }
        }
        // Why another one can't be read is not for under this one's title.
        self.failed.take_if(|(failed, _)| *failed != key);
        // Its folder being listed asks for the same one again.
        if self.asked.as_ref() != Some(&key) {
            self.since = Instant::now();
            self.drawn = false;
        }
        self.asked = Some(key);
        self.loader.want(keys, self.rushes);
        self.arrived();
    }

    /// Whether a key that is held down may do this once more by now. Going on,
    /// it waits for each picture to have been on the screen, however fast the
    /// key repeats, or none of them would ever be seen.
    fn again(&mut self, act: &Act) -> bool {
        match *act {
            Act::Go(by) => {
                self.rushes = true;
                self.owed = if self.drawn { 0 } else { by };
                self.drawn
            }
            Act::Page(_) => self.drawn,
            _ => true,
        }
    }

    /// The picture asked for is on the screen, or why there is none. Gives where
    /// a key held down has asked to go on to since.
    fn drew(&mut self) -> Option<Act> {
        let shown = self.shown.as_ref().map(|shown| &shown.key);
        let there = shown.or(self.failed.as_ref().map(|(key, _)| key));
        self.drawn |= there.is_some() && there == self.asked.as_ref();
        let owes = self.drawn && self.owed != 0;
        owes.then(|| Act::Go(std::mem::take(&mut self.owed)))
    }

    /// The key is no longer held down.
    fn rest(&mut self) {
        self.owed = 0;
        if std::mem::take(&mut self.rushes) {
            let page = self.asked.as_ref().map_or(0, |key| key.page);
            self.go_to(self.index, page);
        }
    }

    /// Puts the picture asked for on the screen, if it is there by now. Gives
    /// whether anything is new on it.
    pub fn arrived(&mut self) -> bool {
        let Some(key) = self.asked.clone() else {
            return false;
        };
        let loaded = self.loader.get(&key);
        loaded.is_some_and(|loaded| self.put(key, loaded))
    }

    /// Has the first look drawn for a window that is still being made, by how
    /// large the last one was. It is of no use if this one isn't.
    #[cfg(windows)]
    fn sketch(&self, placed: Option<Placed>) -> Option<Sketching> {
        // No screen is larger, whatever somebody wrote into the settings.
        let fits = |(size, _): &([u32; 2], f64)| size.iter().all(|&side| side <= 16384);
        let inside = placed?.inside.filter(fits).filter(|_| !self.full_screen)?;
        let (key, screen) = (self.asked.clone()?, crate::display::expected()?);
        let view = self.first_view(&key);
        let frame = self.frame(inside.0, inside.1);
        let (settings, others) = (self.settings.clone(), self.files.len() > 1);
        let coming = self.loader.coming(key.clone());
        let (tell, done) = mpsc::channel();
        let _wanted = Arc::new(());
        let wanted = Arc::downgrade(&_wanted);
        // Its pixels are sent, as Windows may hold up the end of a thread for as
        // long as it loads a library.
        std::thread::spawn(move || {
            let (Loaded::Early(picture, id) | Loaded::Picture(picture, id)) = coming()? else {
                return None;
            };
            wanted.upgrade()?;
            let on = OnScreen::new(key, picture, id);
            let display = screen()?;
            let wish = Wish {
                settings: &settings,
                display: &display,
                full_screen: false,
            };
            let place = view.place(on.size(), on.picture.turn, frame);
            let pixels = on.sketched(place, &wish, inside, others)?;
            tell.send(Sketch {
                id: on.id,
                inside,
                place,
                display,
                pixels,
            })
            .ok()
        });
        Some(Sketching { done, _wanted })
    }

    /// Puts the picture in the window by itself, before there is anything else to
    /// draw it with.
    #[cfg(windows)]
    fn glance(&mut self, window: &Window) -> Option<gpu::Glance> {
        self.arrived();
        let on = self.shown.as_ref()?;
        let inside: ([u32; 2], f64) = (window.inner_size().into(), window.scale_factor());
        let place = self.place(self.frame(inside.0, inside.1))?;
        let ahead = self
            .sketch
            .take()
            .and_then(|sketch| sketch.done.recv().ok());
        let fits = |sketch: &Sketch| {
            (sketch.id, sketch.inside, sketch.place) == (on.id, inside, place)
                && sketch.display == self.display
        };
        let pixels = match ahead.filter(fits) {
            Some(sketch) => sketch.pixels,
            None => on.sketched(place, &self.wish(), inside, self.files.len() > 1)?,
        };
        let size = inside.0;
        if !crate::display::paint(window, &pixels, size) {
            return None;
        }
        self.uncover(window);
        Some(gpu::Glance { pixels, size })
    }

    /// Lets the window be seen.
    #[cfg(windows)]
    fn uncover(&mut self, window: &Window) {
        crate::display::cover(window, false);
        // It hears of the pointer only once that moves, and the wheel may turn
        // before.
        if let Some(at) = crate::display::pointer(window) {
            self.pointer = at;
        }
        times::step("a first look");
        self.fronted |= crate::display::front(window);
        times::step("in front of all others");
    }

    /// Waits for the first picture, until it has been so long that something else
    /// is better.
    fn wait_for_first(&mut self, enough: impl Fn(Duration) -> bool) {
        let began = Instant::now();
        self.arrived();
        while self.asked.is_some() && self.shown.is_none() && self.failed.is_none() {
            if enough(began.elapsed()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            self.arrived();
        }
    }

    fn put(&mut self, key: Key, loaded: Loaded) -> bool {
        let on = self.shown.as_ref().filter(|on| on.key == key);
        let next = match loaded {
            // Read anew, what is on stays until all of the new one is there.
            Loaded::Early(..) if on.is_some() => return false,
            Loaded::Picture(picture, id) | Loaded::Early(picture, id) => {
                OnScreen::new(key, picture, id)
            }
            Loaded::Only(picture, id, why) => OnScreen {
                only: Some(why),
                ..OnScreen::new(key, picture, id)
            },
            Loaded::Failed(why) => {
                self.ui.unsay(&[PREVIEW_ONLY, CUT_SHORT]);
                self.shown = None;
                self.failed = Some((key, why));
                return true;
            }
        };
        if let Some(on) = on {
            if on.id == next.id && on.only == next.only {
                return false;
            }
            // It may be of another size now: the same part of it stays in
            // sight.
            self.view.resized(on.upright()[0], next.upright()[0]);
        } else {
            self.view = self.first_view(&next.key);
        }
        // What was said of the last picture isn't true of this one.
        self.ui.unsay(&[PREVIEW_ONLY, CUT_SHORT]);
        if next.only.is_some() {
            self.ui.say(PREVIEW_ONLY.into());
        } else if next.picture.short {
            self.ui.say(CUT_SHORT.into());
        }
        self.pages = Some((next.key.path.clone(), next.picture.pages));
        loader::let_go(self.shown.replace(next));
        self.failed = None;
        true
    }

    /// How a picture is seen as it comes on.
    fn first_view(&self, key: &Key) -> View {
        View {
            quarters: self.quarters.get(&key.path).copied().unwrap_or(0),
            ..View::default()
        }
    }

    /// Those likely to be asked for next, with their numbers and where they will
    /// be.
    fn near(&self, frame: Frame) -> Vec<(Arc<Picture>, u64, Place)> {
        let near = self.loader.near().into_iter();
        near.map(|(key, picture, id)| {
            let view = self.first_view(&key);
            let place = view.place(picture.size, picture.turn, frame);
            (picture, id, place)
        })
        .collect()
    }

    /// The part of the window left for the picture.
    pub fn frame(&self, [w, h]: [u32; 2], scale: f64) -> Frame {
        let side = f64::from(self.ui.side_width()) * scale;
        Frame {
            x: 0.0,
            y: 0.0,
            w: (f64::from(w) - side).max(1.0),
            h: f64::from(h).max(1.0),
        }
    }

    pub fn place(&self, frame: Frame) -> Option<Place> {
        let shown = self.shown.as_ref()?;
        Some(self.view.place(shown.size(), shown.picture.turn, frame))
    }

    fn zoom_to(&mut self, scale: f64, at: [f64; 2], frame: Frame) {
        if let Some(place) = self.place(frame) {
            self.view.zoom_to(scale, at, place, frame);
        }
    }

    fn pan(&mut self, by: [f64; 2], frame: Frame) {
        if let Some(place) = self.place(frame) {
            self.view.pan(by, place, frame);
        }
    }

    /// Zooms by a factor around the pointer. Going down past all of the
    /// picture ends at it.
    pub fn zoom_by(&mut self, factor: f64, at: [f64; 2], frame: Frame) {
        let Some(place) = self.place(frame) else {
            return;
        };
        let fit = View::fit(place.size, frame);
        let scale = place.scale * factor;
        // 100% is easy to miss, and what one mostly looks for.
        let passes = |stop: f64| {
            (place.scale < stop && scale > stop) || (place.scale > stop && scale < stop)
        };
        if factor < 1.0 && place.scale >= fit && scale <= fit {
            self.view.zoom = Zoom::Fit;
        } else {
            self.zoom_to(if passes(1.0) { 1.0 } else { scale }, at, frame);
        }
    }

    pub fn step_zoom(&mut self, up: bool, frame: Frame) {
        if let Some(place) = self.place(frame) {
            let fit = View::fit(place.size, frame);
            let scale = View::step(place.scale, up, fit);
            if (scale - fit).abs() < 1e-9 {
                self.view.zoom = Zoom::Fit;
            } else {
                self.zoom_to(
                    scale,
                    [frame.x + frame.w / 2.0, frame.y + frame.h / 2.0],
                    frame,
                );
            }
        }
    }

    pub fn fit_or_full(&mut self, at: [f64; 2], frame: Frame) {
        let Some(place) = self.place(frame) else {
            return;
        };
        if (place.scale - 1.0).abs() < 1e-9 && View::fit(place.size, frame) < 1.0 {
            self.view.zoom = Zoom::Fit;
        } else {
            self.zoom_to(1.0, at, frame);
        }
    }

    /// The test for 10 bits, a pixel of it on each of the screen's.
    fn make_pattern(&self, frame: Frame) -> (Picture, [u32; 2]) {
        let size = [frame.w as u32, frame.h as u32];
        let own = match (&self.settings.screen, &self.display.profile) {
            (Space::Named(space), _) => Some(Source::named(*space)),
            (Space::File(path), _) => std::fs::read(path)
                .ok()
                .and_then(|icc| Source::from_icc(&icc)),
            (Space::Automatic, icc) => {
                let said = self.display.own().and_then(Source::of);
                said.or_else(|| Source::from_icc(icc.as_ref()?))
            }
        };
        // Only a space of matrix and curves has values to start from.
        let own = own.filter(|own| matches!(own.kind, Kind::Curves(_)));
        let own = own.unwrap_or_else(|| Source::named(Named::Srgb));
        let picture = || pattern::picture(size.map(|v| v as usize), own).ready();
        (draw::hands().install(picture), size)
    }

    fn rotate(&mut self, clockwise: bool) {
        self.view.rotate(clockwise);
        if let Some(shown) = &self.shown {
            self.quarters
                .insert(shown.key.path.clone(), self.view.quarters);
        }
    }

    /// Keeps in mind what came of a batch, once it is over.
    pub fn remember(&mut self) {
        if let Some(batch) = self.batch.as_ref().filter(|batch| batch.over()) {
            let made = batch.done().made;
            // Whatever others were made of under these names is gone.
            let new: HashSet<&PathBuf> = made.iter().map(|(_, to)| to).collect();
            self.made.retain(|_, source| !new.contains(source));
            self.made
                .extend(made.into_iter().map(|(from, to)| (to, from)));
        }
    }

    /// Has a picture of one grey on, as if its file had been read.
    #[cfg(test)]
    pub fn show_blank(&mut self, name: &str) {
        let key = Key {
            path: name.into(),
            page: 0,
        };
        let light = vec![Default::default(); 64];
        let size = [8, 8];
        let full = crate::picture::Full::Light(crate::picture::Level { size, light });
        let about = crate::picture::About {
            format: "TIFF",
            bits: 8,
            ..Default::default()
        };
        let picture = Picture::new(size, Source::named(Named::Srgb), full, about);
        self.shown = Some(OnScreen::new(key, Arc::new(picture), 1));
    }

    /// Says what came of a batch, once it is over, to those who have closed the
    /// panel that has it.
    fn tell(&mut self) {
        if let Some(batch) = self.batch.as_ref().filter(|batch| batch.over())
            && self.ui.side != Some(ui::Side::Convert)
        {
            self.ui.say(ui::outcome(&batch.done()));
        }
    }

    /// What there is to convert: the picture shown, those chosen, or all in the
    /// list but those made here from others in it.
    pub fn jobs(&self) -> Vec<Job> {
        let job = |path: &PathBuf, page: usize| Job {
            from: path.clone(),
            page,
            quarters: self.quarters.get(path).copied().unwrap_or(0),
        };
        let all = |some: &dyn Fn(&PathBuf) -> bool| {
            let files = self.files.iter().filter(|file| some(file));
            files.map(|file| job(file, 0)).collect()
        };
        match self.ui.which {
            Which::Shown => {
                let shown = self.shown.iter().map(|shown| &shown.key);
                shown.map(|key| job(&key.path, key.page)).collect()
            }
            Which::Chosen => all(&|file| self.ui.list.has(file)),
            Which::All if self.made.is_empty() => all(&|_| true),
            Which::All => {
                let here: HashSet<&PathBuf> = self.files.iter().collect();
                all(&|file| !self.made.get(file).is_some_and(|from| here.contains(from)))
            }
        }
    }

    /// The picture on the screen, or the one whose name is there because it
    /// can't be read. `None` while the title already names another.
    pub fn seen(&self) -> Option<&Key> {
        let failed = self.failed.as_ref().map(|(key, _)| key);
        let seen = self.shown.as_ref().map(|shown| &shown.key).or(failed);
        seen.filter(|key| self.files.get(self.index) == Some(&key.path))
    }

    /// The picture asked for, while another one or none is on the screen, or
    /// only a small one in its stead that is too coarse for the zoom.
    pub fn awaited(&self, frame: Frame) -> Option<&Key> {
        let asked = self.asked.as_ref()?;
        let there = match (&self.shown, &self.failed) {
            (Some(shown), _) if shown.key == *asked => {
                let small = shown.picture.size;
                let scale = self.place(frame).map(|place| place.of(small).scale);
                !shown.stands_in() || scale.is_none_or(|scale| scale <= 1.0)
            }
            (_, Some((failed, _))) => failed == asked,
            _ => false,
        };
        (!there).then_some(asked)
    }

    /// Takes the picture seen off the list, as its file is gone.
    fn forget(&mut self) {
        if self.seen().is_none() {
            return;
        }
        (self.shown, self.failed) = (None, None);
        self.files.remove(self.index);
        self.asked = None;
        if !self.files.is_empty() {
            self.go_to(self.index.min(self.files.len() - 1), 0);
        }
    }
}

struct Shown {
    window: Arc<Window>,
    gpu: Gpu,
    egui: egui_winit::State,
    /// The letters drawn before the first frame, for it to bring along.
    letters: egui::TexturesDelta,
}

pub struct App {
    pub core: Core,
    proxy: EventLoopProxy<Event>,
    shown: Option<Shown>,
    modifiers: ModifiersState,
    /// Where the pointer was, while it drags the picture.
    dragging: Option<[f64; 2]>,
    click: Option<(Instant, [f64; 2])>,
    /// How far a swipe across has gone, and whether it has turned the page.
    swipe: (f64, bool),
    /// When the fingers of a swipe were taken off. macOS lets it glide on from
    /// there, which reaches us as another one's start.
    let_go: Option<Instant>,
    gliding: bool,
    climb: Climb,
    tilts: Tilts,
    turned: Turned,
    touches: Touches,
    /// Files let go of over the window, which come one at a time.
    dropped: Vec<PathBuf>,
    /// Those of others that were started together with this one.
    #[cfg(windows)]
    brought: Arc<Brought>,
    /// Since when the window waits for a frame with all in it that Windows has
    /// to say as it opens, out of sight unless `glanced`.
    #[cfg(windows)]
    covered: Option<Instant>,
    /// It is seen already, with what the processor drew.
    #[cfg(windows)]
    glanced: bool,
    /// The graphics card hasn't drawn any frame yet.
    #[cfg(windows)]
    first: bool,
    /// The screen the window is on.
    screen: Option<MonitorHandle>,
    wake_at: Option<Instant>,
    placed: Option<Placed>,
    /// The size and the place for the window once it leaves the full screen it
    /// was opened in, and whether it is maximized then.
    after: Option<(LogicalSize<f64>, Position, bool)>,
    /// What macOS asks for before there is a window, for which it is made.
    early: Rc<RefCell<Option<Vec<PathBuf>>>>,
    /// Settings that changed since they were saved.
    unsaved: bool,
    /// Those last read from the disk or saved there.
    saved: Settings,
    /// A folder is being listed.
    listing: bool,
    /// The picture whose folder is listed as soon as there is a window.
    unlisted: Option<PathBuf>,
    /// Asked to close while pictures were being converted.
    leaving: bool,
    /// A picture is on its way to the clipboard, or was.
    copying: Option<JoinHandle<()>>,
    /// When the screen was last asked whether HDR is on.
    looked: Instant,
    /// The last frame had all there is of its picture.
    settled: bool,
    /// How often Windows was asked what the screen is. Only the last answer
    /// counts, as they needn't come in turn.
    #[cfg(windows)]
    asks: u64,
    /// When the graphics driver restarted, lately.
    restarts: Vec<Instant>,
    /// The window has been drawn on by its own surface, after which Windows
    /// has no canvas on it.
    on_surface: bool,
    #[cfg(target_os = "macos")]
    _watcher: crate::display::MacWatcher,
    trouble: Option<String>,
}

impl App {
    pub fn new(
        settings: Settings,
        proxy: EventLoopProxy<Event>,
        early: Rc<RefCell<Option<Vec<PathBuf>>>>,
    ) -> App {
        let loaded = proxy.clone();
        if settings.opens_pictures {
            std::thread::spawn(default_app::stay);
        }
        #[cfg(target_os = "macos")]
        let screens = proxy.clone();
        App {
            #[cfg(target_os = "macos")]
            _watcher: crate::display::MacWatcher::new(move || {
                let _ = screens.send_event(Event::Screens);
            }),
            saved: settings.clone(),
            core: Core::new(settings, move || {
                let _ = loaded.send_event(Event::Loaded);
            }),
            proxy,
            shown: None,
            modifiers: ModifiersState::empty(),
            dragging: None,
            click: None,
            swipe: (0.0, false),
            let_go: None,
            gliding: false,
            climb: Climb::default(),
            tilts: Tilts::default(),
            turned: Turned::default(),
            touches: Touches::default(),
            dropped: Vec::new(),
            #[cfg(windows)]
            brought: Arc::default(),
            #[cfg(windows)]
            covered: None,
            #[cfg(windows)]
            glanced: false,
            #[cfg(windows)]
            first: true,
            screen: None,
            wake_at: None,
            placed: None,
            after: None,
            early,
            unsaved: false,
            listing: false,
            unlisted: None,
            leaving: false,
            copying: None,
            looked: Instant::now(),
            settled: false,
            #[cfg(windows)]
            asks: 0,
            restarts: Vec::new(),
            on_surface: false,
            trouble: None,
        }
    }

    /// Why there is no window to go on with, once the app is over.
    pub fn trouble(&self) -> Option<&str> {
        self.trouble.as_deref()
    }

    /// One picture brings its folder along. Several, and folders, are looked
    /// at on their own.
    pub fn open(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            self.stand(None);
            return;
        }
        let whole = paths.len() == 1;
        if whole && !paths[0].is_dir() {
            let path = folder::as_stored(&paths[0]);
            self.found(Found {
                files: vec![path.clone()],
                whole,
                closed: None,
            });
            // Asking Explorer for its order has Windows load a good deal, and
            // whatever a window takes would have to wait for that.
            if cfg!(windows) && self.shown.is_none() {
                self.unlisted = Some(path);
            } else {
                self.list(path);
            }
            return;
        }
        // Mostly this takes no time, and the first picture is read while the
        // window opens. A slow disk isn't waited for.
        let (proxy, order) = (self.proxy.clone(), self.core.settings.order);
        let (send, found) = std::sync::mpsc::sync_channel(0);
        std::thread::spawn(move || {
            let mut found = Found {
                files: Vec::new(),
                whole,
                closed: None,
            };
            for path in paths {
                if !path.is_dir() {
                    found.files.push(path);
                    continue;
                }
                match folder::inside(&path, order) {
                    Ok(files) => found.files.extend(files),
                    Err(why) => found.closed = Some(folder::closed(&path, &why)),
                }
            }
            if let Err(late) = send.send(found) {
                let _ = proxy.send_event(Event::Found(late.0));
            }
        });
        match found.recv_timeout(Duration::from_millis(50)) {
            Ok(found) => self.found(found),
            Err(_) => self.core.looking = true,
        }
    }

    /// Takes the files of others that Explorer starts together with this one,
    /// for as long as they keep coming.
    #[cfg(windows)]
    pub fn listen(&mut self, pipe: Pipe) {
        self.core.picked = self.core.files.clone();
        let (take, proxy) = (self.brought.taker(), self.proxy.clone());
        std::thread::spawn(move || {
            pipe.listen(|file| {
                let taken = take(file);
                let _ = proxy.send_event(Event::Brought);
                taken
            });
        });
    }

    fn found(&mut self, found: Found) {
        self.core.looking = false;
        let none = found.files.is_empty();
        if let Some(why) = found.closed {
            self.core.ui.say(why);
        } else if none {
            self.core.ui.say("There are no pictures in there".into());
        }
        if none {
            return;
        }
        self.core.files = found.files;
        self.core.index = 0;
        self.core.whole = found.whole;
        self.core.go_to(0, 0);
        self.title();
    }

    /// Lists a picture's folder away from the window: a slow disk, or one on
    /// the network, takes its time.
    fn list(&mut self, path: PathBuf) {
        self.listing = true;
        let (proxy, order) = (self.proxy.clone(), self.core.settings.order);
        std::thread::spawn(move || {
            let files = folder::around(&path, order);
            let _ = proxy.send_event(Event::Listed(path, order, files));
        });
    }

    /// Asks away from the window which formats open with lightcheck, once it was
    /// made the app for them, or no longer is.
    fn stand(&self, take: Option<bool>) {
        if cfg!(target_os = "macos") {
            return;
        }
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let _ = proxy.send_event(Event::Standing(default_app::stand(take)));
        });
    }

    fn title(&self) {
        if let Some(shown) = &self.shown {
            shown.window.set_title(&self.name());
        }
    }

    /// What the window is called.
    fn name(&self) -> String {
        let file = self.core.files.get(self.core.index);
        let name = file.and_then(|file| file.file_name());
        name.map_or("lightcheck".into(), |name| {
            format!("{} - lightcheck", name.to_string_lossy())
        })
    }

    fn scale(&self) -> f64 {
        self.shown
            .as_ref()
            .map_or(1.0, |shown| shown.window.scale_factor())
    }

    fn frame(&self) -> Frame {
        let size = self
            .shown
            .as_ref()
            .map_or([1, 1], |shown| shown.window.inner_size().into());
        self.core.frame(size, self.scale())
    }

    fn redraw(&self) {
        if let Some(shown) = &self.shown {
            shown.window.request_redraw();
        }
    }

    fn act(&mut self, act: Act, events: &ActiveEventLoop) {
        let frame = self.frame();
        let core = &mut self.core;
        match act {
            Act::Open => {
                // As cameras write them too: Linux tells IMG_1.JPG from *.jpg.
                let ends: Vec<String> = crate::read::ends()
                    .flat_map(|end| [end.to_string(), end.to_uppercase()])
                    .collect();
                let mut dialog = rfd::FileDialog::new().add_filter("Pictures", &ends);
                if !cfg!(target_os = "macos") {
                    dialog = dialog.add_filter("All files", &["*"]);
                }
                if let Some(folder) = core.files.get(core.index).and_then(|p| p.parent()) {
                    dialog = dialog.set_directory(folder);
                }
                if let Some(shown) = &self.shown {
                    dialog = dialog.set_parent(&shown.window);
                }
                if let Some(files) = dialog.pick_files() {
                    self.open(files);
                }
            }
            Act::Go(by) => {
                core.go(by);
                self.title();
            }
            Act::First | Act::Last if !core.files.is_empty() => {
                core.go_to(
                    if act == Act::First {
                        0
                    } else {
                        core.files.len() - 1
                    },
                    0,
                );
                self.title();
            }
            Act::First | Act::Last => {}
            Act::Page(by) => core.turn_page(by),
            Act::Fit => core.view.zoom = Zoom::Fit,
            Act::FullSize => {
                let on_picture = self.shown.as_ref().is_some_and(|shown| {
                    let context = shown.egui.egui_ctx();
                    context.input(|i| i.pointer.has_pointer()) && !context.is_pointer_over_egui()
                });
                let middle = [frame.x + frame.w / 2.0, frame.y + frame.h / 2.0];
                core.zoom_to(1.0, if on_picture { core.pointer } else { middle }, frame);
            }
            Act::ZoomIn | Act::ZoomOut => core.step_zoom(act == Act::ZoomIn, frame),
            Act::Rotate { clockwise } => core.rotate(clockwise),
            Act::FullScreen => {
                if let Some(shown) = &self.shown {
                    let to = (!core.full_screen).then_some(Fullscreen::Borderless(None));
                    shown.window.set_fullscreen(to);
                }
            }
            Act::Preview | Act::Warn => {
                let on = if act == Act::Preview {
                    &mut core.preview
                } else {
                    &mut core.warn
                };
                *on = !*on;
                let on = *on;
                core.ui.say(match (act == Act::Preview, on) {
                    (true, true) => {
                        format!("Previewed as {}", ui::space_name(&core.settings.preview))
                    }
                    (true, false) => "No preview".into(),
                    (false, true) if core.covers.is_none() && !core.preview => {
                        "The desktop doesn't say what this screen can show".into()
                    }
                    (false, true) => "Colours that don't fit are marked".into(),
                    (false, false) => "Nothing is marked".into(),
                });
                self.adapt();
            }
            Act::Manage(on) => {
                if let Some(shown) = &self.shown
                    && let Err(why) = Display::manage(&shown.window, on)
                {
                    core.ui.say(why);
                }
                self.ask_screen(None);
            }
            Act::Pattern => {
                core.pattern = if core.pattern.is_some() {
                    None
                } else {
                    Some(core.make_pattern(frame))
                };
                self.adapt();
            }
            Act::Settings => {
                core.ui.toggle(ui::Side::Settings);
                self.stand(None);
            }
            Act::OpenPictures(on) => {
                core.ui.side = Some(ui::Side::Settings);
                core.settings.opens_pictures = on;
                self.unsaved = true;
                self.stand(Some(on));
            }
            Act::Keys => core.ui.toggle(ui::Side::Keys),
            Act::Info => {
                core.settings.info = !core.settings.info;
                self.unsaved = true;
            }
            Act::Convert => core.ui.toggle(ui::Side::Convert),
            Act::Choose => {
                if let Some(file) = core.files.get(core.index) {
                    core.ui.list.tick(file);
                }
            }
            Act::StartConverting => {
                core.remember();
                let settings = &core.settings;
                let work = Work {
                    jobs: core.jobs(),
                    plan: settings.convert.clone(),
                    folder: settings.convert_to.clone(),
                    untagged: settings.untagged,
                    spares: core.ui.which == Which::All,
                };
                let proxy = self.proxy.clone();
                self.leaving = false;
                core.batch = Some(Batch::start(work, move || {
                    let _ = proxy.send_event(Event::Converted);
                }));
            }
            Act::StopConverting => {
                if let Some(batch) = &core.batch {
                    batch.stop();
                }
            }
            Act::Copy if core.shown.as_ref().is_some_and(OnScreen::stands_in) => {
                core.ui
                    .say("This picture is still being read. Copy it in a moment".into());
            }
            Act::Copy => {
                if let Some(shown) = &core.shown {
                    let (picture, quarters) = (Arc::clone(&shown.picture), core.view.quarters);
                    let (before, say) = (self.copying.take(), says(&self.proxy));
                    core.ui.say("Copying".into());
                    // A large one takes a second or two.
                    self.copying = Some(std::thread::spawn(move || {
                        // The one asked for last is the one to be there.
                        let _ = before.map(JoinHandle::join);
                        say(match copy(&picture, quarters) {
                            Ok(()) => "Copied".into(),
                            Err(why) => format!("This picture can't be copied: {why}"),
                        });
                    }));
                }
            }
            Act::Reveal(path) => files::reveal(&path),
            #[cfg(target_os = "macos")]
            Act::OpenWith(file) => core.ui.apps = Some(open_with::apps(&file)),
            #[cfg(target_os = "macos")]
            Act::OpenIn(file, app) => {
                if let Some(shown) = &self.shown {
                    open_with::open(&shown.window, file, app, says(&self.proxy));
                }
            }
            #[cfg(not(target_os = "macos"))]
            Act::OpenWith(file) => {
                if let Some(shown) = &self.shown {
                    open_with::choose(&shown.window, file, says(&self.proxy));
                }
            }
            Act::Trash => {
                let Some(path) = core.seen().map(|key| key.path.clone()) else {
                    return;
                };
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                match files::trash(&path) {
                    Ok(()) => {
                        core.ui.say(format!("{name} is in the {}", files::TRASH));
                        core.forget();
                        self.title();
                    }
                    Err(why) => core
                        .ui
                        .say(format!("{name} can't go to the {}: {why}", files::TRASH)),
                }
            }
            Act::Apply(settings) => {
                let old = core.set(*settings);
                self.unsaved = true;
                // How a picture is converted changes nothing on the screen.
                let shows_same = Settings {
                    convert: old.convert.clone(),
                    convert_to: old.convert_to.clone(),
                    ..core.settings.clone()
                };
                if shows_same != old {
                    self.adapt();
                }
                // One that is being listed already is once more after that.
                if let Some(path) = self.core.out_of_order(old.order)
                    && !self.listing
                {
                    self.list(path);
                }
            }
            Act::Report => {
                if let Some(shown) = &self.shown {
                    let page = egui::OpenUrl::new_tab(report::ISSUES);
                    shown.egui.egui_ctx().open_url(page);
                }
                if let Some(log) = report::log() {
                    files::reveal(&log);
                }
            }
            Act::Close if core.ui.menu.is_some() => core.ui.menu = None,
            Act::Close => {
                if core.pattern.is_some() {
                    return self.act(Act::Pattern, events);
                }
                if core.ui.side.is_some() {
                    core.ui.close();
                } else if core.full_screen {
                    self.act(Act::FullScreen, events);
                } else {
                    self.leave(events);
                }
            }
            Act::Leave => self.leave(events),
            #[cfg(target_os = "macos")]
            Act::Minimize => {
                if let Some(shown) = &self.shown {
                    shown.window.set_minimized(true);
                }
            }
        }
        self.redraw();
    }

    /// Reads the settings again, which another window may have changed since.
    /// Gives whether that may change how things look, as a profile that they
    /// name may also be another one by now.
    fn catch_up(&mut self) -> bool {
        if let Ok(saved) = Settings::saved()
            && saved != self.saved
            && !self.unsaved
        {
            self.saved = saved.clone();
            self.core.set(saved);
            return true;
        }
        let Settings {
            screen, preview, ..
        } = &self.core.settings;
        [screen, preview]
            .iter()
            .any(|space| matches!(space, Space::File(_)))
    }

    /// Finds out what the screen is that the window is on, and takes that on.
    ///
    /// Windows may take longer to answer than a frame has, so it is asked away
    /// from the window, and nothing changes unless the screen has. `as_before`
    /// is to only ask whether it still manages colour so.
    fn ask_screen(&mut self, as_before: Option<Managed>) {
        let Some(shown) = &self.shown else { return };
        self.screen = shown.window.current_monitor();
        #[cfg(windows)]
        {
            // The other question is mostly left without an answer, and takes none
            // away from the one before.
            self.asks += u64::from(as_before.is_none());
            let (proxy, asks) = (self.proxy.clone(), self.asks);
            Display::told(&shown.window, as_before, move |display| {
                let _ = proxy.send_event(Event::Screen(display, asks));
            });
        }
        #[cfg(not(windows))]
        if as_before.is_none() {
            self.core.display = Display::asked(&shown.window)();
            self.adapt();
        }
    }

    /// Takes on the settings, the screen as it is known, and full screen.
    fn adapt(&mut self) {
        let Some(shown) = &mut self.shown else { return };
        self.core.drawn_with(&shown.gpu);
        let route = {
            let wish = self.core.wish();
            shown.gpu.route_for(&wish)
        };
        let look = self.core.look(&route);
        shown.gpu.adapt(route, look);
        shown.window.request_redraw();
    }

    /// Windows doesn't say so when HDR is switched on or off under a window
    /// that keeps the focus, and white is then too bright or too dark.
    fn look_again(&mut self) {
        if !cfg!(windows) || self.looked.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.looked = Instant::now();
        self.ask_screen(Some(self.core.display.managed));
    }

    /// Closes the window. While pictures are being converted it takes asking
    /// twice, as those left would not be.
    fn leave(&mut self, events: &ActiveEventLoop) {
        let core = &mut self.core;
        let running = core.batch.as_ref().filter(|batch| !batch.over());
        if let Some(batch) = running
            && !std::mem::replace(&mut self.leaving, true)
        {
            let (count, total) = (batch.done().count(), batch.total());
            core.ui.side = Some(ui::Side::Convert);
            core.ui.say(format!(
                "{count} of {total} converted so far. Close again to stop"
            ));
            return self.redraw();
        }
        events.exit();
    }

    /// Gives the window its own size and place after the full screen it was
    /// opened in, of which macOS and X11 only know that it was as large as the
    /// screen.
    fn put_back(&mut self) {
        if let (Some(shown), Some((size, at, maximized))) = (&self.shown, self.after.take()) {
            let _ = shown.window.request_inner_size(size);
            shown.window.set_outer_position(at);
            if maximized {
                shown.window.set_maximized(true);
            }
        }
    }

    /// Notes where the window is, for the next run. In full screen it is
    /// nowhere of its own, nor on its way out of one that it was opened in,
    /// until it is put back.
    fn note_place(&mut self) {
        let Some(shown) = &self.shown else { return };
        if self.core.full_screen
            || self.after.is_some()
            || shown.window.is_minimized() == Some(true)
        {
            return;
        }
        let maximized = shown.window.is_maximized();
        let at = shown.window.outer_position().unwrap_or_default();
        let [x, y] = counted([at.x, at.y], shown.window.scale_factor());
        // As large as it looks: opened on a screen with another scale, it is
        // made larger or smaller on its way to its own.
        let (inside, scale) = (shown.window.inner_size(), shown.window.scale_factor());
        let size: LogicalSize<u32> = inside.to_logical(scale);
        // It opens again in whole points, which come to other pixels than now.
        let inside = match maximized {
            true => inside,
            false => size.to_physical(scale),
        };
        let now = Placed {
            x: x.round() as i32,
            y: y.round() as i32,
            w: size.width,
            h: size.height,
            maximized,
            inside: Some((inside.into(), scale)),
        };
        self.placed = Some(match self.placed {
            // Maximized, it keeps the place it goes back to.
            Some(before) if maximized => Placed {
                maximized,
                inside: now.inside,
                ..before
            },
            _ => now,
        });
    }

    fn draw(&mut self, events: &ActiveEventLoop) {
        let frame = self.frame();
        let Some(shown) = &mut self.shown else { return };
        shown.gpu.resize(shown.window.inner_size().into());
        let context = shown.egui.egui_ctx().clone();
        let input = shown.egui.take_egui_input(&shown.window);
        let mut acts = Vec::new();
        let core = &mut self.core;
        let output = context.run_ui(input, |ui| ui::show(ui, core, frame, &mut acts));
        shown
            .egui
            .handle_platform_output(&shown.window, output.platform_output);
        let mut textures = std::mem::take(&mut shown.letters);
        textures.append(output.textures_delta);
        let panels = Panels {
            shapes: context.tessellate(output.shapes, output.pixels_per_point),
            textures,
            scale: output.pixels_per_point,
        };
        let more = !acts.is_empty();
        for act in acts {
            self.act(act, events);
        }
        // Not at every step of a slider being pulled.
        if self.unsaved && !context.egui_is_using_pointer() {
            self.unsaved = false;
            if self.core.settings.save().is_ok() {
                self.saved = self.core.settings.clone();
            }
        }
        let frame = self.frame();
        if self
            .core
            .pattern
            .as_ref()
            .is_some_and(|(_, size)| *size != [frame.w as u32, frame.h as u32])
        {
            self.core.pattern = Some(self.core.make_pattern(frame));
            if let Some(shown) = &mut self.shown {
                shown.gpu.painter().keep_only(&[]);
            }
        }
        let place = self.core.place(frame);
        let moves = self.core.shown.as_mut().and_then(OnScreen::play);
        let Some(shown) = &mut self.shown else { return };
        let mut picture = self
            .core
            .shown
            .as_ref()
            .zip(place)
            .map(|(on_screen, place)| {
                let (picture, id) = on_screen.now();
                (picture, id, place.of(picture.size))
            });
        if let Some((_, id, _)) = picture {
            let near = self.core.near(frame).into_iter().map(|(_, id, _)| id);
            let keep: Vec<u64> = [0, id].into_iter().chain(near).collect();
            shown.gpu.painter().keep_only(&keep);
        }
        if let Some((pattern, _)) = &self.core.pattern {
            let whole = View {
                zoom: Zoom::By(1.0),
                ..View::default()
            };
            picture = Some((pattern, 0, whole.place(pattern.size, pattern.turn, frame)));
        }
        // The first of one that passes is all there is time for.
        let passes = self.core.rushes;
        let patience = Duration::from_millis(if passes && !self.core.drawn { 0 } else { 12 });
        // What is seen already has all of the picture, and stays until this has.
        #[cfg(windows)]
        let patience = if std::mem::take(&mut self.first) && self.glanced {
            Duration::from_secs(1)
        } else {
            patience
        };
        let drawn = shown.gpu.draw(picture, panels, patience, passes);
        let coarse = self.core.shown.as_ref().is_some_and(OnScreen::stands_in);
        self.settled = drawn == Drawn::All && !coarse;
        if drawn == Drawn::Lost {
            return self.renew(events);
        }
        // Known only now, and the info says it.
        if self.core.past_white != shown.gpu.past_white {
            self.core.past_white = shown.gpu.past_white;
            shown.window.request_redraw();
        }
        if more || drawn == Drawn::Part {
            shown.window.request_redraw();
        }
        let mut delay = output
            .viewport_output
            .values()
            .map(|v| v.repaint_delay)
            .chain(moves)
            .min()
            .unwrap_or(Duration::MAX);
        const WHILE: Duration = Duration::from_millis(250);
        match drawn {
            // Out of sight, no screen sets the pace.
            Drawn::Nothing => delay = delay.max(WHILE),
            Drawn::Refused => delay = WHILE,
            _ => {}
        }
        if delay.is_zero() {
            shown.window.request_redraw();
        } else {
            self.wake_at = Instant::now().checked_add(delay);
        }
        if times::on() {
            self.time(drawn == Drawn::All, events);
        }
        if matches!(drawn, Drawn::All | Drawn::Part)
            && let Some(act) = self.core.drew()
        {
            self.act(act, events);
        }
    }

    /// While all of a picture is looked at, has those next to it go to the
    /// graphics card, for a key to find them there. Says whether there is more
    /// of that to do, as it is only ever a moment's worth.
    fn prepare(&mut self) -> bool {
        let core = &self.core;
        let still = self.settled && core.drawn && !core.rushes && core.view.zoom == Zoom::Fit;
        #[cfg(windows)]
        let still = still && self.covered.is_none();
        if !still {
            return false;
        }
        let near = core.near(self.frame());
        let Some(shown) = &mut self.shown else {
            return false;
        };
        near.iter()
            .any(|(picture, id, place)| shown.gpu.prepare(picture, *id, *place))
    }

    /// Has the window be one like any other, once it has a frame in it.
    #[cfg(windows)]
    fn uncover(&mut self) {
        if self.covered.take().is_some()
            && let Some(shown) = &self.shown
        {
            if !self.glanced {
                shown.gpu.finish();
                shown.gpu.hurry(false);
                crate::display::settle();
                self.core.uncover(&shown.window);
            }
            // For the next window, which may come while this one is there.
            std::thread::spawn(crate::compiled::save);
            // What the screen said some other time was good enough until now.
            self.ask_screen(None);
        }
    }

    /// Notes a frame for `--start`, and closes once all of the picture was seen.
    fn time(&mut self, all: bool, events: &ActiveEventLoop) {
        let Some(shown) = &self.shown else { return };
        shown.gpu.finish();
        times::step("a first frame");
        let failed = self.core.failed.is_some();
        let picture = self.core.shown.as_ref();
        if picture.is_some() {
            times::step("the picture on the screen");
        }
        if failed || all && picture.is_some_and(|picture| !picture.stands_in()) {
            times::step("all of it, as sharp as it gets");
            crate::command::say(std::io::stdout(), times::said());
            events.exit();
        }
    }

    fn make_window(&mut self, events: &ActiveEventLoop) -> Result<Shown, String> {
        let screen = events
            .primary_monitor()
            .or_else(|| events.available_monitors().next());
        let mut wanted = Window::default_attributes()
            .with_title(self.name())
            .with_theme(Some(Theme::Dark))
            .with_min_inner_size(LogicalSize::new(360.0, 240.0))
            .with_visible(cfg!(target_os = "macos"))
            .with_active(!cfg!(windows));
        let mut screens: Vec<_> = events.available_monitors().collect();
        // AppKit may not have all of them, as one that mirrors another, and
        // winit panics over a full screen there.
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::MonitorHandleExtMacOS;
            screens.retain(|screen| screen.ns_screen().is_some());
        }
        let areas: Vec<_> = screens.iter().map(area).collect();
        let before = self.core.settings.window;
        let on = before.and_then(|placed| screen_of(&placed, &areas));
        self.placed = before.filter(|_| on.is_some());
        let full = self.core.begins_full();
        self.core.full_screen = full;
        let maximized = self.placed.is_some_and(|placed| placed.maximized);
        let place = match self.placed {
            Some(placed) => {
                let size = LogicalSize::new(f64::from(placed.w), f64::from(placed.h));
                Some((size, position([placed.x, placed.y])))
            }
            None => screen.map(|screen| {
                let (size, at) = (screen.size(), screen.position());
                let part = |side: u32| (f64::from(side) * 0.75) as u32;
                let inner = PhysicalSize::new(part(size.width), part(size.height));
                let at = [
                    at.x + (size.width - inner.width) as i32 / 2,
                    at.y + (size.height - inner.height) as i32 / 3,
                ];
                let scale = screen.scale_factor();
                let at = counted(at, scale).map(|v| v as i32);
                (inner.to_logical(scale), position(at))
            }),
        };
        if let Some((size, at)) = place {
            wanted = wanted.with_inner_size(size).with_position(at);
            self.after = full.then_some((size, at, maximized));
        }
        wanted = wanted.with_maximized(maximized && !full);
        if full && !cfg!(windows) {
            // Where it isn't told, a Mac takes the screen that is being worked
            // on, and others the one that the window is on.
            let on = on.filter(|_| cfg!(target_os = "macos"));
            let on = on.map(|on| screens.swap_remove(on));
            wanted = wanted.with_fullscreen(Some(Fullscreen::Borderless(on)));
        }
        #[cfg(not(target_os = "macos"))]
        {
            const SIDE: u32 = 64;
            let icon = include_bytes!(concat!(env!("OUT_DIR"), "/window-icon.rgba")).to_vec();
            wanted = wanted.with_window_icon(winit::window::Icon::from_rgba(icon, SIDE, SIDE).ok());
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            // The name desktops find the entry among the apps by.
            use winit::platform::{
                wayland::WindowAttributesExtWayland,
                x11::{ActiveEventLoopExtX11, WindowAttributesExtX11},
            };
            wanted = WindowAttributesExtWayland::with_name(wanted, "lightcheck", "lightcheck");
            wanted = WindowAttributesExtX11::with_name(wanted, "lightcheck", "lightcheck");
            // One that could be seen through has pixels of 8 bits a colour,
            // whatever the screen's are.
            wanted = wanted.with_transparent(events.is_x11() && crate::display::deep_x11());
            self.core.drops = events.is_x11();
        }
        #[cfg(windows)]
        {
            // No thread starts while Windows loads a library, and the graphics
            // driver is a large one.
            draw::hands();
            self.core.sketch = self.core.sketch(self.placed);
        }
        let window = Arc::new(events.create_window(wanted).map_err(|e| e.to_string())?);
        times::step("a window");
        // The place asked for is the picture's there, and the one noted is that
        // of the title bar above it.
        #[cfg(target_os = "macos")]
        if let Some(placed) = self.placed.filter(|placed| !full && !placed.maximized) {
            window.set_outer_position(position([placed.x, placed.y]));
        }
        #[cfg(windows)]
        {
            crate::display::cover(&window, true);
            window.set_visible(true);
            // One that is maximized as well has the size of neither.
            if full {
                window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            } else if maximized && !window.is_maximized() {
                window.set_maximized(true);
            }
            times::step("shown, still out of sight");
        }
        #[cfg(windows)]
        if let Some(handle) = crate::display::handle(&window) {
            let proxy = self.proxy.clone();
            crate::touch::watch(handle, move |finger| {
                let _ = proxy.send_event(Event::Taken(finger));
            });
        }
        #[cfg(windows)]
        gpu::begin(&self.core.settings);
        if let Some(path) = self.unlisted.take() {
            self.list(path);
        }
        times::step("its place on the screen");
        #[cfg(all(unix, not(target_os = "macos")))]
        if full {
            crate::display::begin_full_x11(&window);
        }
        let shown = self.equip(window, false)?;
        #[cfg(windows)]
        shown.gpu.hurry(!self.glanced);
        Ok(shown)
    }

    /// Makes what a window is drawn with.
    ///
    /// `again` is for one that had a canvas until the driver restarted, and may
    /// have to wait for the next.
    fn equip(&mut self, window: Arc<Window>, again: bool) -> Result<Shown, String> {
        let scale = window.scale_factor() as f32;
        let letters = std::thread::spawn(move || ui::ready(scale));
        let display = Display::asked(&window);
        self.screen = window.current_monitor();
        self.core.display = display();
        times::step("what the screen is");
        let core = &mut self.core;
        // Of a window that is seen for the first time.
        #[cfg(windows)]
        let (glance, first) = (RefCell::new(None), self.restarts.is_empty());
        #[cfg(windows)]
        if first {
            // Before the driver is there, nothing else can be done.
            core.wait_for_first(|_| gpu::there());
            glance.replace(core.glance(&window));
            // Whoever waits for a picture longer than that may press a key.
            if glance.borrow().is_none() {
                core.fronted |= crate::display::front(&window);
            }
        }
        let early = gpu::early(&window);
        let (settings, display) = (core.settings.clone(), core.display.clone());
        let wish = Wish {
            settings: &settings,
            display: &display,
            full_screen: core.full_screen,
        };
        let on = match !self.on_surface && gpu::canvas_wanted(&wish) {
            true if again => On::OnlyCanvas,
            true => On::Canvas,
            false => On::Surface,
        };
        let look = |route: &gpu::Route| {
            #[cfg(windows)]
            if first && glance.borrow().is_none() {
                glance.replace(core.glance(&window));
            }
            core.look(route)
        };
        let on_it = Arc::clone(&window);
        #[cfg(windows)]
        let gpu = Gpu::new(on_it, &wish, on, early, &glance, look)?;
        #[cfg(not(windows))]
        let gpu = Gpu::new(on_it, &wish, on, early, look)?;
        #[cfg(windows)]
        {
            self.glanced |= glance.into_inner().is_some();
            core.sketch = None;
        }
        times::step("the graphics card set up");
        self.on_surface |= !gpu.has_canvas();
        core.no_canvas = gpu.no_canvas.clone().or(core.no_canvas.take());
        core.drawn_with(&gpu);
        let letters = letters.join().map_err(|_| "it can't draw letters")?;
        let (context, letters) = letters;
        times::step("letters");
        let egui = egui_winit::State::new(
            context,
            egui::ViewportId::ROOT,
            &window,
            Some(scale),
            Some(Theme::Dark),
            Some(ui::LETTERS),
        );
        Ok(Shown {
            window,
            gpu,
            egui,
            letters,
        })
    }

    /// Once the graphics driver has restarted, draws on with what it is now.
    /// The pictures read so far stay, and so do the place and the zoom.
    fn renew(&mut self, events: &ActiveEventLoop) {
        /// So many within a minute, and it is this picture or this app that
        /// brings the driver down. Windows itself gives up at five.
        const MOST: usize = 3;
        let Some(Shown {
            window, gpu, egui, ..
        }) = self.shown.take()
        else {
            return;
        };
        let had_canvas = gpu.has_canvas();
        if had_canvas && gpu.no_canvas.is_some() {
            self.core.no_canvas = gpu.no_canvas.clone();
            self.on_surface = true;
        }
        // A window can be drawn on by one at a time. wgpu may panic over what a
        // lost device leaves undone.
        let _ = catch_unwind(AssertUnwindSafe(|| drop((gpu, egui))));
        self.restarts
            .retain(|at| at.elapsed() < Duration::from_secs(60));
        self.restarts.push(Instant::now());
        let mut made = Err("it has done so several times within a minute".into());
        if self.restarts.len() <= MOST {
            // A new driver may take a moment to be there.
            for i in 0..10 {
                let again = had_canvas && i < 5;
                let anew = AssertUnwindSafe(|| self.equip(Arc::clone(&window), again));
                made = catch_unwind(anew)
                    .unwrap_or_else(|_| Err("the driver fails as it is being set up".into()));
                if made.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        match made {
            Ok(shown) => {
                self.shown = Some(shown);
                self.adapt();
            }
            Err(why) => {
                let what = "The graphics driver doesn't let lightcheck go on drawing";
                self.trouble = Some(format!("{what}: {why}"));
                events.exit();
            }
        }
    }

    /// What a key asks for. `ui::keys` has the list of them for people.
    pub fn meant(
        core: &Core,
        modifiers: ModifiersState,
        key: &Pressed,
        repeat: bool,
    ) -> Option<Act> {
        let command = if cfg!(target_os = "macos") {
            modifiers.super_key()
        } else {
            modifiers.control_key()
        };
        let act = match key {
            Pressed::Named(named) => match named {
                NamedKey::Space if core.ui.chooses() => Act::Choose,
                NamedKey::ArrowRight
                | NamedKey::ArrowDown
                | NamedKey::Space
                | NamedKey::BrowserForward => Act::Go(1),
                // The key a Mac calls delete, with command as in Finder.
                NamedKey::Backspace if command => Act::Trash,
                NamedKey::Delete => Act::Trash,
                NamedKey::ArrowLeft
                | NamedKey::ArrowUp
                | NamedKey::Backspace
                | NamedKey::BrowserBack => Act::Go(-1),
                NamedKey::PageDown => App::page_or_go(core, 1),
                NamedKey::PageUp => App::page_or_go(core, -1),
                NamedKey::Home => Act::First,
                NamedKey::End => Act::Last,
                NamedKey::Escape => Act::Close,
                NamedKey::F11 | NamedKey::Enter => Act::FullScreen,
                NamedKey::F1 => Act::Keys,
                _ => return None,
            },
            Pressed::Character(text) => match (text.to_lowercase().as_str(), command) {
                ("o", _) => Act::Open,
                (",", true) | ("s", false) => Act::Settings,
                ("?", _) => Act::Keys,
                ("q" | "w", true) => Act::Leave,
                #[cfg(target_os = "macos")]
                ("m", true) => Act::Minimize,
                ("+" | "=", _) => Act::ZoomIn,
                ("-", _) => Act::ZoomOut,
                ("0", _) => Act::Fit,
                ("1", _) => Act::FullSize,
                ("f", _) => Act::FullScreen,
                ("r", false) => Act::Rotate {
                    clockwise: !modifiers.shift_key(),
                },
                ("i", _) => Act::Info,
                ("p", false) => Act::Preview,
                ("g", false) => Act::Warn,
                ("t", false) => Act::Pattern,
                ("e", _) => Act::Convert,
                ("c", true) => Act::Copy,
                _ => return None,
            },
            _ => return None,
        };
        // Held a little too long, a key does only what it does once: what it
        // opens would be shut again, and a second picture in the bin.
        let steps = matches!(act, Act::Go(_) | Act::Page(_) | Act::ZoomIn | Act::ZoomOut);
        (steps || !repeat).then_some(act)
    }

    /// Through a file's own pictures while there are more, and then on.
    fn page_or_go(core: &Core, by: isize) -> Act {
        match core.page(by) {
            Some(_) => Act::Page(by),
            None => Act::Go(by),
        }
    }

    fn wheel(&mut self, delta: MouseScrollDelta, phase: TouchPhase, events: &ActiveEventLoop) {
        const GLIDE: Duration = Duration::from_millis(50);
        let frame = self.frame();
        let at = self.core.pointer;
        let zooms = self.modifiers.control_key() || self.modifiers.super_key();
        match delta {
            MouseScrollDelta::LineDelta(x, y) => {
                let (across, by) = if !cfg!(target_os = "macos") {
                    self.tilts.take([-x, -y], Instant::now())
                } else if x.abs() > y.abs() {
                    // A touchpad's come in points there, so this is a wheel.
                    (true, self.turned.take(-x))
                } else {
                    (false, 0)
                };
                let browses = self.core.settings.wheel == Wheel::Browse && !zooms;
                if across || browses {
                    let by = if across { by } else { self.turned.take(-y) };
                    if by != 0 {
                        self.act(Act::Go(by), events);
                    }
                } else {
                    self.core
                        .zoom_by(1.25f64.powf(f64::from(y).clamp(-4.0, 4.0)), at, frame);
                }
            }
            MouseScrollDelta::PixelDelta(by) => {
                let scale = self.scale();
                let place = self.core.place(frame);
                let larger = place.is_some_and(|p| {
                    p.size[0] * p.scale > frame.w + 1.0 || p.size[1] * p.scale > frame.h + 1.0
                });
                // On a Mac, pinching zooms.
                let climbed = if cfg!(target_os = "macos") {
                    None
                } else {
                    let by = [by.x / scale, by.y / scale];
                    self.climb.take(by, phase, !larger && !self.swipe.1)
                };
                if zooms || climbed.is_some() {
                    let by = climbed.unwrap_or(by.y / scale);
                    self.core.zoom_by((by / 200.0).exp(), at, frame);
                } else if larger {
                    if let Some(place) = place {
                        self.core.view.pan([by.x, by.y], place, frame);
                    }
                } else {
                    if phase == TouchPhase::Started {
                        let glides = self.let_go.is_some_and(|at| at.elapsed() < GLIDE);
                        if !glides {
                            self.swipe = (0.0, false);
                        }
                        self.let_go = None;
                        self.gliding = glides;
                    }
                    self.swipe.0 += by.x / scale;
                    if !self.swipe.1 && self.swipe.0.abs() > SWIPE {
                        self.swipe.1 = true;
                        let on = if self.swipe.0 < 0.0 { 1 } else { -1 };
                        self.act(Act::Go(on), events);
                    }
                    if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        self.let_go = (!self.gliding).then(Instant::now);
                        self.gliding = false;
                        // Only on a Mac does it glide on. Under Wayland the
                        // next one may not say that it starts.
                        if !cfg!(target_os = "macos") {
                            self.swipe = (0.0, false);
                        }
                    }
                }
            }
        }
        self.redraw();
    }

    /// A finger on the screen, or a pen on it or just above it.
    fn touch(&mut self, touch: Touch, events: &ActiveEventLoop) {
        let (scale, frame) = (self.scale(), self.frame());
        let at = [touch.location.x, touch.location.y];
        self.core.pointer = at;
        let fits = self.core.place(frame).is_none_or(|p| {
            p.size[0] * p.scale <= frame.w + 1.0 && p.size[1] * p.scale <= frame.h + 1.0
        });
        let at = at.map(|v| v / scale);
        let there = egui::pos2(at[0] as f32, at[1] as f32);
        let taken = self.shown.as_ref().is_some_and(|shown| {
            let layer = shown.egui.egui_ctx().layer_id_at(there);
            layer.is_some_and(|layer| layer.order != egui::Order::Background)
        });
        // One that comes down on a button or a panel stays theirs.
        if touch.phase == TouchPhase::Started && (taken || at[0] * scale > frame.x + frame.w) {
            return;
        }
        let now = Instant::now();
        match self.touches.take((touch.phase, touch.id, at), fits, now) {
            Some(does) => self.touched(does, events),
            // A pen in the air is like a mouse.
            None if self.touches.fingers() == 0 && touch.phase != TouchPhase::Cancelled => {
                self.core.ui.moved();
            }
            None => {}
        }
        self.core.ui.dragging = self.touches.moving();
        self.redraw();
    }

    fn touched(&mut self, does: Does, events: &ActiveEventLoop) {
        let (scale, frame) = (self.scale(), self.frame());
        let pixels = |at: [f64; 2]| at.map(|v| v * scale);
        let core = &mut self.core;
        match does {
            Does::Move(by) => core.pan(pixels(by), frame),
            Does::Zoom { by, at, gone } => {
                core.zoom_by(by, pixels(at), frame);
                core.pan(pixels(gone), frame);
            }
            Does::Go(by) => self.act(Act::Go(by), events),
            Does::Tap => core.ui.moved(),
            Does::TapTwice(at) => core.fit_or_full(pixels(at), frame),
            Does::Hold(at) => {
                self.core.pointer = pixels(at);
                self.button(MouseButton::Right, true, events);
                self.core.ui.rests = true;
            }
        }
    }

    fn button(&mut self, button: MouseButton, pressed: bool, events: &ActiveEventLoop) {
        const TWICE: Duration = Duration::from_millis(400);
        let at = self.core.pointer;
        match asked_by(button, pressed, self.modifiers) {
            Some(Press::Hold) => {
                let near = |a: [f64; 2]| (a[0] - at[0]).hypot(a[1] - at[1]) < 6.0;
                if self
                    .click
                    .take()
                    .is_some_and(|(when, a)| when.elapsed() < TWICE && near(a))
                {
                    self.core.fit_or_full(at, self.frame());
                } else {
                    self.click = Some((Instant::now(), at));
                    self.dragging = Some(at);
                }
            }
            Some(Press::LetGo) => self.dragging = None,
            Some(Press::Menu) if self.core.pattern.is_none() => {
                let scale = self.scale();
                let at = at.map(|v| (v / scale) as f32);
                self.core.ui.open_menu(at.into());
            }
            Some(Press::Does(act)) => self.act(act, events),
            _ => {}
        }
        self.core.ui.dragging = self.dragging.is_some();
        self.redraw();
    }
}

/// A picture for the clipboard, where everyone takes it for sRGB.
fn for_clipboard(picture: &Picture, quarters: u8) -> Result<arboard::ImageData<'static>, String> {
    let plan = Plan {
        depth: Some(Depth::Eight),
        space: Space::Named(Named::Srgb),
        ..Plan::new("png")
    };
    // Of a moving picture, only the first is copied.
    let kind = write::Kind {
        moves: false,
        ..*write::find(&plan.format).expect("it is one of the formats")
    };
    let never = AtomicBool::new(false);
    let sheet = Sheet::new(picture, &plan, &kind, quarters, &never)?;
    let (samples, all) = (sheet.eight()?, sheet.size[0] * sheet.size[1]);
    let mut bytes = Vec::with_capacity(all * 4);
    match sheet.channels {
        4 => bytes.extend_from_slice(samples),
        n => {
            let pixels = samples.chunks_exact(n);
            bytes.extend(pixels.flat_map(|p| [p[0], p[n / 2], p[n - 1], 255]));
        }
    }
    Ok(arboard::ImageData {
        width: sheet.size[0],
        height: sheet.size[1],
        bytes: bytes.into(),
    })
}

fn copy(picture: &Picture, quarters: u8) -> Result<(), String> {
    let image = for_clipboard(picture, quarters)?;
    let clipboard = arboard::Clipboard::new();
    let done = clipboard.and_then(|mut clipboard| clipboard.set_image(image));
    done.map_err(|why| why.to_string())
}

/// Has the window say something that came of what a thread did.
fn says(proxy: &EventLoopProxy<Event>) -> impl Fn(String) + Send + 'static {
    let proxy = proxy.clone();
    move |text| {
        let _ = proxy.send_event(Event::Say(text));
    }
}

/// What a button of the mouse asks for.
#[derive(PartialEq, Debug)]
enum Press {
    /// To take hold of the picture, or its second click to zoom.
    Hold,
    LetGo,
    Menu,
    Does(Act),
}

fn asked_by(button: MouseButton, pressed: bool, modifiers: ModifiersState) -> Option<Press> {
    // The touchpads and mice of a Mac may have but one button. What it has
    // hold of it lets go of, whichever keys are down by then.
    let right = cfg!(target_os = "macos") && modifiers.control_key();
    Some(match (button, pressed) {
        (MouseButton::Left, false) => Press::LetGo,
        (MouseButton::Left, true) if !right => Press::Hold,
        (MouseButton::Left | MouseButton::Right, true) => Press::Menu,
        (MouseButton::Back, true) => Press::Does(Act::Go(-1)),
        (MouseButton::Forward, true) => Press::Does(Act::Go(1)),
        (MouseButton::Middle, true) => Press::Does(Act::FullScreen),
        _ => return None,
    })
}

/// Pixels of a screen in what places are counted in over all of them. On a Mac
/// that is points, as each screen there has a scale of its own, which winit
/// multiplies whatever is on it by.
fn counted<const N: usize>(pixels: [i32; N], scale: f64) -> [f64; N] {
    let unit = if cfg!(target_os = "macos") {
        scale
    } else {
        1.0
    };
    pixels.map(|v| f64::from(v) / unit)
}

/// The place of a window, counted so.
fn position([x, y]: [i32; 2]) -> Position {
    if cfg!(target_os = "macos") {
        LogicalPosition::new(x, y).into()
    } else {
        PhysicalPosition::new(x, y).into()
    }
}

/// Where a screen is and how large, counted so.
fn area(screen: &MonitorHandle) -> [f64; 4] {
    let (at, size) = (screen.position(), screen.size());
    let all = [at.x, at.y, size.width as i32, size.height as i32];
    counted(all, screen.scale_factor())
}

/// The screen that a window would be on, or most of it, if enough of its top
/// were in sight to take hold of.
fn screen_of(placed: &Placed, screens: &[[f64; 4]]) -> Option<usize> {
    let [left, top] = [placed.x, placed.y].map(f64::from);
    let [right, bottom] = [left + f64::from(placed.w), top + f64::from(placed.h)];
    let seen = |&[x, y, w, h]: &[f64; 4]| {
        let held =
            left + 100.0 < x + w && right - 100.0 > x && top >= y - 10.0 && top + 50.0 < y + h;
        held.then(|| (right.min(x + w) - left.max(x)) * (bottom.min(y + h) - top.max(y)))
    };
    let seen = screens.iter().map(seen).enumerate();
    let seen = seen.filter_map(|(i, seen)| Some((i, seen?)));
    seen.max_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

impl ApplicationHandler<Event> for App {
    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            self.wake_at = None;
            self.redraw();
        }
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.shown.is_some() {
            return;
        }
        let early = self.early.take();
        self.open(early.unwrap_or_default());
        match self.make_window(events) {
            Ok(shown) => {
                #[cfg(target_os = "macos")]
                {
                    crate::finder::quit_closes(&shown.window);
                    let proxy = self.proxy.clone();
                    crate::finder::out_of_full_screen(&shown.window, move || {
                        let _ = proxy.send_event(Event::Windowed);
                    });
                }
                self.shown = Some(shown);
                // Without a screen, as with the lid closed, macOS has nothing
                // to fill, and never says that it is over either.
                if cfg!(target_os = "macos")
                    && let Some(shown) = &self.shown
                    && shown.window.fullscreen().is_none()
                {
                    self.put_back();
                }
            }
            Err(why) => {
                self.trouble = Some(format!("It can't open a window: {why}"));
                events.exit();
                return;
            }
        }
        if cfg!(target_os = "macos") {
            self.core.arrived();
        } else {
            // The window is not to be seen without it, but an empty one is better
            // than none.
            const MOST: Duration = Duration::from_millis(400);
            self.core.wait_for_first(|so_far| so_far > MOST);
        }
        self.title();
        self.draw(events);
        #[cfg(not(windows))]
        if let Some(shown) = &self.shown {
            // Shown only now that it has something in it.
            shown.window.set_visible(true);
        }
        #[cfg(windows)]
        {
            // Seen from the next frame on, after all that Windows still has to
            // say about its size.
            self.covered = Some(Instant::now());
            self.redraw();
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, event: Event) {
        match event {
            Event::Loaded => {
                if self.core.arrived() {
                    self.redraw();
                }
            }
            Event::Open(files) => {
                self.open(files);
                if let Some(shown) = &self.shown {
                    // From the Dock too, where it would stay otherwise.
                    shown.window.set_minimized(false);
                    shown.window.focus_window();
                }
                self.redraw();
            }
            Event::Found(found) => {
                self.found(found);
                self.redraw();
            }
            #[cfg(windows)]
            Event::Brought => {
                self.core.join(self.brought.take());
                self.title();
                self.redraw();
            }
            #[cfg(windows)]
            Event::Taken(finger) => {
                let Some(shown) = &self.shown else { return };
                let (window, at) = (shown.window.id(), self.core.pointer);
                let taken = Touch {
                    device_id: winit::event::DeviceId::dummy(),
                    phase: TouchPhase::Cancelled,
                    location: at.into(),
                    force: None,
                    id: finger,
                };
                // The way of the others, as the panels follow them too.
                self.window_event(events, window, WindowEvent::Touch(taken));
            }
            Event::Listed(path, order, files) => {
                self.listing = false;
                if let Some(current) = self.core.listed(path, order, files) {
                    self.list(current);
                }
                self.redraw();
            }
            Event::Standing(standing) => {
                self.core.ui.standing = standing;
                self.redraw();
            }
            #[cfg(windows)]
            Event::Screen(display, asks) => {
                if asks == self.asks && display != self.core.display {
                    self.core.display = display;
                    self.adapt();
                }
            }
            #[cfg(target_os = "macos")]
            Event::Windowed => self.put_back(),
            #[cfg(target_os = "macos")]
            Event::Screens => {
                if self
                    .shown
                    .as_ref()
                    .is_some_and(|shown| shown.gpu.outdated())
                {
                    self.redraw();
                }
            }
            Event::Say(text) => {
                self.core.ui.say(text);
                self.redraw();
            }
            Event::Converted => {
                self.core.remember();
                self.core.tell();
                let core = &self.core;
                // Those next to the originals are now in the folder too.
                if core.whole
                    && core
                        .batch
                        .as_ref()
                        .is_some_and(|batch| batch.over() && !batch.done().made.is_empty())
                    && core.settings.convert_to.is_none()
                    && let Some(path) = core.files.get(core.index)
                {
                    self.list(path.clone());
                }
                self.redraw();
            }
        }
        let _ = events;
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(shown) = &mut self.shown else { return };
        // macOS says that it is over only after the last change of size.
        let now = shown.window.fullscreen().is_some();
        if now != self.core.full_screen {
            self.core.full_screen = now;
            if !now && !cfg!(target_os = "macos") {
                self.put_back();
            }
            self.adapt();
        }
        let Some(shown) = &mut self.shown else { return };
        if event == WindowEvent::RedrawRequested {
            self.draw(events);
            #[cfg(windows)]
            self.uncover();
            return;
        }
        let response = shown.egui.on_window_event(&shown.window, &event);
        if response.repaint {
            shown.window.request_redraw();
        }
        let over = shown.egui.egui_ctx().is_pointer_over_egui();
        let taken = matches!(&event, WindowEvent::KeyboardInput { event, .. }
            if ui::takes(shown.egui.egui_ctx(), &event.logical_key));
        match event {
            WindowEvent::CloseRequested => self.leave(events),
            WindowEvent::Resized(_) => {
                self.note_place();
                self.redraw();
            }
            WindowEvent::Moved(_) => {
                self.note_place();
                // Dragged to another screen, which has other colours.
                if let Some(shown) = &self.shown
                    && shown.window.current_monitor() != self.screen
                {
                    self.ask_screen(None);
                }
            }
            // All of this was found out just now, for a window that nobody has
            // seen yet and that is to be.
            #[cfg(windows)]
            WindowEvent::Focused(true)
                if std::mem::take(&mut self.core.fronted) || self.covered.is_some() => {}
            // The profile of a screen, or HDR, may have been switched in the
            // meantime.
            WindowEvent::Focused(true) => {
                if self.catch_up() {
                    self.adapt();
                }
                self.ask_screen(None);
                // So may the pictures, by a program for editing them, and there
                // may be more of them.
                self.core.loader.look_again();
                // And so may the apps that formats open with, in the system's
                // settings.
                if self.core.ui.standing.is_some() {
                    self.stand(None);
                }
                let core = &self.core;
                if core.whole
                    && !self.listing
                    && let Some(path) = core.files.get(core.index)
                {
                    self.list(path.clone());
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => self.ask_screen(None),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::Occluded(false) => self.redraw(),
            WindowEvent::DroppedFile(path) => self.dropped.push(path),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed && !taken => {
                let key = latin(&event.logical_key, event.physical_key);
                // No keyboard has these, and tests/window.rs can't do this from
                // outside.
                #[cfg(debug_assertions)]
                match key {
                    Pressed::Named(NamedKey::F23) => {
                        if let Some(shown) = &self.shown {
                            shown.gpu.lose();
                        }
                        self.redraw();
                    }
                    Pressed::Named(NamedKey::F24) => panic!("asked for by a key"),
                    _ => {}
                }
                if let Some(act) = App::meant(&self.core, self.modifiers, &key, event.repeat)
                    && (!event.repeat || self.core.again(&act))
                {
                    self.act(act, events);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released => {
                self.core.rest();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.look_again();
                let at = [position.x, position.y];
                self.core.pointer = at;
                self.core.ui.moved();
                if let Some(from) = self.dragging {
                    let frame = self.frame();
                    if let Some(place) = self.core.place(frame) {
                        self.core
                            .view
                            .pan([at[0] - from[0], at[1] - from[1]], place, frame);
                    }
                    self.dragging = Some(at);
                }
                self.redraw();
            }
            WindowEvent::Touch(touch) => self.touch(touch, events),
            WindowEvent::Focused(false) => {
                // Nobody says any more when a key is let go of.
                self.core.rest();
                self.touches.forget();
                self.core.ui.dragging = self.dragging.is_some();
            }
            WindowEvent::CursorLeft { .. } => {
                self.core.ui.left();
                self.redraw();
            }
            WindowEvent::MouseWheel { delta, phase, .. } if !over => {
                self.wheel(delta, phase, events)
            }
            WindowEvent::MouseInput { state, button, .. }
                if !over || state == ElementState::Released =>
            {
                self.button(button, state == ElementState::Pressed, events);
            }
            WindowEvent::PinchGesture { delta, .. } if !over && delta.is_finite() => {
                let (at, frame) = (self.core.pointer, self.frame());
                self.core.zoom_by((1.0 + delta).clamp(0.5, 2.0), at, frame);
                self.redraw();
            }
            WindowEvent::DoubleTapGesture { .. } if !over => {
                self.core.fit_or_full(self.core.pointer, self.frame());
                self.redraw();
            }
            _ => {}
        }
    }

    /// Also when macOS quits the app, which it does without closing the window.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        if let Some(batch) = &self.core.batch {
            // What is just being written would stay behind unfinished.
            batch.stop();
            let since = Instant::now();
            while !batch.over() && since.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.copying.take().map(JoinHandle::join);
        // Brought just as this one was leaving, they get a window of their own.
        #[cfg(windows)]
        if let late @ [_, ..] = &self.brought.close()[..]
            && self.trouble.is_none()
            && let Ok(app) = std::env::current_exe()
        {
            let _ = std::process::Command::new(app).args(late).spawn();
        }
        // Where that can't be, the next start takes as long as this one.
        #[cfg(windows)]
        let _ = crate::compiled::save();
        let settings = &mut self.core.settings;
        if let Some(placed) = self.placed {
            settings.window = Some(placed);
        }
        let _ = if self.unsaved {
            settings.save()
        } else {
            settings.save_place()
        };
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        // Whatever becomes of that frame, the window is seen.
        #[cfg(windows)]
        if let Some(since) = self.covered {
            const MOST: Duration = Duration::from_millis(200);
            if since.elapsed() > MOST {
                self.uncover();
            } else {
                let then = since + MOST;
                self.wake_at = Some(self.wake_at.map_or(then, |at| at.min(then)));
            }
        }
        if !self.dropped.is_empty() {
            let dropped = std::mem::take(&mut self.dropped);
            self.open(dropped);
            self.redraw();
        }
        if let Some(does) = self.touches.held(Instant::now()) {
            self.touched(does, events);
        }
        if self.prepare() {
            // Nothing else says so while there is no waiting.
            if self.wake_at.is_some_and(|at| at <= Instant::now()) {
                self.wake_at = None;
                self.redraw();
            }
            return events.set_control_flow(ControlFlow::Poll);
        }
        let wake_at = self.wake_at.into_iter().chain(self.touches.rests_until());
        events.set_control_flow(
            wake_at
                .min()
                .map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
        );
    }
}

/// The key as a Latin keyboard would have it, where the layout in use has
/// letters of another script on it.
fn latin(key: &Pressed, place: PhysicalKey) -> Pressed {
    use KeyCode::*;
    let foreign = matches!(key, Pressed::Character(text) if !text.is_ascii());
    let PhysicalKey::Code(code) = place else {
        return key.clone();
    };
    let letter = match code {
        KeyO => "o",
        KeyS => "s",
        KeyQ => "q",
        KeyW => "w",
        KeyF => "f",
        KeyR => "r",
        KeyI => "i",
        KeyP => "p",
        KeyG => "g",
        KeyT => "t",
        KeyE => "e",
        KeyC => "c",
        Digit0 => "0",
        Digit1 => "1",
        _ => return key.clone(),
    };
    if foreign {
        Pressed::Character(letter.into())
    } else {
        key.clone()
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || a.file_name() == b.file_name()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::{About, Full, Level};

    /// A picture of this size, or a small one until it is there.
    fn blank(size: [usize; 2], real: Option<[usize; 2]>) -> Picture {
        let light = vec![Default::default(); size[0] * size[1]];
        let full = Full::Light(Level { size, light });
        let mut picture = Picture::new(size, Source::named(Named::Srgb), full, About::default());
        picture.real = real;
        picture
    }

    #[test]
    fn a_folder_is_listed_again_for_another_order_and_a_selection_is_not() {
        let mut core = Core::new(Settings::default(), || {});
        let one = PathBuf::from("1.jpg");
        (core.files, core.whole) = (vec![one.clone()], true);
        core.settings.order = Order::Name;
        assert_eq!(core.out_of_order(Order::Name), None);
        core.settings.order = Order::Newest;
        assert_eq!(core.out_of_order(Order::Name), Some(one));
        core.whole = false;
        assert_eq!(core.out_of_order(Order::Name), None);
    }

    #[test]
    fn only_pictures_open_in_full_screen_and_those_still_looked_for() {
        let mut core = Core::new(Settings::default(), || {});
        let mut begins = |full_screen, looking, files: &[&str]| {
            core.settings.full_screen = full_screen;
            core.looking = looking;
            core.files = files.iter().map(PathBuf::from).collect();
            core.begins_full()
        };
        assert!(begins(true, false, &["1.jpg"]) && begins(true, true, &[]));
        assert!(!begins(true, false, &[]) && !begins(false, true, &["1.jpg"]));
    }

    /// A laptop with two pixels to a point, and a screen beside or above it with
    /// one. winit gives a place in pixels of the screen it is on, and takes one
    /// for whichever screen the window is on by then.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_window_comes_back_to_its_screen_whatever_the_scale_of_each() {
        const LAPTOP: [i32; 4] = [0, 0, 1440, 900];
        let right = [1440, -90, 1920, 1080];
        let left = [-1920, 0, 1920, 1080];
        let above = [-200, -1080, 1920, 1080];
        for other in [right, left, above] {
            let screens = [(LAPTOP, 2), (other, 1)];
            let pixels = |(points, scale): ([i32; 4], i32)| points.map(|v| v * scale);
            let areas = screens.map(|screen| counted(pixels(screen), f64::from(screen.1)));
            assert_eq!(areas, [LAPTOP, other].map(|screen| screen.map(f64::from)));
            for (i, (screen, scale)) in screens.into_iter().enumerate() {
                let at = [screen[0] + 130, screen[1] + 40];
                let noted = counted(at.map(|v| v * scale), f64::from(scale));
                assert_eq!(noted, at.map(f64::from));
                let placed = Placed {
                    x: at[0],
                    y: at[1],
                    w: 900,
                    h: 600,
                    maximized: false,
                    inside: None,
                };
                assert_eq!(screen_of(&placed, &areas), Some(i), "{other:?}");
                for scale in [1.0, 2.0] {
                    let back = position(at).to_logical::<i32>(scale);
                    assert_eq!([back.x, back.y], at);
                }
            }
        }
    }

    #[test]
    fn a_window_that_nobody_could_take_hold_of_gets_another_place() {
        let screens = [[0.0, 0.0, 1440.0, 900.0], [1440.0, 0.0, 1920.0, 1080.0]];
        let on = |x, y| {
            let placed = Placed {
                x,
                y,
                w: 900,
                h: 600,
                maximized: false,
                inside: None,
            };
            screen_of(&placed, &screens)
        };
        // On two at once, it is on the one with more of it.
        assert_eq!([on(900, 50), on(1100, 50)], [Some(0), Some(1)]);
        assert_eq!([on(1100, 950), on(-700, 50)], [Some(1), Some(0)]);
        for (x, y) in [(-850, 50), (3300, 50), (100, -40), (100, 880)] {
            assert_eq!(on(x, y), None, "{x} {y}");
        }
    }

    #[test]
    fn a_folder_is_converted_without_what_was_made_from_it() {
        let mut core = Core::new(Settings::default(), || {});
        core.ui.which = Which::All;
        core.files = ["1.cr2", "1.jpg", "2.cr2"].map(PathBuf::from).to_vec();
        core.made.insert("1.jpg".into(), "1.cr2".into());
        let jobs =
            |core: &Core| -> Vec<PathBuf> { core.jobs().into_iter().map(|job| job.from).collect() };
        assert_eq!(jobs(&core), ["1.cr2", "2.cr2"].map(PathBuf::from));
        // On its own, as in a folder of new files, it is as good as any other.
        core.files.remove(0);
        assert_eq!(jobs(&core), ["1.jpg", "2.cr2"].map(PathBuf::from));
    }

    #[test]
    fn those_chosen_are_converted_in_the_order_of_the_list() {
        let mut core = Core::new(Settings::default(), || {});
        core.files = ["1.tif", "2.tif", "3.tif"].map(PathBuf::from).to_vec();
        core.ui.which = Which::Chosen;
        // One of another folder doesn't count.
        for file in ["3.tif", "1.tif", "9.tif"] {
            core.ui.list.tick(file.as_ref());
        }
        // Chosen by hand, one that was made here is as good as any other.
        core.made.insert("3.tif".into(), "1.tif".into());
        let jobs: Vec<PathBuf> = core.jobs().into_iter().map(|job| job.from).collect();
        assert_eq!(jobs, ["1.tif", "3.tif"].map(PathBuf::from));
    }

    #[test]
    fn a_picture_is_copied_as_it_is_seen() {
        let sheet = |channels| write::trial::sheet([3, 2], channels, 8, |i| i * 10);
        for (format, channels) in [("png", 1), ("png", 3), ("png", 4)] {
            let encode = write::find(format).unwrap().encode;
            let sheet = sheet(channels);
            let file = encode(&sheet, &Plan::new(format), &AtomicBool::new(false)).unwrap();
            let picture = crate::read::trial::picture(file, format, 0);
            let image = for_clipboard(&picture, 1).unwrap();
            assert_eq!((image.width, image.height), (2, 3));
            // What was at the bottom left is at the top left now.
            let first = 3 * channels * 10;
            let first = [0, 1, 2]
                .map(|c: usize| c.min(channels - 1))
                .map(|c| (first + c * 10) as u8);
            assert_eq!(image.bytes[..3], first, "{channels}");
            assert_eq!(image.bytes.len(), 2 * 3 * 4);
        }
    }

    /// Until a file is there, nothing says how many pages it has, and those of
    /// the one still on the screen are no guide to it.
    #[test]
    fn a_page_key_counts_from_what_was_asked_for_last() {
        let mut core = Core::new(Settings::default(), || {});
        core.files = ["cbz-pages.cbz", "exr-zip-parts.exr"]
            .map(|name| Path::new("testdata").join(name))
            .to_vec();
        core.go_to(0, 0);
        let began = Instant::now();
        while core.shown.is_none() {
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "{:?}",
                core.failed
            );
            core.arrived();
            std::thread::sleep(Duration::from_millis(1));
        }
        let press = |core: &mut Core, key| {
            let key = Pressed::Named(key);
            match App::meant(core, ModifiersState::empty(), &key, false) {
                Some(Act::Page(by)) => core.turn_page(by),
                Some(Act::Go(by)) => core.go(by),
                other => panic!("{other:?}"),
            }
            (core.index, core.asked.as_ref().unwrap().page)
        };
        // Pressed faster than the pages come, each press counts.
        assert_eq!(press(&mut core, NamedKey::PageDown), (0, 1));
        assert_eq!(press(&mut core, NamedKey::PageDown), (0, 2));
        assert_eq!(press(&mut core, NamedKey::PageUp), (0, 1));
        // One of them that can't be read is no end to the others.
        let key = core.asked.clone().unwrap();
        let seen = core.page_seen().unwrap();
        core.put(key, Loaded::Failed("damaged".into()));
        assert_eq!(core.page_seen(), Some((2, seen.1)), "nor to their buttons");
        assert_eq!(press(&mut core, NamedKey::PageDown), (0, 2));
        assert_eq!(press(&mut core, NamedKey::PageUp), (0, 1));
        core.asked = Some(Key {
            path: core.files[1].clone(),
            page: 0,
        });
        assert_eq!(core.page(1), None, "the pages are another file's");
    }

    #[test]
    fn space_chooses_a_picture_while_there_is_a_list_to_choose_from() {
        let mut core = Core::new(Settings::default(), || {});
        let space = Pressed::Named(NamedKey::Space);
        let meant = |core: &Core, repeat| App::meant(core, ModifiersState::empty(), &space, repeat);
        core.ui.toggle(ui::Side::Convert);
        assert_eq!(meant(&core, true), Some(Act::Go(1)));
        core.ui.list.open = true;
        assert_eq!(meant(&core, false), Some(Act::Choose));
        assert_eq!(meant(&core, true), None, "it would come and go");
        core.ui.close();
        assert_eq!(core.ui.side, Some(ui::Side::Convert), "only the list");
        assert_eq!(meant(&core, false), Some(Act::Go(1)));
        core.ui.close();
        assert_eq!(core.ui.side, None);
    }

    #[test]
    fn what_is_picked_together_is_one_list_without_the_folder() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut core = Core::new(Settings::default(), || {});
        core.picked = paths(&["p/9.jpg"]);
        core.files = paths(&["p/1.jpg", "p/9.jpg", "p/10.jpg", "p/x.jpg"]);
        (core.index, core.whole) = (1, true);
        // Double-clicked twice, it is still one picture and its folder.
        core.join(paths(&["p/9.jpg"]));
        assert_eq!((core.files.len(), core.index, core.whole), (4, 1, true));
        core.join(paths(&["p/10.jpg", "q/1.jpg", "p/9.jpg"]));
        assert_eq!(core.files, paths(&["q/1.jpg", "p/9.jpg", "p/10.jpg"]));
        assert_eq!((core.index, core.whole), (1, false));
        core.go(1);
        core.join(paths(&["p/2.jpg"]));
        assert_eq!(core.files.len(), 4);
        assert_eq!(core.files[core.index], PathBuf::from("p/10.jpg"));
        // One has gone on to a neighbour before the others came.
        core.picked = paths(&["p/9.jpg"]);
        core.files = paths(&["p/9.jpg", "p/x.jpg"]);
        core.index = 1;
        core.join(paths(&["p/10.jpg"]));
        assert_eq!(core.files, paths(&["p/9.jpg", "p/10.jpg"]));
        assert_eq!(core.index, 0);
    }

    #[test]
    fn a_folder_that_was_listed_too_early_is_listed_once_more() {
        let paths = |names: [&str; 3]| names.map(PathBuf::from).to_vec();
        let (one, two) = (PathBuf::from("1.jpg"), PathBuf::from("2.jpg"));
        let mut core = Core::new(Settings::default(), || {});
        (core.files, core.whole) = (vec![two.clone()], true);
        core.settings.order = Order::Name;
        let up = paths(["1.jpg", "2.jpg", "3.jpg"]);
        let listed = core.listed(two.clone(), Order::Name, Ok(up.clone()));
        assert_eq!((listed, &core.files, core.index), (None, &up, 1));

        // Asked for another order before the folder is there.
        core.settings.order = Order::Newest;
        let listed = core.listed(two.clone(), Order::Name, Ok(up.clone()));
        assert_eq!((listed, &core.files), (Some(two.clone()), &up));
        let down = paths(["3.jpg", "2.jpg", "1.jpg"]);
        let listed = core.listed(two.clone(), Order::Newest, Ok(down.clone()));
        assert_eq!((listed, &core.files, core.index), (None, &down, 1));

        core.go(1);
        let listed = core.listed(two.clone(), Order::Newest, Ok(up.clone()));
        assert_eq!((listed, &core.files), (Some(one), &down));
        // What was picked by hand stays as it is.
        core.whole = false;
        let listed = core.listed(two, Order::Newest, Ok(up));
        assert_eq!((listed, &core.files), (None, &down));
    }

    #[test]
    fn a_picture_converted_there_and_back_is_still_one_to_convert() {
        let folder = std::env::temp_dir().join(format!("lightcheck-back-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let files = ["1.png", "1.bmp"].map(|name| folder.join(name));
        let sheet = write::trial::sheet([8, 8], 3, 8, |i| i);
        let encode = write::find("png").unwrap().encode;
        let png = encode(&sheet, &Plan::new("png"), &AtomicBool::new(false));
        std::fs::write(&files[0], png.unwrap()).unwrap();
        let mut core = Core::new(Settings::default(), || {});
        core.ui.which = Which::All;
        for (from, format) in [(&files[0], "bmp"), (&files[1], "png")] {
            core.files = vec![from.clone()];
            let work = Work {
                jobs: core.jobs(),
                plan: Plan::new(format),
                folder: None,
                untagged: Named::Srgb,
                spares: true,
            };
            let batch = Batch::start(work, || {});
            while !batch.over() {
                std::thread::yield_now();
            }
            assert_eq!(batch.done().made.len(), 1, "{:?}", batch.done().failed);
            core.batch = Some(batch);
            core.remember();
            // The panel says it, and the window where that is closed.
            for (side, said) in [(Some(ui::Side::Convert), false), (None, true)] {
                core.ui = ui::State::default();
                (core.ui.which, core.ui.side) = (Which::All, side);
                core.tell();
                assert_eq!(core.ui.said() == Some("Converting is over: 1 saved"), said);
            }
            std::fs::remove_file(from).unwrap();
        }
        std::fs::remove_dir_all(&folder).unwrap();
        core.files = files.to_vec();
        let jobs: Vec<PathBuf> = core.jobs().into_iter().map(|job| job.from).collect();
        assert_eq!(jobs, files[1..]);
    }

    #[test]
    fn what_is_read_anew_stays_where_it_was() {
        let mut core = Core::new(Settings::default(), || {});
        let frame = core.frame([800, 600], 1.0);
        let mut id = 0;
        let mut read = |size: [usize; 2], real: Option<[usize; 2]>| {
            let picture = blank(size, real);
            id += 1;
            let new = if real.is_some() {
                Loaded::Early(Arc::new(picture), id)
            } else {
                Loaded::Picture(Arc::new(picture), id)
            };
            let key = Key {
                path: "one".into(),
                page: 0,
            };
            core.put(key, new).then(|| {
                if id == 1 {
                    core.zoom_to(16.0, [400.0, 300.0], frame);
                }
                core.place(frame).unwrap().scale
            })
        };
        // A small one first, for one four times as wide, and zoomed in there.
        assert_eq!(read([40, 30], Some([160, 120])), Some(16.0));
        assert_eq!(read([160, 120], None), Some(16.0));
        // The file is saved anew, twice as large: the sharp one stays on until
        // the new one is there.
        assert_eq!(read([80, 60], Some([320, 240])), None);
        assert_eq!(read([320, 240], None), Some(8.0));
    }

    #[test]
    fn those_next_to_it_are_made_ready_for_where_they_will_be() {
        let folder = std::env::temp_dir().join(format!("lightcheck-near-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let files = [[40, 30], [900, 20], [7, 700]].map(|[w, h]: [u32; 2]| {
            let file = folder.join(format!("{w}.pgm"));
            let mut pgm = format!("P5 {w} {h} 255\n").into_bytes();
            pgm.resize(pgm.len() + (w * h) as usize, 90);
            std::fs::write(&file, pgm).unwrap();
            file
        });
        let mut core = Core::new(Settings::default(), || {});
        let frame = core.frame([800, 600], 1.0);
        core.quarters.insert(files[1].clone(), 1);
        core.files = files.to_vec();
        core.go(0);
        let began = Instant::now();
        while !core.arrived() && core.shown.is_none() || core.near(frame).len() < 2 {
            assert!(began.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
        }
        let near = core.near(frame);
        for ((_, id, place), by) in near.into_iter().zip([1, -2]) {
            core.go(by);
            let (_, shown) = core.shown.as_ref().unwrap().now();
            assert_eq!((shown, core.place(frame)), (id, Some(place)));
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_key_held_down_goes_on_once_each_picture_was_seen() {
        let mut core = Core::new(Settings::default(), || {});
        core.files = ["1.jpg", "2.jpg", "3.jpg"].map(PathBuf::from).to_vec();
        let next = Act::Go(1);
        let read = |core: &mut Core| {
            let key = core.asked.clone().unwrap();
            core.put(key, Loaded::Picture(Arc::new(blank([4, 3], None)), 7));
        };
        // These files aren't there, which the loader may have found already.
        let go = |core: &mut Core, by| {
            core.go(by);
            core.failed = None;
        };
        go(&mut core, 0);
        // However often it repeats, it is one step.
        assert!(!core.again(&next) && !core.again(&next));
        assert_eq!(core.drew(), None, "there is nothing on the screen");
        read(&mut core);
        assert_eq!(core.drew(), Some(Act::Go(1)));
        go(&mut core, 1);
        read(&mut core);
        assert_eq!(core.drew(), None, "it hasn't asked again");
        assert!(core.again(&next));
        go(&mut core, 1);
        assert!(!core.again(&next));
        core.rest();
        read(&mut core);
        assert_eq!((core.drew(), core.index), (None, 2), "it was let go of");
        // Why one can't be read is as good as a picture.
        go(&mut core, 1);
        core.put(core.asked.clone().unwrap(), Loaded::Failed("no".into()));
        core.drew();
        assert!(core.again(&next));
        assert!(core.again(&Act::ZoomIn));
    }

    /// Or steps would come out wider than the screen's.
    #[test]
    fn the_test_for_10_bits_is_in_the_screens_own_colours() {
        let srgb = Arc::new(Named::Srgb.profile().encode().unwrap());
        let p3 = Arc::new(Named::DisplayP3.profile().encode().unwrap());
        let white = [0.3135, 0.3291];
        let wide = [[0.6797, 0.3154], [0.2100, 0.7100], [0.1523, 0.0498], white];
        for (profile, primaries) in [
            (None, None),
            (None, Some(wide)),
            // What Windows has for a screen without one.
            (Some(srgb), Some(wide)),
            (Some(p3), Some(wide)),
        ] {
            let mut core = Core::new(Settings::default(), || {});
            core.display = Display {
                title: profile.as_ref().and_then(|icc| crate::color::title(icc)),
                profile,
                primaries,
                ..Display::default()
            };
            let (picture, _) = core.make_pattern(core.frame([640, 480], 1.0));
            let route = gpu::route(&core.wish(), |_, _| false);
            let (look, _) = gpu::look(&core.wish(), &route, false, false);
            let draw::Output::Screen(screen) = look.output else {
                panic!("the colours are matched here");
            };
            assert!(screen.has(&picture.source, 1024), "{:?}", core.display);
        }
    }

    #[test]
    fn a_small_one_does_for_the_picture_until_it_is_zoomed_into() {
        let mut core = Core::new(Settings::default(), || {});
        let frame = core.frame([800, 600], 1.0);
        let key = Key {
            path: "one".into(),
            page: 0,
        };
        core.asked = Some(key.clone());
        assert_eq!(core.awaited(frame), Some(&key));
        let small = Arc::new(blank([120, 80], Some([240, 160])));
        core.put(key.clone(), Loaded::Early(small, 1));
        core.zoom_to(0.5, [0.0; 2], frame);
        assert_eq!(core.awaited(frame), None);
        core.zoom_to(1.0, [0.0; 2], frame);
        assert_eq!(core.awaited(frame), Some(&key));
        let real = Arc::new(blank([240, 160], None));
        core.put(key, Loaded::Picture(real, 2));
        assert_eq!(core.awaited(frame), None);
    }

    #[test]
    fn control_and_a_click_is_a_right_click_on_a_mac() {
        use MouseButton::{Left, Middle, Right};
        let control = ModifiersState::CONTROL;
        let left = if cfg!(target_os = "macos") {
            Press::Menu
        } else {
            Press::Hold
        };
        let full = Press::Does(Act::FullScreen);
        for (button, pressed, modifiers, want) in [
            (Left, true, control, Some(left)),
            (Left, true, ModifiersState::SHIFT, Some(Press::Hold)),
            (Right, true, control, Some(Press::Menu)),
            (Middle, true, control, Some(full)),
            // Pressed only while the picture is being dragged.
            (Left, false, control, Some(Press::LetGo)),
            (Right, false, control, None),
        ] {
            assert_eq!(asked_by(button, pressed, modifiers), want, "{button:?}");
        }
    }

    /// The keys, as they are called in the list of them.
    fn pressed(name: &str) -> (ModifiersState, Pressed) {
        let mut modifiers = ModifiersState::empty();
        let mut rest = name;
        for (with, modifier) in [
            ("Cmd+", ModifiersState::SUPER),
            ("Ctrl+", ModifiersState::CONTROL),
            ("Shift+", ModifiersState::SHIFT),
        ] {
            if let Some(key) = rest.strip_prefix(with) {
                (rest, modifiers) = (key, modifiers | modifier);
            }
        }
        let mac = cfg!(target_os = "macos");
        let named = match rest {
            "Right" => NamedKey::ArrowRight,
            "Left" => NamedKey::ArrowLeft,
            "Up" => NamedKey::ArrowUp,
            "Down" => NamedKey::ArrowDown,
            "Space" => NamedKey::Space,
            "Page up" => NamedKey::PageUp,
            "Page down" => NamedKey::PageDown,
            "Home" => NamedKey::Home,
            "End" => NamedKey::End,
            "Enter" => NamedKey::Enter,
            "Esc" => NamedKey::Escape,
            "F1" => NamedKey::F1,
            "F11" => NamedKey::F11,
            "Backspace" => NamedKey::Backspace,
            "Delete" if mac => NamedKey::Backspace,
            "Delete" | "Fn+Delete" => NamedKey::Delete,
            _ => return (modifiers, Pressed::Character(rest.into())),
        };
        (modifiers, Pressed::Named(named))
    }

    #[test]
    fn every_key_does_what_the_list_says_and_none_is_missing_in_it() {
        let mut core = Core::new(Settings::default(), || {});
        let key = Key {
            path: "1.tif".into(),
            page: 1,
        };
        let mut picture = blank([8, 8], None);
        picture.pages = 3;
        core.asked = Some(key.clone());
        core.put(key, Loaded::Picture(Arc::new(picture), 1));
        let ways = || ui::keys::ALL.iter().flat_map(|(_, ways)| *ways);
        for way in ways().filter(|way| way.act.is_some()) {
            for by in way.by {
                let (modifiers, key) = pressed(by);
                let act = App::meant(&core, modifiers, &key, false);
                assert_eq!(act, way.act, "{by}");
                // Held down, one that switches something doesn't do so again.
                let goes_on = matches!(
                    act,
                    Some(Act::Go(_) | Act::Page(_) | Act::ZoomIn | Act::ZoomOut)
                );
                let act = App::meant(&core, modifiers, &key, true);
                assert_eq!(act.is_some(), goes_on, "{by}");
            }
        }
        let named = ["Enter", "Space", "Backspace", "F1", "F2", "F5", "F11"].map(String::from);
        let single = (' '..='~').map(String::from);
        for name in single.chain(named) {
            for held in ["", "Shift+", "Ctrl+", "Cmd+"] {
                let (modifiers, key) = pressed(&format!("{held}{name}"));
                if let Some(act) = App::meant(&core, modifiers, &key, false) {
                    let listed = ways().any(|way| way.act.as_ref() == Some(&act));
                    assert!(listed, "{held}{name}: {act:?}");
                }
            }
        }
    }
}
