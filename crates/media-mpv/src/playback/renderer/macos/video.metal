#include <metal_stdlib>
using namespace metal;

uint2 source_pixel(uint2 p, uint2 size, uint2 transform) {
    if (transform.y) p.x = size.x - 1 - p.x;
    switch (transform.x) {
        case 1: return uint2(p.y, size.x - 1 - p.x);
        case 2: return size - 1 - p;
        case 3: return uint2(size.y - 1 - p.y, p.x);
        default: return p;
    }
}

kernel void transform_plane(texture2d<float, access::read> input [[texture(0)]],
                            texture2d<float, access::write> output [[texture(1)]],
                            constant uint2 &transform [[buffer(0)]],
                            uint2 p [[thread_position_in_grid]]) {
    uint2 size(output.get_width(), output.get_height());
    output.write(input.read(source_pixel(p, size, transform)), p);
}

constexpr sampler linear_filter(coord::normalized, address::clamp_to_edge, filter::linear);

float3 pq_decode(float3 pq) {
    float3 v = pow(saturate(pq), 32.0f/2523.0f);
    return pow(max(v-0.8359375f,0.0f)/(18.8515625f-18.6875f*v),16384.0f/2610.0f);
}

float3 pq_encode(float3 linear) {
    float3 v = pow(saturate(linear), 2610.0f/16384.0f);
    return pow((0.8359375f+18.8515625f*v)/(1.0f+18.6875f*v), 2523.0f/32.0f);
}

float3 output_yuv(float3 linear, bool sdr) {
    if (!sdr) {
        float3 rgb = pq_encode(linear);
        float y = dot(rgb, float3(0.2627,0.6780,0.0593));
        return float3(y, (rgb.br-y)/float2(1.8814,1.4746));
    }
    float3 rgb = linear * (10000.0f/203.0f);
    rgb = float3x3(float3(1.6605,-0.1246,-0.0182), float3(-0.5876,1.1329,-0.1006), float3(-0.0728,-0.0083,1.1187)) * rgb;
    float peak = max(max(rgb.r, rgb.g), rgb.b);
    if (peak > 0.75f) rgb *= (1.0f-0.25f/(1.0f+4.0f*(peak-0.75f)))/peak;
    rgb = pow(saturate(rgb), 1.0f/2.4f);
    float y = dot(rgb,float3(0.2126,0.7152,0.0722));
    return float3(y, (rgb.br-y)/float2(1.8556,1.5748));
}

void write_p010(texture2d<float, access::write> out_y, texture2d<float, access::write> out_uv,
                uint2 p, float3 yuv, bool full) {
    float3 codes = full ? yuv * 1023 : yuv * float3(876,896,896);
    codes += float3(full ? 0 : 64,512,512);
    codes = round(clamp(codes, 0.0f, 1023.0f)) * (64.0f/65535.0f);
    out_y.write(float4(codes.x),p);
    if ((p.x | p.y) % 2 == 0)
        out_uv.write(float4(codes.yz,0,0),p/2);
}

kernel void tone_map(texture2d<float> luma [[texture(0)]],
                     texture2d<float> chroma [[texture(1)]],
                     texture2d<float, access::write> out_uv [[texture(2)]],
                     texture2d<float, access::write> out_y [[texture(3)]],
                     constant uint2 &transform [[buffer(0)]],
                     constant float4 *matrix [[buffer(1)]],
                     constant float4 &params [[buffer(2)]],
                     uint2 p [[thread_position_in_grid]]) {
    uint2 size(out_y.get_width(), out_y.get_height());
    uint2 q = source_pixel(p, size, transform);
    float2 uv = (float2(q) + 0.5 - params.xy) / float2(luma.get_width(), luma.get_height());
    float4 yuv = float4(luma.read(q).r, chroma.sample(linear_filter, uv).rg, 1);
    float3 pq = saturate(float3(dot(matrix[0],yuv),dot(matrix[1],yuv),dot(matrix[2],yuv)));
    write_p010(out_y, out_uv, p, output_yuv(pq_decode(pq), true), params.z != 0);
}

struct Segment {
    float order, coeffs[22];
};

