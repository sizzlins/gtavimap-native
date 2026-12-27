use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::core::PWSTR;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    SHGetKnownFolderPath, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs,
    FOLDERID_PublicDesktop, FOLDERID_QuickLaunch, FOLDERID_Recent,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerLayout {
    pub data_root: Option<PathBuf>,
    pub install_root: PathBuf,
}

impl RunnerLayout {
    pub fn new(data_root: Option<PathBuf>, install_root: PathBuf) -> Self {
        Self { data_root, install_root }
    }

    pub fn for_root(root: &Path) -> Self {
        let data_root = has_game_data(root).then(|| root.to_path_buf());
        Self::new(data_root, root.to_path_buf())
    }

    pub fn bases(&self) -> [PathBuf; 2] {
        [self.install_root.clone(), self.install_root.join("bin")]
    }

    pub fn script_dirs(&self) -> [PathBuf; 2] {
        self.bases().map(|b| b.join("scripts"))
    }

    fn mod_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.bases().into_iter().map(|b| b.join("mods")).collect();
        if let Some(ref data) = self.data_root {
            let dm = data.join("mods");
            if !dirs.contains(&dm) {
                dirs.push(dm);
            }
        }
        dirs
    }

    pub fn has_mods_route_plugin(&self) -> bool {
        self.mod_dirs().iter().any(|m| {
            m.join("gtavimap_route.dll").is_file() || m.join("gtavimap_route.asi").is_file()
        })
    }

    /// True if `x3GPS` (`.dll` or `.asi`) is installed in `plugins\` or `mods\`.
    pub fn has_x3gps(&self) -> bool {
        let plugin_dirs = self.bases().into_iter().map(|b| b.join("plugins"));
        plugin_dirs.chain(self.mod_dirs()).any(|dir| {
            fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    name.starts_with("x3gps")
                        && (name.ends_with(".dll") || name.ends_with(".asi"))
                        && e.path().is_file()
                })
        })
    }

    pub fn route_plugin_installed(&self) -> bool {
        self.has_mods_route_plugin()
            || self
                .bases()
                .iter()
                .any(|b| b.join("plugins").join("gtavimap_route.asi").is_file())
    }

    pub fn mod_storage_file(&self, larp_exe: bool) -> Option<PathBuf> {
        let mut scripts = self.script_dirs();
        if larp_exe {
            scripts.reverse();
        }
        scripts
            .into_iter()
            .map(|d| d.join(".data").join("gtavimap_sync.json"))
            .find(|p| p.exists())
    }

    pub fn waypoint_script_path(&self) -> Option<PathBuf> {
        self.script_dirs()
            .into_iter()
            .map(|d| d.join("gtavimap_waypoint.luau"))
            .find(|p| p.is_file())
    }
}

