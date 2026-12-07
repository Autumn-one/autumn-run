use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use windows::{Win32::System::SystemServices::SS_CENTERIMAGE, core::w};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::InvalidateRect,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
};

mod style;

use crate::{
    actions::{
        self, Action, Browser, CopySource, LaunchMode, MatchKind, Program, Shortcut, WindowMatch,
    },
    desktop, running, shell,
    store::{self, Entry},
    system_actions::SystemAction,
    window_actions::WindowAction,
};

const TABS: [&str; 6] = [
    "激活或启动程序",
    "打开文件或网址",
    "发送快捷键",
    "系统功能",
    "窗口操作",
    "复制到剪贴板",
];
const WIDTH: i16 = 396;
const HEIGHT: i16 = 224;
const RAIL_WIDTH: i16 = 106;
const FOOTER_TOP: i16 = 190;
const LABEL_X: i16 = 120;
const FIELD_X: i16 = 177;
const FORM_END: i16 = WIDTH - 14;
const FIELD_WIDTH: i16 = FORM_END - FIELD_X;
const FIELD_HEIGHT: i16 = 17;
const MATCH_WIDTH: i16 = 104;
const MATCH_MENU_HEIGHT: i16 = 115;
const TAB_FIRST: i32 = 300;
const DWLP_USER: i32 = (size_of::<isize>() + size_of::<DLGPROC>()) as i32;
const NAME: i32 = 101;
const VALUE: i32 = 102;
const OPTION: i32 = 103;
const MATCH: i32 = 104;
const MATCH_VALUE: i32 = 105;
const ARGUMENTS: i32 = 106;
const DIRECTORY: i32 = 107;
const EXTRA: i32 = 108;
const CHECK: i32 = 109;
const HOTKEY: i32 = 110;
const BROWSE_FILE: i32 = 120;
const BROWSE_APPS: i32 = 121;
const BROWSE_RUNNING: i32 = 122;
const BROWSE_FOLDER: i32 = 123;
const BROWSE_BROWSER: i32 = 124;
const BROWSE_WORKDIR: i32 = 125;
const MESSAGE: i32 = 130;
const HELP_TEXT: i32 = 131;
const INPUT_LABEL: i32 = 132;
const PICK_LIST: i32 = 201;
const PICK_SEARCH: i32 = 202;
const PICK_WIDTH: i16 = 296;
const PICK_HEIGHT: i16 = 218;
const PICK_FOOTER_TOP: i16 = 184;

#[derive(Clone)]
struct Choice {
    name: String,
    program: Program,
}

impl Choice {
    fn value(&self) -> String {
        match &self.program {
            Program::File(path) => path.to_string_lossy().into_owned(),
            Program::App(id) => format!("shell:AppsFolder\\{id}"),
        }
    }
}

#[derive(Default)]
struct Draft {
    texts: HashMap<i32, String>,
    selections: HashMap<i32, usize>,
    checked: Option<bool>,
}

#[derive(Default)]
struct Editor {
    active: usize,
    drafts: [Draft; TABS.len()],
    controls: Vec<HWND>,
    conditional: Vec<(HWND, i32)>,
    choices: Vec<Choice>,
    result: Option<Vec<Entry>>,
}

pub fn show(owner: HWND) -> Result<Option<Vec<Entry>>> {
    let state = RefCell::new(Editor::default());
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS,
        };
        ensure!(InitCommonControlsEx(&controls) != 0, "无法初始化分类对话框");
    }
    modal(
        owner,
        "添加项目 · 秋启",
        WIDTH,
        HEIGHT,
        Some(editor_proc),
        &state,
    )?;
    Ok(state.into_inner().result)
}

fn modal<T>(
    owner: HWND,
    title: &str,
    width: i16,
    height: i16,
    procedure: DLGPROC,
    state: &RefCell<T>,
) -> Result<()> {
    let style = WS_POPUP
        | WS_CAPTION
        | WS_SYSMENU
        | WS_CLIPCHILDREN
        | DS_MODALFRAME as u32
        | DS_CENTER as u32
        | DS_SETFONT as u32;
    let mut template = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        0,
        0,
        0,
        width as u16,
        height as u16,
        0,
        0,
    ];
    template.extend(title.encode_utf16().chain([0, 9]));
    template.extend("Microsoft YaHei UI".encode_utf16().chain([0]));
    // Dialog templates must start on a DWORD boundary.
    if template.len() % 2 != 0 {
        template.push(0);
    }
    let template: Vec<u32> = template
        .as_chunks::<2>()
        .0
        .iter()
        .map(|words| u32::from(words[0]) | (u32::from(words[1]) << 16))
        .collect();
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(std::ptr::null()),
            template.as_ptr().cast(),
            owner,
            procedure,
            state as *const RefCell<T> as LPARAM,
        )
    };
    ensure!(
        result != -1,
        "无法打开对话框：{}",
        io::Error::last_os_error()
    );
    Ok(())
}

