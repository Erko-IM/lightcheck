//! `--shot`: draws the app, panels and all, into a PNG instead of a window,
//! to look at a change to it without one.

use crate::app::{Act, Core};
use crate::color::{Named, Screen};
use crate::default_app::Standing;
use crate::draw::{Look, Output, Painter, Scene, into_memory};
use crate::gpu;
use crate::settings::Settings;
use crate::ui;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// `--shot out.png width height scale keys files...`
pub fn command(words: &[OsString]) -> ExitCode {
    let text = |i: usize| {
        words
            .get(i)
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let number = |i: usize| text(i).parse::<f32>().unwrap_or(2.0);
    let files = words
        .get(5..)
        .unwrap_or_default()
        .iter()
        .map(PathBuf::from)
        .collect();
    match take(
        files,
        Path::new(&text(0)),
        [number(1) as u32, number(2) as u32],
        number(3),
        &text(4),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// `size` in pixels, `scale` of them to a point. `keys` says what to open:
/// s, i and e as the keys do, k for the list of them, c for the images to choose
/// from to convert, with every other one chosen, m for the menu, M for one
/// opened near the lower right corner, o for the apps a Mac has for the file, h
/// to leave the buttons out, 1 to stop at what a file has to show first, w for
/// the last of the files to be waited for, p for a screen that says it shows
/// more than sRGB, a for one whose colours Windows can manage, d for formats of
/// which some open with lightcheck and D for some that it was given.
fn take(
    files: Vec<PathBuf>,
    to: &Path,
    size: [u32; 2],
    scale: f32,
    keys: &str,
) -> Result<(), String> {
    let (send, loaded) = std::sync::mpsc::channel();
    let send = std::sync::Mutex::new(send);
    let mut core = Core::new(Settings::default(), move || {
        let _ = send.lock().map(|send| send.send(()));
    });
    core.files = files;
    if !core.files.is_empty() {
        core.go_to(0, 0);
        while core.shown.is_none() && core.failed.is_none() {
            loaded
                .recv_timeout(Duration::from_secs(30))
                .map_err(|e| e.to_string())?;
            core.arrived();
        }
        // An early one may be on already, with the real one to come.
        while !keys.contains('1') && loaded.recv_timeout(Duration::from_secs(2)).is_ok() {
            core.arrived();
        }
    }
    core.settings.info = keys.contains('i');
    core.settings.fade = false;
    if let (true, Some(last), Some(asked)) =
        (keys.contains('w'), core.files.last(), &mut core.asked)
    {
        asked.path = last.clone();
        core.since -= Duration::from_secs(1);
    }
    core.ui.side = match keys {
        k if k.contains('s') => Some(ui::Side::Settings),
        k if k.contains(['e', 'c']) => Some(ui::Side::Convert),
        k if k.contains('k') => Some(ui::Side::Keys),
        _ => None,
    };
    if keys.contains('c') {
        (core.ui.which, core.ui.list.open) = (ui::Which::Chosen, !keys.contains('e'));
        for file in core.files.iter().step_by(2) {
            core.ui.list.tick(file);
        }
    }
    core.display.primaries = keys.contains('p').then(|| Named::DisplayP3.primaries());
    core.display.manageable = keys.contains('a');
    core.ui.standing = keys.contains(['d', 'D']).then(|| Standing {
        all: 113,
        left: [
            ".jpg", ".jpeg", ".png", ".gif", ".tif", ".tiff", ".bmp", ".heic", ".webp",
        ]
        .map(Into::into)
        .to_vec(),
        taken: keys.contains('D'),
    });
    core.pointer = [f64::from(size[0]) / 2.0, f64::from(size[1]) / 2.0];
    let part = if keys.contains('M') { 0.96 } else { 0.33 };
    core.ui.menu = keys.contains(['m', 'M']).then(|| {
        let [x, y] = size.map(|side| side as f32 / scale * part);
        egui::pos2(x, y)
    });

    #[cfg(target_os = "macos")]
    if let (true, Some(file)) = (keys.contains('o'), core.files.first()) {
        core.ui.apps = Some(crate::open_with::apps(file));
    }

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .map_err(|e| e.to_string())?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .map_err(|e| e.to_string())?;
    let screen = Arc::new(Screen::named(Named::Srgb));
    let look = Look {
        output: Output::Screen(Arc::clone(&screen)),
        gamut: Some(screen),
        proof: None,
        warn: false,
        levels: Some(256),
        behind: core.settings.background.light(),
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut painter = Painter::new(&device, &queue, format, look);
    let mut renderer = egui_wgpu::Renderer::new(&device, format, Default::default());
    let context = egui::Context::default();
    ui::style(&context);
    let frame = core.frame(size, scale.into());
    let points = egui::vec2(size[0] as f32 / scale, size[1] as f32 / scale);
    let mut shapes = Vec::new();
    // The first few passes find out how large everything is.
    for i in 0..6 {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
            time: Some(f64::from(i)),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(scale);
        let mut acts: Vec<Act> = Vec::new();
        let mut output = context.run_ui(input, |ui| {
            if !keys.contains('h') {
                ui::show(ui, &mut core, frame, &mut acts);
            }
        });
        gpu::upload(&mut renderer, &device, &queue, &mut output.textures_delta);
        output.textures_delta.clear();
        shapes = context.tessellate(output.shapes, output.pixels_per_point);
    }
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
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: size,
        pixels_per_point: scale,
    };
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.update_buffers(&device, &queue, &mut encoder, &shapes, &screen);
    let view = texture.create_view(&Default::default());
    let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    renderer.render(&mut pass.forget_lifetime(), &shapes, &screen);
    queue.submit([encoder.finish()]);
    let sheet = painter.group(&texture);
    let place = core.place(frame);
    let picture = core.shown.as_ref().zip(place).map(|(shown, place)| {
        let (picture, id) = shown.now();
        (picture, id, place.of(picture.size))
    });
    let pixels = into_memory(
        &mut painter,
        &Scene {
            picture,
            passes: false,
            ui: Some(&sheet),
            size,
        },
    );
    let file = std::fs::File::create(to).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), size[0], size[1]);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&pixels).map_err(|e| e.to_string())
}
