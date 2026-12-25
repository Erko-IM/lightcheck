//! How long a drawing would take and how much memory, found out beforehand:
//! nothing stops it once it has begun, and it has little to do with how long
//! its file is.

use filtra_types::{Input, Primitive};
use resvg::tiny_skia::Transform;
use resvg::usvg::filter::Filter;
use resvg::usvg::{BlendMode, Group, Image, ImageKind, Node, NonZeroRect, Paint, Path, Tree};

/// Nanoseconds.
const TIME: f64 = 3e9;
/// Bytes.
const MEMORY: f64 = 2e9;
/// Nanoseconds for a pixel mixed from 16 of a photo or a pattern.
const SAMPLED: f64 = 350.0;

pub struct Work {
    /// Nanoseconds for what every band has to do all over, ...
    again: f64,
    /// ... and for what they share.
    shared: f64,
    /// Bytes of layers on top of each other.
    held: f64,
    /// Whether it can't be drawn in bands, as a filter looks at the pixels
    /// around.
    whole: bool,
    /// Pixels of the picture.
    canvas: f64,
}

/// Where something is drawn.
#[derive(Clone, Copy)]
struct Place {
    scale: f64,
    /// Its pixels.
    area: f64,
    /// Bytes of the layers below, and of itself.
    held: f64,
    /// Whether every band draws all of it.
    again: bool,
}

impl Work {
    pub fn of(tree: &Tree, scale: f64) -> Work {
        let size = tree.size();
        let canvas = f64::from(size.width()) * f64::from(size.height()) * scale * scale;
        let mut work = Work {
            again: 0.0,
            shared: canvas * 2.0,
            held: 0.0,
            whole: false,
            canvas,
        };
        let place = Place {
            scale,
            area: canvas,
            held: canvas * 4.0,
            again: false,
        };
        work.group(tree.root(), place);
        work
    }

    /// Bands to draw it in: more of them share the work, until what they all
    /// have to do outweighs that.
    pub fn bands(&self) -> usize {
        let most = rayon::current_num_threads() * 2;
        let worth = 1.0 + self.shared / self.again;
        if self.whole {
            1
        } else {
            (worth as usize).clamp(1, most)
        }
    }

    /// How many times more it is than it may be.
    pub fn over(&self) -> f64 {
        let bands = self.bands() as f64;
        let at_once = bands.min(rayon::current_num_threads() as f64);
        let time = (self.again * bands + self.shared) / at_once;
        (time / TIME).max(self.held / MEMORY)
    }

    fn spend(&mut self, time: f64, place: Place) {
        if place.again {
            self.again += time;
        } else {
            self.shared += time;
        }
    }

    /// A layer to draw something on by itself, and what is done with it.
    fn layer(&mut self, below: Place, area: f64, each: f64) -> Place {
        let held = below.held + area * 4.0;
        self.held = self.held.max(held);
        self.again += 5000.0;
        self.spend(area * each, below);
        Place {
            area,
            held,
            ..below
        }
    }

    fn group(&mut self, group: &Group, mut place: Place) {
        self.again += 300.0;
        if group.should_isolate() {
            let filters = group.filters();
            let covers = covered(group.abs_layer_bounding_box(), place.scale);
            // Around what a filter works on there may be a lot of nothing.
            let most = if filters.is_empty() {
                place.area
            } else {
                25.0 * self.canvas
            };
            let blend = if group.blend_mode() == BlendMode::Normal {
                25.0
            } else {
                60.0
            };
            place = self.layer(place, covers.min(most), blend);
            let own = scaled(place, group.abs_transform());
            for filter in filters {
                self.whole = true;
                self.filter(filter, own);
            }
            let mut clip = group.clip_path();
            while let Some(path) = clip {
                let layer = self.layer(own, own.area, 8.0);
                self.clip(path.root(), layer);
                clip = path.clip_path();
            }
            let mut mask = group.mask();
            while let Some(inner) = mask {
                let layer = self.layer(own, own.area, 16.0);
                self.group(inner.root(), layer);
                mask = inner.mask();
            }
        }
        for node in group.children() {
            match node {
                Node::Group(inner) => self.group(inner, place),
                Node::Path(path) => self.path(path, place),
                Node::Text(text) => self.group(text.flattened(), place),
                Node::Image(image) => self.image(image, place),
            }
        }
    }

    /// What is in a clip path and clipped itself gets a layer as large as
    /// all of it.
    fn clip(&mut self, group: &Group, place: Place) {
        self.again += 300.0;
        for node in group.children() {
            match node {
                Node::Group(inner) => {
                    let mut place = place;
                    let mut clip = inner.clip_path();
                    while let Some(path) = clip {
                        place = self.layer(place, place.area, 30.0);
                        self.clip(path.root(), scaled(place, inner.abs_transform()));
                        clip = path.clip_path();
                    }
                    self.clip(inner, place);
                }
                Node::Path(path) => self.path(path, place),
                Node::Text(text) => self.clip(text.flattened(), place),
                Node::Image(_) => {}
            }
        }
    }