unsafe extern "system" fn editor_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(result) = style::paint_chrome(hwnd, message, wparam, lparam, RAIL_WIDTH, FOOTER_TOP)
    {
        return result;
    }
    if message == WM_INITDIALOG {
        unsafe { SetWindowLongPtrW(hwnd, DWLP_USER, lparam) };
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, DWLP_USER) } as *const RefCell<Editor>;
    let Some(state) = (unsafe { pointer.as_ref() }) else {
        return 0;
    };
    let Ok(mut state) = state.try_borrow_mut() else {
        return 0;
    };
    match message {
        WM_INITDIALOG => {
            style::init_frame(hwnd);
            for (index, title) in TABS.iter().enumerate() {
                let bounds = (8, 13 + index as i16 * 25, RAIL_WIDTH - 16, 21);
                button(hwnd, TAB_FIRST + index as i32, title, bounds);
            }
            state.render_page(hwnd);
            create(
                hwnd,
                w!("STATIC").as_ptr(),
                "",
                MESSAGE,
                (14, FOOTER_TOP + 7, 244, 23),
                0,
                0,
            );
            button(hwnd, IDCANCEL, "取消", (266, FOOTER_TOP + 8, 51, 18));
            button(hwnd, IDOK, "添加", (325, FOOTER_TOP + 8, 57, 18));
            send(hwnd, DM_SETDEFID, IDOK as usize, 0);
            state.update_tabs(hwnd);
            unsafe { SetFocus(control(hwnd, VALUE)) };
            return 0;
        }
        WM_CLOSE => {
            unsafe { EndDialog(hwnd, 0) };
        }
        WM_DRAWITEM => return style::draw_item(lparam, Some(state.active)),
        WM_COMMAND => {
            let id = (wparam & 0xffff) as i32;
            let notification = (wparam >> 16) as u32;
            if id == IDCANCEL {
                unsafe { EndDialog(hwnd, 0) };
            } else if id == IDOK {
                match state.build(hwnd) {
                    Ok(entries) => {
                        state.result = Some(entries);
                        unsafe { EndDialog(hwnd, 1) };
                    }
                    Err(error) => set_text(hwnd, MESSAGE, &format!("{error:#}")),
                }
            } else if let Some(next) = tab_index(id)
                && notification == BN_CLICKED
            {
                if next != state.active {
                    state.capture(hwnd);
                    state.active = next;
                    state.render_page(hwnd);
                    state.update_tabs(hwnd);
                    set_text(hwnd, MESSAGE, "");
                }
            } else if matches!(id, BROWSE_FILE..=BROWSE_WORKDIR) && notification == BN_CLICKED {
                match state.browse(hwnd, id) {
                    Ok(()) => set_text(hwnd, MESSAGE, ""),
                    Err(error) => set_text(hwnd, MESSAGE, &format!("{error:#}")),
                }
            } else if notification == CBN_SELCHANGE {
                state.update_visibility(hwnd);
                set_text(hwnd, MESSAGE, "");
            } else if id == HOTKEY
                && notification == EN_CHANGE
                && let Some(shortcut) = recorded_shortcut(hwnd)
            {
                set_text(hwnd, VALUE, &shortcut);
            }
        }
        _ => return 0,
    }
    1
}

impl Editor {
    fn capture(&mut self, hwnd: HWND) {
        let draft = &mut self.drafts[self.active];
        for id in [NAME, VALUE, MATCH_VALUE, ARGUMENTS, DIRECTORY, EXTRA] {
            if !control(hwnd, id).is_null() {
                draft.texts.insert(id, text(hwnd, id));
            }
        }
        for id in [OPTION, MATCH] {
            if !control(hwnd, id).is_null() {
                draft.selections.insert(id, selection(hwnd, id));
            }
        }
        if !control(hwnd, CHECK).is_null() {
            draft.checked = Some(checked(hwnd, CHECK));
        }
    }

