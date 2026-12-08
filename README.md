<p align="center">
  <img src="crates/kba-app/assets/app-icon.svg" width="96" alt="K吧">
</p>

<h1 align="center">K吧 · kba</h1>

<p align="center">
  Windows 本地 K 歌应用：本地曲库、人声分离、逐句评分、录音作品与排行榜。
</p>

<p align="center">
  <a href="docs/USAGE.md">使用说明</a> ·
  <a href="docs/SETUP.md">安装与运行</a> ·
  <a href="docs/SCORING.md">评分规则</a> ·
  <a href="docs/README.md">文档索引</a>
</p>

## K吧是什么

K吧是一个自用的 PC 端 K 歌应用，项目名和可执行文件为 `kba`。它不依赖在线曲库或账号体系：
曲库索引、分析结果、录音和设置都保存在本机，原始歌曲仍留在你添加的音乐文件夹里。

- **本地优先**：没有曲库服务器，也没有登录；日常演唱和排行榜都不需要网络。
- **本地分析**：人声 / 伴奏分离、歌词对齐和原唱音高分析都在本机完成。
- **逐句评分**：按歌词逐句累计，音准 70% + 节奏 30%，给出 SSS / SS / S / A / B / C / D 等级。
- **完整流程**：搜索和管理曲库、演唱、录音、回放、重混、作品管理和排行榜。

## 功能

- **曲库**：添加多个本地音乐文件夹，按标题 / 歌手 / 专辑搜索，支持歌单和手动播放队列；
  同名 `.lrc` / `.elrc` 会自动导入为歌词。
- **分析**：后台队列管理人声 / 伴奏分离、歌词对齐、原唱音高与节奏参考；首次运行按向导安装
  分析器，已经就绪时直接跳过。
- **演唱**：播放 / 暂停、±10 秒跳转、伴奏 / 原唱 / 麦克风独立增益、领唱开关、
  延迟补偿与自动测试、跳过前奏 / 尾奏。
- **评分**：每句满分 100，整首满分随有效句数变化；句分 = 覆盖率 ×（音准 70% + 节奏 30%），
  没唱 / 跳过的句子记 0。
- **录音与作品**：自动录制麦克风干声，保存为 WAV / FLAC 混音并保留 `_vocal.wav`；
  支持回放、重混、重命名、导出和删除。
- **排行榜**：歌曲总榜、本曲榜和录音历史，可按演唱者、时间范围和关键词筛选。
- **设置**：深色 / 浅色主题；麦克风、延迟补偿、数据目录和缓存清理。
- **界面**：曲库、演唱歌单和歌词列表使用虚拟化渲染，长列表也能流畅滚动。

## 界面

<table>
  <tr>
    <td width="50%">
      <img src="screenshot/曲库页面.png" width="100%" alt="曲库页面"><br>
      <sub>曲库：多文件夹、搜索、歌单与播放队列</sub>
    </td>
    <td width="50%">
      <img src="screenshot/演唱页面.png" width="100%" alt="演唱页面"><br>
      <sub>演唱：逐句歌词、音高图与实时评分</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="screenshot/回放页面.png" width="100%" alt="回放与结算"><br>
      <sub>回放与结算：得分、等级和最需要练的句子</sub>
    </td>
    <td width="50%">
      <img src="screenshot/作品页面.png" width="100%" alt="作品页面"><br>
      <sub>作品：回放、重混、重命名、导出与删除</sub>
    </td>
  </tr>
</table>

截图来自实际运行界面。

## 下载与安装

### 绿色版

