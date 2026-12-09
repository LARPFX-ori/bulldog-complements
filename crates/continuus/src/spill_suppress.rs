//! **Bulldog Spill Suppress** — Dedicated linear-light chroma spill suppressor.
//!
//! Neutralizes green, blue, or magenta backing bounce light on foreground subjects while
//! protecting skin tones via balance weighting, restoring Rec.709 luminance, and allowing
//! optional ambient replacement tinting or spill-map inspection.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Continuus Spill Suppress effect.
pub const SPILL_SUPPRESS_ID: &str = "br.com.bulldog.complements.continuus.spill_suppress";

/// Dedicated chroma spill suppressor for green, blue, and magenta backing screens.
#[derive(Debug, Default)]
pub struct SpillSuppressEffect;

#[inline]
fn compute_limit(c1: f32, c2: f32, balance: f32, limit_mode: usize) -> f32 {
    match limit_mode {
        // Gentle: upper channel weighted by balance, protects vivid foreground colors.
        1 => {
            let w1 = c1 * (0.5 + 0.5 * balance);
            let w2 = c2 * (1.0 - 0.5 * balance);
            w1.max(w2).max(c1 * balance + c2 * (1.0 - balance))
        }
        // Aggressive: blends between min and average for stubborn heavy bounce.
        2 => {
            let avg = 0.5 * (c1 + c2);
            let lo = c1.min(c2);
            lo + (avg - lo) * balance
        }
        // Balanced linear average weighted by `balance`.
        _ => c1 * balance + c2 * (1.0 - balance),
    }
}