    fn render_page(&mut self, hwnd: HWND) {
        for window in self.controls.drain(..) {
            unsafe { DestroyWindow(window) };
        }
        self.conditional.clear();
        let mut page = Page {
            owner: hwnd,
            draft: &self.drafts[self.active],
            controls: &mut self.controls,
            conditional: &mut self.conditional,
            group: 0,
        };
        match self.active {
            0 => {
                page.edit(VALUE, "程序或应用 ID", 14, "", false);
                cue(hwnd, VALUE, "输入程序路径或应用 ID");
                page.button(BROWSE_FILE, "浏览程序…", (FIELD_X, 36, 59, 17));
                page.button(BROWSE_APPS, "已安装应用…", (FIELD_X + 65, 36, 65, 17));
                page.button(BROWSE_RUNNING, "运行中窗口…", (FIELD_X + 136, 36, 69, 17));
                page.combo(
                    OPTION,
                    "已运行时",
                    59,
                    ["激活匹配的窗口", "始终启动程序", "向匹配窗口发送唤醒快捷键"],
                );
                page.group = 1;
                page.window_match(80, "自动识别程序");
                page.group = 0;
                page.edit(ARGUMENTS, "启动参数", 101, "", false);
                page.path_field(DIRECTORY, "工作目录", 122, BROWSE_WORKDIR);
                page.group = 2;
                page.edit(EXTRA, "唤醒快捷键", 143, "", false);
                cue(hwnd, EXTRA, "例如 Ctrl+Shift+Space");
            }
            1 => {
                page.combo(OPTION, "打开类型", 14, ["文件或文件夹", "网址"]);
                page.label(INPUT_LABEL, "路径", 37);
                page.edit_field(VALUE, (FIELD_X, 37, FIELD_WIDTH, FIELD_HEIGHT), "", false);
                page.group = 1;
                page.button(BROWSE_FILE, "浏览文件…", (FIELD_X, 60, 64, 17));
                page.button(BROWSE_FOLDER, "浏览文件夹…", (FIELD_X + 70, 60, 74, 17));
                page.group = 2;
                page.combo(
                    MATCH,
                    "浏览器",
                    60,
                    ["默认浏览器", "打开秋启前的浏览器", "指定浏览器"],
                );
                page.group = 3;
                page.path_field(EXTRA, "浏览器路径", 83, BROWSE_BROWSER);
            }
            2 => {
                page.edit(VALUE, "按键序列", 14, "", false);
                cue(hwnd, VALUE, "例如 Ctrl+K, Ctrl+C");
                page.help("用逗号分隔多组按键。", 34);
                page.label(0, "录制一组", 56);
                let hotkey = create(
                    hwnd,
                    w!("msctls_hotkey32").as_ptr(),
                    "",
                    HOTKEY,
                    (FIELD_X, 56, 112, FIELD_HEIGHT),
                    WS_TABSTOP | WS_BORDER,
                    0,
                );
                style::field(hotkey, false);
                page.add(hotkey);
                page.window_match(81, "打开秋启前的窗口");
            }
            3 => {
                page.combo(
                    OPTION,
                    "功能",
                    14,
                    SystemAction::OPTIONS
                        .iter()
                        .map(|(_, name)| *name)
                        .chain(["显示反馈"]),
                );
                page.group = 1;
                page.edit(VALUE, "提示内容", 39, "", true);
                page.group = 2;
                page.help("执行前会询问确认。", 39);
            }
            4 => {
                page.combo(
                    OPTION,
                    "操作",
                    14,
                    WindowAction::OPTIONS.iter().map(|(_, name)| *name),
                );
                page.group = 1;
                page.window_match(38, "打开秋启前的窗口");
                page.group = 2;
                page.label(0, "占十分之几", 64);
                page.edit_field(EXTRA, (FIELD_X, 64, 64, FIELD_HEIGHT), "5", false);
                page.help("输入 1 到 9。例如 4 表示屏幕宽度的 40%。", 85);
            }
            5 => {
                page.combo(
                    OPTION,
                    "复制类型",
                    14,
                    CopySource::OPTIONS.map(|(_, label)| label),
                );
                page.group = 1;
                page.edit(VALUE, "复制内容", 39, "", true);
                page.group = 2;
                page.help("先在资源管理器中选中文件，再打开秋启。", 39);
                page.group = 0;
                page.add(button_with_style(
                    hwnd,
                    CHECK,
                    "复制后显示提示",
                    (FIELD_X, 127, FIELD_WIDTH, 17),
                    BS_AUTOCHECKBOX as u32,
                ));
                send(
                    control(hwnd, CHECK),
                    BM_SETCHECK,
                    if page.draft.checked.unwrap_or(true) {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    } as usize,
                    0,
                );
            }
            _ => unreachable!(),
        }
        page.group = 0;
        page.edit(NAME, "项目名称", 164, "", false);
        cue(hwnd, NAME, "留空自动命名");
        self.update_visibility(hwnd);
        for id in [IDCANCEL, IDOK] {
            let button = control(hwnd, id);
            if !button.is_null() {
                unsafe {
                    SetWindowPos(
                        button,
                        HWND_BOTTOM,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
    }

    fn update_tabs(&self, hwnd: HWND) {
        for index in 0..TABS.len() {
            let button = control(hwnd, TAB_FIRST + index as i32);
            unsafe {
                let flags = GetWindowLongPtrW(button, GWL_STYLE) as u32;
                let flags = if index == self.active {
                    flags | WS_TABSTOP
                } else {
                    flags & !WS_TABSTOP
                };
                SetWindowLongPtrW(button, GWL_STYLE, flags as isize);
                InvalidateRect(button, std::ptr::null(), 1);
            }
        }
    }

    fn update_visibility(&self, hwnd: HWND) {
        let option = selection(hwnd, OPTION);
        let matcher = selection(hwnd, MATCH);
        for &(control, group) in &self.conditional {
            let visible = match (self.active, group) {
                (0, 1) => option != 1,
                (0, 2) => option == 2,
                (1, 1) => option == 0,
                (1, 2) => option == 1,
                (1, 3) => option == 1 && matcher == 2,
                (3, 1) => option == SystemAction::OPTIONS.len(),
                (3, 2) => SystemAction::OPTIONS
                    .get(option)
                    .is_some_and(|&(operation, _)| {
                        matches!(
                            operation,
                            SystemAction::Shutdown
                                | SystemAction::Restart
                                | SystemAction::LogOff
                                | SystemAction::RestartStandard
                                | SystemAction::RestartAdministrator
                                | SystemAction::NightDisplay
                        )
                    }),
                (4, 1) => WindowAction::OPTIONS[option].0.has_target(),
                (4, 2) => WindowAction::OPTIONS[option].0.uses_ratio(),
                (5, 1) => option == 0,
                (5, 2) => option >= 2,
                _ => true,
            };
            unsafe { ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE }) };
        }
        if self.active == 1 {
            let url = option == 1;
            set_text(hwnd, INPUT_LABEL, if url { "网址" } else { "路径" });
            cue(
                hwnd,
                VALUE,
                if url {
                    "https://example.com"
                } else {
                    "输入文件或文件夹路径"
                },
            );
        }
        let value = control(hwnd, MATCH_VALUE);
        if !value.is_null() {
            let combo = control(hwnd, MATCH);
            let expanded = matcher == 0;
            let width = if expanded { FIELD_WIDTH } else { MATCH_WIDTH };
            let bounds = dialog_rect(hwnd, (0, 0, width, MATCH_MENU_HEIGHT));
            unsafe {
                let visible = GetWindowLongPtrW(combo, GWL_STYLE) as u32 & WS_VISIBLE != 0;
                ShowWindow(
                    value,
                    if visible && !expanded {
                        SW_SHOW
                    } else {
                        SW_HIDE
                    },
                );
                SetWindowPos(
                    combo,
                    std::ptr::null_mut(),
                    0,
                    0,
                    bounds.right,
                    bounds.bottom,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                InvalidateRect(hwnd, std::ptr::null(), 1);
            };
        }
    }

    fn browse(&mut self, hwnd: HWND, id: i32) -> Result<()> {
        match (self.active, id) {
            (0, BROWSE_FILE) => {
                let choices = shell::choose_files(hwnd as isize, shell::Picker::Programs)?
                    .into_iter()
                    .map(file_choice)
                    .collect();
                self.set_choices(hwnd, choices);
            }
            (0, BROWSE_APPS) => {
                let choices = shell::installed_apps()?
                    .into_iter()
                    .map(|app| Choice {
                        name: app.name,
                        program: Program::App(app.id),
                    })
                    .collect();
                self.set_choices(hwnd, pick(hwnd, "选择已安装的应用", choices)?);
            }
            (0, BROWSE_RUNNING) => {
                let choices = running::list()
                    .into_iter()
                    .filter_map(|window| {
                        let program = match window.app_id {
                            Some(id) if actions::app_id(&id).is_some() => Program::App(id),
                            _ => Program::File(window.executable?),
                        };
                        Some(Choice {
                            name: window.title,
                            program,
                        })
                    })
                    .collect();
                self.set_choices(hwnd, pick(hwnd, "选择正在运行的窗口", choices)?);
            }
            (0, BROWSE_WORKDIR) => browse_path(hwnd, DIRECTORY, shell::Picker::Folder)?,
            (1, BROWSE_FILE) => browse_path(hwnd, VALUE, shell::Picker::File)?,
            (1, BROWSE_FOLDER) => browse_path(hwnd, VALUE, shell::Picker::Folder)?,
            (1, BROWSE_BROWSER) => browse_path(hwnd, EXTRA, shell::Picker::Executable)?,
            _ => {}
        }
        Ok(())
    }

    fn set_choices(&mut self, hwnd: HWND, choices: Vec<Choice>) {
        let Some(first) = choices.first() else { return };
        let value = if choices.len() == 1 {
            first.value()
        } else {
            format!("已选择 {} 个程序", choices.len())
        };
        self.choices = choices;
        set_text(hwnd, VALUE, &value);
    }

    fn build(&self, hwnd: HWND) -> Result<Vec<Entry>> {
        let option = selection(hwnd, OPTION);
        let name = text(hwnd, NAME);
        let name = name.trim();
        let raw_value = text(hwnd, VALUE);
        let value = raw_value.trim();
        let extra = text(hwnd, EXTRA);
        let entry = |default: String, action| {
            Entry::action(
                if name.is_empty() {
                    default
                } else {
                    name.to_owned()
                },
                action,
            )
        };
        let built = match self.active {
            0 => {
                let default_match = if option == 1 {
                    None
                } else {
                    window_match(hwnd)?
                };
                let mode = match option {
                    1 => LaunchMode::AlwaysLaunch,
                    2 => LaunchMode::Wake(Shortcut::parse(&extra)?),
                    _ => LaunchMode::Activate,
                };
                let batch_label = format!("已选择 {} 个程序", self.choices.len());
                let choices = match self.choices.as_slice() {
                    [choice] if choice.value() == value => self.choices.clone(),
                    [_, _, ..] if batch_label == value => self.choices.clone(),
                    _ => vec![program_choice(value)?],
                };
                let arguments = text(hwnd, ARGUMENTS);
                let directory = text(hwnd, DIRECTORY);
                let directory = if directory.trim().is_empty() {
                    None
                } else {
                    let directory = absolute_path(&directory)?;
                    ensure!(directory.is_dir(), "工作目录不存在");
                    Some(directory)
                };
                let batch = choices.len() > 1;
                ensure!(
                    !batch || default_match.is_none(),
                    "批量添加时请选用自动识别程序"
                );
                return Ok(choices
                    .into_iter()
                    .map(|choice| {
                        let action = Action::Launch {
                            program: choice.program,
                            arguments: arguments.clone(),
                            directory: directory.clone(),
                            matcher: default_match.clone(),
                            mode: mode.clone(),
                        };
                        if batch {
                            Entry::action(choice.name, action)
                        } else {
                            entry(choice.name, action)
                        }
                    })
                    .collect());
            }
            1 if option == 0 => {
                let path = absolute_path(value)?;
                ensure!(path.exists(), "找不到指定的文件或文件夹");
                entry(actions::path_label(&path), Action::OpenFile { path })
            }
            1 => {
                let (scheme, host) = value
                    .split_once("://")
                    .context("请输入包含 https:// 或 http:// 的完整网址")?;
                ensure!(
                    matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
                        && !host.is_empty()
                        && !value.contains(['"', '\\'])
                        && !value.chars().any(char::is_whitespace),
                    "请输入有效的 HTTP 或 HTTPS 网址"
                );
                let browser = match selection(hwnd, MATCH) {
                    1 => Browser::Current,
                    2 => {
                        let path = absolute_path(&extra)?;
                        ensure!(
                            path.is_file() && store::extension(&path) == "EXE",
                            "请选择浏览器的 .exe 文件"
                        );
                        Browser::Path(path)
                    }
                    _ => Browser::Default,
                };
                let label = host
                    .split(['/', '?', '#'])
                    .next()
                    .filter(|value| !value.is_empty())
                    .context("网址缺少主机名")?;
                entry(
                    label.to_owned(),
                    Action::OpenUrl {
                        url: value.to_owned(),
                        browser,
                    },
                )
            }
            2 => {
                let shortcut = Shortcut::parse(value)?;
                entry(
                    shortcut.label().to_owned(),
                    Action::SendKeys {
                        shortcut,
                        target: window_match(hwnd)?,
                    },
                )
            }
            3 if option == SystemAction::OPTIONS.len() => {
                ensure!(!value.is_empty(), "请输入提示内容");
                entry("显示反馈".to_owned(), Action::Feedback { text: raw_value })
            }
            3 => {
                let (operation, label) = SystemAction::OPTIONS[option];
                entry(label.to_owned(), Action::System { operation })
            }
            4 => {
                let (operation, label) = WindowAction::OPTIONS[option];
                let ratio = if operation.uses_ratio() {
                    extra
                        .trim()
                        .parse::<u8>()
                        .ok()
                        .filter(|value| (1..=9).contains(value))
                        .context("请输入 1 至 9 的比例")?
                } else {
                    5
                };
                let target = if operation.has_target() {
                    window_match(hwnd)?
                } else {
                    None
                };
                entry(
                    label.to_owned(),
                    Action::Window {
                        operation,
                        target,
                        ratio,
                    },
                )
            }
            5 => {
                let (source, label) = CopySource::OPTIONS[option];
                let text = if source == CopySource::Text {
                    ensure!(!raw_value.is_empty(), "请输入要复制的文本");
                    raw_value
                } else {
                    String::new()
                };
                let default = if source == CopySource::Text {
                    "复制文本".to_owned()
                } else {
                    format!("复制{label}")
                };
                entry(
                    default,
                    Action::Copy {
                        source,
                        text,
                        feedback: checked(hwnd, CHECK),
                    },
                )
            }
            _ => unreachable!(),
        };
        Ok(vec![built])
    }
}

fn file_choice(path: PathBuf) -> Choice {
    let name = path.file_stem().map_or_else(
        || actions::path_label(&path),
        |name| name.to_string_lossy().into_owned(),
    );
    Choice {
        name,
        program: Program::File(path),
    }
}

fn program_choice(value: &str) -> Result<Choice> {
    if let Some(id) = actions::app_id(value) {
        return Ok(Choice {
            name: id.split('_').next().unwrap_or(id).to_owned(),
            program: Program::App(id.to_owned()),
        });
    }
    let path = absolute_path(value)?;
    ensure!(path.is_file(), "找不到指定的程序");
    ensure!(
        matches!(
            store::extension(&path).as_str(),
            "EXE" | "COM" | "BAT" | "CMD" | "LNK" | "URL" | "MSC" | "APPREF-MS"
        ),
        "请选择程序或快捷方式"
    );
    Ok(file_choice(path))
}

fn absolute_path(value: &str) -> Result<PathBuf> {
    let value = value.trim().trim_matches('"');
    ensure!(!value.is_empty(), "请输入或选择路径");
    std::path::absolute(Path::new(value)).context("路径无效")
}

fn window_match(hwnd: HWND) -> Result<Option<WindowMatch>> {
    let Some((kind, _)) = selection(hwnd, MATCH)
        .checked_sub(1)
        .and_then(|index| MatchKind::OPTIONS.get(index))
    else {
        return Ok(None);
    };
    let value = text(hwnd, MATCH_VALUE);
    let value = value.trim();
    ensure!(!value.is_empty(), "请输入窗口匹配条件");
    Ok(Some(WindowMatch {
        kind: *kind,
        value: value.to_owned(),
    }))
}

fn browse_path(hwnd: HWND, field: i32, picker: shell::Picker) -> Result<()> {
    if let Some(path) = shell::choose_files(hwnd as isize, picker)?.first() {
        set_text(hwnd, field, &path.to_string_lossy());
    }
    Ok(())
}

fn recorded_shortcut(hwnd: HWND) -> Option<String> {
    let value = send(control(hwnd, HOTKEY), HKM_GETHOTKEY, 0, 0) as u16;
    actions::recorded_shortcut(value as u8, (value >> 8) as u8)
}

struct Page<'a> {
    owner: HWND,
    draft: &'a Draft,
    controls: &'a mut Vec<HWND>,
    conditional: &'a mut Vec<(HWND, i32)>,
    group: i32,
}

impl Page<'_> {
    fn add(&mut self, control: HWND) {
        self.controls.push(control);
        if self.group != 0 {
            self.conditional.push((control, self.group));
        }
    }

    fn label(&mut self, id: i32, label: &str, y: i16) {
        self.add(create(
            self.owner,
            w!("STATIC").as_ptr(),
            label,
            id,
            (LABEL_X, y, FIELD_X - LABEL_X - 3, FIELD_HEIGHT),
            SS_CENTERIMAGE.0,
            0,
        ));
    }

    fn help(&mut self, text: &str, y: i16) {
        self.add(create(
            self.owner,
            w!("STATIC").as_ptr(),
            text,
            HELP_TEXT,
            (FIELD_X, y, FIELD_WIDTH, 22),
            0,
            0,
        ));
    }

    fn edit(&mut self, id: i32, label: &str, y: i16, default: &str, multiline: bool) {
        self.label(0, label, y);
        self.edit_field(
            id,
            (
                FIELD_X,
                y,
                FIELD_WIDTH,
                if multiline { 74 } else { FIELD_HEIGHT },
            ),
            default,
            multiline,
        );
    }

    fn path_field(&mut self, id: i32, label: &str, y: i16, browse: i32) {
        self.label(0, label, y);
        let button_width = 46;
        self.edit_field(
            id,
            (FIELD_X, y, FIELD_WIDTH - button_width - 6, FIELD_HEIGHT),
            "",
            false,
        );
        self.button(
            browse,
            "浏览…",
            (FORM_END - button_width, y, button_width, FIELD_HEIGHT),
        );
    }

    fn edit_field(
        &mut self,
        id: i32,
        bounds: (i16, i16, i16, i16),
        default: &str,
        multiline: bool,
    ) {
        let flags = if multiline {
            ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | WS_VSCROLL as i32
        } else {
            ES_AUTOHSCROLL
        };
        let value = self.draft.texts.get(&id).map_or(default, String::as_str);
        let field = create(
            self.owner,
            w!("EDIT").as_ptr(),
            value,
            id,
            bounds,
            WS_TABSTOP | flags as u32,
            0,
        );
        style::field(field, true);
        self.add(field);
    }

    fn button(&mut self, id: i32, label: &str, bounds: (i16, i16, i16, i16)) {
        self.add(button(self.owner, id, label, bounds));
    }

    fn combo<'b>(
        &mut self,
        id: i32,
        label: &str,
        y: i16,
        options: impl IntoIterator<Item = &'b str>,
    ) {
        self.label(0, label, y);
        self.combo_field(id, (FIELD_X, y, FIELD_WIDTH, 133), options);
    }

