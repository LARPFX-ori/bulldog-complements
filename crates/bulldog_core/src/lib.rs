//! Core DSP, pixel buffer, color management, determinism, and plugin traits
//! for **Bulldog Complements**.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod abort;
pub mod backend;
pub mod color;
pub mod determinism;
pub mod dsp;
pub mod error;
pub mod image;
pub mod interact;
pub mod math;
pub mod param;
pub mod plugin;
pub mod preset;
pub mod render;
pub mod studio;
pub mod update;

pub use abort::{AbortCheck, AtomicAbort, NeverAbort};
pub use backend::{BackendKind, ComputeBackend};
pub use color::{ColorSpace, PreMultiplication, Rgba32F};
pub use determinism::{DeterministicRng, frame_time_to_key, hash_2d, hash_2d_signed, hash_u64};
pub use error::{CoreError, CoreResult};
pub use image::{BufferPool, HostImageMut, HostImageRef, LinearFrame, PixelFormat};
pub use interact::{
    HandleBinding, HandleShape, OverlayDrawCmd, OverlayGuide, OverlayHandle, OverlayModifiers,
    OverlayMotionResult, OverlayParamUpdate, OverlaySegment, OverlaySession, OverlaySpec,
    canonical_to_norm, default_reset_updates_for_handle, format_handle_readout, guide_ring_points,
    norm_to_canonical, pixel_radius_to_uv, resolve_double_param, resolve_handle_position,
    resolve_point_param, subdivide_dashed_segment, unit_ring_points,
};
pub use math::{
    MAX_ALLOCATION_PIXELS, MAX_FRAME_DIMENSION, RectD, RectI, normalized_radius_to_pixels,
    safe_clamp_f32, safe_clamp_f64, safe_div_f32, safe_div_f64, safe_f32_to_i32, safe_f32_to_u8,
    safe_f32_to_u16, sanitize_f32, sanitize_f64,
};
pub use param::{
    MAX_PARAM_STRING_BYTES, ParamDescriptor, ParamKind, ParamSet, ParamValue, StringParamMode,
};
pub use plugin::{
    AuxClipDescriptor, AuxFrame, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    MAX_AUX_CLIPS, MAX_TEMPORAL_FRAMES, RenderContext, RenderInputs, TemporalFrame,
};
pub use preset::{EffectPreset, MAX_PRESET_BYTES, MAX_PRESET_PARAMS, PRESET_FORMAT_VERSION};
pub use render::{
    HostAuxImage, HostRenderInputs, HostTemporalImage, RenderOutcome, render_effect_safe,
    render_rows_parallel,
};
pub use studio::{
    MAX_STUDIO_FILE_BYTES, MAX_STUDIO_NODES, STUDIO_BIN_ENV, STUDIO_SESSION_VERSION,
    STUDIO_STACK_VERSION, StudioRenderSource, StudioSession, StudioStack, StudioStackNode,
    compose_split_comparison, discover_studio_binary, launch_studio_session,
};
pub use update::{
    CURRENT_PACKAGE_VERSION, DEFAULT_UPDATE_REPO, MAX_RELEASE_JSON_BYTES, ReleaseInfo, SemVer,
    UPDATE_TIMEOUT_SECS, UpdateStatus, check_default_updates, check_for_updates, compare_release,
    is_safe_github_release_url, open_release_url, parse_github_release_json,
    releases_latest_api_url, validate_repo_slug,
};
