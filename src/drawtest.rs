//! Holds what the GPU draws against what it should.

use crate::color::{self, D50, Kind, Matrix, Named, Proof, Screen, Source, Table};
use crate::draw::{Look, Output, Painter, Scene, in_time, into_memory};
use crate::gain::{self, Gain, How};
use crate::picture::{About, Alpha, Coded, Full, Level, Picture, Sample, Turn};
use crate::quick;
use crate::table::{FromXyz, ToXyz};
use crate::view::{Frame, View, Zoom};
use half::f16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

fn gpu() -> (wgpu::Device, wgpu::Queue) {
    static GPU: OnceLock<(wgpu::Device, wgpu::Queue)> = OnceLock::new();
    GPU.get_or_init(open_gpu).clone()
}

fn open_gpu() -> (wgpu::Device, wgpu::Queue) {
    // WGPU_BACKEND=gl is for the drawing done by OpenGL.
    let wanted = wgpu::InstanceDescriptor::new_without_display_handle();
    let instance = wgpu::Instance::new(wanted.with_env());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("a GPU to test on");
    // Textures as large as the app's.
    let wanted = wgpu::DeviceDescriptor {
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        ..Default::default()
    };
    pollster::block_on(adapter.request_device(&wanted)).expect("a GPU to test on")
}

pub fn look(space: Named, levels: Option<u32>) -> Look {
    look_on(Screen::named(space), levels)
}

fn look_on(screen: Screen, levels: Option<u32>) -> Look {
    let screen = Arc::new(screen);
    Look {
        output: Output::Screen(Arc::clone(&screen)),
        gamut: Some(screen),
        proof: None,
        warn: false,
        levels,
        behind: 0.0,
    }
}

pub fn sixteen(
    size: [usize; 2],
    space: Named,
    value: impl Fn(usize, usize) -> [u16; 3],
) -> Picture {
    let mut bytes = Vec::with_capacity(size[0] * size[1] * 6);
    for y in 0..size[1] {
        for x in 0..size[0] {
            bytes.extend(value(x, y).iter().flat_map(|v| v.to_le_bytes()));
        }
    }
    let source = Source::named(space);
    assert!(matches!(source.kind, Kind::Curves(_)));
    let table = Table::of_bits(&source, 16);
    let coded = Coded::packed(bytes, size[0], Sample::U16, 3, Alpha::None);
    Picture::new(
        size,
        source,
        Full::Coded(coded, table),
        About {
            bits: 16,
            ..About::default()
        },
    )
}

fn at_full_size(
    picture: &Picture,
    quarters: u8,
    look: Look,
    format: wgpu::TextureFormat,
) -> (Vec<u8>, [u32; 2]) {
    drawn(picture, quarters, 1.0, look, format)
}

fn at_zoom(picture: &Picture, zoom: f64, look: Look, format: wgpu::TextureFormat) -> Vec<u8> {
    drawn(picture, 0, zoom, look, format).0
}

fn drawn(
    picture: &Picture,
    quarters: u8,
    zoom: f64,
    look: Look,
    format: wgpu::TextureFormat,
) -> (Vec<u8>, [u32; 2]) {
    let (device, queue) = gpu();
    let mut painter = Painter::new(&device, &queue, format, look);
    let (scene, size) = scene_of(picture, 1, quarters, zoom);
    (into_memory(&mut painter, &scene), size)
}

/// A picture with this number in a window of its size.
pub fn scene_of(picture: &Picture, id: u64, quarters: u8, zoom: f64) -> (Scene<'_>, [u32; 2]) {
    let view = View {
        zoom: Zoom::By(zoom),
        quarters,
        ..View::default()
    };
    let size = view
        .turned(picture.turn)
        .turned(picture.size)
        .map(|v| (v as f64 * zoom) as u32);
    let frame = Frame {
        x: 0.0,
        y: 0.0,
        w: size[0].into(),
        h: size[1].into(),
    };
    let place = view.place(picture.size, picture.turn, frame);
    let scene = Scene {
        picture: Some((picture, id, place)),
        passes: false,
        ui: None,
        size,
    };
    (scene, size)
}

pub fn ten_bits(bytes: &[u8]) -> Vec<[u32; 3]> {
    let (pixels, _) = bytes.as_chunks();
    pixels
        .iter()
        .map(|&pixel| u32::from_le_bytes(pixel))
        .map(|v| [v & 1023, v >> 10 & 1023, v >> 20 & 1023])
        .collect()
}

/// The reason for the whole app: each of the 1024 values of a 10-bit screen
/// arrives there as it is in the file, across the seams between tiles too.
#[test]
fn every_ten_bit_value_reaches_the_screen_unchanged() {
    for space in [
        Named::AdobeRgb,
        Named::Srgb,
        Named::DisplayP3,
        Named::ProPhoto,
    ] {
        let value = |x: usize| (x as f64 * 65535.0 / 1023.0).round() as u16;
        let picture = sixteen([1024, 600], space, |x, y| {
            [value(x), value(1023 - x), value((x + y) % 1024)]
        });
        let (bytes, _) = at_full_size(
            &picture,
            0,
            look(space, None),
            wgpu::TextureFormat::Rgb10a2Unorm,
        );
        for (i, got) in ten_bits(&bytes).into_iter().enumerate() {
            let (x, y) = (i as u32 % 1024, i as u32 / 1024);
            assert_eq!(got, [x, 1023 - x, (x + y) % 1024], "{space:?} at {x}, {y}");
        }
    }
}

