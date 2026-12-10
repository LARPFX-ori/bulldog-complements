//! **Bulldog Glass Brokers** — 3D faceted geometric transitions, shatters, and crystalline optics.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use core::f32::consts::{PI, TAU};

pub mod chroma_displace;
pub mod crystal_zoom;
pub mod extrude_tiles;
pub mod frosted_pane;
pub mod polar_warp;
pub mod shatter_burst;
pub mod surface_3d;
pub mod voronoi;
pub use chroma_displace::{CHROMA_DISPLACE_ID, ChromaDisplaceEffect};
pub use crystal_zoom::{CRYSTAL_ZOOM_ID, CrystalZoomTransition};
pub use extrude_tiles::{EXTRUDE_TILES_ID, ExtrudeTilesEffect};
pub use frosted_pane::{FROSTED_PANE_ID, FrostedPaneEffect};
pub use polar_warp::{POLAR_WARP_ID, PolarWarpEffect};
pub use shatter_burst::{SHATTER_BURST_ID, ShatterBurstEffect};
pub use surface_3d::{SURFACE_3D_ID, Surface3dEffect};
pub use voronoi::{VORONOI_FRACTURE_ID, VoronoiFractureTransition};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, hash_2d, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f32, sanitize_f64,
};

/// OpenFX identifier for the Glass Brokers Facet Wipe 3D transition.
pub const FACET_WIPE_ID: &str = "br.com.bulldog.complements.glass_brokers.facet_wipe";

/// Deterministic 3D faceted tile-flip geometric transition with per-tile stagger
/// and directional specular bevel shading.
#[derive(Debug, Default)]
pub struct FacetWipeTransition;

impl EffectPlugin for FacetWipeTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FACET_WIPE_ID.to_owned(),
            label: "Bulldog Facet Wipe 3D".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Deterministic 3D rotating tile grid transition with directional facet illumination.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "columns",
                    "Columns",
                    "Number of horizontal geometric facets",
                    8,
                    2,
                    24,
                ),
                ParamDescriptor::int(
                    "rows",
                    "Rows",
                    "Number of vertical geometric facets",
                    5,
                    2,
                    24,
                ),
                ParamDescriptor::double(
                    "bevel_light",
                    "Facet Lighting",
                    "Directional shading intensity while tiles rotate",
                    0.4,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed controlling per-facet stagger timing",
                    7,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let cols = params.get_int("columns", 8, 2, 24) as f32;
        let rows = params.get_int("rows", 5, 2, 24) as f32;
        let bevel_light = params.get_double("bevel_light", 0.4, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 7, 0, 999_999) as u64;

        let width = output.width();
        let height = output.height();
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_idx = (v * rows).floor().clamp(0.0, rows - 1.0);
            for (x, out_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let col_idx = (u * cols).floor().clamp(0.0, cols - 1.0);

                // Deterministic tile delay combining diagonal wave + seeded jitter
                let diag = (col_idx / cols + row_idx / rows) * 0.25;
                let jitter = hash_2d(col_idx as i32, row_idx as i32, 0, seed) * 0.2;
                let start_t = diag + jitter;
                let duration = 0.55;
                let local_p = safe_clamp_f32((progress - start_t) / duration, 0.0, 1.0);
                let eased = local_p * local_p * (3.0 - 2.0 * local_p);

                let angle = eased * PI;
                let cos_a = angle.cos();
                let abs_cos = cos_a.abs();

                if abs_cos < 0.02 {
                    *out_px = Rgba32F::TRANSPARENT;
                    continue;
                }

                // Local coordinate inside the tile [-0.5, 0.5]
                let tile_u = u * cols - col_idx - 0.5;
                let foreshortened_u = tile_u / abs_cos;
                if !(-0.5..=0.5).contains(&foreshortened_u) {
                    *out_px = Rgba32F::TRANSPARENT;
                    continue;
                }

                let mapped_u = if cos_a >= 0.0 {
                    (col_idx + 0.5 + foreshortened_u) / cols
                } else {
                    (col_idx + 0.5 - foreshortened_u) / cols
                };

                let sample = if cos_a >= 0.0 {
                    from_img.sample_bilinear(mapped_u, v, true)
                } else {
                    to_img.sample_bilinear(mapped_u, v, true)
                };

                let shade = 1.0 - bevel_light * (1.0 - abs_cos);
                let glint = bevel_light * 0.25 * angle.sin().powi(4);
                *out_px = Rgba32F::new(
                    sample.r * shade + glint,
                    sample.g * shade + glint,
                    sample.b * shade + glint,
                    sample.a,
                );
            }
        })
    }
}

/// OpenFX identifier for the Glass Brokers Pixel Smear effect.
pub const PIXEL_SMEAR_ID: &str = "br.com.bulldog.complements.glass_brokers.pixel_smear";

/// Repeats the pixels lying on a movable line all the way to the frame edge.
#[derive(Debug, Default)]
pub struct PixelSmearEffect;

