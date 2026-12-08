//! Multi-clip UV displacement map driven by Luma/R/G/B/A channels of an optional Map clip.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    AuxClipDescriptor, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Continuus Displacement Map multi-clip distortion plugin.
pub const DISPLACEMENT_MAP_ID: &str = "br.com.bulldog.complements.continuus.displacement_map";

const MAP_CHANNELS: [&str; 6] = ["Luminance", "Red", "Green", "Blue", "Alpha", "Off"];
const DISP_EDGE_MODES: [&str; 3] = ["Clamp", "Mirror", "Transparent"];

#[inline]
fn extract_channel(px: Rgba32F, channel: usize, neutral: f32) -> f32 {
    let p = px.sanitized();
    match channel {
        0 => safe_clamp_f32(p.luma_rec709(), 0.0, 1.0),
        1 => safe_clamp_f32(p.r, 0.0, 1.0),
        2 => safe_clamp_f32(p.g, 0.0, 1.0),
        3 => safe_clamp_f32(p.b, 0.0, 1.0),
        4 => safe_clamp_f32(p.a, 0.0, 1.0),
        _ => neutral,
    }
}

#[inline]
fn mirror_unit(t: f32) -> f32 {
    let clean = sanitize_f32(t, 0.5);
    let m = clean.rem_euclid(2.0);
    safe_clamp_f32(if m > 1.0 { 2.0 - m } else { m }, 0.0, 1.0)
}

/// Resolution-independent UV displacement warp driven by an auxiliary `Map` clip (or `Source`).
#[derive(Debug, Default)]
pub struct DisplacementMapEffect;

