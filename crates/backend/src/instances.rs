use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use instance::{
    localized::LocalizedString,
    manifest::InstanceManifest,
    mod_sync::{ModSyncSettings, OptionalModSet},
    storage::{InstanceHandle, JvmGcOpts, LocalInstance},
};
use launcher_auth::{providers::AuthProviderConfig, storage::AccountKey};
use launcher_bridge::{
    AccountView, InstanceLiveStatus, InstanceOrigin, InstanceTaskView, InstanceView,
    OptionalModSetView,
};
use url::Url;

use crate::catalog::{BackendCatalogEntry, BackendFetchStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    Install,
    LaunchPrep,
    Running,
}

#[derive(Clone, Debug)]
pub struct ActivitySnapshot {
    pub kind: ActivityKind,
    pub tasks: Arc<[InstanceTaskView]>,
}

pub type ActivityMap = HashMap<InstanceHandle, ActivitySnapshot>;

#[derive(Clone, Debug, Default)]
pub struct LocalMetadataView {
    pub display_name: Option<LocalizedString>,
    pub auth_provider: Option<AuthProviderConfig>,
    pub default_xmx_mb: Option<u64>,
    pub required_java_version: Option<String>,
    pub minecraft_version: Option<String>,
    pub loader: Option<String>,
    pub mod_sync: ModSyncSettings,
}

pub fn build_optional_mod_set_views(
    sets: &[OptionalModSet],
    user_preferences: &std::collections::HashMap<String, bool>,
    language: &str,
) -> Arc<[OptionalModSetView]> {
    sets.iter()
        .filter(|set| set.applies_to_current_os())
        .map(|set| OptionalModSetView {
            set_id: Arc::<str>::from(set.id.as_str()),
            display_name: Arc::<str>::from(
                set.display_name
                    .resolve(language)
                    .unwrap_or(set.id.as_str()),
            ),
            enabled: user_preferences
                .get(&set.id)
                .copied()
                .unwrap_or(set.enabled_by_default),
            enabled_by_default: set.enabled_by_default,
        })
        .collect::<Vec<_>>()
        .into()
}

#[derive(Clone, Debug, Default)]
pub struct InstanceUserSettingsView {
    pub selected_account: Option<AccountKey>,
    pub account_override: Option<AccountKey>,
    pub xmx_mb: Option<u64>,
    pub jvm_opts: Option<Arc<str>>,
    pub jvm_gc_opts: JvmGcOpts,
    pub java_path: Option<Arc<str>>,
    pub use_native_glfw: Option<bool>,
    pub optional_mod_sets: std::collections::HashMap<String, bool>,
}

pub struct InstanceLiveState<'a> {
    pub activities: &'a ActivityMap,
    pub creating_local: &'a HashMap<InstanceHandle, Arc<str>>,
    pub install_errors: &'a HashMap<InstanceHandle, Arc<str>>,
    pub launch_errors: &'a HashMap<InstanceHandle, Arc<str>>,
}

pub struct InstanceViewBuildInput<'a> {
    pub language: &'a str,
    pub local_instances: &'a [LocalInstance],
    pub catalogs: &'a HashMap<Url, BackendCatalogEntry>,
    pub live_state: InstanceLiveState<'a>,
    pub local_metadata: &'a HashMap<InstanceHandle, LocalMetadataView>,
    pub user_settings: &'a HashMap<InstanceHandle, InstanceUserSettingsView>,
    pub accounts: &'a [AccountView],
    pub launch_after_install: &'a HashMap<InstanceHandle, bool>,
}