impl EffectPlugin for PixelSmearEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PIXEL_SMEAR_ID.to_owned(),
            label: "Bulldog Pixel Smear".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description:
                "Stretches the row of pixels on a movable line toward the frame edge, at any angle."
                    .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "position",
                    "Position",
                    "Where the smear line sits across the frame (1 = off-frame, no effect)",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "angle",
                    "Angle",
                    "Smear direction in degrees (0 = toward the right edge, 90 = toward the top)",
                    0.0,
                    -180.0,
                    180.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("position", 0.5, 0.0, 1.0) >= 1.0 - 1e-6).then_some(IdentityClip::Source)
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
        let position = params.get_double("position", 0.5, 0.0, 1.0) as f32;
        let angle = (params.get_double("angle", 0.0, -180.0, 180.0) as f32).to_radians();
        let (dy, dx) = angle.sin_cos();

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        // Pixel-index space, matching `sample_bilinear` (u = x / (width - 1)).
        let max_x = width.saturating_sub(1) as f32;
        let max_y = height.saturating_sub(1) as f32;
        let corners = [0.0, max_x * dx, max_y * dy, max_x * dx + max_y * dy];
        let t_min = corners.iter().copied().fold(f32::INFINITY, f32::min);
        let t_max = corners.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let t_line = t_min + position * (t_max - t_min);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                let py = y as f32;
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let px = x as f32;
                    let beyond = px * dx + py * dy - t_line;
                    // Sub-pixel tolerance: sin/cos rounding must not resample pixels on the line.
                    *o = if beyond <= 1e-3 {
                        s.sanitized()
                    } else {
                        // Project back onto the line along the smear direction.
                        let u = safe_div_f32(px - beyond * dx, max_x, 0.0);
                        let v = safe_div_f32(py - beyond * dy, max_y, 0.0);
                        src.sample_bilinear(u, v, true)
                    };
                }
            }
        })
    }
}

/// OpenFX identifier for the Glass Brokers Sector Mirror effect.
pub const SECTOR_MIRROR_ID: &str = "br.com.bulldog.complements.glass_brokers.sector_mirror";

#[inline]
fn mirror_unit(t: f32) -> f32 {
    let clean = sanitize_f32(t, 0.5);
    let m = clean.rem_euclid(2.0);
    safe_clamp_f32(if m > 1.0 { 2.0 - m } else { m }, 0.0, 1.0)
}

/// Polar sector-reflection mapping around a normalized center point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SectorMirror {
    center: [f32; 2],
    wedge: f32,
    half_wedge: f32,
    rotation_rad: f32,
    source_angle_rad: f32,
    inv_zoom: f32,
    mix: f32,
}

impl SectorMirror {
    /// Reads the symmetry settings from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let sectors = params.get_int("sectors", 6, 1, 24) as f32;
        let center = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let rotation_rad = (params.get_double("rotation", 0.0, -180.0, 180.0) as f32).to_radians();
        let source_angle_rad =
            (params.get_double("source_angle", 0.0, -180.0, 180.0) as f32).to_radians();
        let zoom = params.get_double("zoom", 1.0, 0.25, 4.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        Self {
            center,
            wedge: TAU / sectors,
            half_wedge: PI / sectors,
            rotation_rad,
            source_angle_rad,
            inv_zoom: safe_div_f32(1.0, zoom, 1.0),
            mix,
        }
    }

    /// Maps an output UV coordinate `(u, v)` to its reflected source UV in `[0, 1]^2`.
    #[inline]
    #[must_use]
    pub fn map_uv(&self, u: f32, v: f32, aspect: f32) -> (f32, f32) {
        let aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            1.0
        };
        let dx = (sanitize_f32(u, self.center[0]) - self.center[0]) * aspect;
        let dy = sanitize_f32(v, self.center[1]) - self.center[1];
        let r = (dx * dx + dy * dy).sqrt() * self.inv_zoom;
        let theta = dy.atan2(dx) - self.rotation_rad;
        let local = theta.rem_euclid(self.wedge);
        let folded = if local > self.half_wedge {
            self.wedge - local
        } else {
            local
        };
        let angle = folded + self.source_angle_rad;
        let (sin_a, cos_a) = angle.sin_cos();
        let su = self.center[0] + (r * cos_a) / aspect;
        let sv = self.center[1] + r * sin_a;
        (mirror_unit(su), mirror_unit(sv))
    }
}

/// Folds the image around a movable center into mirrored polar symmetry sectors.
#[derive(Debug, Default)]
pub struct SectorMirrorEffect;

