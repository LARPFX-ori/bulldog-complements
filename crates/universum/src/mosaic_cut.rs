//! **Bulldog Mosaic Cut** — Resolution-independent growing/shrinking color block transition.
//!
//! Pixelates `SourceFrom` into increasingly large blocks up to the midpoint (`Transition = 0.5`),
//! smoothly swaps/blends with optional deterministic block color accents, and resolves crisply
//! into `SourceTo` at `Transition = 1.0`.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    hash_2d_signed, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Mosaic Cut transition.
pub const MOSAIC_CUT_ID: &str = "br.com.bulldog.complements.universum.mosaic_cut";

/// Spatial mosaic block quantization transition.
#[derive(Debug, Default)]
pub struct MosaicCutTransition;

impl EffectPlugin for MosaicCutTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MOSAIC_CUT_ID.to_owned(),
            label: "Bulldog Mosaic Cut".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Resolution-independent mosaic block transition that coarsens pixels toward the cut midpoint with optional block tint variation before resolving cleanly into the incoming clip."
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
                    "max_block_size",
                    "Peak Block Size",
                    "Maximum mosaic tile size at the midpoint, normalized to the shorter frame dimension",
                    0.09,
                    0.005,
                    0.35,
                ),
                ParamDescriptor::double(
                    "color_variation",
                    "Color Accent",
                    "Deterministic per-tile exposure/hue sparkle peaking at the transition midpoint",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "tile_stagger",
                    "Tile Stagger",
                    "Randomizes individual tile swap timing around the midpoint for a playful mosaic reveal",
                    0.35,
                    0.0,
                    0.8,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for per-tile swap order and color variation",
                    303,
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

        let max_block = params.get_double("max_block_size", 0.09, 0.005, 0.35) as f32;
        let color_var = params.get_double("color_variation", 0.25, 0.0, 1.0) as f32;
        let stagger = params.get_double("tile_stagger", 0.35, 0.0, 0.8) as f32;
        let seed = params.get_int("seed", 303, 0, 999_999) as u64;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        let min_dim = width.min(height).max(1) as f32;
        let bell = safe_clamp_f32((t * PI).sin(), 0.0, 1.0);
        // Smooth square-root-like ramp so blocks become visible quickly and resolve sharply.
        let block_px = (max_block * min_dim * bell.powf(0.85)).max(1.0);
        let inv_block = safe_div_f32(1.0, block_px, 1.0);

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let cell_y = ((y as f32) * inv_block).floor() as i32;
            let center_y = ((cell_y as f32 + 0.5) * block_px).clamp(0.0, (height - 1) as f32);
            let vc = (center_y + 0.5) * inv_h;

            for (x, dst_px) in out_row.iter_mut().enumerate() {
                let cell_x = ((x as f32) * inv_block).floor() as i32;
                let center_x = ((cell_x as f32 + 0.5) * block_px).clamp(0.0, (width - 1) as f32);
                let uc = (center_x + 0.5) * inv_w;

                // Per-tile staggered dissolve threshold around t = 0.5.
                let cell_rand = hash_2d(cell_x, cell_y, 0, seed);
                let tile_center = 0.5 + (cell_rand - 0.5) * stagger;
                let half_blend = 0.12_f32;
                let tile_mix = safe_clamp_f32(
                    safe_div_f32(t - (tile_center - half_blend), 2.0 * half_blend, 0.5),
                    0.0,
                    1.0,
                );
                let smooth_mix = tile_mix * tile_mix * (3.0 - 2.0 * tile_mix);

                // Sample 4-point sub-grid average inside the mosaic cell for clean anti-aliased block color.
                let du = (block_px * 0.25) * inv_w;
                let dv = (block_px * 0.25) * inv_h;
                let sample_avg = |img: &LinearFrame| -> Rgba32F {
                    if block_px <= 1.5 {
                        img.sample_bilinear(
                            (x as f32 + 0.5) * inv_w,
                            (y as f32 + 0.5) * inv_h,
                            true,
                        )
                        .sanitized()
                        .premultiply()
                    } else {
                        let s0 = img
                            .sample_bilinear(uc - du, vc - dv, true)
                            .sanitized()
                            .premultiply();
                        let s1 = img
                            .sample_bilinear(uc + du, vc - dv, true)
                            .sanitized()
                            .premultiply();
                        let s2 = img
                            .sample_bilinear(uc - du, vc + dv, true)
                            .sanitized()
                            .premultiply();
                        let s3 = img
                            .sample_bilinear(uc + du, vc + dv, true)
                            .sanitized()
                            .premultiply();
                        Rgba32F::new(
                            0.25 * (s0.r + s1.r + s2.r + s3.r),
                            0.25 * (s0.g + s1.g + s2.g + s3.g),
                            0.25 * (s0.b + s1.b + s2.b + s3.b),
                            0.25 * (s0.a + s1.a + s2.a + s3.a),
                        )
                    }
                };

                let p_from = sample_avg(from);
                let p_to = sample_avg(to);
                let mut mixed = p_from.lerp(p_to, smooth_mix).unpremultiply();

                if color_var > 1e-4 && mixed.a > 1e-6 {
                    let accent_env = bell * bell * color_var;
                    let dr = 1.0
                        + hash_2d_signed(cell_x, cell_y, 1, seed.wrapping_add(19))
                            * 0.45
                            * accent_env;
                    let dg = 1.0
                        + hash_2d_signed(cell_x, cell_y, 2, seed.wrapping_add(47))
                            * 0.45
                            * accent_env;
                    let db = 1.0
                        + hash_2d_signed(cell_x, cell_y, 3, seed.wrapping_add(83))
                            * 0.45
                            * accent_env;
                    mixed = Rgba32F::new(
                        (mixed.r * dr).max(0.0),
                        (mixed.g * dg).max(0.0),
                        (mixed.b * db).max(0.0),
                        mixed.a,
                    );
                }

                *dst_px = mixed;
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
            frame_time: 1.0,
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
    fn mosaic_cut_identity_determinism_and_uniform_blocks() {
        let effect = MosaicCutTransition;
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

        let (w, h) = (40u32, 40u32);
        let mut from = LinearFrame::try_new(w, h).expect("from");
        let mut to = LinearFrame::try_new(w, h).expect("to");
        for y in 0..h {
            for x in 0..w {
                from.set_pixel(x, y, Rgba32F::new((x as f32) / 40.0, 0.2, 0.6, 1.0));
                to.set_pixel(x, y, Rgba32F::new(0.8, (y as f32) / 40.0, 0.1, 1.0));
            }
        }

        params.insert("Transition", ParamValue::Double(0.5));
        params.insert("max_block_size", ParamValue::Double(0.25));
        let mut out_a = LinearFrame::try_new(w, h).expect("out_a");
        let mut out_b = LinearFrame::try_new(w, h).expect("out_b");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out_a,
                &params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out_b,
                &params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());
        // Neighboring pixels inside the first 10x10 mosaic tile share the exact same block color.
        assert_eq!(out_a.get_pixel(1, 1), out_a.get_pixel(4, 4));
    }

    #[test]
    fn mosaic_cut_handles_hostile_1x1() {
        let effect = MosaicCutTransition;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.5));
        params.insert("max_block_size", ParamValue::Double(f64::NAN));
        params.insert("tile_stagger", ParamValue::Double(f64::INFINITY));

        let mut from = LinearFrame::try_new(1, 1).expect("from");
        let mut to = LinearFrame::try_new(1, 1).expect("to");
        from.set_pixel(0, 0, Rgba32F::new(f32::NAN, 0.5, 0.2, 1.0));
        to.set_pixel(0, 0, Rgba32F::new(0.1, f32::INFINITY, 0.3, 1.0));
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
