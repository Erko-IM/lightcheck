//! Draws a picture, and the panels over it, in a screen's own colours.
//!
//! The picture goes to the GPU in tiles, only those in sight and at the size
//! nearest above the one they are shown at, so a picture of any size draws
//! as fast as the window is small.

use crate::color::{self, CUBE, CURVE, Matrix, Named, Proof, Screen};
use crate::gain::{Gain, Reader, Reading, Stops};
use crate::picture::{Area, Light, Part, Picture};
use crate::strips::Strips;
use crate::unpack::{Unpacker, does_without_copies};
use crate::view::Place;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

/// Pixels of a picture in a tile, across and down.
const TILE: usize = 512;
/// And around it, for the filter to reach into.
const AROUND: usize = 5;
const SIDE: usize = TILE + 2 * AROUND;
/// Memory for tiles. Those in sight stay, whatever they take.
const ROOM: usize = 512 << 20;
/// From this many screen pixels per picture pixel on, pixels show as squares.
const SQUARES: f64 = 4.0;
/// As many of a picture's pixels as the filter takes for one step of the
/// screen's. A picture for which that would be more is a few dots by then, and
/// a card that takes too long over a single pixel is reset, with all that other
/// programs have on it.
const FURTHEST: f64 = 16.0;

/// How colours leave for the screen.
#[derive(Clone)]
pub enum Output {
    /// As this screen's own values.
    Screen(Arc<Screen>),
    /// As light, for the system to turn into the screen's values.
    Extended {
        /// In what the system counts light in.
        white: f32,
        /// How many times brighter than that the screen gets: 1 where it ends
        /// there, and `f32::MAX` where that isn't known.
        room: f32,
    },
}

