//! Workspace-wide integration tests validating ALL 9 Bulldog Complements suites:
//! - Global descriptor uniqueness, valid parameter bounds, and clean-room compliance
//! - Hostile input gauntlet (0x0, 1x1, NaN/Inf/extreme parameters, negative padded strides, abort)
//! - Random-access determinism across every plugin
//! - Full C ABI OpenFX lifecycle through `bulldog_ofx::mock_host`

use std::collections::BTreeMap;

use bulldog_core::{
    AtomicAbort, BackendKind, BufferPool, ColorSpace, CoreError, EffectContext, EffectPlugin,
    HostImageMut, HostImageRef, HostRenderInputs, NeverAbort, ParamKind, ParamSet, ParamValue,
    PixelFormat, PreMultiplication, render_effect_safe,
};
use bulldog_ofx::mock_host::{MockImageSpec, MockLifecycleRequest, run_mock_lifecycle};
use bulldog_ofx::{K_OFX_STAT_OK, OfxPlugin, validate_suite};

fn all_plugins() -> Vec<Box<dyn EffectPlugin>> {
    let mut plugins = Vec::new();
    plugins.extend(continuus::suite_plugins());
    plugins.extend(sapphirus::suite_plugins());
    plugins.extend(dulcia_nitentia::suite_plugins());
    plugins.extend(caeruleus_nebulosus::suite_plugins());
    plugins.extend(transitions_3d::suite_plugins());
    plugins.extend(tracker_man::suite_plugins());
    plugins.extend(glass_brokers::suite_plugins());
    plugins.extend(universum::suite_plugins());
    plugins.extend(particulae_legales::suite_plugins());
    plugins
}

type SuiteEntry = (fn() -> i32, fn(i32) -> *const OfxPlugin, Vec<EffectContext>);