/// Colours from all over a space.
fn spread(space: Named) -> Picture {
    let value = |i: usize| (i * 40_503 % 65_536) as u16;
    sixteen([256, 64], space, |x, y| {
        [value(x * 3 + y), value(x + y * 7), value(x * y + 11)]
    })
}

/// What the GPU makes of each pixel in ten bits, and what `want` makes of its
/// XYZ.
fn both(
    picture: &Picture,
    look: Look,
    want: impl Fn([f64; 3]) -> [f32; 3],
) -> Vec<([u32; 3], [u32; 3])> {
    let (bytes, _) = at_full_size(picture, 0, look, wgpu::TextureFormat::Rgb10a2Unorm);
    let across = picture.size[0];
    let got = ten_bits(&bytes).into_iter().enumerate();
    got.map(|(i, got)| {
        let mut light = [[0f32; 4]];
        picture.row(i % across, i / across, &mut light);
        let light = [0, 1, 2].map(|c| light[0][c].into());
        let want = want(crate::color::apply(&picture.source.to_xyz, light));
        (got, want.map(|v| (v * 1023.0).round() as u32))
    })
    .collect()
}

fn off((got, want): &([u32; 3], [u32; 3])) -> u32 {
    (0..3).map(|c| got[c].abs_diff(want[c])).max().unwrap_or(0)
}

#[test]
fn the_gpu_agrees_with_the_cpu_from_one_space_to_another() {
    for (from, to) in [
        (Named::AdobeRgb, Named::DisplayP3),
        (Named::DisplayP3, Named::Srgb),
        (Named::ProPhoto, Named::AdobeRgb),
    ] {
        let screen = Screen::named(to);
        for pair in both(&spread(from), look(to, None), |xyz| screen.encode(xyz)) {
            assert!(off(&pair) <= 1, "{from:?} to {to:?}: {pair:?}");
        }
    }
}

const SCREEN: &[u8] = include_bytes!("../testdata/tables/lab-16.icc");
const INK: &[u8] = include_bytes!("../testdata/tables/ink-16.icc");

#[test]
fn the_gpu_agrees_with_the_cpu_on_a_screen_with_tables() {
    let screen = Screen::from_icc(SCREEN).unwrap();
    assert!(screen.cube.is_some());
    let look = look_on(screen.clone(), None);
    for pair in both(&spread(Named::AdobeRgb), look, |xyz| screen.encode(xyz)) {
        assert!(off(&pair) <= 1, "{pair:?}");
    }
}

/// A preview on paper goes through a cube, where the tables themselves say
/// what each colour becomes.
#[test]
fn a_preview_shows_what_ink_makes_of_a_picture() {
    let profile = moxcms::ColorProfile::new_from_slice(INK).unwrap();
    let there = FromXyz::new(&profile).unwrap();
    let back = ToXyz::new(&profile).unwrap();
    let screen = Screen::named(Named::ProPhoto);
    let look = Look {
        proof: Proof::from_icc(INK).map(Arc::new),
        ..look(Named::ProPhoto, None)
    };
    let mut pairs = both(&spread(Named::Srgb), look, |xyz| {
        screen.encode(back.measured(there.run(xyz)))
    });
    pairs.sort_by_key(off);
    // In 1023, as all of these are.
    assert!(
        off(&pairs[pairs.len() / 2]) <= 4,
        "{:?}",
        pairs[pairs.len() / 2]
    );
    assert!(
        off(&pairs[pairs.len() * 9 / 10]) <= 12,
        "{:?}",
        pairs[pairs.len() * 9 / 10]
    );
}

/// Another screen's black may be lighter than this one's, which marks none of
/// the dark shades as lost on it. Colours it doesn't have are.
#[test]
fn only_colours_that_dont_fit_are_marked() {
    let marked = |value: [u16; 3], proof: Option<Proof>| {
        let picture = sixteen([64, 64], Named::ProPhoto, |_, _| value);
        let look = Look {
            proof: proof.map(Arc::new),
            warn: true,
            ..look(Named::Srgb, None)
        };
        let (bytes, _) = at_full_size(&picture, 0, look, wgpu::TextureFormat::Rgb10a2Unorm);
        let first = ten_bits(&bytes)[0];
        ten_bits(&bytes).iter().any(|pixel| *pixel != first)
    };
    for grey in [0, 2_000, 9_000, 30_000, 65_535] {
        assert!(!marked([grey; 3], None), "{grey} here");
        assert!(!marked([grey; 3], Proof::from_icc(SCREEN)), "{grey} there");
    }
    assert!(marked([0, 65_535, 0], None));
    assert!(marked([0, 65_535, 0], Proof::from_icc(SCREEN)));
}

const WIDE: usize = 64;

/// Greys of so much light, side by side.
fn bands(bands: &[f32]) -> Picture {
    let size = [WIDE * bands.len(), 32];
    let pixel = |i: usize| {
        let light = f16::from_f32(bands[i % size[0] / WIDE]);
        [light, light, light, f16::ONE]
    };
    let light = (0..size[0] * size[1]).map(pixel).collect();
    Picture::new(
        size,
        Source::linear(Named::Srgb),
        Full::Light(Level { size, light }),
        About::default(),
    )
}