#[derive(Clone)]
pub struct Look {
    pub output: Output,
    /// What the screen can show, whoever converts, if that is known.
    pub gamut: Option<Arc<Screen>>,
    pub proof: Option<Arc<Proof>>,
    /// Mark what the screen, or the one previewed, can't show.
    pub warn: bool,
    /// Values per channel, to spread the rounding to them. `None` leaves
    /// rounding to whoever does it.
    pub levels: Option<u32>,
    /// The light behind the picture.
    pub behind: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LookData {
    to_screen: [[f32; 4]; 3],
    to_proof: [[f32; 4]; 3],
    proof_to_screen: [[f32; 4]; 3],
    to_gain: [[f32; 4]; 3],
    from_gain: [[f32; 4]; 3],
    to_gamut: [[f32; 4]; 3],
    ui_to_screen: [[f32; 4]; 3],
    /// Added before a gain map's work, and taken off after it.
    offsets: [[f32; 4]; 2],
    behind: f32,
    squares: f32,
    step: f32,
    extended: f32,
    proof: u32,
    warn: u32,
    cube: u32,
    peak: f32,
    room: f32,
    weight: f32,
    each: u32,
    halved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TileData {
    pub place: [f32; 4],
    pub turn: [f32; 4],
    pub offset: [f32; 2],
    pub bounds: [f32; 4],
    within: [f32; 4],
    pub reach: f32,
    pub strip: [f32; 2],
}

pub struct Scene<'a> {
    pub picture: Option<(&'a Picture, u64, Place)>,
    /// The picture is one of many going past. There is no time for all of it,
    /// so a copy half as large comes first, which is a quarter of the work and
    /// close to as sharp on the screen.
    pub passes: bool,
    /// The panels, as a texture the size of the target.
    pub ui: Option<&'a wgpu::BindGroup>,
    pub size: [u32; 2],
}

struct Tile {
    /// Where the GPU has made it, to be used again.
    texture: Option<wgpu::Texture>,
    group: wgpu::BindGroup,
    size: [usize; 2],
    used: u64,
    bytes: usize,
}

/// The number of a picture, which copy of it, and which tile of that, across and
/// down.
pub type Key = (u64, usize, usize, usize);

/// A picture's gain map on the GPU.
struct Map {
    group: wgpu::BindGroup,
    size: [usize; 2],
    levels: u32,
    /// One for each colour.
    each: bool,
}

pub struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    module: wgpu::ShaderModule,
    pipelines: Pipelines,
    looks: wgpu::BindGroupLayout,
    pixels: wgpu::BindGroupLayout,
    data: wgpu::Buffer,
    group: wgpu::BindGroup,
    look: Look,
    tiles: HashMap<Key, Tile>,
    /// What tiles that have gone were in, for those to come.
    spare: Vec<(wgpu::Texture, wgpu::BindGroup)>,
    /// Nothing where the GPU can't draw light in full.
    unpacker: Option<Unpacker>,
    /// The same, for lack of which each pixel is filtered at one go.
    strips: Option<Strips>,
    /// The last one that was needed, with the number of its picture. `None` if
    /// it can't be read.
    map: Option<(u64, Option<Map>)>,
    /// The one that is being read, with the number of its picture.
    reading: Option<(u64, Reading)>,
    reader: Option<Reader>,
    /// For pictures without one.
    no_map: wgpu::BindGroup,
    frame: u64,
}

impl Painter {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        look: Look,
    ) -> Painter {
        let texture = |binding, dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: dimension,
                multisampled: false,
            },
            count: None,
        };
        let looks = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("look"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(size_of::<LookData>() as u64),
                    },
                    count: None,
                },
                texture(1, wgpu::TextureViewDimension::D2),
                texture(2, wgpu::TextureViewDimension::D3),
                texture(3, wgpu::TextureViewDimension::D3),
            ],
        });
        let pixels = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pixels"),
            entries: &[texture(0, wgpu::TextureViewDimension::D2)],
        });
        let data = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("look"),
            size: size_of::<LookData>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let module = device.create_shader_module(wgpu::include_wgsl!("draw.wgsl"));
        let pipelines = pipelines(device, &module, &looks, &pixels, format);
        let group = look_group(device, queue, &looks, &data, &look);
        let no_map = device.create_texture(&map_texture([1; 2], 1, 1));
        let no_map = texture_group(device, &pixels, &no_map);
        Painter {
            device: device.clone(),
            queue: queue.clone(),
            format,
            strips: Strips::new(device, &module, &pixels),
            module,
            pipelines,
            looks,
            pixels,
            data,
            group,
            look,
            tiles: HashMap::new(),
            spare: Vec::new(),
            unpacker: Unpacker::new(device, queue, SIDE),
            map: None,
            reading: None,
            reader: None,
            no_map,
            frame: 0,
        }
    }

    /// Whether the GPU makes the tiles of this copy of a picture itself.
    pub fn unpacks(&self, picture: &Picture, level: usize) -> bool {
        let unpacker = self.unpacker.as_ref();
        unpacker.is_some_and(|unpacker| unpacker.takes(picture, level))
    }

    /// Has the processor make light of everything, as for a GPU that can't.
    #[cfg(test)]
    pub fn unpack_nothing(&mut self) {
        self.unpacker = None;
    }

    /// Has each pixel filtered at one go, as for a GPU that can't do it in two.
    #[cfg(test)]
    pub fn filter_at_one_go(&mut self) {
        self.strips = None;
    }

    pub fn set_format(&mut self, format: wgpu::TextureFormat) {
        if format != self.format {
            self.format = format;
            let Painter {
                device,
                module,
                looks,
                pixels,
                ..
            } = self;
            self.pipelines = pipelines(device, module, looks, pixels, format);
        }
    }

    pub fn set_look(&mut self, look: Look) {
        self.group = look_group(&self.device, &self.queue, &self.looks, &self.data, &look);
        self.look = look;
    }

    /// Takes on how much brighter than white the screen gets, which on a Mac
    /// changes from one moment to the next.
    #[cfg(target_os = "macos")]
    pub fn set_room(&mut self, now: f32) {
        if let Output::Extended { room, .. } = &mut self.look.output {
            *room = now;
        }
    }

    /// Whether a picture is seen on another screen here, or on paper.
    #[cfg(target_os = "macos")]
    pub fn previews(&self) -> bool {
        self.look.proof.is_some()
    }

    /// How many times brighter than white it may get. What is previewed ends
    /// at its white, as paper does.
    pub fn room(&self) -> f32 {
        match &self.look.output {
            Output::Extended { room, .. } if self.look.proof.is_none() => *room,
            _ => 1.0,
        }
    }

    /// A texture for this to draw from, as the tiles and the panels are.
    pub fn group(&self, texture: &wgpu::Texture) -> wgpu::BindGroup {
        texture_group(&self.device, &self.pixels, texture)
    }

    /// Has the picture's gain map read, if it is needed and not there, and
    /// waits this long for it. Says whether there is nothing left to wait for.
    fn read_map(&mut self, picture: &Picture, id: u64, patience: Duration) -> bool {
        let Some(gain) = picture.gain.as_ref().filter(|_| self.room() > 1.0) else {
            return true;
        };
        if self.map.as_ref().is_some_and(|(held, _)| *held == id) {
            return true;
        }
        let reading = self.reading.take().filter(|(held, _)| *held == id);
        let (_, reading) = reading.unwrap_or_else(|| {
            let reader = self.reader.get_or_insert_with(Reader::new);
            (id, reader.read(gain))
        });
        let stops = reading.stops.recv_timeout(patience);
        if let Err(RecvTimeoutError::Timeout) = stops {
            self.reading = Some((id, reading));
            return false;
        }
        self.map = Some((id, stops.ok().flatten().and_then(|map| self.load_map(map))));
        true
    }

    /// Puts a gain map on the GPU.
    fn load_map(&self, map: Stops) -> Option<Map> {
        let most = self.device.limits().max_texture_dimension_2d as usize;
        if map.size.iter().any(|side| *side > most) {
            return None;
        }
        let texture = self.device.create_texture_with_data(
            &self.queue,
            &map_texture(map.size, map.channels, map.levels),
            wgpu::util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&map.values),
        );
        Some(Map {
            group: self.group(&texture),
            size: map.size,
            levels: map.levels,
            each: map.channels > 1,
        })
    }

    /// How bright a picture gets on a screen that has the room for all of it.
    pub fn reach(&self, picture: &Picture, id: u64) -> f32 {
        let gain = picture.gain.as_ref().map_or(1.0, |gain| gain.peak());
        match self.map {
            // Its map can't be read.
            Some((held, None)) if held == id => picture.peak,
            _ => picture.peak.max(gain),
        }
    }

    /// The gain map of a picture, where it makes a difference.
    fn map<'a>(&'a self, picture: &'a Picture, id: u64) -> Option<(&'a Gain, &'a Map)> {
        let (_, map) = self.map.as_ref().filter(|(held, _)| *held == id)?;
        let gain = picture.gain.as_ref().filter(|_| self.room() > 1.0)?;
        Some((gain, map.as_ref()?))
    }

    /// Lets go of every tile but those of these pictures.
    pub fn keep_only(&mut self, ids: &[u64]) {
        self.drop_tiles(|key, _| !ids.contains(&key.0));
        self.map.take_if(|(id, _)| !ids.contains(id));
        self.reading.take_if(|(id, _)| !ids.contains(id));
    }

    /// Makes a few of the tiles that a picture takes which isn't on the screen
    /// yet, if there is room for all of them. Says whether more are to be made.
    pub fn prepare(&mut self, picture: &Picture, id: u64, place: Place, window: [u32; 2]) -> bool {
        const FEW: usize = 4;
        let level = best_level(picture, place.scale);
        if !self.unpacks(picture, level) && does_without_copies(picture) {
            // It would take the copy that nobody has made.
            return false;
        }
        // Of one that was on the screen before, those for a closer look go.
        self.drop_tiles(|key, _| key.0 == id && key.1 != level);
        let mut missing = in_sight(picture, id, level, place, window);
        missing.retain(|key| !self.tiles.contains_key(key));
        let pixel = Unpacker::format(picture).block_copy_size(None);
        let each = SIDE * SIDE * pixel.expect("a plain colour format") as usize;
        if missing.is_empty() || self.held() + missing.len() * each > ROOM {
            return false;
        }
        let few = &missing[..missing.len().min(FEW)];
        self.load(picture, few, None);
        self.forget();
        missing.len() > FEW
    }

    /// Draws the scene, and says whether all of it is there. Tiles that took
    /// longer than `patience` to come are missing, with a coarser copy of the
    /// picture in their place, as is what its gain map adds, and another call
    /// goes on with them.
    pub fn draw(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        scene: &Scene,
        patience: Duration,
    ) -> bool {
        self.frame += 1;
        let mut done = true;
        let mut shown: Vec<Key> = Vec::new();
        let mut places: Vec<TileData> = Vec::new();
        if let Some((picture, id, place)) = scene.picture {
            let level = best_level(picture, place.scale);
            let wanted = in_sight(picture, id, level, place, scene.size);
            // What is seen in place of tiles yet to come: the largest copy that
            // is few enough to always be there, or a better one that already is.
            let small = |l: usize| picture.level_size(l).iter().all(|&side| side <= TILE * 2);
            let there = |l: usize| {
                let tiles = in_sight(picture, id, l, place, scene.size);
                tiles.iter().all(|key| self.tiles.contains_key(key))
            };
            let at_once = self.unpacks(picture, level);
            let base = if scene.passes && !small(level) {
                (level + 1).min(picture.levels() - 1)
            } else if at_once {
                level
            } else {
                (level..picture.levels())
                    .find(|&l| small(l) || l > level && there(l))
                    .unwrap_or(level)
            };
            let start = Instant::now();
            // It can come while the tiles are made.
            self.read_map(picture, id, Duration::ZERO);
            if base != level && wanted.iter().any(|key| !self.tiles.contains_key(key)) {
                let under = in_sight(picture, id, base, place, scene.size);
                self.load(picture, &under, None);
                shown.extend(under);
            }
            // The GPU makes them all as fast as it could show anything else
            // until then.
            let whole = at_once && !scene.passes;
            let limit = (!whole).then_some((start, patience));
            done = self.load(picture, &wanted, limit);
            done &= self.read_map(picture, id, patience.saturating_sub(start.elapsed()));
            shown.extend(
                wanted
                    .into_iter()
                    .filter(|key| self.tiles.contains_key(key)),
            );
            for key in &shown {
                let tile = self
                    .tiles
                    .get_mut(key)
                    .expect("only loaded tiles are listed");
                tile.used = self.frame;
                places.push(tile_data(picture, *key, tile.size, place, scene.size));
            }
        }
        self.queue
            .write_buffer(&self.data, 0, bytemuck::bytes_of(&self.look_data(scene)));
        let [r, g, b] = background(&self.look);
        let clear = wgpu::Color { r, g, b, a: 1.0 };
        // Those shown as they are have nothing to filter.
        let filters = places.first().is_some_and(|tile| tile.reach > 0.0);
        let strips = self.strips.as_mut().filter(|_| filters);
        let strips = strips.and_then(|strips| {
            let group = |key: &Key| &self.tiles[key].group;
            strips.make(encoder, &shown, &mut places, scene.size, group)
        });
        let instances = (!places.is_empty()).then(|| {
            self.device.create_buffer_init(&BufferInitDescriptor {
                label: Some("tiles"),
                contents: bytemuck::cast_slice(&places),
                usage: wgpu::BufferUsages::VERTEX,
            })
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("picture"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: to,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_bind_group(0, &self.group, &[]);
        let map = scene
            .picture
            .and_then(|(picture, id, _)| self.map(picture, id));
        pass.set_bind_group(2, map.map_or(&self.no_map, |(_, map)| &map.group), &[]);
        if let Some(instances) = &instances {
            pass.set_vertex_buffer(0, instances.slice(..));
            if let Some(strips) = &strips {
                pass.set_pipeline(&self.pipelines.of_strips);
                pass.set_bind_group(1, strips, &[]);
                pass.draw(0..4, 0..shown.len() as u32);
            } else {
                pass.set_pipeline(&self.pipelines.tiles);
                for (i, key) in shown.iter().enumerate() {
                    pass.set_bind_group(1, &self.tiles[key].group, &[]);
                    pass.draw(0..4, i as u32..i as u32 + 1);
                }
            }
        }
        if let Some(ui) = scene.ui {
            pass.set_pipeline(&self.pipelines.panels);
            pass.set_bind_group(1, ui, &[]);
            pass.draw(0..3, 0..1);
        }
        drop(pass);
        self.forget();
        done
    }

    /// Loads what is missing, nearest the middle first, until time is up.
    fn load(
        &mut self,
        picture: &Picture,
        keys: &[Key],
        limit: Option<(Instant, Duration)>,
    ) -> bool {
        use rayon::prelude::*;
        let missing: Vec<Key> = keys
            .iter()
            .copied()
            .filter(|key| !self.tiles.contains_key(key))
            .collect();
        for some in missing.chunks(8) {
            if limit.is_some_and(|(start, patience)| start.elapsed() > patience) {
                return false;
            }
            if self.unpack(picture, some) {
                continue;
            }
            if some[0].1 > 0 {
                hands().install(|| picture.copied());
            }
            let parts: Vec<_> = hands().install(|| {
                let cut = some.par_iter().map(|key| {
                    let area = with_around(picture, *key);
                    (*key, area, picture.part(key.1, area))
                });
                cut.collect()
            });
            for (key, area, part) in parts {
                let texture = self.upload(&part, area);
                let tile = Tile {
                    group: self.group(&texture),
                    size: [area.w, area.h],
                    used: self.frame,
                    bytes: bytes(&texture),
                    texture: None,
                };
                self.tiles.insert(key, tile);
            }
        }
        true
    }

    /// Has the GPU make these tiles, all of one copy of the picture, and says
    /// whether it can.
    fn unpack(&mut self, picture: &Picture, keys: &[Key]) -> bool {
        let (id, level, ..) = keys[0];
        let unpacker = self.unpacker.as_mut();
        let Some(unpacker) = unpacker.filter(|unpacker| unpacker.takes(picture, level)) else {
            return false;
        };
        let format = Unpacker::format(picture);
        let (mut tiles, mut groups) = (Vec::new(), Vec::new());
        for key in keys {
            let fits = |(texture, _): &(wgpu::Texture, _)| texture.format() == format;
            let (texture, group) = match self.spare.iter().rposition(fits) {
                Some(i) => self.spare.swap_remove(i),
                None => {
                    let texture = unpacker.blank(format);
                    let group = texture_group(&self.device, &self.pixels, &texture);
                    (texture, group)
                }
            };
            tiles.push((with_around(picture, *key), texture));
            groups.push(group);
        }
        unpacker.unpack(picture, id, level, &tiles);
        for ((key, (area, texture)), group) in keys.iter().zip(tiles).zip(groups) {
            let tile = Tile {
                size: [area.w, area.h],
                used: self.frame,
                bytes: bytes(&texture),
                texture: Some(texture),
                group,
            };
            self.tiles.insert(*key, tile);
        }
        true
    }

    fn upload(&self, part: &Part, area: Area) -> wgpu::Texture {
        let (format, bytes, row): (_, &[u8], _) = match part {
            Part::Half(light, stride) => (
                wgpu::TextureFormat::Rgba16Float,
                bytemuck::cast_slice(light),
                stride * size_of::<Light>(),
            ),
            Part::Whole(light) => (
                wgpu::TextureFormat::Rgba32Float,
                bytemuck::cast_slice(light),
                area.w * size_of::<[f32; 4]>(),
            ),
        };
        let size = wgpu::Extent3d {
            width: area.w as u32,
            height: area.h as u32,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tile"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row as u32),
            rows_per_image: None,
        };
        self.queue
            .write_texture(texture.as_image_copy(), bytes, layout, size);
        texture
    }

    /// Lets go of tiles, but not of what they are in.
    fn drop_tiles(&mut self, goes: impl Fn(&Key, &Tile) -> bool) {
        let gone = self.tiles.extract_if(|key, tile| goes(key, tile));
        let gone = gone.filter_map(|(_, tile)| Some((tile.texture?, tile.group)));
        self.spare.extend(gone);
    }

    fn held(&self) -> usize {
        self.tiles.values().map(|t| t.bytes).sum()
    }

    /// Past what is kept, the tiles longest out of sight go.
    fn forget(&mut self) {
        let mut held = self.held();
        let mut room = ROOM.saturating_sub(held);
        self.spare.retain(|(texture, _)| {
            let fits = bytes(texture) <= room;
            room -= if fits { bytes(texture) } else { 0 };
            fits
        });
        if held <= ROOM {
            return;
        }
        let mut ages: Vec<(u64, usize)> = self.tiles.values().map(|t| (t.used, t.bytes)).collect();
        ages.sort_unstable();
        let mut oldest = 0;
        for (used, bytes) in ages {
            if held <= ROOM {
                break;
            }
            held -= bytes;
            oldest = used + 1;
        }
        let now = self.frame;
        self.tiles.retain(|_, t| t.used >= oldest || t.used == now);
    }

    fn look_data(&self, scene: &Scene) -> LookData {
        let look = &self.look;
        let srgb = color::colorants(&Named::Srgb.profile());
        let to_xyz = scene
            .picture
            .map_or(srgb, |(picture, ..)| picture.source.to_xyz);
        let (from_xyz, extended) = match &look.output {
            Output::Screen(screen) => (screen.from_xyz, 0.0),
            Output::Extended { white, .. } => (color::scrgb_from_xyz(), *white),
        };
        let through = |a: &Matrix, b: &Matrix| columns(&color::multiply(a, b));
        let proof = look.proof.as_deref();
        let exact = scene
            .picture
            .is_some_and(|(picture, ..)| exact(picture, look));
        let room = self.room();
        let map = scene
            .picture
            .and_then(|(picture, id, _)| self.map(picture, id));
        // As many of its pixels as fall on one of the screen's are taken
        // together.
        let halved = map
            .zip(scene.picture)
            .map_or(0, |((_, map), (picture, _, place))| {
                let each = map.size[0] as f64 / (picture.size[0] as f64 * place.scale);
                (each.log2().max(0.0) as u32).min(map.levels - 1)
            });
        let space = map.and_then(|(gain, _)| gain.space.as_ref());
        let space = space.and_then(|space| Some((space.to_xyz, color::inverse(space.to_xyz)?)));
        let its = space.map_or(NO_CHANGE, |(_, from_xyz)| {
            color::multiply(&from_xyz, &to_xyz)
        });
        let back = color::inverse(its).unwrap_or(NO_CHANGE);
        let offsets = [false, true].map(|after| {
            let [r, g, b] = map.map_or([0.0; 3], |(gain, _)| gain.how.offsets(after));
            [r, g, b, 0.0]
        });
        LookData {
            to_screen: through(&from_xyz, &to_xyz),
            to_proof: proof.map_or([[0.0; 4]; 3], |p| through(&p.to, &to_xyz)),
            proof_to_screen: proof.map_or([[0.0; 4]; 3], |p| through(&from_xyz, &p.from)),
            to_gain: columns(&its),
            from_gain: columns(&back),
            to_gamut: match &look.gamut {
                Some(gamut) => through(&gamut.from_xyz, &to_xyz),
                None => [[0.0; 4]; 3],
            },
            ui_to_screen: through(&from_xyz, &srgb),
            offsets,
            behind: look.behind,
            squares: squares(look.behind),
            step: look
                .levels
                .filter(|_| !exact)
                .map_or(0.0, |levels| 1.0 / (levels - 1) as f32),
            extended,
            proof: proof.map_or(0, |p| if p.cube.is_some() { 2 } else { 1 }),
            warn: look.warn.into(),
            cube: matches!(&look.output, Output::Screen(s) if s.cube.is_some()).into(),
            peak: scene.picture.map_or(1.0, |(picture, ..)| picture.peak),
            room,
            weight: map.map_or(0.0, |(gain, _)| gain.how.weight(room)),
            each: map.is_some_and(|(_, map)| map.each).into(),
            halved,
        }
    }
}

/// Threads for what the window waits for. Those that everything else shares may
/// be deep in reading a picture next to this one, and take on nothing new
/// until they are done with it.
pub fn hands() -> &'static rayon::ThreadPool {
    static HANDS: OnceLock<rayon::ThreadPool> = OnceLock::new();
    HANDS.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(rayon::current_num_threads().min(16))
            .thread_name(|i| format!("drawer {i}"))
            .build()
            .expect("the system starts threads")
    })
}

