//! A canvas of 10 bits a colour in a window, by OpenGL.
//!
//! Windows 10 puts together what is in windows with 8 bits a colour. What gets
//! past that is OpenGL: a graphics driver that offers pixels of 10 bits for a
//! window takes them to the screen itself. Which pixels a window has is set
//! once and for all, and one that Direct3D has drawn on takes nothing else, so
//! the canvas is a window of its own that fills the app's.

use glow::HasContext;
use std::cell::Cell;
use std::ffi::{CStr, CString, c_void};
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};
use wgpu::hal::api::Gles;
use wgpu::hal::gles::TextureInner;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, HDC, RDW_INTERNALPAINT, RedrawWindow, ReleaseDC, ValidateRect,
};
use windows::Win32::Graphics::OpenGL::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, OpenInputDesktop,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCSTR, PCWSTR, w};

// Of the extensions to WGL that ask for pixels and a context.
const DRAW_TO_WINDOW: i32 = 0x2001;
const ACCELERATION: i32 = 0x2003;
const SUPPORT_OPENGL: i32 = 0x2010;
const DOUBLE_BUFFER: i32 = 0x2011;
const PIXEL_TYPE: i32 = 0x2013;
const RED_BITS: i32 = 0x2015;
const GREEN_BITS: i32 = 0x2017;
const BLUE_BITS: i32 = 0x2019;
const FULL_ACCELERATION: i32 = 0x2027;
const TYPE_RGBA: i32 = 0x202B;
const SAMPLES: i32 = 0x2042;
const MAJOR_VERSION: i32 = 0x2091;
const MINOR_VERSION: i32 = 0x2092;
const PROFILE_MASK: i32 = 0x9126;
const CORE_PROFILE: i32 = 1;
const RESET_NOTIFICATION: i32 = 0x8256;
const LOSE_CONTEXT_ON_RESET: i32 = 0x8252;

type ChooseFormat =
    unsafe extern "system" fn(HDC, *const i32, *const f32, u32, *mut i32, *mut u32) -> BOOL;
type FormatFacts = unsafe extern "system" fn(HDC, i32, i32, u32, *const i32, *mut i32) -> BOOL;
type NewContext = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;
type SwapInterval = unsafe extern "system" fn(i32) -> BOOL;
/// Whether the driver has restarted since, 0 being no.
pub type ResetStatus = unsafe extern "system" fn() -> u32;

/// A window, and what it is drawn on by.
struct Pane {
    window: HWND,
    to: HDC,
}

impl Pane {
    /// One of its own or one to fill another with, neither of them seen yet.
    fn new(over: Option<HWND>) -> Result<Pane, String> {
        let class = class()?;
        // One that is disabled leaves the mouse, fingers and pens to the one
        // it is in.
        let style = match over {
            Some(_) => WS_CHILD | WS_DISABLED | WS_CLIPSIBLINGS,
            None => WS_POPUP,
        };
        // SAFETY: the class is there for good, and `Drop` gives back what is
        // made here.
        unsafe {
            let window = CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class,
                PCWSTR::null(),
                style,
                0,
                0,
                1,
                1,
                over,
                None,
                None,
                None,
            )
            .map_err(|e| e.to_string())?;
            let to = GetDC(Some(window));
            let pane = Pane { window, to };
            if to.is_invalid() {
                return Err("Windows gives nothing to draw on".into());
            }
            Ok(pane)
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        // SAFETY: both are of this one alone, and made on this thread.
        unsafe {
            ReleaseDC(Some(self.window), self.to);
            let _ = DestroyWindow(self.window);
        }
    }
}

/// The class of the windows made here.
fn class() -> Result<PCWSTR, String> {
    const NAME: PCWSTR = w!("lightcheck canvas");
    static MADE: OnceLock<Result<(), String>> = OnceLock::new();
    let made = MADE.get_or_init(|| {
        let class = WNDCLASSW {
            style: CS_OWNDC,
            lpfnWndProc: Some(told),
            lpszClassName: NAME,
            ..Default::default()
        };
        // SAFETY: the name and the function are there for good.
        match unsafe { RegisterClassW(&raw const class) } {
            0 => Err(windows::core::Error::from_thread().to_string()),
            _ => Ok(()),
        }
    });
    made.clone().map(|()| NAME)
}

/// What Windows tells the canvas. That it has to be drawn anew goes to the
/// window it is in, whose frames are what is drawn on it.
unsafe extern "system" fn told(window: HWND, what: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows calls this with a window that is there, and `what`,
    // `w` and `l` go on as they came.
    unsafe {
        if what == WM_PAINT
            && let Ok(over) = GetParent(window)
        {
            let _ = ValidateRect(Some(window), None);
            let _ = RedrawWindow(Some(over), None, None, RDW_INTERNALPAINT);
            return LRESULT(0);
        }
        DefWindowProcW(window, what, w, l)
    }
}