/// What a system that converts gets for each pixel, on a screen that goes so
/// many times past white. White is 2.5 there.
fn sent(picture: &Picture, room: f32, change: impl FnOnce(&mut Look)) -> Vec<[f32; 4]> {
    let mut look = Look {
        output: Output::Extended { white: 2.5, room },
        ..look(Named::Srgb, None)
    };
    change(&mut look);
    let (bytes, _) = at_full_size(picture, 0, look, wgpu::TextureFormat::Rgba16Float);
    half_lights(&bytes)
}

fn half_lights(bytes: &[u8]) -> Vec<[f32; 4]> {
    let (pixels, _) = bytes.as_chunks::<8>();
    let half = |b: &[u8]| f16::from_le_bytes([b[0], b[1]]).to_f32();
    pixels
        .iter()
        .map(|p| [0, 2, 4, 6].map(|i| half(&p[i..])))
        .collect()
}

#[test]
fn light_past_white_rolls_off_unless_the_screen_goes_there() {
    let lights = [0.1, 0.4, 1.0, 2.0, 4.0];
    let picture = bands(&lights);
    let middle = |band: usize| band * WIDE + WIDE / 2;

    let ends = look(Named::Srgb, None);
    let (bytes, _) = at_full_size(&picture, 0, ends, wgpu::TextureFormat::Rgb10a2Unorm);
    let got = ten_bits(&bytes);
    let screen = Screen::named(Named::Srgb);
    let at_white = [0.1f32, 0.4, 0.755, 0.898, 1.0];
    for (band, want) in at_white.into_iter().enumerate() {
        let want = screen.encode(D50.map(|v| v * f64::from(want)))[0] * 1023.0;
        let got = got[middle(band)];
        assert!(
            (got[0] as f32 - want).abs() <= 1.0,
            "{band}: {got:?} {want}"
        );
    }

    // On one with some of the room, light keeps up to half of that, and the
    // brightest is as bright as it gets.
    for (room, want) in [
        (1.0, at_white),
        (2.0, [0.1, 0.4, 1.0, 1.555, 2.0]),
        (3.0, [0.1, 0.4, 1.0, 1.92, 3.0]),
        (4.0, lights),
        (f32::MAX, lights),
    ] {
        let got = sent(&picture, room, |_| ());
        for (band, want) in want.into_iter().enumerate() {
            let red = got[middle(band)][0] / 2.5;
            assert!((red / want - 1.0).abs() < 2e-3, "{room}, {band}: {red}");
        }
    }
}

/// How bright the screen gets matters to nothing that ends at white: neither
/// to the photos most are, nor to what is seen as another screen shows it.
/// Pictures of every kind the GPU is sent as they are, larger than a tile and
/// with an odd row and column out at the end, are drawn as those the processor
/// has made light of.
#[test]
fn tiles_made_by_the_gpu_are_those_the_processor_makes() {
    let size = [1303, 657];
    let format = wgpu::TextureFormat::Rgba16Float;
    let (device, queue) = gpu();
    let kinds = [Sample::U8, Sample::U16, Sample::U16Swapped];
    let all = kinds.into_iter().flat_map(|sample| {
        let ways = [(1, 1), (3, 3), (3, 4), (1, 2)];
        ways.map(|(colors, channels)| (sample, colors, channels))
    });
    for (sample, colors, channels) in all {
        let bits = 8 * sample.bytes() as u32;
        let row = size[0] * channels * sample.bytes();
        // Not at the start of its file, nor right after each other.
        let (start, stride) = (13, row + 7);
        let bytes = (0..start + stride * size[1]).map(|i| ((i * 40_503) >> 7) as u8);
        let source = Source::named(Named::AdobeRgb);
        let table = Table::of_bits(&source, bits);
        let coded = Coded {
            bytes: Arc::new(bytes.collect()),
            start,
            stride,
            sample,
            colors,
            channels,
            alpha: Alpha::None,
        };
        assert!(coded.holds(size));
        let about = About {
            bits,
            ..About::default()
        };
        let picture = Picture::new(size, source, Full::Coded(coded, table), about);
        let look = Look {
            output: Output::Extended {
                white: 1.0,
                room: 1.0,
            },
            ..look(Named::Srgb, None)
        };
        for (level, zoom) in [1.0, 0.5, 0.25].into_iter().enumerate() {
            let (scene, _) = scene_of(&picture, 1, 0, zoom);
            let [by_gpu, by_hand] = [true, false].map(|gpu| {
                let mut painter = Painter::new(&device, &queue, format, look.clone());
                assert!(painter.unpacks(&picture, level), "nothing to try");
                if !gpu {
                    painter.unpack_nothing();
                }
                half_lights(&into_memory(&mut painter, &scene))
            });
            // The processor's smaller copies are rounded to half the precision,
            // once each time they are halved.
            let most = if level == 0 { 0.0 } else { 1e-3 };
            let both = by_gpu.iter().flatten().zip(by_hand.iter().flatten());
            let far = both.map(|(a, b)| (a - b).abs());
            let far = far.fold(0f32, f32::max);
            assert!(
                far <= most,
                "{sample:?} {colors} of {channels} at {zoom}: {far}"
            );
        }
    }
}