/// What there is beside a picture, as it is sent to the screen.
pub fn background(look: &Look) -> [f64; 3] {
    let grey = f64::from(look.behind);
    match &look.output {
        Output::Extended { white, .. } => [grey * f64::from(*white); 3],
        Output::Screen(screen) => sent(screen, [grey; 3]).map(f64::from),
    }
}

/// What a screen is sent for a colour, by its light in sRGB.
pub fn sent(screen: &Screen, light: [f64; 3]) -> [f32; 3] {
    let srgb = color::colorants(&Named::Srgb.profile());
    screen.encode(color::apply(&srgb, light))
}

/// The light of the squares seen through a picture, a shade to either side of
/// what is behind them, so that they show on any of it.
pub fn squares(behind: f32) -> f32 {
    if behind > 0.2 {
        behind * 0.7
    } else {
        behind + 0.04
    }
}

/// Whether a screen has a picture's values as they are. Dither would only add
/// noise to them.
pub fn exact(picture: &Picture, look: &Look) -> bool {
    let Output::Screen(screen) = &look.output else {
        return false;
    };
    let few = |levels| picture.bits < 32 && 1 << picture.bits <= levels;
    look.proof.is_none()
        && look.levels.is_some_and(few)
        && screen.has(&picture.source, 1 << picture.bits)
}

