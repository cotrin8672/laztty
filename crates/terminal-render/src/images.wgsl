@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var nearest: sampler;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vertex: u32,
    @location(0) dest: vec4f,
    @location(1) uv: vec4f,
) -> Vertex {
    let corner = vec2f(f32(vertex & 1u), f32(vertex >> 1u));
    return Vertex(vec4f(mix(dest.xy, dest.zw, corner), 0.0, 1.0), mix(uv.xy, uv.zw, corner));
}

@fragment
fn fs_main(vertex: Vertex) -> @location(0) vec4f {
    let color = textureSample(image, nearest, vertex.uv);
    return vec4f(color.rgb * color.a, color.a);
}