pub fn candidate_layouts(active: Option<&RunnerLayout>) -> Vec<RunnerLayout> {
    let mut out = Vec::new();
    if let Some(layout) = active {
        out.push(layout.clone());
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    for root in default_runner_roots(local.as_deref()) {
        if active.is_some_and(|a| a.install_root == root) {
            continue;
        }
        out.push(RunnerLayout::for_root(&root));
    }
    out
}


fn canonical_dir_key(dir: &Path) -> String {
    dir.canonicalize()
        .unwrap_or_else(|_| dir.to_path_buf())
        .to_string_lossy()
        .to_ascii_lowercase()
}

pub fn unique_script_dirs(layouts: &[RunnerLayout], extra: Option<&Path>) -> Vec<PathBuf> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let mut push = |dir: PathBuf| {
        if dir.is_dir() && seen.insert(canonical_dir_key(&dir)) {
            out.push(dir);
        }
    };
    if let Some(dir) = extra {
        push(dir.to_path_buf());
    }
    for layout in layouts {
        for dir in layout.script_dirs() {
            push(dir);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallTarget {
    pub scripts_dir: PathBuf,
    pub sync_path: PathBuf,
    pub plugin_dir: PathBuf,
    pub asi_path: PathBuf,
    pub needs_sync: bool,
    pub needs_asi: bool,
    pub mod_dll_present: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetReport {
    pub targets: Vec<InstallTarget>,
}

impl TargetReport {
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    pub fn need_sync(&self) -> bool {
        self.targets.iter().any(|t| t.needs_sync)
    }

    pub fn need_asi(&self) -> bool {
        self.targets.iter().any(|t| t.needs_asi)
    }

    pub fn places(&self) -> Vec<String> {
        self.targets
            .iter()
            .map(|t| {
                t.scripts_dir
                    .parent()
                    .unwrap_or(&t.scripts_dir)
                    .display()
                    .to_string()
            })
            .collect()
    }

    #[cfg(test)]
    pub fn scripts_dirs(&self) -> Vec<PathBuf> {
        self.targets.iter().map(|t| t.scripts_dir.clone()).collect()
    }

    pub fn install(&self, sync_bytes: &[u8], asi_bytes: &[u8]) -> Result<(usize, usize), String> {
        let mut written = 0usize;
        let mut asi_written = 0usize;
        for target in &self.targets {
            if target.needs_sync && target.scripts_dir.is_dir() && !sync_bytes.is_empty() {
                let sync_dst = &target.sync_path;
                let existing = fs::read(sync_dst).ok();
                if existing.as_deref() != Some(sync_bytes) {
                    if let Some(old) = existing.as_deref() {
                        let bak = target.scripts_dir.join("gtavimap_sync.luau.bak");
                        if !bak.exists() {
                            let _ = fs::write(&bak, old);
                        }
                    }
                    let tmp = target.scripts_dir.join("gtavimap_sync.luau.tmp");
                    fs::write(&tmp, sync_bytes)
                        .map_err(|e| format!("{}: {e}", sync_dst.display()))?;
                    if let Err(e) = fs::rename(&tmp, sync_dst) {
                        let _ = fs::remove_file(&tmp);
                        return Err(format!("{}: {e}", sync_dst.display()));
                    }
                    written += 1;
                }
            }
            if !target.mod_dll_present
                && !asi_bytes.is_empty()
                && (target.needs_asi || target.plugin_dir.is_dir())
            {
                if !target.plugin_dir.is_dir() {
                    fs::create_dir_all(&target.plugin_dir)
                        .map_err(|e| format!("{}: {e}", target.plugin_dir.display()))?;
                }
                let asi_dst = &target.asi_path;
                let up_to_date = fs::read(asi_dst).ok().as_deref() == Some(asi_bytes);
                if !up_to_date {
                    let tmp = target.plugin_dir.join("gtavimap_route.asi.tmp");
                    fs::write(&tmp, asi_bytes)
                        .map_err(|e| format!("{}: {e}", asi_dst.display()))?;
                    if let Err(e) = fs::rename(&tmp, asi_dst) {
                        let _ = fs::remove_file(&tmp);
                        return Err(format!("Close the game first to update {}: {e}", asi_dst.display()));
                    }
                    written += 1;
                    asi_written += 1;
                }
            }
        }
        Ok((written, asi_written))
    }
}

fn is_vise_scripts_dir(base: &Path) -> bool {
    if !base.join("scripts").is_dir() {
        return false;
    }
    // Tequila bundles `scripts\get-runtimes.ps1` without VISE; only treat its
    // `scripts\` folder as VISE when VISE itself (`vise_core.dll` or `plugins\`) is present.
    if base.join("tequila.exe").is_file()
        && !base.join("vise_core.dll").is_file()
        && !base.join("plugins").is_dir()
    {
        return false;
    }
    true
}

fn is_native_mods_runner(base: &Path) -> bool {
    base.join("darner.exe").is_file() || base.join("tequila.exe").is_file()
}

pub fn target_report(
    layouts: &[RunnerLayout],
    expected_sync: &[u8],
    expected_asi_sha256: Option<&str>,
) -> TargetReport {
    let mut seen: HashSet<String> = HashSet::new();
    let mut targets = Vec::new();
    let is_asi_current = |path: &Path| match expected_asi_sha256 {
        Some(want) if !want.is_empty() => fs::read(path)
            .ok()
            .is_some_and(|b| format!("{:x}", Sha256::digest(&b)) == want),
        _ => path.is_file(),
    };
    for layout in layouts {
        let has_x3gps = layout.has_x3gps();
        let mod_dll_present = layout.has_mods_route_plugin() || has_x3gps;
        for base in layout.bases() {
            let scripts = base.join("scripts");
            if is_vise_scripts_dir(&base) {
                if !seen.insert(canonical_dir_key(&scripts)) {
                    continue;
                }
                let sync_path = scripts.join("gtavimap_sync.luau");
                let needs_sync = if expected_sync.is_empty() {
                    !sync_path.is_file()
                } else {
                    fs::read(&sync_path).ok().as_deref() != Some(expected_sync)
                };
                let plugin_dir = base.join("plugins");
                let asi_path = plugin_dir.join("gtavimap_route.asi");
                let needs_asi =
                    plugin_dir.is_dir() && !mod_dll_present && !is_asi_current(&asi_path);
                if needs_sync || needs_asi {
                    targets.push(InstallTarget {
                        scripts_dir: scripts,
                        sync_path,
                        plugin_dir,
                        asi_path,
                        needs_sync,
                        needs_asi,
                        mod_dll_present,
                    });
                }
            } else if is_native_mods_runner(&base) {
                // Darner and Tequila load .asi/.dll mods natively from `<runner_dir>\mods\` without VISE.
                let mods_dir = base.join("mods");
                if !seen.insert(canonical_dir_key(&base))
                    || has_x3gps
                    || mods_dir.join("gtavimap_route.dll").is_file()
                {
                    continue;
                }
                let asi_path = mods_dir.join("gtavimap_route.asi");
                if !is_asi_current(&asi_path) {
                    targets.push(InstallTarget {
                        scripts_dir: scripts,
                        sync_path: base.join("scripts").join("gtavimap_sync.luau"),
                        plugin_dir: mods_dir,
                        asi_path,
                        needs_sync: false,
                        needs_asi: true,
                        mod_dll_present: false,
                    });
                }
            }
        }
    }
    TargetReport { targets }
}

/// Runner folders checked for VODKA / Tequila / LarpCity / Darner installs.
const COMMON_RUNNER_ROOTS: [&str; 8] = [
    r"C:\Games\Vodka",
    r"D:\Games\Vodka",
    r"C:\Games\Tequila",
    r"D:\Games\Tequila",
    r"D:\Games\Larp",
    r"C:\Games\Larp",
    r"C:\Games\Darner",
    r"D:\Games\Darner",
];

/// Launcher AppData folders that store `launcher-config.json` with `paths.larpExe` / `paths.dataDir`.
const LAUNCHER_CONFIG_DIRS: [&str; 2] = ["app.skuza.vodka", "app.tequila.launcher"];

fn default_runner_roots(local: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = COMMON_RUNNER_ROOTS.iter().map(PathBuf::from).collect();
    if let Some(l) = local {
        roots.push(l.join("larp"));
        roots.push(l.join("vodka"));
        roots.push(l.join("tequila"));
        roots.push(l.join("darner"));
    }
    roots
}

pub(crate) fn has_game_data(root: &Path) -> bool {
    root.join("data").join("7952987A").exists()
}

fn has_runner_exe(dir: &Path) -> bool {
    crate::live::TARGET_EXES.iter().any(|exe| dir.join(exe).is_file())
}

pub(crate) fn is_runner_root(root: &Path) -> bool {
    [root.to_path_buf(), root.join("bin")].into_iter().any(|dir| {
        has_runner_exe(&dir)
            || dir.join("vise_core.dll").is_file()
            || (dir.join("plugins").is_dir() && dir.join("scripts").is_dir())
    })
}

fn normalize_runner_dir(dir: &Path) -> PathBuf {
    // Darner and Tequila Native run the rebuilt title from `<runner_dir>\native\<runner>.exe`.
    if dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("native"))
    {
        if let Some(parent) = dir.parent() {
            if ["darner.exe", "tequila.exe"].iter().any(|exe| parent.join(exe).is_file()) {
                return parent.to_path_buf();
            }
        }
    }
    let has_launcher_exe = ["vodka.exe", "vodka-continued.exe", "tequila.exe", "darner.exe"]
        .iter()
        .any(|exe| dir.join(exe).is_file());
    if !has_launcher_exe && !has_game_data(dir) {
        if let Some(parent) = dir.parent() {
            if parent.join("data").exists() || parent.join("logs").exists() {
                return parent.to_path_buf();
            }
        }
    }
    dir.to_path_buf()
}

fn walk_up_4(path: &Path, mut pred: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
    let mut dir = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    for _ in 0..4 {
        if pred(&dir) {
            return Some(dir);
        }
        let parent = dir.parent()?.to_path_buf();
        if parent == dir {
            break;
        }
        dir = parent;
    }
    None
}

pub(crate) fn runner_dir_from_path(path: &Path) -> Option<PathBuf> {
    walk_up_4(path, |d| is_runner_root(d) || has_game_data(d))
        .map(|d| strip_verbatim_prefix(&normalize_runner_dir(&d)))
}

fn find_first_game_root(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| has_game_data(p))
}

pub(crate) fn strip_verbatim_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

fn runner_root_from_path(path: &Path) -> Option<PathBuf> {
    walk_up_4(path, has_game_data).map(|d| strip_verbatim_prefix(&d))
}

fn paths_eq_ci(a: &Path, b: &Path) -> bool {
    strip_verbatim_prefix(a)
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(
            strip_verbatim_prefix(b)
                .to_string_lossy()
                .trim_end_matches(['\\', '/']),
        )
}

fn launcher_config_dir_for_exe_name(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("tequila.exe") {
        Some("app.tequila.launcher")
    } else if name.eq_ignore_ascii_case("vodka.exe") {
        Some("app.skuza.vodka")
    } else {
        None
    }
}

fn read_launcher_configs(appdata: &Path) -> Vec<(&'static str, Vec<u8>)> {
    let mut entries: Vec<(Option<std::time::SystemTime>, &'static str, Vec<u8>)> = Vec::new();
    for app_dir in LAUNCHER_CONFIG_DIRS {
        let cfg_path = appdata.join(app_dir).join("launcher-config.json");
        let Ok(bytes) = fs::read(&cfg_path) else {
            continue;
        };
        let mtime = fs::metadata(&cfg_path).and_then(|m| m.modified()).ok();
        entries.push((mtime, app_dir, bytes));
    }
    // Prefer the most recently modified launcher config when multiple runners are installed.
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    entries.into_iter().map(|(_, dir, bytes)| (dir, bytes)).collect()
}

fn roots_from_launcher_configs() -> (Option<PathBuf>, Option<PathBuf>) {
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else {
        return (None, None);
    };
    let configs = read_launcher_configs(&appdata);
    let mut data = None;
    let mut runner = None;
    for (_, bytes) in &configs {
        let (d, r) = roots_from_config_json(bytes);
        if data.is_none() {
            data = d;
        }
        if runner.is_none() {
            runner = r;
        }
        if data.is_some() && runner.is_some() {
            break;
        }
    }
    (data, runner)
}

pub(crate) fn resolve_data_root_from_configs_for_exe(
    configs: &[(&str, Vec<u8>)],
    exe_path: &Path,
) -> Option<PathBuf> {
    let exe_runner = resolve_runner_from_exe(exe_path);
    for (_, bytes) in configs {
        let (data, runner) = roots_from_config_json(bytes);
        if let Some(data) = data.filter(|d| has_game_data(d)) {
            if let (Some(r), Some(er)) = (runner.as_deref(), exe_runner.as_deref()) {
                if paths_eq_ci(r, er) {
                    return Some(data);
                }
            }
        }
    }
    let exe_name = exe_path.file_name().and_then(|n| n.to_str())?;
    let want_dir = launcher_config_dir_for_exe_name(exe_name)?;
    configs.iter().find_map(|(dir, bytes)| {
        dir.eq_ignore_ascii_case(want_dir)
            .then(|| roots_from_config_json(bytes).0)
            .flatten()
            .filter(|d| has_game_data(d))
    })
}

pub(crate) fn darner_data_root_from(
    darner_data_dir: Option<&Path>,
    darner_home: Option<&Path>,
    local: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(data_dir) = darner_data_dir.filter(|p| !p.as_os_str().is_empty()) {
        if let Some(root) = runner_root_from_path(data_dir) {
            return Some(root);
        }
    }
    if let Some(home) = darner_home.filter(|p| has_game_data(p)) {
        return Some(home.to_path_buf());
    }
    local
        .map(|l| l.join("darner"))
        .filter(|p| has_game_data(p))
}

fn resolve_darner_data_root() -> Option<PathBuf> {
    let data_dir = std::env::var_os("DARNER_DATA_DIR").map(PathBuf::from);
    let home = std::env::var_os("DARNER_HOME").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    darner_data_root_from(data_dir.as_deref(), home.as_deref(), local.as_deref())
}

fn resolve_larp_local_data_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|l| PathBuf::from(l).join("larp"))
        .filter(|p| has_game_data(p))
}

pub(crate) fn resolve_data_root_for_exe(exe_path: &Path) -> Option<PathBuf> {
    if let Some(root) = resolve_runner_from_exe(exe_path).filter(|r| has_game_data(r)) {
        return Some(root);
    }
    if exe_path
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("darner.exe"))
    {
        return resolve_darner_data_root();
    }
    let from_cfg = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .and_then(|appdata| {
            let configs = read_launcher_configs(&appdata);
            resolve_data_root_from_configs_for_exe(&configs, exe_path)
        });
    from_cfg.or_else(resolve_larp_local_data_root)
}

