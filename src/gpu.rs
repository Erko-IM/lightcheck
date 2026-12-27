//! The window's surface: which pixel format goes to the screen, who turns
//! colours into the screen's, and putting a frame there.

use crate::color::{Named, Proof, Screen};
use crate::display::{Display, Managed};
use crate::draw::{Look, Output, Painter, Scene};
#[cfg(windows)]
use crate::opengl::{Canvas, Driver, ResetStatus};
use crate::picture::Picture;
#[cfg(windows)]
use crate::quick::Pixel;
use crate::report;
use crate::settings::{Converter, Depth, Settings, Space};
use crate::view::Place;
#[cfg(windows)]
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use wgpu::{CurrentSurfaceTexture, SurfaceColorSpace, TextureFormat};
use winit::window::Window;

/// How pixels go to the screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Route {
    pub format: TextureFormat,
    pub space: SurfaceColorSpace,
    /// The system turns the colours into the screen's.
    pub system: bool,
    /// Values per channel, when the colours are turned here.
    pub levels: Option<u32>,
    /// What white is in the light a Wayland compositor is given.
    pub white: f32,
}

/// What decides on a route.
pub struct Wish<'a> {
    pub settings: &'a Settings,
    pub display: &'a Display,
    pub full_screen: bool,
}

/// Whether this system can turn colours into the screen's, and well.
///
/// Windows only does with HDR or automatic colour management on. With both
/// off it takes every screen for sRGB. On Linux a Wayland compositor that can
/// offers the space for it.
pub fn system_converts(display: &Display, extended: bool) -> bool {
    extended && (!cfg!(windows) || display.managed != Managed::No)
}

pub fn route(wish: &Wish, offers: impl Fn(TextureFormat, SurfaceColorSpace) -> bool) -> Route {
    let settings = wish.settings;
    let extended = offers(
        TextureFormat::Rgba16Float,
        SurfaceColorSpace::ExtendedSrgbLinear,
    );
    // Windows, where it converts, lets nothing past itself: values made for a
    // screen here it would take for sRGB, and turn a second time.
    let system = system_converts(wish.display, extended)
        && (cfg!(windows)
            || match settings.converter {
                Converter::Automatic => settings.screen == Space::Automatic,
                Converter::System => true,
                Converter::Lightcheck => false,
            });
    if system {
        let (format, space) = (
            TextureFormat::Rgba16Float,
            SurfaceColorSpace::ExtendedSrgbLinear,
        );
        return Route {
            format,
            space,
            system,
            levels: None,
            white: 1.0,
        };
    }
    // Windows draws windows with 8 bits, and cuts off the rest of a deeper
    // one without spreading it. Only full screen, on a canvas, or with Windows
    // composing in light, do 10 bits arrive, and only where the graphics card
    // sends the screen as many.
    let arrives = !cfg!(windows)
        || wish.display.bits.is_none_or(|bits| bits >= 10)
            && (wish.full_screen || wish.display.managed != Managed::No);
    let ten = match settings.depth {
        Depth::Automatic => arrives,
        Depth::Eight => false,
        Depth::Ten => true,
    };
    let space = SurfaceColorSpace::Srgb;
    let formats = [
        TextureFormat::Rgb10a2Unorm,
        TextureFormat::Bgra8Unorm,
        TextureFormat::Rgba8Unorm,
    ];
    let format = formats[usize::from(!ten)..]
        .iter()
        .copied()
        .find(|&format| offers(format, space))
        .unwrap_or(TextureFormat::Bgra8Unorm);
    let levels = if format == TextureFormat::Rgb10a2Unorm {
        1024
    } else {
        256
    };
    Route {
        format,
        space,
        system,
        levels: Some(levels),
        white: 1.0,
    }
}

/// The same for a canvas, from which 10 bits get to the screen as they do in
/// full screen. Turning colours it leaves to a surface.
#[cfg(windows)]
fn route_on_canvas(wish: &Wish) -> Route {
    let wish = Wish {
        full_screen: true,
        ..*wish
    };
    route(&wish, |format, space| match format {
        TextureFormat::Rgba16Float => space == SurfaceColorSpace::ExtendedSrgbLinear,
        TextureFormat::Rgb10a2Unorm | TextureFormat::Bgra8Unorm => space == SurfaceColorSpace::Srgb,
        _ => false,
    })
}

/// Whether a window is to be drawn on a canvas, given the most bits a colour
/// that any screen here gets and the build of Windows.
///
/// From Windows 11 on, drivers leave 10 bits in windows to its own switch, and
/// those that offer them all the same may cut them off without spreading them.
#[cfg(any(windows, test))]
fn wants_canvas(depth: Depth, managed: bool, most_bits: Option<u32>, build: u32) -> bool {
    const WINDOWS_11: u32 = 22000;
    !managed
        && match depth {
            Depth::Automatic => build < WINDOWS_11 && most_bits.is_none_or(|bits| bits >= 10),
            Depth::Eight => false,
            Depth::Ten => true,
        }
}

pub fn canvas_wanted(wish: &Wish) -> bool {
    #[cfg(windows)]
    return wants_canvas(
        wish.settings.depth,
        wish.display.managed != Managed::No,
        crate::display::most_bits().0,
        report::windows()[2],
    );
    #[cfg(not(windows))]
    {
        let _ = wish;
        false
    }
}

/// Mesa names light in which 1.0 is white to a Wayland compositor. From
/// version 27 on it names Windows' own, in which white is 203 nits and 1.0 is
/// 80 of them.
fn white(driver: &str) -> f32 {
    let version = driver
        .strip_prefix("Mesa ")
        .and_then(|rest| rest.split('.').next()?.parse::<u32>().ok());
    if version.is_some_and(|version| version >= 27) {
        203.0 / 80.0
    } else {
        1.0
    }
}

/// How a window is to be drawn on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum On {
    Surface,
    /// A canvas, or a surface where there is none to be had.
    Canvas,
    /// Nothing else than a canvas, which may take a moment to be there.
    OnlyCanvas,
}

