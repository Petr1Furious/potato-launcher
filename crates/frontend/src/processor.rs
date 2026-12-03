use gpui_kit::App;
use launcher_bridge::{ExitOutcome, MessageToFrontend, NotificationLevel};
use launcher_i18n::set_lang;

use crate::entity::{DataEntities, notification::NotificationEntry};

pub struct Processor {
    data: DataEntities,
}

impl Processor {
    pub fn new(data: DataEntities) -> Self {
        Self { data }
    }

    pub fn process(&mut self, message: MessageToFrontend, cx: &mut App) {
        match message {
            MessageToFrontend::InstancesUpdated(instances) => {
                self.data
                    .instances
                    .update(cx, |entries, cx| entries.replace(instances, cx));
            }
            MessageToFrontend::InstanceProgress { handle, tasks } => {
                self.data.instances.update(cx, |entries, cx| {
                    entries.set_tasks(handle, tasks, cx);
                });
            }
            MessageToFrontend::AccountsUpdated(accounts) => {
                self.data
                    .accounts
                    .update(cx, |entries, cx| entries.replace(accounts, cx));
            }
            MessageToFrontend::BackendsUpdated { backends } => {
                self.data
                    .backends
                    .update(cx, |entries, cx| entries.replace(backends, cx));
            }
            MessageToFrontend::SettingsUpdated(settings) => {
                set_lang(&settings.language);
                self.data
                    .settings
                    .update(cx, |entries, cx| entries.replace(settings, cx));
            }
            MessageToFrontend::Notification { level, message } => {
                match level {
                    NotificationLevel::Error => log::error!("{message}"),
                    NotificationLevel::Warning => log::warn!("{message}"),
                    NotificationLevel::Info | NotificationLevel::Success => log::info!("{message}"),
                }
                self.data.notifications.update(cx, |entries, cx| {
                    entries.push(level, message.to_string(), cx);
                });
            }
            MessageToFrontend::InstallFailed { instance, message } => {
                log::error!("{message}");
                self.data.notifications.update(cx, |entries, cx| {
                    entries.push_entry(
                        NotificationEntry {
                            level: NotificationLevel::Error,
                            message: message.to_string(),
                            instance: Some(instance),
                        },
                        cx,
                    );
                });
            }
            MessageToFrontend::JavaPathInvalid(instance) => {
                self.data
                    .java_resolve
                    .update(cx, |cache, cx| cache.set_invalid(instance, cx));
            }
            MessageToFrontend::AuthPrompt { context, message } => {
                log::info!("Auth prompt received: {context:?} {message:?}");
                self.data.auth.update(cx, |session, cx| {
                    session.set_prompt(context, message, cx);
                });
            }
            MessageToFrontend::AuthPromptCleared => {
                self.data.auth.update(cx, |session, cx| {
                    session.clear(cx);
                });
            }
            MessageToFrontend::LaunchFinished { instance, exit } => match exit {
                ExitOutcome::Success => {
                    log::info!("Instance {instance} exited successfully");
                }
                ExitOutcome::ExitCode(code) => {
                    log::warn!("Instance {instance} exited with code {code}");
                }
                ExitOutcome::Terminated => {
                    log::info!("Instance {instance} was terminated");
                }
                ExitOutcome::Error(error) => {
                    log::error!("Instance {instance} failed to launch: {error}");
                }
            },
            MessageToFrontend::LocalCreateVersionsUpdated {
                versions,
                latest_release,
                error,
            } => {
                self.data.local_create.update(cx, |entries, cx| {
                    entries.apply_minecraft_versions(versions, latest_release, error, cx);
                });
            }
            MessageToFrontend::LoaderVersionsUpdated {
                minecraft_version,
                loader,
                versions,
                error,
            } => {
                self.data.local_create.update(cx, |entries, cx| {
                    entries.apply_loader_versions(minecraft_version, loader, versions, error, cx);
                });
            }
            MessageToFrontend::UpdateStatus(status) => {
                self.data
                    .update
                    .update(cx, |entries, cx| entries.apply(status, cx));
            }
            MessageToFrontend::JavaPathResolved { instance, path } => {
                self.data
                    .java_resolve
                    .update(cx, |cache, cx| cache.set(instance, path, cx));
            }
            MessageToFrontend::LogUploaded(url) => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(url.to_string()));
                self.data.notifications.update(cx, |entries, cx| {
                    entries.push(
                        NotificationLevel::Success,
                        launcher_i18n::notifications::log_uploaded(),
                        cx,
                    );
                });
            }
            MessageToFrontend::Quit => {
                cx.quit();
            }
        }
    }
}
