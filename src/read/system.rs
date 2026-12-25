//! The system's own readers, for what none of ours makes anything of: rare
//! formats, and those a system learns before lightcheck does.

use super::{Ask, Error};
use crate::picture::Picture;

/// What names of files only macOS reads end in.
pub const OF_MACOS: &[&str] = &["astc", "ktx", "pct", "pict", "pvr"];

/// The same for the system this runs on.
pub const ENDS: &[&str] = if cfg!(target_os = "macos") {
    OF_MACOS
} else {
    &[]
};

#[cfg(target_os = "macos")]
pub fn read(bytes: &[u8], ask: &Ask) -> Result<Picture, Error> {
    use super::{believable, broken, room};
    use crate::color::{Named, Source};
    use crate::picture::{About, Full, Level, Light, Turn};
    use objc2_core_foundation::{CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
        CGImageByteOrderInfo, CGImageComponentInfo, kCGColorSpaceExtendedLinearSRGB,
    };
    use objc2_image_io::{CGImageSource, kCGImagePropertyOrientation};

    let data = CFData::from_bytes(bytes);
    // SAFETY: here and below, the options are what has to be right, and there
    // are none.
    let source = unsafe { CGImageSource::with_data(&data, None) }.ok_or(Error::Unknown)?;
    let pages = unsafe { source.count() };
    if pages == 0 {
        return Err(Error::Unknown);
    }
    let page = ask.page.min(pages - 1);
    let image = unsafe { source.image_at_index(page, None) }.ok_or(Error::Unknown)?;
    let size = [CGImage::width(Some(&image)), CGImage::height(Some(&image))];
    believable(size, bytes.len())?;
    ask.go_on()?;

    // Drawn into light, the picture's colours come out converted, and those
    // sRGB doesn't have lie below 0 or above 1.
    let mut light: Vec<Light> = room(size[0], size[1], 1)?;
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceExtendedLinearSRGB }));
    let layout = CGImageAlphaInfo::PremultipliedLast.0
        | CGImageComponentInfo::Float.0
        | CGImageByteOrderInfo::Order16Little.0;
    // SAFETY: there are as many bytes as the size and the layout ask for, and
    // the context is gone before they are used for anything else.
    let context = unsafe {
        CGBitmapContextCreate(
            light.as_mut_ptr().cast(),
            size[0],
            size[1],
            16,
            size[0] * size_of::<Light>(),
            space.as_deref(),
            layout,
        )
    };
    let context = context.ok_or_else(|| broken("it can't be drawn"))?;
    let whole = CGRect::new(CGPoint::ZERO, CGSize::new(size[0] as f64, size[1] as f64));
    CGContext::draw_image(Some(&context), whole, Some(&image));
    drop(context);
    // One with damaged data draws nothing, and nobody says so.
    if light.iter().all(|pixel| pixel[3].to_f32() == 0.0) {
        return Err(broken("it is empty"));
    }

    let turn = unsafe { source.properties_at_index(page, None) }
        .and_then(|about: CFRetained<CFDictionary>| {
            // SAFETY: the key is a string, and what it leads to is only taken
            // for a number if it is one.
            let about = unsafe { about.cast_unchecked::<CFString, CFType>() };
            let value = about.get(unsafe { kCGImagePropertyOrientation })?;
            value.downcast_ref::<CFNumber>()?.as_i32()
        })
        .and_then(|turn| u32::try_from(turn).ok());
    let about = About {
        format: "read by macOS",
        bits: CGImage::bits_per_component(Some(&image)) as u32,
        turn: Turn::from_exif(turn.unwrap_or(1)),
        pages,
        ..About::default()
    };
    let full = Full::Light(Level { size, light });
    Ok(Picture::new(size, Source::linear(Named::Srgb), full, about))
}