fn all_exported_ofx_plugins() -> Vec<(*const OfxPlugin, EffectContext)> {
    let suite_fns: &[SuiteEntry] = &[
        (
            continuus::ofx_plugin_count,
            continuus::ofx_plugin,
            continuus::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            sapphirus::ofx_plugin_count,
            sapphirus::ofx_plugin,
            sapphirus::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            dulcia_nitentia::ofx_plugin_count,
            dulcia_nitentia::ofx_plugin,
            dulcia_nitentia::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            caeruleus_nebulosus::ofx_plugin_count,
            caeruleus_nebulosus::ofx_plugin,
            caeruleus_nebulosus::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            transitions_3d::ofx_plugin_count,
            transitions_3d::ofx_plugin,
            transitions_3d::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            tracker_man::ofx_plugin_count,
            tracker_man::ofx_plugin,
            tracker_man::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            glass_brokers::ofx_plugin_count,
            glass_brokers::ofx_plugin,
            glass_brokers::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            universum::ofx_plugin_count,
            universum::ofx_plugin,
            universum::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
        (
            particulae_legales::ofx_plugin_count,
            particulae_legales::ofx_plugin,
            particulae_legales::suite_descriptors()
                .into_iter()
                .map(|d| d.context)
                .collect(),
        ),
    ];

    let mut out = Vec::new();
    for (get_num, get_plugin, contexts) in suite_fns {
        let count = get_num();
        assert_eq!(count as usize, contexts.len());
        for (i, &ctx) in contexts.iter().enumerate() {
            let ptr = get_plugin(i as i32);
            assert!(!ptr.is_null());
            out.push((ptr, ctx));
        }
    }
    out
}

#[test]
fn all_nine_suites_pass_global_descriptor_validation() {
    let plugins = all_plugins();
    assert_eq!(plugins.len(), 160);
    let descriptors: Vec<_> = plugins.iter().map(|p| p.descriptor()).collect();
    if let Err(errs) = validate_suite(&descriptors) {
        panic!("suite validation failed: {errs:?}");
    }
}

#[test]
fn every_plugin_survives_hostile_inputs_negative_strides_and_abort() {
    let plugins = all_plugins();
    let mut pool = BufferPool::new();

    for plugin in &plugins {
        let desc = plugin.descriptor();

        // 1. Hostile parameter set: NaN, +inf, extreme ints, out-of-bounds choices
        let mut hostile_params = ParamSet::defaults_from(&desc.params);
        for p in &desc.params {
            let val = match &p.kind {
                ParamKind::Double { .. } => {
                    if p.name == "Transition" {
                        ParamValue::Double(0.5)
                    } else {
                        ParamValue::Double(f64::NAN)
                    }
                }
                ParamKind::Int { .. } => ParamValue::Int(i32::MAX),
                ParamKind::Bool { .. } => ParamValue::Bool(true),
                ParamKind::Choice { .. } => ParamValue::Choice(999_999),
                ParamKind::Rgba { .. } => {
                    ParamValue::Rgba([f64::NAN, f64::INFINITY, -5.0, f64::NEG_INFINITY])
                }
                ParamKind::Point2D { .. } => ParamValue::Point2D([f64::NAN, f64::INFINITY]),
                ParamKind::String { .. } => ParamValue::String("x".repeat(32_768)),
                ParamKind::PushButton | ParamKind::Group { .. } => ParamValue::Button,
            };
            hostile_params.insert(p.name.clone(), val);
        }

        // 2. 1x1 frame in RGBA32F
        let src_1x1 = vec![0u8; 16];
        let mut dst_1x1 = vec![0u8; 16];
        let src_view = HostImageRef::tightly_packed(&src_1x1, 1, 1, PixelFormat::Rgba32F).unwrap();
        let mut dst_view =
            HostImageMut::tightly_packed(&mut dst_1x1, 1, 1, PixelFormat::Rgba32F).unwrap();
        let inputs = match desc.context {
            EffectContext::Transition => HostRenderInputs {
                source: None,
                source_from: Some(src_view),
                source_to: Some(src_view),
                ..Default::default()
            },
            EffectContext::Generator => HostRenderInputs::default(),
            _ => HostRenderInputs {
                source: Some(src_view),
                source_from: None,
                source_to: None,
                ..Default::default()
            },
        };
        let res = render_effect_safe(
            plugin.as_ref(),
            &inputs,
            &mut dst_view,
            &hostile_params,
            f64::NAN,
            [1.0, 1.0],
            ColorSpace::Linear,
            PreMultiplication::PreMultiplied,
            BackendKind::Cpu,
            &NeverAbort,
            &mut pool,
        );
        assert!(
            res.is_ok(),
            "1x1 hostile render failed for {}",
            desc.identifier
        );
        // Verify no NaN escaped into RGBA32F output
        for ch in dst_1x1.chunks_exact(4) {
            let f = f32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]);
            assert!(
                f.is_finite(),
                "non-finite output pixel in {}",
                desc.identifier
            );
        }

        // 3. Non-contiguous negative stride RGBA8 (16x16, stride = -80)
        let w = 16u32;
        let h = 16u32;
        let stride: isize = -80;
        let base_off = (h as usize - 1) * 80;
        let raw_a = vec![180u8; h as usize * 80];
        let raw_b = vec![60u8; h as usize * 80];
        let mut raw_out_1 = vec![0u8; h as usize * 80];
        let mut raw_out_2 = vec![0u8; h as usize * 80];

        let view_a = HostImageRef::new(&raw_a, w, h, PixelFormat::Rgba8, stride, base_off).unwrap();
        let view_b = HostImageRef::new(&raw_b, w, h, PixelFormat::Rgba8, stride, base_off).unwrap();

        let mut active_params = ParamSet::defaults_from(&desc.params);
        if desc.context == EffectContext::Transition {
            active_params.insert("Transition", ParamValue::Double(0.45));
        }

        let neg_inputs = match desc.context {
            EffectContext::Transition => HostRenderInputs {
                source: None,
                source_from: Some(view_a),
                source_to: Some(view_b),
                ..Default::default()
            },
            EffectContext::Generator => HostRenderInputs::default(),
            _ => HostRenderInputs {
                source: Some(view_a),
                source_from: None,
                source_to: None,
                ..Default::default()
            },
        };

        let mut out_view_1 =
            HostImageMut::new(&mut raw_out_1, w, h, PixelFormat::Rgba8, stride, base_off).unwrap();
        let mut out_view_2 =
            HostImageMut::new(&mut raw_out_2, w, h, PixelFormat::Rgba8, stride, base_off).unwrap();

        render_effect_safe(
            plugin.as_ref(),
            &neg_inputs,
            &mut out_view_1,
            &active_params,
            42.0,
            [1.0, 1.0],
            ColorSpace::Srgb,
            PreMultiplication::UnPreMultiplied,
            BackendKind::Cpu,
            &NeverAbort,
            &mut pool,
        )
        .unwrap();

        // Render an unrelated frame in between, then render frame 42 again for determinism check
        let mut mid_out = vec![0u8; h as usize * 80];
        let mut mid_view =
            HostImageMut::new(&mut mid_out, w, h, PixelFormat::Rgba8, stride, base_off).unwrap();
        render_effect_safe(
            plugin.as_ref(),
            &neg_inputs,
            &mut mid_view,
            &active_params,
            7.0,
            [1.0, 1.0],
            ColorSpace::Srgb,
            PreMultiplication::UnPreMultiplied,
            BackendKind::Cpu,
            &NeverAbort,
            &mut pool,
        )
        .unwrap();

        render_effect_safe(
            plugin.as_ref(),
            &neg_inputs,
            &mut out_view_2,
            &active_params,
            42.0,
            [1.0, 1.0],
            ColorSpace::Srgb,
            PreMultiplication::UnPreMultiplied,
            BackendKind::Cpu,
            &NeverAbort,
            &mut pool,
        )
        .unwrap();

        assert_eq!(
            raw_out_1, raw_out_2,
            "non-deterministic output detected in {}",
            desc.identifier
        );

        // 4. Cooperative abort check
        let aborted = AtomicAbort::new(true);
        let mut abort_out = vec![0u8; h as usize * 80];
        let mut abort_view =
            HostImageMut::new(&mut abort_out, w, h, PixelFormat::Rgba8, stride, base_off).unwrap();
        let abort_res = render_effect_safe(
            plugin.as_ref(),
            &neg_inputs,
            &mut abort_view,
            &active_params,
            42.0,
            [1.0, 1.0],
            ColorSpace::Srgb,
            PreMultiplication::UnPreMultiplied,
            BackendKind::Cpu,
            &aborted,
            &mut pool,
        );
        assert_eq!(abort_res, Err(CoreError::Aborted));
    }
}