struct Curve {
    float count, pivots[9];
    Segment segments[8];
};

struct DolbyVision {
    packed_float3 offset, nonlinear[3], linear[3];
    Curve curves[3];
};

float3 reshape(float3 signal, constant Curve *curves) {
    for (int c = 0; c < 3; ++c) {
        constant Curve &curve = curves[c];
        if (curve.count > 0)
            signal[c] = clamp(signal[c], curve.pivots[0], curve.pivots[int(curve.count)-1]);
    }
    float3 mapped = signal;
    for (int c = 0; c < 3; ++c) {
        constant Curve &curve = curves[c];
        if (curve.count == 0) continue;
        float s = signal[c];
        int i = 0;
        while (i+2 < int(curve.count) && s >= curve.pivots[i+1]) ++i;
        constant Segment &segment = curve.segments[i];
        constant float *k = segment.coeffs;
        if (segment.order == 0) {
            mapped[c] = (k[2]*s+k[1])*s+k[0];
        } else {
            float4 cross_terms = float4(signal.xxy * signal.yzz, signal.x * signal.y * signal.z);
            float3 basis = signal;
            float4 products = cross_terms;
            mapped[c] = k[0];
            for (int j = 0; j < int(segment.order); ++j) {
                constant float *w = k+1+7*j;
                mapped[c] += dot(basis, float3(w[0],w[1],w[2])) + dot(products, float4(w[3],w[4],w[5],w[6]));
                basis *= signal;
                products *= cross_terms;
            }
        }
    }
    return saturate(mapped);
}

float3 apply_matrix(constant packed_float3 *rows, float3 value) {
    return float3(dot(float3(rows[0]),value), dot(float3(rows[1]),value), dot(float3(rows[2]),value));
}

kernel void dolby_vision(texture2d<float> luma [[texture(0)]],
                         texture2d<float> chroma [[texture(1)]],
                         texture2d<float, access::write> out_uv [[texture(2)]],
                         texture2d<float, access::write> out_y [[texture(3)]],
                         constant uint2 &transform [[buffer(0)]],
                         constant DolbyVision &dv [[buffer(1)]],
                         constant float4 &params [[buffer(2)]],
                         uint2 p [[thread_position_in_grid]]) {
    uint2 q = source_pixel(p, uint2(out_y.get_width(), out_y.get_height()), transform);
    float2 uv = (float2(q) + 0.5 - params.xy) / float2(luma.get_width(), luma.get_height());
    float3 signal = float3(luma.read(q).r, chroma.sample(linear_filter, uv).rg) * (65535.0f/65536.0f);
    float3 mapped = reshape(signal, dv.curves) - float3(dv.offset);
    float3 pq = apply_matrix(dv.nonlinear, mapped);
    float3 lms = apply_matrix(dv.linear, pq_decode(pq));
    float3 rgb = float3x3(float3(3.06441879,-0.65612108,0.01736321),
                           float3(-2.16597676,1.78554118,-0.04725154),
                           float3(0.10155818,-0.12943749,1.03004253)) * lms;
    write_p010(out_y, out_uv, p, output_yuv(rgb, params.w != 0), params.z != 0);
}

struct Regression {
    float3 sum;
    float3 squares;
    float2 products;

    void add(float3 signal) {
        sum += signal;
        squares += signal * signal;
        products += signal.x * signal.yz;
    }

    float2 predict(float y, float count, thread float2 &correlation) const {
        float3 mean = sum / count;
        float3 variance = max(squares - sum * mean, 0.0);
        float2 covariance = products - sum.x * mean.yz;
        correlation = saturate(abs(covariance) / max(sqrt(variance.x * variance.yz), 1e-6));
        return saturate(mean.yz + (y - mean.x) * covariance / max(variance.x, 1e-6));
    }
};

