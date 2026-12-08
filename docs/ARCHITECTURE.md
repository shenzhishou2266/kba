# K吧 架构

这份文档描述当前版本的模块边界、数据所有权和线程模型。目标不是“文件更小”，而是让每个
概念有唯一的所有者，让纯逻辑能在没有 GPUI 和声卡的情况下测试。

## 依赖方向

```text
kba-app ──> kba-ui
        ├─> kba-audio ──> kba-core
        ├─> kba-bridge ─> kba-core
        │              └> vendor/app-core
        └─> kba-core
```

- `kba-core` 不依赖 GPUI、CPAL 或 `app-core`。
- `kba-ui` 只依赖 GPUI。
- `vendor/app-core` 是 Nightingale 的 `app-core`，已 vendored；来源与补丁见
  `vendor/app-core/VENDOR.md`。kba 不依赖仓库外的 Nightingale 目录。

## kba-app

### 入口与外壳

`crates/kba-app/src/main.rs` 负责：

- 初始化 `kba-bridge`，处理 `--doctor`。
- 在打开窗口前做一次廉价的 `is_ready()` 探测，避免 UI 同步访问 `app-core`。
- 创建 GPUI `Application`、1280×800 窗口、最小尺寸和全局快捷键。
- 把窗口关闭事件交给 `RootView::request_exit`。

`RootView` 是外壳：主题、当前页面、导航、退出 / 轮询，以及下列模块的组合。屏幕渲染仍在
`root/screens/*.rs`，但屏幕状态归各自的模块所有。

```text
Screen = Library | SingPicker | Sing | Leaderboard | Works | Remix | Settings
```

- `Library`：曲库与演唱歌单共用的浏览页。
- `SingPicker`：只列出已分析、有伴奏 / 原唱音轨的歌曲。
- `Sing`：演唱页。
- `Leaderboard`：总榜、本曲榜、录音历史。
- `Works` / `Remix`：作品列表与重混。
- `Settings`：主题、音频、数据与缓存。

### 顶层模块

| 模块 | 拥有 |
|---|---|
| `play_queue` | 手动播放队列、当前索引和循环模式（单曲 / 单曲循环 / 顺序 / 列表循环 / 随机） |
| `playback_session` | 一个播放器、最新快照、当前歌曲 id 和是否为曲库预览；RootView 持有演唱 / 曲库与作品两套会话 |
| `requests` | 后端请求槽、请求代号和过期规则；10 个资源槽（音频路径、三种歌词范围、作品、档案、歌单、音频设置、输入设备、缓存统计） |
| `task_slot` | 单资源在途请求的 ticket 与 generation |
| `text_input` | 搜索 / 重命名输入框和键盘绑定 |

### root 子模块

| 模块 | 拥有 | 关键接口 |
|---|---|---|
| `catalog` | `LibraryView`、选中歌曲、过滤后的行、`sing_rows`、歌单 | `apply_library`、`song(id)`、`select`、`reconcile_selection`、`rows` |
| `cover_cache` | 专辑封面图像实体与缓存 | `CoverCache::new` |
| `library_browser` | 曲库 / 演唱歌单的页签、搜索、歌单选择、队列、预览卡、滚动 | `set_search`、`set_library_tab`、`select_playlist`、`queue_*`、`rebuild_*` |
| `sing_stage` | 当前音轨、歌词归属、音高点、参考音高、录音门限、歌词保持 | `set_audio`、`set_lyrics`、`capture_pitch_point`、`trim_from` |
| `works_panel` | Works 播放栈、当前作品、歌词、重命名 / 删除 / 重混标记 | `now`、`confirm_delete`、`rename`、`back_to_leaderboard` |
| `leaderboard_panel` | 页签、演唱者、时间范围、搜索、三类行缓存 | `set_tab`、`set_profile`、`set_range`、`rebuild` |
| `recordings_store` | 作品与档案的唯一数据集 | `all`、`find`、`for_song`、`best_for`、`top_for`、`retain_after_delete` |
| `audio_preferences` | 音频设置、用户混音意图、导唱记忆、键移待确认、回放增益 | `intended_gains`、`preview_gains`、`adjust_key_shift`、`observe` |
| `playback_flow` | 播放生命周期状态机 | `tick(FlowTick) -> Vec<PlaybackEffect>`、`arm_autoplay` |
| `status_line` | 状态消息、去重、5 秒过期 | `info`、`error`、`clear`、`tick` |
| `overlay_host` | 浮层栈与优先级 | `open`、`close_top`、`dismiss_transient`、`is_open` |

