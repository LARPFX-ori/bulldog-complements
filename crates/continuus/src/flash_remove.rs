//! **Bulldog Flash Remove** — Temporal camera-flash and rolling-shutter surge suppressor.
//!
//! Compares luminance across `[t - 1, t, t + 1]` (globally or per horizontal rolling-shutter
//! band) to detect sudden photographic flash spikes and seamlessly repair affected frames
//! using neighboring frames or proportional linear exposure attenuation.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Continuus Flash Remove temporal plugin.
pub const FLASH_REMOVE_ID: &str = "br.com.bulldog.complements.continuus.flash_remove";

/// Number of horizontal strips evaluated when rolling-shutter mode is enabled.
const SHUTTER_BANDS: usize = 16;

/// Temporal camera-flash and exposure-spike remover.
#[derive(Debug, Default)]
pub struct FlashRemoveEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp_rgba(a: Rgba32F, b: Rgba32F, t: f32) -> Rgba32F {
    let f = safe_clamp_f32(t, 0.0, 1.0);
    Rgba32F::new(
        a.r + (b.r - a.r) * f,
        a.g + (b.g - a.g) * f,
        a.b + (b.b - a.b) * f,
        a.a + (b.a - a.a) * f,
    )
}

/// Measures average Rec.709 linear luminance for each of `SHUTTER_BANDS` horizontal strips.
fn measure_band_luma(frame: &LinearFrame) -> [f32; SHUTTER_BANDS] {
    let mut out = [0.0_f32; SHUTTER_BANDS];
    let w = frame.width();
    let h = frame.height();
    if w == 0 || h == 0 {
        return out;
    }

    let step_x = (w / 48).max(1);
    let step_y = (h / 64).max(1);

    let mut sums = [0.0_f64; SHUTTER_BANDS];
    let mut counts = [0u64; SHUTTER_BANDS];

    let mut y = 0u32;
    while y < h {
        let band = ((y as usize) * SHUTTER_BANDS / (h as usize)).min(SHUTTER_BANDS - 1);
        let mut x = 0u32;
        while x < w {
            let p = frame.get_pixel_clamped(x as i32, y as i32).sanitized();
            if p.a > 1e-4 {
                let luma = f64::from(p.luma_rec709().max(0.0));
                if let (Some(s), Some(c)) = (sums.get_mut(band), counts.get_mut(band)) {
                    *s += luma;
                    *c = c.saturating_add(1);
                }
            }
            x = x.saturating_add(step_x);
        }
        y = y.saturating_add(step_y);
    }

    for ((dst, &s), &c) in out.iter_mut().zip(sums.iter()).zip(counts.iter()) {
        if c > 0 {
            *dst = (s / (c as f64)) as f32;
        }
    }
    out
}

