use std::collections::HashSet;

use gpui_kit::component::{
    Sizable, Theme, WindowExt,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    notification::{Notification, NotificationType},
    v_flex,
};
use gpui_kit::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, deferred, div,
    prelude::*, px,
};
use launcher_bridge::NotificationLevel;
use launcher_i18n as t;

use crate::{
    entity::{
        DataEntities,
        notification::{NotificationEntries, NotificationEntry, NotificationsUpdatedEvent},
    },
    notification_text::short_notification_text,
    pages::{instances::Route, update::UpdatePage},
    ui::LauncherUI,
};

/// Room for one toast and the gap above it: an error with two lines and its buttons.
const TOAST_SLOT: f32 = 140.;
const TOAST_MARGIN: f32 = 16.;
/// Extra space under the stack for the "Clear all" button.
const CLEAR_ALL_SPACE: f32 = 36.;

pub struct LauncherRoot {
    ui: Entity<LauncherUI>,
    update_page: Entity<UpdatePage>,
    update: Entity<crate::entity::update::UpdateEntries>,
    instances: Entity<crate::entity::instance::InstanceEntries>,
    open_toasts: HashSet<u64>,
    next_toast: u64,
    _update_subscription: gpui_kit::Subscription,
    _notifications_subscription: gpui_kit::Subscription,
    _bounds_subscription: gpui_kit::Subscription,
}

impl LauncherRoot {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ui = cx.new(|cx| LauncherUI::new(data, window, cx));
        let update_page = cx.new(|_| UpdatePage::new(data));
        let update = data.update.clone();
        let _update_subscription = cx.subscribe(
            &update,
            |_, _, _: &crate::entity::update::UpdateStateChangedEvent, cx| cx.notify(),
        );
        let _notifications_subscription = cx.subscribe_in(
            &data.notifications,
            window,
            |root, notifications, _: &NotificationsUpdatedEvent, window, cx| {
                root.show_notifications(notifications, window, cx)
            },
        );
        let _bounds_subscription =
            cx.observe_window_bounds(window, |root, window, cx| root.layout_toasts(window, cx));
        let root = Self {
            ui,
            update_page,
            update,
            instances: data.instances.clone(),
            open_toasts: HashSet::new(),
            next_toast: 0,
            _update_subscription,
            _notifications_subscription,
            _bounds_subscription,
        };
        root.layout_toasts(window, cx);
        root
    }

    /// Fits as many toasts as the window has room for, above the
    /// "Clear all" button when it's shown.
    fn layout_toasts(&self, window: &Window, cx: &mut Context<Self>) {
        let bottom = if self.open_toasts.len() >= 2 {
            TOAST_MARGIN + CLEAR_ALL_SPACE
        } else {
            TOAST_MARGIN
        };
        let settings = &Theme::global(cx).notification;
        let top: f32 = settings.margins.top.into();
        let height: f32 = window.viewport_size().height.into();
        let max_items = (((height - top - bottom) / TOAST_SLOT).floor() as usize).clamp(1, 10);
        if settings.max_items != max_items || settings.margins.bottom != px(bottom) {
            let settings = &mut Theme::global_mut(cx).notification;
            settings.max_items = max_items;
            settings.margins.bottom = px(bottom);
        }
    }

    fn toast_closed(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_toasts.remove(&id) {
            self.layout_toasts(window, cx);
            cx.notify();
        }
    }

    fn clear_toasts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_toasts.clear();
        window.clear_notifications(cx);
        self.layout_toasts(window, cx);
        cx.notify();
    }

    fn show_notifications(
        &mut self,
        notifications: &Entity<NotificationEntries>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for entry in notifications.update(cx, |entries, _| entries.take()) {
            let id = self.next_toast;
            self.next_toast += 1;
            self.open_toasts.insert(id);
            let root = cx.entity().downgrade();
            let notification = self.notification(entry, cx).on_close(move |window, cx| {
                let _ = root.update(cx, |root, cx| root.toast_closed(id, window, cx));
            });
            window.push_notification(notification, cx);
        }
        self.layout_toasts(window, cx);
        cx.notify();
    }

    fn notification(&self, entry: NotificationEntry, cx: &mut Context<Self>) -> Notification {
        let type_ = match entry.level {
            NotificationLevel::Error => NotificationType::Error,
            NotificationLevel::Warning => NotificationType::Warning,
            NotificationLevel::Success => NotificationType::Success,
            NotificationLevel::Info => NotificationType::Info,
        };
        let title = entry.instance.as_ref().and_then(|handle| {
            self.instances
                .read(cx)
                .entries
                .iter()
                .find(|instance| &instance.handle == handle)
                .map(|instance| instance.display_name.to_string())
        });
        let error = matches!(entry.level, NotificationLevel::Error);
        let page = self.ui.read(cx).instances_page().downgrade();
        let full = entry.message.clone();
        Notification::new()
            .with_type(type_)
            .message(short_notification_text(&entry.message))
            .when_some(title, |this, title| this.title(title))
            .when(error, |this| {
                let instance = entry.instance.clone();
                this.autohide(false).content(move |_, _, _| {
                    let full = full.clone();
                    h_flex()
                        .pt_2()
                        .gap_1()
                        .child(
                            Clipboard::new("copy-error")
                                .label(t::common::copy())
                                .value(full.clone()),
                        )
                        .when_some(instance.clone(), |this, handle| {
                            let page = page.clone();
                            this.child(
                                Button::new("open-instance")
                                    .ghost()
                                    .xsmall()
                                    .label(t::common::open())
                                    .on_click(move |_, window, cx| {
                                        let _ = page.update(cx, |page, cx| {
                                            page.navigate(
                                                Route::Instance(handle.clone()),
                                                window,
                                                cx,
                                            )
                                        });
                                    }),
                            )
                        })
                        .into_any_element()
                })
            })
    }
}

impl Render for LauncherRoot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_updating = self.update.read(cx).is_blocking();
        let content: gpui_kit::AnyElement = if is_updating {
            v_flex()
                .size_full()
                .child(self.update_page.clone())
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .child(self.ui.clone())
                .into_any_element()
        };

        div()
            .relative()
            .size_full()
            .child(content)
            .when(self.open_toasts.len() >= 2, |this| {
                this.child(
                    // Above dialogs, like the toasts themselves.
                    deferred(
                        div()
                            .absolute()
                            .bottom(px(TOAST_MARGIN))
                            .right(px(TOAST_MARGIN))
                            .child(
                                Button::new("clear-toasts")
                                    .ghost()
                                    .small()
                                    .label(t::common::clear_all())
                                    .on_click(cx.listener(|root, _, window, cx| {
                                        root.clear_toasts(window, cx)
                                    })),
                            ),
                    )
                    .with_priority(100),
                )
            })
    }
}
