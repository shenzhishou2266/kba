# K吧评分规则设计（v2）

> **状态：核心规则已实现，界面细节以当前代码为准。** 当前代码位于 `kba-core::scoring`，
> 新作品写入 `scoring_version = 2`。逐句累计、音准 70% + 节奏 30%、覆盖率、八度偏移和等级
> 已经落地；无歌词的 5 秒段落 fallback、实时本句质量条、音准 / 节奏 / 完整度分项诊断
> 仍是设计提案，尚未实现。第 1 节保留的是改造前的背景和动机，其中“当前实现”指
> 比率制的旧版本，不是现在的代码。

> 目标：**逐句累积分**、**每首歌满分不同**、暂停/重唱/跳转不丢已唱句、提前结束不能刷分、跨歌仍然可比较。
>
> 本文只定义规则、数据流和模块边界，不写实现代码。评分维度固定为**音准 70% + 节奏 30%**；完整度作为覆盖率乘数；不再使用星级，统一用 SSS/SS/S/A/B/C/D。

## 0. 已定决策

| 项目 | 决策 |
|---|---|
| 单句分值 | 固定 100 分，不按字数/音符数加权 |
| 整首满分 | `100 × 有效句数`，不同歌不同 |
| 总分 | 所有句子得分之和 |
| 百分比 | 内部 `总分 / 满分`，用于定级和跨歌排序；不直接展示 |
| 歌曲内排行榜 | 按原始总分；界面显示等级 + 得分 |
| 跨歌总榜 | 内部按百分比排序；界面显示等级 + 原始分，不比原始分排序 |
| 界面显示 | 得分 + 等级；满分/百分比属于内部参考数据 |
| 评分风格 | 中间型：友好但有区分度 |
| 评分维度 | 音准 70% + 节奏 30% |
| 等级 | SSS / SS / S / A / B / C / D，不使用星级 |
| 完整度 | 作为每句的覆盖率**乘数**，不单独做第三个加法维度 |
| 数据字段 | 只存 `points`、`max_points`、`scoring_version`；不保留 `score` 别名 |
| 旧作品 | 不迁移、不兼容；没有新评分字段的作品显示“未评分”，不进排行榜 |

这不是复刻唱吧的隐藏公式。唱吧的具体算法没有公开；这里实现的是“逐句累加、每歌满分不同”的产品逻辑，用我们自己的音准/节奏数据来算。

---

## 1. 为什么要改

改造前的实现是**比率制**：

```text
score = earned / singable × 1000
```

`earned` 和 `singable` 在 `crates/kba-audio/src/pitch.rs` 里按 40 ms tick 累计，所有歌满分都是 1000。它有三个问题：

1. **暂停/继续、±10 秒跳转会清零**  
   `Command::ResumeRecording` 和 `Command::Seek` 都会调用 `pitch_state.reset(&shared)`，而 `PitchState::reset` 会把 `earned`/`singable` 一起清空。结果是：唱到一半暂停再继续，最终分只算最后一段；录音和音高图却保留了前面，两者不一致。

2. **只唱一小段也能高分**  
   seek 到简单句、只唱几秒再“完成”，分母只覆盖这几秒，分数可以接近 1000。排行榜会被短片段刷。

3. **所有歌满分一样，没有“这首歌越唱越有分”的感觉**  
   唱好一句只是把平均值拉高一点；唱差一句会把平均值拉低。用户感知不到“这一句赚到了多少分”。

改成累积分制后，这三个问题会自然消失：

- 已唱完的句子保留分数，暂停只影响当前句；
- 满分按整首歌算，短片段拿不到高分；
- 每句“+92”直接加到总分上。

---

## 2. 计分模型

### 2.1 基本公式

```text
line_score(i) ∈ [0, 100]
max_points    = 100 × N_valid
total_points  = Σ line_score(i)
percentage    = total_points / max_points
grade         = grade_for_percentage(percentage)
```

- `N_valid`：有效句数，见第 3 节。
- `line_score` 取整数 0..100；总分是整数和，避免浮点累计误差。
- 没唱、跳过、漏唱的句子记 0，但**仍然占满分**。这正是累积分制防刷分的关键。
- 无效句（没有音高参考的纯器乐/说唱/空行）不计入满分，界面显示“—”。

### 2.2 示例

一首歌有 4 句，其中第 4 句没有音高参考，所以有效句 3 句，满分 300：

| 句子 | 演唱情况 | 句分 |
|---|---|---:|
| 1 | 唱得好 | 92 |
| 2 | 只唱了一半 | 48 |
| 3 | 跳过 | 0 |
| 4 | 无音高参考 | — |