在 [GitHub Releases](https://github.com/shenzhishou2266/kba/releases/latest) 下载最新的
`kba-<版本>-win64-portable.zip`，解压到任意目录，双击 `kba.exe` 启动。不需要安装器，
整个文件夹可以移动。

首次启动会检查分析器：

- 已经装好：直接进入主界面。
- 还没装好：显示安装向导，联网下载 Python 运行时、依赖和模型。体积较大，请预留磁盘空间。

如果 `data\` 里带有分析器，移动文件夹后需要修正 `vendor\venv\pyvenv.cfg` 的 `home`，
详见 [docs/SETUP.md](docs/SETUP.md)。

### 从源码运行

要求：Windows 10/11、Rust 1.94.1、MSVC 工具链，以及可用的音频输出和麦克风设备。

```bash
cargo run -p kba-app
```

检查数据目录和分析器状态：

```bash
cargo run -p kba-app -- --doctor
```

完整的构建、数据目录、分析器复用和绿色版打包说明见 [docs/SETUP.md](docs/SETUP.md)。

## 快速上手

1. 在“曲库”左侧添加你的音乐文件夹，等待扫描完成。
2. 选中歌曲开始分析。分析会生成伴奏 / 原唱音轨、时间轴歌词和参考音高，首次需要联网下载模型。
3. 分析完成后，右键歌曲进入“演唱”，或从顶部“演唱”打开演唱歌单。
4. 点“开始演唱”会同时录音；唱完点“完成”查看得分、等级和最需要练的句子。
5. 点“保存录音”后，作品会出现在“作品”页，并计入排行榜。
6. 有 `_vocal.wav` 的作品可以重混；在“设置”里可以切换主题、选择麦克风、清理缓存。

## 常见问题

### 首次分析为什么很慢？

第一次运行需要下载 Python 依赖和模型，体积较大；之后分析都在本地执行。日常演唱和排行榜
不需要网络，只有本地没有歌词时分析器才会联网查询。

### 为什么有的歌不能计分？

评分需要原唱音高轨。只有伴奏、没有原唱轨的歌曲本次不计分；没有歌词的歌曲只保留音高图。

### 移动程序目录后分析器打不开？

修正 `data\vendor\venv\pyvenv.cfg` 的 `home`，指向新目录里的
`data\vendor\python\cpython-3.10.22-windows-x86_64-none`。

### 如何释放磁盘空间？

在“设置 → 数据”里可以分别清理歌词、歌曲、视频和模型缓存；原始歌曲和录音不会被删除。
歌曲 / 模型缓存在分析进行中不可清理。

## 文档

- [docs/USAGE.md](docs/USAGE.md)：曲库、演唱、评分、作品与排行榜的界面行为。
- [docs/SETUP.md](docs/SETUP.md)：环境要求、数据目录和分析器安装 / 迁移。
- [docs/SCORING.md](docs/SCORING.md)：逐句评分规则、状态机和 sidecar 字段。
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：模块边界、所有权规则、构建与测试。
- [docs/PROJECT-FILES.md](docs/PROJECT-FILES.md)：仓库中已提交的目录和文件说明。
- [docs/README.md](docs/README.md)：文档索引。
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)：第三方组件、来源和许可。

## 开发

```bash
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets
```

模块边界、音频管线、评分接线、测试清单和手工冒烟清单见
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。发布打包和构建环境见
[docs/SETUP.md](docs/SETUP.md)。

## 数据与隐私

- 曲库索引、分析缓存、模型、录音和配置都只保存在本机 `data\`；原始歌曲不会被复制或上传。
- 首次安装分析器会下载 Python 依赖和模型；本地没有歌词时，分析器会向 lrclib.net 查询歌词。
- 排行榜和“本曲最佳”完全由本地已保存的录音统计，不需要账号。

## 许可

Copyright (C) 2026 K吧 contributors.

本项目按 **GNU General Public License v3.0 or later（GPL-3.0-or-later）** 发布，完整文本见
[LICENSE](LICENSE)。

`vendor/app-core` 来自 Nightingale，按 GPL-3.0-or-later 授权并被链接进本程序，因此整个
K吧 也必须按 GPL 分发。本项目的源代码公开在
<https://github.com/shenzhishou2266/kba>；对外分发 `kba.exe` 或绿色包时，请保留第三方
版权与许可声明。第三方组件见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
