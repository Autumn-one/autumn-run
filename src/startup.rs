use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    process::{self, Command},
    ptr::{null, null_mut},
};

use anyhow::{Context as _, Result, bail, ensure};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, HWND},
        Security::{
            GetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_QUERY,
            TokenElevation,
        },
        System::{
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
            Threading::{
                CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
                OpenProcess, OpenProcessToken, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
                PROCESS_CREATE_PROCESS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
                STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
            },
        },
        UI::{
            Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL},
        },
    },
    w,
};

use crate::desktop::{wait_for_process, wide};

const RUN_KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: *const u16 = w!("AutumnRun");
const RESTART: &str = "--restart-with-mode";

pub fn starts_at_logon() -> Result<bool> {
    let mut bytes = 0;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut bytes,
        )
    };
    match result {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        code => Err(io::Error::from_raw_os_error(code as i32)).context("无法读取开机启动设置"),
    }
}

pub fn set_starts_at_logon(enabled: bool) -> Result<()> {
    let result = if enabled {
        let executable = env::current_exe().context("无法定位秋启程序")?;
        let command = wide(&quoted_executable(&executable));
        ensure!(command.len() <= 260, "程序路径过长，无法注册开机启动");
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ,
                command.as_ptr().cast(),
                size_of_val(command.as_slice()) as u32,
            )
        }
    } else {
        let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE) };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        result
    };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32)).context("无法修改开机启动设置");
    }
    Ok(())
}

pub fn is_elevated() -> Result<bool> {
    let token = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
    token_is_elevated(&token)
}

pub fn process_is_elevated(pid: u32) -> Result<bool> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error()).context("无法访问目标程序");
    }
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    token_is_elevated(&open_token(process.as_raw_handle(), TOKEN_QUERY)?)
}

fn open_token(process: HANDLE, access: TOKEN_ACCESS_MASK) -> Result<OwnedHandle> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process, access, &mut token) } == 0 {
        return Err(io::Error::last_os_error()).context("无法访问进程权限");
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

fn token_is_elevated(token: &OwnedHandle) -> Result<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut bytes = 0;
    let result = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error()).context("无法读取进程权限");
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub fn restart_request() -> Result<Option<bool>> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(RESTART)) {
        return Ok(None);
    }
    let mode = match args.next().as_deref().and_then(OsStr::to_str) {
        Some("admin") => true,
        Some("standard") => false,
        _ => bail!("无法识别重启后的启动模式"),
    };
    let pid = args.next().context("缺少旧进程编号")?;
    let pid = pid.to_str().context("旧进程编号无效")?.parse()?;
    tracing::info!(
        as_admin = mode,
        parent_pid = pid,
        "started in permission restart mode"
    );
    wait_for_process(pid)?;
    Ok(Some(mode))
}

pub fn restart(hwnd: HWND, elevated: bool, as_admin: bool) -> Result<()> {
    tracing::info!(elevated, as_admin, "requesting launcher restart");
    let executable = env::current_exe().context("无法定位秋启程序")?;
    let mode = if as_admin { "admin" } else { "standard" };
    let pid = process::id().to_string();
    if elevated == as_admin {
        let child = Command::new(executable)
            .args([RESTART, mode, &pid])
            .spawn()
            .context("无法以当前权限重新启动秋启")?;
        tracing::debug!(
            child_pid = child.id(),
            "spawned launcher at current elevation"
        );
    } else {
        let arguments = format!("{RESTART} {mode} {pid}");
        if as_admin {
            let executable = wide(executable.as_os_str());
            let arguments = wide(OsStr::new(&arguments));
            let mut launch = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
                hwnd,
                lpVerb: w!("runas"),
                lpFile: executable.as_ptr(),
                lpParameters: arguments.as_ptr(),
                nShow: SW_SHOWNORMAL,
                ..Default::default()
            };
            if unsafe { ShellExecuteExW(&mut launch) } == 0 {
                return Err(io::Error::last_os_error()).context("未能以管理员权限重启秋启");
            }
        } else {
            launch_as_standard_user(&executable, &arguments).context("未能以普通权限重启秋启")?;
        }
    }
    tracing::info!(as_admin, "launcher restart request accepted");
    Ok(())
}

fn quoted_executable(executable: &Path) -> OsString {
    let mut command = OsString::from("\"");
    command.push(executable);
    command.push("\"");
    command
}

pub fn launch_as_standard_user(executable: &Path, arguments: &str) -> Result<()> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetShellWindow(), &mut pid) };
    ensure!(pid != 0, "找不到 Windows 桌面");
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_CREATE_PROCESS,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error()).context("无法访问 Windows 桌面");
    }
    let explorer = unsafe { OwnedHandle::from_raw_handle(handle) };
    let token = open_token(explorer.as_raw_handle(), TOKEN_QUERY | TOKEN_DUPLICATE)?;
    ensure!(
        !token_is_elevated(&token)?,
        "Windows 桌面当前也在以管理员权限运行"
    );

    // Use the interactive desktop user's token and environment for the standard instance.
    let mut command = quoted_executable(executable);
    command.push(" ");
    command.push(arguments);
    let mut command = wide(&command);
    let executable = wide(executable.as_os_str());
    let mut environment = null_mut();
    if unsafe { CreateEnvironmentBlock(&mut environment, token.as_raw_handle(), 0) } == 0 {
        return Err(io::Error::last_os_error()).context("无法读取桌面用户的运行环境");
    }
    let result = create_with_parent(handle, &executable, &mut command, environment);
    unsafe { DestroyEnvironmentBlock(environment) };
    result.context("无法以桌面用户身份启动进程")
}

fn create_with_parent(
    parent: HANDLE,
    executable: &[u16],
    command: &mut [u16],
    environment: *const std::ffi::c_void,
) -> io::Result<()> {
    unsafe {
        let mut bytes = 0;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes);
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let attributes = buffer.as_mut_ptr().cast();
        if InitializeProcThreadAttributeList(attributes, 1, 0, &mut bytes) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut child = PROCESS_INFORMATION::default();
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                ..Default::default()
            },
            lpAttributeList: attributes,
        };
        let launched = UpdateProcThreadAttribute(
            attributes,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            (&parent as *const HANDLE).cast(),
            size_of::<HANDLE>(),
            null_mut(),
            null(),
        ) != 0
            && CreateProcessW(
                executable.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment,
                null(),
                &startup.StartupInfo,
                &mut child,
            ) != 0;
        let error = io::Error::last_os_error();
        DeleteProcThreadAttributeList(attributes);
        if !launched {
            return Err(error);
        }
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
        Ok(())
    }
}
