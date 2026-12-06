use std::{
    env, io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Media::Audio::{
            Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia,
            eRender,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::w,
};
use windows_sys::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_MORE_DATA, HWND, LPARAM, POINT, RECT, WAIT_OBJECT_0},
    Graphics::Gdi::{
        EnumDisplayMonitors, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint,
        MonitorFromWindow,
    },
    System::{
        Power::SetSuspendState,
        RestartManager::*,
        Shutdown::LockWorkStation,
        Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    },
    UI::{
        Input::KeyboardAndMouse::{VK_CAPITAL, VK_VOLUME_DOWN, VK_VOLUME_UP},
        Shell::{ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage},
        WindowsAndMessaging::*,
    },
};

use crate::{actions, desktop, running::RunningWindow, shell, startup};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    Lock,
    Sleep,
    Hibernate,
    Shutdown,
    Restart,
    LogOff,
    TurnOffDisplays,
    ToggleCapsLock,
    VolumeUp,
    VolumeDown,
    Mute,
    MuteToggle,
    BrightnessUp,
    BrightnessDown,
    AllBrightnessUp,
    AllBrightnessDown,
    PowerSaver,
    PowerBalanced,
    PowerPerformance,
    ToggleDesktopIcons,
    ToggleTaskbar,
    WindowsSettings,
    LauncherSettings,
    RunningWindows,
    Launcher,
    LastFolder,
    DirectoryJump,
    FileLocks,
    ProcessPermission,
    RunStandard,
    RunAdministrator,
    MouseMode,
    MouseLeft,
    MouseRight,
    MouseUp,
    MouseDown,
    NightDisplay,
    RestartStandard,
    RestartAdministrator,
}

impl SystemAction {
    pub const OPTIONS: &[(Self, &str)] = &[
        (Self::Lock, "锁定电脑"),
        (Self::Sleep, "睡眠"),
        (Self::Hibernate, "休眠"),
        (Self::Shutdown, "关机"),
        (Self::Restart, "重启"),
        (Self::LogOff, "注销"),
        (Self::TurnOffDisplays, "关闭显示器"),
        (Self::ToggleCapsLock, "切换大小写"),
        (Self::VolumeUp, "增大音量"),
        (Self::VolumeDown, "减小音量"),
        (Self::Mute, "静音"),
        (Self::MuteToggle, "切换静音"),
        (Self::BrightnessUp, "调亮当前显示器"),
        (Self::BrightnessDown, "调暗当前显示器"),
        (Self::AllBrightnessUp, "调亮所有显示器"),
        (Self::AllBrightnessDown, "调暗所有显示器"),
        (Self::PowerSaver, "节能电源计划"),
        (Self::PowerBalanced, "平衡电源计划"),
        (Self::PowerPerformance, "高性能电源计划"),
        (Self::ToggleDesktopIcons, "显示或隐藏桌面图标"),
        (Self::ToggleTaskbar, "切换任务栏自动隐藏"),
        (Self::WindowsSettings, "打开 Windows 设置"),
        (Self::LauncherSettings, "打开秋启设置"),
        (Self::RunningWindows, "打开运行中窗口列表"),
        (Self::Launcher, "打开秋启常用面板"),
        (Self::LastFolder, "打开上次使用的资源管理器文件夹"),
        (Self::DirectoryJump, "选择并打开文件夹"),
        (Self::FileLocks, "检查选中文件占用"),
        (Self::ProcessPermission, "查看前台程序权限"),
        (Self::RunStandard, "以普通权限运行选中的程序"),
        (Self::RunAdministrator, "以管理员权限运行选中的程序"),
        (Self::MouseMode, "用方向键移动鼠标"),
        (Self::MouseLeft, "鼠标向左移动"),
        (Self::MouseRight, "鼠标向右移动"),
        (Self::MouseUp, "鼠标向上移动"),
        (Self::MouseDown, "鼠标向下移动"),
        (Self::NightDisplay, "夜间息屏模式"),
        (Self::RestartStandard, "以普通权限重启前台桌面程序"),
        (Self::RestartAdministrator, "以管理员权限重启前台桌面程序"),
    ];

