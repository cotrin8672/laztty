@group(0) @binding(0) var ink: texture_2d<f32>;

struct Card {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) bounds: vec4<f32>,
    @location(1) @interpolate(flat) content: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) base: vec4<f32>,
    @location(4) @interpolate(flat) radius: f32,
    @location(5) @interpolate(flat) glow: vec4<f32>,
    @location(6) @interpolate(flat) opacity: f32,
}

@vertex
fn quad(
    @builtin(vertex_index) index: u32,
    @location(0) clip: vec4<f32>,
    @location(1) bounds: vec4<f32>,
    @location(2) content: vec4<f32>,
    @location(3) fill: vec4<f32>,
    @location(4) base: vec4<f32>,
    @location(5) radius: f32,
    @location(6) glow: vec4<f32>,
    @location(7) opacity: f32,
) -> Card {
    let corner = vec2(f32(index % 2u), f32(index / 2u));
    let position = mix(clip.xy, clip.zw, corner);
    return Card(vec4(position, 0.0, 1.0), bounds, content, fill, base, radius, glow, opacity);
}

fn edge_distance(card: Card) -> f32 {
    let radius = card.radius;
    let center = (card.bounds.xy + card.bounds.zw) * 0.5;
    let half_size = (card.bounds.zw - card.bounds.xy) * 0.5;
    let offset = abs(card.position.xy - center) - half_size + radius;
    return length(max(offset, vec2(0.0))) + min(max(offset.x, offset.y), 0.0) - radius;
}

fn coverage(distance: f32) -> f32 {
    return 1.0 - smoothstep(-0.5, 0.5, distance);
}

fn content_at(card: Card) -> vec4<f32> {
    if any(card.position.xy < card.content.xy) || any(card.position.xy >= card.content.zw) {
        return vec4(0.0);
    }
    return textureLoad(ink, vec2<i32>(card.position.xy), 0);
}

fn card_fill(card: Card, distance: f32) -> vec4<f32> {
    if card.glow.w == 0.0 {
        return card.fill;
    }
    let depth_dip = -distance / card.glow.w;
    if depth_dip >= 1.65 {
        return card.fill;
    }
    let height = card.bounds.w - card.bounds.y;
    let down = (card.position.y - card.bounds.y) / height;
    let upper = 1.0 - smoothstep(0.0, 0.2, down);
    let contour = 1.0 - smoothstep(0.75, 1.65, depth_dip);
    let strength = mix(0.17, 0.29, upper) * contour;
    return vec4(mix(card.fill.rgb, card.glow.rgb * card.fill.a, strength), card.fill.a);
}

@fragment
fn backdrop(card: Card) -> @location(0) vec4<f32> {
    let distance = edge_distance(card);
    return mix(card.base, card_fill(card, distance), coverage(distance) * card.opacity);
}

@fragment
fn foreground(card: Card) -> @location(0) vec4<f32> {
    return content_at(card) * (coverage(edge_distance(card)) * card.opacity);
}

@fragment
fn composite(card: Card) -> @location(0) vec4<f32> {
    let content = content_at(card);
    let distance = edge_distance(card);
    let surface = content + card_fill(card, distance) * (1.0 - content.a);
    return mix(card.base, surface, coverage(distance) * card.opacity);
}
