<p align="center">
  <img src="crates/kba-app/assets/app-icon.svg" width="96" alt="K吧">
</p>

<h1 align="center">K吧 · kba</h1>

<p align="center">
  一个用 Rust 编写的 Windows 本地 K 歌应用：本地曲库、人声分离、逐句评分、录音作品与排行榜。
</p>

## 项目简介

K吧（项目名和可执行文件为 `kba`）是一个自用的 PC 端 K 歌应用。它不依赖在线曲库或账号体系，
曲库索引、分析结果、录音和设置都保存在本机 `data\` 目录；原始歌曲仍留在你添加的音乐文件夹里。
程序目录可以整体移动；如果 `data\` 里已经装了分析器，移动后需要修正 venv 的 `pyvenv.cfg`，
见 [docs/SETUP.md](docs/SETUP.md)。

- **纯 Rust 主体**：界面用 [GPUI](https://github.com/zed-industries/zed)（Zed 的 GPU 加速 UI 框架），
  音频引擎基于 CPAL / Symphonia / flacenc 自行实现。
- **本地优先**：曲库、分析缓存和作品都是本地文件，排行榜由本地录音统计；
  仓库不包含任何歌曲、模型或录音。首次安装分析器会下载依赖和模型，
  本地没有歌词时分析器会向 lrclib.net 查询；日常演唱和排行榜不需要网络。
- **本地分析**：复用 Nightingale 的 `app-core`（已 vendored）完成扫描、缓存、歌词和分析队列，
  人声分离 / 对齐由本地 Python 分析器执行。
- **可量化的演唱反馈**：逐句累计评分、音准 70% + 节奏 30% 的加权、音高图和最终等级。

## 主要功能

- **曲库**：多个本地音乐文件夹、标题 / 歌手 / 专辑搜索、歌单、手动播放队列；
  同名 `.lrc` / `.elrc` 自动导入为歌词。
- **分析**：后台队列管理人声 / 伴奏分离、歌词对齐、原唱音高与 onset 参考；
  首次运行按向导安装分析器，已经就绪时直接跳过。
- **演唱**：播放 / 暂停、±10 秒跳转、伴奏 / 原唱 / 麦克风独立增益、领唱开关、
  延迟补偿与自动测试、跳过前奏 / 尾奏。
- **评分**：按歌词逐句累加，每句 100 分，整首满分随有效句数变化；
  句分 = 覆盖率 ×（音准 70% + 节奏 30%），等级为 SSS / SS / S / A / B / C / D。
- **录音与作品**：自动录制麦克风干声；保存为 WAV / FLAC 混音并保留 `_vocal.wav`；
  支持回放、重混、重命名、导出和删除。
- **排行榜**：歌曲总榜、本曲榜和录音历史，可按演唱者、时间范围和关键词筛选。
- **界面**：深色 / 浅色主题；曲库、演唱歌单和歌词列表使用虚拟化渲染。

更细的交互说明见 [docs/USAGE.md](docs/USAGE.md)，评分规则见 [docs/SCORING.md](docs/SCORING.md)。

## 技术栈

| 层 | 技术 |
|---|---|
| 语言 | Rust 1.94.1（edition 2024，由 `rust-toolchain.toml` 固定） |
| UI | GPUI `0.2.2`，自绘控件与设计 token（`kba-ui`） |
| 音频 | CPAL 输出 / 输入、Symphonia 解码、flacenc 编码 |
| 分析 | Nightingale `app-core`（SQLite、扫描、缓存、歌词、队列） |
| 分析运行时 | 本地 Python 环境（WhisperX、audio-separator 等，按需安装） |
| 存储 | SQLite 曲库 + JSON sidecar / 配置文件 |

## 快速开始

要求：Windows 10/11、Rust 1.94.1、MSVC 工具链，以及可用的音频输出和麦克风设备。

```bash
cargo run -p kba-app
```

首次启动会检查分析器：已就绪时直接进入主界面；未就绪时显示安装页，并在后台安装。
数据目录采用绿色版布局，即**可执行文件旁边的 `data\`**；开发时 `.cargo/config.toml`
通过 `KBA_DATA_DIR` 把它指到项目根目录的 `data\`。

```bash
cargo run -p kba-app -- --doctor
# data: <项目根目录>\data
# analyzer: Ready
```

开发构建把诊断信息输出到终端；release / 绿色版是 GUI 程序，`--doctor` 会弹出诊断对话框。

发布时把 `kba.exe` 和 `data\` 放在同一层，不需要安装器。`data\` 里已有分析器时，整体移动后
需要修正 `vendor\venv\pyvenv.cfg` 的 `home`；安装细节、复用已有分析器和 venv 迁移见
[docs/SETUP.md](docs/SETUP.md)。

打包绿色版：

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release -p kba-app
powershell -ExecutionPolicy Bypass -File scripts\package-portable.ps1
```

`+crt-static` 让 exe 不再依赖 `VCRUNTIME140.dll`，更适合绿色分发。

## 项目结构