    pub fn label(self) -> &'static str {
        Self::OPTIONS
            .iter()
            .find_map(|&(value, label)| (value == self).then_some(label))
            .unwrap()
    }

    pub fn runs_in_background(self) -> bool {
        matches!(
            self,
            Self::Sleep
                | Self::Hibernate
                | Self::BrightnessUp
                | Self::BrightnessDown
                | Self::AllBrightnessUp
                | Self::AllBrightnessDown
                | Self::PowerSaver
                | Self::PowerBalanced
                | Self::PowerPerformance
                | Self::RestartStandard
                | Self::RestartAdministrator
        )
    }

    pub fn execute(
        self,
        owner: HWND,
        source: Option<&RunningWindow>,
        last_folder: Option<&Path>,
        elevated: bool,
    ) -> Result<()> {
        use SystemAction::*;

        match self {
            Lock => ok(unsafe { LockWorkStation() }, "无法锁定电脑"),
            Sleep | Hibernate => {
                ensure!(
                    unsafe { SetSuspendState(self == Hibernate, false, false) },
                    "Windows 无法进入{}状态：{}",
                    self.label(),
                    io::Error::last_os_error()
                );
                Ok(())
            }
            Shutdown | Restart | LogOff => {
                if !desktop::confirm(owner, &format!("确定要{}吗？请先保存工作。", self.label()))
                {
                    return Ok(());
                }
                let arguments: &[&str] = match self {
                    Shutdown => &["/s", "/t", "0"],
                    Restart => &["/r", "/t", "0"],
                    _ => &["/l"],
                };
                run_system_tool("shutdown.exe", arguments).map(|_| ())
            }
            TurnOffDisplays => {
                desktop::set_display_power(false);
                Ok(())
            }
            NightDisplay => desktop::toggle_night_display(owner),
            ToggleCapsLock => actions::send_chord(&[VK_CAPITAL]),
            VolumeUp => actions::send_chord(&[VK_VOLUME_UP]),
            VolumeDown => actions::send_chord(&[VK_VOLUME_DOWN]),
            Mute | MuteToggle => unsafe {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
                let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
                let mute = self == Mute || !endpoint.GetMute()?.as_bool();
                endpoint.SetMute(mute, null())?;
                Ok(())
            },
            BrightnessUp | BrightnessDown | AllBrightnessUp | AllBrightnessDown => {
                adjust_brightness(
                    source,
                    matches!(self, AllBrightnessUp | AllBrightnessDown),
                    matches!(self, BrightnessUp | AllBrightnessUp),
                )
            }
            PowerSaver | PowerBalanced | PowerPerformance => {
                let plan = match self {
                    PowerSaver => "SCHEME_MAX",
                    PowerBalanced => "SCHEME_BALANCED",
                    _ => "SCHEME_MIN",
                };
                run_system_tool("powercfg.exe", &["/setactive", plan]).map(|_| ())
            }
            ToggleDesktopIcons => toggle_desktop_icons(),
            ToggleTaskbar => toggle_taskbar(),
            WindowsSettings => desktop::shell_open(owner, "ms-settings:".as_ref(), "", None, false),
            LastFolder => {
                let folder = last_folder.context("请先在资源管理器中打开一个文件夹")?;
                desktop::shell_open(owner, folder.as_os_str(), "", None, false)
            }
            DirectoryJump => {
                if let Some(folder) =
                    shell::choose_files(owner as isize, shell::Picker::Folder)?.first()
                {
                    desktop::shell_open(owner, folder.as_os_str(), "", None, false)?;
                }
                Ok(())
            }
            FileLocks => {
                let paths = selected_paths(source)?;
                let processes = file_locks(&paths)?;
                desktop::inform(owner, self.label(), &processes);
                Ok(())
            }
            ProcessPermission => {
                let source = source.context("没有可检查的前台程序")?;
                source.handle()?;
                let permission = if startup::process_is_elevated(source.app_pid())? {
                    "管理员权限"
                } else {
                    "普通权限"
                };
                desktop::inform(
                    owner,
                    self.label(),
                    &format!("{}（PID {}）\n{permission}", source.title, source.app_pid()),
                );
                Ok(())
            }
            RunStandard | RunAdministrator => {
                let paths = selected_paths(source)?;
                ensure!(
                    paths.len() == 1 && crate::store::extension(&paths[0]) == "EXE",
                    "请在资源管理器中选择一个 .exe 程序"
                );
                let path = &paths[0];
                if self == RunStandard && elevated {
                    startup::launch_as_standard_user(path, "")
                } else {
                    desktop::shell_open(
                        owner,
                        path.as_os_str(),
                        "",
                        path.parent(),
                        self == RunAdministrator,
                    )
                }
            }
            RestartStandard | RestartAdministrator => {
                restart_program(owner, source, elevated, self == RestartAdministrator)
            }
            MouseLeft => move_cursor(-24, 0),
            MouseRight => move_cursor(24, 0),
            MouseUp => move_cursor(0, -24),
            MouseDown => move_cursor(0, 24),
            Launcher | RunningWindows | LauncherSettings | MouseMode => unreachable!(),
        }
    }
}

