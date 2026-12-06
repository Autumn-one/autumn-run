use std::{
    env, fs,
    io::{self, BufReader, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

use crate::actions::{Action, LaunchMode, Program};

pub fn data_dir() -> Result<PathBuf> {
    let local_data = env::var_os("LOCALAPPDATA").context("无法定位 Windows 本地应用数据目录")?;
    Ok(PathBuf::from(local_data).join("AutumnRun"))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    #[serde(flatten)]
    pub target: EntryTarget,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EntryTarget {
    Action { action: Action },
    Legacy { path: PathBuf },
}

impl Entry {
    pub fn action(name: String, action: Action) -> Self {
        Self {
            name,
            target: EntryTarget::Action { action },
        }
    }

    pub fn path_for_icon(&self) -> Option<&Path> {
        match &self.target {
            EntryTarget::Legacy { path } => Some(path),
            EntryTarget::Action { action } => action.path_for_icon(),
        }
    }

    fn plain_program(&self) -> Option<&Path> {
        match &self.target {
            EntryTarget::Legacy { path } => Some(path),
            EntryTarget::Action {
                action:
                    Action::Launch {
                        program: Program::File(path),
                        arguments,
                        directory: None,
                        matcher: None,
                        mode: LaunchMode::Activate,
                    },
            } if arguments.is_empty() => Some(path),
            _ => None,
        }
    }

    fn same_target(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.plain_program(), other.plain_program()) {
            return same_path(a, b);
        }
        self.target == other.target
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PopupAnchor {
    #[default]
    Cursor,
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PopupPlacement {
    pub anchor: PopupAnchor,
    pub horizontal_offset: i32,
    pub vertical_offset: i32,
}

#[derive(Default, Serialize, Deserialize)]
struct Configuration {
    entries: Vec<Entry>,
    #[serde(default)]
    run_as_admin: bool,
    #[serde(default)]
    reopen_at_cursor: bool,
    #[serde(default)]
    popup_placement: PopupPlacement,
}

pub struct Store {
    file: PathBuf,
    config: Configuration,
}

#[derive(Default)]
pub struct AddReport {
    pub added: usize,
    pub duplicates: usize,
    pub unsupported: usize,
    pub unavailable: usize,
}

impl Store {
    pub fn open() -> Result<Self> {
        Self::load(data_dir()?.join("apps.json"))
    }

    fn load(file: PathBuf) -> Result<Self> {
        let config = match fs::File::open(&file) {
            Ok(input) => serde_json::from_reader(BufReader::new(input))
                .with_context(|| format!("无法读取启动列表：{}", file.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tracing::debug!(file = %file.display(), "no saved configuration; using defaults");
                Configuration::default()
            }
            Err(error) => return Err(error).context(format!("无法打开 {}", file.display())),
        };
        tracing::info!(file = %file.display(), entries = config.entries.len(), config.run_as_admin, config.reopen_at_cursor, placement = ?config.popup_placement, "configuration loaded");
        Ok(Self { file, config })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.config.entries
    }

    pub fn run_as_admin(&self) -> bool {
        self.config.run_as_admin
    }

    pub fn set_run_as_admin(&mut self, enabled: bool) -> Result<()> {
        if self.config.run_as_admin == enabled {
            return Ok(());
        }
        self.save(
            "set_admin_mode",
            Configuration {
                entries: self.config.entries.clone(),
                run_as_admin: enabled,
                reopen_at_cursor: self.config.reopen_at_cursor,
                popup_placement: self.config.popup_placement,
            },
        )
    }

    pub fn reopen_at_cursor(&self) -> bool {
        self.config.reopen_at_cursor
    }

    pub fn set_reopen_at_cursor(&mut self, enabled: bool) -> Result<()> {
        self.save(
            "set_middle_click_behavior",
            Configuration {
                entries: self.config.entries.clone(),
                run_as_admin: self.config.run_as_admin,
                reopen_at_cursor: enabled,
                popup_placement: self.config.popup_placement,
            },
        )
    }

    pub fn popup_placement(&self) -> PopupPlacement {
        self.config.popup_placement
    }

    pub fn set_popup_placement(&mut self, placement: PopupPlacement) -> Result<()> {
        if self.config.popup_placement == placement {
            return Ok(());
        }
        self.save(
            "set_popup_placement",
            Configuration {
                entries: self.config.entries.clone(),
                run_as_admin: self.config.run_as_admin,
                reopen_at_cursor: self.config.reopen_at_cursor,
                popup_placement: placement,
            },
        )
    }

    pub fn add(&mut self, paths: Vec<PathBuf>) -> Result<AddReport> {
        let mut report = AddReport::default();
        let mut entries = Vec::new();
        for path in paths {
            let Ok(path) = std::path::absolute(path) else {
                report.unavailable += 1;
                continue;
            };
            if !matches!(
                extension(&path).as_str(),
                "EXE" | "LNK" | "URL" | "BAT" | "CMD" | "COM" | "MSC" | "APPREF-MS"
            ) {
                report.unsupported += 1;
                continue;
            }
            if !path.is_file() {
                report.unavailable += 1;
                continue;
            }
            let name = path
                .file_stem()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            entries.push(Entry {
                name: name.into_owned(),
                target: EntryTarget::Legacy { path },
            });
        }
        self.append(entries, report)
    }

    pub fn add_actions(&mut self, entries: Vec<Entry>) -> Result<AddReport> {
        self.append(entries, AddReport::default())
    }

    fn append(&mut self, batch: Vec<Entry>, mut report: AddReport) -> Result<AddReport> {
        let mut entries = self.config.entries.clone();
        for candidate in batch {
            if entries.iter().any(|entry| entry.same_target(&candidate)) {
                report.duplicates += 1;
            } else {
                report.added += 1;
                entries.push(candidate);
            }
        }
        tracing::info!(
            added = report.added,
            duplicates = report.duplicates,
            unsupported = report.unsupported,
            unavailable = report.unavailable,
            "processed launcher entry batch"
        );
        if report.added > 0 {
            self.save_entries("add_entries", entries)?;
        }
        Ok(report)
    }

    pub fn remove(&mut self, index: usize) -> Result<()> {
        let mut entries = self.config.entries.clone();
        anyhow::ensure!(index < entries.len(), "该项目已移除");
        entries.remove(index);
        self.save_entries("remove_entry", entries)
    }

    fn save_entries(&mut self, operation: &'static str, entries: Vec<Entry>) -> Result<()> {
        self.save(
            operation,
            Configuration {
                entries,
                run_as_admin: self.config.run_as_admin,
                reopen_at_cursor: self.config.reopen_at_cursor,
                popup_placement: self.config.popup_placement,
            },
        )
    }

    fn save(&mut self, operation: &'static str, config: Configuration) -> Result<()> {
        if let Err(error) = self.persist(&config) {
            tracing::error!(operation, file = %self.file.display(), entries = config.entries.len(), placement = ?config.popup_placement, error = %format_args!("{error:#}"), "configuration save failed");
            return Err(error);
        }
        tracing::info!(operation, entries = config.entries.len(), config.run_as_admin, config.reopen_at_cursor, placement = ?config.popup_placement, "configuration saved");
        self.config = config;
        Ok(())
    }

    fn persist(&self, config: &Configuration) -> Result<()> {
        let parent = self.file.parent().context("启动列表没有父目录")?;
        fs::create_dir_all(parent).context("无法创建启动列表目录")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).context("无法创建临时配置文件")?;
        serde_json::to_writer_pretty(&mut temp, config).context("无法写入临时配置文件")?;
        temp.write_all(b"\n").context("无法完成临时配置文件写入")?;
        temp.as_file().sync_all().context("无法将配置同步到磁盘")?;
        temp.persist(&self.file).context("无法保存启动列表")?;
        Ok(())
    }
}

pub fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|part| part.to_str())
        .unwrap_or_default()
        .to_ascii_uppercase()
}

pub fn same_path(left: &Path, right: &Path) -> bool {
    let left: Vec<_> = left.as_os_str().encode_wide().collect();
    let right: Vec<_> = right.as_os_str().encode_wide().collect();
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_horizontal_offset_saved_before_vertical_offset_was_added() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("apps.json");
        fs::write(
            &path,
            br#"{"entries":[],"popup_placement":{"anchor":"top_right","horizontal_offset":-24}}"#,
        )?;
        assert_eq!(
            Store::load(path)?.popup_placement(),
            PopupPlacement {
                anchor: PopupAnchor::TopRight,
                horizontal_offset: -24,
                vertical_offset: 0
            },
        );
        Ok(())
    }

    #[test]
    fn batches_skip_duplicates_and_unsupported_files_and_survive_reload() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("启动测试.lnk");
        let invalid = directory.path().join("document.txt");
        let config = directory.path().join("prefs").join("apps.json");
        fs::write(&path, b"")?;
        fs::write(&invalid, b"")?;
        fs::create_dir(config.parent().unwrap())?;
        fs::write(&config, br#"{"entries":[]}"#)?;
        let mut store = Store::load(config.clone())?;
        assert!(!store.run_as_admin());
        assert!(!store.reopen_at_cursor());
        assert_eq!(store.popup_placement(), PopupPlacement::default());
        let placement = PopupPlacement {
            anchor: PopupAnchor::BottomRight,
            horizontal_offset: -24,
            vertical_offset: -18,
        };
        store.set_popup_placement(placement)?;
        store.set_reopen_at_cursor(true)?;
        store.set_run_as_admin(true)?;
        let report = store.add(vec![path.clone(), path.with_extension("LNK"), invalid])?;
        assert_eq!(
            (report.added, report.duplicates, report.unsupported),
            (1, 1, 1)
        );

        let mut store = Store::load(config.clone())?;
        assert_eq!(store.entries()[0].name, "启动测试");
        store.remove(0)?;
        let mut store = Store::load(config.clone())?;
        assert!(store.entries().is_empty());
        assert!(store.run_as_admin());
        assert!(store.reopen_at_cursor());
        store.set_reopen_at_cursor(false)?;
        let store = Store::load(config)?;
        assert!(!store.reopen_at_cursor());
        assert!(store.run_as_admin());
        assert_eq!(store.popup_placement(), placement);
        assert!(path.is_file());
        Ok(())
    }

    #[test]
    fn a_failed_save_leaves_the_in_memory_list_unchanged() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let config = directory.path().join("apps.json");
        let path = directory.path().join("launch.exe");
        fs::write(&path, b"")?;
        let mut store = Store::load(config.clone())?;
        fs::create_dir(&config)?;
        assert!(store.add(vec![path]).is_err());
        assert!(store.entries().is_empty());
        Ok(())
    }

    #[test]
    fn typed_actions_and_legacy_launch_entries_share_the_saved_list() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let config = directory.path().join("apps.json");
        let program = directory.path().join("legacy.exe");
        fs::write(&program, b"")?;
        fs::write(
            &config,
            serde_json::to_vec(&serde_json::json!({
                "entries": [{ "name": "旧项目", "path": program }]
            }))?,
        )?;
        let mut store = Store::load(config.clone())?;
        let duplicate = Entry::action(
            "程序".into(),
            Action::Launch {
                program: Program::File(program.clone()),
                arguments: String::new(),
                directory: None,
                matcher: None,
                mode: LaunchMode::Activate,
            },
        );
        let new = Entry::action(
            "复制".into(),
            Action::Copy {
                source: crate::actions::CopySource::Text,
                text: "中文\r\n第二行".into(),
                feedback: true,
            },
        );
        let report = store.add_actions(vec![duplicate, new.clone()])?;
        assert_eq!((report.added, report.duplicates), (1, 1));
        let mut reopened = Store::load(config.clone())?;
        assert_eq!(
            reopened.entries()[0].path_for_icon(),
            Some(program.as_path())
        );
        assert_eq!(reopened.entries()[1], new);
        reopened.remove(1)?;
        assert_eq!(Store::load(config)?.entries().len(), 1);
        Ok(())
    }
}
