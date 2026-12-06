# 秋启 Autumn Run

用 Rust 和 GPUI 编写的 Windows 快速启动器。

## 运行

在 [GitHub Releases](https://github.com/Autumn-one/autumn-run/releases/latest) 下载 `autumn-run-windows-x64.exe`，保存到可写目录后双击运行。发布包支持 Windows 10 和 11 的 x64 系统。

从源码运行需要 Rust stable MSVC 工具链，以及安装了「使用 C++ 的桌面开发」工作负载的 Visual Studio Build Tools 和 Windows SDK。在项目目录运行：

```powershell
cargo run --locked
```

如果 Rust 刚通过 `rustup` 安装，当前 PowerShell 找不到 `cargo`，可以用 `& "$env:USERPROFILE\.cargo\bin\cargo.exe" run --locked`。

项目的 `.cargo/config.toml` 使用清华 TUNA 的 Cargo 稀疏索引镜像。该镜像的索引为依赖包提供 crates.io CDN 下载地址。首次下载完成后，可使用 `cargo run --offline --locked` 离线运行。

## 使用

- 启动后按 **鼠标中键**，面板会出现在指针附近。中键也会照常传给原应用。
- 点击 **添加软件** 批量选取程序和快捷方式，或从资源管理器拖到面板任意位置。支持 `.exe`、`.lnk`、`.url`、`.bat`、`.cmd`、`.com`、`.msc` 和 `.appref-ms`。
- 单击应用启动。点击 **管理** 可移除启动项，磁盘上的文件会保留。
- 按 **Esc** 或点击右上角关闭按钮隐藏面板。左键点击托盘图标也能重新打开，右键菜单可以退出。
- 启动列表自动保存到 `%LOCALAPPDATA%\AutumnRun\apps.json`。

## 更新

秋启启动时和运行期间每 6 小时检查 GitHub Releases，也可以点击底栏的 **检查更新**。找到新版后会自动下载并校验 SHA-256，点击 **重启更新**即可安装新版。更新保留已有启动列表。

## 构建

```powershell
cargo build --release --locked
cargo test --locked
```

发布版位于 `target\release\autumn-run.exe`。发布构建需要 Windows SDK 的 `fxc.exe`，GPUI 需要它编译 DirectX 着色器。如果 SDK 安装在非默认位置，可将 `GPUI_FXC_PATH` 指向该文件。

发布新版本时先更新 `Cargo.toml` 的版本号和 `Cargo.lock`，然后推送对应的 `v<版本号>` 标签。GitHub Actions 会测试、构建并上传程序和更新清单。
