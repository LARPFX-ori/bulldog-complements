//! **Bulldog Extrude Tiles** — 2.5D luminance-extruded relief tiles with directional shading.
//!
//! Subdivides the image into an NxM block mosaic whose extrusion height is driven by each
//! tile's luminance, rendering displaced raised faces, shaded side walls, and dark crevices.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers Extrude Tiles effect.
pub const EXTRUDE_TILES_ID: &str = "br.com.bulldog.complements.glass_brokers.extrude_tiles";

/// 2.5D pin-art / luminance-extruded relief tile grid with directional bevel shading.
#[derive(Debug, Default)]
pub struct ExtrudeTilesEffect;

impl EffectPlugin for ExtrudeTilesEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: EXTRUDE_TILES_ID.to_owned(),
            label: "Bulldog Extrude Tiles".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "2.5D luminance-extruded relief tiles with directional side-wall shading, bevel lighting, and mortar crevices."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "columns",
                    "Tile Columns",
                    "Number of horizontal extruded tiles across frame width",
                    24,
                    4,
                    96,
                ),
                ParamDescriptor::int(
                    "rows",
                    "Tile Rows",
                    "Number of vertical extruded tiles across frame height",
                    14,
                    4,
                    96,
                ),
                ParamDescriptor::double(
                    "depth",
                    "Extrusion Depth",
                    "Perspective relief displacement of bright tiles relative to tile pitch",
                    0.45,
                    0.0,
                    1.2,
                ),
                ParamDescriptor::double(
                    "light_angle",
                    "Light Angle",
                    "Directional key light azimuth in degrees",
                    135.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "gap",
                    "Crevice Gap",
                    "Mortar spacing between adjacent extruded tiles",
                    0.08,
                    0.0,
                    0.35,
                ),
                ParamDescriptor::double(
                    "bevel",
                    "Bevel Shading",
                    "Contrast of illuminated vs shadowed tile walls",
                    0.65,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and extruded tiles (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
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
        let cols = params.get_int("columns", 24, 4, 96) as usize;
        let rows = params.get_int("rows", 14, 4, 96) as usize;
        let depth = params.get_double("depth", 0.45, 0.0, 1.2) as f32;
        let light_rad =
            (params.get_double("light_angle", 135.0, -180.0, 180.0) as f32).to_radians();
        let gap = params.get_double("gap", 0.08, 0.0, 0.35) as f32;
        let bevel = params.get_double("bevel", 0.65, 0.0, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        // Precompute cell center colors & heights once per frame (bounded <= 96*96 = 9216 cells).
        let cols_f = cols as f32;
        let rows_f = rows as f32;
        let mut cell_colors = vec![Rgba32F::BLACK; cols.saturating_mul(rows)];
        let mut cell_heights = vec![0.0_f32; cols.saturating_mul(rows)];
        for cy in 0..rows {
            let vc = (cy as f32 + 0.5) / rows_f;
            for cx in 0..cols {
                let uc = (cx as f32 + 0.5) / cols_f;
                let px = src.sample_bilinear(uc, vc, true).sanitized();
                let h = safe_clamp_f32(px.luma_rec709().max(0.0).sqrt(), 0.0, 1.0);
                let idx = cy * cols + cx;
                if let Some(slot) = cell_colors.get_mut(idx) {
                    *slot = px;
                }
                if let Some(h_slot) = cell_heights.get_mut(idx) {
                    *h_slot = h;
                }
            }
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let (ly, lx) = light_rad.sin_cos();
        let half_face = (0.5 - gap * 0.5).max(0.15);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let gy = v * rows_f;
            let base_cy = (gy.floor() as isize).clamp(0, (rows - 1) as isize);

            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;
                let gx = u * cols_f;
                let base_cx = (gx.floor() as isize).clamp(0, (cols - 1) as isize);

                // Search 3x3 neighborhood of tiles to resolve perspective occlusion (tallest tile wins).
                let mut best_z = -1.0_f32;
                let mut best_color = Rgba32F::new(0.02, 0.02, 0.03, clean.a);

                for dy in -1..=1isize {
                    let ny = base_cy + dy;
                    if ny < 0 || ny >= rows as isize {
                        continue;
                    }
                    for dx in -1..=1isize {
                        let nx = base_cx + dx;
                        if nx < 0 || nx >= cols as isize {
                            continue;
                        }
                        let idx = (ny as usize) * cols + (nx as usize);
                        let Some(&tile_c) = cell_colors.get(idx) else {
                            continue;
                        };
                        let tile_h = cell_heights.get(idx).copied().unwrap_or(0.0);

                        // Perspective shift radiates outward from frame center proportional to height.
                        let tile_u = (nx as f32 + 0.5) / cols_f;
                        let tile_v = (ny as f32 + 0.5) / rows_f;
                        let shift_x = (tile_u - 0.5) * tile_h * depth * 1.4;
                        let shift_y = (tile_v - 0.5) * tile_h * depth * 1.4;

                        let face_cx = nx as f32 + 0.5 + shift_x;
                        let face_cy = ny as f32 + 0.5 + shift_y;
                        let rel_x = gx - face_cx;
                        let rel_y = gy - face_cy;

                        if rel_x.abs() <= half_face && rel_y.abs() <= half_face {
                            // Top face of extruded tile.
                            if tile_h > best_z {
                                best_z = tile_h;
                                let edge_x = (half_face - rel_x.abs()).min(0.14) / 0.14;
                                let edge_y = (half_face - rel_y.abs()).min(0.14) / 0.14;
                                let rim = 1.0 - edge_x.min(edge_y);
                                let bevel_dot = safe_clamp_f32(
                                    (rel_x * lx + rel_y * ly) * safe_div_f32(1.0, half_face, 1.0),
                                    -1.0,
                                    1.0,
                                );
                                let shade = (0.78 + 0.30 * tile_h + rim * bevel_dot * 0.45 * bevel)
                                    .max(0.15);
                                best_color = Rgba32F::new(
                                    tile_c.r.max(0.0) * shade,
                                    tile_c.g.max(0.0) * shade,
                                    tile_c.b.max(0.0) * shade,
                                    clean.a,
                                );
                            }
                        } else if depth > 1e-4 && tile_h > 0.02 {
                            // Check extruded side-wall volume between base cell and raised face.
                            let base_x = nx as f32 + 0.5;
                            let base_y = ny as f32 + 0.5;
                            let min_x = base_x.min(face_cx) - half_face;
                            let max_x = base_x.max(face_cx) + half_face;
                            let min_y = base_y.min(face_cy) - half_face;
                            let max_y = base_y.max(face_cy) + half_face;
                            if gx >= min_x && gx <= max_x && gy >= min_y && gy <= max_y {
                                let side_z = tile_h * 0.65;
                                if side_z > best_z {
                                    best_z = side_z;
                                    let wall_shade = (0.28 + 0.25 * (1.0 - bevel)).max(0.12);
                                    best_color = Rgba32F::new(
                                        tile_c.r.max(0.0) * wall_shade,
                                        tile_c.g.max(0.0) * wall_shade,
                                        tile_c.b.max(0.0) * wall_shade,
                                        clean.a,
                                    );
                                }
                            }
                        }
                    }
                }

                *o = if mix >= 1.0 - 1e-6 {
                    best_color
                } else {
                    clean.lerp(best_color, mix)
                };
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
    fn extrude_tiles_shades_relief_grid_deterministically_and_respects_identity() {
        let effect = ExtrudeTilesEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..48u32 {
                let v = if (16..32).contains(&x) && (8..24).contains(&y) {
                    0.95
                } else {
                    0.15
                };
                src.set_pixel(x, y, Rgba32F::new(v, v * 0.8, v * 0.6, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 32),
            rod: RectD::new(0.0, 0.0, 48.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_a, &active, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &active, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out_a, out_b);
        assert_ne!(out_a, src);
        // Bright center tile stays noticeably brighter than dark outer tile.
        assert!(out_a.get_pixel(24, 16).unwrap().r > out_a.get_pixel(4, 4).unwrap().r * 2.0);
    }
}