/// What was made ahead, by what the screens looked like then. A driver takes
/// longer to load than all else about a start, most of which goes on meanwhile.
#[derive(Default)]
pub struct Early {
    #[cfg(windows)]
    canvas: Option<Result<Canvas, String>>,
    #[cfg(windows)]
    cards: Option<Cards>,
}

#[cfg(windows)]
const FAILS: &str = "the graphics driver's OpenGL fails at it";

#[cfg(windows)]
mod ahead {
    use super::*;
    use std::sync::{Mutex, PoisonError};
    use std::thread::JoinHandle;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    enum Driven {
        OpenGl(Result<Driver, String>),
        Direct3d(Cards),
    }

    static BEGUN: Mutex<Option<JoinHandle<Driven>>> = Mutex::new(None);

    /// Has the driver loaded that a window is likely to be drawn by, on a thread
    /// of its own.
    pub fn begin(settings: &Settings) {
        // An app that has made any window before it says so is one to Windows
        // that knows nothing of scaled screens.
        // SAFETY: a call with nothing but a number.
        let said =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if said.is_err() {
            return;
        }
        let depth = settings.depth;
        let begun = std::thread::spawn(move || {
            let (most_bits, managed) = crate::display::most_bits();
            if wants_canvas(depth, managed, most_bits, report::windows()[2]) {
                Driven::OpenGl(Driver::load())
            } else {
                Driven::Direct3d(Cards::find())
            }
        });
        *BEGUN.lock().unwrap_or_else(PoisonError::into_inner) = Some(begun);
    }

    /// Whether the driver that was begun is there, or none was.
    pub fn there() -> bool {
        let begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
        begun.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// What the driver that was begun has for a window, once it is there.
    pub fn early(window: &Window) -> Early {
        let mut early = Early::default();
        let begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner).take();
        let driven = begun.and_then(|begun| begun.join().ok());
        crate::times::step("the graphics driver");
        match driven {
            Some(Driven::OpenGl(driver)) => {
                let over = crate::display::handle(window);
                let new = |over| {
                    let new = AssertUnwindSafe(|| Canvas::new(over, driver?));
                    catch_unwind(new).unwrap_or_else(|_| Err(FAILS.into()))
                };
                early.canvas = over.map(new);
                crate::times::step("a canvas by OpenGL");
            }
            Some(Driven::Direct3d(cards)) => early.cards = Some(cards),
            None => {}
        }
        early
    }
}
#[cfg(windows)]
pub use ahead::{begin, early, there};
#[cfg(not(windows))]
pub fn early(_: &Window) -> Early {
    Early::default()
}

/// The graphics cards there are, for as long as one is being chosen: what
/// Direct3D knows of a card goes with the last that asks.
#[cfg(windows)]
struct Cards {
    instance: wgpu::Instance,
    _found: Vec<wgpu::Adapter>,
}

#[cfg(windows)]
impl Cards {
    fn find() -> Cards {
        crate::compiled::load();
        let instance =
            wgpu::Instance::new(asked(wgpu::InstanceDescriptor::new_without_display_handle()));
        let _found = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        Cards { instance, _found }
    }
}

/// What is asked of wgpu for a window's own surface.
fn asked(mut wanted: wgpu::InstanceDescriptor) -> wgpu::InstanceDescriptor {
    wanted.backends = if cfg!(windows) {
        // It takes 10 bits and HDR with every card, and Vulkan only where the
        // card's driver does.
        wgpu::Backends::DX12
    } else if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::VULKAN | wgpu::Backends::GL
    }
    .with_env();
    // Left to choose, it asks for a better one by its file's name alone, which
    // Windows also looks for in the folder a picture is opened from.
    wanted.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    // Shaders that check draws whose numbers lie in a buffer, of which there are
    // none here, would only make the start slower.
    wanted
        .flags
        .remove(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL);
    wanted
}

/// A window as the processor drew it, for a first look at the picture before
/// there is anything else to draw with.
#[cfg(windows)]
pub struct Glance {
    pub pixels: Vec<Pixel>,
    pub size: [u32; 2],
}

/// The colours for a picture in a window that Windows itself draws, with 8 bits.
/// Nothing where it would look different from then on.
#[cfg(any(windows, test))]
pub fn look_at_first(wish: &Wish, picture: &Picture) -> Option<Look> {
    let route = Route {
        format: TextureFormat::Bgra8Unorm,
        space: SurfaceColorSpace::Srgb,
        system: false,
        levels: Some(256),
        white: 1.0,
    };
    if wish.display.managed == Managed::No {
        return Some(look(wish, &route, false, false).0);
    }
    // Windows takes those for sRGB, which has room for no more than this.
    let fits = picture.source.has_primaries_of(Named::Srgb)
        && picture.peak <= 1.0
        && picture.gain.is_none();
    let screen = Screen::named(Named::Srgb);
    fits.then(|| Look {
        output: Output::Screen(Arc::new(screen)),
        gamut: None,
        proof: None,
        warn: false,
        levels: route.levels.filter(|_| wish.settings.dither),
        behind: wish.settings.background.light(),
    })
}

/// What frames go to.
enum Onto {
    Surface {
        surface: wgpu::Surface<'static>,
        offered: wgpu::SurfaceCapabilities,
    },
    #[cfg(windows)]
    Canvas {
        /// What the next frame is drawn on, once the size is known.
        next: Option<wgpu::Texture>,
        // Last, as the texture is made with it.
        canvas: Box<Canvas>,
    },
}

enum Frame {
    Surface(wgpu::SurfaceTexture),
    #[cfg(windows)]
    Canvas(wgpu::Texture),
}

impl Frame {
    fn texture(&self) -> &wgpu::Texture {
        match self {
            Frame::Surface(frame) => &frame.texture,
            #[cfg(windows)]
            Frame::Canvas(texture) => texture,
        }
    }
}