impl EffectPlugin for FlashRemoveEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FLASH_REMOVE_ID.to_owned(),
            label: "Bulldog Flash Remove".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Detects sudden photographic camera flashes and rolling-shutter exposure spikes across neighboring frames and replaces or attenuates affected regions."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Flash Threshold",
                    "Minimum luminance surge above neighbor frames required to trigger flash repair",
                    0.22,
                    0.02,
                    1.5,
                ),
                ParamDescriptor::double(
                    "sensitivity",
                    "Repair Strength",
                    "How strongly detected flash frames are repaired (0.0 = off, 1.0 = full)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "repair_mode",
                    "Repair Mode",
                    "How flash-corrupted pixels are reconstructed from temporal neighbors",
                    0,
                    &[
                        "Blend Prev + Next",
                        "Previous Frame",
                        "Next Frame",
                        "Exposure Attenuation",
                    ],
                ),
                ParamDescriptor::boolean(
                    "rolling_shutter",
                    "Rolling Shutter Bands",
                    "Evaluate flash surges per horizontal band to fix partial-frame rolling-shutter flashes",
                    true,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original frame",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn uses_temporal_access(&self) -> bool {
        true
    }

    fn frames_needed(&self, params: &ParamSet, frame_time: f64) -> Vec<f64> {
        let sensitivity = params.get_double("sensitivity", 1.0, 0.0, 1.0);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if sensitivity <= 1e-6 || mix <= 1e-6 {
            return Vec::new();
        }
        let t = sanitize_f64(frame_time, 0.0);
        vec![t - 1.0, t + 1.0]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let sensitivity = params.get_double("sensitivity", 1.0, 0.0, 1.0);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if sensitivity <= 1e-6 || mix <= 1e-6 {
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

        let sensitivity = params.get_double("sensitivity", 1.0, 0.0, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if sensitivity <= 1e-6 || mix <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            output.resize_clear(width, height)?;
            return Ok(());
        }

        let t = sanitize_f64(ctx.frame_time, 0.0);
        let prev = inputs.temporal_frame(t - 1.0, 0.45);
        let next = inputs.temporal_frame(t + 1.0, 0.45);
        if prev.is_none() && next.is_none() {
            return output.copy_from(src);
        }

        let threshold = params.get_double("threshold", 0.22, 0.02, 1.5) as f32;
        let repair_mode = params.get_choice("repair_mode", 0, 4);
        let rolling_shutter = params.get_bool("rolling_shutter", true);

        let cur_bands = measure_band_luma(src);
        let prev_bands = prev.map(measure_band_luma);
        let next_bands = next.map(measure_band_luma);

        // Compute neighbor reference luminance per band (average of available temporal neighbors).
        let mut ref_bands = [0.0_f32; SHUTTER_BANDS];
        for (idx, dst) in ref_bands.iter_mut().enumerate() {
            let p_val = prev_bands.as_ref().and_then(|b| b.get(idx)).copied();
            let n_val = next_bands.as_ref().and_then(|b| b.get(idx)).copied();
            *dst = match (p_val, n_val) {
                (Some(a), Some(b)) => 0.5 * (a + b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => cur_bands.get(idx).copied().unwrap_or(0.0),
            };
        }

        let mut band_weights = [0.0_f32; SHUTTER_BANDS];
        let mut band_gains = [1.0_f32; SHUTTER_BANDS];

        if rolling_shutter {
            for ((w_slot, g_slot), (&cur_y, &ref_y)) in band_weights
                .iter_mut()
                .zip(band_gains.iter_mut())
                .zip(cur_bands.iter().zip(ref_bands.iter()))
            {
                let surge = cur_y - ref_y;
                let soft_top = threshold + (threshold * 0.45).max(0.06);
                let det = smoothstep(threshold, soft_top, surge) * sensitivity * mix;
                *w_slot = det;
                *g_slot = safe_clamp_f32(safe_div_f32(ref_y, cur_y.max(1e-4), 1.0), 0.1, 1.0);
            }
        } else {
            let cur_mean = cur_bands.iter().copied().sum::<f32>() / (SHUTTER_BANDS as f32);
            let ref_mean = ref_bands.iter().copied().sum::<f32>() / (SHUTTER_BANDS as f32);
            let surge = cur_mean - ref_mean;
            let soft_top = threshold + (threshold * 0.45).max(0.06);
            let det = smoothstep(threshold, soft_top, surge) * sensitivity * mix;
            let gain = safe_clamp_f32(safe_div_f32(ref_mean, cur_mean.max(1e-4), 1.0), 0.1, 1.0);
            band_weights.fill(det);
            band_gains.fill(gain);
        }

        if band_weights.iter().all(|&w| w <= 1e-6) {
            return output.copy_from(src);
        }

        output.resize_clear(width, height)?;
        let inv_w = safe_div_f32(1.0, width as f32, 0.0);
        let inv_h = safe_div_f32(1.0, height as f32, 0.0);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let band_pos = v * (SHUTTER_BANDS as f32) - 0.5;
            let b0 = safe_clamp_f32(band_pos.floor(), 0.0, (SHUTTER_BANDS - 1) as f32) as usize;
            let b1 = (b0 + 1).min(SHUTTER_BANDS - 1);
            let frac = safe_clamp_f32(band_pos - (b0 as f32), 0.0, 1.0);

            let w0 = band_weights.get(b0).copied().unwrap_or(0.0);
            let w1 = band_weights.get(b1).copied().unwrap_or(0.0);
            let eff_w = w0 + (w1 - w0) * frac;

            let g0 = band_gains.get(b0).copied().unwrap_or(1.0);
            let g1 = band_gains.get(b1).copied().unwrap_or(1.0);
            let eff_gain = g0 + (g1 - g0) * frac;

            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            if eff_w <= 1e-6 {
                for (sp, dst) in src_row.iter().zip(out_row.iter_mut()) {
                    let base = sp.sanitized();
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                }
                return;
            }

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let base = sp.sanitized();
                let u = (x as f32 + 0.5) * inv_w;

                let repaired = match repair_mode {
                    // Exposure attenuation preserves current spatial detail while scaling gain down.
                    3 => Rgba32F::new(
                        (base.r * eff_gain).max(0.0),
                        (base.g * eff_gain).max(0.0),
                        (base.b * eff_gain).max(0.0),
                        base.a,
                    ),
                    // Previous frame preferred.
                    1 => prev
                        .or(next)
                        .map_or(base, |f| f.sample_bilinear(u, v, true).sanitized()),
                    // Next frame preferred.
                    2 => next
                        .or(prev)
                        .map_or(base, |f| f.sample_bilinear(u, v, true).sanitized()),
                    // Blend previous and next frames cleanly.
                    _ => match (prev, next) {
                        (Some(pf), Some(nf)) => {
                            let pa = pf.sample_bilinear(u, v, true).sanitized();
                            let nb = nf.sample_bilinear(u, v, true).sanitized();
                            lerp_rgba(pa, nb, 0.5)
                        }
                        (Some(f), None) | (None, Some(f)) => {
                            f.sample_bilinear(u, v, true).sanitized()
                        }
                        (None, None) => base,
                    },
                };

                let res = lerp_rgba(base, repaired, eff_w);
                *dst = if res.a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    res
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
        TemporalFrame,
    };

    use super::*;

    #[test]
    fn flash_remove_repairs_camera_flash_and_leaves_normal_frames_untouched() {
        let effect = FlashRemoveEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 5.0), None);
        id_p.insert("sensitivity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 5.0), Some(IdentityClip::Source));
        assert!(effect.frames_needed(&id_p, 5.0).is_empty());

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.frames_needed(&active, 10.0), vec![9.0, 11.0]);

        let (w, h) = (32u32, 32u32);
        let mut pool = BufferPool::new();
        let mut prev = pool.acquire(w, h).unwrap();
        let mut next = pool.acquire(w, h).unwrap();
        let mut flashed = pool.acquire(w, h).unwrap();
        prev.pixels_mut().fill(Rgba32F::new(0.18, 0.22, 0.28, 1.0));
        next.pixels_mut().fill(Rgba32F::new(0.20, 0.24, 0.30, 1.0));
        // Rolling-shutter flash hits upper half only (y >= 16).
        for y in 0..h {
            for x in 0..w {
                let px = if y >= h / 2 {
                    Rgba32F::new(1.8, 1.75, 1.7, 1.0)
                } else {
                    Rgba32F::new(0.19, 0.23, 0.29, 1.0)
                };
                flashed.set_pixel(x, y, px);
            }
        }

        let temporal = [
            TemporalFrame {
                time: 9.0,
                frame: &prev,
            },
            TemporalFrame {
                time: 11.0,
                frame: &next,
            },
        ];
        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&flashed),
                    temporal: &temporal,
                    ..Default::default()
                },
                &mut out,
                &active,
                &ctx,
                &mut pool,
            )
            .unwrap();

        // Flashed top half is replaced cleanly near neighbor luminance (~0.23); bottom half stays intact.
        let top = out.get_pixel(16, 28).unwrap();
        let bot = out.get_pixel(16, 4).unwrap();
        assert!(
            top.luma_rec709() < 0.32 && (top.r - 0.19).abs() < 0.05,
            "flashed band should be repaired from neighbors: top={top:?}"
        );
        assert!(
            (bot.r - 0.19).abs() < 1e-4,
            "unaffected lower band should remain untouched: bot={bot:?}"
        );
    }
}