#[test]
fn every_exported_ofx_plugin_completes_full_c_abi_lifecycle() {
    let w = 16u32;
    let h = 16u32;
    let byte_len = (w * h * 4) as usize;

    let plugins = all_plugins();
    let exported = all_exported_ofx_plugins();
    assert_eq!(plugins.len(), exported.len());

    for (plugin, (plugin_ptr, context)) in plugins.iter().zip(exported) {
        let desc = plugin.descriptor();
        let defaults = ParamSet::defaults_from(&desc.params);
        let extra_temporal = if plugin.uses_temporal_access()
            && context != EffectContext::Transition
            && context != EffectContext::Generator
        {
            plugin
                .frames_needed(&defaults, 12.0)
                .len()
                .min(bulldog_core::MAX_TEMPORAL_FRAMES)
        } else {
            0
        };
        let mut clips = BTreeMap::new();
        if context == EffectContext::Transition {
            clips.insert(
                "SourceFrom".to_owned(),
                MockImageSpec::tightly_packed(
                    vec![200u8; byte_len],
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::PreMultiplied,
                ),
            );
            clips.insert(
                "SourceTo".to_owned(),
                MockImageSpec::tightly_packed(
                    vec![80u8; byte_len],
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::PreMultiplied,
                ),
            );
        } else if context == EffectContext::Generator {
            // Pure OpenFX Media Generators consume zero input clips.
        } else {
            clips.insert(
                "Source".to_owned(),
                MockImageSpec::tightly_packed(
                    vec![160u8; byte_len],
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::PreMultiplied,
                ),
            );
        }
        clips.insert(
            "Output".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0u8; byte_len],
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::PreMultiplied,
            ),
        );

        let mut overrides = BTreeMap::new();
        if context == EffectContext::Transition {
            overrides.insert("Transition".to_owned(), ParamValue::Double(0.5));
        }

        // SAFETY: `plugin_ptr` came directly from `OfxGetPlugin`.
        let report = unsafe {
            run_mock_lifecycle(
                plugin_ptr,
                MockLifecycleRequest {
                    context,
                    time: 12.0,
                    clips,
                    param_overrides: overrides,
                    aborted: false,
                },
            )
        }
        .unwrap();

        assert_eq!(report.load_status, K_OFX_STAT_OK);
        assert_eq!(report.describe_status, K_OFX_STAT_OK);
        assert_eq!(report.describe_in_context_status, K_OFX_STAT_OK);
        assert_eq!(report.create_status, K_OFX_STAT_OK);
        assert!(
            !report.output_rod_queried_during_get_rod,
            "plugin {} queried Output clip RoD during GetRoD",
            plugin.descriptor().identifier
        );
        if context == EffectContext::Generator {
            assert_eq!(
                report.rod_status,
                bulldog_ofx::abi::K_OFX_STAT_REPLY_DEFAULT
            );
            assert_eq!(
                report.roi_status,
                bulldog_ofx::abi::K_OFX_STAT_REPLY_DEFAULT
            );
        } else {
            assert_eq!(report.rod_status, K_OFX_STAT_OK);
            assert_eq!(report.roi_status, K_OFX_STAT_OK);
        }
        assert_eq!(report.render_status, K_OFX_STAT_OK);
        assert_eq!(report.destroy_status, K_OFX_STAT_OK);
        assert_eq!(report.unload_status, K_OFX_STAT_OK);

        let expected_released = if context == EffectContext::Transition {
            3
        } else if context == EffectContext::Generator {
            1
        } else {
            2 + extra_temporal
        };
        assert_eq!(report.released_images, expected_released);
    }
}

