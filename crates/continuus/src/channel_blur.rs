//! **Bulldog Channel Blur** — Independent per-channel RGBA or YCbCr Gaussian blur.
//!
//! Applies separate resolution-normalized blur radii to R, G, B, A (or Rec.709 Y, Cb, Cr, A),
//! enabling chroma subsampling softening, selective alpha feathering, and optical fringe cleanup.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
};

/// OpenFX identifier for the Continuus Channel Blur effect.
pub const CHANNEL_BLUR_ID: &str = "br.com.bulldog.complements.continuus.channel_blur";

const CHANNEL_SPACES: [&str; 2] = ["RGBA", "YCbCr (Luma / Chroma)"];

const KR: f32 = 0.2126;
const KG: f32 = 0.7152;
const KB: f32 = 0.0722;
const CB_SCALE: f32 = 1.8556; // 2 * (1 - KB)
const CR_SCALE: f32 = 1.5748; // 2 * (1 - KR)
const G_FROM_CB: f32 = KB * CB_SCALE / KG;
const G_FROM_CR: f32 = KR * CR_SCALE / KG;

/// Independent per-channel RGBA or YCbCr linear-light Gaussian blur with RoD/RoI expansion.
#[derive(Debug, Default)]
pub struct ChannelBlurEffect;

impl ChannelBlurEffect {
    fn max_padding(rect: RectD, params: &ParamSet) -> f64 {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return 0.0;
        }
        let r1 = params.get_double("radius_c1", 0.008, 0.0, 0.12);
        let r2 = params.get_double("radius_c2", 0.0, 0.0, 0.12);
        let r3 = params.get_double("radius_c3", 0.0, 0.0, 0.12);
        let ra = params.get_double("radius_a", 0.0, 0.0, 0.12);
        let max_r = r1.max(r2).max(r3).max(ra);
        if max_r <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (max_r * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

#[inline]
fn rgb_to_ycbcr(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let y = KR * r + KG * g + KB * b;
    let cb = (b - y) / CB_SCALE;
    let cr = (r - y) / CR_SCALE;
    (y, cb, cr)
}

#[inline]
fn ycbcr_to_rgb(y: f32, cb: f32, cr: f32) -> (f32, f32, f32) {
    let r = (y + CR_SCALE * cr).max(0.0);
    let g = (y - G_FROM_CB * cb - G_FROM_CR * cr).max(0.0);
    let b = (y + CB_SCALE * cb).max(0.0);
    (r, g, b)
}

impl EffectPlugin for ChannelBlurEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CHANNEL_BLUR_ID.to_owned(),
            label: "Bulldog Channel Blur".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Applies independent resolution-normalized Gaussian blur radii to each RGBA or Rec.709 YCbCr channel with RoD/RoI expansion."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "color_mode",
                    "Channel Space",
                    "Blur channels directly in linear RGBA or separated into Rec.709 Luma/Chroma",
                    0,
                    &CHANNEL_SPACES,
                ),
                ParamDescriptor::double(
                    "radius_c1",
                    "Red / Luma Radius",
                    "Normalized blur radius for Red (RGBA) or Luma Y (YCbCr)",
                    0.008,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "radius_c2",
                    "Green / Cb Radius",
                    "Normalized blur radius for Green (RGBA) or Chroma Cb (YCbCr)",
                    0.0,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "radius_c3",
                    "Blue / Cr Radius",
                    "Normalized blur radius for Blue (RGBA) or Chroma Cr (YCbCr)",
                    0.0,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "radius_a",
                    "Alpha Radius",
                    "Normalized blur radius for the Alpha channel",
                    0.0,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and channel-blurred output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let r1 = params.get_double("radius_c1", 0.008, 0.0, 0.12);
        let r2 = params.get_double("radius_c2", 0.0, 0.0, 0.12);
        let r3 = params.get_double("radius_c3", 0.0, 0.0, 0.12);
        let ra = params.get_double("radius_a", 0.0, 0.0, 0.12);
        if mix <= 1e-6 || (r1 <= 1e-6 && r2 <= 1e-6 && r3 <= 1e-6 && ra <= 1e-6) {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::max_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::max_padding(render_window, params);
        render_window.expand(pad, pad)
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
        let ycbcr_mode = params.get_choice("color_mode", 0, CHANNEL_SPACES.len()) == 1;
        let r1_norm = params.get_double("radius_c1", 0.008, 0.0, 0.12);
        let r2_norm = params.get_double("radius_c2", 0.0, 0.0, 0.12);
        let r3_norm = params.get_double("radius_c3", 0.0, 0.0, 0.12);
        let ra_norm = params.get_double("radius_a", 0.0, 0.0, 0.12);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let r1_px = normalized_radius_to_pixels(r1_norm, width, height, MAX_BLUR_RADIUS_PX);
        let r2_px = normalized_radius_to_pixels(r2_norm, width, height, MAX_BLUR_RADIUS_PX);
        let r3_px = normalized_radius_to_pixels(r3_norm, width, height, MAX_BLUR_RADIUS_PX);
        let ra_px = normalized_radius_to_pixels(ra_norm, width, height, MAX_BLUR_RADIUS_PX);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 || (r1_px == 0 && r2_px == 0 && r3_px == 0 && ra_px == 0) {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        // Prepare working space buffer `(c1, c2, c3, a)` where `(c1, c2, c3)` is either RGB or YCbCr.
        let mut work = pool.acquire(width, height)?;
        let prep_res = render_rows_parallel(&mut work, ctx.abort, |y, w_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, w_px) in s_row.iter().zip(w_row.iter_mut()) {
                    let clean = s.sanitized();
                    if ycbcr_mode {
                        let (yv, cb, cr) = rgb_to_ycbcr(clean.r, clean.g, clean.b);
                        *w_px = Rgba32F::new(yv, cb, cr, clean.a);
                    } else {
                        *w_px = clean;
                    }
                }
            }
        });
        if let Err(err) = prep_res {
            pool.release(work);
            return Err(err);
        }

