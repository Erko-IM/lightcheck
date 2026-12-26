//! The first half of making a picture smaller or larger: across.
//!
//! Each of the screen's pixels is an average of up to nine by nine of the
//! picture's. Taken along the rows first, and down the columns of what comes
//! of that, it is nine and nine that the GPU reads. The first half stays, so
//! that it is only the second one again when a button lights up.

use crate::draw::{Key, TileData, texture_group};
use std::ops::Range;
use wgpu::util::{BufferInitDescriptor, DeviceExt};

/// What it rounds is far less than a step of any screen, and is averaged once
/// more.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Sides are a multiple of this, so that a window that changes its size a
/// little doesn't need a new one each time.
const STEP: usize = 512;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct StripData {
    /// Where it goes, from -1 to 1.
    place: [f32; 4],
    /// From there to the tile's pixels: a factor and an offset across, and an
    /// offset down.
    from: [f32; 3],
    /// The last pixel of a row, for the filter to stop at.
    last: f32,
    reach: f32,
}

pub struct Strips {
    device: wgpu::Device,
    pipeline: wgpu::RenderPipeline,
    pixels: wgpu::BindGroupLayout,
    /// What all of them are in, side by side.
    sheet: Option<(wgpu::Texture, wgpu::BindGroup)>,
    /// Those that are.
    held: Vec<(Key, StripData)>,
}

/// The part of a tile that is seen: which of the screen's columns, or of its
/// rows for a picture on its side, and which of the tile's own rows.
struct Seen {
    across: Range<usize>,
    rows: Range<usize>,
}

impl Seen {
    fn new(tile: &TileData, window: [u32; 2]) -> Seen {
        let [left, top, right, bottom] = tile.place;
        let on_screen = |axis: usize| {
            let side = window[axis] as f32;
            let [near, far] = match axis {
                0 => [left, right].map(|v| (v + 1.0) / 2.0 * side),
                _ => [top, bottom].map(|v| (1.0 - v) / 2.0 * side),
            };
            let far = far.ceil().clamp(0.0, side);
            near.floor().clamp(0.0, far) as usize..far as usize
        };
        let (along, [_, factor]) = lies(tile);
        // Where the middles of the first of the screen's pixels and the last
        // are in the tile, and as far around those as the filter reaches.
        let down = on_screen(1 - along);
        let at = |v: usize| (v as f32 + 0.5) * factor + tile.offset[1];
        let ends = [at(down.start), at(down.end)];
        let around = 2.0 * tile.reach.max(1.0) + 1.0;
        let last = tile.bounds[3];
        let first = (ends[0].min(ends[1]) - around).clamp(0.0, last) as usize;
        let end = (ends[0].max(ends[1]) + around).clamp(0.0, last) as usize + 1;
        Seen {
            across: on_screen(along),
            rows: first..end,
        }
    }
}

/// Along which side of the screen the picture's rows go, and how many of its
/// pixels one of the screen's is, across and down.
fn lies(tile: &TileData) -> (usize, [f32; 2]) {
    // Of what each side of the screen adds to either, one is 0.
    let [a, b, c, d] = tile.turn;
    (usize::from(a == 0.0), [a + c, b + d])
}