    fn combo_field<'b>(
        &mut self,
        id: i32,
        bounds: (i16, i16, i16, i16),
        options: impl IntoIterator<Item = &'b str>,
    ) {
        let combo = create(
            self.owner,
            w!("COMBOBOX").as_ptr(),
            "",
            id,
            bounds,
            WS_TABSTOP
                | WS_VSCROLL
                | (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32,
            0,
        );
        let height = dialog_rect(self.owner, (0, 0, 0, FIELD_HEIGHT)).bottom;
        send(
            combo,
            CB_SETITEMHEIGHT,
            usize::MAX,
            (height - 6).max(1) as LPARAM,
        );
        for label in options {
            let label = desktop::wide(label.as_ref());
            send(combo, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
        }
        send(
            combo,
            CB_SETCURSEL,
            self.draft.selections.get(&id).copied().unwrap_or(0),
            0,
        );
        self.add(combo);
    }

    fn window_match(&mut self, y: i16, default: &str) {
        self.label(0, "窗口匹配", y);
        self.combo_field(
            MATCH,
            (FIELD_X, y, MATCH_WIDTH, MATCH_MENU_HEIGHT),
            std::iter::once(default).chain(MatchKind::OPTIONS.into_iter().map(|(_, label)| label)),
        );
        self.edit_field(
            MATCH_VALUE,
            (
                FIELD_X + MATCH_WIDTH + 6,
                y,
                FIELD_WIDTH - MATCH_WIDTH - 6,
                FIELD_HEIGHT,
            ),
            "",
            false,
        );
        cue(self.owner, MATCH_VALUE, "输入匹配内容");
    }
}

struct Chooser {
    choices: Vec<Choice>,
    visible: Vec<usize>,
    selected: Vec<bool>,
    result: Vec<Choice>,
}

fn pick(owner: HWND, title: &str, choices: Vec<Choice>) -> Result<Vec<Choice>> {
    ensure!(!choices.is_empty(), "没有找到可添加的应用");
    let selected = vec![false; choices.len()];
    let state = RefCell::new(Chooser {
        choices,
        visible: Vec::new(),
        selected,
        result: Vec::new(),
    });
    modal(
        owner,
        title,
        PICK_WIDTH,
        PICK_HEIGHT,
        Some(chooser_proc),
        &state,
    )?;
    Ok(state.into_inner().result)
}

unsafe extern "system" fn chooser_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(result) = style::paint_chrome(hwnd, message, wparam, lparam, 0, PICK_FOOTER_TOP) {
        return result;
    }
    if message == WM_INITDIALOG {
        unsafe { SetWindowLongPtrW(hwnd, DWLP_USER, lparam) };
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, DWLP_USER) } as *const RefCell<Chooser>;
    let Some(state) = (unsafe { pointer.as_ref() }) else {
        return 0;
    };
    let Ok(mut state) = state.try_borrow_mut() else {
        return 0;
    };
    match message {
        WM_INITDIALOG => {
            style::init_frame(hwnd);
            let search = create(
                hwnd,
                w!("EDIT").as_ptr(),
                "",
                PICK_SEARCH,
                (14, 13, PICK_WIDTH - 28, 18),
                WS_TABSTOP | ES_AUTOHSCROLL as u32,
                0,
            );
            style::field(search, true);
            cue(hwnd, PICK_SEARCH, "搜索应用、窗口标题或路径");
            let list = create(
                hwnd,
                w!("LISTBOX").as_ptr(),
                "",
                PICK_LIST,
                (14, 38, PICK_WIDTH - 28, 136),
                WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | (LBS_EXTENDEDSEL
                        | LBS_NOTIFY
                        | LBS_NOINTEGRALHEIGHT
                        | LBS_OWNERDRAWFIXED
                        | LBS_HASSTRINGS) as u32,
                0,
            );
            style::field(list, false);
            create(
                hwnd,
                w!("STATIC").as_ptr(),
                "",
                MESSAGE,
                (14, PICK_FOOTER_TOP + 9, 145, 16),
                0,
                0,
            );
            button(hwnd, IDCANCEL, "取消", (167, PICK_FOOTER_TOP + 8, 51, 18));
            button(hwnd, IDOK, "选择", (225, PICK_FOOTER_TOP + 8, 57, 18));
            send(hwnd, DM_SETDEFID, IDOK as usize, 0);
            state.filter(hwnd, "");
            unsafe { SetFocus(search) };
            return 0;
        }
        WM_CLOSE => {
            unsafe { EndDialog(hwnd, 0) };
        }
        WM_DRAWITEM => return style::draw_item(lparam, None),
        WM_COMMAND => {
            let id = (wparam & 0xffff) as i32;
            let notification = (wparam >> 16) as u32;
            match (id, notification) {
                (IDCANCEL, _) => {
                    unsafe { EndDialog(hwnd, 0) };
                }
                (IDOK, _) | (PICK_LIST, LBN_DBLCLK) => {
                    state.capture(hwnd);
                    state.result = state
                        .choices
                        .iter()
                        .zip(&state.selected)
                        .filter(|(_, selected)| **selected)
                        .map(|(choice, _)| choice.clone())
                        .collect();
                    if !state.result.is_empty() {
                        unsafe { EndDialog(hwnd, 1) };
                    }
                }
                (PICK_SEARCH, EN_CHANGE) => {
                    state.capture(hwnd);
                    state.filter(hwnd, &text(hwnd, PICK_SEARCH));
                }
                (PICK_LIST, LBN_SELCHANGE) => state.capture(hwnd),
                _ => {}
            }
        }
        _ => return 0,
    }
    1
}

