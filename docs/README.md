# K吧 文档

这份索引面向使用者和贡献者，说明每一份文档负责什么。文档描述的是**当前版本**的行为；
代码改动后请同步更新对应文档。

| 文档 | 内容 |
|---|---|
| [USAGE.md](USAGE.md) | 曲库、演唱、评分、作品、排行榜和设置的界面行为 |
| [SETUP.md](SETUP.md) | 环境要求、从源码运行、数据目录、分析器安装与绿色版打包 |
| [ARCHITECTURE.md](ARCHITECTURE.md) | 模块边界、所有权规则、音频管线、测试与冒烟清单 |
| [SCORING.md](SCORING.md) | 逐句评分公式、有效句、音准 / 节奏、状态机和 sidecar 字段 |
| [PROJECT-FILES.md](PROJECT-FILES.md) | 仓库中已提交的目录和文件说明 |
| [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) | 第三方组件、来源和许可 |
| [VENDOR.md](../vendor/app-core/VENDOR.md) | vendored `app-core` 的来源、补丁和更新方式 |

## 文档约定

- 面向用户的说明用中文，代码标识符、路径和命令保留原文。
- 规则以 `kba-core` 中的常量和测试为准；界面文案以 `kba-app` 为准。
- 不记录已经完成的迁移过程；需要保留的背景放进“已知限制”或“路线图”。
- 新增模块时，同时更新 [ARCHITECTURE.md](ARCHITECTURE.md) 的模块表和
  [PROJECT-FILES.md](PROJECT-FILES.md) 的目录说明。

## 界面截图

README 的界面截图放在仓库根目录的 `screenshot/`，当前包含曲库、演唱、回放与结算、作品
四个页面。新增或替换截图后，同步更新根目录 `README.md` 的“界面”一节。
