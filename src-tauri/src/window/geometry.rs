//! Persisted main window geometry.

use crate::settings::{get_setting, set_setting};
use crate::state::{self, AppState};
use tauri::Manager;

// ---------- Window geometry (saved positions) ----------

/// Persist the window's position in *logical* pixels under `x_key`/`y_key`.
/// Saving raw physical values breaks restore on scaled (Retina) displays, so
/// the main window uses logical coordinates.
fn save_geometry(win: &tauri::Window, x_key: &str, y_key: &str) {
    // Window events (Focused/CloseRequested) can fire before `setup()` runs
    // `app.manage()` on macOS (tao activates windows during
    // applicationDidFinishLaunching). Managed state is absent then; skipping
    // the save is safe — setup() restores/creates windows right after.
    let Some(state) = win.try_state::<AppState>() else {
        return;
    };
    if let Ok(p) = win.outer_position() {
        let scale = win.scale_factor().unwrap_or(1.0);
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let lx = p.x as f64 / scale;
        let ly = p.y as f64 / scale;
        if lx.is_finite() && ly.is_finite() {
            let _ = set_setting(state.inner(), x_key, &format!("{:.1}", lx));
            let _ = set_setting(state.inner(), y_key, &format!("{:.1}", ly));
        }
    }
}

pub fn save_main_position(win: &tauri::Window) {
    save_geometry(win, "mainPosX", "mainPosY");
}

/// Resolve a saved position into logical coordinates and whether it still
/// lands on a connected monitor. Values far outside the primary display's
/// bounds are treated as stale *physical* pixels from older builds.
pub(super) fn resolve_saved_position(
    app: &tauri::AppHandle,
    state: &state::AppInner,
    x_key: &str,
    y_key: &str,
) -> Option<(f64, f64, bool)> {
    let (Some(raw_x), Some(raw_y)) = (
        get_setting(state, x_key).and_then(|v| v.parse::<f64>().ok()),
        get_setting(state, y_key).and_then(|v| v.parse::<f64>().ok()),
    ) else {
        return None;
    };
    if !raw_x.is_finite() || !raw_y.is_finite() {
        return None;
    }
    let monitors = app.available_monitors().unwrap_or_default();
    let is_on_any_monitor = |x: f64, y: f64| {
        monitors.iter().any(|m| {
            let p = m.position().to_logical::<f64>(m.scale_factor());
            let s = m.size().to_logical::<f64>(m.scale_factor());
            x >= p.x && y >= p.y && x <= p.x + s.width - 1.0 && y <= p.y + s.height - 1.0
        })
    };

    // First check raw saved coordinates directly against all connected displays
    // so valid logical positions on secondary monitors to the right/below a
    // Retina primary display are never misclassified as legacy physical pixels.
    if is_on_any_monitor(raw_x, raw_y) {
        return Some((raw_x, raw_y, true));
    }

    let primary = app.primary_monitor().ok().flatten();
    let (pw, ph) = primary
        .as_ref()
        .map(|m| {
            let s = m.size().to_logical::<f64>(m.scale_factor());
            (s.width, s.height)
        })
        .unwrap_or((1920.0, 1080.0));
    let scale = primary.map(|m| m.scale_factor()).unwrap_or(1.0);
    let looks_physical = raw_x > pw * 1.5 || raw_y > ph * 1.5;
    let (x, y) = if looks_physical {
        (raw_x / scale, raw_y / scale)
    } else {
        (raw_x, raw_y)
    };
    let on_screen = is_on_any_monitor(x, y);
    Some((x, y, on_screen))
}

/// Restore the main window's saved position. Off-screen points keep the
/// default placement, which is always reachable.
fn restore_geometry(app: &tauri::AppHandle, win: &tauri::WebviewWindow, x_key: &str, y_key: &str) {
    // Same pre-`manage()` window: nothing saved to restore from yet.
    let Some(state) = win.try_state::<AppState>() else {
        return;
    };
    let Some((x, y, on_screen)) = resolve_saved_position(app, state.inner(), x_key, y_key) else {
        return; // No saved position: keep the default placement.
    };
    if on_screen {
        let _ = win.set_position(tauri::LogicalPosition::new(x, y));
    }
}

/// Startup: restore the main window's saved position. Off-screen saved points
/// keep the default placement (centered), which is always sane.
pub fn restore_main_position(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        restore_geometry(app, &w, "mainPosX", "mainPosY");
    }
}
