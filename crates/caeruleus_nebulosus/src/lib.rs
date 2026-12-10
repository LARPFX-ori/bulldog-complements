//! **Bulldog Caeruleus Nebulosus** — Production utilities, framing mattes, and essential video tools.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod callout_tag;
pub mod data_counter;
pub mod gradient_ramp;
pub mod grid_mosaic;
pub mod kinetic_transform;
pub mod lower_third;
pub mod mirror_reflect;
pub mod multi_stroke;
pub mod privacy_mask;
pub mod quick_fix;
pub mod route_trace;
pub mod safe_guides;
pub mod solid_canvas;
pub mod split_layout;
pub mod test_bars;
pub mod text_title;
pub mod timecode_slate;
pub mod video_scopes;
pub use callout_tag::{CALLOUT_TAG_ID, CalloutTagEffect};
pub use data_counter::{DATA_COUNTER_ID, DataCounterEffect};
pub use gradient_ramp::{GRADIENT_RAMP_ID, GradientRampEffect};
pub use grid_mosaic::{GRID_MOSAIC_ID, GridMosaicEffect};
pub use kinetic_transform::{KINETIC_TRANSFORM_ID, KineticTransformEffect};
pub use lower_third::{LOWER_THIRD_ID, LowerThirdEffect};
pub use mirror_reflect::{MIRROR_REFLECT_ID, MirrorReflectEffect};
pub use multi_stroke::{MULTI_STROKE_ID, MultiStrokeEffect};
pub use privacy_mask::{PRIVACY_MASK_ID, PrivacyMaskEffect};
pub use quick_fix::{QUICK_FIX_ID, QuickFixEffect};
pub use route_trace::{ROUTE_TRACE_ID, RouteTraceEffect};
pub use safe_guides::{SAFE_GUIDES_ID, SafeGuidesEffect};
pub use solid_canvas::{SOLID_CANVAS_ID, SolidCanvasGenerator};
pub use split_layout::{SPLIT_LAYOUT_ID, SplitLayoutEffect};
pub use test_bars::{TEST_BARS_ID, TestBarsGenerator};
pub use text_title::{TEXT_TITLE_ID, TextTitleEffect};
pub use timecode_slate::{TIMECODE_SLATE_ID, TimecodeSlateGenerator};
pub use video_scopes::{VIDEO_SCOPES_ID, VideoScopesEffect};

use core::f32::consts::{PI, TAU};

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RectD, RenderContext, RenderInputs, Rgba32F, normalized_radius_to_pixels, render_rows_parallel,
    safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Letterbox Matte utility.
pub const LETTERBOX_MATTE_ID: &str =
    "br.com.bulldog.complements.caeruleus_nebulosus.letterbox_matte";

/// Resolution-independent anti-aliased letterbox / aspect-ratio framing matte.
#[derive(Debug, Default)]
pub struct LetterboxMatteEffect;

impl EffectPlugin for LetterboxMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LETTERBOX_MATTE_ID.to_owned(),
            label: "Bulldog Letterbox Matte".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent top and bottom framing matte with feathered edge."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "bar_height",
                    "Bar Height",
                    "Normalized height of each matte bar (0.0 to 0.45 of frame height)",
                    0.12,
                    0.0,
                    0.45,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Feather",
                    "Normalized edge feathering width",
                    0.002,
                    0.0,
                    0.1,
                ),
                ParamDescriptor::double("opacity", "Opacity", "Matte opacity", 1.0, 0.0, 1.0),
                ParamDescriptor::rgba(
                    "color",
                    "Matte Color",
                    "Linear color of the letterbox bars",
                    [0.0, 0.0, 0.0, 1.0],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let bar = params.get_double("bar_height", 0.12, 0.0, 0.45);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        if bar <= 1e-6 || opacity <= 1e-6 {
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
        let bar = params.get_double("bar_height", 0.12, 0.0, 0.45) as f32;
        let feather = params.get_double("feather", 0.002, 0.0, 0.1) as f32;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        let [cr, cg, cb, ca] = params.get_rgba("color", [0.0, 0.0, 0.0, 1.0]);
        let matte_color = Rgba32F::new(cr, cg, cb, ca);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dist_from_edge = v.min(1.0 - v);
            let mask = if feather <= 1e-6 {
                if dist_from_edge < bar { 1.0 } else { 0.0 }
            } else {
                let t = safe_clamp_f32((bar - dist_from_edge) / feather + 0.5, 0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            let blend = safe_clamp_f32(mask * opacity * matte_color.a, 0.0, 1.0);

            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    if blend <= 1e-6 {
                        *o = *s;
                    } else {
                        let fg = Rgba32F::new(matte_color.r, matte_color.g, matte_color.b, blend);
                        *o = fg.over(*s);
                    }
                }
            }
        })
    }
}

/// OpenFX identifier for the Caeruleus Nebulosus Shape Matte utility.
pub const SHAPE_MATTE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.shape_matte";

const SHAPE_KINDS: [&str; 3] = ["Ellipse", "Rounded Rect", "Polygon"];

/// Geometric 2D signed-distance mask supporting ellipse, rounded rectangle, and regular N-gon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeMask {
    shape: usize,
    center: [f32; 2],
    rx: f32,
    ry: f32,
    corner_radius: f32,
    sides: f32,
    cos_r: f32,
    sin_r: f32,
    feather: f32,
    invert: bool,
    opacity: f32,
}

impl ShapeMask {
    /// Builds the mask geometry from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let shape = params.get_choice("shape", 0, SHAPE_KINDS.len());
        let center = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let rx = (params.get_double("width", 0.6, 0.0, 2.0) as f32) * 0.5;
        let ry = (params.get_double("height", 0.6, 0.0, 2.0) as f32) * 0.5;
        let corner_radius = params.get_double("corner_radius", 0.15, 0.0, 1.0) as f32;
        let sides = params.get_int("sides", 6, 3, 12) as f32;
        let rot = (params.get_double("rotation", 0.0, -180.0, 180.0) as f32).to_radians();
        let (sin_r, cos_r) = (-rot).sin_cos();
        let feather = params.get_double("feather", 0.02, 0.0, 0.5) as f32;
        let invert = params.get_bool("invert", false);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        Self {
            shape,
            center,
            rx,
            ry,
            corner_radius,
            sides,
            cos_r,
            sin_r,
            feather,
            invert,
            opacity,
        }
    }

    /// Signed distance to the shape boundary in isotropic height units (`< 0` inside, `> 0` outside).
    #[inline]
    #[must_use]
    pub fn signed_distance(&self, u: f32, v: f32, aspect: f32) -> f32 {
        let aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            1.0
        };
        let dx = (sanitize_f32(u, self.center[0]) - self.center[0]) * aspect;
        let dy = sanitize_f32(v, self.center[1]) - self.center[1];
        let px = dx * self.cos_r - dy * self.sin_r;
        let py = dx * self.sin_r + dy * self.cos_r;

        if self.rx <= 1e-5 || self.ry <= 1e-5 {
            return (px * px + py * py).sqrt();
        }

        match self.shape {
            1 => {
                // Exact Euclidean SDF for a rounded rectangle.
                let r =
                    (self.corner_radius * self.rx.min(self.ry)).clamp(0.0, self.rx.min(self.ry));
                let qx = px.abs() - (self.rx - r);
                let qy = py.abs() - (self.ry - r);
                let ox = qx.max(0.0);
                let oy = qy.max(0.0);
                (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
            }
            2 => {
                // Exact regular N-gon SDF in normalized unit circle, scaled back by min half-extent.
                let nx = px / self.rx;
                let ny = py / self.ry;
                let sector = TAU / self.sides;
                let half = PI / self.sides;
                let theta = ny.atan2(nx);
                let local = (theta + half).rem_euclid(sector) - half;
                let r_len = (nx * nx + ny * ny).sqrt();
                let edge_d = r_len * local.cos() - half.cos();
                let edge_t = (r_len * local.sin().abs() - half.sin()).max(0.0);
                let unit_sdf = if edge_d > 0.0 {
                    (edge_d * edge_d + edge_t * edge_t).sqrt()
                } else {
                    edge_d
                };
                unit_sdf * self.rx.min(self.ry)
            }
            _ => {
                // Gradient-normalized ellipse SDF (exact for circles, uniform feather on ellipses).
                let nx = px / self.rx;
                let ny = py / self.ry;
                let k0 = (nx * nx + ny * ny).sqrt();
                let gx = nx / self.rx;
                let gy = ny / self.ry;
                let k1 = (gx * gx + gy * gy).sqrt();
                if k1 > 1e-6 {
                    k0 * (k0 - 1.0) / k1
                } else {
                    -self.rx.min(self.ry)
                }
            }
        }
    }

    /// Evaluates the alpha multiplier in `[0.0, 1.0]` at normalized coordinates `(u, v)`.
    #[inline]
    #[must_use]
    pub fn coverage(&self, u: f32, v: f32, aspect: f32) -> f32 {
        let d = self.signed_distance(u, v, aspect);
        let inside = if self.feather <= 1e-6 {
            if d <= 0.0 { 1.0 } else { 0.0 }
        } else {
            let t = safe_clamp_f32(0.5 - d / self.feather, 0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let keep = if self.invert { 1.0 - inside } else { inside };
        safe_clamp_f32(1.0 - self.opacity * (1.0 - keep), 0.0, 1.0)
    }

    /// Applies the geometric alpha mask to one straight-alpha linear pixel.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F, u: f32, v: f32, aspect: f32) -> Rgba32F {
        let p = px.sanitized();
        let a = p.a * self.coverage(u, v, aspect);
        if a <= 1e-6 {
            Rgba32F::TRANSPARENT
        } else {
            Rgba32F::new(p.r, p.g, p.b, safe_clamp_f32(a, 0.0, 1.0))
        }
    }
}

