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

- 秋启启动后在托盘运行。按 **鼠标中键**显示面板，再按一次隐藏。在 **设置 → 窗口显示位置** 中，可选择在鼠标附近自动定位，或选择窗口上的九个点之一来对准鼠标。例如选「中上」，窗口上边的中点会对准指针。X、Y 偏移在对齐后应用，以像素为单位，X 正值向右，Y 正值向下。如果定位结果超出工作区，面板会向内调整，避开屏幕边缘和任务栏。开启 **中键重新打开** 后，面板已显示时再按中键会重新定位。按住标题栏可移动面板，拖动时也会避开工作区边缘。
- 在 **常用** 中点击 **添加项目**。弹窗提供 **激活或启动程序**、**打开文件或网址**、**发送快捷键**、**系统功能**、**窗口操作** 和 **复制到剪贴板** 六个选项卡。
- **激活或启动程序** 支持批量选择本地程序、快捷方式和已安装应用。微软商店应用可在 **已安装应用** 中搜索，也可以填写应用 ID。可配置启动参数、工作目录和窗口匹配条件。也可从资源管理器拖入 `.exe`、`.lnk`、`.url`、`.bat`、`.cmd`、`.com`、`.msc` 和 `.appref-ms`。
- **发送快捷键** 和 **窗口操作** 默认作用于打开秋启前的窗口，也可指定匹配条件。快捷键支持录制或手动输入，用逗号隔开多组按键。**复制到剪贴板** 可以复制预设文本、前台程序路径或资源管理器中所选文件的路径、名称和所在文件夹。
- **常用** 以网格显示添加的项目。秋启根据程序路径或快捷方式指向的程序匹配窗口。绿色圆点表示找到对应窗口，点击可激活该窗口。**运行中** 显示当前打开的窗口，点击可切换。通过 **管理** 可以移除启动项，磁盘上的文件会保留。
- 在窗口外点击，松开鼠标后面板会隐藏。也可以按 **Esc** 或点击右上角关闭按钮隐藏面板。右键点击托盘图标可以退出。
- **设置** 提供 **开机启动** 和 **以管理员身份启动**。切换管理员启动后，秋启会以相应权限重启。开启时 Windows 可能会请求授权。
- 启动列表自动保存到 `%LOCALAPPDATA%\AutumnRun\apps.json`。

## 更新

秋启启动时和运行期间每 6 小时检查 GitHub Releases，也可以点击底栏的 **检查更新**。找到新版后会自动下载并校验 SHA-256，点击 **重启更新**即可安装新版。更新保留已有启动列表。

## 日志

诊断日志由后台线程写入 `%LOCALAPPDATA%\AutumnRun\logs`，默认保留最近 14 个按 UTC 日期划分的 `autumn-run.YYYY-MM-DD.log` 文件。主目录不可写时改用 `%TEMP%\AutumnRun\logs`。Rust panic 另写入 `panic.log`，包含发生位置和调用栈。

排查时按发生时间和 `pid` 定位进程，再查看对应的 `WARN` 或 `ERROR` 及前面的操作记录。窗口定位日志会列出鼠标坐标、屏幕工作区、DPI、基准、X/Y 偏移和最终窗口边界。启动、配置、项目打开和更新失败会记录原因及可用的系统错误码。

## 构建

```powershell
cargo build --release --locked
cargo test --locked
```

发布版位于 `target\release\autumn-run.exe`。发布构建需要 Windows SDK 的 `fxc.exe`，GPUI 需要它编译 DirectX 着色器。如果 SDK 安装在非默认位置，可将 `GPUI_FXC_PATH` 指向该文件。

发布新版本时先更新 `Cargo.toml` 的版本号和 `Cargo.lock`，然后推送对应的 `v<版本号>` 标签。GitHub Actions 会测试、构建并上传程序和更新清单。
