use std::{
    cell::{Cell, RefCell},
    ffi::{OsStr, c_void},
    io,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result, bail};
use flume::Sender;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, HWND,
            LPARAM, LRESULT, POINT, RECT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
        },
        Graphics::{Dwm::*, Gdi::*},
        System::{
            LibraryLoader::GetModuleHandleW,
            Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
            Threading::{
                CreateMutexExW, GetCurrentThreadId, OpenProcess, PROCESS_SYNCHRONIZE,
                WaitForSingleObject,
            },
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, IsWindowEnabled, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
                RegisterHotKey, ReleaseCapture, UnregisterHotKey, VK_ESCAPE, VK_F11, VK_LBUTTON,
                VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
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
const DISPLAY_TIMER: usize = 1;
const WAKE_ESCAPE: i32 = 1;
const WAKE_F11: i32 = 2;

static POPUP: AtomicIsize = AtomicIsize::new(0);
static MOVING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static HOST: Cell<HWND> = const { Cell::new(null_mut()) };
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static NIGHT_DISPLAY: Cell<bool> = const { Cell::new(false) };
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
    hook: Option<MouseHook>,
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
        let mut desktop = Self { hwnd, hook: None };
        HOST.set(hwnd);
        EVENTS.replace(Some(events));
        TASKBAR_CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
        desktop.hook = Some(MouseHook::start(hwnd).context("无法监听鼠标中键")?);
        if !tray_icon(hwnd, NIM_ADD) {
            bail!("无法创建系统托盘图标");
        }
        tracing::info!("tray icon and global middle-click hook registered");
        Ok(desktop)
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        tracing::debug!("unregistering tray icon and mouse hook");
        if let Some(hook) = self.hook.take() {
            hook.stop();
        }
        stop_night_display(self.hwnd);
        HOST.set(null_mut());
        EVENTS.replace(None);
        unsafe {
            tray_icon(self.hwnd, NIM_DELETE);
            DestroyWindow(self.hwnd);
        }
    }
}

struct MouseHook {
    thread_id: u32,
    thread: JoinHandle<()>,
}

impl MouseHook {
    fn start(host: HWND) -> Result<Self> {
        let host = host as isize;
        let (started, ready) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("mouse-hook".into())
            .spawn(move || unsafe {
                HOST.set(host as HWND);
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let mut message = MSG::default();
                // Create the queue before publishing the thread ID so shutdown can always signal it.
                PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
                let module = GetModuleHandleW(null());
                let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0);
                if hook.is_null() {
                    let _ = started.send(Err(io::Error::last_os_error()));
                    return;
                }
                if started.send(Ok(GetCurrentThreadId())).is_ok() {
                    // Windows dispatches low-level input callbacks on this message loop.
                    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                        DispatchMessageW(&message);
                    }
                }
                UnhookWindowsHookEx(hook);
            })?;
        let thread_id = ready.recv().context("鼠标监听线程未能启动")??;
        Ok(Self { thread_id, thread })
    }

    fn stop(self) {
        if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } != 0
            || self.thread.is_finished()
        {
            let _ = self.thread.join();
        } else {
            tracing::warn!(error = %io::Error::last_os_error(), "could not stop mouse hook thread");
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
                let popup = POPUP.load(Ordering::Relaxed) as HWND;
                // The hook runs before Windows updates the state of the released button.
                if !MOVING.load(Ordering::Relaxed)
                    && !popup.is_null()
                    && unsafe { IsWindowVisible(popup) != 0 && IsWindowEnabled(popup) != 0 }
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
    let host = HOST.get();
    if !host.is_null() && unsafe { PostMessageW(host, message, wparam, lparam) } == 0 {
        tracing::warn!(message, error = %io::Error::last_os_error(), "failed to queue desktop message");
    }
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
        WM_TIMER if wparam == DISPLAY_TIMER && NIGHT_DISPLAY.get() => set_display_power(false),
        WM_HOTKEY if matches!(wparam as i32, WAKE_ESCAPE | WAKE_F11) => stop_night_display(hwnd),
        TRAY_EVENT => match lparam as u32 {
            WM_CONTEXTMENU | WM_RBUTTONUP => tray_menu(hwnd),
            _ => {}
        },
        message if message != 0 && message == TASKBAR_CREATED.get() => {
            if tray_icon(hwnd, NIM_ADD) {
                tracing::info!("restored tray icon after Explorer restart");
            } else {
                tracing::warn!("failed to restore tray icon after Explorer restart");
            }
        }
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    0
}

