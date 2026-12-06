use std::{io, ptr::null_mut};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, RECT},
    Graphics::Gdi::*,
    System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

use crate::{desktop, running::RunningWindow};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Maximize,
    Minimize,
    Restore,
    Close,
    ToggleTopmost,
    SnapLeft,
    SnapRight,
    RatioLeft,
    RatioRight,
    PreviousMonitor,
    NextMonitor,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    IncreaseWidth,
    DecreaseWidth,
    IncreaseHeight,
    DecreaseHeight,
    HalfLeft,
    HalfRight,
    ThirdLeft,
    ThirdRight,
    TwoThirdsLeft,
    TwoThirdsRight,
    AdjustPosition,
    AdjustSize,
    Undo,
    ProcessFolder,
    EndProcess,
}

impl WindowAction {
    pub const OPTIONS: &[(Self, &str)] = &[
        (Self::Maximize, "最大化"),
        (Self::Minimize, "最小化"),
        (Self::Restore, "还原"),
        (Self::Close, "关闭窗口"),
        (Self::ToggleTopmost, "切换窗口置顶"),
        (Self::SnapLeft, "贴左半屏"),
        (Self::SnapRight, "贴右半屏"),
        (Self::RatioLeft, "按比例贴左"),
        (Self::RatioRight, "按比例贴右"),
        (Self::PreviousMonitor, "移到上一个显示器"),
        (Self::NextMonitor, "移到下一个显示器"),
        (Self::MoveLeft, "向左移动"),
        (Self::MoveRight, "向右移动"),
        (Self::MoveUp, "向上移动"),
        (Self::MoveDown, "向下移动"),
        (Self::IncreaseWidth, "增加宽度"),
        (Self::DecreaseWidth, "减小宽度"),
        (Self::IncreaseHeight, "增加高度"),
        (Self::DecreaseHeight, "减小高度"),
        (Self::HalfLeft, "向左平移半屏"),
        (Self::HalfRight, "向右平移半屏"),
        (Self::ThirdLeft, "向左平移三分之一屏"),
        (Self::ThirdRight, "向右平移三分之一屏"),
        (Self::TwoThirdsLeft, "向左平移三分之二屏"),
        (Self::TwoThirdsRight, "向右平移三分之二屏"),
        (Self::AdjustPosition, "用方向键调整位置"),
        (Self::AdjustSize, "用方向键调整大小"),
        (Self::Undo, "撤销上次窗口操作"),
        (Self::ProcessFolder, "打开程序所在文件夹"),
        (Self::EndProcess, "结束程序进程"),
    ];

    pub fn uses_ratio(self) -> bool {
        matches!(self, Self::RatioLeft | Self::RatioRight)
    }

    pub fn has_target(self) -> bool {
        self != Self::Undo
    }
}

#[derive(Default)]
pub struct WindowHistory(Vec<Snapshot>);

struct Snapshot {
    target: RunningWindow,
    placement: WINDOWPLACEMENT,
    topmost: bool,
}

impl WindowHistory {
    pub fn execute(
        &mut self,
        operation: WindowAction,
        ratio: u8,
        target: Option<&RunningWindow>,
        owner: HWND,
    ) -> Result<()> {
        use WindowAction::*;

        if operation == Undo {
            while self
                .0
                .last()
                .is_some_and(|saved| saved.target.handle().is_err())
            {
                self.0.pop();
            }
            let saved = self.0.last().context("没有可撤销的窗口操作")?;
            let hwnd = saved.target.handle()?;
            check(
                unsafe { SetWindowPlacement(hwnd, &saved.placement) },
                "无法还原窗口状态",
            )?;
            set_topmost(hwnd, saved.topmost)?;
            self.0.pop();
            return Ok(());
        }

        let target = target.context("找不到目标窗口")?;
        let hwnd = target.handle()?;
        match operation {
            ProcessFolder => {
                let directory = target
                    .executable
                    .as_deref()
                    .and_then(|path| path.parent())
                    .context("无法读取目标程序的文件夹")?;
                return desktop::shell_open(owner, directory.as_os_str(), "", None, false);
            }
            Close => {
                return check(
                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) },
                    "无法关闭目标窗口",
                );
            }
            EndProcess => {
                target.closeable_pid()?;
                if !desktop::confirm(
                    owner,
                    &format!("结束「{}」的进程？未保存的内容可能丢失。", target.title),
                ) {
                    return Ok(());
                }
                let process = unsafe { OpenProcess(PROCESS_TERMINATE, 0, target.closeable_pid()?) };
                ensure!(
                    !process.is_null(),
                    "无法访问目标进程：{}",
                    io::Error::last_os_error()
                );
                let result = check(unsafe { TerminateProcess(process, 1) }, "无法结束目标进程");
                unsafe { CloseHandle(process) };
                return result;
            }
            _ => {}
        }

        let placement = placement(hwnd)?;
        let topmost = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;
        match operation {
            Maximize | Minimize | Restore => {
                let command = match operation {
                    Maximize => SW_MAXIMIZE,
                    Minimize => SW_MINIMIZE,
                    _ => SW_RESTORE,
                };
                check(
                    unsafe { ShowWindowAsync(hwnd, command) },
                    "无法改变窗口状态",
                )?;
            }
            ToggleTopmost => set_topmost(hwnd, !topmost)?,
            AdjustPosition | AdjustSize => {
                target.activate()?;
                let command = if operation == AdjustPosition {
                    SC_MOVE
                } else {
                    SC_SIZE
                };
                check(
                    unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, command as usize, 0) },
                    "无法开始调整窗口",
                )?;
            }
            _ => place_window(hwnd, operation, ratio, placement)?,
        }
        if self.0.len() == 32 {
            self.0.remove(0);
        }
        self.0.push(Snapshot {
            target: target.clone(),
            placement,
            topmost,
        });
        Ok(())
    }
}

