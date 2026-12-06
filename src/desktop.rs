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
            CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, HWND,
            LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
        },
        Graphics::{Dwm::*, Gdi::*},
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{CreateMutexExW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
            },
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    w,
};

use crate::{
    shell,
    store::{PopupAnchor, PopupPlacement},
};

pub const WIDTH: i32 = 544;
pub const HEIGHT: i32 = 444;

const HOST_CLASS: *const u16 = w!("AutumnRun.Host");
const TRAY_EVENT: u32 = WM_APP + 1;
const MIDDLE_CLICK_EVENT: u32 = WM_APP + 2;
const OUTSIDE_RELEASE_EVENT: u32 = WM_APP + 3;
const MENU_QUIT: usize = 1;
const APP_ICON_RESOURCE: usize = 101;
const WM_COPYGLOBALDATA: u32 = 0x0049;

thread_local! {
    static HOST: Cell<HWND> = const { Cell::new(null_mut()) };
    static POPUP: Cell<HWND> = const { Cell::new(null_mut()) };
    static MOVING: Cell<bool> = const { Cell::new(false) };
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

pub enum Event {
    MiddleClick(POINT),
    Quit,
    FocusLost,
    OutsideRelease,
    Dropped(Vec<PathBuf>),
}

pub struct Instance(HANDLE);

impl Instance {
    pub fn claim() -> Result<Option<Self>> {
        let handle = unsafe {
            CreateMutexExW(
                null(),
                w!("Local\\AutumnRun.Launcher"),
                0,
                PROCESS_SYNCHRONIZE,
            )
        };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32)).context("无法启动秋启");
        }
        let instance = Self(handle);
        if error == ERROR_ALREADY_EXISTS {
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
    if code == HC_ACTION as i32 {
        let mouse = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        match message as u32 {
            WM_MBUTTONDOWN => {
                post_to_host(
                    MIDDLE_CLICK_EVENT,
                    mouse.pt.x as WPARAM,
                    mouse.pt.y as LPARAM,
                );
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_XBUTTONUP => {
                let released = match message as u32 {
                    WM_LBUTTONUP => VK_LBUTTON,
                    WM_RBUTTONUP => VK_RBUTTON,
                    _ if mouse.mouseData >> 16 == u32::from(XBUTTON1) => VK_XBUTTON1,
                    _ => VK_XBUTTON2,
                };
                let popup = POPUP.get();
                // The hook runs before Windows updates the state of the released button.
                if !MOVING.get()
                    && !popup.is_null()
                    && unsafe { IsWindowVisible(popup) != 0 }
                    && !mouse_button_held(Some(released))
                {
                    let mut bounds = RECT::default();
                    if unsafe {
                        GetWindowRect(popup, &mut bounds) != 0 && PtInRect(&bounds, mouse.pt) == 0
                    } {
                        post_to_host(OUTSIDE_RELEASE_EVENT, 0, 0);
                    }
                }
            }
            _ => {}
        }
    }
    // Leave the original middle click available to the application under the cursor.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

fn post_to_host(message: u32, wparam: WPARAM, lparam: LPARAM) {
    unsafe { PostMessageW(HOST.get(), message, wparam, lparam) };
}

fn mouse_button_held(except: Option<u16>) -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(|key| Some(key) != except && unsafe { GetAsyncKeyState(i32::from(key)) < 0 })
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        MIDDLE_CLICK_EVENT => send(Event::MiddleClick(POINT {
            x: wparam as i32,
            y: lparam as i32,
        })),
        OUTSIDE_RELEASE_EVENT => send(Event::OutsideRelease),
        TRAY_EVENT => match lparam as u32 {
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
        if selected as usize == MENU_QUIT {
            send(Event::Quit);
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

pub fn configure_popup(hwnd: HWND, elevated: bool) -> Result<()> {
    let radius = DWMWCP_ROUND;
    let icon = app_icon();
    unsafe {
        if SetWindowSubclass(hwnd, Some(popup_proc), 1, 0) == 0 {
            return Err(io::Error::last_os_error()).context("无法监听启动器窗口");
        }
        POPUP.set(hwnd);
        if elevated {
            // Explorer can send legacy file drops across integrity levels.
            for message in [WM_DROPFILES, WM_COPYDATA, WM_COPYGLOBALDATA] {
                ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, null_mut());
            }
            DragAcceptFiles(hwnd, 1);
        }
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon as LPARAM);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as LPARAM);
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &radius as *const _ as *const c_void,
            size_of_val(&radius) as u32,
        );
    }
    Ok(())
}

unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_ACTIVATE if wparam as u16 == WA_INACTIVE as u16 && !mouse_button_held(None) => {
            send(Event::FocusLost);
        }
        WM_ENTERSIZEMOVE => MOVING.set(true),
        WM_EXITSIZEMOVE => MOVING.set(false),
        WM_DROPFILES => {
            let paths = shell::receive_drop(wparam as HDROP);
            if !paths.is_empty() {
                send(Event::Dropped(paths));
            }
            return 0;
        }
        WM_NCDESTROY => {
            POPUP.set(null_mut());
            unsafe { RemoveWindowSubclass(hwnd, Some(popup_proc), id) };
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

pub fn show_popup(hwnd: HWND, cursor: POINT, placement: PopupPlacement) {
    unsafe {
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
        let (x, y) = popup_origin(info.rcWork, cursor, width, height, scale(12), placement);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        // GPUI can apply Windows' suggested bounds during a monitor DPI change.
        let mut bounds = RECT::default();
        if placement.anchor != PopupAnchor::Cursor
            && GetWindowRect(hwnd, &mut bounds) != 0
            && (bounds.left, bounds.top, bounds.right, bounds.bottom)
                != (x, y, x + width, y + height)
        {
            SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        SetForegroundWindow(hwnd);
    }
}

fn popup_origin(
    work: RECT,
    cursor: POINT,
    width: i32,
    height: i32,
    gap: i32,
    placement: PopupPlacement,
) -> (i32, i32) {
    let right = work.right - width;
    let bottom = work.bottom - height;
    let center_x = work.left + (right - work.left) / 2;
    let center_y = work.top + (bottom - work.top) / 2;
    let (x, y) = match placement.anchor {
        PopupAnchor::Cursor => {
            let y = if cursor.y + gap <= bottom {
                cursor.y + gap
            } else {
                cursor.y - gap - height
            };
            (cursor.x + gap, y)
        }
        PopupAnchor::TopLeft => (work.left, work.top),
        PopupAnchor::TopCenter => (center_x, work.top),
        PopupAnchor::TopRight => (right, work.top),
        PopupAnchor::MiddleLeft => (work.left, center_y),
        PopupAnchor::Center => (center_x, center_y),
        PopupAnchor::MiddleRight => (right, center_y),
        PopupAnchor::BottomLeft => (work.left, bottom),
        PopupAnchor::BottomCenter => (center_x, bottom),
        PopupAnchor::BottomRight => (right, bottom),
    };
    (
        x.saturating_add(placement.horizontal_offset)
            .clamp(work.left, right),
        y.clamp(work.top, bottom),
    )
}

#[cfg(test)]
mod popup_position_tests {
    use super::*;

    const WORK: RECT = RECT {
        left: -1280,
        top: 40,
        right: 0,
        bottom: 900,
    };

    #[test]
    fn aligns_all_nine_window_points_to_the_work_area() {
        let cursor = POINT { x: -300, y: 500 };
        for (anchor, x, y) in [
            (PopupAnchor::TopLeft, -1280, 40),
            (PopupAnchor::TopCenter, -912, 40),
            (PopupAnchor::TopRight, -544, 40),
            (PopupAnchor::MiddleLeft, -1280, 248),
            (PopupAnchor::Center, -912, 248),
            (PopupAnchor::MiddleRight, -544, 248),
            (PopupAnchor::BottomLeft, -1280, 456),
            (PopupAnchor::BottomCenter, -912, 456),
            (PopupAnchor::BottomRight, -544, 456),
        ] {
            let placement = PopupPlacement {
                anchor,
                horizontal_offset: 0,
            };
            assert_eq!(
                popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement),
                (x, y)
            );
        }
    }

    #[test]
    fn offset_moves_only_horizontally_and_stops_at_the_edges() {
        let cursor = POINT { x: -1000, y: 800 };
        let origin = |anchor, horizontal_offset| {
            popup_origin(
                WORK,
                cursor,
                WIDTH,
                HEIGHT,
                12,
                PopupPlacement {
                    anchor,
                    horizontal_offset,
                },
            )
        };
        assert_eq!(origin(PopupAnchor::TopCenter, -24), (-936, 40));
        assert_eq!(origin(PopupAnchor::TopCenter, 24), (-888, 40));
        assert_eq!(origin(PopupAnchor::TopCenter, i32::MIN), (-1280, 40));
        assert_eq!(origin(PopupAnchor::TopCenter, i32::MAX), (-544, 40));
        assert_eq!(origin(PopupAnchor::Cursor, 0), (-988, 344));
        assert_eq!(origin(PopupAnchor::Cursor, 24), (-964, 344));
    }
}

pub fn hide_popup(hwnd: HWND) {
    unsafe { ShowWindow(hwnd, SW_HIDE) };
}

pub fn move_popup(hwnd: HWND) {
    unsafe {
        ReleaseCapture();
        PostMessageW(hwnd, WM_SYSCOMMAND, (SC_MOVE | HTCAPTION) as WPARAM, 0);
    }
}

pub fn popup_is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) != 0 }
}

pub fn dismiss_unfocused(hwnd: HWND) {
    if !mouse_button_held(None) && unsafe { GetForegroundWindow() != hwnd } {
        hide_popup(hwnd);
    }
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

pub fn wait_for_process(pid: u32) -> Result<()> {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(());
        }
        return Err(error).context("无法等待旧进程退出");
    }
    let waited = unsafe { WaitForSingleObject(handle, 30_000) };
    unsafe { CloseHandle(handle) };
    if waited != WAIT_OBJECT_0 {
        bail!("旧进程未在预期时间内退出");
    }
    Ok(())
}