fn send(event: Event) {
    EVENTS.with_borrow(|sender| {
        if let Some(sender) = sender
            && sender.send(event).is_err()
        {
            tracing::debug!("desktop event receiver has closed");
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
            tracing::warn!(error = %io::Error::last_os_error(), "failed to create tray menu");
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
        POPUP.store(hwnd as isize, Ordering::Relaxed);
        if elevated {
            // Explorer can send legacy file drops across integrity levels.
            for message in [WM_DROPFILES, WM_COPYDATA, WM_COPYGLOBALDATA] {
                if ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, null_mut()) == 0 {
                    tracing::warn!(message, error = %io::Error::last_os_error(), "failed to enable elevated file drops");
                }
            }
            DragAcceptFiles(hwnd, 1);
        }
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon as LPARAM);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as LPARAM);
        let result = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &radius as *const _ as *const c_void,
            size_of_val(&radius) as u32,
        );
        if result < 0 {
            tracing::debug!(hresult = %format_args!("0x{:08x}", result as u32), "window corner preference unavailable");
        }
    }
    tracing::debug!(elevated, "configured launcher window");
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
        WM_ENTERSIZEMOVE => MOVING.store(true, Ordering::Relaxed),
        WM_EXITSIZEMOVE => MOVING.store(false, Ordering::Relaxed),
        WM_WINDOWPOSCHANGING if MOVING.load(Ordering::Relaxed) && lparam != 0 => {
            constrain_popup_move(hwnd, unsafe { &mut *(lparam as *mut WINDOWPOS) });
        }
        WM_DROPFILES => {
            let paths = shell::receive_drop(wparam as HDROP);
            if !paths.is_empty() {
                send(Event::Dropped(paths));
            }
            return 0;
        }
        WM_NCDESTROY => {
            POPUP.store(0, Ordering::Relaxed);
            MOVING.store(false, Ordering::Relaxed);
            unsafe { RemoveWindowSubclass(hwnd, Some(popup_proc), id) };
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn monitor_work_area(monitor: HMONITOR) -> io::Result<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.rcWork)
}

fn popup_size_in_work_area(work: RECT, width: i32, height: i32) -> (i32, i32) {
    (
        width.min(work.right - work.left),
        height.min(work.bottom - work.top),
    )
}

fn constrain_popup_move(hwnd: HWND, position: &mut WINDOWPOS) {
    let unchanged_flags = position.flags & (SWP_NOMOVE | SWP_NOSIZE);
    if unchanged_flags == (SWP_NOMOVE | SWP_NOSIZE) {
        return;
    }
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return;
    }
    // Follow the pointer across monitors even when the window is held at a shared edge.
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let Ok(work) = monitor_work_area(monitor) else {
        return;
    };
    let mut current = RECT::default();
    if unchanged_flags != 0 && unsafe { GetWindowRect(hwnd, &mut current) } == 0 {
        return;
    }
    let (x, y) = if position.flags & SWP_NOMOVE != 0 {
        (current.left, current.top)
    } else {
        (position.x, position.y)
    };
    let (width, height) = if position.flags & SWP_NOSIZE != 0 {
        (current.right - current.left, current.bottom - current.top)
    } else {
        (position.cx, position.cy)
    };
    let (fitted_width, fitted_height) = popup_size_in_work_area(work, width, height);
    let (fitted_x, fitted_y) = clamp_popup_origin(work, x, y, fitted_width, fitted_height);
    if (fitted_x, fitted_y) != (x, y) {
        position.flags &= !SWP_NOMOVE;
        (position.x, position.y) = (fitted_x, fitted_y);
    }
    if (fitted_width, fitted_height) != (width, height) {
        position.flags &= !SWP_NOSIZE;
        (position.cx, position.cy) = (fitted_width, fitted_height);
    }
}