fn placement(hwnd: HWND) -> Result<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    check(
        unsafe { GetWindowPlacement(hwnd, &mut placement) },
        "无法读取窗口位置",
    )?;
    Ok(placement)
}

fn set_topmost(hwnd: HWND, topmost: bool) -> Result<()> {
    let z_order = if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    check(
        unsafe {
            SetWindowPos(
                hwnd,
                z_order,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
        },
        "无法改变窗口置顶状态",
    )
}

fn place_window(
    hwnd: HWND,
    operation: WindowAction,
    ratio: u8,
    placement: WINDOWPLACEMENT,
) -> Result<()> {
    use WindowAction::*;

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let info = monitor_info(monitor)?;
    let work = info.rcWork;
    let width = work.right - work.left;
    let mut bounds = RECT::default();
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let minimized = unsafe { IsIconic(hwnd) } != 0;
    if maximized || minimized {
        bounds = placement.rcNormalPosition;
        if unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW == 0 {
            offset(
                &mut bounds,
                work.left - info.rcMonitor.left,
                work.top - info.rcMonitor.top,
            );
        }
    } else {
        check(
            unsafe { GetWindowRect(hwnd, &mut bounds) },
            "无法读取窗口边界",
        )?;
    }
    let step = (unsafe { GetDpiForWindow(hwnd) }.max(96) as i32 * 32) / 96;
    match operation {
        PreviousMonitor | NextMonitor => {
            let mut monitors: Vec<(HMONITOR, RECT)> = Vec::new();
            unsafe {
                EnumDisplayMonitors(
                    null_mut(),
                    std::ptr::null(),
                    Some(collect_monitor),
                    (&mut monitors as *mut Vec<(HMONITOR, RECT)>) as LPARAM,
                )
            };
            ensure!(monitors.len() > 1, "当前只有一个显示器");
            monitors.sort_by_key(|(_, rect)| (rect.left, rect.top));
            let index = monitors
                .iter()
                .position(|(candidate, _)| *candidate == monitor)
                .context("无法定位当前显示器")?;
            let step = if operation == NextMonitor {
                1
            } else {
                monitors.len() - 1
            };
            let next = monitor_info(monitors[(index + step) % monitors.len()].0)?.rcWork;
            let window_width = (bounds.right - bounds.left).min(next.right - next.left);
            let window_height = (bounds.bottom - bounds.top).min(next.bottom - next.top);
            let x =
                (next.left + bounds.left - work.left).clamp(next.left, next.right - window_width);
            let y = (next.top + bounds.top - work.top).clamp(next.top, next.bottom - window_height);
            bounds = RECT {
                left: x,
                top: y,
                right: x + window_width,
                bottom: y + window_height,
            };
        }
        SnapLeft | SnapRight | RatioLeft | RatioRight => {
            let portion = if operation.uses_ratio() {
                i32::from(ratio.clamp(1, 9))
            } else {
                5
            };
            let right = matches!(operation, SnapRight | RatioRight);
            let snap_width = if right {
                width - width * (10 - portion) / 10
            } else {
                width * portion / 10
            };
            bounds = RECT {
                left: if right {
                    work.right - snap_width
                } else {
                    work.left
                },
                right: if right {
                    work.right
                } else {
                    work.left + snap_width
                },
                ..work
            };
        }
        MoveLeft => offset(&mut bounds, -step, 0),
        MoveRight => offset(&mut bounds, step, 0),
        MoveUp => offset(&mut bounds, 0, -step),
        MoveDown => offset(&mut bounds, 0, step),
        HalfLeft => offset(&mut bounds, -width / 2, 0),
        HalfRight => offset(&mut bounds, width / 2, 0),
        ThirdLeft => offset(&mut bounds, -width / 3, 0),
        ThirdRight => offset(&mut bounds, width / 3, 0),
        TwoThirdsLeft => offset(&mut bounds, -width * 2 / 3, 0),
        TwoThirdsRight => offset(&mut bounds, width * 2 / 3, 0),
        IncreaseWidth => bounds.right += step,
        DecreaseWidth => bounds.right = (bounds.right - step).max(bounds.left + step),
        IncreaseHeight => bounds.bottom += step,
        DecreaseHeight => bounds.bottom = (bounds.bottom - step).max(bounds.top + step),
        _ => unreachable!(),
    }
    if maximized || minimized {
        check(unsafe { ShowWindowAsync(hwnd, SW_RESTORE) }, "无法还原窗口")?;
    }
    check(
        unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        },
        "无法移动或调整目标窗口",
    )?;
    if maximized && matches!(operation, PreviousMonitor | NextMonitor) {
        check(
            unsafe { ShowWindowAsync(hwnd, SW_MAXIMIZE) },
            "无法在新显示器上最大化窗口",
        )?;
    }
    Ok(())
}

fn offset(rect: &mut RECT, x: i32, y: i32) {
    rect.left += x;
    rect.right += x;
    rect.top += y;
    rect.bottom += y;
}

fn monitor_info(monitor: HMONITOR) -> Result<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    check(
        unsafe { GetMonitorInfoW(monitor, &mut info) },
        "无法读取显示器工作区",
    )?;
    Ok(info)
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    data: LPARAM,
) -> i32 {
    unsafe { (*(data as *mut Vec<(HMONITOR, RECT)>)).push((monitor, *rect)) };
    1
}

fn check(result: i32, message: &'static str) -> Result<()> {
    ensure!(result != 0, "{message}：{}", io::Error::last_os_error());
    Ok(())
}