/// What the last picture was made in is used again, and nothing of it is seen in
/// the next.
#[test]
fn nothing_is_left_of_the_picture_before() {
    let wide = |seed: usize| {
        sixteen([1100, 40], Named::AdobeRgb, move |x, y| {
            [x * seed, y * 991, (x + y) * 77].map(|v| (v % 65_536) as u16)
        })
    };
    let small = |seed: usize| {
        sixteen([90, 30], Named::AdobeRgb, move |x, _| {
            [(x * seed) as u16; 3]
        })
    };
    let all = [wide(31), small(500), wide(97), small(700), wide(31)];
    let alone: Vec<_> = all
        .iter()
        .map(|picture| sent(picture, 4.0, |_| ()))
        .collect();
    let mut shown = Shown::new();
    let look = |id: usize| (id + 1) as u64;
    for (id, picture) in all.iter().enumerate().chain(all.iter().enumerate()) {
        shown.0.keep_only(&[look(id)]);
        assert!(shown.whole(picture, look(id)) == alone[id], "{id}");
    }
    assert!(alone[0] == alone[4] && alone[0] != alone[2]);
}

/// The first look at a picture is the processor's, and nobody is to see the
/// graphics card take over from it.
#[test]
fn the_first_look_is_what_the_graphics_card_draws() {
    let size = [1301, 807];
    let value = |x: usize, y: usize| {
        let noise = (x * 7919 + y * 104_729 + x * y * 31) % 9000;
        let edge = (x / 37 + y / 23) % 3 * 24_000;
        [noise + edge, edge + 9000 - noise, noise * 7].map(|v| v as u16)
    };
    let deep = sixteen(size, Named::AdobeRgb, value);
    let source = Source::named(Named::Srgb);
    let about = || About {
        bits: 8,
        ..About::default()
    };
    let eight = |colors: usize, channels: usize, alpha| {
        let bytes = (0..size[0] * size[1]).flat_map(|i| {
            let [r, g, b] = value(i % size[0], i / size[0]).map(|v| (v >> 8) as u8);
            [r, g, b, (i / 5) as u8].into_iter().take(channels)
        });
        let coded = Coded {
            colors,
            ..Coded::packed(bytes.collect(), size[0], Sample::U8, 3, alpha)
        };
        let full = Full::Coded(coded, Table::of_bits(&source, 8));
        Picture::new(size, source.clone(), full, about())
    };
    let mut bright = sixteen(size, Named::DisplayP3, value);
    bright.peak = 3.0;
    let pictures = [
        ("16 bits", deep),
        ("8 bits", eight(3, 3, Alpha::None)),
        ("a grey with more to it", eight(1, 3, Alpha::None)),
        ("one seen through", eight(3, 4, Alpha::Straight).ready()),
        ("one brighter than white", bright),
    ];
    let (device, queue) = gpu();
    let window = [900, 610];
    for (name, mut picture) in pictures {
        for (zoom, turn) in [
            (1.0, 1),
            (1.0, 6),
            (0.69, 1),
            (0.47, 8),
            (0.31, 1),
            (0.2, 3),
        ] {
            picture.turn = Turn::from_exif(turn);
            let view = View {
                zoom: Zoom::By(zoom),
                ..View::default()
            };
            let [w, h] = window.map(f64::from);
            let frame = Frame {
                x: 0.0,
                y: 0.0,
                w,
                h,
            };
            let place = view.place(size, picture.turn, frame);
            let look = Look {
                behind: 0.05,
                ..look(Named::AdobeRgb, Some(256))
            };
            let sides = window.map(|v| v as usize);
            let first = quick::apart(|| quick::drawn(&picture, place, &look, sides)).unwrap();
            let format = wgpu::TextureFormat::Bgra8Unorm;
            let mut painter = Painter::new(&device, &queue, format, look);
            let scene = Scene {
                picture: Some((&picture, 1, place)),
                passes: false,
                ui: None,
                size: window,
            };
            let then = into_memory(&mut painter, &scene);
            let both = first.as_flattened().iter().zip(&then);
            let off = |by: u8| both.clone().filter(|(a, b)| a.abs_diff(**b) > by).count();
            let (one, more) = (off(0), off(1));
            let all = then.len();
            assert!(
                more == 0 && one * 20 < all,
                "{name} at {zoom}, turned {turn}: {one} and {more} of {all} are off"
            );
        }
    }
}

/// Across first and then down is the same as both at one go, whichever way up
/// the picture is and however much of it the window has, also for one that comes
/// after others.
#[test]
fn filtering_in_two_halves_gives_what_it_gives_at_one_go() {
    let mut picture = sixteen([1300, 800], Named::Srgb, |x, y| {
        // Fine noise, with an edge now and then.
        let noise = (x * 7919 + y * 104_729 + x * y * 31) % 9000;
        let edge = (x / 37 + y / 23) % 3 * 24_000;
        [noise + edge, edge + 9000 - noise, noise * 7].map(|v| v as u16)
    });
    picture = picture.ready();
    let (device, queue) = gpu();
    let format = wgpu::TextureFormat::Rgb10a2Unorm;
    let look = look(Named::Srgb, None);
    let mut halves = Painter::new(&device, &queue, format, look.clone());
    let mut whole = Painter::new(&device, &queue, format, look);
    whole.filter_at_one_go();
    // At none of these is a pixel right on the edge of those that count, where
    // rounding decides.
    for zoom in [0.25, 0.29, 0.5, 0.7, 0.99, 1.6, 3.2] {
        for (turn, quarters, window) in [
            (1, 0, [900, 500]),
            (1, 1, [300, 1700]),
            (4, 0, [700, 40]),
            (7, 2, [1, 333]),
        ] {
            picture.turn = Turn::from_exif(turn);
            let view = View {
                zoom: Zoom::By(zoom),
                quarters,
                ..View::default()
            };
            let frame = Frame {
                x: 0.0,
                y: 0.0,
                w: f64::from(window[0]),
                h: f64::from(window[1]),
            };
            let scene = Scene {
                picture: Some((&picture, 1, view.place(picture.size, picture.turn, frame))),
                passes: false,
                ui: None,
                size: window,
            };
            let [a, b] = [&mut halves, &mut whole].map(|painter| into_memory(painter, &scene));
            let far = ten_bits(&a).into_iter().zip(ten_bits(&b));
            let far = far.map(|pair| off(&pair)).max();
            assert!(far <= Some(1), "{zoom} {turn} {quarters}: {far:?}");
            // Once more, with the first half still there.
            assert!(into_memory(&mut halves, &scene) == a);
        }
    }
}

