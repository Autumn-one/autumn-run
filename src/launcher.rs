use std::{collections::HashMap, path::PathBuf, sync::Arc};

use anyhow::Result;
use gpui::{
    App, Bounds, ClickEvent, Context, Div, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    ObjectFit, Render, RenderImage, SharedString, Window, WindowBounds, WindowKind, WindowOptions,
    div, img, prelude::*, px, rgb, size,
};

use crate::{
    desktop::{self, Desktop, Event, HEIGHT, WIDTH},
    shell,
    store::{self, AddReport, Entry, Store},
};

const SURFACE: u32 = 0x191B21;
const PANEL: u32 = 0x20232B;
const HOVER: u32 = 0x2C3039;
const LINE: u32 = 0x343842;
const TEXT: u32 = 0xF7F3EB;
const MUTED: u32 = 0xAEB1BA;
const ACCENT: u32 = 0xF7BE75;
const ACCENT_HOVER: u32 = 0xFFD397;
const DANGER: u32 = 0xFFABA2;

pub fn start(store: Store, cx: &mut App) -> Result<()> {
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
            cx.new(|cx| Launcher::new(store, cx))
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
    focus: FocusHandle,
    icons: HashMap<PathBuf, Arc<RenderImage>>,
    managing: bool,
    choosing: bool,
    dragging: bool,
    status: Option<(String, bool)>,
}

impl Launcher {
    fn new(store: Store, cx: &mut Context<Self>) -> Self {
        Self::request_icons(store.entries(), cx);
        Self {
            store,
            focus: cx.focus_handle(),
            icons: HashMap::new(),
            managing: false,
            choosing: false,
            dragging: false,
            status: None,
        }
    }

    fn show(&self, window: &mut Window) {
        desktop::show_popup(desktop::hwnd(window));
        self.focus.focus(window);
    }

    fn choose(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing {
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
            .bg(rgb(0x313039))
            .map(|icon| match image {
                Some(image) => icon.child(img(image).object_fit(ObjectFit::Contain).size(px(28.0))),
                None => icon.child(glyph("\u{ECAA}", 19.0, ACCENT)),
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
                    .hover(|tile| tile.bg(rgb(HOVER)).border_color(rgb(0x6F604F)))
                    .active(|tile| tile.bg(rgb(0x3D352E)))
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
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(41.0))
                    .rounded(px(12.0))
                    .bg(rgb(ACCENT))
                    .child(glyph("\u{E945}", 23.0, 0x26201B)),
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
                    .text_color(rgb(0x26201B))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(|button| button.bg(rgb(ACCENT_HOVER)))
                    .active(|button| button.bg(rgb(0xDEA363)))
                    .child(glyph("\u{E710}", 13.0, 0x26201B))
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
                        .text_color(rgb(if self.managing { ACCENT } else { MUTED }))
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
                            .text_color(rgb(if *error { DANGER } else { ACCENT }))
                            .child(message.clone()),
                        None => hint("鼠标中键", "唤出"),
                    })
                    .child(hint(
                        "Esc",
                        if self.managing {
                            "结束管理"
                        } else {
                            "隐藏"
                        },
                    )),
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
        .border_color(rgb(if dragging { ACCENT } else { 0x4C4C54 }))
        .bg(rgb(if dragging { 0x332B25 } else { PANEL }))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(60.0))
                .rounded(px(16.0))
                .bg(rgb(0x39302A))
                .border_1()
                .border_color(rgb(0x594636))
                .child(glyph("\u{E896}", 28.0, ACCENT)),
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
