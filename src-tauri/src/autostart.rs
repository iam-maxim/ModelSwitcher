//! Cross-platform login-item registration ("开机自动启动").
//!
//! - macOS: Prefers `SMAppService.mainAppService` (macOS 13+). When unsigned /
//!   ad-hoc builds or system BTM policies reject registration with EPERM
//!   (`code = 1`) / invalid signature / unavailable, falls back cleanly to an
//!   atomically serialized `~/Library/LaunchAgents/com.agent.model.switcher.plist`
//!   (using Foundation `NSPropertyListSerialization`, never hand-built XML).
//!   Never runs `launchctl unload/bootout` on the running process's label.
//! - Windows: Uses `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` with
//!   verbatim-prefix normalization, `StartupApproved\Run` cleanup, idempotent
//!   query-before-delete, and safe command output decoding.
//! - Linux: Writes `<config>/autostart/modelswitcher.desktop` atomically,
//!   preferring `$APPIMAGE` over temporary `/tmp/.mount_*` paths.

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterAction {
    Success,
    FallbackToLaunchAgent,
    DeniedByUser,
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_translocated_path(path: &str) -> bool {
    path.contains("/AppTranslocation/")
}

/// Classify the result of `SMAppService.mainAppService registerAndReturnError:`.
///
/// Status codes from `SMAppServiceStatus`:
/// `0 = NotRegistered`, `1 = Enabled`, `2 = RequiresApproval`, `3 = NotFound`.
#[cfg(any(target_os = "macos", test))]
fn classify_smapp_register_rc(rc: i32, status_after: i32) -> RegisterAction {
    // kSMErrorAlreadyRegistered (12; legacy alias -69880) or system reports Enabled.
    if rc == 0 || rc == 12 || rc == -69880 || status_after == 1 {
        return RegisterAction::Success;
    }
    // kSMErrorLaunchDeniedByUser (11) or system explicitly requires user approval.
    if rc == 11 || status_after == 2 {
        return RegisterAction::DeniedByUser;
    }
    // EPERM (1), InvalidSignature (3), AuthorizationFailure (4), ToolNotValid (5),
    // ServiceUnavailable (7), macOS < 13 (-12500), ObjC exception (-12501), or any
    // other registration error -> fall back to per-user LaunchAgent plist.
    RegisterAction::FallbackToLaunchAgent
}

/// Whether an `SMAppService.unregisterAndReturnError:` result can be treated as
/// cleanly disabled (already missing, user-managed, or status is no longer Enabled).
#[cfg(any(target_os = "macos", test))]
fn is_smapp_unregister_benign(rc: i32, status_after: i32) -> bool {
    if rc == 0 || rc == 6 || rc == -69879 || rc == 2 || rc == -102 {
        return true;
    }
    status_after != 1
}

/// Strip Windows verbatim prefixes (`\\?\UNC\`, `\\?\`) and reject unsafe chars.
#[cfg(any(target_os = "windows", test))]
fn normalize_windows_exe_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("可执行文件路径为空".to_string());
    }
    if trimmed.contains('"')
        || trimmed.contains('\r')
        || trimmed.contains('\n')
        || trimmed.contains('\0')
    {
        return Err("可执行文件路径包含非法字符".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        return Ok(format!(r"\\{}", rest));
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        return Ok(rest.to_string());
    }
    Ok(trimmed.to_string())
}

