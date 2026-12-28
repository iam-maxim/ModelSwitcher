//! Main window lifecycle, menu-bar tray, and persisted window geometry.

mod geometry;
mod misc;
mod tray;

pub(crate) use misc::open_path;
pub use geometry::{
    restore_main_position, save_main_position,
};
pub use misc::{open_backup_directory, open_log_directory};
#[cfg(target_os = "macos")]
pub use misc::set_dock_icon_visible;
pub use tray::{apply_silent_start, refresh_tray_menu, setup_tray};
#[cfg(target_os = "macos")]
pub use tray::{refresh_widget_menu, show_main_window};
