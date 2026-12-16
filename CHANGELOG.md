# 更新记录

版本号跟 `Cargo.toml` 的 `[workspace.package] version` 一致,打 tag `vX.Y.Z` 即触发
`.github/workflows/release.yml` 自动构建并挂资产;release 说明直接取本文件对应小节。

## [0.1.1] - 2026-12-16

### 新增

- **自动发布流水线**:打 tag 即由 CI 在 Windows / Linux 双平台构建、打包、挂到 release,
  发布不再依赖本地某台机器手动编译。
- Linux 便携包脚本 `scripts/package-linux-portable.sh`:自动收集除 glibc 以外的依赖库,
  配 `run.sh` 走 `LD_LIBRARY_PATH`,在没装 alsa / fontconfig 开发包的发行版上也能直接跑。
- 双平台 CI(单测 + 静态 CRT 校验 + PE 子系统校验 + WAV 扫库冒烟)。

### 变更

- **Windows 发布版改为 GUI 子系统程序**:双击不再弹黑色控制台窗口;`--cli` 仍会在
  cmd / PowerShell 里输出(运行时用 `AttachConsole` 挂到父终端)。
- 无 ffmpeg 时,依赖它造样本的 4 个用例改为跳过而不是失败(真机仍保留完整覆盖)。
- 文档补充:工具栏为什么"图标 + 文字"、窗口为什么用 GUI 子系统、CI 两平台的坑
  (`Start-Process -Wait`、`samples/` 被 gitignore 导致"扫空目录也算过")。

### 修复

- CLI 冒烟曾在空目录上"假绿":现在现造 1 秒 WAV 再扫,断言"新增 1 / 曲库共 1 首"。
- `ARCHITECTURE.md` 里 seek 的描述改为实情:ffmpeg 路径是"杀进程 + `-ss` 重新拉起",
  不是原地跳转,无 gapless。

## [0.1.0] - 2026-12-15

首个可运行版本。

- 四个 crate:`mu-core`(标签读写 / 索引 / 检索 / 播放队列 / 播放列表 / 本地 LRC)、
  `mu-playback`(播放引擎 trait + rodio 实现 + Null 降级)、`mu-lyrics`(本地 .lrc →
  标签内嵌 → LRCLib)、`mu-ui`(Slint 界面,二进制名 `mu`)。
- 15 套配色,Slint 侧只引用 `Theme.*`,派生色(前景/次要文字/描边/图标色)在 Rust 里按
  背景亮度算;主题名持久化到 `%APPDATA%\mu\theme.txt` / `~/.config/mu/theme.txt`。
- 图标取自 IconPark(Apache-2.0),深浅各一套烘死颜色(Slint `Image` 无 tint)。
- Windows 包静态链接 CRT,解压即用;Linux 提供便携包与单文件包。
- 命令行:`--cli --scan`、`--cli --lyrics`、`--cli --set-tag`、`--db`。