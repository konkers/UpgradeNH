use std::fs::{self, File};
use std::time::Duration;

use tempfile::tempdir;
use upgradenh_core::baseline::pipeline::{
    BaselineRepoIndex, CaptureOptions, capture_baseline_bundle, compute_sync_plan,
    update_baseline_repo_index,
};
use upgradenh_core::baseline::{BaselineBundle, write_bundle_zst};
use upgradenh_core::release::{self, GtnhReleaseEntry};
use upgradenh_core::zip_io::SimpleZipWriter;
use upgradenh_core::{
    CancelToken, JavaVariant, PlanOptions, PrismCaptureStatus, TargetSource, build_upgrade_plan,
    check_required_baselines, execute_upgrade_plan, finalize_prism_baseline_capture,
    poll_prism_baseline_status, prepare_prism_baseline_instance,
};

#[test]
fn full_end_to_end_upgrade_and_selective_save_filtering() {
    let dir = tempdir().unwrap();
    let instances_dir = dir.path().join("instances");
    let old_inst = instances_dir.join("GTNH-2.7.4");
    let old_mc = old_inst.join("minecraft");
    fs::create_dir_all(old_mc.join("config/GregTech")).unwrap();
    fs::create_dir_all(old_mc.join("serverutilities")).unwrap();
    fs::create_dir_all(old_mc.join("mods")).unwrap();
    fs::create_dir_all(old_mc.join("saves/MainWorld")).unwrap();
    fs::create_dir_all(old_mc.join("saves/CreativeTest")).unwrap();
    fs::create_dir_all(old_mc.join("saves/NEI/global")).unwrap();
    fs::create_dir_all(old_mc.join("saves/NEI/local/MainWorld")).unwrap();
    fs::create_dir_all(old_mc.join("saves/NEI/local/CreativeTest")).unwrap();
    fs::create_dir_all(old_mc.join("journeymap/data/sp/MainWorld")).unwrap();
    fs::create_dir_all(old_mc.join("journeymap/data/sp/CreativeTest")).unwrap();
    fs::create_dir_all(old_mc.join("visualprospecting/client")).unwrap();

    // Old instance.cfg (Java 8 with obsolete CMS flag + 12GB RAM)
    fs::write(
        old_inst.join("instance.cfg"),
        "InstanceType=OneSix\nname=GTNH 2.7.4\nOverrideMemory=true\nMinMemAlloc=4096\nMaxMemAlloc=12288\nJvmArgs=-XX:+UseConcMarkSweepGC -Dfml.readTimeout=180\n",
    )
    .unwrap();
    fs::write(
        old_inst.join("mmc-pack.json"),
        r#"{"components":[{"uid":"org.lwjgl","version":"2.9.4"}]}"#,
    )
    .unwrap();

    // Worlds
    fs::write(old_mc.join("saves/MainWorld/level.dat"), b"dummy").unwrap();
    fs::write(old_mc.join("saves/CreativeTest/level.dat"), b"dummy").unwrap();
    fs::write(
        old_mc.join("saves/NEI/global/bookmarks.ini"),
        "item=gregtech:meta.item\n",
    )
    .unwrap();
    fs::write(
        old_mc.join("saves/NEI/local/MainWorld/world.ini"),
        "main=1\n",
    )
    .unwrap();
    fs::write(
        old_mc.join("saves/NEI/local/CreativeTest/world.ini"),
        "creative=1\n",
    )
    .unwrap();
    fs::write(
        old_mc.join("journeymap/data/sp/MainWorld/tile.png"),
        b"pngdata",
    )
    .unwrap();
    fs::write(
        old_mc.join("journeymap/data/sp/CreativeTest/tile.png"),
        b"pngdata",
    )
    .unwrap();
    fs::write(old_mc.join("visualprospecting/client/ores.dat"), b"veins").unwrap();

    // User mods: 1 pack mod, 1 OptiFine (incompatible with Angelica), 1 custom QoL mod, plus disabled DefaultServerList
    fs::write(old_mc.join("mods/gregtech-5.09.50.jar"), b"gt274").unwrap();
    fs::write(old_mc.join("mods/OptiFine_1.7.10_HD_U_E7.jar"), b"optifine").unwrap();
    fs::write(old_mc.join("mods/MyCustomHud-1.0.jar"), b"customhud").unwrap();
    fs::write(
        old_mc.join("mods/defaultserverlist-1.7.4.jar.disabled"),
        b"dsl274",
    )
    .unwrap();

    // User configs in 2.7.4
    fs::write(
        old_mc.join("serverutilities/serverutilities.cfg"),
        "# SU\nworld {\n    B:chunk_claiming=true\n    B:chunk_loading=true\n}\n",
    )
    .unwrap();
    fs::write(
        old_mc.join("config/GregTech/GregTech.cfg"),
        "pollution {\n    B:EnablePollution=false\n}\n",
    )
    .unwrap();
    fs::write(
        old_mc.join("options.txt"),
        "fov:0.25\nkey_jm.fullscreen:50\nkey_Gravi Fly Key:34:SHIFT\nlastServer:play.gtnh.com\n",
    )
    .unwrap();

    // Build precomputed V1 baseline bundle (Z1 + L1)
    let mut b1 = BaselineBundle::default();
    b1.shipped.insert_config(
        "serverutilities/serverutilities.cfg",
        "# SU\nworld {\n    B:chunk_claiming=false\n    B:chunk_loading=false\n}\n".into(),
    );
    b1.shipped.insert_config(
        "config/GregTech/GregTech.cfg",
        "pollution {\n    B:EnablePollution=true\n}\n".into(),
    );
    b1.shipped
        .insert_config("config/defaultkeys.txt", "key_jm.fullscreen:36\n".into());
    b1.shipped.mod_hashes.insert(
        "gregtech-5.09.50.jar".into(),
        release::sha256_file(&old_mc.join("mods/gregtech-5.09.50.jar")).unwrap(),
    );
    let b1_path = dir.path().join("gtnh-2.7.4-java8.bundle.zst");
    write_bundle_zst(&b1_path, &b1).unwrap();

    // Build target V2 (2.8.0 Java 17-25) release `.zip`
    let v2_zip_path = dir.path().join("GT_New_Horizons_2.8.0_Java_17-25.zip");
    {
        let f = File::create(&v2_zip_path).unwrap();
        let mut zw = SimpleZipWriter::new(f);
        zw.add_file(
            "instance.cfg",
            b"InstanceType=OneSix\nname=GTNH 2.8.0\nJvmArgs=--add-opens java.base/java.lang=ALL-UNNAMED\n",
        )
        .unwrap();
        zw.add_file(
            "mmc-pack.json",
            br#"{"components":[{"uid":"org.lwjgl3","version":"3.3.3"}]}"#,
        )
        .unwrap();
        zw.add_file("minecraft/mods/lwjgl3ify-2.1.0.jar", b"lwjgl3ify")
            .unwrap();
        zw.add_file("minecraft/mods/angelica-1.0.0.jar", b"angelica")
            .unwrap();
        zw.add_file("minecraft/mods/defaultserverlist-1.7.4.jar", b"dsl280")
            .unwrap();
        zw.add_file(
            "minecraft/serverutilities/serverutilities.cfg",
            b"# Official GTNH 2.8.0 SU Header\nworld {\n    B:chunk_claiming=false\n    B:chunk_loading=false\n    B:new_28_feature=true\n}\n",
        )
        .unwrap();
        zw.add_file(
            "minecraft/config/GregTech/GregTech.cfg",
            b"# GT 2.8.0\npollution {\n    B:EnablePollution=true\n    I:newThreshold=5000\n}\n",
        )
        .unwrap();
        zw.add_file(
            "minecraft/config/defaultkeys.txt",
            b"key_jm.fullscreen:36\n",
        )
        .unwrap();
        zw.add_file("minecraft/config/modpack-update", b"").unwrap();
        zw.finish().unwrap();
    }

    let target_source = TargetSource::LocalArchive {
        zip_path: v2_zip_path,
        gtnh_version: Some("2.8.0".into()),
        java_variant: JavaVariant::Java17To25,
    };

    // Verify clean baselines are required by default when V2's first-launch baseline is missing!
    let missing_err = build_upgrade_plan(
        &old_inst,
        target_source.clone(),
        &PlanOptions {
            new_instance_name: Some("GTNH-2.8.0-Upgraded".into()),
            output_parent_dir: Some(instances_dir.clone()),
            old_baseline_bundle_path: Some(b1_path.clone()),
            excluded_saves: vec!["CreativeTest".into()],
            ..Default::default()
        },
        |_| {},
    );
    assert!(
        missing_err.is_err(),
        "build_upgrade_plan must require clean baselines by default"
    );

    // Exercise the guided Prism baseline capture flow for the missing V2 baseline
    let check = check_required_baselines(
        &old_inst,
        &target_source,
        &PlanOptions {
            output_parent_dir: Some(instances_dir.clone()),
            old_baseline_bundle_path: Some(b1_path.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(check.missing.len(), 1);
    let prepared = prepare_prism_baseline_instance(
        &check.missing[0],
        &instances_dir,
        &CancelToken::new(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        poll_prism_baseline_status(&prepared),
        PrismCaptureStatus::WaitingForLaunch
    );
    // Simulate the user launching & quitting `UpgradeNH Baseline (2.8.0)` in Prism Launcher
    fs::write(
        prepared.instance_dir.join("minecraft/options.txt"),
        "fov:0.0\nkey_jm.fullscreen:36\n",
    )
    .unwrap();
    assert!(matches!(
        poll_prism_baseline_status(&prepared),
        PrismCaptureStatus::ReadyToCapture { .. }
    ));
    let b2_cached_path = finalize_prism_baseline_capture(&prepared, true).unwrap();
    assert!(!prepared.instance_dir.exists());

    let plan = build_upgrade_plan(
        &old_inst,
        target_source,
        &PlanOptions {
            new_instance_name: Some("GTNH-2.8.0-Upgraded".into()),
            output_parent_dir: Some(instances_dir.clone()),
            old_baseline_bundle_path: Some(b1_path),
            new_baseline_bundle_path: Some(b2_cached_path.clone()),
            excluded_saves: vec!["CreativeTest".into()],
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();
    let _ = fs::remove_file(&b2_cached_path);

    // OptiFine must be flagged incompatible & disabled; MyCustomHud enabled
    let optifine = plan
        .custom_mods
        .iter()
        .find(|m| m.file_name.contains("OptiFine"))
        .unwrap();
    assert!(!optifine.compatible && !optifine.enabled);
    let custom_hud = plan
        .custom_mods
        .iter()
        .find(|m| m.file_name.contains("MyCustomHud"))
        .unwrap();
    assert!(custom_hud.compatible && custom_hud.enabled);

    let receipt = execute_upgrade_plan(&plan, &CancelToken::new(), |_| {}).unwrap();
    let new_root = receipt.new_instance_dir;
    let new_mc = new_root.join("minecraft");

    // 1. Selected world & coupled data migrated; excluded world & coupled data skipped!
    assert!(new_mc.join("saves/MainWorld/level.dat").is_file());
    assert!(
        new_mc
            .join("journeymap/data/sp/MainWorld/tile.png")
            .is_file()
    );
    assert!(new_mc.join("saves/NEI/local/MainWorld/world.ini").is_file());
    assert!(new_mc.join("saves/NEI/global/bookmarks.ini").is_file());
    assert!(!new_mc.join("saves/CreativeTest").exists());
    assert!(!new_mc.join("journeymap/data/sp/CreativeTest").exists());
    assert!(!new_mc.join("saves/NEI/local/CreativeTest").exists());

    // 2. Surgical config patches preserved 2.8.0 comments & new keys while applying user tweaks
    let su_out = fs::read_to_string(new_mc.join("serverutilities/serverutilities.cfg")).unwrap();
    assert!(su_out.contains("# Official GTNH 2.8.0 SU Header"));
    assert!(su_out.contains("B:chunk_loading=true"));
    assert!(su_out.contains("B:new_28_feature=true"));

    let gt_out = fs::read_to_string(new_mc.join("config/GregTech/GregTech.cfg")).unwrap();
    assert!(gt_out.contains("B:EnablePollution=false"));
    assert!(gt_out.contains("I:newThreshold=5000"));

    // 3. LWJGL2 keycode 50 ('M') & modifier chord `34:SHIFT` ('Shift + G') preserved verbatim, and `lastServer` noise omitted!
    let opts_out = fs::read_to_string(new_mc.join("options.txt")).unwrap();
    assert!(opts_out.contains("key_jm.fullscreen:50"));
    assert!(opts_out.contains("key_Gravi Fly Key:34:SHIFT"));
    assert!(opts_out.contains("fov:0.25"));
    assert!(!opts_out.contains("lastServer"));

    // 4. Launcher `instance.cfg` kept Java 17 `--add-opens`, stripped CMS GC, and carried 12288 MB RAM
    let icfg_out = fs::read_to_string(new_root.join("instance.cfg")).unwrap();
    assert!(icfg_out.contains("MaxMemAlloc=12288"));
    assert!(icfg_out.contains("--add-opens"));
    assert!(!icfg_out.contains("UseConcMarkSweepGC"));
    assert!(!new_mc.join("mods/OptiFine_1.7.10_HD_U_E7.jar").exists());
    assert!(new_mc.join("mods/MyCustomHud-1.0.jar").is_file());
    assert!(
        !new_mc.join("mods/defaultserverlist-1.7.4.jar").exists()
            && new_mc
                .join("mods/defaultserverlist-1.7.4.jar.disabled")
                .is_file(),
        "DefaultServerList should be automatically disabled in upgraded instance"
    );
    assert!(receipt.disabled_default_server_list);
    assert!(new_root.join(".upgradenh/receipt.json").is_file());
}

#[test]
#[cfg(unix)]
fn phase5_baseline_pipeline_capture_and_index_update() {
    let dir = tempdir().unwrap();
    let zip_path = dir.path().join("GT_New_Horizons_2.8.0_Java_17-25.zip");
    {
        let f = File::create(&zip_path).unwrap();
        let mut zw = SimpleZipWriter::new(f);
        zw.add_file("minecraft/config/modpack-update", b"").unwrap();
        zw.add_file(
            "minecraft/config/shipped.cfg",
            b"general {\n    B:shipped=true\n}\n",
        )
        .unwrap();
        zw.finish().unwrap();
    }

    // Mock headless launcher script simulating FML first boot + Default-Configs sentinel deletion
    let script_path = dir.path().join("mock_launch.sh");
    fs::write(
        &script_path,
        "#!/usr/bin/env bash\nset -e\nmkdir -p \"$UPGRADENH_MC_DIR/logs\" \"$UPGRADENH_MC_DIR/config\"\nrm -f \"$UPGRADENH_MC_DIR/config/modpack-update\"\necho 'fov:0.0' > \"$UPGRADENH_MC_DIR/options.txt\"\necho -e 'general {\\n    B:firstLaunchGenerated=true\\n}' > \"$UPGRADENH_MC_DIR/config/generated.cfg\"\necho '[FML]: Forge Mod Loader has successfully loaded 312 mods' > \"$UPGRADENH_MC_DIR/logs/fml-client-latest.log\"\nsleep 10\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let baselines_dir = dir.path().join("baselines");
    let out_bundle = baselines_dir.join("2.8.0/java17-25.bundle.zst");
    let out_meta = baselines_dir.join("2.8.0/java17-25.meta.json");

    let rec = capture_baseline_bundle(&CaptureOptions {
        gtnh_version: "2.8.0".into(),
        java_variant: JavaVariant::Java17To25,
        zip_source: zip_path.to_string_lossy().into_owned(),
        out_bundle_path: out_bundle.clone(),
        out_meta_sidecar: Some(out_meta),
        custom_launch_cmd: Some(vec![script_path.to_string_lossy().into_owned()]),
        timeout: Duration::from_secs(15),
    })
    .unwrap();

    assert_eq!(rec.gtnh_version, "2.8.0");
    assert!(out_bundle.is_file());

    let index_path = dir.path().join("index.json");
    let updated_idx = update_baseline_repo_index(
        &baselines_dir,
        &index_path,
        Some("https://github.com/example/upgradenh-baselines/releases/download/baselines-cdn"),
    )
    .unwrap();
    assert!(updated_idx.versions["2.8.0"].contains_key("java17-25"));

    // Verify `sync-plan` skips already up-to-date `2.8.0 java17-25` while scheduling missing `java8`
    let upstream = vec![GtnhReleaseEntry {
        version: "2.8.0".into(),
        channel: "Stable release".into(),
        release_date: None,
        java8_zip_url: Some("https://example.com/2.8.0_j8.zip".into()),
        java17_25_zip_url: Some("https://example.com/2.8.0_j17.zip".into()),
    }];
    let matrix = compute_sync_plan(&upstream, &updated_idx, 6, None, false);
    assert_eq!(matrix.include.len(), 1);
    assert_eq!(matrix.include[0].variant, "java8");
    let _ = BaselineRepoIndex::default();
}
