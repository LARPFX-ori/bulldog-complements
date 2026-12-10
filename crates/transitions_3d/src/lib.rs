//! **Bulldog 3D Transitions** — True perspective 3D spatial transitions operating in
//! `OfxImageEffectContextTransition` with normalized `Transition` progress (`0.0..=1.0`).

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use core::f32::consts::{FRAC_PI_2, PI};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

pub mod depth_dive;
pub mod orbit_swap;
pub mod panel_swing;
pub mod prism_roll;
pub mod scene;

pub use depth_dive::{DEPTH_DIVE_ID, DepthDiveTransition};
pub use orbit_swap::{ORBIT_SWAP_ID, OrbitSwapTransition};
pub use panel_swing::{PANEL_SWING_ID, PanelSwingTransition};
pub use prism_roll::{PRISM_ROLL_ID, PrismRollTransition};

use scene::{
    ClipSource, PinholeCamera, Quad3D, Vec3, directional_shade, push_flip_tile, render_quads,
    smoothstep_cubic,
};

/// OpenFX identifier for the 3D Transitions Cube Spin transition.
pub const CUBE_SPIN_ID: &str = "br.com.bulldog.complements.transitions_3d.cube_spin";

/// Analytic perspective 3D cube rotation transition between `SourceFrom` and `SourceTo`
/// with directional shading and smooth edge depth sorting.
#[derive(Debug, Default)]
pub struct CubeSpinTransition;

impl EffectPlugin for CubeSpinTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CUBE_SPIN_ID.to_owned(),
            label: "Bulldog 3D Cube Spin".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Perspective 3D rotating cube transition between outgoing and incoming clips with directional shading.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "direction",
                    "Direction",
                    "Axis and sense of 3D cube rotation",
                    0,
                    &["Left", "Right", "Up", "Down"],
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective depth factor",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Lighting",
                    "Directional shading strength on angled faces",
                    0.35,
                    0.0,
                    1.0,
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

        let direction = params.get_choice("direction", 0, 4);
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        // Smooth ease-in-out curve for cinematic inertia
        let eased = smoothstep_cubic(progress);
        let angle = eased * FRAC_PI_2;

        // Place camera along +Z looking towards origin; unit cube spans [-1, 1]^3 rotated around origin.
        let cam = PinholeCamera::from_perspective(perspective, 1.0);

        let transform = |v: Vec3| -> Vec3 {
            match direction {
                0 => v.rot_y(-angle), // Left
                1 => v.rot_y(angle),  // Right
                2 => v.rot_x(angle),  // Up
                _ => v.rot_x(-angle), // Down
            }
        };

        // Face A (SourceFrom): starts on +Z face (z = +1).
        let from_normal = transform(Vec3::new(0.0, 0.0, 1.0));
        let face_from = Quad3D::full_frame(
            from_normal,
            transform(Vec3::new(1.0, 0.0, 0.0)),
            transform(Vec3::new(0.0, 1.0, 0.0)),
            from_normal,
            ClipSource::From,
            directional_shade(from_normal, lighting),
        );

        // Face B (SourceTo): orthogonal adjacent face rotating into view.
        let (b_center, b_u, b_v, b_n) = match direction {
            0 => (
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, -1.0),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
            ),
            1 => (
                Vec3::new(-1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(-1.0, 0.0, 0.0),
            ),
            2 => (
                Vec3::new(0.0, -1.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(0.0, -1.0, 0.0),
            ),
            _ => (
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, -1.0),
                Vec3::new(0.0, 1.0, 0.0),
            ),
        };
        let to_normal = transform(b_n);
        let face_to = Quad3D::full_frame(
            transform(b_center),
            transform(b_u),
            transform(b_v),
            to_normal,
            ClipSource::To,
            directional_shade(to_normal, lighting),
        );

        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(
            &[face_from, face_to],
            cam,
            from_img,
            to_img,
            output,
            ctx.abort,
        )
    }
}

/// OpenFX identifier for the 3D Transitions Panel Flip transition.
pub const PANEL_FLIP_ID: &str = "br.com.bulldog.complements.transitions_3d.panel_flip";

const FLIP_AXES: [&str; 3] = ["Vertical", "Horizontal", "Diagonal"];

/// Single double-sided 3D panel flipping 180 degrees from `SourceFrom` to `SourceTo`.
#[derive(Debug, Default)]
pub struct PanelFlipTransition;

