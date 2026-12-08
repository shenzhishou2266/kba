# 安装与运行

K吧 是绿色版布局：程序和数据都放在同一个文件夹里，不需要安装器。程序目录可以整体移动；
如果 `data\` 里已经装有分析器，移动后需要修正 venv 的 `pyvenv.cfg`（见下文）。

## 环境要求

- Windows 10/11（当前主要开发和验证平台）
- Rust 1.94.1，由仓库根目录的 `rust-toolchain.toml` 固定
- MSVC 工具链（Visual Studio Build Tools 的“使用 C++ 的桌面开发”）
- 可用的音频输出和麦克风设备

## 从源码运行

```bash
cargo run -p kba-app
```

开发时 `.cargo/config.toml` 会把 `KBA_DATA_DIR` 指向项目根目录的 `data\`：

```toml
[env]
KBA_DATA_DIR = { value = "data", relative = true }
```

也可以用环境变量手动覆盖；相对路径按当前工作目录解析。

## 数据目录

数据目录采用**可执行文件旁边的 `data\`**。发布时把 `kba.exe` 和 `data\` 放在同一层即可。

`data\` 里的内容都属于本机运行时数据，已被 `.gitignore` 排除，不应提交到仓库：

```text
data/
  songs.db            曲库索引（SQLite）
  config.json         分析器、曲库文件夹、麦克风等设置
  profiles.json       演唱者档案
  settings.json       主题等界面设置
  playlists.json      歌单
  cache/              按歌曲哈希存放的歌词、音轨和分析结果
  videos/             视频相关缓存
  models/             人声分离 / 识别模型
  vendor/             Python 运行时、依赖和分析器脚本
  recordings/         保存的作品（混音音频 + JSON sidecar + 干声）
```

目录和文件的完整说明见 [PROJECT-FILES.md](PROJECT-FILES.md)。

## 首次启动

首次启动会检查分析器：

- 已就绪：直接进入主界面。
- 未就绪：显示安装页，在工作线程里安装，并通过进度条反馈。

安装过程会下载 Python 运行时、依赖和模型，体积较大。数据目录里已有的安装会被识别。

可以用 `--doctor` 检查数据目录和分析器状态：

```bash
cargo run -p kba-app -- --doctor
# data: <项目根目录>\data
# analyzer: Ready
```

开发构建把诊断信息输出到终端；release / 绿色版使用 Windows GUI 子系统，
`--doctor` 会弹出诊断对话框。

注意：`app_core::run_vendor_setup` 会**先清空 vendor 目录**。首次运行向导必须先检查
`app_core::is_ready()`，已经就绪时直接跳过，否则会把复制好的环境删掉重下。

## 复用已有的分析器安装

如果本机已经跑过 Nightingale（例如 `D:\SOFTWARE\Nightingale-Portable`），不必重新下载
数 GB 的依赖和模型。把它的 `data\vendor`（约 6 GB）和 `data\models`（约 6 GB）复制到
本项目的 `data\` 下即可。

复制后**必须**把 `vendor\venv\pyvenv.cfg` 的 `home` 改成新目录里的基础解释器：

```ini
home = <项目根目录>\data\vendor\python\cpython-3.10.22-windows-x86_64-none
```

venv 不可直接搬动，改这一行才是关键；否则它仍然指向旧安装，旧目录一删就无法启动。
每次移动 `data\` 之后都要重新改这一行。

不要复制这些（它们属于 Nightingale 的状态，不是运行时）：

- `cache\`：分析产物，按曲库文件哈希存放
- `songs.db`、`songs.db-wal`、`songs.db-shm`：曲库
- `config.json`：会带入 Nightingale 的 `data_path` 和界面设置

验证：

```powershell
& "<项目根目录>\data\vendor\venv\Scripts\python.exe" -c "import torch, whisperx, audio_separator; print(torch.__version__)"
```

## 发布

发布目录只需要：

```text
kba.exe
data\
```

如果 `data\` 里带分析器，发布包移动到新位置后仍需修正 `vendor\venv\pyvenv.cfg` 的 `home`。

`kba.exe` 由 `crates/kba-app/build.rs` 通过 `embed-resource` 把图标和版本信息编进可执行
文件；窗口标题栏、任务栏和桌面快捷方式使用同一个图标。

## 打包绿色版

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release -p kba-app
powershell -ExecutionPolicy Bypass -File scripts\package-portable.ps1
```

`+crt-static` 把 VC++ 运行库静态链接进 exe，绿色包不再依赖 `VCRUNTIME140.dll`。

输出在 `dist\kba-<版本>-win64-portable\` 和同名 `.zip`。包内包含 `kba.exe`、文档、
`LICENSE`、`THIRD_PARTY_NOTICES.md`，以及一个只带 `README.txt` 的 `data\`。不包含个人曲库、
录音和约 12 GB 的分析器；首次启动按向导安装分析器，或者手动把已有的 `data\vendor`、
`data\models` 复制进去并修正 `pyvenv.cfg`。

## 常见问题

### 构建时报 `Failed to find fxc.exe`

构建 release 版需要 `fxc.exe`（Windows SDK 的 DirectX 着色器编译器）。安装 Windows SDK
后重试，或通过 `GPUI_FXC_PATH` 指向 `fxc.exe`。

### `cargo update` 后依赖解析失败

`app-core` 依赖的 `lofty 0.23.x` 已全部被 yank，本仓库靠 `Cargo.lock` 固定 0.23.3。
不要对整个工作区执行 `cargo update`；需要升级单个依赖时用 `cargo update -p <crate>`，
详见根目录 README。

### 移动程序目录后分析器无法启动

修正 `data\vendor\venv\pyvenv.cfg` 的 `home`，指向新目录里的
`data\vendor\python\cpython-3.10.22-windows-x86_64-none`。

### 想释放磁盘空间

设置页的“数据”区域可以分别清理歌词、歌曲、视频和模型缓存；原始歌曲和录音不会被删除。
歌曲 / 模型缓存在分析进行中不可清理。
