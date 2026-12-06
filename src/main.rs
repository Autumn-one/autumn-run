#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod action_dialog;
#[cfg(windows)]
mod actions;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod launcher;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod running;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod store;
#[cfg(windows)]
mod system_actions;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod window_actions;

#[cfg(windows)]
fn main() {
    let _log_guard = match logging::init() {
        Ok(guard) => Some(guard),
        Err(error) => {
            desktop::show_error(&error);
            None
        }
    };
    tracing::info!(
        version = update::VERSION,
        arch = std::env::consts::ARCH,
        "process starting"
    );
    if let Err(error) = run() {
        desktop::show_error(&error);
    }
    tracing::info!("process exiting");
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    if update::handle_restart_arguments()? {
        return Ok(());
    }
    let restart = startup::restart_request()?;
    let Some(_instance) = desktop::Instance::claim()? else {
        tracing::info!("launcher is already running");
        return Ok(());
    };
    let mut store = store::Store::open()?;
    let elevated = startup::is_elevated()?;
    tracing::info!(elevated, restart_mode = ?restart, "launcher startup mode resolved");
    let mut startup_error = None;
    if let Some(as_admin) = restart {
        anyhow::ensure!(as_admin == elevated, "Windows 未按请求的权限启动秋启");
        if let Err(error) = store.set_run_as_admin(as_admin) {
            tracing::error!(as_admin, error = %format_args!("{error:#}"), "failed to persist the startup mode");
            startup_error = Some(format!("无法保存管理员启动设置：{error:#}"));
        }
    } else if store.run_as_admin() && !elevated {
        match startup::restart(std::ptr::null_mut(), elevated, true) {
            Ok(()) => return Ok(()),
            Err(error) => {
                tracing::error!(error = %format_args!("{error:#}"), "automatic elevation failed");
                startup_error = Some(format!("{error:#}"));
            }
        }
    }
    gpui::Application::new().run(move |cx| {
        if let Err(error) = launcher::start(store, elevated, startup_error, cx) {
            desktop::show_error(&error);
            cx.quit();
        }
    });
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("秋启需要 Windows。");
}