```text
total = 92 + 48 + 0 = 140
max   = 300
百分比 = 46.7%
```

唱满整首、平均 90 分，就是 `270 / 300 = 90%`；只唱副歌 10 句、每句 100 分，是 `1000 / 5000 = 20%`，不会因为“唱得少所以平均分高”而刷榜。

### 2.3 等级

界面显示“得分 + 等级”，不再使用星级；满分和百分比只作为内部排序/等级计算数据，不直接展示。等级由百分比直接得出：

| 等级 | 百分比 |
|---|---:|
| SSS | ≥ 95% |
| SS | ≥ 90% |
| S | ≥ 80% |
| A | ≥ 70% |
| B | ≥ 60% |
| C | ≥ 50% |
| D | < 50% |

- 新作品用 `points / max_points` 在内部算百分比和等级。
- 旧作品没有 `points` / `max_points`，显示“未评分”，不参与排行榜；不做 0..1000 兼容映射。
- 同一套等级同时用于实时结算、作品页、本曲榜；跨歌总榜在内部按百分比排序，但界面只显示等级 + 原始分。

---

## 3. 有效句

有效句来自现有的 `LyricSegment`（`crates/kba-core/src/lib.rs`）：

- `start_ms < end_ms`；
- `text` 非空（或至少有一个 word）；
- 该时间段内参考音高存在且累计 ≥ 150 ms。

处理规则：

1. 按 `start_ms` 排序。
2. 重叠句裁剪：`end = min(end, next.start)`，避免同一段被两句重复计分。
3. 完全落在另一句内部、或长度为 0 的句子丢弃。
4. 没有参考音高的句子标记 `Invalid`，不计入满分，界面显示“—”。
5. 纯器乐间奏没有歌词行，自然不影响满分。

### 3.1 没有歌词 / 没有原唱轨

| 情况 | 处理 |
|---|---|
| 有歌词、有原唱轨 | 正常逐句累积分 |
| 有歌词、无原唱轨（只有伴奏） | 当前不计分，界面提示“无原唱轨，本次不计分”；“参考分”仍是设计提案 |
| 无歌词、有原唱轨 | 当前不生成评分：没有歌词行就不会构建 `ScorePlan`；5 秒段落 fallback 仍是设计提案，尚未实现 |
| 无歌词、无原唱轨 | 不计分，只保留音高图 |

原唱轨是评分的前提。用伴奏当参考会把贝斯、合成器、和声当成人声，分数不可信；因此当前实现没有原唱轨时直接不计分，也不保存分数。

---

## 4. 单句音准（占 70%）

### 4.1 数据对齐

- 实时：麦克风音高按往返延迟对齐到歌曲位置，使用现有的 `mic_pitch_position_ms`。
- 回放/最终评分：干声已经过延迟补偿，直接按采样位置对齐。
- 变调：参考音高乘以 `pitch_ratio(key_shift)`，与现有逻辑一致。

### 4.2 全局八度偏移

现在的 `pitch_similarity` 对每一帧做 `% 12` 折叠，导致“C 唱成 B”也能拿 0.83。新规则改为**整次演唱只选一个八度偏移**：

1. 收集所有“参考有音高、麦克风有音高”的帧。
2. 候选偏移：`-24, -12, 0, +12, +24` 半音。
3. 对每个候选，计算 `|mic - ref - offset|` 的 cents 误差中位数。
4. 选误差中位数最小的；并列时选离 0 最近的。
5. 有效帧少于 2 秒时默认 0。

这样：

- 男声低八度唱女声歌：`-12` 生效，正常得分；
- 整首歌里某一个音唱成邻近的 B：全局偏移仍是 0，这个音按 1100 cents 误差记 0；
- 整首歌故意低一个八度：仍然算对（这是八度容忍的边界，保留）；
- 唱三度/五度和声：不奖励，按偏离计分。

### 4.3 窗口与误差

- 以 **100 ms** 为一个评分窗口，和参考音高轨的 10 Hz 对齐。
- 每个窗口取麦克风音高相对参考音高的 **中位数误差**，减少颤音和瞬时检测抖动的影响。
- 如果窗口内参考音高变化超过 1 个半音（换音），跳过该窗口，避免把换音瞬间算成跑调。
- 参考音高为 `None` 的窗口不计入分母。
- 参考有音高、麦克风没有音高的窗口：不计入 `pitch_quality`（没有麦克风样本），只计入覆盖率的分母；如果整句都没唱，`pitch_quality` 记 0、`coverage` 记 0，句分自然为 0。

### 4.4 音准曲线

中间型默认参数：

```text
FULL_CREDIT_CENTS = 60
ZERO_CENTS        = 300

t = clamp((error_cents - 60) / (300 - 60), 0, 1)
q = 1 - t²(3 - 2t)          // smoothstep
```

