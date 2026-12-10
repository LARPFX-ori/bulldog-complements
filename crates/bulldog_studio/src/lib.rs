//! **Bulldog Studio** — Native Rust companion desktop studio for **Bulldog Complements**.
//!
//! Provides Level 2 UX evolution:
//! - Multi-effect Looks & Compositing stack builder across all 154 OpenFX plugins;
//! - Interactive vector viewport handles (`OverlaySession`) for rotoscoping, corner pinning,
//!   wire erasure, travel routes, and broadcast callouts;
//! - Live Before/After split comparison, timeline playback, and built-in `video_scopes`;
//! - Out-of-process NLE IPC session bridge (`--session <file>`) that never puts the host
//!   editor process at risk (`AGENTS.md` §0).

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod catalog;
pub mod plates;
pub mod state;
pub mod ui;
pub mod window;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use bulldog_core::{ParamSet, ParamValue, StudioSession};

    use crate::catalog::{StudioCatalog, WorkspaceTemplate};
    use crate::plates::{TestPlateKind, build_test_plate, load_ppm_frame, save_ppm_frame};
    use crate::state::{PreviewResolution, StudioAppState};

    fn unique_temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "bulldog_studio_test_{}_{}",
            std::process::id(),
            name
        ))
    }

    #[test]
    fn catalog_loads_all_154_plugins_and_all_workspace_templates() {
        let catalog = StudioCatalog::load_all();
        assert_eq!(catalog.len(), 154);
        for &tpl in WorkspaceTemplate::ALL {
            let stack = catalog.build_template(tpl);
            assert!(
                !stack.nodes.is_empty(),
                "template {:?} produced empty stack",
                tpl
            );
        }
    }

    #[test]
    fn headless_smoke_renders_stack_scopes_and_drags_poly_matte_handle() {
        let summary = StudioAppState::run_headless_smoke().expect("headless smoke");
        assert!(summary.contains("154 plugins loaded"));
    }

    #[test]
    fn studio_session_ipc_roundtrip_updates_plugin_params_and_marks_applied() {
        let path = unique_temp_path("session.bdsession");
        let mut initial = ParamSet::new();
        initial.insert("v1".to_owned(), ParamValue::Point2D([0.20, 0.20]));
        let session = StudioSession::new(
            "ipc-test-1",
            tracker_man::POLY_MATTE_ID,
            "Roto Hand-Off",
            18.0,
            &initial,
        );
        session.save_to_file(&path).expect("save session");

        let mut app = StudioAppState::new_default();
        app.load_session_file(&path).expect("load session");
        assert_eq!(app.frame_time, 18.0);

        // Simulate interactive canvas drag on handle v1.
        assert!(app.pointer_down([0.20, 0.20], [0.05, 0.05]));
        assert!(app.pointer_motion([0.41, 0.32], [0.05, 0.05]));
        assert!(app.pointer_up());

        app.apply_session_file().expect("apply session");
        let updated = StudioSession::load_from_file(&path).expect("reload session");
        assert!(updated.applied);
        match updated.preset.values.get("v1") {
            Some(ParamValue::Point2D([x, y])) => {
                assert!((*x - 0.41).abs() < 1e-6, "unexpected x={x}");
                assert!((*y - 0.32).abs() < 1e-6, "unexpected y={y}");
            }
            other => panic!("expected Point2D for v1, got {other:?}"),
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ppm_plate_roundtrip_preserves_dimensions_and_pixels() {
        let path = unique_temp_path("plate.ppm");
        let plate = build_test_plate(TestPlateKind::ColorChart, 64, 36).expect("build plate");
        save_ppm_frame(&path, &plate).expect("save ppm");
        let loaded = load_ppm_frame(&path).expect("load ppm");
        assert_eq!(loaded.width(), 64);
        assert_eq!(loaded.height(), 36);
        let a = plate.get_pixel(32, 18).expect("orig px");
        let b = loaded.get_pixel(32, 18).expect("loaded px");
        assert!((a.r - b.r).abs() < 0.02);
        assert!((a.g - b.g).abs() < 0.02);
        assert!((a.b - b.b).abs() < 0.02);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn all_workspace_templates_render_without_error() {
        let mut app = StudioAppState::new_default();
        app.set_preview_resolution(PreviewResolution::Low270p);
        for &tpl in WorkspaceTemplate::ALL {
            app.apply_workspace_template(tpl);
            app.render_preview_if_dirty()
                .unwrap_or_else(|e| panic!("template {:?} failed to render: {e}", tpl));
            assert_eq!(app.cached_size, (480, 270));
            assert_eq!(app.cached_rgba.len(), 480 * 270 * 4);
        }
    }

    #[test]
    fn viewport_zoom_pan_guides_and_handle_reset_behave_cleanly() {
        use crate::state::{PreviewGuideMode, ViewportViewState};

        let mut vp = ViewportViewState::new();
        assert!(vp.fit_mode);
        let avail = [800.0, 450.0];
        let tex = [640.0, 360.0];
        assert!((vp.effective_scale(avail, tex) - 1.25).abs() < 1e-4);

        // Zoom in around an off-center cursor point exits fit_mode and preserves bounds.
        vp.zoom_around_cursor(2.0, [100.0, -50.0], avail, tex);
        assert!(!vp.fit_mode);
        assert!((vp.zoom - 2.5).abs() < 1e-4);
        vp.pan_by(40.0, -25.0, avail, tex);
        assert!(vp.pan[0].is_finite() && vp.pan[1].is_finite());

        // Hostile NaN zoom/pan inputs never corrupt state.
        let prev = vp;
        vp.zoom_around_cursor(f32::NAN, [f32::INFINITY, 0.0], avail, tex);
        vp.pan_by(f32::NAN, f32::NEG_INFINITY, avail, tex);
        assert_eq!(vp, prev);

        vp.reset_fit();
        assert!(vp.fit_mode);
        assert_eq!(vp.pan, [0.0, 0.0]);

        // Guide mode cycles through all 4 modes back to None.
        let mut g = PreviewGuideMode::None;
        g = g.cycle();
        assert_eq!(g, PreviewGuideMode::RuleOfThirds);
        g = g.cycle();
        assert_eq!(g, PreviewGuideMode::SafeAreas);
        g = g.cycle();
        assert_eq!(g, PreviewGuideMode::CrosshairGrid);
        g = g.cycle();
        assert_eq!(g, PreviewGuideMode::None);

        // Handle drag + reset on PolyMatte restores default v1 = [0.2, 0.2].
        let mut app = StudioAppState::new_default();
        app.apply_workspace_template(WorkspaceTemplate::RotoMatte);
        assert!(app.pointer_down([0.20, 0.20], [0.05, 0.05]));
        assert!(app.pointer_motion([0.45, 0.35], [0.05, 0.05]));
        assert!(app.pointer_up());
        assert!(app.reset_handle_at([0.45, 0.35], [0.05, 0.05]));
        let node = app.selected_node_ref().expect("selected node");
        let v1 = node
            .params
            .get_point2d("v1", [0.2, 0.2], [0.0, 0.0], [1.0, 1.0]);
        assert!((f64::from(v1[0]) - 0.2).abs() < 1e-5);
        assert!((f64::from(v1[1]) - 0.2).abs() < 1e-5);
    }
}
