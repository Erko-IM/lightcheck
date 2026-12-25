//! Holds what the GPU draws against what it should.

use crate::color::{D50, Kind, Named, Proof, Screen, Source, Table};
use crate::draw::{Look, Output, Painter, Scene, into_memory};
use crate::picture::{About, Alpha, Coded, Full, Level, Picture, Sample, Turn};
use crate::table::{FromXyz, ToXyz};
use crate::view::{Frame, View, Zoom};
use half::f16;
use std::sync::{Arc, OnceLock};

fn gpu() -> (wgpu::Device, wgpu::Queue) {
    static GPU: OnceLock<(wgpu::Device, wgpu::Queue)> = OnceLock::new();
    GPU.get_or_init(open_gpu).clone()
}

fn open_gpu() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("a GPU to test on");
    pollster::block_on(adapter.request_device(&Default::default())).expect("a GPU to test on")
}

fn look(space: Named, levels: Option<u32>) -> Look {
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

fn sixteen(size: [usize; 2], space: Named, value: impl Fn(usize, usize) -> [u16; 3]) -> Picture {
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
    let (device, queue) = gpu();
    let mut painter = Painter::new(&device, &queue, format, look);
    let view = View {
        zoom: Zoom::By(1.0),
        quarters,
        ..View::default()
    };
    let size = view
        .turned(picture.turn)
        .turned(picture.size)
        .map(|v| v as u32);
    let frame = Frame {
        x: 0.0,
        y: 0.0,
        w: size[0].into(),
        h: size[1].into(),
    };
    let place = view.place(picture.size, picture.turn, frame);
    let scene = Scene {
        picture: Some((picture, 1, place)),
        ui: None,
        size,
    };
    (into_memory(&mut painter, &scene), size)
}

fn ten_bits(bytes: &[u8]) -> Vec<[u32; 3]> {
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