| 误差 | 音准质量 q | 说明 |
|---:|---:|---|
| 0–60 cents | 1.00 | 满分区间 |
| 100 cents | ≈ 0.93 | 差一个半音 |
| 150 cents | ≈ 0.68 | 差 1.5 个半音 |
| 200 cents | ≈ 0.38 | 差一个全音 |
| 300 cents | 0 | 差三个半音 |

对比旧规则：旧规则差 3 个半音还有 0.5，差 2 个半音还有 0.67；新规则明显更严格，但仍然给 1 个半音的偏差留了 0.93。阈值是常量，后续可以按“鼓励/中间/严格”做设置。

### 4.5 覆盖率

```text
coverage = 麦克风有声的参考音高时长 / 参考音高总时长
```

- “有声”以麦克风基频存在为准；短促的辅音可以允许 100 ms 的 hold。
- 覆盖率是**乘数**，不是第三个加法维度。否则“没唱”会在音准和完整度里被扣两次。
- 长音提前断掉、整句漏唱、只唱半句，都会通过覆盖率自然扣分。

### 4.6 单句得分

评分维度固定为音准 70% + 节奏 30%：

```text
line_quality = coverage × (0.70 × pitch_quality + 0.30 × rhythm_quality)
line_score   = round(100 × line_quality)
```

- `pitch_quality` 只在“参考有音高且麦克风有声”的窗口上平均；完全没唱时记 0。
- `rhythm_quality` 见第 5 节。
- 如果某句完全检测不到节奏参考（长音、纯即兴），该句退化为 `coverage × pitch_quality`，节奏维度显示“—”，不把 0 强行乘进去。
- 每句满分固定 100，和句子长短无关；用户已明确选择这一点。

---

## 5. 节奏（占 30%）与完整度

### 5.1 节奏判定

参考现有的音街思路：**音符起点 + 时值容差 + 乐理权重**。

1. **参考起点**  
   从原唱人声提取 onset：谱能量突变 + 音高变化 + 有声段起点。再用歌词的 word 起点做校正（±80 ms 内吸附）。结果是一串“应该在哪一刻起唱”的时间点。

2. **麦克风起点**  
   在干声/实时麦克风上做同样的谱能量 onset 检测，结合音高起点，得到实际起唱时间。

3. **匹配与容差**  
   对每个参考起点找最近的麦克风起点：

   ```text
   |Δ| ≤ min(note_len / 4, 100 ms)  → 1.0
   |Δ| ≤ min(note_len / 3, 160 ms)  → 0.6
   |Δ| ≤ min(note_len / 2, 250 ms)  → 0.3
   其他                              → 0
   ```

4. **权重**  
   - 气口后的第一个音：1.0（进唱点最重要）；
   - 连续同音的第一个音：0.7；
   - 连续同音的非首音：0（不重复惩罚，允许自由处理）；
   - 其余音符：0.5。

5. **句节奏分**  
   加权平均。没有可检测起点的句子（长音、纯即兴）节奏维度显示 `—`，该句按音准+覆盖率计分，不把节奏 0 强行乘进去。

节奏检测的难点是连音、转音和辅音；第一版先做“能稳定检测到的起音”，检测不到的音符不扣分，避免把连音误判成抢拍。

### 5.2 完整度

完整度就是覆盖率，直接作为乘数：

- 整句没唱：0；
- 只唱一半：0.5；
- 长音提前收：覆盖率下降；
- 唱了但音不准：覆盖率仍是 1，音准分低。

结算页可以单独显示“完整度 81%”作为诊断，但总分不会再单独加一个完整度权重。

### 5.3 技巧/情感

颤音、滑音、强弱起伏、气声等**只做标签，不做分数**。理由和音街一致：这些维度主观、设备相关，做成分数容易产生“假精度”。以后可以做：

- “颤音稳定”
- “有滑音”
- “强弱起伏明显”
- “长音维持不错”

标签不影响总分，也不影响排行榜。

---

## 6. 累加与状态机

### 6.1 句子状态

```text
Invalid   无效句，不计入满分
Pending   还没唱到
Active    正在唱
Scored    已唱完，有 0..100 的句分
Missed    已跳过/漏唱，句分 0
```

### 6.2 事件规则