impl Strips {
    /// Nothing where the GPU can't draw light, which some that only do OpenGL
    /// can't.
    pub fn new(
        device: &wgpu::Device,
        module: &wgpu::ShaderModule,
        pixels: &wgpu::BindGroupLayout,
    ) -> Option<Strips> {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("strips"),
            bind_group_layouts: &[None, Some(pixels)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![
            0 => Float32x4, 1 => Float32x3, 2 => Float32, 3 => Float32
        ];
        let refused = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("strips"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("strip_corner"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<StripData>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attributes,
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("strip_pixel"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        sheet(device, [1; 2]);
        let refused = pollster::block_on(refused.pop());
        refused.is_none().then(|| Strips {
            device: device.clone(),
            pipeline,
            pixels: pixels.clone(),
            sheet: None,
            held: Vec::new(),
        })
    }

    /// Makes one of each tile, if they aren't there already, says in `tiles`
    /// where each is, and gives what they are in. Nothing if that would be
    /// larger than the GPU takes.
    pub fn make<'a>(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        keys: &[Key],
        tiles: &mut [TileData],
        window: [u32; 2],
        group: impl Fn(&Key) -> &'a wgpu::BindGroup,
    ) -> Option<wgpu::BindGroup> {
        // Those of a row next to each other, and the rows below each other.
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by_key(|&i| (keys[i].1, keys[i].3, keys[i].2));
        let mut spots = Vec::with_capacity(keys.len());
        let (mut size, mut at, mut row) = ([0; 2], [0; 2], None);
        for i in order {
            if row != Some((keys[i].1, keys[i].3)) {
                (row, at) = (Some((keys[i].1, keys[i].3)), [0, size[1]]);
            }
            let seen = Seen::new(&tiles[i], window);
            let end = [at[0] + seen.across.len(), at[1] + seen.rows.len()];
            size = [size[0].max(end[0]), size[1].max(end[1])];
            spots.push((i, at, end, seen));
            at[0] = end[0];
        }
        let sides = self.room(size)?;
        let mut wanted = Vec::with_capacity(keys.len());
        for (i, at, end, seen) in spots {
            let tile = &mut tiles[i];
            let start = [seen.across.start, seen.rows.start].map(|v| v as f32);
            let from = at.map(|v| v as f32);
            tile.strip = [from[0] - start[0], from[1] - start[1]];
            let (_, [factor, _]) = lies(tile);
            let place = |v: usize, axis: usize| v as f32 / sides[axis] as f32 * 2.0 - 1.0;
            let strip = StripData {
                place: [
                    place(at[0], 0),
                    -place(at[1], 1),
                    place(end[0], 0),
                    -place(end[1], 1),
                ],
                from: [
                    factor,
                    tile.offset[0] - factor * tile.strip[0],
                    -tile.strip[1],
                ],
                last: tile.bounds[2],
                reach: tile.reach,
            };
            wanted.push((keys[i], strip));
        }
        let (sheet, all) = self.sheet.as_ref()?;
        if self.held != wanted {
            let strips: Vec<StripData> = wanted.iter().map(|(_, strip)| *strip).collect();
            let instances = self.device.create_buffer_init(&BufferInitDescriptor {
                label: Some("strips"),
                contents: bytemuck::cast_slice(&strips),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("strips"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &sheet.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, instances.slice(..));
            for (i, (key, _)) in wanted.iter().enumerate() {
                pass.set_bind_group(1, group(key), &[]);
                pass.draw(0..4, i as u32..i as u32 + 1);
            }
            drop(pass);
            self.held = wanted;
        }
        Some(all.clone())
    }

    /// Sees to it that there is a sheet of this size or more, and gives its
    /// sides.
    fn room(&mut self, size: [usize; 2]) -> Option<[usize; 2]> {
        let sides = |sheet: &wgpu::Texture| [sheet.width(), sheet.height()].map(|v| v as usize);
        if let Some((sheet, _)) = &self.sheet {
            let [width, height] = sides(sheet);
            let fits = size[0] <= width && size[1] <= height;
            // One left from a far larger window is a waste.
            if fits && width * height <= 4 * (size[0] + STEP) * (size[1] + STEP) {
                return Some([width, height]);
            }
        }
        let most = self.device.limits().max_texture_dimension_2d as usize;
        if size.iter().any(|&side| side > most) {
            return None;
        }
        let size = size.map(|side| side.max(1).next_multiple_of(STEP).min(most));
        let sheet = sheet(&self.device, size);
        let group = texture_group(&self.device, &self.pixels, &sheet);
        self.sheet = Some((sheet, group));
        self.held.clear();
        Some(size)
    }
}

fn sheet(device: &wgpu::Device, [width, height]: [usize; 2]) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("strips"),
        size: wgpu::Extent3d {
            width: width as u32,
            height: height as u32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}