impl EffectPlugin for PanelFlipTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PANEL_FLIP_ID.to_owned(),
            label: "Bulldog Panel Flip".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Rotates a double-sided 3D panel 180 degrees around a camera-relative vertical, horizontal, or diagonal axis with depth pull-back and shading.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "axis",
                    "Axis",
                    "Camera-relative axis around which the panel flips",
                    0,
                    &FLIP_AXES,
                ),
                ParamDescriptor::boolean(
                    "reverse",
                    "Reverse Direction",
                    "Invert the sense of the 180-degree rotation",
                    false,
                ),
                ParamDescriptor::double(
                    "pull_back",
                    "Depth Pull-Back",
                    "Distance the panel retreats mid-flip so corners remain framed",
                    0.35,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective depth factor",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Lighting",
                    "Directional shading strength on the tilted panel",
                    0.35,
                    0.0,
                    1.0,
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

        let axis_idx = params.get_choice("axis", 0, FLIP_AXES.len());
        let reverse = params.get_bool("reverse", false);
        let pull_back = params.get_double("pull_back", 0.35, 0.0, 1.5) as f32;
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        let rot_axis = match axis_idx {
            1 => Vec3::new(1.0, 0.0, 0.0),
            2 => Vec3::new(1.0, 1.0, 0.0).normalized(),
            _ => Vec3::new(0.0, 1.0, 0.0),
        };
        let sign = if reverse { -1.0 } else { 1.0 };
        let eased = smoothstep_cubic(progress);
        let front_angle = eased * PI * sign;
        // Back face lands right-side up and unmirrored when `eased == 1.0`.
        let back_angle = (eased - 1.0) * PI * sign;
        let center = Vec3::new(0.0, 0.0, -pull_back * (eased * PI).sin());
        let cam = PinholeCamera::from_perspective(perspective, 0.0);

        let ex = Vec3::new(1.0, 0.0, 0.0);
        let ey = Vec3::new(0.0, 1.0, 0.0);
        let ez = Vec3::new(0.0, 0.0, 1.0);

        let front_n = ez.rot_axis(rot_axis, front_angle);
        let front = Quad3D::full_frame(
            center,
            ex.rot_axis(rot_axis, front_angle),
            ey.rot_axis(rot_axis, front_angle),
            front_n,
            ClipSource::From,
            directional_shade(front_n, lighting),
        );

        let back_n = ez.rot_axis(rot_axis, back_angle);
        let back = Quad3D::full_frame(
            center,
            ex.rot_axis(rot_axis, back_angle),
            ey.rot_axis(rot_axis, back_angle),
            back_n,
            ClipSource::To,
            directional_shade(back_n, lighting),
        );

        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&[front, back], cam, from_img, to_img, output, ctx.abort)
    }
}

/// OpenFX identifier for the 3D Transitions Tile Cascade transition.
pub const TILE_CASCADE_ID: &str = "br.com.bulldog.complements.transitions_3d.tile_cascade";

const TILE_AXES: [&str; 2] = ["Vertical", "Horizontal"];

/// NxM grid of double-sided 3D flipping tiles triggered in a radial wave from a normalized origin.
#[derive(Debug, Default)]
pub struct TileCascadeTransition;

impl EffectPlugin for TileCascadeTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TILE_CASCADE_ID.to_owned(),
            label: "Bulldog Tile Cascade".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Divides the frame into a 3D grid of double-sided tiles that flip 180 degrees in a wave radiating from a chosen origin.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "columns",
                    "Columns",
                    "Number of horizontal 3D tiles",
                    6,
                    2,
                    12,
                ),
                ParamDescriptor::int("rows", "Rows", "Number of vertical 3D tiles", 4, 2, 10),
                ParamDescriptor::point2d(
                    "origin",
                    "Wave Origin",
                    "Normalized point where the tile flip cascade begins",
                    [0.0, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "spread",
                    "Wave Spread",
                    "Fraction of transition duration spent staggering tile start times",
                    0.5,
                    0.0,
                    0.75,
                ),
                ParamDescriptor::choice(
                    "axis",
                    "Flip Axis",
                    "Camera-relative axis around which each tile flips",
                    0,
                    &TILE_AXES,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective depth factor",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Lighting",
                    "Directional shading strength on turning tiles",
                    0.35,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("origin", "Wave Origin")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::radius(
                    "spread",
                    "Wave Spread",
                    Some("origin"),
                    [0.0, 0.5],
                    0.0,
                    0.5,
                )
                .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.0, 0.5],
                radius_param: "spread".to_owned(),
                radius_scale: 0.5,
                color: [1.0, 0.78, 0.22, 0.72],
                dashed: true,
            }],
        ))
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

        let cols = params.get_int("columns", 6, 2, 12) as u32;
        let rows = params.get_int("rows", 4, 2, 10) as u32;
        let [ox, oy] = params.get_point2d("origin", [0.0, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let spread = params.get_double("spread", 0.5, 0.0, 0.75) as f32;
        let axis_idx = params.get_choice("axis", 0, TILE_AXES.len());
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        let rot_axis = if axis_idx == 1 {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let inv_cols = 1.0 / cols as f32;
        let inv_rows = 1.0 / rows as f32;
        let mut max_d = 1e-4_f32;
        for &cx in &[0.0_f32, 1.0] {
            for &cy in &[0.0_f32, 1.0] {
                let d = ((cx - ox) * (cx - ox) + (cy - oy) * (cy - oy)).sqrt();
                max_d = max_d.max(d);
            }
        }
        let duration = (1.0 - spread).max(0.15);

        let mut quads = Vec::with_capacity((cols * rows * 2) as usize);
        for r in 0..rows {
            let v0 = r as f32 * inv_rows;
            let v1 = (r + 1) as f32 * inv_rows;
            let cy = (v0 + v1) * 0.5;
            for c in 0..cols {
                let u0 = c as f32 * inv_cols;
                let u1 = (c + 1) as f32 * inv_cols;
                let cx = (u0 + u1) * 0.5;
                let dist = ((cx - ox) * (cx - ox) + (cy - oy) * (cy - oy)).sqrt();
                let delay = spread * (dist / max_d);
                let local_p = safe_clamp_f32((progress - delay) / duration, 0.0, 1.0);
                push_flip_tile(
                    &mut quads,
                    [u0, v0, u1, v1],
                    rot_axis,
                    1.0,
                    local_p,
                    0.2,
                    lighting,
                );
            }
        }

        let cam = PinholeCamera::from_perspective(perspective, 0.0);
        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&quads, cam, from_img, to_img, output, ctx.abort)
    }
}