impl EffectPlugin for SectorMirrorEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SECTOR_MIRROR_ID.to_owned(),
            label: "Bulldog Sector Mirror".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description:
                "Folds the frame around a movable center into seamless mirrored polar sectors."
                    .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "sectors",
                    "Sectors",
                    "Number of mirrored symmetry sectors around the center",
                    6,
                    1,
                    24,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized symmetry center position",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "rotation",
                    "Rotation",
                    "Output orientation of the symmetry axes in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "source_angle",
                    "Source Angle",
                    "Angle in degrees selecting which source wedge is reflected",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "zoom",
                    "Zoom",
                    "Radial magnification inside the mirrored chamber",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0) and full symmetry (1)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Symmetry Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::angle(
                    "rotation",
                    "Axis Angle",
                    Some("center"),
                    [0.5, 0.5],
                    0.20,
                    0.0,
                )
                .with_color([1.0, 0.80, 0.25, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::SpanLine {
                anchor_handle: Some(0),
                anchor_fallback: [0.5, 0.5],
                angle_param: Some("rotation".to_owned()),
                angle_offset_deg: 0.0,
                half_length: 0.35,
                color: [1.0, 0.80, 0.25, 0.65],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("mix", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let cfg = SectorMirror::from_params(params);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if cfg.mix <= 1e-6 {
            return output.copy_from(src);
        }

        let max_x = width.saturating_sub(1) as f32;
        let max_y = height.saturating_sub(1) as f32;
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = safe_div_f32(y as f32, max_y, 0.5);
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let u = safe_div_f32(x as f32, max_x, 0.5);
                    let (su, sv) = cfg.map_uv(u, v, aspect);
                    let sampled = src.sample_bilinear(su, sv, true);
                    *o = if cfg.mix >= 1.0 - 1e-6 {
                        sampled
                    } else {
                        s.sanitized()
                            .premultiply()
                            .lerp(sampled.premultiply(), cfg.mix)
                            .unpremultiply()
                    };
                }
            }
        })
    }
}

/// OpenFX identifier for the Glass Brokers Fluid Refract distortion effect.
pub const FLUID_REFRACT_ID: &str = "br.com.bulldog.complements.glass_brokers.fluid_refract";

const REFRACT_MODES: [&str; 3] = ["Concentric Rings", "Travelling Swell", "Spiral Twist"];
const REFRACT_EDGE_MODES: [&str; 3] = ["Mirror", "Clamp", "Transparent"];

#[inline]
fn mirror_coord(t: f32) -> f32 {
    let clean = sanitize_f32(t, 0.5);
    let m = clean.rem_euclid(2.0);
    safe_clamp_f32(if m > 1.0 { 2.0 - m } else { m }, 0.0, 1.0)
}

/// Deterministic animated optical refraction distortion (concentric rings, travelling swell,
/// and spiral vortex twist) with optional analytical specular crest sheen.
#[derive(Debug, Default)]
pub struct FluidRefractEffect;

impl EffectPlugin for FluidRefractEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FLUID_REFRACT_ID.to_owned(),
            label: "Bulldog Fluid Refract".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Deterministic animated refractive surface distortion supporting concentric rings, travelling swells, and spiral twists.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Pattern",
                    "Refractive surface field geometry",
                    0,
                    &REFRACT_MODES,
                ),
                ParamDescriptor::double(
                    "amplitude",
                    "Amplitude",
                    "Normalized refractive displacement strength (0 = off)",
                    0.025,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "frequency",
                    "Frequency",
                    "Spatial wave cycles per frame height (or vortex tightness in Spiral Twist)",
                    8.0,
                    0.5,
                    32.0,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Flow Speed",
                    "Deterministic phase animation speed per timeline unit",
                    0.15,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Origin",
                    "Normalized center for Concentric Rings and Spiral Twist",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Wave Angle",
                    "Propagation angle in degrees for Travelling Swell mode",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "sheen",
                    "Surface Sheen",
                    "Subtle linear specular crest highlight derived from the refractive slope",
                    0.15,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "edge_mode",
                    "Edge Mode",
                    "How displaced samples outside the frame boundary are filled",
                    0,
                    &REFRACT_EDGE_MODES,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Wave Origin")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::angle(
                    "angle_deg",
                    "Wave Angle",
                    Some("center"),
                    [0.5, 0.5],
                    0.18,
                    0.0,
                )
                .with_color([0.45, 0.92, 1.0, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::SpanLine {
                anchor_handle: Some(0),
                anchor_fallback: [0.5, 0.5],
                angle_param: Some("angle_deg".to_owned()),
                angle_offset_deg: 0.0,
                half_length: 0.32,
                color: [0.45, 0.92, 1.0, 0.65],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("amplitude", 0.025, 0.0, 0.25) <= 1e-6).then_some(IdentityClip::Source)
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
        let mode = params.get_choice("mode", 0, REFRACT_MODES.len());
        let amplitude = params.get_double("amplitude", 0.025, 0.0, 0.25) as f32;
        let frequency = params.get_double("frequency", 8.0, 0.5, 32.0) as f32;
        let speed = params.get_double("speed", 0.15, -2.0, 2.0) as f32;
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let angle = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let sheen = params.get_double("sheen", 0.15, 0.0, 1.0) as f32;
        let edge_mode = params.get_choice("edge_mode", 0, REFRACT_EDGE_MODES.len());

        if amplitude <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let (sin_a, cos_a) = angle.sin_cos();
        let phase = (sanitize_f64(ctx.frame_time, 0.0) as f32) * speed * TAU * 0.1;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dy = v - cy;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let dx = (u - cx) * aspect;

                let (su, sv, slope) = match mode {
                    1 => {
                        let along = dx * cos_a + dy * sin_a;
                        let across = -dx * sin_a + dy * cos_a;
                        let arg1 = along * frequency * TAU - phase;
                        let arg2 = (along * 0.6 + across * 0.35) * frequency * TAU + phase * 0.7;
                        let disp = (0.75 * arg1.sin() + 0.25 * arg2.sin()) * amplitude;
                        let sl = 0.75 * arg1.cos() + 0.25 * arg2.cos();
                        (u - sin_a * disp * inv_aspect, v + cos_a * disp, sl)
                    }
                    2 => {
                        let r2 = dx * dx + dy * dy;
                        let env = (-r2 * (0.8 + 0.25 * frequency)).exp();
                        let theta = amplitude * (18.0 + 3.0 * phase.sin()) * env;
                        let (st, ct) = theta.sin_cos();
                        let rx = dx * ct - dy * st;
                        let ry = dx * st + dy * ct;
                        (cx + rx * inv_aspect, cy + ry, (theta * 0.5).sin() * env)
                    }
                    _ => {
                        let r = (dx * dx + dy * dy).sqrt();
                        let (rx, ry) = if r > 1e-5 {
                            (dx / r, dy / r)
                        } else {
                            (0.0, 0.0)
                        };
                        let env = 1.0 / (1.0 + 1.5 * r);
                        let arg = r * frequency * TAU - phase;
                        let disp = arg.sin() * amplitude * env;
                        let sl = arg.cos() * env * (rx * 0.6 + ry * 0.8);
                        (u + rx * disp * inv_aspect, v + ry * disp, sl)
                    }
                };

                let mut px = match edge_mode {
                    1 => src.sample_bilinear(su, sv, true),
                    2 => src.sample_bilinear(su, sv, false),
                    _ => src.sample_bilinear(mirror_coord(su), mirror_coord(sv), true),
                };

                if sheen > 1e-6 && px.a > 1e-6 {
                    let spec = slope.max(0.0).powi(3) * sheen * 0.45;
                    px = Rgba32F::new(
                        sanitize_f32(px.r + spec, 0.0).max(0.0),
                        sanitize_f32(px.g + spec, 0.0).max(0.0),
                        sanitize_f32(px.b + spec, 0.0).max(0.0),
                        px.a,
                    );
                }
                *o = px;
            }
        })
    }
}

