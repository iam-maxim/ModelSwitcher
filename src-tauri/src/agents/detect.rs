//! Strict local Agent installation detection (executable commands and app payloads).

use std::env;
use std::path::{Path, PathBuf};

fn is_executable_file(path: PathBuf) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 检查可执行命令是否存在于 PATH 或常见安装目录，避免 GUI 应用继承的 PATH 不完整。
pub fn command_exists(command: &str) -> bool {
    command_path(command).is_some()
}

pub fn command_path(command: &str) -> Option<PathBuf> {
    let mut dirs = vec![];
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path));
    }
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.extend([
            home.join(".local/bin"),
            home.join(".bun/bin"),
            home.join(".npm-global/bin"),
            home.join(".grok/bin"),
            home.join(".kimi-code/bin"),
            home.join(".mimocode/bin"),
            home.join(".opencode/bin"),
            home.join(".stepcode/bin"),
            home.join("bin"),
            home.join(".volta/bin"),
            home.join(".asdf/shims"),
        ]);
        if let Ok(entries) = std::fs::read_dir(home.join(".nvm/versions/node")) {
            for entry in entries.flatten() {
                dirs.push(entry.path().join("bin"));
            }
        }
    }
    if let Some(profile) = env::var_os("USERPROFILE") {
        let profile = PathBuf::from(profile);
        dirs.extend([
            profile.join(".local/bin"),
            profile.join(".bun/bin"),
            profile.join("AppData/Roaming/npm"),
            profile.join(".cargo/bin"),
            profile.join("scoop/shims"),
            profile.join(".grok/bin"),
            profile.join(".kimi-code/bin"),
            profile.join(".mimocode/bin"),
            profile.join(".opencode/bin"),
            profile.join(".stepcode/bin"),
            profile.join("bin"),
            profile.join(".volta/bin"),
            profile.join(".asdf/shims"),
        ]);
    }
    if let Some(scoop) = env::var_os("SCOOP") {
        dirs.push(PathBuf::from(scoop).join("shims"));
    }
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let local_app_data = PathBuf::from(local_app_data);
        dirs.push(local_app_data.join("Microsoft/WinGet/Links"));
        dirs.push(local_app_data.join("qwen-code/bin"));
    }
    if let Some(choco) = env::var_os("ChocolateyInstall") {
        dirs.push(PathBuf::from(choco).join("bin"));
    } else if let Some(program_data) = env::var_os("ProgramData") {
        dirs.push(PathBuf::from(program_data).join("chocolatey/bin"));
    }
    for key in ["GROK_BIN_DIR", "KIMI_INSTALL_DIR", "MIMOCODE_INSTALL_DIR"] {
        if let Some(dir) = env::var_os(key) {
            if dir.is_empty() {
                continue;
            }
            let dir = PathBuf::from(dir);
            dirs.push(if key == "KIMI_INSTALL_DIR" {
                dir.join("bin")
            } else {
                dir
            });
        }
    }
    dirs.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/local/bin"),
    ]);
    dirs.iter()
        .find_map(|dir| command_path_in_dir(command, dir))
}

fn command_path_in_dir(command: &str, dir: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        ["exe", "cmd", "bat", "ps1"].iter().find_map(|ext| {
            let path = dir.join(format!("{command}.{ext}"));
            is_executable_file(path.clone()).then_some(path)
        })
    } else {
        let path = dir.join(command);
        is_executable_file(path.clone()).then_some(path)
    }
}

#[cfg(target_os = "macos")]
fn application_executable(names: &[&str]) -> Option<PathBuf> {
    let mut roots = vec![PathBuf::from("/Applications")];
    if let Some(home) = env::var_os("HOME") {
        roots.push(PathBuf::from(home).join("Applications"));
    }
    names.iter().find_map(|name| {
        roots.iter().find_map(|root| {
            let macos = root.join(format!("{name}.app/Contents/MacOS"));
            std::fs::read_dir(macos).ok().and_then(|entries| {
                entries.flatten().find_map(|entry| {
                    let path = entry.path();
                    is_executable_file(path.clone()).then_some(path)
                })
            })
        })
    })
}