/// OpenFX identifier for the 3D Transitions Slat Turn transition.
pub const SLAT_TURN_ID: &str = "br.com.bulldog.complements.transitions_3d.slat_turn";

const SLAT_ORIENTATIONS: [&str; 2] = ["Vertical", "Horizontal"];

/// Parallel 3D rotating strips flipping 180 degrees in a staggered wave from one edge to the other.
#[derive(Debug, Default)]
pub struct SlatTurnTransition;

impl EffectPlugin for SlatTurnTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SLAT_TURN_ID.to_owned(),
            label: "Bulldog Slat Turn".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Divides the frame into parallel vertical or horizontal 3D strips that rotate 180 degrees in a staggered wave.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "slats",
                    "Slats",
                    "Number of parallel rotating 3D strips",
                    10,
                    2,
                    32,
                ),
                ParamDescriptor::choice(
                    "orientation",
                    "Orientation",
                    "Direction of the strips and their rotation axes",
                    0,
                    &SLAT_ORIENTATIONS,
                ),
                ParamDescriptor::double(
                    "stagger",
                    "Wave Stagger",
                    "Fraction of transition duration spent staggering strips across the frame",
                    0.45,
                    0.0,
                    0.75,
                ),
                ParamDescriptor::boolean(
                    "reverse",
                    "Reverse Wave",
                    "Sweep the staggered wave from the opposite edge",
                    false,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective depth factor",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Lighting",
                    "Directional shading strength on angled strips",
                    0.35,
                    0.0,
                    1.0,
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

        let slats = params.get_int("slats", 10, 2, 32) as u32;
        let horizontal = params.get_choice("orientation", 0, SLAT_ORIENTATIONS.len()) == 1;
        let stagger = params.get_double("stagger", 0.45, 0.0, 0.75) as f32;
        let reverse = params.get_bool("reverse", false);
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        let rot_axis = if horizontal {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let sign = if reverse { -1.0 } else { 1.0 };
        let inv_n = 1.0 / slats as f32;
        let denom = (slats.saturating_sub(1)).max(1) as f32;
        let duration = (1.0 - stagger).max(0.15);

        let mut quads = Vec::with_capacity((slats * 2) as usize);
        for i in 0..slats {
            let a = i as f32 * inv_n;
            let b = (i + 1) as f32 * inv_n;
            let uv_rect = if horizontal {
                [0.0, a, 1.0, b]
            } else {
                [a, 0.0, b, 1.0]
            };
            let order = if reverse {
                (slats - 1 - i) as f32 / denom
            } else {
                i as f32 / denom
            };
            let delay = stagger * order;
            let local_p = safe_clamp_f32((progress - delay) / duration, 0.0, 1.0);
            push_flip_tile(&mut quads, uv_rect, rot_axis, sign, local_p, 0.15, lighting);
        }

        let cam = PinholeCamera::from_perspective(perspective, 0.0);
        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&quads, cam, from_img, to_img, output, ctx.abort)
    }
}

/// OpenFX identifier for the 3D Transitions Page Lift transition.
pub const PAGE_LIFT_ID: &str = "br.com.bulldog.complements.transitions_3d.page_lift";

const DEFAULT_PAGE_BACK_COLOR: [f64; 4] = [0.88, 0.86, 0.82, 1.0];

/// Analytical 3D cylindrical page curl transition with front/back roll shading,
/// tinted paper back, and cast shadow onto the revealed incoming clip.
#[derive(Debug, Default)]
pub struct PageLiftTransition;

impl PageLiftTransition {
    #[inline]
    fn inside_frame(x: f32, y: f32, aspect: f32) -> bool {
        (0.0..=aspect).contains(&x) && (0.0..=1.0).contains(&y)
    }

    #[inline]
    fn sample_clamped(frame: &LinearFrame, x: f32, y: f32, aspect: f32) -> Rgba32F {
        let u = safe_clamp_f32(safe_div_f32(x, aspect, 0.5), 0.0, 1.0);
        let v = safe_clamp_f32(y, 0.0, 1.0);
        frame.sample_bilinear(u, v, true)
    }

    #[inline]
    fn apply_back_surface(
        src: Rgba32F,
        back_rgb: [f32; 3],
        back_opacity: f32,
        shade: f32,
    ) -> Rgba32F {
        let mix = safe_clamp_f32(back_opacity, 0.0, 1.0);
        let r = (src.r * (1.0 - mix) + back_rgb[0] * mix) * shade;
        let g = (src.g * (1.0 - mix) + back_rgb[1] * mix) * shade;
        let b = (src.b * (1.0 - mix) + back_rgb[2] * mix) * shade;
        Rgba32F::new(r, g, b, src.a)
    }
}