pub(crate) fn resolve_data_root_from_configs_for_runner(
    configs: &[(&str, Vec<u8>)],
    runner_root: &Path,
) -> Option<PathBuf> {
    for (_, bytes) in configs {
        let (data, runner) = roots_from_config_json(bytes);
        if let (Some(data), Some(runner)) = (data.filter(|d| has_game_data(d)), runner) {
            if paths_eq_ci(&runner, runner_root) {
                return Some(data);
            }
        }
    }
    None
}

pub(crate) fn resolve_data_root_for_runner(runner_root: &Path) -> Option<PathBuf> {
    if runner_root.join("darner.exe").is_file() {
        return resolve_darner_data_root();
    }
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from)?;
    let configs = read_launcher_configs(&appdata);
    resolve_data_root_from_configs_for_runner(&configs, runner_root)
}

pub(crate) fn runner_from_vicelauncher_json(bytes: &[u8]) -> Option<PathBuf> {
    let doc: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let ws = doc
        .get("workspaceRoot")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(Path::new)?;
    let mut ports: Vec<&str> = Vec::new();
    if let Some(sel) = doc.get("selectedPort").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        ports.push(sel);
    }
    if let Some(recent) = doc.get("recentPorts").and_then(|v| v.as_array()) {
        for p in recent.iter().filter_map(|v| v.as_str()).filter(|s| !s.is_empty()) {
            if !ports.contains(&p) {
                ports.push(p);
            }
        }
    }
    for port in ports {
        let port_dir = ws.join(port);
        for candidate in [port_dir.join("app"), port_dir] {
            if is_runner_root(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn runner_from_vicelauncher(local: Option<&Path>) -> Option<PathBuf> {
    let bytes = fs::read(local?.join("ViceLauncher").join("settings.json")).ok()?;
    runner_from_vicelauncher_json(&bytes)
}

pub(crate) fn roots_from_config_json(bytes: &[u8]) -> (Option<PathBuf>, Option<PathBuf>) {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return (None, None);
    };
    let Some(paths) = doc.get("paths") else {
        return (None, None);
    };
    let path_for = |key: &str| {
        paths
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(Path::new)
    };
    let mut data = None;
    let mut runner = None;
    for key in ["dataDir", "cacheDir"] {
        if data.is_none() {
            data = path_for(key).and_then(runner_root_from_path);
        }
    }
    if let Some(exe) = path_for("larpExe") {
        if let Some(dir) = exe.parent().filter(|d| d.is_dir()) {
            if exe.is_file() || is_runner_root(dir) {
                runner = Some(normalize_runner_dir(dir));
            }
        }
        if data.is_none() {
            data = runner_root_from_path(exe);
        }
    }
    (data, runner)
}

fn shortcut_folders() -> Vec<PathBuf> {
    fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
        unsafe {
            let mut ptr: PWSTR = std::ptr::null_mut();
            if SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut ptr) < 0 || ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 32_768 && *ptr.add(len) != 0 {
                len += 1;
            }
            let path = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            CoTaskMemFree(ptr as *const core::ffi::c_void);
            (!path.is_empty()).then(|| PathBuf::from(path))
        }
    }
    let mut dirs = Vec::new();
    for id in [
        &FOLDERID_Desktop,
        &FOLDERID_PublicDesktop,
        &FOLDERID_Recent,
        &FOLDERID_Programs,
        &FOLDERID_CommonPrograms,
    ] {
        if let Some(dir) = known_folder(id) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    if let Some(quick_launch) = known_folder(&FOLDERID_QuickLaunch) {
        let pinned = quick_launch.join("User Pinned").join("TaskBar");
        if pinned.is_dir() && !dirs.contains(&pinned) {
            dirs.push(pinned);
        }
    }
    dirs
}

#[derive(Debug, Default, PartialEq)]
struct LnkInfo {
    target: Option<String>,
    relative: Option<String>,
    working_dir: Option<String>,
    arguments: Option<String>,
}

fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn ansi_nul_string(b: &[u8]) -> Option<String> {
    let end = b.iter().position(|&c| c == 0)?;
    let s: String = b[..end].iter().map(|&c| c as char).collect();
    (!s.is_empty()).then_some(s)
}

fn utf16_nul_string(b: &[u8]) -> Option<String> {
    let mut units = Vec::new();
    for chunk in b.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}

fn parse_lnk(bytes: &[u8]) -> Option<LnkInfo> {
    const HAS_ID_LIST: u32 = 0x01;
    const HAS_LINK_INFO: u32 = 0x02;
    const HAS_NAME: u32 = 0x04;
    const HAS_RELATIVE: u32 = 0x08;
    const HAS_WORKING_DIR: u32 = 0x10;
    const HAS_ARGUMENTS: u32 = 0x20;
    const IS_UNICODE: u32 = 0x80;
    if read_u32_le(bytes, 0)? != 0x4C {
        return None;
    }
    let flags = read_u32_le(bytes, 0x14)?;
    let mut at = 0x4Cusize;
    if flags & HAS_ID_LIST != 0 {
        let size = read_u16_le(bytes, at)? as usize;
        at = at.checked_add(2 + size)?;
        if at > bytes.len() {
            return None;
        }
    }
    let mut info = LnkInfo::default();
    if flags & HAS_LINK_INFO != 0 {
        let li = at;
        let li_size = read_u32_le(bytes, li)? as usize;
        let header = read_u32_le(bytes, li + 4)? as usize;
        let li_flags = read_u32_le(bytes, li + 8)?;
        let end = li.checked_add(li_size)?;
        if li_size < 0x1C || header < 0x1C || end > bytes.len() {
            return None;
        }
        if li_flags & 1 != 0 {
            let block = &bytes[li..end];
            if header >= 0x24 {
                if let Some(off) = read_u32_le(block, 28).map(|v| v as usize) {
                    if off > 0 && off < block.len() {
                        info.target = utf16_nul_string(&block[off..]);
                    }
                }
            }
            if info.target.is_none() {
                if let Some(off) = read_u32_le(block, 16).map(|v| v as usize) {
                    if off > 0 && off < block.len() {
                        info.target = ansi_nul_string(&block[off..]);
                    }
                }
            }
        }
        at = end;
    }
    let unicode = flags & IS_UNICODE != 0;
    for (present, slot) in [
        (flags & HAS_NAME != 0, 0u8),
        (flags & HAS_RELATIVE != 0, 1),
        (flags & HAS_WORKING_DIR != 0, 2),
        (flags & HAS_ARGUMENTS != 0, 3),
    ] {
        if !present {
            continue;
        }
        let count = read_u16_le(bytes, at)? as usize;
        at += 2;
        let byte_len = if unicode { count.checked_mul(2)? } else { count };
        let raw = bytes.get(at..at + byte_len)?;
        at += byte_len;
        let text = if unicode {
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            raw.iter().map(|&c| c as char).collect()
        };
        match slot {
            1 => info.relative = (!text.is_empty()).then_some(text),
            2 => info.working_dir = (!text.is_empty()).then_some(text),
            3 => info.arguments = (!text.is_empty()).then_some(text),
            _ => {}
        }
    }
    Some(info)
}

fn split_cmd_tokens(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in args.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn roots_from_shortcut_file(lnk: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let Ok(bytes) = fs::read(lnk) else {
        return (None, None);
    };
    let Some(info) = parse_lnk(&bytes) else {
        return (None, None);
    };
    let Some(base) = lnk.parent() else {
        return (None, None);
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(t) = info.target.as_deref() {
        candidates.push(PathBuf::from(t));
    }
    if let Some(w) = info.working_dir.as_deref() {
        candidates.push(PathBuf::from(w));
    }
    if let Some(r) = info.relative.as_deref() {
        let joined = base.join(r);
        candidates.push(fs::canonicalize(&joined).unwrap_or(joined));
    }
    if let Some(args) = info.arguments.as_deref() {
        for tok in split_cmd_tokens(args) {
            let p = PathBuf::from(&tok);
            let resolved = if p.is_absolute() { p } else { base.join(p) };
            if resolved.exists() {
                candidates.push(resolved);
            }
        }
    }
    let data = candidates.iter().find_map(|p| runner_root_from_path(p));
    let runner = candidates.iter().find_map(|p| runner_dir_from_path(p));
    (data, runner)
}

fn roots_from_shortcuts(dirs: &[PathBuf]) -> (Option<PathBuf>, Option<PathBuf>) {
    fn walk(
        dir: &Path,
        depth: u32,
        budget: &mut usize,
        out: &mut (Option<PathBuf>, Option<PathBuf>),
    ) {
        if (out.0.is_some() && out.1.is_some()) || depth > 3 || *budget == 0 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else { return; };
        for entry in entries.flatten() {
            if (out.0.is_some() && out.1.is_some()) || *budget == 0 {
                return;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue; };
            if ft.is_dir() {
                walk(&path, depth + 1, budget, out);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                *budget -= 1;
                let (data, runner) = roots_from_shortcut_file(&path);
                if out.0.is_none() {
                    out.0 = data;
                }
                if out.1.is_none() {
                    out.1 = runner;
                }
            }
        }
    }
    let mut budget = 2000usize;
    let mut found = (None, None);
    for dir in dirs {
        walk(dir, 0, &mut budget, &mut found);
        if found.0.is_some() && found.1.is_some() {
            break;
        }
    }
    found
}

pub(crate) fn resolve_root_from_exe(exe_path: &Path) -> Option<PathBuf> {
    let exe_dir = exe_path.parent()?;
    if exe_dir.join("data").exists() || exe_dir.join("logs").join("play.log").exists() {
        return Some(exe_dir.to_path_buf());
    }
    if let Some(parent) = exe_dir.parent() {
        if parent.join("data").exists() || parent.join("logs").join("play.log").exists() {
            return Some(parent.to_path_buf());
        }
    }
    None
}

pub(crate) fn resolve_runner_from_exe(exe_path: &Path) -> Option<PathBuf> {
    Some(normalize_runner_dir(exe_path.parent()?))
}

pub fn discover_layout() -> Option<RunnerLayout> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf));
    let mut larp_root: Option<PathBuf> = None;
    let mut runner_root: Option<PathBuf> = None;
    if let Some(dir) = std::env::var_os("LARP_DIR")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        if has_game_data(&dir) || !is_runner_root(&dir) {
            larp_root = Some(dir.clone());
        }
        if is_runner_root(&dir) || has_game_data(&dir) {
            runner_root = Some(dir);
        }
    }
    if larp_root.is_none() || runner_root.is_none() {
        let cwd = std::env::current_dir().ok();
        let candidates: Vec<PathBuf> = exe_dir
            .into_iter()
            .chain(cwd)
            .chain(default_runner_roots(local.as_deref()))
            .collect();
        if larp_root.is_none() {
            larp_root = find_first_game_root(candidates.clone());
        }
        if runner_root.is_none() {
            runner_root = larp_root
                .clone()
                .filter(|p| is_runner_root(p))
                .or_else(|| candidates.iter().find(|p| is_runner_root(p)).cloned());
        }
    }
    if larp_root.is_none() || runner_root.is_none() {
        if let Some(exe) = exe_path.as_deref() {
            if larp_root.is_none() {
                larp_root = runner_root_from_path(exe);
            }
            if runner_root.is_none() {
                runner_root = runner_dir_from_path(exe);
            }
        }
    }
    if larp_root.is_none() || runner_root.is_none() {
        let (cfg_data, cfg_runner) = roots_from_launcher_configs();
        if larp_root.is_none() {
            larp_root = cfg_data;
        }
        if runner_root.is_none() {
            runner_root = cfg_runner;
        }
    }
    if runner_root.is_none() {
        runner_root = runner_from_vicelauncher(local.as_deref());
    }
    if larp_root.is_none() || runner_root.is_none() {
        let (sc_data, sc_runner) = roots_from_shortcuts(&shortcut_folders());
        if larp_root.is_none() {
            larp_root = sc_data;
        }
        if runner_root.is_none() {
            runner_root = sc_runner;
        }
    }
    let install_root = runner_root.or_else(|| larp_root.clone())?;
    Some(RunnerLayout::new(larp_root, install_root))
}


#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