#[cfg(windows)]
pub fn read(bytes: &[u8], ask: &Ask) -> Result<Picture, Error> {
    use super::{believable, broken, convert, room};
    use crate::color::Source;
    use crate::picture::{About, Alpha, Coded, Sample};
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::Interface as _;

    // Another decoder than these may be asked for more rows than there are
    // bytes in a 32-bit number.
    const ROWS: u32 = 64;
    let unknown = |_: windows::core::Error| Error::Unknown;
    // SAFETY: each call is given what its documentation asks for: buffers as
    // long as they say they are, and objects made a line before.
    unsafe {
        // Every reading thread is lightcheck's own, and may be asked again.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(unknown)?;
        let stream = factory.CreateStream().map_err(unknown)?;
        stream.InitializeFromMemory(bytes).map_err(unknown)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(unknown)?;
        let pages = decoder.GetFrameCount().map_err(unknown)?.max(1);
        let frame = decoder
            .GetFrame((ask.page as u32).min(pages - 1))
            .map_err(unknown)?;
        let (mut width, mut height) = (0, 0);
        frame
            .GetSize(&raw mut width, &raw mut height)
            .map_err(broken)?;
        let size = [width as usize, height as usize];
        believable(size, bytes.len())?;
        let format = frame.GetPixelFormat().map_err(broken)?;
        let kind: IWICPixelFormatInfo = factory
            .CreateComponentInfo(&raw const format)
            .and_then(|info| info.cast())
            .map_err(broken)?;
        let channels = kind.GetChannelCount().map_err(broken)?.max(1);
        let bits = kind.GetBitsPerPixel().map_err(broken)? / channels;
        let deep = bits > 8;
        let (wanted, sample, held) = if deep {
            (GUID_WICPixelFormat64bppRGBA, Sample::U16, 16)
        } else {
            (GUID_WICPixelFormat32bppRGBA, Sample::U8, 8)
        };
        let converter = factory.CreateFormatConverter().map_err(broken)?;
        converter
            .Initialize(
                &frame,
                &raw const wanted,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(broken)?;
        let mut pixels = room(size[0], size[1], 4 * sample.bytes())?;
        let stride = size[0] * 4 * sample.bytes();
        for (i, rows) in pixels.chunks_mut(stride * ROWS as usize).enumerate() {
            ask.go_on()?;
            let area = WICRect {
                X: 0,
                Y: i as i32 * ROWS as i32,
                Width: width as i32,
                Height: (rows.len() / stride) as i32,
            };
            converter
                .CopyPixels(&raw const area, stride as u32, rows)
                .map_err(broken)?;
        }

        let source = profile(&factory, &frame).and_then(|icc| Source::from_icc(&icc));
        let about = About {
            format: "read by Windows",
            bits: held,
            pages: pages as usize,
            ..About::default()
        };
        let coded = Coded::packed(pixels, size[0], sample, 3, Alpha::Straight);
        convert::picture(size, coded, source, about, ask)
    }
}

/// The colour profile of a picture Windows reads, if it is one for RGB: the
/// pixels are made that whatever they were.
#[cfg(windows)]
unsafe fn profile(
    factory: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
    frame: &windows::Win32::Graphics::Imaging::IWICBitmapFrameDecode,
) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::WICColorContextProfile;
    // SAFETY: as in `read`.
    unsafe {
        let mut count = 0;
        frame.GetColorContexts(&mut [], &raw mut count).ok()?;
        let mut contexts = Vec::new();
        for _ in 0..count.min(16) {
            contexts.push(Some(factory.CreateColorContext().ok()?));
        }
        frame.GetColorContexts(&mut contexts, &raw mut count).ok()?;
        contexts.into_iter().flatten().find_map(|context| {
            if context.GetType().ok()? != WICColorContextProfile {
                return None;
            }
            let mut length = 0;
            let _ = context.GetProfileBytes(&mut [], &raw mut length);
            let mut icc = vec![0; length as usize];
            context.GetProfileBytes(&mut icc, &raw mut length).ok()?;
            (icc.get(16..20) == Some(b"RGB ")).then_some(icc)
        })
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn read(_: &[u8], _: &Ask) -> Result<Picture, Error> {
    Err(Error::Unknown)
}
