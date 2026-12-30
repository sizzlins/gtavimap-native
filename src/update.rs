//! Self-update: check GitHub for a newer release in the background, download
//! and verify the exe, and stage it beside the running one. The UI asks for
//! consent before `spawn_swap_on_exit` swaps it in on exit, so the app never
//! restarts mid-session. Opt out with `GTAVIMAP_NO_UPDATE=1`.

use crate::http::HttpClient;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const REPO: &str = "sizzlins/gtavimap-native";
const MAX_EXE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ASI_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub size: u64,
    pub sha256: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LatestRelease {
    pub tag: String,
    pub size: u64,
    pub sha256: String,
    pub url: String,
}

fn parse_asset(v: &serde_json::Value, name: &str) -> Option<ReleaseAsset> {
    let asset = v
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name))?;
    let sha256 = asset
        .get("digest")?
        .as_str()?
        .strip_prefix("sha256:")?
        .to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(ReleaseAsset {
        size: asset.get("size")?.as_u64()?,
        sha256,
        url: asset.get("browser_download_url")?.as_str()?.to_string(),
    })
}

/// Parse `GET /repos/{repo}/releases/latest` JSON, picking the exe asset.
pub fn parse_latest(json: &[u8]) -> Option<LatestRelease> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let tag = v.get("tag_name")?.as_str()?.trim_start_matches('v').to_string();
    let asset = parse_asset(&v, "GTAVIMap.exe")?;
    Some(LatestRelease {
        tag,
        size: asset.size,
        sha256: asset.sha256,
        url: asset.url,
    })
}

/// Parse a GitHub release JSON for the `gtavimap_route.asi` asset metadata.
pub fn parse_route_asi(json: &[u8]) -> Option<ReleaseAsset> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    parse_asset(&v, "gtavimap_route.asi")
}

/// Numeric dotted compare: "0.4.14" is newer than "0.4.13". Prerelease tags
/// (containing `-`) or non-numeric tags never trigger an auto-update.
pub fn is_newer(tag: &str, current: &str) -> bool {
    let tag_s = tag.trim_start_matches('v');
    if tag_s.is_empty() || tag_s.contains('-') {
        return false;
    }
    let Some(a): Option<Vec<u64>> = tag_s.split('.').map(|p| p.parse().ok()).collect() else {
        return false;
    };
    let cur_base = current.trim_start_matches('v').split('-').next().unwrap_or("");
    let b: Vec<u64> = cur_base.split('.').map(|p| p.parse().unwrap_or(0)).collect();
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

fn staged_tmp_path(exe: &Path) -> PathBuf {
    let mut p = staged_path(exe).into_os_string();
    p.push(".tmp");
    PathBuf::from(p)
}

/// Never let a leftover staged download survive into exit: a manual install or
/// a failed update check must not let an older stage overwrite the current exe.
/// Also removes a half-written `.new.tmp` left by an interrupted download.
pub fn discard_staged(exe: &Path) {
    let _ = std::fs::remove_file(staged_path(exe));
    let _ = std::fs::remove_file(staged_tmp_path(exe));
}

/// Offer a release only when it is newer than the running version and not the
/// tag the user clicked Skip on.
fn should_offer(tag: &str, current: &str, skipped: Option<&str>) -> bool {
    skipped != Some(tag) && is_newer(tag, current)
}

fn is_allowed_update_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    !h.is_empty()
        && !h.contains(['@', ':', ' ', '\t', '\r', '\n'])
        && (h == "github.com" || h.ends_with(".githubusercontent.com"))
}

fn split_https(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !is_allowed_update_host(host) {
        return None;
    }
    Some((host.to_string(), format!("/{path}")))
}