pub async fn installed_version(agent_id: &str) -> Option<String> {
    if agent_id == "antigravity" {
        #[cfg(target_os = "macos")]
        let gui_plist =
            application_executable(&["Antigravity"]).and_then(|path| bundle_info_plist(&path));
        #[cfg(target_os = "macos")]
        let gui = if let Some(plist) = gui_plist {
            plist_version(&plist).await
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let gui = None;
        let cli = if let Some(path) = command_path("agy") {
            command_version(&path).await
        } else {
            None
        };
        return combine_versions(gui, cli);
    }
    let single = std::slice::from_ref(&agent_id);
    let (commands, apps): (&[&str], &[&str]) = match agent_id {
        "claude-desktop" => (&[], &["Claude"]),
        "codex" => (&["codex"], &["Codex", "ChatGPT"]),
        "grok-build" => (&["grok"], &[]),
        "pi" => (&["pi"], &["Pi Agent", "Pi Desktop", "pi-desktop"]),
        "mimocode" => (&["mimo"], &[]),
        "zcode" => (&["zcode"], &["ZCode"]),
        "dsh" => (&["dsh"], &["DeepSeek Harness"]),
        "opencode" => (&["opencode"], &["OpenCode"]),
        "claude" | "codebuddy" | "kimi" | "omp" | "qwen" => (single, &[]),
        "kilo" => (&["kilo", "kilocode"], &[]),
        "stepcode" => (&["step"], &[]),
        _ => return None,
    };
    #[cfg(target_os = "macos")]
    let app_executable = application_executable(apps);
    #[cfg(not(target_os = "macos"))]
    let _ = apps;
    #[cfg(target_os = "macos")]
    if let Some(plist) = app_executable
        .as_ref()
        .and_then(|path| bundle_info_plist(path))
    {
        if let Some(version) = plist_version(&plist).await {
            return Some(version);
        }
    }
    #[cfg(target_os = "macos")]
    let executable =
        app_executable.or_else(|| commands.iter().find_map(|command| command_path(command)))?;
    #[cfg(not(target_os = "macos"))]
    let executable = commands.iter().find_map(|command| command_path(command))?;
    if let Some(version) = command_version(&executable).await {
        return Some(version);
    }
    #[cfg(target_os = "macos")]
    if let Some(plist) = bundle_info_plist(&executable) {
        return plist_version(&plist).await;
    }
    None
}

#[cfg(target_os = "macos")]
fn bundle_info_plist(executable: &std::path::Path) -> Option<PathBuf> {
    executable
        .parent()?
        .parent()?
        .parent()
        .map(|bundle| bundle.join("Contents/Info.plist"))
}

fn combine_versions(gui: Option<String>, cli: Option<String>) -> Option<String> {
    match (gui, cli) {
        (Some(gui), Some(cli)) => Some(format!("GUI v{gui} · CLI v{cli}")),
        (Some(version), None) => Some(version),
        (None, Some(version)) => Some(version),
        (None, None) => None,
    }
}

async fn command_version(executable: &std::path::Path) -> Option<String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::process::Command::new(executable)
            .arg("--version")
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_version_output(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "macos")]
async fn plist_version(plist: &std::path::Path) -> Option<String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("/usr/libexec/PlistBuddy")
            .args(["-c", "Print :CFBundleShortVersionString"])
            .arg(plist)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| parse_version_output(&String::from_utf8_lossy(&output.stdout)))
        .flatten()
}