| 事件 | 已唱完的句子 | 当前句 | 后面的句子 | 总分 |
|---|---|---|---|---|
| 正常唱完一句 | 保留 | 提交句分 | 不变 | 加上句分 |
| 暂停 | 保留 | 冻结 | 不变 | 不变 |
| 继续演唱 | 保留 | 回退到句首前约 2 秒，重唱当前句；若当前句已 Scored（暂停在两句之间），先撤回该句旧分 | 不变 | 减去被撤回的旧分，再按新演唱加回 |
| ±10 秒回退 | 保留目标之前的句子 | 目标所在句重置为 Active | 目标之后的句子清回 Pending | 减去被清掉的句分 |
| ±10 秒快进 | 保留 | 目标所在句 Active | 跨过的句子标记 Missed（0） | 不变（后面的句子不再加分） |
| 重唱某句 | 其他句保留 | 该句替换 | 不变 | 减旧分、加新分；可能小幅回落 |
| 提前“完成” | 保留 | 提交当前句 | 全部标记 Missed（0） | 只保留已唱部分；满分仍是整首 |
| 自然唱到结尾 | 保留 | 提交 | 全部 Scored/Missed | 最终总分 |
| 换歌/放弃 | 全部清空 | — | — | 0 |

关键点：

- **满分永远是整首歌的有效句数**，不是“实际唱到的部分”。提前结束只会在总分上留下空白，不会降低满分。
- **重唱替换，不重复累加**。这样总分和最终保存的干声一致；如果重唱更差，总分可能小幅回落，但“本曲最佳”仍取历史最高。
- **暂停/继续只影响当前句**。这是和现在 `pitch_state.reset` 最大的区别。
- **向后 seek 会清掉后面的句分**，因为录音缓冲也在那个位置截断；向前 seek 把跨过的句子记 0，因为那段没有唱。

### 6.3 “分数只升不降”的边界

正常演唱时总分只增；只有两种显式操作会让总分回落：

1. 回退并重唱某句（旧分被替换）；
2. 向后 seek 后重新唱后面的句子。

这是符合直觉的：用户主动重唱，分数当然要按新的演唱更新。若希望“只升”，可以改成“每句取本次最好”，但那样分数会和最终保存的录音不一致，不建议。

---

## 7. 实时、结算与排行榜

### 7.1 实时

- 顶部：当前得分 + 等级，例如 `A · 2,340`；满分/百分比只在内部使用。
- 当前句：高亮当前行；本句实时质量条尚未实现。
- 句末：已唱句显示 `+分数`；分数跳变动画尚未实现。
- 歌词行：已唱句显示小徽标（`+分数` / 未唱），当前句高亮。
- 结算：得分 + 等级；列出最需要练的 3 句。

### 7.2 结算

- 主数字：等级 `A` + 得分 `4,280`，例如 `A · 4,280`。
- 百分比和满分不在界面直接展示；它们用于定级和内部排序。
- 诊断：当前结算页显示等级、得分、本曲最佳和最需要练的 3 句；“音准 / 节奏 / 完整度”
  分项诊断尚未在界面展示。诊断维度不是总分的加权项：音准/节奏只在有演唱的句子上平均，
  完整度在全部有效句上平均；总分仍由每句的 70/30 合并得出。
- 句子列表：每句 `+分数`，Miss 标灰，无效句显示“—”。
- “最需要练的 3 句”：按句分从低到高，跳过无效句。
- 旧作品：显示“未评分”，不展示旧分，也不进排行榜。
- 无原唱轨：显示“无原唱轨，本次不计分”。

### 7.3 排行榜

| 视图 | 排序/显示 |
|---|---|
| 歌曲总榜（跨歌） | 内部按 `percentage_bp` 排序；界面显示等级 + 原始分，不显示百分比/满分 |
| 本曲榜（同一首歌） | 按原始总分排序；同一首歌满分相同，公平；显示等级 + 得分 |
| 录音历史 | 显示等级 + 得分；未评分作品显示“未评分” |
| 本曲最佳 | 显示本曲最高等级 + 得分；未评分作品不参与 |

原因：不同歌满分不同，跨歌直接用原始分排序会变成“谁唱的歌长”，所以总榜内部用百分比；但百分比和满分是参考数据，界面只需要等级和得分。

---

## 8. 数据模型（不做旧兼容）

### 8.1 新的 sidecar 字段

`RecordingSidecar`（`crates/kba-core/src/recording.rs`）只增加这三项，**删除旧的 `score` 字段，不再读写**：

```rust
#[serde(default)]
pub points: u32,
#[serde(default)]
pub max_points: u32,
#[serde(default)]
pub scoring_version: u32,
```