pub struct Gpu {
    window: Arc<Window>,
    device: wgpu::Device,
    loss: Loss,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    route: Route,
    white: f32,
    painter: Painter,
    panels: egui_wgpu::Renderer,
    /// What the panels are drawn on, the size of the window.
    sheet: Option<(wgpu::TextureView, wgpu::BindGroup, [u32; 2])>,
    /// How bright the picture on the screen gets where it goes past white, and
    /// how bright the screen was then, white being 1.
    #[cfg(target_os = "macos")]
    bright: Option<[f32; 2]>,
    /// The picture on the screen is brighter than white there.
    pub past_white: bool,
    /// Why there is no canvas, where one was wanted, or why it is given up.
    pub no_canvas: Option<String>,
    /// How many frames in a row the driver hasn't shown.
    refused: u32,
    // Last, as all of the above may be made with it.
    onto: Onto,
}

/// Puts the letters and symbols the panels need next on the GPU, and takes them
/// off the list: egui stops a build with debug assertions over any left on it.
pub fn upload(
    renderer: &mut egui_wgpu::Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    textures: &mut egui::TexturesDelta,
) {
    for (id, deltas) in textures.set.drain() {
        for delta in &deltas {
            renderer.update_texture(device, queue, id, delta);
        }
    }
}

/// The panels, ready to be drawn.
pub struct Panels {
    pub shapes: Vec<egui::ClippedPrimitive>,
    pub textures: egui::TexturesDelta,
    pub scale: f32,
}

/// Whether the driver has let go of a device, for good, as it does when it
/// restarts.
#[derive(Clone)]
pub struct Loss {
    device: wgpu::Device,
    lost: Arc<AtomicBool>,
    /// Asks OpenGL, which says so only when asked.
    #[cfg(windows)]
    reset: Option<ResetStatus>,
}

impl Loss {
    pub fn of(device: &wgpu::Device) -> Loss {
        let lost = Arc::new(AtomicBool::new(false));
        device.set_device_lost_callback({
            let lost = Arc::clone(&lost);
            move |_, _| lost.store(true, Ordering::Relaxed)
        });
        Loss {
            device: device.clone(),
            lost,
            #[cfg(windows)]
            reset: None,
        }
    }