impl EffectPlugin for PageLiftTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PAGE_LIFT_ID.to_owned(),
            label: "Bulldog Page Lift".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Analytical 3D cylindrical page curl transition with front/back shading, paper backing tint, and cast shadow onto the incoming clip.".to_owned(),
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
                    "angle_deg",
                    "Curl Angle",
                    "Direction of page lift in degrees (0 = right-to-left, 25 = bottom-right corner)",
                    22.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "curl_radius",
                    "Curl Radius",
                    "Normalized cylinder radius relative to frame height",
                    0.16,
                    0.04,
                    0.45,
                ),
                ParamDescriptor::double(
                    "back_opacity",
                    "Back Opacity",
                    "Opacity of paper tint over the translucent reverse side of the outgoing page",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "back_color",
                    "Back Color",
                    "Linear color tint applied to the curled reverse side of the page",
                    DEFAULT_PAGE_BACK_COLOR,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Curl Shading",
                    "Cylindrical diffuse shading and specular highlight strength along the roll",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "shadow_strength",
                    "Shadow Strength",
                    "Soft shadow cast by the lifted page onto the revealed incoming clip",
                    0.65,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0);
        if progress <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if progress >= 1.0 - 1e-6 {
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

        let angle_rad = (params.get_double("angle_deg", 22.0, -180.0, 180.0) as f32).to_radians();
        let radius = params.get_double("curl_radius", 0.16, 0.04, 0.45) as f32;
        let back_opacity = params.get_double("back_opacity", 0.45, 0.0, 1.0) as f32;
        let [br, bg, bb, _] = params.get_rgba("back_color", DEFAULT_PAGE_BACK_COLOR);
        let back_rgb = [br, bg, bb];
        let lighting = params.get_double("lighting", 0.55, 0.0, 1.0) as f32;
        let shadow_strength = params.get_double("shadow_strength", 0.65, 0.0, 1.0) as f32;

        let width = from_img.width();
        let height = from_img.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        // Travel direction `n`: at angle 0 deg, lifts right edge (x = aspect) toward left (x = 0).
        let nx = -angle_rad.cos();
        let ny = angle_rad.sin();

        let corners = [0.0_f32, aspect * nx, ny, aspect * nx + ny];
        let mut s_min = f32::INFINITY;
        let mut s_max = f32::NEG_INFINITY;
        for &s_val in &corners {
            s_min = s_min.min(s_val);
            s_max = s_max.max(s_val);
        }

        let eased = smoothstep_cubic(progress);
        let c_start = s_min;
        let c_end = s_max + (PI + 1.0) * radius;
        let curl_pos = c_start + (c_end - c_start) * eased;

        // Smoothly taper shadow near exact endpoints so t -> 0 and t -> 1 stay seamless.
        let endpoint_fade =
            safe_clamp_f32((progress * 12.0).min((1.0 - progress) * 12.0), 0.0, 1.0);
        let eff_shadow = shadow_strength * endpoint_fade;
        let inv_r = safe_div_f32(1.0, radius, 1.0);
        let shadow_tail = radius * 1.45;
        let inv_shadow_tail = safe_div_f32(1.0, shadow_tail, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            for (x, out_px) in out_row.iter_mut().enumerate() {
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let s = px * nx + py * ny;
                let dist = curl_pos - s; // > 0 means behind the tangent line (lifted/revealed side)

                // Base plane at z = 0: SourceTo on the revealed side (s < curl_pos),
                // or flat SourceFrom on the unpeeled side (s >= curl_pos).
                let mut accum = if dist > 0.0 {
                    let mut to_px = Self::sample_clamped(to_img, px, py, aspect);
                    if eff_shadow > 1e-5 {
                        // Cylinder sits over dist in [0, radius] and casts a soft penumbra tail.
                        let shadow_d = (dist - radius * 0.25).max(0.0);
                        let falloff =
                            (1.0 - safe_clamp_f32(shadow_d * inv_shadow_tail, 0.0, 1.0)).powi(2);
                        let dim = 1.0 - eff_shadow * 0.72 * falloff;
                        to_px = Rgba32F::new(to_px.r * dim, to_px.g * dim, to_px.b * dim, to_px.a);
                    }
                    to_px
                } else {
                    let mut from_px = Self::sample_clamped(from_img, px, py, aspect);
                    // Subtle crease occlusion immediately ahead of the curl tangent line.
                    if eff_shadow > 1e-5 {
                        let ahead = -dist;
                        if ahead < radius * 0.7 {
                            let crease = 1.0 - safe_clamp_f32(ahead / (radius * 0.7), 0.0, 1.0);
                            let dim = 1.0 - eff_shadow * 0.28 * crease * crease;
                            from_px = Rgba32F::new(
                                from_px.r * dim,
                                from_px.g * dim,
                                from_px.b * dim,
                                from_px.a,
                            );
                        }
                    }
                    from_px
                };

                // Cylinder roll region: s in [curl_pos - radius, curl_pos] (dist in [0, radius]).
                if dist >= 0.0 && dist <= radius {
                    let sin_phi = safe_clamp_f32(dist * inv_r, 0.0, 1.0);
                    let phi_front = sin_phi.asin();

                    // Lower half of cylinder (front of outgoing page, z in [0, R]).
                    let s0_front = curl_pos - radius * phi_front;
                    let delta_f = s0_front - s;
                    let fx = px + delta_f * nx;
                    let fy = py + delta_f * ny;
                    if Self::inside_frame(fx, fy, aspect) {
                        let sample = Self::sample_clamped(from_img, fx, fy, aspect);
                        let cos_f = phi_front.cos();
                        let shade = (1.0 - lighting) + lighting * (0.42 + 0.58 * cos_f);
                        let shaded = Rgba32F::new(
                            sample.r * shade,
                            sample.g * shade,
                            sample.b * shade,
                            sample.a,
                        );
                        accum = shaded.over(accum);
                    }

                    // Upper half of cylinder (backside of curled page, z in [R, 2R], in front!).
                    let phi_back = PI - phi_front;
                    let s0_back = curl_pos - radius * phi_back;
                    let delta_b = s0_back - s;
                    let bx = px + delta_b * nx;
                    let by = py + delta_b * ny;
                    if Self::inside_frame(bx, by, aspect) {
                        let sample = Self::sample_clamped(from_img, bx, by, aspect);
                        // Outward surface normal on the upper roll faces +Z as phi -> pi.
                        let nz = (-phi_back.cos()).max(0.0);
                        let highlight =
                            ((phi_back - 0.72 * PI).cos().max(0.0)).powi(6) * 0.28 * lighting;
                        let shade = (1.0 - lighting) + lighting * (0.48 + 0.52 * nz) + highlight;
                        let back_px =
                            Self::apply_back_surface(sample, back_rgb, back_opacity, shade);
                        accum = back_px.over(accum);
                    }
                } else if dist < 0.0 {
                    // Rolled-over flat backside sheet at z = 2R extending into s > curl_pos.
                    let s0_sheet = 2.0 * curl_pos - PI * radius - s;
                    let delta_s = s0_sheet - s;
                    let bx = px + delta_s * nx;
                    let by = py + delta_s * ny;
                    if Self::inside_frame(bx, by, aspect) {
                        let sample = Self::sample_clamped(from_img, bx, by, aspect);
                        let shade = (1.0 - lighting) + lighting * 0.92;
                        let back_px =
                            Self::apply_back_surface(sample, back_rgb, back_opacity, shade);
                        accum = back_px.over(accum);
                    }
                }

                *out_px = accum;
            }
        })
    }
}