#[test]
fn all_pure_and_dual_context_media_generators_render_zero_input_in_ofx_generator_context() {
    let plugins = all_plugins();
    let exported = all_exported_ofx_plugins();
    assert_eq!(plugins.len(), exported.len());

    let w = 16u32;
    let h = 16u32;
    let byte_len = (w as usize) * (h as usize) * 4;

    let mut pure_gen_count = 0usize;
    let mut dual_gen_count = 0usize;

    for (plugin, &(plugin_ptr, context)) in plugins.iter().zip(exported.iter()) {
        if !plugin.supports_generator_context() {
            continue;
        }
        if context == EffectContext::Generator {
            pure_gen_count += 1;
        } else {
            dual_gen_count += 1;
        }

        let mut clips = BTreeMap::new();
        clips.insert(
            "Output".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0u8; byte_len],
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );

        // SAFETY: `plugin_ptr` came directly from `OfxGetPlugin`.
        let report = unsafe {
            run_mock_lifecycle(
                plugin_ptr,
                MockLifecycleRequest {
                    context: EffectContext::Generator,
                    time: 12.0,
                    clips,
                    param_overrides: BTreeMap::new(),
                    aborted: false,
                },
            )
        }
        .unwrap();

        assert!(
            report
                .supported_contexts
                .iter()
                .any(|c| c == "OfxImageEffectContextGenerator"),
            "plugin {} must advertise OfxImageEffectContextGenerator",
            plugin.descriptor().identifier
        );
        assert!(
            !report.output_rod_queried_during_get_rod,
            "generator {} must never query Output clip RoD during GetRoD",
            plugin.descriptor().identifier
        );
        assert_eq!(
            report.rod_status,
            bulldog_ofx::abi::K_OFX_STAT_REPLY_DEFAULT
        );
        assert_eq!(report.render_status, K_OFX_STAT_OK);
        assert_eq!(report.released_images, 1);
        assert_eq!(report.is_identity_clip, None);
    }

    assert_eq!(pure_gen_count, 6);
    assert!(
        dual_gen_count >= 25,
        "expected >= 25 dual-context procedural generators, got {dual_gen_count}"
    );
}