    /// As far as is known: it takes something asked of the driver to find out.
    fn known(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    fn note(&self) {
        self.lost.store(true, Ordering::Relaxed);
    }

    /// Notes it if OpenGL says so.
    #[cfg(windows)]
    fn ask(&self) {
        // SAFETY: only a canvas has it, whose context stays current on the
        // thread that draws.
        if self.reset.is_some_and(|reset| unsafe { reset() } != 0) {
            self.note();
        }
    }

    /// Asks the driver for a little.
    fn found_out(&self) -> bool {
        #[cfg(windows)]
        self.ask();
        if !self.known() {
            let _ = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("still there"),
                size: 4,
                usage: wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !self.known() {
            let poll = AssertUnwindSafe(|| self.device.poll(wgpu::PollType::Poll));
            let _ = catch_unwind(poll);
        }
        self.known()
    }

    /// Does something with the device. Gives nothing where that is lost, before
    /// or in the middle of it, as wgpu and egui panic then.
    pub fn unless_lost<T>(&self, does: impl FnOnce() -> T) -> Option<T> {
        if self.known() {
            return None;
        }
        match catch_unwind(AssertUnwindSafe(does)) {
            Ok(done) => (!self.known()).then_some(done),
            Err(panic) if !self.found_out() => resume_unwind(panic),
            Err(_) => None,
        }
    }
}

#[derive(PartialEq, Debug)]
pub enum Drawn {
    All,
    /// More of the picture is on its way to the GPU.
    Part,
    /// The window is out of sight, or not ready.
    Nothing,
    /// The driver hasn't shown it, for now.
    Refused,
    /// The driver has restarted, and nothing made with it before works any
    /// more. Or a canvas has to make room for a surface. It takes a new `Gpu`.
    Lost,
}

impl Gpu {
    /// What a window is drawn with: a canvas where one is wanted and to be had,
    /// or else its own surface.
    pub fn new(
        window: Arc<Window>,
        wish: &Wish,
        on: On,
        #[cfg_attr(not(windows), allow(unused_mut, reason = "only Windows has any"))]
        mut early: Early,
        #[cfg(windows)] glance: &RefCell<Option<Glance>>,
        mut look: impl FnMut(&Route) -> Look,
    ) -> Result<Gpu, String> {
        #[cfg(windows)]
        let no_canvas = if on != On::Surface {
            let made = early.canvas.take();
            let made = AssertUnwindSafe(|| Gpu::on_canvas(&window, wish, made, glance, &mut look));
            // wgpu panics over what a driver doesn't do as it should.
            let made = catch_unwind(made).unwrap_or_else(|_| Err(FAILS.into()));
            match made {
                Err(why) if on == On::Canvas => Some(why),
                made => return made,
            }
        } else {
            // A window with a canvas on it has no room for a surface.
            early.canvas = None;
            None
        };
        #[cfg(not(windows))]
        let no_canvas = {
            let _ = on;
            None
        };
        let mut gpu = Gpu::on_surface(window, wish, early, &mut look)?;
        gpu.no_canvas = no_canvas;
        Ok(gpu)
    }

    #[cfg(windows)]
    fn on_canvas(
        window: &Arc<Window>,
        wish: &Wish,
        made: Option<Result<Canvas, String>>,
        glance: &RefCell<Option<Glance>>,
        look: &mut impl FnMut(&Route) -> Look,
    ) -> Result<Gpu, String> {
        let over = crate::display::handle(window).ok_or("the window has no handle")?;
        let canvas = made.unwrap_or_else(|| Canvas::new(over, Driver::load()?))?;
        crate::times::step("a canvas by OpenGL");
        let adapter = canvas
            .adapter()
            .ok_or("the graphics driver's OpenGL is too old")?;
        let reset = canvas.reset;
        let onto = Onto::Canvas {
            next: None,
            canvas: Box::new(canvas),
        };
        let mut gpu = Gpu::with(Arc::clone(window), wish, &adapter, onto, look)?;
        gpu.loss.reset = reset;
        let Onto::Canvas {
            next: Some(next),
            canvas,
        } = &gpu.onto
        else {
            return Err("the graphics driver has restarted".into());
        };
        // Where the window is seen already, so is this try, and nothing else is
        // to be in it than what is.
        if let Some(glance) = &*glance.borrow() {
            gpu.fill(next, glance);
        }
        if !canvas.works(next) {
            return Err("the graphics driver offers it, and then doesn't show it".into());
        }
        crate::times::step("a try of the canvas");
        Ok(gpu)
    }

    #[cfg(windows)]
    fn fill(&self, texture: &wgpu::Texture, glance: &Glance) {
        use rayon::prelude::*;
        if glance.size != self.size() {
            return;
        }
        let deep = |&[b, g, r, _]: &Pixel| {
            let [r, g, b] = [r, g, b].map(|v| (u32::from(v) * 1023 + 127) / 255);
            r | g << 10 | b << 20 | 3 << 30
        };
        let ten: Vec<u32>;
        let bytes = if texture.format() == TextureFormat::Rgb10a2Unorm {
            let pixels = glance.pixels.par_iter().with_min_len(4096).map(deep);
            ten = crate::draw::hands().install(|| pixels.collect());
            bytemuck::cast_slice(&ten)
        } else {
            glance.pixels.as_flattened()
        };
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(glance.size[0] * size_of::<Pixel>() as u32),
            rows_per_image: None,
        };
        let (to, size) = (texture.as_image_copy(), texture.size());
        self.queue.write_texture(to, bytes, layout, size);
        self.queue.submit([]);
    }

    fn on_surface(
        window: Arc<Window>,
        wish: &Wish,
        early: Early,
        look: &mut impl FnMut(&Route) -> Look,
    ) -> Result<Gpu, String> {
        #[cfg(windows)]
        let cards = early.cards.unwrap_or_else(Cards::find);
        #[cfg(windows)]
        let instance = &cards.instance;
        #[cfg(not(windows))]
        let instance = {
            let Early {} = early;
            let shown_on = Box::new(Arc::clone(&window));
            let wanted = wgpu::InstanceDescriptor::new_with_display_handle(shown_on);
            &wgpu::Instance::new(asked(wanted))
        };
        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let offered = surface.get_capabilities(&adapter);
        let onto = Onto::Surface { surface, offered };
        Gpu::with(window, wish, &adapter, onto, look)
    }

    fn with(
        window: Arc<Window>,
        wish: &Wish,
        adapter: &wgpu::Adapter,
        onto: Onto,
        look: &mut impl FnMut(&Route) -> Look,
    ) -> Result<Gpu, String> {
        let limits = adapter.limits();
        let usual = wgpu::Limits::default().using_resolution(limits.clone());
        let least = wgpu::Limits::downlevel_defaults().using_resolution(limits.clone());
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("lightcheck"),
            required_limits: if usual.check_limits(&limits) {
                usual
            } else {
                least
            },
            // Blocks sized for a game's textures would hold far more memory
            // than there are tiles.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        crate::times::step("a graphics device");
        let loss = Loss::of(&device);
        let card = adapter.get_info();
        report::draws_with(&card);
        let white = white(&card.driver_info);
        let route = Route {
            white,
            ..onto.route(wish)
        };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: route.format,
            color_space: route.space,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: Vec::new(),
        };
        let look = look(&route);
        crate::times::step("the colours of the screen");
        let painter = Painter::new(&device, &queue, route.format, look);
        crate::times::step("what draws pictures");
        let panels = egui_wgpu::Renderer::new(&device, SHEET, Default::default());
        let mut gpu = Gpu {
            window,
            device,
            loss,
            queue,
            config,
            route,
            white,
            painter,
            panels,
            sheet: None,
            #[cfg(target_os = "macos")]
            bright: None,
            past_white: false,
            no_canvas: None,
            refused: 0,
            onto,
        };
        gpu.configure();
        Ok(gpu)
    }

    /// Has what is asked of the driver go to the right place, before anything is
    /// made, drawn or let go of.
    fn hold(&self) {
        #[cfg(windows)]
        if let Onto::Canvas { canvas, .. } = &self.onto
            && !canvas.hold()
        {
            self.loss.note();
        }
    }

    /// While nobody sees the window, its frames needn't wait for the screen.
    #[cfg(windows)]
    pub fn hurry(&self, on: bool) {
        if let Onto::Canvas { canvas, .. } = &self.onto {
            canvas.hurries.set(on);
        }
    }

    pub fn has_canvas(&self) -> bool {
        !matches!(self.onto, Onto::Surface { .. })
    }

    /// Whether the system may be asked to turn the colours into the screen's.
    pub fn system_converts(&self, display: &Display) -> bool {
        let extended = match &self.onto {
            Onto::Surface { offered, .. } => offers(offered)(
                TextureFormat::Rgba16Float,
                SurfaceColorSpace::ExtendedSrgbLinear,
            ),
            #[cfg(windows)]
            Onto::Canvas { .. } => true,
        };
        system_converts(display, extended)
    }

    pub fn route_for(&self, wish: &Wish) -> Route {
        Route {
            white: self.white,
            ..self.onto.route(wish)
        }
    }

    /// Takes on another route, or other colours on the same one.
    ///
    /// Only a surface can leave the colours to the system, and only a new `Gpu`
    /// has one in place of a canvas.
    pub fn adapt(&mut self, route: Route, look: Look) {
        if route.system && self.has_canvas() {
            return self.loss.note();
        }
        self.hold();
        self.loss.clone().unless_lost(|| {
            self.painter.set_look(look);
            self.painter.set_format(route.format);
        });
        if route != self.route {
            self.route = route;
            (self.config.format, self.config.color_space) = (route.format, route.space);
            self.configure();
        }
        #[cfg(target_os = "macos")]
        self.tag_layer();
    }

