//! Portable WGSL compute shaders for 4K-heavy Bulldog Complements optical and DSP kernels.
//!
//! All shaders operate on straight/premultiplied linear `vec4<f32>` RGBA storage buffers
//! and match the CPU reference implementations in `bulldog_core` within `<= 1e-3`.

/// Separable box blur (horizontal + vertical) with premultiply/unpremultiply entry points
/// matching `bulldog_core::dsp::gaussian_approx_blur`.
pub const BOX_BLUR_WGSL: &str = r#"
struct BlurParams {
    width: u32,
    height: u32,
    radius: u32,
    direction: u32, // 0 = horizontal, 1 = vertical
};

@group(0) @binding(0) var<uniform> params: BlurParams;
@group(0) @binding(1) var<storage, read> src_buf: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst_buf: array<vec4<f32>>;

fn sanitize_f32(v: f32) -> f32 {
    if (v != v) {
        return 0.0;
    }
    return clamp(v, -1e6, 1e6);
}

@compute @workgroup_size(16, 16, 1)
fn premultiply_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let idx = gid.y * params.width + gid.x;
    let p = src_buf[idx];
    let a = clamp(sanitize_f32(p.w), 0.0, 1.0);
    if (a <= 1e-6) {
        dst_buf[idx] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    } else {
        dst_buf[idx] = vec4<f32>(
            sanitize_f32(p.x) * a,
            sanitize_f32(p.y) * a,
            sanitize_f32(p.z) * a,
            a
        );
    }
}

@compute @workgroup_size(16, 16, 1)
fn unpremultiply_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let idx = gid.y * params.width + gid.x;
    let p = src_buf[idx];
    let a = clamp(sanitize_f32(p.w), 0.0, 1.0);
    if (a <= 1e-6) {
        dst_buf[idx] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    } else {
        let inv_a = 1.0 / a;
        dst_buf[idx] = vec4<f32>(
            sanitize_f32(p.x) * inv_a,
            sanitize_f32(p.y) * inv_a,
            sanitize_f32(p.z) * inv_a,
            a
        );
    }
}

@compute @workgroup_size(16, 16, 1)
fn box_blur_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let r = i32(params.radius);
    let inv_k = 1.0 / f32(r * 2 + 1);
    var acc = vec4<f32>(0.0, 0.0, 0.0, 0.0);

    if (params.direction == 0u) {
        let max_x = i32(params.width) - 1;
        let row_base = gid.y * params.width;
        let x0 = i32(gid.x);
        for (var dx = -r; dx <= r; dx = dx + 1) {
            let sx = u32(clamp(x0 + dx, 0, max_x));
            acc = acc + src_buf[row_base + sx];
        }
    } else {
        let max_y = i32(params.height) - 1;
        let y0 = i32(gid.y);
        for (var dy = -r; dy <= r; dy = dy + 1) {
            let sy = u32(clamp(y0 + dy, 0, max_y));
            acc = acc + src_buf[sy * params.width + gid.x];
        }
    }

    dst_buf[gid.y * params.width + gid.x] = acc * inv_k;
}
"#;

/// Edge-preserving bilateral filter compute shader operating in linear RGBA32F.
pub const BILATERAL_WGSL: &str = r#"
struct BilateralParams {
    width: u32,
    height: u32,
    radius: u32,
    _pad: u32,
    inv_2sig_s: f32,
    inv_2sig_r: f32,
    mix_amt: f32,
    _pad2: f32,
};

@group(0) @binding(0) var<uniform> params: BilateralParams;
@group(0) @binding(1) var<storage, read> src_buf: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst_buf: array<vec4<f32>>;

@compute @workgroup_size(16, 16, 1)
fn bilateral_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let idx = gid.y * params.width + gid.x;
    let center = src_buf[idx];
    if (center.w <= 1e-6) {
        dst_buf[idx] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        return;
    }

    let r = min(i32(params.radius), 12);
    let max_x = i32(params.width) - 1;
    let max_y = i32(params.height) - 1;
    let x0 = i32(gid.x);
    let y0 = i32(gid.y);

    var acc = center.xyz;
    var w_sum = 1.0;

    for (var dy = -r; dy <= r; dy = dy + 1) {
        let sy = u32(clamp(y0 + dy, 0, max_y));
        let dy2 = f32(dy * dy);
        for (var dx = -r; dx <= r; dx = dx + 1) {
            if (dx == 0 && dy == 0) {
                continue;
            }
            let sx = u32(clamp(x0 + dx, 0, max_x));
            let nb = src_buf[sy * params.width + sx];
            if (nb.w <= 1e-6) {
                continue;
            }
            let dist2 = f32(dx * dx) + dy2;
            let diff = nb.xyz - center.xyz;
            let range2 = dot(diff, diff) * (1.0 / 3.0);
            let w = exp(-dist2 * params.inv_2sig_s - range2 * params.inv_2sig_r);
            acc = acc + nb.xyz * w;
            w_sum = w_sum + w;
        }
    }

    let filtered = acc / max(w_sum, 1e-6);
    let out_rgb = mix(center.xyz, filtered, params.mix_amt);
    dst_buf[idx] = vec4<f32>(out_rgb, clamp(center.w, 0.0, 1.0));
}
"#;

