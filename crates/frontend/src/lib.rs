mod assets;
pub mod auth_qr;
pub mod component;
pub mod entity;
pub mod notification_text;
pub mod pages;
pub mod processor;
pub mod root;
pub mod ui;

use std::path::PathBuf;

use entity::{
    DataEntities, account::AccountEntries, auth::AuthSession, backend::BackendList,
    instance::InstanceEntries, java_resolve::JavaResolveCache, local_create::LocalCreateEntries,
    notification::NotificationEntries, settings::LauncherSettingsEntries, update::UpdateEntries,
};
use gpui_kit::{
    App, AppContext, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, actions, px,
    size,
};
use launcher_bridge::{BackendSender, FrontendReceiver};
use launcher_build_config::{launcher_app_id, launcher_name};
use processor::Processor;
use root::LauncherRoot;

actions!(
    launcher,
    [Quit, OpenPalette, OpenSettings, RefreshAll, GoBack]
);

pub fn launch_log_path(launcher_dir: &std::path::Path, dir_name: &str) -> PathBuf {
    launcher_dir
        .join("logs")
        .join(format!("launch-{dir_name}.log"))
}

pub fn game_dir(launcher_dir: &std::path::Path, dir_name: &str) -> PathBuf {
    launcher_dir
        .join("instances")
        .join(dir_name)
        .join("minecraft")
}

pub fn start(
    launcher_dir: PathBuf,
    backend_sender: BackendSender,
    mut receiver: FrontendReceiver,
) -> anyhow::Result<()> {
    gpui_kit::application()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
            let theme = gpui_kit::component::Theme::global_mut(cx);
            theme.overlay = gpui_kit::black().opacity(0.55);
            theme.popover = theme.tab_bar;
            theme.notification.placement = gpui_kit::Anchor::BottomRight;
            cx.bind_keys([
                #[cfg(target_os = "macos")]
                KeyBinding::new("cmd-q", Quit, None),
                #[cfg(not(target_os = "macos"))]
                KeyBinding::new("alt-f4", Quit, None),
                KeyBinding::new("escape", GoBack, Some("Launcher")),
                #[cfg(target_os = "macos")]
                KeyBinding::new("cmd-k", OpenPalette, None),
                #[cfg(target_os = "macos")]
                KeyBinding::new("cmd-,", OpenSettings, Some("Launcher")),
                #[cfg(target_os = "macos")]
                KeyBinding::new("cmd-r", RefreshAll, Some("Launcher")),
                #[cfg(not(target_os = "macos"))]
                KeyBinding::new("ctrl-k", OpenPalette, None),
                #[cfg(not(target_os = "macos"))]
                KeyBinding::new("ctrl-,", OpenSettings, Some("Launcher")),
                #[cfg(not(target_os = "macos"))]
                KeyBinding::new("ctrl-r", RefreshAll, Some("Launcher")),
            ]);
            cx.on_action(|_: &Quit, cx: &mut App| {
                cx.quit();
            });

            let instances = cx.new(|_| InstanceEntries::default());
            let backends = cx.new(|_| BackendList::default());
            let accounts = cx.new(|_| AccountEntries::default());
            let auth = cx.new(|_| AuthSession::default());
            let notifications = cx.new(|_| NotificationEntries::default());
            let settings = cx.new(|_| LauncherSettingsEntries::default());
            let local_create = cx.new(|_| LocalCreateEntries::default());
            let update = cx.new(|_| UpdateEntries::default());
            let java_resolve = cx.new(|_| JavaResolveCache::default());
            let data = DataEntities {
                instances,
                backends,
                accounts,
                auth,
                notifications,
                settings,
                local_create,
                update,
                java_resolve,
                backend_sender,
                launcher_dir,
            };

            let window_data = data.clone();
            gpui_kit::open_window(
                WindowOptions {
                    app_id: Some(launcher_app_id().into()),
                    titlebar: Some(TitlebarOptions {
                        title: Some(launcher_name().into()),
                        appears_transparent: false,
                        ..Default::default()
                    }),
                    window_bounds: Some(initial_window_bounds(cx)),
                    window_min_size: Some(size(px(720.0), px(420.0))),
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| LauncherRoot::new(&window_data, window, cx)),
            )
            .expect("failed to open main window");
            cx.activate(true);

            let mut processor = Processor::new(data);
            while let Some(message) = receiver.try_recv() {
                processor.process(message, cx);
            }

            cx.spawn(async move |cx| {
                while let Some(message) = receiver.recv().await {
                    cx.update(|cx| processor.process(message, cx));
                }
            })
            .detach();
        });

    Ok(())
}

fn initial_window_bounds(cx: &App) -> WindowBounds {
    let size = cx
        .primary_display()
        .map(|display| {
            let display_size = display.bounds().size;
            let width = (display_size.width.as_f32() * 0.86)
                .min(display_size.width.as_f32() - 96.0)
                .clamp(720.0, 1280.0);
            let height = (display_size.height.as_f32() * 0.86)
                .min(display_size.height.as_f32() - 96.0)
                .clamp(420.0, 820.0);
            size(px(width), px(height))
        })
        .unwrap_or_else(|| size(px(1180.0), px(760.0)));

    WindowBounds::Windowed(Bounds::centered(None, size, cx))
}
