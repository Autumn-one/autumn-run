#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod launcher;
#[cfg(windows)]
mod running;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod store;
#[cfg(windows)]
mod update;

#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        desktop::show_error(&error);
    }
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    if update::handle_restart_arguments()? {
        return Ok(());
    }
    let restart = startup::restart_request()?;
    let Some(_instance) = desktop::Instance::claim()? else {
        return Ok(());
    };
    let mut store = store::Store::open()?;
    let elevated = startup::is_elevated()?;
    let mut startup_error = None;
    if let Some(as_admin) = restart {
        anyhow::ensure!(as_admin == elevated, "Windows 未按请求的权限启动秋启");
        if let Err(error) = store.set_run_as_admin(as_admin) {
            startup_error = Some(format!("无法保存管理员启动设置：{error:#}"));
        }
    } else if store.run_as_admin() && !elevated {
        match startup::restart(std::ptr::null_mut(), elevated, true) {
            Ok(()) => return Ok(()),
            Err(error) => startup_error = Some(format!("{error:#}")),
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
