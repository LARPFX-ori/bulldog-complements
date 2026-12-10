//! **Bulldog Callout Tag** — Procedural animated callout pointer line with label badge.
//!
//! Draws a crisp target anchor ring, diagonal leader segment, horizontal underline/badge plate,
//! and resolution-independent vector text label animated smoothly by `progress`.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, StringParamMode, render_rows_parallel, safe_clamp_f32,
    safe_div_f32,
};

use crate::text_title::vector_glyph_segments;

/// OpenFX identifier for the Caeruleus Nebulosus Callout Tag annotation utility.
pub const CALLOUT_TAG_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.callout_tag";

const MAX_LABEL_CHARS: usize = 40;

/// Procedural animated pointer callout annotation with vector typography.
#[derive(Debug, Default)]
pub struct CalloutTagEffect;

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

fn eval_callout_text(
    pt: [f32; 2],
    origin: [f32; 2],
    glyph_h: f32,
    chars: &[char],
    stroke_r: f32,
    aa: f32,
) -> f32 {
    let [px, py] = pt;
    let [ox, oy] = origin;
    if chars.is_empty() || glyph_h <= 1e-5 {
        return 0.0;
    }
    let pad = stroke_r + aa;
    if py < oy - pad || py > oy + glyph_h + pad {
        return 0.0;
    }
    let glyph_w = glyph_h * 0.62;
    let advance = glyph_h * 0.76;
    let rel_x = px - ox;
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
        let gx = ox + (candidate as f32) * advance;
        let lx = safe_div_f32(px - gx, glyph_w, -10.0);
        let ly = safe_div_f32(py - oy, glyph_h, -10.0);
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
        1.0 - smooth_step(stroke_r - aa, stroke_r + aa, best_d * glyph_h)
    }
}

