// From a picture's light to what a screen is sent.

struct Look {
    // Columns, each padded to four.
    to_screen: mat3x3f,
    to_proof: mat3x3f,
    proof_to_screen: mat3x3f,
    to_gain: mat3x3f,
    from_gain: mat3x3f,
    to_gamut: mat3x3f,
    ui_to_screen: mat3x3f,
    // Added before a gain map's work, and taken off after it.
    before: vec4f,
    after: vec4f,
    // The light behind the picture, and that of the squares seen through it.
    behind: f32,
    squares: f32,
    // 1 / (levels - 1) of the screen, or 0 for no dither.
    step: f32,
    // What 1.0 is multiplied by when the system converts, 0 when we do.
    extended: f32,
    // 1: matrix, 2: cube.
    proof: u32,
    warn: u32,
    cube: u32,
    // The picture's brightest light, and the screen's, white being 1.
    peak: f32,
    room: f32,
    // How much of the gain map counts, or 0 for none.
    weight: f32,
    // 1: the map has a value for each colour.
    each: u32,
    // How often the map is halved.
    halved: u32,
}

@group(0) @binding(0) var<uniform> look: Look;
@group(0) @binding(1) var curve: texture_2d<f32>;
@group(0) @binding(2) var cube: texture_3d<f32>;
@group(0) @binding(3) var proof_cube: texture_3d<f32>;
@group(1) @binding(0) var pixels: texture_2d<f32>;
// How many stops brighter each part of the picture gets.
@group(2) @binding(0) var stops: texture_2d<f32>;

struct Tile {
    // Left, top, right and bottom on the screen, from -1 to 1.
    @location(0) place: vec4f,
    // From a screen pixel to one of the tile's: two columns, then an offset.
    @location(1) turn: vec4f,
    @location(2) offset: vec2f,
    // The first and last pixel there is, for the filter to stop at.
    @location(3) bounds: vec4f,
    // From one of its pixels to a place in the picture, whose sides are 1: a
    // factor, then an offset.
    @location(4) within: vec4f,
    // Picture pixels per screen pixel, or 0 to show them as they are.
    @location(5) reach: f32,
    // From a pixel of the screen, along the side the rows of the picture go,
    // and from a row of the tile to its strip.
    @location(6) strip: vec2f,
}

struct Corner {
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) turn: vec4f,
    @location(1) @interpolate(flat) offset: vec2f,
    @location(2) @interpolate(flat) bounds: vec4f,
    @location(3) @interpolate(flat) within: vec4f,
    @location(4) @interpolate(flat) reach: f32,
    @location(5) @interpolate(flat) strip: vec2f,
}

// A place from -1 to 1 for each of a rectangle's corners.
fn corner(i: u32, sides: vec4f) -> vec4f {
    let x = select(sides.x, sides.z, (i & 1u) == 1u);
    let y = select(sides.y, sides.w, (i & 2u) == 2u);
    return vec4f(x, y, 0.0, 1.0);
}

@vertex
fn tile_corner(@builtin(vertex_index) i: u32, tile: Tile) -> Corner {
    let at = corner(i, tile.place);
    return Corner(at, tile.turn, tile.offset, tile.bounds, tile.within, tile.reach, tile.strip);
}

// Catmull-Rom: sharp, and exact on a pixel's own middle.
fn weight(distance: f32) -> f32 {
    let x = abs(distance);
    if x < 1.0 { return (1.5 * x - 2.5) * x * x + 1.0; }
    if x < 2.0 { return ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0; }
    return 0.0;
}

fn load(at: vec2f, bounds: vec4f) -> vec4f {
    return textureLoad(pixels, vec2i(clamp(at, bounds.xy, bounds.zw)), 0);
}

// An average of pixels. Sharpening overshoots beside an edge, in light most
// visibly on its dark side: no result goes past the pixels it lies between.
struct Sum {
    all: vec4f,
    total: f32,
    low: vec4f,
    high: vec4f,
}