/// OpenFX identifier for the Glass Brokers Prism Facets crystalline mosaic effect.
pub const PRISM_FACETS_ID: &str = "br.com.bulldog.complements.glass_brokers.prism_facets";

const PRISM_GEOMETRIES: [&str; 3] = ["Equilateral Triangles", "Hexagonal Crystal", "Diamond Cut"];

#[derive(Clone, Copy)]
struct FacetHit {
    cell_x: i32,
    cell_y: i32,
    local_x: f32,
    local_y: f32,
    edge_dist: f32,
}

#[inline]
fn eval_triangle_facet(x: f32, y: f32) -> FacetHit {
    const H: f32 = 0.866_025_4; // sqrt(3) / 2
    let row_f = (y / H).floor();
    let row = row_f as i32;
    let ly = y / H - row_f;
    let x_shift = if row & 1 != 0 { x + 0.5 } else { x };
    let col_f = x_shift.floor();
    let col = col_f as i32;
    let lx = x_shift - col_f;

    let d_left = (2.0 * lx - ly) * 0.447_213_6;
    let d_right = (2.0 * (1.0 - lx) - ly) * 0.447_213_6;
    if d_left >= 0.0 && d_right >= 0.0 {
        let edge_dist = (ly * H).min(d_left).min(d_right).max(0.0);
        FacetHit {
            cell_x: col.saturating_mul(2),
            cell_y: row,
            local_x: lx - 0.5,
            local_y: ly - 0.333_333_3,
            edge_dist,
        }
    } else if d_left < 0.0 {
        let edge_dist = ((1.0 - ly) * H).min(-d_left).max(0.0);
        FacetHit {
            cell_x: col.saturating_mul(2).saturating_sub(1),
            cell_y: row,
            local_x: lx,
            local_y: ly - 0.666_666_7,
            edge_dist,
        }
    } else {
        let edge_dist = ((1.0 - ly) * H).min(-d_right).max(0.0);
        FacetHit {
            cell_x: col.saturating_mul(2).saturating_add(1),
            cell_y: row,
            local_x: lx - 1.0,
            local_y: ly - 0.666_666_7,
            edge_dist,
        }
    }
}

#[inline]
fn eval_hex_facet(x: f32, y: f32) -> FacetHit {
    const SQRT3: f32 = 1.732_050_8;
    const INV_3: f32 = 1.0 / 3.0;
    // Pointy-top axial coordinates with unit hex radius.
    let qf = (SQRT3 * INV_3 * x - INV_3 * y) * 1.5;
    let rf = (2.0 * INV_3 * y) * 1.5;
    let sf = -qf - rf;

    let mut rq = qf.round();
    let mut rr = rf.round();
    let rs = sf.round();

    let dq = (rq - qf).abs();
    let dr = (rr - rf).abs();
    let ds = (rs - sf).abs();
    if dq > dr && dq > ds {
        rq = -rr - rs;
    } else if dr > ds {
        rr = -rq - rs;
    }

    let cx = (SQRT3 * (rq + 0.5 * rr)) / 1.5;
    let cy = (1.5 * rr) / 1.5;
    let dx = x - cx;
    let dy = y - cy;
    let ax = dx.abs();
    let ay = dy.abs();
    // Exact pointy-top hexagon apothem distance.
    let hex_r = (ax * 0.866_025_4 + ay * 0.5).max(ax);
    let edge_dist = (0.577_350_26 - hex_r).max(0.0);

    FacetHit {
        cell_x: rq as i32,
        cell_y: rr as i32,
        local_x: dx,
        local_y: dy,
        edge_dist,
    }
}