    pub fn resize(&mut self, [width, height]: [u32; 2]) {
        if width > 0 && height > 0 && [width, height] != [self.config.width, self.config.height] {
            (self.config.width, self.config.height) = (width, height);
            self.configure();
        }
    }

    /// Waits until all that was drawn is.
    pub fn finish(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }

    pub fn size(&self) -> [u32; 2] {
        [self.config.width, self.config.height]
    }

    pub fn painter(&mut self) -> &mut Painter {
        self.hold();
        &mut self.painter
    }

    fn configure(&mut self) {
        self.hold();
        let (config, device) = (&self.config, &self.device);
        self.loss.unless_lost(|| match &mut self.onto {
            Onto::Surface { surface, .. } => surface.configure(device, config),
            #[cfg(windows)]
            Onto::Canvas { next, canvas } => {
                canvas.resize([config.width, config.height]);
                *next = Some(device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("canvas"),
                    size: wgpu::Extent3d {
                        width: config.width,
                        height: config.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: config.format,
                    // One only ever drawn on would be no texture to OpenGL.
                    usage: config.usage
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                }));
            }
        });
        #[cfg(target_os = "macos")]
        self.tag_layer();
    }

    /// Tells macOS that values turned into the screen's own need nothing done
    /// to them, by naming the screen's own space as theirs.
    #[cfg(target_os = "macos")]
    fn tag_layer(&self) {
        // SAFETY: the layer is only told its colour space, which wgpu sets
        // again itself whenever it configures the surface.
        unsafe {
            let Onto::Surface { surface, .. } = &self.onto;
            let Some(surface) = surface.as_hal::<wgpu::hal::api::Metal>() else {
                return;
            };
            let layer = surface.render_layer().lock();
            if self.route.system {
                // Wide colours need no brighter-than-white range, and asking
                // for it makes the whole screen shift.
                layer.setWantsExtendedDynamicRangeContent(self.bright.is_some());
            } else if let Some(space) =
                crate::display::mac_screen(&self.window).and_then(|s| s.colorSpace())
            {
                layer.setColorspace(space.CGColorSpace().as_deref());
            }
        }
    }

    /// Asks for more than white while a picture has it, and takes on how much
    /// of it there is by now. The screen takes a second or so to get there.
    #[cfg(target_os = "macos")]
    fn brighten(&mut self, peak: f32) {
        let room = (peak > 1.0 && self.route.system && !self.painter.previews())
            .then(|| crate::display::mac_room(&self.window))
            .flatten();
        let asked = self.bright.is_some();
        self.bright = room.map(|room| [peak, room]);
        self.painter.set_room(room.unwrap_or(1.0));
        if asked != room.is_some() {
            self.tag_layer();
        }
    }

    /// Whether the picture on the screen would look different by now, as the
    /// screen has more or less room above white than it was drawn for.
    #[cfg(target_os = "macos")]
    pub fn outdated(&self) -> bool {
        self.bright.is_some_and(|[peak, before]| {
            let now = crate::display::mac_room(&self.window).unwrap_or(1.0);
            differs(peak, before, now)
        })
    }

    /// What to draw on next, or nothing while the window is out of sight. An
    /// error is for a lost device.
    fn next_frame(&mut self) -> Result<Option<Frame>, ()> {
        for again in [true, false] {
            let surface = match &self.onto {
                Onto::Surface { surface, .. } => surface,
                #[cfg(windows)]
                Onto::Canvas { next, .. } => {
                    let seen = self.window.is_minimized() != Some(true);
                    return Ok(next.clone().filter(|_| seen).map(Frame::Canvas));
                }
            };
            match surface.get_current_texture() {
                CurrentSurfaceTexture::Success(frame)
                | CurrentSurfaceTexture::Suboptimal(frame) => {
                    return Ok(Some(Frame::Surface(frame)));
                }
                CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Lost if again => {
                    self.configure();
                    // Then there is no surface left to ask.
                    if self.loss.known() {
                        return Err(());
                    }
                }
                // All a device lost before says of itself. Any other mistake
                // would have panicked.
                CurrentSurfaceTexture::Validation if again => return Err(()),
                _ => break,
            }
        }
        Ok(None)
    }

    /// Gives whether the driver takes it.
    fn show(&self, frame: Frame) -> bool {
        match frame {
            Frame::Surface(frame) => {
                self.queue.present(frame);
                true
            }
            #[cfg(windows)]
            Frame::Canvas(drawn) => {
                let shown =
                    matches!(&self.onto, Onto::Canvas { canvas, .. } if canvas.show(&drawn));
                self.loss.ask();
                shown
            }
        }
    }

    fn put(
        &mut self,
        picture: Option<(&Picture, u64, Place)>,
        panels: &mut Panels,
        patience: Duration,
        passes: bool,
    ) -> Drawn {
        let peak = picture.map_or(1.0, |(picture, id, _)| self.painter.reach(picture, id));
        #[cfg(target_os = "macos")]
        self.brighten(peak);
        self.past_white = peak > 1.0 && self.painter.room() > 1.0;
        let new = &mut panels.textures;
        upload(&mut self.panels, &self.device, &self.queue, new);
        let Ok(frame) = self.next_frame() else {
            return Drawn::Lost;
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let drawn = frame.map(|frame| {
            let size = self.size();
            let used = !panels.shapes.is_empty();
            if used {
                self.draw_panels(&mut encoder, panels, size);
            }
            let view = frame.texture().create_view(&Default::default());
            let ui = self
                .sheet
                .as_ref()
                .filter(|_| used)
                .map(|(_, group, _)| group);
            let scene = Scene {
                picture,
                passes,
                ui,
                size,
            };
            let done = self.painter.draw(&mut encoder, &view, &scene, patience);
            (frame, done)
        });
        self.queue.submit([encoder.finish()]);
        for id in panels.textures.free.drain() {
            self.panels.free_texture(&id);
        }
        match drawn {
            Some((frame, done)) => {
                self.window.pre_present_notify();
                if !self.show(frame) {
                    return self.refuse();
                }
                self.refused = 0;
                if done { Drawn::All } else { Drawn::Part }
            }
            None => Drawn::Nothing,
        }
    }

    /// A frame didn't get to the screen, which may be for a moment. Once it is
    /// for good, a surface is better than a canvas that stays black.
    fn refuse(&mut self) -> Drawn {
        const MOST: u32 = 20;
        #[cfg(windows)]
        if !crate::opengl::on_screen() {
            return Drawn::Refused;
        }
        self.refused += 1;
        if self.refused >= MOST {
            self.no_canvas = Some("the graphics driver has stopped showing it".into());
            self.loss.note();
        }
        Drawn::Refused
    }

    pub fn draw(
        &mut self,
        picture: Option<(&Picture, u64, Place)>,
        mut panels: Panels,
        patience: Duration,
        passes: bool,
    ) -> Drawn {
        self.hold();
        let loss = self.loss.clone();
        let drawn = loss.unless_lost(|| self.put(picture, &mut panels, patience, passes));
        panels.textures.clear();
        drawn.unwrap_or(Drawn::Lost)
    }

    /// Has some of a picture go to the graphics card before it is asked for. Says
    /// whether there is more of it.
    pub fn prepare(&mut self, picture: &Picture, id: u64, place: Place) -> bool {
        self.hold();
        let (loss, size) = (self.loss.clone(), self.size());
        let more = loss.unless_lost(|| self.painter.prepare(picture, id, place, size));
        more.unwrap_or(false)
    }

    /// As when the driver restarts.
    #[cfg(debug_assertions)]
    pub fn lose(&self) {
        if self.has_canvas() {
            return self.loss.note();
        }
        #[cfg(windows)]
        // SAFETY: Windows has this call for trying what a restart does. The
        // device stays there to be asked, and to be let go of.
        unsafe {
            use windows::Win32::Graphics::Direct3D12::ID3D12Device5;
            use windows::core::Interface;
            if let Some(device) = self.device.as_hal::<wgpu::hal::api::Dx12>()
                && let Ok(device) = device.raw_device().cast::<ID3D12Device5>()
            {
                device.RemoveDevice();
                if device.GetDeviceRemovedReason().is_err() {
                    return;
                }
            }
        }
        self.device.destroy();
    }

    fn draw_panels(&mut self, encoder: &mut wgpu::CommandEncoder, panels: &Panels, size: [u32; 2]) {
        if self.sheet.as_ref().is_none_or(|(.., held)| *held != size) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("panels"),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHEET,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let group = self.painter.group(&texture);
            self.sheet = Some((texture.create_view(&Default::default()), group, size));
        }
        let (view, ..) = self.sheet.as_ref().expect("just made");
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: size,
            pixels_per_point: panels.scale,
        };
        let first =
            self.panels
                .update_buffers(&self.device, &self.queue, encoder, &panels.shapes, &screen);
        self.queue.submit(first);
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("panels"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        self.panels
            .render(&mut pass.forget_lifetime(), &panels.shapes, &screen);
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // All of it goes right after this.
        self.hold();
    }
}

