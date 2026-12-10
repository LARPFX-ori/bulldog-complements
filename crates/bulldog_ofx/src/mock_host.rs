//! In-memory OpenFX 1.4 mock host for exercising real `extern "C"` `OfxPlugin`
//! entrypoints end-to-end inside `cargo test` without requiring an external NLE.

#![allow(unsafe_code)]

use core::ffi::{CStr, c_char, c_double, c_int, c_void};
use core::ptr;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::{Mutex, PoisonError};

/// Global lock serializing `run_mock_lifecycle` calls across parallel test threads.
///
/// Exported OpenFX plugins store their active host suite table in a process-wide
/// static `PluginSlot`, so concurrent mock lifecycles calling `setHost`/`Unload`
/// on the same plugin would otherwise race with each other.
static MOCK_HOST_LOCK: Mutex<()> = Mutex::new(());

use bulldog_core::{EffectContext, ParamValue, PixelFormat, PreMultiplication, RectD};

use crate::abi::{
    K_OFX_ACTION_CREATE_INSTANCE, K_OFX_ACTION_DESCRIBE, K_OFX_ACTION_DESTROY_INSTANCE,
    K_OFX_ACTION_INSTANCE_CHANGED, K_OFX_ACTION_LOAD, K_OFX_ACTION_UNLOAD, K_OFX_BIT_DEPTH_BYTE,
    K_OFX_BIT_DEPTH_FLOAT, K_OFX_BIT_DEPTH_SHORT, K_OFX_IMAGE_EFFECT_ACTION_DESCRIBE_IN_CONTEXT,
    K_OFX_IMAGE_EFFECT_ACTION_GET_FRAMES_NEEDED, K_OFX_IMAGE_EFFECT_ACTION_GET_ROD,
    K_OFX_IMAGE_EFFECT_ACTION_GET_ROI, K_OFX_IMAGE_EFFECT_ACTION_IS_IDENTITY,
    K_OFX_IMAGE_EFFECT_ACTION_RENDER, K_OFX_IMAGE_EFFECT_CONTEXT_FILTER,
    K_OFX_IMAGE_EFFECT_CONTEXT_GENERAL, K_OFX_IMAGE_EFFECT_CONTEXT_GENERATOR,
    K_OFX_IMAGE_EFFECT_CONTEXT_TRANSITION, K_OFX_IMAGE_EFFECT_PLUGIN_PROP_OVERLAY_INTERACT_V1,
    K_OFX_IMAGE_EFFECT_PROP_CONTEXT, K_OFX_IMAGE_EFFECT_PROP_FRAME_RANGE_SOURCE,
    K_OFX_IMAGE_EFFECT_PROP_PIXEL_DEPTH, K_OFX_IMAGE_EFFECT_PROP_PREMULTIPLICATION,
    K_OFX_IMAGE_EFFECT_PROP_REGION_OF_DEFINITION, K_OFX_IMAGE_EFFECT_PROP_REGION_OF_INTEREST,
    K_OFX_IMAGE_EFFECT_PROP_RENDER_SCALE, K_OFX_IMAGE_EFFECT_PROP_ROI_SOURCE,
    K_OFX_IMAGE_EFFECT_PROP_ROI_SOURCE_FROM, K_OFX_IMAGE_EFFECT_PROP_SUPPORTED_CONTEXTS,
    K_OFX_IMAGE_EFFECT_SUITE, K_OFX_IMAGE_OPAQUE, K_OFX_IMAGE_PREMULTIPLIED,
    K_OFX_IMAGE_PROP_BOUNDS, K_OFX_IMAGE_PROP_DATA, K_OFX_IMAGE_PROP_ROW_BYTES,
    K_OFX_IMAGE_UNPREMULTIPLIED, K_OFX_INTERACT_ACTION_DRAW, K_OFX_INTERACT_ACTION_KEY_DOWN,
    K_OFX_INTERACT_ACTION_KEY_UP, K_OFX_INTERACT_ACTION_LOSE_FOCUS, K_OFX_INTERACT_ACTION_PEN_DOWN,
    K_OFX_INTERACT_ACTION_PEN_MOTION, K_OFX_INTERACT_ACTION_PEN_UP,
    K_OFX_INTERACT_PROP_PEN_POSITION, K_OFX_INTERACT_PROP_PIXEL_SCALE,
    K_OFX_INTERACT_PROP_SLAVE_TO_PARAM, K_OFX_INTERACT_SUITE, K_OFX_PARAM_PROP_DEFAULT,
    K_OFX_PARAMETER_SUITE, K_OFX_PROP_EFFECT_INSTANCE, K_OFX_PROP_KEY_SYM, K_OFX_PROP_NAME,
    K_OFX_PROP_TIME, K_OFX_PROPERTY_SUITE, K_OFX_STAT_ERR_BAD_HANDLE, K_OFX_STAT_ERR_BAD_INDEX,
    K_OFX_STAT_ERR_UNKNOWN, K_OFX_STAT_FAILED, K_OFX_STAT_OK, OfxHost, OfxImageClipHandle,
    OfxImageEffectHandle, OfxImageEffectSuiteV1, OfxInteractHandle, OfxInteractSuiteV1,
    OfxParamHandle, OfxParamSetHandle, OfxParameterSuiteV1, OfxPlugin, OfxPropertySetHandle,
    OfxPropertySuiteV1, OfxRectD, OfxStatus, OfxTime,
};
use crate::dispatch::InteractEntryPoint;

#[derive(Default)]
struct MockPropertySet {
    ints: BTreeMap<(String, c_int), c_int>,
    doubles: BTreeMap<(String, c_int), c_double>,
    strings: BTreeMap<(String, c_int), CString>,
    ptrs: BTreeMap<(String, c_int), *mut c_void>,
}

struct MockParam {
    props: Box<MockPropertySet>,
}

struct MockClipImage {
    data: Vec<u8>,
    width: u32,
    height: u32,
    row_bytes: isize,
    base_offset: usize,
    format: PixelFormat,
    premult: PreMultiplication,
    origin: [i32; 2],
    props: Box<MockPropertySet>,
}

struct MockClip {
    props: Box<MockPropertySet>,
    image: Option<MockClipImage>,
    temporal_images: BTreeMap<i64, MockClipImage>,
    forbid_rod_query: bool,
    rod_queried_while_forbidden: bool,
}

struct MockEffectState {
    props: Box<MockPropertySet>,
    params: BTreeMap<String, Box<MockParam>>,
    clips: BTreeMap<String, Box<MockClip>>,
    aborted: bool,
    released_images: usize,
    edit_begin_count: usize,
    edit_end_count: usize,
}

struct MockInteractState {
    props: Box<MockPropertySet>,
    redraw_count: usize,
}

/// Result returned by [`run_mock_interact_drag`] and [`run_mock_interact_drag_with_keys`].
#[derive(Debug, Clone)]
pub struct MockInteractReport {
    pub has_overlay_interact: bool,
    pub slave_params: Vec<String>,
    pub describe_status: OfxStatus,
    pub create_status: OfxStatus,
    pub pen_down_status: OfxStatus,
    pub pen_motion_status: OfxStatus,
    pub pen_up_status: OfxStatus,
    pub draw_status: OfxStatus,
    pub destroy_status: OfxStatus,
    pub redraw_count: usize,
    pub edit_begin_count: usize,
    pub edit_end_count: usize,
    pub updated_point: Option<[f64; 2]>,
    pub updated_double: Option<f64>,
}

/// Exercises an exported plugin's OpenFX 1.4 `OfxInteractSuiteV1` overlay lifecycle:
/// `Describe` -> `CreateInstance` -> `PenDown(start)` -> `PenMotion(end)` -> `Draw` ->
/// `PenUp` -> `LoseFocus` -> `DestroyInstance`, returning the updated parameter value.
///
/// # Safety
/// `plugin_ptr` must be a valid pointer returned by `OfxGetPlugin`.
pub unsafe fn run_mock_interact_drag(
    plugin_ptr: *const OfxPlugin,
    context: EffectContext,
    frame_size: [u32; 2],
    start_canonical: [f64; 2],
    end_canonical: [f64; 2],
    target_param: &str,
) -> Option<MockInteractReport> {
    // SAFETY: Caller upholds `plugin_ptr` validity.
    unsafe {
        run_mock_interact_drag_with_keys(
            plugin_ptr,
            context,
            frame_size,
            start_canonical,
            end_canonical,
            target_param,
            &[],
            None,
        )
    }
}