#[inline]
fn eval_diamond_facet(x: f32, y: f32) -> FacetHit {
    const S: f32 = core::f32::consts::FRAC_1_SQRT_2;
    let rx = (x + y) * S;
    let ry = (y - x) * S;
    let cx_f = rx.floor();
    let cy_f = ry.floor();
    let fx = rx - cx_f;
    let fy = ry - cy_f;
    let edge_dist = fx.min(1.0 - fx).min(fy.min(1.0 - fy)).max(0.0);
    FacetHit {
        cell_x: cx_f as i32,
        cell_y: cy_f as i32,
        local_x: fx - 0.5,
        local_y: fy - 0.5,
        edge_dist,
    }
}

/// Crystalline triangular, hexagonal, and diamond refractive glass mosaic with
/// per-facet UV displacement, chromatic prism dispersion, and directional bevel lighting.
#[derive(Debug, Default)]
pub struct PrismFacetsEffect;

impl EffectPlugin for PrismFacetsEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PRISM_FACETS_ID.to_owned(),
            label: "Bulldog Prism Facets".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Refractive triangular, hexagonal, and diamond crystal mosaic with per-facet UV offset, chromatic prism dispersion, and bevel shading.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "geometry",
                    "Facet Geometry",
                    "Crystalline tiling pattern (Equilateral Triangles, Hexagonal Crystal, or Diamond Cut)",
                    0,
                    &PRISM_GEOMETRIES,
                ),
                ParamDescriptor::double(
                    "cell_size",
                    "Facet Size",
                    "Normalized facet size relative to frame height",
                    0.075,
                    0.015,
                    0.35,
                ),
                ParamDescriptor::double(
                    "refraction",
                    "Refraction",
                    "Normalized UV displacement strength per tilted crystal facet",
                    0.04,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "dispersion",
                    "Prism Dispersion",
                    "Chromatic R/G/B separation along each facet refraction vector",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "bevel_lighting",
                    "Bevel Lighting",
                    "Directional facet shading and specular glints along crystal ridges",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "light_angle",
                    "Light Angle",
                    "Azimuth direction of the directional key light in degrees",
                    45.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed controlling crystal facet orientations",
                    53,
                    0,
                    999_999,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and prismatic crystal mosaic (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let refraction = params.get_double("refraction", 0.04, 0.0, 0.25);
        let lighting = params.get_double("bevel_lighting", 0.45, 0.0, 1.0);
        if mix <= 1e-6 || (refraction <= 1e-6 && lighting <= 1e-6) {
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
        if self.is_identity(params, ctx.frame_time).is_some() {
            return output.copy_from(src);
        }

        let geometry = params.get_choice("geometry", 0, PRISM_GEOMETRIES.len());
        let cell_size = params.get_double("cell_size", 0.075, 0.015, 0.35) as f32;
        let refraction = params.get_double("refraction", 0.04, 0.0, 0.25) as f32;
        let dispersion = params.get_double("dispersion", 0.35, 0.0, 1.0) as f32;
        let lighting = params.get_double("bevel_lighting", 0.45, 0.0, 1.0) as f32;
        let light_rad = (params.get_double("light_angle", 45.0, -180.0, 180.0) as f32).to_radians();
        let seed = params.get_int("seed", 53, 0, 999_999) as u64;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let inv_cell = safe_div_f32(1.0, cell_size, 10.0);

        // Normalized directional light vector (elevated 45 deg above the glass plane).
        let lx = light_rad.cos() * 0.707_106_77;
        let ly = light_rad.sin() * 0.707_106_77;
        let lz = 0.707_106_77_f32;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = v * inv_cell;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (orig, out_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let px = u * aspect * inv_cell;

                let hit = match geometry {
                    1 => eval_hex_facet(px, py),
                    2 => eval_diamond_facet(px, py),
                    _ => eval_triangle_facet(px, py),
                };

                // Deterministic per-facet crystal plane tilt combined with subtle pyramid bevel.
                let tilt_x = (hash_2d(hit.cell_x, hit.cell_y, 0, seed) * 2.0 - 1.0) * 0.85
                    + hit.local_x * 0.35;
                let tilt_y = (hash_2d(hit.cell_x, hit.cell_y, 1, seed) * 2.0 - 1.0) * 0.85
                    + hit.local_y * 0.35;

                let du = tilt_x * refraction * inv_aspect;
                let dv = tilt_y * refraction;

                let (mut r, mut g, mut b, alpha) = if dispersion <= 1e-4 {
                    let s = src.sample_bilinear(u + du, v + dv, true);
                    (s.r, s.g, s.b, s.a)
                } else {
                    let sr = src.sample_bilinear(
                        u + du * (1.0 + 0.55 * dispersion),
                        v + dv * (1.0 + 0.55 * dispersion),
                        true,
                    );
                    let sg = src.sample_bilinear(u + du, v + dv, true);
                    let sb = src.sample_bilinear(
                        u + du * (1.0 - 0.55 * dispersion),
                        v + dv * (1.0 - 0.55 * dispersion),
                        true,
                    );
                    (sr.r, sg.g, sb.b, sg.a)
                };

                if lighting > 1e-5 {
                    let n_len = (tilt_x * tilt_x + tilt_y * tilt_y + 1.0).sqrt();
                    let inv_n = safe_div_f32(1.0, n_len, 1.0);
                    let ndotl = safe_clamp_f32((tilt_x * lx + tilt_y * ly + lz) * inv_n, 0.0, 1.0);
                    let shade = (1.0 - lighting * 0.45) + lighting * 0.72 * ndotl;
                    // Crisp specular edge glint along facet boundaries.
                    let bevel_glint = (1.0 - safe_clamp_f32(hit.edge_dist / 0.055, 0.0, 1.0))
                        .powi(2)
                        * 0.24
                        * lighting
                        * (0.35 + 0.65 * ndotl);
                    r = r * shade + bevel_glint;
                    g = g * shade + bevel_glint;
                    b = b * shade + bevel_glint;
                }

                let faceted = Rgba32F::new(
                    sanitize_f32(r, 0.0).max(0.0),
                    sanitize_f32(g, 0.0).max(0.0),
                    sanitize_f32(b, 0.0).max(0.0),
                    alpha,
                );
                *out_px = if mix >= 1.0 - 1e-6 {
                    faceted
                } else {
                    orig.sanitized().lerp(faceted, mix)
                };
            }
        })
    }
}