pub fn show_popup(hwnd: HWND, cursor: POINT, placement: PopupPlacement) {
    unsafe {
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let work = match monitor_work_area(monitor) {
            Ok(work) => work,
            Err(error) => {
                tracing::warn!(cursor_x = cursor.x, cursor_y = cursor.y, ?placement, %error, "monitor working area unavailable; showing at the current position");
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
                return;
            }
        };
        let mut dpi = 96;
        let mut dpi_y = 96;
        let result = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        if result < 0 {
            dpi = 96;
            tracing::warn!(hresult = %format_args!("0x{:08x}", result as u32), "monitor DPI unavailable; using 96 DPI");
        }
        let scale = |size| (size * dpi as i32 + 48) / 96;
        let (width, height) = popup_size_in_work_area(work, scale(WIDTH), scale(HEIGHT));
        let (x, y) = popup_origin(work, cursor, width, height, scale(12), placement);
        tracing::debug!(
            cursor_x = cursor.x,
            cursor_y = cursor.y,
            work_area = ?(work.left, work.top, work.right, work.bottom),
            dpi,
            ?placement,
            x, y, width, height,
            "calculated popup bounds",
        );
        if SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        ) == 0
        {
            tracing::error!(error = %io::Error::last_os_error(), "Windows could not show the launcher at the calculated position");
        }
        // GPUI can apply Windows' suggested bounds during a monitor DPI change.
        let mut bounds = RECT::default();
        if GetWindowRect(hwnd, &mut bounds) != 0
            && (bounds.left, bounds.top, bounds.right, bounds.bottom)
                != (x, y, x.saturating_add(width), y.saturating_add(height))
        {
            tracing::debug!(actual_bounds = ?(bounds.left, bounds.top, bounds.right, bounds.bottom), "reapplying popup bounds after the native window adjusted them");
            if SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            ) == 0
            {
                tracing::warn!(error = %io::Error::last_os_error(), "failed to reapply popup bounds");
            }
        }
        if GetWindowRect(hwnd, &mut bounds) != 0 {
            tracing::debug!(actual_bounds = ?(bounds.left, bounds.top, bounds.right, bounds.bottom), visible = popup_is_visible(hwnd), "popup placement finished");
        } else {
            tracing::warn!(error = %io::Error::last_os_error(), "could not read the final popup bounds");
        }
        if SetForegroundWindow(hwnd) == 0 && GetForegroundWindow() != hwnd {
            tracing::warn!("Windows declined to make the launcher the foreground window");
        }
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
    let (x, y) = match placement.anchor {
        PopupAnchor::Cursor => {
            let y = if cursor.y + gap <= work.bottom - height {
                cursor.y + gap
            } else {
                cursor.y - gap - height
            };
            (cursor.x + gap, y)
        }
        PopupAnchor::TopLeft => (cursor.x, cursor.y),
        PopupAnchor::TopCenter => (cursor.x - width / 2, cursor.y),
        PopupAnchor::TopRight => (cursor.x - width, cursor.y),
        PopupAnchor::MiddleLeft => (cursor.x, cursor.y - height / 2),
        PopupAnchor::Center => (cursor.x - width / 2, cursor.y - height / 2),
        PopupAnchor::MiddleRight => (cursor.x - width, cursor.y - height / 2),
        PopupAnchor::BottomLeft => (cursor.x, cursor.y - height),
        PopupAnchor::BottomCenter => (cursor.x - width / 2, cursor.y - height),
        PopupAnchor::BottomRight => (cursor.x - width, cursor.y - height),
    };
    clamp_popup_origin(
        work,
        x.saturating_add(placement.horizontal_offset),
        y.saturating_add(placement.vertical_offset),
        width,
        height,
    )
}

fn clamp_popup_origin(work: RECT, x: i32, y: i32, width: i32, height: i32) -> (i32, i32) {
    (
        x.clamp(work.left, work.right - width),
        y.clamp(work.top, work.bottom - height),
    )
}

#[cfg(test)]
mod popup_position_tests {
    use super::*;