fn restart_program(
    owner: HWND,
    source: Option<&RunningWindow>,
    elevated: bool,
    as_admin: bool,
) -> Result<()> {
    let source = source.context("没有可重启的前台程序")?;
    ensure!(
        !source
            .app_id
            .as_deref()
            .is_some_and(|id| actions::app_id(id).is_some()),
        "此操作适用于桌面程序，商店应用由 Windows 管理启动权限"
    );
    let pid = source.closeable_pid()?;
    let path = source
        .executable
        .as_ref()
        .filter(|path| path.is_file())
        .context("找不到前台程序的可执行文件")?;
    let permission = if as_admin {
        "管理员权限"
    } else {
        "普通权限"
    };
    if !desktop::confirm(
        owner,
        &format!("以{permission}重启「{}」？请先保存工作。", source.title),
    ) {
        return Ok(());
    }
    ensure!(source.closeable_pid()? == pid, "目标程序已退出");
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    ensure!(
        !process.is_null(),
        "无法访问目标进程：{}",
        io::Error::last_os_error()
    );
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let script = format!(
        concat!(
            "$p=Get-CimInstance Win32_Process -Filter 'ProcessId={pid}'; ",
            "if(!$p.CommandLine){{exit 1}}; ",
            "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); ",
            "[Console]::Write($p.CommandLine)"
        ),
        pid = pid
    );
    let command = run_system_tool(
        "WindowsPowerShell/v1.0/powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
    )
    .context("无法读取目标程序的启动参数")?;
    let command = String::from_utf8(command).context("无法解析目标程序的启动参数")?;
    let args = command_arguments(command.trim_start())?;
    let hwnd = source.handle()?;
    ok(
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) },
        "无法请求关闭目标窗口",
    )?;
    ensure!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 8_000) } == WAIT_OBJECT_0,
        "程序仍在运行，请关闭其他窗口或处理程序的保存提示"
    );
    if !as_admin && elevated {
        startup::launch_as_standard_user(path, args)
    } else {
        desktop::shell_open(owner, path.as_os_str(), args, path.parent(), as_admin)
    }
}

fn command_arguments(command: &str) -> Result<&str> {
    if let Some(quoted) = command.strip_prefix('"') {
        let (_, args) = quoted.split_once('"').context("无法解析目标程序的命令行")?;
        return Ok(args.trim_start());
    }
    Ok(command
        .find(char::is_whitespace)
        .map_or("", |split| command[split..].trim_start()))
}

pub fn move_cursor(dx: i32, dy: i32) -> Result<()> {
    let mut point = POINT::default();
    ok(unsafe { GetCursorPos(&mut point) }, "无法读取鼠标位置")?;
    ok(
        unsafe { SetCursorPos(point.x + dx, point.y + dy) },
        "无法移动鼠标",
    )
}

fn run_system_tool(program: &str, args: &[&str]) -> Result<Vec<u8>> {
    let root = env::var_os("SystemRoot").context("找不到 Windows 系统目录")?;
    let output = Command::new(PathBuf::from(root).join("System32").join(program))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("无法启动 {program}"))?;
    ensure!(
        output.status.success(),
        "Windows 无法完成操作（{program}，{}）",
        output.status
    );
    Ok(output.stdout)
}

fn adjust_brightness(source: Option<&RunningWindow>, all: bool, increase: bool) -> Result<()> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) };
    let target = source.and_then(|window| window.handle().ok()).map_or_else(
        || unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) },
        |window| unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) },
    );
    let mut monitors: Vec<HMONITOR> = vec![target];
    if all {
        monitors.clear();
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(collect_monitor),
                (&mut monitors as *mut Vec<HMONITOR>) as LPARAM,
            )
        };
    }
    let mut changed = false;
    for monitor in monitors {
        changed |= adjust_physical_monitor(monitor, increase);
    }
    if all || !changed {
        let script = concat!(
            "$step=STEP; ",
            "$found=$false; Get-CimInstance -Namespace root/wmi -Class WmiMonitorBrightness -ErrorAction SilentlyContinue | ",
            "Where-Object Active | ForEach-Object { $panel=$_; ",
            "$controller=Get-CimInstance -Namespace root/wmi -Class WmiMonitorBrightnessMethods | ",
            "Where-Object { $_.InstanceName -eq $panel.InstanceName } | Select-Object -First 1; ",
            "if($controller) { $level=[byte][Math]::Min(100,[Math]::Max(0,([int]$panel.CurrentBrightness+$step))); ",
            "$r=Invoke-CimMethod -InputObject $controller -MethodName WmiSetBrightness ",
            "-Arguments @{Timeout=[uint32]0;Brightness=$level} -ErrorAction SilentlyContinue; ",
            "if($r -and $r.ReturnValue -eq 0) { $found=$true } } }; if(!$found) { exit 1 }"
        ).replace("STEP", if increase { "5" } else { "-5" });
        changed |= run_system_tool(
            "WindowsPowerShell/v1.0/powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        )
        .is_ok();
    }
    ensure!(changed, "显示器或驱动未提供可用的亮度控制");
    Ok(())
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> i32 {
    unsafe { (*(data as *mut Vec<HMONITOR>)).push(monitor) };
    1
}

fn adjust_physical_monitor(monitor: HMONITOR, increase: bool) -> bool {
    unsafe {
        let mut count = 0;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) == 0 || count == 0 {
            return false;
        }
        let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(monitor, count, physical.as_mut_ptr()) == 0 {
            return false;
        }
        let mut success = false;
        for panel in &physical {
            let (mut min, mut current, mut max) = (0, 0, 0);
            if GetMonitorBrightness(panel.hPhysicalMonitor, &mut min, &mut current, &mut max) != 0
                && max > min
            {
                let step = ((max - min) / 20).max(1);
                let next = if increase {
                    current.saturating_add(step).min(max)
                } else {
                    current.saturating_sub(step).max(min)
                };
                success |= SetMonitorBrightness(panel.hPhysicalMonitor, next) != 0;
            }
        }
        DestroyPhysicalMonitors(count, physical.as_ptr());
        success
    }
}

