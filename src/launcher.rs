use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, ClickEvent, Context, Div, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ObjectFit, Render, RenderImage, SharedString, Window,
    WindowBounds, WindowKind, WindowOptions, anchored, deferred, div, img, point, prelude::*, px,
    rgb, size,
};
use windows_sys::Win32::Foundation::POINT;

use crate::{
    action_dialog,
    actions::{self, Action, LaunchMode, Outcome},
    desktop::{self, Desktop, Event, HEIGHT, WIDTH},
    running::{self, RunningWindow},
    shell, startup,
    store::{AddReport, Entry, EntryTarget, PopupAnchor, PopupPlacement, Store},
    system_actions::{self, SystemAction},
    update::{self, PreparedUpdate},
    window_actions::WindowHistory,
};

const SURFACE: u32 = 0xFCFAF6;
const PANEL: u32 = 0xFFFFFF;
const HOVER: u32 = 0xF6EFE5;
const LINE: u32 = 0xDED6C9;
const TEXT: u32 = 0x27231F;
const MUTED: u32 = 0x655C52;
const ACCENT_TEXT: u32 = 0x874311;
const ACCENT_SURFACE: u32 = 0xFAEBDC;
const ACCENT_LINE: u32 = 0xBC8359;
const DANGER: u32 = 0xA33430;
const RUNNING: u32 = 0x3F7958;
const GRID_COLUMNS: usize = 4;
const ANCHORS: [(PopupAnchor, &str); 10] = [
    (PopupAnchor::Cursor, "自动（鼠标附近）"),
    (PopupAnchor::TopLeft, "左上"),
    (PopupAnchor::TopCenter, "中上"),
    (PopupAnchor::TopRight, "右上"),
    (PopupAnchor::MiddleLeft, "左中"),
    (PopupAnchor::Center, "正中"),
    (PopupAnchor::MiddleRight, "右中"),
    (PopupAnchor::BottomLeft, "左下"),
    (PopupAnchor::BottomCenter, "中下"),
    (PopupAnchor::BottomRight, "右下"),
];

#[derive(Clone, Copy, Eq, PartialEq)]
enum OffsetAxis {
    X,
    Y,
}

