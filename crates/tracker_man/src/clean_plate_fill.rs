//! Homographic clean-plate reprojection over a tracked quadrilateral or external Mask clip.

use bulldog_core::{
    AuxClipDescriptor, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor,
    EffectPlugin, HandleShape, IdentityClip, LinearFrame, OverlayHandle, OverlaySegment,
    OverlaySpec, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

use crate::Homography;

/// OpenFX identifier for the TrackerMan Clean Plate Fill multi-clip removal plugin.
pub const CLEAN_PLATE_FILL_ID: &str = "br.com.bulldog.complements.tracker_man.clean_plate_fill";

const MASK_CHANNELS: [&str; 2] = ["Alpha", "Luminance"];

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-7 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - edge0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Homographic clean-plate reprojection over a masked or planar region
/// (`Source` + optional `CleanPlate` + optional `Mask`).
#[derive(Debug, Default)]
pub struct CleanPlateFillEffect;

impl EffectPlugin for CleanPlateFillEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CLEAN_PLATE_FILL_ID.to_owned(),
            label: "Bulldog Clean Plate Fill".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Reprojects an optional CleanPlate clip onto Source via 4-corner planar homography, blended through an optional Mask clip or feathered quad boundary.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::General,
            params: vec![
                ParamDescriptor::point2d(
                    "ref_bl",
                    "Plate Bottom Left",
                    "Reference quadrilateral bottom-left corner on CleanPlate",
                    [0.2, 0.2],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "ref_br",
                    "Plate Bottom Right",
                    "Reference quadrilateral bottom-right corner on CleanPlate",
                    [0.8, 0.2],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "ref_tl",
                    "Plate Top Left",
                    "Reference quadrilateral top-left corner on CleanPlate",
                    [0.2, 0.8],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "ref_tr",
                    "Plate Top Right",
                    "Reference quadrilateral top-right corner on CleanPlate",
                    [0.8, 0.8],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "dst_bl",
                    "Target Bottom Left",
                    "Tracked quadrilateral bottom-left corner on Source",
                    [0.2, 0.2],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "dst_br",
                    "Target Bottom Right",
                    "Tracked quadrilateral bottom-right corner on Source",
                    [0.8, 0.2],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "dst_tl",
                    "Target Top Left",
                    "Tracked quadrilateral top-left corner on Source",
                    [0.2, 0.8],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "dst_tr",
                    "Target Top Right",
                    "Tracked quadrilateral top-right corner on Source",
                    [0.8, 0.8],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::double(
                    "edge_feather",
                    "Edge Feather",
                    "Inward soft blend margin along the target quadrilateral edges",
                    0.05,
                    0.0,
                    0.45,
                ),
                ParamDescriptor::choice(
                    "mask_channel",
                    "Mask Channel",
                    "Channel read from the optional Mask clip when connected",
                    0,
                    &MASK_CHANNELS,
                ),
                ParamDescriptor::boolean(
                    "invert_mask",
                    "Invert Mask",
                    "Invert the optional Mask clip matte",
                    false,
                ),
                ParamDescriptor::double(
                    "plate_gain",
                    "Plate Exposure Gain",
                    "Linear brightness multiplier applied to the reprojected clean plate",
                    1.0,
                    0.1,
                    4.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Overall clean-plate patch opacity (0 = Source pass-through)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        let dst_col = [0.18, 0.95, 0.52, 1.0];
        let ref_col = [1.0, 0.72, 0.20, 0.90];
        let handles = vec![
            OverlayHandle::new("dst_bl", "Target BL")
                .with_color(dst_col)
                .with_shape(HandleShape::Square),
            OverlayHandle::new("dst_br", "Target BR")
                .with_color(dst_col)
                .with_shape(HandleShape::Square),
            OverlayHandle::new("dst_tr", "Target TR")
                .with_color(dst_col)
                .with_shape(HandleShape::Square),
            OverlayHandle::new("dst_tl", "Target TL")
                .with_color(dst_col)
                .with_shape(HandleShape::Square),
            OverlayHandle::new("ref_bl", "Plate BL")
                .with_color(ref_col)
                .with_shape(HandleShape::Diamond),
            OverlayHandle::new("ref_br", "Plate BR")
                .with_color(ref_col)
                .with_shape(HandleShape::Diamond),
            OverlayHandle::new("ref_tr", "Plate TR")
                .with_color(ref_col)
                .with_shape(HandleShape::Diamond),
            OverlayHandle::new("ref_tl", "Plate TL")
                .with_color(ref_col)
                .with_shape(HandleShape::Diamond),
            OverlayHandle::group_move(
                "Move Target Quad",
                vec![
                    "dst_bl".to_owned(),
                    "dst_br".to_owned(),
                    "dst_tr".to_owned(),
                    "dst_tl".to_owned(),
                ],
            ),
        ];
        let segments = vec![
            OverlaySegment {
                from_handle: 0,
                to_handle: 1,
                color: dst_col,
                dashed: false,
            },
            OverlaySegment {
                from_handle: 1,
                to_handle: 2,
                color: dst_col,
                dashed: false,
            },
            OverlaySegment {
                from_handle: 2,
                to_handle: 3,
                color: dst_col,
                dashed: false,
            },
            OverlaySegment {
                from_handle: 3,
                to_handle: 0,
                color: dst_col,
                dashed: false,
            },
            OverlaySegment {
                from_handle: 4,
                to_handle: 5,
                color: ref_col,
                dashed: true,
            },
            OverlaySegment {
                from_handle: 5,
                to_handle: 6,
                color: ref_col,
                dashed: true,
            },
            OverlaySegment {
                from_handle: 6,
                to_handle: 7,
                color: ref_col,
                dashed: true,
            },
            OverlaySegment {
                from_handle: 7,
                to_handle: 4,
                color: ref_col,
                dashed: true,
            },
        ];
        Some(OverlaySpec::new(handles, segments, Vec::new()))
    }

    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        vec![
            AuxClipDescriptor::optional("CleanPlate"),
            AuxClipDescriptor::optional("Mask"),
        ]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        (mix <= 1e-6).then_some(IdentityClip::Source)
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
        let plate = inputs.aux_clip("CleanPlate").unwrap_or(src);
        let mask_clip = inputs.aux_clip("Mask");

        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let ref_bl = params.get_point2d("ref_bl", [0.2, 0.2], [-1.0, -1.0], [2.0, 2.0]);
        let ref_br = params.get_point2d("ref_br", [0.8, 0.2], [-1.0, -1.0], [2.0, 2.0]);
        let ref_tl = params.get_point2d("ref_tl", [0.2, 0.8], [-1.0, -1.0], [2.0, 2.0]);
        let ref_tr = params.get_point2d("ref_tr", [0.8, 0.8], [-1.0, -1.0], [2.0, 2.0]);

        let dst_bl = params.get_point2d("dst_bl", [0.2, 0.2], [-1.0, -1.0], [2.0, 2.0]);
        let dst_br = params.get_point2d("dst_br", [0.8, 0.2], [-1.0, -1.0], [2.0, 2.0]);
        let dst_tl = params.get_point2d("dst_tl", [0.2, 0.8], [-1.0, -1.0], [2.0, 2.0]);
        let dst_tr = params.get_point2d("dst_tr", [0.8, 0.8], [-1.0, -1.0], [2.0, 2.0]);

        let feather = params.get_double("edge_feather", 0.05, 0.0, 0.45) as f32;
        let mask_ch = params.get_choice("mask_channel", 0, MASK_CHANNELS.len());
        let invert_mask = params.get_bool("invert_mask", false);
        let plate_gain = params.get_double("plate_gain", 1.0, 0.1, 4.0) as f32;

        let Some(ref_h) = Homography::unit_square_to_quad(ref_bl, ref_br, ref_tr, ref_tl) else {
            return output.copy_from(src);
        };
        let Some(dst_h) = Homography::unit_square_to_quad(dst_bl, dst_br, dst_tr, dst_tl) else {
            return output.copy_from(src);
        };
        let Some(dst_inv) = dst_h.inverse() else {
            return output.copy_from(src);
        };
        let dst_to_plate = ref_h.compose(&dst_inv);

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let clean_s = s.sanitized();

                let mut weight = if let Some(m_frame) = mask_clip {
                    let mp = m_frame.sample_bilinear(u, v, true).sanitized();
                    let raw = if mask_ch == 1 {
                        safe_clamp_f32(mp.luma_rec709(), 0.0, 1.0)
                    } else {
                        safe_clamp_f32(mp.a, 0.0, 1.0)
                    };
                    if invert_mask { 1.0 - raw } else { raw }
                } else {
                    let Some((qu, qv)) = dst_inv.map_point(u, v) else {
                        *o = clean_s;
                        continue;
                    };
                    if !(0.0..=1.0).contains(&qu) || !(0.0..=1.0).contains(&qv) {
                        *o = clean_s;
                        continue;
                    }
                    if feather > 1e-6 {
                        let edge_d = qu.min(1.0 - qu).min(qv).min(1.0 - qv);
                        smoothstep(0.0, feather, edge_d)
                    } else {
                        1.0
                    }
                };

                weight = safe_clamp_f32(weight * mix, 0.0, 1.0);
                if weight <= 1e-6 {
                    *o = clean_s;
                    continue;
                }

                let Some((pu, pv)) = dst_to_plate.map_point(u, v) else {
                    *o = clean_s;
                    continue;
                };
                if !(0.0..=1.0).contains(&pu) || !(0.0..=1.0).contains(&pv) {
                    *o = clean_s;
                    continue;
                }

                let sampled = plate.sample_bilinear(pu, pv, true).sanitized();
                let graded_plate = Rgba32F::new(
                    sampled.r * plate_gain,
                    sampled.g * plate_gain,
                    sampled.b * plate_gain,
                    sampled.a,
                );
                *o = clean_s
                    .premultiply()
                    .lerp(graded_plate.premultiply(), weight)
                    .unpremultiply();
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        AuxFrame, BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn clean_plate_fill_reprojects_clean_plate_inside_mask_and_leaves_exterior_intact() {
        let effect = CleanPlateFillEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        let mut plate = pool.acquire(32, 32).unwrap();
        let mut mask = pool.acquire(32, 32).unwrap();

        // Source has a red unwanted object in the center; plate is clean green; mask isolates center.
        src.pixels_mut().fill(Rgba32F::new(0.2, 0.2, 0.2, 1.0));
        plate.pixels_mut().fill(Rgba32F::new(0.1, 0.85, 0.15, 1.0));
        mask.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 10..22u32 {
            for x in 10..22u32 {
                src.set_pixel(x, y, Rgba32F::new(0.95, 0.05, 0.05, 1.0));
                mask.set_pixel(x, y, Rgba32F::WHITE);
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let aux = [
            AuxFrame {
                name: "CleanPlate",
                frame: &plate,
            },
            AuxFrame {
                name: "Mask",
                frame: &mask,
            },
        ];
        let inputs = RenderInputs {
            source: Some(&src),
            aux: &aux,
            ..Default::default()
        };
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("edge_feather", ParamValue::Double(0.0));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Masked interior is replaced by green CleanPlate; exterior stays original grey.
        let center = out.get_pixel(16, 16).unwrap();
        let corner = out.get_pixel(2, 2).unwrap();
        assert!(center.g > 0.8 && center.r < 0.2, "center={center:?}");
        assert!(
            (corner.r - 0.2).abs() < 1e-4 && (corner.g - 0.2).abs() < 1e-4,
            "corner={corner:?}"
        );
    }
}
