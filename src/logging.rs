use std::{
    backtrace::Backtrace,
    env, fmt,
    fs::OpenOptions,
    io::Write as _,
    panic,
    path::{Path, PathBuf},
    process, thread,
};

use anyhow::{Context as _, Result};
use tracing::Subscriber;
use tracing_appender::{
    non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard},
    rolling::{RollingFileAppender, Rotation},
};
use tracing_subscriber::{
    EnvFilter,
    fmt::{format::Writer, time::FormatTime},
    util::SubscriberInitExt as _,
};

use crate::store;

pub fn init() -> Result<WorkerGuard> {
    let primary = store::data_dir().and_then(|path| open_file_writer(path.join("logs")));
    let (directory, writer, guard, primary_error) = match primary {
        Ok((directory, writer, guard)) => (directory, writer, guard, None),
        Err(error) => {
            let (directory, writer, guard) =
                open_file_writer(env::temp_dir().join("AutumnRun").join("logs"))
                    .with_context(|| format!("默认日志目录也不可用：{error:#}"))?;
            (directory, writer, guard, Some(error))
        }
    };
    subscriber(writer).try_init().context("无法初始化日志")?;
    install_panic_hook(&directory);
    if let Some(error) = primary_error {
        tracing::warn!(directory = %directory.display(), error = %format_args!("{error:#}"), "using temporary log directory");
    }
    tracing::debug!(directory = %directory.display(), "file logging ready");
    Ok(guard)
}

fn open_file_writer(directory: PathBuf) -> Result<(PathBuf, NonBlocking, WorkerGuard)> {
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("autumn-run")
        .filename_suffix("log")
        .max_log_files(14)
        .build(&directory)
        .with_context(|| format!("无法打开日志目录 {}", directory.display()))?;
    let (writer, guard) = NonBlockingBuilder::default()
        .thread_name("autumn-run-log-writer")
        .lossy(false)
        .finish(appender);
    Ok((directory, writer, guard))
}

fn subscriber(writer: NonBlocking) -> impl Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("warn,autumn_run=debug"))
        .with_timer(ProcessTime)
        .with_thread_ids(true)
        .with_thread_names(true)
        .with_file(true)
        .with_line_number(true)
        .with_ansi(false)
        .with_writer(writer)
        .finish()
}

struct ProcessTime;

impl FormatTime for ProcessTime {
    fn format_time(&self, writer: &mut Writer<'_>) -> fmt::Result {
        tracing_subscriber::fmt::time::SystemTime.format_time(writer)?;
        write!(writer, " pid={}", process::id())
    }
}

fn install_panic_hook(directory: &Path) {
    let path = directory.join("panic.log");
    let previous_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let thread = thread::current();
        let mut timestamp = String::new();
        let _ = ProcessTime.format_time(&mut Writer::new(&mut timestamp));
        let backtrace = Backtrace::force_capture();
        // A panic in a Windows callback can abort before the asynchronous writer drains.
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let report = format!(
                "{timestamp} ERROR {:?} {}: {info}\n{backtrace}\n",
                thread.id(),
                thread.name().unwrap_or("unnamed")
            );
            let _ = file
                .write_all(report.as_bytes())
                .and_then(|()| file.sync_data());
        }
        previous_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn writes_diagnostics_to_disk_before_shutdown() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (_, writer, guard) = open_file_writer(directory.path().to_owned())?;
        tracing::subscriber::with_default(subscriber(writer), || {
            tracing::debug!(operation = "popup_test", x = -40, "calculating position");
            tracing::error!(
                operation = "popup_test",
                error = "test failure",
                "position failed"
            );
        });
        drop(guard);
        let path = fs::read_dir(directory.path())?
            .next()
            .context("missing log file")??;
        let log = fs::read_to_string(path.path())?;
        assert!(log.contains(&format!("pid={}", process::id())));
        assert!(log.contains("DEBUG") && log.contains("x=-40"));
        assert!(log.contains("ERROR") && log.contains("test failure"));
        assert!(log.contains("src/logging.rs") || log.contains("src\\logging.rs"));
        Ok(())
    }
}
