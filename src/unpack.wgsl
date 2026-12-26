// From a file's own numbers to light.

struct How {
    // Samples from one pixel to the next.
    channels: i32,
    // Where green and blue are, which for greys is where the only one is.
    green: i32,
    blue: i32,
    // 1: the bytes of a sample are the other way round.
    swapped: u32,
    // How many values a sample can have, 256 to a row.
    rows: i32,
}

// What a tile is made from: as many pixels to a side for each of its own as 2
// to the power of `halvings`, up to the last one there is.
struct Tile {
    last: vec2i,
    halvings: i32,
}

// The light of each value, for red, then for green, then for blue.
@group(0) @binding(0) var light: texture_2d<f32>;
@group(0) @binding(1) var<uniform> how: How;
@group(1) @binding(0) var samples: texture_2d<u32>;
@group(1) @binding(1) var<uniform> tile: Tile;

@vertex
fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

fn light_of(at: vec2i, channel: i32) -> f32 {
    var value = textureLoad(samples, at, 0).r;
    if how.swapped == 1u { value = (value >> 8u) | ((value & 255u) << 8u); }
    let row = i32(value >> 8u) + channel * how.rows;
    return textureLoad(light, vec2i(i32(value & 255u), row), 0).r;
}

fn pixel(at: vec2i) -> vec3f {
    let first = vec2i(at.x * how.channels, at.y);
    return vec3f(
        light_of(first, 0),
        light_of(first + vec2i(how.green, 0), 1),
        light_of(first + vec2i(how.blue, 0), 2),
    );
}

@fragment
fn unpacked(@builtin(position) at: vec4f) -> @location(0) vec4f {
    return vec4f(pixel(vec2i(at.xy)), 1.0);
}

// The average of those a pixel of a smaller copy stands for. One that is
// missing at the end of a row or column has the last one in its place, which
// at each halving is the last of what that made.
@fragment
fn halved(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let side = 1 << u32(tile.halvings);
    var sum = vec3f(0.0);
    for (var y = 0; y < side; y += 1) {
        for (var x = 0; x < side; x += 1) {
            var place = vec2i(at.xy);
            for (var i = tile.halvings - 1; i >= 0; i -= 1) {
                let half = (vec2i(x, y) >> vec2u(u32(i))) & vec2i(1);
                place = min(place * 2 + half, tile.last >> vec2u(u32(i)));
            }
            sum += pixel(place);
        }
    }
    return vec4f(sum / f32(side * side), 1.0);
}