fn toggle_desktop_icons() -> Result<()> {
    let mut view: HWND = null_mut();
    unsafe { EnumWindows(Some(find_desktop_view), (&mut view as *mut HWND) as LPARAM) };
    ensure!(!view.is_null(), "找不到桌面图标窗口");
    ok(
        unsafe { PostMessageW(view, WM_COMMAND, 0x7402, 0) },
        "无法切换桌面图标",
    )
}

unsafe extern "system" fn find_desktop_view(window: HWND, data: LPARAM) -> i32 {
    let view =
        unsafe { FindWindowExW(window, null_mut(), w!("SHELLDLL_DefView").as_ptr(), null()) };
    if view.is_null() {
        1
    } else {
        unsafe { *(data as *mut HWND) = view };
        0
    }
}

fn toggle_taskbar() -> Result<()> {
    let mut bar = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: unsafe { FindWindowW(w!("Shell_TrayWnd").as_ptr(), null()) },
        ..Default::default()
    };
    ensure!(!bar.hWnd.is_null(), "找不到 Windows 任务栏");
    let current = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut bar) };
    bar.lParam = (current ^ ABS_AUTOHIDE as usize) as isize;
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut bar) };
    Ok(())
}

fn selected_paths(source: Option<&RunningWindow>) -> Result<Vec<PathBuf>> {
    let source = source.context("请先在资源管理器中选择文件")?;
    let paths = shell::explorer_selection(source.handle()?)?;
    ensure!(!paths.is_empty(), "请先在资源管理器中选择文件");
    Ok(paths)
}

fn file_locks(paths: &[PathBuf]) -> Result<String> {
    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe { RmEndSession(self.0) };
        }
    }
    let paths: Vec<_> = paths
        .iter()
        .filter(|path| path.is_file())
        .map(|path| desktop::wide(path.as_os_str()))
        .collect();
    ensure!(!paths.is_empty(), "请选择至少一个普通文件");
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let mut handle = 0;
    let started = unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) };
    status(started, "无法启动文件占用检查")?;
    let session = Session(handle);
    let pointers: Vec<_> = paths.iter().map(|path| path.as_ptr()).collect();
    status(
        unsafe {
            RmRegisterResources(
                session.0,
                pointers.len() as u32,
                pointers.as_ptr(),
                0,
                null(),
                0,
                null(),
            )
        },
        "无法登记选中文件",
    )?;
    let (mut needed, mut capacity, mut reason) = (0, 0, 0);
    let mut processes = Vec::new();
    for _ in 0..4 {
        let buffer = if processes.is_empty() {
            null_mut()
        } else {
            processes.as_mut_ptr()
        };
        let result =
            unsafe { RmGetList(session.0, &mut needed, &mut capacity, buffer, &mut reason) };
        if result == ERROR_MORE_DATA {
            processes.resize(needed as usize, RM_PROCESS_INFO::default());
            capacity = needed;
            continue;
        }
        status(result, "无法读取占用进程")?;
        if capacity == 0 {
            return Ok("Windows 未报告占用选中文件的程序。".to_owned());
        }
        let lines: Vec<_> = processes[..capacity as usize]
            .iter()
            .map(|process| {
                let name = String::from_utf16_lossy(&process.strAppName);
                format!(
                    "{}（PID {}）",
                    name.trim_end_matches('\0'),
                    process.Process.dwProcessId
                )
            })
            .collect();
        return Ok(lines.join("\n"));
    }
    anyhow::bail!("文件占用状态持续变化，请重试")
}

fn status(code: u32, message: &'static str) -> Result<()> {
    ensure!(
        code == 0,
        "{message}：{}",
        io::Error::from_raw_os_error(code as i32)
    );
    Ok(())
}

fn ok(result: i32, message: &'static str) -> Result<()> {
    ensure!(result != 0, "{message}：{}", io::Error::last_os_error());
    Ok(())
}
