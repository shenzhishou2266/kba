# 第三方组件与许可

K吧（`kba`）以 **GPL-3.0-or-later** 发布，完整文本见 [LICENSE](LICENSE)。
以下组件随程序一起使用或分发，分别遵循其自身许可。各项目的版权归其各自作者所有。

## Nightingale `app-core`

- 路径：`vendor/app-core`
- 上游：<https://github.com/rzru/nightingale.git>
- 版本 / 提交：`app-core 1.4.1`，基于 `ab2d1b0`，并包含 kba 的本地补丁
- 许可：**GPL-3.0-or-later**
- 说明：来源、应用过的补丁和更新方式见 [vendor/app-core/VENDOR.md](vendor/app-core/VENDOR.md)

`app-core` 是 K吧 整体采用 GPL-3.0-or-later 的原因：它被链接进本程序，因此本程序整体按
GPL 分发。

## Rust 依赖

下表列出主要直接依赖，以及通过 `app-core` 引入的关键传递依赖。精确版本以
[Cargo.lock](Cargo.lock) 为准。

| 组件 | 版本 | 许可 | 来源 |
|---|---|---|---|
| gpui | 0.2.2 | Apache-2.0 | 直接 |
| cpal | 0.18.2 | Apache-2.0 | 直接 |
| symphonia | 0.5.5 | MPL-2.0 | 直接 |
| flacenc | 0.5.1 | Apache-2.0 | 直接 |
| rfd | 0.16.1 | MIT | 直接 |
| image | 0.25.10 | MIT OR Apache-2.0 | 直接 |
| serde / serde_json | 1.0.x | MIT OR Apache-2.0 | 直接 |
| unicode-segmentation | 1.12.0 | MIT OR Apache-2.0 | 直接 |
| embed-resource | 3.0.7 | MIT | 构建依赖 |
| taffy | 0.9.0 | MIT | GPUI 传递 |
| diesel | 2.2.12 | MIT OR Apache-2.0 | app-core 传递 |
| lofty | 0.23.3 | MIT OR Apache-2.0 | app-core 传递 |
| ureq | 3.3.0 | MIT OR Apache-2.0 | app-core 传递 |
| zip | 4.6.1 | MIT | app-core 传递 |
| chardetng | 1.0.0 | Apache-2.0 OR MIT | app-core 传递 |
| encoding_rs | 0.8.35 | (Apache-2.0 OR MIT) AND BSD-3-Clause | app-core 传递 |

完整的传递依赖和精确版本见 [Cargo.lock](Cargo.lock)。这些 crate 的许可证文本随各自的
crate 源码一起分发，可从 crates.io 或 `cargo vendor` 获取。

## 本地 Python 分析器

首次运行安装的 Python 环境和分析器包含 PyTorch、WhisperX、audio-separator 等组件，
它们各自遵循自己的开源许可。模型文件也有独立的许可条款，分发前需要分别确认。
这些内容不属于本仓库，也不默认包含在精简绿色包中。

## 分发提示

对外分发 `kba.exe` 或绿色包时，请同时提供：

1. 本项目的完整对应源代码（<https://github.com/shenzhishou2266/kba>），或有效的源代码
   获取方式（GPL-3.0 第 6 条）；
2. GPL-3.0 文本（[LICENSE](LICENSE)）；
3. 本文件和 `vendor/app-core/VENDOR.md` 中的版权与来源说明；
4. 如果包内包含 Python 分析器或模型，再附上对应组件的许可信息。