const NOTHING = Sum(vec4f(0.0), 0.0, vec4f(1e30), vec4f(-1e30));

fn averaged(sum: Sum) -> vec4f {
    return clamp(sum.all / sum.total, sum.low, sum.high);
}

fn add(sum: ptr<function, Sum>, pixel: vec4f, distance: f32) {
    let w = weight(distance);
    (*sum).all += pixel * w;
    (*sum).total += w;
    if abs(distance) < 1.0 {
        (*sum).low = min((*sum).low, pixel);
        (*sum).high = max((*sum).high, pixel);
    }
}

// The first and the last pixel of a line that count at a point of it.
fn ends(middle: f32, stretch: f32) -> vec2f {
    return vec2f(ceil(middle - 2.0 * stretch), floor(middle + 2.0 * stretch));
}

// The picture's light at a point, averaged over what a screen pixel covers.
fn filtered(at: vec2f, bounds: vec4f, reach: f32) -> vec4f {
    if reach == 0.0 {
        return load(floor(at), bounds);
    }
    let stretch = max(reach, 1.0);
    let middle = at - 0.5;
    let columns = ends(middle.x, stretch);
    let rows = ends(middle.y, stretch);
    var all = NOTHING;
    for (var y = rows.x; y <= rows.y; y += 1.0) {
        var row = NOTHING;
        for (var x = columns.x; x <= columns.y; x += 1.0) {
            add(&row, load(vec2f(x, y), bounds), (x - middle.x) / stretch);
        }
        add(&all, averaged(row), (y - middle.y) / stretch);
    }
    return averaged(all);
}

struct Strip {
    // As a tile's.
    @location(0) place: vec4f,
    // From here to the tile's pixels: a factor and an offset across, and an
    // offset down.
    @location(1) from_here: vec3f,
    // The last pixel of a row, for the filter to stop at.
    @location(2) last: f32,
    @location(3) reach: f32,
}

struct StripCorner {
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) from_here: vec3f,
    @location(1) @interpolate(flat) last: f32,
    @location(2) @interpolate(flat) stretch: f32,
}

@vertex
fn strip_corner(@builtin(vertex_index) i: u32, strip: Strip) -> StripCorner {
    let stretch = max(strip.reach, 1.0);
    return StripCorner(corner(i, strip.place), strip.from_here, strip.last, stretch);
}

// The first half of `filtered`: across, for each row of a tile.
@fragment
fn strip_pixel(in: StripCorner) -> @location(0) vec4f {
    let middle = in.at.x * in.from_here.x + in.from_here.y - 0.5;
    let row = i32(in.at.y + in.from_here.z);
    let columns = ends(middle, in.stretch);
    var sum = NOTHING;
    for (var x = columns.x; x <= columns.y; x += 1.0) {
        let column = i32(clamp(x, 0.0, in.last));
        let pixel = textureLoad(pixels, vec2i(column, row), 0);
        add(&sum, pixel, (x - middle) / in.stretch);
    }
    // The most light a strip can hold.
    return clamp(averaged(sum), vec4f(-65504.0), vec4f(65504.0));
}

// The second half: down.
fn joined(at: vec2f, in: Corner) -> vec4f {
    let stretch = max(in.reach, 1.0);
    let middle = at.y - 0.5;
    let rows = ends(middle, stretch);
    let column = i32(select(in.at.y, in.at.x, in.turn.x != 0.0) + in.strip.x);
    var sum = NOTHING;
    for (var y = rows.x; y <= rows.y; y += 1.0) {
        let row = i32(clamp(y, in.bounds.y, in.bounds.w) + in.strip.y);
        add(&sum, textureLoad(pixels, vec2i(column, row), 0), (y - middle) / stretch);
    }
    return averaged(sum);
}