/// Returns static descriptors for every plugin in the Glass Brokers suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the Glass Brokers suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(FacetWipeTransition),
        Box::new(PixelSmearEffect),
        Box::new(SectorMirrorEffect),
        Box::new(VoronoiFractureTransition),
        Box::new(FluidRefractEffect),
        Box::new(PrismFacetsEffect),
        Box::new(FrostedPaneEffect),
        Box::new(ExtrudeTilesEffect),
        Box::new(PolarWarpEffect),
        Box::new(CrystalZoomTransition),
        Box::new(ChromaDisplaceEffect),
        Box::new(Surface3dEffect),
        Box::new(ShatterBurstEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        GLASS_BROKERS_FACET_WIPE,
        c"br.com.bulldog.complements.glass_brokers.facet_wipe",
        1,
        0,
        || Box::new(FacetWipeTransition)
    ),
    (
        GLASS_BROKERS_PIXEL_SMEAR,
        c"br.com.bulldog.complements.glass_brokers.pixel_smear",
        1,
        0,
        || Box::new(PixelSmearEffect)
    ),
    (
        GLASS_BROKERS_SECTOR_MIRROR,
        c"br.com.bulldog.complements.glass_brokers.sector_mirror",
        1,
        0,
        || Box::new(SectorMirrorEffect)
    ),
    (
        GLASS_BROKERS_VORONOI_FRACTURE,
        c"br.com.bulldog.complements.glass_brokers.voronoi_fracture",
        1,
        0,
        || Box::new(VoronoiFractureTransition)
    ),
    (
        GLASS_BROKERS_FLUID_REFRACT,
        c"br.com.bulldog.complements.glass_brokers.fluid_refract",
        1,
        0,
        || Box::new(FluidRefractEffect)
    ),
    (
        GLASS_BROKERS_PRISM_FACETS,
        c"br.com.bulldog.complements.glass_brokers.prism_facets",
        1,
        0,
        || Box::new(PrismFacetsEffect)
    ),
    (
        GLASS_BROKERS_FROSTED_PANE,
        c"br.com.bulldog.complements.glass_brokers.frosted_pane",
        1,
        0,
        || Box::new(FrostedPaneEffect)
    ),
    (
        GLASS_BROKERS_EXTRUDE_TILES,
        c"br.com.bulldog.complements.glass_brokers.extrude_tiles",
        1,
        0,
        || Box::new(ExtrudeTilesEffect)
    ),
    (
        GLASS_BROKERS_POLAR_WARP,
        c"br.com.bulldog.complements.glass_brokers.polar_warp",
        1,
        0,
        || Box::new(PolarWarpEffect)
    ),
    (
        GLASS_BROKERS_CRYSTAL_ZOOM,
        c"br.com.bulldog.complements.glass_brokers.crystal_zoom",
        1,
        0,
        || Box::new(CrystalZoomTransition)
    ),
    (
        GLASS_BROKERS_CHROMA_DISPLACE,
        c"br.com.bulldog.complements.glass_brokers.chroma_displace",
        1,
        0,
        || Box::new(ChromaDisplaceEffect)
    ),
    (
        GLASS_BROKERS_SURFACE_3D,
        c"br.com.bulldog.complements.glass_brokers.surface_3d",
        1,
        0,
        || Box::new(Surface3dEffect)
    ),
    (
        GLASS_BROKERS_SHATTER_BURST,
        c"br.com.bulldog.complements.glass_brokers.shatter_burst",
        1,
        0,
        || Box::new(ShatterBurstEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn facet_wipe_valid_and_deterministic() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = FacetWipeTransition;
        let mut pool = BufferPool::new();
        let mut a = pool.acquire(24, 24).unwrap();
        let mut b = pool.acquire(24, 24).unwrap();
        for px in a.pixels_mut() {
            *px = Rgba32F::new(1.0, 0.1, 0.1, 1.0);
        }
        for px in b.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.9, 0.2, 1.0);
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.5));

        let ctx = RenderContext {
            frame_time: 15.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&a),
            source_to: Some(&b),
            ..Default::default()
        };
        let mut out1 = pool.acquire(24, 24).unwrap();
        let mut out2 = pool.acquire(24, 24).unwrap();
        effect
            .render(&inputs, &mut out1, &params, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out2, &params, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out1, out2);
    }

    fn smear(src: &LinearFrame, position: f64, angle: f64) -> LinearFrame {
        let mut params = ParamSet::defaults_from(&PixelSmearEffect.descriptor().params);
        params.insert("position", ParamValue::Double(position));
        params.insert("angle", ParamValue::Double(angle));
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, src.width() as i32, src.height() as i32),
            rod: RectD::new(0.0, 0.0, f64::from(src.width()), f64::from(src.height())),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut pool = BufferPool::new();
        let mut out = pool.acquire(1, 1).unwrap();
        PixelSmearEffect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        out
    }

    fn gradient(w: u32, h: u32) -> LinearFrame {
        let mut pool = BufferPool::new();
        let mut f = pool.acquire(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let px = Rgba32F::new(x as f32, y as f32, 0.5, 1.0);
                f.pixels_mut()[(y * w + x) as usize] = px;
            }
        }
        f
    }

    #[test]
    fn pixel_smear_repeats_the_line_to_the_edge() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let src = gradient(8, 4);

        // Rightward: line at x = 3.5, so columns 4..8 all hold the 3/4 blend.
        let out = smear(&src, 0.5, 0.0);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(out.get_pixel(x, y), src.get_pixel(x, y));
            }
            for x in 4..8 {
                let px = out.get_pixel(x, y).unwrap();
                assert!((px.r - 3.5).abs() < 1e-4 && (px.g - y as f32).abs() < 1e-4);
            }
        }

        // 90 deg: toward higher rows (up on screen, OFX rows are bottom-up); rows 2..4 repeat the 1/2 blend.
        let out = smear(&src, 0.5, 90.0);
        for x in 0..8 {
            assert_eq!(out.get_pixel(x, 0), src.get_pixel(x, 0));
            for y in 2..4 {
                let px = out.get_pixel(x, y).unwrap();
                assert!((px.g - 1.5).abs() < 1e-4 && (px.r - x as f32).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn pixel_smear_identity_and_hostile_frames() {
        let mut params = ParamSet::defaults_from(&PixelSmearEffect.descriptor().params);
        assert_eq!(PixelSmearEffect.is_identity(&params, 0.0), None);
        params.insert("position", ParamValue::Double(1.0));
        assert_eq!(
            PixelSmearEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        // Full extent at any angle leaves the frame untouched.
        let src = gradient(5, 3);
        for angle in [-180.0, -45.0, 30.0, 135.0] {
            assert_eq!(smear(&src, 1.0, angle), src);
        }

        // 1x1 and non-finite pixels stay finite.
        let mut pool = BufferPool::new();
        let mut tiny = pool.acquire(1, 1).unwrap();
        tiny.pixels_mut()[0] = Rgba32F::new(f32::NAN, f32::INFINITY, 0.2, 1.0);
        for angle in [0.0, 45.0, 180.0] {
            let px = smear(&tiny, 0.0, angle).get_pixel(0, 0).unwrap();
            for c in [px.r, px.g, px.b, px.a] {
                assert!(c.is_finite(), "{px:?}");
            }
        }
    }

    fn render_mirror(src: &LinearFrame, params: &ParamSet) -> LinearFrame {
        let mut pool = BufferPool::new();
        let mut out = pool.acquire(1, 1).unwrap();
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, src.width() as i32, src.height() as i32),
            rod: RectD::new(0.0, 0.0, f64::from(src.width()), f64::from(src.height())),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        SectorMirrorEffect
            .render(&inputs, &mut out, params, &ctx, &mut pool)
            .unwrap();
        out
    }

    #[test]
    fn sector_mirror_is_symmetric_across_wedges() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        // 4 sectors around (0.5, 0.5) on a square frame: all 4 quadrants match radially.
        let mut params = ParamSet::defaults_from(&SectorMirrorEffect.descriptor().params);
        params.insert("sectors", ParamValue::Int(4));
        let cfg = SectorMirror::from_params(&params);

        let a = cfg.map_uv(0.7, 0.6, 1.0);
        let b = cfg.map_uv(0.3, 0.6, 1.0);
        let c = cfg.map_uv(0.7, 0.4, 1.0);
        let d = cfg.map_uv(0.3, 0.4, 1.0);
        for other in [b, c, d] {
            assert!((a.0 - other.0).abs() < 1e-5, "{a:?} vs {other:?}");
            assert!((a.1 - other.1).abs() < 1e-5, "{a:?} vs {other:?}");
        }

        // Rendered square gradient exhibits horizontal and vertical symmetry.
        let src = gradient(17, 17);
        let out = render_mirror(&src, &params);
        let p_tl = out.get_pixel(3, 5).unwrap();
        let p_tr = out.get_pixel(13, 5).unwrap();
        let p_bl = out.get_pixel(3, 11).unwrap();
        for other in [p_tr, p_bl] {
            assert!((p_tl.r - other.r).abs() < 1e-4 && (p_tl.g - other.g).abs() < 1e-4);
        }
    }

    #[test]
    fn sector_mirror_identity_and_hostile_inputs() {
        let mut params = ParamSet::defaults_from(&SectorMirrorEffect.descriptor().params);
        assert_eq!(SectorMirrorEffect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(
            SectorMirrorEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let src = gradient(9, 5);
        assert_eq!(render_mirror(&src, &params), src);

        // 1x1 and non-finite pixels/coordinates stay finite and in range.
        let active = ParamSet::defaults_from(&SectorMirrorEffect.descriptor().params);
        let cfg = SectorMirror::from_params(&active);
        let (su, sv) = cfg.map_uv(f32::NAN, f32::INFINITY, 0.0);
        assert!((0.0..=1.0).contains(&su) && (0.0..=1.0).contains(&sv));

        let mut pool = BufferPool::new();
        let mut tiny = pool.acquire(1, 1).unwrap();
        tiny.pixels_mut()[0] = Rgba32F::new(f32::NAN, f32::INFINITY, 0.4, 1.0);
        let px = render_mirror(&tiny, &active).get_pixel(0, 0).unwrap();
        for c in [px.r, px.g, px.b, px.a] {
            assert!(c.is_finite(), "{px:?}");
        }
    }

    #[test]
    fn voronoi_fracture_is_deterministic_reveals_incoming_and_respects_endpoints() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let effect = VoronoiFractureTransition;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(32, 24).unwrap();
        let mut to = pool.acquire(32, 24).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        params.insert("Transition", ParamValue::Double(0.45));
        let ctx = RenderContext {
            frame_time: 12.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 24),
            rod: RectD::new(0.0, 0.0, 32.0, 24.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut a = pool.acquire(1, 1).unwrap();
        let mut b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut a, &params, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut b, &params, &ctx, &mut pool)
            .unwrap();
        assert_eq!(a, b);
        // At mid-transition, both outgoing red shards and incoming blue background are visible.
        assert!(a.pixels().iter().any(|p| p.r > 0.5 && p.b < 0.3));
        assert!(a.pixels().iter().any(|p| p.b > 0.7 && p.r < 0.3));
        assert!(
            a.pixels()
                .iter()
                .all(|p| p.r.is_finite() && p.a.is_finite())
        );
    }

    #[test]
    fn fluid_refract_displaces_all_three_modes_deterministically_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = FluidRefractEffect;
        let mut id_params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_params, 0.0), None);
        id_params.insert("amplitude", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 24).unwrap();
        for y in 0..24u32 {
            for x in 0..24u32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(x as f32 / 23.0, y as f32 / 23.0, 0.5, 1.0),
                );
            }
        }
        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };

        for mode in 0..REFRACT_MODES.len() {
            let mut params = ParamSet::defaults_from(&effect.descriptor().params);
            params.insert("mode", ParamValue::Choice(mode));
            params.insert("amplitude", ParamValue::Double(0.08));
            params.insert("speed", ParamValue::Double(0.5));

            let mut f10_a = pool.acquire(1, 1).unwrap();
            let mut f25 = pool.acquire(1, 1).unwrap();
            let mut f10_b = pool.acquire(1, 1).unwrap();
            effect
                .render(&inputs, &mut f10_a, &params, &mk_ctx(10.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut f25, &params, &mk_ctx(25.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut f10_b, &params, &mk_ctx(10.0), &mut pool)
                .unwrap();

            assert_eq!(f10_a, f10_b);
            assert_ne!(f10_a, f25);
            assert_ne!(f10_a, src);
            assert!(
                f10_a
                    .pixels()
                    .iter()
                    .all(|p| p.r.is_finite() && p.a.is_finite())
            );
        }
    }

    #[test]
    fn prism_facets_refracts_all_three_geometries_disperses_rgb_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = PrismFacetsEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..48u32 {
                let v = x as f32 / 47.0;
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 32),
            rod: RectD::new(0.0, 0.0, 48.0, 32.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };

        for geom in 0..PRISM_GEOMETRIES.len() {
            let mut p = ParamSet::defaults_from(&effect.descriptor().params);
            p.insert("geometry", ParamValue::Choice(geom));
            p.insert("refraction", ParamValue::Double(0.12));
            p.insert("dispersion", ParamValue::Double(0.8));

            let mut out_a = pool.acquire(1, 1).unwrap();
            let mut out_b = pool.acquire(1, 1).unwrap();
            effect
                .render(&inputs, &mut out_a, &p, &ctx, &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut out_b, &p, &ctx, &mut pool)
                .unwrap();

            assert_eq!(out_a, out_b);
            assert_ne!(out_a, src);
            // Chromatic prism dispersion separates neutral grey gradient into R != B.
            assert!(
                out_a.pixels().iter().any(|px| (px.r - px.b).abs() > 0.03),
                "geometry {geom} should produce chromatic prism dispersion"
            );
        }
    }
}