/// An OpenGL context, on the thread it was made on.
struct Context(HGLRC);

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: it is this one's alone, and Windows takes it off the thread
        // first where it is still on it.
        let _ = unsafe { wglDeleteContext(self.0) };
    }
}

/// A function of the driver's, or of Windows' own OpenGL, for the context that
/// is current.
fn function(name: &CStr) -> *const c_void {
    static LIBRARY: OnceLock<usize> = OnceLock::new();
    let name = PCSTR(name.as_ptr().cast());
    // SAFETY: the name ends in a zero, and lightcheck is linked against the
    // library, which so is there for as long as it runs.
    unsafe {
        let found = wglGetProcAddress(name).map_or(0, |found| found as usize);
        // Some drivers say so with these rather than with nothing.
        if !matches!(found, 0..=3 | usize::MAX) {
            return found as _;
        }
        let library = *LIBRARY.get_or_init(|| {
            GetModuleHandleW(w!("opengl32.dll")).map_or(0, |library| library.0 as usize)
        });
        GetProcAddress(HMODULE(library as _), name).map_or(std::ptr::null(), |found| found as _)
    }
}

/// The same as a function to be called.
///
/// # Safety
///
/// `F` has to be the type of the function of that name.
unsafe fn known<F: Copy>(name: &CStr) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    let found = function(name);
    // SAFETY: it is one, by what the caller holds to, and not null.
    (!found.is_null()).then(|| unsafe { std::mem::transmute_copy(&found) })
}

/// What only a graphics driver has: how to ask it for pixels and for a context.
#[derive(Clone, Copy)]
struct Asks {
    choose: ChooseFormat,
    facts: FormatFacts,
    new_context: NewContext,
}

/// Windows' own way to get at those, which is a context of the simplest kind on
/// a window of its own.
fn plain() -> Result<(Asks, Pane, Context), String> {
    let pane = Pane::new(None)?;
    // SAFETY: the window and the context are there for as long as they are
    // used, and the functions have the types their extensions give them.
    unsafe {
        let plain = PIXELFORMATDESCRIPTOR {
            nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
            nVersion: 1,
            dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
            iPixelType: PFD_TYPE_RGBA,
            cColorBits: 24,
            ..Default::default()
        };
        let any = ChoosePixelFormat(pane.to, &raw const plain);
        SetPixelFormat(pane.to, any, &raw const plain).map_err(|e| e.to_string())?;
        let context = Context(wglCreateContext(pane.to).map_err(|e| e.to_string())?);
        wglMakeCurrent(pane.to, context.0).map_err(|e| e.to_string())?;
        let (Some(choose), Some(facts), Some(new_context)) = (
            known::<ChooseFormat>(c"wglChoosePixelFormatARB"),
            known::<FormatFacts>(c"wglGetPixelFormatAttribivARB"),
            known::<NewContext>(c"wglCreateContextAttribsARB"),
        ) else {
            return Err("the graphics driver has no OpenGL of its own".into());
        };
        let asks = Asks {
            choose,
            facts,
            new_context,
        };
        Ok((asks, pane, context))
    }
}

/// The graphics driver, loaded and held on to by a thread of its own. Without
/// any context left, it might begin anew for the next.
pub struct Driver {
    asks: Asks,
    /// The thread is over once this goes.
    _held: Sender<()>,
}

impl Driver {
    pub fn load() -> Result<Driver, String> {
        let (send, coming) = channel();
        std::thread::spawn(move || {
            let (_held, over) = channel();
            // The context goes first, and the window it is on after it.
            let (asks, _pane, _context) = match plain() {
                Ok(first) => first,
                Err(why) => return drop(send.send(Err(why))),
            };
            let _ = send.send(Ok(Driver { asks, _held }));
            let _ = over.recv();
        });
        coming
            .recv()
            .unwrap_or_else(|_| Err("the graphics driver fails as it is loaded".into()))
    }
}

pub struct Canvas {
    /// What is sent to the screen and not on it yet.
    sent: Cell<Option<glow::Fence>>,
    /// No frame has been seen since it got its size.
    resized: Cell<bool>,
    /// Nobody sees the window yet, and no frame waits for the screen.
    pub hurries: Cell<bool>,
    /// Sets how many of the screen's own frames each one stays for at least.
    interval: Option<SwapInterval>,
    /// Reads what is to be shown.
    from: glow::Framebuffer,
    gl: glow::Context,
    /// Asks whether the driver has restarted, which not every one can say.
    pub reset: Option<ResetStatus>,
    // Dropped in this order: what is drawn with it, then the context, then the
    // window that is on.
    context: Context,
    pane: Pane,
}