#[test]
fn flagship_spatial_plugins_support_ofx_overlay_interact_drag() {
    use bulldog_ofx::mock_host::run_mock_interact_drag;

    // Verify Poly Matte (index 9 in tracker_man) drags `v1` from [0.2, 0.2] to [0.35, 0.45].
    let poly_ptr = tracker_man::ofx_plugin(9);
    assert!(!poly_ptr.is_null());
    // SAFETY: `poly_ptr` is a static exported `OfxPlugin` from `tracker_man`.
    let poly_report = unsafe {
        run_mock_interact_drag(
            poly_ptr,
            EffectContext::Filter,
            [200, 200],
            [40.0, 40.0],
            [70.0, 90.0],
            "v1",
        )
    }
    .unwrap();
    assert!(poly_report.has_overlay_interact);
    assert_eq!(poly_report.slave_params, vec!["v1", "v2", "v3", "v4"]);
    assert_eq!(poly_report.pen_down_status, K_OFX_STAT_OK);
    assert_eq!(poly_report.pen_motion_status, K_OFX_STAT_OK);
    assert_eq!(poly_report.draw_status, K_OFX_STAT_OK);
    let updated = poly_report.updated_point.unwrap();
    assert!((updated[0] - 0.35).abs() < 1e-6);
    assert!((updated[1] - 0.45).abs() < 1e-6);

    // Every plugin across all 9 suites with an overlay_spec must reference valid typed params
    // across every HandleBinding and OverlayGuide, and emit draw commands without panicking.
    let mut overlay_plugin_count = 0usize;
    let mut rich_gizmo_plugin_count = 0usize;
    for plugin in all_plugins() {
        let desc = plugin.descriptor();
        let defaults = ParamSet::defaults_from(&desc.params);
        if let Some(spec) = plugin.overlay_spec(&defaults) {
            overlay_plugin_count += 1;
            assert!(!spec.handles.is_empty());
            if !spec.guides.is_empty()
                || !spec.segments.is_empty()
                || spec
                    .handles
                    .iter()
                    .any(|h| !matches!(h.binding, bulldog_core::HandleBinding::Point2D))
            {
                rich_gizmo_plugin_count += 1;
            }
            let require_kind = |name: &str, expect_point2d: bool| {
                let param = desc
                    .params
                    .iter()
                    .find(|p| p.name == name)
                    .unwrap_or_else(|| {
                        panic!(
                            "plugin {} overlay references unknown param {}",
                            desc.identifier, name
                        )
                    });
                if expect_point2d {
                    assert!(
                        matches!(param.kind, bulldog_core::ParamKind::Point2D { .. }),
                        "plugin {} overlay param {} must be Point2D",
                        desc.identifier,
                        name
                    );
                } else {
                    assert!(
                        matches!(param.kind, bulldog_core::ParamKind::Double { .. }),
                        "plugin {} overlay param {} must be Double",
                        desc.identifier,
                        name
                    );
                }
            };
            for handle in &spec.handles {
                match &handle.binding {
                    bulldog_core::HandleBinding::Point2D => {
                        require_kind(&handle.param_name, true);
                    }
                    bulldog_core::HandleBinding::Offset2D { anchor_param, .. } => {
                        require_kind(&handle.param_name, true);
                        if let Some(a) = anchor_param {
                            require_kind(a, true);
                        }
                    }
                    bulldog_core::HandleBinding::BoxCorner { center_param, .. } => {
                        require_kind(&handle.param_name, true);
                        require_kind(center_param, true);
                    }
                    bulldog_core::HandleBinding::BoxCornerXY {
                        center_param,
                        height_param,
                        rotation_param,
                        ..
                    } => {
                        require_kind(&handle.param_name, false);
                        require_kind(height_param, false);
                        require_kind(center_param, true);
                        if let Some(r) = rotation_param {
                            require_kind(r, false);
                        }
                    }
                    bulldog_core::HandleBinding::Radius { anchor_param, .. }
                    | bulldog_core::HandleBinding::Angle { anchor_param, .. } => {
                        require_kind(&handle.param_name, false);
                        if let Some(a) = anchor_param {
                            require_kind(a, true);
                        }
                    }
                    bulldog_core::HandleBinding::HorizontalLine { .. }
                    | bulldog_core::HandleBinding::VerticalLine { .. } => {
                        require_kind(&handle.param_name, false);
                    }
                    bulldog_core::HandleBinding::GroupMove { param_names } => {
                        assert!(
                            param_names.len() >= 2,
                            "plugin {} GroupMove handle must bind >= 2 points",
                            desc.identifier
                        );
                        for name in param_names {
                            require_kind(name, true);
                        }
                    }
                }
                assert!(
                    bulldog_core::resolve_handle_position(handle, &defaults, &desc.params)
                        .is_some(),
                    "plugin {} handle {} failed to resolve default position",
                    desc.identifier,
                    handle.label
                );
            }
            for seg in &spec.segments {
                assert!(seg.from_handle < spec.handles.len());
                assert!(seg.to_handle < spec.handles.len());
            }
            for guide in &spec.guides {
                match guide {
                    bulldog_core::OverlayGuide::Circle {
                        center_handle,
                        radius_param,
                        ..
                    } => {
                        if let Some(idx) = center_handle {
                            assert!(*idx < spec.handles.len());
                        }
                        require_kind(radius_param, false);
                    }
                    bulldog_core::OverlayGuide::RadialRingBetween {
                        center_handle,
                        edge_handle,
                        ..
                    } => {
                        assert!(*center_handle < spec.handles.len());
                        assert!(*edge_handle < spec.handles.len());
                    }
                    bulldog_core::OverlayGuide::Box {
                        center_handle,
                        size_param,
                        ..
                    } => {
                        assert!(*center_handle < spec.handles.len());
                        require_kind(size_param, true);
                    }
                    bulldog_core::OverlayGuide::BoxXY {
                        center_handle,
                        width_param,
                        height_param,
                        rotation_param,
                        ..
                    } => {
                        assert!(*center_handle < spec.handles.len());
                        require_kind(width_param, false);
                        require_kind(height_param, false);
                        if let Some(r) = rotation_param {
                            require_kind(r, false);
                        }
                    }
                    bulldog_core::OverlayGuide::SpanLine {
                        anchor_handle,
                        angle_param,
                        ..
                    } => {
                        if let Some(idx) = anchor_handle {
                            assert!(*idx < spec.handles.len());
                        }
                        if let Some(a) = angle_param {
                            require_kind(a, false);
                        }
                    }
                    bulldog_core::OverlayGuide::HorizontalRule { y_param, .. } => {
                        require_kind(y_param, false);
                    }
                    bulldog_core::OverlayGuide::VerticalRule {
                        x_param,
                        angle_param,
                        ..
                    } => {
                        require_kind(x_param, false);
                        if let Some(a) = angle_param {
                            require_kind(a, false);
                        }
                    }
                }
            }
            let session = bulldog_core::OverlaySession::new();
            let cmds = session.build_draw_commands(&spec, &defaults, &desc.params);
            assert!(!cmds.is_empty());
        }
    }
    assert!(
        overlay_plugin_count >= 25,
        "expected wide viewport handle coverage across suites, got {overlay_plugin_count}"
    );
    assert!(
        rich_gizmo_plugin_count >= 25,
        "expected rich interactive gizmo coverage across all 9 suites, got {rich_gizmo_plugin_count}"
    );
}
