//! Optional zero-dependency runtime OpenGL 2.1 overlay drawer for `OfxInteractActionDraw`.
//!
//! Resolves OpenGL immediate-mode symbols dynamically ONLY if the host process has already
//! loaded `opengl32.dll` (Windows) or `libGL` (Unix). Headless, Vulkan-only, or mock hosts
//! incur zero link-time GL dependencies and cleanly skip drawing.

#![allow(unsafe_code)]

use core::ffi::{c_double, c_float, c_uint, c_void};

use bulldog_core::{
    HandleShape, OverlayDrawCmd, RectD, guide_ring_points, norm_to_canonical,
    subdivide_dashed_segment, unit_ring_points,
};

const GL_LINES: c_uint = 0x0001;
const GL_LINE_LOOP: c_uint = 0x0002;

#[derive(Clone, Copy)]
struct GlFns {
    gl_line_width: unsafe extern "system" fn(c_float),
    gl_color4f: unsafe extern "system" fn(c_float, c_float, c_float, c_float),
    gl_begin: unsafe extern "system" fn(c_uint),
    gl_end: unsafe extern "system" fn(),
    gl_vertex2d: unsafe extern "system" fn(c_double, c_double),
}

#[cfg(target_os = "windows")]
fn resolve_gl() -> Option<GlFns> {
    use core::ffi::c_char;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(module_name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const c_char) -> *mut c_void;
    }

    // SAFETY: `GetModuleHandleA` only queries whether the host process ALREADY loaded
    // `opengl32.dll`; it never loads a DLL or initializes a driver on headless hosts.
    let module = unsafe { GetModuleHandleA(c"opengl32.dll".as_ptr()) };
    if module.is_null() {
        return None;
    }

    let load = |name: &core::ffi::CStr| -> Option<*mut c_void> {
        // SAFETY: `module` is a non-null module handle and `name` is NUL-terminated ASCII.
        let p = unsafe { GetProcAddress(module, name.as_ptr()) };
        if p.is_null() { None } else { Some(p) }
    };

    // SAFETY: Exported OpenGL 1.1+ symbol signatures match the standard Win32 `stdcall` ABI.
    unsafe {
        Some(GlFns {
            gl_line_width: core::mem::transmute::<*mut c_void, unsafe extern "system" fn(c_float)>(
                load(c"glLineWidth")?,
            ),
            gl_color4f: core::mem::transmute::<
                *mut c_void,
                unsafe extern "system" fn(c_float, c_float, c_float, c_float),
            >(load(c"glColor4f")?),
            gl_begin: core::mem::transmute::<*mut c_void, unsafe extern "system" fn(c_uint)>(load(
                c"glBegin",
            )?),
            gl_end: core::mem::transmute::<*mut c_void, unsafe extern "system" fn()>(load(
                c"glEnd",
            )?),
            gl_vertex2d: core::mem::transmute::<
                *mut c_void,
                unsafe extern "system" fn(c_double, c_double),
            >(load(c"glVertex2d")?),
        })
    }
}