/// Decode `reg.exe` error output safely without emitting mojibake on GBK consoles.
#[cfg(any(target_os = "windows", test))]
fn decode_windows_cmd_output(stderr: &[u8], stdout: &[u8], code: Option<i32>) -> String {
    if let Ok(s) = std::str::from_utf8(stderr) {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Ok(s) = std::str::from_utf8(stdout) {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    match code {
        Some(c) => format!("操作失败（退出码 {}，可能受权限或安全软件限制）", c),
        None => "操作被系统中断（可能受权限或安全软件限制）".to_string(),
    }
}

/// Prefer `$APPIMAGE` when running from an AppImage bundle so login items
/// survive reboot (when `/tmp/.mount_*` is gone).
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn resolve_linux_autostart_exe(
    appimage_env: Option<&str>,
    current_exe: &std::path::Path,
) -> Result<String, String> {
    let candidate = match appimage_env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) if std::path::Path::new(p).exists() => p.to_string(),
        _ => current_exe.to_string_lossy().into_owned(),
    };
    if candidate.is_empty()
        || candidate.contains('\n')
        || candidate.contains('\r')
        || candidate.contains('\0')
    {
        return Err("可执行文件路径包含非法换行或空字符".to_string());
    }
    Ok(candidate)
}

/// Register or remove the app from the OS login-item list.
/// Mirrors the "开机自动启动" switch in Settings.
pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        return set_launch_at_login_windows(enabled);
    }

    #[cfg(target_os = "macos")]
    {
        return set_launch_at_login_macos(enabled);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return set_launch_at_login_linux(enabled);
    }

    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(target_os = "windows")]
