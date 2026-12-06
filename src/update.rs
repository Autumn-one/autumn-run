use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{self, Command},
    time::{Duration, Instant},
};

use crate::desktop;
use anyhow::{Context, Result, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/Autumn-one/autumn-run/releases";
const TARGET: &str = "x86_64-pc-windows-msvc";
const ASSET: &str = "autumn-run-windows-x64.exe";
const MAX_MANIFEST: u64 = 8 * 1024;
const MAX_ASSET: u64 = 64 * 1024 * 1024;
const STAGE_PREFIX: &str = ".autumn-run-update-";
const HELPER: &str = "apply.exe";
const PAYLOAD: &str = "next.exe";
const BACKUP: &str = "previous.exe";
const APPLY: &str = "--apply-update";
const FINISH: &str = "--finish-update";

#[derive(Deserialize)]
struct Manifest {
    version: String,
    target: String,
    bytes: u64,
    sha256: String,
}

pub struct PreparedUpdate {
    version: Version,
    payload: NamedTempFile,
    bytes: u64,
    sha256: String,
}

pub fn check() -> Result<Option<PreparedUpdate>> {
    let started = Instant::now();
    tracing::debug!(
        current_version = VERSION,
        target = TARGET,
        "fetching the update manifest"
    );
    ensure!(cfg!(target_arch = "x86_64"), "当前平台没有可用的自动更新包");
    let agent: Agent = Agent::config_builder()
        .https_only(true)
        .max_redirects(5)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(90)))
        .user_agent(concat!("AutumnRun/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into();
    let response = agent
        .get(format!("{RELEASES}/latest/download/update.json"))
        .call()
        .context("无法从 GitHub 获取更新信息")?;
    let mut manifest = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_MANIFEST + 1)
        .read_to_end(&mut manifest)
        .context("无法读取 GitHub 更新信息")?;
    ensure!(manifest.len() as u64 <= MAX_MANIFEST, "更新信息过大");
    let manifest: Manifest = serde_json::from_slice(&manifest).context("更新信息格式有误")?;
    tracing::debug!(published_version = %manifest.version, target = %manifest.target, bytes = manifest.bytes, "received update manifest");
    let Some(version) = manifest.newer_than(&Version::parse(VERSION)?)? else {
        tracing::debug!(current_version = VERSION, published_version = %manifest.version, elapsed_ms = started.elapsed().as_millis(), "no newer stable update");
        return Ok(None);
    };
    tracing::info!(%version, bytes = manifest.bytes, "downloading update");
    let response = agent
        .get(format!("{RELEASES}/download/v{version}/{ASSET}"))
        .call()
        .context("无法从 GitHub 下载更新")?;
    let mut payload = Builder::new()
        .prefix("autumn-run-download-")
        .tempfile()
        .context("无法创建更新下载临时文件")?;
    verify(
        response.into_body().into_reader(),
        payload.as_file_mut(),
        manifest.bytes,
        &manifest.sha256,
    )
    .context("无法读取或校验下载的更新包")?;
    payload
        .as_file()
        .sync_all()
        .context("无法将下载的更新包写入磁盘")?;
    tracing::info!(%version, bytes = manifest.bytes, elapsed_ms = started.elapsed().as_millis(), "update downloaded and SHA-256 verified");
    Ok(Some(PreparedUpdate {
        version,
        payload,
        bytes: manifest.bytes,
        sha256: manifest.sha256,
    }))
}

impl Manifest {
    fn newer_than(&self, current: &Version) -> Result<Option<Version>> {
        let version = Version::parse(&self.version).context("发布版本号无效")?;
        if !version.pre.is_empty() || version.cmp_precedence(current).is_le() {
            return Ok(None);
        }
        ensure!(
            version.build.is_empty() && self.target == TARGET,
            "发布包与当前平台不匹配"
        );
        validate_asset(self.bytes, &self.sha256)?;
        Ok(Some(version))
    }
}

impl PreparedUpdate {
    pub fn version(&self) -> &Version {
        &self.version
    }

    pub fn install(&self) -> Result<()> {
        tracing::info!(version = %self.version, "staging verified update for installation");
        let target = env::current_exe()?
            .canonicalize()
            .context("无法定位需要更新的程序")?;
        let parent = target.parent().context("无法定位程序目录")?;
        let stage = Builder::new()
            .prefix(STAGE_PREFIX)
            .tempdir_in(parent)
            .context("无法在程序目录准备更新，请确认该目录可写")?;
        let next = stage.path().join(PAYLOAD);
        let mut file = File::create_new(&next).context("无法创建新版程序文件")?;
        verify(
            self.payload
                .reopen()
                .context("无法重新打开已下载的更新包")?,
            &mut file,
            self.bytes,
            &self.sha256,
        )
        .context("无法复制或校验待安装的程序")?;
        file.sync_all().context("无法将待安装的程序写入磁盘")?;
        drop(file);
        let helper = stage.path().join(HELPER);
        fs::copy(&target, &helper).context("无法复制更新助手程序")?;
        let child = Command::new(helper)
            .arg(APPLY)
            .arg(process::id().to_string())
            .arg(&target)
            .arg(self.bytes.to_string())
            .arg(&self.sha256)
            .spawn()
            .context("无法启动更新程序")?;
        let _ = stage.keep();
        tracing::info!(version = %self.version, helper_pid = child.id(), "update helper started");
        Ok(())
    }
}

