// Antialiased chrome primitives: filled or outlined rounded boxes and round-capped
// segments. The box distance is the pane cards' rounded-rectangle field.

struct Shape {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) geometry: vec4<f32>,
    @location(1) @interpolate(flat) fill: vec4<f32>,
    @location(2) @interpolate(flat) params: vec4<f32>,
}

@vertex
fn quad(
    @builtin(vertex_index) index: u32,
    @location(0) clip: vec4<f32>,
    @location(1) geometry: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) params: vec4<f32>,
) -> Shape {
    let corner = vec2(f32(index % 2u), f32(index / 2u));
    let position = mix(clip.xy, clip.zw, corner);
    return Shape(vec4(position, 0.0, 1.0), geometry, fill, params);
}

fn box_distance(p: vec2<f32>, bounds: vec4<f32>, radius: f32) -> f32 {
    let center = (bounds.xy + bounds.zw) * 0.5;
    let half_size = (bounds.zw - bounds.xy) * 0.5;
    let offset = abs(p - center) - half_size + radius;
    return length(max(offset, vec2(0.0))) + min(max(offset.x, offset.y), 0.0) - radius;
}

fn segment_distance(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let t = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(pa - ba * t);
}

// params: kind (0 box, 1 segment), corner radius, stroke width (0 fills a box).
@fragment
fn shape(s: Shape) -> @location(0) vec4<f32> {
    let p = s.position.xy;
    let stroke = s.params.z;
    var distance: f32;
    if s.params.x < 0.5 {
        distance = box_distance(p, s.geometry, s.params.y);
        if stroke > 0.0 {
            distance = abs(distance + stroke * 0.5) - stroke * 0.5;
        }
    } else {
        distance = segment_distance(p, s.geometry.xy, s.geometry.zw) - stroke * 0.5;
    }
    return s.fill * (1.0 - smoothstep(-0.5, 0.5, distance));
}

@fragment
fn solid(s: Shape) -> @location(0) vec4<f32> {
    return s.fill;
}