    fn filter(&mut self, filter: &Filter, place: Place) {
        let nodes = filter.nodes();
        // Two results are there at any time, and those asked for later.
        let later = nodes.iter().enumerate().flat_map(|(i, node)| {
            let inputs = node.inputs.iter();
            inputs.filter(move |input| matches!(input, Input::Result(from) if from + 1 < i))
        });
        let held = place.held + place.area * 4.0 * (2.0 + later.count() as f64);
        self.held = self.held.max(held);
        for node in nodes {
            let each = match &node.primitive {
                Primitive::ConvolveMatrix(matrix) => 5.0 + 1.5 * matrix.kernel.len() as f64,
                Primitive::Turbulence(noise) => 5.0 * f64::from(noise.num_octaves.clamp(1, 24)),
                Primitive::Image(root) => {
                    self.group(root, place);
                    2.0
                }
                _ => 5.0,
            };
            self.spend(place.area * each, place);
        }
    }

    fn image(&mut self, image: &Image, place: Place) {
        if let ImageKind::SVG(tree) = image.kind() {
            let layer = self.layer(scaled(place, image.abs_transform()), place.area, 30.0);
            self.group(tree.root(), layer);
            return;
        }
        let size = image.size();
        let pixels = f64::from(size.width()) * f64::from(size.height());
        self.again += pixels * 15.0;
        self.held = self.held.max(place.held + pixels * 4.0);
        let covers = covered(image.abs_bounding_box().to_non_zero_rect(), place.scale);
        self.spend(covers.min(place.area) * SAMPLED, place);
    }

    fn path(&mut self, path: &Path, place: Place) {
        let points = path.data().points();
        let length: f64 = points
            .windows(2)
            .map(|two| f64::from(two[0].distance(two[1])))
            .sum();
        let scale = place.scale * mean(path.abs_transform());
        let points = points.len() as f64;
        // Nothing is followed further than the picture goes.
        let edges = (length * scale).min(points * place.area.sqrt());
        let bounds = path.abs_bounding_box();
        let high = bounds.map_or(0.0, |b| f64::from(b.height()) * place.scale);
        self.again += 500.0;
        self.spend(high.min(place.area.sqrt()) * 400.0, place);
        if let Some(fill) = path.fill() {
            self.again += points * 200.0;
            self.spend(edges * 50.0, place);
            let covers = covered(bounds.and_then(|b| b.to_non_zero_rect()), place.scale);
            let clear = fill.opacity().get() < 1.0;
            self.paint(fill.paint(), clear, covers.min(place.area), path, place);
        }
        if let Some(stroke) = path.stroke() {
            let dashes = stroke.dasharray().map_or(0.0, |dashes| {
                length * dashes.len() as f64 / f64::from(dashes.iter().sum::<f32>())
            });
            self.again += points * 1400.0 + dashes.min(1e6) * 1000.0;
            self.spend(edges * 150.0, place);
            let width = f64::from(stroke.width().get()) * scale + 2.0;
            let clear = stroke.opacity().get() < 1.0;
            let covers = (edges * width).min(place.area);
            self.paint(stroke.paint(), clear, covers, path, place);
        }
    }

    fn paint(&mut self, paint: &Paint, clear: bool, covers: f64, path: &Path, place: Place) {
        let each = match paint {
            Paint::Color(_) if clear => 2.0,
            Paint::Color(_) => 0.2,
            Paint::LinearGradient(gradient) => 20.0 + 0.5 * gradient.stops().len() as f64,
            Paint::RadialGradient(gradient) => 25.0 + 0.5 * gradient.stops().len() as f64,
            Paint::Pattern(pattern) => {
                let own = scaled(scaled(place, path.abs_transform()), pattern.transform());
                let again = Place { again: true, ..own };
                let tile = self.layer(again, covered(Some(pattern.rect()), own.scale), 2.0);
                self.group(pattern.root(), tile);
                SAMPLED
            }
        };
        self.spend(covers * each, place);
    }
}

fn covered(area: Option<NonZeroRect>, scale: f64) -> f64 {
    let area = area.map_or(0.0, |a| f64::from(a.width()) * f64::from(a.height()));
    area * scale * scale
}

/// How much larger a transform makes things, both ways taken together.
fn mean(by: Transform) -> f64 {
    let (x, y) = by.get_scale();
    (f64::from(x) * f64::from(y)).sqrt()
}

fn scaled(place: Place, by: Transform) -> Place {
    Place {
        scale: place.scale * mean(by),
        ..place
    }
}
