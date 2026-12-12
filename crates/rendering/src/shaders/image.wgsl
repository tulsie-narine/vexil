struct ImageUniforms {
    center_size: vec4<f32>,
    rotation_opacity_radius: vec4<f32>,
    flips: vec4<f32>,
    border: vec4<f32>,
    border_start: vec4<f32>,
    border_end: vec4<f32>,
    content: vec4<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: ImageUniforms;
@group(0) @binding(1) var image_texture: texture_2d<f32>;
@group(0) @binding(2) var image_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(positions[index], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let offset = position.xy - uniforms.center_size.xy;
    let cosine = uniforms.rotation_opacity_radius.x;
    let sine = uniforms.rotation_opacity_radius.y;
    let local = vec2<f32>(
        cosine * offset.x + sine * offset.y,
        -sine * offset.x + cosine * offset.y,
    );
    let uv = local / uniforms.center_size.zw + vec2<f32>(0.5);
    let flipped_uv = select(uv, vec2<f32>(1.0) - uv, uniforms.flips.xy > vec2<f32>(0.5));
    let scale = select(vec2<f32>(1.0), uniforms.flips.zw, uniforms.flips.zw > vec2<f32>(0.0));
    let span = scale / max(uniforms.content.x, 1.0);
    let room = (vec2<f32>(1.0) - span) * 0.5;
    let sample_uv = (flipped_uv - vec2<f32>(0.5)) * span + vec2<f32>(0.5) + room * uniforms.content.yz;
    let color = textureSample(image_texture, image_sampler, sample_uv);
    let radius = uniforms.rotation_opacity_radius.w;
    let q = abs(local) - uniforms.center_size.zw * 0.5 + vec2<f32>(radius);
    let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let feather = max(fwidth(distance), 0.0001);
    let coverage = 1.0 - smoothstep(-feather, 0.0, distance);
    let inside = all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0));
    var shaded = select(vec4<f32>(0.0), color, inside);
    let border_width = uniforms.border.x;
    if (border_width > 0.0) {
        let along = clamp(dot(local / uniforms.center_size.zw, vec2<f32>(0.70710677)) + 0.5, 0.0, 1.0);
        let end = select(uniforms.border_start, uniforms.border_end, uniforms.border.y > 0.5);
        let ring = mix(uniforms.border_start, end, along);
        let band = smoothstep(-feather, 0.0, distance + border_width);
        shaded = mix(shaded, ring, band);
    }
    return shaded * coverage * uniforms.rotation_opacity_radius.z;
}