/// Multi-tap directional, radial zoom, and rotational spin blur compute shader.
pub const KINETIC_BLUR_WGSL: &str = r#"
struct KineticParams {
    width: u32,
    height: u32,
    mode: u32,      // 0 = linear, 1 = zoom, 2 = spin
    samples: u32,
    amount: f32,
    lin_dx: f32,
    lin_dy: f32,
    cx: f32,
    cy: f32,
    aspect: f32,
    inv_aspect: f32,
    clamp_edge: u32,
};

@group(0) @binding(0) var<uniform> params: KineticParams;
@group(0) @binding(1) var<storage, read> src_buf: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst_buf: array<vec4<f32>>;

fn fetch_px(x: i32, y: i32) -> vec4<f32> {
    let w = i32(params.width);
    let h = i32(params.height);
    if (params.clamp_edge == 0u && (x < 0 || x >= w || y < 0 || y >= h)) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let cx = u32(clamp(x, 0, w - 1));
    let cy = u32(clamp(y, 0, h - 1));
    let p = src_buf[cy * params.width + cx];
    let a = clamp(p.w, 0.0, 1.0);
    return vec4<f32>(p.xyz * a, a);
}

fn sample_bilinear_premult(u: f32, v: f32) -> vec4<f32> {
    if (params.clamp_edge == 0u && (u < 0.0 || u > 1.0 || v < 0.0 || v > 1.0)) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let fx = clamp(u, 0.0, 1.0) * f32(params.width) - 0.5;
    let fy = clamp(v, 0.0, 1.0) * f32(params.height) - 0.5;
    let x0 = i32(floor(fx));
    let y0 = i32(floor(fy));
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let c00 = fetch_px(x0, y0);
    let c10 = fetch_px(x0 + 1, y0);
    let c01 = fetch_px(x0, y0 + 1);
    let c11 = fetch_px(x0 + 1, y0 + 1);
    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
}

@compute @workgroup_size(16, 16, 1)
fn kinetic_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let u = (f32(gid.x) + 0.5) / f32(params.width);
    let v = (f32(gid.y) + 0.5) / f32(params.height);
    let n = clamp(params.samples, 3u, 64u);
    let denom = f32(n - 1u);
    let inv_n = 1.0 / f32(n);
    var acc = vec4<f32>(0.0, 0.0, 0.0, 0.0);

    for (var k = 0u; k < n; k = k + 1u) {
        let t = f32(k) / denom - 0.5;
        var su = u;
        var sv = v;
        if (params.mode == 1u) {
            let scale = 1.0 + t * params.amount * 1.6;
            su = params.cx + (u - params.cx) * scale;
            sv = params.cy + (v - params.cy) * scale;
        } else if (params.mode == 2u) {
            let angle = t * params.amount * 1.5707963;
            let ca = cos(angle);
            let sa = sin(angle);
            let ix = (u - params.cx) * params.aspect;
            let iy = v - params.cy;
            su = params.cx + (ix * ca - iy * sa) * params.inv_aspect;
            sv = params.cy + (ix * sa + iy * ca);
        } else {
            su = u + t * params.lin_dx;
            sv = v + t * params.lin_dy;
        }
        acc = acc + sample_bilinear_premult(su, sv);
    }

    let avg = acc * inv_n;
    let a = clamp(avg.w, 0.0, 1.0);
    if (a <= 1e-6) {
        dst_buf[gid.y * params.width + gid.x] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    } else {
        dst_buf[gid.y * params.width + gid.x] = vec4<f32>(avg.xyz / a, a);
    }
}
"#;

/// Highlight extraction and additive linear glow composite shader.
pub const OPTICAL_GLOW_WGSL: &str = r#"
struct GlowParams {
    width: u32,
    height: u32,
    threshold: f32,
    intensity: f32,
    tint_r: f32,
    tint_g: f32,
    tint_b: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> params: GlowParams;
@group(0) @binding(1) var<storage, read> src_buf: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> halo_buf: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> dst_buf: array<vec4<f32>>;

@compute @workgroup_size(16, 16, 1)
fn extract_highlights_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let idx = gid.y * params.width + gid.x;
    let p = src_buf[idx];
    let a = clamp(p.w, 0.0, 1.0);
    let luma = 0.2126 * max(p.x, 0.0) + 0.7152 * max(p.y, 0.0) + 0.0722 * max(p.z, 0.0);
    let gain = select(0.0, ((luma - params.threshold) / max(luma, 1e-6)) * a, luma > params.threshold);
    dst_buf[idx] = vec4<f32>(max(p.x, 0.0) * gain, max(p.y, 0.0) * gain, max(p.z, 0.0) * gain, 1.0);
}

@compute @workgroup_size(16, 16, 1)
fn composite_glow_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    let idx = gid.y * params.width + gid.x;
    let s = src_buf[idx];
    let h = halo_buf[idx];
    let a = clamp(s.w, 0.0, 1.0);
    let add = vec3<f32>(
        max(h.x, 0.0) * params.intensity * params.tint_r,
        max(h.y, 0.0) * params.intensity * params.tint_g,
        max(h.z, 0.0) * params.intensity * params.tint_b
    );
    let pre = max(s.xyz, vec3<f32>(0.0)) * a + add;
    let glow_a = clamp(max(add.x, max(add.y, add.z)), 0.0, 1.0);
    let out_a = clamp(a + glow_a * (1.0 - a), 0.0, 1.0);
    if (out_a <= 1e-6) {
        dst_buf[idx] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    } else {
        dst_buf[idx] = vec4<f32>(pre / out_a, out_a);
    }
}
"#;