impl Onto {
    fn route(&self, wish: &Wish) -> Route {
        match self {
            Onto::Surface { offered, .. } => route(wish, offers(offered)),
            #[cfg(windows)]
            Onto::Canvas { .. } => route_on_canvas(wish),
        }
    }
}

/// Whether a picture that gets this bright looks different for the screen having
/// this much room now. What there is past its peak changes nothing.
#[cfg(any(target_os = "macos", test))]
fn differs(peak: f32, before: f32, now: f32) -> bool {
    now.min(peak) != before.min(peak)
}

/// Panels are drawn in plain sRGB, and turned into the screen's colours with
/// the picture.
const SHEET: TextureFormat = TextureFormat::Rgba8Unorm;

fn offers(
    offered: &wgpu::SurfaceCapabilities,
) -> impl Fn(TextureFormat, SurfaceColorSpace) -> bool {
    move |format, space| {
        space
            .to_color_spaces()
            .is_some_and(|space| offered.color_spaces(format).contains(space))
    }
}

/// The colours to draw in, for a route, and what's in the way of those asked
/// for.
pub fn look(wish: &Wish, route: &Route, preview: bool, warn: bool) -> (Look, Option<String>) {
    let (settings, mut problem) = (wish.settings, None);
    let display = wish.display;
    let of_system = || {
        // A system that matches the colours goes by all that a screen without a
        // profile says of itself.
        let said = if route.system && display.profile.is_none() {
            display.primaries
        } else {
            display.own()
        };
        said.and_then(Screen::of)
            .or_else(|| Screen::from_icc(display.profile.as_ref()?))
    };
    let own = match &settings.screen {
        // The system matches them to what it knows of the screen, whatever is
        // set here.
        _ if route.system => of_system(),
        Space::Automatic => of_system(),
        Space::Named(space) => Some(Screen::named(*space)),
        Space::File(path) => {
            let read = std::fs::read(path)
                .ok()
                .and_then(|icc| Screen::from_icc(&icc));
            if read.is_none() {
                problem = Some(format!(
                    "{} can't be used as a screen's profile",
                    path.display()
                ));
            }
            read.or_else(of_system)
        }
    };
    let mut gamut = own.map(Arc::new);
    let output = if route.system {
        let white = match wish.display.managed {
            // Windows counts in units of 80 nits.
            Managed::Hdr { white, .. } => white / 80.0,
            _ => route.white,
        };
        Output::Extended {
            white,
            // What is brighter than a screen in HDR gets, Windows cuts off.
            room: match wish.display.managed {
                Managed::Hdr { white, peak } => peak.map_or(f32::MAX, |peak| peak / white),
                _ => 1.0,
            },
        }
    } else {
        let screen = gamut.get_or_insert_with(|| Arc::new(Screen::named(Named::Srgb)));
        Output::Screen(Arc::clone(screen))
    };
    let proof = preview.then(|| match &settings.preview {
        Space::Automatic => None,
        Space::Named(space) => Some(Proof::named(*space)),
        Space::File(path) => {
            let read = std::fs::read(path)
                .ok()
                .and_then(|icc| Proof::from_icc(&icc));
            if read.is_none() {
                problem = Some(format!("{} can't be previewed", path.display()));
            }
            read
        }
    });
    let look = Look {
        output,
        gamut,
        proof: proof.flatten().map(Arc::new),
        warn,
        levels: route.levels.filter(|_| settings.dither),
        behind: settings.background.light(),
    };
    (look, problem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{apply, inverse, title};

    fn wide(format: TextureFormat, space: SurfaceColorSpace) -> bool {
        match format {
            TextureFormat::Rgba16Float => space == SurfaceColorSpace::ExtendedSrgbLinear,
            TextureFormat::Rgb10a2Unorm | TextureFormat::Bgra8Unorm => {
                space == SurfaceColorSpace::Srgb
            }
            _ => false,
        }
    }

    fn plain(format: TextureFormat, space: SurfaceColorSpace) -> bool {
        format == TextureFormat::Bgra8Unorm && space == SurfaceColorSpace::Srgb
    }

    #[test]
    fn what_a_screen_shows_is_only_said_where_it_is_known() {
        let settings = Settings::default();
        let mut display = Display {
            managed: Managed::Yes,
            ..Display::default()
        };
        let known = |display: &Display| {
            let wish = Wish {
                settings: &settings,
                display,
                full_screen: false,
            };
            let (look, _) = look(&wish, &route(&wish, wide), false, false);
            look.gamut.map(|gamut| gamut.covers(Named::AdobeRgb))
        };
        assert_eq!(known(&display), None);
        display.primaries = Some(Named::AdobeRgb.primaries());
        assert!(known(&display).is_some_and(|part| part > 0.999));
        display.primaries = Some(Named::Srgb.primaries());
        assert!(known(&display).is_some_and(|part| (0.7..0.8).contains(&part)));
    }

    #[test]
    fn a_wide_screen_without_a_profile_gets_the_colours_it_says_it_shows() {
        let screen = |primaries, profile: Option<Named>, picked| {
            let settings = Settings {
                screen: picked,
                ..Settings::default()
            };
            let icc = profile.map(|space| Arc::new(space.profile().encode().unwrap()));
            let display = Display {
                title: icc.as_ref().and_then(|icc| title(icc)),
                profile: icc,
                primaries: Some(primaries),
                ..Display::default()
            };
            let wish = Wish {
                settings: &settings,
                display: &display,
                full_screen: false,
            };
            let (look, _) = look(&wish, &route(&wish, plain), false, false);
            let Output::Screen(screen) = look.output else {
                panic!("the colours are matched here");
            };
            // The reddest red of Display P3, and a grey.
            let reach = Screen::named(Named::DisplayP3);
            let light = |rgb| apply(&inverse(reach.from_xyz).unwrap(), rgb);
            [[1.0, 0.0, 0.0], [0.5; 3]]
                .map(|rgb| screen.encode(light(rgb)).map(|v| (v * 255.0).round() as u8))
        };
        let p3 = Named::DisplayP3.primaries();
        let matched = [[255, 0, 0], [188; 3]];
        let automatic = || Space::Automatic;
        assert_eq!(screen(p3, None, automatic()), matched);
        // Windows' profile for a screen it knows nothing of.
        assert_eq!(screen(p3, Some(Named::Srgb), automatic()), matched);
        // Someone knows better.
        let adobe = screen(p3, Some(Named::AdobeRgb), automatic());
        assert_ne!(adobe, matched);
        assert_eq!(screen(p3, None, Space::Named(Named::AdobeRgb)), adobe);
        // Whatever a screen for sRGB says, it gets what every app sends it.
        let plain = [
            [0.6455, 0.3301],
            [0.3096, 0.6172],
            [0.1523, 0.0732],
            [0.3135, 0.3291],
        ];
        let srgb = screen(p3, None, Space::Named(Named::Srgb));
        assert_eq!(screen(plain, None, automatic()), srgb);
        // Zeros but for the white, which are of no colour.
        let broken = [[0.0; 2], [0.0; 2], [0.0; 2], [0.3127, 0.3290]];
        assert_eq!(screen(broken, None, automatic()), srgb);
    }

    #[test]
    fn a_picture_is_drawn_again_while_the_room_for_it_changes() {
        assert!(differs(4.0, 1.2, 1.3) && differs(4.0, 3.9, 9.0) && differs(4.0, 9.0, 1.0));
        assert!(!differs(4.0, 1.2, 1.2) && !differs(4.0, 4.0, 4.1) && !differs(4.0, 9.0, 8.0));
    }

    #[test]
    fn a_screen_in_hdr_has_the_room_above_white_that_it_says() {
        let settings = Settings::default();
        let room = |managed| {
            let display = Display {
                managed,
                ..Display::default()
            };
            let wish = Wish {
                settings: &settings,
                display: &display,
                full_screen: false,
            };
            match look(&wish, &route(&wish, wide), false, false).0.output {
                Output::Extended { room, .. } => room,
                Output::Screen(_) => panic!("the system converts"),
            }
        };
        let hdr = |peak| Managed::Hdr { white: 200.0, peak };
        assert_eq!(room(hdr(Some(1000.0))), 5.0);
        assert_eq!(room(hdr(None)), f32::MAX);
        assert_eq!(room(Managed::Yes), 1.0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_matches_the_colours_whatever_is_set_where_it_does_at_all() {
        let settings = Settings {
            screen: Space::Named(Named::AdobeRgb),
            converter: Converter::Lightcheck,
            ..Settings::default()
        };
        let display = Display {
            managed: Managed::Yes,
            ..Display::default()
        };
        let wish = Wish {
            settings: &settings,
            display: &display,
            full_screen: false,
        };
        assert!(route(&wish, wide).system);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_screen_named_by_hand_is_never_left_to_the_system() {
        let settings = Settings {
            screen: Space::Named(Named::AdobeRgb),
            ..Settings::default()
        };
        let display = Display {
            managed: Managed::Yes,
            ..Display::default()
        };
        let wish = Wish {
            settings: &settings,
            display: &display,
            full_screen: true,
        };
        let route = route(&wish, wide);
        assert!(!route.system);
        assert_eq!(
            (route.format, route.levels),
            (TextureFormat::Rgb10a2Unorm, Some(1024))
        );
    }

    #[test]
    fn a_system_that_converts_gets_light_and_no_dither() {
        let settings = Settings::default();
        let display = Display {
            managed: Managed::Yes,
            ..Display::default()
        };
        let wish = Wish {
            settings: &settings,
            display: &display,
            full_screen: false,
        };
        let route = route(&wish, wide);
        assert_eq!(
            (route.format, route.system, route.levels),
            (TextureFormat::Rgba16Float, true, None)
        );
    }

    #[test]
    fn a_plain_surface_still_works() {
        let settings = Settings {
            depth: Depth::Ten,
            ..Settings::default()
        };
        let display = Display::default();
        let wish = Wish {
            settings: &settings,
            display: &display,
            full_screen: true,
        };
        let route = route(&wish, plain);
        assert_eq!(
            (route.format, route.system, route.levels),
            (TextureFormat::Bgra8Unorm, false, Some(256))
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_canvas_has_ten_bits_in_a_window_where_the_screen_gets_as_many() {
        let on = |depth, bits, managed| {
            let settings = Settings {
                depth,
                ..Settings::default()
            };
            let display = Display {
                bits,
                managed,
                ..Display::default()
            };
            let wish = Wish {
                settings: &settings,
                display: &display,
                full_screen: false,
            };
            let route = route_on_canvas(&wish);
            (route.format, route.system, route.levels)
        };
        let ten = (TextureFormat::Rgb10a2Unorm, false, Some(1024));
        assert_eq!(on(Depth::Automatic, Some(10), Managed::No), ten);
        assert_eq!(on(Depth::Automatic, None, Managed::No), ten);
        assert_eq!(on(Depth::Ten, Some(8), Managed::No), ten);
        let eight = (TextureFormat::Bgra8Unorm, false, Some(256));
        assert_eq!(on(Depth::Eight, Some(10), Managed::No), eight);
        assert_eq!(on(Depth::Automatic, Some(8), Managed::No), eight);
        let hdr = Managed::Hdr {
            white: 200.0,
            peak: None,
        };
        let light = (TextureFormat::Rgba16Float, true, None);
        assert_eq!(on(Depth::Automatic, Some(10), hdr), light);
    }

    #[test]
    fn the_first_look_has_the_colours_that_stay_or_is_none() {
        let picture = |space, bits| {
            let level = crate::picture::Level {
                size: [1, 1],
                light: vec![Default::default()],
            };
            let about = crate::picture::About {
                bits,
                ..Default::default()
            };
            let full = crate::picture::Full::Light(level);
            Picture::new([1, 1], crate::color::Source::named(space), full, about)
        };
        let settings = Settings::default();
        let first = |managed, space| {
            let display = Display {
                managed,
                primaries: Some(Named::DisplayP3.primaries()),
                ..Display::default()
            };
            let wish = Wish {
                settings: &settings,
                display: &display,
                full_screen: false,
            };
            let look = look_at_first(&wish, &picture(space, 8))?;
            let Output::Screen(screen) = look.output else {
                panic!("Windows is given values");
            };
            assert_eq!(look.levels, Some(256));
            let is = |space| screen.has(&crate::color::Source::named(space), 256);
            Some([Named::DisplayP3, Named::Srgb].map(is))
        };
        let own = Some([true, false]);
        assert_eq!(first(Managed::No, Named::Srgb), own);
        assert_eq!(first(Managed::No, Named::DisplayP3), own);
        // There, Windows takes them for sRGB, which not every picture fits in.
        assert_eq!(first(Managed::Yes, Named::Srgb), Some([false, true]));
        assert_eq!(first(Managed::Yes, Named::DisplayP3), None);
    }

    #[test]
    fn a_canvas_is_for_windows_10_and_screens_that_get_ten_bits() {
        let wanted = |depth, managed: Managed, bits, build| {
            wants_canvas(depth, managed != Managed::No, bits, build)
        };
        let (ten, eleven) = (19045, 26100);
        let any = Depth::Automatic;
        assert!(wanted(any, Managed::No, Some(10), ten));
        assert!(wanted(any, Managed::No, Some(12), ten));
        assert!(wanted(any, Managed::No, None, ten));
        assert!(!wanted(any, Managed::No, Some(8), ten));
        assert!(!wanted(any, Managed::No, Some(10), eleven));
        // Asked for by hand, it is tried whatever Windows says.
        assert!(wanted(Depth::Ten, Managed::No, Some(8), ten));
        assert!(wanted(Depth::Ten, Managed::No, Some(10), eleven));
        assert!(!wanted(Depth::Eight, Managed::No, Some(10), ten));
        // Where Windows converts, it gets all there is.
        let hdr = Managed::Hdr {
            white: 200.0,
            peak: None,
        };
        for managed in [Managed::Yes, hdr] {
            assert!(!wanted(Depth::Ten, managed, Some(10), ten));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_window_gets_eight_bits_and_full_screen_ten() {
        let settings = Settings::default();
        let display = Display::default();
        let format = |full_screen| {
            route(
                &Wish {
                    settings: &settings,
                    display: &display,
                    full_screen,
                },
                wide,
            )
            .format
        };
        assert_eq!(format(false), TextureFormat::Bgra8Unorm);
        assert_eq!(format(true), TextureFormat::Rgb10a2Unorm);
    }
}
