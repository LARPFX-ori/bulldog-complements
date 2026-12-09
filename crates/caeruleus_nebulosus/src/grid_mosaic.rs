//! **Bulldog Grid Mosaic** — Configurable NxM repeating/mirrored picture-grid utility.
//!
//! Tiles the source image into an `columns × rows` grid with optional alternating tile
//! mirroring, row/column stagger offset, border gap spacing, and background fill color.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Grid Mosaic utility.
pub const GRID_MOSAIC_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.grid_mosaic";

/// Configurable NxM repeating picture-grid utility.
#[derive(Debug, Default)]
pub struct GridMosaicEffect;

impl EffectPlugin for GridMosaicEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: GRID_MOSAIC_ID.to_owned(),
            label: "Bulldog Grid Mosaic".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Repeats or mirrors the source image across an NxM picture grid with configurable gutters, alternating flip, and row stagger."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "columns",
                    "Columns",
                    "Number of horizontal grid cells",
                    3,
                    1,
                    16,
                ),
                ParamDescriptor::int(
                    "rows",
                    "Rows",
                    "Number of vertical grid cells",
                    3,
                    1,
                    16,
                ),
                ParamDescriptor::double(
                    "gap",
                    "Cell Gutter",
                    "Normalized border spacing between grid cells",
                    0.012,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "row_offset",
                    "Row Stagger",
                    "Horizontal brick offset applied to alternating rows",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "mirror_alternate",
                    "Mirror Alternating Tiles",
                    "Flips adjacent cells horizontally/vertically for seamless tiled wallpaper patterns",
                    false,
                ),
                ParamDescriptor::rgba(
                    "gap_color",
                    "Gutter Color",
                    "Linear RGBA fill color visible inside cell gutters",
                    [0.02, 0.02, 0.03, 1.0],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let cols = params.get_int("columns", 3, 1, 16);
        let rows = params.get_int("rows", 3, 1, 16);
        let gap = params.get_double("gap", 0.012, 0.0, 0.15);
        let offset = params.get_double("row_offset", 0.0, -1.0, 1.0);
        if cols == 1 && rows == 1 && gap <= 1e-6 && offset.abs() <= 1e-6 {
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
        let cols = params.get_int("columns", 3, 1, 16) as f32;
        let rows = params.get_int("rows", 3, 1, 16) as f32;
        let gap = params.get_double("gap", 0.012, 0.0, 0.15) as f32;
        let row_offset = params.get_double("row_offset", 0.0, -1.0, 1.0) as f32;
        let mirror = params.get_bool("mirror_alternate", false);
        let gap_c = params.get_rgba("gap_color", [0.02, 0.02, 0.03, 1.0]);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let gap_u = safe_clamp_f32(gap * cols * 0.5, 0.0, 0.45);
        let gap_v = safe_clamp_f32(gap * rows * 0.5, 0.0, 0.45);
        let span_u = (1.0 - 2.0 * gap_u).max(1e-4);
        let span_v = (1.0 - 2.0 * gap_v).max(1e-4);
        let gap_px = Rgba32F::new(gap_c[0], gap_c[1], gap_c[2], gap_c[3]);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let gv = v * rows;
            let row_idx = gv.floor() as i32;
            let local_v = gv - (row_idx as f32);

            if local_v < gap_v || local_v > 1.0 - gap_v {
                for dst in out_row.iter_mut() {
                    *dst = gap_px;
                }
                return;
            }

            let mut sv = safe_clamp_f32((local_v - gap_v) / span_v, 0.0, 1.0);
            if mirror && (row_idx.rem_euclid(2) == 1) {
                sv = 1.0 - sv;
            }
            let stagger = if row_idx.rem_euclid(2) == 1 {
                row_offset
            } else {
                0.0
            };

            for (x, dst) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let gu = (u * cols + stagger).rem_euclid(cols);
                let col_idx = gu.floor() as i32;
                let local_u = gu - (col_idx as f32);

                if local_u < gap_u || local_u > 1.0 - gap_u {
                    *dst = gap_px;
                    continue;
                }

                let mut su = safe_clamp_f32((local_u - gap_u) / span_u, 0.0, 1.0);
                if mirror && (col_idx.rem_euclid(2) == 1) {
                    su = 1.0 - su;
                }
                *dst = src.sample_bilinear(su, sv, true).sanitized();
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
    fn grid_mosaic_tiles_source_and_respects_identity() {
        let effect = GridMosaicEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("columns", ParamValue::Int(1));
        params.insert("rows", ParamValue::Int(1));
        params.insert("gap", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("columns", ParamValue::Int(2));
        params.insert("rows", ParamValue::Int(2));
        params.insert("gap", ParamValue::Double(0.0));
        let mut src = LinearFrame::try_new(32, 32).expect("src");
        for y in 0..32 {
            for x in 0..32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new((x as f32) / 31.0, (y as f32) / 31.0, 0.2, 1.0),
                );
            }
        }
        let mut out = LinearFrame::try_new(32, 32).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render");

        let a = out.get_pixel(4, 4).expect("tile 0,0");
        let b = out.get_pixel(20, 20).expect("tile 1,1");
        assert!((a.r - b.r).abs() < 0.05 && (a.g - b.g).abs() < 0.05);
    }
}
