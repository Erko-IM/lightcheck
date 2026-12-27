//! What the system says about the screen a window is on: its colour profile,
//! how many bits it takes, and whether the system converts colours itself.
//!
//! macOS always converts. Windows does with HDR or automatic colour
//! management on, and otherwise passes values on untouched, each app being
//! left to use the profile. X11 only ever passes them on.

use crate::color::{self, Named};
use std::sync::Arc;
use winit::window::Window;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Display {
    pub name: Option<String>,
    /// What Windows tells it from all others by, also at the next start.
    #[cfg(windows)]
    pub device: Option<String>,
    /// The ICC profile set for it.
    pub profile: Option<Arc<Vec<u8>>>,
    /// What that profile calls itself.
    pub title: Option<String>,
    /// Its red, green, blue and white as xy by its own account, where the
    /// system has no profile to give.
    pub primaries: Option<[[f64; 2]; 4]>,
    /// Per channel, on the way to the screen.
    pub bits: Option<u32>,
    pub managed: Managed,
    /// An app may have Windows manage colour on it, or leave that be.
    pub manageable: bool,
}

#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "not every system can be each of them")
)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Managed {
    /// Values reach the screen as an app sends them.
    #[default]
    No,
    /// The system turns every app's colours into the screen's.
    Yes,
    /// The same, with a normal white of this many nits among brighter ones, up
    /// to the peak of the screen where that is known.
    Hdr { white: f32, peak: Option<f32> },
}

impl Display {
    #[cfg(not(windows))]
    fn of(window: &Window) -> Display {
        system::of(window).unwrap_or_default().titled()
    }

    fn titled(mut self) -> Display {
        self.title = self.profile.as_ref().and_then(|icc| color::title(icc));
        self
    }

    /// What the screen is that a window is on, for later, with what the screen
    /// says of itself where nobody else does: Windows is asked away from the
    /// window, which has other things to do until it has answered, or was before
    /// there was one.
    pub fn asked(window: &Window) -> impl FnOnce() -> Display + use<> {
        #[cfg(windows)]
        {
            let answer = system::screen_of(window).map(ahead::answer);
            move || answer.and_then(|answer| answer()).unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            let display = Display::of(window);
            move || display
        }
    }

    /// The same for whenever Windows has answered, unless it still manages colour
    /// on the screen `as_before`.
    #[cfg(windows)]
    pub fn told(
        window: &Window,
        as_before: Option<Managed>,
        tell: impl FnOnce(Display) + Send + 'static,
    ) {
        if let Some(screen) = system::screen_of(window) {
            std::thread::spawn(move || {
                let display = system::of(screen)?;
                (as_before != Some(display.managed)).then(|| tell(display.asked_itself(screen)))
            });
        }
    }

    /// With what the screen says of itself, where nobody else does.
    #[cfg(windows)]
    fn asked_itself(mut self, screen: usize) -> Display {
        if self.unknown() {
            self.primaries = system::primaries(screen);
            if let Some(device) = &self.device {
                // The next start asks again where it can't be kept.
                let _ = known::keep(device, self.primaries);
            }
        }
        self
    }

    /// Has Windows manage colour on the screen a window is on, for every app,
    /// or leave that be.
    pub fn manage(window: &Window, on: bool) -> Result<(), String> {
        #[cfg(windows)]
        return system::manage(window, on);
        #[cfg(not(windows))]
        {
            let _ = (window, on);
            Err("Only Windows has a switch for that".into())
        }
    }

    /// Whether nobody has said what colours it shows: Windows gives a screen
    /// without a profile of its own the one of sRGB.
    pub fn unknown(&self) -> bool {
        self.profile.is_none() || self.title.as_ref().is_some_and(|t| t.starts_with("sRGB"))
    }

    /// What the screen says of itself, where nobody else has said anything and
    /// it shows more than sRGB. One for sRGB is never quite exact, and taking
    /// it for just that is what every other app does.
    pub fn own(&self) -> Option<[[f64; 2]; 4]> {
        let wide = self.unknown() && self.nearest() != Some(Named::Srgb);
        self.primaries.filter(|_| wide)
    }

