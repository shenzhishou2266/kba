K吧 绿色版（Windows x64）
========================

1. 双击 kba.exe 启动。
2. 首次启动会检查分析器。未就绪时按界面提示安装；安装需要联网，依赖和模型约数 GB。
   如果本机已经有分析器，可以把已有的 data\vendor 和 data\models 复制到本目录的 data\ 下，
   然后修正 data\vendor\venv\pyvenv.cfg 里的 home 路径。
3. 曲库索引、分析缓存、录音和设置都保存在本目录的 data\ 中。
4. 整个文件夹可以移动。如果 data\ 里带有分析器，移动后必须重新修正
   data\vendor\venv\pyvenv.cfg 的 home，否则分析器无法启动。
5. 本程序按 GPL-3.0-or-later 发布，完整许可见 LICENSE。
   第三方组件和来源见 THIRD_PARTY_NOTICES.md。

更多说明见 README.md、docs\README.md、docs\SETUP.md 和 docs\USAGE.md。
