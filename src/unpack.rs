//! Tiles of a picture that is still in its file's own numbers, made light by
//! the GPU.
//!
//! A pixel of a file with 16 bits takes 6 bytes, and 16 once it is light. Sent
//! as they are, there is far less to get to the GPU, and nothing to work out
//! before. The GPU makes tiles of the smaller copies from them as well, so that
//! nobody has to wait for those either.
//!
//! What takes long about memory is getting hold of it, for the GPU's even more
//! so. What the last picture was sent and made with goes on to the next one.

use crate::color::Table;
use crate::draw::hands;
use crate::picture::{Alpha, Area, Coded, Full, Picture, Sample};
use rayon::prelude::*;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

/// Bytes sent at a time. The GPU is at work on them while the next are put
/// together.
const LOAD: usize = 16 << 20;
/// How many of those are on their way at most.
const LOADS: usize = 10;
/// The most often a picture is halved here. For a smaller copy than that, the
/// GPU would be sent far more than it shows.
const HALVINGS: usize = 2;
/// As wide as most windows are, or less.
const WINDOW: usize = 1920;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct How {
    channels: i32,
    green: i32,
    blue: i32,
    swapped: u32,
    rows: i32,
    nothing: [i32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Tile {
    last: [i32; 2],
    halvings: i32,
    nothing: i32,
}

/// Where the samples of a tile go, for the GPU to read.
struct Slot {
    texture: wgpu::Texture,
    tile: wgpu::Buffer,
    group: wgpu::BindGroup,
}

pub struct Unpacker {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Pixels to a side of a tile, with those around it.
    side: usize,
    module: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    /// By what they make, and whether that is of a smaller copy.
    pipelines: HashMap<(wgpu::TextureFormat, bool), wgpu::RenderPipeline>,
    tables: wgpu::BindGroupLayout,
    samples: wgpu::BindGroupLayout,
    /// What the last picture's numbers stand for, with the number of it.
    table: Option<(u64, wgpu::BindGroup)>,
    /// By their kind, how many are next to each other in a pixel, and how often
    /// they are halved.
    slots: HashMap<(wgpu::TextureFormat, usize, usize), Vec<Slot>>,
    /// Those the GPU is done with, to be written to again.
    ready: Arc<Mutex<Vec<wgpu::Buffer>>>,
    loads: usize,
}

/// A row of samples on its way to the GPU.
struct Row<'a> {
    to: wgpu::WriteOnly<'a, [u8]>,
    from: &'a [u8],
}

// SAFETY: nobody else has this part of the memory, just as with a `&mut [u8]`.
unsafe impl Send for Row<'_> {}

/// The picture's samples, where the GPU can make light of them.
fn coded(picture: &Picture) -> Option<(&Coded, &Table)> {
    match picture.full() {
        Full::Coded(coded, table)
            if coded.alpha == Alpha::None && !table.hlg && coded.channels <= 4 =>
        {
            Some((coded, table))
        }
        _ => None,
    }
}

/// Whether all of the picture is seen in most windows without a copy of it that
/// the GPU doesn't make by itself. Anyone who needs one after all has to wait
/// for it, which for a large picture is long. Of many that move, there are as
/// many as there is room for with their copies.
pub fn does_without_copies(picture: &Picture) -> bool {
    let most = WINDOW << (HALVINGS + 1);
    picture.frames() == 1
        && picture.size.iter().all(|&side| side < most)
        && coded(picture).is_some()
}

impl Unpacker {
    /// For tiles of so many pixels to a side. Nothing where the GPU can't draw
    /// light in full, which some that only do OpenGL can't.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, side: usize) -> Option<Unpacker> {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let texture = |sample_type| wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let numbers = |size: usize| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(size as u64),
        };
        let light = texture(wgpu::TextureSampleType::Float { filterable: false });
        let whole = texture(wgpu::TextureSampleType::Uint);
        let layout = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("unpack"),
                entries,
            })
        };
        let tables = layout(&[entry(0, light), entry(1, numbers(size_of::<How>()))]);
        let samples = layout(&[entry(0, whole), entry(1, numbers(size_of::<Tile>()))]);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("unpack"),
            bind_group_layouts: &[Some(&tables), Some(&samples)],
            immediate_size: 0,
        });
        let unpacker = Unpacker {
            device: device.clone(),
            queue: queue.clone(),
            side,
            module: device.create_shader_module(wgpu::include_wgsl!("unpack.wgsl")),
            layout,
            pipelines: HashMap::new(),
            tables,
            samples,
            table: None,
            slots: HashMap::new(),
            ready: Arc::default(),
            loads: 0,
        };
        let refused = device.push_error_scope(wgpu::ErrorFilter::Validation);
        for format in [
            wgpu::TextureFormat::Rgba32Float,
            wgpu::TextureFormat::Rgba16Float,
        ] {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
            unpacker.texture([1; 2], format, usage);
        }
        let refused = pollster::block_on(refused.pop());
        refused.is_none().then_some(unpacker)
    }

    /// Whether it can make tiles of this copy of a picture.
    pub fn takes(&self, picture: &Picture, level: usize) -> bool {
        let most = self.device.limits().max_texture_dimension_2d as usize;
        level <= HALVINGS
            && coded(picture)
                .is_some_and(|(coded, _)| (self.side << level) * coded.channels <= most)
    }

    /// The kind of pixels that tiles of a picture have. Half the precision
    /// would show in more than 8 bits, as in `Picture::part`.
    pub fn format(picture: &Picture) -> wgpu::TextureFormat {
        if picture.bits > 8 {
            wgpu::TextureFormat::Rgba32Float
        } else {
            wgpu::TextureFormat::Rgba16Float
        }
    }

    /// Something to make a tile in.
    pub fn blank(&self, format: wgpu::TextureFormat) -> wgpu::Texture {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        self.texture([self.side; 2], format, usage)
    }

    fn texture(
        &self,
        [width, height]: [usize; 2],
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tile"),
            size: wgpu::Extent3d {
                width: width as u32,
                height: height as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }

    /// Makes tiles of the copy of a picture that is halved so often, each from
    /// the part of it that is asked for, in the corner of its texture.
    pub fn unpack(
        &mut self,
        picture: &Picture,
        id: u64,
        level: usize,
        tiles: &[(Area, wgpu::Texture)],
    ) {
        let (coded, table) = coded(picture).expect("one that it takes");
        if self.table.as_ref().is_none_or(|(held, _)| *held != id) {
            self.table = Some((id, self.table(picture, coded, table)));
        }
        let kind = if coded.sample == Sample::U8 {
            wgpu::TextureFormat::R8Uint
        } else {
            wgpu::TextureFormat::R16Uint
        };
        let slots = (kind, coded.channels, level);
        if !self.slots.contains_key(&slots) {
            let made = (0..8 >> level).map(|_| self.slot(slots)).collect();
            self.slots.insert(slots, made);
        }
        let pipeline = (Self::format(picture), level > 0);
        if !self.pipelines.contains_key(&pipeline) {
            self.pipelines.insert(pipeline, self.pipeline(pipeline));
        }
        for some in tiles.chunks(self.slots[&slots].len()) {
            let areas: Vec<Area> = some
                .iter()
                .map(|(area, _)| {
                    let [w, h] = picture.size;
                    let [x, y] = [area.x << level, area.y << level];
                    Area {
                        x,
                        y,
                        w: (area.w << level).min(w - x),
                        h: (area.h << level).min(h - y),
                    }
                })
                .collect();
            let mut encoder = self.send(coded, &areas, slots);
            for ((area, texture), slot) in some.iter().zip(&self.slots[&slots]) {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("unpack"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &texture.create_view(&Default::default()),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                pass.set_scissor_rect(0, 0, area.w as u32, area.h as u32);
                pass.set_pipeline(&self.pipelines[&pipeline]);
                pass.set_bind_group(0, self.table.as_ref().map(|(_, group)| group), &[]);
                pass.set_bind_group(1, &slot.group, &[]);
                pass.draw(0..3, 0..1);
            }
            self.queue.submit([encoder.finish()]);
        }
    }

    /// Has the samples of these parts of a picture go to a slot each. What is
    /// given back comes after them.
    fn send(
        &mut self,
        coded: &Coded,
        areas: &[Area],
        slots: (wgpu::TextureFormat, usize, usize),
    ) -> wgpu::CommandEncoder {
        const ALIGNED: usize = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        let pixel = coded.channels * coded.sample.bytes();
        for (area, slot) in areas.iter().zip(&self.slots[&slots]) {
            let tile = Tile {
                last: [area.w as i32 - 1, area.h as i32 - 1],
                halvings: slots.2 as i32,
                nothing: 0,
            };
            self.queue
                .write_buffer(&slot.tile, 0, bytemuck::bytes_of(&tile));
        }
        // Row by row, as many as there is room for at a time.
        let (mut slot, mut y) = (0, 0);
        loop {
            // From where, which slot, from which of its rows on and how many.
            let mut parts = Vec::new();
            let mut used = 0;
            while let Some(area) = areas.get(slot) {
                let row = (area.w * pixel).next_multiple_of(ALIGNED);
                let rows = (LOAD.saturating_sub(used) / row).min(area.h - y);
                if rows == 0 {
                    break;
                }
                parts.push((used, slot, y, rows, row));
                // Where Direct3D wants the next to begin.
                used = (used + rows * row).next_multiple_of(ALIGNED * 2);
                y += rows;
                if y == area.h {
                    (slot, y) = (slot + 1, 0);
                }
            }
            let load = self.load();
            {
                let mut view = load.get_mapped_range_mut(..).expect("it is ready");
                let mut rest = view.slice(..);
                let mut before = 0;
                let mut rows = Vec::new();
                for &(offset, slot, first, count, row) in &parts {
                    let area = areas[slot];
                    rest.split_off(..offset - before);
                    before = offset + count * row;
                    for y in first..first + count {
                        let mut to = rest.split_off(..row).expect("what they add up to");
                        let from = coded.raw(area.x, area.y + y, area.w);
                        let to = to.split_off(..from.len()).expect("a row is longer");
                        rows.push(Row { to, from });
                    }
                }
                let rows = rows.into_par_iter().with_min_len(128);
                hands().install(|| rows.for_each(|mut row| row.to.copy_from_slice(row.from)));
            }
            load.unmap();
            let mut encoder = self.device.create_command_encoder(&Default::default());
            for (offset, slot, y, rows, row) in parts {
                let texture = &self.slots[&slots][slot].texture;
                let to = wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: y as u32,
                        z: 0,
                    },
                    ..texture.as_image_copy()
                };
                encoder.copy_buffer_to_texture(
                    wgpu::TexelCopyBufferInfo {
                        buffer: &load,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: offset as u64,
                            bytes_per_row: Some(row as u32),
                            rows_per_image: None,
                        },
                    },
                    to,
                    wgpu::Extent3d {
                        width: (areas[slot].w * coded.channels) as u32,
                        height: rows as u32,
                        depth_or_array_layers: 1,
                    },
                );
            }
            self.queue.submit([encoder.finish()]);
            let (ready, again) = (Arc::clone(&self.ready), load.clone());
            load.map_async(wgpu::MapMode::Write, .., move |mapped| {
                if mapped.is_ok() {
                    let mut ready = ready.lock().unwrap_or_else(PoisonError::into_inner);
                    ready.push(again);
                }
            });
            if slot == areas.len() {
                return self.device.create_command_encoder(&Default::default());
            }
        }
    }

    /// Memory to put the next samples in.
    fn load(&mut self) -> wgpu::Buffer {
        let ready = Arc::clone(&self.ready);
        let next = || ready.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let _ = self.device.poll(wgpu::PollType::Poll);
        if let Some(load) = next() {
            return load;
        }
        if self.loads == LOADS {
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            if let Some(load) = next() {
                return load;
            }
        }
        self.loads = LOADS.min(self.loads + 1);
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("load"),
            size: LOAD as u64,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
    }

    fn slot(&self, (format, channels, level): (wgpu::TextureFormat, usize, usize)) -> Slot {
        let side = self.side << level;
        let size = [side * channels, side];
        let texture = self.texture(size, format, wgpu::TextureUsages::COPY_DST);
        let tile = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("samples"),
            size: size_of::<Tile>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = self.group(&self.samples, &texture, &tile);
        Slot {
            texture,
            tile,
            group,
        }
    }

    fn group(
        &self,
        layout: &wgpu::BindGroupLayout,
        texture: &wgpu::Texture,
        numbers: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let view = texture.create_view(&Default::default());
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("unpack"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: numbers.as_entire_binding(),
                },
            ],
        })
    }

    fn pipeline(&self, (format, smaller): (wgpu::TextureFormat, bool)) -> wgpu::RenderPipeline {
        let made = if smaller { "halved" } else { "unpacked" };
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(made),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("corner"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some(made),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
    }

    fn table(&self, picture: &Picture, coded: &Coded, table: &Table) -> wgpu::BindGroup {
        let mut light = table.light();
        if Self::format(picture) == wgpu::TextureFormat::Rgba16Float {
            // Rounded here as everywhere, for the GPU to have nothing left to
            // round.
            for v in &mut light {
                *v = half::f16::from_f32(*v).to_f32();
            }
        }
        let texture = self.device.create_texture_with_data(
            &self.queue,
            &wgpu::TextureDescriptor {
                label: Some("table"),
                size: wgpu::Extent3d {
                    width: 256,
                    height: light.len() as u32 / 256,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            Default::default(),
            bytemuck::cast_slice(&light),
        );
        let [green, blue] = if coded.colors == 3 { [1, 2] } else { [0, 0] };
        let how = How {
            channels: coded.channels as i32,
            green,
            blue,
            swapped: (coded.sample == Sample::U16Swapped).into(),
            rows: light.len() as i32 / 256 / 3,
            nothing: [0; 3],
        };
        let how = self.device.create_buffer_init(&BufferInitDescriptor {
            label: Some("how"),
            contents: bytemuck::bytes_of(&how),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        self.group(&self.tables, &texture, &how)
    }
}