/// The smallest copy that still has a pixel for each of the screen's.
pub fn best_level(picture: &Picture, scale: f64) -> usize {
    let halvings = (1.0 / scale).log2().floor().max(0.0) as usize;
    halvings.min(picture.levels() - 1)
}

/// From a point of the screen to one of a level's pixels.
pub fn to_level(picture: &Picture, level: usize, place: Place) -> ([[f64; 2]; 2], [f64; 2]) {
    let (m, t) = place.turn.back(picture.size.map(|v| v as f64));
    let shrink = (1u64 << level) as f64;
    let by = 1.0 / (place.scale * shrink);
    let offset = [0, 1].map(|i| {
        let from = place.offset;
        (-(m[i][0] * from[0] + m[i][1] * from[1]) / place.scale + t[i]) / shrink
    });
    (m.map(|row| row.map(|v| v * by)), offset)
}

/// How many pixels of a copy go into one of the screen's, or 0 to show them as
/// they are.
pub fn reach(picture: &Picture, place: Place, level: usize) -> f32 {
    // Of one that stands in for the real one, no pixel is worth a look.
    let squares = place.scale >= SQUARES && picture.real.is_none();
    if place.scale == 1.0 || squares {
        0.0
    } else {
        (1.0 / (place.scale * (1u64 << level) as f64)).min(FURTHEST) as f32
    }
}