// The picture's light with its gain map, at a place in it.
fn gained(pixel: vec4f, place: vec2f) -> vec3f {
    // OpenGL takes the number of a level with a sign only.
    let level = i32(look.halved);
    let last = vec2f(textureDimensions(stops, level)) - 1.0;
    let at = clamp(place * (last + 1.0) - 0.5, vec2f(0.0), last);
    let low = vec2i(at);
    let high = min(low + 1, vec2i(last));
    let part = fract(at);
    let above = mix(
        textureLoad(stops, low, level),
        textureLoad(stops, vec2i(high.x, low.y), level),
        part.x,
    );
    let below = mix(
        textureLoad(stops, vec2i(low.x, high.y), level),
        textureLoad(stops, high, level),
        part.x,
    );
    let read = mix(above, below, part.y);
    let more = exp2(select(read.rrr, read.rgb, look.each == 1u) * look.weight);
    let light = look.to_gain * pixel.rgb + look.before.rgb * pixel.a;
    return look.from_gain * (light * more - look.after.rgb * pixel.a);
}

fn between(grid: texture_3d<f32>, value: vec3f) -> vec4f {
    let top = f32(textureDimensions(grid).x - 1u);
    let at = clamp(value, vec3f(0.0), vec3f(1.0)) * top;
    let low = min(floor(at), vec3f(top - 1.0));
    let part = at - low;
    let corner = vec3i(low);
    // Through the four corners of the tetrahedron the colour lies in, the
    // first and last of which are on the line of greys for a grey.
    var second: vec3i;
    var third: vec3i;
    let order = part.xyz;
    if order.x >= order.y {
        if order.y >= order.z { second = vec3i(1, 0, 0); third = vec3i(1, 1, 0); }
        else if order.x >= order.z { second = vec3i(1, 0, 0); third = vec3i(1, 0, 1); }
        else { second = vec3i(0, 0, 1); third = vec3i(1, 0, 1); }
    } else {
        if order.z >= order.y { second = vec3i(0, 0, 1); third = vec3i(0, 1, 1); }
        else if order.z >= order.x { second = vec3i(0, 1, 0); third = vec3i(0, 1, 1); }
        else { second = vec3i(0, 1, 0); third = vec3i(1, 1, 0); }
    }
    let most = max(part.x, max(part.y, part.z));
    let least = min(part.x, min(part.y, part.z));
    let middle = part.x + part.y + part.z - most - least;
    return textureLoad(grid, corner, 0) * (1.0 - most)
        + textureLoad(grid, corner + second, 0) * (most - middle)
        + textureLoad(grid, corner + third, 0) * (middle - least)
        + textureLoad(grid, corner + vec3i(1), 0) * least;
}

// Noise without clumps (Jimenez), shifted per channel so that the three
// don't move together.
fn noise(at: vec2f) -> vec3f {
    let shifted = vec3f(at.x, at.x + 47.0, at.x + 113.0) * 0.06711056
        + vec3f(at.y, at.y + 17.0, at.y + 71.0) * 0.00583715;
    return fract(52.9829189 * fract(shifted)) - 0.5;
}

// The screen's light as the values it is sent.
fn encoded(light: vec3f, at: vec2f) -> vec3f {
    if look.extended > 0.0 {
        return light * look.extended;
    }
    let last = f32(textureDimensions(curve).x - 1u);
    let place = sqrt(clamp(light, vec3f(0.0), vec3f(1.0))) * last;
    let low = min(floor(place), vec3f(last - 1.0));
    let part = place - low;
    let i = vec3i(low);
    var value = vec3f(
        mix(textureLoad(curve, vec2i(i.x, 0), 0).r, textureLoad(curve, vec2i(i.x + 1, 0), 0).r, part.x),
        mix(textureLoad(curve, vec2i(i.y, 0), 0).g, textureLoad(curve, vec2i(i.y + 1, 0), 0).g, part.y),
        mix(textureLoad(curve, vec2i(i.z, 0), 0).b, textureLoad(curve, vec2i(i.z + 1, 0), 0).b, part.z),
    );
    if look.cube == 1u {
        value = between(cube, value).rgb;
    }
    return value + noise(at) * look.step;
}

