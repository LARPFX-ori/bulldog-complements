//! **Bulldog Safe Guides** — Broadcast safe margins, rule-of-thirds, and aspect crop guides.
//!
//! Renders crisp resolution-independent Action Safe (90%), Title Safe (80%), composition
//! thirds, center crosshair, and selectable aspect-ratio framing overlays.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Safe Guides utility.
pub const SAFE_GUIDES_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.safe_guides";

const ASPECT_PRESETS: [&str; 6] = [
    "Off",
    "2.39:1 Scope",
    "1.85:1 Flat",
    "4:3 Classic",
    "1:1 Square",
    "9:16 Vertical",
];

/// Broadcast safe-area and composition framing overlay utility.
#[derive(Debug, Default)]
pub struct SafeGuidesEffect;

#[inline]
fn on_rect_border(uv: [f32; 2], bounds: [f32; 4], th: [f32; 2]) -> bool {
    let [u, v] = uv;
    let [u0, u1, v0, v1] = bounds;
    let [th_u, th_v] = th;
    let in_u = u >= u0 - th_u && u <= u1 + th_u;
    let in_v = v >= v0 - th_v && v <= v1 + th_v;
    if !in_u || !in_v {
        return false;
    }
    (u - u0).abs() <= th_u
        || (u - u1).abs() <= th_u
        || (v - v0).abs() <= th_v
        || (v - v1).abs() <= th_v
}

impl EffectPlugin for SafeGuidesEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SAFE_GUIDES_ID.to_owned(),
            label: "Bulldog Safe Guides".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Broadcast Action/Title safe margins, rule-of-thirds grid, center crosshair, and selectable aspect-ratio framing guides."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::boolean(
                    "action_safe",
                    "Action Safe (90%)",
                    "Draw outer 90% broadcast action-safe boundary",
                    true,
                ),
                ParamDescriptor::boolean(
                    "title_safe",
                    "Title Safe (80%)",
                    "Draw inner 80% broadcast title-safe boundary",
                    true,
                ),
                ParamDescriptor::boolean(
                    "rule_of_thirds",
                    "Rule of Thirds",
                    "Draw 3x3 composition grid lines",
                    true,
                ),
                ParamDescriptor::boolean(
                    "center_cross",
                    "Center Crosshair",
                    "Draw subtle reticle mark at frame center",
                    true,
                ),
                ParamDescriptor::choice(
                    "aspect_guide",
                    "Aspect Ratio Guide",
                    "Optional framing box for target delivery aspect ratio",
                    1,
                    &ASPECT_PRESETS,
                ),
                ParamDescriptor::double(
                    "line_thickness",
                    "Line Thickness",
                    "Guide stroke thickness normalized to frame height",
                    0.0028,
                    0.0008,
                    0.015,
                ),
                ParamDescriptor::rgba(
                    "guide_color",
                    "Guide Color",
                    "Linear RGBA color of safe-area and composition lines",
                    [0.95, 0.85, 0.25, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of all framing guides (0.0 = bypass)",
                    0.85,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0);
        if opacity <= 1e-6 {
            return Some(IdentityClip::Source);
        }
        let action = params.get_bool("action_safe", true);
        let title = params.get_bool("title_safe", true);
        let thirds = params.get_bool("rule_of_thirds", true);
        let center = params.get_bool("center_cross", true);
        let aspect = params.get_choice("aspect_guide", 1, ASPECT_PRESETS.len());
        if !action && !title && !thirds && !center && aspect == 0 {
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
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0) as f32;
        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let action = params.get_bool("action_safe", true);
        let title = params.get_bool("title_safe", true);
        let thirds = params.get_bool("rule_of_thirds", true);
        let center = params.get_bool("center_cross", true);
        let aspect_choice = params.get_choice("aspect_guide", 1, ASPECT_PRESETS.len());
        let line_th = params.get_double("line_thickness", 0.0028, 0.0008, 0.015) as f32;
        let col = params.get_rgba("guide_color", [0.95, 0.85, 0.25, 1.0]);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let frame_aspect = safe_div_f32(width as f32, height as f32, 1.0);

        let th_v = (line_th * 0.5).max(inv_h * 0.65);
        let th_u = (safe_div_f32(line_th * 0.5, frame_aspect, th_v)).max(inv_w * 0.65);

        let target_aspect = match aspect_choice {
            1 => Some(2.39_f32),
            2 => Some(1.85_f32),
            3 => Some(4.0 / 3.0),
            4 => Some(1.0_f32),
            5 => Some(9.0 / 16.0),
            _ => None,
        };
        let aspect_box = target_aspect.map(|ta| {
            if ta > frame_aspect {
                let vh = safe_clamp_f32(frame_aspect / ta, 0.05, 1.0);
                let pad_v = (1.0 - vh) * 0.5;
                (0.0_f32, 1.0_f32, pad_v, 1.0 - pad_v)
            } else {
                let uw = safe_clamp_f32(ta / frame_aspect, 0.05, 1.0);
                let pad_u = (1.0 - uw) * 0.5;
                (pad_u, 1.0 - pad_u, 0.0_f32, 1.0_f32)
            }
        });

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                let mut hit = 0.0_f32;
                if action && on_rect_border([u, v], [0.05, 0.95, 0.05, 0.95], [th_u, th_v]) {
                    hit = hit.max(0.85);
                }
                if title && on_rect_border([u, v], [0.10, 0.90, 0.10, 0.90], [th_u, th_v]) {
                    hit = hit.max(1.0);
                }
                if thirds
                    && ((u - 1.0 / 3.0).abs() <= th_u
                        || (u - 2.0 / 3.0).abs() <= th_u
                        || (v - 1.0 / 3.0).abs() <= th_v
                        || (v - 2.0 / 3.0).abs() <= th_v)
                {
                    hit = hit.max(0.55);
                }
                if center {
                    let cross_u = safe_div_f32(0.035, frame_aspect, 0.02);
                    let on_h = (v - 0.5).abs() <= th_v && (u - 0.5).abs() <= cross_u;
                    let on_v = (u - 0.5).abs() <= th_u && (v - 0.5).abs() <= 0.035;
                    if on_h || on_v {
                        hit = hit.max(1.0);
                    }
                }
                if let Some((u0, u1, v0, v1)) = aspect_box
                    && on_rect_border([u, v], [u0, u1, v0, v1], [th_u * 1.25, th_v * 1.25])
                {
                    hit = hit.max(1.0);
                }

                if hit <= 1e-5 {
                    *dst = base;
                } else {
                    let line_a = safe_clamp_f32(hit * opacity * col[3], 0.0, 1.0);
                    let guide = Rgba32F::new(col[0], col[1], col[2], line_a);
                    *dst = guide.over(base);
                }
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
            frame_time: 0.0,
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
    fn safe_guides_draws_center_crosshair_and_respects_identity() {
        let effect = SafeGuidesEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("opacity", ParamValue::Double(1.0));
        let mut src = LinearFrame::try_new(64, 36).expect("src");
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }
        let mut out = LinearFrame::try_new(64, 36).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &params,
                &test_ctx(64, 36),
                &mut pool,
            )
            .expect("render");

        let center_px = out.get_pixel(32, 18).expect("center");
        let empty_px = out.get_pixel(1, 1).expect("corner");
        assert!(center_px.r > 0.5 && empty_px.r < 0.01);
    }
}