fn in_sight(picture: &Picture, id: u64, level: usize, place: Place, window: [u32; 2]) -> Vec<Key> {
    let (m, t) = to_level(picture, level, place);
    let [left, top, right, bottom] = place.edges();
    let [w, h] = window.map(f64::from);
    let (x, y) = ([left.max(0.0), right.min(w)], [top.max(0.0), bottom.min(h)]);
    if x[0] >= x[1] || y[0] >= y[1] {
        return Vec::new();
    }
    let at = |i: usize, sx: f64, sy: f64| m[i][0] * sx + m[i][1] * sy + t[i];
    let size = picture.level_size(level);
    let range = |i: usize| {
        let (a, b) = (at(i, x[0], y[0]), at(i, x[1], y[1]));
        let last = (size[i] - 1) as f64;
        let tile = |v: f64| v.clamp(0.0, last) as usize / TILE;
        tile(a.min(b))..=tile(a.max(b))
    };
    let across = range(0);
    let mut keys: Vec<Key> = range(1)
        .flat_map(|y| across.clone().map(move |x| (id, level, x, y)))
        .collect();
    let middle = [0, 1].map(|i| at(i, w / 2.0, h / 2.0) / TILE as f64 - 0.5);
    let far = |key: &Key| (key.2 as f64 - middle[0]).hypot(key.3 as f64 - middle[1]);
    keys.sort_by(|a, b| far(a).total_cmp(&far(b)));
    keys
}

