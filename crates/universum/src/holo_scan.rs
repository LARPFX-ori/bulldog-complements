//! **Bulldog Holo Scan** — Sci-fi holographic projection with scanlines, edge glow, and glitch.
//!
//! Converts subjects into luminous monochromatic/tinted holograms with animated horizontal
//! scanlines, Sobel contour highlights, deterministic refresh flicker, and intermittent line drift.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    frame_time_to_key, hash_2d_signed, hash_u64, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Holo Scan holographic projection effect.
pub const HOLO_SCAN_ID: &str = "br.com.bulldog.complements.universum.holo_scan";

/// Sci-fi holographic transmission stylizer with scanlines, contour boost, and glitch jitter.
#[derive(Debug, Default)]
pub struct HoloScanEffect;

impl EffectPlugin for HoloScanEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: HOLO_SCAN_ID.to_owned(),
            label: "Bulldog Holo Scan".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Holographic projection stylizer featuring configurable color tint, rolling scanlines, Sobel edge glow, refresh flicker, and horizontal signal jitter."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::rgba(
                    "tint",
                    "Hologram Tint",
                    "Primary linear hologram emission color",
                    [0.12, 0.85, 1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "scanlines",
                    "Scanline Depth",
                    "Contrast of rolling horizontal holographic scanlines",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "scanline_count",
                    "Scanline Density",
                    "Resolution-independent number of scanlines across frame height",
                    180,
                    30,
                    480,
                ),
                ParamDescriptor::double(
                    "edge_boost",
                    "Contour Glow",
                    "Sobel silhouette edge highlight intensity",
                    0.85,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "glitch",
                    "Signal Glitch",
                    "Deterministic horizontal scan-band jitter and static intensity",
                    0.28,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "flicker",
                    "Projection Flicker",
                    "Deterministic frame-to-frame projector luminance pulse",
                    0.18,
                    0.0,
                    0.6,
                ),
                ParamDescriptor::double(
                    "chroma_shift",
                    "Chromatic Fringe",
                    "Normalized horizontal RGB convergence offset",
                    0.004,
                    0.0,
                    0.025,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and holographic output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let [tr, tg, tb, _] = params.get_rgba("tint", [0.12, 0.85, 1.0, 1.0]);
        let scanlines = params.get_double("scanlines", 0.55, 0.0, 1.0) as f32;
        let scan_count = params.get_int("scanline_count", 180, 30, 480) as f32;
        let edge_boost = params.get_double("edge_boost", 0.85, 0.0, 3.0) as f32;
        let glitch = params.get_double("glitch", 0.28, 0.0, 1.0) as f32;
        let flicker = params.get_double("flicker", 0.18, 0.0, 0.6) as f32;
        let chroma_shift = params.get_double("chroma_shift", 0.004, 0.0, 0.025) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let t_sec = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) as f32;
        let frame_key = frame_time_to_key(ctx.frame_time);

        let flick_h = hash_u64(frame_key ^ 0x517C_C1B7_2722_0A95);
        let flick_rand = ((flick_h & 0xFFFF) as f32 / 65_535.0) * 2.0 - 1.0;
        let flick_gain = (1.0 + flick_rand * flicker).max(0.2);
        let scroll_phase = t_sec * 0.45;
        let sweep_v = (t_sec * 0.03).rem_euclid(1.0);

        let step_u = inv_w.max(1.0 / 1920.0);
        let step_v = inv_h.max(1.0 / 1080.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let band = ((v * 28.0).floor() as u64).min(64);
            let h_band = hash_u64(band.wrapping_mul(0x9E37_79B9) ^ frame_key);
            let band_trigger = ((h_band >> 16) & 0xFF) as f32 / 255.0;
            let band_jitter = if band_trigger > 0.82 {
                (((h_band & 0xFFFF) as f32 / 32_767.5) - 1.0) * 0.045 * glitch
            } else {
                0.0
            };

            // Rolling scanlines + slow vertical beam sweep bar.
            let wave = 0.5 + 0.5 * ((v * scan_count + scroll_phase) * TAU).sin();
            let scan_mod = 1.0 - scanlines * (1.0 - wave);
            let d_sweep = ((v - sweep_v + 1.5).rem_euclid(1.0) - 0.5).abs();
            let sweep_boost = 1.0 + 0.45 * (-d_sweep * 26.0).exp();

            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;
                let su = u + band_jitter;

                let c_center = src.sample_bilinear(su, v, true).sanitized();
                let c_l = src.sample_bilinear(su - step_u, v, true).sanitized();
                let c_r = src.sample_bilinear(su + step_u, v, true).sanitized();
                let c_d = src.sample_bilinear(su, v - step_v, true).sanitized();
                let c_u = src.sample_bilinear(su, v + step_v, true).sanitized();

                let gx = (c_r.luma_rec709() - c_l.luma_rec709()).abs();
                let gy = (c_u.luma_rec709() - c_d.luma_rec709()).abs();
                let edge = safe_clamp_f32(gx.hypot(gy) * 2.2, 0.0, 2.0) * edge_boost;

                let r_shift = src
                    .sample_bilinear(su + chroma_shift, v, true)
                    .luma_rec709()
                    .max(0.0);
                let g_mid = c_center.luma_rec709().max(0.0);
                let b_shift = src
                    .sample_bilinear(su - chroma_shift, v, true)
                    .luma_rec709()
                    .max(0.0);

                let noise = hash_2d_signed(x as i32, y as i32, frame_key, 91) * 0.14 * glitch;
                let mod_gain = scan_mod * sweep_boost * flick_gain;

                let hr = ((r_shift + edge * 0.9) * tr.max(0.0) + edge * 0.25 + noise) * mod_gain;
                let hg = ((g_mid + edge * 1.0) * tg.max(0.0) + edge * 0.28 + noise) * mod_gain;
                let hb = ((b_shift + edge * 1.1) * tb.max(0.0) + edge * 0.35 + noise) * mod_gain;

                let holo = Rgba32F::new(
                    sanitize_f32(hr, 0.0).max(0.0),
                    sanitize_f32(hg, 0.0).max(0.0),
                    sanitize_f32(hb, 0.0).max(0.0),
                    clean.a,
                );
                *o = if mix >= 1.0 - 1e-6 {
                    holo
                } else {
                    clean.lerp(holo, mix)
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn holo_scan_tints_boosts_edges_is_deterministic_and_respects_identity() {
        let effect = HoloScanEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let v = if x < 16 { 0.1 } else { 0.7 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 12.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_a, &active, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &active, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out_a, out_b);

        // Cyan tint dominates blue/green over red on neutral bright input.
        let sample = out_a.get_pixel(24, 16).unwrap();
        assert!(sample.b > sample.r * 2.0, "{sample:?}");
    }
}
