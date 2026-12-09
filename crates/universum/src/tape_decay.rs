//! **Bulldog Tape Decay** — Analog magnetic tape playback degradation in linear light.
//!
//! Emulates narrowband YCbCr chroma bleed and phase lag, horizontal timebase line jitter,
//! animated tracking interference bands, head-switching edge tear, and deterministic oxide
//! dropout streaks — all resolution-independent and temporally deterministic.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    frame_time_to_key, hash_2d, hash_2d_signed, render_rows_parallel, safe_clamp_f32, safe_div_f32,
    sanitize_f64,
};

/// OpenFX identifier for the Universum Tape Decay effect.
pub const TAPE_DECAY_ID: &str = "br.com.bulldog.complements.universum.tape_decay";

const VIRTUAL_SCANLINES: f32 = 240.0;

/// Resolution-independent analog magnetic tape degradation effect.
#[derive(Debug, Default)]
pub struct TapeDecayEffect;

#[inline]
fn rgb_to_ycbcr_rec709(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) * 0.538_909_24; // 0.5 / (1.0 - 0.0722)
    let cr = (r - y) * 0.635_001_27; // 0.5 / (1.0 - 0.2126)
    (y, cb, cr)
}

#[inline]
fn ycbcr_to_rgb_rec709(y: f32, cb: f32, cr: f32) -> (f32, f32, f32) {
    let r = y + 1.5748 * cr;
    let g = y - 0.187_324_27 * cb - 0.468_124_27 * cr;
    let b = y + 1.8556 * cb;
    (r.max(0.0), g.max(0.0), b.max(0.0))
}

