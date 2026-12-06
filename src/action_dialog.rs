use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use windows::core::w;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
};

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
const WIDTH: i16 = 426;
const HEIGHT: i16 = 242;
const DWLP_USER: i32 = (size_of::<isize>() + size_of::<DLGPROC>()) as i32;
const TAB: i32 = 100;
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
const PICK_LIST: i32 = 201;
const PICK_SEARCH: i32 = 202;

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
            dwICC: ICC_TAB_CLASSES | ICC_HOTKEY_CLASS,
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
            let tab = create(
                hwnd,
                w!("SysTabControl32").as_ptr(),
                "",
                TAB,
                (8, 8, 410, 201),
                WS_TABSTOP | WS_CLIPSIBLINGS,
                0,
            );
            for (index, title) in TABS.iter().enumerate() {
                let title = desktop::wide(title.as_ref());
                let item = TCITEMW {
                    mask: TCIF_TEXT,
                    pszText: title.as_ptr().cast_mut(),
                    ..Default::default()
                };
                send(
                    tab,
                    TCM_INSERTITEMW,
                    index,
                    (&item as *const TCITEMW) as LPARAM,
                );
            }
            create(
                hwnd,
                w!("STATIC").as_ptr(),
                "",
                MESSAGE,
                (9, 216, 291, 23),
                0,
                0,
            );
            button(hwnd, IDOK, "添加", (301, 218, 55, 17), true);
            button(hwnd, IDCANCEL, "取消", (363, 218, 55, 17), false);
            state.render_page(hwnd);
            unsafe { SetFocus(tab) };
            return 0;
        }
        WM_CLOSE => {
            unsafe { EndDialog(hwnd, 0) };
        }
        WM_NOTIFY => {
            let Some(header) = (unsafe { (lparam as *const NMHDR).as_ref() }) else {
                return 0;
            };
            if header.idFrom == TAB as usize && header.code == TCN_SELCHANGE {
                let next = send(header.hwndFrom, TCM_GETCURSEL, 0, 0) as usize;
                if next < TABS.len() && next != state.active {
                    state.capture(hwnd);
                    state.active = next;
                    state.render_page(hwnd);
                    set_text(hwnd, MESSAGE, "");
                }
            }
        }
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
            } else if matches!(id, BROWSE_FILE..=BROWSE_WORKDIR) && notification == BN_CLICKED {
                match state.browse(hwnd, id) {
                    Ok(()) => set_text(hwnd, MESSAGE, ""),
                    Err(error) => set_text(hwnd, MESSAGE, &format!("{error:#}")),
                }
            } else if notification == CBN_SELCHANGE {
                state.update_visibility(hwnd);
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
        page.edit(NAME, "名称（选填）", 35, "", false);
        match self.active {
            0 => {
                page.edit(VALUE, "程序或应用 ID", 57, "", false);
                page.button(BROWSE_FILE, "浏览程序…", (89, 77, 75, 16));
                page.button(BROWSE_APPS, "已安装应用…", (170, 77, 83, 16));
                page.button(BROWSE_RUNNING, "运行中的窗口…", (259, 77, 90, 16));
                page.combo(
                    OPTION,
                    "已运行时",
                    99,
                    ["激活匹配的窗口", "始终启动程序", "向匹配窗口发送唤醒快捷键"],
                );
                page.group = 1;
                page.window_match(119, "自动识别程序");
                page.group = 0;
                page.edit(ARGUMENTS, "启动参数", 139, "", false);
                page.edit_width(DIRECTORY, "工作目录", 159, "", 238);
                page.button(BROWSE_WORKDIR, "浏览…", (333, 158, 71, 16));
                page.group = 2;
                page.edit(EXTRA, "唤醒快捷键", 179, "", false);
            }
            1 => {
                page.combo(OPTION, "打开类型", 57, ["文件或文件夹", "网址"]);
                page.edit(VALUE, "路径或网址", 79, "", false);
                page.group = 1;
                page.button(BROWSE_FILE, "浏览文件…", (89, 100, 83, 16));
                page.button(BROWSE_FOLDER, "浏览文件夹…", (179, 100, 90, 16));
                page.group = 2;
                page.combo(
                    MATCH,
                    "浏览器",
                    100,
                    ["默认浏览器", "打开秋启前的浏览器", "指定浏览器"],
                );
                page.group = 3;
                page.edit_width(EXTRA, "浏览器路径", 123, "", 238);
                page.button(BROWSE_BROWSER, "浏览…", (333, 122, 71, 16));
            }
            2 => {
                page.edit(VALUE, "按键序列", 57, "", false);
                page.note(
                    "例如 Ctrl+Shift+Esc。用逗号分隔多组，例如 Ctrl+K, Ctrl+C。",
                    (89, 75, 315, 14),
                );
                page.note("录制一组", (18, 96, 69, 14));
                page.add(create(
                    hwnd,
                    w!("msctls_hotkey32").as_ptr(),
                    "",
                    HOTKEY,
                    (89, 94, 150, 16),
                    WS_TABSTOP | WS_BORDER,
                    0,
                ));
                page.window_match(121, "打开秋启前的窗口");
            }
            3 => {
                page.combo(
                    OPTION,
                    "系统功能",
                    57,
                    SystemAction::OPTIONS
                        .iter()
                        .map(|(_, name)| *name)
                        .chain(["显示反馈"]),
                );
                page.group = 1;
                page.edit(VALUE, "提示内容", 81, "", true);
                page.group = 0;
                page.note("关机、重启和注销会在执行前询问。", (89, 166, 315, 14));
            }
            4 => {
                page.combo(
                    OPTION,
                    "窗口操作",
                    57,
                    WindowAction::OPTIONS.iter().map(|(_, name)| *name),
                );
                page.group = 1;
                page.window_match(81, "打开秋启前的窗口");
                page.group = 2;
                page.edit(EXTRA, "占十分之几", 105, "5", false);
                page.note(
                    "输入 1 到 9，例如 4 表示占屏幕宽度的 40%。",
                    (89, 124, 315, 14),
                );
            }
            5 => {
                page.combo(
                    OPTION,
                    "复制类型",
                    57,
                    CopySource::OPTIONS.map(|(_, label)| label),
                );
                page.add(button_with_style(
                    hwnd,
                    CHECK,
                    "复制后显示提示",
                    (89, 80, 160, 15),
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
                page.group = 1;
                page.edit(VALUE, "内容", 102, "", true);
                page.group = 2;
                page.note(
                    "先在资源管理器中选择文件或文件夹，再打开秋启。",
                    (89, 107, 315, 14),
                );
            }
            _ => unreachable!(),
        }
        self.update_visibility(hwnd);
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
                (4, 1) => WindowAction::OPTIONS[option].0.has_target(),
                (4, 2) => WindowAction::OPTIONS[option].0.uses_ratio(),
                (5, 1) => option == 0,
                (5, 2) => option >= 2,
                _ => true,
            };
            unsafe { ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE }) };
        }
        let target_enabled = matcher != 0;
        let value = control(hwnd, MATCH_VALUE);
        if !value.is_null() {
            unsafe {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                    value,
                    i32::from(target_enabled),
                )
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

    fn note(&mut self, label: &str, bounds: (i16, i16, i16, i16)) {
        self.add(create(
            self.owner,
            w!("STATIC").as_ptr(),
            label,
            0,
            bounds,
            0,
            0,
        ));
    }

    fn edit(&mut self, id: i32, label: &str, y: i16, default: &str, multiline: bool) {
        self.note(label, (18, y + 2, 69, 13));
        self.edit_field(
            id,
            (89, y, 315, if multiline { 70 } else { 15 }),
            default,
            multiline,
        );
    }

    fn edit_width(&mut self, id: i32, label: &str, y: i16, default: &str, width: i16) {
        self.note(label, (18, y + 2, 69, 13));
        self.edit_field(id, (89, y, width, 15), default, false);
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
        self.add(create(
            self.owner,
            w!("EDIT").as_ptr(),
            value,
            id,
            bounds,
            WS_TABSTOP | flags as u32,
            WS_EX_CLIENTEDGE,
        ));
    }

    fn button(&mut self, id: i32, label: &str, bounds: (i16, i16, i16, i16)) {
        self.add(button(self.owner, id, label, bounds, false));
    }

    fn combo<'b>(
        &mut self,
        id: i32,
        label: &str,
        y: i16,
        options: impl IntoIterator<Item = &'b str>,
    ) {
        self.note(label, (18, y + 2, 69, 13));
        self.combo_field(id, (89, y, 315, 135), options);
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
            WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            0,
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
        self.note("窗口匹配", (18, y + 2, 69, 13));
        self.combo_field(
            MATCH,
            (89, y, 110, 105),
            std::iter::once(default).chain(MatchKind::OPTIONS.into_iter().map(|(_, label)| label)),
        );
        self.edit_field(MATCH_VALUE, (205, y, 199, 15), "", false);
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
    modal(owner, title, 304, 218, Some(chooser_proc), &state)?;
    Ok(state.into_inner().result)
}