float2 chroma_from_luma(texture2d<float> luma, texture2d<float> chroma, uint2 p, float2 offset, float y) {
    float2 pos = (float2(p) + 0.5 - offset) * 0.5 - 0.5;
    float2 phase = fract(pos);
    int2 end = int2(chroma.get_width(), chroma.get_height()) - 1;
    float2 inv = 1.0 / float2(luma.get_width(), luma.get_height());
    float2 lower = 1.0, upper = 0.0, weighted = 0.0;
    float weight = 0.0, low = 1.0, high = 0.0;
    Regression cross = {}, horizontal = {}, vertical = {};
    for (int j = -1; j <= 2; ++j) {
        for (int i = -1; i <= 2; ++i) {
            int2 delta(i, j);
            int2 q = clamp(int2(floor(pos)) + delta, int2(0), end);
            float2 uv = chroma.read(uint2(q)).rg;
            float d = min(length(float2(delta) - phase), 2.0);
            float w = d < 1.0 ? 1.0 + d*d*(1.25*d - 2.25)
                              : 3.0 + d*(-6.0 + d*(3.75 - 0.75*d));
            weighted += uv * w;
            weight += w;
            bool center_x = i == 0 || i == 1;
            bool center_y = j == 0 || j == 1;
            if (center_x && center_y) {
                lower = min(lower, uv);
                upper = max(upper, uv);
            }
            if (!center_x && !center_y) continue;
            float lum = luma.sample(linear_filter, (float2(q) * 2.0 + 1.0 + offset) * inv).r;
            low = min(low, lum);
            high = max(high, lum);
            float3 signal(lum, uv);
            cross.add(signal);
            if (center_x) vertical.add(signal);
            if (center_y) horizontal.add(signal);
        }
    }
    float2 spatial = weighted / weight;
    spatial = saturate(mix(spatial, clamp(spatial, lower, upper), 0.8));
    float2 corr, unused;
    float2 prediction = cross.predict(y, 12.0, corr);
    float2 axes = (horizontal.predict(y, 8.0, unused) + vertical.predict(y, 8.0, unused)) * 0.5;
    float distance = max(low - y, y - high) / max(high - low, 1e-6);
    return mix(spatial, mix(prediction, axes, 0.5), 0.8 * corr * corr * corr * corr * saturate(2.0 - distance * 0.25));
}

kernel void convert_yuv(texture2d<float> luma [[texture(0)]],
                        texture2d<float> chroma [[texture(1)]],
                        texture2d<float, access::write> out_uv [[texture(2)]],
                        texture2d<half, access::write> output [[texture(3)]],
                        constant float4 *matrix [[buffer(0)]],
                        constant float4 &params [[buffer(1)]],
                        uint2 p [[thread_position_in_grid]]) {
    float y = luma.read(p).r;
    float2 uv = chroma_from_luma(luma, chroma, p, params.xy, y);
    uint2 dst = p;
    if (params.z != 0) dst.x = luma.get_width() - 1 - p.x;
    out_uv.write(float4(uv, 0.0, 1.0), dst);
    float4 signal(y, uv, 1.0);
    output.write(half4(dot(signal, matrix[0]), dot(signal, matrix[1]), dot(signal, matrix[2]), 1.0), p);
}

kernel void convolve(texture2d<half, access::read> input [[texture(0)]],
                     texture2d<half, access::write> output [[texture(1)]],
                     constant half4 *weights [[buffer(0)]],
                     constant float &first [[buffer(1)]],
                     uint2 p [[thread_position_in_grid]]) {
    int2 end = int2(input.get_width(), input.get_height()) - 1;
    half4 sum = weights[first != 0 ? 36 : 72];
    for (int i = 0; i < 9; ++i) {
        int2 pos = clamp(int2(p) + int2(i / 3, i % 3) - 1, int2(0), end);
        half4 x = input.read(uint2(pos));
        constant half4 *w = weights + 4 * i;
        sum += half4x4(w[0], w[1], w[2], w[3]) * (first != 0 ? x : max(x, 0.0h));
        if (first == 0) {
            sum += half4x4(w[36], w[37], w[38], w[39]) * max(-x, 0.0h);
        }
    }
    output.write(sum, p);
}