- 新作品：`points` / `max_points` 有值，`scoring_version = 2`。
- 旧作品：没有这三项 → `points = 0`、`max_points = 0`、`scoring_version = 0`；界面显示“未评分”，不进排行榜。
- 不写迁移脚本，不把旧 `score` 映射成 `points` / `max_points`，不留 `score` 别名。
- `TakeDraft`（`crates/kba-core/src/take/mod.rs`）用这三项替换 `score`，`TakeStore::commit` 写进 sidecar。
- `RecordingView` 用这三项替换 `score`。
- `RecordingResult` / `ReviewLoad`（`crates/kba-audio/src/state.rs`）用 `points` / `max_points` / `scoring_version` 替换 `score`；不留兼容字段。这会打破原先“公开字段冻结”的约定，按本次要求直接替换。
- 百分比和等级一律由 `points / max_points` 现算，不落盘。

### 8.2 JSON 示例

新作品：

```json
{
  "points": 4280,
  "max_points": 5400,
  "scoring_version": 2
}
```

旧作品：

```json
{
  "score": 812
}
```

读出结果是 `points = 0`、`max_points = 0`、`scoring_version = 0`；旧的 `score` 被 serde 忽略，不读、不映射、不展示为分数。作品仍可播放/导出/重混，但显示“未评分”。

### 8.3 排行榜结构

- `LeaderboardOverallRow`：`best_points`、`best_max_points`、`best_percentage_bp`；删除 `best_score`。
- `LeaderboardSongRow`：`points`、`max_points`、`percentage_bp`；删除 `best_score`。
- `LeaderboardHistoryRow`：`points`、`max_points`、`percentage_bp`、`scoring_version`；删除 `score`。
- 排序规则：
  - 跨歌总榜：按 `percentage_bp` 降序；同百分比再按 `points` 降序，最后按最近时间；
  - 本曲榜：按 `points` 降序（同一首歌满分相同，原始总分和百分比同序）；
  - 历史：按时间倒序，显示等级 + 得分；未评分作品显示“未评分”
- `max_points = 0` 的未评分作品不进入排行榜；不做新旧混排的兜底字段。
- `RecordingsStore::best_for`、`kba-core::leaderboard::best_take_for_song` / `top_takes_for_song` 改成按 `points` / `max_points` 计算；函数名去掉 `score`，返回 `points` 或 `ScoreSummary`。

### 8.4 旧作品

- 不迁移、不重算、不加兼容字段。
- 旧作品没有 `points` / `max_points`，显示“未评分”，不进排行榜；仍可播放、导出、重混。
- 旧的 `score` 字段直接忽略；不做 0..1000 → 百分比映射。
- 以后如果确实想恢复旧作品分数，可以单独做一次“从 `_vocal.wav` 重算”的维护动作，写入新的 `points` / `max_points` / `scoring_version`；这不属于本次范围。
- `scoring_version` 只记录分数按哪版公式算；规则再改就加一，不把不同版本的分数混排。

### 8.5 档案分

- 旧的 `ScoreView` / `ProfileView.scores` / `add_score` / `save_score_for_take` 是未使用的评分管线；删除。
- 档案只保留 `active` / `names`；首次保存时用 `ensure_profile()` 创建“我”，不再写分数历史。
- 排行榜和“本曲最佳”全部从 recordings 的 `points` / `max_points` 计算，不读档案分数历史。

---

## 9. 架构与模块边界

### 9.1 `kba-core::scoring`（新增纯模块）

不依赖 GPUI、cpal、app-core。建议类型：

```rust
pub struct LineRange { pub index: usize, pub start_ms: u64, pub end_ms: u64 }

pub struct ScoreLine {
    pub index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub scorable: bool,
}

pub struct ScorePlan {
    pub lines: Vec<ScoreLine>,
    pub max_points: u32,
}

pub struct PitchSample {
    pub position_ms: u64,
    pub reference_hz: Option<f32>,
    pub mic_hz: Option<f32>,
    pub mic_rms: f32,
    pub elapsed_ms: u32,
}

pub enum LineState { Invalid, Pending, Active, Scored, Missed }

pub enum Grade { Sss, Ss, S, A, B, C, D }

pub struct LineResult {
    pub index: usize,
    pub points: u8,
    pub pitch: u16,        // 0..1000
    pub rhythm: Option<u16>, // 0..1000；None = 该句无法测节奏，按音准退化为音准+覆盖率
    pub coverage: u16,     // 0..1000
    pub state: LineState,
}

pub struct ScoreSummary {
    pub points: u32,
    pub max_points: u32,
    pub percentage_bp: u16, // 0..10000
    pub grade: Grade,
    pub lines: Vec<LineResult>,
}
```

核心接口：