#[cfg(unix)]
fn resolve_gl() -> Option<GlFns> {
    use core::ffi::c_char;
    use core::ptr;

    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    let load = |name: &core::ffi::CStr| -> Option<*mut c_void> {
        // SAFETY: `RTLD_DEFAULT` (NULL on glibc) looks up symbols already loaded by the host.
        let p = unsafe { dlsym(ptr::null_mut(), name.as_ptr()) };
        if p.is_null() { None } else { Some(p) }
    };

    // SAFETY: Exported OpenGL 1.1+ symbol signatures match the standard C ABI on Unix.
    unsafe {
        Some(GlFns {
            gl_line_width: core::mem::transmute::<*mut c_void, unsafe extern "system" fn(c_float)>(
                load(c"glLineWidth")?,
            ),
            gl_color4f: core::mem::transmute::<
                *mut c_void,
                unsafe extern "system" fn(c_float, c_float, c_float, c_float),
            >(load(c"glColor4f")?),
            gl_begin: core::mem::transmute::<*mut c_void, unsafe extern "system" fn(c_uint)>(load(
                c"glBegin",
            )?),
            gl_end: core::mem::transmute::<*mut c_void, unsafe extern "system" fn()>(load(
                c"glEnd",
            )?),
            gl_vertex2d: core::mem::transmute::<
                *mut c_void,
                unsafe extern "system" fn(c_double, c_double),
            >(load(c"glVertex2d")?),
        })
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
fn resolve_gl() -> Option<GlFns> {
    None
}

/// Renders viewport overlay commands into the host's currently bound OpenFX GL context, if present.
pub(crate) fn draw_overlay_commands(cmds: &[OverlayDrawCmd], rod: RectD, pixel_scale: [f64; 2]) {
    if cmds.is_empty() || rod.width() <= 0.0 || rod.height() <= 0.0 {
        return;
    }
    let Some(gl) = resolve_gl() else {
        return;
    };

    let sx = pixel_scale[0].abs().max(0.25);
    let sy = pixel_scale[1].abs().max(0.25);
    let ring = unit_ring_points();
    let guide_ring = guide_ring_points();

    // SAFETY: OpenFX 1.4 guarantees a valid bound OpenGL context during `OfxInteractActionDraw`.
    unsafe {
        for cmd in cmds {
            match *cmd {
                OverlayDrawCmd::Line {
                    a,
                    b,
                    color,
                    dashed,
                    width_px,
                } => {
                    // Subtle dark shadow outline beneath the line for readability over bright footage.
                    (gl.gl_line_width)((width_px + 2.0).clamp(1.0, 6.0));
                    (gl.gl_color4f)(0.0, 0.0, 0.0, color[3] * 0.65);
                    draw_line_impl(&gl, a, b, dashed, rod);

                    (gl.gl_line_width)(width_px.clamp(1.0, 4.0));
                    (gl.gl_color4f)(color[0], color[1], color[2], color[3]);
                    draw_line_impl(&gl, a, b, dashed, rod);
                }
                OverlayDrawCmd::Circle {
                    center,
                    radius,
                    color,
                    dashed,
                    width_px,
                } => {
                    (gl.gl_line_width)((width_px + 2.0).clamp(1.0, 6.0));
                    (gl.gl_color4f)(0.0, 0.0, 0.0, color[3] * 0.65);
                    draw_circle_impl(&gl, center, radius, dashed, rod, &guide_ring);

                    (gl.gl_line_width)(width_px.clamp(1.0, 4.0));
                    (gl.gl_color4f)(color[0], color[1], color[2], color[3]);
                    draw_circle_impl(&gl, center, radius, dashed, rod, &guide_ring);
                }
                OverlayDrawCmd::Handle {
                    pos,
                    radius_px,
                    color,
                    shape,
                    hovered,
                    active,
                } => {
                    let boost = if active {
                        1.35
                    } else if hovered {
                        1.18
                    } else {
                        1.0
                    };
                    let rx = f64::from(radius_px * boost) * sx;
                    let ry = f64::from(radius_px * boost) * sy;
                    let c = norm_to_canonical(f64::from(pos[0]), f64::from(pos[1]), rod);

                    let draw_col = if active {
                        [1.0, 0.96, 0.25, 1.0]
                    } else if hovered {
                        [1.0, 1.0, 1.0, 1.0]
                    } else {
                        color
                    };

                    (gl.gl_line_width)(3.2);
                    (gl.gl_color4f)(0.0, 0.0, 0.0, 0.75);
                    draw_handle_shape(&gl, c, rx, ry, shape, &ring);

                    (gl.gl_line_width)(1.8);
                    (gl.gl_color4f)(draw_col[0], draw_col[1], draw_col[2], draw_col[3]);
                    draw_handle_shape(&gl, c, rx, ry, shape, &ring);
                }
            }
        }
    }
}

unsafe fn draw_line_impl(gl: &GlFns, a: [f32; 2], b: [f32; 2], dashed: bool, rod: RectD) {
    // SAFETY: Caller guarantees active GL context inside `OfxInteractActionDraw`.
    unsafe {
        (gl.gl_begin)(GL_LINES);
        if dashed {
            for (p0, p1) in subdivide_dashed_segment(a, b, 14) {
                let c0 = norm_to_canonical(f64::from(p0[0]), f64::from(p0[1]), rod);
                let c1 = norm_to_canonical(f64::from(p1[0]), f64::from(p1[1]), rod);
                (gl.gl_vertex2d)(c0[0], c0[1]);
                (gl.gl_vertex2d)(c1[0], c1[1]);
            }
        } else {
            let c0 = norm_to_canonical(f64::from(a[0]), f64::from(a[1]), rod);
            let c1 = norm_to_canonical(f64::from(b[0]), f64::from(b[1]), rod);
            (gl.gl_vertex2d)(c0[0], c0[1]);
            (gl.gl_vertex2d)(c1[0], c1[1]);
        }
        (gl.gl_end)();
    }
}

unsafe fn draw_circle_impl(
    gl: &GlFns,
    center: [f32; 2],
    radius: [f32; 2],
    dashed: bool,
    rod: RectD,
    ring: &[[f32; 2]; 36],
) {
    // SAFETY: Caller guarantees active GL context inside `OfxInteractActionDraw`.
    unsafe {
        if dashed {
            (gl.gl_begin)(GL_LINES);
            for i in (0..ring.len()).step_by(2) {
                if let (Some(p0), Some(p1)) = (ring.get(i), ring.get((i + 1) % ring.len())) {
                    let c0 = norm_to_canonical(
                        f64::from(center[0] + p0[0] * radius[0]),
                        f64::from(center[1] + p0[1] * radius[1]),
                        rod,
                    );
                    let c1 = norm_to_canonical(
                        f64::from(center[0] + p1[0] * radius[0]),
                        f64::from(center[1] + p1[1] * radius[1]),
                        rod,
                    );
                    (gl.gl_vertex2d)(c0[0], c0[1]);
                    (gl.gl_vertex2d)(c1[0], c1[1]);
                }
            }
            (gl.gl_end)();
        } else {
            (gl.gl_begin)(GL_LINE_LOOP);
            for pt in ring {
                let c = norm_to_canonical(
                    f64::from(center[0] + pt[0] * radius[0]),
                    f64::from(center[1] + pt[1] * radius[1]),
                    rod,
                );
                (gl.gl_vertex2d)(c[0], c[1]);
            }
            (gl.gl_end)();
        }
    }
}

unsafe fn draw_handle_shape(
    gl: &GlFns,
    c: [f64; 2],
    rx: f64,
    ry: f64,
    shape: HandleShape,
    ring: &[[f32; 2]; 16],
) {
    // SAFETY: Caller guarantees active GL context inside `OfxInteractActionDraw`.
    unsafe {
        match shape {
            HandleShape::Circle => {
                (gl.gl_begin)(GL_LINE_LOOP);
                for pt in ring {
                    (gl.gl_vertex2d)(c[0] + f64::from(pt[0]) * rx, c[1] + f64::from(pt[1]) * ry);
                }
                (gl.gl_end)();
            }
            HandleShape::Diamond => {
                (gl.gl_begin)(GL_LINE_LOOP);
                (gl.gl_vertex2d)(c[0], c[1] + ry);
                (gl.gl_vertex2d)(c[0] + rx, c[1]);
                (gl.gl_vertex2d)(c[0], c[1] - ry);
                (gl.gl_vertex2d)(c[0] - rx, c[1]);
                (gl.gl_end)();
            }
            HandleShape::Square => {
                (gl.gl_begin)(GL_LINE_LOOP);
                (gl.gl_vertex2d)(c[0] - rx, c[1] - ry);
                (gl.gl_vertex2d)(c[0] + rx, c[1] - ry);
                (gl.gl_vertex2d)(c[0] + rx, c[1] + ry);
                (gl.gl_vertex2d)(c[0] - rx, c[1] + ry);
                (gl.gl_end)();
            }
            HandleShape::Crosshair => {
                (gl.gl_begin)(GL_LINES);
                (gl.gl_vertex2d)(c[0] - rx * 1.25, c[1]);
                (gl.gl_vertex2d)(c[0] + rx * 1.25, c[1]);
                (gl.gl_vertex2d)(c[0], c[1] - ry * 1.25);
                (gl.gl_vertex2d)(c[0], c[1] + ry * 1.25);
                (gl.gl_end)();
            }
            HandleShape::Rotate => {
                (gl.gl_begin)(GL_LINE_LOOP);
                for pt in ring {
                    (gl.gl_vertex2d)(
                        c[0] + f64::from(pt[0]) * rx * 0.9,
                        c[1] + f64::from(pt[1]) * ry * 0.9,
                    );
                }
                (gl.gl_end)();
                (gl.gl_begin)(GL_LINES);
                (gl.gl_vertex2d)(c[0] - rx * 1.35, c[1]);
                (gl.gl_vertex2d)(c[0] - rx * 0.9, c[1]);
                (gl.gl_vertex2d)(c[0] + rx * 0.9, c[1]);
                (gl.gl_vertex2d)(c[0] + rx * 1.35, c[1]);
                (gl.gl_vertex2d)(c[0], c[1] - ry * 1.35);
                (gl.gl_vertex2d)(c[0], c[1] - ry * 0.9);
                (gl.gl_vertex2d)(c[0], c[1] + ry * 0.9);
                (gl.gl_vertex2d)(c[0], c[1] + ry * 1.35);
                (gl.gl_end)();
            }
            HandleShape::Move => {
                (gl.gl_begin)(GL_LINE_LOOP);
                (gl.gl_vertex2d)(c[0], c[1] + ry * 0.65);
                (gl.gl_vertex2d)(c[0] + rx * 0.65, c[1]);
                (gl.gl_vertex2d)(c[0], c[1] - ry * 0.65);
                (gl.gl_vertex2d)(c[0] - rx * 0.65, c[1]);
                (gl.gl_end)();
                (gl.gl_begin)(GL_LINES);
                (gl.gl_vertex2d)(c[0] - rx * 1.35, c[1]);
                (gl.gl_vertex2d)(c[0] + rx * 1.35, c[1]);
                (gl.gl_vertex2d)(c[0], c[1] - ry * 1.35);
                (gl.gl_vertex2d)(c[0], c[1] + ry * 1.35);
                (gl.gl_end)();
            }
        }
    }
}