```text
crates/
  kba-app/     入口：GPUI Application、窗口、根视图和屏幕
               （曲库 / 演唱 / 作品 / 排行榜 / 设置 / 首启）
  kba-ui/      设计 token 与通用控件
  kba-audio/   音频引擎：解码、重采样、混音、录音、音高与节奏
  kba-core/    领域类型、排行榜、音高 / 乐理、评分、录音 sidecar
  kba-bridge/  app-core 门面与 kba 自己的 JSON 存储
docs/
  ARCHITECTURE.md  模块职责、所有权规则、测试与冒烟清单
  SCORING.md       评分规则与数据模型
  USAGE.md         界面交互说明
  SETUP.md         安装、数据目录与分析器
vendor/
  app-core/        Nightingale 的 app-core（来源与补丁见 VENDOR.md）
data/              运行时数据（已忽略，不提交）
```

依赖方向：`kba-app → kba-ui / kba-audio / kba-bridge / kba-core`；
`kba-audio`、`kba-bridge → kba-core`；`kba-ui` 只依赖 GPUI。
`kba-core` 不引用 GPUI、CPAL 或 `app-core` 的类型。详见
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

## 文档

- [docs/USAGE.md](docs/USAGE.md)：曲库、演唱、评分、作品与排行榜的界面行为。
- [docs/SCORING.md](docs/SCORING.md)：逐句评分规则、状态机和 sidecar 字段。
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：模块边界、所有权规则和测试覆盖。
- [docs/SETUP.md](docs/SETUP.md)：环境要求、数据目录和分析器安装 / 迁移。
- [vendor/app-core/VENDOR.md](vendor/app-core/VENDOR.md)：vendored `app-core` 的来源和本地补丁。
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)：第三方组件、来源和许可。

## 开发

```bash
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets
```

当前测试共 465 个（`app-core` 55、`kba-app` 202、`kba-audio` 104、`kba-bridge` 13、
`kba-core` 72、`kba-ui` 19）。GPUI 渲染、真实声卡和文件对话框仍需手工冒烟，
清单见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#手工冒烟清单)。

### Cargo.lock

`app-core` 依赖 `lofty ^0.23`，而 0.23.x 已全部被 yank（Nightingale 自己靠锁文件固定
0.23.3 才能构建）。本仓库继承了 Nightingale 的 `Cargo.lock`，因此可以正常构建。

**不要对整个工作区执行 `cargo update`**，否则会重新解析依赖并因 yanked 版本失败。
需要升级单个依赖时用 `cargo update -p <crate>`；如果必须重建锁文件，先把 `app-core`
的 `lofty` 升到 `0.24` / `0.25`（需同步修改其调用点）。

### 构建性能

- `Cargo.toml` 单独提高了 `gpui`、`taffy`、`image` 和 `kba-app` 在 dev 构建下的
  `opt-level`，避免界面拖动、滚动和按钮反馈发涩。
- `kba-audio`、Symphonia 和 `flacenc` 也在 dev 构建下优化，因为未优化的 MP3 解码和
  FLAC 编码会慢到不可用。
- 如果仍觉得不跟手，先用 `cargo run --release -p kba-app` 排除 debug 构建本身的影响。

## 路线图

- [ ] 多演唱者档案：接入创建 / 切换界面。数据层已有 `create_profile` / `switch_profile`，
  界面目前只读取默认档案，没有创建或切换入口。
- [ ] 应用内 LRC 编辑：当前只能导入同名 `.lrc` / `.elrc`，或由分析器生成歌词。
- [ ] 伴奏 / 原唱轨改用带限重采样：麦克风输入和录音干声已经使用 windowed-sinc，
  但 stem 播放和变调仍是线性插值。

## 数据与隐私

- 曲库索引、分析缓存、模型、录音和配置都只保存在本机 `data\`；原始歌曲不会被复制或上传。
- 首次安装分析器会下载 Python 依赖和模型；本地没有歌词时，分析器会向 lrclib.net 查询歌词。
  日常演唱和排行榜不需要账号；分析在本地执行，只有缺歌词时才需要联网。
- 排行榜和“本曲最佳”完全由本地已保存的录音 sidecar 统计。
- 仓库的 `.gitignore` 排除了 `target/`、`data/`、IDE 配置、日志和本地 Agent 工具目录。

## 许可

Copyright (C) 2026 K吧 contributors.

本项目按 **GNU General Public License v3.0 or later（GPL-3.0-or-later）** 发布，
完整文本见 [LICENSE](LICENSE)。

`vendor/app-core` 来自 Nightingale，按 GPL-3.0-or-later 授权并被链接进本程序，
因此整个 K吧 也必须按 GPL 分发。

对外分发 `kba.exe` 或绿色包时，必须同时提供本项目的完整对应源代码或有效的源代码获取方式
（GPL-3.0 第 6 条），保留第三方版权与许可声明，并附带 GPL-3.0 文本。第三方组件见
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。当前源码保存在私有仓库；
对外分发前需要把对应源码一并提供给接收者，或把源码公开到可访问的位置。