/// The tile's own pixels and those around it, as far as there are any.
fn with_around(picture: &Picture, (_, level, x, y): Key) -> Area {
    let [w, h] = picture.level_size(level);
    let start = |i: usize| (i * TILE).saturating_sub(AROUND);
    let end = |i: usize, side: usize| ((i + 1) * TILE + AROUND).min(side);
    let (x0, y0) = (start(x), start(y));
    Area {
        x: x0,
        y: y0,
        w: end(x, w) - x0,
        h: end(y, h) - y0,
    }
}

fn tile_data(
    picture: &Picture,
    key: Key,
    size: [usize; 2],
    place: Place,
    window: [u32; 2],
) -> TileData {
    let (_, level, x, y) = key;
    let (m, t) = to_level(picture, level, place);
    let from = with_around(picture, key);
    // Its corners among the picture's full-size pixels, then on the screen.
    let full = |i: usize, side: usize| (((i * TILE) << level).min(side)) as f64;
    let [w, h] = picture.size;
    let corners = [[full(x, w), full(y, h)], [full(x + 1, w), full(y + 1, h)]];
    let (back, moved) = place.turn.back([w as f64, h as f64]);
    let on_screen = corners.map(|p| {
        // The turn is undone by its transpose, being quarters and mirrors.
        let p = [p[0] - moved[0], p[1] - moved[1]];
        [0, 1].map(|i| (back[0][i] * p[0] + back[1][i] * p[1]) * place.scale + place.offset[i])
    });
    let [sw, sh] = window.map(f64::from);
    let near = |i: usize| on_screen[0][i].min(on_screen[1][i]);
    let far = |i: usize| on_screen[0][i].max(on_screen[1][i]);
    TileData {
        place: [
            near(0) / sw * 2.0 - 1.0,
            1.0 - near(1) / sh * 2.0,
            far(0) / sw * 2.0 - 1.0,
            1.0 - far(1) / sh * 2.0,
        ]
        .map(|v| v as f32),
        turn: [m[0][0], m[1][0], m[0][1], m[1][1]].map(|v| v as f32),
        offset: [(t[0] - from.x as f64) as f32, (t[1] - from.y as f64) as f32],
        bounds: [0.0, 0.0, (size[0] - 1) as f32, (size[1] - 1) as f32],
        within: {
            let each = |i: usize| (1u64 << level) as f64 / picture.size[i] as f64;
            let [x, y] = [each(0), each(1)];
            [x, y, from.x as f64 * x, from.y as f64 * y].map(|v| v as f32)
        },
        reach: reach(picture, place, level),
        strip: [0.0; 2],
    }
}

