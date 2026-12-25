//! The window's surface: which pixel format goes to the screen, who turns
//! colours into the screen's, and putting a frame there.

use crate::color::{Named, Proof, Screen};
use crate::display::{Display, Managed};
use crate::draw::{Look, Output, Painter, Scene};
use crate::picture::Picture;
use crate::report;
use crate::settings::{Converter, Depth, Settings, Space};
use crate::view::Place;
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
    // one without spreading it. Only full screen, or with Windows composing
    // in light, do 10 bits arrive, and only where the graphics card sends the
    // screen as many.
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

pub struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    adapter: wgpu::Adapter,
    offered: wgpu::SurfaceCapabilities,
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
        }
    }

    /// As far as is known: it takes something asked of the driver to find out.
    fn known(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Asks the driver for a little.
    fn found_out(&self) -> bool {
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
    /// The driver has restarted, and nothing made with it before works any
    /// more. It takes a new `Gpu`.
    Lost,
}

impl Gpu {
    pub fn new(
        window: Arc<Window>,
        wish: &Wish,
        look: impl FnOnce(&Route) -> Look,
    ) -> Result<Gpu, String> {
        let mut wanted =
            wgpu::InstanceDescriptor::new_with_display_handle(Box::new(Arc::clone(&window)));
        wanted.backends = if cfg!(windows) {
            // It takes 10 bits and HDR with every card, and Vulkan only where
            // the card's driver does.
            wgpu::Backends::DX12
        } else if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::VULKAN | wgpu::Backends::GL
        }
        .with_env();
        // Left to choose, it asks for a better one by its file's name alone,
        // which Windows also looks for in the folder a picture is opened from.
        wanted.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
        // Shaders that check draws whose numbers lie in a buffer, of which
        // there are none here, would only make the start slower.
        wanted
            .flags
            .remove(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL);
        let instance = wgpu::Instance::new(wanted);
        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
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
        let loss = Loss::of(&device);
        let offered = surface.get_capabilities(&adapter);
        let card = adapter.get_info();
        report::draws_with(&card);
        let white = white(&card.driver_info);
        let route = Route {
            white,
            ..route(wish, offers(&offered))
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
        let painter = Painter::new(&device, &queue, route.format, look(&route));
        let panels = egui_wgpu::Renderer::new(&device, SHEET, Default::default());
        let gpu = Gpu {
            window,
            surface,
            adapter,
            offered,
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
        };
        gpu.configure();
        Ok(gpu)
    }

    /// The screen's own red, green, blue and white as xy, which only Windows
    /// says.
    pub fn primaries(&self) -> Option<[[f64; 2]; 4]> {
        let said = self.surface.display_hdr_info(&self.adapter).chromaticity?;
        let all = [said.red?, said.green?, said.blue?, said.white?];
        // Zeros stand for not knowing.
        let real = all.iter().flatten().all(|v| *v > 0.0);
        real.then(|| all.map(|xy| xy.map(f64::from)))
    }

    /// Whether the system may be asked to turn the colours into the screen's.
    pub fn system_converts(&self, display: &Display) -> bool {
        system_converts(
            display,
            offers(&self.offered)(
                TextureFormat::Rgba16Float,
                SurfaceColorSpace::ExtendedSrgbLinear,
            ),
        )
    }

    pub fn route_for(&self, wish: &Wish) -> Route {
        Route {
            white: self.white,
            ..route(wish, offers(&self.offered))
        }
    }

    /// Takes on another route, or other colours on the same one.
    pub fn adapt(&mut self, route: Route, look: Look) {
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

    pub fn size(&self) -> [u32; 2] {
        [self.config.width, self.config.height]
    }

    pub fn painter(&mut self) -> &mut Painter {
        &mut self.painter
    }

    fn configure(&self) {
        self.loss
            .unless_lost(|| self.surface.configure(&self.device, &self.config));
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
            let Some(surface) = self.surface.as_hal::<wgpu::hal::api::Metal>() else {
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

    fn put(
        &mut self,
        picture: Option<(&Picture, u64, Place)>,
        panels: &mut Panels,
        patience: Duration,
    ) -> Drawn {
        let peak = picture.map_or(1.0, |(picture, id, _)| self.painter.reach(picture, id));
        #[cfg(target_os = "macos")]
        self.brighten(peak);
        self.past_white = peak > 1.0 && self.painter.room() > 1.0;
        let new = &mut panels.textures;
        upload(&mut self.panels, &self.device, &self.queue, new);
        let frame = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) | CurrentSurfaceTexture::Suboptimal(frame) => {
                Some(frame)
            }
            CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Lost => {
                self.configure();
                // Then there is no surface left to ask.
                if self.loss.known() {
                    return Drawn::Lost;
                }
                match self.surface.get_current_texture() {
                    CurrentSurfaceTexture::Success(frame)
                    | CurrentSurfaceTexture::Suboptimal(frame) => Some(frame),
                    _ => None,
                }
            }
            // All a device lost before says of itself. Any other mistake would
            // have panicked.
            CurrentSurfaceTexture::Validation => return Drawn::Lost,
            _ => None,
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let drawn = frame.map(|frame| {
            let size = self.size();
            let used = !panels.shapes.is_empty();
            if used {
                self.draw_panels(&mut encoder, panels, size);
            }
            let view = frame.texture.create_view(&Default::default());
            let ui = self
                .sheet
                .as_ref()
                .filter(|_| used)
                .map(|(_, group, _)| group);
            let done =
                self.painter
                    .draw(&mut encoder, &view, &Scene { picture, ui, size }, patience);
            (frame, done)
        });
        self.queue.submit([encoder.finish()]);
        for id in panels.textures.free.drain() {
            self.panels.free_texture(&id);
        }
        match drawn {
            Some((frame, done)) => {
                self.window.pre_present_notify();
                self.queue.present(frame);
                if done { Drawn::All } else { Drawn::Part }
            }
            None => Drawn::Nothing,
        }
    }

    pub fn draw(
        &mut self,
        picture: Option<(&Picture, u64, Place)>,
        mut panels: Panels,
        patience: Duration,
    ) -> Drawn {
        let loss = self.loss.clone();
        let drawn = loss.unless_lost(|| self.put(picture, &mut panels, patience));
        panels.textures.clear();
        drawn.unwrap_or(Drawn::Lost)
    }

    /// As when the driver restarts.
    #[cfg(debug_assertions)]
    pub fn lose(&self) {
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