```rust
pub fn build_plan(lines: &[LineRange], reference: &[PitchPoint]) -> ScorePlan;
pub fn estimate_octave_offset(samples: &[(f32, f32)]) -> i32;
pub fn window_quality(error_cents: f32) -> f32;
pub fn grade_for_percentage_bp(bp: u16) -> Grade;

pub struct Scoreboard { /* ... */ }

impl Scoreboard {
    pub fn new(plan: ScorePlan) -> Self;
    pub fn set_octave_offset(&mut self, offset: i32);
    pub fn observe(&mut self, sample: PitchSample);
    pub fn flush(&mut self);
    pub fn seek(&mut self, target_ms: u64);
    pub fn resume_at(&mut self, line_index: usize);
    pub fn resume_at_position(&mut self, position_ms: u64);
    pub fn set_line_rhythm(&mut self, line_index: usize, rhythm: Option<f32>);
    pub fn finish(&mut self) -> ScoreSummary;
    pub fn summary(&self) -> ScoreSummary;
}
```

```rust
pub struct PitchPoint {
    pub position_ms: u64,
    pub hz: Option<f32>,
}
```

`PitchPoint` 是纯数据，可以从 `kba-audio::ReferencePitchPoint` 转换，避免 `kba-core` 依赖音频类型。

### 9.2 `kba-audio` 接线

- `PitchState` 里的 `earned`/`singable` 替换为 `Scoreboard`；仍然由现有 40 ms tick 喂参考/麦克风音高。
- 新增 `Command::SetScorePlan(ScorePlan)`：app 在歌词和参考轨就绪后构建计划并发送；引擎按计划重置/初始化 `Scoreboard`。歌词晚到时会重新构建。
- `Shared` 增加 `score_snapshot: Mutex<ScoreSnapshot>`；音频线程在实时 tick、句末、seek、暂停和结束时发布摘要，UI 只读快照。
- `PitchSnapshot.score` 删除，不再保留 0..1000 兼容字段；`PlayerSnapshot` 增加 `score` 分组：

```rust
pub struct ScoreSnapshot {
    pub ready: bool,
    pub points: u32,
    pub max_points: u32,
    pub percentage_bp: u16,
    pub grade: Grade,
    pub active_line: Option<usize>,
    pub lines: Vec<LineResult>,
}
```

- `ResumeRecording` 不再 `pitch_state.reset`；改成 `scoreboard.resume_at_position(record_from_ms)`，只重置当前句及之后。
- `Seek` 不再整体 reset；改成 `scoreboard.seek(target_ms)`。
- `StartRecording`/`Load`/`DiscardTake` 才整体 reset。
- `finish_recording` 从实时 `Scoreboard` 取音高/覆盖率，补干声节奏后 `finish()`；`TakeDraft` 写入 `points`/`max_points`/`scoring_version`。

### 9.3 最终评分：实时音高 + 干声节奏

最终分不是把整条干声重新做一遍 YIN。实测那样会在 4 分钟的歌上把控制线程 blocking 数秒，所以实现改成：

- **音准 / 覆盖率**来自实时 `Scoreboard`。它记录的是同一支麦克风、同一首参考轨的 100 ms 窗口；暂停、重唱、seek 已经按第 6 节处理，最终快照就是这次 take 的真实累计。
- **节奏**在 `finish_recording` 时从干声做一次 onset 检测，按句匹配参考 onset，再 `set_line_rhythm` 回填到 `Scoreboard`。
- 然后 `Scoreboard::finish()` 汇总总分、满分、百分比、等级和逐句结果。
- 这样既保留了“最终分和录音一致”的语义，又不会为了再检测一遍基频阻塞音频线程。

以后如果要支持“旧作品重算”，可以在后台 worker 里做完整干声评分；本次不实现。

实现上：

1. `finish_recording` 拿到干声、`ScorePlan`、参考 onset 和实时 `Scoreboard`。
2. 用 `add_rhythm` 给每句补节奏；没有可测节奏的句子回退到音准+覆盖率。
3. `Scoreboard::finish()` 生成最终 `ScoreSummary`，写入 `TakeDraft`/`PendingTake`/`score_snapshot`。
4. UI 直接读取最终 summary；不再需要“评分中”等待阶段。
5. 关闭程序/换歌时跳过评分，避免退出变慢。

### 9.4 `kba-app`

- 歌词加载后把 `Vec<LineRange>` 发给引擎；不需要把整份歌词传进音频层。
- 用 `snapshot.score` 的 `points` / `max_points` / `grade` 渲染总分、当前句、逐句徽标。
- 结算面板读 `snapshot.score`；保存时把 `points` / `max_points` / `scoring_version` 放进 `TakeDraft`。
- 重混时从原作品 `RecordingView` 复制这三个字段到 `ReviewLoad`。
- 排行榜跨歌用 `percentage_bp` 排序，本曲用 `points` 排序；不再有 `score` 字段。
- 删除 `stars_for_score` 及其调用；统一用 `grade_for_percentage_bp`。

