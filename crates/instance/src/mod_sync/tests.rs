use std::collections::HashMap;
use std::path::{Path, PathBuf};

use relative_path::RelativePathBuf;
use url::Url;
use utils::paths::{DataDir, InstanceDirFS, InstancesDir};

use crate::install_params::{InstallCause, InstallParams};
use crate::instance_metadata::{ModEntry, Object};
use crate::localized::LocalizedString;
use crate::mod_sync::{
    ModSyncMode, ModSyncSettings, ModSyncWarning, OptionalModSet, build_mod_sync_plan,
    resolve_optional_set_enabled,
};

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

async fn build_single_entry_jar(name: &str, data: &[u8]) -> Vec<u8> {
    use async_zip::base::write::ZipFileWriter;
    use async_zip::{Compression, ZipEntryBuilder};

    let mut writer = ZipFileWriter::new(Vec::<u8>::new());
    let entry = ZipEntryBuilder::new(name.into(), Compression::Deflate);
    writer.write_entry_whole(entry, data).await.unwrap();
    writer.close().await.unwrap()
}

fn write_fabric_mod_jar(path: &Path, mod_id: &str) {
    let json = format!(r#"{{"schemaVersion":1,"id":"{mod_id}","version":"1.0.0"}}"#);
    let bytes = block_on(build_single_entry_jar("fabric.mod.json", json.as_bytes()));
    std::fs::write(path, bytes).unwrap();
}

fn mod_entry(mod_id: &str, filename: &str, sha1: &str) -> ModEntry {
    ModEntry {
        mod_id: mod_id.to_string(),
        object: Object {
            path: RelativePathBuf::from(format!("mods/{filename}")),
            sha1: sha1.to_string(),
            size: 123,
            url: Url::parse(&format!("https://example.com/{filename}")).unwrap(),
        },
        os: Vec::new(),
    }
}

fn default_settings(mode: ModSyncMode) -> ModSyncSettings {
    ModSyncSettings {
        mode,
        ..ModSyncSettings::default()
    }
}

struct TestDirs {
    root: PathBuf,
    instance_dir: InstanceDirFS,
    mods_dir: PathBuf,
    optional_mods_dir: PathBuf,
}

impl TestDirs {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("potato-mod-sync-test-{}", uuid::Uuid::new_v4()));
        let data_dir = DataDir::new(root.join("launcher"));
        let instance_dir = InstancesDir::root()
            .instance_dir("test-instance")
            .with_data_dir(data_dir);
        let mods_dir = instance_dir.mods_dir();
        let optional_mods_dir = instance_dir.optional_mods_dir();
        std::fs::create_dir_all(&mods_dir).unwrap();
        std::fs::create_dir_all(&optional_mods_dir).unwrap();
        Self {
            root,
            instance_dir,
            mods_dir,
            optional_mods_dir,
        }
    }

    fn install_params(&self, cause: InstallCause) -> InstallParams {
        InstallParams {
            instance_dir: self.instance_dir.clone(),
            cause,
            force_overwrite: false,
            previous_mod_entries: Vec::new(),
            previous_content_rules: Vec::new(),
            optional_sets_enabled: HashMap::new(),
        }
    }
}

impl Drop for TestDirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn plan(
    new_entries: &[ModEntry],
    settings: &ModSyncSettings,
    params: &InstallParams,
) -> crate::mod_sync::ModSyncPlan {
    block_on(build_mod_sync_plan(new_entries, settings, params)).unwrap()
}

#[test]
fn delta_adds_check_task_for_new_mod() {
    let dirs = TestDirs::new();
    let entry = mod_entry("fabric-api", "fabric-api.jar", "aaa");

    let result = plan(
        std::slice::from_ref(&entry),
        &default_settings(ModSyncMode::Delta),
        &dirs.install_params(InstallCause::Update),
    );

    assert_eq!(result.tasks.check_tasks.len(), 1);
    assert_eq!(
        result.tasks.check_tasks[0].path,
        dirs.mods_dir.join("fabric-api.jar")
    );
    assert!(result.tasks.delete_tasks.is_empty());
    assert!(result.warnings.is_empty());
}