### 所有权规则

1. **数据只有一份**：曲库在 `Catalog`，作品 / 档案在 `RecordingsStore`，音频设置在
   `AudioPreferences`，请求状态在 `Requests`。屏幕模块不得缓存副本。
2. **屏幕状态归屏幕模块**：搜索词、页签、歌单选择、滚动、录音 / 音高 UI 状态不放
   `RootView`。
3. **效果留在 `RootView`**：音频播放、bridge 请求、文件对话框、状态提示、导航由外壳执行；
   屏幕模块返回状态变化或纯数据。
4. **预览与演唱分开**：曲库预览和 Works 播放固定 `0/1/0` 增益、`key_shift = 0`、
   麦克风关闭；演唱页才使用 `AudioPreferences` 的用户意图。
5. **浮层的存在位只有一份**：`OverlayHost` 的栈决定是否打开；payload 仍由原所有者持有，
   关闭时由 `RootView::close_overlay` 清理。`SavePrompt` 是唯一不被 `dismiss_transient`
   关闭的浮层。
6. **录音提交点是 sidecar**：音频先写 `{root}/.staging/...`，再 `TakeStore::commit`
   命名、移动媒体、最后原子写 sidecar。`RecordingResult` / `ReviewLoad` 的公开字段冻结。

### 线程模型

- GPUI 主线程只做渲染、状态机和用户输入。
- `app-core` 的数据库、扫描、缓存、分析入队和文件对话框都在 worker 线程执行；结果通过
  `mpsc` 回到主线程，由 GPUI task 排空。请求带 ticket，只有仍是当前请求的结果才被接受。
- 音频引擎有一个专用控制线程和 CPAL 输入 / 输出回调线程；回调不分配内存、不访问磁盘。
  参考音高轨和参考 onset 另有整曲分析 worker。
- 录音保存由 Engine 自己的 worker 执行，避免 FLAC 编码阻塞播放 / 暂停 / 跳转。

## kba-ui

`kba-ui` 只有设计 token 和通用控件：

- `theme`：深色 / 浅色两套颜色、间距和圆角。
- `button`：按钮类型与规格。
- `widgets`：自绘的通用控件。

它不依赖业务 crate；业务状态不应进入 `kba-ui`。

## kba-audio

音频引擎按职责拆分：

| 模块 | 职责 |
|---|---|
| `engine` | `Player` 门面、命令、控制线程 |
| `state` | `Shared` 原子状态、`PlayerSnapshot` 读取 |
| `stem` | Symphonia 解码、采样率转换 |
| `mixer` | 变调比例、粒度变调、单帧混音、输出回调 |
| `latency` | 往返延迟校准状态机与测试音 |
| `device` | CPAL 输入 / 输出流和设备选择 |
| `recording` | 无设备的 take 导出：WAV / FLAC / sidecar 暂存 |
| `save` | Engine 拥有的保存 worker、generation 与取消 |
| `pitch` | 基频检测、原唱参考轨、实时评分喂数 |
| `rhythm` | onset 检测与节奏匹配 |
| `take_score` | 结束时从干声补每句节奏 |

### Player 与快照

- `Player::load` 返回 `EngineError`；其余控制方法（play / pause / seek / gains / record /
  save 等）不返回 `Result`。
- 发送失败通过 `Player::is_alive()` 暴露；异步失败统一从快照读取。
- `PlayerSnapshot` 分 6 组：`transport / microphone / mix / take / pitch / score`。
  `PlayerSnapshot::current_error()` 是统一错误读取口，错误类型是 `EngineError`。
