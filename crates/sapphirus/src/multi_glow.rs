//! **Bulldog Multi-Stage Glow** — Physical multi-octave HDR optical bloom in linear light.
//!
//! Extracts highlights with a smooth quadratic threshold knee, accumulates 4 geometric
//! blur octaves (`1x`, `2x`, `4x`, `8x`) with separable anisotropic horizontal/vertical spread,
//! applies dual core-to-halo tinting, chromatic fringe dispersion, saturation control, and
//! composites via Add, Screen, Soft Filmic Add, or Glow Only.

use bulldog_core::dsp::MAX_BLUR_RADIUS_PX;
use bulldog_core::{
    AbortCheck, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs,
    Rgba32F, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Multi-Stage Glow effect.
pub const MULTI_GLOW_ID: &str = "br.com.bulldog.complements.sapphirus.multi_glow";

const BLEND_MODES: [&str; 4] = ["Add", "Screen", "Soft Filmic Add", "Glow Only"];

/// Multi-octave physical HDR bloom with anisotropic spread and chromatic fringe.
#[derive(Debug, Default)]
pub struct MultiGlowEffect;

#[inline]
fn add_rgba(a: Rgba32F, b: Rgba32F) -> Rgba32F {
    Rgba32F::new(a.r + b.r, a.g + b.g, a.b + b.b, a.a + b.a)
}

#[inline]
fn scale_rgba(a: Rgba32F, k: f32) -> Rgba32F {
    Rgba32F::new(a.r * k, a.g * k, a.b * k, a.a * k)
}

fn box_pass_h(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius: u32,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width() as usize;
    if width == 0 {
        return Ok(());
    }
    if radius == 0 {
        return dst.copy_from(src);
    }
    let r = radius as usize;
    let inv_k = 1.0 / ((r.saturating_mul(2).saturating_add(1)) as f32);
    let max_x = width.saturating_sub(1);

    render_rows_parallel(dst, abort, |y, dst_row| {
        let Some(src_row) = src.row(y) else {
            return;
        };
        let Some(&first) = src_row.first() else {
            return;
        };
        let Some(&last) = src_row.last() else {
            return;
        };
        let mut acc = scale_rgba(first, (r + 1) as f32);
        for i in 1..=r {
            let p = src_row.get(i.min(max_x)).copied().unwrap_or(last);
            acc = add_rgba(acc, p);
        }
        for (x, out) in dst_row.iter_mut().enumerate() {
            *out = scale_rgba(acc, inv_k);
            let add_idx = x.saturating_add(r + 1).min(max_x);
            let sub_idx = x.saturating_sub(r);
            let p_add = src_row.get(add_idx).copied().unwrap_or(last);
            let p_sub = src_row.get(sub_idx).copied().unwrap_or(first);
            acc = Rgba32F::new(
                acc.r + p_add.r - p_sub.r,
                acc.g + p_add.g - p_sub.g,
                acc.b + p_add.b - p_sub.b,
                acc.a + p_add.a - p_sub.a,
            );
        }
    })
}

fn box_pass_v(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius: u32,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width() as usize;
    let height = src.height() as usize;
    if width == 0 || height == 0 {
        return Ok(());
    }
    if radius == 0 {
        return dst.copy_from(src);
    }
    let r = radius as usize;
    let inv_k = 1.0 / ((r.saturating_mul(2).saturating_add(1)) as f32);
    let max_y = height.saturating_sub(1);
    let src_px = src.pixels();
    let dst_px = dst.pixels_mut();

    // Process independent column chunks with zero per-pixel allocation.
    for x in 0..width {
        if (x & 63) == 0 && abort.is_aborted() {
            return Err(CoreError::Aborted);
        }
        let first = src_px.get(x).copied().unwrap_or(Rgba32F::TRANSPARENT);
        let last = src_px
            .get(max_y.saturating_mul(width).saturating_add(x))
            .copied()
            .unwrap_or(Rgba32F::TRANSPARENT);
        let mut acc = scale_rgba(first, (r + 1) as f32);
        for i in 1..=r {
            let sy = i.min(max_y);
            let p = src_px
                .get(sy.saturating_mul(width).saturating_add(x))
                .copied()
                .unwrap_or(last);
            acc = add_rgba(acc, p);
        }
        for y in 0..height {
            if let Some(slot) = dst_px.get_mut(y.saturating_mul(width).saturating_add(x)) {
                *slot = scale_rgba(acc, inv_k);
            }
            let add_y = y.saturating_add(r + 1).min(max_y);
            let sub_y = y.saturating_sub(r);
            let p_add = src_px
                .get(add_y.saturating_mul(width).saturating_add(x))
                .copied()
                .unwrap_or(last);
            let p_sub = src_px
                .get(sub_y.saturating_mul(width).saturating_add(x))
                .copied()
                .unwrap_or(first);
            acc = Rgba32F::new(
                acc.r + p_add.r - p_sub.r,
                acc.g + p_add.g - p_sub.g,
                acc.b + p_add.b - p_sub.b,
                acc.a + p_add.a - p_sub.a,
            );
        }
    }
    Ok(())
}

/// Anisotropic 2-pass separable box blur (fast smooth Gaussian approximation for pyramid stages).
fn anisotropic_blur(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    scratch: &mut LinearFrame,
    rx: u32,
    ry: u32,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let rx_c = rx.min(MAX_BLUR_RADIUS_PX);
    let ry_c = ry.min(MAX_BLUR_RADIUS_PX);
    if rx_c == 0 && ry_c == 0 {
        return dst.copy_from(src);
    }
    dst.copy_from(src)?;
    scratch.resize_clear(src.width(), src.height())?;
    for _ in 0..2 {
        if abort.is_aborted() {
            return Err(CoreError::Aborted);
        }
        box_pass_h(dst, scratch, rx_c, abort)?;
        box_pass_v(scratch, dst, ry_c, abort)?;
    }
    Ok(())
}

impl MultiGlowEffect {
    fn radius_padding(rect: RectD, params: &ParamSet) -> f64 {
        let intensity = params.get_double("intensity", 1.1, 0.0, 5.0);
        let radius = params.get_double("radius", 0.032, 0.0, 0.20);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let mode = params.get_choice("blend_mode", 0, BLEND_MODES.len());
        if mode != 3 && (intensity <= 1e-6 || radius <= 1e-6 || mix <= 1e-6) {
            return 0.0;
        }
        let aspect = params.get_double("aspect_ratio", 1.0, 0.25, 4.0);
        let max_axis = aspect.max(1.0 / aspect).min(4.0);
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (radius * ref_dim * 3.2 * max_axis).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

impl EffectPlugin for MultiGlowEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MULTI_GLOW_ID.to_owned(),
            label: "Bulldog Multi-Stage Glow".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Physical 4-octave HDR optical bloom in linear light with smooth threshold knee, anisotropic aspect ratio, dual core/halo tinting, and chromatic fringe dispersion.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Linear luminance threshold where optical bloom emission begins",
                    0.55,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "soft_knee",
                    "Soft Knee",
                    "Smooth transition band around the highlight threshold",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master optical emission gain across all bloom stages",
                    1.1,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Spread Radius",
                    "Base multi-octave bloom spread normalized to the shorter frame dimension",
                    0.032,
                    0.0,
                    0.20,
                ),
                ParamDescriptor::double(
                    "falloff",
                    "Halo Falloff",
                    "Energy decay across wide octaves (low = wide dreamy veil, high = tight neon core)",
                    0.55,
                    0.15,
                    0.95,
                ),
                ParamDescriptor::double(
                    "aspect_ratio",
                    "Aspect Ratio",
                    "Anamorphic stretch (>1.0 stretches horizontally, <1.0 stretches vertically)",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::double(
                    "chroma_spread",
                    "Chromatic Fringe",
                    "Radial RGB dispersion applied to the glowing halo",
                    0.15,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "saturation",
                    "Glow Saturation",
                    "Color saturation of emitted bloom (0 = monochrome, 1 = natural, 2 = vivid)",
                    1.1,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "core_tint",
                    "Core Tint",
                    "Color multiplier applied to tight inner bloom stages",
                    [1.0, 0.98, 0.92, 1.0],
                ),
                ParamDescriptor::rgba(
                    "halo_tint",
                    "Halo Tint",
                    "Color multiplier applied to wide outer bloom stages",
                    [0.95, 0.72, 0.55, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How multi-stage bloom composites onto the source frame",
                    0,
                    &BLEND_MODES,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Wet/dry master blend",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::radius_padding(src_rod, params);
        if pad > 0.0 {
            src_rod.expand(pad, pad)
        } else {
            src_rod
        }
    }

    fn regions_of_interest(
        &self,
        requested_roi: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::radius_padding(requested_roi, params);
        if pad > 0.0 {
            requested_roi.expand(pad, pad)
        } else {
            requested_roi
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.1, 0.0, 5.0);
        let radius = params.get_double("radius", 0.032, 0.0, 0.20);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let mode = params.get_choice("blend_mode", 0, BLEND_MODES.len());
        if mode != 3 && (intensity <= 1e-6 || radius <= 1e-6 || mix <= 1e-6) {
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
        let src = inputs.source.ok_or(CoreError::MissingInputClip("Source"))?;
        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidDimensions { width, height });
        }

        let threshold = params.get_double("threshold", 0.55, 0.0, 4.0) as f32;
        let soft_knee = params.get_double("soft_knee", 0.25, 0.0, 1.0) as f32;
        let intensity = params.get_double("intensity", 1.1, 0.0, 5.0) as f32;
        let radius_norm = params.get_double("radius", 0.032, 0.0, 0.20);
        let falloff = params.get_double("falloff", 0.55, 0.15, 0.95) as f32;
        let aspect = params.get_double("aspect_ratio", 1.0, 0.25, 4.0) as f32;
        let chroma_spread = params.get_double("chroma_spread", 0.15, 0.0, 1.0) as f32;
        let saturation = params.get_double("saturation", 1.1, 0.0, 2.0) as f32;
        let core_tint = params.get_rgba("core_tint", [1.0, 0.98, 0.92, 1.0]);
        let halo_tint = params.get_rgba("halo_tint", [0.95, 0.72, 0.55, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, BLEND_MODES.len());
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        if blend_mode != 3 && (intensity <= 1e-6 || radius_norm <= 1e-6 || mix <= 1e-6) {
            return output.copy_from(src);
        }

        // Step 1: Smooth quadratic soft-knee HDR highlight extraction in premultiplied linear.
        let mut bright = pool.acquire(width, height)?;
        let knee = (threshold * soft_knee).max(1e-4);
        render_rows_parallel(&mut bright, ctx.abort, |y, row| {
            let Some(src_row) = src.row(y) else {
                return;
            };
            for (dst_px, s) in row.iter_mut().zip(src_row.iter()) {
                let p = s.premultiply();
                let luma = p.luma_rec709().max(0.0);
                let soft = safe_clamp_f32(luma - threshold + knee, 0.0, 2.0 * knee);
                let soft_contrib = (soft * soft) / (4.0 * knee);
                let excess = (luma - threshold).max(soft_contrib);
                let gain = if luma > 1e-6 {
                    safe_div_f32(excess, luma, 0.0)
                } else {
                    0.0
                };
                if gain > 1e-6 {
                    let mut r = p.r * gain;
                    let mut g = p.g * gain;
                    let mut b = p.b * gain;
                    let gl = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    r = (gl + (r - gl) * saturation).max(0.0);
                    g = (gl + (g - gl) * saturation).max(0.0);
                    b = (gl + (b - gl) * saturation).max(0.0);
                    *dst_px = Rgba32F::new(r, g, b, p.a * gain.min(1.0));
                } else {
                    *dst_px = Rgba32F::TRANSPARENT;
                }
            }
        })?;

        // Step 2: 4 geometric blur octaves accumulated into `accum` with core->halo tinting.
        let base_r = (normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX)
            as f32)
            .max(1.0);
        let scales: [f32; 4] = [0.35, 0.85, 1.85, 3.60];
        let mut weights = [0.0_f32; 4];
        let mut w_total = 0.0_f32;
        for (i, slot) in weights.iter_mut().enumerate() {
            let wt = (1.0 - falloff * 0.72).powi(i as i32);
            *slot = wt;
            w_total += wt;
        }
        let inv_w_total = safe_div_f32(1.0, w_total, 1.0);

        let mut accum = pool.acquire(width, height)?;
        accum.pixels_mut().fill(Rgba32F::TRANSPARENT);
        let mut stage_buf = pool.acquire(width, height)?;
        let mut scratch = pool.acquire(width, height)?;

        let aspect_x = aspect.sqrt();
        let aspect_y = safe_div_f32(1.0, aspect_x, 1.0);

        for (idx, (&sc, &wt)) in scales.iter().zip(weights.iter()).enumerate() {
            if ctx.abort.is_aborted() {
                pool.release(bright);
                pool.release(accum);
                pool.release(stage_buf);
                pool.release(scratch);
                return Err(CoreError::Aborted);
            }
            let rx = ((base_r * sc * aspect_x).round() as u32).clamp(1, MAX_BLUR_RADIUS_PX);
            let ry = ((base_r * sc * aspect_y).round() as u32).clamp(1, MAX_BLUR_RADIUS_PX);
            anisotropic_blur(&bright, &mut stage_buf, &mut scratch, rx, ry, ctx.abort)?;

            let stage_t = (idx as f32) / 3.0;
            let tr = core_tint[0] + (halo_tint[0] - core_tint[0]) * stage_t;
            let tg = core_tint[1] + (halo_tint[1] - core_tint[1]) * stage_t;
            let tb = core_tint[2] + (halo_tint[2] - core_tint[2]) * stage_t;
            let norm_w = wt * inv_w_total * intensity;

            let stage_ref = &stage_buf;
            render_rows_parallel(&mut accum, ctx.abort, |y, acc_row| {
                let Some(st_row) = stage_ref.row(y) else {
                    return;
                };
                for (a, s) in acc_row.iter_mut().zip(st_row.iter()) {
                    a.r += s.r * tr * norm_w;
                    a.g += s.g * tg * norm_w;
                    a.b += s.b * tb * norm_w;
                    a.a = (a.a + s.a * norm_w).min(1.0);
                }
            })?;
        }

        // Step 3: Optional radial chromatic fringe on the bloom + final linear composite.
        output.resize_clear(width, height)?;
        let wf = width as f32;
        let hf = height as f32;
        let max_x = width.saturating_sub(1);
        let max_y = height.saturating_sub(1);
        let fringe_scale = chroma_spread * 0.025;
        let accum_ref = &accum;

        render_rows_parallel(output, ctx.abort, |y, dst_row| {
            let Some(src_row) = src.row(y) else {
                return;
            };
            let v = safe_div_f32(y as f32 + 0.5, hf, 0.5);
            let dy = v - 0.5;

            for (x_idx, dst_px) in dst_row.iter_mut().enumerate() {
                let x = x_idx as u32;
                let s = src_row.get(x_idx).copied().unwrap_or(Rgba32F::TRANSPARENT);

                let g_px = if fringe_scale > 1e-5 {
                    let u = safe_div_f32(x as f32 + 0.5, wf, 0.5);
                    let dx = u - 0.5;
                    let sample_at = |sx: f32, sy: f32| -> Rgba32F {
                        let ix = (safe_clamp_f32(sx, 0.0, 1.0) * (max_x as f32)).round() as u32;
                        let iy = (safe_clamp_f32(sy, 0.0, 1.0) * (max_y as f32)).round() as u32;
                        accum_ref
                            .get_pixel(ix.min(max_x), iy.min(max_y))
                            .unwrap_or(Rgba32F::TRANSPARENT)
                    };
                    let pr = sample_at(u - dx * fringe_scale, v - dy * fringe_scale);
                    let pg = accum_ref.get_pixel(x, y).unwrap_or(Rgba32F::TRANSPARENT);
                    let pb = sample_at(u + dx * fringe_scale, v + dy * fringe_scale);
                    Rgba32F::new(pr.r, pg.g, pb.b, pg.a)
                } else {
                    accum_ref.get_pixel(x, y).unwrap_or(Rgba32F::TRANSPARENT)
                };

                let wet = match blend_mode {
                    // Add
                    0 => Rgba32F::new(
                        (s.r + g_px.r).max(0.0),
                        (s.g + g_px.g).max(0.0),
                        (s.b + g_px.b).max(0.0),
                        safe_clamp_f32(s.a + g_px.a * (1.0 - s.a), 0.0, 1.0),
                    ),
                    // Screen (highlight-preserving)
                    1 => {
                        let scr = |a: f32, b: f32| -> f32 {
                            let ca = a.max(0.0);
                            let cb = b.max(0.0);
                            if ca <= 1.0 && cb <= 1.0 {
                                1.0 - (1.0 - ca) * (1.0 - cb)
                            } else {
                                ca.max(cb) + (ca.min(cb) * 0.25)
                            }
                        };
                        Rgba32F::new(
                            scr(s.r, g_px.r),
                            scr(s.g, g_px.g),
                            scr(s.b, g_px.b),
                            safe_clamp_f32(s.a + g_px.a * (1.0 - s.a), 0.0, 1.0),
                        )
                    }
                    // Soft Filmic Add (shoulder compression prevents clipping harsh white cores)
                    2 => {
                        let soft_add = |a: f32, b: f32| -> f32 {
                            let ca = a.max(0.0);
                            let cb = b.max(0.0);
                            ca + cb / (1.0 + ca * 0.65)
                        };
                        Rgba32F::new(
                            soft_add(s.r, g_px.r),
                            soft_add(s.g, g_px.g),
                            soft_add(s.b, g_px.b),
                            safe_clamp_f32(s.a + g_px.a * (1.0 - s.a), 0.0, 1.0),
                        )
                    }
                    // Glow Only
                    _ => Rgba32F::new(
                        g_px.r.max(0.0),
                        g_px.g.max(0.0),
                        g_px.b.max(0.0),
                        safe_clamp_f32(g_px.a.max(g_px.luma_rec709().min(1.0)), 0.0, 1.0),
                    ),
                };

                *dst_px = s.lerp(wet, mix);
            }
        })?;

        pool.release(bright);
        pool.release(accum);
        pool.release(stage_buf);
        pool.release(scratch);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, ParamValue, RectI};

    use super::*;

    fn mk_ctx(w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn multi_glow_emits_wide_bloom_and_expands_rod() {
        let effect = MultiGlowEffect;
        let desc = effect.descriptor();
        let mut params = ParamSet::defaults_from(&desc.params);

        let rod = RectD::new(0.0, 0.0, 100.0, 100.0);
        assert!(effect.region_of_definition(rod, &params, 0.0).width() > 100.0);

        let mut id_p = params.clone();
        id_p.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 64).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);
        for y in 28..36u32 {
            for x in 28..36u32 {
                src.set_pixel(x, y, Rgba32F::new(2.0, 1.8, 1.5, 1.0));
            }
        }

        params.insert("intensity", ParamValue::Double(1.4));
        params.insert("radius", ParamValue::Double(0.05));
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &mk_ctx(64, 64), &mut pool)
            .unwrap();

        // Dark neighbor outside the bright square should now carry warm bloom energy.
        let halo = out.get_pixel(22, 32).unwrap();
        assert!(halo.r > 0.02, "expected outer bloom energy, got {halo:?}");
    }
}