fn bytes(texture: &wgpu::Texture) -> usize {
    let pixel = texture.format().block_copy_size(None);
    let pixel = pixel.expect("a plain colour format");
    (texture.width() * texture.height() * pixel) as usize
}

const NO_CHANGE: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn columns(m: &Matrix) -> [[f32; 4]; 3] {
    [0, 1, 2].map(|c| [m[0][c] as f32, m[1][c] as f32, m[2][c] as f32, 0.0])
}

struct Pipelines {
    tiles: wgpu::RenderPipeline,
    of_strips: wgpu::RenderPipeline,
    panels: wgpu::RenderPipeline,
}

fn pipelines(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    looks: &wgpu::BindGroupLayout,
    pixels: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> Pipelines {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("draw"),
        bind_group_layouts: &[Some(looks), Some(pixels), Some(pixels)],
        immediate_size: 0,
    });
    let attributes = wgpu::vertex_attr_array![
        0 => Float32x4, 1 => Float32x4, 2 => Float32x2, 3 => Float32x4, 4 => Float32x4,
        5 => Float32, 6 => Float32x2
    ];
    let tiles = [Some(wgpu::VertexBufferLayout {
        array_stride: size_of::<TileData>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &attributes,
    })];
    let make = |vertex: &str,
                fragment: &str,
                buffers: &[Option<wgpu::VertexBufferLayout>],
                topology,
                blend| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(fragment),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some(vertex),
                compilation_options: Default::default(),
                buffers,
            },
            primitive: wgpu::PrimitiveState {
                topology,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some(fragment),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    };
    let strip = wgpu::PrimitiveTopology::TriangleStrip;
    let list = wgpu::PrimitiveTopology::TriangleList;
    let over = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
    Pipelines {
        tiles: make("tile_corner", "tile_pixel", &tiles, strip, None),
        of_strips: make("tile_corner", "tile_of_strips", &tiles, strip, None),
        panels: make("whole_corner", "ui_pixel", &[], list, over),
    }
}

