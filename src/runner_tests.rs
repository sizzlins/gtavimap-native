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
        let active = RunnerLayout::new(Some(data), install.clone());
        assert_eq!(active.install_root, install);
        assert_eq!(active.script_dirs()[0], active.install_root.join("scripts"));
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
            r"C:\Games\Tequila",
            r"D:\Games\Tequila",
            r"D:\Games\Larp",
            r"C:\Games\Larp",
            r"C:\Games\Darner",
            r"D:\Games\Darner",
            r"L:\LocalAppData\larp",
            r"L:\LocalAppData\vodka",
            r"L:\LocalAppData\tequila",
            r"L:\LocalAppData\darner",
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
        let asi_v2_sha = format!("{:x}", sha2::Sha256::digest(b"ASI_V2"));
        let report = target_report(&layouts, b"--v2", Some(&asi_v2_sha));
        assert_eq!(report.scripts_dirs(), vec![vodka.join("scripts")]);
        assert!(report.need_sync() && report.need_asi());
        assert_eq!(report.places(), vec![vodka.display().to_string()]);
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (2, 1));
        assert!(target_report(&layouts, b"--v2", Some(&asi_v2_sha)).is_empty());
        assert!(target_report(&layouts, b"--v2", None).is_empty());

        fs::write(vodka.join("scripts").join("gtavimap_sync.luau"), b"OLD").unwrap();
        let report = target_report(&layouts, b"--v2", Some(&asi_v2_sha));
        assert_eq!(report.scripts_dirs(), vec![vodka.join("scripts")]);
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (1, 0));
        assert_eq!(fs::read(vodka.join("scripts").join("gtavimap_sync.luau.bak")).unwrap(), b"OLD");

        fs::write(vodka.join("plugins").join("gtavimap_route.asi"), b"OLD").unwrap();
        fs::write(vodka.join("scripts").join("gtavimap_sync.luau"), b"--v2").unwrap();
        let report = target_report(&layouts, b"--v2", Some(&asi_v2_sha));
        assert!(report.need_asi() && !report.need_sync());
        assert_eq!(report.scripts_dirs(), vec![vodka.join("scripts")]);
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (1, 1));

        // A scripts dir without a plugins dir is not ASI-eligible.
        let no_plugins = dir.join("NoPlugins");
        fs::create_dir_all(no_plugins.join("scripts")).unwrap();
        fs::write(no_plugins.join("scripts").join("gtavimap_sync.luau"), b"--v2").unwrap();
        let layouts = vec![RunnerLayout::for_root(&no_plugins)];
        assert!(target_report(&layouts, b"--v2", Some(&asi_v2_sha)).is_empty());

        // An existing mods\gtavimap_route.asi suppresses installing a duplicate in plugins\.
        let mods_asi = dir.join("ModsAsi");
        fs::create_dir_all(mods_asi.join("scripts")).unwrap();
        fs::create_dir_all(mods_asi.join("plugins")).unwrap();
        fs::create_dir_all(mods_asi.join("mods")).unwrap();
        fs::write(mods_asi.join("mods").join("gtavimap_route.asi"), b"EXISTING").unwrap();
        let mods_layout = RunnerLayout::for_root(&mods_asi);
        assert!(mods_layout.route_plugin_installed());
        let report = target_report(&[mods_layout], b"--v2", Some(&asi_v2_sha));
        assert!(report.need_sync() && !report.need_asi());
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (1, 0));
        assert!(!mods_asi.join("plugins").join("gtavimap_route.asi").exists());

        // An existing x3GPS plugin suppresses installing gtavimap_route.asi while still installing sync.
        let x3 = dir.join("WithX3Gps");
        fs::create_dir_all(x3.join("scripts")).unwrap();
        fs::create_dir_all(x3.join("plugins")).unwrap();
        fs::write(x3.join("plugins").join("x3GPS.dll"), b"X3GPS").unwrap();
        let x3_layout = RunnerLayout::for_root(&x3);
        assert!(x3_layout.has_x3gps());
        let report = target_report(&[x3_layout], b"--v2", Some(&asi_v2_sha));
        assert!(report.need_sync() && !report.need_asi());
        assert_eq!(report.install(b"--v2", b"ASI_V2").unwrap(), (1, 0));
        assert!(!x3.join("plugins").join("gtavimap_route.asi").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn larpcity_layout_keeps_legacy_target_order_and_exe_mod_storage_order() {
        let dir = std::env::temp_dir().join(format!("gtavimap_larp_order_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("Larp");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin").join("larp.exe"), b"x").unwrap();
        for scripts in [root.join("scripts"), root.join("bin").join("scripts")] {
            fs::create_dir_all(&scripts).unwrap();
            fs::write(scripts.join("gtavimap_sync.luau"), b"OLD").unwrap();
            fs::create_dir_all(scripts.join(".data")).unwrap();
            fs::write(scripts.join(".data").join("gtavimap_sync.json"), b"{}").unwrap();
        }
        let layout = RunnerLayout::for_root(&root);
        assert_eq!(
            layout.script_dirs(),
            [root.join("scripts"), root.join("bin").join("scripts")]
        );
        let report = target_report(&[layout.clone(), layout.clone()], b"NEW", None);
        assert_eq!(
            report.scripts_dirs(),
            vec![root.join("scripts"), root.join("bin").join("scripts")]
        );
        assert_eq!(
            report.places(),
            vec![root.display().to_string(), root.join("bin").display().to_string()]
        );
        assert_eq!(
            layout.mod_storage_file(false),
            Some(root.join("scripts").join(".data").join("gtavimap_sync.json"))
        );
        assert_eq!(
            layout.mod_storage_file(true),
            Some(root.join("bin").join("scripts").join(".data").join("gtavimap_sync.json"))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_preserves_sync_on_empty_bytes_keeps_original_bak_and_avoids_duplicate_mod_dll() {
        let dir = std::env::temp_dir().join(format!("gtavimap_install_safe_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vodka = dir.join("Vodka");
        fs::create_dir_all(vodka.join("scripts")).unwrap();
        fs::create_dir_all(vodka.join("plugins")).unwrap();
        fs::write(vodka.join("scripts").join("gtavimap_sync.luau"), b"USER_CUSTOM").unwrap();

        let layouts = vec![RunnerLayout::for_root(&vodka)];
        let asi_v1_sha = format!("{:x}", sha2::Sha256::digest(b"ASI_V1"));
        let report = target_report(&layouts, b"", Some(&asi_v1_sha));
        assert!(report.need_asi() && !report.need_sync());
        assert_eq!(report.install(b"", b"ASI_V1").unwrap(), (1, 1));
        assert_eq!(
            fs::read(vodka.join("scripts").join("gtavimap_sync.luau")).unwrap(),
            b"USER_CUSTOM",
            "empty sync_bytes must not wipe an existing sync script"
        );

        // Two updates preserve the original .bak created on the first update.
        let r1 = target_report(&layouts, b"V1", Some(&asi_v1_sha));
        assert_eq!(r1.install(b"V1", b"ASI_V1").unwrap(), (1, 0));
        assert_eq!(fs::read(vodka.join("scripts").join("gtavimap_sync.luau.bak")).unwrap(), b"USER_CUSTOM");
        let r2 = target_report(&layouts, b"V2", Some(&asi_v1_sha));
        assert_eq!(r2.install(b"V2", b"ASI_V1").unwrap(), (1, 0));
        assert_eq!(fs::read(vodka.join("scripts").join("gtavimap_sync.luau.bak")).unwrap(), b"USER_CUSTOM");

        // Existing mods\gtavimap_route.dll suppresses duplicate plugins\gtavimap_route.asi install.
        let with_mod_dll = dir.join("LarpMods");
        fs::create_dir_all(with_mod_dll.join("scripts")).unwrap();
        fs::create_dir_all(with_mod_dll.join("plugins")).unwrap();
        fs::create_dir_all(with_mod_dll.join("mods")).unwrap();
        fs::write(with_mod_dll.join("scripts").join("gtavimap_sync.luau"), b"V2").unwrap();
        fs::write(with_mod_dll.join("mods").join("gtavimap_route.dll"), b"DLL").unwrap();
        let mod_layouts = vec![RunnerLayout::for_root(&with_mod_dll)];
        assert!(target_report(&mod_layouts, b"V2", Some(&asi_v1_sha)).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tequila_layout_and_launcher_config_resolution_are_isolated_from_vodka() {
        let base = std::env::temp_dir().join(format!("gtavimap_tequila_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let tequila_install = base.join("tequila-win64");
        let tequila_data = base.join("app.tequila.launcher");
        let vodka_install = base.join("vodka-win64");
        let vodka_data = base.join("app.skuza.vodka");
        fs::create_dir_all(tequila_install.join("plugins")).unwrap();
        fs::create_dir_all(tequila_install.join("scripts")).unwrap();
        fs::write(tequila_install.join("tequila.exe"), b"x").unwrap();
        fs::create_dir_all(tequila_data.join("data").join("7952987A")).unwrap();
        fs::create_dir_all(vodka_install.join("plugins")).unwrap();
        fs::create_dir_all(vodka_install.join("scripts")).unwrap();
        fs::write(vodka_install.join("vodka.exe"), b"x").unwrap();
        fs::create_dir_all(vodka_data.join("data").join("7952987A")).unwrap();

        assert!(is_runner_root(&tequila_install));
        assert_eq!(
            resolve_runner_from_exe(&tequila_install.join("tequila.exe")),
            Some(tequila_install.clone())
        );

        let vodka_cfg = serde_json::json!({
            "paths": {
                "larpExe": vodka_install.join("vodka.exe"),
                "dataDir": vodka_data.join("data")
            }
        });
        let tequila_cfg = serde_json::json!({
            "paths": {
                "larpExe": tequila_install.join("tequila.exe"),
                "dataDir": tequila_data.join("data")
            }
        });
        let configs = vec![
            ("app.skuza.vodka", vodka_cfg.to_string().into_bytes()),
            ("app.tequila.launcher", tequila_cfg.to_string().into_bytes()),
        ];

        assert_eq!(
            resolve_data_root_from_configs_for_exe(&configs, &tequila_install.join("tequila.exe")),
            Some(tequila_data.clone())
        );
        assert_eq!(
            resolve_data_root_from_configs_for_exe(&configs, &vodka_install.join("vodka.exe")),
            Some(vodka_data.clone())
        );
        assert_eq!(
            resolve_data_root_from_configs_for_runner(&configs, &tequila_install),
            Some(tequila_data.clone())
        );
        assert_eq!(
            resolve_data_root_from_configs_for_runner(&configs, &vodka_install),
            Some(vodka_data.clone())
        );

        // Even if tequila.exe runs from another folder, filename fallback still picks Tequila's data dir.
        let moved_tequila = base.join("other-tequila").join("tequila.exe");
        fs::create_dir_all(moved_tequila.parent().unwrap()).unwrap();
        fs::write(&moved_tequila, b"x").unwrap();
        assert_eq!(
            resolve_data_root_from_configs_for_exe(&configs, &moved_tequila),
            Some(tequila_data.clone())
        );

        // Explicit dataDir in launcher-config.json wins over a stale parent `data\7952987A` folder.
        fs::create_dir_all(base.join("data").join("7952987A")).unwrap();
        assert_eq!(
            roots_from_config_json(tequila_cfg.to_string().as_bytes()),
            (Some(tequila_data), Some(tequila_install))
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn darner_native_layout_data_resolution_and_mods_install_work() {
        let base = std::env::temp_dir().join(format!("gtavimap_darner_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let darner = base.join("Darner");
        let native_dir = darner.join("native");
        let local_app = base.join("LocalAppData");
        let darner_data = local_app.join("darner");
        fs::create_dir_all(&native_dir).unwrap();
        fs::write(darner.join("darner.exe"), b"x").unwrap();
        fs::write(native_dir.join("darner.exe"), b"x").unwrap();
        fs::create_dir_all(darner_data.join("data").join("7952987A")).unwrap();

        assert!(is_runner_root(&darner));
        assert_eq!(resolve_runner_from_exe(&native_dir.join("darner.exe")), Some(darner.clone()));
        assert_eq!(resolve_runner_from_exe(&darner.join("darner.exe")), Some(darner.clone()));

        let tequila = base.join("Tequila");
        fs::create_dir_all(tequila.join("native")).unwrap();
        fs::write(tequila.join("tequila.exe"), b"x").unwrap();
        fs::write(tequila.join("native").join("tequila.exe"), b"x").unwrap();
        assert_eq!(resolve_runner_from_exe(&tequila.join("native").join("tequila.exe")), Some(tequila.clone()));
        fs::create_dir_all(tequila.join("data").join("7952987A")).unwrap();
        assert_eq!(resolve_data_root_for_exe(&tequila.join("native").join("tequila.exe")), Some(tequila));

        // A Darner exe inside a game folder with a parent `Data\` folder stays in the game folder.
        let game_root = base.join("Grand Theft Auto VI");
        let game_dir = game_root.join("game");
        fs::create_dir_all(game_root.join("Data")).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(game_dir.join("darner.exe"), b"x").unwrap();
        assert_eq!(resolve_runner_from_exe(&game_dir.join("darner.exe")), Some(game_dir.clone()));

        // Data root resolution follows DARNER_DATA_DIR > DARNER_HOME > %LOCALAPPDATA%\darner.
        assert_eq!(
            darner_data_root_from(None, None, Some(&local_app)),
            Some(darner_data.clone())
        );
        let custom_home = base.join("CustomDarnerHome");
        fs::create_dir_all(custom_home.join("data").join("7952987A")).unwrap();
        assert_eq!(
            darner_data_root_from(None, Some(&custom_home), Some(&local_app)),
            Some(custom_home.clone())
        );
        let custom_data_parent = base.join("CustomDataParent");
        fs::create_dir_all(custom_data_parent.join("data").join("7952987A")).unwrap();
        assert_eq!(
            darner_data_root_from(
                Some(&custom_data_parent.join("data")),
                Some(&custom_home),
                Some(&local_app),
            ),
            Some(custom_data_parent.clone())
        );

        // One-click install targets `<darner_dir>\mods\gtavimap_route.asi` without needing VISE `scripts\`.
        let layout = RunnerLayout::new(Some(darner_data.clone()), darner.clone());
        let asi_sha = format!("{:x}", sha2::Sha256::digest(b"ASI_DARNER"));
        let report = target_report(&[layout.clone()], b"--sync", Some(&asi_sha));
        assert!(!report.need_sync() && report.need_asi());
        assert_eq!(report.places(), vec![darner.display().to_string()]);
        assert_eq!(report.install(b"--sync", b"ASI_DARNER").unwrap(), (1, 1));
        assert!(darner.join("mods").join("gtavimap_route.asi").is_file());
        assert!(!darner.join("scripts").exists());
        assert!(layout.route_plugin_installed());
        assert!(target_report(&[layout.clone()], b"--sync", Some(&asi_sha)).is_empty());

        // x3GPS in %LOCALAPPDATA%\darner\mods\ suppresses gtavimap_route.asi installation.
        fs::remove_file(darner.join("mods").join("gtavimap_route.asi")).unwrap();
        fs::create_dir_all(darner_data.join("mods")).unwrap();
        fs::write(darner_data.join("mods").join("x3GPS.asi"), b"X3").unwrap();
        assert!(layout.has_x3gps());
        assert!(target_report(&[layout], b"--sync", Some(&asi_sha)).is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tequila_without_vise_installs_route_mod_into_mods_and_ignores_vicelauncher_logs() {
        let base = std::env::temp_dir().join(format!("gtavimap_tequila_vl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ws = base.join("Ports");
        let port = ws.join("recompdev-tequila");
        let app = port.join("app");
        let larp_data = base.join("LocalLarp");
        fs::create_dir_all(app.join("scripts")).unwrap();
        fs::create_dir_all(app.join("mods")).unwrap();
        fs::create_dir_all(port.join("logs")).unwrap();
        fs::create_dir_all(larp_data.join("data").join("7952987A")).unwrap();
        fs::write(app.join("tequila.exe"), b"x").unwrap();
        fs::write(app.join("scripts").join("get-runtimes.ps1"), b"# ps1").unwrap();
        fs::write(port.join("logs").join("launch.log"), b"log").unwrap();

        // ViceLauncher's `logs\launch.log` parent folder is not a portable game data root.
        assert_eq!(resolve_root_from_exe(&app.join("tequila.exe")), None);
        assert_eq!(resolve_runner_from_exe(&app.join("tequila.exe")), Some(app.clone()));

        // ViceLauncher settings.json resolves `<workspaceRoot>\<selectedPort>\app`.
        let vl_cfg = serde_json::json!({
            "workspaceRoot": ws,
            "selectedPort": "recompdev-tequila",
            "recentPorts": ["recompdev-tequila"]
        });
        assert_eq!(
            runner_from_vicelauncher_json(vl_cfg.to_string().as_bytes()),
            Some(app.clone())
        );

        // Tequila ships `scripts\get-runtimes.ps1` without VISE: install `mods\gtavimap_route.asi`,
        // do not drop `gtavimap_sync.luau` into the PowerShell scripts folder.
        let layout = RunnerLayout::new(Some(larp_data), app.clone());
        let asi_sha = format!("{:x}", sha2::Sha256::digest(b"ASI_TEQUILA"));
        let report = target_report(&[layout.clone()], b"--sync", Some(&asi_sha));
        assert!(!report.need_sync() && report.need_asi());
        assert_eq!(report.places(), vec![app.display().to_string()]);
        assert_eq!(report.install(b"--sync", b"ASI_TEQUILA").unwrap(), (1, 1));
        assert!(app.join("mods").join("gtavimap_route.asi").is_file());
        assert!(!app.join("scripts").join("gtavimap_sync.luau").exists());
        assert!(layout.route_plugin_installed());
        assert!(target_report(&[layout.clone()], b"--sync", Some(&asi_sha)).is_empty());

        // Once VISE (`plugins\`) is added to Tequila, sync script installs normally without duplicating ASI.
        fs::create_dir_all(app.join("plugins")).unwrap();
        let report = target_report(&[layout], b"--sync", Some(&asi_sha));
        assert!(report.need_sync() && !report.need_asi());

        let _ = fs::remove_dir_all(&base);
    }