pub fn build_instance_views(input: &InstanceViewBuildInput<'_>) -> Vec<InstanceView> {
    let InstanceViewBuildInput {
        local_instances,
        language,
        catalogs,
        live_state,
        local_metadata,
        user_settings,
        accounts,
        launch_after_install,
    } = input;
    let InstanceLiveState {
        activities,
        creating_local,
        install_errors,
        launch_errors,
    } = live_state;
    let mut views = Vec::new();
    let fetched_manifests = fetched_manifests(catalogs);
    let mut covered_remote_keys = HashSet::new();

    for local in *local_instances {
        let mut status = base_local_status(local, activities, install_errors, launch_errors);
        if !local.is_installed() && status == InstanceLiveStatus::Installed {
            status = InstanceLiveStatus::NotInstalled;
        }
        let metadata = local_metadata
            .get(&local.handle)
            .cloned()
            .unwrap_or_default();
        let settings = user_settings
            .get(&local.handle)
            .cloned()
            .unwrap_or_default();
        let mut orphaned = false;
        let mut manifest_auth_provider = None;
        let mut manifest_java_version = None;
        let mut manifest_versions = (None, None);
        let mut manifest_optional_sets = None;
        let (display_name, origin) = match &local.source {
            Some(source) => {
                let manifest = fetched_manifests.get(&source.manifest_url);
                let remote = manifest.and_then(|manifest| {
                    manifest
                        .instances
                        .iter()
                        .find(|entry| entry.id == source.id_in_manifest)
                });

                match (manifest, remote) {
                    (Some(_), Some(remote)) => {
                        manifest_auth_provider = remote.auth_backend.clone();
                        manifest_java_version = Some(remote.required_java_version.clone());
                        manifest_versions =
                            (remote.minecraft_version.clone(), remote.loader.clone());
                        manifest_optional_sets = remote.optional_sets.clone();
                        covered_remote_keys.insert(remote_key(&source.manifest_url, &remote.id));
                        if local.is_installed()
                            && status == InstanceLiveStatus::Installed
                            && local.last_synced_sha1.as_deref() != Some(remote.sha1.as_str())
                        {
                            status = if update_reachable(catalogs, &source.manifest_url) {
                                InstanceLiveStatus::Outdated
                            } else {
                                InstanceLiveStatus::OutdatedOffline
                            };
                        }
                        if remote.needs_newer_launcher() {
                            status = needs_launcher_update(status);
                        }
                        (
                            Arc::<str>::from(resolve_instance_display_name(
                                remote.display_name.as_ref(),
                                &remote.id,
                                language,
                            )),
                            InstanceOrigin::Backend {
                                url: source.manifest_url.clone(),
                            },
                        )
                    }
                    (Some(_), None) => {
                        orphaned = true;
                        if status == InstanceLiveStatus::Installed {
                            status = InstanceLiveStatus::OrphanedFromBackend;
                        }
                        (
                            Arc::<str>::from(
                                metadata
                                    .display_name
                                    .as_ref()
                                    .and_then(|display_name| display_name.resolve(language))
                                    .unwrap_or(source.id_in_manifest.as_str()),
                            ),
                            InstanceOrigin::Backend {
                                url: source.manifest_url.clone(),
                            },
                        )
                    }
                    (None, _) => (
                        Arc::<str>::from(
                            metadata
                                .display_name
                                .as_ref()
                                .and_then(|display_name| display_name.resolve(language))
                                .unwrap_or(source.id_in_manifest.as_str()),
                        ),
                        InstanceOrigin::Backend {
                            url: source.manifest_url.clone(),
                        },
                    ),
                }
            }
            None => (
                Arc::<str>::from(
                    metadata
                        .display_name
                        .as_ref()
                        .and_then(|display_name| display_name.resolve(language))
                        .unwrap_or(local.dir_name.as_str()),
                ),
                InstanceOrigin::Local,
            ),
        };

        // The card shows what Play would run next.
        let show_remote = !local.is_installed() || status == InstanceLiveStatus::Outdated;
        let (minecraft_version, loader) = if (show_remote && manifest_versions.0.is_some())
            || metadata.minecraft_version.is_none()
        {
            manifest_versions
        } else {
            (metadata.minecraft_version.clone(), metadata.loader.clone())
        };
        let optional_sets = match manifest_optional_sets {
            Some(sets) if show_remote => sets,
            _ => metadata.mod_sync.optional_sets.clone(),
        };
        let auth_provider = manifest_auth_provider.or(metadata.auth_provider);
        let has_required_account = auth_provider
            .as_ref()
            .is_none_or(|required| accounts.iter().any(|account| &account.provider == required));
        let effective_account = effective_account(
            &auth_provider,
            &settings.selected_account,
            &settings.account_override,
            accounts,
        );
        let launch_blocked_reason = launch_blocked_reason(
            &auth_provider,
            &settings.selected_account,
            &settings.account_override,
            effective_account.is_some(),
        );
        views.push(InstanceView {
            handle: local.handle.clone(),
            display_name,
            dir_name: Arc::<str>::from(local.dir_name.clone()),
            origin,
            status: status.clone(),
            locally_installed: local.is_installed(),
            orphaned,
            auth_provider,
            default_xmx_mb: metadata.default_xmx_mb,
            selected_account: settings.selected_account,
            account_override: settings.account_override,
            has_required_account,
            launch_blocked_reason,
            effective_account_username: effective_account
                .as_ref()
                .map(|account| account.data.user_info.username.clone().into()),
            effective_auth_provider: effective_account.map(|account| account.provider.clone()),
            effective_xmx_mb: settings.xmx_mb.or(metadata.default_xmx_mb),
            jvm_opts: settings.jvm_opts,
            jvm_gc_opts: settings.jvm_gc_opts,
            java_path: settings.java_path,
            required_java_version: metadata
                .required_java_version
                .clone()
                .or(manifest_java_version),
            minecraft_version: minecraft_version.as_deref().map(Arc::from),
            loader: loader.as_deref().map(Arc::from),
            use_native_glfw: settings.use_native_glfw,
            optional_mod_sets: build_optional_mod_set_views(
                &optional_sets,
                &settings.optional_mod_sets,
                language,
            ),
            launch_after_install: view_launch_after_install(
                &local.handle,
                &status,
                launch_after_install,
            ),
        });
    }

    for (handle, dir_name) in creating_local.iter() {
        if local_instances.iter().any(|local| &local.handle == handle) {
            continue;
        }
        let status = if let Some(activity) = activities.get(handle) {
            activity_status(activity)
        } else if let Some(error) = install_errors.get(handle) {
            InstanceLiveStatus::InstallFailed(error.clone())
        } else {
            InstanceLiveStatus::Installing {
                tasks: Arc::from([]),
            }
        };
        let launch_after = view_launch_after_install(handle, &status, launch_after_install);
        views.push(InstanceView {
            handle: handle.clone(),
            display_name: dir_name.clone(),
            dir_name: dir_name.clone(),
            origin: InstanceOrigin::Local,
            status,
            locally_installed: false,
            orphaned: false,
            auth_provider: None,
            default_xmx_mb: None,
            selected_account: None,
            account_override: None,
            has_required_account: true,
            launch_blocked_reason: None,
            effective_account_username: None,
            effective_auth_provider: None,
            effective_xmx_mb: None,
            jvm_opts: None,
            jvm_gc_opts: JvmGcOpts::Default,
            java_path: None,
            required_java_version: None,
            minecraft_version: None,
            loader: None,
            use_native_glfw: None,
            optional_mod_sets: Arc::from([]),
            launch_after_install: launch_after,
        });
    }

    for (url, manifest) in fetched_manifests {
        for entry in &manifest.instances {
            if covered_remote_keys.contains(&remote_key(url, &entry.id)) {
                continue;
            }

            let id = remote_entry_handle(url, &entry.id);
            let status = if let Some(activity) = activities.get(&id) {
                activity_status(activity)
            } else if let Some(error) = install_errors.get(&id) {
                InstanceLiveStatus::InstallFailed(error.clone())
            } else {
                InstanceLiveStatus::NotInstalled
            };
            let status = if entry.needs_newer_launcher() {
                needs_launcher_update(status)
            } else {
                status
            };

            let settings = user_settings.get(&id).cloned().unwrap_or_default();
            let effective_account = effective_account(
                &entry.auth_backend,
                &settings.selected_account,
                &settings.account_override,
                accounts,
            );
            let launch_after = view_launch_after_install(&id, &status, launch_after_install);
            views.push(InstanceView {
                handle: id.clone(),
                display_name: Arc::<str>::from(resolve_instance_display_name(
                    entry.display_name.as_ref(),
                    &entry.id,
                    language,
                )),
                dir_name: Arc::<str>::from(entry.id.clone()),
                origin: InstanceOrigin::Backend { url: url.clone() },
                status,
                locally_installed: false,
                orphaned: false,
                auth_provider: entry.auth_backend.clone(),
                default_xmx_mb: None,
                selected_account: settings.selected_account,
                account_override: settings.account_override,
                has_required_account: entry.auth_backend.as_ref().is_none_or(|required| {
                    accounts.iter().any(|account| &account.provider == required)
                }),
                launch_blocked_reason: launch_blocked_reason(
                    &entry.auth_backend,
                    &settings.selected_account,
                    &settings.account_override,
                    effective_account.is_some(),
                ),
                effective_account_username: effective_account
                    .as_ref()
                    .map(|account| account.data.user_info.username.clone().into()),
                effective_auth_provider: effective_account
                    .map(|account| account.provider.clone())
                    .or(entry.auth_backend.clone()),
                effective_xmx_mb: settings.xmx_mb,
                jvm_opts: settings.jvm_opts,
                jvm_gc_opts: settings.jvm_gc_opts,
                java_path: settings.java_path,
                required_java_version: Some(entry.required_java_version.clone()),
                minecraft_version: entry.minecraft_version.as_deref().map(Arc::from),
                loader: entry.loader.as_deref().map(Arc::from),
                use_native_glfw: settings.use_native_glfw,
                optional_mod_sets: build_optional_mod_set_views(
                    entry.optional_sets.as_deref().unwrap_or_default(),
                    &settings.optional_mod_sets,
                    language,
                ),
                launch_after_install: launch_after,
            });
        }
    }

    views.sort_by(|a, b| {
        section_key(a)
            .cmp(&section_key(b))
            .then_with(|| a.dir_name.cmp(&b.dir_name))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    views
}

fn needs_launcher_update(status: InstanceLiveStatus) -> InstanceLiveStatus {
    match status {
        InstanceLiveStatus::NotInstalled
        | InstanceLiveStatus::Installed
        | InstanceLiveStatus::Outdated
        | InstanceLiveStatus::OutdatedOffline
        | InstanceLiveStatus::InstallFailed(_) => InstanceLiveStatus::NeedsLauncherUpdate,
        status => status,
    }
}

pub fn remote_entry_handle(url: &Url, id: &str) -> InstanceHandle {
    InstanceHandle::remote(url, id)
}

fn view_launch_after_install(
    handle: &InstanceHandle,
    status: &InstanceLiveStatus,
    launch_after_install: &HashMap<InstanceHandle, bool>,
) -> Option<bool> {
    match status {
        InstanceLiveStatus::Installing { .. } => launch_after_install.get(handle).copied(),
        _ => None,
    }
}

/// Without a fresh instance list, Play can only run the installed version.
pub fn update_reachable(catalogs: &HashMap<Url, BackendCatalogEntry>, url: &Url) -> bool {
    !catalogs.get(url).is_some_and(|catalog| {
        matches!(
            catalog.status,
            BackendFetchStatus::Offline | BackendFetchStatus::Error
        )
    })
}

fn fetched_manifests(
    catalogs: &HashMap<Url, BackendCatalogEntry>,
) -> HashMap<&Url, Arc<InstanceManifest>> {
    catalogs
        .iter()
        .filter_map(|(url, state)| state.manifest().map(|manifest| (url, manifest.clone())))
        .collect()
}

fn base_local_status(
    local: &LocalInstance,
    activities: &ActivityMap,
    install_errors: &HashMap<InstanceHandle, Arc<str>>,
    launch_errors: &HashMap<InstanceHandle, Arc<str>>,
) -> InstanceLiveStatus {
    if let Some(activity) = activities.get(&local.handle) {
        activity_status(activity)
    } else if let Some(error) = install_errors.get(&local.handle) {
        InstanceLiveStatus::InstallFailed(error.clone())
    } else if let Some(error) = launch_errors.get(&local.handle) {
        InstanceLiveStatus::LaunchFailed(error.clone())
    } else {
        InstanceLiveStatus::Installed
    }
}

fn activity_status(activity: &ActivitySnapshot) -> InstanceLiveStatus {
    match activity.kind {
        ActivityKind::Install => InstanceLiveStatus::Installing {
            tasks: activity.tasks.clone(),
        },
        ActivityKind::LaunchPrep => InstanceLiveStatus::LaunchPreparing {
            tasks: activity.tasks.clone(),
        },
        ActivityKind::Running => InstanceLiveStatus::Running,
    }
}

struct EffectiveAccount<'a> {
    provider: &'a AuthProviderConfig,
    data: &'a launcher_auth::AccountData,
}

fn effective_account<'a>(
    required_provider: &Option<AuthProviderConfig>,
    selected_account: &Option<AccountKey>,
    account_override: &Option<AccountKey>,
    accounts: &'a [AccountView],
) -> Option<EffectiveAccount<'a>> {
    if let Some(account_override) = account_override {
        return accounts
            .iter()
            .find(|account| &account.key == account_override)
            .map(|account| EffectiveAccount {
                provider: &account.provider,
                data: &account.data,
            });
    }

    if let Some(required) = required_provider {
        return selected_account
            .as_ref()
            .and_then(|selected| {
                accounts
                    .iter()
                    .find(|account| &account.key == selected && &account.provider == required)
            })
            .or_else(|| {
                accounts
                    .iter()
                    .find(|account| &account.provider == required)
            })
            .map(|account| EffectiveAccount {
                provider: &account.provider,
                data: &account.data,
            });
    }

    selected_account
        .as_ref()
        .and_then(|selected| accounts.iter().find(|account| &account.key == selected))
        .or_else(|| accounts.first())
        .map(|account| EffectiveAccount {
            provider: &account.provider,
            data: &account.data,
        })
}