impl Chooser {
    fn capture(&mut self, hwnd: HWND) {
        let list = control(hwnd, PICK_LIST);
        for (row, &index) in self.visible.iter().enumerate() {
            self.selected[index] = send(list, LB_GETSEL, row, 0) > 0;
        }
        self.update_count(hwnd);
    }

    fn filter(&mut self, hwnd: HWND, search: &str) {
        let search = search.trim().to_lowercase();
        let list = control(hwnd, PICK_LIST);
        send(list, LB_RESETCONTENT, 0, 0);
        self.visible.clear();
        for (index, choice) in self.choices.iter().enumerate() {
            if choice.name.to_lowercase().contains(&search)
                || choice.value().to_lowercase().contains(&search)
            {
                let row = self.visible.len();
                self.visible.push(index);
                let label = desktop::wide(choice.name.as_ref());
                send(list, LB_ADDSTRING, 0, label.as_ptr() as LPARAM);
                if self.selected[index] {
                    send(list, LB_SETSEL, 1, row as LPARAM);
                }
            }
        }
        self.update_count(hwnd);
    }

    fn update_count(&self, hwnd: HWND) {
        let count = self.selected.iter().filter(|&&selected| selected).count();
        let message = if self.visible.is_empty() {
            "没有匹配的应用".to_owned()
        } else if count == 0 {
            "按住 Ctrl 或 Shift 可多选".to_owned()
        } else {
            format!("已选择 {count} 项")
        };
        set_text(hwnd, MESSAGE, &message);
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                control(hwnd, IDOK),
                i32::from(count > 0),
            )
        };
    }
}