/// OpenFX identifier for the 3D Transitions Fold Accordion transition.
pub const FOLD_ACCORDION_ID: &str = "br.com.bulldog.complements.transitions_3d.fold_accordion";

const ACCORDION_ORIENTATIONS: [&str; 2] = ["Horizontal Fold", "Vertical Fold"];
const ACCORDION_MODES: [&str; 2] = ["Push Accordion", "Collapse Reveal"];

/// Helper pushing `folds` hinged mountain-and-valley quads spanning `[start_pos, end_pos]`
/// along either X (horizontal) or Y (vertical).
#[allow(clippy::too_many_arguments)]
fn push_accordion_strip(
    out: &mut Vec<Quad3D>,
    folds: u32,
    horizontal: bool,
    start_pos: f32,
    end_pos: f32,
    source: ClipSource,
    lighting: f32,
) {
    let span = (end_pos - start_pos).abs();
    if span <= 1e-4 {
        return;
    }
    let cos_t = safe_clamp_f32(span * 0.5, 0.0, 1.0);
    let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
    let inv_n = 1.0 / folds as f32;
    let panel_flat = 2.0 * inv_n;
    let step = (end_pos - start_pos) * inv_n;
    let depth = panel_flat * sin_t;

    for i in 0..folds {
        let a_uv = i as f32 * inv_n;
        let b_uv = (i + 1) as f32 * inv_n;
        let p0_coord = start_pos + i as f32 * step;
        let p1_coord = start_pos + (i + 1) as f32 * step;
        let z0 = if i % 2 == 0 { 0.0 } else { -depth };
        let z1 = if (i + 1) % 2 == 0 { 0.0 } else { -depth };

        let (center, u_axis, v_axis, uv_rect) = if horizontal {
            let p0 = Vec3::new(p0_coord, 0.0, z0);
            let p1 = Vec3::new(p1_coord, 0.0, z1);
            let center = Vec3::new(0.5 * (p0.x + p1.x), 0.0, 0.5 * (p0.z + p1.z));
            let u_axis = Vec3::new(0.5 * (p1.x - p0.x), 0.0, 0.5 * (p1.z - p0.z));
            let v_axis = Vec3::new(0.0, 1.0, 0.0);
            (center, u_axis, v_axis, [a_uv, 0.0, b_uv, 1.0])
        } else {
            let p0 = Vec3::new(0.0, p0_coord, z0);
            let p1 = Vec3::new(0.0, p1_coord, z1);
            let center = Vec3::new(0.0, 0.5 * (p0.y + p1.y), 0.5 * (p0.z + p1.z));
            let u_axis = Vec3::new(1.0, 0.0, 0.0);
            let v_axis = Vec3::new(0.0, 0.5 * (p1.y - p0.y), 0.5 * (p1.z - p0.z));
            (center, u_axis, v_axis, [0.0, a_uv, 1.0, b_uv])
        };

        let mut normal = u_axis.cross(v_axis).normalized();
        if normal.z < 0.0 {
            normal = Vec3::new(-normal.x, -normal.y, -normal.z);
        }
        let shade = directional_shade(normal, lighting);
        out.push(Quad3D::sub_rect(
            center, u_axis, v_axis, normal, uv_rect, source, shade,
        ));
    }
}

/// Perspective 3D accordion folding transition dividing clips into N alternating
/// mountain-and-valley hinged panels with directional Lambert shading.
#[derive(Debug, Default)]
pub struct FoldAccordionTransition;

