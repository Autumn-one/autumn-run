use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, ClickEvent, Context, Div, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    ObjectFit, Render, RenderImage, SharedString, Window, WindowBounds, WindowKind, WindowOptions,
    div, img, prelude::*, px, rgb, size,
};

use crate::{
    desktop::{self, Desktop, Event, HEIGHT, WIDTH},
    shell,
    store::{self, AddReport, Entry, Store},
    update::{self, PreparedUpdate},
};

const SURFACE: u32 = 0xFCFAF6;
const PANEL: u32 = 0xFFFFFF;
const HOVER: u32 = 0xF6EFE5;
const LINE: u32 = 0xDED6C9;
const TEXT: u32 = 0x27231F;
const MUTED: u32 = 0x655C52;
const ACCENT: u32 = 0xF4BD7B;
const ACCENT_HOVER: u32 = 0xF9CD95;
const ACCENT_PRESSED: u32 = 0xE9A759;
const ACCENT_TEXT: u32 = 0x874311;
const ACCENT_SURFACE: u32 = 0xFAEBDC;
const ACCENT_LINE: u32 = 0xBC8359;
const DROP_LINE: u32 = 0xAA9782;
const DANGER: u32 = 0xA33430;

pub fn start(store: Store, cx: &mut App) -> Result<()> {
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
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            show: false,
            focus: false,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("秋启");
            window.on_window_should_close(cx, |window, _| {
                desktop::hide_popup(desktop::hwnd(window));
                false
            });
            cx.new(|cx| Launcher::new(store, logo, cx))
        },
    )?;

    handle.update(cx, |launcher, window, _| {
        let hwnd = desktop::hwnd(window);
        desktop::configure_popup(hwnd);
        shell::install_drop_target(hwnd, events)?;
        launcher.show(window);
        Ok::<_, anyhow::Error>(())
    })??;

    cx.spawn(async move |cx| {
        let _desktop = desktop;
        while let Ok(event) = receiver.recv_async().await {
            if matches!(event, Event::Quit) {
                let _ = cx.update(|cx| cx.quit());
                break;
            }
            if handle
                .update(cx, |launcher, window, cx| {
                    match event {
                        Event::Show if !launcher.choosing => launcher.show(window),
                        Event::Dragging(active) => launcher.dragging = active,
                        Event::Dropped(paths) => launcher.add(paths, cx),
                        _ => {}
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
    Ok(())
}

struct Launcher {
    store: Store,
    logo: Arc<RenderImage>,
    focus: FocusHandle,
    icons: HashMap<PathBuf, Arc<RenderImage>>,
    managing: bool,
    choosing: bool,
    dragging: bool,
    status: Option<(String, bool)>,
    updates: UpdateState,
}

enum UpdateState {
    Idle,
    Checking,
    Ready(PreparedUpdate),
    Installing,
}

impl Launcher {
    fn new(store: Store, logo: Arc<RenderImage>, cx: &mut Context<Self>) -> Self {
        Self::request_icons(store.entries(), cx);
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
            icons: HashMap::new(),
            managing: false,
            choosing: false,
            dragging: false,
            status: None,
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
                    Err(error) if manual => {
                        this.status = Some((format!("检查更新失败：{error}"), true))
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
        if !matches!(self.updates, UpdateState::Ready(_)) || self.choosing {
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
                    this.updates = UpdateState::Ready(prepared);
                    this.status = Some((format!("更新失败：{error:#}"), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show(&self, window: &mut Window) {
        desktop::show_popup(desktop::hwnd(window));
        self.focus.focus(window);
    }

    fn choose(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing || matches!(self.updates, UpdateState::Installing) {
            return;
        }
        self.choosing = true;
        let owner = desktop::hwnd(window) as isize;
        cx.spawn(async move |this, cx| {
            let selected = shell::choose_files(owner);
            let _ = this.update(cx, |this, cx| {
                this.choosing = false;
                match selected {
                    Ok(paths) if !paths.is_empty() => this.add(paths, cx),
                    Ok(_) => {}
                    Err(error) => {
                        this.status = Some((format!("无法打开文件选择器：{error}"), true))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let previous = self.store.entries().len();
        self.status = Some(match self.store.add(paths) {
            Ok(report) => {
                Self::request_icons(&self.store.entries()[previous..], cx);
                (
                    format_report(&report),
                    report.added == 0 && (report.unavailable > 0 || report.unsupported > 0),
                )
            }
            Err(error) => (format!("保存失败：{error:#}"), true),
        });
        cx.notify();
    }

    fn request_icons(entries: &[Entry], cx: &mut Context<Self>) {
        if entries.is_empty() {
            return;
        }
        let paths = entries.iter().map(|entry| entry.path.clone()).collect();
        let task = cx
            .background_executor()
            .spawn(async move { shell::load_icons(paths) });
        cx.spawn(async move |this, cx| {
            let icons = task.await;
            let _ = this.update(cx, |this, cx| {
                for (path, image) in icons {
                    if this.store.entries().iter().any(|entry| entry.path == path) {
                        this.icons.insert(path, image);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn entry_tile(&self, index: usize, entry: &Entry, cx: &Context<Self>) -> gpui::Stateful<Div> {
        let path = entry.path.clone();
        let name = SharedString::from(entry.name.clone());
        let caption = match store::extension(&entry.path).as_str() {
            "LNK" => "快捷方式".into(),
            "URL" => "网页快捷方式".into(),
            extension => extension.to_owned(),
        };
        let image = self.icons.get(&entry.path).cloned();
        let icon = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(40.0))
            .rounded(px(10.0))
            .bg(rgb(ACCENT_SURFACE))
            .map(|icon| match image {
                Some(image) => icon.child(img(image).object_fit(ObjectFit::Contain).size(px(28.0))),
                None => icon.child(glyph("\u{ECAA}", 19.0, ACCENT_TEXT)),
            });

        div()
            .id(("app", index))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(11.0))
            .h(px(65.0))
            .px_3()
            .rounded(px(11.0))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .child(icon)
            .child(div().flex_1().min_w_0().child(entry_text(name, caption)))
            .when(self.managing, |tile| {
                tile.child(
                    square_button(("remove", index), "\u{E74D}", DANGER).on_click(cx.listener({
                        let path = path.clone();
                        move |this, _, _, cx| {
                            this.status = Some(match this.store.remove(&path) {
                                Ok(()) => {
                                    this.icons.remove(&path);
                                    this.managing = !this.store.entries().is_empty();
                                    ("已移除启动项".into(), false)
                                }
                                Err(error) => (format!("移除失败：{error:#}"), true),
                            });
                            cx.notify();
                        }
                    })),
                )
            })
            .when(!self.managing, |tile| {
                tile.cursor_pointer()
                    .hover(|tile| tile.bg(rgb(HOVER)).border_color(rgb(ACCENT_LINE)))
                    .active(|tile| tile.bg(rgb(ACCENT_SURFACE)))
                    .child(glyph("\u{E8A7}", 13.0, MUTED))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let hwnd = desktop::hwnd(window);
                        match desktop::launch(hwnd, &path) {
                            Ok(()) => {
                                this.status = None;
                                desktop::hide_popup(hwnd);
                            }
                            Err(error) => {
                                this.status = Some((format!("启动失败：{error:#}"), true))
                            }
                        }
                        cx.notify();
                    }))
            })
    }
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.store.entries();
        let update_ready = matches!(self.updates, UpdateState::Ready(_));
        let update_label = match self.updates {
            UpdateState::Idle => "检查更新",
            UpdateState::Checking => "正在检查…",
            UpdateState::Ready(_) => "重启更新",
            UpdateState::Installing => "正在更新…",
        };
        let update_button = div()
            .id("update")
            .flex_none()
            .px_2()
            .py_1()
            .rounded(px(6.0))
            .when(update_ready, |button| {
                button.bg(rgb(ACCENT_SURFACE)).text_color(rgb(ACCENT_TEXT))
            })
            .when(
                matches!(self.updates, UpdateState::Idle | UpdateState::Ready(_)),
                |button| {
                    button
                        .cursor_pointer()
                        .hover(|button| button.bg(rgb(HOVER)))
                        .on_click(cx.listener(Self::update_clicked))
                },
            )
            .child(update_label);
        let header = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .flex_none()
            .h(px(76.0))
            .px_5()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                img(self.logo.clone())
                    .flex_none()
                    .object_fit(ObjectFit::Contain)
                    .size(px(43.0)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(21.0))
                            .font_weight(FontWeight::BOLD)
                            .line_height(px(26.0))
                            .child("秋启"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child("快速启动"),
                    ),
            )
            .child(
                div()
                    .id("add")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(7.0))
                    .px_3()
                    .h(px(34.0))
                    .rounded(px(8.0))
                    .bg(rgb(ACCENT))
                    .text_color(rgb(TEXT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(|button| button.bg(rgb(ACCENT_HOVER)))
                    .active(|button| button.bg(rgb(ACCENT_PRESSED)))
                    .child(glyph("\u{E710}", 13.0, TEXT))
                    .child("添加软件")
                    .on_click(cx.listener(Self::choose)),
            )
            .child(
                square_button("hide", "\u{E711}", MUTED).on_click(|_, window, _| {
                    desktop::hide_popup(desktop::hwnd(window));
                }),
            );

        let section = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_none()
            .h(px(47.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.0))
                            .child("我的应用"),
                    )
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(12.0))
                            .child(entries.len().to_string()),
                    ),
            )
            .when(!entries.is_empty(), |section| {
                section.child(
                    div()
                        .id("manage")
                        .px_2()
                        .py_1()
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .text_color(rgb(if self.managing { ACCENT_TEXT } else { MUTED }))
                        .hover(|button| button.bg(rgb(HOVER)))
                        .child(if self.managing { "完成" } else { "管理" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.managing = !this.managing;
                            this.status = None;
                            cx.notify();
                        })),
                )
            });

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
                if event.keystroke.key == "escape" && !this.choosing {
                    if this.managing {
                        this.managing = false;
                        cx.notify();
                    } else {
                        desktop::hide_popup(desktop::hwnd(window));
                    }
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px_5()
                    .pb_4()
                    .child(section)
                    .map(|body| {
                        if self.dragging || entries.is_empty() {
                            body.child(drop_surface(self.dragging))
                        } else {
                            body.child(
                                div()
                                    .id("app-list")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .gap(px(8.0))
                                    .overflow_y_scroll()
                                    .children(entries.chunks(2).enumerate().map(|(row, items)| {
                                        div()
                                            .flex()
                                            .flex_none()
                                            .gap(px(8.0))
                                            .w_full()
                                            .children(items.iter().enumerate().map(
                                                |(column, entry)| {
                                                    self.entry_tile(row * 2 + column, entry, cx)
                                                },
                                            ))
                                            .when(items.len() == 1, |row| {
                                                row.child(div().flex_1().min_w_0())
                                            })
                                    })),
                            )
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .flex_none()
                    .h(px(49.0))
                    .px_5()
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
                        None => hint("鼠标中键", "唤出"),
                    })
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_3()
                            .child(update_button)
                            .child(hint(
                                "Esc",
                                if self.managing {
                                    "结束管理"
                                } else {
                                    "隐藏"
                                },
                            )),
                    ),
            )
    }
}

fn drop_surface(dragging: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .rounded(px(13.0))
        .border_1()
        .border_dashed()
        .border_color(rgb(if dragging { ACCENT_TEXT } else { DROP_LINE }))
        .bg(rgb(if dragging { ACCENT_SURFACE } else { PANEL }))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(60.0))
                .rounded(px(16.0))
                .bg(rgb(if dragging {
                    ACCENT_HOVER
                } else {
                    ACCENT_SURFACE
                }))
                .border_1()
                .border_color(rgb(ACCENT_LINE))
                .child(glyph("\u{E896}", 28.0, ACCENT_TEXT)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if dragging {
                            "松开鼠标添加"
                        } else {
                            "拖放程序或快捷方式"
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(MUTED))
                        .child("支持 .exe、.lnk、.url 等文件"),
                ),
        )
}

fn entry_text(name: SharedString, caption: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name),
        )
        .child(
            div()
                .truncate()
                .text_size(px(11.0))
                .text_color(rgb(MUTED))
                .child(caption),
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