/// Resolution-independent geometric alpha matte (ellipse, rounded rectangle, or regular polygon).
#[derive(Debug, Default)]
pub struct ShapeMatteEffect;

impl EffectPlugin for ShapeMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SHAPE_MATTE_ID.to_owned(),
            label: "Bulldog Shape Matte".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent geometric alpha matte (ellipse, rounded rectangle, or regular polygon) with smooth feather and inversion.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "shape",
                    "Shape",
                    "Geometric silhouette used for the alpha mask",
                    0,
                    &SHAPE_KINDS,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized shape center position",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "width",
                    "Width",
                    "Shape width in isotropic frame-height units",
                    0.6,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "height",
                    "Height",
                    "Shape height in isotropic frame-height units",
                    0.6,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "corner_radius",
                    "Corner Radius",
                    "Relative corner rounding for Rounded Rect (0 = sharp, 1 = pill)",
                    0.15,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "sides",
                    "Polygon Sides",
                    "Number of edges for Polygon shape",
                    6,
                    3,
                    12,
                ),
                ParamDescriptor::double(
                    "rotation",
                    "Rotation",
                    "Shape rotation in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Feather",
                    "Normalized soft edge width around the silhouette",
                    0.02,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert",
                    "Punch a hole inside the shape instead of keeping the interior",
                    false,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Matte Strength",
                    "Strength of alpha masking (0 = pass-through, 1 = full cutout)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let shape = params.get_choice("shape", 0, SHAPE_KINDS.len());
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::box_corner_xy(
                    "width",
                    "height",
                    "Size",
                    "center",
                    true,
                    [0.5625, 1.0],
                    Some("rotation"),
                )
                .with_color([1.0, 0.78, 0.22, 1.0]),
                OverlayHandle::angle(
                    "rotation",
                    "Rotation",
                    Some("center"),
                    [0.5, 0.5],
                    0.20,
                    90.0,
                )
                .with_color([0.45, 0.95, 0.68, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::BoxXY {
                center_handle: 0,
                width_param: "width".to_owned(),
                height_param: "height".to_owned(),
                rotation_param: Some("rotation".to_owned()),
                scale: [0.5625, 1.0],
                ellipse: shape == 0,
                color: [1.0, 0.78, 0.22, 0.85],
                dashed: false,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("opacity", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let mask = ShapeMask::from_params(params);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if mask.opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = mask.apply(*s, u, v, aspect);
                }
            }
        })
    }
}

/// OpenFX identifier for the Caeruleus Nebulosus Drop Cast shadow utility.
pub const DROP_CAST_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.drop_cast";

const DEFAULT_SHADOW_COLOR: [f64; 4] = [0.0, 0.0, 0.0, 1.0];

/// Resolution-independent soft alpha-projected shadow with RoD/RoI expansion.
#[derive(Debug, Default)]
pub struct DropCastEffect;

impl DropCastEffect {
    fn shadow_padding(rect: RectD, params: &ParamSet) -> f64 {
        let opacity = params.get_double("opacity", 0.75, 0.0, 1.0);
        let shadow_only = params.get_bool("shadow_only", false);
        if opacity <= 1e-6 && !shadow_only {
            return 0.0;
        }
        let dist = params.get_double("distance", 0.03, 0.0, 0.25);
        let soft = params.get_double("softness", 0.02, 0.0, 0.15);
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        let blur_pad = (soft * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0);
        dist * ref_dim + blur_pad
    }
}

impl EffectPlugin for DropCastEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DROP_CAST_ID.to_owned(),
            label: "Bulldog Drop Cast".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent soft alpha-projected shadow composited behind the source layer with RoD/RoI expansion.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "distance",
                    "Distance",
                    "Shadow displacement normalized to the shorter frame dimension",
                    0.03,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Angle",
                    "Shadow cast direction in degrees (-45 casts down-right)",
                    -45.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Shadow blur radius normalized to the shorter frame dimension",
                    0.02,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Shadow opacity multiplier (0 = off)",
                    0.75,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "shadow_color",
                    "Shadow Color",
                    "Linear color tint of the projected shadow",
                    DEFAULT_SHADOW_COLOR,
                ),
                ParamDescriptor::boolean(
                    "shadow_only",
                    "Shadow Only",
                    "Output only the projected shadow without compositing the source foreground",
                    false,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.75, 0.0, 1.0);
        let shadow_only = params.get_bool("shadow_only", false);
        (opacity <= 1e-6 && !shadow_only).then_some(IdentityClip::Source)
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::shadow_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::shadow_padding(render_window, params);
        render_window.expand(pad, pad)
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let dist = params.get_double("distance", 0.03, 0.0, 0.25) as f32;
        let angle = (params.get_double("angle_deg", -45.0, -180.0, 180.0) as f32).to_radians();
        let soft = params.get_double("softness", 0.02, 0.0, 0.15);
        let opacity = params.get_double("opacity", 0.75, 0.0, 1.0) as f32;
        let [sr, sg, sb, _] = params.get_rgba("shadow_color", DEFAULT_SHADOW_COLOR);
        let shadow_only = params.get_bool("shadow_only", false);

        if opacity <= 1e-6 && !shadow_only {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        let w_f = width as f32;
        let h_f = height as f32;
        let min_dim = w_f.min(h_f);
        let inv_w = safe_div_f32(1.0, w_f, 1.0);
        let inv_h = safe_div_f32(1.0, h_f, 1.0);
        let (sin_a, cos_a) = angle.sin_cos();
        let off_u = cos_a * dist * safe_div_f32(min_dim, w_f, 1.0);
        let off_v = sin_a * dist * safe_div_f32(min_dim, h_f, 1.0);

        let mut shifted = pool.acquire(width, height)?;
        let shift_res = render_rows_parallel(&mut shifted, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, m) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let a = src.sample_bilinear(u - off_u, v - off_v, false).a;
                // Store alpha = 1.0 so gaussian_approx_blur convolves shadow coverage
                // without unpremultiplying away the smooth falloff into transparency.
                *m = Rgba32F::new(a, a, a, 1.0);
            }
        });
        if let Err(err) = shift_res {
            pool.release(shifted);
            return Err(err);
        }

        let blur_px = normalized_radius_to_pixels(soft, width, height, MAX_BLUR_RADIUS_PX);
        let shadow_map = if blur_px > 0 {
            let mut blurred = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let blur_res =
                gaussian_approx_blur(&shifted, &mut blurred, &mut scratch, blur_px, ctx.abort);
            pool.release(shifted);
            pool.release(scratch);
            if let Err(err) = blur_res {
                pool.release(blurred);
                return Err(err);
            }
            blurred
        } else {
            shifted
        };

        output.resize_clear(width, height)?;
        let src_pixels = src.pixels();
        let map_pixels = shadow_map.pixels();
        let w_usize = width as usize;

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(m_row)) =
                (src_pixels.get(range.clone()), map_pixels.get(range))
            {
                for ((s, m), o) in s_row.iter().zip(m_row.iter()).zip(out_row.iter_mut()) {
                    let sa = safe_clamp_f32(m.r * opacity, 0.0, 1.0);
                    let shadow = if sa <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        Rgba32F::new(sr.max(0.0), sg.max(0.0), sb.max(0.0), sa)
                    };
                    *o = if shadow_only { shadow } else { s.over(shadow) };
                }
            }
        });
        pool.release(shadow_map);
        comp_res
    }
}

