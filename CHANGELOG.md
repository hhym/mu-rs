# 更新记录

版本号跟 `Cargo.toml` 的 `[workspace.package] version` 一致,打 tag `vX.Y.Z` 即触发
`.github/workflows/release.yml` 自动构建并挂资产;release 说明直接取本文件对应小节。

## [0.1.3] - 2026-12-16

Windows 真机验收翻出来的两个"只在 Windows 上不对"的问题。

### 修复

- **曲库跟着当前工作目录跑**(Windows):`default_db_path()` 只认 `XDG_DATA_HOME` / `HOME`,
  Windows 上这两个变量通常都没有,于是回落到 `"./"` —— 从哪个目录启动,`mu\library.db` 就建在哪个目录,
  换个目录启动看到的是空曲库;两个实例还容易锁在同一个库上(`database is locked`)。
  现在 Windows 落在 `%APPDATA%\mu\library.db`,和 `settings.ini`、`theme.txt` 同目录。
- **窗口尺寸记不住**(重启后总是回到 1080×700):两个原因叠在一起。一是根元素写死了
  `width: 1080px; height: 700px`,根元素尺寸变成 min==max,`set_size()` 立刻被夹回去;
  二是 `set_size()` 在窗口显示前调用,首帧布局会再覆盖一次。现在根元素只给
  `preferred-width/height` 加下限(760×480),尺寸恢复挪到窗口显示之后执行。
  实测把 `window=1200x820` 写进 `settings.ini`,启动后窗口就是 1200×820,关掉再开仍是 1200×820。

## [0.1.2] - 2026-12-16

这一版基本是"把一直坏着、但没人碰到的地方挖出来修掉"。

### 新增

- **键盘快捷键**:空格 播放/暂停,`←` `→` 退/进 5 秒,`↑` `↓` 音量 ±5%。挂在窗口级
  `FocusScope` 上,焦点进搜索框时按键照旧输给输入框。
- **设置持久化**(`settings.ini`,与 `theme.txt` 同目录):音量、上次扫描目录、窗口尺寸。
  重启后音量不回 0.8、目录不用重填、窗口还是上次的大小。音量拖动不会每帧写盘,攒到 200ms 的 tick 里落盘。

### 修复

- **进度条拖动 / `←` `→` 在 mp3、flac 上完全无效**:`Deck`(音源包装)没实现 `try_seek`,
  rodio 直接报 "Seeking is not supported by source",只有 ffmpeg 路径靠"杀进程 + `-ss` 重启"绕过去了。
  现在 `Deck` 把 seek 转发给原生解码器,并加了两个回归测试(`native_deck_forwards_seek` / `piped_deck_refuses_seek`)。
- **跳转后时间显示乱跳**:原来 `position()` 用 `Sink::get_pos()`,rodio 内部按样本计数,
  跳转之后和真实位置对不上(实测 seek 到 3:49 却读回 4:19)。改成"seek 点 + 单调时钟",
  进度、相对跳转、歌词高亮都用同一份时间;实测 0:01 → `→` 0:06 → `←` 0:01,拖动到 50% 落在 2:11/4:20。
- **顺序播放到队尾会无限重播最后一首**:`advance()` 的返回值被丢掉、只读 `current_index()`,
  队尾时游标不动 → 又播一遍;重载后引擎仍是 Playing,下一轮 tick 再判"播完",如此循环。
  现在队尾会真正 `stop()` 引擎并清空进度。
- **"播完"误判**:`sink.empty()` 在音源刚接上时会短暂为真(tick 200ms 很容易撞上),
  给 800ms 宽限再认定播完。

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