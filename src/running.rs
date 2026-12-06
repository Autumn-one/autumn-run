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
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::*,
};

use crate::store;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningWindow {
    hwnd: isize,
    pid: u32,
    pub title: String,
    pub executable: Option<PathBuf>,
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
        let hwnd = self.hwnd as HWND;
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            ensure!(pid == self.pid, "该窗口已关闭");
            if IsIconic(hwnd) != 0 && ShowWindowAsync(hwnd, SW_RESTORE) == 0 {
                tracing::debug!(
                    target_pid = pid,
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
}

#[derive(Default)]
struct WindowList {
    windows: Vec<RunningWindow>,
    executables: HashMap<u32, Option<PathBuf>>,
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
        let executable = list
            .executables
            .entry(pid)
            .or_insert_with(|| process_path(pid));
        list.windows.push(RunningWindow {
            hwnd: hwnd as isize,
            pid,
            title,
            executable: executable.clone(),
        });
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
        let length = GetWindowTextLengthW(hwnd);
        if cloaked != 0 || length <= 0 {
            return None;
        }
        let mut title = vec![0u16; length as usize + 1];
        let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let title = String::from_utf16_lossy(&title[..length as usize]);
        (!title.trim().is_empty()).then_some((pid, title))
    }
}

fn process_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = vec![0; 32_768];
        let mut length = path.len() as u32;
        let result = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length);
        CloseHandle(process);
        (result != 0).then(|| PathBuf::from(OsString::from_wide(&path[..length as usize])))
    }
}
