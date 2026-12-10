use crate::abort::AbortCheck;
use crate::backend::BackendKind;
use crate::color::{ColorSpace, PreMultiplication};
use crate::error::CoreResult;
use crate::image::{BufferPool, LinearFrame};
use crate::interact::OverlaySpec;
use crate::math::{RectD, RectI};
use crate::param::{ParamDescriptor, ParamSet};

/// Supported OpenFX image effect contexts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectContext {
    /// Standard single-input filter (`OfxImageEffectContextFilter`).
    Filter,
    /// Two-input timeline transition (`OfxImageEffectContextTransition`) with mandatory
    /// `Transition` double parameter in `0.0..=1.0`.
    Transition,
    /// Zero-input procedural generator (`OfxImageEffectContextGenerator`).
    Generator,
    /// General multi-input effect (`OfxImageEffectContextGeneral`).
    General,
}

/// Which input clip an effect is identical to when [`EffectPlugin::is_identity`] triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityClip {
    /// Primary `Source` clip of a filter.
    Source,
    /// Outgoing `SourceFrom` clip of a transition (typically at `Transition == 0.0`).
    SourceFrom,
    /// Incoming `SourceTo` clip of a transition (typically at `Transition == 1.0`).
    SourceTo,
}

/// Static metadata describing an OpenFX plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectDescriptor {
    /// Globally unique OpenFX identifier (`br.com.bulldog.complements.<suite>.<effect>`).
    pub identifier: String,
    /// Human-readable plugin label shown in the NLE.
    pub label: String,
    /// Category / menu grouping shown in the NLE (e.g. `Bulldog Continuus`).
    pub grouping: String,
    /// Short functional description.
    pub description: String,
    /// Semantic major API version advertised to OpenFX.
    pub version_major: u32,
    /// Semantic minor API version advertised to OpenFX.
    pub version_minor: u32,
    /// OpenFX context supported by this plugin.
    pub context: EffectContext,
    /// Ordered parameter definitions.
    pub params: Vec<ParamDescriptor>,
}

/// Hard upper bound on auxiliary input clips declared by a `General` effect (§0.5).
pub const MAX_AUX_CLIPS: usize = 4;

/// Hard upper bound on additional temporal frames requested around `frame_time` (§0.5).
pub const MAX_TEMPORAL_FRAMES: usize = 9;

/// Descriptor for an auxiliary input clip declared by a `General` multi-clip effect
/// (e.g., `Background`, `Mask`, or `Map`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuxClipDescriptor {
    /// OpenFX clip name (ASCII identifier such as `"Background"`, `"Mask"`, `"Map"`).
    pub name: String,
    /// Whether the host may leave this clip disconnected (`OfxImageClipPropOptional`).
    pub optional: bool,
}

impl AuxClipDescriptor {
    /// Declares an optional auxiliary input clip.
    #[must_use]
    pub fn optional(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            optional: true,
        }
    }

    /// Declares a required auxiliary input clip.
    #[must_use]
    pub fn required(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            optional: false,
        }
    }
}

/// Decoded linear-light auxiliary input clip frame provided during [`EffectPlugin::render`].
#[derive(Debug, Clone, Copy)]
pub struct AuxFrame<'a> {
    pub name: &'a str,
    pub frame: &'a LinearFrame,
}

/// Decoded linear-light temporal frame fetched at timeline coordinate `time`.
#[derive(Debug, Clone, Copy)]
pub struct TemporalFrame<'a> {
    pub time: f64,
    pub frame: &'a LinearFrame,
}

/// Linear-light input frames available during an effect render pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderInputs<'a> {
    /// Primary clip for `Filter` / `General` contexts.
    pub source: Option<&'a LinearFrame>,
    /// Outgoing clip for `Transition` context (`SourceFrom`).
    pub source_from: Option<&'a LinearFrame>,
    /// Incoming clip for `Transition` context (`SourceTo`).
    pub source_to: Option<&'a LinearFrame>,
    /// Optional auxiliary input clips declared via [`EffectPlugin::aux_clips`].
    pub aux: &'a [AuxFrame<'a>],
    /// Optional adjacent temporal frames declared via [`EffectPlugin::frames_needed`].
    pub temporal: &'a [TemporalFrame<'a>],
}

impl<'a> RenderInputs<'a> {
    /// Convenience constructor for a zero-input `Generator` render pass.
    #[must_use]
    pub const fn generator() -> Self {
        Self {
            source: None,
            source_from: None,
            source_to: None,
            aux: &[],
            temporal: &[],
        }
    }

    /// Convenience constructor for a single-input `Filter` render pass.
    #[must_use]
    pub const fn single(source: &'a LinearFrame) -> Self {
        Self {
            source: Some(source),
            source_from: None,
            source_to: None,
            aux: &[],
            temporal: &[],
        }
    }

    /// Convenience constructor for a two-input `Transition` render pass.
    #[must_use]
    pub const fn transition(source_from: &'a LinearFrame, source_to: &'a LinearFrame) -> Self {
        Self {
            source: None,
            source_from: Some(source_from),
            source_to: Some(source_to),
            aux: &[],
            temporal: &[],
        }
    }