impl Canvas {
    /// One that fills a window, drawn on by this thread alone from then on. Or
    /// why there is none to be had here.
    pub fn new(over: HWND, driver: Driver) -> Result<Canvas, String> {
        let Asks {
            choose,
            facts,
            new_context,
        } = driver.asks;
        // SAFETY: the windows and contexts here are there for as long as they
        // are used, the functions have the types their extensions give them,
        // and each list ends in a zero.
        unsafe {
            let pane = Pane::new(Some(over))?;
            let format = deep(pane.to, choose, facts)
                .ok_or("the graphics driver offers no pixels of 10 bits for windows")?;
            let mut about = PIXELFORMATDESCRIPTOR::default();
            let size = size_of::<PIXELFORMATDESCRIPTOR>() as u32;
            DescribePixelFormat(pane.to, format, size, Some(&raw mut about));
            SetPixelFormat(pane.to, format, &raw const about).map_err(|e| e.to_string())?;
            let context = [true, false]
                .into_iter()
                .find_map(|says_of_resets| modern(pane.to, new_context, says_of_resets))
                .ok_or("the graphics driver's OpenGL is too old")?;
            wglMakeCurrent(pane.to, context.0).map_err(|e| e.to_string())?;

            let gl = glow::Context::from_loader_function_cstr(function);
            let from = gl.create_framebuffer()?;
            let reset = [c"glGetGraphicsResetStatus", c"glGetGraphicsResetStatusARB"]
                .into_iter()
                .find_map(|name| known::<ResetStatus>(name));
            Ok(Canvas {
                sent: Cell::new(None),
                resized: Cell::new(true),
                hurries: Cell::new(false),
                interval: known::<SwapInterval>(c"wglSwapIntervalEXT"),
                from,
                gl,
                reset,
                context,
                pane,
            })
        }
    }

    /// What wgpu draws with, by the context of this canvas.
    pub fn adapter(&self) -> Option<wgpu::Adapter> {
        let mut wanted = wgpu::InstanceDescriptor::new_without_display_handle();
        // None of its own.
        wanted.backends = wgpu::Backends::empty();
        let instance = wgpu::Instance::new(wanted);
        let find = |name: &str| CString::new(name).map_or(std::ptr::null(), |name| function(&name));
        // SAFETY: the context is current on this thread, the only one that
        // draws, until the canvas goes, which it does last.
        unsafe {
            let own = wgpu::hal::gles::Adapter::new_external(find, Default::default())?;
            Some(instance.create_adapter_from_hal::<Gles>(own))
        }
    }

    pub fn resize(&self, [width, height]: [u32; 2]) {
        let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS;
        let (width, height) = (width as i32, height as i32);
        // SAFETY: the window is this one's own.
        let _ = unsafe { SetWindowPos(self.pane.window, None, 0, 0, width, height, flags) };
        self.resized.set(true);
    }

    /// Has all that is asked of OpenGL from here on go to the canvas. Nothing
    /// of lightcheck's changes that, but what others load into it might, as
    /// the system's window for opening files does. Gives whether it does.
    pub fn hold(&self) -> bool {
        // SAFETY: window and context are this one's own, on their own thread.
        unsafe {
            wglGetCurrentContext() == self.context.0
                || wglMakeCurrent(self.pane.to, self.context.0).is_ok()
        }
    }

    /// Whether what is drawn gets to the window at all, tried with a texture of
    /// its size: a driver may offer more than it does. The canvas is seen from
    /// then on, and what it is laid over no more.
    pub fn works(&self, drawn: &wgpu::Texture) -> bool {
        let gl = &self.gl;
        // SAFETY: the context is current on this thread.
        let error = || unsafe { gl.get_error() } != glow::NO_ERROR;
        // Mistakes made before are not this one's. There is no end to them once
        // the context is lost.
        let _ = (0..100).take_while(|_| error()).count();
        self.pace(0);
        let shown = || self.lay(drawn) && !error() && self.swap();
        // It is black until the first one, and perhaps no larger than it was at
        // first until the second.
        shown();
        // SAFETY: the window is this one's own.
        let _ = unsafe { ShowWindow(self.pane.window, SW_SHOWNA) };
        shown() && shown()
    }

