use crate::window;

#[tauri::command]
pub(crate) fn open_log_directory() -> String {
    window::open_log_directory()
}

#[tauri::command]
pub(crate) fn open_backup_directory() -> String {
    window::open_backup_directory()
}