### 9.5 `kba-bridge`

- 读写新增 sidecar 字段。
- `RecordingView` 映射 `points` / `max_points` / `scoring_version`。
- 旧 sidecar 缺字段时按 0 读出并显示“未评分”；不迁移、不加别名。

### 9.6 依赖方向

```text
kba-app → kba-ui / kba-audio / kba-bridge / kba-core
kba-audio → kba-core
kba-bridge → kba-core
kba-core 不再依赖音频/UI
```

评分数学、计划、状态机都在 `kba-core`；音频线程只负责“采样 + 喂样本”；UI 只读快照。

---

## 10. 边界情况

| 情况 | 处理 |
|---|---|
| 暂停在句中 | 当前句冻结；继续时回退到句首前约 2 秒，重置当前句 |
| 暂停在两句之间 | 回退到上一句开头前，重置上一句 |
| 向后 seek | 保留目标前句子，清掉目标后句子；目标句 Active |
| 向前 seek | 跨过的句子 Missed 0；满分不变 |
| 提前“完成” | 未到句子 Missed 0；满分按整首 |
| 重唱同句 | 替换该句分数，不重复累加 |
| 变调 | 参考音高乘 `pitch_ratio`；句界不变 |
| 麦克风没开/没权限 | 所有句 coverage 0，总分 0，结算提示“未检测到麦克风” |
| 原唱轨缺失 | 不计分，界面提示“无原唱轨，本次不计分” |
| 歌词缺失 | 当前不计分，只保留音高图；5 秒段落 fallback 尚未实现 |
| 纯说唱/念白句 | 参考音高不足 150 ms → Invalid，不计入满分；后续可做纯节奏句 |
| 句子重叠/end 缺失 | 排序、裁剪、丢弃无效段 |
| 长间奏 | 没有歌词行，不影响满分 |
| 旧 sidecar 无新字段 | `points=0`、`max_points=0`、`scoring_version=0`，显示“未评分”，不进排行榜 |
| 旧作品无 `_vocal.wav` | 不能重算，保持“未评分” |
| 评分版本变化 | `scoring_version` 加一；版本不同的已评分作品显示版本标记，不跨版本混排原始分；未评分作品直接排除 |
| 原唱漏音被麦克风收进去 | 非目标；不做真唱识别，自用阶段接受 |

---

## 11. 测试计划

### 11.1 `kba-core::scoring` 单元测试

- `build_plan`：
  - 4 句，其中 1 句无参考音高 → 满分 300；
  - 重叠句裁剪后不重复计分；
  - `start >= end` 丢弃；
  - 所有句都无效 → `max_points = 0`。
- `estimate_octave_offset`：
  - 全体低八度 → `-12`；
  - 全体高八度 → `+12`；
  - 单个邻近音错误不被八度修正；
  - 有效帧太少 → 0。
- `window_quality`：
  - 0/60/100/150/200/300 cents 的单调性和边界；
  - 超过 300 → 0。
- 音准质量：
  - 完美 → 1.0；
  - 差 1 个半音 → ≈0.93；
  - 差 2 个半音 → ≈0.38；
  - 差 3 个半音 → 0；
  - ±50 cents 颤音 → ≥0.90；
  - 邻近八度的错音 → 0；
  - 无参考音高 → Invalid。
- 句分（假设节奏满分、覆盖率 1）：
  - 音准 1.0 → 100；
  - 音准 0.93 → ≈95；
  - 音准 0.38 → ≈57；
  - 音准 0 → 30；
  - 静音（覆盖率 0）→ 0；
  - 唱一半、音准/节奏满分 → 50。
- `Scoreboard`：
  - 3 句唱 2 句 → 总分 200/300；
  - 暂停/继续保留已唱句；
  - 回退清掉后面句子；
  - 快进把跨过句子记 0；
  - 重唱替换不重复；
  - 提前完成剩余记 0；
  - `total <= max` 恒成立；
  - `percentage_bp` 的舍入和等级映射。
- 节奏：
  - 合成 click 在 0/500/1000 ms，麦克风 0/520/980 ms → 节奏分高；
  - 麦克风 0/700/1300 ms → 节奏分低；
  - 连续同音的非首音权重 0，不因为漏唱它扣分；
  - 没有可检测起点的句子 → `rhythm = None`，句分退化为音准+覆盖率。
- 70/30 合并：
  - 音准 100、节奏 0、覆盖率 1 → 句分 ≈70；
  - 音准 0、节奏 100、覆盖率 1 → 句分 ≈30；
  - 音准 100、节奏 100、覆盖率 1 → 100；
  - 音准 100、节奏 100、覆盖率 0.5 → 50。