/// With one more after it, the first frame may be all that is seen of a picture.
#[test]
fn one_going_past_is_there_at_once_and_sharp_if_it_stays() {
    let line = |x: usize, _| [(x % 2 * 65_535) as u16; 3];
    let picture = sixteen([1600, 64], Named::Srgb, line);
    let whole = sent(&picture, 1.0, |_| ());
    let mut shown = Shown::new();
    let mut frame = |id, passes, patience| {
        let (mut scene, _) = scene_of(&picture, id, 0, 1.0);
        scene.passes = passes;
        let (bytes, done) = in_time(&mut shown.0, &scene, patience);
        (half_lights(&bytes), done)
    };
    let (first, done) = frame(1, true, Duration::ZERO);
    assert!(!done && first != whole);
    let gray = |light: &[f32; 4]| light[0] > 0.1 && light[0] < 2.4;
    assert!(first.iter().all(gray), "half as large, the lines are one");
    let (then, done) = frame(1, true, Duration::from_secs(60));
    assert!(done && then == whole);
}

/// One made ready is on the screen at once, however little time there is, as it
/// would be without, and so is the one before it.
#[test]
fn one_made_ready_is_all_there_at_once() {
    let picture = |seed: usize| {
        sixteen([1700, 900], Named::AdobeRgb, move |x, y| {
            [x * seed, y * 991, (x + y) * 77].map(|v| (v % 65_536) as u16)
        })
    };
    // One the graphics card makes light of, and one that is light already.
    let light = |seed: usize| {
        let size = [1700, 900];
        let value = |i: usize| [i * seed, i / 1700 * 91, i * 77].map(|v| v % 1000);
        let light = |i| {
            let [r, g, b] = value(i).map(|v| f16::from_f32(v as f32 / 999.0));
            [r, g, b, f16::ONE]
        };
        let light = (0..size[0] * size[1]).map(light).collect();
        let full = Full::Light(Level { size, light });
        let source = Source::named(Named::AdobeRgb);
        Picture::new(size, source, full, About::default()).ready()
    };
    for (first, next) in [(picture(31), picture(97)), (light(31), light(97))] {
        for zoom in [1.0, 0.45] {
            let mut shown = Shown::new();
            let frame = |shown: &mut Shown, picture, id| {
                let (mut scene, _) = scene_of(picture, id, 0, zoom);
                scene.passes = true;
                in_time(&mut shown.0, &scene, Duration::ZERO)
            };
            let whole =
                |picture, id| into_memory(&mut Shown::new().0, &scene_of(picture, id, 0, zoom).0);
            let (one, two) = (whole(&first, 1), whole(&next, 2));
            into_memory(&mut shown.0, &scene_of(&first, 1, 0, zoom).0);
            let (scene, size) = scene_of(&next, 2, 0, zoom);
            let (_, _, place) = scene.picture.unwrap();
            let steps = (1..).take_while(|_| shown.0.prepare(&next, 2, place, size));
            assert_eq!(steps.count(), if zoom == 1.0 { 1 } else { 0 });
            shown.0.keep_only(&[1, 2]);
            assert!(frame(&mut shown, &next, 2) == (two, true));
            assert!(frame(&mut shown, &first, 1) == (one, true));
            shown.0.keep_only(&[2]);
            assert!(!frame(&mut shown, &first, 1).1);
        }
    }
}

#[test]
fn a_brighter_screen_changes_nothing_up_to_white() {
    let photo = spread(Named::AdobeRgb);
    assert_eq!(sent(&photo, 1.0, |_| ()), sent(&photo, 8.0, |_| ()));
    let bright = bands(&[0.2, 1.0, 4.0]);
    let there = |look: &mut Look| look.proof = Some(Arc::new(Proof::named(Named::Srgb)));
    let got = sent(&bright, 8.0, there);
    assert_eq!(got, sent(&bright, 1.0, there));
    assert!(got.iter().flatten().all(|v| *v <= 2.5 * 1.001));
}

/// What the screen is bright enough for isn't lost on it.
#[test]
fn light_the_screen_has_is_not_marked() {
    let warn = |look: &mut Look| look.warn = true;
    let bright = bands(&[0.2, 1.0, 4.0]);
    for room in [1.0, 2.0, 8.0, f32::MAX] {
        assert_eq!(sent(&bright, room, warn), sent(&bright, room, |_| ()));
    }
}