    const WORK: RECT = RECT {
        left: -1280,
        top: 40,
        right: 0,
        bottom: 1000,
    };
    const ANCHORS: [(PopupAnchor, i32, i32); 9] = [
        (PopupAnchor::TopLeft, 0, 0),
        (PopupAnchor::TopCenter, 272, 0),
        (PopupAnchor::TopRight, 544, 0),
        (PopupAnchor::MiddleLeft, 0, 222),
        (PopupAnchor::Center, 272, 222),
        (PopupAnchor::MiddleRight, 544, 222),
        (PopupAnchor::BottomLeft, 0, 444),
        (PopupAnchor::BottomCenter, 272, 444),
        (PopupAnchor::BottomRight, 544, 444),
    ];

    #[test]
    fn aligns_each_window_point_to_the_mouse_when_it_fits() {
        let cursor = POINT {
            x: (WORK.left + WORK.right) / 2,
            y: (WORK.top + WORK.bottom) / 2,
        };
        for (anchor, point_x, point_y) in ANCHORS {
            let placement = PopupPlacement {
                anchor,
                ..PopupPlacement::default()
            };
            let (x, y) = popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement);
            assert_eq!(
                (x + point_x, y + point_y),
                (cursor.x, cursor.y),
                "{anchor:?}"
            );
        }
    }

    #[test]
    fn fits_each_anchor_at_all_four_work_area_corners() {
        for (anchor, _, _) in ANCHORS {
            let placement = PopupPlacement {
                anchor,
                ..PopupPlacement::default()
            };
            for mouse_x in [WORK.left, WORK.right - 1] {
                for mouse_y in [WORK.top, WORK.bottom - 1] {
                    let cursor = POINT {
                        x: mouse_x,
                        y: mouse_y,
                    };
                    let (x, y) = popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement);
                    assert!((WORK.left..=WORK.right - WIDTH).contains(&x), "{anchor:?}");
                    assert!((WORK.top..=WORK.bottom - HEIGHT).contains(&y), "{anchor:?}");
                }
            }
        }
    }

    #[test]
    fn explicit_anchor_offsets_move_the_window_after_alignment() {
        let cursor = POINT { x: -850, y: 500 };
        let placement = PopupPlacement {
            anchor: PopupAnchor::Center,
            horizontal_offset: -24,
            vertical_offset: 30,
        };
        assert_eq!(
            popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement),
            (-1146, 308)
        );
        let placement = PopupPlacement {
            horizontal_offset: 24,
            vertical_offset: -30,
            ..placement
        };
        assert_eq!(
            popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement),
            (-1098, 248)
        );
    }

    #[test]
    fn clamps_the_final_position_after_applying_offsets() {
        let cursor = POINT { x: -1250, y: 850 };
        let placement = PopupPlacement {
            anchor: PopupAnchor::Center,
            horizontal_offset: 280,
            vertical_offset: -230,
        };
        assert_eq!(
            popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement),
            (-1242, 398)
        );

        let placement = PopupPlacement {
            horizontal_offset: i32::MIN,
            vertical_offset: i32::MAX,
            ..placement
        };
        assert_eq!(
            popup_origin(WORK, cursor, WIDTH, HEIGHT, 12, placement),
            (WORK.left, WORK.bottom - HEIGHT)
        );
    }

    #[test]
    fn automatic_placement_flips_above_the_pointer_and_stays_on_screen() {
        let placement = PopupPlacement {
            horizontal_offset: 24,
            vertical_offset: -10,
            ..PopupPlacement::default()
        };
        assert_eq!(
            popup_origin(
                WORK,
                POINT { x: -1000, y: 800 },
                WIDTH,
                HEIGHT,
                12,
                placement
            ),
            (-964, 334)
        );
        assert_eq!(
            popup_origin(WORK, POINT { x: -16, y: 880 }, WIDTH, HEIGHT, 12, placement),
            (-544, 414)
        );
    }
}

pub fn hide_popup(hwnd: HWND, reason: &'static str) {
    if unsafe { ShowWindow(hwnd, SW_HIDE) } != 0 {
        tracing::debug!(reason, "popup hidden");
    }
}

pub fn move_popup(hwnd: HWND) {
    unsafe {
        ReleaseCapture();
        if PostMessageW(hwnd, WM_SYSCOMMAND, (SC_MOVE | HTCAPTION) as WPARAM, 0) == 0 {
            tracing::warn!(error = %io::Error::last_os_error(), "failed to start moving the popup");
        }
    }
}

pub fn popup_is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) != 0 }
}

