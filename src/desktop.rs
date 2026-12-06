use std::{
    cell::{Cell, RefCell},
    ffi::{OsStr, c_void},
    io,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};

use anyhow::{Context as _, Result, bail};
use flume::Sender;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT,
            WPARAM,
        },
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    w,
};

pub const WIDTH: i32 = 544;
pub const HEIGHT: i32 = 444;

const HOST_CLASS: *const u16 = w!("AutumnRun.Host");
const TRAY_EVENT: u32 = WM_APP + 1;
const SHOW_EVENT: u32 = WM_APP + 2;
const MENU_SHOW: usize = 1;
const MENU_QUIT: usize = 2;
const APP_ICON_RESOURCE: usize = 101;

thread_local! {
    static HOST: Cell<HWND> = const { Cell::new(null_mut()) };
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

pub enum Event {
    Show,
    Quit,
    Dragging(bool),
    Dropped(Vec<PathBuf>),
}

pub struct Instance(HANDLE);

impl Instance {
    pub fn claim() -> Result<Option<Self>> {
        let handle = unsafe { CreateMutexW(null(), 0, w!("Local\\AutumnRun.Launcher")) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32)).context("无法启动秋启");
        }
        let instance = Self(handle);
        if error == ERROR_ALREADY_EXISTS {
            unsafe {
                let host = FindWindowW(HOST_CLASS, null());
                if !host.is_null() {
                    PostMessageW(host, SHOW_EVENT, 0, 0);
                }
            }
            return Ok(None);
        }
        Ok(Some(instance))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub struct Desktop {
    hwnd: HWND,
    hook: HHOOK,
}

impl Desktop {
    pub fn new(events: Sender<Event>) -> Result<Self> {
        let module = unsafe { GetModuleHandleW(null()) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            lpszClassName: HOST_CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(io::Error::last_os_error()).context("无法注册启动器后台窗口");
        }
        // A hidden top-level window receives the Explorer taskbar recreation broadcast.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                HOST_CLASS,
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                module,
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error()).context("无法创建启动器后台窗口");
        }
        let mut desktop = Self {
            hwnd,
            hook: null_mut(),
        };
        HOST.set(hwnd);
        EVENTS.replace(Some(events));
        TASKBAR_CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
        desktop.hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0) };
        if desktop.hook.is_null() {
            return Err(io::Error::last_os_error()).context("无法监听鼠标中键");
        }
        if !tray_icon(hwnd, NIM_ADD) {
            bail!("无法创建系统托盘图标");
        }
        Ok(desktop)
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        HOST.set(null_mut());
        EVENTS.replace(None);
        unsafe {
            if !self.hook.is_null() {
                UnhookWindowsHookEx(self.hook);
            }
            tray_icon(self.hwnd, NIM_DELETE);
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && message == WM_MBUTTONDOWN as usize {
        HOST.with(|host| unsafe { PostMessageW(host.get(), SHOW_EVENT, 0, 0) });
    }
    // Leave the original middle click available to the application under the cursor.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        SHOW_EVENT => send(Event::Show),
        TRAY_EVENT => match lparam as u32 {
            WM_LBUTTONUP => send(Event::Show),
            WM_CONTEXTMENU | WM_RBUTTONUP => tray_menu(hwnd),
            _ => {}
        },
        message if message != 0 && message == TASKBAR_CREATED.get() => {
            tray_icon(hwnd, NIM_ADD);
        }
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    0
}

fn send(event: Event) {
    EVENTS.with_borrow(|sender| {
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    });
}

fn tray_icon(hwnd: HWND, message: NOTIFY_ICON_MESSAGE) -> bool {
    let mut icon = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY_EVENT,
        hIcon: app_icon(),
        ..Default::default()
    };
    for (slot, unit) in icon
        .szTip
        .iter_mut()
        .zip("秋启 · 鼠标中键打开".encode_utf16())
    {
        *slot = unit;
    }
    unsafe { Shell_NotifyIconW(message, &icon) != 0 }
}

fn app_icon() -> HICON {
    unsafe {
        let module = GetModuleHandleW(null());
        let icon = LoadIconW(module, APP_ICON_RESOURCE as *const u16);
        if icon.is_null() {
            return LoadIconW(null_mut(), IDI_APPLICATION);
        }
        icon
    }
}

fn tray_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, MENU_SHOW, w!("打开秋启"));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("退出"));
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor);
        SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            cursor.x,
            cursor.y,
            0,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        match selected as usize {
            MENU_SHOW => send(Event::Show),
            MENU_QUIT => send(Event::Quit),
            _ => {}
        }
    }
}

pub fn hwnd(window: &gpui::Window) -> HWND {
    let handle = HasWindowHandle::window_handle(window).expect("GPUI Windows window handle");
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        unreachable!("Autumn Run only creates Win32 windows");
    };
    handle.hwnd.get() as HWND
}

pub fn configure_popup(hwnd: HWND) {
    let radius = DWMWCP_ROUND;
    let icon = app_icon();
    unsafe {
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon as LPARAM);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as LPARAM);
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &radius as *const _ as *const c_void,
            size_of_val(&radius) as u32,
        );
    }
}

pub fn show_popup(hwnd: HWND) {
    unsafe {
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            return;
        }
        let mut dpi = 96;
        let mut dpi_y = 96;
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let scale = |size| (size * dpi as i32 + 48) / 96;
        let width = scale(WIDTH).min(info.rcWork.right - info.rcWork.left);
        let height = scale(HEIGHT).min(info.rcWork.bottom - info.rcWork.top);
        let gap = scale(12);
        let x = (cursor.x + gap).clamp(info.rcWork.left, info.rcWork.right - width);
        let y = if cursor.y + gap + height <= info.rcWork.bottom {
            cursor.y + gap
        } else {
            cursor.y - gap - height
        }
        .clamp(info.rcWork.top, info.rcWork.bottom - height);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        SetForegroundWindow(hwnd);
    }
}

pub fn hide_popup(hwnd: HWND) {
    unsafe { ShowWindow(hwnd, SW_HIDE) };
}

pub fn launch(hwnd: HWND, path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("找不到文件，可能已移动或删除");
    }
    let file = wide(path.as_os_str());
    let directory = path.parent().map(|dir| wide(dir.as_os_str()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        hwnd,
        lpVerb: w!("open"),
        lpFile: file.as_ptr(),
        lpDirectory: directory.as_ref().map_or(null(), |dir| dir.as_ptr()),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error()).context("Windows 无法打开该项目");
    }
    Ok(())
}

pub fn show_error(error: &anyhow::Error) {
    let message = wide(OsStr::new(&format!("{error:#}")));
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            w!("秋启"),
            MB_OK | MB_ICONERROR,
        )
    };
}

pub fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}