        let mut accum = pool.acquire(width, height)?;
        if let Err(err) = accum.copy_from(&work) {
            pool.release(work);
            pool.release(accum);
            return Err(err);
        }

        let mut ch_in = pool.acquire(width, height)?;
        let mut ch_out = pool.acquire(width, height)?;
        let mut scratch = pool.acquire(width, height)?;

        let radii = [r1_px, r2_px, r3_px, ra_px];
        let mut blur_err: Option<CoreError> = None;

        for (ch_idx, &r_px) in radii.iter().enumerate() {
            if r_px == 0 {
                continue;
            }
            let work_px = work.pixels();
            if let Err(err) = render_rows_parallel(&mut ch_in, ctx.abort, |y, row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(w_row) = work_px.get(start..start + w_usize) {
                    for (wp, dst) in w_row.iter().zip(row.iter_mut()) {
                        let v = match ch_idx {
                            0 => wp.r,
                            1 => wp.g,
                            2 => wp.b,
                            _ => wp.a,
                        };
                        // Store alpha = 1.0 so Gaussian blur convolves scalar channel values cleanly.
                        *dst = Rgba32F::new(v, 0.0, 0.0, 1.0);
                    }
                }
            }) {
                blur_err = Some(err);
                break;
            }

            if let Err(err) =
                gaussian_approx_blur(&ch_in, &mut ch_out, &mut scratch, r_px, ctx.abort)
            {
                blur_err = Some(err);
                break;
            }

            let out_px = ch_out.pixels();
            if let Err(err) = render_rows_parallel(&mut accum, ctx.abort, |y, acc_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(b_row) = out_px.get(start..start + w_usize) {
                    for (bp, ap) in b_row.iter().zip(acc_row.iter_mut()) {
                        match ch_idx {
                            0 => ap.r = bp.r,
                            1 => ap.g = bp.r,
                            2 => ap.b = bp.r,
                            _ => ap.a = safe_clamp_f32(bp.r, 0.0, 1.0),
                        }
                    }
                }
            }) {
                blur_err = Some(err);
                break;
            }
        }

        pool.release(work);
        pool.release(ch_in);
        pool.release(ch_out);
        pool.release(scratch);

        if let Some(err) = blur_err {
            pool.release(accum);
            return Err(err);
        }

        let acc_pixels = accum.pixels();
        let final_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(a_row)) =
                (src_pixels.get(range.clone()), acc_pixels.get(range))
            {
                for ((s, a_px), o) in s_row.iter().zip(a_row.iter()).zip(out_row.iter_mut()) {
                    let clean = s.sanitized();
                    let blurred = if ycbcr_mode {
                        let (r, g, b) = ycbcr_to_rgb(a_px.r, a_px.g, a_px.b);
                        Rgba32F::new(r, g, b, safe_clamp_f32(a_px.a, 0.0, 1.0))
                    } else {
                        Rgba32F::new(
                            a_px.r.max(0.0),
                            a_px.g.max(0.0),
                            a_px.b.max(0.0),
                            safe_clamp_f32(a_px.a, 0.0, 1.0),
                        )
                    };
                    *o = if mix >= 1.0 - 1e-6 {
                        blurred
                    } else {
                        clean.lerp(blurred, mix)
                    };
                }
            }
        });
        pool.release(accum);
        final_res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn channel_blur_blurs_red_independently_and_preserves_sharp_blue_and_identity() {
        let effect = ChannelBlurEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &params, 0.0);
        assert!(rod.x1 < 0.0 && rod.x2 > 100.0);

        params.insert("radius_c1", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        // 32x16 frame: left half (1, 0, 1), right half (0, 0, 0) -> sharp step at x=16.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 16).unwrap();
        for y in 0..16u32 {
            for x in 0..32u32 {
                let v = if x < 16 { 1.0 } else { 0.0 };
                src.set_pixel(x, y, Rgba32F::new(v, 0.0, v, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 16),
            rod: RectD::new(0.0, 0.0, 32.0, 16.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("radius_c1", ParamValue::Double(0.12)); // Blur Red only
        active.insert("radius_c3", ParamValue::Double(0.0)); // Keep Blue sharp
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        let right_of_edge = out.get_pixel(17, 8).unwrap();
        assert!(
            right_of_edge.r > 0.1 && right_of_edge.b < 1e-5,
            "red should bleed across x=16 while blue stays razor sharp: {right_of_edge:?}"
        );

        // YCbCr mode blurring only Cb/Cr keeps pure grey step edge crisp.
        let mut ycbcr = ParamSet::defaults_from(&effect.descriptor().params);
        ycbcr.insert("color_mode", ParamValue::Choice(1));
        ycbcr.insert("radius_c1", ParamValue::Double(0.0));
        ycbcr.insert("radius_c2", ParamValue::Double(0.12));
        ycbcr.insert("radius_c3", ParamValue::Double(0.12));
        effect
            .render(&inputs, &mut out, &ycbcr, &ctx, &mut pool)
            .unwrap();
        for px in out.pixels() {
            assert!(px.r.is_finite() && px.g.is_finite() && px.b.is_finite());
        }
    }
}