/// OpenFX identifier for the Caeruleus Nebulosus Inset Frame utility.
pub const INSET_FRAME_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.inset_frame";

const DEFAULT_BORDER_COLOR: [f64; 4] = [1.0, 1.0, 1.0, 1.0];

#[inline]
fn rounded_box_sdf(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let r = safe_clamp_f32(radius, 0.0, half_w.min(half_h));
    let qx = px.abs() - (half_w - r);
    let qy = py.abs() - (half_h - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn smooth_edge(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-7 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - edge0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Resolution-independent framed inset card with crop, rounded corners, border, and soft shadow.
#[derive(Debug, Default)]
pub struct InsetFrameEffect;

impl InsetFrameEffect {
    fn is_neutral(params: &ParamSet) -> bool {
        let [px, py] = params.get_point2d("position", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let scale = params.get_double("scale", 0.55, 0.05, 2.0);
        let crop_x = params.get_double("crop_x", 0.0, 0.0, 0.45);
        let crop_y = params.get_double("crop_y", 0.0, 0.0, 0.45);
        let corner = params.get_double("corner_radius", 0.06, 0.0, 0.5);
        let border = params.get_double("border_width", 0.008, 0.0, 0.06);
        (px - 0.5).abs() <= 1e-6
            && (py - 0.5).abs() <= 1e-6
            && (scale - 1.0).abs() <= 1e-6
            && crop_x <= 1e-6
            && crop_y <= 1e-6
            && corner <= 1e-6
            && border <= 1e-6
    }
}

impl EffectPlugin for InsetFrameEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: INSET_FRAME_ID.to_owned(),
            label: "Bulldog Inset Frame".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent overlay card with scale, crop, rounded corners, anti-aliased border, and analytical shadow.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "position",
                    "Position",
                    "Normalized center position of the inset frame",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Uniform scale of the inset card relative to the full frame",
                    0.55,
                    0.05,
                    2.0,
                ),
                ParamDescriptor::double(
                    "crop_x",
                    "Crop Horizontal",
                    "Symmetrical crop fraction trimmed from left and right edges",
                    0.0,
                    0.0,
                    0.45,
                ),
                ParamDescriptor::double(
                    "crop_y",
                    "Crop Vertical",
                    "Symmetrical crop fraction trimmed from top and bottom edges",
                    0.0,
                    0.0,
                    0.45,
                ),
                ParamDescriptor::double(
                    "corner_radius",
                    "Corner Radius",
                    "Relative corner rounding of the inset card (0 = square, 0.5 = pill)",
                    0.06,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "border_width",
                    "Border Width",
                    "Border stroke thickness normalized to frame height",
                    0.008,
                    0.0,
                    0.06,
                ),
                ParamDescriptor::rgba(
                    "border_color",
                    "Border Color",
                    "Linear color of the inset frame border",
                    DEFAULT_BORDER_COLOR,
                ),
                ParamDescriptor::double(
                    "shadow_opacity",
                    "Shadow Opacity",
                    "Opacity of the analytical drop shadow behind the card (0 = off)",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "shadow_softness",
                    "Shadow Softness",
                    "Outer shadow spread normalized to frame height",
                    0.03,
                    0.002,
                    0.15,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("position", "Card Position")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::radius("scale", "Scale", Some("position"), [0.5, 0.5], 45.0, 0.5)
                    .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::BoxXY {
                center_handle: 0,
                width_param: "scale".to_owned(),
                height_param: "scale".to_owned(),
                rotation_param: None,
                scale: [1.0, 1.0],
                ellipse: false,
                color: [1.0, 0.78, 0.22, 0.82],
                dashed: false,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        Self::is_neutral(params).then_some(IdentityClip::Source)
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
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if Self::is_neutral(params) {
            return output.copy_from(src);
        }

        let [pos_x, pos_y] = params.get_point2d("position", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let scale = params.get_double("scale", 0.55, 0.05, 2.0) as f32;
        let crop_x = params.get_double("crop_x", 0.0, 0.0, 0.45) as f32;
        let crop_y = params.get_double("crop_y", 0.0, 0.0, 0.45) as f32;
        let corner_ratio = params.get_double("corner_radius", 0.06, 0.0, 0.5) as f32;
        let border_w = params.get_double("border_width", 0.008, 0.0, 0.06) as f32;
        let [br, bg, bb, ba] = params.get_rgba("border_color", DEFAULT_BORDER_COLOR);
        let shadow_op = params.get_double("shadow_opacity", 0.45, 0.0, 1.0) as f32;
        let shadow_soft = params.get_double("shadow_softness", 0.03, 0.002, 0.15) as f32;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_scale_x = safe_div_f32(1.0, aspect * scale, 1.0);
        let inv_scale_y = safe_div_f32(1.0, scale, 1.0);
        let aa = inv_h.max(1e-4);

        let half_w = 0.5 * aspect * scale * (1.0 - 2.0 * crop_x).max(0.02);
        let half_h = 0.5 * scale * (1.0 - 2.0 * crop_y).max(0.02);
        let min_side = half_w.min(half_h);
        let corner_r = safe_clamp_f32(corner_ratio * 2.0 * min_side, 0.0, min_side);
        let outer_w = half_w + border_w;
        let outer_h = half_h + border_w;
        let outer_r = corner_r + border_w;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = v - pos_y;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let px = (u - pos_x) * aspect;

                let d = rounded_box_sdf(px, py, half_w, half_h, corner_r);
                let inner_cov = smooth_edge(aa, -aa, d);
                let outer_cov = if border_w > 1e-6 {
                    smooth_edge(border_w + aa, border_w - aa, d)
                } else {
                    inner_cov
                };
                let border_cov = (outer_cov - inner_cov).max(0.0);

                let shadow_px = if shadow_op > 1e-6 {
                    let d_sh = rounded_box_sdf(px - 0.012, py + 0.016, outer_w, outer_h, outer_r);
                    if d_sh < shadow_soft {
                        let t = safe_clamp_f32(1.0 - d_sh.max(0.0) / shadow_soft, 0.0, 1.0);
                        let sa = shadow_op * t * t * (3.0 - 2.0 * t);
                        if sa > 1e-6 {
                            Rgba32F::new(0.0, 0.0, 0.0, sa)
                        } else {
                            Rgba32F::TRANSPARENT
                        }
                    } else {
                        Rgba32F::TRANSPARENT
                    }
                } else {
                    Rgba32F::TRANSPARENT
                };

                let border_px = if border_cov > 1e-6 && ba > 1e-6 {
                    Rgba32F::new(
                        br.max(0.0),
                        bg.max(0.0),
                        bb.max(0.0),
                        safe_clamp_f32(border_cov * ba, 0.0, 1.0),
                    )
                } else {
                    Rgba32F::TRANSPARENT
                };

                let img_px = if inner_cov > 1e-6 {
                    let su = 0.5 + px * inv_scale_x;
                    let sv = 0.5 + py * inv_scale_y;
                    let mut sampled = src.sample_bilinear(su, sv, true);
                    sampled.a = safe_clamp_f32(sampled.a * inner_cov, 0.0, 1.0);
                    if sampled.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        sampled
                    }
                } else {
                    Rgba32F::TRANSPARENT
                };

                *o = img_px.over(border_px.over(shadow_px));
            }
        })
    }
}

