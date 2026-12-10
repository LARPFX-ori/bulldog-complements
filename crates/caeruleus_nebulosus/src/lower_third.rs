//! **Bulldog Lower Third** — Procedural animated broadcast lower-third title banner.
//!
//! Renders a clean accent bar, sliding background plate, and crisp resolution-independent
//! vector typography for headline + subtitle animated smoothly by `progress` (`0.0..=1.0`).

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, StringParamMode,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

use crate::text_title::vector_glyph_segments;

/// OpenFX identifier for the Caeruleus Nebulosus Lower Third generator.
pub const LOWER_THIRD_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.lower_third";

const ANCHOR_CORNERS: [&str; 3] = ["Bottom-Left", "Bottom-Right", "Top-Left"];
const MAX_LINE_CHARS: usize = 48;

/// Procedural broadcast lower-third generator with animated reveal and vector typography.
#[derive(Debug, Default)]
pub struct LowerThirdEffect;

#[inline]
fn dist_point_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-10 {
        return (px - ax).hypot(py - ay);
    }
    let t = safe_clamp_f32(((px - ax) * abx + (py - ay) * aby) / len2, 0.0, 1.0);
    (px - (ax + abx * t)).hypot(py - (ay + aby * t))
}

#[inline]
fn smooth_step(e0: f32, e1: f32, x: f32) -> f32 {
    let span = e1 - e0;
    if span.abs() <= 1e-6 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - e0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn eval_text_line_alpha(
    pt: [f32; 2],
    origin: [f32; 2],
    glyph_h: f32,
    chars: &[char],
    stroke_r: f32,
    aa: f32,
) -> f32 {
    let [px, py] = pt;
    let [origin_x, baseline_y] = origin;
    if chars.is_empty() || glyph_h <= 1e-5 {
        return 0.0;
    }
    let pad = stroke_r + aa;
    if py < baseline_y - pad || py > baseline_y + glyph_h + pad {
        return 0.0;
    }
    let glyph_w = glyph_h * 0.62;
    let advance = glyph_h * 0.76;
    let rel_x = px - origin_x;
    if rel_x < -pad || rel_x > (chars.len() as f32) * advance + pad {
        return 0.0;
    }
    let idx = (rel_x / advance).floor() as isize;
    let mut best_d = f32::MAX;
    for candidate in [idx - 1, idx, idx + 1] {
        if candidate < 0 || candidate >= chars.len() as isize {
            continue;
        }
        let Some(&ch) = chars.get(candidate as usize) else {
            continue;
        };
        let segs = vector_glyph_segments(ch);
        if segs.is_empty() {
            continue;
        }
        let gx = origin_x + (candidate as f32) * advance;
        let lx = safe_div_f32(px - gx, glyph_w, -10.0);
        let ly = safe_div_f32(py - baseline_y, glyph_h, -10.0);
        if !(-0.35..=1.35).contains(&lx) || !(-0.35..=1.35).contains(&ly) {
            continue;
        }
        for &(ax, ay, bx, by) in segs {
            let d = dist_point_segment(lx, ly, ax, ay, bx, by);
            if d < best_d {
                best_d = d;
            }
        }
    }
    if best_d == f32::MAX {
        0.0
    } else {
        let dist_iso = best_d * glyph_h;
        1.0 - smooth_step(stroke_r - aa, stroke_r + aa, dist_iso)
    }
}

impl EffectPlugin for LowerThirdEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LOWER_THIRD_ID.to_owned(),
            label: "Bulldog Lower Third".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Procedural broadcast lower-third banner with animated accent bar, sliding background plate, and resolution-independent vector headline and subtitle."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::string(
                    "title",
                    "Headline",
                    "Primary headline text displayed on the lower-third banner",
                    "BULLDOG STUDIO",
                    StringParamMode::SingleLine,
                ),
                ParamDescriptor::string(
                    "subtitle",
                    "Subtitle",
                    "Secondary role or caption text displayed below the headline",
                    "OPENFX COLOR & VFX",
                    StringParamMode::SingleLine,
                ),
                ParamDescriptor::double(
                    "progress",
                    "Reveal Progress",
                    "Animated entrance/exit progress (0.0 = hidden, 1.0 = fully revealed)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "anchor",
                    "Screen Placement",
                    "Corner placement of the lower-third graphic",
                    0,
                    &ANCHOR_CORNERS,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Banner Scale",
                    "Overall size multiplier relative to frame height",
                    1.0,
                    0.4,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "accent_color",
                    "Accent Bar Color",
                    "Linear color of the vertical accent bar",
                    [0.95, 0.32, 0.12, 1.0],
                ),
                ParamDescriptor::rgba(
                    "plate_color",
                    "Plate Color",
                    "Linear color and alpha of the sliding background banner plate",
                    [0.05, 0.07, 0.11, 0.86],
                ),
                ParamDescriptor::rgba(
                    "text_color",
                    "Text Color",
                    "Linear RGBA color of headline and subtitle typography",
                    [0.98, 0.98, 0.99, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of the lower-third overlay (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let progress = params.get_double("progress", 1.0, 0.0, 1.0);
        if opacity <= 1e-6 || progress <= 1e-6 {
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
        let title_str = params.get_string("title", "BULLDOG STUDIO");
        let sub_str = params.get_string("subtitle", "OPENFX COLOR & VFX");
        let progress = params.get_double("progress", 1.0, 0.0, 1.0) as f32;
        let anchor = params.get_choice("anchor", 0, ANCHOR_CORNERS.len());
        let scale = params.get_double("scale", 1.0, 0.4, 2.0) as f32;
        let [ar, ag, ab, aa_col] = params.get_rgba("accent_color", [0.95, 0.32, 0.12, 1.0]);
        let [pr, pg, pb, pa_col] = params.get_rgba("plate_color", [0.05, 0.07, 0.11, 0.86]);
        let [tr, tg, tb, ta_col] = params.get_rgba("text_color", [0.98, 0.98, 0.99, 1.0]);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if opacity <= 1e-6 || progress <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let title_chars: Vec<char> = title_str.chars().take(MAX_LINE_CHARS).collect();
        let sub_chars: Vec<char> = sub_str.chars().take(MAX_LINE_CHARS).collect();

        // Staggered animation phases: accent bar grows first, then plate slides, then text reveals.
        let bar_t = {
            let t = safe_clamp_f32(progress / 0.35, 0.0, 1.0);
            1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
        };
        let plate_t = {
            let t = safe_clamp_f32((progress - 0.15) / 0.55, 0.0, 1.0);
            1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
        };
        let text_t = {
            let t = safe_clamp_f32((progress - 0.35) / 0.65, 0.0, 1.0);
            1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
        };

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let aa = inv_h.max(1e-4) * 0.75;

        let title_h = 0.042 * scale;
        let sub_h = 0.024 * scale;
        let pad_x = 0.024 * scale;
        let pad_y = 0.018 * scale;
        let bar_w = (0.016 * scale).max(aa * 2.2);

        let title_w = (title_chars.len() as f32) * title_h * 0.76;
        let sub_w = (sub_chars.len() as f32) * sub_h * 0.76;
        let content_w = title_w.max(sub_w).max(0.18 * scale);
        let plate_w = (content_w + pad_x * 2.0).min(aspect * 0.82);
        let banner_h = title_h + sub_h + pad_y * 2.5;

        let margin_x = 0.06 * aspect;
        let margin_y = 0.08;
        let (box_x0, box_y0) = match anchor {
            1 => ((aspect - margin_x - plate_w - bar_w).max(0.02), margin_y),
            2 => (margin_x, (1.0 - margin_y - banner_h).max(0.02)),
            _ => (margin_x, margin_y),
        };

        let bar_x0 = box_x0;
        let bar_x1 = bar_x0 + bar_w;
        let bar_cy = box_y0 + banner_h * 0.5;
        let bar_hh = banner_h * 0.5 * bar_t;

        let plate_x0 = bar_x1;
        let plate_x1 = plate_x0 + plate_w * plate_t;

        let text_slide = (1.0 - text_t) * 0.05 * scale;
        let text_x = plate_x0 + pad_x - text_slide;
        let sub_y = box_y0 + pad_y;
        let title_y = sub_y + sub_h + pad_y * 0.65;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            // Quick vertical row reject outside banner height.
            if v < box_y0 - aa * 2.0 || v > box_y0 + banner_h + aa * 2.0 {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = s.sanitized();
                }
                return;
            }

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let u = (x as f32 + 0.5) * inv_w;
                let px = u * aspect;

                let mut res = clean;

                // 1. Sliding dark/frosted plate clipped to [plate_x0, plate_x1].
                if plate_t > 1e-4
                    && px >= plate_x0 - aa
                    && px <= plate_x1 + aa
                    && v >= box_y0 - aa
                    && v <= box_y0 + banner_h + aa
                {
                    let mx = smooth_step(plate_x0 - aa, plate_x0 + aa, px)
                        * (1.0 - smooth_step(plate_x1 - aa, plate_x1 + aa, px));
                    let my = smooth_step(box_y0 - aa, box_y0 + aa, v)
                        * (1.0 - smooth_step(box_y0 + banner_h - aa, box_y0 + banner_h + aa, v));
                    let pa = safe_clamp_f32(mx * my * pa_col * opacity, 0.0, 1.0);
                    if pa > 1e-5 {
                        res = Rgba32F::new(pr.max(0.0), pg.max(0.0), pb.max(0.0), pa).over(res);
                    }

                    // 2. Headline & subtitle vector text clipped inside plate bounds.
                    if text_t > 1e-4 && px >= plate_x0 && px <= plate_x1 {
                        let t_alpha = eval_text_line_alpha(
                            [px, v],
                            [text_x, title_y],
                            title_h,
                            &title_chars,
                            title_h * 0.085,
                            aa,
                        );
                        let s_alpha = eval_text_line_alpha(
                            [px, v],
                            [text_x, sub_y],
                            sub_h,
                            &sub_chars,
                            sub_h * 0.09,
                            aa,
                        ) * 0.78;
                        let glyph_a = safe_clamp_f32(
                            t_alpha.max(s_alpha) * text_t * ta_col * opacity,
                            0.0,
                            1.0,
                        );
                        if glyph_a > 1e-5 {
                            res = Rgba32F::new(tr.max(0.0), tg.max(0.0), tb.max(0.0), glyph_a)
                                .over(res);
                        }
                    }
                }

                // 3. Accent bar on top.
                if bar_t > 1e-4
                    && px >= bar_x0 - aa
                    && px <= bar_x1 + aa
                    && (v - bar_cy).abs() <= bar_hh + aa
                {
                    let bar_aa = aa.min(bar_w * 0.3);
                    let mx = smooth_step(bar_x0 - bar_aa, bar_x0 + bar_aa, px)
                        * (1.0 - smooth_step(bar_x1 - bar_aa, bar_x1 + bar_aa, px));
                    let my = 1.0 - smooth_step(bar_hh - aa, bar_hh + aa, (v - bar_cy).abs());
                    let ba = safe_clamp_f32(mx * my * aa_col * opacity, 0.0, 1.0);
                    if ba > 1e-5 {
                        res = Rgba32F::new(ar.max(0.0), ag.max(0.0), ab.max(0.0), ba).over(res);
                    }
                }

                *o = res;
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
    fn lower_third_renders_accent_bar_and_plate_and_respects_identity() {
        let effect = LowerThirdEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("progress", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(160, 90).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.2, 0.4, 0.6, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 160, 90),
            rod: RectD::new(0.0, 0.0, 160.0, 90.0),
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

        // Top-right stays untouched background; lower-left contains orange accent bar and dark plate.
        let bg = out.get_pixel(150, 80).unwrap();
        assert!((bg.b - 0.6).abs() < 1e-4, "{bg:?}");
        let has_accent = (0..40u32).any(|x| {
            let px = out.get_pixel(x, 12).unwrap();
            px.r > 0.8 && px.b < 0.25
        });
        assert!(
            has_accent,
            "expected bright accent bar in lower-left corner"
        );
    }
}