pub fn start(
    store: Store,
    elevated: bool,
    startup_error: Option<String>,
    cx: &mut App,
) -> Result<()> {
    tracing::debug!(
        elevated,
        entries = store.entries().len(),
        "initializing launcher UI"
    );
    let mut pixels = image::load_from_memory_with_format(
        include_bytes!("../assets/autumn-run.png"),
        image::ImageFormat::Png,
    )
    .context("无法加载秋启标志")?
    .into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let logo = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
    let (events, receiver) = flume::unbounded();
    let desktop = Desktop::new(events.clone())?;
    let bounds = Bounds::centered(None, size(px(WIDTH as f32), px(HEIGHT as f32)), cx);
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                kind: WindowKind::PopUp,
                show: false,
                focus: false,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("秋启");
                window.on_window_should_close(cx, |window, _| {
                    desktop::hide_popup(desktop::hwnd(window), "window close requested");
                    false
                });
                cx.new(|cx| Launcher::new(store, logo, elevated, startup_error, cx))
            },
        )
        .context("无法创建秋启面板")?;

    handle.update(cx, |_, window, _| {
        let hwnd = desktop::hwnd(window);
        desktop::configure_popup(hwnd, elevated)?;
        shell::install_drop_target(hwnd, events, elevated).context("无法初始化文件拖放")?;
        Ok::<_, anyhow::Error>(())
    })??;

    cx.spawn(async move |cx| {
        let _desktop = desktop;
        while let Ok(event) = receiver.recv_async().await {
            if matches!(event, Event::Quit) {
                tracing::info!("quit requested from the tray");
                let _ = cx.update(|cx| cx.quit());
                break;
            }
            if handle
                .update(cx, |launcher, window, cx| {
                    match event {
                        Event::MiddleClick(cursor) if !launcher.modal() => {
                            launcher.middle_click(cursor, window, cx);
                        }
                        Event::FocusLost if !launcher.modal() => {
                            launcher.anchor_menu = None;
                            launcher.mouse_mode = false;
                            desktop::dismiss_unfocused(desktop::hwnd(window));
                        }
                        Event::OutsideRelease if !launcher.modal() => {
                            launcher.anchor_menu = None;
                            launcher.mouse_mode = false;
                            launcher.finish_offset_edit(window, cx);
                            desktop::hide_popup(desktop::hwnd(window), "outside mouse release");
                        }
                        Event::Dropped(paths) if !launcher.restarting => launcher.add(paths, cx),
                        Event::MiddleClick(_) => {
                            tracing::debug!("ignored middle click during a modal operation");
                            return;
                        }
                        _ => return,
                    }
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            if handle
                .update(cx, |launcher, window, cx| {
                    if desktop::popup_is_visible(desktop::hwnd(window))
                        && launcher.page != Page::Settings
                        && !launcher.modal()
                    {
                        launcher.refresh_running(cx);
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    tracing::info!("launcher is ready in the system tray");
    Ok(())
}

struct Launcher {
    store: Store,
    logo: Arc<RenderImage>,
    focus: FocusHandle,
    anchor_focus: FocusHandle,
    anchor_menu: Option<usize>,
    offset_focus: [FocusHandle; 2],
    offset_draft: Option<(OffsetAxis, String)>,
    icons: HashMap<PathBuf, Arc<RenderImage>>,
    targets: HashMap<PathBuf, PathBuf>,
    windows: Vec<RunningWindow>,
    running_icons: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    source: Option<RunningWindow>,
    last_explorer_folder: Option<PathBuf>,
    window_history: WindowHistory,
    mouse_mode: bool,
    page: Page,
    previous_tab: Page,
    managing: bool,
    choosing: bool,
    elevated: bool,
    starts_at_logon: bool,
    restarting: bool,
    status: Option<(String, bool)>,
    updates: UpdateState,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Page {
    Common,
    Running,
    Settings,
}

enum UpdateState {
    Idle,
    Checking,
    Ready(PreparedUpdate),
    Installing,
}

impl Launcher {
    fn new(
        store: Store,
        logo: Arc<RenderImage>,
        elevated: bool,
        startup_error: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::load_entries(store.entries(), cx);
        let mut status = startup_error.map(|error| (error, true));
        let starts_at_logon = match startup::starts_at_logon() {
            Ok(enabled) => enabled,
            Err(error) => {
                tracing::warn!(error = %format_args!("{error:#}"), "failed to read startup registration");
                status.get_or_insert_with(|| (format!("{error:#}"), true));
                false
            }
        };
        cx.spawn(async move |this, cx| {
            while this
                .update(cx, |this, cx| this.check_updates(false, cx))
                .is_ok()
            {
                cx.background_executor()
                    .timer(Duration::from_hours(6))
                    .await;
            }
        })
        .detach();
        Self {
            store,
            logo,
            focus: cx.focus_handle(),
            anchor_focus: cx.focus_handle(),
            anchor_menu: None,
            offset_focus: [cx.focus_handle(), cx.focus_handle()],
            offset_draft: None,
            icons: HashMap::new(),
            targets: HashMap::new(),
            windows: Vec::new(),
            running_icons: HashMap::new(),
            source: None,
            last_explorer_folder: None,
            window_history: WindowHistory::default(),
            mouse_mode: false,
            page: Page::Common,
            previous_tab: Page::Common,
            managing: false,
            choosing: false,
            elevated,
            starts_at_logon,
            restarting: false,
            status,
            updates: UpdateState::Idle,
        }
    }

    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if !matches!(self.updates, UpdateState::Idle) {
            return;
        }
        self.updates = UpdateState::Checking;
        if manual {
            self.status = None;
        }
        tracing::debug!(manual, "update check requested");
        cx.notify();
        let check = cx.background_executor().spawn(async { update::check() });
        cx.spawn(async move |this, cx| {
            let result = check.await;
            let _ = this.update(cx, |this, cx| {
                this.updates = UpdateState::Idle;
                match result {
                    Ok(Some(prepared)) => {
                        this.status = Some((format!("v{} 已下载", prepared.version()), false));
                        this.updates = UpdateState::Ready(prepared);
                    }
                    Ok(None) if manual => {
                        this.status = Some((format!("已是最新版 v{}", update::VERSION), false));
                    }
                    Err(error) => {
                        tracing::warn!(manual, error = %format_args!("{error:#}"), "update check failed");
                        if manual {
                            this.status = Some((format!("检查更新失败：{error}"), true));
                        }
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn update_clicked(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.updates, UpdateState::Idle) {
            self.check_updates(true, cx);
            return;
        }
        if !matches!(self.updates, UpdateState::Ready(_)) || self.modal() {
            return;
        }
        let UpdateState::Ready(prepared) =
            std::mem::replace(&mut self.updates, UpdateState::Installing)
        else {
            return;
        };
        cx.notify();
        let install = cx.background_executor().spawn(async move {
            let result = prepared.install();
            (prepared, result)
        });
        cx.spawn(async move |this, cx| {
            let (prepared, result) = install.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => cx.quit(),
                Err(error) => {
                    tracing::error!(version = %prepared.version(), error = %format_args!("{error:#}"), "failed to prepare update installation");
                    this.updates = UpdateState::Ready(prepared);
                    this.status = Some((format!("更新失败：{error:#}"), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn modal(&self) -> bool {
        self.choosing || self.restarting
    }

    fn middle_click(&mut self, cursor: POINT, window: &mut Window, cx: &mut Context<Self>) {
        self.anchor_menu = None;
        self.finish_offset_edit(window, cx);
        let hwnd = desktop::hwnd(window);
        if desktop::popup_is_visible(hwnd) {
            if !self.store.reopen_at_cursor() {
                self.mouse_mode = false;
                desktop::hide_popup(hwnd, "middle click toggled visibility");
                return;
            }
        } else {
            self.source = running::foreground();
            if let Some(source) = &self.source
                && matches!(source.class.as_str(), "CabinetWClass" | "ExploreWClass")
                && let Ok(window) = source.handle()
                && let Ok(folder) = shell::explorer_folder(window)
            {
                self.last_explorer_folder = Some(folder);
            }
        }
        self.refresh_running(cx);
        desktop::show_popup(hwnd, cursor, self.store.popup_placement());
        self.focus.focus(window);
    }

    fn choose(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal() || matches!(self.updates, UpdateState::Installing) {
            return;
        }
        self.choosing = true;
        let owner = desktop::hwnd(window) as isize;
        cx.spawn(async move |this, cx| {
            let selected = action_dialog::show(owner as _);
            let _ = this.update(cx, |this, cx| {
                this.choosing = false;
                match selected {
                    Ok(Some(entries)) => {
                        let previous = this.store.entries().len();
                        let result = this.store.add_actions(entries);
                        this.finish_add(previous, result, cx);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(error = %error, "action editor failed");
                        this.status = Some((format!("{error:#}"), true))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let previous = self.store.entries().len();
        let result = self.store.add(paths);
        self.finish_add(previous, result, cx);
    }

    fn finish_add(&mut self, previous: usize, result: Result<AddReport>, cx: &mut Context<Self>) {
        self.status = Some(match result {
            Ok(report) => {
                Self::load_entries(&self.store.entries()[previous..], cx);
                if report.added > 0 {
                    self.page = Page::Common;
                }
                (
                    format_report(&report),
                    report.added == 0 && (report.unavailable > 0 || report.unsupported > 0),
                )
            }
            Err(error) => (format!("保存失败：{error:#}"), true),
        });
        cx.notify();
    }

    fn load_entries(entries: &[Entry], cx: &mut Context<Self>) {
        let paths: Vec<_> = entries
            .iter()
            .filter_map(Entry::path_for_icon)
            .map(Path::to_owned)
            .collect();
        if paths.is_empty() {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { shell::load_entry_details(paths) });
        cx.spawn(async move |this, cx| {
            let details = task.await;
            let _ = this.update(cx, |this, cx| {
                for detail in details {
                    if this
                        .store
                        .entries()
                        .iter()
                        .any(|entry| entry.path_for_icon() == Some(&detail.path))
                    {
                        if let Some(icon) = detail.icon {
                            this.icons.insert(detail.path.clone(), icon);
                        }
                        if let Some(target) = detail.target {
                            this.targets.insert(detail.path, target);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_running(&mut self, cx: &mut Context<Self>) {
        let windows = running::list();
        if self.windows == windows {
            return;
        }
        tracing::debug!(
            windows = windows.len(),
            identified = windows
                .iter()
                .filter(|window| window.executable.is_some())
                .count(),
            "running window list changed"
        );
        self.windows = windows;
        self.running_icons.retain(|path, _| {
            self.windows
                .iter()
                .any(|window| window.executable.as_ref() == Some(path))
        });
        let mut paths = Vec::new();
        for path in self
            .windows
            .iter()
            .filter_map(|window| window.executable.as_ref())
        {
            if let std::collections::hash_map::Entry::Vacant(icon) =
                self.running_icons.entry(path.clone())
            {
                icon.insert(None);
                paths.push(path.clone());
            }
        }
        if !paths.is_empty() {
            let icons = cx
                .background_executor()
                .spawn(async move { shell::load_entry_details(paths) });
            cx.spawn(async move |this, cx| {
                let icons = icons.await;
                let _ = this.update(cx, |this, cx| {
                    for detail in icons {
                        if let Some(slot) = this.running_icons.get_mut(&detail.path) {
                            *slot = detail.icon;
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn open_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal() {
            return;
        }
        let Some(entry) = self.store.entries().get(index).cloned() else {
            return;
        };
        if let EntryTarget::Action {
            action: Action::System { operation },
        } = &entry.target
        {
            if self.open_system_page(*operation, cx) {
                return;
            }
            if operation.runs_in_background() {
                self.execute_system_in_background(*operation, window, cx);
                return;
            }
        }
        self.choosing = true;
        let owner = desktop::hwnd(window) as isize;
        let source = self.source.clone();
        let folder = self.last_explorer_folder.clone();
        let elevated = self.elevated;
        let mut history = std::mem::take(&mut self.window_history);
        cx.spawn(async move |this, cx| {
            let result = actions::execute(
                entry.target,
                owner as _,
                source.as_ref(),
                folder.as_deref(),
                elevated,
                &mut history,
            );
            if matches!(result, Ok(Outcome::Dismiss)) {
                desktop::hide_popup(owner as _, "entry launched or activated");
            }
            let _ = this.update(cx, |this, cx| {
                this.choosing = false;
                this.window_history = history;
                match result {
                    Ok(Outcome::Dismiss | Outcome::Stay) => {
                        this.status = None;
                        this.mouse_mode = false;
                    }
                    Ok(Outcome::Copied) => this.status = Some(("已复制到剪贴板".into(), false)),
                    Err(error) => this.report_action_error(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_system_page(&mut self, operation: SystemAction, cx: &mut Context<Self>) -> bool {
        match operation {
            SystemAction::LauncherSettings => {
                self.previous_tab = self.page;
                self.page = Page::Settings;
            }
            SystemAction::RunningWindows => {
                self.page = Page::Running;
                self.refresh_running(cx);
            }
            SystemAction::Launcher => self.page = Page::Common,
            SystemAction::MouseMode => {
                self.mouse_mode = true;
                self.status = Some(("用方向键移动鼠标 · Shift 加速 · Esc 退出".into(), false));
                cx.notify();
                return true;
            }
            _ => return false,
        }
        self.status = None;
        self.managing = false;
        cx.notify();
        true
    }

    fn execute_system_in_background(
        &mut self,
        operation: SystemAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.choosing = true;
        self.status = Some((format!("正在执行{}…", operation.label()), false));
        cx.notify();
        let source = self.source.clone();
        let elevated = self.elevated;
        let owner = desktop::hwnd(window) as isize;
        let task = cx
            .background_executor()
            .spawn(async move { operation.execute(owner as _, source.as_ref(), None, elevated) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.choosing = false;
                this.finish_open(result, window, cx);
            });
        })
        .detach();
    }

    fn report_action_error(&mut self, error: anyhow::Error) {
        tracing::warn!(error = %format_args!("{error:#}"), "could not complete a launcher action");
        self.status = Some((format!("{error:#}"), true));
    }

    fn finish_open(&mut self, result: Result<()>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                self.status = None;
                self.mouse_mode = false;
                desktop::hide_popup(desktop::hwnd(window), "entry launched or activated");
            }
            Err(error) => self.report_action_error(error),
        }
        cx.notify();
    }

    fn toggle_logon(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.restarting {
            return;
        }
        let enabled = !self.starts_at_logon;
        match startup::set_starts_at_logon(enabled) {
            Ok(()) => {
                tracing::info!(enabled, "Windows startup registration changed");
                self.starts_at_logon = enabled;
                self.status = None;
            }
            Err(error) => {
                tracing::error!(enabled, error = %format_args!("{error:#}"), "failed to change Windows startup registration");
                self.status = Some((format!("{error:#}"), true));
            }
        }
        cx.notify();
    }

    fn toggle_admin(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal() || matches!(self.updates, UpdateState::Installing) {
            return;
        }
        self.restarting = true;
        self.status = Some(("正在重启…".into(), false));
        cx.notify();
        let as_admin = !self.store.run_as_admin();
        let elevated = self.elevated;
        let owner = desktop::hwnd(window) as isize;
        cx.spawn(async move |this, cx| {
            let result = startup::restart(owner as _, elevated, as_admin);
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => cx.quit(),
                Err(error) => {
                    tracing::warn!(as_admin, error = %format_args!("{error:#}"), "launcher restart failed");
                    this.restarting = false;
                    this.status = Some((format!("{error:#}"), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_reopen_at_cursor(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let enabled = !self.store.reopen_at_cursor();
        self.status = self
            .store
            .set_reopen_at_cursor(enabled)
            .err()
            .map(|error| (format!("{error:#}"), true));
        cx.notify();
    }

    fn set_popup_placement(&mut self, placement: PopupPlacement, cx: &mut Context<Self>) {
        self.status = self
            .store
            .set_popup_placement(placement)
            .err()
            .map(|error| (format!("{error:#}"), true));
        cx.notify();
    }

    fn finish_offset_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((axis, draft)) = self.offset_draft.take() else {
            return;
        };
        if !draft.is_empty() {
            match draft.parse() {
                Ok(offset) => {
                    let mut placement = self.store.popup_placement();
                    match axis {
                        OffsetAxis::X => placement.horizontal_offset = offset,
                        OffsetAxis::Y => placement.vertical_offset = offset,
                    }
                    self.set_popup_placement(placement, cx);
                }
                Err(_) => self.status = Some(("请输入有效的整数偏移".into(), true)),
            }
        }
        self.focus.focus(window);
        cx.notify();
    }

    fn offset_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, draft)) = self.offset_draft.as_mut() else {
            return;
        };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "enter" => self.finish_offset_edit(window, cx),
            "escape" => {
                self.offset_draft = None;
                self.focus.focus(window);
            }
            "backspace" => {
                draft.pop();
            }
            "delete" => draft.clear(),
            "a" if keystroke.modifiers.control => draft.clear(),
            "v" if keystroke.modifiers.control => {
                if let Some(offset) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .and_then(|text| text.trim().parse::<i32>().ok())
                {
                    *draft = offset.to_string();
                }
            }
            _ if !keystroke.modifiers.control && !keystroke.modifiers.alt => {
                let text = keystroke.key_char.as_deref().unwrap_or(&keystroke.key);
                match text.as_bytes() {
                    [b'0'..=b'9'] if draft.len() < 11 => draft.push_str(text),
                    [b'+' | b'-'] if draft.is_empty() => draft.push_str(text),
                    _ => return,
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn common_grid(&self, cx: &Context<Self>) -> Div {
        let add = app_tile("add", "添加项目".into(), None, "\u{E710}", false)
            .border_color(rgb(ACCENT_LINE))
            .bg(rgb(ACCENT_SURFACE))
            .on_click(cx.listener(Self::choose));
        let apps = self
            .store
            .entries()
            .iter()
            .enumerate()
            .map(|(index, entry)| self.entry_tile(index, entry, cx));
        grid("common-grid", std::iter::once(add).chain(apps).collect())
    }

    fn entry_tile(&self, index: usize, entry: &Entry, cx: &Context<Self>) -> gpui::Stateful<Div> {
        let path = entry.path_for_icon();
        let executable = path.and_then(|path| self.targets.get(path).map(PathBuf::as_path));
        let (icon, running) = match &entry.target {
            EntryTarget::Legacy { .. } => (
                "\u{ECAA}",
                executable
                    .is_some_and(|target| self.windows.iter().any(|window| window.matches(target))),
            ),
            EntryTarget::Action { action } => {
                let running = match action {
                    Action::Launch {
                        program,
                        matcher,
                        mode,
                        ..
                    } if *mode != LaunchMode::AlwaysLaunch => self.windows.iter().any(|window| {
                        matcher.as_ref().map_or_else(
                            || program.matches(window, executable),
                            |matcher| matcher.matches(window),
                        )
                    }),
                    _ => false,
                };
                (action.icon(), running)
            }
        };
        let tile = app_tile(
            ("app", index),
            entry.name.clone().into(),
            path.and_then(|path| self.icons.get(path)).cloned(),
            icon,
            running,
        );
        if self.managing {
            let path = path.map(Path::to_owned);
            tile.child(
                square_button(("remove", index), "\u{E74D}", DANGER)
                    .absolute()
                    .right(px(3.0))
                    .top(px(3.0))
                    .size(px(22.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.status = Some(match this.store.remove(index) {
                            Ok(()) => {
                                if let Some(path) = &path
                                    && !this
                                        .store
                                        .entries()
                                        .iter()
                                        .any(|entry| entry.path_for_icon() == Some(path))
                                {
                                    this.icons.remove(path);
                                    this.targets.remove(path);
                                }
                                this.managing = !this.store.entries().is_empty();
                                ("已移除启动项".into(), false)
                            }
                            Err(error) => (format!("移除失败：{error:#}"), true),
                        });
                        cx.notify();
                    })),
            )
        } else {
            tile.on_click(cx.listener(move |this, _, window, cx| {
                this.open_entry(index, window, cx);
            }))
        }
    }

    fn running_grid(&self, cx: &Context<Self>) -> Div {
        if self.windows.is_empty() {
            return div()
                .px_1()
                .py_3()
                .text_color(rgb(MUTED))
                .child("没有正在运行的窗口");
        }
        grid(
            "running-grid",
            self.windows
                .iter()
                .enumerate()
                .map(|(index, running)| {
                    let icon = running
                        .executable
                        .as_ref()
                        .and_then(|path| self.running_icons.get(path))
                        .cloned()
                        .flatten();
                    let tile = app_tile(
                        ("window", index),
                        running.title.clone().into(),
                        icon,
                        "\u{E737}",
                        false,
                    );
                    let running = running.clone();
                    tile.on_click(cx.listener(move |this, _, window, cx| {
                        let result = running.activate();
                        this.refresh_running(cx);
                        this.finish_open(result, window, cx);
                    }))
                })
                .collect(),
        )
    }

    fn tab_bar(&self, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .pb_3()
            .child(
                tab("common", "常用", self.page == Page::Common).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.page = Page::Common;
                        cx.notify();
                    },
                )),
            )
            .child(
                tab("running", "运行中", self.page == Page::Running).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.page = Page::Running;
                        this.managing = false;
                        this.refresh_running(cx);
                        cx.notify();
                    },
                )),
            )
            .child(div().flex_1())
            .when(
                self.page == Page::Common && !self.store.entries().is_empty(),
                |bar| {
                    bar.child(
                        tab(
                            "manage",
                            if self.managing { "完成" } else { "管理" },
                            self.managing,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.managing = !this.managing;
                            this.status = None;
                            cx.notify();
                        })),
                    )
                },
            )
    }

    fn select_anchor(&mut self, index: usize, cx: &mut Context<Self>) {
        self.anchor_menu = None;
        self.set_popup_placement(
            PopupPlacement {
                anchor: ANCHORS[index].0,
                ..self.store.popup_placement()
            },
            cx,
        );
    }

    fn anchor_dropdown(&self, cx: &Context<Self>) -> Div {
        let anchor = self.store.popup_placement().anchor;
        let selected = ANCHORS
            .iter()
            .position(|(choice, _)| *choice == anchor)
            .unwrap_or(0);
        let open = self.anchor_menu.is_some();
        let menu = self.anchor_menu.map(|highlighted| {
            deferred(
                anchored()
                    .offset(point(px(0.0), px(30.0)))
                    .snap_to_window_with_margin(px(6.0))
                    .child(
                        div()
                            .id("anchor-options")
                            .occlude()
                            .flex()
                            .flex_col()
                            .w(px(164.0))
                            .max_h(px(250.0))
                            .overflow_y_scroll()
                            .p_1()
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(rgb(LINE))
                            .bg(rgb(PANEL))
                            .shadow_md()
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.anchor_menu = None;
                                cx.notify();
                            }))
                            .children(ANCHORS.iter().enumerate().map(|(index, (_, label))| {
                                div()
                                    .id(*label)
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .h(px(24.0))
                                    .px_2()
                                    .rounded(px(4.0))
                                    .text_color(rgb(if index == selected {
                                        ACCENT_TEXT
                                    } else {
                                        TEXT
                                    }))
                                    .when(index == highlighted, |item| item.bg(rgb(ACCENT_SURFACE)))
                                    .cursor_pointer()
                                    .hover(|item| item.bg(rgb(HOVER)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_anchor(index, cx)
                                    }))
                                    .child(*label)
                            })),
                    ),
            )
        });
        div()
            .flex()
            .flex_col()
            .w(px(164.0))
            .child(
                div()
                    .id("anchor-select")
                    .track_focus(&self.anchor_focus)
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.0))
                    .px_2()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(if open { ACCENT_LINE } else { LINE }))
                    .cursor_pointer()
                    .hover(|button| button.bg(rgb(HOVER)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.anchor_focus.focus(window);
                            this.anchor_menu = (!open).then_some(selected);
                            cx.notify();
                        }),
                    )
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" if this.anchor_menu.is_some() => this.anchor_menu = None,
                            "enter" | "space" => match this.anchor_menu {
                                Some(index) => this.select_anchor(index, cx),
                                None => this.anchor_menu = Some(selected),
                            },
                            "up" => {
                                let index = this.anchor_menu.unwrap_or(selected);
                                this.anchor_menu = Some(index.saturating_sub(1));
                            }
                            "down" => {
                                let index = this.anchor_menu.unwrap_or(selected);
                                this.anchor_menu = Some((index + 1).min(ANCHORS.len() - 1));
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(ANCHORS[selected].1)
                    .child(glyph("\u{E70D}", 10.0, MUTED)),
            )
            .children(menu)
    }

    fn offset_field(&self, axis: OffsetAxis, cx: &Context<Self>) -> Div {
        let placement = self.store.popup_placement();
        let (id, label, value) = match axis {
            OffsetAxis::X => ("offset-x", "X 偏移", placement.horizontal_offset),
            OffsetAxis::Y => ("offset-y", "Y 偏移", placement.vertical_offset),
        };
        let draft = self
            .offset_draft
            .as_ref()
            .filter(|(current, _)| *current == axis);
        let text = match draft {
            Some((_, draft)) if draft.is_empty() => "输入偏移".into(),
            Some((_, draft)) => draft.clone(),
            None => value.to_string(),
        };
        div().flex().flex_col().gap_1().child(label).child(
            div()
                .id(id)
                .track_focus(&self.offset_focus[axis as usize])
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .w(px(132.0))
                .px_2()
                .py_1()
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(if draft.is_some() { ACCENT_LINE } else { LINE }))
                .cursor_text()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.offset_draft
                        .get_or_insert_with(|| (axis, String::new()));
                    this.offset_focus[axis as usize].focus(window);
                    cx.notify();
                }))
                .when(draft.is_some(), |field| {
                    field.on_mouse_down_out(cx.listener(
                        |this, event: &MouseDownEvent, window, cx| {
                            if event.button == MouseButton::Left {
                                this.finish_offset_edit(window, cx);
                            }
                        },
                    ))
                })
                .on_key_down(cx.listener(Self::offset_key_down))
                .child(text)
                .child(div().text_size(px(11.0)).text_color(rgb(MUTED)).child("px")),
        )
    }

    fn popup_position_settings(&self, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_4()
            .py_3()
            .rounded(px(9.0))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("窗口显示位置"),
                    )
                    .child(self.anchor_dropdown(cx)),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(self.offset_field(OffsetAxis::X, cx))
                    .child(self.offset_field(OffsetAxis::Y, cx)),
            )
            .child(div().text_size(px(11.0)).text_color(rgb(MUTED)).child(
                if self.offset_draft.is_some() {
                    "回车保存，Esc 取消"
                } else {
                    "靠近屏幕边缘时，面板会向内调整。X 正值向右，Y 正值向下"
                },
            ))
    }

    fn settings(&self, cx: &Context<Self>) -> Div {
        let admin_note = if self.elevated {
            "当前使用管理员权限，切换后自动重启"
        } else if self.store.run_as_admin() {
            "当前使用普通权限，切换后自动重启"
        } else {
            "切换后自动重启，开启时可能需要 Windows 授权"
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .pb_1()
                    .child(
                        square_button("settings-back", "\u{E72B}", MUTED).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.page = this.previous_tab;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("设置"),
                    ),
            )
            .child(
                div()
                    .id("settings-content")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .overflow_y_scroll()
                    .child(self.popup_position_settings(cx))
                    .child(
                        switch_row(
                            "reopen-at-cursor",
                            "中键重新打开",
                            "面板已显示时按中键会重新定位，关闭后则会隐藏",
                            self.store.reopen_at_cursor(),
                        )
                        .on_click(cx.listener(Self::toggle_reopen_at_cursor)),
                    )
                    .child(
                        switch_row(
                            "logon",
                            "开机启动",
                            "登录 Windows 后在后台启动秋启",
                            self.starts_at_logon,
                        )
                        .on_click(cx.listener(Self::toggle_logon)),
                    )
                    .child(
                        switch_row(
                            "admin",
                            "以管理员身份启动",
                            admin_note,
                            self.store.run_as_admin(),
                        )
                        .on_click(cx.listener(Self::toggle_admin)),
                    ),
            )
    }
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let update_label = match self.updates {
            UpdateState::Idle => "检查更新",
            UpdateState::Checking => "正在检查…",
            UpdateState::Ready(_) => "重启更新",
            UpdateState::Installing => "正在更新…",
        };
        let update_button = tab(
            "update",
            update_label,
            matches!(self.updates, UpdateState::Ready(_)),
        )
        .when(
            matches!(self.updates, UpdateState::Idle | UpdateState::Ready(_)),
            |button| button.on_click(cx.listener(Self::update_clicked)),
        );

        div()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(rgb(SURFACE))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .font_family("Microsoft YaHei UI")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.mouse_mode {
                    let step = if event.keystroke.modifiers.shift {
                        72
                    } else {
                        24
                    };
                    let movement = match event.keystroke.key.as_str() {
                        "left" => Some((-step, 0)),
                        "right" => Some((step, 0)),
                        "up" => Some((0, -step)),
                        "down" => Some((0, step)),
                        "escape" => {
                            this.mouse_mode = false;
                            this.status = None;
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        _ => None,
                    };
                    if let Some((x, y)) = movement {
                        if let Err(error) = system_actions::move_cursor(x, y) {
                            this.status = Some((format!("{error:#}"), true));
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                }
                if event.keystroke.key == "escape" && !this.modal() {
                    if this.anchor_menu.take().is_some() {
                        cx.notify();
                    } else if this.page == Page::Settings {
                        this.page = this.previous_tab;
                        cx.notify();
                    } else if this.managing {
                        this.managing = false;
                        cx.notify();
                    } else {
                        desktop::hide_popup(desktop::hwnd(window), "Escape key");
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .h(px(43.0))
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                desktop::move_popup(desktop::hwnd(window));
                            })
                            .flex()
                            .flex_1()
                            .h_full()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .text_color(rgb(MUTED))
                            .child(
                                img(self.logo.clone())
                                    .object_fit(ObjectFit::Contain)
                                    .size(px(21.0)),
                            )
                            .child("秋启"),
                    )
                    .child(
                        tab("settings", "设置", self.page == Page::Settings).on_click(cx.listener(
                            |this, _, _, cx| {
                                if this.page != Page::Settings {
                                    this.previous_tab = this.page;
                                    this.page = Page::Settings;
                                    this.managing = false;
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        square_button("hide", "\u{E711}", MUTED).on_click(cx.listener(
                            |this, _, window, cx| {
                                this.anchor_menu = None;
                                this.mouse_mode = false;
                                this.finish_offset_edit(window, cx);
                                desktop::hide_popup(desktop::hwnd(window), "hide button");
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .py_3()
                    .map(|body| match self.page {
                        Page::Common => body.child(self.tab_bar(cx)).child(self.common_grid(cx)),
                        Page::Running => body.child(self.tab_bar(cx)).child(self.running_grid(cx)),
                        Page::Settings => body.child(self.settings(cx)),
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .flex_none()
                    .h(px(40.0))
                    .px_4()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .text_size(px(11.0))
                    .text_color(rgb(MUTED))
                    .child(match &self.status {
                        Some((message, error)) => div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(if *error { DANGER } else { ACCENT_TEXT }))
                            .child(message.clone()),
                        None => hint(
                            "鼠标中键",
                            if self.store.reopen_at_cursor() {
                                "重新打开"
                            } else {
                                "隐藏"
                            },
                        ),
                    })
                    .child(update_button),
            )
    }
}

fn grid(id: &'static str, tiles: Vec<gpui::Stateful<Div>>) -> Div {
    let mut rows = Vec::new();
    let mut tiles = tiles.into_iter();
    while tiles.len() > 0 {
        let mut row = div().flex().flex_none().gap_2();
        for _ in 0..GRID_COLUMNS {
            row = row.child(div().flex_1().min_w_0().children(tiles.next()));
        }
        rows.push(row);
    }
    div().flex().flex_col().flex_1().min_h_0().child(
        div()
            .id(id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .overflow_y_scroll()
            .children(rows),
    )
}

fn app_tile(
    id: impl Into<gpui::ElementId>,
    name: SharedString,
    image: Option<Arc<RenderImage>>,
    symbol: &'static str,
    running: bool,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .h(px(82.0))
        .items_center()
        .justify_center()
        .gap_2()
        .px_2()
        .rounded(px(9.0))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
        .cursor_pointer()
        .hover(|tile| tile.bg(rgb(HOVER)).border_color(rgb(ACCENT_LINE)))
        .active(|tile| tile.bg(rgb(ACCENT_SURFACE)))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(34.0))
                .rounded(px(8.0))
                .bg(rgb(ACCENT_SURFACE))
                .map(|icon| match image {
                    Some(image) => {
                        icon.child(img(image).object_fit(ObjectFit::Contain).size(px(28.0)))
                    }
                    None => icon.child(glyph(symbol, 17.0, ACCENT_TEXT)),
                }),
        )
        .child(div().w_full().truncate().text_center().child(name))
        .when(running, |tile| {
            tile.child(
                div()
                    .absolute()
                    .top(px(7.0))
                    .left(px(7.0))
                    .size(px(7.0))
                    .rounded_full()
                    .bg(rgb(RUNNING)),
            )
        })
}

fn tab(id: &'static str, label: &'static str, selected: bool) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py_1()
        .rounded(px(6.0))
        .text_color(rgb(if selected { ACCENT_TEXT } else { MUTED }))
        .when(selected, |tab| {
            tab.bg(rgb(ACCENT_SURFACE))
                .font_weight(FontWeight::SEMIBOLD)
        })
        .cursor_pointer()
        .hover(|tab| tab.bg(rgb(HOVER)))
        .child(label)
}

fn switch_row(
    id: &'static str,
    title: &'static str,
    detail: &'static str,
    enabled: bool,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap_4()
        .px_4()
        .py_3()
        .rounded(px(9.0))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(PANEL))
        .cursor_pointer()
        .hover(|row| row.bg(rgb(HOVER)))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(MUTED))
                        .child(detail),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .text_size(px(11.0))
                .text_color(rgb(MUTED))
                .child(if enabled { "开" } else { "关" })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .when(enabled, |track| track.justify_end())
                        .w(px(35.0))
                        .h(px(20.0))
                        .px(px(3.0))
                        .rounded_full()
                        .bg(rgb(if enabled { ACCENT_TEXT } else { LINE }))
                        .child(div().size(px(14.0)).rounded_full().bg(rgb(PANEL))),
                ),
        )
}

fn glyph(text: &'static str, size: f32, color: u32) -> Div {
    div()
        .flex_none()
        .font_family("Segoe MDL2 Assets")
        .text_size(px(size))
        .line_height(px(size))
        .text_color(rgb(color))
        .child(text)
}

fn square_button(
    id: impl Into<gpui::ElementId>,
    symbol: &'static str,
    color: u32,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(30.0))
        .rounded(px(7.0))
        .cursor_pointer()
        .hover(|button| button.bg(rgb(HOVER)))
        .child(glyph(symbol, 13.0, color))
}

fn hint(key: &'static str, label: &'static str) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.0))
        .child(
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(LINE))
                .text_color(rgb(TEXT))
                .child(key),
        )
        .child(label)
}

fn format_report(report: &AddReport) -> String {
    let mut parts = Vec::new();
    if report.added > 0 {
        parts.push(format!("已添加 {} 项", report.added));
    }
    if report.duplicates > 0 {
        parts.push(format!("{} 项已存在", report.duplicates));
    }
    if report.unsupported > 0 {
        parts.push(format!("{} 项格式不支持", report.unsupported));
    }
    if report.unavailable > 0 {
        parts.push(format!("{} 项无法访问", report.unavailable));
    }
    parts.join(" · ")
}