/// OpenFX identifier for the Caeruleus Nebulosus Edge Stroke utility.
pub const EDGE_STROKE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.edge_stroke";

const STROKE_PLACEMENTS: [&str; 3] = ["Outside", "Inside", "Centered"];
const DEFAULT_STROKE_COLOR: [f64; 4] = [1.0, 0.85, 0.2, 1.0];
const EDT_INF: f32 = 1.0e12;

/// Exact 1D Felzenszwalb-Huttenlocher squared Euclidean distance transform in `O(n)`.
fn edt_1d(f: &[f32], out: &mut [f32]) {
    let n = f.len().min(out.len());
    if n == 0 {
        return;
    }
    let mut v = vec![0usize; n];
    let mut z = vec![0.0_f64; n + 1];
    let mut k = 0usize;
    let mut has_seed = false;

    for (q, &fq) in f.iter().take(n).enumerate() {
        if fq >= EDT_INF * 0.5 {
            continue;
        }
        if !has_seed {
            if let Some(slot) = v.get_mut(0) {
                *slot = q;
            }
            if let Some(z0) = z.get_mut(0) {
                *z0 = f64::NEG_INFINITY;
            }
            if let Some(z1) = z.get_mut(1) {
                *z1 = f64::INFINITY;
            }
            k = 0;
            has_seed = true;
            continue;
        }
        let qf = q as f64;
        loop {
            let vk = v.get(k).copied().unwrap_or(0);
            let fvk = f.get(vk).copied().unwrap_or(EDT_INF);
            let vkf = vk as f64;
            let denom = 2.0 * (qf - vkf);
            if denom <= 0.0 {
                break;
            }
            let s = ((f64::from(fq) + qf * qf) - (f64::from(fvk) + vkf * vkf)) / denom;
            let zk = z.get(k).copied().unwrap_or(f64::NEG_INFINITY);
            if s <= zk {
                if k == 0 {
                    if let Some(slot) = v.get_mut(0) {
                        *slot = q;
                    }
                    if let Some(z1) = z.get_mut(1) {
                        *z1 = f64::INFINITY;
                    }
                    break;
                }
                k -= 1;
            } else {
                k += 1;
                if let Some(slot) = v.get_mut(k) {
                    *slot = q;
                }
                if let Some(slot) = z.get_mut(k) {
                    *slot = s;
                }
                if let Some(slot) = z.get_mut(k + 1) {
                    *slot = f64::INFINITY;
                }
                break;
            }
        }
    }

    if !has_seed {
        for slot in out.iter_mut().take(n) {
            *slot = EDT_INF;
        }
        return;
    }

    let mut cur = 0usize;
    for (q, dst) in out.iter_mut().take(n).enumerate() {
        let qf = q as f64;
        while z.get(cur + 1).copied().unwrap_or(f64::INFINITY) < qf {
            cur += 1;
        }
        let vk = v.get(cur).copied().unwrap_or(0);
        let fvk = f.get(vk).copied().unwrap_or(EDT_INF);
        let d = qf - vk as f64;
        *dst = (d * d + f64::from(fvk)) as f32;
    }
}

/// Resolution-independent alpha silhouette contour stroke using an exact 2D Euclidean
/// distance transform (`O(W * H)` independent of thickness) with RoD/RoI expansion.
#[derive(Debug, Default)]
pub struct EdgeStrokeEffect;

impl EdgeStrokeEffect {
    fn stroke_padding(rect: RectD, params: &ParamSet) -> f64 {
        let width_norm = params.get_double("width", 0.015, 0.0, 0.15);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let stroke_only = params.get_bool("stroke_only", false);
        let placement = params.get_choice("placement", 0, STROKE_PLACEMENTS.len());
        if placement == 1 || ((width_norm <= 1e-6 || opacity <= 1e-6) && !stroke_only) {
            return 0.0;
        }
        let soft_norm = params.get_double("softness", 0.002, 0.0, 0.05);
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        let mult = if placement == 2 { 0.5 } else { 1.0 };
        (width_norm * mult + soft_norm) * ref_dim + 2.0
    }
}

