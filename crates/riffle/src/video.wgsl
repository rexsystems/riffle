struct Params {
    // Rows of the YUV to RGB matrix, offset in w.
    r: vec4<f32>,
    g: vec4<f32>,
    b: vec4<f32>,
    // Half size of the picture in clip space; x: planar chroma, y: dimming.
    size: vec2<f32>,
    mode: vec2<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var luma: texture_2d<f32>;
@group(0) @binding(2) var chroma_u: texture_2d<f32>;
@group(0) @binding(3) var chroma_v: texture_2d<f32>;
@group(0) @binding(4) var smooth_sampler: sampler;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) i: u32) -> Vertex {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    var out: Vertex;
    out.uv = vec2<f32>(corner.x, 1.0 - corner.y);
    out.position = vec4<f32>((corner * 2.0 - 1.0) * params.size, 0.0, 1.0);
    return out;
}

@fragment
fn fragment(in: Vertex) -> @location(0) vec4<f32> {
    let y = textureSample(luma, smooth_sampler, in.uv).r;
    let a = textureSample(chroma_u, smooth_sampler, in.uv);
    let b = textureSample(chroma_v, smooth_sampler, in.uv).r;
    // NV12 has U and V side by side, planar formats have a plane for each.
    let uv = select(a.rg, vec2<f32>(a.r, b), params.mode.x > 0.5);
    let yuv = vec4<f32>(y, uv, 1.0);
    let rgb = vec3<f32>(dot(params.r, yuv), dot(params.g, yuv), dot(params.b, yuv));
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * params.mode.y, 1.0);
}
