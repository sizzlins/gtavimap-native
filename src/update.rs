//! Self-update: check GitHub for a newer release in the background, download
//! and verify the exe, and stage it beside the running one. The swap happens
//! on exit (see `spawn_swap_on_exit`), so the app never restarts mid-session.
//! Opt out with `GTAVIMAP_NO_UPDATE=1`.

use crate::http::HttpClient;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const REPO: &str = "sizzlins/gtavimap-native";
const MAX_EXE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct LatestRelease {
    pub tag: String,
    pub size: u64,
    pub sha256: String,
    pub url: String,
}

/// Parse `GET /repos/{repo}/releases/latest` JSON, picking the exe asset.
pub fn parse_latest(json: &[u8]) -> Option<LatestRelease> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let tag = v.get("tag_name")?.as_str()?.trim_start_matches('v').to_string();
    let asset = v
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some("GTAVIMap.exe"))?;
    Some(LatestRelease {
        tag,
        size: asset.get("size")?.as_u64()?,
        sha256: asset
            .get("digest")?
            .as_str()?
            .trim_start_matches("sha256:")
            .to_ascii_lowercase(),
        url: asset.get("browser_download_url")?.as_str()?.to_string(),
    })
}

/// Numeric dotted compare: "0.4.14" is newer than "0.4.13". Missing or
/// non-numeric parts read as 0, so "0.4" is not newer than "0.4.0".
pub fn is_newer(tag: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    }
    let (a, b) = (parts(tag), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

fn staged_path(exe: &Path) -> PathBuf {
    let mut p = exe.as_os_str().to_os_string();
    p.push(".new");
    PathBuf::from(p)
}

fn split_https(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    Some((host.to_string(), format!("/{path}")))
}

/// Background entry point: check, download, verify, stage. Returns the new
/// version tag when a verified update is sitting next to the exe.
pub fn check_and_stage(current_exe: &Path, current_version: &str) -> Result<Option<String>, String> {
    if updates_disabled() {
        return Ok(None);
    }
    let http = HttpClient::new()?;
    let json = http.get_https("api.github.com", &format!("/repos/{REPO}/releases/latest"))?;
    let latest = parse_latest(&json).ok_or("latest release has no GTAVIMap.exe asset")?;
    if !is_newer(&latest.tag, current_version) || latest.size == 0 || latest.size > MAX_EXE_BYTES {
        return Ok(None);
    }
    let (host, path) = split_https(&latest.url).ok_or("bad asset url")?;
    let bytes = http.get_https(&host, &path)?;
    if bytes.len() as u64 != latest.size {
        return Err("download size mismatch".into());
    }
    if format!("{:x}", Sha256::digest(&bytes)) != latest.sha256 {
        return Err("download sha256 mismatch".into());
    }
    let staged = staged_path(current_exe);
    let mut tmp = staged.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    match std::fs::rename(&tmp, &staged) {
        Ok(()) => Ok(Some(latest.tag)),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.to_string())
        }
    }
}

/// If an update is staged, spawn a detached batch file that waits for this
/// process to exit, swaps the exes (old one kept as `.bak`), and deletes
/// itself. The next manual launch is the new version.
fn updates_disabled() -> bool {
    std::env::var_os("GTAVIMAP_NO_UPDATE").is_some_and(|v| !v.is_empty() && v != "0")
}

pub fn spawn_swap_on_exit(current_exe: &Path) {
    use std::os::windows::process::CommandExt;
    if updates_disabled() {
        return;
    }
    let staged = staged_path(current_exe);
    if !staged.exists() {
        return;
    }
    let exe = current_exe.to_string_lossy().into_owned();
    let staged_s = staged.to_string_lossy().into_owned();
    let bak = format!("{exe}.bak");
    let bat = current_exe.with_file_name("gtavimap-update.bat");
    let content = format!(
        "@echo off\n\
         :wait\n\
         tasklist /FI \"PID eq {pid}\" 2>nul | findstr /C:\"{pid}\" >nul && (ping -n 3 127.0.0.1 >nul & goto wait)\n\
         if not exist \"{staged_s}\" goto done\n\
         move /y \"{exe}\" \"{bak}\"\n\
         if errorlevel 1 goto done\n\
         move /y \"{staged_s}\" \"{exe}\"\n\
         if errorlevel 1 move /y \"{bak}\" \"{exe}\"\n\
         :done\n\
         del /q \"%~f0\"\n",
        pid = std::process::id()
    );
    if std::fs::write(&bat, content).is_ok() {
        let _ = std::process::Command::new("cmd")
            .args(["/c", &bat.to_string_lossy()])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_latest_picks_the_exe_asset() {
        let json = br#"{
            "tag_name": "v0.4.14",
            "assets": [
                {"name": "gtavimap_sync.luau", "size": 100, "digest": "sha256:aa", "browser_download_url": "https://x/sync"},
                {"name": "GTAVIMap.exe", "size": 1100288, "digest": "sha256:ABCDEF", "browser_download_url": "https://github.com/x/releases/download/v0.4.14/GTAVIMap.exe"}
            ]
        }"#;
        let r = parse_latest(json).unwrap();
        assert_eq!(r.tag, "0.4.14");
        assert_eq!(r.size, 1100288);
        assert_eq!(r.sha256, "abcdef");
        assert!(r.url.ends_with("GTAVIMap.exe"));
        assert!(parse_latest(br#"{"tag_name":"v1","assets":[]}"#).is_none());
    }

    #[test]
    fn is_newer_compares_numeric_parts() {
        assert!(is_newer("0.4.14", "0.4.13"));
        assert!(is_newer("v0.5.0", "0.4.99"));
        assert!(!is_newer("0.4.13", "0.4.13"));
        assert!(!is_newer("0.4.13", "0.4.14"));
        assert!(!is_newer("0.4", "0.4.0"));
        assert!(!is_newer("garbage", "0.4.13"));
    }

    #[test]
    fn split_https_and_staged_path() {
        let (h, p) = split_https("https://github.com/a/b.exe?x=1").unwrap();
        assert_eq!(h, "github.com");
        assert_eq!(p, "/a/b.exe?x=1");
        assert!(split_https("http://x/y").is_none());
        assert_eq!(
            staged_path(Path::new(r"C:\app\GTAVIMap.exe")),
            PathBuf::from(r"C:\app\GTAVIMap.exe.new")
        );
    }
}
