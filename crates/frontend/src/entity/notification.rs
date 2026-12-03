use gpui_kit::{Context, EventEmitter};
use instance::storage::InstanceHandle;
use launcher_bridge::NotificationLevel;

#[derive(Clone, Debug)]
pub struct NotificationEntry {
    pub level: NotificationLevel,
    pub message: String,
    pub instance: Option<InstanceHandle>,
}

/// Notifications waiting for the window to show them.
#[derive(Default)]
pub struct NotificationEntries {
    pending: Vec<NotificationEntry>,
}

#[derive(Clone)]
pub struct NotificationsUpdatedEvent;

impl EventEmitter<NotificationsUpdatedEvent> for NotificationEntries {}

impl NotificationEntries {
    pub fn push(
        &mut self,
        level: NotificationLevel,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.push_entry(
            NotificationEntry {
                level,
                message: message.into(),
                instance: None,
            },
            cx,
        );
    }

    pub fn push_entry(&mut self, entry: NotificationEntry, cx: &mut Context<Self>) {
        self.pending.push(entry);
        cx.emit(NotificationsUpdatedEvent);
    }

    pub fn take(&mut self) -> Vec<NotificationEntry> {
        std::mem::take(&mut self.pending)
    }
}