    fn pace(&self, frames: i32) -> bool {
        // SAFETY: the context is current on this thread.
        self.interval
            .is_none_or(|set| unsafe { set(frames).as_bool() })
    }

    fn swap(&self) -> bool {
        // SAFETY: the window is this one's own.
        unsafe { SwapBuffers(self.pane.to) }.is_ok()
    }

    /// Puts a texture of the canvas' size on what is shown next, if the driver
    /// lets it.
    fn lay(&self, drawn: &wgpu::Texture) -> bool {
        let (gl, size) = (&self.gl, drawn.size());
        let (w, h) = (size.width as i32, size.height as i32);
        // SAFETY: the context is current on this thread, and the texture was
        // made with it and lives until the call is over.
        unsafe {
            let Some(texture) = drawn.as_hal::<Gles>() else {
                return false;
            };
            let TextureInner::Texture { raw, target } = texture.inner else {
                return false;
            };
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.from));
            gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                target,
                Some(raw),
                0,
            );
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            let whole =
                gl.check_framebuffer_status(glow::READ_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            // Each would change what gets there.
            for changes in [glow::SCISSOR_TEST, glow::FRAMEBUFFER_SRGB, glow::DITHER] {
                gl.disable(changes);
            }
            // A window's rows go from the bottom up, and wgpu's from the top
            // down.
            gl.blit_framebuffer(
                0,
                h,
                w,
                0,
                0,
                0,
                w,
                h,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            // Held on to, it would outlive the picture it was drawn for.
            gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                target,
                None,
                0,
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            whole
        }
    }

    /// Shows a texture of the canvas' size. The one before has to be on its way
    /// to the screen first: a driver takes several ahead, and the picture would
    /// trail behind the hand that moves it. Gives whether it is.
    pub fn show(&self, drawn: &wgpu::Texture) -> bool {
        const MOST: i32 = 100_000_000;
        let gl = &self.gl;
        // SAFETY: the context is current on this thread, and the fences were
        // made with it.
        unsafe {
            if let Some(before) = self.sent.take() {
                gl.client_wait_sync(before, glow::SYNC_FLUSH_COMMANDS_BIT, MOST);
                gl.delete_sync(before);
            }
            // Some drivers take on a new size only as a frame is shown, which
            // is still cut off at the one before, and out of sight they needn't
            // show any.
            if self.resized.get() {
                self.resized
                    .set(!IsWindowVisible(self.pane.window).as_bool());
                self.pace(0);
                self.lay(drawn);
                self.swap();
            }
            // No faster than the screen, whose pace is what sets the window's.
            self.pace(i32::from(!self.hurries.get()));
            let shown = self.lay(drawn) && self.swap();
            self.sent
                .set(gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok());
            shown
        }
    }
}

/// Whether the screen shows the desktop that lightcheck is on. Windows has
/// another one for its lock screen and for asking about an admin's rights, and
/// some drivers show nothing of this one in the meantime.
pub fn on_screen() -> bool {
    // SAFETY: what is opened is closed again.
    unsafe {
        OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS)
            .is_ok_and(|desktop| CloseDesktop(desktop).is_ok())
    }
}

/// Pixels of 10 bits for red, green and blue each, by their number.
///
/// # Safety
///
/// The functions have to be the driver's own, and `to` a window's.
unsafe fn deep(to: HDC, choose: ChooseFormat, facts: FormatFacts) -> Option<i32> {
    let wanted = [
        [DRAW_TO_WINDOW, 1],
        [SUPPORT_OPENGL, 1],
        [DOUBLE_BUFFER, 1],
        [ACCELERATION, FULL_ACCELERATION],
        [PIXEL_TYPE, TYPE_RGBA],
        [RED_BITS, 10],
        [GREEN_BITS, 10],
        [BLUE_BITS, 10],
        [0, 0],
    ];
    let (mut found, mut count) = ([0; 64], 0);
    // SAFETY: the list ends in a zero, and there is as much room as is said.
    let any = unsafe {
        choose(
            to,
            wanted.as_flattened().as_ptr(),
            std::ptr::null(),
            found.len() as u32,
            found.as_mut_ptr(),
            &raw mut count,
        )
    };
    let count = if any.as_bool() { count as usize } else { 0 };
    let fact = |format: i32, what: i32| {
        let mut value = 0;
        // SAFETY: one is asked for, and there is room for one.
        let said = unsafe { facts(to, format, 0, 1, &raw const what, &raw mut value) };
        said.as_bool().then_some(value)
    };
    found.into_iter().take(count).find(|&format| {
        // What is asked for is the least of each, and nothing can be copied
        // over to pixels made of several.
        [RED_BITS, GREEN_BITS, BLUE_BITS]
            .into_iter()
            .all(|bits| fact(format, bits) == Some(10))
            && fact(format, SAMPLES).unwrap_or(0) == 0
    })
}