pub fn dismiss_unfocused(hwnd: HWND) {
    if !mouse_button_held(None) && unsafe { GetForegroundWindow() != hwnd } {
        hide_popup(hwnd, "focus lost");
    }
}

pub fn set_display_power(on: bool) {
    unsafe {
        SendNotifyMessageW(
            HWND_BROADCAST,
            WM_SYSCOMMAND,
            SC_MONITORPOWER as usize,
            if on { -1 } else { 2 },
        );
    }
}

pub fn toggle_night_display(owner: HWND) -> Result<()> {
    let host = HOST.get();
    if NIGHT_DISPLAY.get() {
        stop_night_display(host);
        return Ok(());
    }
    if !confirm(
        owner,
        "开启夜间息屏？电脑会继续运行。按 Esc 或 Ctrl+Alt+Shift+F11 退出并点亮显示器。",
    ) {
        return Ok(());
    }
    unsafe {
        let escape = RegisterHotKey(host, WAKE_ESCAPE, MOD_NOREPEAT, VK_ESCAPE.into()) != 0;
        let f11 = RegisterHotKey(
            host,
            WAKE_F11,
            MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
            VK_F11.into(),
        ) != 0;
        anyhow::ensure!(escape || f11, "退出夜间息屏的快捷键已被占用");
        NIGHT_DISPLAY.set(true);
        if SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) == 0
            || SetTimer(host, DISPLAY_TIMER, 1000, None) == 0
        {
            stop_night_display(host);
            bail!("Windows 无法启动夜间息屏");
        }
    }
    Ok(())
}

fn stop_night_display(host: HWND) {
    if NIGHT_DISPLAY.replace(false) {
        unsafe {
            KillTimer(host, DISPLAY_TIMER);
            UnregisterHotKey(host, WAKE_ESCAPE);
            UnregisterHotKey(host, WAKE_F11);
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        set_display_power(true);
    }
}

pub fn launch(hwnd: HWND, path: &Path) -> Result<()> {
    launch_program(hwnd, path, "", None)
}

pub fn launch_program(
    hwnd: HWND,
    path: &Path,
    arguments: &str,
    directory: Option<&Path>,
) -> Result<()> {
    if !path.is_file() {
        bail!("找不到文件，可能已移动或删除");
    }
    let directory = directory.or_else(|| path.parent());
    shell_open(hwnd, path.as_os_str(), arguments, directory, false)
}

pub fn shell_open(
    hwnd: HWND,
    target: &OsStr,
    arguments: &str,
    directory: Option<&Path>,
    elevated: bool,
) -> Result<()> {
    let file = wide(target);
    let arguments = (!arguments.is_empty()).then(|| wide(OsStr::new(arguments)));
    let directory = directory.map(|dir| wide(dir.as_os_str()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        hwnd,
        lpVerb: if elevated { w!("runas") } else { w!("open") },
        lpFile: file.as_ptr(),
        lpParameters: arguments.as_ref().map_or(null(), |args| args.as_ptr()),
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
    tracing::error!(error = %format_args!("{error:#}"), "showing an application error dialog");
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

pub fn confirm(owner: HWND, message: &str) -> bool {
    let message = wide(OsStr::new(message));
    unsafe {
        MessageBoxW(
            owner,
            message.as_ptr(),
            w!("秋启"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub fn inform(owner: HWND, title: &str, message: &str) {
    let title = wide(OsStr::new(title));
    let message = wide(OsStr::new(message));
    unsafe {
        MessageBoxW(
            owner,
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        )
    };
}

pub fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

pub fn wait_for_process(pid: u32) -> Result<()> {
    tracing::debug!(parent_pid = pid, "waiting for the previous process to exit");
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(());
        }
        return Err(error).context("无法等待旧进程退出");
    }
    let waited = unsafe { WaitForSingleObject(handle, 30_000) };
    let error = (waited == WAIT_FAILED).then(io::Error::last_os_error);
    unsafe { CloseHandle(handle) };
    if let Some(error) = error {
        return Err(error).with_context(|| format!("无法等待旧进程 {pid} 退出"));
    }
    if waited != WAIT_OBJECT_0 {
        bail!("旧进程未在预期时间内退出");
    }
    Ok(())
}