/// Background entry point: check, download, verify, stage. Returns the new
/// version tag when a verified exe update is sitting next to the exe, plus the
/// `gtavimap_route.asi` release metadata from the same response for on-demand installs.
/// `skipped_version` is the tag the user clicked Skip on last time.
pub fn check_and_stage(
    http: &HttpClient,
    current_exe: &Path,
    current_version: &str,
    skipped_version: Option<&str>,
) -> Result<(Option<String>, Option<ReleaseAsset>), String> {
    if updates_disabled() || http.is_offline() {
        return Ok((None, None));
    }
    discard_staged(current_exe);
    let json = http.get_https("api.github.com", &format!("/repos/{REPO}/releases/latest"))?;
    let route_asi = parse_route_asi(&json);
    let Some(latest) = parse_latest(&json) else {
        return Ok((None, route_asi));
    };
    if !should_offer(&latest.tag, current_version, skipped_version) {
        return Ok((None, route_asi));
    }
    if latest.size == 0 || latest.size > MAX_EXE_BYTES {
        return Ok((None, route_asi));
    }
    let (host, path) = split_https(&latest.url).ok_or("bad asset url")?;
    let bytes = http.get_https(&host, &path)?;
    verify_and_stage_bytes(current_exe, &latest, &bytes)?;
    Ok((Some(latest.tag), route_asi))
}

fn verify_asset_bytes(asset: &ReleaseAsset, max_bytes: u64, bytes: &[u8]) -> Result<(), String> {
    if asset.size == 0 || asset.size > max_bytes || bytes.len() as u64 != asset.size {
        return Err("download size mismatch".into());
    }
    if format!("{:x}", Sha256::digest(bytes)) != asset.sha256 {
        return Err("download sha256 mismatch".into());
    }
    Ok(())
}

/// Download and SHA-256 verify `gtavimap_route.asi` from the matching GitHub
/// release (or `latest` if the current tag isn't published yet).
pub fn fetch_route_asi(
    http: &HttpClient,
    current_version: &str,
    cached: Option<&ReleaseAsset>,
) -> Result<Vec<u8>, String> {
    let owned;
    let asset = if let Some(a) = cached {
        a
    } else {
        let tag_path = format!("/repos/{REPO}/releases/tags/v{}", current_version.trim_start_matches('v'));
        let json = http
            .get_https("api.github.com", &tag_path)
            .or_else(|_| http.get_https("api.github.com", &format!("/repos/{REPO}/releases/latest")))?;
        owned = parse_route_asi(&json).ok_or("release has no gtavimap_route.asi asset")?;
        &owned
    };
    let (host, path) = split_https(&asset.url).ok_or("bad route asset url")?;
    let bytes = http.get_https(&host, &path)?;
    verify_asset_bytes(asset, MAX_ASI_BYTES, &bytes)?;
    Ok(bytes)
}