impl EffectPlugin for TapeDecayEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TAPE_DECAY_ID.to_owned(),
            label: "Bulldog Tape Decay".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Resolution-independent analog magnetic tape degradation with YCbCr chroma bleed, horizontal line jitter, tracking bar, head-switching tear, and oxide dropouts.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master wet/dry analog tape degradation mix",
                    0.65,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "chroma_bleed",
                    "Chroma Bleed",
                    "Horizontal narrowband chroma smearing and phase lag",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "line_jitter",
                    "Line Jitter",
                    "Horizontal per-scanline timebase instability",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "tracking_bar",
                    "Tracking Bar",
                    "Strength of animated horizontal tracking interference band",
                    0.4,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "tracking_speed",
                    "Tracking Speed",
                    "Vertical drift speed of the tracking interference band",
                    0.25,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "head_switch",
                    "Head Switch Tear",
                    "Horizontal skew and static near the bottom head-switching edge",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "dropouts",
                    "Tape Dropouts",
                    "Density of horizontal magnetic oxide dropout streaks",
                    0.3,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for tape jitter, tracking noise, and dropouts",
                    1984,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.65, 0.0, 1.0);
        if intensity <= 1e-6 {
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

        let intensity = params.get_double("intensity", 0.65, 0.0, 1.0) as f32;
        let chroma_bleed = params.get_double("chroma_bleed", 0.55, 0.0, 1.0) as f32;
        let line_jitter = params.get_double("line_jitter", 0.35, 0.0, 1.0) as f32;
        let tracking_bar = params.get_double("tracking_bar", 0.4, 0.0, 1.0) as f32;
        let tracking_speed = params.get_double("tracking_speed", 0.25, -2.0, 2.0) as f32;
        let head_switch = params.get_double("head_switch", 0.45, 0.0, 1.0) as f32;
        let dropouts = params.get_double("dropouts", 0.3, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 1984, 0, 999_999) as u64;

        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let frame_key = frame_time_to_key(ctx.frame_time);
        let t = sanitize_f64(ctx.frame_time, 0.0) as f32;
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        // Animated vertical position of tracking interference band in [0, 1).
        let bar_seed_offset = hash_2d(7, 11, 0, seed);
        let bar_pos = (t * tracking_speed * 0.03 + bar_seed_offset).rem_euclid(1.0);

        // Chroma smear half-span and phase delay in normalized U coordinates.
        let chroma_span = chroma_bleed * 0.016;
        let chroma_lag = chroma_bleed * 0.0055;
        let jitter_amp = line_jitter * 0.012;

        // 7-tap normalized weights for smooth horizontal chroma low-pass filter.
        const CHROMA_OFFSETS: [f32; 7] = [-1.0, -0.6667, -0.3333, 0.0, 0.3333, 0.6667, 1.0];
        const CHROMA_WEIGHTS: [f32; 7] = [0.06, 0.12, 0.20, 0.24, 0.20, 0.12, 0.06];

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let v_line = (v * VIRTUAL_SCANLINES).floor() as i32;

            // Per-scanline horizontal timebase jitter: slow tape wobble + crisp line jitter.
            let slow_wobble =
                (v * TAU * 3.0 + t * 0.45 + bar_seed_offset * TAU).sin() * jitter_amp * 0.35;
            let line_noise = hash_2d_signed(13, v_line, frame_key, seed);
            let mut row_shift = slow_wobble + line_noise * jitter_amp;

            // Animated tracking interference band (cyclic distance on [0, 1)).
            let raw_dist = (v - bar_pos).abs();
            let bar_dist = raw_dist.min(1.0 - raw_dist);
            let bar_env = if tracking_bar > 1e-4 {
                let d_norm = bar_dist * 22.0;
                (-d_norm * d_norm).exp() * tracking_bar
            } else {
                0.0
            };
            if bar_env > 1e-4 {
                let bar_tear = hash_2d_signed(29, v_line, frame_key, seed.wrapping_add(73));
                row_shift += bar_tear * bar_env * 0.032;
            }

            // Head-switching distortion zone near the bottom edge (v in [0.0, 0.055]).
            let hs_env = if head_switch > 1e-4 && v < 0.055 {
                let edge_t = safe_clamp_f32((0.055 - v) / 0.055, 0.0, 1.0);
                edge_t * edge_t * head_switch
            } else {
                0.0
            };
            if hs_env > 1e-4 {
                let hs_jit = hash_2d_signed(41, v_line, frame_key, seed.wrapping_add(197));
                row_shift += (0.025 + 0.015 * hs_jit) * hs_env;
            }

            // Subtle scanline luminance ripple.
            let scan_wave =
                1.0 - 0.06 * intensity * (0.5 + 0.5 * (v * VIRTUAL_SCANLINES * TAU).sin());

            // Deterministic horizontal oxide dropout streak parameters for this scanline.
            let dropout_roll = hash_2d(53, v_line, frame_key, seed.wrapping_add(503));
            let has_dropout = dropouts > 1e-4 && dropout_roll < dropouts * 0.14;
            let dropout_start = hash_2d(59, v_line, frame_key, seed.wrapping_add(617));
            let dropout_len = 0.03 + 0.14 * hash_2d(67, v_line, frame_key, seed.wrapping_add(709));
            let dropout_bright = hash_2d(71, v_line, frame_key, seed.wrapping_add(811)) > 0.28;

            let row_start = (y as usize).saturating_mul(w_usize);
            let orig_row = src_pixels.get(row_start..row_start + w_usize);

            for (x, dst_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let u_shifted = safe_clamp_f32(u + row_shift, 0.0, 1.0);

                let orig_px = orig_row
                    .and_then(|r| r.get(x))
                    .copied()
                    .unwrap_or(Rgba32F::TRANSPARENT)
                    .sanitized();

                // Sample shifted luminance pixel in linear space, encode to sRGB for analog YCbCr.
                let luma_lin = src.sample_bilinear(u_shifted, v, true).sanitized();
                let luma_enc = luma_lin.from_linear(ColorSpace::Srgb);
                let (mut y_val, mut cb_val, mut cr_val) =
                    rgb_to_ycbcr_rec709(luma_enc.r, luma_enc.g, luma_enc.b);

                // Narrowband horizontal chroma low-pass blur + phase lag.
                if chroma_bleed > 1e-4 {
                    let mut acc_cb = 0.0_f32;
                    let mut acc_cr = 0.0_f32;
                    let mut acc_w = 0.0_f32;
                    for (&off, &wt) in CHROMA_OFFSETS.iter().zip(CHROMA_WEIGHTS.iter()) {
                        let cu =
                            safe_clamp_f32(u_shifted - chroma_lag + off * chroma_span, 0.0, 1.0);
                        let c_lin = src.sample_bilinear(cu, v, true).sanitized();
                        let c_enc = c_lin.from_linear(ColorSpace::Srgb);
                        let (_, s_cb, s_cr) = rgb_to_ycbcr_rec709(c_enc.r, c_enc.g, c_enc.b);
                        acc_cb += s_cb * wt;
                        acc_cr += s_cr * wt;
                        acc_w += wt;
                    }
                    let inv_aw = safe_div_f32(1.0, acc_w, 1.0);
                    let blurred_cb = acc_cb * inv_aw;
                    let blurred_cr = acc_cr * inv_aw;
                    // Slight chroma desaturation / analog head loss.
                    let chroma_gain = 1.0 - 0.12 * chroma_bleed;
                    cb_val = (cb_val + (blurred_cb - cb_val) * chroma_bleed) * chroma_gain;
                    cr_val = (cr_val + (blurred_cr - cr_val) * chroma_bleed) * chroma_gain;
                }

                // Tracking bar & head-switch snow static spikes (quantized horizontally for analog look).
                let x_cell = (u * 320.0).floor() as i32;
                let static_env = (bar_env + hs_env * 0.85).min(1.0);
                if static_env > 1e-4 {
                    let snow_gate = hash_2d(x_cell, v_line, frame_key, seed.wrapping_add(919));
                    if snow_gate < static_env * 0.45 {
                        let snow_val = hash_2d(
                            x_cell.wrapping_add(17),
                            v_line,
                            frame_key,
                            seed.wrapping_add(977),
                        );
                        y_val = y_val * (1.0 - static_env * 0.7) + snow_val * static_env * 0.9;
                        cb_val *= 1.0 - static_env * 0.8;
                        cr_val *= 1.0 - static_env * 0.8;
                    }
                }

                // Subtle fine analog tape luma hiss.
                let hiss =
                    hash_2d_signed(x_cell, v_line, frame_key, seed.wrapping_add(1091)) * 0.025;
                y_val = safe_clamp_f32(y_val * scan_wave + hiss, 0.0, 1.2);

                // Magnetic oxide dropout streak.
                if has_dropout && u >= dropout_start && u <= dropout_start + dropout_len {
                    let local_t = safe_div_f32(u - dropout_start, dropout_len, 0.0);
                    let streak_env = (1.0 - local_t).powf(0.6) * (0.65 + 0.35 * dropouts);
                    if dropout_bright {
                        y_val = y_val + (0.95 - y_val) * streak_env;
                    } else {
                        y_val *= 1.0 - 0.8 * streak_env;
                    }
                    cb_val *= 1.0 - 0.85 * streak_env;
                    cr_val *= 1.0 - 0.85 * streak_env;
                }

                let (er, eg, eb) = ycbcr_to_rgb_rec709(y_val, cb_val, cr_val);
                let wet_lin = Rgba32F::new(er, eg, eb, luma_lin.a).to_linear(ColorSpace::Srgb);

                // Preserve transparent background cleanly without RGB leakage.
                if orig_px.a <= 1e-6 && wet_lin.a <= 1e-6 {
                    *dst_px = Rgba32F::TRANSPARENT;
                } else {
                    *dst_px = orig_px.lerp(wet_lin, intensity);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32, frame_time: f64) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, width as i32, height as i32),
            rod: RectD::new(0.0, 0.0, f64::from(width), f64::from(height)),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            abort: &ABORT,
            backend: BackendKind::Cpu,
        }
    }

    #[test]
    fn tape_decay_descriptor_and_identity() {
        let effect = TapeDecayEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn tape_decay_is_deterministic_and_chroma_bleeds_sharp_color_edge() {
        let effect = TapeDecayEffect;
        let (w, h) = (64u32, 32u32);
        let mut src = LinearFrame::try_new(w, h).expect("src");
        for y in 0..h {
            for x in 0..w {
                let px = if x < w / 2 {
                    Rgba32F::new(0.9, 0.05, 0.05, 1.0)
                } else {
                    Rgba32F::new(0.05, 0.05, 0.9, 1.0)
                };
                src.set_pixel(x, y, px);
            }
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(1.0));
        params.insert("chroma_bleed", ParamValue::Double(1.0));
        params.insert("line_jitter", ParamValue::Double(0.0));
        params.insert("tracking_bar", ParamValue::Double(0.0));
        params.insert("head_switch", ParamValue::Double(0.0));
        params.insert("dropouts", ParamValue::Double(0.0));

        let mut pool = BufferPool::new();
        let mut out_a = LinearFrame::try_new(w, h).expect("out_a");
        let mut out_b = LinearFrame::try_new(w, h).expect("out_b");

        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_a,
                &params,
                &test_ctx(w, h, 10.0),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_b,
                &params,
                &test_ctx(w, h, 10.0),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());

        // Just to the right of the red->blue boundary, chroma lag/bleed must introduce red energy.
        let right_edge = out_a.get_pixel(w / 2, h / 2).expect("edge px");
        assert!(
            right_edge.r > 0.15,
            "expected chroma bleed across color edge: {right_edge:?}"
        );
    }

    #[test]
    fn tape_decay_handles_hostile_params_and_1x1_frame() {
        let effect = TapeDecayEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(f64::NAN));
        params.insert("chroma_bleed", ParamValue::Double(f64::INFINITY));
        params.insert("tracking_speed", ParamValue::Double(f64::NEG_INFINITY));
        params.insert("head_switch", ParamValue::Double(100.0));
        params.insert("dropouts", ParamValue::Double(100.0));

        let mut tiny = LinearFrame::try_new(1, 1).expect("1x1");
        tiny.set_pixel(0, 0, Rgba32F::new(f32::NAN, 0.5, f32::INFINITY, 1.0));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::single(&tiny),
                &mut out,
                &params,
                &test_ctx(1, 1, f64::NAN),
                &mut pool,
            )
            .expect("1x1 render");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());
    }
}