fn look_group(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    data: &wgpu::Buffer,
    look: &Look,
) -> wgpu::BindGroup {
    let nothing = vec![[0f32; 4]; 8];
    let texture = |values: &[[f32; 4]], size: [usize; 3], dimension| {
        let size = wgpu::Extent3d {
            width: size[0] as u32,
            height: size[1] as u32,
            depth_or_array_layers: size[2] as u32,
        };
        let descriptor = wgpu::TextureDescriptor {
            label: Some("look"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        };
        let bytes = bytemuck::cast_slice(values);
        let texture =
            device.create_texture_with_data(queue, &descriptor, Default::default(), bytes);
        texture.create_view(&Default::default())
    };
    let grid = |cube: Option<&Vec<[f32; 4]>>| match cube {
        Some(cube) => texture(cube, [CUBE; 3], wgpu::TextureDimension::D3),
        None => texture(&nothing, [2; 3], wgpu::TextureDimension::D3),
    };
    let screen = match &look.output {
        Output::Screen(screen) => Some(screen),
        Output::Extended { .. } => None,
    };
    let curve = match screen {
        Some(screen) => texture(&screen.curve, [CURVE, 1, 1], wgpu::TextureDimension::D2),
        None => texture(&nothing, [8, 1, 1], wgpu::TextureDimension::D2),
    };
    let cube = grid(screen.and_then(|s| s.cube.as_ref()));
    let proof = grid(look.proof.as_ref().and_then(|p| p.cube.as_ref()));
    let view = |binding, view| wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("look"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: data.as_entire_binding(),
            },
            view(1, &curve),
            view(2, &cube),
            view(3, &proof),
        ],
    })
}

pub fn texture_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    texture: &wgpu::Texture,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("pixels"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
        }],
    })
}

fn map_texture(size: [usize; 2], channels: usize, levels: u32) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("gain map"),
        size: wgpu::Extent3d {
            width: size[0] as u32,
            height: size[1] as u32,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if channels == 1 {
            wgpu::TextureFormat::R16Float
        } else {
            wgpu::TextureFormat::Rgba16Float
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    }
}

/// Draws a scene into memory.
#[cfg(any(test, feature = "lab"))]
pub fn into_memory(painter: &mut Painter, scene: &Scene) -> Vec<u8> {
    loop {
        if let (bytes, true) = in_time(painter, scene, Duration::from_secs(60)) {
            return bytes;
        }
    }
}

/// The same with what there is after so long, and whether that is all.
#[cfg(any(test, feature = "lab"))]
pub fn in_time(painter: &mut Painter, scene: &Scene, patience: Duration) -> (Vec<u8>, bool) {
    let [width, height] = scene.size;
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = painter.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("memory"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: painter.format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let pixel = painter
        .format
        .block_copy_size(None)
        .expect("a plain colour format");
    let row = (width * pixel).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = painter.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("memory"),
        size: u64::from(row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = painter.device.create_command_encoder(&Default::default());
    let view = texture.create_view(&Default::default());
    let done = painter.draw(&mut encoder, &view, scene, patience);
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        size,
    );
    painter.queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |result| {
        result.expect("the picture reads back")
    });
    painter
        .device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .expect("the GPU finishes");
    let bytes = buffer.get_mapped_range(..).expect("the picture reads back");
    let rows = bytes.chunks_exact(row as usize);
    let rows = rows.flat_map(|r| &r[..(width * pixel) as usize]);
    (rows.copied().collect(), done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Named, Source};
    use crate::picture::{About, Full, Level};
    use crate::view::{Frame, View};

    #[test]
    fn however_small_a_picture_is_shown_a_pixel_takes_in_only_so_many() {
        for size in [[512, 512], [1, 512], [4000, 3]] {
            let light = vec![Default::default(); size[0] * size[1]];
            let full = Full::Light(Level { size, light });
            let source = Source::named(Named::Srgb);
            let picture = Picture::new(size, source, full, About::default());
            // The second is what a panel can leave of a narrow window.
            for window in [[1920, 1033], [1, 240]] {
                let [w, h] = window.map(f64::from);
                let frame = Frame {
                    x: 0.0,
                    y: 0.0,
                    w,
                    h,
                };
                let mut view = View::default();
                let place = view.place(size, picture.turn, frame);
                view.zoom_to(0.0, [0.0; 2], place, frame);
                let place = view.place(size, picture.turn, frame);
                let level = best_level(&picture, place.scale);
                let keys = in_sight(&picture, 1, level, place, window);
                assert!(!keys.is_empty());
                for key in keys {
                    let tile = tile_data(&picture, key, [1; 2], place, window);
                    assert!(tile.reach > 1.0 && tile.reach <= 16.0, "{}", tile.reach);
                }
            }
        }
    }
}
