use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::GetForegroundWindow},
};

use crate::{
    desktop,
    running::{self, RunningWindow},
    shell,
    store::{self, EntryTarget},
    system_actions::SystemAction,
    window_actions::{WindowAction, WindowHistory},
};

pub enum Outcome {
    Dismiss,
    Stay,
    Copied,
}

pub fn execute(
    entry: EntryTarget,
    owner: HWND,
    source: Option<&RunningWindow>,
    last_folder: Option<&Path>,
    elevated: bool,
    history: &mut WindowHistory,
) -> Result<Outcome> {
    let action = match entry {
        EntryTarget::Legacy { path } => {
            let executable = shell::executable_target(&path);
            let target = executable.and_then(|target| {
                running::list()
                    .into_iter()
                    .find(|window| window.matches(&target))
            });
            match target {
                Some(window) => window.activate()?,
                None => desktop::launch(owner, &path)?,
            }
            return Ok(Outcome::Dismiss);
        }
        EntryTarget::Action { action } => action,
    };
    match action {
        Action::Launch {
            program,
            arguments,
            directory,
            matcher,
            mode,
        } => {
            if mode != LaunchMode::AlwaysLaunch {
                let executable = match &program {
                    Program::File(path) => shell::executable_target(path),
                    Program::App(_) => None,
                };
                let mut matches = running::list().into_iter().filter(|window| {
                    matcher.as_ref().map_or_else(
                        || program.matches(window, executable.as_deref()),
                        |matcher| matcher.matches(window),
                    )
                });
                if let Some(first) = matches.next() {
                    let focused = source.and_then(|source| source.handle().ok());
                    let target = if first.handle().ok() == focused {
                        matches.next().unwrap_or(first)
                    } else {
                        first
                    };
                    match mode {
                        LaunchMode::Wake(shortcut) => shortcut.send(Some(&target))?,
                        _ => target.activate()?,
                    }
                    return Ok(Outcome::Dismiss);
                }
            }
            program.launch(owner, &arguments, directory.as_deref(), elevated)?;
        }
        Action::OpenFile { path } => {
            ensure!(path.exists(), "找不到文件或文件夹，可能已移动或删除");
            desktop::shell_open(owner, path.as_os_str(), "", path.parent(), false)?;
        }
        Action::OpenUrl { url, browser } => open_url(owner, &url, &browser, source)?,
        Action::SendKeys { shortcut, target } => {
            shortcut.send(resolve_window(target.as_ref(), source).as_ref())?
        }
        Action::System { operation } => operation.execute(owner, source, last_folder, elevated)?,
        Action::Window {
            operation,
            target,
            ratio,
        } => {
            let target = resolve_window(target.as_ref(), source);
            history.execute(operation, ratio, target.as_ref(), owner)?;
        }
        Action::Copy {
            source: copy_source,
            text,
            feedback,
        } => {
            write_clipboard(owner, &copy_source.read(&text, source)?)?;
            if feedback {
                return Ok(Outcome::Copied);
            }
        }
        Action::Feedback { text } => {
            desktop::inform(owner, "秋启", &text);
            return Ok(Outcome::Stay);
        }
    }
    Ok(Outcome::Dismiss)
}