#[test]
fn delta_allows_user_removed_normal_mod() {
    let dirs = TestDirs::new();
    let entry = mod_entry("fabric-api", "fabric-api.jar", "aaa");

    let result = plan(
        std::slice::from_ref(&entry),
        &default_settings(ModSyncMode::Delta),
        &InstallParams {
            previous_mod_entries: vec![entry.clone()],
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert!(result.tasks.check_tasks.is_empty());
    assert!(result.tasks.delete_tasks.is_empty());
    assert!(result.warnings.is_empty());
}

#[test]
fn delta_updates_locally_present_changed_mod() {
    let dirs = TestDirs::new();
    write_fabric_mod_jar(&dirs.mods_dir.join("fabric-api-old.jar"), "fabric-api");

    let previous = mod_entry("fabric-api", "fabric-api-old.jar", "old");
    let new = mod_entry("fabric-api", "fabric-api-new.jar", "new");
    let result = plan(
        std::slice::from_ref(&new),
        &default_settings(ModSyncMode::Delta),
        &InstallParams {
            previous_mod_entries: vec![previous],
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(
        result.tasks.delete_tasks[0].path,
        dirs.mods_dir.join("fabric-api-old.jar")
    );
    assert_eq!(
        result.tasks.check_tasks[0].path,
        dirs.mods_dir.join("fabric-api-new.jar")
    );
    assert!(result.warnings.is_empty());
}

#[test]
fn delta_restores_missing_required_mod_with_warning() {
    let dirs = TestDirs::new();
    let entry = mod_entry("fabric-api", "fabric-api.jar", "aaa");
    let settings = ModSyncSettings {
        required: vec!["fabric-api".to_string()],
        ..default_settings(ModSyncMode::Delta)
    };

    let result = plan(
        std::slice::from_ref(&entry),
        &settings,
        &InstallParams {
            previous_mod_entries: vec![entry.clone()],
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(result.tasks.check_tasks.len(), 1);
    assert!(matches!(
        result.warnings[0],
        ModSyncWarning::ModAdded { .. }
    ));
}

#[test]
fn delta_deletes_user_added_blocked_mod_with_warning() {
    let dirs = TestDirs::new();
    let blocked_path = dirs.mods_dir.join("blocked.jar");
    write_fabric_mod_jar(&blocked_path, "blocked");
    let settings = ModSyncSettings {
        blocked: vec!["blocked".to_string()],
        ..default_settings(ModSyncMode::Delta)
    };

    let result = plan(&[], &settings, &dirs.install_params(InstallCause::Update));

    assert_eq!(result.tasks.delete_tasks[0].path, blocked_path);
    assert!(matches!(
        result.warnings[0],
        ModSyncWarning::ModRemoved { .. }
    ));
}

#[test]
fn delta_deletes_server_owned_blocked_mod_without_warning() {
    let dirs = TestDirs::new();
    let blocked_path = dirs.mods_dir.join("blocked.jar");
    write_fabric_mod_jar(&blocked_path, "blocked");
    let previous = mod_entry("blocked", "blocked.jar", "old");
    let settings = ModSyncSettings {
        blocked: vec!["blocked".to_string()],
        ..default_settings(ModSyncMode::Delta)
    };

    let result = plan(
        &[],
        &settings,
        &InstallParams {
            previous_mod_entries: vec![previous],
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(result.tasks.delete_tasks[0].path, blocked_path);
    assert!(result.warnings.is_empty());
}

#[test]
fn optional_set_downloads_to_cache_and_links_when_enabled() {
    let dirs = TestDirs::new();
    let entry = mod_entry("jei", "jei.jar", "aaa");
    let settings = ModSyncSettings {
        optional_sets: vec![OptionalModSet {
            id: "extras".to_string(),
            display_name: LocalizedString::Plain("Extras".to_string()),
            enabled_by_default: false,
            mod_ids: vec!["jei".to_string()],
            os: vec![],
        }],
        ..default_settings(ModSyncMode::Delta)
    };

    let result = plan(
        std::slice::from_ref(&entry),
        &settings,
        &InstallParams {
            optional_sets_enabled: HashMap::from([("extras".to_string(), true)]),
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(
        result.tasks.check_tasks[0].path,
        dirs.optional_mods_dir.join("jei.jar")
    );
    assert_eq!(
        result.tasks.enable_optional_mod_tasks[0].source,
        dirs.optional_mods_dir.join("jei.jar")
    );
    assert_eq!(
        result.tasks.enable_optional_mod_tasks[0].target,
        dirs.mods_dir.join("jei.jar")
    );
}

#[test]
fn optional_set_disabled_keeps_cache_check_and_removes_link() {
    let dirs = TestDirs::new();
    let local_path = dirs.mods_dir.join("jei.jar");
    write_fabric_mod_jar(&local_path, "jei");
    let entry = mod_entry("jei", "jei.jar", "aaa");
    let settings = ModSyncSettings {
        optional_sets: vec![OptionalModSet {
            id: "extras".to_string(),
            display_name: LocalizedString::Plain("Extras".to_string()),
            enabled_by_default: true,
            mod_ids: vec!["jei".to_string()],
            os: vec![],
        }],
        ..default_settings(ModSyncMode::Delta)
    };

    let result = plan(
        std::slice::from_ref(&entry),
        &settings,
        &InstallParams {
            optional_sets_enabled: HashMap::from([("extras".to_string(), false)]),
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(
        result.tasks.check_tasks[0].path,
        dirs.optional_mods_dir.join("jei.jar")
    );
    assert_eq!(result.tasks.delete_tasks[0].path, local_path);
    assert!(matches!(
        result.warnings[0],
        ModSyncWarning::ModRemoved { .. }
    ));
}

#[test]
fn resolves_optional_set_defaults_and_user_preferences() {
    let settings = ModSyncSettings {
        optional_sets: vec![OptionalModSet {
            id: "extras".to_string(),
            display_name: LocalizedString::Plain("Extras".to_string()),
            enabled_by_default: true,
            mod_ids: vec!["jei".to_string()],
            os: vec![],
        }],
        ..default_settings(ModSyncMode::Delta)
    };

    let enabled =
        resolve_optional_set_enabled(&settings, &HashMap::from([("extras".to_string(), false)]));

    assert_eq!(enabled.get("extras"), Some(&false));
}

#[test]
fn mirror_removes_extra_user_mod_with_warning() {
    let dirs = TestDirs::new();
    let extra_path = dirs.mods_dir.join("extra.jar");
    write_fabric_mod_jar(&extra_path, "extra");

    let result = plan(
        &[],
        &default_settings(ModSyncMode::Mirror),
        &dirs.install_params(InstallCause::Run),
    );

    assert_eq!(result.tasks.delete_tasks[0].path, extra_path);
    assert!(matches!(
        result.warnings[0],
        ModSyncWarning::ModRemoved { .. }
    ));
}

#[test]
fn mirror_replaces_stale_path_for_changed_mod() {
    let dirs = TestDirs::new();
    write_fabric_mod_jar(&dirs.mods_dir.join("fabric-api-old.jar"), "fabric-api");

    let new = mod_entry("fabric-api", "fabric-api-new.jar", "new");
    let result = plan(
        std::slice::from_ref(&new),
        &default_settings(ModSyncMode::Mirror),
        &dirs.install_params(InstallCause::Run),
    );

    assert_eq!(
        result.tasks.delete_tasks[0].path,
        dirs.mods_dir.join("fabric-api-old.jar")
    );
    assert_eq!(
        result.tasks.check_tasks[0].path,
        dirs.mods_dir.join("fabric-api-new.jar")
    );
    assert!(result.warnings.is_empty());
}

#[test]
fn mirror_optional_set_removes_stale_path_when_filename_changes() {
    let dirs = TestDirs::new();
    write_fabric_mod_jar(&dirs.mods_dir.join("jei-old.jar"), "jei");
    let entry = mod_entry("jei", "jei-new.jar", "bbb");
    let settings = ModSyncSettings {
        optional_sets: vec![OptionalModSet {
            id: "extras".to_string(),
            display_name: LocalizedString::Plain("Extras".to_string()),
            enabled_by_default: true,
            mod_ids: vec!["jei".to_string()],
            os: vec![],
        }],
        ..default_settings(ModSyncMode::Mirror)
    };

    let result = plan(
        std::slice::from_ref(&entry),
        &settings,
        &dirs.install_params(InstallCause::Run),
    );

    assert_eq!(
        result.tasks.delete_tasks[0].path,
        dirs.mods_dir.join("jei-old.jar")
    );
    assert_eq!(
        result.tasks.check_tasks[0].path,
        dirs.optional_mods_dir.join("jei-new.jar")
    );
    assert_eq!(
        result.tasks.enable_optional_mod_tasks[0].target,
        dirs.mods_dir.join("jei-new.jar")
    );
}

#[test]
fn mirror_preserves_non_jar_mod_files() {
    let dirs = TestDirs::new();
    let notes_path = dirs.mods_dir.join("file.txt");
    std::fs::write(&notes_path, "keep me").unwrap();

    let result = plan(
        &[],
        &default_settings(ModSyncMode::Mirror),
        &dirs.install_params(InstallCause::Run),
    );

    assert!(
        !result
            .tasks
            .delete_tasks
            .iter()
            .any(|task| task.path == notes_path)
    );
}

#[test]
fn force_overwrite_deletes_non_jar_mod_files() {
    let dirs = TestDirs::new();
    let notes_path = dirs.mods_dir.join("file.txt");
    std::fs::write(&notes_path, "remove me").unwrap();

    let result = plan(
        &[],
        &default_settings(ModSyncMode::Mirror),
        &InstallParams {
            force_overwrite: true,
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert!(
        result
            .tasks
            .delete_tasks
            .iter()
            .any(|task| task.path == notes_path)
    );
}

#[test]
fn force_overwrite_uses_mirror_behavior_in_delta_mode() {
    let dirs = TestDirs::new();
    let extra_path = dirs.mods_dir.join("extra.jar");
    write_fabric_mod_jar(&extra_path, "extra");

    let result = plan(
        &[],
        &default_settings(ModSyncMode::Delta),
        &InstallParams {
            force_overwrite: true,
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(result.tasks.delete_tasks[0].path, extra_path);
    assert!(result.warnings.is_empty());
}

#[test]
fn force_overwrite_restores_missing_mod_without_warning() {
    let dirs = TestDirs::new();
    let entry = mod_entry("fabric-api", "fabric-api.jar", "aaa");

    let result = plan(
        std::slice::from_ref(&entry),
        &default_settings(ModSyncMode::Delta),
        &InstallParams {
            previous_mod_entries: vec![entry.clone()],
            force_overwrite: true,
            ..dirs.install_params(InstallCause::Update)
        },
    );

    assert_eq!(result.tasks.check_tasks.len(), 1);
    assert!(result.warnings.is_empty());
}

#[test]
fn mirror_fast_uses_size_checks() {
    let dirs = TestDirs::new();
    let entry = mod_entry("fabric-api", "fabric-api.jar", "aaa");

    let result = plan(
        std::slice::from_ref(&entry),
        &default_settings(ModSyncMode::MirrorFast),
        &dirs.install_params(InstallCause::Run),
    );

    assert_eq!(result.tasks.check_tasks[0].remote_size, Some(123));
    assert_eq!(result.tasks.check_tasks[0].remote_sha1, None);
}

#[test]
fn extract_mod_id_tolerates_unescaped_newlines_in_fabric_mod_json() {
    let dir = std::env::temp_dir().join(format!("potato-mod-id-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("some_mod.jar");
    let bytes = block_on(build_single_entry_jar(
        "fabric.mod.json",
        br#"{
  "schemaVersion": 1,
  "id": "some_mod",
  "version": "1.2.3",
  "description": "line one
line two"
}"#,
    ));
    std::fs::write(&path, bytes).unwrap();

    assert_eq!(
        block_on(utils::mod_id::extract_mod_id(&path)).unwrap(),
        Some("some_mod".to_string())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn optional_set_only_uses_entry_for_current_os() {
    let dirs = TestDirs::new();
    let current_os = crate::os::get_os_name();
    let other_os = if current_os == "windows" {
        "osx"
    } else {
        "windows"
    };
    let current = ModEntry {
        os: vec![current_os],
        ..mod_entry("voxy", "voxy-current.jar", "aaa")
    };
    let other = ModEntry {
        os: vec![other_os.to_string()],
        ..mod_entry("voxy", "voxy-other.jar", "bbb")
    };
    let settings = ModSyncSettings {
        optional_sets: vec![OptionalModSet {
            id: "voxy".to_string(),
            display_name: LocalizedString::Plain("Voxy".to_string()),
            enabled_by_default: true,
            mod_ids: vec!["voxy".to_string()],
            os: vec![],
        }],
        ..default_settings(ModSyncMode::Mirror)
    };

    let result = plan(
        &[current, other.clone()],
        &settings,
        &InstallParams {
            previous_mod_entries: vec![other],
            ..dirs.install_params(InstallCause::Update)
        },
    );

    let check_paths = result
        .tasks
        .check_tasks
        .iter()
        .map(|task| task.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        check_paths,
        vec![dirs.optional_mods_dir.join("voxy-current.jar")]
    );
    assert_eq!(result.tasks.enable_optional_mod_tasks.len(), 1);
    assert_eq!(
        result.tasks.enable_optional_mod_tasks[0].target,
        dirs.mods_dir.join("voxy-current.jar")
    );
}

fn extras_set(mode: ModSyncMode) -> ModSyncSettings {
    ModSyncSettings {
        optional_sets: vec![OptionalModSet {
            id: "extras".to_string(),
            display_name: LocalizedString::Plain("Extras".to_string()),
            enabled_by_default: true,
            mod_ids: vec!["jei".to_string()],
            os: vec![],
        }],
        ..default_settings(mode)
    }
}

#[test]
fn delta_optional_set_removes_stale_path_when_filename_changes() {
    let dirs = TestDirs::new();
    write_fabric_mod_jar(&dirs.mods_dir.join("jei-old.jar"), "jei");
    let entry = mod_entry("jei", "jei-new.jar", "bbb");
    let mut params = dirs.install_params(InstallCause::Update);
    params.previous_mod_entries = vec![mod_entry("jei", "jei-old.jar", "aaa")];

    let result = plan(
        std::slice::from_ref(&entry),
        &extras_set(ModSyncMode::Delta),
        &params,
    );

    assert_eq!(
        result
            .tasks
            .delete_tasks
            .iter()
            .map(|task| &task.path)
            .collect::<Vec<_>>(),
        vec![&dirs.mods_dir.join("jei-old.jar")]
    );
    assert_eq!(
        result.tasks.enable_optional_mod_tasks[0].target,
        dirs.mods_dir.join("jei-new.jar")
    );
}

#[test]
fn unused_optional_cache_files_are_deleted() {
    let dirs = TestDirs::new();
    for name in ["jei-old.jar", "jei-new.jar", "removed.jar"] {
        std::fs::write(dirs.optional_mods_dir.join(name), b"jar").unwrap();
    }
    let entry = mod_entry("jei", "jei-new.jar", "bbb");

    for mode in [ModSyncMode::Delta, ModSyncMode::Mirror] {
        let mut params = dirs.install_params(InstallCause::Update);
        params.previous_mod_entries = vec![mod_entry("jei", "jei-old.jar", "aaa")];
        let result = plan(std::slice::from_ref(&entry), &extras_set(mode), &params);

        let mut deleted = result
            .tasks
            .delete_tasks
            .iter()
            .map(|task| task.path.clone())
            .collect::<Vec<_>>();
        deleted.sort();
        assert_eq!(
            deleted,
            vec![
                dirs.optional_mods_dir.join("jei-old.jar"),
                dirs.optional_mods_dir.join("removed.jar"),
            ],
            "{mode:?}"
        );
    }
}