/// The picture with a gain map that says these numbers, has the same row of
/// values from 0 to 1 eight times, and is made for light in `space`, or the
/// picture's own.
fn with_gain(
    mut picture: Picture,
    numbers: &[f64],
    colors: usize,
    row: &[f64],
    space: Option<Named>,
) -> Picture {
    let several = if numbers.len() > 7 { 0x80 } else { 0 };
    let own = if space.is_none() { 0x40 } else { 0 };
    let how = How::iso(&gain::said(several | own, numbers)).unwrap();
    let values = row.iter().map(|v| (v * 65535.0).round() as u16);
    let bytes = values.flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let (bytes, size) = (bytes.repeat(8), [row.len() / colors, 8]);
    let read = move |_: &AtomicBool| {
        let coded = Coded::packed(bytes.clone(), size[0], Sample::U16, colors, Alpha::None);
        Some((size, coded, 16))
    };
    picture.gain = Gain::new(how, space.map(Source::named), 0, read);
    assert!(picture.gain.is_some());
    picture
}

/// The formula of ISO 21496-1, worked out here for every pixel, over the seams
/// between tiles too.
#[test]
fn a_gain_map_makes_light_as_much_brighter_as_it_says() {
    let size = [1300, 40];
    let photo = || {
        let value = |i: usize| (i * 40_503 % 65_536) as u16;
        sixteen(size, Named::DisplayP3, |x, y| {
            [value(x * 3 + y), value(x + y * 7), value(x * y + 11)]
        })
    };
    let matrix = |space| Source::named(space).to_xyz;
    let times =
        |m: &Matrix, v: [f64; 3]| [0, 1, 2].map(|i| (0..3).map(|j| m[i][j] * v[j]).sum::<f64>());
    // Least and most stops, gamma, and what is added before and after.
    let colors = [
        [0.0, 2.0, 1.0, 0.0, 0.0],
        [-0.5, 1.5, 1.0, 0.02, 0.01],
        [0.25, 1.0, 1.0, 0.0, 0.03],
    ];
    let one = [&[0.0, 2.0][..], &colors[1]].concat();
    let each = [&[0.0, 2.0][..], &colors[0], &colors[1], &colors[2]].concat();
    for (numbers, row, space) in [
        (&one, vec![0.0, 1.0], None),
        (&each, vec![0.0, 1.0, 0.5, 1.0, 0.0, 0.5], None),
        (&one, vec![0.0, 1.0], Some(Named::Rec2020)),
    ] {
        let several = row.len() / 2;
        let picture = with_gain(photo(), numbers, several, &row, space);
        let its = matrix(space.unwrap_or(Named::DisplayP3));
        let to = color::multiply(&color::inverse(its).unwrap(), &matrix(Named::DisplayP3));
        let from = color::multiply(&color::inverse(matrix(Named::Srgb)).unwrap(), &its);
        let mut lights = vec![[0f32; 4]; size[0]];
        for (room, weight) in [(2.0, 0.5), (4.0, 1.0), (f32::MAX, 1.0)] {
            let got = sent(&picture, room, |_| ());
            for y in [0, 7, 39] {
                picture.row(0, y, &mut lights);
                for (x, light) in lights.iter().enumerate() {
                    // Between the middles of the map's two pixels.
                    let part = ((x as f64 + 0.5) / 1300.0 * 2.0 - 0.5).clamp(0.0, 1.0);
                    let mut light = times(&to, [0, 1, 2].map(|c| light[c].into()));
                    for (c, light) in light.iter_mut().enumerate() {
                        let [least, most, _, before, after] =
                            colors[if several > 1 { c } else { 1 }];
                        let c = c % several;
                        let value = row[c] * (1.0 - part) + row[several + c] * part;
                        let stops = least + (most - least) * value;
                        *light = (*light + before) * (stops * weight).exp2() - after;
                    }
                    let want = times(&from, light);
                    let got = got[y * size[0] + x];
                    for c in 0..3 {
                        let got = f64::from(got[c]) / 2.5;
                        let near = (got - want[c]).abs() < 4e-3 * want[c].abs().max(0.25);
                        assert!(near, "{x}, {y} at {room}: {got} {want:?}");
                    }
                }
            }
        }
    }
}

/// Turned pictures, and those shown small, have the map's pixels where the
/// picture's are, and as many of them together as fall on one of the screen's.
#[test]
fn a_gain_map_goes_with_its_picture() {
    let gray = |size| sixteen(size, Named::Srgb, |_, _| [40_000; 3]);
    let numbers = [0.0, 2.0, 0.0, 2.0, 1.0, 0.0, 0.0];
    let plain = sent(&gray([8, 8]), 1.0, |_| ())[0][0];
    let stops = |got: [f32; 4]| (got[0] / plain).log2();
    let mut turned = with_gain(gray([900, 60]), &numbers, 1, &[0.0, 1.0], None);
    turned.turn = Turn::from_exif(6);
    let got = sent(&turned, 4.0, |_| ());
    for y in [0, 100, 450, 700, 899] {
        let part = ((y as f32 + 0.5) / 450.0 - 0.5).clamp(0.0, 1.0);
        for x in [0, 59] {
            let got = stops(got[y * 60 + x]);
            assert!((got - part * 2.0).abs() < 5e-3, "{y}: {got} {part}");
        }
    }

    let look = || Look {
        output: Output::Extended {
            white: 2.5,
            room: 4.0,
        },
        ..look(Named::Srgb, None)
    };
    let small = |row: &[f64]| {
        let picture = with_gain(gray([2048, 512]), &numbers, 1, row, None);
        half_lights(&at_zoom(
            &picture,
            0.125,
            look(),
            wgpu::TextureFormat::Rgba16Float,
        ))
    };
    let got = small(&[0.0, 1.0]);
    for x in [0, 63, 100, 128, 190, 255] {
        let part = ((x as f32 + 0.5) / 128.0 - 0.5).clamp(0.0, 1.0);
        let got = stops(got[256 * 30 + x]);
        assert!((got - part * 2.0).abs() < 5e-3, "{x}: {got} {part}");
    }
    // Three of four are none at all, those in the middle of a screen's pixel
    // among them.
    let row: Vec<f64> = (0..2048).map(|x| f64::from(u8::from(x % 4 == 1))).collect();
    for got in small(&row) {
        assert!((stops(got) - 0.5).abs() < 5e-3, "{}", stops(got));
    }
}