impl EffectPlugin for SpillSuppressEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SPILL_SUPPRESS_ID.to_owned(),
            label: "Bulldog Spill Suppress".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Neutralizes green, blue, or magenta screen spill in linear light with channel balance control, Rec.709 luminance preservation, and ambient tint replacement."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "screen_color",
                    "Screen Color",
                    "Backing screen hue to suppress",
                    0,
                    &["Green Screen", "Blue Screen", "Magenta Screen"],
                ),
                ParamDescriptor::double(
                    "strength",
                    "Suppression Strength",
                    "Amount of excess screen spill removed (0.0 = off, 1.0 = full clamp)",
                    1.0,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::double(
                    "balance",
                    "Channel Balance",
                    "Weighting between complementary channels (higher protects warm skin tones on green)",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "limit_mode",
                    "Algorithm",
                    "How the spill threshold is derived from complementary channels",
                    0,
                    &["Weighted Average", "Gentle (Max)", "Strong (Min-Blend)"],
                ),
                ParamDescriptor::double(
                    "luma_preserve",
                    "Preserve Luminance",
                    "Restores lost Rec.709 luminance proportionally so despilled edges stay bright",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "replacement_tint",
                    "Replacement Tint",
                    "Ambient neutral or background color injected where spill is removed",
                    [0.52, 0.50, 0.48, 1.0],
                ),
                ParamDescriptor::choice(
                    "output_mode",
                    "Output Mode",
                    "Render despilled image or inspect the extracted spill map",
                    0,
                    &["Despilled Result", "Spill Map Only"],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original source frame",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let output_mode = params.get_choice("output_mode", 0, 2);
        let strength = params.get_double("strength", 1.0, 0.0, 1.5);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if output_mode == 0 && (strength <= 1e-6 || mix <= 1e-6) {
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

        let output_mode = params.get_choice("output_mode", 0, 2);
        let strength = params.get_double("strength", 1.0, 0.0, 1.5) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if output_mode == 0 && (strength <= 1e-6 || mix <= 1e-6) {
            return output.copy_from(src);
        }

        let screen_color = params.get_choice("screen_color", 0, 3);
        let balance = params.get_double("balance", 0.5, 0.0, 1.0) as f32;
        let limit_mode = params.get_choice("limit_mode", 0, 3);
        let luma_preserve = params.get_double("luma_preserve", 1.0, 0.0, 1.0) as f32;
        let tint = params.get_rgba("replacement_tint", [0.52, 0.50, 0.48, 1.0]);

        // Normalize replacement tint to unit Rec.709 luminance so luma restoration is exact.
        let tr = tint[0].max(0.0);
        let tg = tint[1].max(0.0);
        let tb = tint[2].max(0.0);
        let t_luma = 0.2126 * tr + 0.7152 * tg + 0.0722 * tb;
        let (nr, ng, nb) = if t_luma > 1e-5 {
            let inv = safe_div_f32(1.0, t_luma, 1.0);
            (tr * inv, tg * inv, tb * inv)
        } else {
            (1.0, 1.0, 1.0)
        };

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (sp, dst) in src_row.iter().zip(out_row.iter_mut()) {
                let p = sp.sanitized();
                if p.a <= 1e-6 {
                    *dst = if output_mode == 1 {
                        Rgba32F::new(0.0, 0.0, 0.0, 1.0)
                    } else {
                        Rgba32F::TRANSPARENT
                    };
                    continue;
                }

                let r = p.r.max(0.0);
                let g = p.g.max(0.0);
                let b = p.b.max(0.0);
                let orig_luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;

                let (mut dr, mut dg, mut db, spill) = match screen_color {
                    // Blue screen: suppress excess Blue relative to Red/Green.
                    1 => {
                        let lim = compute_limit(r, g, balance, limit_mode);
                        let raw_spill = (b - lim).max(0.0);
                        let rem = (raw_spill * strength).min(b);
                        (r, g, (b - rem).max(0.0), rem)
                    }
                    // Magenta screen: suppress excess Red+Blue above Green.
                    2 => {
                        let m_level = r * balance + b * (1.0 - balance);
                        let raw_spill = (m_level - g).max(0.0);
                        let rem = raw_spill * strength;
                        let r_rem = (rem * balance).min(r);
                        let b_rem = (rem * (1.0 - balance)).min(b);
                        ((r - r_rem).max(0.0), g, (b - b_rem).max(0.0), r_rem + b_rem)
                    }
                    // Green screen (default): suppress excess Green relative to Red/Blue.
                    _ => {
                        let lim = compute_limit(r, b, balance, limit_mode);
                        let raw_spill = (g - lim).max(0.0);
                        let rem = (raw_spill * strength).min(g);
                        (r, (g - rem).max(0.0), b, rem)
                    }
                };

                if output_mode == 1 {
                    let s = safe_clamp_f32(spill, 0.0, 4.0);
                    *dst = Rgba32F::new(s, s, s, 1.0);
                    continue;
                }

                if spill > 1e-6 && luma_preserve > 1e-6 {
                    let new_luma = 0.2126 * dr + 0.7152 * dg + 0.0722 * db;
                    let lost_luma = (orig_luma - new_luma).max(0.0) * luma_preserve;
                    dr += lost_luma * nr;
                    dg += lost_luma * ng;
                    db += lost_luma * nb;
                }

                *dst = Rgba32F::new(
                    p.r + (dr - p.r) * mix,
                    p.g + (dg - p.g) * mix,
                    p.b + (db - p.b) * mix,
                    p.a,
                );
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

    fn mk_ctx(w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn spill_suppress_neutralizes_green_preserves_luma_and_skin_and_respects_identity() {
        let effect = SpillSuppressEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("strength", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(4, 1).unwrap();
        let skin = Rgba32F::new(0.75, 0.38, 0.25, 1.0);
        let green_spill = Rgba32F::new(0.25, 0.65, 0.25, 1.0);
        src.set_pixel(0, 0, skin);
        src.set_pixel(1, 0, green_spill);
        src.set_pixel(2, 0, Rgba32F::TRANSPARENT);
        src.set_pixel(3, 0, Rgba32F::new(0.1, 0.2, 0.8, 1.0));

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("replacement_tint", ParamValue::Rgba([0.5, 0.5, 0.5, 1.0]));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut out,
                &params,
                &mk_ctx(4, 1),
                &mut pool,
            )
            .unwrap();

        // Warm skin tone has G < (R+B)/2 so it remains completely untouched.
        let out_skin = out.get_pixel(0, 0).unwrap();
        assert!((out_skin.r - skin.r).abs() < 1e-5 && (out_skin.g - skin.g).abs() < 1e-5);

        // Green-spilled neutral gray is neutralized to R == G == B while preserving Rec.709 luma.
        let out_clean = out.get_pixel(1, 0).unwrap();
        assert!(
            (out_clean.g - out_clean.r).abs() < 1e-4 && (out_clean.g - out_clean.b).abs() < 1e-4,
            "green spill should neutralize to gray: {out_clean:?}"
        );
        assert!(
            (out_clean.luma_rec709() - green_spill.luma_rec709()).abs() < 1e-4,
            "luma should be preserved: before={} after={}",
            green_spill.luma_rec709(),
            out_clean.luma_rec709()
        );

        // Transparent pixel stays strictly transparent.
        assert_eq!(out.get_pixel(2, 0).unwrap(), Rgba32F::TRANSPARENT);
    }
}
