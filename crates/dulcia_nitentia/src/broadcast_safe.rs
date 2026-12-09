//! **Bulldog Broadcast Safe** — Soft-knee legal-range luma/chroma limiter & gamut zebras.
//!
//! Constrains Rec.709 and Rec.2020 video signal luminance and chroma excursions into
//! broadcast-legal bounds using hue-preserving hyperbolic soft-knee compression and an
//! optional diagonal zebra overlay marking out-of-gamut pixels.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Broadcast Safe limiter.
pub const BROADCAST_SAFE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.broadcast_safe";

const STANDARDS: [&str; 2] = ["Rec.709 (HD)", "Rec.2020 (UHD)"];

/// Soft-knee broadcast signal limiter with Rec.709/Rec.2020 matrices and zebra diagnostics.
#[derive(Debug, Default)]
pub struct BroadcastSafeEffect;

#[inline]
fn linear_to_signal(v: f32) -> f32 {
    // Monotonic broadcast display-referred transfer (gamma 2.2) preserving super-whites (> 1.0)
    // and sub-blacks (< 0.0) so violations are accurately detected and compressed.
    const INV_GAMMA: f32 = 1.0 / 2.2;
    if v >= 0.0 {
        v.powf(INV_GAMMA)
    } else {
        -(-v).powf(INV_GAMMA)
    }
}

#[inline]
fn signal_to_linear(v: f32) -> f32 {
    if v >= 0.0 { v.powf(2.2) } else { 0.0 }
}

/// Hyperbolic soft-knee upper limiter that smoothly approaches `limit` without exceeding it.
#[inline]
fn soft_limit_high(val: f32, limit: f32, knee: f32) -> f32 {
    if knee <= 1e-5 {
        return val.min(limit);
    }
    let start = limit - knee;
    if val <= start {
        val
    } else {
        let d = val - start;
        (start + knee * safe_div_f32(d, d + knee, 1.0)).min(limit)
    }
}

/// Hyperbolic soft-knee lower floor that smoothly approaches `floor` without dropping below it.
#[inline]
fn soft_limit_low(val: f32, floor: f32, knee: f32) -> f32 {
    if knee <= 1e-5 {
        return val.max(floor);
    }
    let start = floor + knee;
    if val >= start {
        val
    } else {
        let d = start - val;
        (start - knee * safe_div_f32(d, d + knee, 1.0)).max(floor)
    }
}

#[inline]
fn luma_coeffs(standard: usize) -> (f32, f32, f32) {
    if standard == 1 {
        // ITU-R BT.2020
        (0.2627, 0.6780, 0.0593)
    } else {
        // ITU-R BT.709
        (0.2126, 0.7152, 0.0722)
    }
}