void write_block(texture2d<float> luma, texture2d<float, access::write> out_y,
                 float2 params, float4 residual, uint2 p) {
    uint2 size(luma.get_width(), luma.get_height());
    float2 inv = 1.0 / float2(size);
    uint2 dst = p;
    if (params.y != 0) dst.x = size.x - 1 - p.x;
    for (uint i = 0; i < 4; ++i) {
        uint2 offset(i & 1, i >> 1);
        float2 uv = (float2(p * 2 + offset) + 0.5) * (0.5 * inv);
        float y = luma.sample(linear_filter, uv).r + residual[i] / params.x;
        if (params.y != 0) offset.x ^= 1;
        out_y.write(float4(saturate(y)), dst * 2 + offset);
    }
}

kernel void project(texture2d<float> luma [[texture(0)]],
                    texture2d<float, access::write> out_y [[texture(1)]],
                    array<texture2d<half, access::read>, 7> layers [[texture(2)]],
                    constant float2 &params [[buffer(0)]],
                    constant half4 *weights [[buffer(1)]],
                    uint2 p [[thread_position_in_grid]]) {
    half4 sum = weights[56];
    for (int i = 0; i < 7; ++i) {
        half4 x = layers[i].read(p);
        constant half4 *w = weights + 8 * i;
        sum += half4x4(w[0], w[1], w[2], w[3]) * max(x, 0.0h);
        sum += half4x4(w[4], w[5], w[6], w[7]) * max(-x, 0.0h);
    }
    write_block(luma, out_y, params, float4(sum), p);
}

kernel void upscale(texture2d<float> luma [[texture(0)]],
                    texture2d<float, access::write> out_y [[texture(1)]],
                    texture2d<half, access::read> residual [[texture(2)]],
                    constant float2 &params [[buffer(0)]],
                    uint2 p [[thread_position_in_grid]]) {
    write_block(luma, out_y, params, float4(residual.read(p)), p);
}

float4 cubic_weights(float t) {
    float t2 = t * t, t3 = t2 * t;
    return float4(-0.5*t + t2 - 0.5*t3, 1.0 - 2.5*t2 + 1.5*t3,
                  0.5*t + 2.0*t2 - 1.5*t3, -0.5*t2 + 0.5*t3);
}

kernel void spatial(texture2d<float> luma [[texture(0)]],
                    texture2d<float> chroma [[texture(1)]],
                    texture2d<float, access::write> out_uv [[texture(2)]],
                    texture2d<float, access::write> out_y [[texture(3)]],
                    constant float4 &params [[buffer(0)]],
                    uint2 p [[thread_position_in_grid]]) {
    uint2 size(out_y.get_width(), out_y.get_height());
    int2 source(luma.get_width(), luma.get_height());
    float2 pos = (float2(p) + 0.5) * float2(source) / float2(size) - 0.5;
    int2 base = int2(floor(pos));
    float4 wx = cubic_weights(fract(pos.x)), wy = cubic_weights(fract(pos.y));
    float2 step = 1.0 / float2(source);
    float2 start = float2(base) * step;
    float4 a = luma.gather(linear_filter, start);
    float4 b = luma.gather(linear_filter, start + float2(2.0 * step.x, 0.0));
    float4 c = luma.gather(linear_filter, start + float2(0.0, 2.0 * step.y));
    float4 d = luma.gather(linear_filter, start + 2.0 * step);
    float4 rows(dot(wx, float4(a.wz, b.wz)), dot(wx, float4(a.xy, b.xy)),
                dot(wx, float4(c.wz, d.wz)), dot(wx, float4(c.xy, d.xy)));
    float y = dot(wy, rows);
    float lo = min(min(a.y, b.x), min(c.z, d.w));
    float hi = max(max(a.y, b.x), max(c.z, d.w));
    uint2 dst = p;
    if (params.z != 0) dst.x = size.x - 1 - p.x;
    out_y.write(float4(clamp(y,lo,hi)),dst);
    if ((p.x | p.y) % 2 == 0) {
        float2 uv = (float2(p) + 1.0) / float2(size) - params.xy / float2(source);
        out_uv.write(chroma.sample(linear_filter,uv),dst / 2);
    }
}