impl EffectPlugin for FoldAccordionTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FOLD_ACCORDION_ID.to_owned(),
            label: "Bulldog Fold Accordion".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Perspective 3D accordion folding transition with alternating mountain-and-valley panels and Lambert shading.".to_owned(),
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
                ParamDescriptor::int(
                    "folds",
                    "Fold Panels",
                    "Number of hinged accordion panels across the frame",
                    6,
                    2,
                    16,
                ),
                ParamDescriptor::choice(
                    "orientation",
                    "Orientation",
                    "Fold horizontally across width or vertically across height",
                    0,
                    &ACCORDION_ORIENTATIONS,
                ),
                ParamDescriptor::choice(
                    "mode",
                    "Fold Mode",
                    "Push Accordion unfolds incoming clip alongside outgoing; Collapse Reveal uncovers flat incoming clip",
                    0,
                    &ACCORDION_MODES,
                ),
                ParamDescriptor::boolean(
                    "reverse",
                    "Reverse Direction",
                    "Reverses the edge toward which the outgoing clip folds",
                    false,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective strength",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Shading",
                    "Directional Lambert shading contrast on folded faces",
                    0.45,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0);
        if progress <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if progress >= 1.0 - 1e-6 {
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

        let folds = params.get_int("folds", 6, 2, 16) as u32;
        let horizontal = params.get_choice("orientation", 0, ACCORDION_ORIENTATIONS.len()) == 0;
        let collapse_reveal = params.get_choice("mode", 0, ACCORDION_MODES.len()) == 1;
        let reverse = params.get_bool("reverse", false);
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.45, 0.0, 1.0) as f32;

        let eased = smoothstep_cubic(progress);
        let mut quads = Vec::with_capacity((folds * 2 + 1) as usize);

        if collapse_reveal {
            // Flat incoming clip sits behind the deepest accordion valley hinge.
            let back_z = -(2.0 / folds as f32) - 0.05;
            quads.push(Quad3D::full_frame(
                Vec3::new(0.0, 0.0, back_z),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
                ClipSource::To,
                1.0,
            ));
            let (from_start, from_end) = if reverse {
                (-1.0 + 2.0 * eased, 1.0)
            } else {
                (-1.0, 1.0 - 2.0 * eased)
            };
            push_accordion_strip(
                &mut quads,
                folds,
                horizontal,
                from_start,
                from_end,
                ClipSource::From,
                lighting,
            );
        } else if reverse {
            let seam = -1.0 + 2.0 * eased;
            push_accordion_strip(
                &mut quads,
                folds,
                horizontal,
                -1.0,
                seam,
                ClipSource::To,
                lighting,
            );
            push_accordion_strip(
                &mut quads,
                folds,
                horizontal,
                seam,
                1.0,
                ClipSource::From,
                lighting,
            );
        } else {
            let seam = 1.0 - 2.0 * eased;
            push_accordion_strip(
                &mut quads,
                folds,
                horizontal,
                -1.0,
                seam,
                ClipSource::From,
                lighting,
            );
            push_accordion_strip(
                &mut quads,
                folds,
                horizontal,
                seam,
                1.0,
                ClipSource::To,
                lighting,
            );
        }

        let cam = PinholeCamera::from_perspective(perspective, 0.0);
        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&quads, cam, from_img, to_img, output, ctx.abort)
    }
}

