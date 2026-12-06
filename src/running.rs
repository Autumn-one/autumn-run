use std::{
    collections::HashMap,
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    process,
};

use anyhow::{Result, ensure};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    Storage::Packaging::Appx::GetApplicationUserModelId,
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::*,
};

use crate::{shell, store};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningWindow {
    hwnd: isize,
    pid: u32,
    app_pid: u32,
    pub title: String,
    pub executable: Option<PathBuf>,
    pub class: String,
    pub app_id: Option<String>,
}

impl RunningWindow {
    pub fn matches(&self, target: &Path) -> bool {
        self.executable
            .as_deref()
            .is_some_and(|path| store::same_path(path, target))
    }

    pub fn activate(&self) -> Result<()> {
        tracing::debug!(
            target_pid = self.pid,
            hwnd = self.hwnd,
            "activating running window"
        );
        let hwnd = self.handle()?;
        unsafe {
            if IsIconic(hwnd) != 0 && ShowWindowAsync(hwnd, SW_RESTORE) == 0 {
                tracing::debug!(
                    target_pid = self.pid,
                    "Windows declined to restore the minimized window"
                );
            }
            ensure!(
                SetForegroundWindow(hwnd) != 0 || GetForegroundWindow() == hwnd,
                "Windows 未能激活该窗口",
            );
        }
        Ok(())
    }

    pub fn handle(&self) -> Result<HWND> {
        let hwnd = self.hwnd as HWND;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != self.pid {
            tracing::debug!(
                hwnd = self.hwnd,
                recorded_pid = self.pid,
                actual_pid = pid,
                class = self.class,
                "launcher target is no longer available"
            );
        }
        ensure!(pid == self.pid, "该窗口已关闭");
        Ok(hwnd)
    }

    pub fn app_pid(&self) -> u32 {
        self.app_pid
    }

    pub fn closeable_pid(&self) -> Result<u32> {
        let hwnd = self.handle()?;
        let mut shell_pid = 0;
        unsafe { GetWindowThreadProcessId(GetShellWindow(), &mut shell_pid) };
        ensure!(self.app_pid != shell_pid, "不能结束负责 Windows 桌面的进程");
        if self.class == "ApplicationFrameWindow" {
            let mut identity = ProcessIdentity::default();
            unsafe {
                EnumChildWindows(
                    hwnd,
                    Some(collect_frame_app),
                    (&mut identity as *mut ProcessIdentity) as LPARAM,
                )
            };
            ensure!(
                identity.pid == self.app_pid,
                "商店应用进程已退出，或 Windows 未提供该进程"
            );
        }
        Ok(self.app_pid)
    }

    pub fn matches_app(&self, id: &str) -> bool {
        self.app_id
            .as_deref()
            .is_some_and(|app| app.eq_ignore_ascii_case(id))
    }
}

#[derive(Default)]
struct WindowList {
    windows: Vec<RunningWindow>,
    processes: HashMap<u32, ProcessIdentity>,
}

#[derive(Default)]
struct ProcessIdentity {
    pid: u32,
    path: Option<PathBuf>,
    app_id: Option<String>,
}

pub fn list() -> Vec<RunningWindow> {
    let mut list = WindowList::default();
    // EnumWindows visits the frontmost windows first, so matching prefers the last used window.
    let enumerated = unsafe {
        EnumWindows(
            Some(collect_window),
            (&mut list as *mut WindowList) as LPARAM,
        )
    };
    if enumerated == 0 {
        tracing::warn!(error = %io::Error::last_os_error(), "Windows could not enumerate running windows");
    }
    list.windows
}

unsafe extern "system" fn collect_window(hwnd: HWND, data: LPARAM) -> i32 {
    let list = unsafe { &mut *(data as *mut WindowList) };
    if let Some((pid, title)) = visible_window(hwnd) {
        let identity = list
            .processes
            .entry(pid)
            .or_insert_with(|| process_identity(pid));
        list.windows
            .push(window_details(hwnd, pid, title, identity));
    }
    1
}

pub fn foreground() -> Option<RunningWindow> {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 || pid == process::id() || hwnd == unsafe { GetShellWindow() } {
        return None;
    }
    Some(window_details(
        hwnd,
        pid,
        window_title(hwnd),
        &process_identity(pid),
    ))
}

fn window_details(
    hwnd: HWND,
    pid: u32,
    title: String,
    identity: &ProcessIdentity,
) -> RunningWindow {
    let mut buffer = [0u16; 256];
    let count = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    let class = String::from_utf16_lossy(&buffer[..count as usize]);
    let mut app_id = shell::window_app_id(hwnd as isize).or_else(|| identity.app_id.clone());
    let mut executable = identity.path.clone();
    let mut app_pid = pid;
    if class == "ApplicationFrameWindow" {
        let mut app = ProcessIdentity::default();
        unsafe {
            EnumChildWindows(
                hwnd,
                Some(collect_frame_app),
                (&mut app as *mut ProcessIdentity) as LPARAM,
            )
        };
        app_id = app.app_id.or(app_id);
        executable = app.path.or(executable);
        if app.pid != 0 {
            app_pid = app.pid;
        }
    }
    RunningWindow {
        hwnd: hwnd as isize,
        pid,
        app_pid,
        title,
        executable,
        class,
        app_id,
    }
}

unsafe extern "system" fn collect_frame_app(hwnd: HWND, data: LPARAM) -> i32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let app = process_identity(pid);
    if app.app_id.is_some() {
        unsafe { *(data as *mut ProcessIdentity) = app };
        return 0;
    }
    1
}

fn visible_window(hwnd: HWND) -> Option<(u32, String)> {
    let mut pid = 0;
    let mut cloaked = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0
            || pid == process::id()
            || hwnd == GetShellWindow()
            || IsWindowVisible(hwnd) == 0
        {
            return None;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_EX_APPWINDOW == 0
            && (style & WS_EX_TOOLWINDOW != 0 || !GetWindow(hwnd, GW_OWNER).is_null())
        {
            return None;
        }
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return None;
        }
        let title = window_title(hwnd);
        (!title.trim().is_empty()).then_some((pid, title))
    }
}

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        let mut title = vec![0u16; length as usize + 1];
        let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        String::from_utf16_lossy(&title[..length as usize])
    }
}

fn process_identity(pid: u32) -> ProcessIdentity {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return ProcessIdentity::default();
        }
        let mut path = vec![0; 32_768];
        let mut length = path.len() as u32;
        let result = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length);
        let path =
            (result != 0).then(|| PathBuf::from(OsString::from_wide(&path[..length as usize])));
        let mut length = 0;
        GetApplicationUserModelId(process, &mut length, std::ptr::null_mut());
        let app_id = if length > 1 {
            let mut id = vec![0u16; length as usize];
            (GetApplicationUserModelId(process, &mut length, id.as_mut_ptr()) == 0)
                .then(|| String::from_utf16_lossy(&id[..length as usize - 1]))
        } else {
            None
        };
        CloseHandle(process);
        ProcessIdentity { pid, path, app_id }
    }
}