/// Where a screen ends at white, a photo with a gain map is the photo that it
/// would be without, and the map isn't even read.
#[test]
fn a_gain_map_changes_nothing_on_a_screen_without_the_room() {
    let photo = || spread(Named::DisplayP3);
    let numbers = [0.0, 2.0, 0.0, 2.0, 1.0, 0.0, 0.0];
    let how = How::iso(&gain::said(0x40, &numbers)).unwrap();
    let read = Arc::new(AtomicBool::new(false));
    let mut gained = photo();
    let when = Arc::clone(&read);
    gained.gain = Gain::new(how, None, 0, move |_| {
        when.store(true, Ordering::Relaxed);
        let coded = Coded::packed(vec![255], 1, Sample::U8, 1, Alpha::None);
        Some(([1, 1], coded, 8))
    });
    assert_eq!(sent(&gained, 1.0, |_| ()), sent(&photo(), 1.0, |_| ()));
    let there = |look: &mut Look| look.proof = Some(Arc::new(Proof::named(Named::Srgb)));
    assert_eq!(sent(&gained, 4.0, there), sent(&photo(), 4.0, there));
    let ten = |picture| {
        let look = look(Named::Srgb, Some(1024));
        at_full_size(picture, 0, look, wgpu::TextureFormat::Rgb10a2Unorm)
    };
    assert_eq!(ten(&gained), ten(&photo()));
    assert!(!read.load(Ordering::Relaxed));
    assert_ne!(sent(&gained, 4.0, |_| ()), sent(&photo(), 4.0, |_| ()));
    assert!(read.load(Ordering::Relaxed));
    // The same if it can't be read.
    gained.gain = Gain::new(how, None, 0, |_| None);
    assert_eq!(sent(&gained, 4.0, |_| ()), sent(&photo(), 4.0, |_| ()));
}

/// A screen that goes to four times white, and pictures on it one after another.
struct Shown(Painter);

impl Shown {
    fn new() -> Shown {
        let look = Look {
            output: Output::Extended {
                white: 2.5,
                room: 4.0,
            },
            ..look(Named::Srgb, None)
        };
        let (device, queue) = gpu();
        let format = wgpu::TextureFormat::Rgba16Float;
        Shown(Painter::new(&device, &queue, format, look))
    }

    fn whole(&mut self, picture: &Picture, id: u64) -> Vec<[f32; 4]> {
        half_lights(&into_memory(&mut self.0, &scene_of(picture, id, 0, 1.0).0))
    }

    /// What there is of it after this long, and whether that is all.
    fn after(&mut self, picture: &Picture, id: u64, patience: Duration) -> (Vec<[f32; 4]>, bool) {
        let (scene, _) = scene_of(picture, id, 0, 1.0);
        let (bytes, done) = in_time(&mut self.0, &scene, patience);
        (half_lights(&bytes), done)
    }
}

/// A gain of so many stops all over, which waits for a word before it is read,
/// and says whether somebody still waited for it then.
fn slow(stops: f64) -> (Picture, Sender<()>, Receiver<bool>) {
    let mut picture = spread(Named::DisplayP3);
    let how = How::iso(&gain::said(0x40, &[0.0, 2.0, 0.0, stops, 1.0, 0.0, 0.0])).unwrap();
    let ((go, word), (say, said)) = (channel(), channel());
    let word = Mutex::new(word);
    picture.gain = Gain::new(how, None, 0, move |stop: &AtomicBool| {
        word.lock().unwrap().recv().ok()?;
        say.send(!stop.load(Ordering::Relaxed)).ok()?;
        let coded = Coded::packed(vec![255], 1, Sample::U8, 1, Alpha::None);
        Some(([1, 1], coded, 8))
    });
    (picture, go, said)
}

#[test]
fn no_picture_gets_the_gain_map_of_another() {
    let numbers = |stops| [0.0, 2.0, 0.0, stops, 1.0, 0.0, 0.0];
    let gained = |stops| with_gain(spread(Named::DisplayP3), &numbers(stops), 1, &[1.0], None);
    let how = How::iso(&gain::said(0x40, &numbers(2.0))).unwrap();
    let mut broken = spread(Named::DisplayP3);
    broken.gain = Gain::new(how, None, 0, |_| None);
    let all = [gained(1.0), gained(2.0), spread(Named::DisplayP3), broken];
    let alone: Vec<_> = all.iter().map(|p| sent(p, 4.0, |_| ())).collect();
    assert!(alone[0] != alone[1] && alone[1] != alone[2] && alone[2] == alone[3]);
    let mut shown = Shown::new();
    // One that can't be read isn't bright either.
    assert_eq!(shown.0.reach(&all[3], 3), 4.0);
    for i in [0, 1, 0, 2, 1, 3, 0, 3, 2] {
        assert!(shown.whole(&all[i], i as u64) == alone[i], "{i}");
        assert_eq!(shown.0.reach(&all[i], i as u64), [4.0, 4.0, 1.0, 1.0][i]);
    }
}

