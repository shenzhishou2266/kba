# K吧 架构

这份文档描述重构后的模块边界。目标不是“文件更小”，而是让每个概念有唯一的
所有者、让纯逻辑能在没有 GPUI 和声卡的情况下测试。

## 依赖方向

```text
kba-app ──> kba-ui
        ├─> kba-audio ──> kba-core
        ├─> kba-bridge ─> kba-core
        │              └> vendor/app-core
        └─> kba-core
```

- `kba-core` 不依赖 GPUI、cpal 或 `app-core`。
- `kba-ui` 只依赖 GPUI。
- `vendor/app-core` 是 Nightingale 的 `app-core`，已 vendored；来源与补丁见
  `vendor/app-core/VENDOR.md`。kba 不再依赖仓库外的 Nightingale 目录。

## kba-app 模块

`RootView` 现在只是外壳：主题、当前页面、导航、退出/轮询，以及下列模块的
组合。屏幕渲染仍留在 `root/screens/*.rs`，但屏幕状态不再散落在 `RootView`。

| 模块 | 拥有 | 关键接口 |
|---|---|---|
| `requests` | 9 个资源的在途请求、代际、过期规则 | `Requests::{audio_paths, lyrics, recordings, profiles, playlists, audio_settings, input_devices}`、`accept(RequestEvent)` |
| `catalog` | `LibraryView`、选中歌曲、过滤后的行、`sing_rows`、歌单 | `replace_library`、`song(id)`、`select`、`reconcile_selection`、`rows` |
| `library_browser` | 曲库/演唱歌单的页签、搜索、歌单选择、队列、预览卡、滚动 | `set_search`、`set_library_tab`、`select_playlist`、`queue_*`、`rebuild_*` |
| `sing_stage` | 当前音轨、歌词归属、音高点、参考音高、录音门限、歌词保持 | `capture_pitch_point`、`sync_reference_pitch`、`trim_from`、`resume_line_targets` |
| `works_panel` | Works 播放栈、当前作品、歌词、重命名/删除/重混标记 | `now`、`confirm_delete`、`rename`、`back_to_leaderboard` |
| `leaderboard_panel` | 页签、演唱者、时间范围、搜索、三类行缓存 | `reconcile_profile`、`set_range`、`rebuild` |
| `recordings_store` | 作品与档案的唯一数据集 | `all`、`find`、`for_song`、`best_for`、`top_for`、`retain_after_delete` |
| `audio_preferences` | 音频设置、用户混音意图、导唱记忆、键移待确认、回放增益 | `intended_gains`、`preview_gains`、`adjust_key_shift`、`observe` |
| `playback_flow` | 播放生命周期状态机 | `tick(FlowTick) -> Vec<PlaybackEffect>`、`arm_autoplay` |
| `status_line` | 状态消息、去重、5 秒过期 | `info`、`error`、`clear`、`tick` |
| `overlay_host` | 浮层栈与优先级 | `open`、`close_top`、`dismiss_transient`、`is_open` |

### 所有权规则

1. **数据只有一份**：曲库在 `Catalog`，作品/档案在 `RecordingsStore`，音频设置在
   `AudioPreferences`，请求状态在 `Requests`。屏幕模块不得缓存副本。
2. **屏幕状态归屏幕模块**：搜索词、页签、歌单选择、滚动、录音/音高 UI 状态不再放
   `RootView`。
3. **效果留在 `RootView`**：音频播放、bridge 请求、文件对话框、状态提示、导航由
   外壳执行；屏幕模块返回状态变化或纯数据。
4. **预览与演唱分开**：曲库预览和 Works 播放固定 `0/1/0` 增益、`key_shift = 0`、
   麦克风关闭；演唱页才使用 `AudioPreferences` 的用户意图。
5. **浮层的存在位只有一份**：`OverlayHost` 的栈决定是否打开；payload 仍由原所有者
   持有，关闭时由 `RootView::close_overlay` 清理。`SavePrompt` 是唯一不被
   `dismiss_transient` 关闭的浮层。