- 序列化：
  - 新 sidecar roundtrip；
  - 旧 sidecar 的 `score` 被忽略，读出 `points=0`、`max_points=0`、`scoring_version=0`；
  - 不写、不读 `score` 字段。
- 等级：
  - 95% → SSS，94% → SS，90% → SS，89% → S，80% → S，79% → A，70% → A，69% → B，60% → B，59% → C，50% → C，49% → D。

### 11.2 音频集成测试

- 合成 220 Hz 正弦作为参考，麦克风同频 → 句分接近 100；
- 麦克风低八度 → 仍接近 100；
- 麦克风高一个半音 → 音准质量 ≈0.93；节奏满分时句分 ≈95；
- 麦克风静音 → 覆盖率 0；
- 参考静音段 → 不计入；
- 合成 click 参考与麦克风 click 对齐/错位 → 节奏分高/低；
- 干声末尾缺样本 → 后面句子 0，总分不超满分。

### 11.3 手工冒烟

1. 正常唱整首 → 逐句加分，结算显示得分/等级。
2. 暂停 → 继续 → 已唱句仍在，当前句重算。
3. ±10 秒回退/快进 → 句子状态和总分符合规则。
4. 只唱副歌 → 总分明显低于满分，排行榜不刷。
5. 重唱某句 → 替换，不重复。
6. 无原唱轨 → 提示“本次不计分”，不进排行榜。
7. 保存/作品页/本曲榜/总榜 → 新作品显示得分/等级；旧作品显示“未评分”，不进排行榜。
8. 重混 → 分数、满分、版本保留；旧作品重混仍为未评分。
9. 关闭程序时评分中/未保存 take 的询问行为不变。

---

## 12. 分阶段

评分模型固定为**音准 70% + 节奏 30%**。实现可以拆成三步，但**第一个对外发布的版本必须包含节奏**；不要让用户看到 70/30 里节奏永远是 0 的过渡版。

### Phase 1a：音准核心 + 状态机

- `kba-core::scoring`：`ScorePlan`、`Scoreboard`、音准曲线、覆盖率、八度偏移、`ScoreSummary`。
- 音准、计划、状态机的单元测试。
- 不对外发布，只做内部验证。

### Phase 1b：节奏核心

- 原唱/麦克风 onset 检测。
- 匹配、容差窗口、权重；句节奏分。
- 按 `coverage × (0.70 pitch + 0.30 rhythm)` 合并；检测不到节奏的句子退化为音准+覆盖率。
- 合成 click 测试 + 真实歌曲验证。
- 到这里评分模型完整。

### Phase 1c：接线与发布

- 引擎接入：`SetScorePlan`、实时 `Scoreboard`、暂停/seek/重唱语义。
- 最终节奏从干声补；音高/覆盖率用实时 `Scoreboard`。
- sidecar/`RecordingView`/`ReviewLoad` 用 `points`/`max_points`/`scoring_version` 替换 `score`；旧作品显示未评分，不做兼容迁移。
- 删除 `stars_for_score`、`ScoreView`/`ProfileView.scores`/`add_score`/`save_score_for_take`；新增 `ensure_profile`。
- UI：得分/等级、歌词行 `+分`、结算得分/等级、最需练 3 句。
- 排行榜：跨歌用 `percentage_bp`，本曲用 `points`；删除 `score`/`best_score`。
- 测试 + 手工冒烟。

### Phase 2：标签与维护

- 颤音/滑音/动态标签。
- 旧作品从 `_vocal.wav` 重算。
- 可选难度权重（高音/转音密集的歌），但不改变“每句 100”的基本结构。
- 评分设置：鼓励/中间/严格曲线。

---

## 13. 开放问题

这些不影响核心结构，可以在实现前或实现中定：

1. **逐句分是否落 sidecar**：建议不落，结算页用当前会话；如果以后作品页要回看逐句分，再加 `line_scores` 数组。
2. **无原唱轨是否给参考分**：设计阶段建议给“参考分”但不进排行榜；当前实现是完全不计分。
3. **是否给用户选曲线**：先固定中间型；设置页以后再加。
4. **旧作品是否以后重算**：本次不迁移、不重算；以后可以单独做“从 `_vocal.wav` 重算”的维护动作。

---

## 14. 一句话总结

**每句 100，唱多少加多少；整首满分随有效句数变化；没唱就是 0，但满分不缩水；句分 = 覆盖率 ×（音准 70% + 节奏 30%）；界面显示得分 + 等级，满分/百分比只用于内部定级和跨歌排序；最终分 = 实时音高/覆盖率 + 干声节奏。**
