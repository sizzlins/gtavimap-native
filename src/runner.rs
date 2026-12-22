use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::core::PWSTR;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    SHGetKnownFolderPath, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs,
    FOLDERID_PublicDesktop, FOLDERID_QuickLaunch, FOLDERID_Recent,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerKind {
    Vodka,
    LarpCity,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerLayout {
    pub data_root: Option<PathBuf>,
    pub install_root: PathBuf,
    pub kind: RunnerKind,
    pub script_dirs: Vec<PathBuf>,
    pub plugin_dirs: Vec<PathBuf>,
    pub mod_dirs: Vec<PathBuf>,
}

impl RunnerLayout {
    pub fn new(data_root: Option<PathBuf>, install_root: PathBuf, kind: RunnerKind) -> Self {
        let bin = install_root.join("bin");
        let bases: Vec<PathBuf> = match kind {
            RunnerKind::LarpCity => vec![bin, install_root.clone()],
            RunnerKind::Vodka | RunnerKind::Generic => vec![install_root.clone(), bin],
        };
        let script_dirs = bases.iter().map(|b| b.join("scripts")).collect();
        let plugin_dirs = bases.iter().map(|b| b.join("plugins")).collect();
        let mod_dirs = bases.iter().map(|b| b.join("mods")).collect();
        Self {
            data_root,
            install_root,
            kind,
            script_dirs,
            plugin_dirs,
            mod_dirs,
        }
    }

    pub fn for_root(root: &Path) -> Self {
        let data_root = has_game_data(root).then(|| root.to_path_buf());
        Self::new(data_root, root.to_path_buf(), detect_kind(root))
    }

    pub fn route_plugin_installed(&self) -> bool {
        self.plugin_dirs
            .iter()
            .any(|d| d.join("gtavimap_route.asi").is_file())
            || self
                .mod_dirs
                .iter()
                .any(|d| d.join("gtavimap_route.dll").is_file())
    }

    pub fn mod_storage_file(&self) -> Option<PathBuf> {
        self.script_dirs
            .iter()
            .map(|d| d.join(".data").join("gtavimap_sync.json"))
            .find(|p| p.exists())
    }

    pub fn waypoint_script_path(&self) -> Option<PathBuf> {
        self.script_dirs
            .iter()
            .map(|d| d.join("gtavimap_waypoint.luau"))
            .find(|p| p.is_file())
    }
}

pub fn kind_from_exe_name(name: &str) -> RunnerKind {
    if name.eq_ignore_ascii_case("larp.exe") {
        RunnerKind::LarpCity
    } else if name.eq_ignore_ascii_case("vodka.exe") {
        RunnerKind::Vodka
    } else {
        RunnerKind::Generic
    }
}

pub fn detect_kind(root: &Path) -> RunnerKind {
    if root.join("vodka.exe").is_file() {
        RunnerKind::Vodka
    } else if root.join("bin").join("larp.exe").is_file() || root.join("larp.exe").is_file() {
        RunnerKind::LarpCity
    } else {
        RunnerKind::Generic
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

pub fn route_plugin_installed_in_candidates(layouts: &[RunnerLayout]) -> bool {
    if layouts.iter().any(|l| l.route_plugin_installed()) {
        return true;
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let mods = PathBuf::from(local).join("larp").join("mods");
        if mods.join("gtavimap_route.dll").is_file() || mods.join("gtavimap_route.asi").is_file() {
            return true;
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallTarget {
    pub scripts_dir: PathBuf,
    pub sync_path: PathBuf,
    pub plugin_dir: PathBuf,
    pub asi_path: PathBuf,
    pub needs_sync: bool,
    pub needs_asi: bool,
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
            if !asi_bytes.is_empty() && target.plugin_dir.is_dir() {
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
            let sync_dst = &target.sync_path;
            let existing = fs::read(sync_dst).ok();
            if existing.as_deref() != Some(sync_bytes) {
                if let Some(old) = existing.as_deref() {
                    let _ = fs::write(target.scripts_dir.join("gtavimap_sync.luau.bak"), old);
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
        Ok((written, asi_written))
    }
}

pub fn target_report(
    layouts: &[RunnerLayout],
    expected_sync: &[u8],
    expected_asi: &[u8],
) -> TargetReport {
    let mut seen: HashSet<String> = HashSet::new();
    let mut targets = Vec::new();
    for layout in layouts {
        for (idx, scripts) in layout.script_dirs.iter().enumerate() {
            if !scripts.is_dir() {
                continue;
            }
            let key = scripts
                .canonicalize()
                .unwrap_or_else(|_| scripts.clone())
                .to_string_lossy()
                .to_ascii_lowercase();
            if !seen.insert(key) {
                continue;
            }
            let sync_path = scripts.join("gtavimap_sync.luau");
            let needs_sync = if expected_sync.is_empty() {
                !sync_path.is_file()
            } else {
                fs::read(&sync_path).ok().as_deref() != Some(expected_sync)
            };
            let plugin_dir = layout
                .plugin_dirs
                .get(idx)
                .cloned()
                .unwrap_or_else(|| scripts.join("..").join("plugins"));
            let asi_path = plugin_dir.join("gtavimap_route.asi");
            let needs_asi = !expected_asi.is_empty()
                && plugin_dir.is_dir()
                && fs::read(&asi_path).ok().as_deref() != Some(expected_asi);
            if needs_sync || needs_asi {
                targets.push(InstallTarget {
                    scripts_dir: scripts.clone(),
                    sync_path,
                    plugin_dir,
                    asi_path,
                    needs_sync,
                    needs_asi,
                });
            }
        }
    }
    TargetReport { targets }
}

/// Runner folders checked for VODKA / LarpCity installs (data, scripts, plugins).
const COMMON_RUNNER_ROOTS: [&str; 4] = [
    r"C:\Games\Vodka",
    r"D:\Games\Vodka",
    r"D:\Games\Larp",
    r"C:\Games\Larp",
];

fn default_runner_roots(local: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = COMMON_RUNNER_ROOTS.iter().map(PathBuf::from).collect();
    if let Some(l) = local {
        roots.push(l.join("larp"));
        roots.push(l.join("vodka"));
    }
    roots
}

pub(crate) fn has_game_data(root: &Path) -> bool {
    root.join("data").join("7952987A").exists()
}

pub(crate) fn is_runner_root(root: &Path) -> bool {
    [root.to_path_buf(), root.join("bin")].into_iter().any(|dir| {
        dir.join("vodka.exe").is_file()
            || dir.join("larp.exe").is_file()
            || dir.join("vise_core.dll").is_file()
            || (dir.join("plugins").is_dir() && dir.join("scripts").is_dir())
    })
}

fn normalize_runner_dir(dir: &Path) -> PathBuf {
    if !dir.join("vodka.exe").is_file() && !has_game_data(dir) {
        if let Some(parent) = dir.parent() {
            if parent.join("data").exists() || parent.join("logs").exists() {
                return parent.to_path_buf();
            }
        }
    }
    dir.to_path_buf()
}

pub(crate) fn runner_dir_from_path(path: &Path) -> Option<PathBuf> {
    let mut dir = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    for _ in 0..4 {
        if is_runner_root(&dir) || has_game_data(&dir) {
            return Some(strip_verbatim_prefix(&normalize_runner_dir(&dir)));
        }
        let parent = dir.parent()?.to_path_buf();
        if parent == dir {
            break;
        }
        dir = parent;
    }
    None
}

fn find_first_game_root(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| has_game_data(p))
}

fn strip_verbatim_prefix(p: &Path) -> PathBuf {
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
    let mut dir = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    for _ in 0..4 {
        if has_game_data(&dir) {
            return Some(strip_verbatim_prefix(&dir));
        }
        let parent = dir.parent()?.to_path_buf();
        if parent == dir {
            break;
        }
        dir = parent;
    }
    None
}

fn roots_from_vodka_launcher_config() -> (Option<PathBuf>, Option<PathBuf>) {
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else {
        return (None, None);
    };
    let Ok(bytes) = fs::read(appdata.join("app.skuza.vodka").join("launcher-config.json")) else {
        return (None, None);
    };
    roots_from_config_json(&bytes)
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
    if let Some(exe) = path_for("larpExe") {
        if let Some(dir) = exe.parent().filter(|d| d.is_dir()) {
            if exe.is_file() || is_runner_root(dir) {
                runner = Some(normalize_runner_dir(dir));
            }
        }
        data = runner_root_from_path(exe);
    }
    for key in ["dataDir", "cacheDir"] {
        if data.is_none() {
            data = path_for(key).and_then(runner_root_from_path);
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
    if exe_dir.join("data").exists() || exe_dir.join("logs").exists() {
        return Some(exe_dir.to_path_buf());
    }
    if let Some(parent) = exe_dir.parent() {
        if parent.join("data").exists() || parent.join("logs").exists() {
            return Some(parent.to_path_buf());
        }
    }
    None
}

pub(crate) fn resolve_runner_from_exe(exe_path: &Path) -> Option<PathBuf> {
    Some(normalize_runner_dir(exe_path.parent()?))
}

pub fn discover_roots() -> (Option<PathBuf>, Option<PathBuf>) {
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
        let (cfg_data, cfg_runner) = roots_from_vodka_launcher_config();
        if larp_root.is_none() {
            larp_root = cfg_data;
        }
        if runner_root.is_none() {
            runner_root = cfg_runner;
        }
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
    (larp_root, runner_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_lnk(target: &str, working_dir: &str) -> Vec<u8> {
        let mut b = vec![0u8; 0x4C];
        b[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        let flags: u32 = 0x02 | 0x10 | 0x80;
        b[0x14..0x18].copy_from_slice(&flags.to_le_bytes());
        let mut li = vec![0u8; 0x24];
        let vol_off = 0x24usize;
        let vol = vec![0u8; 0x14];
        let mut unicode = Vec::new();
        for u in target.encode_utf16() {
            unicode.extend_from_slice(&u.to_le_bytes());
        }
        unicode.extend_from_slice(&0u16.to_le_bytes());
        let unicode_off = vol_off + vol.len();
        let ansi_off = unicode_off + unicode.len();
        let ansi = b"x\0".to_vec();
        let li_size = ansi_off + ansi.len();
        li[0..4].copy_from_slice(&(li_size as u32).to_le_bytes());
        li[4..8].copy_from_slice(&0x24u32.to_le_bytes());
        li[8..12].copy_from_slice(&1u32.to_le_bytes());
        li[12..16].copy_from_slice(&(vol_off as u32).to_le_bytes());
        li[16..20].copy_from_slice(&(ansi_off as u32).to_le_bytes());
        li[28..32].copy_from_slice(&(unicode_off as u32).to_le_bytes());
        let mut link_info = li;
        link_info.extend_from_slice(&vol);
        link_info.extend_from_slice(&unicode);
        link_info.extend_from_slice(&ansi);
        b.extend_from_slice(&link_info);
        let wd: Vec<u16> = working_dir.encode_utf16().collect();
        b.extend_from_slice(&(wd.len() as u16).to_le_bytes());
        for u in wd {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b
    }

    #[test]
    fn resolve_root_from_exe_handles_vodka_and_larpcity_layouts() {
        let base = std::env::temp_dir().join(format!("gtavimap_runner_exe_{}", std::process::id()));
        let vodka_root = base.join("Vodka");
        let larp_root = base.join("Larp");
        let larp_bin = larp_root.join("bin");
        let installed = base.join("InstalledVodka");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(vodka_root.join("data")).unwrap();
        fs::create_dir_all(larp_root.join("data")).unwrap();
        fs::create_dir_all(&larp_bin).unwrap();
        fs::create_dir_all(installed.join("plugins")).unwrap();
        fs::create_dir_all(installed.join("scripts")).unwrap();
        fs::write(installed.join("vodka.exe"), b"x").unwrap();

        assert_eq!(resolve_root_from_exe(&vodka_root.join("vodka.exe")), Some(vodka_root.clone()));
        assert_eq!(resolve_runner_from_exe(&vodka_root.join("vodka.exe")), Some(vodka_root.clone()));
        assert_eq!(resolve_root_from_exe(&larp_bin.join("larp.exe")), Some(larp_root.clone()));
        assert_eq!(resolve_runner_from_exe(&larp_bin.join("larp.exe")), Some(larp_root.clone()));
        assert_eq!(resolve_root_from_exe(&installed.join("vodka.exe")), None);
        assert_eq!(resolve_runner_from_exe(&installed.join("vodka.exe")), Some(installed));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn custom_runner_roots_found_from_paths_and_vodka_config() {
        let base = std::env::temp_dir().join(format!("gtavimap_cfg_roots_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let runner = base.join("Portable").join("VODKA");
        fs::create_dir_all(runner.join("data").join("7952987A")).unwrap();
        fs::create_dir_all(runner.join("bin")).unwrap();
        let exe = runner.join("bin").join("larp.exe");
        fs::write(&exe, b"x").unwrap();
        assert_eq!(runner_root_from_path(&exe), Some(runner.clone()));
        assert_eq!(runner_root_from_path(&runner.join("data")), Some(runner.clone()));
        assert_eq!(runner_root_from_path(&runner), Some(runner.clone()));
        assert_eq!(runner_root_from_path(&base.join("missing").join("x.exe")), None);
        let cfg = serde_json::json!({
            "paths": { "larpExe": exe, "dataDir": runner.join("data") }
        });
        assert_eq!(
            roots_from_config_json(cfg.to_string().as_bytes()),
            (Some(runner.clone()), Some(runner.clone()))
        );
        let cfg_data_only = serde_json::json!({ "paths": { "dataDir": runner.join("data") } });
        assert_eq!(roots_from_config_json(cfg_data_only.to_string().as_bytes()), (Some(runner.clone()), None));
        assert_eq!(roots_from_config_json(b"{}"), (None, None));
        assert_eq!(roots_from_config_json(b"not json"), (None, None));
        let install = base.join("Installed").join("VODKA");
        let data = base.join("Data").join("larp");
        fs::create_dir_all(install.join("plugins")).unwrap();
        fs::create_dir_all(install.join("scripts")).unwrap();
        fs::write(install.join("vodka.exe"), b"x").unwrap();
        fs::create_dir_all(data.join("data").join("7952987A")).unwrap();
        let cfg_installed = serde_json::json!({
            "paths": { "larpExe": install.join("vodka.exe"), "dataDir": data.join("data") }
        });
        assert_eq!(
            roots_from_config_json(cfg_installed.to_string().as_bytes()),
            (Some(data.clone()), Some(install.clone()))
        );
        let active = RunnerLayout::new(Some(data), install.clone(), RunnerKind::Vodka);
        assert_eq!(active.install_root, install);
        assert_eq!(active.script_dirs[0], active.install_root.join("scripts"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn shortcut_scan_finds_custom_runner_whatever_the_folder_or_shortcut_name() {
        let base = std::env::temp_dir().join(format!("gtavimap_lnk_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let runner = base.join("RandomFolder").join("Whatever");
        fs::create_dir_all(runner.join("data").join("7952987A")).unwrap();
        let script = runner.join("start.cmd");
        fs::write(&script, b"@echo off").unwrap();
        let desktop = base.join("Desktop");
        fs::create_dir_all(&desktop).unwrap();
        fs::write(
            desktop.join("My Game.lnk"),
            make_lnk(script.to_str().unwrap(), runner.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(roots_from_shortcuts(&[desktop]), (Some(runner.clone()), Some(runner.clone())));

        let desktop2 = base.join("Desktop2");
        fs::create_dir_all(&desktop2).unwrap();
        fs::write(desktop2.join("x.lnk"), make_lnk(r"Z:\nowhere\gone.exe", runner.to_str().unwrap())).unwrap();
        assert_eq!(roots_from_shortcuts(&[desktop2]), (Some(runner.clone()), Some(runner.clone())));

        let installed = base.join("Installed").join("VODKA");
        fs::create_dir_all(installed.join("plugins")).unwrap();
        fs::create_dir_all(installed.join("scripts")).unwrap();
        fs::write(installed.join("vodka.exe"), b"x").unwrap();
        let desktop3 = base.join("Desktop3");
        fs::create_dir_all(&desktop3).unwrap();
        fs::write(
            desktop3.join("VODKA.lnk"),
            make_lnk(
                installed.join("vodka-launcher.exe").to_str().unwrap(),
                installed.to_str().unwrap(),
            ),
        )
        .unwrap();
        assert_eq!(roots_from_shortcuts(&[desktop3]), (None, Some(installed)));

        let other = base.join("Other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("other.lnk"), make_lnk(r"C:\Windows\notepad.exe", r"C:\Windows")).unwrap();
        assert_eq!(roots_from_shortcuts(&[other]), (None, None));
        let junk = base.join("Junk");
        fs::create_dir_all(&junk).unwrap();
        fs::write(junk.join("broken.lnk"), b"\x4c\x00\x00\x00junkjunk").unwrap();
        assert_eq!(roots_from_shortcuts(&[junk]), (None, None));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn default_runner_roots_cover_documented_folders_and_pick_first_with_game_data() {
        let local = Path::new(r"L:\LocalAppData");
        let roots = default_runner_roots(Some(local));
        for want in [
            r"C:\Games\Vodka",
            r"D:\Games\Vodka",
            r"D:\Games\Larp",
            r"C:\Games\Larp",
            r"L:\LocalAppData\larp",
            r"L:\LocalAppData\vodka",
        ] {
            assert!(roots.contains(&PathBuf::from(want)), "missing {want}");
        }
        assert!(!default_runner_roots(None).iter().any(|p| p.starts_with(r"L:")));

        let base = std::env::temp_dir().join(format!("gtavimap_roots_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let empty = base.join("empty");
        let vodka = base.join("vodka");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(vodka.join("data").join("7952987A")).unwrap();
        assert_eq!(find_first_game_root(vec![empty.clone(), vodka.clone()]), Some(vodka.clone()));
        assert_eq!(find_first_game_root(vec![empty]), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lnk_parser_and_command_token_split() {
        let lnk = make_lnk(r"D:\My Games\Larp\series-s.cmd", r"D:\My Games\Larp");
        let info = parse_lnk(&lnk).expect("valid synthetic shortcut");
        assert_eq!(info.target.as_deref(), Some(r"D:\My Games\Larp\series-s.cmd"));
        assert_eq!(info.working_dir.as_deref(), Some(r"D:\My Games\Larp"));
        assert!(parse_lnk(b"not a shortcut").is_none());
        assert!(parse_lnk(&[0x4C, 0, 0, 0]).is_none());
        assert!(parse_lnk(&[]).is_none());
        assert_eq!(
            split_cmd_tokens(r#"/c "D:\My Games\Larp\series-s.cmd" --fast"#),
            vec![r"/c".to_string(), r"D:\My Games\Larp\series-s.cmd".to_string(), "--fast".to_string()]
        );
    }

    #[test]
    fn target_report_and_install_share_one_layout_list() {
        let dir = std::env::temp_dir().join(format!("gtavimap_targets_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vodka = dir.join("Vodka");
        let larp = dir.join("Larp");
        fs::create_dir_all(vodka.join("scripts")).unwrap();
        fs::create_dir_all(vodka.join("plugins")).unwrap();
        fs::create_dir_all(larp.join("bin").join("scripts")).unwrap();
        fs::write(larp.join("bin").join("scripts").join("gtavimap_sync.luau"), b"--v2").unwrap();
        let layouts = vec![RunnerLayout::for_root(&vodka), RunnerLayout::for_root(&larp)];
        let report = target_report(&layouts, b"--v2", b"ASI_V2");
        assert_eq!(report.scripts_dirs(), vec![vodka.join("scripts")]);
        assert!(report.need_sync() && report.need_asi());
        assert_eq!(report.places(), vec![vodka.display().to_string()]);
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (2, 1));
        assert!(target_report(&layouts, b"--v2", b"ASI_V2").is_empty());

        fs::write(vodka.join("scripts").join("gtavimap_sync.luau"), b"OLD").unwrap();
        let report = target_report(&layouts, b"--v2", b"ASI_V2");
        assert_eq!(report.scripts_dirs(), vec![vodka.join("scripts")]);
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (1, 0));
        assert_eq!(fs::read(vodka.join("scripts").join("gtavimap_sync.luau.bak")).unwrap(), b"OLD");

        fs::write(vodka.join("plugins").join("gtavimap_route.asi"), b"OLD").unwrap();
        fs::write(vodka.join("scripts").join("gtavimap_sync.luau"), b"--v2").unwrap();
        let report = target_report(&layouts, b"--v2", b"ASI_V2");
        assert!(report.need_asi() && !report.need_sync());
        assert_eq!(report.scripts_dirs(), vec![vodka.join("scripts")]);
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (1, 1));

        // A scripts dir without a plugins dir is not ASI-eligible.
        let no_plugins = dir.join("NoPlugins");
        fs::create_dir_all(no_plugins.join("scripts")).unwrap();
        fs::write(no_plugins.join("scripts").join("gtavimap_sync.luau"), b"--v2").unwrap();
        let layouts = vec![RunnerLayout::for_root(&no_plugins)];
        assert!(target_report(&layouts, b"--v2", b"ASI_V2").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