impl EffectPlugin for BroadcastSafeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: BROADCAST_SAFE_ID.to_owned(),
            label: "Bulldog Broadcast Safe".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Soft-knee broadcast legal-range limiter for Rec.709 and Rec.2020 luminance and chroma with optional out-of-gamut zebra diagnostic overlay."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "standard",
                    "Color Standard",
                    "Broadcast luma/chroma matrix standard",
                    0,
                    &STANDARDS,
                ),
                ParamDescriptor::double(
                    "max_luma",
                    "White Ceiling",
                    "Maximum legal video signal level (1.00 = 100 IRE)",
                    1.0,
                    0.7,
                    1.09,
                ),
                ParamDescriptor::double(
                    "min_luma",
                    "Black Floor",
                    "Minimum legal video signal level (0.00 = 0 IRE)",
                    0.0,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "max_chroma",
                    "Chroma Ceiling",
                    "Maximum legal YCbCr chroma radius (0.50 = standard broadcast envelope)",
                    0.50,
                    0.20,
                    0.65,
                ),
                ParamDescriptor::double(
                    "knee",
                    "Soft Knee",
                    "Roll-off margin before hard legal ceilings (0.0 = hard clip)",
                    0.08,
                    0.0,
                    0.30,
                ),
                ParamDescriptor::boolean(
                    "show_zebras",
                    "Show Out-of-Gamut Zebras",
                    "Overlay diagonal diagnostic stripes over pixels violating legal limits",
                    false,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and broadcast-safe output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let zebras = params.get_bool("show_zebras", false);
        if mix <= 1e-6 && !zebras {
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
        let standard = params.get_choice("standard", 0, STANDARDS.len());
        let max_luma = params.get_double("max_luma", 1.0, 0.7, 1.09) as f32;
        let min_luma = (params.get_double("min_luma", 0.0, 0.0, 0.15) as f32).min(max_luma - 0.1);
        let max_chroma = params.get_double("max_chroma", 0.50, 0.20, 0.65) as f32;
        let knee = params.get_double("knee", 0.08, 0.0, 0.30) as f32;
        let show_zebras = params.get_bool("show_zebras", false);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 && !show_zebras {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let (kr, kg, kb) = luma_coeffs(standard);
        let cb_scale = 2.0 * (1.0 - kb);
        let cr_scale = 2.0 * (1.0 - kr);
        let g_from_cb = safe_div_f32(kb * cb_scale, kg, 0.0);
        let g_from_cr = safe_div_f32(kr * cr_scale, kg, 0.0);
        let safe_knee = knee.min((max_luma - min_luma) * 0.45);
        let chroma_knee = (knee * 0.5).min(max_chroma * 0.45);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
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

                let sr = linear_to_signal(clean.r);
                let sg = linear_to_signal(clean.g);
                let sb = linear_to_signal(clean.b);

                let sig_y = kr * sr + kg * sg + kb * sb;
                let sig_cb = safe_div_f32(sb - sig_y, cb_scale, 0.0);
                let sig_cr = safe_div_f32(sr - sig_y, cr_scale, 0.0);
                let chroma_mag = sig_cb.hypot(sig_cr);

                let luma_illegal = sr > max_luma + 1e-4
                    || sg > max_luma + 1e-4
                    || sb > max_luma + 1e-4
                    || sr < min_luma - 1e-4
                    || sg < min_luma - 1e-4
                    || sb < min_luma - 1e-4;
                let chroma_illegal = chroma_mag > max_chroma + 1e-4;

                // 1. Soft-knee luminance compression.
                let lim_y = soft_limit_low(
                    soft_limit_high(sig_y, max_luma, safe_knee),
                    min_luma,
                    safe_knee,
                );

                // 2. Hue-preserving chroma envelope compression.
                let chroma_gain = if chroma_mag > 1e-6 {
                    let lim_c = soft_limit_high(chroma_mag, max_chroma, chroma_knee);
                    safe_clamp_f32(lim_c / chroma_mag, 0.0, 1.0)
                } else {
                    1.0
                };
                let lim_cb = sig_cb * chroma_gain;
                let lim_cr = sig_cr * chroma_gain;

                // 3. Reconstruct RGB and perform gamut-preserving chroma pull-in if any RGB corner
                //    still pokes outside [min_luma, max_luma].
                let dr = cr_scale * lim_cr;
                let dg = -g_from_cb * lim_cb - g_from_cr * lim_cr;
                let db = cb_scale * lim_cb;

                let mut gamut_scale = 1.0_f32;
                for d in [dr, dg, db] {
                    let c = lim_y + d;
                    if c > max_luma && d > 1e-6 {
                        gamut_scale = gamut_scale.min(safe_div_f32(max_luma - lim_y, d, 0.0));
                    } else if c < min_luma && d < -1e-6 {
                        gamut_scale = gamut_scale.min(safe_div_f32(min_luma - lim_y, d, 0.0));
                    }
                }
                gamut_scale = safe_clamp_f32(gamut_scale, 0.0, 1.0);

                let out_sr = safe_clamp_f32(lim_y + dr * gamut_scale, min_luma, max_luma);
                let out_sg = safe_clamp_f32(lim_y + dg * gamut_scale, min_luma, max_luma);
                let out_sb = safe_clamp_f32(lim_y + db * gamut_scale, min_luma, max_luma);

                let limited = Rgba32F::new(
                    signal_to_linear(out_sr),
                    signal_to_linear(out_sg),
                    signal_to_linear(out_sb),
                    clean.a,
                );
                let mut result = if mix >= 1.0 - 1e-6 {
                    limited
                } else {
                    clean.lerp(limited, mix)
                };

                if show_zebras && (luma_illegal || chroma_illegal) {
                    let stripe = (((x + y as usize) / 4) & 1) == 0;
                    if stripe {
                        result = if luma_illegal {
                            // High-visibility magenta/red zebra for illegal luma / RGB overshoot.
                            Rgba32F::new(1.0, 0.08, 0.45, clean.a)
                        } else {
                            // Cyan zebra for chroma-envelope violation.
                            Rgba32F::new(0.05, 0.92, 1.0, clean.a)
                        };
                    }
                }

                *o = result;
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
    fn broadcast_safe_limits_superwhite_hdr_and_chroma_and_draws_zebras() {
        let effect = BroadcastSafeEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(16, 4).unwrap();
        // [0..8]: legal mid-grey (0.18); [8..16]: illegal super-white HDR (3.5, 0.2, 0.1).
        for y in 0..4u32 {
            for x in 0..16u32 {
                let px = if x < 8 {
                    Rgba32F::new(0.18, 0.18, 0.18, 1.0)
                } else {
                    Rgba32F::new(3.5, 0.2, 0.1, 1.0)
                };
                src.set_pixel(x, y, px);
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 16, 4),
            rod: RectD::new(0.0, 0.0, 16.0, 4.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Legal mid-grey passes virtually untouched.
        let legal = out.get_pixel(2, 2).unwrap();
        assert!((legal.r - 0.18).abs() < 1e-3, "{legal:?}");

        // Super-white HDR pixel is compressed into <= 1.0 linear (100 IRE).
        let limited = out.get_pixel(10, 2).unwrap();
        assert!(
            limited.r <= 1.0001 && limited.g <= 1.0001 && limited.b <= 1.0001,
            "super-white exceeded legal ceiling: {limited:?}"
        );
        assert!(
            limited.r > limited.g,
            "hue relationship preserved: {limited:?}"
        );

        // With show_zebras enabled, illegal region displays magenta zebra stripes.
        let mut zebra_p = active;
        zebra_p.insert("show_zebras", ParamValue::Bool(true));
        effect
            .render(&inputs, &mut out, &zebra_p, &ctx, &mut pool)
            .unwrap();
        let has_zebra = (8..16u32).any(|x| {
            let p = out.get_pixel(x, 0).unwrap();
            p.r > 0.95 && p.b > 0.4 && p.g < 0.15
        });
        assert!(
            has_zebra,
            "expected diagnostic zebra stripe on illegal HDR pixels"
        );
    }
}