/// A context of a version that wgpu draws with.
///
/// # Safety
///
/// The function has to be the driver's own, and `to` a window's with its
/// pixels set.
unsafe fn modern(to: HDC, new: NewContext, says_of_resets: bool) -> Option<Context> {
    [[4, 5], [4, 3]].into_iter().find_map(|[major, minor]| {
        let mut wanted = vec![
            [MAJOR_VERSION, major],
            [MINOR_VERSION, minor],
            [PROFILE_MASK, CORE_PROFILE],
        ];
        if says_of_resets {
            wanted.push([RESET_NOTIFICATION, LOSE_CONTEXT_ON_RESET]);
        }
        wanted.push([0, 0]);
        // SAFETY: the list ends in a zero.
        let context = unsafe { new(to, HGLRC::default(), wanted.as_flattened().as_ptr()) };
        (!context.is_invalid()).then_some(Context(context))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Named;
    use crate::draw::Painter;
    use crate::drawtest::{look, scene_of, sixteen};
    use std::time::Duration;

    /// A window to have a canvas in.
    struct Over(HWND);

    impl Drop for Over {
        fn drop(&mut self) {
            // SAFETY: it is this one's own, and made on this thread.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn over(width: i32, height: i32) -> Over {
        let style = WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN;
        let (class, name) = (w!("STATIC"), PCWSTR::null());
        let none = WINDOW_EX_STYLE::default();
        // SAFETY: Windows has this class itself.
        let made = unsafe {
            CreateWindowExW(
                none, class, name, style, 0, 0, width, height, None, None, None, None,
            )
        };
        Over(made.expect("a window"))
    }

    /// Each value of 10 bits is on the canvas as it is in the picture, with the
    /// picture the right way up. What the driver makes of the canvas from there
    /// on nobody but someone in front of the screen can tell.
    #[test]
    fn every_ten_bit_value_reaches_the_canvas_unchanged() {
        let (width, height) = (1024, 48);
        let over = over(width, height);
        let canvas = match Driver::load().and_then(|driver| Canvas::new(over.0, driver)) {
            Ok(canvas) => canvas,
            // As without a graphics card.
            Err(why) => return eprintln!("no canvas here to try: {why}"),
        };
        let adapter = canvas.adapter().expect("what wgpu draws with");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("what wgpu draws with");
        canvas.resize([width as u32, height as u32]);
        let value = |x: usize| (x as f64 * 65535.0 / 1023.0).round() as u16;
        let picture = sixteen([1024, 48], Named::AdobeRgb, |x, y| {
            [value(x), value(1023 - x), value((x + 9 * y) % 1024)]
        });
        let format = wgpu::TextureFormat::Rgb10a2Unorm;
        let mut painter = Painter::new(&device, &queue, format, look(Named::AdobeRgb, None));
        let (scene, size) = scene_of(&picture, 1, 0, 1.0);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        // The second time around, what it says of itself is still true.
        for _ in 0..2 {
            let mut encoder = device.create_command_encoder(&Default::default());
            let view = texture.create_view(&Default::default());
            assert!(painter.draw(&mut encoder, &view, &scene, Duration::from_secs(60)));
            queue.submit([encoder.finish()]);
            assert!(canvas.hold() && canvas.works(&texture) && canvas.show(&texture));
            // SAFETY: the context is current here.
            assert!(on_screen());
            assert!(canvas.reset.is_none_or(|reset| unsafe { reset() } == 0));
            assert!(canvas.lay(&texture));
            let mut bytes = vec![0; (width * height * 4) as usize];
            // SAFETY: the context is current here, and there is as much room as
            // the pixels take.
            unsafe {
                canvas.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
                canvas.gl.read_buffer(glow::BACK);
                canvas.gl.read_pixels(
                    0,
                    0,
                    width,
                    height,
                    glow::RGBA,
                    glow::UNSIGNED_INT_2_10_10_10_REV,
                    glow::PixelPackData::Slice(Some(&mut bytes)),
                );
            }
            for (i, got) in crate::drawtest::ten_bits(&bytes).into_iter().enumerate() {
                // OpenGL counts rows from the bottom.
                let (x, y) = (i as u32 % 1024, height as u32 - 1 - i as u32 / 1024);
                assert_eq!(got, [x, 1023 - x, (x + 9 * y) % 1024], "at {x}, {y}");
            }
        }
    }
}