- `ScoreSnapshot` 只有 `ready` 和 `summary: Arc<ScoreSummary>`；评分规则和逐句结果见
  [SCORING.md](SCORING.md)。
- `TakeSummary` 带上 `Arc<ScoreSummary>`，结算页直接读最终摘要，不再有“评分中”等待阶段。

### 音频管线

```text
Symphonia 解码 -> 重采样 -> 每轨增益 -> 变调 / 混音 -> CPAL 输出
                                      ^
麦克风输入 -> 延迟补偿 -> 音高 / onset / 录音干声
```

- 输出设备决定采样率；stem 用线性插值重采样，这是当前实现，带限重采样在路线图中。
- 麦克风输入和录音干声已经使用 windowed-sinc 重采样。
- 音高参考轨在加载后由独立线程整曲预计算，UI 只读结果；实时评分用 100 ms 窗口喂
  `Scoreboard`。

### 录音与保存

- 录音先写内存 / 临时缓冲；点“保存录音”后，Engine 的保存 worker 把混音、FLAC、干声写进
  `{recordings}/.staging/`。
- `TakeStore`（`kba-core::take`）是磁盘契约的唯一所有者：命名、`TakeId`、相对路径校验、
  原子 sidecar、列举、重命名、删除、导出、重混源。
- 保存顺序是“媒体先移动，sidecar 最后写”；sidecar 是提交点。失败会回滚已移动的媒体。
- 取消 / 关闭先置 cancel 再 join；generation 防止旧 worker 清掉新 take。

## kba-core

纯领域 crate：

| 模块 | 内容 |
|---|---|
| `lib` | `SongView`、`LibraryView`、`LyricSegment`、`RecordingView`、`ProfileView` 等视图类型 |
| `recording` | `RecordingSidecar` 的稳定 JSON 契约 |
| `scoring` | 有效句计划、音准 / 节奏、`Scoreboard`、等级和 `ScoreSummary` |
| `leaderboard` | 总榜、本曲榜、录音历史和筛选 |
| `pitch` | 频率 / 半音 / 音名转换 |
| `take` | `TakeStore`、`TakeDraft`、`TakeId`、原子 sidecar 和导出 |

`kba-core` 不引用 GPUI、CPAL 或 `app-core` 的类型。评分数学、排行榜排序和 take 磁盘规则
都在这里，音频线程和 UI 只负责喂数据 / 读快照。

## kba-bridge

`kba-bridge` 是 `app-core` 的门面，也是 kba 自己的 JSON 配置层：

- `data_dir` / `recordings_dir`：绿色版布局，`KBA_DATA_DIR` 可覆盖。
- `init` / `is_ready` / `analyzer_state`：启动探测，只有这几个函数足够便宜，能在启动路径调用。
- `library_view`、`add_library_folder`、`remove_library_folder`、`rescan_library`：
  曲库扫描和视图映射。
- `lyrics_for_song`、`audio_paths`、`enqueue_song`：歌词、音轨和分析队列。
- `cache_stats`、`clear_lyrics_cache`、`clear_song_cache`、`clear_video_cache`、
  `clear_model_cache`：设置页的缓存统计与清理。
- `playlists` / `ui_settings` / `audio_settings` / `profiles`：kba 自己的 JSON 文件和
  `app-core` 配置。
- `recordings`、`rename_recording`、`delete_recording`、`export_recording`：作品操作。

UI 永远拿不到 `app-core` 的类型；所有数据在这里映射成 `kba-core` 视图。除 `data_dir`、
`recordings_dir`、`is_ready` 和 `analyzer_state` 这几个廉价函数外，调用方必须把 bridge
操作放到 worker 线程。

## vendor/app-core

`vendor/app-core` 来自 Nightingale，提供曲库数据库、扫描、歌词、分析队列、档案和
vendored 分析器安装逻辑。kba 在它上面保留了少量本地补丁（多音乐文件夹、同名 `.lrc`
导入、编码检测等），完整列表见 [VENDOR.md](../vendor/app-core/VENDOR.md)。