fn create(
    parent: HWND,
    class: *const u16,
    label: &str,
    id: i32,
    bounds: (i16, i16, i16, i16),
    style: u32,
    ex_style: u32,
) -> HWND {
    let label = desktop::wide(label.as_ref());
    let rect = dialog_rect(parent, bounds);
    unsafe {
        let child = CreateWindowExW(
            ex_style,
            class,
            label.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            parent,
            id as HMENU,
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        send(
            child,
            WM_SETFONT,
            send(parent, WM_GETFONT, 0, 0) as WPARAM,
            1,
        );
        child
    }
}

fn dialog_rect(parent: HWND, bounds: (i16, i16, i16, i16)) -> RECT {
    let mut rect = RECT {
        left: bounds.0.into(),
        top: bounds.1.into(),
        right: bounds.2.into(),
        bottom: bounds.3.into(),
    };
    unsafe { MapDialogRect(parent, &mut rect) };
    rect
}

fn button(parent: HWND, id: i32, label: &str, bounds: (i16, i16, i16, i16)) -> HWND {
    let button = button_with_style(parent, id, label, bounds, BS_OWNERDRAW as u32);
    style::setup_button(button);
    button
}

fn button_with_style(
    parent: HWND,
    id: i32,
    label: &str,
    bounds: (i16, i16, i16, i16),
    style: u32,
) -> HWND {
    create(
        parent,
        w!("BUTTON").as_ptr(),
        label,
        id,
        bounds,
        WS_TABSTOP | style,
        0,
    )
}

fn control(hwnd: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(hwnd, id) }
}