/// Returns static descriptors for every plugin in the 3D Transitions suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the 3D Transitions suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(CubeSpinTransition),
        Box::new(PanelFlipTransition),
        Box::new(TileCascadeTransition),
        Box::new(SlatTurnTransition),
        Box::new(PageLiftTransition),
        Box::new(FoldAccordionTransition),
        Box::new(PrismRollTransition),
        Box::new(PanelSwingTransition),
        Box::new(OrbitSwapTransition),
        Box::new(DepthDiveTransition),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        TRANSITIONS_3D_CUBE_SPIN,
        c"br.com.bulldog.complements.transitions_3d.cube_spin",
        1,
        0,
        || Box::new(CubeSpinTransition)
    ),
    (
        TRANSITIONS_3D_PANEL_FLIP,
        c"br.com.bulldog.complements.transitions_3d.panel_flip",
        1,
        0,
        || Box::new(PanelFlipTransition)
    ),
    (
        TRANSITIONS_3D_TILE_CASCADE,
        c"br.com.bulldog.complements.transitions_3d.tile_cascade",
        1,
        0,
        || Box::new(TileCascadeTransition)
    ),
    (
        TRANSITIONS_3D_SLAT_TURN,
        c"br.com.bulldog.complements.transitions_3d.slat_turn",
        1,
        0,
        || Box::new(SlatTurnTransition)
    ),
    (
        TRANSITIONS_3D_PAGE_LIFT,
        c"br.com.bulldog.complements.transitions_3d.page_lift",
        1,
        0,
        || Box::new(PageLiftTransition)
    ),
    (
        TRANSITIONS_3D_FOLD_ACCORDION,
        c"br.com.bulldog.complements.transitions_3d.fold_accordion",
        1,
        0,
        || Box::new(FoldAccordionTransition)
    ),
    (
        TRANSITIONS_3D_PRISM_ROLL,
        c"br.com.bulldog.complements.transitions_3d.prism_roll",
        1,
        0,
        || Box::new(PrismRollTransition)
    ),
    (
        TRANSITIONS_3D_PANEL_SWING,
        c"br.com.bulldog.complements.transitions_3d.panel_swing",
        1,
        0,
        || Box::new(PanelSwingTransition)
    ),
    (
        TRANSITIONS_3D_ORBIT_SWAP,
        c"br.com.bulldog.complements.transitions_3d.orbit_swap",
        1,
        0,
        || Box::new(OrbitSwapTransition)
    ),
    (
        TRANSITIONS_3D_DEPTH_DIVE,
        c"br.com.bulldog.complements.transitions_3d.depth_dive",
        1,
        0,
        || Box::new(DepthDiveTransition)
    ),
);

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use std::collections::BTreeMap;

    use bulldog_core::{ParamValue, PixelFormat, PreMultiplication};
    use bulldog_ofx::mock_host::{MockImageSpec, MockLifecycleRequest, run_mock_lifecycle};
    use bulldog_ofx::{K_OFX_STAT_OK, validate_suite};

    use super::*;

    #[test]
    fn cube_spin_ofx_transition_lifecycle_and_identity_endpoints() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let w = 32u32;
        let h = 32u32;
        let mut red = vec![0u8; (w * h * 4) as usize];
        let mut blue = vec![0u8; (w * h * 4) as usize];
        for px in red.chunks_exact_mut(4) {
            px.copy_from_slice(&[240, 20, 20, 255]);
        }
        for px in blue.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 40, 240, 255]);
        }

        let run_at = |progress: f64| {
            let mut clips = BTreeMap::new();
            clips.insert(
                "SourceFrom".to_owned(),
                MockImageSpec::tightly_packed(
                    red.clone(),
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::Opaque,
                ),
            );
            clips.insert(
                "SourceTo".to_owned(),
                MockImageSpec::tightly_packed(
                    blue.clone(),
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::Opaque,
                ),
            );
            clips.insert(
                "Output".to_owned(),
                MockImageSpec::tightly_packed(
                    vec![0u8; (w * h * 4) as usize],
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::Opaque,
                ),
            );
            let mut overrides = BTreeMap::new();
            overrides.insert("Transition".to_owned(), ParamValue::Double(progress));
            // SAFETY: `OfxGetPlugin(0)` returns a valid static descriptor.
            unsafe {
                run_mock_lifecycle(
                    ofx_plugin(0),
                    MockLifecycleRequest {
                        context: EffectContext::Transition,
                        time: progress * 30.0,
                        clips,
                        param_overrides: overrides,
                        aborted: false,
                    },
                )
            }
            .unwrap()
        };

        let r0 = run_at(0.0);
        assert_eq!(r0.render_status, K_OFX_STAT_OK);
        assert_eq!(r0.is_identity_clip.as_deref(), Some("SourceFrom"));
        assert_eq!(r0.output_bytes, red);

        let r1 = run_at(1.0);
        assert_eq!(r1.render_status, K_OFX_STAT_OK);
        assert_eq!(r1.is_identity_clip.as_deref(), Some("SourceTo"));
        assert_eq!(r1.output_bytes, blue);

        // At midpoint (0.5), left side shows outgoing red face and right side shows incoming blue face
        let r_mid = run_at(0.5);
        assert_eq!(r_mid.render_status, K_OFX_STAT_OK);
        assert!(r_mid.is_identity_clip.is_none());
        let left_px = ((16 * w + 8) * 4) as usize;
        let right_px = ((16 * w + 24) * 4) as usize;
        assert!(r_mid.output_bytes[left_px] > r_mid.output_bytes[left_px + 2]);
        assert!(r_mid.output_bytes[right_px + 2] > r_mid.output_bytes[right_px]);
    }

    #[test]
    fn panel_flip_switches_faces_lands_unmirrored_and_survives_edge_on() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let (w, h) = (24u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        for y in 0..h {
            for x in 0..w {
                // Asymmetric gradient: R increases right, G increases up.
                to.set_pixel(
                    x,
                    y,
                    Rgba32F::new(
                        (x as f32 + 0.5) / w as f32,
                        (y as f32 + 0.5) / h as f32,
                        0.9,
                        1.0,
                    ),
                );
            }
        }

        let mut render = |progress: f64, axis: usize| {
            let mut params = ParamSet::defaults_from(&PanelFlipTransition.descriptor().params);
            params.insert("Transition", ParamValue::Double(progress));
            params.insert("axis", ParamValue::Choice(axis));
            params.insert("lighting", ParamValue::Double(0.0));
            let ctx = RenderContext {
                frame_time: progress * 30.0,
                render_scale: [1.0, 1.0],
                bounds: RectI::new(0, 0, w as i32, h as i32),
                rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
                color_space: bulldog_core::ColorSpace::Linear,
                premult: PreMultiplication::UnPreMultiplied,
                backend: BackendKind::Cpu,
                abort: &NeverAbort,
            };
            let inputs = RenderInputs {
                source: None,
                source_from: Some(&from),
                source_to: Some(&to),
                ..Default::default()
            };
            let mut out = pool.acquire(1, 1).unwrap();
            PanelFlipTransition
                .render(&inputs, &mut out, &params, &ctx, &mut pool)
                .unwrap();
            out
        };

        // Identity endpoints.
        let mut id_params = ParamSet::defaults_from(&PanelFlipTransition.descriptor().params);
        assert_eq!(
            PanelFlipTransition.is_identity(&id_params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        id_params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            PanelFlipTransition.is_identity(&id_params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        // First half shows From (red), second half shows To (blue), edge-on (0.5) is finite & transparent.
        let early = render(0.25, 0);
        let center_early = early.get_pixel(w / 2, h / 2).unwrap();
        assert!(center_early.r > 0.8 && center_early.b < 0.2);

        let edge_on = render(0.5, 0);
        assert!(
            edge_on
                .pixels()
                .iter()
                .all(|p| p.r.is_finite() && p.a.is_finite())
        );
        assert_eq!(
            edge_on.get_pixel(w / 2, h / 2).unwrap(),
            Rgba32F::TRANSPARENT
        );

        // Near completion (0.995), every axis lands right-side up and unmirrored.
        for axis in 0..FLIP_AXES.len() {
            let late = render(0.995, axis);
            let left = late.get_pixel(3, h / 2).unwrap();
            let right = late.get_pixel(w - 4, h / 2).unwrap();
            let bottom = late.get_pixel(w / 2, 3).unwrap();
            let top = late.get_pixel(w / 2, h - 4).unwrap();
            assert!(right.r > left.r + 0.4, "axis {axis} mirrored X");
            assert!(top.g > bottom.g + 0.4, "axis {axis} flipped Y");
        }
    }

    #[test]
    fn tile_cascade_propagates_wave_from_origin_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let mut params = ParamSet::defaults_from(&TileCascadeTransition.descriptor().params);
        assert_eq!(
            TileCascadeTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            TileCascadeTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let (w, h) = (32u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        // Wave starts at left (0, 0.5): at t=0.45 left tile already flipped to blue, right still red.
        params.insert("Transition", ParamValue::Double(0.45));
        params.insert("spread", ParamValue::Double(0.6));
        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        TileCascadeTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let left = out.get_pixel(2, h / 2).unwrap();
        let right = out.get_pixel(w - 3, h / 2).unwrap();
        assert!(left.b > left.r, "left tile should show incoming: {left:?}");
        assert!(
            right.r > right.b,
            "right tile should still show outgoing: {right:?}"
        );
    }

    #[test]
    fn slat_turn_sweeps_strips_in_both_orientations_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let mut params = ParamSet::defaults_from(&SlatTurnTransition.descriptor().params);
        assert_eq!(
            SlatTurnTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            SlatTurnTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let (w, h) = (32u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        params.insert("Transition", ParamValue::Double(0.45));
        params.insert("stagger", ParamValue::Double(0.6));
        params.insert("slats", ParamValue::Int(6));
        let ctx = RenderContext {
            frame_time: 5.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        SlatTurnTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(2, h / 2).unwrap().b > out.get_pixel(2, h / 2).unwrap().r);
        assert!(out.get_pixel(w - 3, h / 2).unwrap().r > out.get_pixel(w - 3, h / 2).unwrap().b);

        // Horizontal strips sweep vertically from bottom to top.
        params.insert("orientation", ParamValue::Choice(1));
        SlatTurnTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(w / 2, 1).unwrap().b > out.get_pixel(w / 2, 1).unwrap().r);
        assert!(out.get_pixel(w / 2, h - 2).unwrap().r > out.get_pixel(w / 2, h - 2).unwrap().b);
    }

    #[test]
    fn page_lift_curls_right_to_left_casts_shadow_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let effect = PageLiftTransition;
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

        let (w, h) = (48u32, 32u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.95, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.95, 1.0));

        // Pure horizontal curl (angle_deg = 0): right side reveals blue `To`,
        // left side still shows red `From`, and curled backside renders tinted roll in between.
        params.insert("Transition", ParamValue::Double(0.45));
        params.insert("angle_deg", ParamValue::Double(0.0));
        params.insert("curl_radius", ParamValue::Double(0.14));
        params.insert("back_opacity", ParamValue::Double(0.8));
        params.insert("back_color", ParamValue::Rgba([0.9, 0.9, 0.2, 1.0]));
        params.insert("shadow_strength", ParamValue::Double(0.8));

        let ctx = RenderContext {
            frame_time: 12.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };

        let mut out_shadow = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_shadow, &params, &ctx, &mut pool)
            .unwrap();

        let left = out_shadow.get_pixel(2, h / 2).unwrap();
        let right = out_shadow.get_pixel(w - 3, h / 2).unwrap();
        assert!(
            left.r > left.b,
            "left side should still show outgoing red: {left:?}"
        );
        assert!(
            right.b > right.r,
            "right side should reveal incoming blue: {right:?}"
        );

        // Backside paper tint (high green channel = 0.9 vs 0.1/0.2 in From/To) must appear on roll.
        assert!(
            out_shadow.pixels().iter().any(|p| p.g > 0.45),
            "expected tinted page backside on curled roll"
        );

        // Comparing with shadow_strength = 0 confirms cast shadow darkens the revealed `To` region.
        let mut no_shadow_params = params.clone();
        no_shadow_params.insert("shadow_strength", ParamValue::Double(0.0));
        let mut out_no_shadow = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &inputs,
                &mut out_no_shadow,
                &no_shadow_params,
                &ctx,
                &mut pool,
            )
            .unwrap();

        let sum_blue = |f: &LinearFrame| -> f32 { f.pixels().iter().map(|p| p.b).sum() };
        assert!(
            sum_blue(&out_shadow) < sum_blue(&out_no_shadow) - 0.1,
            "cast shadow should darken revealed incoming clip"
        );
    }

    #[test]
    fn fold_accordion_folds_both_modes_and_orientations_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let effect = FoldAccordionTransition;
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

        let (w, h) = (32u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.95, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.95, 1.0));

        let ctx = RenderContext {
            frame_time: 5.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        // Horizontal Push Accordion at midpoint: left half shows folded red, right half folded blue.
        params.insert("Transition", ParamValue::Double(0.5));
        params.insert("orientation", ParamValue::Choice(0));
        params.insert("mode", ParamValue::Choice(0));
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        let left = out.get_pixel(4, h / 2).unwrap();
        let right = out.get_pixel(w - 5, h / 2).unwrap();
        assert!(left.r > left.b, "left should show outgoing red: {left:?}");
        assert!(
            right.b > right.r,
            "right should show incoming blue: {right:?}"
        );

        // Vertical Collapse Reveal at midpoint: bottom shows outgoing red, top reveals incoming blue.
        params.insert("orientation", ParamValue::Choice(1));
        params.insert("mode", ParamValue::Choice(1));
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        let bot = out.get_pixel(w / 2, 3).unwrap();
        let top = out.get_pixel(w / 2, h - 4).unwrap();
        assert!(bot.r > bot.b, "bottom should show outgoing red: {bot:?}");
        assert!(top.b > top.r, "top should reveal incoming blue: {top:?}");
    }
}
