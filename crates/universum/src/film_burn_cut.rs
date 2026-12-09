//! **Bulldog Film Burn Cut** — Organic procedural cellulose burn & incandescent melt transition.
//!
//! Advances a deterministic multi-octave fBm burn frontier across the frame with a charred
//! dark edge and an incandescent HDR amber-to-white ember rim in linear light.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Film Burn Cut transition.
pub const FILM_BURN_CUT_ID: &str = "br.com.bulldog.complements.universum.film_burn_cut";

/// Organic procedural film-burn melt transition.
#[derive(Debug, Default)]
pub struct FilmBurnCutTransition;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn value_noise_2d(u: f32, v: f32, seed: u64) -> f32 {
    let fx = u.floor();
    let fy = v.floor();
    let ix = safe_clamp_f32(fx, -1_000_000.0, 1_000_000.0) as i32;
    let iy = safe_clamp_f32(fy, -1_000_000.0, 1_000_000.0) as i32;
    let tx = smoothstep(0.0, 1.0, u - fx);
    let ty = smoothstep(0.0, 1.0, v - fy);

    let h00 = hash_2d(ix, iy, 0, seed);
    let h10 = hash_2d(ix.wrapping_add(1), iy, 0, seed);
    let h01 = hash_2d(ix, iy.wrapping_add(1), 0, seed);
    let h11 = hash_2d(ix.wrapping_add(1), iy.wrapping_add(1), 0, seed);

    let top = h00 + (h10 - h00) * tx;
    let bot = h01 + (h11 - h01) * tx;
    top + (bot - top) * ty
}

#[inline]
fn fbm_4(u: f32, v: f32, seed: u64) -> f32 {
    let n0 = value_noise_2d(u, v, seed);
    let n1 = value_noise_2d(u * 2.03 + 11.4, v * 2.03 - 7.1, seed.wrapping_add(37));
    let n2 = value_noise_2d(u * 4.07 - 5.2, v * 4.07 + 19.3, seed.wrapping_add(97));
    let n3 = value_noise_2d(u * 8.11 + 3.7, v * 8.11 + 2.9, seed.wrapping_add(193));
    n0 * 0.5333 + n1 * 0.2667 + n2 * 0.1333 + n3 * 0.0667
}