fn tab_index(id: i32) -> Option<usize> {
    let index = usize::try_from(id - TAB_FIRST).ok()?;
    (index < TABS.len()).then_some(index)
}

fn send(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    unsafe { SendMessageW(hwnd, message, wparam, lparam) }
}

fn selection(hwnd: HWND, id: i32) -> usize {
    send(control(hwnd, id), CB_GETCURSEL, 0, 0).max(0) as usize
}

fn checked(hwnd: HWND, id: i32) -> bool {
    send(control(hwnd, id), BM_GETCHECK, 0, 0) == BST_CHECKED as isize
}

fn text(hwnd: HWND, id: i32) -> String {
    window_text(control(hwnd, id))
}

fn window_text(target: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(target) };
    let mut text = vec![0u16; length as usize + 1];
    let length = unsafe { GetWindowTextW(target, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..length as usize])
}

fn set_text(hwnd: HWND, id: i32, value: &str) {
    let value = desktop::wide(value.as_ref());
    unsafe { SetWindowTextW(control(hwnd, id), value.as_ptr()) };
}

fn cue(hwnd: HWND, id: i32, value: &str) {
    let value = desktop::wide(value.as_ref());
    send(
        control(hwnd, id),
        EM_SETCUEBANNER,
        1,
        value.as_ptr() as LPARAM,
    );
}