unsafe extern "system" fn chooser_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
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
            create(
                hwnd,
                w!("STATIC").as_ptr(),
                "搜索",
                0,
                (8, 10, 29, 14),
                0,
                0,
            );
            let search = create(
                hwnd,
                w!("EDIT").as_ptr(),
                "",
                PICK_SEARCH,
                (43, 8, 253, 16),
                WS_TABSTOP | ES_AUTOHSCROLL as u32,
                WS_EX_CLIENTEDGE,
            );
            create(
                hwnd,
                w!("LISTBOX").as_ptr(),
                "",
                PICK_LIST,
                (8, 28, 288, 160),
                WS_TABSTOP
                    | WS_VSCROLL
                    | LBS_EXTENDEDSEL as u32
                    | LBS_NOTIFY as u32
                    | LBS_NOINTEGRALHEIGHT as u32,
                WS_EX_CLIENTEDGE,
            );
            create(
                hwnd,
                w!("STATIC").as_ptr(),
                "",
                MESSAGE,
                (8, 194, 166, 16),
                0,
                0,
            );
            button(hwnd, IDOK, "选择", (180, 193, 55, 17), true);
            button(hwnd, IDCANCEL, "取消", (241, 193, 55, 17), false);
            state.filter(hwnd, "");
            unsafe { SetFocus(search) };
            return 0;
        }
        WM_CLOSE => {
            unsafe { EndDialog(hwnd, 0) };
        }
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
    let mut rect = RECT {
        left: bounds.0.into(),
        top: bounds.1.into(),
        right: bounds.2.into(),
        bottom: bounds.3.into(),
    };
    unsafe {
        MapDialogRect(parent, &mut rect);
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

fn button(parent: HWND, id: i32, label: &str, bounds: (i16, i16, i16, i16), default: bool) -> HWND {
    button_with_style(
        parent,
        id,
        label,
        bounds,
        if default {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        } as u32,
    )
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
    let target = control(hwnd, id);
    let length = unsafe { GetWindowTextLengthW(target) };
    let mut text = vec![0u16; length as usize + 1];
    let length = unsafe { GetWindowTextW(target, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..length as usize])
}

fn set_text(hwnd: HWND, id: i32, value: &str) {
    let value = desktop::wide(value.as_ref());
    unsafe { SetWindowTextW(control(hwnd, id), value.as_ptr()) };
}