    /// Looks up a connected auxiliary clip frame by its declared OpenFX clip name.
    #[must_use]
    pub fn aux_clip(&self, name: &str) -> Option<&'a LinearFrame> {
        self.aux
            .iter()
            .find(|clip| clip.name == name)
            .map(|clip| clip.frame)
    }

    /// Looks up a temporal frame closest to `target_time` within `tolerance`.
    #[must_use]
    pub fn temporal_frame(&self, target_time: f64, tolerance: f64) -> Option<&'a LinearFrame> {
        let tol = tolerance.abs();
        self.temporal
            .iter()
            .filter(|tf| tf.time.is_finite() && (tf.time - target_time).abs() <= tol)
            .min_by(|a, b| {
                (a.time - target_time)
                    .abs()
                    .total_cmp(&(b.time - target_time).abs())
            })
            .map(|tf| tf.frame)
    }
}

/// Immutable per-frame context provided to [`EffectPlugin::render`].
#[derive(Clone, Copy)]
pub struct RenderContext<'a> {
    /// Timeline frame/time coordinate.
    pub frame_time: f64,
    /// Host proxy render scale `(sx, sy)` where `(1.0, 1.0)` is full resolution.
    pub render_scale: [f64; 2],
    /// Output pixel bounds in canonical pixel space.
    pub bounds: RectI,
    /// Source region of definition in canonical coordinates.
    pub rod: RectD,
    /// Color transfer space of the host buffers.
    pub color_space: ColorSpace,
    /// Host premultiplication convention.
    pub premult: PreMultiplication,
    /// Active compute backend.
    pub backend: BackendKind,
    /// Cooperative cancellation token (`OfxAbort`).
    pub abort: &'a dyn AbortCheck,
}

impl core::fmt::Debug for RenderContext<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RenderContext")
            .field("frame_time", &self.frame_time)
            .field("render_scale", &self.render_scale)
            .field("bounds", &self.bounds)
            .field("rod", &self.rod)
            .field("color_space", &self.color_space)
            .field("premult", &self.premult)
            .field("backend", &self.backend)
            .finish_non_exhaustive()
    }
}

/// Pure-Rust, thread-safe, panic-free plugin contract implemented by every Bulldog effect.
pub trait EffectPlugin: Send + Sync {
    /// Returns the plugin's static descriptor and parameter specification.
    fn descriptor(&self) -> EffectDescriptor;

    /// Reports whether this plugin can run in the zero-input OpenFX `Generator` context
    /// (`OfxImageEffectContextGenerator`).
    ///
    /// Pure `EffectContext::Generator` plugins return `true` automatically; procedural `Filter`
    /// plugins (titles, gradients, particles, HUDs, flares) may also return `true` to appear in
    /// both *Video FX* and *Media Generators* tabs of compatible OpenFX hosts.
    fn supports_generator_context(&self) -> bool {
        self.descriptor().context == EffectContext::Generator
    }

    /// Declares optional or required auxiliary input clips for `General` multi-clip effects
    /// (bounded to [`MAX_AUX_CLIPS`]).
    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        Vec::new()
    }

    /// Reports whether this effect requests adjacent timeline frames via
    /// `OfxImageEffectActionGetFramesNeeded` (`OfxImageEffectPropTemporalClipAccess`).
    fn uses_temporal_access(&self) -> bool {
        false
    }

    /// Returns additional timeline frame coordinates needed on `Source` to render `frame_time`
    /// (bounded to [`MAX_TEMPORAL_FRAMES`]).
    fn frames_needed(&self, _params: &ParamSet, _frame_time: f64) -> Vec<f64> {
        Vec::new()
    }

    /// Notification callback invoked on `OfxActionInstanceChanged` (including [`ParamKind::PushButton`] clicks).
    fn on_param_changed(&self, _param_name: &str, _params: &ParamSet, _frame_time: f64) {}

    /// Declares interactive viewport handles and guide lines (`OfxInteractSuiteV1`) for direct
    /// manipulation inside the NLE monitor and `bulldog_studio`.
    ///
    /// By default, automatically exposes a draggable handle for every [`ParamKind::Point2D`]
    /// parameter declared in [`Self::descriptor`]. Spatial plugins (polygons, corner pins,
    /// wires, routes, flares) override this to add connecting lines, loops, and custom colors.
    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        OverlaySpec::from_descriptor_params(&self.descriptor().params)
    }

    /// Reports whether the effect is a no-op at `(params, frame_time)` and which input
    /// clip can be passed through untouched by the host (`OfxImageEffectActionIsIdentity`).
    fn is_identity(&self, _params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        None
    }

    /// Computes the output Region of Definition (RoD) from the primary input RoD.
    ///
    /// Effects that expand image bounds (blur, glow, drop shadow) override this method.
    fn region_of_definition(&self, src_rod: RectD, _params: &ParamSet, _frame_time: f64) -> RectD {
        src_rod
    }

    /// Computes the required source Region of Interest (RoI) for a requested output window.
    ///
    /// Effects with spatial kernels override this method so tiles avoid seam artifacts.
    fn regions_of_interest(
        &self,
        render_window: RectD,
        _params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        render_window
    }

    /// Renders the effect in straight linear `f32` RGBA into `output`.
    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        pool: &mut BufferPool,
    ) -> CoreResult<()>;
}