fn parse_version_output(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    for (start, byte) in bytes.iter().enumerate() {
        if !byte.is_ascii_digit() {
            continue;
        }
        let candidate = &output[start..];
        let end = candidate
            .char_indices()
            .take_while(|(_, ch)| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
            .last()
            .map(|(index, ch)| index + ch.len_utf8())
            .unwrap_or(0);
        let token = &candidate[..end];
        let core = token.split(['-', '+']).next().unwrap_or(token);
        if core.chars().filter(|ch| *ch == '.').count() >= 1
            && core
                .split('.')
                .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
        {
            return Some(token.trim_start_matches('v').to_string());
        }
    }
    None
}

/// 检查桌面应用是否安装；不把残留配置目录视为安装依据。
pub fn application_exists(names: &[&str]) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Applications"));
        }
        names.iter().any(|name| {
            roots.iter().any(|root| {
                let macos = root.join(format!("{name}.app/Contents/MacOS"));
                std::fs::read_dir(macos).ok().is_some_and(|entries| {
                    entries
                        .flatten()
                        .any(|entry| is_executable_file(entry.path()))
                })
            })
        })
    }
    #[cfg(windows)]
    {
        let mut roots = vec![];
        for key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(value) = env::var_os(key) {
                let p = PathBuf::from(value);
                if key == "LOCALAPPDATA" {
                    roots.push(p.join("Programs"));
                }
                roots.push(p);
            }
        }
        names.iter().any(|name| {
            roots.iter().any(|root| {
                root.join(format!("{}.exe", name)).is_file()
                    || root.join(name).join(format!("{}.exe", name)).is_file()
            })
        })
    }
    #[cfg(target_os = "linux")]
    {
        let mut roots = vec![PathBuf::from("/usr/share/applications")];
        if let Some(data_home) = env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(data_home).join("applications"));
        }
        if let Some(home) = env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/applications"));
        }
        return names.iter().any(|name| {
            let prefix = format!("{}.", name.to_lowercase());
            roots.iter().any(|root| {
                std::fs::read_dir(root).ok().is_some_and(|entries| {
                    entries.flatten().any(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .to_lowercase()
                            .starts_with(&prefix)
                    })
                })
            })
        });
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = names;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn command_detection_requires_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = env::temp_dir().join(format!("modelswitcher-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let command = dir.join("harness");
        std::fs::write(&command, b"not executable").unwrap();
        assert!(command_path_in_dir("harness", &dir).is_none());
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(command_path_in_dir("harness", &dir).is_some());
        assert!(command_path_in_dir("missing", &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_common_version_outputs() {
        assert_eq!(
            parse_version_output("omp/19.8.1\n").as_deref(),
            Some("19.8.1")
        );
        assert_eq!(
            parse_version_output("v24.22.3\n").as_deref(),
            Some("24.22.3")
        );
        assert_eq!(
            parse_version_output("0.3.0-rc.4\n").as_deref(),
            Some("0.3.0-rc.4")
        );
        assert_eq!(parse_version_output("not a version").as_deref(), None);
        assert_eq!(parse_version_output("unknown").as_deref(), None);
    }

    #[test]
    fn combines_gui_and_cli_versions() {
        assert_eq!(
            combine_versions(Some("2.42.0".into()), Some("1.6.1".into())).as_deref(),
            Some("GUI v2.42.0 · CLI v1.6.1")
        );
        assert_eq!(
            combine_versions(Some("2.42.0".into()), None).as_deref(),
            Some("2.42.0")
        );
        assert_eq!(
            combine_versions(None, Some("1.6.1".into())).as_deref(),
            Some("1.6.1")
        );
        assert_eq!(combine_versions(None, None), None);
    }

    #[test]
    fn locates_info_plist_inside_app_bundle() {
        let executable = PathBuf::from("/Applications/Antigravity.app/Contents/MacOS/Antigravity");
        assert_eq!(
            bundle_info_plist(&executable),
            Some(PathBuf::from(
                "/Applications/Antigravity.app/Contents/Info.plist"
            ))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reads_version_from_an_executable() {
        use std::os::unix::fs::PermissionsExt;
        let executable =
            env::temp_dir().join(format!("modelswitcher-version-{}", std::process::id()));
        std::fs::write(&executable, b"#!/bin/sh\nprintf 'omp/19.8.1\\n'\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            command_version(&executable).await.as_deref(),
            Some("19.8.1")
        );
        let _ = std::fs::remove_file(&executable);
    }
}