kernel void restore_color(texture2d<float> luma [[texture(0)]],
                          texture2d<float> chroma [[texture(1)]],
                          texture2d<float> enhanced [[texture(2)]],
                          texture2d<float, access::write> out_uv [[texture(3)]],
                          texture2d<float, access::write> out_y [[texture(4)]],
                          constant float4 &params [[buffer(0)]],
                          uint2 p [[thread_position_in_grid]]) {
    uint2 size(out_y.get_width(), out_y.get_height());
    float2 source(luma.get_width(), luma.get_height());
    float2 uv = (float2(p) + 0.5) / float2(size);
    float4 local = luma.gather(linear_filter, uv);
    float lo = min(min(local.x,local.y), min(local.z,local.w));
    float hi = max(max(local.x,local.y), max(local.z,local.w));
    uint2 dst = p;
    if (params.z != 0) dst.x = size.x - 1 - p.x;
    float y = enhanced.read(p).r;
    if (size.x == luma.get_width() * 2) {
        float2 center = (float2(p / 2) + 0.5) / source;
        y += 0.75 * (luma.read(p / 2).r - enhanced.sample(linear_filter, center).r);
    }
    out_y.write(float4(clamp(y, lo, hi)), dst);
    if ((p.x | p.y) % 2 == 0) {
        float2 pos = (float2(p) + 1.0) / float2(size) - params.xy / source;
        out_uv.write(chroma.sample(linear_filter,pos),dst / 2);
    }
}

kernel void luma_features(texture2d<float> luma [[texture(0)]],
                          texture2d<half, access::write> output [[texture(1)]],
                          constant half4 *weights [[buffer(0)]],
                          constant uint &quality [[buffer(1)]],
                          uint2 p [[thread_position_in_grid]]) {
    int2 end = int2(luma.get_width(), luma.get_height()) - 1;
    int n = quality ? 3 : 5;
    half4 result = weights[0];
    for (int i = 0; i < n*n; ++i) {
        int2 offset = quality ? int2(i%n,i/n) : int2(i/n,i%n);
        uint2 q = uint2(clamp(int2(p) + offset - n/2, int2(0), end));
        result += weights[i+1] * half(luma.read(q).r);
    }
    output.write(result,p);
}

kernel void luma_layer(array<texture2d<half, access::read>,4> input [[texture(0)]],
                       array<texture2d<half, access::read>,4> features [[texture(4)]],
                       texture2d<half, access::write> output [[texture(8)]],
                       constant half4 *weights [[buffer(0)]],
                       constant uint3 &params [[buffer(1)]],
                       uint2 p [[thread_position_in_grid]]) {
    int2 end = int2(output.get_width(), output.get_height()) - 1;
    bool art = params.x != 0;
    uint layer = params.y;
    bool residual = !art && layer == 5;
    uint count = art ? 36 : residual ? 2 : 18;
    half4 sum = weights[0];
    for (uint i = 0; i < count; ++i) {
        uint channel = art ? i / 9 : i % 2;
        uint k = art ? i % 9 : i / 2;
        int2 offset = art ? int2(k%3,k/3) : int2(k/3,k%3);
        uint2 q = residual ? p : uint2(clamp(int2(p) + offset - 1, int2(0), end));
        half4 x = input[channel].read(q);
        if (art && layer == 6) x += features[channel].read(q);
        constant half4 *w = weights + 1 + i * 4;
        sum += half4x4(w[0], w[1], w[2], w[3]) * x;
    }
    if (residual) sum += features[params.z].read(p);
    if (art && layer <= 4) sum = max(sum, 0.0h);
    if (!art && layer < 6) sum = max(sum, 0.0h) + weights[1 + count*4] * min(sum, 0.0h);
    output.write(sum,p);
}

kernel void luma_output(texture2d<float> luma [[texture(0)]],
                        texture2d<float> chroma [[texture(1)]],
                        texture2d<half, access::read> input [[texture(2)]],
                        texture2d<float, access::write> out_y [[texture(3)]],
                        texture2d<float, access::write> out_uv [[texture(4)]],
                        constant float4 &params [[buffer(0)]],
                        uint2 p [[thread_position_in_grid]]) {
    float2 uv = chroma_from_luma(luma, chroma, p, params.xy, luma.read(p).r);
    uint2 dst = p;
    if (params.z) dst.x = luma.get_width()-1-p.x;
    out_uv.write(float4(uv,0,1),dst);
    float4 y = float4(input.read(p));
    for (uint i = 0; i < 4; i++) {
        uint2 offset(i & 1, i >> 1);
        if (!params.w) offset = offset.yx;
        if (params.z) offset.x ^= 1;
        out_y.write(float4(saturate(y[i])),dst*2+offset);
    }
}