impl EffectPlugin for EdgeStrokeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: EDGE_STROKE_ID.to_owned(),
            label: "Bulldog Edge Stroke".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Exact Euclidean alpha-contour stroke supporting outside, inside, and centered placement with smooth anti-aliasing.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "placement",
                    "Placement",
                    "Where the contour sits relative to the source alpha silhouette",
                    0,
                    &STROKE_PLACEMENTS,
                ),
                ParamDescriptor::double(
                    "width",
                    "Stroke Width",
                    "Stroke thickness normalized to the shorter frame dimension (0 = off)",
                    0.015,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Edge Softness",
                    "Smooth feather width along the contour edge",
                    0.002,
                    0.0,
                    0.05,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Stroke Color",
                    "Linear color of the generated alpha contour",
                    DEFAULT_STROKE_COLOR,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Stroke opacity multiplier (0 = off)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "stroke_only",
                    "Stroke Only",
                    "Output only the generated contour without compositing the source interior",
                    false,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let width_norm = params.get_double("width", 0.015, 0.0, 0.15);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let stroke_only = params.get_bool("stroke_only", false);
        ((width_norm <= 1e-6 || opacity <= 1e-6) && !stroke_only).then_some(IdentityClip::Source)
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::stroke_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::stroke_padding(render_window, params);
        render_window.expand(pad, pad)
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let placement = params.get_choice("placement", 0, STROKE_PLACEMENTS.len());
        let width_norm = params.get_double("width", 0.015, 0.0, 0.15) as f32;
        let soft_norm = params.get_double("softness", 0.002, 0.0, 0.05) as f32;
        let [cr, cg, cb, ca] = params.get_rgba("color", DEFAULT_STROKE_COLOR);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32 * ca;
        let stroke_only = params.get_bool("stroke_only", false);

        if (width_norm <= 1e-6 || opacity <= 1e-6) && !stroke_only {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        let min_dim = (width.min(height) as f32).max(1.0);
        let stroke_px = width_norm * min_dim;
        let aa = (soft_norm * min_dim).max(0.75);

        // Pass 1: horizontal 1D EDT per row (outside in `.r`, inside in `.g`).
        let mut pass1 = pool.acquire(width, height)?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;
        let h_usize = height as usize;

        let p1_res = render_rows_parallel(&mut pass1, ctx.abort, |y, dst_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            let mut f_out = vec![EDT_INF; w_usize];
            let mut f_in = vec![EDT_INF; w_usize];
            for (x, s) in s_row.iter().enumerate() {
                if s.a >= 0.5 {
                    if let Some(slot) = f_out.get_mut(x) {
                        *slot = 0.0;
                    }
                } else if let Some(slot) = f_in.get_mut(x) {
                    *slot = 0.0;
                }
            }
            let mut d_out = vec![EDT_INF; w_usize];
            let mut d_in = vec![EDT_INF; w_usize];
            edt_1d(&f_out, &mut d_out);
            edt_1d(&f_in, &mut d_in);
            for (x, slot) in dst_row.iter_mut().enumerate() {
                *slot = Rgba32F::new(
                    d_out.get(x).copied().unwrap_or(EDT_INF),
                    d_in.get(x).copied().unwrap_or(EDT_INF),
                    0.0,
                    1.0,
                );
            }
        });
        if let Err(err) = p1_res {
            pool.release(pass1);
            return Err(err);
        }

        // Pass 2: transpose into (height x width) and run vertical 1D EDT per column in parallel.
        let mut edt_t = pool.acquire(height, width)?;
        let p1_pixels = pass1.pixels();
        let p2_res = render_rows_parallel(&mut edt_t, ctx.abort, |x_col, dst_col| {
            let x = x_col as usize;
            let mut f_out = vec![EDT_INF; h_usize];
            let mut f_in = vec![EDT_INF; h_usize];
            for y in 0..h_usize {
                if let Some(p) = p1_pixels.get(y.saturating_mul(w_usize).saturating_add(x)) {
                    if let Some(slot) = f_out.get_mut(y) {
                        *slot = p.r;
                    }
                    if let Some(slot) = f_in.get_mut(y) {
                        *slot = p.g;
                    }
                }
            }
            let mut d_out = vec![EDT_INF; h_usize];
            let mut d_in = vec![EDT_INF; h_usize];
            edt_1d(&f_out, &mut d_out);
            edt_1d(&f_in, &mut d_in);
            for (y, slot) in dst_col.iter_mut().enumerate() {
                *slot = Rgba32F::new(
                    d_out.get(y).copied().unwrap_or(EDT_INF),
                    d_in.get(y).copied().unwrap_or(EDT_INF),
                    0.0,
                    1.0,
                );
            }
        });
        pool.release(pass1);
        if let Err(err) = p2_res {
            pool.release(edt_t);
            return Err(err);
        }

        output.resize_clear(width, height)?;
        let edt_pixels = edt_t.pixels();
        let stroke_rgb = Rgba32F::new(cr.max(0.0), cg.max(0.0), cb.max(0.0), 1.0);

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            let y_u = y as usize;
            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let d_pair = edt_pixels
                    .get(x.saturating_mul(h_usize).saturating_add(y_u))
                    .copied()
                    .unwrap_or(Rgba32F::new(EDT_INF, EDT_INF, 0.0, 1.0));
                let signed_d = if d_pair.r > 0.0 {
                    d_pair.r.sqrt() - 0.5
                } else {
                    -(d_pair.g.sqrt() - 0.5)
                };

                *o = match placement {
                    1 => {
                        // Inside stroke clipped by source alpha
                        let cov = smooth_edge(-stroke_px - aa, -stroke_px + aa, signed_d) * s.a;
                        let sa = safe_clamp_f32(cov * opacity, 0.0, 1.0);
                        if stroke_only {
                            if sa <= 1e-6 {
                                Rgba32F::TRANSPARENT
                            } else {
                                Rgba32F::new(stroke_rgb.r, stroke_rgb.g, stroke_rgb.b, sa)
                            }
                        } else if sa <= 1e-6 || s.a <= 1e-6 {
                            *s
                        } else {
                            let blend = safe_clamp_f32(sa / s.a, 0.0, 1.0);
                            Rgba32F::new(
                                s.r + (stroke_rgb.r - s.r) * blend,
                                s.g + (stroke_rgb.g - s.g) * blend,
                                s.b + (stroke_rgb.b - s.b) * blend,
                                s.a,
                            )
                        }
                    }
                    2 => {
                        // Centered stroke straddling the alpha boundary
                        let half = 0.5 * stroke_px;
                        let cov = smooth_edge(half + aa, half - aa, signed_d.abs());
                        let sa = safe_clamp_f32(cov * opacity, 0.0, 1.0);
                        let stroke_px = if sa <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(stroke_rgb.r, stroke_rgb.g, stroke_rgb.b, sa)
                        };
                        if stroke_only {
                            stroke_px
                        } else {
                            stroke_px.over(*s)
                        }
                    }
                    _ => {
                        // Outside stroke behind the foreground silhouette
                        let cov = smooth_edge(stroke_px + aa, stroke_px - aa, signed_d);
                        let sa = safe_clamp_f32(
                            cov * opacity * if stroke_only { 1.0 - s.a } else { 1.0 },
                            0.0,
                            1.0,
                        );
                        let stroke_px = if sa <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(stroke_rgb.r, stroke_rgb.g, stroke_rgb.b, sa)
                        };
                        if stroke_only {
                            stroke_px
                        } else {
                            s.over(stroke_px)
                        }
                    }
                };
            }
        });
        pool.release(edt_t);
        comp_res
    }
}

/// Returns static descriptors for every plugin in the Caeruleus Nebulosus suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// OpenFX identifier for the Caeruleus Nebulosus Luma Unmult utility.
pub const LUMA_UNMULT_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.luma_unmult";

const UNMULT_MODES: [&str; 2] = ["Max Channel (Color Preserving)", "Rec.709 Luminance"];

/// Clean alpha extraction from black backgrounds with safe linear unpremultiplication
/// and black-floor suppression for fire, smoke, flares, and stock optical elements.
#[derive(Debug, Default)]
pub struct LumaUnmultEffect;

impl EffectPlugin for LumaUnmultEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LUMA_UNMULT_ID.to_owned(),
            label: "Bulldog Luma Unmult".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Extracts clean transparency from black-background footage with safe linear unpremultiplication and black-floor suppression.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Alpha Mode",
                    "Channel reduction used to derive alpha (Max Channel preserves saturated color)",
                    0,
                    &UNMULT_MODES,
                ),
                ParamDescriptor::double(
                    "black_floor",
                    "Black Floor",
                    "Suppresses residual near-black background lift to pure transparency",
                    0.0,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "alpha_gamma",
                    "Alpha Density",
                    "Shapes extracted alpha falloff (above 1.0 boosts faint smoke opacity)",
                    1.0,
                    0.2,
                    3.0,
                ),
                ParamDescriptor::boolean(
                    "unpremultiply",
                    "Unpremultiply RGB",
                    "Divides linear RGB by extracted alpha to prevent dark fringes when compositing",
                    true,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original clip (0.0) and extracted alpha result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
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
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let use_luma = params.get_choice("mode", 0, UNMULT_MODES.len()) == 1;
        let black_floor = params.get_double("black_floor", 0.0, 0.0, 0.5) as f32;
        let alpha_gamma = params.get_double("alpha_gamma", 1.0, 0.2, 3.0) as f32;
        let unpremult = params.get_bool("unpremultiply", true);

        let inv_span = safe_div_f32(1.0, (1.0 - black_floor).max(0.05), 1.0);
        let inv_gamma = safe_div_f32(1.0, alpha_gamma, 1.0);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                let clean = s.sanitized();
                // Respect any pre-existing alpha before keying black.
                let pr = clean.r.max(0.0) * clean.a;
                let pg = clean.g.max(0.0) * clean.a;
                let pb = clean.b.max(0.0) * clean.a;

                let (r, g, b) = if black_floor > 1e-6 {
                    (
                        (pr - black_floor).max(0.0) * inv_span,
                        (pg - black_floor).max(0.0) * inv_span,
                        (pb - black_floor).max(0.0) * inv_span,
                    )
                } else {
                    (pr, pg, pb)
                };

                let raw_a = if use_luma {
                    0.2126 * r + 0.7152 * g + 0.0722 * b
                } else {
                    r.max(g).max(b)
                };
                let raw_clamped = safe_clamp_f32(raw_a, 0.0, 1.0);
                let out_a = if raw_clamped <= 1e-5 {
                    0.0
                } else {
                    safe_clamp_f32(raw_clamped.powf(inv_gamma), 0.0, 1.0)
                };

                let keyed = if out_a <= 1e-5 {
                    Rgba32F::TRANSPARENT
                } else if unpremult {
                    let inv_a = safe_div_f32(1.0, out_a.max(1e-4), 1.0).min(1000.0);
                    Rgba32F::new(
                        sanitize_f32(r * inv_a, 0.0).max(0.0),
                        sanitize_f32(g * inv_a, 0.0).max(0.0),
                        sanitize_f32(b * inv_a, 0.0).max(0.0),
                        out_a,
                    )
                } else {
                    Rgba32F::new(r, g, b, out_a)
                };

                if mix >= 1.0 - 1e-6 {
                    *o = keyed;
                } else {
                    let inv_m = 1.0 - mix;
                    let blended_a = safe_clamp_f32(clean.a * inv_m + keyed.a * mix, 0.0, 1.0);
                    if blended_a <= 1e-6 {
                        *o = Rgba32F::TRANSPARENT;
                    } else {
                        let out_pr = clean.r * clean.a * inv_m + keyed.r * keyed.a * mix;
                        let out_pg = clean.g * clean.a * inv_m + keyed.g * keyed.a * mix;
                        let out_pb = clean.b * clean.a * inv_m + keyed.b * keyed.a * mix;
                        *o = Rgba32F::new(
                            safe_div_f32(out_pr, blended_a, 0.0),
                            safe_div_f32(out_pg, blended_a, 0.0),
                            safe_div_f32(out_pb, blended_a, 0.0),
                            blended_a,
                        );
                    }
                }
            }
        })
    }
}

