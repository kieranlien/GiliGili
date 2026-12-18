struct Conversion {
    red: vec4f,
    green: vec4f,
    blue: vec4f,
    options: vec4f,
}

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var tone: texture_3d<f32>;
@group(0) @binding(3) var linear: sampler;
@group(0) @binding(4) var<uniform> conversion: Conversion;

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
    let pos = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return vec4f(pos[index], 0, 1);
}

@fragment
fn fragment(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let opts = conversion.options;
    let edge = f32(textureDimensions(tone).x);
    if opts.z == 0.0 {
        let rgb = textureLoad(luma, vec2i(pos.xy), 0).rgb;
        return textureSampleLevel(tone, linear, (rgb * (edge - 1.0) + 0.5) / edge, 0.0);
    }
    var uv = pos.xy / opts.zw;
    if opts.z < 0.0 {
        uv.x += 1.0;
    }
    let y = textureSample(luma, linear, uv).r;
    let cbcr = textureSample(chroma, linear, uv - opts.xy).rg;
    let signal = vec4f(y, cbcr, 1.0);
    let rgb = vec3f(dot(conversion.red, signal), dot(conversion.green, signal), dot(conversion.blue, signal));
    if edge > 1.0 {
        return textureSampleLevel(tone, linear, (saturate(rgb) * (edge - 1.0) + 0.5) / edge, 0.0);
    }
    return vec4f(saturate(rgb), 1.0);
}