    /// The space nearest to what the screen says it shows.
    pub fn nearest(&self) -> Option<Named> {
        let own = self.primaries?;
        let far = |space: &Named| -> f64 {
            // Without the white, which only tells DCI-P3 from Display P3, the
            // one of the two that screens are set to and that comes first.
            let pairs = own.iter().zip(space.primaries()).take(3);
            pairs
                .map(|(a, b)| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2))
                .sum()
        };
        Named::ALL
            .into_iter()
            .min_by(|a, b| far(a).total_cmp(&far(b)))
    }
}

/// What screens have said of themselves, kept from one start to the next.
#[cfg(windows)]
mod known {
    use crate::settings;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::{fs, io};

    type Said = Option<[[f64; 2]; 4]>;
    /// Red, green, blue and white, by what Windows tells the screen by. There
    /// are none of one that says nothing.
    type All = BTreeMap<String, Vec<[f64; 2]>>;
    const FILE: &str = "screens.toml";

    pub fn all_in(folder: &Path) -> All {
        let text = fs::read_to_string(folder.join(FILE));
        text.ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Nothing if it hasn't been asked yet.
    pub fn of(device: &str) -> Option<Said> {
        Some(
            all_in(&settings::folder()?).get(device)?[..]
                .try_into()
                .ok(),
        )
    }

    pub fn keep(device: &str, said: Said) -> io::Result<()> {
        keep_in(
            &settings::folder().ok_or(io::ErrorKind::NotFound)?,
            device,
            said,
        )
    }

    pub fn keep_in(folder: &Path, device: &str, said: Said) -> io::Result<()> {
        let mut all = all_in(folder);
        // One that said something once has just not been heard this time.
        if said.is_none() && all.contains_key(device) {
            return Ok(());
        }
        let said = said.map_or(Vec::new(), Vec::from);
        if all.insert(device.into(), said.clone()) == Some(said) {
            return Ok(());
        }
        fs::create_dir_all(folder)?;
        let text = toml::to_string(&all).map_err(io::Error::other)?;
        let new = folder.join(format!("screens.{}.new", std::process::id()));
        fs::write(&new, text)?;
        fs::rename(&new, folder.join(FILE))
    }
}

/// What the screen is that the window is about to open on, asked while there is
/// no window yet. Windows takes its time to answer, and what a picture looks
/// like depends on it.
#[cfg(windows)]
mod ahead {
    use super::{Display, known, system};
    use crate::settings::Placed;
    use std::panic::catch_unwind;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    use std::thread::spawn;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    /// Set once Windows has answered.
    type Answer = Arc<OnceLock<Option<Display>>>;

    static BEGUN: Mutex<Option<(usize, Answer)>> = Mutex::new(None);

    fn ask(screen: usize) -> Answer {
        let answer = Answer::default();
        let to = Arc::clone(&answer);
        spawn(move || {
            // Whatever goes wrong, somebody waits for it.
            let said = catch_unwind(|| about(screen));
            let _ = to.set(said.ok().flatten());
        });
        answer
    }

    pub fn begin(placed: Option<&Placed>) {
        // Before that, places are not where they are to an app that knows of
        // scaled screens.
        // SAFETY: a call with nothing but a number.
        let said =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if said.is_err() {
            return;
        }
        let middle = placed.map(|at| {
            [(at.x, at.w), (at.y, at.h)].map(|(at, side)| at.saturating_add_unsigned(side / 2))
        });
        let screen = system::screen_at(middle.unwrap_or_default());
        *BEGUN.lock().unwrap_or_else(PoisonError::into_inner) = Some((screen, ask(screen)));
    }

    /// The one that was asked ahead, for whoever draws ahead.
    pub fn expected() -> Option<impl FnOnce() -> Option<Display> + Send> {
        let begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = Arc::clone(&begun.as_ref()?.1);
        Some(move || answer.wait().clone())
    }

