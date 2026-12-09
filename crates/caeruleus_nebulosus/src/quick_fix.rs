//! **Bulldog Quick Fix** — All-in-one exposure, contrast, white balance, shadows/highlights, and saturation panel.
//!
//! Provides rapid single-node finishing in linear floating-point light with pivot-anchored
//! contrast, perceptual shadow/highlight recovery, temperature/tint white balance, and saturation.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, sanitize_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Quick Fix finishing panel.
pub const QUICK_FIX_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.quick_fix";

/// All-in-one rapid exposure, white balance, tonal recovery, and saturation adjustment tool.
#[derive(Debug, Default)]
pub struct QuickFixEffect;

impl EffectPlugin for QuickFixEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: QUICK_FIX_ID.to_owned(),
            label: "Bulldog Quick Fix".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Single-panel linear finishing tool combining exposure, contrast, temperature, tint, shadow/highlight recovery, and saturation."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "exposure",
                    "Exposure (EV)",
                    "Exposure gain adjustment in photographic stops",
                    0.0,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "contrast",
                    "Contrast",
                    "S-curve contrast pivot multiplier around 18% middle grey",
                    1.0,
                    0.2,
                    2.5,
                ),
                ParamDescriptor::double(
                    "temperature",
                    "Temperature",
                    "Warm (+amber) to cool (-blue) white balance shift",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "tint",
                    "Tint",
                    "Green (-green) to magenta (+magenta) white balance shift",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "shadows",
                    "Shadows",
                    "Lift (+) or deepen (-) dark shadow detail",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "highlights",
                    "Highlights",
                    "Recover (-) or boost (+) bright highlight regions",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "saturation",
                    "Saturation",
                    "Color saturation multiplier (0.0 = monochrome, 1.0 = neutral)",
                    1.0,
                    0.0,
                    2.5,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Master wet/dry blend (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let exp = params.get_double("exposure", 0.0, -4.0, 4.0);
        let con = params.get_double("contrast", 1.0, 0.2, 2.5);
        let tmp = params.get_double("temperature", 0.0, -1.0, 1.0);
        let tnt = params.get_double("tint", 0.0, -1.0, 1.0);
        let shd = params.get_double("shadows", 0.0, -1.0, 1.0);
        let hlt = params.get_double("highlights", 0.0, -1.0, 1.0);
        let sat = params.get_double("saturation", 1.0, 0.0, 2.5);
        if mix <= 1e-6
            || (exp.abs() <= 1e-6
                && (con - 1.0).abs() <= 1e-6
                && tmp.abs() <= 1e-6
                && tnt.abs() <= 1e-6
                && shd.abs() <= 1e-6
                && hlt.abs() <= 1e-6
                && (sat - 1.0).abs() <= 1e-6)
        {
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
        let exposure = params.get_double("exposure", 0.0, -4.0, 4.0) as f32;
        let contrast = params.get_double("contrast", 1.0, 0.2, 2.5) as f32;
        let temp = params.get_double("temperature", 0.0, -1.0, 1.0) as f32;
        let tint = params.get_double("tint", 0.0, -1.0, 1.0) as f32;
        let shadows = params.get_double("shadows", 0.0, -1.0, 1.0) as f32;
        let highlights = params.get_double("highlights", 0.0, -1.0, 1.0) as f32;
        let saturation = params.get_double("saturation", 1.0, 0.0, 2.5) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if self.is_identity(params, ctx.frame_time).is_some() {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let exp_gain = 2.0_f32.powf(exposure);
        // Normalized white-balance channel multipliers preserving neutral Rec.709 luminance.
        let raw_wr = (1.0 + temp * 0.28 + tint * 0.12).max(0.2);
        let raw_wg = (1.0 - tint * 0.20).max(0.2);
        let raw_wb = (1.0 - temp * 0.28 + tint * 0.12).max(0.2);
        let wb_luma = (0.2126 * raw_wr + 0.7152 * raw_wg + 0.0722 * raw_wb).max(1e-4);
        let (wr, wg, wb) = (raw_wr / wb_luma, raw_wg / wb_luma, raw_wb / wb_luma);
        const PIVOT: f32 = 0.18;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }

                // 1. Exposure + white balance in linear light.
                let mut r = clean.r.max(0.0) * exp_gain * wr;
                let mut g = clean.g.max(0.0) * exp_gain * wg;
                let mut b = clean.b.max(0.0) * exp_gain * wb;

                // 2. Shadow & highlight tonal zone recovery (weighted smoothly by perceptual luma).
                let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
                let p_luma = safe_clamp_f32((luma / (1.0 + luma)).sqrt(), 0.0, 1.0);
                let sh_weight = (1.0 - p_luma) * (1.0 - p_luma);
                let hi_weight = p_luma * p_luma;
                let zone_stops = shadows * 1.4 * sh_weight + highlights * 1.2 * hi_weight;
                let zone_gain = 2.0_f32.powf(zone_stops);
                r *= zone_gain;
                g *= zone_gain;
                b *= zone_gain;

                // 3. Pivot-anchored contrast around 18% middle grey.
                if (contrast - 1.0).abs() > 1e-5 {
                    let apply_con = |c: f32| -> f32 {
                        if c <= 1e-7 {
                            0.0
                        } else {
                            PIVOT * (c / PIVOT).powf(contrast)
                        }
                    };
                    r = apply_con(r);
                    g = apply_con(g);
                    b = apply_con(b);
                }

                // 4. Saturation around Rec.709 luma.
                let y_out = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = sanitize_f32(y_out + (r - y_out) * saturation, 0.0).max(0.0);
                g = sanitize_f32(y_out + (g - y_out) * saturation, 0.0).max(0.0);
                b = sanitize_f32(y_out + (b - y_out) * saturation, 0.0).max(0.0);

                let graded = Rgba32F::new(r, g, b, clean.a);
                *o = if mix >= 1.0 - 1e-6 {
                    graded
                } else {
                    clean.lerp(graded, mix)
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
    fn quick_fix_defaults_are_identity_and_adjusts_exposure_and_temperature() {
        let effect = QuickFixEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(16, 16).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.18, 0.18, 0.18, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 16, 16),
            rod: RectD::new(0.0, 0.0, 16.0, 16.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        p.insert("exposure", ParamValue::Double(1.0));
        p.insert("temperature", ParamValue::Double(0.6));
        assert_eq!(effect.is_identity(&p, 0.0), None);
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        let px = out.get_pixel(8, 8).unwrap();
        assert!(
            px.luma_rec709() > 0.34 && px.r > px.b,
            "expected +1 EV warmed output: {px:?}"
        );
    }
}