fn resolve_window(
    matcher: Option<&WindowMatch>,
    source: Option<&RunningWindow>,
) -> Option<RunningWindow> {
    match matcher {
        Some(matcher) => running::list()
            .into_iter()
            .find(|window| matcher.matches(window)),
        None => source.cloned(),
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Launch {
        program: Program,
        arguments: String,
        directory: Option<PathBuf>,
        matcher: Option<WindowMatch>,
        mode: LaunchMode,
    },
    OpenFile {
        path: PathBuf,
    },
    OpenUrl {
        url: String,
        browser: Browser,
    },
    SendKeys {
        shortcut: Shortcut,
        target: Option<WindowMatch>,
    },
    System {
        operation: SystemAction,
    },
    Window {
        operation: WindowAction,
        target: Option<WindowMatch>,
        ratio: u8,
    },
    Copy {
        source: CopySource,
        text: String,
        feedback: bool,
    },
    Feedback {
        text: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Program {
    File(PathBuf),
    App(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "shortcut", rename_all = "snake_case")]
pub enum LaunchMode {
    Activate,
    AlwaysLaunch,
    Wake(Shortcut),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
pub enum Browser {
    Default,
    Current,
    Path(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WindowMatch {
    pub kind: MatchKind,
    pub value: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    Process,
    Class,
    Title,
    TitleContains,
    AppId,
}

impl MatchKind {
    pub const OPTIONS: [(Self, &str); 5] = [
        (Self::Process, "进程名称"),
        (Self::Class, "窗口类名"),
        (Self::Title, "完整标题"),
        (Self::TitleContains, "标题包含"),
        (Self::AppId, "应用 ID"),
    ];
}

impl WindowMatch {
    pub fn matches(&self, window: &RunningWindow) -> bool {
        match self.kind {
            MatchKind::Process => window
                .executable
                .as_ref()
                .and_then(|path| path.file_name())
                .is_some_and(|name| store::same_path(Path::new(name), Path::new(&self.value))),
            MatchKind::Class => eq(&window.class, &self.value),
            MatchKind::Title => eq(&window.title, &self.value),
            MatchKind::TitleContains => window
                .title
                .to_lowercase()
                .contains(&self.value.to_lowercase()),
            MatchKind::AppId => window.matches_app(app_id(&self.value).unwrap_or(&self.value)),
        }
    }
}

fn eq(left: &str, right: &str) -> bool {
    left == right || left.to_lowercase() == right.to_lowercase()
}

impl Action {
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Launch { .. } => "\u{ECAA}",
            Self::OpenFile { .. } => "\u{E8B7}",
            Self::OpenUrl { .. } => "\u{E774}",
            Self::SendKeys { .. } => "\u{E765}",
            Self::System { .. } => "\u{E713}",
            Self::Window { .. } => "\u{E737}",
            Self::Copy { .. } => "\u{E8C8}",
            Self::Feedback { .. } => "\u{E8BD}",
        }
    }

    pub fn path_for_icon(&self) -> Option<&Path> {
        match self {
            Self::Launch {
                program: Program::File(path),
                ..
            }
            | Self::OpenFile { path } => Some(path),
            _ => None,
        }
    }
}

impl Program {
    pub fn matches(&self, window: &RunningWindow, executable: Option<&Path>) -> bool {
        match self {
            Self::File(_) => executable.is_some_and(|path| window.matches(path)),
            Self::App(id) => window.matches_app(id),
        }
    }

    pub fn launch(
        &self,
        owner: HWND,
        arguments: &str,
        directory: Option<&Path>,
        elevated: bool,
    ) -> Result<()> {
        match self {
            Self::File(path) => desktop::launch_program(owner, path, arguments, directory),
            Self::App(id) => shell::launch_app(owner, id, arguments, elevated),
        }
    }
}

pub fn app_id(value: &str) -> Option<&str> {
    if let Some((prefix, id)) = value.split_once(['\\', '/'])
        && prefix.eq_ignore_ascii_case("shell:AppsFolder")
    {
        return (!id.is_empty()).then_some(id);
    }
    let (family, app) = value.split_once('!')?;
    (!family.is_empty() && !app.is_empty() && !value.contains(['\\', '/', ':'])).then_some(value)
}

pub fn path_label(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn open_url(
    owner: HWND,
    url: &str,
    browser: &Browser,
    source: Option<&RunningWindow>,
) -> Result<()> {
    let current = || {
        let path = source?.executable.as_deref()?;
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        matches!(
            name.as_str(),
            "chrome.exe"
                | "msedge.exe"
                | "firefox.exe"
                | "brave.exe"
                | "opera.exe"
                | "vivaldi.exe"
                | "chromium.exe"
                | "zen.exe"
                | "waterfox.exe"
                | "arc.exe"
        )
        .then_some(path)
    };
    let path = match browser {
        Browser::Default => None,
        Browser::Current => current(),
        Browser::Path(path) => Some(path.as_path()),
    };
    if let Some(path) = path {
        let argument = format!("\"{url}\"");
        desktop::launch_program(owner, path, &argument, None)
    } else {
        desktop::shell_open(owner, OsStr::new(url), "", None, false)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopySource {
    Text,
    ProcessPath,
    FilePath,
    FileName,
    FileStem,
    FileDirectory,
}

impl CopySource {
    pub const OPTIONS: [(Self, &str); 6] = [
        (Self::Text, "预设文本"),
        (Self::ProcessPath, "前台程序路径"),
        (Self::FilePath, "选中文件的路径"),
        (Self::FileName, "选中文件的名称"),
        (Self::FileStem, "选中文件的名称（无扩展名）"),
        (Self::FileDirectory, "选中文件所在文件夹"),
    ];

    pub fn read(self, text: &str, source: Option<&RunningWindow>) -> Result<String> {
        match self {
            Self::Text => Ok(text.to_owned()),
            Self::ProcessPath => Ok(source
                .and_then(|source| source.executable.as_ref())
                .context("无法读取打开秋启前的程序路径")?
                .to_string_lossy()
                .into_owned()),
            kind => {
                let window = source.context("打开秋启前没有资源管理器窗口")?;
                let paths = shell::explorer_selection(window.handle()?)?;
                let mut lines = Vec::new();
                for path in &paths {
                    let part = match kind {
                        Self::FilePath => Some(path.as_os_str()),
                        Self::FileName => path.file_name(),
                        Self::FileStem => path.file_stem(),
                        Self::FileDirectory => path.parent().map(Path::as_os_str),
                        _ => unreachable!(),
                    };
                    if let Some(part) = part {
                        let part = part.to_string_lossy();
                        if kind != Self::FileDirectory || !lines.contains(&part) {
                            lines.push(part);
                        }
                    }
                }
                ensure!(!lines.is_empty(), "请先在资源管理器中选择文件或文件夹");
                Ok(lines.join("\r\n"))
            }
        }
    }
}

pub fn write_clipboard(owner: HWND, text: &str) -> Result<()> {
    ensure!(!text.contains('\0'), "剪贴板文本包含无效的空字符");
    let text = desktop::wide(OsStr::new(text));
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, text.len() * size_of::<u16>()) };
    ensure!(
        !memory.is_null(),
        "无法分配剪贴板内存：{}",
        io::Error::last_os_error()
    );
    let result = write_clipboard_memory(owner, memory, &text);
    if result.is_err() {
        unsafe { GlobalFree(memory) };
    }
    result
}

fn write_clipboard_memory(
    owner: HWND,
    memory: windows_sys::Win32::Foundation::HGLOBAL,
    text: &[u16],
) -> Result<()> {
    let buffer = unsafe { GlobalLock(memory) }.cast::<u16>();
    ensure!(
        !buffer.is_null(),
        "无法访问剪贴板内存：{}",
        io::Error::last_os_error()
    );
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len());
        GlobalUnlock(memory);
    }
    for attempt in 0..5 {
        if unsafe { OpenClipboard(owner) } != 0 {
            let result = if unsafe { EmptyClipboard() } != 0
                && !unsafe {
                    SetClipboardData(windows::Win32::System::Ole::CF_UNICODETEXT.0 as u32, memory)
                }
                .is_null()
            {
                Ok(())
            } else {
                Err(io::Error::last_os_error()).context("无法写入剪贴板")
            };
            unsafe { CloseClipboard() };
            return result;
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Err(io::Error::last_os_error()).context("无法打开剪贴板")
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Shortcut(String);

impl Shortcut {
    pub fn parse(text: &str) -> Result<Self> {
        parse_shortcut(text)?;
        Ok(Self(text.trim().to_owned()))
    }

    pub fn label(&self) -> &str {
        &self.0
    }

    pub fn send(&self, target: Option<&RunningWindow>) -> Result<()> {
        let chords = parse_shortcut(&self.0)?;
        let target = target.context("没有可接收快捷键的窗口")?;
        let hwnd = target.handle()?;
        target.activate()?;
        for (index, chord) in chords.iter().enumerate() {
            if index > 0 {
                std::thread::sleep(Duration::from_millis(35));
            }
            ensure!(
                unsafe { GetForegroundWindow() } == hwnd,
                "目标窗口已失去焦点"
            );
            send_chord(chord)?;
        }
        Ok(())
    }
}

fn parse_shortcut(text: &str) -> Result<Vec<Vec<u16>>> {
    ensure!(!text.trim().is_empty(), "请输入快捷键，例如 Ctrl+Shift+Esc");
    text.split([',', '，'])
        .map(|step| {
            let mut chord = Vec::new();
            let mut main = None;
            for key in step.split('+').map(str::trim) {
                let key = key.to_ascii_uppercase();
                let modifier = match key.as_str() {
                    "CTRL" | "CONTROL" => Some(VK_CONTROL),
                    "ALT" => Some(VK_MENU),
                    "SHIFT" => Some(VK_SHIFT),
                    "WIN" | "WINDOWS" => Some(VK_LWIN),
                    _ => None,
                };
                if let Some(modifier) = modifier {
                    if !chord.contains(&modifier) {
                        chord.push(modifier);
                    }
                } else {
                    ensure!(main.is_none(), "每组快捷键只能包含一个主键");
                    let (code, implied_modifiers) =
                        key_code(&key).with_context(|| format!("无法识别按键「{key}」"))?;
                    main = Some(code);
                    for (mask, modifier) in [(1, VK_SHIFT), (2, VK_CONTROL), (4, VK_MENU)] {
                        if implied_modifiers & mask != 0 && !chord.contains(&modifier) {
                            chord.push(modifier);
                        }
                    }
                }
            }
            chord.push(main.context("每组快捷键需要一个主键")?);
            Ok(chord)
        })
        .collect()
}

fn key_code(key: &str) -> Option<(u16, u16)> {
    let code = match key {
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "TAB" => VK_TAB,
        "ENTER" | "RETURN" => VK_RETURN,
        "SPACE" => VK_SPACE,
        "BACKSPACE" => VK_BACK,
        "DELETE" | "DEL" => VK_DELETE,
        "INSERT" | "INS" => VK_INSERT,
        "HOME" => VK_HOME,
        "END" => VK_END,
        "PAGEUP" | "PGUP" => VK_PRIOR,
        "PAGEDOWN" | "PGDN" => VK_NEXT,
        "LEFT" => VK_LEFT,
        "RIGHT" => VK_RIGHT,
        "UP" => VK_UP,
        "DOWN" => VK_DOWN,
        "PRINTSCREEN" | "PRTSC" => VK_SNAPSHOT,
        "PAUSE" => VK_PAUSE,
        "CAPSLOCK" => VK_CAPITAL,
        "NUMLOCK" => VK_NUMLOCK,
        "SCROLLLOCK" => VK_SCROLL,
        "VOLUMEUP" => VK_VOLUME_UP,
        "VOLUMEDOWN" => VK_VOLUME_DOWN,
        "VOLUMEMUTE" => VK_VOLUME_MUTE,
        "MEDIAPLAYPAUSE" => VK_MEDIA_PLAY_PAUSE,
        "MEDIANEXT" => VK_MEDIA_NEXT_TRACK,
        "MEDIAPREVIOUS" => VK_MEDIA_PREV_TRACK,
        "MEDIASTOP" => VK_MEDIA_STOP,
        "NUMPADADD" => VK_ADD,
        "NUMPADSUBTRACT" => VK_SUBTRACT,
        "NUMPADMULTIPLY" => VK_MULTIPLY,
        "NUMPADDIVIDE" => VK_DIVIDE,
        "NUMPADDECIMAL" => VK_DECIMAL,
        _ => {
            if let Some(number) = key.strip_prefix('F').and_then(|v| v.parse::<u16>().ok())
                && (1..=24).contains(&number)
            {
                return Some((VK_F1 + number - 1, 0));
            }
            if let Some(number) = key
                .strip_prefix("NUMPAD")
                .and_then(|v| v.parse::<u16>().ok())
                && number <= 9
            {
                return Some((VK_NUMPAD0 + number, 0));
            }
            if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
                return Some((key.as_bytes()[0] as u16, 0));
            }
            let character = match key {
                "PLUS" => '+',
                "COMMA" => ',',
                _ => {
                    let mut characters = key.chars();
                    let character = characters.next()?;
                    if characters.next().is_some() {
                        return None;
                    }
                    character
                }
            };
            let code = unsafe { VkKeyScanW(u16::try_from(u32::from(character)).ok()?) };
            return (code != -1).then_some((code as u16 & 0xff, (code as u16) >> 8));
        }
    };
    Some((code, 0))
}

pub fn recorded_shortcut(key: u8, modifiers: u8) -> Option<String> {
    let key = u16::from(key);
    if matches!(key, 0 | VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN) {
        return None;
    }
    let name = if (VK_F1..=VK_F24).contains(&key) {
        format!("F{}", key - VK_F1 + 1)
    } else if (VK_NUMPAD0..=VK_NUMPAD9).contains(&key) {
        format!("Numpad{}", key - VK_NUMPAD0)
    } else {
        match key {
            VK_ESCAPE => "Esc".to_owned(),
            VK_TAB => "Tab".to_owned(),
            VK_RETURN => "Enter".to_owned(),
            VK_SPACE => "Space".to_owned(),
            VK_BACK => "Backspace".to_owned(),
            VK_DELETE => "Delete".to_owned(),
            VK_INSERT => "Insert".to_owned(),
            VK_HOME => "Home".to_owned(),
            VK_END => "End".to_owned(),
            VK_PRIOR => "PageUp".to_owned(),
            VK_NEXT => "PageDown".to_owned(),
            VK_LEFT => "Left".to_owned(),
            VK_RIGHT => "Right".to_owned(),
            VK_UP => "Up".to_owned(),
            VK_DOWN => "Down".to_owned(),
            VK_SNAPSHOT => "PrintScreen".to_owned(),
            VK_PAUSE => "Pause".to_owned(),
            VK_CAPITAL => "CapsLock".to_owned(),
            VK_ADD => "NumpadAdd".to_owned(),
            VK_SUBTRACT => "NumpadSubtract".to_owned(),
            VK_MULTIPLY => "NumpadMultiply".to_owned(),
            VK_DIVIDE => "NumpadDivide".to_owned(),
            VK_DECIMAL => "NumpadDecimal".to_owned(),
            _ => {
                let code = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_CHAR) };
                let character = char::from_u32(code).filter(|character| !character.is_control())?;
                match character {
                    '+' => "Plus".to_owned(),
                    ',' => "Comma".to_owned(),
                    _ => character.to_string(),
                }
            }
        }
    };
    let mut keys = Vec::new();
    for (mask, label) in [(2, "Ctrl"), (4, "Alt"), (1, "Shift")] {
        if modifiers & mask != 0 {
            keys.push(label);
        }
    }
    keys.push(&name);
    Some(keys.join("+"))
}

pub fn send_chord(keys: &[u16]) -> Result<()> {
    let input = |key, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags
                    | if matches!(
                        key,
                        VK_LWIN
                            | VK_RWIN
                            | VK_PRIOR
                            | VK_NEXT
                            | VK_END
                            | VK_HOME
                            | VK_LEFT
                            | VK_UP
                            | VK_RIGHT
                            | VK_DOWN
                            | VK_INSERT
                            | VK_DELETE
                            | VK_SNAPSHOT
                            | VK_DIVIDE
                            | VK_NUMLOCK
                    ) {
                        KEYEVENTF_EXTENDEDKEY
                    } else {
                        0
                    },
                ..Default::default()
            },
        },
    };
    let events: Vec<_> = keys
        .iter()
        .map(|&key| input(key, 0))
        .chain(keys.iter().rev().map(|&key| input(key, KEYEVENTF_KEYUP)))
        .collect();
    let sent = unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent == events.len() as u32 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if sent > 0 {
        let releases = &events[keys.len()..];
        unsafe {
            SendInput(
                releases.len() as u32,
                releases.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
    }
    bail!("Windows 未能发送快捷键，目标窗口可能以更高权限运行（{error}）");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_keep_chord_order_and_require_a_main_key() {
        assert_eq!(
            parse_shortcut("Ctrl+Shift+Esc，Win+Left").unwrap(),
            [
                vec![VK_CONTROL, VK_SHIFT, VK_ESCAPE],
                vec![VK_LWIN, VK_LEFT]
            ]
        );
        assert_eq!(parse_shortcut("F12").unwrap(), [vec![VK_F12]]);
        for invalid in ["", "Ctrl", "Ctrl+X+Y", "Win+Unknown", "A,"] {
            assert!(parse_shortcut(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn store_app_paths_accept_shell_prefixes_and_raw_ids() {
        let id = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(app_id(id), Some(id));
        assert_eq!(app_id(&format!("SHELL:AppsFolder/{id}")), Some(id));
        assert_eq!(app_id(r"C:\Tools\hi!.exe"), None);
    }
}