fn outside(light: vec3f) -> bool {
    // Rounding on the way lands a hair past the edge; that isn't outside.
    return any(light < vec3f(-0.002)) || any(light > vec3f(look.room + 0.002));
}

// By how much light is less on a screen that ends before the picture's
// brightest: from half of what the screen has on. In color.rs, `roll_off`
// does the same for files, which end at white.
fn rolled_off(light: vec3f) -> f32 {
    let most = max(light.r, max(light.g, light.b)) / look.room;
    let peak = look.peak / look.room;
    if peak <= 1.0 || most <= 0.5 { return 1.0; }
    let over = most * 2.0 - 1.0;
    let last = peak * 2.0 - 1.0;
    return (0.5 + 0.5 * over * (1.0 + over / (last * last)) / (1.0 + over)) / most;
}

// Where a pixel of the screen is among the tile's.
fn in_tile(in: Corner) -> vec2f {
    return in.at.x * in.turn.xy + in.at.y * in.turn.zw + in.offset;
}

@fragment
fn tile_pixel(in: Corner) -> @location(0) vec4f {
    let at = in_tile(in);
    return shown(filtered(at, in.bounds, in.reach), at, in);
}

@fragment
fn tile_of_strips(in: Corner) -> @location(0) vec4f {
    let at = in_tile(in);
    return shown(joined(at, in), at, in);
}

fn shown(light_there: vec4f, at: vec2f, in: Corner) -> vec4f {
    var pixel = light_there;
    if look.weight > 0.0 {
        pixel = vec4f(gained(pixel, at * in.within.xy + in.within.zw), pixel.a);
    }
    let square = (u32(in.at.x) / 12u + u32(in.at.y) / 12u) & 1u;
    let behind = select(look.behind, look.squares, square == 1u);
    var color = pixel.rgb + behind * (1.0 - clamp(pixel.a, 0.0, 1.0));
    color *= rolled_off(look.to_screen * color);

    var light = look.to_screen * color;
    var lost = false;
    if look.proof == 1u {
        let proof = look.to_proof * color;
        lost = outside(proof);
        light = look.proof_to_screen * clamp(proof, vec3f(0.0), vec3f(1.0));
    } else if look.proof == 2u {
        let wide = clamp(look.to_proof * color, vec3f(0.0), vec3f(1.0));
        let value = pow(wide, vec3f(1.0 / 1.8));
        let printed = between(proof_cube, value);
        // Less than this is how far a profile's two directions are apart.
        lost = printed.a > 5.0;
        light = look.proof_to_screen * pow(printed.rgb, vec3f(1.8));
    } else {
        lost = outside(look.to_gamut * color);
    }
    if look.warn == 1u && lost {
        // Stripes, as any one colour could be the picture's own.
        let stripe = fract((in.at.x + in.at.y) / 12.0) < 0.5;
        light = look.ui_to_screen * select(vec3f(0.02), vec3f(0.9, 0.05, 0.6), stripe);
    }
    return vec4f(encoded(light, in.at.xy), 1.0);
}

@vertex
fn whole_corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

fn srgb_light(value: vec3f) -> vec3f {
    return select(pow((value + 0.055) / 1.055, vec3f(2.4)), value / 12.92, value <= vec3f(0.04045));
}

// The buttons and panels, drawn in sRGB, in the screen's own terms.
@fragment
fn ui_pixel(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let pixel = textureLoad(pixels, vec2i(at.xy), 0);
    if pixel.a <= 0.0 {
        discard;
    }
    let light = look.ui_to_screen * srgb_light(min(pixel.rgb / pixel.a, vec3f(1.0)));
    return vec4f(encoded(light, at.xy) * pixel.a, pixel.a);
}