kernel void easu(texture2d<float> luma [[texture(0)]],
                 texture2d<float> chroma [[texture(1)]],
                 texture2d<float, access::write> out_uv [[texture(2)]],
                 texture2d<float, access::write> out_y [[texture(3)]],
                 constant float4 &params [[buffer(0)]],
                 uint2 p [[thread_position_in_grid]]) {
    uint2 size(out_y.get_width(),out_y.get_height());
    int2 source(luma.get_width(),luma.get_height());
    float2 pos = (float2(p)+0.5)*float2(source)/float2(size)-0.5;
    float2 f = fract(pos);
    float samples[16];
    for (int i=0; i<16; i++) {
        int2 q = int2(floor(pos)) + int2(i%4,i/4)-1;
        samples[i] = luma.read(uint2(clamp(q,int2(0),source-1))).r;
    }
    float2 dir = 0;
    float strength = 0, low = 1, high = 0;
    for (int j=0; j<4; j++) {
        int i = 5+j%2+4*(j/2);
        float w = (j%2 ? f.x : 1-f.x)*(j/2 ? f.y : 1-f.y);
        float2 a(samples[i-1],samples[i-4]), b(samples[i+1],samples[i+4]);
        float2 span = max(abs(a-samples[i]),abs(b-samples[i]));
        dir += w*(b-a);
        float2 edge = saturate(abs(b-a)/max(span,1e-8f));
        strength += w*dot(edge,edge);
        low = min(low,samples[i]);
        high = max(high,samples[i]);
    }
    dir = dot(dir,dir)<1.0f/32768 ? float2(1,0) : normalize(dir);
    strength *= 0.25f*strength;
    float2 scale = mix(float2(1),float2(1/max(abs(dir.x),abs(dir.y)),0.5),strength);
    float lobe = 0.5f-0.29f*strength;
    float sum = 0, total = 0;
    for (int i=0; i<16; i++) {
        if ((i%4==0 || i%4==3) && (i<4 || i>=12)) continue;
        float2 delta = float2(i%4,i/4)-1-f;
        float2 v = scale*float2(dot(delta,dir),dot(delta,float2(-dir.y,dir.x)));
        float d = min(dot(v,v),1/lobe);
        float a = 0.4f*d-1, b = lobe*d-1;
        float weight = (1.5625f*a*a-0.5625f)*b*b;
        total += weight;
        sum += weight*samples[i];
    }
    uint2 dst = p;
    if (params.z) dst.x = size.x-1-p.x;
    out_y.write(float4(clamp(sum/total,low,high)),dst);
    if ((p.x|p.y)%2==0)
        out_uv.write(chroma.sample(linear_filter,(float2(p)+1)/float2(size)-params.xy/float2(source)),dst/2);
}

kernel void rcas(texture2d<float> input [[texture(0)]],
                 texture2d<float, access::write> output [[texture(1)]],
                 uint2 p [[thread_position_in_grid]]) {
    int2 end(input.get_width()-1,input.get_height()-1);
    float center = input.read(p).r;
    float low = 1, high = 0, sum = 0;
    for (int i=0; i<4; i++) {
        int2 step = i%2 ? int2(1,0) : int2(0,1);
        int2 q = clamp(int2(p)+(i<2 ? step : -step),int2(0),end);
        float y = input.read(uint2(q)).r;
        low = min(low,y);
        high = max(high,y);
        sum += y;
    }
    float lobe = -0.25f*min(0.1875f,min(min(low,center)/max(4*high,1e-8f),(1-high)/max(4-4*low,1e-8f)));
    output.write(float4((center+lobe*sum)/(1+4*lobe)),p);
}