impl EffectPlugin for FilmBurnCutTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILM_BURN_CUT_ID.to_owned(),
            label: "Bulldog Film Burn Cut".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Organic procedural film-burn transition with fBm melt mask, charred fringe, and incandescent HDR amber-white glowing frontier."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from SourceFrom (0.0) to SourceTo (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "burn_scale",
                    "Pattern Scale",
                    "Spatial frequency of the organic burn front",
                    4.2,
                    1.0,
                    16.0,
                ),
                ParamDescriptor::double(
                    "edge_width",
                    "Glow Edge Width",
                    "Width of the incandescent burning rim",
                    0.16,
                    0.02,
                    0.45,
                ),
                ParamDescriptor::double(
                    "glow_intensity",
                    "Ember Intensity",
                    "Linear HDR luminance multiplier of the glowing burn rim",
                    2.6,
                    0.0,
                    6.0,
                ),
                ParamDescriptor::double(
                    "char_strength",
                    "Charred Fringe",
                    "Darkened scorch rim directly ahead of the burn line",
                    0.7,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "burn_color",
                    "Burn Color",
                    "Primary incandescent hue along the outer burn rim",
                    [1.0, 0.36, 0.06, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed controlling the organic burn shape",
                    451,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let t = params.get_double("Transition", 0.0, 0.0, 1.0);
        if t <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if t >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };

        let t = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if t <= 1e-6 {
            return output.copy_from(from);
        }
        if t >= 1.0 - 1e-6 {
            return output.copy_from(to);
        }

        let scale = params.get_double("burn_scale", 4.2, 1.0, 16.0) as f32;
        let edge_w = params.get_double("edge_width", 0.16, 0.02, 0.45) as f32;
        let glow_intensity = params.get_double("glow_intensity", 2.6, 0.0, 6.0) as f32;
        let char_strength = params.get_double("char_strength", 0.7, 0.0, 1.0) as f32;
        let burn_col = params.get_rgba("burn_color", [1.0, 0.36, 0.06, 1.0]);
        let seed = params.get_int("seed", 451, 0, 999_999) as u64;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let same_dims = from.width() == to.width() && from.height() == to.height();

        // Advance threshold across [-edge_w .. 1.0 + edge_w] so start and end are 100% clean.
        let threshold = t * (1.0 + 2.0 * edge_w) - edge_w;
        // Fade ember intensity cleanly at extreme ends of transition.
        let end_fade = smoothstep(0.0, 0.08, t) * smoothstep(0.0, 0.08, 1.0 - t);
        let eff_glow = glow_intensity * end_fade;
        let eff_char = char_strength * end_fade;

        let col_r = burn_col[0];
        let col_g = burn_col[1];
        let col_b = burn_col[2];

        let from_pixels = from.pixels();
        let to_pixels = to.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            for (x, dst_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                // Subtle organic radial bias (burns outward/inward from hot pockets).
                let n = fbm_4(u * aspect * scale, v * scale, seed);
                let field = safe_clamp_f32(n * 0.82 + (1.0 - v) * 0.18, 0.0, 1.0);

                // Signed distance to burn frontier: negative = already burned (To), positive = From.
                let dist = field - threshold;
                let reveal_to = 1.0 - smoothstep(-edge_w * 0.35, edge_w * 0.35, dist);

                let a = from_pixels
                    .get(row_start.saturating_add(x))
                    .copied()
                    .unwrap_or(Rgba32F::TRANSPARENT)
                    .sanitized();
                let b = if same_dims {
                    to_pixels
                        .get(row_start.saturating_add(x))
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT)
                        .sanitized()
                } else {
                    to.sample_bilinear(u, v, true).sanitized()
                };

                // Slight thermal heat distortion of From right ahead of the flame edge.
                let char_band = (1.0 - smoothstep(0.0, edge_w * 1.1, (dist - edge_w * 0.35).abs()))
                    * smoothstep(0.0, edge_w * 0.2, dist);
                let char_mul = 1.0 - eff_char * 0.78 * char_band;
                let a_charred = Rgba32F::new(a.r * char_mul, a.g * char_mul, a.b * char_mul, a.a);

                let base = a_charred
                    .premultiply()
                    .lerp(b.premultiply(), reveal_to)
                    .unpremultiply();

                // Incandescent flame rim centered on the burn frontier (outer amber -> hot white core).
                let norm_d = safe_div_f32(dist.abs(), edge_w.max(1e-4), 10.0);
                let outer_flame = (-norm_d * norm_d * 2.2).exp();
                let hot_core = (-norm_d * norm_d * 10.0).exp();

                let emit_r = eff_glow * (outer_flame * col_r + hot_core * 1.15);
                let emit_g = eff_glow * (outer_flame * col_g + hot_core * 0.92);
                let emit_b = eff_glow * (outer_flame * col_b + hot_core * 0.55);

                let out_a = safe_clamp_f32(base.a.max((outer_flame * end_fade).min(1.0)), 0.0, 1.0);
                if out_a <= 1e-6 {
                    *dst_px = Rgba32F::TRANSPARENT;
                } else {
                    *dst_px = Rgba32F::new(
                        (base.r + emit_r).max(0.0),
                        (base.g + emit_g).max(0.0),
                        (base.b + emit_b).max(0.0),
                        out_a,
                    );
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: 2.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, width as i32, height as i32),
            rod: RectD::new(0.0, 0.0, f64::from(width), f64::from(height)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            abort: &ABORT,
            backend: BackendKind::Cpu,
        }
    }

    #[test]
    fn film_burn_cut_identity_determinism_and_ember_glow() {
        let effect = FilmBurnCutTransition;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let mut from = LinearFrame::try_new(32, 32).expect("from");
        let mut to = LinearFrame::try_new(32, 32).expect("to");
        for px in from.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.2, 0.5, 1.0);
        }
        for px in to.pixels_mut() {
            *px = Rgba32F::new(0.15, 0.4, 0.2, 1.0);
        }

        params.insert("Transition", ParamValue::Double(0.5));
        let mut out_a = LinearFrame::try_new(32, 32).expect("out_a");
        let mut out_b = LinearFrame::try_new(32, 32).expect("out_b");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out_a,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out_b,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());
        let max_red = out_a.pixels().iter().map(|p| p.r).fold(0.0_f32, f32::max);
        assert!(
            max_red > 1.0,
            "expected HDR incandescent burn frontier: max_red={max_red}"
        );
    }

    #[test]
    fn film_burn_cut_handles_hostile_1x1() {
        let effect = FilmBurnCutTransition;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.45));
        params.insert("burn_scale", ParamValue::Double(f64::NAN));
        params.insert("edge_width", ParamValue::Double(0.0));
        params.insert("glow_intensity", ParamValue::Double(f64::INFINITY));

        let mut from = LinearFrame::try_new(1, 1).expect("from");
        let mut to = LinearFrame::try_new(1, 1).expect("to");
        from.set_pixel(0, 0, Rgba32F::new(f32::NAN, 0.0, 0.0, 1.0));
        to.set_pixel(0, 0, Rgba32F::new(0.0, f32::INFINITY, 0.0, 1.0));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out,
                &params,
                &test_ctx(1, 1),
                &mut pool,
            )
            .expect("hostile 1x1");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());
    }
}