impl EffectPlugin for CalloutTagEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CALLOUT_TAG_ID.to_owned(),
            label: "Bulldog Callout Tag".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Procedural animated callout annotation featuring target ring, diagonal leader elbow, label plate, and crisp vector text."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::string(
                    "label",
                    "Callout Text",
                    "Short uppercase annotation label displayed above the callout line",
                    "FOCUS TARGET",
                    StringParamMode::SingleLine,
                ),
                ParamDescriptor::point2d(
                    "anchor",
                    "Target Anchor",
                    "Normalized 2D point tracked by the circular callout reticle",
                    [0.36, 0.42],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::point2d(
                    "elbow",
                    "Label Elbow",
                    "Normalized 2D bend position where the horizontal label shelf begins",
                    [0.52, 0.64],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "progress",
                    "Reveal Progress",
                    "Animated draw-on progress (0.0 = hidden, 1.0 = fully drawn)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Size Scale",
                    "Overall scale multiplier for line thickness, ring, and label text",
                    1.0,
                    0.4,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "line_color",
                    "Line & Ring Color",
                    "Linear color of the anchor reticle and callout leader line",
                    [0.15, 0.88, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "text_color",
                    "Label Color",
                    "Linear color of the vector annotation typography",
                    [0.98, 0.98, 1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of the callout graphic (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(
            OverlaySpec::segment(
                OverlayHandle::new("anchor", "Target Anchor")
                    .with_color([0.15, 0.90, 1.0, 1.0])
                    .with_shape(HandleShape::Crosshair),
                OverlayHandle::new("elbow", "Label Elbow")
                    .with_color([0.95, 0.95, 1.0, 1.0])
                    .with_shape(HandleShape::Square),
                [0.15, 0.90, 1.0, 0.9],
                false,
            )
            .with_group_move("Move Callout"),
        )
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
        let label = params.get_string("label", "FOCUS TARGET");
        let [au, av] = params.get_point2d("anchor", [0.36, 0.42], [0.0, 0.0], [1.0, 1.0]);
        let [eu, ev] = params.get_point2d("elbow", [0.52, 0.64], [0.0, 0.0], [1.0, 1.0]);
        let progress = params.get_double("progress", 1.0, 0.0, 1.0) as f32;
        let scale = params.get_double("scale", 1.0, 0.4, 2.0) as f32;
        let [lr, lg, lb, la] = params.get_rgba("line_color", [0.15, 0.88, 1.0, 1.0]);
        let [tr, tg, tb, ta] = params.get_rgba("text_color", [0.98, 0.98, 1.0, 1.0]);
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

        let chars: Vec<char> = label.chars().take(MAX_LABEL_CHARS).collect();
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let aa = inv_h.max(1e-4) * 0.85;

        let ax = au * aspect;
        let ay = av;
        let ex = eu * aspect;
        let ey = ev;

        let glyph_h = 0.032 * scale;
        let text_w = (chars.len() as f32 * glyph_h * 0.76).max(0.14 * scale);
        let dir_sign = if ex >= ax { 1.0_f32 } else { -1.0_f32 };
        let shelf_len = text_w + 0.03 * scale;
        let sx = ex + dir_sign * shelf_len;

        let ring_t = safe_clamp_f32(progress / 0.30, 0.0, 1.0);
        let diag_t = safe_clamp_f32((progress - 0.20) / 0.35, 0.0, 1.0);
        let shelf_t = safe_clamp_f32((progress - 0.45) / 0.35, 0.0, 1.0);
        let text_t = safe_clamp_f32((progress - 0.60) / 0.40, 0.0, 1.0);

        let cur_ex = ax + (ex - ax) * diag_t;
        let cur_ey = ay + (ey - ay) * diag_t;
        let cur_sx = ex + (sx - ex) * shelf_t;

        let line_r = (0.0038 * scale).max(aa * 1.15);
        let dot_r = 0.009 * scale * ring_t;
        let ring_r = 0.020 * scale * ring_t;

        let text_ox = if dir_sign > 0.0 {
            ex + 0.012 * scale
        } else {
            sx + 0.012 * scale
        };
        let text_oy = ey + 0.016 * scale;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let mut res = clean;

                // 1. Anchor dot & outer target ring.
                let d_anchor = (px - ax).hypot(py - ay);
                let dot_hit = 1.0 - smooth_step(dot_r - aa, dot_r + aa, d_anchor);
                let ring_hit =
                    1.0 - smooth_step(line_r - aa, line_r + aa, (d_anchor - ring_r).abs());

                // 2. Diagonal leader & horizontal shelf segments.
                let diag_hit = if diag_t > 1e-4 {
                    let d = dist_point_segment(px, py, ax, ay, cur_ex, cur_ey);
                    1.0 - smooth_step(line_r - aa, line_r + aa, d)
                } else {
                    0.0
                };
                let shelf_hit = if shelf_t > 1e-4 {
                    let d = dist_point_segment(px, py, ex, ey, cur_sx, ey);
                    1.0 - smooth_step(line_r - aa, line_r + aa, d)
                } else {
                    0.0
                };

                let geom_a = safe_clamp_f32(
                    dot_hit.max(ring_hit).max(diag_hit).max(shelf_hit) * la * opacity,
                    0.0,
                    1.0,
                );
                if geom_a > 1e-5 {
                    res = Rgba32F::new(lr.max(0.0), lg.max(0.0), lb.max(0.0), geom_a).over(res);
                }

                // 3. Vector label above horizontal shelf.
                if text_t > 1e-4 {
                    let t_hit = eval_callout_text(
                        [px, py],
                        [text_ox, text_oy],
                        glyph_h,
                        &chars,
                        glyph_h * 0.085,
                        aa,
                    );
                    let glyph_a = safe_clamp_f32(t_hit * text_t * ta * opacity, 0.0, 1.0);
                    if glyph_a > 1e-5 {
                        res =
                            Rgba32F::new(tr.max(0.0), tg.max(0.0), tb.max(0.0), glyph_a).over(res);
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
    fn callout_tag_draws_anchor_ring_and_leader_and_respects_identity() {
        let effect = CalloutTagEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("progress", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(128, 72).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 128, 72),
            rod: RectD::new(0.0, 0.0, 128.0, 72.0),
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

        // Anchor point (0.36 * 128 = 46, 0.42 * 72 = 30) is illuminated cyan.
        let dot = out.get_pixel(46, 30).unwrap();
        assert!(
            dot.b > 0.7 && dot.g > 0.6,
            "expected cyan callout dot: {dot:?}"
        );
        // Far corner remains black.
        assert!(out.get_pixel(2, 2).unwrap().b < 1e-5);
    }
}