/// OpenFX identifier for the Caeruleus Nebulosus Long Cast extruded shadow utility.
pub const LONG_CAST_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.long_cast";

const MAX_LONG_CAST_STEPS: usize = 128;
const MAX_LONG_CAST_PAD_PX: f64 = 1024.0;
const DEFAULT_LONG_CAST_COLOR: [f64; 4] = [0.02, 0.03, 0.06, 1.0];

/// Directional extruded long shadow synthesized from clip alpha via bounded linear
/// raymarch with smooth distance decay and RoD/RoI expansion.
#[derive(Debug, Default)]
pub struct LongCastEffect;

impl LongCastEffect {
    fn expansion_padding(rect: RectD, params: &ParamSet) -> (f64, f64) {
        let length = params.get_double("length", 0.18, 0.0, 0.75);
        let opacity = params.get_double("opacity", 0.75, 0.0, 1.0);
        if length <= 1e-6 || opacity <= 1e-6 {
            return (0.0, 0.0);
        }
        let angle_rad = params
            .get_double("angle_deg", -45.0, -180.0, 180.0)
            .to_radians();
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        let dist = (length * ref_dim).min(MAX_LONG_CAST_PAD_PX);
        let pad_x = (dist * angle_rad.cos().abs()).ceil();
        let pad_y = (dist * angle_rad.sin().abs()).ceil();
        (pad_x, pad_y)
    }
}

impl EffectPlugin for LongCastEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LONG_CAST_ID.to_owned(),
            label: "Bulldog Long Cast".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Extruded directional long shadow from alpha with configurable falloff, shadow-only mode, and RoD/RoI expansion.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "length",
                    "Shadow Length",
                    "Normalized extrusion length relative to the shorter frame dimension",
                    0.18,
                    0.0,
                    0.75,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Cast Angle",
                    "Direction of shadow extrusion in degrees (-45 casts down-right)",
                    -45.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Peak shadow opacity at the foreground base",
                    0.75,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "decay",
                    "Distance Decay",
                    "Falloff exponent along shadow length (0 = solid flat graphic extrusion)",
                    1.2,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Shadow Color",
                    "Linear color tint of the extruded long shadow",
                    DEFAULT_LONG_CAST_COLOR,
                ),
                ParamDescriptor::boolean(
                    "shadow_only",
                    "Shadow Only",
                    "Output only the extruded long shadow without the foreground clip",
                    false,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let shadow_only = params.get_bool("shadow_only", false);
        let opacity = params.get_double("opacity", 0.75, 0.0, 1.0);
        let length = params.get_double("length", 0.18, 0.0, 0.75);
        if !shadow_only && (opacity <= 1e-6 || length <= 1e-6) {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let (pad_x, pad_y) = Self::expansion_padding(src_rod, params);
        src_rod.expand(pad_x, pad_y)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let (pad_x, pad_y) = Self::expansion_padding(render_window, params);
        render_window.expand(pad_x, pad_y)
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
        let length = params.get_double("length", 0.18, 0.0, 0.75) as f32;
        let angle_rad = (params.get_double("angle_deg", -45.0, -180.0, 180.0) as f32).to_radians();
        let opacity = params.get_double("opacity", 0.75, 0.0, 1.0) as f32;
        let decay = params.get_double("decay", 1.2, 0.0, 4.0) as f32;
        let [cr, cg, cb, ca] = params.get_rgba("color", DEFAULT_LONG_CAST_COLOR);
        let shadow_only = params.get_bool("shadow_only", false);

        if !shadow_only && (opacity <= 1e-6 || length <= 1e-6) {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        if opacity <= 1e-6 || length <= 1e-6 {
            return Ok(());
        }

        let ref_dim = width.min(height) as f32;
        let len_px = (length * ref_dim).min(MAX_LONG_CAST_PAD_PX as f32);
        let steps = (len_px.ceil() as usize).clamp(1, MAX_LONG_CAST_STEPS);
        let inv_steps = 1.0 / steps as f32;

        // Shadow casts along (+cos, +sin), so each pixel marches backwards along (-cos, -sin).
        let max_x = (width.saturating_sub(1)).max(1) as f32;
        let max_y = (height.saturating_sub(1)).max(1) as f32;
        let back_du = safe_div_f32(-angle_rad.cos() * len_px, max_x, 0.0);
        let back_dv = safe_div_f32(-angle_rad.sin() * len_px, max_y, 0.0);
        let eff_opacity = safe_clamp_f32(opacity * ca, 0.0, 1.0);

        // Precompute bounded per-step attenuation weights once on stack (zero heap allocation).
        let mut weights = [0.0_f32; MAX_LONG_CAST_STEPS];
        for (i, w_slot) in weights.iter_mut().take(steps).enumerate() {
            let frac = (i + 1) as f32 * inv_steps;
            *w_slot = if decay <= 1e-4 {
                1.0
            } else {
                (1.0 - frac).max(0.0).powf(decay)
            };
        }

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v0 = if height > 1 { y as f32 / max_y } else { 0.5 };
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u0 = if width > 1 { x as f32 / max_x } else { 0.5 };
                let mut best = 0.0_f32;

                for (i, &w_step) in weights.iter().take(steps).enumerate() {
                    if w_step <= best {
                        break;
                    }
                    let frac = (i + 1) as f32 * inv_steps;
                    let su = u0 + back_du * frac;
                    let sv = v0 + back_dv * frac;
                    if !(0.0..=1.0).contains(&su) || !(0.0..=1.0).contains(&sv) {
                        break;
                    }
                    let sample_a = src.sample_bilinear(su, sv, false).a;
                    let candidate = sample_a * w_step;
                    if candidate > best {
                        best = candidate;
                    }
                }

                let shadow_px =
                    Rgba32F::new(cr, cg, cb, safe_clamp_f32(best * eff_opacity, 0.0, 1.0));
                *o = if shadow_only {
                    shadow_px
                } else {
                    s.sanitized().over(shadow_px)
                };
            }
        })
    }
}