## 构建与依赖

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

### Cargo.lock

`app-core` 依赖 `lofty ^0.23`，而 0.23.x 已全部被 yank（Nightingale 自己靠锁文件固定
0.23.3 才能构建）。本仓库继承了 Nightingale 的 `Cargo.lock`，因此可以正常构建。

**不要对整个工作区执行 `cargo update`**，否则会重新解析依赖并因 yanked 版本失败。
需要升级单个依赖时用 `cargo update -p <crate>`；如果必须重建锁文件，先把 `app-core`
的 `lofty` 升到 `0.24` / `0.25`（需同步修改其调用点）。

### dev 构建

- `Cargo.toml` 单独提高了 `gpui`、`taffy`、`image`、`kba-app`、`kba-audio`、Symphonia
  和 `flacenc` 在 dev 构建下的 `opt-level`。
- 未优化的 MP3 解码和 FLAC 编码会慢到不可用；GPUI 未优化时拖动、滚动和按钮反馈也会明显
  发涩。
- 如果仍觉得不跟手，先用 `cargo run --release -p kba-app` 排除 debug 构建本身的影响。

## 测试

```bash
cargo test --workspace
```

当前覆盖（2026-12-08）：

| crate | 测试 |
|---|---:|
| app-core (vendored) | 59 |
| kba-app | 208 |
| kba-core | 72 |
| kba-audio | 104 |
| kba-bridge | 13 |
| kba-ui | 19 |
| **合计** | **475** |

纯逻辑模块（`play_queue`、`task_slot`、`requests`、`catalog`、`library_browser`、
`sing_stage`、`works_panel`、`leaderboard_panel`、`recordings_store`、`audio_prefs`、
`playback_flow`、`status_line`、`overlay_host`、`take`、`scoring`、`rhythm`）都有测试；
GPUI 渲染、真实声卡、文件对话框和 IME 仍需手工冒烟。

## 手工冒烟清单

1. 首次安装向导：未就绪 → 进度 → 失败重试 → 进入曲库。
2. 曲库：搜索、页签、歌单、队列、双击预览、右键菜单、拖动排序、添加 / 移除文件夹。
3. 演唱：键移、导唱、录音、暂停续唱、跳过前奏 / 尾奏、保存 / 放弃、回放、重混。
4. 作品：播放、重命名、删除、导出、打开文件夹。
5. 排行榜：三页签、范围、演唱者筛选、查看作品、返回位置。
6. 浮层：每个菜单 / 重命名 / 保存提示的 Esc、遮罩、切页清理；保存提示永远在最上层。
7. 关闭程序时保存中 / 录音中 / 未保存 take 的询问行为。
8. 扫描含同名 `.lrc` / `.elrc` 的歌曲：播放卡片立即显示时间轴歌词；分析时使用该歌词
   对齐，且不覆盖已有分析结果。
9. 设置：主题切换、麦克风切换、延迟测试、缓存统计和四类缓存清理。
10. 旧作品（sidecar 没有 `points` / `max_points`）：作品页显示“未评分”，可播放、导出、
    重混，但不出现在任何排行榜中。

## 已知限制

- `root.rs` 仍包含大量渲染编排；屏幕不是独立的 GPUI entity，渲染函数仍读 `RootView` 的
  模块字段。这是有意的分步，先把状态和纯逻辑变深。
- `PlaybackSession` 仍由 `RootView` 持有；`PlaybackFlow` 只消费快照。
- 分析器安装、真实音频设备、IME、文件锁只能在真机验证。
- 多演唱者档案的数据层已就绪，界面只使用默认档案，没有创建 / 切换入口。
- stem 播放和变调仍是线性插值；麦克风输入和干声已经是 windowed-sinc。
- 无歌词的 5 秒段落 fallback、实时本句质量条、音准 / 节奏 / 完整度分项诊断尚未实现。
- 未评分作品不进入排行榜，包括录音历史；作品页仍会列出它们。
