# 仓库目录说明

本文只说明版本库中实际提交的目录和文件。

## 顶层

| 路径 | 用途 |
|---|---|
| `Cargo.toml` | Rust workspace、依赖和 dev 构建优化配置 |
| `Cargo.lock` | 固定依赖版本 |
| `rust-toolchain.toml` | 固定 Rust 1.94.1 和 clippy / rustfmt |
| `.cargo/config.toml` | 开发时把 `KBA_DATA_DIR` 指向项目根目录的 `data\` |
| `README.md` | 面向用户的项目介绍、功能、安装和使用入口 |
| `LICENSE` | GPL-3.0 完整文本 |
| `THIRD_PARTY_NOTICES.md` | 第三方组件和许可 |
| `.gitignore` | 构建产物、运行时数据、日志等忽略规则 |
| `crates/` | 工作区源码 |
| `docs/` | 用户与开发者文档 |
| `screenshot/` | README 使用的界面截图 |
| `packaging/` | 绿色版压缩包内附带的说明文本 |
| `scripts/` | 发布打包脚本 |
| `vendor/app-core/` | vendored 的 Nightingale `app-core` |

## crates

```text
crates/
  kba-app/      可执行程序 kba：GPUI 窗口、RootView、屏幕、播放会话
  kba-ui/       设计 token 和通用控件，只依赖 GPUI
  kba-audio/    CPAL 音频引擎、Symphonia 解码、混音、录音、音高和节奏
  kba-core/     纯领域逻辑：视图类型、评分、排行榜、音高、take 存储
  kba-bridge/   app-core 门面和 kba 自己的 JSON 配置 / 播放列表读写
```

每个 crate 的职责和依赖方向见 [ARCHITECTURE.md](ARCHITECTURE.md)。新增 crate 时同时更新
`Cargo.toml` 的 `members`、README 的功能说明和 ARCHITECTURE 的依赖图。

## docs

| 文件 | 内容 |
|---|---|
| `README.md` | 文档索引和写作约定 |
| `USAGE.md` | 界面行为 |
| `SETUP.md` | 安装、数据目录、分析器 |
| `ARCHITECTURE.md` | 模块边界、所有权、构建与测试 |
| `SCORING.md` | 评分规则和数据模型 |
| `PROJECT-FILES.md` | 本文件 |

文档描述当前版本的行为。改代码时优先更新对应文档；不要在这里保留已经完成的迁移过程。

## vendor

`vendor/app-core/` 是 Nightingale 的 `app-core` 包，复制进本仓库以避免构建依赖仓库外的
同级目录。来源、提交、应用过的补丁和更新步骤见
[vendor/app-core/VENDOR.md](../vendor/app-core/VENDOR.md)。

- 它是源码的一部分，需要提交。
- 它带有自己的 `LICENSE` 和 `.gitignore`。

## scripts 与 packaging

- `scripts/package-portable.ps1`：把 `kba.exe`、`PORTABLE-README.txt`、许可证与第三方
  声明、`vendor/app-core` 的来源说明、用户文档 `USAGE.md` / `SETUP.md` 和 `data`
  说明组装成可分发目录和同名 zip。
- `packaging/PORTABLE-README.txt`：绿色版根目录的快速说明。
- `packaging/DATA-README.txt`：绿色版 `data\README.txt` 的文本。

仓库根目录的 `README.md`、`screenshot/`、`ARCHITECTURE.md`、`SCORING.md`、
`PROJECT-FILES.md` 等开发文档只用于 GitHub，不进入绿色包；绿色包内的说明入口是
`PORTABLE-README.txt` 和 `docs\` 下的用户文档。改发布流程时，同时检查脚本复制了哪些
文件，以及 SETUP 里的打包命令是否仍然一致。

## 新增文件时

1. 源码放进对应的 crate，不要把业务逻辑放到 `kba-app` 的屏幕渲染里。
2. 文档放进 `docs/`，并在 `docs/README.md` 和根 README 的文档列表里登记。
3. README 截图放进 `screenshot/`，并在根 README 的“界面”一节引用。
4. 需要随绿色版分发的说明文本放进 `packaging/`，并在打包脚本里复制。