/// Exercises an exported plugin's OpenFX 1.4 `OfxInteractSuiteV1` overlay lifecycle with optional
/// modifier keys held during the drag and an optional shortcut key pressed after release.
///
/// # Safety
/// `plugin_ptr` must be a valid pointer returned by `OfxGetPlugin`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn run_mock_interact_drag_with_keys(
    plugin_ptr: *const OfxPlugin,
    context: EffectContext,
    frame_size: [u32; 2],
    start_canonical: [f64; 2],
    end_canonical: [f64; 2],
    target_param: &str,
    hold_keys: &[c_int],
    press_key_after_drag: Option<c_int>,
) -> Option<MockInteractReport> {
    if plugin_ptr.is_null() {
        return None;
    }
    let _guard = MOCK_HOST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // SAFETY: Caller provides a valid static `OfxPlugin` pointer.
    let plugin = unsafe { *plugin_ptr };
    let set_host = plugin.set_host?;
    let main_entry = plugin.main_entry?;

    let mut host_props = Box::new(MockPropertySet::default());
    let mut ofx_host = OfxHost {
        host: core::ptr::from_mut(host_props.as_mut()).cast::<c_void>(),
        fetch_suite: Some(mock_fetch_suite),
    };
    // SAFETY: `ofx_host` stays pinned on stack throughout this call.
    unsafe { set_host(&mut ofx_host) };

    let mut state = Box::new(MockEffectState {
        props: Box::new(MockPropertySet::default()),
        params: BTreeMap::new(),
        clips: BTreeMap::new(),
        aborted: false,
        released_images: 0,
        edit_begin_count: 0,
        edit_end_count: 0,
    });
    let state_ptr = core::ptr::from_mut(state.as_mut()).cast::<c_void>();

    let call_main = |action: &str,
                     handle: *const c_void,
                     in_args: OfxPropertySetHandle,
                     out_args: OfxPropertySetHandle|
     -> OfxStatus {
        let Ok(c_action) = CString::new(action) else {
            return K_OFX_STAT_FAILED;
        };
        // SAFETY: Valid action string and host-owned handles.
        unsafe { main_entry(c_action.as_ptr(), handle, in_args, out_args) }
    };

    let _ = call_main(
        K_OFX_ACTION_LOAD,
        ptr::null(),
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let _ = call_main(
        K_OFX_ACTION_DESCRIBE,
        state_ptr,
        ptr::null_mut(),
        ptr::null_mut(),
    );

    let interact_key = K_OFX_IMAGE_EFFECT_PLUGIN_PROP_OVERLAY_INTERACT_V1
        .to_str()
        .unwrap_or("")
        .to_owned();
    let interact_ptr = state
        .props
        .ptrs
        .get(&(interact_key, 0))
        .copied()
        .unwrap_or(ptr::null_mut());

    let mut ctx_in = Box::new(MockPropertySet::default());
    let ctx_cstr = match context {
        EffectContext::Filter => K_OFX_IMAGE_EFFECT_CONTEXT_FILTER,
        EffectContext::Transition => K_OFX_IMAGE_EFFECT_CONTEXT_TRANSITION,
        EffectContext::Generator => K_OFX_IMAGE_EFFECT_CONTEXT_GENERATOR,
        EffectContext::General => K_OFX_IMAGE_EFFECT_CONTEXT_GENERAL,
    };
    ctx_in.strings.insert(
        (
            K_OFX_IMAGE_EFFECT_PROP_CONTEXT
                .to_str()
                .unwrap_or("")
                .to_owned(),
            0,
        ),
        ctx_cstr.to_owned(),
    );
    let _ = call_main(
        K_OFX_IMAGE_EFFECT_ACTION_DESCRIBE_IN_CONTEXT,
        state_ptr,
        core::ptr::from_mut(ctx_in.as_mut()).cast::<c_void>(),
        ptr::null_mut(),
    );
    let _ = call_main(
        K_OFX_ACTION_CREATE_INSTANCE,
        state_ptr,
        ptr::null_mut(),
        ptr::null_mut(),
    );

    // Attach source clip with requested canonical frame size so RoD resolves accurately.
    let w = frame_size[0].max(1);
    let h = frame_size[1].max(1);
    if let Some(src_clip) = state.clips.get_mut("Source") {
        let spec = MockImageSpec::tightly_packed(
            vec![0u8; (w as usize) * (h as usize) * 4],
            w,
            h,
            PixelFormat::Rgba8,
            PreMultiplication::UnPreMultiplied,
        );
        src_clip.image = Some(MockClipImage {
            data: spec.data,
            width: spec.width,
            height: spec.height,
            row_bytes: spec.row_bytes,
            base_offset: spec.base_offset,
            format: spec.format,
            premult: spec.premult,
            origin: spec.origin,
            props: Box::new(MockPropertySet::default()),
        });
    }

    if interact_ptr.is_null() {
        let _ = call_main(
            K_OFX_ACTION_DESTROY_INSTANCE,
            state_ptr,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let _ = call_main(
            K_OFX_ACTION_UNLOAD,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        return Some(MockInteractReport {
            has_overlay_interact: false,
            slave_params: Vec::new(),
            describe_status: K_OFX_STAT_OK,
            create_status: K_OFX_STAT_OK,
            pen_down_status: K_OFX_STAT_OK,
            pen_motion_status: K_OFX_STAT_OK,
            pen_up_status: K_OFX_STAT_OK,
            draw_status: K_OFX_STAT_OK,
            destroy_status: K_OFX_STAT_OK,
            redraw_count: 0,
            edit_begin_count: 0,
            edit_end_count: 0,
            updated_point: None,
            updated_double: None,
        });
    }

    // SAFETY: `interact_ptr` was written by `on_describe` from a valid `InteractEntryPoint`.
    let interact_entry: InteractEntryPoint =
        unsafe { core::mem::transmute::<*mut c_void, InteractEntryPoint>(interact_ptr) };

    let mut interact_state = Box::new(MockInteractState {
        props: Box::new(MockPropertySet::default()),
        redraw_count: 0,
    });
    interact_state.props.ptrs.insert(
        (
            K_OFX_PROP_EFFECT_INSTANCE.to_str().unwrap_or("").to_owned(),
            0,
        ),
        state_ptr,
    );
    let interact_handle = core::ptr::from_mut(interact_state.as_mut()).cast::<c_void>();

    let call_interact = |action: &str, in_args: OfxPropertySetHandle| -> OfxStatus {
        let Ok(c_action) = CString::new(action) else {
            return K_OFX_STAT_FAILED;
        };
        // SAFETY: Valid interact entrypoint, action string, and mock property handles.
        unsafe { interact_entry(c_action.as_ptr(), interact_handle, in_args, ptr::null_mut()) }
    };

    let describe_status = call_interact(K_OFX_ACTION_DESCRIBE, ptr::null_mut());
    let slave_key = K_OFX_INTERACT_PROP_SLAVE_TO_PARAM
        .to_str()
        .unwrap_or("")
        .to_owned();
    let mut slave_params = Vec::new();
    for idx in 0..64i32 {
        if let Some(s) = interact_state.props.strings.get(&(slave_key.clone(), idx)) {
            if let Ok(text) = s.to_str() {
                slave_params.push(text.to_owned());
            }
        }
    }

    let create_status = call_interact(K_OFX_ACTION_CREATE_INSTANCE, ptr::null_mut());

    let mk_pen_args = |pos: [f64; 2]| -> Box<MockPropertySet> {
        let mut args = Box::new(MockPropertySet::default());
        let pen_key = K_OFX_INTERACT_PROP_PEN_POSITION
            .to_str()
            .unwrap_or("")
            .to_owned();
        let scale_key = K_OFX_INTERACT_PROP_PIXEL_SCALE
            .to_str()
            .unwrap_or("")
            .to_owned();
        args.doubles.insert((pen_key.clone(), 0), pos[0]);
        args.doubles.insert((pen_key, 1), pos[1]);
        args.doubles.insert((scale_key.clone(), 0), 1.0);
        args.doubles.insert((scale_key, 1), 1.0);
        args.doubles
            .insert((K_OFX_PROP_TIME.to_str().unwrap_or("").to_owned(), 0), 0.0);
        args
    };

    let mk_key_args = |keysym: c_int| -> Box<MockPropertySet> {
        let mut args = Box::new(MockPropertySet::default());
        args.ints.insert(
            (K_OFX_PROP_KEY_SYM.to_str().unwrap_or("").to_owned(), 0),
            keysym,
        );
        args.doubles
            .insert((K_OFX_PROP_TIME.to_str().unwrap_or("").to_owned(), 0), 0.0);
        args
    };

    for &k in hold_keys {
        let mut k_args = mk_key_args(k);
        let _ = call_interact(
            K_OFX_INTERACT_ACTION_KEY_DOWN,
            core::ptr::from_mut(k_args.as_mut()).cast::<c_void>(),
        );
    }

    let mut down_args = mk_pen_args(start_canonical);
    let pen_down_status = call_interact(
        K_OFX_INTERACT_ACTION_PEN_DOWN,
        core::ptr::from_mut(down_args.as_mut()).cast::<c_void>(),
    );

    let mut move_args = mk_pen_args(end_canonical);
    let pen_motion_status = call_interact(
        K_OFX_INTERACT_ACTION_PEN_MOTION,
        core::ptr::from_mut(move_args.as_mut()).cast::<c_void>(),
    );

    let mut draw_args = mk_pen_args(end_canonical);
    let draw_status = call_interact(
        K_OFX_INTERACT_ACTION_DRAW,
        core::ptr::from_mut(draw_args.as_mut()).cast::<c_void>(),
    );

    let pen_up_status = call_interact(K_OFX_INTERACT_ACTION_PEN_UP, ptr::null_mut());

    for &k in hold_keys {
        let mut k_args = mk_key_args(k);
        let _ = call_interact(
            K_OFX_INTERACT_ACTION_KEY_UP,
            core::ptr::from_mut(k_args.as_mut()).cast::<c_void>(),
        );
    }

    if let Some(k) = press_key_after_drag {
        let mut k_args = mk_key_args(k);
        let _ = call_interact(
            K_OFX_INTERACT_ACTION_KEY_DOWN,
            core::ptr::from_mut(k_args.as_mut()).cast::<c_void>(),
        );
    }

    let _ = call_interact(K_OFX_INTERACT_ACTION_LOSE_FOCUS, ptr::null_mut());
    let destroy_status = call_interact(K_OFX_ACTION_DESTROY_INSTANCE, ptr::null_mut());

    let def_key = K_OFX_PARAM_PROP_DEFAULT.to_str().unwrap_or("").to_owned();
    let updated_point = state.params.get(target_param).and_then(|p| {
        let x = p.props.doubles.get(&(def_key.clone(), 0)).copied()?;
        let y = p.props.doubles.get(&(def_key.clone(), 1)).copied()?;
        Some([x, y])
    });
    let updated_double = state
        .params
        .get(target_param)
        .and_then(|p| p.props.doubles.get(&(def_key, 0)).copied());
    let redraw_count = interact_state.redraw_count;
    let edit_begin_count = state.edit_begin_count;
    let edit_end_count = state.edit_end_count;

    let _ = call_main(
        K_OFX_ACTION_DESTROY_INSTANCE,
        state_ptr,
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let _ = call_main(
        K_OFX_ACTION_UNLOAD,
        ptr::null(),
        ptr::null_mut(),
        ptr::null_mut(),
    );

    Some(MockInteractReport {
        has_overlay_interact: true,
        slave_params,
        describe_status,
        create_status,
        pen_down_status,
        pen_motion_status,
        pen_up_status,
        draw_status,
        destroy_status,
        redraw_count,
        edit_begin_count,
        edit_end_count,
        updated_point,
        updated_double,
    })
}

/// Configured clip image passed into [`run_mock_lifecycle`].
#[derive(Debug, Clone)]
pub struct MockImageSpec {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub row_bytes: isize,
    pub base_offset: usize,
    pub format: PixelFormat,
    pub premult: PreMultiplication,
    /// Bottom-left corner in canonical pixels (`kOfxImagePropBounds` x1, y1).
    pub origin: [i32; 2],
}

impl MockImageSpec {
    /// Creates a tightly packed top-down image buffer specification.
    #[must_use]
    pub fn tightly_packed(
        data: Vec<u8>,
        width: u32,
        height: u32,
        format: PixelFormat,
        premult: PreMultiplication,
    ) -> Self {
        let row_bytes = (width as isize) * (format.bytes_per_pixel() as isize);
        Self {
            data,
            width,
            height,
            row_bytes,
            base_offset: 0,
            format,
            premult,
            origin: [0, 0],
        }
    }
}

/// Request driving a full OpenFX C ABI lifecycle session against an exported [`OfxPlugin`].
#[derive(Debug, Clone)]
pub struct MockLifecycleRequest {
    pub context: EffectContext,
    pub time: f64,
    pub clips: BTreeMap<String, MockImageSpec>,
    pub param_overrides: BTreeMap<String, ParamValue>,
    pub aborted: bool,
}

/// Extra optional inputs for [`run_mock_lifecycle_with_options`].
#[derive(Debug, Clone, Default)]
pub struct MockLifecycleOptions {
    /// Additional per-frame images attached to `"Source"` keyed by rounded integer frame time.
    pub temporal_source: BTreeMap<i64, MockImageSpec>,
    /// Optional parameter name dispatched via `OfxActionInstanceChanged` before render.
    pub trigger_instance_changed: Option<String>,
}

/// Observed results of running the entire OpenFX C ABI lifecycle on an exported [`OfxPlugin`].
#[derive(Debug)]
pub struct MockLifecycleReport {
    pub load_status: OfxStatus,
    pub describe_status: OfxStatus,
    pub supported_contexts: Vec<String>,
    pub describe_in_context_status: OfxStatus,
    pub create_status: OfxStatus,
    pub instance_changed_status: Option<OfxStatus>,
    pub rod_status: OfxStatus,
    pub rod: RectD,
    pub roi_status: OfxStatus,
    pub roi: RectD,
    pub frames_needed_status: OfxStatus,
    pub frames_needed_range: Option<[f64; 2]>,
    pub is_identity_status: OfxStatus,
    pub is_identity_clip: Option<String>,
    pub render_status: OfxStatus,
    pub destroy_status: OfxStatus,
    pub unload_status: OfxStatus,
    pub output_bytes: Vec<u8>,
    pub released_images: usize,
    pub output_rod_queried_during_get_rod: bool,
}

/// Drives a raw exported `*const OfxPlugin` through the full OpenFX 1.4 C ABI lifecycle:
/// `setHost` -> `Load` -> `Describe` -> `DescribeInContext` -> `CreateInstance` ->
/// `GetRoD` -> `GetRoI` -> `GetFramesNeeded` -> `IsIdentity` -> `Render` ->
/// `DestroyInstance` -> `Unload`.
///
/// # Safety
/// `plugin_ptr` must be a valid pointer returned by `OfxGetPlugin`.
pub unsafe fn run_mock_lifecycle(
    plugin_ptr: *const OfxPlugin,
    request: MockLifecycleRequest,
) -> Option<MockLifecycleReport> {
    // SAFETY: Caller guarantees `plugin_ptr` is a valid static `OfxPlugin` pointer.
    unsafe { run_mock_lifecycle_with_options(plugin_ptr, request, MockLifecycleOptions::default()) }
}

/// Drives a raw exported `*const OfxPlugin` through the full OpenFX 1.4 C ABI lifecycle
/// with optional temporal frame banks and `OfxActionInstanceChanged` notification testing.
///
/// # Safety
/// `plugin_ptr` must be a valid pointer returned by `OfxGetPlugin`.
pub unsafe fn run_mock_lifecycle_with_options(
    plugin_ptr: *const OfxPlugin,
    request: MockLifecycleRequest,
    options: MockLifecycleOptions,
) -> Option<MockLifecycleReport> {
    if plugin_ptr.is_null() {
        return None;
    }
    let _lifecycle_guard = MOCK_HOST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // SAFETY: Caller provides a valid static `OfxPlugin` pointer from `OfxGetPlugin`.
    let plugin = unsafe { *plugin_ptr };
    let set_host = plugin.set_host?;
    let main_entry = plugin.main_entry?;

    let mut host_props = Box::new(MockPropertySet::default());
    let mut ofx_host = OfxHost {
        host: core::ptr::from_mut(host_props.as_mut()).cast::<c_void>(),
        fetch_suite: Some(mock_fetch_suite),
    };
    // SAFETY: `ofx_host` stays pinned on stack throughout this lifecycle call.
    unsafe { set_host(&mut ofx_host) };

    let mut state = Box::new(MockEffectState {
        props: Box::new(MockPropertySet::default()),
        params: BTreeMap::new(),
        clips: BTreeMap::new(),
        aborted: request.aborted,
        released_images: 0,
        edit_begin_count: 0,
        edit_end_count: 0,
    });
    let state_ptr = core::ptr::from_mut(state.as_mut()).cast::<c_void>();

    let call = |action: &str,
                handle: *const c_void,
                in_args: OfxPropertySetHandle,
                out_args: OfxPropertySetHandle|
     -> OfxStatus {
        let Ok(c_action) = CString::new(action) else {
            return K_OFX_STAT_FAILED;
        };
        // SAFETY: Valid NUL-terminated action string and host-owned property sets.
        unsafe { main_entry(c_action.as_ptr(), handle, in_args, out_args) }
    };

    let load_status = call(
        K_OFX_ACTION_LOAD,
        ptr::null(),
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let describe_status = call(
        K_OFX_ACTION_DESCRIBE,
        state_ptr,
        ptr::null_mut(),
        ptr::null_mut(),
    );

    let ctx_list_key = K_OFX_IMAGE_EFFECT_PROP_SUPPORTED_CONTEXTS
        .to_str()
        .unwrap_or("")
        .to_owned();
    let mut supported_contexts = Vec::new();
    for idx in 0..8i32 {
        if let Some(s) = state.props.strings.get(&(ctx_list_key.clone(), idx))
            && let Ok(text) = s.to_str()
        {
            supported_contexts.push(text.to_owned());
        }
    }

    let mut ctx_in = Box::new(MockPropertySet::default());
    let ctx_cstr = match request.context {
        EffectContext::Filter => K_OFX_IMAGE_EFFECT_CONTEXT_FILTER,
        EffectContext::Transition => K_OFX_IMAGE_EFFECT_CONTEXT_TRANSITION,
        EffectContext::Generator => K_OFX_IMAGE_EFFECT_CONTEXT_GENERATOR,
        EffectContext::General => K_OFX_IMAGE_EFFECT_CONTEXT_GENERAL,
    };
    let ctx_prop_key = K_OFX_IMAGE_EFFECT_PROP_CONTEXT
        .to_str()
        .unwrap_or("")
        .to_owned();
    ctx_in
        .strings
        .insert((ctx_prop_key.clone(), 0), ctx_cstr.to_owned());
    state
        .props
        .strings
        .insert((ctx_prop_key, 0), ctx_cstr.to_owned());
    let describe_in_context_status = call(
        K_OFX_IMAGE_EFFECT_ACTION_DESCRIBE_IN_CONTEXT,
        state_ptr,
        core::ptr::from_mut(ctx_in.as_mut()).cast::<c_void>(),
        ptr::null_mut(),
    );

    // Populate clip images and parameter overrides.
    for (name, spec) in request.clips {
        let mut img_props = Box::new(MockPropertySet::default());
        img_props.ptrs.insert(("__state".to_owned(), 0), state_ptr);
        let clip_entry = state.clips.entry(name).or_insert_with(|| {
            Box::new(MockClip {
                props: Box::new(MockPropertySet::default()),
                image: None,
                temporal_images: BTreeMap::new(),
                forbid_rod_query: false,
                rod_queried_while_forbidden: false,
            })
        });
        clip_entry.image = Some(MockClipImage {
            data: spec.data,
            width: spec.width,
            height: spec.height,
            row_bytes: spec.row_bytes,
            base_offset: spec.base_offset,
            format: spec.format,
            premult: spec.premult,
            origin: spec.origin,
            props: img_props,
        });
    }

    if !options.temporal_source.is_empty() {
        let src_entry = state.clips.entry("Source".to_owned()).or_insert_with(|| {
            Box::new(MockClip {
                props: Box::new(MockPropertySet::default()),
                image: None,
                temporal_images: BTreeMap::new(),
                forbid_rod_query: false,
                rod_queried_while_forbidden: false,
            })
        });
        for (frame_key, spec) in options.temporal_source {
            let mut img_props = Box::new(MockPropertySet::default());
            img_props.ptrs.insert(("__state".to_owned(), 0), state_ptr);
            src_entry.temporal_images.insert(
                frame_key,
                MockClipImage {
                    data: spec.data,
                    width: spec.width,
                    height: spec.height,
                    row_bytes: spec.row_bytes,
                    base_offset: spec.base_offset,
                    format: spec.format,
                    premult: spec.premult,
                    origin: spec.origin,
                    props: img_props,
                },
            );
        }
    }

    let def_key = K_OFX_PARAM_PROP_DEFAULT.to_str().unwrap_or("").to_owned();
    for (p_name, p_val) in request.param_overrides {
        if let Some(param) = state.params.get_mut(&p_name) {
            match p_val {
                ParamValue::Double(v) => {
                    param.props.doubles.insert((def_key.clone(), 0), v);
                }
                ParamValue::Int(v) => {
                    param.props.ints.insert((def_key.clone(), 0), v);
                }
                ParamValue::Bool(v) => {
                    param
                        .props
                        .ints
                        .insert((def_key.clone(), 0), c_int::from(v));
                }
                ParamValue::Choice(v) => {
                    param.props.ints.insert((def_key.clone(), 0), v as c_int);
                }
                ParamValue::Rgba([r, g, b, a]) => {
                    param.props.doubles.insert((def_key.clone(), 0), r);
                    param.props.doubles.insert((def_key.clone(), 1), g);
                    param.props.doubles.insert((def_key.clone(), 2), b);
                    param.props.doubles.insert((def_key.clone(), 3), a);
                }
                ParamValue::Point2D([x, y]) => {
                    param.props.doubles.insert((def_key.clone(), 0), x);
                    param.props.doubles.insert((def_key.clone(), 1), y);
                }
                ParamValue::String(s) => {
                    if let Ok(cs) = CString::new(s) {
                        param.props.strings.insert((def_key.clone(), 0), cs);
                    }
                }
                ParamValue::Button => {}
            }
        }
    }

    let create_status = call(
        K_OFX_ACTION_CREATE_INSTANCE,
        state_ptr,
        ptr::null_mut(),
        ptr::null_mut(),
    );

    let time_key = K_OFX_PROP_TIME.to_str().unwrap_or("").to_owned();
    let name_key = K_OFX_PROP_NAME.to_str().unwrap_or("").to_owned();

    let instance_changed_status = options.trigger_instance_changed.map(|param_name| {
        let mut ch_in = Box::new(MockPropertySet::default());
        ch_in.doubles.insert((time_key.clone(), 0), request.time);
        if let Ok(cs) = CString::new(param_name) {
            ch_in.strings.insert((name_key.clone(), 0), cs);
        }
        call(
            K_OFX_ACTION_INSTANCE_CHANGED,
            state_ptr,
            core::ptr::from_mut(ch_in.as_mut()).cast::<c_void>(),
            ptr::null_mut(),
        )
    });

    let mut time_in = Box::new(MockPropertySet::default());
    time_in.doubles.insert((time_key.clone(), 0), request.time);

    // GetRegionOfDefinition — forbid querying the Output clip's own RoD inside GetRoD,
    // which causes infinite mutual recursion (stack overflow) in real hosts like Natron.
    if let Some(out_clip) = state.clips.get_mut("Output") {
        out_clip.forbid_rod_query = true;
    }
    let mut rod_out = Box::new(MockPropertySet::default());
    let rod_status = call(
        K_OFX_IMAGE_EFFECT_ACTION_GET_ROD,
        state_ptr,
        core::ptr::from_mut(time_in.as_mut()).cast::<c_void>(),
        core::ptr::from_mut(rod_out.as_mut()).cast::<c_void>(),
    );
    let output_rod_queried_during_get_rod = if let Some(out_clip) = state.clips.get_mut("Output") {
        out_clip.forbid_rod_query = false;
        out_clip.rod_queried_while_forbidden
    } else {
        false
    };
    let rod_key = K_OFX_IMAGE_EFFECT_PROP_REGION_OF_DEFINITION
        .to_str()
        .unwrap_or("")
        .to_owned();
    let rod = RectD::new(
        rod_out
            .doubles
            .get(&(rod_key.clone(), 0))
            .copied()
            .unwrap_or(0.0),
        rod_out
            .doubles
            .get(&(rod_key.clone(), 1))
            .copied()
            .unwrap_or(0.0),
        rod_out
            .doubles
            .get(&(rod_key.clone(), 2))
            .copied()
            .unwrap_or(0.0),
        rod_out.doubles.get(&(rod_key, 3)).copied().unwrap_or(0.0),
    );

    // GetRegionsOfInterest
    let mut roi_in = Box::new(MockPropertySet::default());
    roi_in.doubles.insert((time_key.clone(), 0), request.time);
    let roi_in_key = K_OFX_IMAGE_EFFECT_PROP_REGION_OF_INTEREST
        .to_str()
        .unwrap_or("")
        .to_owned();
    roi_in.doubles.insert((roi_in_key.clone(), 0), 0.0);
    roi_in.doubles.insert((roi_in_key.clone(), 1), 0.0);
    roi_in.doubles.insert((roi_in_key.clone(), 2), 64.0);
    roi_in.doubles.insert((roi_in_key, 3), 64.0);
    let mut roi_out = Box::new(MockPropertySet::default());
    let roi_status = call(
        K_OFX_IMAGE_EFFECT_ACTION_GET_ROI,
        state_ptr,
        core::ptr::from_mut(roi_in.as_mut()).cast::<c_void>(),
        core::ptr::from_mut(roi_out.as_mut()).cast::<c_void>(),
    );
    let roi_out_key = if request.context == EffectContext::Transition {
        K_OFX_IMAGE_EFFECT_PROP_ROI_SOURCE_FROM
    } else {
        K_OFX_IMAGE_EFFECT_PROP_ROI_SOURCE
    }
    .to_str()
    .unwrap_or("")
    .to_owned();
    let roi = RectD::new(
        roi_out
            .doubles
            .get(&(roi_out_key.clone(), 0))
            .copied()
            .unwrap_or(0.0),
        roi_out
            .doubles
            .get(&(roi_out_key.clone(), 1))
            .copied()
            .unwrap_or(0.0),
        roi_out
            .doubles
            .get(&(roi_out_key.clone(), 2))
            .copied()
            .unwrap_or(0.0),
        roi_out
            .doubles
            .get(&(roi_out_key, 3))
            .copied()
            .unwrap_or(0.0),
    );

    // GetFramesNeeded
    let mut fn_out = Box::new(MockPropertySet::default());
    let frames_needed_status = call(
        K_OFX_IMAGE_EFFECT_ACTION_GET_FRAMES_NEEDED,
        state_ptr,
        core::ptr::from_mut(time_in.as_mut()).cast::<c_void>(),
        core::ptr::from_mut(fn_out.as_mut()).cast::<c_void>(),
    );
    let fn_key = K_OFX_IMAGE_EFFECT_PROP_FRAME_RANGE_SOURCE
        .to_str()
        .unwrap_or("")
        .to_owned();
    let frames_needed_range = if frames_needed_status == K_OFX_STAT_OK {
        match (
            fn_out.doubles.get(&(fn_key.clone(), 0)).copied(),
            fn_out.doubles.get(&(fn_key, 1)).copied(),
        ) {
            (Some(lo), Some(hi)) => Some([lo, hi]),
            _ => None,
        }
    } else {
        None
    };

    // IsIdentity
    let mut id_out = Box::new(MockPropertySet::default());
    let is_identity_status = call(
        K_OFX_IMAGE_EFFECT_ACTION_IS_IDENTITY,
        state_ptr,
        core::ptr::from_mut(time_in.as_mut()).cast::<c_void>(),
        core::ptr::from_mut(id_out.as_mut()).cast::<c_void>(),
    );
    let is_identity_clip = if is_identity_status == K_OFX_STAT_OK {
        id_out
            .strings
            .get(&(name_key, 0))
            .and_then(|s| s.to_str().ok())
            .map(str::to_owned)
    } else {
        None
    };

    // Render
    let mut render_in = Box::new(MockPropertySet::default());
    render_in.doubles.insert((time_key, 0), request.time);
    let rs_key = K_OFX_IMAGE_EFFECT_PROP_RENDER_SCALE
        .to_str()
        .unwrap_or("")
        .to_owned();
    render_in.doubles.insert((rs_key.clone(), 0), 1.0);
    render_in.doubles.insert((rs_key, 1), 1.0);
    let render_status = call(
        K_OFX_IMAGE_EFFECT_ACTION_RENDER,
        state_ptr,
        core::ptr::from_mut(render_in.as_mut()).cast::<c_void>(),
        ptr::null_mut(),
    );

    let destroy_status = call(
        K_OFX_ACTION_DESTROY_INSTANCE,
        state_ptr,
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let unload_status = call(
        K_OFX_ACTION_UNLOAD,
        ptr::null(),
        ptr::null_mut(),
        ptr::null_mut(),
    );

    let output_bytes = state
        .clips
        .get("Output")
        .and_then(|c| c.image.as_ref())
        .map(|img| img.data.clone())
        .unwrap_or_default();

    Some(MockLifecycleReport {
        load_status,
        describe_status,
        supported_contexts,
        describe_in_context_status,
        create_status,
        instance_changed_status,
        rod_status,
        rod,
        roi_status,
        roi,
        frames_needed_status,
        frames_needed_range,
        is_identity_status,
        is_identity_clip,
        render_status,
        destroy_status,
        unload_status,
        output_bytes,
        released_images: state.released_images,
        output_rod_queried_during_get_rod,
    })
}

static PROP_SUITE: OfxPropertySuiteV1 = OfxPropertySuiteV1 {
    prop_set_pointer: Some(mock_prop_set_pointer),
    prop_set_string: Some(mock_prop_set_string),
    prop_set_double: Some(mock_prop_set_double),
    prop_set_int: Some(mock_prop_set_int),
    prop_set_pointer_n: None,
    prop_set_string_n: None,
    prop_set_double_n: None,
    prop_set_int_n: None,
    prop_get_pointer: Some(mock_prop_get_pointer),
    prop_get_string: Some(mock_prop_get_string),
    prop_get_double: Some(mock_prop_get_double),
    prop_get_int: Some(mock_prop_get_int),
    prop_get_pointer_n: None,
    prop_get_string_n: None,
    prop_get_double_n: None,
    prop_get_int_n: None,
    prop_reset: None,
    prop_get_dimension: None,
};

static IMAGE_EFFECT_SUITE: OfxImageEffectSuiteV1 = OfxImageEffectSuiteV1 {
    get_property_set: Some(mock_ie_get_property_set),
    get_param_set: Some(mock_ie_get_param_set),
    clip_define: Some(mock_ie_clip_define),
    clip_get_handle: Some(mock_ie_clip_get_handle),
    clip_get_property_set: Some(mock_ie_clip_get_property_set),
    clip_get_image: Some(mock_ie_clip_get_image),
    clip_release_image: Some(mock_ie_clip_release_image),
    clip_get_region_of_definition: Some(mock_ie_clip_get_rod),
    abort: Some(mock_ie_abort),
    image_memory_alloc: None,
    image_memory_free: None,
    image_memory_lock: None,
    image_memory_unlock: None,
};

static PARAM_SUITE: OfxParameterSuiteV1 = OfxParameterSuiteV1 {
    param_define: Some(mock_param_define),
    param_get_handle: Some(mock_param_get_handle),
    param_set_get_property_set: None,
    param_get_property_set: Some(mock_param_get_property_set),
    param_get_value: None,
    // Intentionally `None` in pure-Rust mock host so `dispatch` reads active test values
    // from `OfxParamPropDefault` without non-portable variadic trampolines.
    param_get_value_at_time: None,
    param_get_derivative: None,
    param_get_integral: None,
    param_set_value: None,
    param_set_value_at_time: None,
    param_get_num_keys: None,
    param_get_key_time: None,
    param_get_key_index: None,
    param_delete_key: None,
    param_delete_all_keys: None,
    param_copy: None,
    param_edit_begin: Some(mock_param_edit_begin),
    param_edit_end: Some(mock_param_edit_end),
};

static INTERACT_SUITE: OfxInteractSuiteV1 = OfxInteractSuiteV1 {
    interact_swap_buffers: Some(mock_interact_swap_buffers),
    interact_redraw: Some(mock_interact_redraw),
    interact_get_property_set: Some(mock_interact_get_property_set),
};

unsafe extern "C" fn mock_interact_swap_buffers(_interact: OfxInteractHandle) -> OfxStatus {
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_interact_redraw(interact: OfxInteractHandle) -> OfxStatus {
    if interact.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `interact` points to a valid `MockInteractState`.
    let state = unsafe { &mut *interact.cast::<MockInteractState>() };
    state.redraw_count = state.redraw_count.saturating_add(1);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_interact_get_property_set(
    interact: OfxInteractHandle,
    property: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if interact.is_null() || property.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `interact` points to a valid `MockInteractState` and `property` is writable.
    let state = unsafe { &mut *interact.cast::<MockInteractState>() };
    unsafe {
        *property = core::ptr::from_mut(state.props.as_mut()).cast::<c_void>();
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_fetch_suite(
    _host: OfxPropertySetHandle,
    suite_name: *const c_char,
    version: c_int,
) -> *const c_void {
    if suite_name.is_null() || version != 1 {
        return ptr::null();
    }
    // SAFETY: Caller passes NUL-terminated suite name.
    let Ok(name) = unsafe { CStr::from_ptr(suite_name) }.to_str() else {
        return ptr::null();
    };
    if name == K_OFX_PROPERTY_SUITE.to_str().unwrap_or("") {
        core::ptr::from_ref(&PROP_SUITE).cast::<c_void>()
    } else if name == K_OFX_IMAGE_EFFECT_SUITE.to_str().unwrap_or("") {
        core::ptr::from_ref(&IMAGE_EFFECT_SUITE).cast::<c_void>()
    } else if name == K_OFX_PARAMETER_SUITE.to_str().unwrap_or("") {
        core::ptr::from_ref(&PARAM_SUITE).cast::<c_void>()
    } else if name == K_OFX_INTERACT_SUITE.to_str().unwrap_or("") {
        core::ptr::from_ref(&INTERACT_SUITE).cast::<c_void>()
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn mock_prop_set_pointer(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: *mut c_void,
) -> OfxStatus {
    if props.is_null() || key.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet`.
    let ps = unsafe { &mut *props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    ps.ptrs.insert((k.to_owned(), index), val);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_prop_set_string(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: *const c_char,
) -> OfxStatus {
    if props.is_null() || key.is_null() || val.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet`; `key` and `val` are NUL-terminated.
    let ps = unsafe { &mut *props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    let v = unsafe { CStr::from_ptr(val) }.to_owned();
    ps.strings.insert((k.to_owned(), index), v);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_prop_set_double(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: c_double,
) -> OfxStatus {
    if props.is_null() || key.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet`.
    let ps = unsafe { &mut *props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    ps.doubles.insert((k.to_owned(), index), val);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_prop_set_int(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: c_int,
) -> OfxStatus {
    if props.is_null() || key.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet`.
    let ps = unsafe { &mut *props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    ps.ints.insert((k.to_owned(), index), val);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_prop_get_pointer(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: *mut *mut c_void,
) -> OfxStatus {
    if props.is_null() || key.is_null() || val.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet` and `val` is writable.
    let ps = unsafe { &*props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    match ps.ptrs.get(&(k.to_owned(), index)) {
        Some(&p) => {
            unsafe { *val = p };
            K_OFX_STAT_OK
        }
        None => K_OFX_STAT_ERR_BAD_INDEX,
    }
}

unsafe extern "C" fn mock_prop_get_string(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: *mut *const c_char,
) -> OfxStatus {
    if props.is_null() || key.is_null() || val.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet` and `val` is writable.
    let ps = unsafe { &*props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    match ps.strings.get(&(k.to_owned(), index)) {
        Some(s) => {
            unsafe { *val = s.as_ptr() };
            K_OFX_STAT_OK
        }
        None => K_OFX_STAT_ERR_BAD_INDEX,
    }
}

unsafe extern "C" fn mock_prop_get_double(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: *mut c_double,
) -> OfxStatus {
    if props.is_null() || key.is_null() || val.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet` and `val` is writable.
    let ps = unsafe { &*props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    match ps.doubles.get(&(k.to_owned(), index)) {
        Some(&d) => {
            unsafe { *val = d };
            K_OFX_STAT_OK
        }
        None => K_OFX_STAT_ERR_BAD_INDEX,
    }
}

unsafe extern "C" fn mock_prop_get_int(
    props: OfxPropertySetHandle,
    key: *const c_char,
    index: c_int,
    val: *mut c_int,
) -> OfxStatus {
    if props.is_null() || key.is_null() || val.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `props` points to `MockPropertySet` and `val` is writable.
    let ps = unsafe { &*props.cast::<MockPropertySet>() };
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    match ps.ints.get(&(k.to_owned(), index)) {
        Some(&i) => {
            unsafe { *val = i };
            K_OFX_STAT_OK
        }
        None => K_OFX_STAT_ERR_BAD_INDEX,
    }
}

unsafe extern "C" fn mock_ie_get_property_set(
    effect: OfxImageEffectHandle,
    prop_handle: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if effect.is_null() || prop_handle.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `effect` points to `MockEffectState`.
    let state = unsafe { &mut *effect.cast::<MockEffectState>() };
    unsafe {
        *prop_handle = core::ptr::from_mut(state.props.as_mut()).cast::<c_void>();
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_get_param_set(
    effect: OfxImageEffectHandle,
    param_set: *mut OfxParamSetHandle,
) -> OfxStatus {
    if effect.is_null() || param_set.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: Mock host uses `effect` handle directly as its parameter set handle.
    unsafe { *param_set = effect };
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_clip_define(
    effect: OfxImageEffectHandle,
    name: *const c_char,
    property_set: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if effect.is_null() || name.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `effect` points to `MockEffectState`; `name` is NUL-terminated.
    let state = unsafe { &mut *effect.cast::<MockEffectState>() };
    let Ok(clip_name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    let entry = state.clips.entry(clip_name.to_owned()).or_insert_with(|| {
        Box::new(MockClip {
            props: Box::new(MockPropertySet::default()),
            image: None,
            temporal_images: BTreeMap::new(),
            forbid_rod_query: false,
            rod_queried_while_forbidden: false,
        })
    });
    if !property_set.is_null() {
        unsafe {
            *property_set = core::ptr::from_mut(entry.props.as_mut()).cast::<c_void>();
        }
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_clip_get_handle(
    effect: OfxImageEffectHandle,
    name: *const c_char,
    clip: *mut OfxImageClipHandle,
    property_set: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if effect.is_null() || name.is_null() || clip.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `effect` points to `MockEffectState`.
    let state = unsafe { &mut *effect.cast::<MockEffectState>() };
    let Ok(clip_name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    let Some(entry) = state.clips.get_mut(clip_name) else {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    };
    unsafe {
        *clip = core::ptr::from_mut(entry.as_mut()).cast::<c_void>();
        if !property_set.is_null() {
            *property_set = core::ptr::from_mut(entry.props.as_mut()).cast::<c_void>();
        }
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_clip_get_property_set(
    clip: OfxImageClipHandle,
    prop_handle: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if clip.is_null() || prop_handle.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `clip` points to `MockClip`.
    let c = unsafe { &mut *clip.cast::<MockClip>() };
    unsafe {
        *prop_handle = core::ptr::from_mut(c.props.as_mut()).cast::<c_void>();
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_clip_get_image(
    clip: OfxImageClipHandle,
    time: OfxTime,
    _region: *const OfxRectD,
    image_handle: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if clip.is_null() || image_handle.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `clip` points to `MockClip`.
    let c = unsafe { &mut *clip.cast::<MockClip>() };
    let frame_key = time.round() as i64;
    let img_opt = if c.temporal_images.contains_key(&frame_key) {
        c.temporal_images.get_mut(&frame_key)
    } else {
        c.image.as_mut()
    };
    let Some(img) = img_opt else {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    };
    let data_ptr = if img.data.is_empty() || img.base_offset > img.data.len() {
        ptr::null_mut()
    } else {
        // SAFETY: Checked `img.base_offset <= img.data.len()` above.
        unsafe { img.data.as_mut_ptr().add(img.base_offset) }.cast::<c_void>()
    };
    img.props.ptrs.insert(
        (K_OFX_IMAGE_PROP_DATA.to_str().unwrap_or("").to_owned(), 0),
        data_ptr,
    );
    let bounds_key = K_OFX_IMAGE_PROP_BOUNDS.to_str().unwrap_or("").to_owned();
    let [x1, y1] = img.origin;
    img.props.ints.insert((bounds_key.clone(), 0), x1);
    img.props.ints.insert((bounds_key.clone(), 1), y1);
    img.props.ints.insert(
        (bounds_key.clone(), 2),
        x1.saturating_add(img.width as c_int),
    );
    img.props
        .ints
        .insert((bounds_key, 3), y1.saturating_add(img.height as c_int));
    img.props.ints.insert(
        (
            K_OFX_IMAGE_PROP_ROW_BYTES.to_str().unwrap_or("").to_owned(),
            0,
        ),
        img.row_bytes as c_int,
    );
    let depth = match img.format {
        PixelFormat::Rgba8 => K_OFX_BIT_DEPTH_BYTE,
        PixelFormat::Rgba16 => K_OFX_BIT_DEPTH_SHORT,
        PixelFormat::Rgba32F => K_OFX_BIT_DEPTH_FLOAT,
    };
    img.props.strings.insert(
        (
            K_OFX_IMAGE_EFFECT_PROP_PIXEL_DEPTH
                .to_str()
                .unwrap_or("")
                .to_owned(),
            0,
        ),
        depth.to_owned(),
    );
    let pm = match img.premult {
        PreMultiplication::Opaque => K_OFX_IMAGE_OPAQUE,
        PreMultiplication::PreMultiplied => K_OFX_IMAGE_PREMULTIPLIED,
        PreMultiplication::UnPreMultiplied => K_OFX_IMAGE_UNPREMULTIPLIED,
    };
    img.props.strings.insert(
        (
            K_OFX_IMAGE_EFFECT_PROP_PREMULTIPLICATION
                .to_str()
                .unwrap_or("")
                .to_owned(),
            0,
        ),
        pm.to_owned(),
    );
    unsafe {
        *image_handle = core::ptr::from_mut(img.props.as_mut()).cast::<c_void>();
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_clip_release_image(image_handle: OfxPropertySetHandle) -> OfxStatus {
    if image_handle.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `image_handle` points to a `MockPropertySet` storing back-pointer `"__state"`.
    let ps = unsafe { &*image_handle.cast::<MockPropertySet>() };
    if let Some(&state_ptr) = ps.ptrs.get(&("__state".to_owned(), 0))
        && !state_ptr.is_null()
    {
        let state = unsafe { &mut *state_ptr.cast::<MockEffectState>() };
        state.released_images = state.released_images.saturating_add(1);
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_clip_get_rod(
    clip: OfxImageClipHandle,
    _time: OfxTime,
    bounds: *mut OfxRectD,
) -> OfxStatus {
    if clip.is_null() || bounds.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `clip` points to `MockClip`.
    let c = unsafe { &mut *clip.cast::<MockClip>() };
    if c.forbid_rod_query {
        c.rod_queried_while_forbidden = true;
        return K_OFX_STAT_FAILED;
    }
    let (w, h) = match &c.image {
        Some(img) => (f64::from(img.width), f64::from(img.height)),
        None => (0.0, 0.0),
    };
    unsafe {
        *bounds = OfxRectD {
            x1: 0.0,
            y1: 0.0,
            x2: w,
            y2: h,
        };
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_ie_abort(effect: OfxImageEffectHandle) -> c_int {
    if effect.is_null() {
        return 0;
    }
    // SAFETY: `effect` points to `MockEffectState`.
    let state = unsafe { &*effect.cast::<MockEffectState>() };
    c_int::from(state.aborted)
}

unsafe extern "C" fn mock_param_define(
    param_set: OfxParamSetHandle,
    _param_type: *const c_char,
    name: *const c_char,
    property_set: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if param_set.is_null() || name.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `param_set` points to `MockEffectState`.
    let state = unsafe { &mut *param_set.cast::<MockEffectState>() };
    let Ok(p_name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    let entry = state.params.entry(p_name.to_owned()).or_insert_with(|| {
        Box::new(MockParam {
            props: Box::new(MockPropertySet::default()),
        })
    });
    if !property_set.is_null() {
        unsafe {
            *property_set = core::ptr::from_mut(entry.props.as_mut()).cast::<c_void>();
        }
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_param_get_handle(
    param_set: OfxParamSetHandle,
    name: *const c_char,
    param: *mut OfxParamHandle,
    property_set: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if param_set.is_null() || name.is_null() || param.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `param_set` points to `MockEffectState`.
    let state = unsafe { &mut *param_set.cast::<MockEffectState>() };
    let Ok(p_name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return K_OFX_STAT_ERR_UNKNOWN;
    };
    let Some(entry) = state.params.get_mut(p_name) else {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    };
    unsafe {
        *param = core::ptr::from_mut(entry.as_mut()).cast::<c_void>();
        if !property_set.is_null() {
            *property_set = core::ptr::from_mut(entry.props.as_mut()).cast::<c_void>();
        }
    }
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_param_edit_begin(
    param_set: OfxParamSetHandle,
    _name: *const c_char,
) -> OfxStatus {
    if param_set.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `param_set` points to `MockEffectState`.
    let state = unsafe { &mut *param_set.cast::<MockEffectState>() };
    state.edit_begin_count = state.edit_begin_count.saturating_add(1);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_param_edit_end(param_set: OfxParamSetHandle) -> OfxStatus {
    if param_set.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `param_set` points to `MockEffectState`.
    let state = unsafe { &mut *param_set.cast::<MockEffectState>() };
    state.edit_end_count = state.edit_end_count.saturating_add(1);
    K_OFX_STAT_OK
}

unsafe extern "C" fn mock_param_get_property_set(
    param: OfxParamHandle,
    prop_handle: *mut OfxPropertySetHandle,
) -> OfxStatus {
    if param.is_null() || prop_handle.is_null() {
        return K_OFX_STAT_ERR_BAD_HANDLE;
    }
    // SAFETY: `param` points to `MockParam`.
    let p = unsafe { &mut *param.cast::<MockParam>() };
    unsafe {
        *prop_handle = core::ptr::from_mut(p.props.as_mut()).cast::<c_void>();
    }
    K_OFX_STAT_OK
}

#[cfg(test)]
#[allow(unreachable_pub)]
mod tests {
    use super::*;
    use bulldog_core::{
        BufferPool, CoreResult, EffectDescriptor, EffectPlugin, LinearFrame, ParamSet,
        RenderContext, RenderInputs,
    };

    #[derive(Debug, Default)]
    struct PassthroughTestPlugin;

    impl EffectPlugin for PassthroughTestPlugin {
        fn descriptor(&self) -> EffectDescriptor {
            EffectDescriptor {
                identifier: "br.com.bulldog.complements.test.passthrough".to_owned(),
                label: "Test Passthrough".to_owned(),
                grouping: "Bulldog Test".to_owned(),
                description: "Synthetic plugin for mock host concurrency testing".to_owned(),
                version_major: 1,
                version_minor: 0,
                context: EffectContext::Filter,
                params: Vec::new(),
            }
        }

        fn render(
            &self,
            inputs: &RenderInputs<'_>,
            output: &mut LinearFrame,
            _params: &ParamSet,
            _ctx: &RenderContext<'_>,
            _pool: &mut BufferPool,
        ) -> CoreResult<()> {
            if let Some(src) = inputs.source {
                output.pixels_mut().copy_from_slice(src.pixels());
            }
            Ok(())
        }
    }

    crate::register_ofx_suite! {
        (PASSTHROUGH_TEST, c"br.com.bulldog.complements.test.passthrough", 1, 0, || {
            Box::new(PassthroughTestPlugin)
        }),
    }

    #[test]
    fn concurrent_mock_lifecycles_do_not_race_on_static_plugin_slot() {
        assert_eq!(ofx_plugin_count(), 1);
        let plugin_ptr = ofx_plugin(0) as usize;
        let threads = 8;
        let iterations = 25;
        let mut handles = Vec::with_capacity(threads);

        for t in 0..threads {
            handles.push(std::thread::spawn(move || {
                for iter in 0..iterations {
                    let mut clips = BTreeMap::new();
                    let v = ((t * 17 + iter) % 255) as u8;
                    clips.insert(
                        "Source".to_owned(),
                        MockImageSpec::tightly_packed(
                            vec![
                                v, 100, 200, 255, v, 100, 200, 255, v, 100, 200, 255, v, 100, 200,
                                255,
                            ],
                            2,
                            2,
                            PixelFormat::Rgba8,
                            PreMultiplication::UnPreMultiplied,
                        ),
                    );
                    clips.insert(
                        "Output".to_owned(),
                        MockImageSpec::tightly_packed(
                            vec![0u8; 2 * 2 * 4],
                            2,
                            2,
                            PixelFormat::Rgba8,
                            PreMultiplication::UnPreMultiplied,
                        ),
                    );
                    let req = MockLifecycleRequest {
                        context: EffectContext::Filter,
                        time: iter as f64,
                        clips,
                        param_overrides: BTreeMap::new(),
                        aborted: false,
                    };
                    // SAFETY: `plugin_ptr` points to the static `OfxPlugin` from `ofx_plugin(0)`.
                    let report = unsafe { run_mock_lifecycle(plugin_ptr as *const OfxPlugin, req) }
                        .expect("mock lifecycle must return a report");
                    assert_eq!(report.load_status, K_OFX_STAT_OK);
                    assert_eq!(report.describe_status, K_OFX_STAT_OK);
                    assert_eq!(report.describe_in_context_status, K_OFX_STAT_OK);
                    assert_eq!(report.create_status, K_OFX_STAT_OK);
                    assert_eq!(report.render_status, K_OFX_STAT_OK);
                    assert_eq!(report.destroy_status, K_OFX_STAT_OK);
                    assert_eq!(report.unload_status, K_OFX_STAT_OK);
                    assert_eq!(report.output_bytes[0], v);
                }
            }));
        }

        for handle in handles {
            handle.join().expect("worker thread must not fail");
        }
    }

    #[derive(Debug, Default)]
    struct Phase2GeneralTemporalPlugin {
        button_clicks: std::sync::atomic::AtomicUsize,
    }

    impl EffectPlugin for Phase2GeneralTemporalPlugin {
        fn descriptor(&self) -> EffectDescriptor {
            EffectDescriptor {
                identifier: "br.com.bulldog.complements.test.phase2_general".to_owned(),
                label: "Test Phase 2 General".to_owned(),
                grouping: "Bulldog Test".to_owned(),
                description:
                    "Exercises String, PushButton, Group, General aux clip, and temporal frames."
                        .to_owned(),
                version_major: 1,
                version_minor: 0,
                context: EffectContext::General,
                params: vec![
                    bulldog_core::ParamDescriptor::group(
                        "grp_main",
                        "Main Group",
                        "Collapsible test group",
                        true,
                    ),
                    bulldog_core::ParamDescriptor::file_path(
                        "lut_path",
                        "LUT File",
                        "Path to user LUT",
                        "",
                    )
                    .with_parent("grp_main"),
                    bulldog_core::ParamDescriptor::push_button(
                        "analyze_btn",
                        "Analyze",
                        "Trigger action",
                    )
                    .with_parent("grp_main"),
                ],
            }
        }

        fn aux_clips(&self) -> Vec<bulldog_core::AuxClipDescriptor> {
            vec![bulldog_core::AuxClipDescriptor::optional("Background")]
        }

        fn uses_temporal_access(&self) -> bool {
            true
        }

        fn frames_needed(&self, _params: &ParamSet, frame_time: f64) -> Vec<f64> {
            vec![frame_time - 1.0, frame_time + 1.0]
        }

        fn on_param_changed(&self, param_name: &str, _params: &ParamSet, _frame_time: f64) {
            if param_name == "analyze_btn" {
                self.button_clicks
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
                return Err(bulldog_core::CoreError::MissingInputClip("Source"));
            };
            let bg = inputs.aux_clip("Background");
            let prev = inputs.temporal_frame(ctx.frame_time - 1.0, 0.1);
            let next = inputs.temporal_frame(ctx.frame_time + 1.0, 0.1);
            let has_path = !params.get_string("lut_path", "").is_empty();
            let clicked = self.button_clicks.load(std::sync::atomic::Ordering::SeqCst) > 0;

            output.resize_clear(src.width(), src.height())?;
            for y in 0..src.height() {
                for x in 0..src.width() {
                    let s = src.get_pixel(x, y).unwrap_or(bulldog_core::Rgba32F::BLACK);
                    let r = if let Some(b) = bg {
                        0.5 * (s.r + b.get_pixel(x, y).unwrap_or(s).r)
                    } else {
                        s.r
                    };
                    let g = match (prev, next) {
                        (Some(p), Some(n)) => {
                            0.5 * (p.get_pixel(x, y).unwrap_or(s).g
                                + n.get_pixel(x, y).unwrap_or(s).g)
                        }
                        _ => s.g,
                    };
                    let b_ch = if has_path && clicked { 1.0 } else { 0.0 };
                    output.set_pixel(x, y, bulldog_core::Rgba32F::new(r, g, b_ch, 1.0));
                }
            }
            Ok(())
        }
    }

    mod phase2_suite {
        use super::Phase2GeneralTemporalPlugin;
        crate::register_ofx_suite! {
            (PHASE2_TEST, c"br.com.bulldog.complements.test.phase2_general", 1, 0, || {
                Box::new(Phase2GeneralTemporalPlugin::default())
            }),
        }
    }

    #[test]
    fn phase2_string_button_multiclip_and_temporal_ofx_lifecycle() {
        assert_eq!(phase2_suite::ofx_plugin_count(), 1);
        let mut clips = BTreeMap::new();
        // Source (t=10): R=0, G=0, B=0
        clips.insert(
            "Source".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255],
                2,
                2,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        // Background aux clip: R=255
        clips.insert(
            "Background".to_owned(),
            MockImageSpec::tightly_packed(
                vec![
                    255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
                ],
                2,
                2,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        clips.insert(
            "Output".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0u8; 16],
                2,
                2,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );

        let mut temporal_source = BTreeMap::new();
        // t=9: G=255, t=11: G=255 -> average linear G = 1.0 (sRGB 255)
        for frame in [9i64, 11i64] {
            temporal_source.insert(
                frame,
                MockImageSpec::tightly_packed(
                    vec![
                        0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255,
                    ],
                    2,
                    2,
                    PixelFormat::Rgba8,
                    PreMultiplication::UnPreMultiplied,
                ),
            );
        }

        let mut overrides = BTreeMap::new();
        overrides.insert(
            "lut_path".to_owned(),
            ParamValue::String("looks/cinema.cube".to_owned()),
        );

        // SAFETY: `phase2_suite::ofx_plugin(0)` returns a valid static `OfxPlugin`.
        let report = unsafe {
            run_mock_lifecycle_with_options(
                phase2_suite::ofx_plugin(0),
                MockLifecycleRequest {
                    context: EffectContext::General,
                    time: 10.0,
                    clips,
                    param_overrides: overrides,
                    aborted: false,
                },
                MockLifecycleOptions {
                    temporal_source,
                    trigger_instance_changed: Some("analyze_btn".to_owned()),
                },
            )
        }
        .expect("phase2 lifecycle must succeed");

        assert_eq!(report.render_status, K_OFX_STAT_OK);
        assert_eq!(report.instance_changed_status, Some(K_OFX_STAT_OK));
        assert_eq!(report.frames_needed_status, K_OFX_STAT_OK);
        assert_eq!(report.frames_needed_range, Some([9.0, 11.0]));
        // Output + Source + Background + t=9 + t=11 = 5 fetched images, all 5 released cleanly.
        assert_eq!(report.released_images, 5);
        // R blended with Background (linear 0.5 -> sRGB ~188), G from temporal neighbors (255),
        // B = 255 proving both String param and PushButton callback fired!
        assert!(report.output_bytes[0] > 150, "R={}", report.output_bytes[0]);
        assert_eq!(report.output_bytes[1], 255);
        assert_eq!(report.output_bytes[2], 255);
        assert_eq!(report.output_bytes[3], 255);
    }

    #[test]
    fn overlay_interact_drags_point2d_handle_across_ofx_c_abi() {
        mod interact_test_suite {
            use bulldog_core::{
                BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, LinearFrame,
                OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext, RenderInputs,
            };

            struct PointDragPlugin;

            impl EffectPlugin for PointDragPlugin {
                fn descriptor(&self) -> EffectDescriptor {
                    EffectDescriptor {
                        identifier: "br.com.bulldog.complements.test.point_drag".to_owned(),
                        label: "Point Drag Test".to_owned(),
                        grouping: "Bulldog Test".to_owned(),
                        description: "Verifies OfxInteractSuiteV1 viewport dragging".to_owned(),
                        version_major: 1,
                        version_minor: 0,
                        context: EffectContext::Filter,
                        params: vec![
                            ParamDescriptor::point2d(
                                "anchor",
                                "Anchor",
                                "Draggable anchor handle",
                                [0.25, 0.25],
                                [0.0, 0.0],
                                [1.0, 1.0],
                            ),
                            ParamDescriptor::point2d(
                                "target",
                                "Target",
                                "Second endpoint handle",
                                [0.75, 0.75],
                                [0.0, 0.0],
                                [1.0, 1.0],
                            ),
                        ],
                    }
                }

                fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
                    Some(OverlaySpec::segment(
                        OverlayHandle::new("anchor", "Anchor"),
                        OverlayHandle::new("target", "Target"),
                        [0.1, 0.9, 1.0, 1.0],
                        true,
                    ))
                }

                fn render(
                    &self,
                    inputs: &RenderInputs<'_>,
                    output: &mut LinearFrame,
                    _params: &ParamSet,
                    _ctx: &RenderContext<'_>,
                    _pool: &mut BufferPool,
                ) -> CoreResult<()> {
                    if let Some(src) = inputs.source {
                        output.copy_from(src)
                    } else {
                        Ok(())
                    }
                }
            }

            crate::register_ofx_suite!((
                TEST_POINT_DRAG,
                c"br.com.bulldog.complements.test.point_drag",
                1,
                0,
                || Box::new(PointDragPlugin)
            ));
        }

        assert_eq!(interact_test_suite::ofx_plugin_count(), 1);

        // Frame size 400x200 => `anchor` at (0.25, 0.25) maps to canonical (100.0, 50.0).
        // Dragging it to canonical (240.0, 150.0) should update `anchor` to (0.60, 0.75).
        // SAFETY: `interact_test_suite::ofx_plugin(0)` returns a valid static `OfxPlugin`.
        let report = unsafe {
            run_mock_interact_drag(
                interact_test_suite::ofx_plugin(0),
                EffectContext::Filter,
                [400, 200],
                [100.0, 50.0],
                [240.0, 150.0],
                "anchor",
            )
        }
        .expect("interact drag report must succeed");

        assert!(report.has_overlay_interact);
        assert_eq!(report.slave_params, vec!["anchor", "target"]);
        assert_eq!(report.describe_status, K_OFX_STAT_OK);
        assert_eq!(report.create_status, K_OFX_STAT_OK);
        assert_eq!(report.pen_down_status, K_OFX_STAT_OK);
        assert_eq!(report.pen_motion_status, K_OFX_STAT_OK);
        assert_eq!(report.draw_status, K_OFX_STAT_OK);
        assert_eq!(report.pen_up_status, K_OFX_STAT_OK);
        assert_eq!(report.destroy_status, K_OFX_STAT_OK);
        assert!(report.redraw_count >= 3);

        let updated = report.updated_point.expect("anchor point must be updated");
        assert!((updated[0] - 0.60).abs() < 1e-6, "x={}", updated[0]);
        assert!((updated[1] - 0.75).abs() < 1e-6, "y={}", updated[1]);
        assert_eq!(report.edit_begin_count, 1);
        assert_eq!(report.edit_end_count, 1);
    }

    #[test]
    fn overlay_interact_supports_double_angle_shift_snap_and_r_reset() {
        use crate::abi::{K_OFX_KEY_LOWER_R, K_OFX_KEY_SHIFT_L};

        mod gizmo_test_suite {
            use bulldog_core::{
                BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, LinearFrame,
                OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext,
                RenderInputs,
            };

            struct AngleRadiusPlugin;

            impl EffectPlugin for AngleRadiusPlugin {
                fn descriptor(&self) -> EffectDescriptor {
                    EffectDescriptor {
                        identifier: "br.com.bulldog.complements.test.angle_radius".to_owned(),
                        label: "Angle Radius Test".to_owned(),
                        grouping: "Bulldog Test".to_owned(),
                        description: "Tests Double angle/radius gizmos across OfxInteractSuiteV1"
                            .to_owned(),
                        version_major: 1,
                        version_minor: 0,
                        context: EffectContext::Filter,
                        params: vec![
                            ParamDescriptor::point2d(
                                "center",
                                "Center",
                                "Center",
                                [0.5, 0.5],
                                [0.0, 0.0],
                                [1.0, 1.0],
                            ),
                            ParamDescriptor::double(
                                "angle_deg",
                                "Angle",
                                "Angle in degrees",
                                0.0,
                                -180.0,
                                180.0,
                            ),
                            ParamDescriptor::double("radius", "Radius", "Radius", 0.25, 0.05, 0.8),
                        ],
                    }
                }

                fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
                    Some(OverlaySpec::new(
                        vec![
                            OverlayHandle::new("center", "Center"),
                            OverlayHandle::angle(
                                "angle_deg",
                                "Angle",
                                Some("center"),
                                [0.5, 0.5],
                                0.20,
                                0.0,
                            ),
                            OverlayHandle::radius(
                                "radius",
                                "Radius",
                                Some("center"),
                                [0.5, 0.5],
                                90.0,
                                1.0,
                            ),
                        ],
                        Vec::new(),
                        vec![OverlayGuide::Circle {
                            center_handle: Some(0),
                            center_fallback: [0.5, 0.5],
                            radius_param: "radius".to_owned(),
                            radius_scale: 1.0,
                            color: [1.0, 0.8, 0.2, 0.8],
                            dashed: true,
                        }],
                    ))
                }

                fn render(
                    &self,
                    inputs: &RenderInputs<'_>,
                    output: &mut LinearFrame,
                    _params: &ParamSet,
                    _ctx: &RenderContext<'_>,
                    _pool: &mut BufferPool,
                ) -> CoreResult<()> {
                    if let Some(src) = inputs.source {
                        output.copy_from(src)
                    } else {
                        Ok(())
                    }
                }
            }

            crate::register_ofx_suite!((
                TEST_ANGLE_RADIUS,
                c"br.com.bulldog.complements.test.angle_radius",
                1,
                0,
                || Box::new(AngleRadiusPlugin)
            ));
        }

        assert_eq!(gizmo_test_suite::ofx_plugin_count(), 1);

        // Frame 200x200 => center=(100,100), angle handle at 0 deg, arm 0.20 => (140, 100).
        // Dragging to ~42 deg with Shift held snaps angle_deg cleanly to 45.0 deg.
        let target_x = 100.0 + 40.0 * 42.0_f64.to_radians().cos();
        let target_y = 100.0 + 40.0 * 42.0_f64.to_radians().sin();
        // SAFETY: `gizmo_test_suite::ofx_plugin(0)` returns a valid static `OfxPlugin`.
        let snap_report = unsafe {
            run_mock_interact_drag_with_keys(
                gizmo_test_suite::ofx_plugin(0),
                EffectContext::Filter,
                [200, 200],
                [140.0, 100.0],
                [target_x, target_y],
                "angle_deg",
                &[K_OFX_KEY_SHIFT_L],
                None,
            )
        }
        .expect("snap report must succeed");

        assert_eq!(
            snap_report.slave_params,
            vec!["center", "angle_deg", "radius"]
        );
        assert_eq!(snap_report.edit_begin_count, 1);
        assert_eq!(snap_report.edit_end_count, 1);
        let deg = snap_report.updated_double.expect("angle_deg must update");
        assert!((deg - 45.0).abs() < 1e-6, "deg={deg}");

        // Pressing 'r' while hovered resets angle_deg back to 0.0 inside a balanced undo edit.
        // SAFETY: `gizmo_test_suite::ofx_plugin(0)` returns a valid static `OfxPlugin`.
        let reset_report = unsafe {
            run_mock_interact_drag_with_keys(
                gizmo_test_suite::ofx_plugin(0),
                EffectContext::Filter,
                [200, 200],
                [140.0, 100.0],
                [target_x, target_y],
                "angle_deg",
                &[K_OFX_KEY_SHIFT_L],
                Some(K_OFX_KEY_LOWER_R),
            )
        }
        .expect("reset report must succeed");

        assert_eq!(reset_report.edit_begin_count, 2);
        assert_eq!(reset_report.edit_end_count, 2);
        let reset_deg = reset_report.updated_double.expect("angle_deg must exist");
        assert!((reset_deg - 0.0).abs() < 1e-6, "reset_deg={reset_deg}");
    }

    #[test]
    fn pure_and_dual_context_generators_render_zero_input_across_ofx_c_abi() {
        mod generator_test_suite {
            use bulldog_core::{
                BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, LinearFrame,
                ParamSet, RenderContext, RenderInputs, Rgba32F,
            };

            struct PureSolidGen;

            impl EffectPlugin for PureSolidGen {
                fn descriptor(&self) -> EffectDescriptor {
                    EffectDescriptor {
                        identifier: "br.com.bulldog.complements.test.pure_gen".to_owned(),
                        label: "Pure Gen".to_owned(),
                        grouping: "Bulldog Generators".to_owned(),
                        description: "Zero-input generator test".to_owned(),
                        version_major: 1,
                        version_minor: 0,
                        context: EffectContext::Generator,
                        params: Vec::new(),
                    }
                }

                fn render(
                    &self,
                    inputs: &RenderInputs<'_>,
                    output: &mut LinearFrame,
                    _params: &ParamSet,
                    ctx: &RenderContext<'_>,
                    _pool: &mut BufferPool,
                ) -> CoreResult<()> {
                    assert!(inputs.source.is_none());
                    let w = ctx.bounds.width().max(1);
                    let h = ctx.bounds.height().max(1);
                    output.resize_clear(w, h)?;
                    for px in output.pixels_mut() {
                        *px = Rgba32F::new(1.0, 0.0, 0.5, 1.0);
                    }
                    Ok(())
                }
            }

            struct DualContextOverlay;

            impl EffectPlugin for DualContextOverlay {
                fn descriptor(&self) -> EffectDescriptor {
                    EffectDescriptor {
                        identifier: "br.com.bulldog.complements.test.dual_gen".to_owned(),
                        label: "Dual Gen".to_owned(),
                        grouping: "Bulldog Test".to_owned(),
                        description: "Filter + Generator dual-context test".to_owned(),
                        version_major: 1,
                        version_minor: 0,
                        context: EffectContext::Filter,
                        params: Vec::new(),
                    }
                }

                fn supports_generator_context(&self) -> bool {
                    true
                }

                fn render(
                    &self,
                    inputs: &RenderInputs<'_>,
                    output: &mut LinearFrame,
                    _params: &ParamSet,
                    _ctx: &RenderContext<'_>,
                    _pool: &mut BufferPool,
                ) -> CoreResult<()> {
                    let src = inputs
                        .source
                        .expect("dual-context receives transparent canvas");
                    output.resize_clear(src.width(), src.height())?;
                    for (s, o) in src.pixels().iter().zip(output.pixels_mut().iter_mut()) {
                        *o = Rgba32F::new(s.r, 1.0, s.b, 0.5);
                    }
                    Ok(())
                }
            }

            crate::register_ofx_suite!(
                (
                    TEST_PURE_GEN,
                    c"br.com.bulldog.complements.test.pure_gen",
                    1,
                    0,
                    || Box::new(PureSolidGen)
                ),
                (
                    TEST_DUAL_GEN,
                    c"br.com.bulldog.complements.test.dual_gen",
                    1,
                    0,
                    || Box::new(DualContextOverlay)
                )
            );
        }

        assert_eq!(generator_test_suite::ofx_plugin_count(), 2);

        // 1. Pure Generator with ONLY Output clip (zero input clips).
        let mut clips = BTreeMap::new();
        clips.insert(
            "Output".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0u8; 4 * 4 * 4],
                4,
                4,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        // SAFETY: Valid static plugin pointer.
        let pure_report = unsafe {
            run_mock_lifecycle(
                generator_test_suite::ofx_plugin(0),
                MockLifecycleRequest {
                    context: EffectContext::Generator,
                    time: 0.0,
                    clips: clips.clone(),
                    param_overrides: BTreeMap::new(),
                    aborted: false,
                },
            )
        }
        .expect("pure generator lifecycle must succeed");
        assert_eq!(
            pure_report.supported_contexts,
            vec!["OfxImageEffectContextGenerator"]
        );
        assert!(
            !pure_report.output_rod_queried_during_get_rod,
            "Generator GetRoD must never query Output clip RoD (causes infinite recursion in Natron)"
        );
        assert_eq!(pure_report.render_status, K_OFX_STAT_OK);
        assert_eq!(pure_report.released_images, 1);
        assert_eq!(pure_report.output_bytes[0], 255);
        assert_eq!(pure_report.output_bytes[1], 0);
        assert!(pure_report.output_bytes[2] > 150);
        assert_eq!(pure_report.output_bytes[3], 255);

        // 2. Dual-context Filter+Generator invoked in Generator context with ONLY Output clip.
        // SAFETY: Valid static plugin pointer.
        let dual_report = unsafe {
            run_mock_lifecycle(
                generator_test_suite::ofx_plugin(1),
                MockLifecycleRequest {
                    context: EffectContext::Generator,
                    time: 0.0,
                    clips,
                    param_overrides: BTreeMap::new(),
                    aborted: false,
                },
            )
        }
        .expect("dual generator lifecycle must succeed");
        assert_eq!(
            dual_report.supported_contexts,
            vec![
                "OfxImageEffectContextFilter",
                "OfxImageEffectContextGenerator"
            ]
        );
        assert!(
            !dual_report.output_rod_queried_during_get_rod,
            "Dual-context Generator GetRoD must never query Output clip RoD (causes infinite recursion in Natron)"
        );
        assert_eq!(dual_report.render_status, K_OFX_STAT_OK);
        assert_eq!(dual_report.released_images, 1);
        assert_eq!(dual_report.output_bytes[0], 0);
        assert_eq!(dual_report.output_bytes[1], 255);
        assert!(dual_report.output_bytes[3] > 100 && dual_report.output_bytes[3] < 160);
    }
}