    /// What there is to know of this screen. What was asked ahead is good for one
    /// window, as it may be something else by the next.
    pub fn answer(screen: usize) -> impl FnOnce() -> Option<Display> {
        let begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner).take();
        let begun = begun.filter(|(of, _)| *of == screen);
        let answer = begun.map_or_else(|| ask(screen), |(_, answer)| answer);
        move || answer.wait().clone()
    }

    /// With what the screen said of itself some other time, if it ever did, as
    /// Windows takes the longest to ask it.
    fn about(screen: usize) -> Option<Display> {
        let mut display = system::of(screen)?;
        let known = display.device.as_deref().and_then(known::of);
        Some(match known.filter(|_| display.unknown()) {
            Some(said) => {
                display.primaries = said;
                display
            }
            None => display.asked_itself(screen),
        })
    }
}
#[cfg(windows)]
pub use ahead::{begin, expected};

#[cfg(target_os = "macos")]
mod system {
    use super::{Display, Managed};
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_app_kit::{
        NSApplicationDidChangeScreenParametersNotification, NSBitsPerSampleFromDepth, NSScreen,
        NSView, NSWindow,
    };
    use objc2_foundation::NSNotificationCenter;
    use std::sync::Arc;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    pub fn screen(window: &Window) -> Option<Retained<NSScreen>> {
        own(window)?.screen()
    }

    pub fn own(window: &Window) -> Option<Retained<NSWindow>> {
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the window is alive, and so is its view, and winit's
        // windows are only ever used on the main thread.
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        view.window()
    }

    /// How many times brighter than white the screen gets at the moment, or
    /// `None` for one that never does. It has more the darker it is set.
    pub fn room(window: &Window) -> Option<f32> {
        let screen = screen(window)?;
        if screen.maximumPotentialExtendedDynamicRangeColorComponentValue() <= 1.0 {
            return None;
        }
        let now = screen.maximumExtendedDynamicRangeColorComponentValue();
        // A screen set up as a reference is exact only up to here, and 0 is
        // for one that isn't.
        let exact = screen.maximumReferenceExtendedDynamicRangeColorComponentValue();
        let room = if exact > 0.0 { now.min(exact) } else { now };
        Some(room.max(1.0) as f32)
    }

    /// Calls back whenever anything about the screens changes, how much
    /// brighter than white they get too, for as long as it lives.
    pub struct Watcher(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    impl Watcher {
        pub fn new(changed: impl Fn() + 'static) -> Watcher {
            let block = RcBlock::new(move |_| changed());
            // SAFETY: the name is AppKit's own constant, which it only ever
            // sends from the main thread, and the block is kept by the center.
            Watcher(unsafe {
                NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                    Some(NSApplicationDidChangeScreenParametersNotification),
                    None,
                    None,
                    &block,
                )
            })
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            // SAFETY: this is what `new` was given for it.
            unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.0.as_ref()) };
        }
    }

    pub fn of(window: &Window) -> Option<Display> {
        let screen = screen(window)?;
        let profile = screen.colorSpace().and_then(|space| space.ICCProfileData());
        Some(Display {
            name: Some(screen.localizedName().to_string()),
            profile: profile.map(|data| Arc::new(data.to_vec())),
            bits: u32::try_from(NSBitsPerSampleFromDepth(screen.depth())).ok(),
            managed: Managed::Yes,
            ..Display::default()
        })
    }
}

#[cfg(target_os = "macos")]
pub use system::{
    Watcher as MacWatcher, own as mac_window, room as mac_room, screen as mac_screen,
};
#[cfg(all(unix, not(target_os = "macos")))]
pub use system::{begin_full as begin_full_x11, deep as deep_x11, id as x11_id};
#[cfg(windows)]
pub use system::{cover, front, handle, most_bits, paint, pointer, settle};