fn verify_and_stage_bytes(
    current_exe: &Path,
    latest: &LatestRelease,
    bytes: &[u8],
) -> Result<(), String> {
    if latest.size == 0 || latest.size > MAX_EXE_BYTES || bytes.len() as u64 != latest.size {
        return Err("download size mismatch".into());
    }
    if format!("{:x}", Sha256::digest(bytes)) != latest.sha256 {
        return Err("download sha256 mismatch".into());
    }
    let staged = staged_path(current_exe);
    let tmp = staged_tmp_path(current_exe);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = std::fs::rename(&tmp, &staged) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

/// If an update is staged, spawn a hidden helper that waits for this process
/// to exit (bounded to 60 s) and swaps the exe (keeping `.bak`), passing all
/// paths via UTF-16 environment variables so `&`, `%`, spaces and Unicode paths
/// are never interpreted by a shell.
fn updates_disabled() -> bool {
    std::env::var_os("GTAVIMAP_NO_UPDATE").is_some_and(|v| !v.is_empty() && v != "0")
}

fn powershell_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

const SWAP_PS_SCRIPT: &str = "\
$p = [int]$env:GTAVIMAP_PID; \
try { Wait-Process -Id $p -Timeout 60 -ErrorAction SilentlyContinue } catch {}; \
if (Get-Process -Id $p -ErrorAction SilentlyContinue) { exit 0 }; \
$exe = $env:GTAVIMAP_EXE; $stg = $env:GTAVIMAP_STAGED; $bak = $env:GTAVIMAP_BAK; \
if (-not (Test-Path -LiteralPath $stg)) { exit 0 }; \
try { Move-Item -Force -LiteralPath $exe -Destination $bak -ErrorAction Stop } catch { exit 1 }; \
try { Move-Item -Force -LiteralPath $stg -Destination $exe -ErrorAction Stop } catch { \
  Move-Item -Force -LiteralPath $bak -Destination $exe -ErrorAction SilentlyContinue \
}";

pub fn spawn_swap_on_exit(current_exe: &Path) {
    use std::os::windows::process::CommandExt;
    if updates_disabled() {
        return;
    }
    let exe = crate::runner::strip_verbatim_prefix(current_exe);
    let staged = staged_path(&exe);
    if !staged.exists() {
        return;
    }
    let mut bak = exe.as_os_str().to_os_string();
    bak.push(".bak");
    let _ = std::process::Command::new(powershell_path())
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", SWAP_PS_SCRIPT])
        .env("GTAVIMAP_PID", std::process::id().to_string())
        .env("GTAVIMAP_EXE", &exe)
        .env("GTAVIMAP_STAGED", &staged)
        .env("GTAVIMAP_BAK", &bak)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_latest_picks_the_exe_asset_and_validates_sha256() {
        let sha = "a".repeat(64);
        let json = format!(
            r#"{{
                "tag_name": "v0.4.14",
                "assets": [
                    {{"name": "gtavimap_sync.luau", "size": 100, "digest": "sha256:{sha}", "browser_download_url": "https://github.com/x/sync"}},
                    {{"name": "GTAVIMap.exe", "size": 1100288, "digest": "sha256:{}", "browser_download_url": "https://github.com/x/releases/download/v0.4.14/GTAVIMap.exe"}}
                ]
            }}"#,
            sha.to_uppercase()
        );
        let r = parse_latest(json.as_bytes()).unwrap();
        assert_eq!(r.tag, "0.4.14");
        assert_eq!(r.size, 1100288);
        assert_eq!(r.sha256, sha);
        assert!(r.url.ends_with("GTAVIMap.exe"));
        assert!(parse_latest(br#"{"tag_name":"v1","assets":[]}"#).is_none());
        // Reject non-sha256 or short digests before downloading.
        let bad_algo = format!(
            r#"{{"tag_name":"v0.5.0","assets":[{{"name":"GTAVIMap.exe","size":1,"digest":"sha512:{sha}","browser_download_url":"https://github.com/x/a"}}]}}"#
        );
        assert!(parse_latest(bad_algo.as_bytes()).is_none());
        let short = br#"{"tag_name":"v0.5.0","assets":[{"name":"GTAVIMap.exe","size":1,"digest":"sha256:abcd","browser_download_url":"https://github.com/x/a"}]}"#;
        assert!(parse_latest(short).is_none());

        let asi_json = format!(
            r#"{{"tag_name":"v0.6.23","assets":[{{"name":"gtavimap_route.asi","size":5,"digest":"sha256:{sha}","browser_download_url":"https://github.com/x/gtavimap_route.asi"}}]}}"#
        );
        let asi = parse_route_asi(asi_json.as_bytes()).unwrap();
        assert_eq!(asi.size, 5);
        assert_eq!(asi.sha256, sha);
        assert!(verify_asset_bytes(&asi, MAX_ASI_BYTES, b"wrong").is_err());
        let good_sha = format!("{:x}", Sha256::digest(b"hello"));
        let good = ReleaseAsset { size: 5, sha256: good_sha, url: asi.url };
        assert!(verify_asset_bytes(&good, MAX_ASI_BYTES, b"hello").is_ok());
        assert!(verify_asset_bytes(&good, MAX_ASI_BYTES, b"hell").is_err());
    }

    #[test]
    fn is_newer_compares_numeric_parts_and_rejects_prereleases() {
        assert!(is_newer("0.4.14", "0.4.13"));
        assert!(is_newer("v0.5.0", "0.4.99"));
        assert!(!is_newer("0.4.13", "0.4.13"));
        assert!(!is_newer("0.4.13", "0.4.14"));
        assert!(!is_newer("0.4", "0.4.0"));
        assert!(!is_newer("garbage", "0.4.13"));
        assert!(!is_newer("0.5.0-rc.2", "0.5.0"));
        assert!(!is_newer("0.5.1-rc.1", "0.5.0"));
    }

    #[test]
    fn discard_staged_removes_only_the_pending_new_exe() {
        let dir = std::env::temp_dir().join(format!("gtavimap_update_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("GTAVIMap.exe");
        let staged = dir.join("GTAVIMap.exe.new");
        let staged_tmp = dir.join("GTAVIMap.exe.new.tmp");
        std::fs::write(&exe, b"current").unwrap();
        std::fs::write(&staged, b"stale").unwrap();
        std::fs::write(&staged_tmp, b"half written").unwrap();
        discard_staged(&exe);
        assert!(exe.exists());
        assert!(!staged.exists());
        assert!(!staged_tmp.exists(), "interrupted download temp must be cleaned too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_offer_skips_versions_the_user_skipped_until_a_newer_tag() {
        assert!(should_offer("0.6.13", "0.6.12", None));
        assert!(!should_offer("0.6.13", "0.6.12", Some("0.6.13")));
        assert!(should_offer("0.6.14", "0.6.12", Some("0.6.13")));
        assert!(!should_offer("0.6.12", "0.6.12", None));
    }

    #[test]
    fn swap_script_replaces_exe_with_backup_and_ignores_missing_stage() {
        use std::os::windows::process::CommandExt;
        let dir = std::env::temp_dir().join(format!("gtavimap_swap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("GTAVIMap.exe");
        let staged = dir.join("GTAVIMap.exe.new");
        let bak = dir.join("GTAVIMap.exe.bak");
        let run = |pid: &str| {
            std::process::Command::new(powershell_path())
                .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", SWAP_PS_SCRIPT])
                .env("GTAVIMAP_PID", pid)
                .env("GTAVIMAP_EXE", &exe)
                .env("GTAVIMAP_STAGED", &staged)
                .env("GTAVIMAP_BAK", &bak)
                .creation_flags(0x0800_0000)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&staged, b"new").unwrap();
        // A PID that does not exist: Wait-Process/Get-Process both no-op and the swap runs.
        assert!(run("999999"), "swap script exits 0");
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(&bak).unwrap(), b"old");
        assert!(!staged.exists(), "staged exe is moved, not copied");

        // Without a staged exe the current exe and backup are untouched.
        assert!(run("999999"));
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(&bak).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_https_enforces_github_hosts_and_staged_path() {
        let (h, p) = split_https("https://github.com/a/b.exe?x=1").unwrap();
        assert_eq!(h, "github.com");
        assert_eq!(p, "/a/b.exe?x=1");
        assert!(split_https("https://objects.githubusercontent.com/a/b").is_some());
        assert!(split_https("https://evil.example/GTAVIMap.exe").is_none());
        assert!(split_https("https://evil.com@github.com/a").is_none());
        assert!(split_https("https://github.com:8443/a").is_none());
        assert!(split_https("http://github.com/y").is_none());
        assert_eq!(
            staged_path(Path::new(r"C:\app\GTAVIMap.exe")),
            PathBuf::from(r"C:\app\GTAVIMap.exe.new")
        );
        assert_eq!(
            crate::runner::strip_verbatim_prefix(Path::new(r"\\?\C:\a&b\GTAVIMap.exe")),
            PathBuf::from(r"C:\a&b\GTAVIMap.exe")
        );
        assert_eq!(
            crate::runner::strip_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\GTAVIMap.exe")),
            PathBuf::from(r"\\srv\share\GTAVIMap.exe")
        );
        assert!(powershell_path().is_absolute());
    }

    #[test]
    fn verify_and_stage_bytes_checks_size_and_sha256() {
        let dir = std::env::temp_dir().join(format!("gtavimap_stage_verify_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("GTAVIMap.exe");
        let payload = b"fake-exe-bytes";
        let sha = format!("{:x}", Sha256::digest(payload));
        let ok_rel = LatestRelease {
            tag: "0.7.0".into(),
            size: payload.len() as u64,
            sha256: sha.clone(),
            url: "https://github.com/sizzlins/gtavimap-native/releases/download/v0.7.0/GTAVIMap.exe".into(),
        };
        assert!(verify_and_stage_bytes(&exe, &ok_rel, payload).is_ok());
        assert_eq!(std::fs::read(staged_path(&exe)).unwrap(), payload);
        assert!(!staged_tmp_path(&exe).exists());

        discard_staged(&exe);
        let bad_size = LatestRelease { size: 99, ..ok_rel.clone() };
        assert!(verify_and_stage_bytes(&exe, &bad_size, payload).is_err());
        assert!(!staged_path(&exe).exists());

        let too_big = LatestRelease { size: MAX_EXE_BYTES + 1, ..ok_rel.clone() };
        assert!(verify_and_stage_bytes(&exe, &too_big, payload).is_err());

        let bad_sha = LatestRelease { sha256: "0".repeat(64), ..ok_rel };
        assert!(verify_and_stage_bytes(&exe, &bad_sha, payload).is_err());
        assert!(!staged_path(&exe).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_latest_rejects_missing_and_malformed_fields() {
        let sha = "b".repeat(64);
        assert!(parse_latest(b"not json").is_none());
        assert!(parse_latest(br#"{"assets":[]}"#).is_none());
        assert!(parse_latest(br#"{"tag_name":"v1","assets":[]}"#).is_none());
        let only_other_asset = format!(
            r#"{{"tag_name":"v1","assets":[{{"name":"gtavimap_sync.luau","size":1,"digest":"sha256:{sha}","browser_download_url":"https://github.com/x/a"}}]}}"#
        );
        assert!(parse_latest(only_other_asset.as_bytes()).is_none());
        let no_digest = br#"{"tag_name":"v1","assets":[{"name":"GTAVIMap.exe","size":1,"browser_download_url":"https://github.com/x/a"}]}"#;
        assert!(parse_latest(no_digest).is_none());
        let bad_prefix = format!(
            r#"{{"tag_name":"v1","assets":[{{"name":"GTAVIMap.exe","size":1,"digest":"sha256:{}","browser_download_url":"https://github.com/x/a"}}]}}"#,
            "c".repeat(64)
        );
        assert!(parse_latest(bad_prefix.as_bytes()).is_some());
        let non_hex = format!(
            r#"{{"tag_name":"v1","assets":[{{"name":"GTAVIMap.exe","size":1,"digest":"sha256:{}","browser_download_url":"https://github.com/x/a"}}]}}"#,
            "z".repeat(64)
        );
        assert!(parse_latest(non_hex.as_bytes()).is_none());
        let no_url = format!(
            r#"{{"tag_name":"v1","assets":[{{"name":"GTAVIMap.exe","size":1,"digest":"sha256:{sha}"}}]}}"#
        );
        assert!(parse_latest(no_url.as_bytes()).is_none());
        let no_size = format!(
            r#"{{"tag_name":"v1","assets":[{{"name":"GTAVIMap.exe","digest":"sha256:{sha}","browser_download_url":"https://github.com/x/a"}}]}}"#
        );
        assert!(parse_latest(no_size.as_bytes()).is_none());
    }

    #[test]
    fn is_newer_edge_cases_and_host_allowlist() {
        assert!(is_newer("1.0.0.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0.0"));
        assert!(is_newer("1.02", "1.1"));
        assert!(!is_newer("", "1.0"));
        assert!(!is_newer("v", "1.0"));
        assert!(!is_newer("1.2.3-beta", "1.2.0"));
        assert!(is_allowed_update_host("GitHub.com"));
        assert!(is_allowed_update_host("release-assets.githubusercontent.com"));
        assert!(!is_allowed_update_host("github.com.evil.example"));
        assert!(!is_allowed_update_host("evilgithub.com"));
        assert!(!is_allowed_update_host(""));
        assert!(!is_allowed_update_host("git hub.com"));
        assert!(split_https("https://github.com/a/b").is_some());
        assert!(split_https("https://github.com").is_none());
        assert!(split_https("https://githubusercontent.com/a").is_none());
    }
}