impl EffectPlugin for DisplacementMapEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DISPLACEMENT_MAP_ID.to_owned(),
            label: "Bulldog Displacement Map".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Warps Source UV coordinates using luminance or RGBA channels from an optional Map clip (falls back to Source when unconnected).".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::General,
            params: vec![
                ParamDescriptor::choice(
                    "channel_x",
                    "Horizontal Channel",
                    "Map channel driving horizontal UV displacement",
                    1,
                    &MAP_CHANNELS,
                ),
                ParamDescriptor::choice(
                    "channel_y",
                    "Vertical Channel",
                    "Map channel driving vertical UV displacement",
                    2,
                    &MAP_CHANNELS,
                ),
                ParamDescriptor::double(
                    "max_horizontal",
                    "Horizontal Scale",
                    "Maximum horizontal shift normalized to the shorter frame dimension",
                    0.05,
                    -0.5,
                    0.5,
                ),
                ParamDescriptor::double(
                    "max_vertical",
                    "Vertical Scale",
                    "Maximum vertical shift normalized to the shorter frame dimension",
                    0.05,
                    -0.5,
                    0.5,
                ),
                ParamDescriptor::double(
                    "neutral_level",
                    "Neutral Map Level",
                    "Channel level corresponding to zero displacement (0.5 for mid-grey maps)",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "map_softness",
                    "Map Softness",
                    "Optional Gaussian pre-blur applied to the displacement map",
                    0.0,
                    0.0,
                    0.05,
                ),
                ParamDescriptor::choice(
                    "edge_mode",
                    "Edge Mode",
                    "Sampling behavior when displaced coordinates fall outside the frame",
                    0,
                    &DISP_EDGE_MODES,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original source (0.0) and displaced result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        vec![AuxClipDescriptor::optional("Map")]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let hx = params.get_double("max_horizontal", 0.05, -0.5, 0.5);
        let hy = params.get_double("max_vertical", 0.05, -0.5, 0.5);
        let cx = params.get_choice("channel_x", 1, MAP_CHANNELS.len());
        let cy = params.get_choice("channel_y", 2, MAP_CHANNELS.len());
        if mix <= 1e-6 || (hx.abs() <= 1e-6 && hy.abs() <= 1e-6) || (cx == 5 && cy == 5) {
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let map_src = inputs.aux_clip("Map").unwrap_or(src);

        let ch_x = params.get_choice("channel_x", 1, MAP_CHANNELS.len());
        let ch_y = params.get_choice("channel_y", 2, MAP_CHANNELS.len());
        let max_h = params.get_double("max_horizontal", 0.05, -0.5, 0.5) as f32;
        let max_v = params.get_double("max_vertical", 0.05, -0.5, 0.5) as f32;
        let neutral = params.get_double("neutral_level", 0.5, 0.0, 1.0) as f32;
        let softness = params.get_double("map_softness", 0.0, 0.0, 0.05);
        let edge_mode = params.get_choice("edge_mode", 0, DISP_EDGE_MODES.len());
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        if mix <= 1e-6 || (max_h.abs() <= 1e-6 && max_v.abs() <= 1e-6) || (ch_x == 5 && ch_y == 5) {
            return output.copy_from(src);
        }

        let soft_px = normalized_radius_to_pixels(softness, width, height, MAX_BLUR_RADIUS_PX);
        let blurred_map = if soft_px > 0 {
            let mut m_blur = pool.acquire(map_src.width(), map_src.height())?;
            let mut scratch = pool.acquire(map_src.width(), map_src.height())?;
            let res = gaussian_approx_blur(map_src, &mut m_blur, &mut scratch, soft_px, ctx.abort);
            pool.release(scratch);
            if let Err(err) = res {
                pool.release(m_blur);
                return Err(err);
            }
            Some(m_blur)
        } else {
            None
        };
        let active_map = blurred_map.as_ref().unwrap_or(map_src);

        let w_f = width as f32;
        let h_f = height as f32;
        let min_dim = w_f.min(h_f);
        let inv_w = safe_div_f32(1.0, w_f, 1.0);
        let inv_h = safe_div_f32(1.0, h_f, 1.0);
        let scale_u = max_h * 2.0 * safe_div_f32(min_dim, w_f, 1.0);
        let scale_v = max_v * 2.0 * safe_div_f32(min_dim, h_f, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        let render_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let s_row = src_pixels.get(start..start + w_usize);

            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let map_px = active_map.sample_bilinear(u, v, true);
                let dx = (extract_channel(map_px, ch_x, neutral) - neutral) * scale_u;
                let dy = (extract_channel(map_px, ch_y, neutral) - neutral) * scale_v;

                let su = u + dx;
                let sv = v + dy;
                let displaced = match edge_mode {
                    1 => src.sample_bilinear(mirror_unit(su), mirror_unit(sv), true),
                    2 => src.sample_bilinear(su, sv, false),
                    _ => src.sample_bilinear(su, sv, true),
                };

                if mix < 1.0 - 1e-6 {
                    let orig = s_row
                        .and_then(|row| row.get(x))
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT);
                    *o = orig
                        .premultiply()
                        .lerp(displaced.premultiply(), mix)
                        .unpremultiply();
                } else {
                    *o = displaced;
                }
            }
        });

        if let Some(bm) = blurred_map {
            pool.release(bm);
        }
        render_res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        AuxFrame, BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn displacement_map_shifts_uv_from_auxiliary_map_and_respects_neutral() {
        let effect = DisplacementMapEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        let mut map = pool.acquire(32, 32).unwrap();

        // Source: crisp horizontal gradient in Red (0..1 left to right).
        for y in 0..32u32 {
            for x in 0..32u32 {
                let g = (x as f32 + 0.5) / 32.0;
                src.set_pixel(x, y, Rgba32F::new(g, 0.2, 0.1, 1.0));
            }
        }
        // Map: top half neutral (0.5), bottom half pushed right (1.0 in R).
        for y in 0..32u32 {
            let r_map = if y < 16 { 1.0 } else { 0.5 };
            for x in 0..32u32 {
                map.set_pixel(x, y, Rgba32F::new(r_map, 0.5, 0.5, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let aux = [AuxFrame {
            name: "Map",
            frame: &map,
        }];
        let inputs = RenderInputs {
            source: Some(&src),
            aux: &aux,
            ..Default::default()
        };
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("max_horizontal", ParamValue::Double(0.25));
        params.insert("max_vertical", ParamValue::Double(0.0));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Neutral top half (y = 24) stays unshifted at x = 16.
        let orig_mid = src.get_pixel(16, 24).unwrap().r;
        let neutral_mid = out.get_pixel(16, 24).unwrap().r;
        assert!((neutral_mid - orig_mid).abs() < 1e-3);

        // Positive map bottom half (y = 8) samples +0.25 to the right -> brighter Red.
        let shifted_mid = out.get_pixel(16, 8).unwrap().r;
        assert!(
            (shifted_mid - (orig_mid + 0.25)).abs() < 0.02,
            "orig={orig_mid} shifted={shifted_mid}"
        );
    }
}
