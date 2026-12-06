#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod launcher;
#[cfg(windows)]
mod shell;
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
    let Some(_instance) = desktop::Instance::claim()? else {
        return Ok(());
    };
    let store = store::Store::open()?;
    gpui::Application::new().run(move |cx| {
        if let Err(error) = launcher::start(store, cx) {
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