/// The picture is there without its map until that is read, and one that is no
/// longer looked at isn't read to its end, or at all.
#[test]
fn a_gain_map_that_takes_long_holds_up_nothing() {
    let short = Duration::from_millis(200);
    let plain = spread(Named::DisplayP3);
    let plain = sent(&plain, 4.0, |_| ());
    let (first, go, said) = slow(1.0);
    go.send(()).unwrap();
    let first_alone = sent(&first, 4.0, |_| ());
    assert!(first_alone != plain && said.recv().unwrap());
    let mut shown = Shown::new();
    go.send(()).unwrap();
    assert!(shown.whole(&first, 1) == first_alone);

    let (second, go_second, said_second) = slow(2.0);
    let (got, done) = shown.after(&second, 2, short);
    assert!(!done && got == plain, "not with the map of the first");
    let (third, go_third, said_third) = slow(1.5);
    go_third.send(()).unwrap();
    let third_alone = sent(&third, 4.0, |_| ());
    assert!(said_third.recv().unwrap());
    shown.0.keep_only(&[3]);
    assert!(!shown.after(&third, 3, short).1);
    // Back at the first, whose map has gone too.
    shown.0.keep_only(&[1]);
    go.send(()).unwrap();
    go_third.send(()).unwrap();
    go_second.send(()).unwrap();
    assert!(shown.whole(&first, 1) == first_alone);
    assert!(!said_second.recv().unwrap(), "stopped where it was");
    assert!(said_third.try_recv().is_err(), "never begun");

    // Straight from one to the next, whose word is still to come.
    assert!(!shown.after(&second, 2, short).1);
    go_second.send(()).unwrap();
    assert!(shown.whole(&third, 3) == third_alone);
}

#[test]
fn turned_pictures_have_each_pixel_in_its_place() {
    for turn in 1..=8 {
        for quarters in 0..4 {
            let mut picture = sixteen([700, 530], Named::Srgb, |x, y| {
                [(x * 64) as u16, (y * 64) as u16, 0]
            });
            picture.turn = Turn::from_exif(turn);
            let (bytes, size) = at_full_size(
                &picture,
                quarters,
                look(Named::Srgb, None),
                wgpu::TextureFormat::Rgb10a2Unorm,
            );
            let got = ten_bits(&bytes);
            let turn = picture.turn.then(quarters);
            let (m, t) = turn.back(picture.size.map(|v| v as f64));
            for (x, y) in [
                (0, 0),
                (size[0] - 1, 0),
                (3, size[1] - 1),
                (size[0] - 2, size[1] - 5),
                (100, 77),
            ] {
                let at = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                let from = [0, 1].map(|i| (m[i][0] * at[0] + m[i][1] * at[1] + t[i]) as u32);
                let got = got[(y * size[0] + x) as usize];
                assert!(
                    got[0].abs_diff(from[0]) <= 1 && got[1].abs_diff(from[1]) <= 1,
                    "{turn:?}: {got:?} {from:?}"
                );
            }
        }
    }
}

/// Eight bits with rounding spread out average to what sixteen would show.
#[test]
fn dither_keeps_the_average_and_stays_within_one_step() {
    let picture = sixteen([512, 512], Named::Srgb, |_, _| [30_000, 30_050, 300]);
    let (bytes, _) = at_full_size(
        &picture,
        0,
        look(Named::Srgb, Some(256)),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    for (c, want) in [30_000.0f64, 30_050.0, 300.0].into_iter().enumerate() {
        let want = want / 65_535.0 * 255.0;
        let values: Vec<f64> = bytes.iter().skip(c).step_by(4).map(|&v| v.into()).collect();
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        assert!((mean - want).abs() < 0.02, "{mean} {want}");
        assert!(values.iter().all(|v| (v - want).abs() < 1.01));
    }
}

/// The letters of the panels get to the GPU, and none is left on the list,
/// which would end a build with debug assertions at its first frame.
#[test]
fn letters_get_to_the_gpu_and_off_the_list() {
    let (device, queue) = gpu();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = egui_wgpu::Renderer::new(&device, format, Default::default());
    let context = egui::Context::default();
    let mut new = context
        .run_ui(Default::default(), |ui| {
            ui.label("letters");
        })
        .textures_delta;
    let ids: Vec<_> = new.set.keys().copied().collect();
    assert!(!ids.is_empty());
    crate::gpu::upload(&mut renderer, &device, &queue, &mut new);
    assert!(ids.iter().all(|id| renderer.texture(id).is_some()));
    assert!(new.is_empty());
}

#[test]
fn a_device_lost_while_drawing_is_told_from_a_mistake() {
    use crate::gpu::Loss;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let scene = Scene {
        picture: None,
        passes: false,
        ui: None,
        size: [40, 30],
    };
    let ready = || {
        let (device, queue) = open_gpu();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let painter = Painter::new(&device, &queue, format, look(Named::Srgb, None));
        (Loss::of(&device), device, painter)
    };
    let (loss, device, mut painter) = ready();
    let mut draw = || loss.unless_lost(|| into_memory(&mut painter, &scene));
    assert!(draw().is_some());
    device.destroy();
    assert!(draw().is_none());
    // Now that it is known, nothing is tried with it any more.
    let tried: Option<()> = loss.unless_lost(|| panic!("tried"));
    assert!(tried.is_none());

    let (loss, ..) = ready();
    let mistake = AssertUnwindSafe(|| loss.unless_lost(|| panic!("a mistake")));
    assert!(catch_unwind(mistake).is_err());
}