6. **录音提交点是 sidecar**：音频先写 `{root}/.staging/...`，再 `TakeStore::commit`
   命名、移动媒体、最后原子写 sidecar。`RecordingResult`/`ReviewLoad` 的公开字段
   冻结。

## 音频与产物

- `kba-audio` 内部拆为 `engine`（Player/控制线程）、`state`（Shared/Snapshot）、
  `stem`（解码/重采样）、`mixer`（插值/变调/单帧混音）、`latency`、`device`、
  `recording`、`pitch`（基频/参考轨）、`rhythm`（onset 检测与匹配）、
  `take_score`（结束时从干声补节奏）、`save`。
- 评分数学和逐句状态机在 `kba-core::scoring`；音频线程只负责把音高样本喂给
  `Scoreboard`，结束时补节奏并发布 `ScoreSnapshot`。
- `Player` 的控制方法（play/pause/seek/gains/record/save 等）不返回 `Result`；
  只有 `load` 返回 `EngineError`。发送失败通过 `Player::is_alive()` 暴露，异步
  失败统一从快照读取，UI 不再逐处 `let _ =`。
- `PlayerSnapshot` 暴露 6 组：`transport / microphone / mix / take / pitch / score`；
  `PlayerSnapshot::current_error()` 是统一错误读取口，错误类型是 `EngineError`。
- 保存 worker 由 Engine 拥有：`SaveTake` 只启动任务；保存期间 Play/Pause/Seek
  不再被 FLAC 编码阻塞。取消/关闭先置 cancel 再 join；generation 防止旧 worker
  清掉新 take。
- `TakeStore`（`kba-core::take`）是磁盘契约唯一所有者：命名、`TakeId`、相对路径
  校验、原子 sidecar、列举、重命名、删除、导出、重混源。

## 测试

```text
cargo test --workspace
```

当前覆盖（2026-12-08）：

| crate | 测试 |
|---|---:|
| app-core (vendored) | 59 |
| kba-app | 202 |
| kba-core | 72 |
| kba-audio | 104 |
| kba-bridge | 13 |
| kba-ui | 19 |
| **合计** | **469** |

纯逻辑模块（`play_queue`、`task_slot`、`requests`、`catalog`、`library_browser`、
`sing_stage`、`works_panel`、`leaderboard_panel`、`recordings_store`、
`audio_prefs`、`playback_flow`、`status_line`、`overlay_host`、`take`、
`scoring`、`rhythm`）都有测试；GPUI 渲染、真实声卡、文件对话框仍需手工冒烟。

## 仍然存在的边界

- `root.rs` 仍包含大量渲染编排；屏幕不是独立的 GPUI entity，渲染函数仍读
  `RootView` 的模块字段。这是有意的分步：先把状态和纯逻辑变深，避免一次重写
  六条 transport 路径。
- `main: PlaybackSession` 仍由 `RootView` 持有；`PlaybackFlow` 只消费快照。
- 分析器安装、真实音频设备、IME、文件锁只能在真机验证。

## 手工冒烟清单

1. 首次安装向导：未就绪 → 进度 → 失败重试 → 进入曲库。
2. 曲库：搜索、页签、歌单、队列、双击预览、右键菜单、拖动排序。
3. 演唱：键移、导唱、录音、暂停续唱、跳过前奏/尾奏、保存/放弃、回放、重混。
4. 作品：播放、重命名、删除、导出、打开文件夹。
5. 排行榜：三页签、范围、演唱者筛选、查看作品、返回位置。
6. 浮层：每个菜单/重命名/保存提示的 Esc、遮罩、切页清理；保存提示永远在最上层。
7. 关闭程序时保存中/录音中/未保存 take 的询问行为。
8. 扫描含同名 `.lrc` / `.elrc` 的歌曲：播放卡片立即显示时间轴歌词；分析时使用该歌词
   对齐，且不覆盖已有分析结果。