#[cfg(windows)]
mod system {
    use super::{Display, Managed};
    use crate::quick::Pixel;
    use std::sync::Arc;
    use windows::Win32::Devices::Display::*;
    use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_OUTPUT_DESC1, IDXGIFactory1, IDXGIOutput6,
    };
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::ColorSystem::GetICMProfileW;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GetClientRect, GetCursorPos, GetForegroundWindow, SetForegroundWindow,
        WM_NCACTIVATE,
    };
    use windows::core::{BOOL, Interface, PCWSTR, PWSTR};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    /// What Windows knows a window by.
    pub fn handle(window: &Window) -> Option<HWND> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
            _ => None,
        }
    }

    /// Has a window that is shown stay out of sight, for as long as there is
    /// nothing in it to see. Windows takes in what is drawn on such a one, but
    /// not on one that isn't shown.
    pub fn cover(window: &Window, covered: bool) {
        let Some(window) = handle(window) else { return };
        // How it opens is nothing to see either.
        let whats = [DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_CLOAK];
        let value = BOOL::from(covered);
        let size = size_of::<BOOL>() as u32;
        // SAFETY: a window, and a value of the size and the kind both take.
        unsafe {
            if covered {
                // Its title looks from the start as it does once it is in front.
                DefWindowProcW(window, WM_NCACTIVATE, WPARAM(1), LPARAM(0));
            }
            for what in whats {
                let _ = DwmSetWindowAttribute(window, what, (&raw const value).cast(), size);
            }
        }
    }

    /// Has the window be the one that keys go to. Says whether it wasn't and is now.
    ///
    /// Making it that takes Windows longer than all else about a window, so it
    /// is shown without at first.
    pub fn front(window: &Window) -> bool {
        let Some(window) = handle(window) else {
            return false;
        };
        // SAFETY: calls with a window or nothing.
        unsafe {
            if GetForegroundWindow() == window {
                return false;
            }
            let _ = SetForegroundWindow(window);
            // Windows has the say, as over someone at work elsewhere by now.
            let is = GetForegroundWindow() == window;
            if !is {
                DefWindowProcW(window, WM_NCACTIVATE, WPARAM(0), LPARAM(0));
            }
            is
        }
    }

    /// Waits until what the graphics card drew last is in its window, which is
    /// from the next frame of the screen on. What Windows itself draws is there
    /// at once.
    pub fn settle() {
        // SAFETY: a call without anything.
        let _ = unsafe { DwmFlush() };
    }

    /// Puts pixels in all of a window by what Windows itself draws with, which
    /// is there before any graphics driver. Says whether they are.
    pub fn paint(window: &Window, pixels: &[Pixel], [width, height]: [u32; 2]) -> bool {
        let Some(window) = handle(window) else {
            return false;
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // From the top row down.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(pixels.len(), width as usize * height as usize);
        // SAFETY: there are as many pixels as the header says, and what is
        // drawn on is given back.
        unsafe {
            let to = GetDC(Some(window));
            let from = pixels.as_ptr().cast();
            let info = &raw const info;
            let (w, h) = (width, height);
            let rows = SetDIBitsToDevice(to, 0, 0, w, h, 0, 0, 0, h, from, info, DIB_RGB_COLORS);
            ReleaseDC(Some(window), to);
            rows == height as i32 && GdiFlush().as_bool()
        }
    }

    /// Where in a window the pointer is, if it is in there.
    pub fn pointer(window: &Window) -> Option<[f64; 2]> {
        let (window, mut at, mut inside) = (handle(window)?, POINT::default(), RECT::default());
        // SAFETY: a window, and room for what is asked.
        unsafe {
            GetCursorPos(&raw mut at).ok()?;
            GetClientRect(window, &raw mut inside).ok()?;
            ScreenToClient(window, &raw mut at).ok().ok()?;
        }
        let there = (0..inside.right).contains(&at.x) && (0..inside.bottom).contains(&at.y);
        there.then(|| [at.x, at.y].map(f64::from))
    }

    /// The bit that is on while Windows composes in light.
    const ADVANCED: u32 = 1 << 1;

    /// What Windows knows of a screen's colours since version 24H2, and how it
    /// is told to manage them. The bindings have neither yet.
    const GET_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
    const SET_WCG_STATE: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(17);

    #[repr(C)]
    #[derive(Default)]
    struct ColorInfo2 {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        flags: u32,
        encoding: u32,
        bits: u32,
        /// 0 is with 8 bits and nothing managed, 1 is managed, 2 is HDR.
        mode: u32,
    }

    #[repr(C)]
    struct SetWcgState {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        on: u32,
    }

    impl ColorInfo2 {
        /// Windows can manage colour there, and no policy is against it.
        fn manageable(&self) -> bool {
            const LIMITED_BY_POLICY: u32 = 1 << 3;
            const WIDE_COLOR_SUPPORTED: u32 = 1 << 6;
            self.flags & (LIMITED_BY_POLICY | WIDE_COLOR_SUPPORTED) == WIDE_COLOR_SUPPORTED
        }
    }

    pub fn manage(window: &Window, on: bool) -> Result<(), String> {
        let found = screen_of(window).and_then(info);
        let info = found.ok_or("Windows doesn't say which screen this is")?;
        let path = path(&info.szDevice).ok_or("Windows doesn't say what the screen is on")?;
        let state = SetWcgState {
            header: header::<SetWcgState>(
                SET_WCG_STATE,
                path.targetInfo.adapterId,
                path.targetInfo.id,
            ),
            on: on.into(),
        };
        // SAFETY: the packet starts with its header, which has its size.
        match unsafe { DisplayConfigSetDeviceInfo((&raw const state).cast()) } {
            0 => Ok(()),
            error => Err(format!("Windows can't, with error {error:#x}")),
        }
    }

    /// The screen a window is on, or most of it, by the number that Windows and
    /// any thread knows it by.
    pub fn screen_of(window: &Window) -> Option<usize> {
        let window = handle(window)?;
        // SAFETY: the window is alive.
        Some(unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }.0 as usize)
    }

    /// The screen that this place is on, or else the main one.
    pub fn screen_at([x, y]: [i32; 2]) -> usize {
        // SAFETY: a call with nothing but numbers.
        unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTOPRIMARY) }.0 as usize
    }

    fn info(screen: usize) -> Option<MONITORINFOEXW> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a MONITORINFOEXW and says so by its size, and Windows
        // knows of a screen that is gone.
        let found = unsafe { GetMonitorInfoW(HMONITOR(screen as _), (&raw mut info).cast()) };
        found.as_bool().then_some(info)
    }

    /// What Windows itself knows of a screen, which any thread may ask.
    pub fn of(screen: usize) -> Option<Display> {
        let info = info(screen)?;
        let mut display = Display {
            profile: profile(&info.szDevice),
            ..Display::default()
        };
        if let Some(path) = path(&info.szDevice) {
            describe(&path, HMONITOR(screen as _), &mut display);
        }
        Some(display.titled())
    }

    /// What the graphics card knows of a screen.
    fn about(monitor: HMONITOR) -> Option<DXGI_OUTPUT_DESC1> {
        // SAFETY: nothing but calls to objects that are there for as long.
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
            let cards = (0..).map_while(|i| factory.EnumAdapters1(i).ok());
            let mut screens =
                cards.flat_map(|card| (0..).map_while(move |i| card.EnumOutputs(i).ok()));
            screens.find_map(|screen| {
                let about = screen.cast::<IDXGIOutput6>().ok()?.GetDesc1().ok()?;
                (about.Monitor == monitor).then_some(about)
            })
        }
    }

    /// How many nits a screen in HDR gets to: as Windows' own calibration
    /// found, or else as the screen says of itself. This says for certain that
    /// a screen is in HDR, and nothing of automatic colour management.
    fn hdr(monitor: HMONITOR) -> Option<f32> {
        about(monitor)
            .filter(|about| about.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
            .map(|about| about.MaxLuminance)
    }

    /// The red, green, blue and white of a screen as xy, by its own account.
    pub fn primaries(screen: usize) -> Option<[[f64; 2]; 4]> {
        let said = about(HMONITOR(screen as _))?;
        let all = [
            said.RedPrimary,
            said.GreenPrimary,
            said.BluePrimary,
            said.WhitePoint,
        ];
        // Zeros stand for not knowing.
        let real = all.iter().flatten().all(|v| *v > 0.0);
        real.then(|| all.map(|xy| xy.map(f64::from)))
    }

    /// How many bits a colour the screen gets that gets the most, if Windows
    /// says so of any, and whether it manages the colours of one of them.
    pub fn most_bits() -> (Option<u32>, bool) {
        let about = |path: &DISPLAYCONFIG_PATH_INFO| {
            let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                header: header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(
                    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                    path.targetInfo.adapterId,
                    path.targetInfo.id,
                ),
                ..Default::default()
            };
            // SAFETY: the packet starts with its header, which has its size.
            let known = unsafe { DisplayConfigGetDeviceInfo((&raw mut color).cast()) } == 0;
            // SAFETY: the union's bits are read as the number they are.
            let managed = known && unsafe { color.Anonymous.value } & ADVANCED != 0;
            let bits = Some(color.bitsPerColorChannel).filter(|&bits| known && bits > 0);
            (bits, managed)
        };
        let all: Vec<_> = paths().unwrap_or_default().iter().map(about).collect();
        let most = all.iter().filter_map(|(bits, _)| *bits).max();
        (most, all.iter().any(|(_, managed)| *managed))
    }

    /// The profile set for a screen, there being none while Windows manages
    /// colour itself.
    fn profile(device: &[u16]) -> Option<Arc<Vec<u8>>> {
        let mut name = [0u16; 1024];
        let mut length = name.len() as u32;
        // SAFETY: `device` ends in a zero, as Windows wrote it, and `length`
        // is the room there is in `name`.
        let found = unsafe {
            let screen = CreateDCW(
                PCWSTR(device.as_ptr()),
                PCWSTR(device.as_ptr()),
                PCWSTR::null(),
                None,
            );
            if screen.is_invalid() {
                return None;
            }
            let found = GetICMProfileW(screen, &raw mut length, Some(PWSTR(name.as_mut_ptr())));
            let _ = DeleteDC(screen);
            found
        };
        if !found.as_bool() {
            return None;
        }
        let end = name.iter().position(|&c| c == 0)?;
        std::fs::read(String::from_utf16(&name[..end]).ok()?)
            .ok()
            .map(Arc::new)
    }

    /// The ways from the graphics cards to all screens in use.
    fn paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
        let (mut paths, mut modes) = (Vec::new(), Vec::new());
        // SAFETY: the counts are those of the arrays they come with, which
        // Windows filled in as many of as it then says.
        unsafe {
            let (mut path_count, mut mode_count) = (0, 0);
            let flags = QDC_ONLY_ACTIVE_PATHS;
            if GetDisplayConfigBufferSizes(flags, &raw mut path_count, &raw mut mode_count)
                != ERROR_SUCCESS
            {
                return None;
            }
            paths.resize(path_count as usize, DISPLAYCONFIG_PATH_INFO::default());
            modes.resize(mode_count as usize, DISPLAYCONFIG_MODE_INFO::default());
            let status = QueryDisplayConfig(
                flags,
                &raw mut path_count,
                paths.as_mut_ptr(),
                &raw mut mode_count,
                modes.as_mut_ptr(),
                None,
            );
            if status != ERROR_SUCCESS {
                return None;
            }
            paths.truncate(path_count as usize);
        }
        Some(paths)
    }

    /// The one to the screen of this name.
    fn path(device: &[u16]) -> Option<DISPLAYCONFIG_PATH_INFO> {
        paths()?.into_iter().find(|path| {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    path.sourceInfo.adapterId,
                    path.sourceInfo.id,
                ),
                ..Default::default()
            };
            // SAFETY: the packet starts with its header, which has its size.
            unsafe {
                DisplayConfigGetDeviceInfo((&raw mut source).cast()) == 0
                    && source.viewGdiDeviceName == *device
            }
        })
    }

    fn header<T>(
        kind: DISPLAYCONFIG_DEVICE_INFO_TYPE,
        adapter: windows::Win32::Foundation::LUID,
        id: u32,
    ) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: kind,
            size: size_of::<T>() as u32,
            adapterId: adapter,
            id,
        }
    }

    fn describe(path: &DISPLAYCONFIG_PATH_INFO, monitor: HMONITOR, display: &mut Display) {
        let (adapter, id) = (path.targetInfo.adapterId, path.targetInfo.id);
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                adapter,
                id,
            ),
            ..Default::default()
        };
        let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(
                DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                adapter,
                id,
            ),
            ..Default::default()
        };
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: header::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(
                DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                adapter,
                id,
            ),
            ..Default::default()
        };
        let mut newer = ColorInfo2 {
            header: header::<ColorInfo2>(GET_COLOR_INFO_2, adapter, id),
            ..Default::default()
        };
        // SAFETY: each packet starts with its header, which has its size, and
        // the union's bits are read as the number they are.
        let (bits, newer) = unsafe {
            if DisplayConfigGetDeviceInfo((&raw mut target).cast()) == 0 {
                let text = |all: &[u16]| {
                    let end = all.iter().position(|&c| c == 0).unwrap_or(all.len());
                    Some(String::from_utf16_lossy(&all[..end])).filter(|n| !n.is_empty())
                };
                display.name = text(&target.monitorFriendlyDeviceName);
                display.device = text(&target.monitorDevicePath);
            }
            if DisplayConfigGetDeviceInfo((&raw mut color).cast()) != 0 {
                return;
            }
            if DisplayConfigGetDeviceInfo((&raw mut white).cast()) != 0 {
                white.SDRWhiteLevel = 1000;
            }
            let known = DisplayConfigGetDeviceInfo((&raw mut newer).cast()) == 0;
            (color.Anonymous.value, known.then_some(newer))
        };
        display.manageable = newer.as_ref().is_some_and(ColorInfo2::manageable);
        display.bits = Some(color.bitsPerColorChannel).filter(|&bits| bits > 0);
        // Bit 1 is on while Windows composes in light, and bit 2 while it
        // manages colour on a screen in SDR. What that one says with HDR on as
        // well isn't known, where Windows doesn't name the mode itself.
        let composed = newer
            .as_ref()
            .map_or(bits & ADVANCED != 0, |info| info.mode != 0);
        let peak = composed.then(|| hdr(monitor)).flatten();
        let managed = match &newer {
            Some(info) => info.mode == 1,
            None => bits & 4 != 0 && peak.is_none(),
        };
        display.managed = match (composed, managed) {
            (false, _) => Managed::No,
            (true, true) => Managed::Yes,
            // In thousandths of 80 nits.
            (true, false) => {
                let white = white.SDRWhiteLevel as f32 / 1000.0 * 80.0;
                // Some screens say 0 or next to nothing.
                let peak = peak.filter(|peak| *peak > white);
                Managed::Hdr { white, peak }
            }
        };
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod system {
    use super::Display;
    use std::sync::Arc;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    pub fn of(window: &Window) -> Option<Display> {
        let monitor = window.current_monitor();
        let name = monitor.as_ref().and_then(|m| m.name());
        let x11 = matches!(
            window.window_handle().ok()?.as_raw(),
            RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
        );
        if !x11 {
            // A Wayland compositor keeps the profile to itself, and takes
            // colours in a space the app names.
            return Some(Display {
                name,
                ..Display::default()
            });
        }
        // The first screen's profile is in one property, and the others' in
        // ones numbered from 1.
        let index = monitor
            .and_then(|m| window.available_monitors().position(|other| other == m))
            .unwrap_or(0);
        let property = if index == 0 {
            "_ICC_PROFILE".into()
        } else {
            format!("_ICC_PROFILE_{index}")
        };
        Some(Display {
            name,
            profile: property_of_root(&property).map(Arc::new),
            ..Display::default()
        })
    }

    /// Whether X's screen has 10 bits a colour, for which its windows by
    /// default have a kind of pixel that wgpu doesn't know.
    pub fn deep() -> bool {
        x11rb::connect(None).is_ok_and(|(connection, screen)| {
            let roots = &connection.setup().roots;
            roots.get(screen).is_some_and(|root| root.root_depth == 30)
        })
    }

    /// The number X11 knows a window by.
    pub fn id(window: &Window) -> Option<u32> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
            RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
            _ => None,
        }
    }

    /// Has a window of X11 that isn't in sight yet come up in full screen. By
    /// itself winit asks for that only once the window was there in its own
    /// size.
    pub fn begin_full(window: &Window) -> Option<()> {
        let id = id(window)?;
        let (connection, _) = x11rb::connect(None).ok()?;
        let atom = |name: &str| {
            let atom = connection.intern_atom(false, name.as_bytes()).ok()?;
            Some(atom.reply().ok()?.atom)
        };
        let (state, full) = (atom("_NET_WM_STATE")?, atom("_NET_WM_STATE_FULLSCREEN")?);
        let set =
            connection.change_property32(PropMode::APPEND, id, state, AtomEnum::ATOM, &[full]);
        set.ok()?.check().ok()
    }

    fn property_of_root(name: &str) -> Option<Vec<u8>> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let atom = connection
            .intern_atom(true, name.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == 0 {
            return None;
        }
        let reply = connection
            .get_property(false, root, atom, AtomEnum::ANY, 0, 1 << 22)
            .ok()?
            .reply()
            .ok()?;
        Some(reply.value).filter(|v| v.len() > 128)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn what_a_screen_said_is_there_the_next_time() {
        let folder = format!("lightcheck-screens-{}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        let [one, other] = [r"\\?\DISPLAY#GSM5BBF#5&1&0&UID4#{e6f0}", "other"];
        let said = [Named::AdobeRgb, Named::DisplayP3].map(Named::primaries);
        assert!(known::all_in(&folder).is_empty());
        for (device, said) in [(one, said[0]), (other, said[0]), (other, said[1])] {
            known::keep_in(&folder, device, Some(said)).unwrap();
        }
        known::keep_in(&folder, "says nothing", None).unwrap();
        known::keep_in(&folder, one, None).unwrap();
        let all = known::all_in(&folder);
        let there = [one, other, "says nothing"].map(|device| &all[device][..]);
        assert_eq!((all.len(), there), (3, [&said[0][..], &said[1], &[]]));
        std::fs::write(folder.join("screens.toml"), "damaged").unwrap();
        assert!(known::all_in(&folder).is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_screen_is_named_after_the_space_it_is_nearest_to() {
        let white = [0.3127, 0.3290];
        // As screens say of themselves: a plain office one, a laptop with fewer
        // colours than that, a gaming one, and one made for photographers.
        for (own, want) in [
            (
                [[0.64, 0.33], [0.31, 0.61], [0.15, 0.06], white],
                Named::Srgb,
            ),
            (
                [[0.58, 0.35], [0.33, 0.56], [0.15, 0.12], white],
                Named::Srgb,
            ),
            (
                [[0.68, 0.31], [0.27, 0.66], [0.15, 0.06], white],
                Named::DisplayP3,
            ),
            (
                [[0.67, 0.32], [0.21, 0.70], [0.15, 0.05], white],
                Named::AdobeRgb,
            ),
        ] {
            let display = Display {
                primaries: Some(own),
                ..Display::default()
            };
            assert_eq!(display.nearest(), Some(want));
        }
        assert_eq!(Display::default().nearest(), None);
    }

    #[test]
    fn a_screen_is_asked_only_where_nobody_knows_and_it_shows_more_than_srgb() {
        let white = [0.3135, 0.3291];
        // As Windows passes them on of a wide screen, and of one for sRGB.
        let wide = [[0.6797, 0.3154], [0.2803, 0.6738], [0.1523, 0.0498], white];
        let plain = [[0.6455, 0.3301], [0.3096, 0.6172], [0.1523, 0.0732], white];
        let own = |primaries, title: Option<&str>| {
            let display = Display {
                profile: title.map(|_| Arc::default()),
                title: title.map(Into::into),
                primaries: Some(primaries),
                ..Display::default()
            };
            display.own()
        };
        assert_eq!(own(wide, None), Some(wide));
        assert_eq!(own(wide, Some("sRGB IEC61966-2.1")), Some(wide));
        assert_eq!(own(wide, Some("Calibrated last week")), None);
        assert_eq!(own(plain, None), None);
        assert_eq!(Display::default().own(), None);
    }
}