fn launch_blocked_reason(
    required_provider: &Option<AuthProviderConfig>,
    _selected_account: &Option<AccountKey>,
    account_override: &Option<AccountKey>,
    has_effective_account: bool,
) -> Option<Arc<str>> {
    if account_override.is_some() || required_provider.is_none() || has_effective_account {
        return None;
    }
    Some(Arc::from(launcher_i18n::instances::launch_blocked()))
}

fn remote_key(url: &Url, id: &str) -> String {
    format!("{}::{id}", url.as_str())
}

fn resolve_instance_display_name(
    display_name: Option<&LocalizedString>,
    fallback: &str,
    language: &str,
) -> String {
    display_name
        .and_then(|display_name| display_name.resolve(language))
        .unwrap_or(fallback)
        .to_string()
}

fn section_key(view: &InstanceView) -> (u8, String, u8) {
    match &view.origin {
        InstanceOrigin::Local => (0, String::new(), instance_bucket(view)),
        InstanceOrigin::Backend { url } => (1, url.as_str().to_string(), instance_bucket(view)),
    }
}

fn instance_bucket(view: &InstanceView) -> u8 {
    if view.orphaned {
        2
    } else if view.locally_installed {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use instance::{
        manifest::InstanceManifestEntry,
        storage::{InstanceState, RemoteSource},
    };
    use uuid::Uuid;

    use crate::catalog::{BackendCatalogEntry, BackendFetchStatus};

    fn ok_catalog(manifest: InstanceManifest) -> BackendCatalogEntry {
        BackendCatalogEntry::with_manifest(manifest, BackendFetchStatus::Ok)
    }

    #[derive(Default)]
    struct TestBuildFixture {
        activities: ActivityMap,
        creating_local: HashMap<InstanceHandle, Arc<str>>,
        install_errors: HashMap<InstanceHandle, Arc<str>>,
        launch_errors: HashMap<InstanceHandle, Arc<str>>,
        local_metadata: HashMap<InstanceHandle, LocalMetadataView>,
        user_settings: HashMap<InstanceHandle, InstanceUserSettingsView>,
        launch_after_install: HashMap<InstanceHandle, bool>,
    }

    impl TestBuildFixture {
        fn build<'a>(
            &'a self,
            local_instances: &'a [LocalInstance],
            catalogs: &'a HashMap<Url, BackendCatalogEntry>,
            accounts: &'a [AccountView],
        ) -> Vec<InstanceView> {
            self.build_with_language("en", local_instances, catalogs, accounts)
        }

        fn build_with_language<'a>(
            &'a self,
            language: &'a str,
            local_instances: &'a [LocalInstance],
            catalogs: &'a HashMap<Url, BackendCatalogEntry>,
            accounts: &'a [AccountView],
        ) -> Vec<InstanceView> {
            build_instance_views(&InstanceViewBuildInput {
                language,
                local_instances,
                catalogs,
                live_state: InstanceLiveState {
                    activities: &self.activities,
                    creating_local: &self.creating_local,
                    install_errors: &self.install_errors,
                    launch_errors: &self.launch_errors,
                },
                local_metadata: &self.local_metadata,
                user_settings: &self.user_settings,
                accounts,
                launch_after_install: &self.launch_after_install,
            })
        }
    }

    #[test]
    fn derives_statuses_across_multiple_backend_urls() {
        let url_a = Url::parse("https://a.example/manifest.json").unwrap();
        let url_b = Url::parse("https://b.example/manifest.json").unwrap();
        let local_only_handle = InstanceHandle::from("local:only");
        let installed_handle = InstanceHandle::from("remote:installed");
        let outdated_handle = InstanceHandle::from("remote:outdated");
        let orphaned_handle = InstanceHandle::from("remote:orphaned");

        let locals = vec![
            LocalInstance {
                handle: local_only_handle.clone(),
                dir_name: "local".to_string(),
                state: InstanceState::Installed,
                source: None,
                last_synced_sha1: None,
            },
            LocalInstance {
                handle: installed_handle.clone(),
                dir_name: "installed".to_string(),
                state: InstanceState::Installed,
                source: Some(RemoteSource {
                    manifest_url: url_a.clone(),
                    id_in_manifest: "installed".to_string(),
                }),
                last_synced_sha1: Some("installed-sha1".to_string()),
            },
            LocalInstance {
                handle: outdated_handle.clone(),
                dir_name: "outdated".to_string(),
                state: InstanceState::Installed,
                source: Some(RemoteSource {
                    manifest_url: url_a.clone(),
                    id_in_manifest: "outdated".to_string(),
                }),
                last_synced_sha1: Some("old-sha1".to_string()),
            },
            LocalInstance {
                handle: orphaned_handle.clone(),
                dir_name: "orphaned".to_string(),
                state: InstanceState::Installed,
                source: Some(RemoteSource {
                    manifest_url: url_b.clone(),
                    id_in_manifest: "orphaned".to_string(),
                }),
                last_synced_sha1: Some("orphaned-sha1".to_string()),
            },
        ];

        let catalogs = HashMap::from([
            (
                url_a.clone(),
                ok_catalog(manifest([
                    ("installed", "installed-sha1"),
                    ("outdated", "new-sha1"),
                    ("remote-only", "remote-sha1"),
                ])),
            ),
            (
                url_b.clone(),
                ok_catalog(manifest([("other", "other-sha1")])),
            ),
        ]);

        let fixture = TestBuildFixture::default();
        let views = fixture.build(&locals, &catalogs, &[]);

        assert_status(&views, local_only_handle, InstanceLiveStatus::Installed);
        assert_status(&views, installed_handle, InstanceLiveStatus::Installed);
        assert_status(&views, outdated_handle, InstanceLiveStatus::Outdated);
        assert_status(
            &views,
            orphaned_handle,
            InstanceLiveStatus::OrphanedFromBackend,
        );
        assert!(views.iter().any(|view| {
            view.display_name.as_ref() == "remote-only"
                && view.status == InstanceLiveStatus::NotInstalled
        }));
    }

    #[test]
    fn duplicate_display_names_from_different_backends_are_not_deduplicated() {
        let url_a = Url::parse("https://a.example/manifest.json").unwrap();
        let url_b = Url::parse("https://b.example/manifest.json").unwrap();
        let catalogs = HashMap::from([
            (url_a.clone(), ok_catalog(manifest([("vanilla", "a-sha1")]))),
            (url_b.clone(), ok_catalog(manifest([("vanilla", "b-sha1")]))),
        ]);

        let fixture = TestBuildFixture::default();
        let views = fixture.build(&[], &catalogs, &[]);

        let vanilla_views = views
            .iter()
            .filter(|view| view.display_name.as_ref() == "vanilla")
            .collect::<Vec<_>>();
        assert_eq!(vanilla_views.len(), 2);
        assert!(
            vanilla_views
                .iter()
                .any(|view| { view.origin == InstanceOrigin::Backend { url: url_a.clone() } })
        );
        assert!(
            vanilla_views
                .iter()
                .any(|view| { view.origin == InstanceOrigin::Backend { url: url_b.clone() } })
        );
    }

    #[test]
    fn orphaned_instances_keep_their_backend_origin() {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let id = InstanceHandle::from("remote:old-pack");
        let locals = vec![LocalInstance {
            handle: id.clone(),
            dir_name: "old-pack".to_string(),
            state: InstanceState::Installed,
            source: Some(RemoteSource {
                manifest_url: url.clone(),
                id_in_manifest: "old-pack".to_string(),
            }),
            last_synced_sha1: Some("old".to_string()),
        }];
        let catalogs = HashMap::from([(url.clone(), ok_catalog(manifest([("new-pack", "new")])))]);

        let fixture = TestBuildFixture::default();
        let views = fixture.build(&locals, &catalogs, &[]);
        let view = views.iter().find(|view| view.handle == id).unwrap();

        assert_eq!(view.status, InstanceLiveStatus::OrphanedFromBackend);
        assert!(view.orphaned);
        assert_eq!(view.origin, InstanceOrigin::Backend { url });
    }

    #[test]
    fn orphaned_instances_stay_orphaned_while_installing() {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let id = InstanceHandle::from("remote:old-pack-installing");
        let locals = vec![LocalInstance {
            handle: id.clone(),
            dir_name: "old-pack".to_string(),
            state: InstanceState::Installed,
            source: Some(RemoteSource {
                manifest_url: url.clone(),
                id_in_manifest: "old-pack".to_string(),
            }),
            last_synced_sha1: Some("old".to_string()),
        }];
        let catalogs = HashMap::from([(url, ok_catalog(manifest([("new-pack", "new")])))]);
        let activities = HashMap::from([(
            id.clone(),
            ActivitySnapshot {
                kind: ActivityKind::Install,
                tasks: Arc::from([download_task_view(1, 10)]),
            },
        )]);

        let fixture = TestBuildFixture {
            activities,
            ..Default::default()
        };
        let views = fixture.build(&locals, &catalogs, &[]);
        let view = views.iter().find(|view| view.handle == id).unwrap();

        assert!(view.orphaned);
        assert!(matches!(view.status, InstanceLiveStatus::Installing { .. }));
    }

    fn download_task_view(current: u64, total: u64) -> InstanceTaskView {
        InstanceTaskView {
            id: 0,
            kind: launcher_bridge::TaskKind::Download,
            message: Arc::<str>::from(launcher_i18n::progress::downloading_files()),
            current,
            total,
            unit: launcher_bridge::ProgressUnit::Items,
            finished: false,
        }
    }

    #[test]
    fn local_metadata_fields_are_included_in_view() {
        use launcher_auth::providers::OfflineAuthProvider;

        let local = LocalInstance::new_local("local".to_string());
        let id = local.handle.clone();
        let provider = AuthProviderConfig::Offline(OfflineAuthProvider {});
        let metadata = HashMap::from([(
            id.clone(),
            LocalMetadataView {
                auth_provider: Some(provider.clone()),
                default_xmx_mb: Some(3072),
                ..Default::default()
            },
        )]);

        let fixture = TestBuildFixture {
            local_metadata: metadata.clone(),
            ..Default::default()
        };
        let views = fixture.build(&[local], &HashMap::new(), &[]);

        assert_eq!(views.len(), 1);
        assert_eq!(views[0].auth_provider, Some(provider));
        assert_eq!(views[0].default_xmx_mb, Some(3072));
    }

    #[test]
    fn remote_display_name_uses_requested_language() {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let entry = InstanceManifestEntry {
            id: "remote-id".to_string(),
            format: 1,
            display_name: Some(LocalizedString::Localized(BTreeMap::from([
                ("en".to_string(), "Remote".to_string()),
                ("ru".to_string(), "Удаленный".to_string()),
            ]))),
            url: Url::parse("https://example.invalid/Remote.json").unwrap(),
            sha1: "remote-sha1".to_string(),
            auth_backend: None,
            required_java_version: "8".to_string(),
            minecraft_version: None,
            loader: None,
            optional_sets: None,
        };
        let catalogs = HashMap::from([(
            url,
            ok_catalog(InstanceManifest {
                instances: vec![entry],
            }),
        )]);

        let fixture = TestBuildFixture::default();
        let views = fixture.build_with_language("ru", &[], &catalogs, &[]);

        assert_eq!(views[0].display_name.as_ref(), "Удаленный");
        assert_eq!(views[0].dir_name.as_ref(), "remote-id");
    }

    #[test]
    fn optional_mod_set_display_name_uses_requested_language() {
        let local = LocalInstance::new_local("local".to_string());
        let id = local.handle.clone();
        let metadata = HashMap::from([(
            id,
            LocalMetadataView {
                mod_sync: ModSyncSettings {
                    optional_sets: vec![instance::mod_sync::OptionalModSet {
                        id: "extras".to_string(),
                        display_name: LocalizedString::Localized(BTreeMap::from([
                            ("en".to_string(), "Extras".to_string()),
                            ("ru".to_string(), "Дополнительные".to_string()),
                        ])),
                        enabled_by_default: true,
                        mod_ids: vec![],
                        os: vec![],
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
        )]);

        let fixture = TestBuildFixture {
            local_metadata: metadata,
            ..Default::default()
        };
        let views = fixture.build_with_language("ru", &[local], &HashMap::new(), &[]);

        assert_eq!(
            views[0].optional_mod_sets[0].display_name.as_ref(),
            "Дополнительные"
        );
    }

    #[test]
    fn missing_required_account_blocks_launch_without_override() {
        use launcher_auth::providers::{MicrosoftAuthProvider, OfflineAuthProvider};

        let local = LocalInstance::new_local("local".to_string());
        let handle = local.handle.clone();
        let required = AuthProviderConfig::Microsoft(MicrosoftAuthProvider {});
        let metadata = HashMap::from([(
            handle.clone(),
            LocalMetadataView {
                auth_provider: Some(required),
                default_xmx_mb: Some(4096),
                ..Default::default()
            },
        )]);
        let accounts = vec![test_account(AuthProviderConfig::Offline(
            OfflineAuthProvider {},
        ))];

        let fixture = TestBuildFixture {
            local_metadata: metadata.clone(),
            ..Default::default()
        };
        let views = fixture.build(&[local], &HashMap::new(), &accounts);

        assert!(!views[0].has_required_account);
        assert!(views[0].launch_blocked_reason.is_some());
    }

    #[test]
    fn selected_required_account_unblocks_launch_and_flows_into_view() {
        use launcher_auth::providers::MicrosoftAuthProvider;

        let local = LocalInstance::new_local("local".to_string());
        let handle = local.handle.clone();
        let required = AuthProviderConfig::Microsoft(MicrosoftAuthProvider {});
        let account = test_account(required.clone());
        let selected_key = account.key;
        let metadata = HashMap::from([(
            handle.clone(),
            LocalMetadataView {
                auth_provider: Some(required.clone()),
                default_xmx_mb: Some(4096),
                ..Default::default()
            },
        )]);
        let settings = HashMap::from([(
            handle.clone(),
            InstanceUserSettingsView {
                selected_account: Some(selected_key),
                account_override: None,
                xmx_mb: None,
                jvm_opts: None,
                ..Default::default()
            },
        )]);

        let fixture = TestBuildFixture {
            local_metadata: metadata.clone(),
            user_settings: settings.clone(),
            ..Default::default()
        };
        let views = fixture.build(&[local], &HashMap::new(), &[account]);

        assert_eq!(views[0].selected_account, Some(selected_key));
        assert_eq!(views[0].effective_auth_provider, Some(required));
        assert_eq!(
            views[0].effective_account_username.as_deref(),
            Some("Tester")
        );
        assert!(views[0].launch_blocked_reason.is_none());
    }

    #[test]
    fn first_matching_required_account_is_selected_for_remote_view() {
        use launcher_auth::providers::TGAuthProvider;

        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let provider = AuthProviderConfig::Telegram(TGAuthProvider {
            auth_base_url: "https://auth.example".to_string(),
        });
        let account = test_account(provider.clone());
        let entry = InstanceManifestEntry {
            id: "Remote".to_string(),
            format: 1,
            display_name: None,
            url: Url::parse("https://example.invalid/Remote.json").unwrap(),
            sha1: "remote-sha1".to_string(),
            auth_backend: Some(provider.clone()),
            required_java_version: "8".to_string(),
            minecraft_version: None,
            loader: None,
            optional_sets: None,
        };
        let catalogs = HashMap::from([(
            url,
            ok_catalog(InstanceManifest {
                instances: vec![entry],
            }),
        )]);

        let fixture = TestBuildFixture::default();
        let views = fixture.build(&[], &catalogs, &[account]);

        assert_eq!(views[0].selected_account, None);
        assert_eq!(views[0].effective_auth_provider, Some(provider));
        assert_eq!(
            views[0].effective_account_username.as_deref(),
            Some("Tester")
        );
        assert!(views[0].launch_blocked_reason.is_none());
    }

    #[test]
    fn remote_view_reads_saved_account_settings_before_install() {
        use launcher_auth::providers::{MicrosoftAuthProvider, OfflineAuthProvider};

        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let required = AuthProviderConfig::Microsoft(MicrosoftAuthProvider {});
        let override_account = test_account(AuthProviderConfig::Offline(OfflineAuthProvider {}));
        let override_key = override_account.key;
        let entry = InstanceManifestEntry {
            id: "Remote".to_string(),
            format: 1,
            display_name: None,
            url: Url::parse("https://example.invalid/Remote.json").unwrap(),
            sha1: "remote-sha1".to_string(),
            auth_backend: Some(required),
            required_java_version: "8".to_string(),
            minecraft_version: None,
            loader: None,
            optional_sets: None,
        };
        let handle = remote_entry_handle(&url, &entry.id);
        let catalogs = HashMap::from([(
            url.clone(),
            ok_catalog(InstanceManifest {
                instances: vec![entry],
            }),
        )]);
        let settings = HashMap::from([(
            handle,
            InstanceUserSettingsView {
                selected_account: None,
                account_override: Some(override_key),
                xmx_mb: None,
                jvm_opts: None,
                ..Default::default()
            },
        )]);

        let fixture = TestBuildFixture {
            user_settings: settings.clone(),
            ..Default::default()
        };
        let views = fixture.build(&[], &catalogs, &[override_account]);

        assert!(!views[0].locally_installed);
        assert_eq!(views[0].account_override, Some(override_key));
        assert_eq!(
            views[0].effective_account_username.as_deref(),
            Some("Tester")
        );
        assert!(views[0].launch_blocked_reason.is_none());
    }

    #[test]
    fn account_override_unblocks_launch_and_flows_into_view() {
        use launcher_auth::providers::{MicrosoftAuthProvider, OfflineAuthProvider};

        let local = LocalInstance::new_local("local".to_string());
        let handle = local.handle.clone();
        let override_account = (Uuid::new_v4(), Uuid::new_v4());
        let metadata = HashMap::from([(
            handle.clone(),
            LocalMetadataView {
                auth_provider: Some(AuthProviderConfig::Microsoft(MicrosoftAuthProvider {})),
                default_xmx_mb: Some(4096),
                ..Default::default()
            },
        )]);
        let settings = HashMap::from([(
            handle.clone(),
            InstanceUserSettingsView {
                selected_account: None,
                account_override: Some(override_account),
                xmx_mb: Some(6144),
                jvm_opts: Some(Arc::<str>::from("-Dexample=true")),
                ..Default::default()
            },
        )]);
        let accounts = vec![test_account(AuthProviderConfig::Offline(
            OfflineAuthProvider {},
        ))];

        let fixture = TestBuildFixture {
            local_metadata: metadata.clone(),
            user_settings: settings.clone(),
            ..Default::default()
        };
        let views = fixture.build(&[local], &HashMap::new(), &accounts);

        assert_eq!(views[0].account_override, Some(override_account));
        assert_eq!(views[0].effective_xmx_mb, Some(6144));
        assert_eq!(views[0].jvm_opts.as_deref(), Some("-Dexample=true"));
        assert!(views[0].launch_blocked_reason.is_none());
    }

    #[test]
    fn activity_tasks_flow_into_status() {
        let local = LocalInstance::new_local("local".to_string());
        let handle = local.handle.clone();
        let activities = HashMap::from([(
            handle.clone(),
            ActivitySnapshot {
                kind: ActivityKind::Install,
                tasks: Arc::from([download_task_view(3, 10)]),
            },
        )]);

        let fixture = TestBuildFixture {
            activities,
            ..Default::default()
        };
        let views = fixture.build(&[local], &HashMap::new(), &[]);

        assert!(matches!(
            &views[0].status,
            InstanceLiveStatus::Installing { tasks }
                if tasks.len() == 1 && tasks[0].current == 3 && tasks[0].total == 10
        ));
    }

    #[test]
    fn launch_prep_activity_maps_to_launch_preparing_status() {
        let local = LocalInstance::new_local("local".to_string());
        let handle = local.handle.clone();
        let activities = HashMap::from([(
            handle.clone(),
            ActivitySnapshot {
                kind: ActivityKind::LaunchPrep,
                tasks: Arc::from([download_task_view(0, 0)]),
            },
        )]);

        let fixture = TestBuildFixture {
            activities,
            ..Default::default()
        };
        let views = fixture.build(std::slice::from_ref(&local), &HashMap::new(), &[]);

        assert!(matches!(
            &views[0].status,
            InstanceLiveStatus::LaunchPreparing { .. }
        ));

        let running = HashMap::from([(
            handle,
            ActivitySnapshot {
                kind: ActivityKind::Running,
                tasks: Arc::from([]),
            },
        )]);
        let fixture = TestBuildFixture {
            activities: running,
            ..Default::default()
        };
        let views = fixture.build(&[local], &HashMap::new(), &[]);
        assert_eq!(views[0].status, InstanceLiveStatus::Running);
    }

    fn optional_set(id: &str) -> OptionalModSet {
        OptionalModSet {
            id: id.to_string(),
            display_name: LocalizedString::Plain(id.to_string()),
            enabled_by_default: false,
            mod_ids: vec![],
            os: vec![],
        }
    }

    fn set_ids(view: &InstanceView) -> Vec<&str> {
        view.optional_mod_sets
            .iter()
            .map(|set| set.set_id.as_ref())
            .collect()
    }

    fn outdated_view(status: BackendFetchStatus) -> InstanceView {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let mut catalog = manifest([("pack", "new-sha1")]);
        catalog.instances[0].minecraft_version = Some("1.21.2".to_string());
        catalog.instances[0].optional_sets = Some(vec![optional_set("new")]);
        let local = LocalInstance {
            handle: InstanceHandle::from("remote:pack"),
            dir_name: "pack".to_string(),
            state: InstanceState::Installed,
            source: Some(RemoteSource {
                manifest_url: url.clone(),
                id_in_manifest: "pack".to_string(),
            }),
            last_synced_sha1: Some("old-sha1".to_string()),
        };
        let fixture = TestBuildFixture {
            local_metadata: HashMap::from([(
                local.handle.clone(),
                LocalMetadataView {
                    minecraft_version: Some("1.21.1".to_string()),
                    mod_sync: ModSyncSettings {
                        optional_sets: vec![optional_set("old")],
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let catalogs = HashMap::from([(url, BackendCatalogEntry::with_manifest(catalog, status))]);
        fixture
            .build(std::slice::from_ref(&local), &catalogs, &[])
            .remove(0)
    }

    #[test]
    fn outdated_card_shows_the_update() {
        let view = outdated_view(BackendFetchStatus::Ok);
        assert_eq!(view.status, InstanceLiveStatus::Outdated);
        assert_eq!(view.minecraft_version.as_deref(), Some("1.21.2"));
        assert_eq!(set_ids(&view), ["new"]);
    }

    #[test]
    fn offline_outdated_card_shows_the_installed_version() {
        let view = outdated_view(BackendFetchStatus::Offline);
        assert_eq!(view.status, InstanceLiveStatus::OutdatedOffline);
        assert_eq!(view.minecraft_version.as_deref(), Some("1.21.1"));
        assert_eq!(set_ids(&view), ["old"]);
    }

    #[test]
    fn remote_card_shows_listed_optional_sets() {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let mut catalog = manifest([("pack", "sha1")]);
        catalog.instances[0].optional_sets = Some(vec![optional_set("shaders")]);
        let catalogs = HashMap::from([(url, ok_catalog(catalog))]);
        let views = TestBuildFixture::default().build(&[], &catalogs, &[]);
        assert_eq!(set_ids(&views[0]), ["shaders"]);
    }

    #[test]
    fn optional_sets_for_other_systems_are_hidden() {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let mut catalog = manifest([("pack", "sha1")]);
        let current = instance::os::get_os_name();
        let other = if current == "windows" {
            "osx"
        } else {
            "windows"
        };
        let mut here = optional_set("here");
        here.os = vec![current];
        let mut elsewhere = optional_set("elsewhere");
        elsewhere.os = vec![other.to_string()];
        catalog.instances[0].optional_sets = Some(vec![here, elsewhere, optional_set("all")]);
        let catalogs = HashMap::from([(url, ok_catalog(catalog))]);
        let views = TestBuildFixture::default().build(&[], &catalogs, &[]);
        assert_eq!(set_ids(&views[0]), ["here", "all"]);
    }

    #[test]
    fn newer_format_needs_launcher_update() {
        let url = Url::parse("https://a.example/manifest.json").unwrap();
        let mut catalog = manifest([("installed", "new-sha1"), ("remote-only", "sha1")]);
        for entry in &mut catalog.instances {
            entry.format = instance::manifest::INSTANCE_FORMAT + 1;
        }
        let installed = LocalInstance {
            handle: InstanceHandle::from("remote:installed"),
            dir_name: "installed".to_string(),
            state: InstanceState::Installed,
            source: Some(RemoteSource {
                manifest_url: url.clone(),
                id_in_manifest: "installed".to_string(),
            }),
            last_synced_sha1: Some("old-sha1".to_string()),
        };
        let catalogs = HashMap::from([(url.clone(), ok_catalog(catalog))]);
        let views =
            TestBuildFixture::default().build(std::slice::from_ref(&installed), &catalogs, &[]);

        assert_status(
            &views,
            installed.handle,
            InstanceLiveStatus::NeedsLauncherUpdate,
        );
        assert_status(
            &views,
            remote_entry_handle(&url, "remote-only"),
            InstanceLiveStatus::NeedsLauncherUpdate,
        );
    }

    #[test]
    fn missing_format_is_the_first() {
        let entry: InstanceManifestEntry = serde_json::from_value(serde_json::json!({
            "id": "a", "url": "https://x/meta.json", "sha1": "0", "required_java_version": "21"
        }))
        .unwrap();
        assert_eq!(entry.format, 1);
        assert!(!entry.needs_newer_launcher());
    }

    fn assert_status(views: &[InstanceView], handle: InstanceHandle, expected: InstanceLiveStatus) {
        let status = &views
            .iter()
            .find(|view| view.handle == handle)
            .unwrap()
            .status;
        assert_eq!(status, &expected);
    }

    fn manifest(
        entries: impl IntoIterator<Item = (&'static str, &'static str)>,
    ) -> InstanceManifest {
        InstanceManifest {
            instances: entries
                .into_iter()
                .map(|(name, sha1)| InstanceManifestEntry {
                    id: name.to_string(),
                    format: 1,
                    display_name: None,
                    url: Url::parse(&format!("https://example.invalid/{name}.json")).unwrap(),
                    sha1: sha1.to_string(),
                    auth_backend: None,
                    required_java_version: "8".to_string(),
                    minecraft_version: None,
                    loader: None,
                    optional_sets: None,
                })
                .collect(),
        }
    }

    fn test_account(provider: AuthProviderConfig) -> AccountView {
        let uuid = Uuid::new_v4();
        AccountView {
            key: (Uuid::new_v4(), uuid),
            provider,
            data: launcher_auth::AccountData {
                access_token: "token".to_string(),
                refresh_token: None,
                user_info: launcher_auth::UserInfo {
                    uuid,
                    username: "Tester".to_string(),
                },
            },
            selected: false,
        }
    }
}