/// Instantiates every plugin in the Caeruleus Nebulosus suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(LetterboxMatteEffect),
        Box::new(ShapeMatteEffect),
        Box::new(DropCastEffect),
        Box::new(InsetFrameEffect),
        Box::new(EdgeStrokeEffect),
        Box::new(LumaUnmultEffect),
        Box::new(LongCastEffect),
        Box::new(SplitLayoutEffect),
        Box::new(TextTitleEffect::default()),
        Box::new(GradientRampEffect),
        Box::new(PrivacyMaskEffect),
        Box::new(SafeGuidesEffect),
        Box::new(GridMosaicEffect),
        Box::new(KineticTransformEffect),
        Box::new(LowerThirdEffect),
        Box::new(QuickFixEffect),
        Box::new(MirrorReflectEffect),
        Box::new(CalloutTagEffect),
        Box::new(DataCounterEffect),
        Box::new(VideoScopesEffect),
        Box::new(RouteTraceEffect),
        Box::new(SolidCanvasGenerator),
        Box::new(TestBarsGenerator),
        Box::new(TimecodeSlateGenerator),
        Box::new(MultiStrokeEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        CAERULEUS_LETTERBOX_MATTE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.letterbox_matte",
        1,
        0,
        || Box::new(LetterboxMatteEffect)
    ),
    (
        CAERULEUS_SHAPE_MATTE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.shape_matte",
        1,
        0,
        || Box::new(ShapeMatteEffect)
    ),
    (
        CAERULEUS_DROP_CAST,
        c"br.com.bulldog.complements.caeruleus_nebulosus.drop_cast",
        1,
        0,
        || Box::new(DropCastEffect)
    ),
    (
        CAERULEUS_INSET_FRAME,
        c"br.com.bulldog.complements.caeruleus_nebulosus.inset_frame",
        1,
        0,
        || Box::new(InsetFrameEffect)
    ),
    (
        CAERULEUS_EDGE_STROKE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.edge_stroke",
        1,
        0,
        || Box::new(EdgeStrokeEffect)
    ),
    (
        CAERULEUS_LUMA_UNMULT,
        c"br.com.bulldog.complements.caeruleus_nebulosus.luma_unmult",
        1,
        0,
        || Box::new(LumaUnmultEffect)
    ),
    (
        CAERULEUS_LONG_CAST,
        c"br.com.bulldog.complements.caeruleus_nebulosus.long_cast",
        1,
        0,
        || Box::new(LongCastEffect)
    ),
    (
        CAERULEUS_SPLIT_LAYOUT,
        c"br.com.bulldog.complements.caeruleus_nebulosus.split_layout",
        1,
        0,
        || Box::new(SplitLayoutEffect)
    ),
    (
        CAERULEUS_TEXT_TITLE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.text_title",
        1,
        0,
        || Box::new(TextTitleEffect::default())
    ),
    (
        CAERULEUS_GRADIENT_RAMP,
        c"br.com.bulldog.complements.caeruleus_nebulosus.gradient_ramp",
        1,
        0,
        || Box::new(GradientRampEffect)
    ),
    (
        CAERULEUS_PRIVACY_MASK,
        c"br.com.bulldog.complements.caeruleus_nebulosus.privacy_mask",
        1,
        0,
        || Box::new(PrivacyMaskEffect)
    ),
    (
        CAERULEUS_SAFE_GUIDES,
        c"br.com.bulldog.complements.caeruleus_nebulosus.safe_guides",
        1,
        0,
        || Box::new(SafeGuidesEffect)
    ),
    (
        CAERULEUS_GRID_MOSAIC,
        c"br.com.bulldog.complements.caeruleus_nebulosus.grid_mosaic",
        1,
        0,
        || Box::new(GridMosaicEffect)
    ),
    (
        CAERULEUS_KINETIC_TRANSFORM,
        c"br.com.bulldog.complements.caeruleus_nebulosus.kinetic_transform",
        1,
        0,
        || Box::new(KineticTransformEffect)
    ),
    (
        CAERULEUS_LOWER_THIRD,
        c"br.com.bulldog.complements.caeruleus_nebulosus.lower_third",
        1,
        0,
        || Box::new(LowerThirdEffect)
    ),
    (
        CAERULEUS_QUICK_FIX,
        c"br.com.bulldog.complements.caeruleus_nebulosus.quick_fix",
        1,
        0,
        || Box::new(QuickFixEffect)
    ),
    (
        CAERULEUS_MIRROR_REFLECT,
        c"br.com.bulldog.complements.caeruleus_nebulosus.mirror_reflect",
        1,
        0,
        || Box::new(MirrorReflectEffect)
    ),
    (
        CAERULEUS_CALLOUT_TAG,
        c"br.com.bulldog.complements.caeruleus_nebulosus.callout_tag",
        1,
        0,
        || Box::new(CalloutTagEffect)
    ),
    (
        CAERULEUS_DATA_COUNTER,
        c"br.com.bulldog.complements.caeruleus_nebulosus.data_counter",
        1,
        0,
        || Box::new(DataCounterEffect)
    ),
    (
        CAERULEUS_VIDEO_SCOPES,
        c"br.com.bulldog.complements.caeruleus_nebulosus.video_scopes",
        1,
        0,
        || Box::new(VideoScopesEffect)
    ),
    (
        CAERULEUS_ROUTE_TRACE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.route_trace",
        1,
        0,
        || Box::new(RouteTraceEffect)
    ),
    (
        CAERULEUS_SOLID_CANVAS,
        c"br.com.bulldog.complements.caeruleus_nebulosus.solid_canvas",
        1,
        0,
        || Box::new(SolidCanvasGenerator)
    ),
    (
        CAERULEUS_TEST_BARS,
        c"br.com.bulldog.complements.caeruleus_nebulosus.test_bars",
        1,
        0,
        || Box::new(TestBarsGenerator)
    ),
    (
        CAERULEUS_TIMECODE_SLATE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.timecode_slate",
        1,
        0,
        || Box::new(TimecodeSlateGenerator)
    ),
    (
        CAERULEUS_MULTI_STROKE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.multi_stroke",
        1,
        0,
        || Box::new(MultiStrokeEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn letterbox_masks_edges_and_preserves_center() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = LetterboxMatteEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(20, 20).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::WHITE;
        }
        let mut out = pool.acquire(20, 20).unwrap();
        let params = ParamSet::defaults_from(&effect.descriptor().params);
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 20, 20),
            rod: RectD::new(0.0, 0.0, 20.0, 20.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        assert!(out.get_pixel(10, 0).unwrap().r < 0.05);
        assert!(out.get_pixel(10, 10).unwrap().r > 0.99);
        assert!(out.get_pixel(10, 19).unwrap().r < 0.05);
    }

    #[test]
    fn shape_matte_cuts_ellipse_rounded_rect_and_polygon_with_invert() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        for shape in 0..SHAPE_KINDS.len() {
            let mut params = ParamSet::defaults_from(&ShapeMatteEffect.descriptor().params);
            params.insert("shape", ParamValue::Choice(shape));
            params.insert("feather", ParamValue::Double(0.0));
            let mask = ShapeMask::from_params(&params);

            // Center is inside (alpha = 1), far corner is outside (alpha = 0).
            assert!((mask.coverage(0.5, 0.5, 1.0) - 1.0).abs() < 1e-6);
            assert!(mask.coverage(0.02, 0.02, 1.0) < 1e-6);

            params.insert("invert", ParamValue::Bool(true));
            let inv = ShapeMask::from_params(&params);
            assert!(inv.coverage(0.5, 0.5, 1.0) < 1e-6);
            assert!((inv.coverage(0.02, 0.02, 1.0) - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn shape_matte_identity_and_hostile_inputs() {
        let mut params = ParamSet::defaults_from(&ShapeMatteEffect.descriptor().params);
        assert_eq!(ShapeMatteEffect.is_identity(&params, 0.0), None);
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(
            ShapeMatteEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut zero_size = ParamSet::defaults_from(&ShapeMatteEffect.descriptor().params);
        zero_size.insert("width", ParamValue::Double(0.0));
        let mask = ShapeMask::from_params(&zero_size);
        let out = mask.apply(
            Rgba32F::new(f32::NAN, f32::INFINITY, 0.5, 1.0),
            f32::NAN,
            f32::INFINITY,
            0.0,
        );
        for c in [out.r, out.g, out.b, out.a] {
            assert!(c.is_finite(), "{out:?}");
        }
    }

    #[test]
    fn drop_cast_offsets_and_blurs_shadow_expands_rod_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = DropCastEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &params, 0.0);
        assert!(rod.x1 < 0.0 && rod.x2 > 100.0);

        params.insert("distance", ParamValue::Double(0.15));
        params.insert("angle_deg", ParamValue::Double(-45.0));
        params.insert("softness", ParamValue::Double(0.05));
        params.insert("opacity", ParamValue::Double(0.8));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 14..=18u32 {
            for x in 14..=18u32 {
                src.set_pixel(x, y, Rgba32F::WHITE);
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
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
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Foreground white stays intact; down-right receives dark shadow; up-left stays clear.
        assert!(out.get_pixel(16, 16).unwrap().r > 0.95);
        let cast = out.get_pixel(20, 12).unwrap();
        assert!(cast.a > 0.1 && cast.r < 0.05, "{cast:?}");
        assert!(out.get_pixel(9, 23).unwrap().a < 0.02);

        // Shadow-only drops foreground white at center.
        params.insert("shadow_only", ParamValue::Bool(true));
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(16, 16).unwrap().r < 0.05);

        // Identity when opacity == 0 and shadow_only == false.
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("shadow_only", ParamValue::Bool(false));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn inset_frame_scales_adds_border_and_shadow_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = InsetFrameEffect;
        let mut neutral = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&neutral, 0.0), None);
        neutral.insert("scale", ParamValue::Double(1.0));
        neutral.insert("corner_radius", ParamValue::Double(0.0));
        neutral.insert("border_width", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&neutral, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(40, 40).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("scale", ParamValue::Double(0.5));
        active.insert("corner_radius", ParamValue::Double(0.0));
        active.insert("border_width", ParamValue::Double(0.05));
        active.insert("border_color", ParamValue::Rgba([1.0, 0.0, 0.0, 1.0]));
        active.insert("shadow_opacity", ParamValue::Double(0.7));
        active.insert("shadow_softness", ParamValue::Double(0.08));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 40, 40),
            rod: RectD::new(0.0, 0.0, 40.0, 40.0),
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
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Center shows blue source; outer ring shows red border; top-left is transparent;
        // just below the card shows soft black shadow.
        assert!(out.get_pixel(20, 20).unwrap().b > 0.8);
        let border_px = out.get_pixel(31, 20).unwrap();
        assert!(border_px.r > 0.7 && border_px.b < 0.2, "{border_px:?}");
        assert_eq!(out.get_pixel(1, 38).unwrap(), Rgba32F::TRANSPARENT);
        let sh_px = out.get_pixel(20, 6).unwrap();
        assert!(sh_px.a > 0.05 && sh_px.r < 0.05, "{sh_px:?}");
    }

    #[test]
    fn edge_stroke_draws_euclidean_outside_and_inside_contours_and_expands_rod() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = EdgeStrokeEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let rod_out = effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &params, 0.0);
        assert!(rod_out.x1 < 0.0 && rod_out.x2 > 100.0);

        let mut inside_p = params.clone();
        inside_p.insert("placement", ParamValue::Choice(1));
        let rod_in =
            effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &inside_p, 0.0);
        assert!((rod_in.x1 - 0.0).abs() < 1e-6 && (rod_in.x2 - 100.0).abs() < 1e-6);

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 20..=28u32 {
            for x in 20..=28u32 {
                src.set_pixel(x, y, Rgba32F::WHITE);
            }
        }

        // Outside red stroke of ~5.76 px around the 9x9 white square.
        params.insert("width", ParamValue::Double(0.12));
        params.insert("softness", ParamValue::Double(0.0));
        params.insert("color", ParamValue::Rgba([1.0, 0.0, 0.0, 1.0]));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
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
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Interior stays white; 3px outside edge is red; diagonal corner at (5,5) (~6.57 px)
        // stays clear (true circular Euclidean join, not square box dilation).
        assert!(out.get_pixel(24, 24).unwrap().g > 0.95);
        let side = out.get_pixel(31, 24).unwrap();
        assert!(side.r > 0.9 && side.g < 0.05 && side.a > 0.9, "{side:?}");
        assert!(out.get_pixel(33, 33).unwrap().a < 0.1);

        // Inside placement colors inner border red while keeping outside transparent.
        params.insert("placement", ParamValue::Choice(1));
        params.insert("width", ParamValue::Double(0.05));
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(20, 24).unwrap().r > 0.8 && out.get_pixel(20, 24).unwrap().g < 0.2);
        assert_eq!(out.get_pixel(31, 24).unwrap(), Rgba32F::TRANSPARENT);

        // Identity when width == 0 and stroke_only == false.
        params.insert("width", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn luma_unmult_extracts_clean_alpha_unpremultiplies_and_respects_floor_and_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = LumaUnmultEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(4, 1).unwrap();
        // [0] pure black -> transparent; [1] near-black lift -> keyed out by black_floor;
        // [2] half-bright pure red flame -> alpha 0.5, straight RGB (1, 0, 0);
        // [3] opaque white -> stays (1, 1, 1, 1).
        src.set_pixel(0, 0, Rgba32F::new(0.0, 0.0, 0.0, 1.0));
        src.set_pixel(1, 0, Rgba32F::new(0.04, 0.04, 0.04, 1.0));
        src.set_pixel(2, 0, Rgba32F::new(0.5, 0.0, 0.0, 1.0));
        src.set_pixel(3, 0, Rgba32F::new(1.0, 1.0, 1.0, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 4, 1),
            rod: RectD::new(0.0, 0.0, 4.0, 1.0),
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

        let mut out = pool.acquire(1, 1).unwrap();
        let default_p = ParamSet::defaults_from(&effect.descriptor().params);
        effect
            .render(&inputs, &mut out, &default_p, &ctx, &mut pool)
            .unwrap();

        assert_eq!(out.get_pixel(0, 0).unwrap(), Rgba32F::TRANSPARENT);
        let flame = out.get_pixel(2, 0).unwrap();
        assert!(
            (flame.a - 0.5).abs() < 1e-5 && (flame.r - 1.0).abs() < 1e-5 && flame.g.abs() < 1e-5,
            "expected unpremultiplied pure red at alpha 0.5: {flame:?}"
        );
        let white = out.get_pixel(3, 0).unwrap();
        assert!((white.a - 1.0).abs() < 1e-5 && (white.r - 1.0).abs() < 1e-5);

        // With black_floor = 0.05, near-black lift pixel (0.04) becomes pure transparent.
        let mut floor_p = default_p.clone();
        floor_p.insert("black_floor", ParamValue::Double(0.05));
        effect
            .render(&inputs, &mut out, &floor_p, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out.get_pixel(1, 0).unwrap(), Rgba32F::TRANSPARENT);
    }

    #[test]
    fn long_cast_extrudes_directional_shadow_expands_rod_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = LongCastEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &params, 0.0);
        assert!(rod.x1 < 0.0 && rod.x2 > 100.0 && rod.y1 < 0.0 && rod.y2 > 100.0);

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 26..=32u32 {
            for x in 16..=22u32 {
                src.set_pixel(x, y, Rgba32F::WHITE);
            }
        }

        // Cast down-right (-45 deg) with length 0.3 (~14.4 px).
        params.insert("length", ParamValue::Double(0.3));
        params.insert("angle_deg", ParamValue::Double(-45.0));
        params.insert("opacity", ParamValue::Double(0.9));
        params.insert("decay", ParamValue::Double(1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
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
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Foreground stays white; near & mid points along down-right ray have decaying shadow;
        // opposite up-left direction stays transparent.
        assert!(out.get_pixel(19, 29).unwrap().r > 0.95);
        let near = out.get_pixel(24, 24).unwrap();
        let far = out.get_pixel(28, 20).unwrap();
        assert!(
            near.a > far.a && far.a > 0.05 && near.r < 0.1,
            "expected monotonic decaying long shadow: near={near:?} far={far:?}"
        );
        assert_eq!(out.get_pixel(12, 36).unwrap(), Rgba32F::TRANSPARENT);

        // Identity when opacity == 0 and shadow_only == false.
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }
}