fn set_launch_at_login_windows(enabled: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED_KEY: &str =
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const VALUE_NAME: &str = "ModelSwitcher";

    let reg_exe = std::env::var_os("SystemRoot")
        .map(|r| std::path::PathBuf::from(r).join("System32").join("reg.exe"))
        .unwrap_or_else(|| std::path::PathBuf::from("reg"));

    if enabled {
        let exe_raw = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {}", e))?;
        let exe = normalize_windows_exe_path(&exe_raw.to_string_lossy())?;
        let out = std::process::Command::new(&reg_exe)
            .args(["add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d"])
            .arg(format!("\"{}\"", exe))
            .arg("/f")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("调用 reg.exe 失败: {}", e))?;
        if !out.status.success() {
            return Err(decode_windows_cmd_output(
                &out.stderr,
                &out.stdout,
                out.status.code(),
            ));
        }
        // Best-effort: clear any prior Task Manager disabled flag.
        let _ = std::process::Command::new(&reg_exe)
            .args(["delete", APPROVED_KEY, "/v", VALUE_NAME, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        return Ok(());
    }

    // Idempotent disable: query first so missing values are treated as success,
    // while genuine permission/policy delete failures are surfaced.
    let query = std::process::Command::new(&reg_exe)
        .args(["query", RUN_KEY, "/v", VALUE_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("查询启动项失败: {}", e))?;
    if !query.status.success() {
        return Ok(());
    }
    let out = std::process::Command::new(&reg_exe)
        .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("调用 reg.exe 失败: {}", e))?;
    if !out.status.success() {
        return Err(decode_windows_cmd_output(
            &out.stderr,
            &out.stdout,
            out.status.code(),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
const MACOS_LAUNCH_AGENT_LABEL: &str = "com.agent.model.switcher";

#[cfg(target_os = "macos")]
fn macos_launch_agent_path() -> Option<std::path::PathBuf> {
    dirs::home_dir()
        .map(|h| h.join("Library/LaunchAgents").join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist")))
}

/// Remove the fallback LaunchAgent plist file ONLY (never call `launchctl
/// unload/bootout`, which would terminate the currently running app process).
#[cfg(target_os = "macos")]
fn remove_launch_agent_plist_file() -> Result<(), String> {
    let Some(path) = macos_launch_agent_path() else {
        return Ok(());
    };
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("删除 LaunchAgent 配置失败（{}）: {}", path.display(), e)),
    }
}

#[cfg(target_os = "macos")]
fn write_launch_agent_plist_fallback(exe_path: &str) -> Result<(), String> {
    use std::ffi::CString;
    let path = macos_launch_agent_path()
        .ok_or_else(|| "无法定位用户主目录以写入 LaunchAgent".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建 LaunchAgents 目录失败: {}", e))?;
    }
    let c_path =
        CString::new(path.to_string_lossy().as_bytes()).map_err(|_| "LaunchAgent 路径无效".to_string())?;
    let c_label = CString::new(MACOS_LAUNCH_AGENT_LABEL).map_err(|_| "Label 无效".to_string())?;
    let c_exe = CString::new(exe_path).map_err(|_| "可执行文件路径无效".to_string())?;
    let mut err_buf = [0u8; 512];
    let rc = unsafe {
        smapp_write_launch_agent_plist(
            c_path.as_ptr(),
            c_label.as_ptr(),
            c_exe.as_ptr(),
            err_buf.as_mut_ptr().cast(),
            err_buf.len(),
        )
    };
    if rc != 0 {
        let detail = c_buf_to_string(&err_buf);
        return Err(if detail.is_empty() {
            format!("写入 LaunchAgent 配置失败（code {}）", rc)
        } else {
            format!("写入 LaunchAgent 配置失败: {}", detail)
        });
    }
    // Best-effort: clear any prior disabled override in launchd without loading
    // or starting a duplicate instance immediately.
    if let Ok(uid_out) = std::process::Command::new("/usr/bin/id").arg("-u").output() {
        if uid_out.status.success() {
            let uid = String::from_utf8_lossy(&uid_out.stdout).trim().to_string();
            if !uid.is_empty() {
                let target = format!("gui/{}/{}", uid, MACOS_LAUNCH_AGENT_LABEL);
                let _ = std::process::Command::new("/bin/launchctl")
                    .args(["enable", &target])
                    .output();
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn set_launch_at_login_macos(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {}", e))?;
        let exe_str = exe.to_string_lossy();
        if is_macos_translocated_path(&exe_str) {
            return Err("当前应用正在临时只读路径运行，请先将 ModelSwitcher 拖入「应用程序」文件夹后再开启开机自启".to_string());
        }

        // If already registered and enabled in SMAppService, keep it and clean any fallback plist.
        let initial_status = unsafe { smapp_main_status() };
        if initial_status == 1 {
            let _ = remove_launch_agent_plist_file();
            return Ok(());
        }

        let mut err_buf = [0u8; 512];
        let rc = unsafe { smapp_main_register_detail(err_buf.as_mut_ptr().cast(), err_buf.len()) };
        let status_after = unsafe { smapp_main_status() };
        let detail = c_buf_to_string(&err_buf);
        match classify_smapp_register_rc(rc, status_after) {
            RegisterAction::Success => {
                let _ = remove_launch_agent_plist_file();
                Ok(())
            }
            RegisterAction::DeniedByUser => {
                crate::logger::warn(
                    "modelswitcher.autostart",
                    &format!("SMAppService 注册被系统拒绝（需用户批准）: rc={} status={} {}", rc, status_after, detail),
                );
                Err("请在「系统设置 → 通用 → 登录项与扩展」中允许 ModelSwitcher 开机启动".to_string())
            }
            RegisterAction::FallbackToLaunchAgent => {
                crate::logger::warn(
                    "modelswitcher.autostart",
                    &format!(
                        "SMAppService 注册失败（rc={} status={} {}），降级写入 LaunchAgent plist",
                        rc, status_after, detail
                    ),
                );
                write_launch_agent_plist_fallback(&exe_str)
            }
        }
    } else {
        // Always remove fallback LaunchAgent plist first (never launchctl unload).
        remove_launch_agent_plist_file()?;

        // Check SMAppService status before unregistering so NotRegistered/NotFound
        // never triggers a spurious EPERM (code 1) error.
        let status = unsafe { smapp_main_status() };
        if status == 0 || status == 3 || status < 0 {
            return Ok(());
        }

        let mut err_buf = [0u8; 512];
        let rc = unsafe { smapp_main_unregister_detail(err_buf.as_mut_ptr().cast(), err_buf.len()) };
        let status_after = unsafe { smapp_main_status() };
        if is_smapp_unregister_benign(rc, status_after) {
            return Ok(());
        }
        let detail = c_buf_to_string(&err_buf);
        crate::logger::warn(
            "modelswitcher.autostart",
            &format!(
                "SMAppService 注销失败: rc={} status_after={} {}",
                rc, status_after, detail
            ),
        );
        Err("无法关闭开机启动，请前往「系统设置 → 通用 → 登录项与扩展」手动关闭 ModelSwitcher".to_string())
    }
}

#[cfg(target_os = "macos")]
fn c_buf_to_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn set_launch_at_login_linux(enabled: bool) -> Result<(), String> {
    let config_dir = dirs::config_dir()
        .ok_or_else(|| "无法定位用户配置目录（XDG_CONFIG_HOME / HOME 未设置）".to_string())?;
    let path = config_dir.join("autostart/modelswitcher.desktop");
    if !enabled {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("删除开机启动项失败（{}）: {}", path.display(), e)),
        };
    }
    let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {}", e))?;
    let appimage_env = std::env::var("APPIMAGE").ok();
    let exe_str = resolve_linux_autostart_exe(appimage_env.as_deref(), &exe)?;
    let escaped_exe = escape_desktop_exec_arg(&exe_str);
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=ModelSwitcher\nExec=\"{}\"\nTryExec={}\nTerminal=false\nStartupNotify=false\nX-GNOME-Autostart-enabled=true\n",
        escaped_exe, exe_str
    );
    crate::util::write_atomic(&path, desktop.as_bytes())
        .map_err(|e| format!("写入开机启动项失败（{}）: {}", path.display(), e))?;
    Ok(())
}

/// Escape an argument for use inside double quotes in a Freedesktop `.desktop` `Exec` entry.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn escape_desktop_exec_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    for ch in arg.chars() {
        match ch {
            // Desktop-entry string escaping + Exec double-quote escaping.
            '\\' => out.push_str("\\\\\\\\"),
            '"' => out.push_str("\\\\\""),
            '`' => out.push_str("\\\\`"),
            '$' => out.push_str("\\\\$"),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out
}

// SMAppService 桥接（build.rs 编译 macos-native/smapp.m 生成 libsmapp.a）。
#[cfg(target_os = "macos")]
extern "C" {
    fn smapp_main_status() -> i32;
    fn smapp_main_register_detail(err_buf: *mut std::ffi::c_char, err_cap: usize) -> i32;
    fn smapp_main_unregister_detail(err_buf: *mut std::ffi::c_char, err_cap: usize) -> i32;
    fn smapp_write_launch_agent_plist(
        plist_path: *const std::ffi::c_char,
        label: *const std::ffi::c_char,
        exe_path: *const std::ffi::c_char,
        err_buf: *mut std::ffi::c_char,
        err_cap: usize,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_desktop_exec_special_chars() {
        assert_eq!(
            escape_desktop_exec_arg("/opt/my$app/`x`/%u/\"bin\"\\a"),
            "/opt/my\\\\$app/\\\\`x\\\\`/%%u/\\\\\"bin\\\\\"\\\\\\\\a"
        );
    }

    #[test]
    fn macos_smapp_classification_and_translocation_guards() {
        assert!(is_macos_translocated_path(
            "/private/var/folders/xx/T/AppTranslocation/UUID/d/ModelSwitcher.app/Contents/MacOS/ModelSwitcher"
        ));
        assert!(!is_macos_translocated_path(
            "/Applications/ModelSwitcher.app/Contents/MacOS/ModelSwitcher"
        ));

        assert_eq!(classify_smapp_register_rc(0, 1), RegisterAction::Success);
        assert_eq!(classify_smapp_register_rc(12, 1), RegisterAction::Success);
        assert_eq!(classify_smapp_register_rc(1, 1), RegisterAction::Success);
        assert_eq!(classify_smapp_register_rc(11, 0), RegisterAction::DeniedByUser);
        assert_eq!(classify_smapp_register_rc(1, 2), RegisterAction::DeniedByUser);
        assert_eq!(
            classify_smapp_register_rc(1, 0),
            RegisterAction::FallbackToLaunchAgent
        );
        assert_eq!(
            classify_smapp_register_rc(3, 0),
            RegisterAction::FallbackToLaunchAgent
        );
        assert_eq!(
            classify_smapp_register_rc(-12500, -12500),
            RegisterAction::FallbackToLaunchAgent
        );

        assert!(is_smapp_unregister_benign(0, 0));
        assert!(is_smapp_unregister_benign(6, 0));
        assert!(is_smapp_unregister_benign(1, 0));
        assert!(is_smapp_unregister_benign(1, 3));
        assert!(is_smapp_unregister_benign(-102, 1));
        assert!(!is_smapp_unregister_benign(1, 1));
    }

    #[test]
    fn windows_exe_path_normalization_strips_verbatim_prefix_and_rejects_bad_chars() {
        assert_eq!(
            normalize_windows_exe_path(r"\\?\C:\Program Files\ModelSwitcher.exe").unwrap(),
            r"C:\Program Files\ModelSwitcher.exe"
        );
        assert_eq!(
            normalize_windows_exe_path(r"\\?\UNC\server\share\ModelSwitcher.exe").unwrap(),
            r"\\server\share\ModelSwitcher.exe"
        );
        assert!(normalize_windows_exe_path("").is_err());
        assert!(normalize_windows_exe_path("C:\\bad\"path.exe").is_err());
        assert!(normalize_windows_exe_path("C:\\bad\npath.exe").is_err());
        assert!(decode_windows_cmd_output(&[0xFF, 0xFE], &[], Some(5)).contains("5"));
    }

    #[test]
    fn linux_autostart_prefers_existing_appimage_over_mount_exe() {
        let tmp = std::env::temp_dir().join(format!("ms_appimage_{}", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, b"fake").unwrap();
        let resolved = resolve_linux_autostart_exe(
            Some(&tmp.to_string_lossy()),
            std::path::Path::new("/tmp/.mount_abc/usr/bin/ModelSwitcher"),
        )
        .unwrap();
        assert_eq!(resolved, tmp.to_string_lossy());
        let _ = std::fs::remove_file(&tmp);

        let fallback = resolve_linux_autostart_exe(
            Some("/nonexistent/ModelSwitcher.AppImage"),
            std::path::Path::new("/usr/bin/ModelSwitcher"),
        )
        .unwrap();
        assert_eq!(fallback, "/usr/bin/ModelSwitcher");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_launch_agent_plist_is_valid_xml() {
        use std::ffi::CString;
        let tmp = std::env::temp_dir().join(format!("ms_plist_{}.plist", uuid::Uuid::new_v4()));
        let c_path = CString::new(tmp.to_string_lossy().as_bytes()).unwrap();
        let c_label = CString::new(MACOS_LAUNCH_AGENT_LABEL).unwrap();
        let c_exe = CString::new("/Applications/ModelSwitcher.app/Contents/MacOS/ModelSwitcher").unwrap();
        let mut err = [0u8; 512];
        let rc = unsafe {
            smapp_write_launch_agent_plist(
                c_path.as_ptr(),
                c_label.as_ptr(),
                c_exe.as_ptr(),
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        assert_eq!(rc, 0, "err={}", c_buf_to_string(&err));
        let content = std::fs::read_to_string(&tmp).unwrap();
        assert!(content.contains(MACOS_LAUNCH_AGENT_LABEL));
        assert!(content.contains("/Applications/ModelSwitcher.app/Contents/MacOS/ModelSwitcher"));
        let lint = std::process::Command::new("/usr/bin/plutil")
            .args(["-lint", &tmp.to_string_lossy()])
            .status()
            .unwrap();
        assert!(lint.success());
        let _ = std::fs::remove_file(&tmp);
    }
}