fn validate_asset(bytes: u64, sha256: &str) -> Result<()> {
    ensure!((1..=MAX_ASSET).contains(&bytes), "更新包大小无效");
    ensure!(
        sha256.len() == 64 && sha256.bytes().all(|c| c.is_ascii_hexdigit()),
        "更新包缺少有效的 SHA-256"
    );
    Ok(())
}

fn verify(input: impl Read, mut output: impl Write, bytes: u64, sha256: &str) -> Result<()> {
    validate_asset(bytes, sha256)?;
    let mut input = input.take(bytes + 1);
    let mut buffer = [0; 32 * 1024];
    let mut received = 0;
    let mut digest = Sha256::new();
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        received += count as u64;
        ensure!(received <= bytes, "更新包大小不符");
        digest.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    ensure!(received == bytes, "更新包下载不完整");
    ensure!(
        format!("{:x}", digest.finalize()).eq_ignore_ascii_case(sha256),
        "更新包 SHA-256 校验失败"
    );
    Ok(())
}

pub fn handle_restart_arguments() -> Result<bool> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag, parent, target, bytes, checksum] if flag == APPLY => {
            tracing::info!("started in update helper mode");
            let helper = env::current_exe()?.canonicalize()?;
            let target = PathBuf::from(target).canonicalize()?;
            let stage = helper.parent().context("缺少更新目录")?;
            ensure!(
                helper.file_name() == Some(OsStr::new(HELPER)),
                "无法识别更新程序"
            );
            validate_stage(stage, &target)?;
            desktop::wait_for_process(parent.to_str().context("更新进程编号无效")?.parse()?)?;
            if let Err(error) = replace_and_restart(
                &target,
                stage,
                bytes.to_str().context("更新包大小无效")?.parse()?,
                checksum.to_str().context("更新包校验码无效")?,
            ) {
                desktop::show_error(&error);
                if stage.join(PAYLOAD).exists() || !stage.join(BACKUP).exists() {
                    tracing::warn!("attempting to reopen Autumn Run after update failure");
                    restart(&target, stage).context("无法重新打开秋启")?;
                }
            }
            Ok(true)
        }
        [flag, parent, stage] if flag == FINISH => {
            tracing::info!("started in update cleanup mode");
            let stage = PathBuf::from(stage).canonicalize()?;
            validate_stage(&stage, &env::current_exe()?.canonicalize()?)?;
            desktop::wait_for_process(parent.to_str().context("更新进程编号无效")?.parse()?)?;
            for name in [HELPER, PAYLOAD, BACKUP] {
                if let Err(error) = fs::remove_file(stage.join(name))
                    && error.kind() != io::ErrorKind::NotFound
                {
                    tracing::warn!(file = name, %error, "failed to remove a temporary update file");
                }
            }
            if let Err(error) = fs::remove_dir(stage) {
                tracing::warn!(%error, "failed to remove the temporary update directory");
            } else {
                tracing::info!("update cleanup completed");
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn validate_stage(stage: &Path, target: &Path) -> Result<()> {
    ensure!(
        target.parent() == stage.parent()
            && stage
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(STAGE_PREFIX)),
        "无法识别更新目录"
    );
    Ok(())
}

fn replace_and_restart(target: &Path, stage: &Path, bytes: u64, sha256: &str) -> Result<()> {
    let next = stage.join(PAYLOAD);
    let backup = stage.join(BACKUP);
    verify(
        File::open(&next).context("无法打开待安装的新版程序")?,
        io::sink(),
        bytes,
        sha256,
    )
    .context("安装前校验新版程序失败")?;
    fs::copy(target, &backup).context("无法备份当前版本")?;
    fs::rename(&next, target).context("无法替换程序，请关闭程序的其他实例")?;
    tracing::info!("installed the replacement executable");
    if let Err(error) = restart(target, stage) {
        tracing::warn!(%error, "new executable failed to start; restoring backup");
        fs::rename(&backup, target).context("恢复上一个版本失败，旧程序仍保存在更新目录")?;
        return Err(error).context("无法启动新版，已恢复上一个版本");
    }
    Ok(())
}

fn restart(target: &Path, stage: &Path) -> io::Result<()> {
    let child = Command::new(target)
        .arg(FINISH)
        .arg(process::id().to_string())
        .arg(stage)
        .spawn()?;
    tracing::info!(
        child_pid = child.id(),
        "started the launcher from the update helper"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn accepts_only_newer_stable_releases() -> Result<()> {
        let current = Version::parse("0.9.0")?;
        let mut manifest = Manifest {
            version: "0.10.0".into(),
            target: TARGET.into(),
            bytes: 3,
            sha256: ABC.into(),
        };
        assert_eq!(
            manifest.newer_than(&current)?,
            Some(Version::parse("0.10.0")?)
        );
        manifest.version = "0.10.0-rc.1".into();
        assert!(manifest.newer_than(&current)?.is_none());
        manifest.version = "0.9.0".into();
        assert!(manifest.newer_than(&current)?.is_none());
        manifest.version = "0.8.0".into();
        assert!(manifest.newer_than(&current)?.is_none());
        Ok(())
    }

    #[test]
    fn rejects_modified_truncated_and_oversized_downloads() -> Result<()> {
        verify(&b"abc"[..], io::sink(), 3, ABC)?;
        for payload in [b"def".as_slice(), b"ab".as_slice(), b"abcd".as_slice()] {
            assert!(verify(payload, io::sink(), 3, ABC).is_err());
        }
        Ok(())
    }
}
