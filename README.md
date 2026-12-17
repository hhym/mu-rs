# μ · Mu (Rust 重写)

[![CI](https://github.com/hhym/mu-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/hhym/mu-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/hhym/mu-rs)](https://github.com/hhym/mu-rs/releases/latest)

[Kreogist Mu](https://github.com/Kreogist/Mu) 的 Rust 重写:一个跨平台音乐库管理器。
原版是 C++/Qt5 + 五类动态插件;本版把领域能力沉到 `mu-core`,UI 用 Slint 重画。

![主界面 · 午夜紫灰深色主题](docs/screenshots/main-dark.png)

15 套配色都从四个色（主色/背景/文字/点缀）派生出二十来个语义色,深浅两套界面的对比度由 Rust 侧统一算,不在 Slint 里各算一遍。

![主界面 · 薄荷青浅色主题](docs/screenshots/main-mint.png)

Windows 上是同一套布局与图标（深色主题，125% 缩放下 1096×739）：

![Windows 主界面](docs/screenshots/win-dark.png)

> 非官方重写,与 Kreogist Dev Team 无关;原项目版权仍归原作者,本仓库按 GPL-2.0-or-later 分发。

```
mu-rs/
├── crates/mu-core       领域核心:标签读写、索引、检索、队列、播放列表、LRC(39 个单测)
├── crates/mu-playback   播放引擎 trait + rodio 实现 + Null 降级
├── crates/mu-lyrics     歌词 provider 链:本地 .lrc / 标签内嵌 / LRCLib(带缓存)
├── crates/mu-ui         Slint 桌面界面(二进制名 mu)
├── samples/             ffmpeg 生成的演示曲库
└── ARCHITECTURE.md      架构方案与迁移取舍
```

## 快速开始

```bash
# 1) 生成演示曲库
bash scripts/make_samples.sh

# 2) 无头验证索引链路(服务器 / CI 可用)
cargo run -p mu-ui -- --cli --scan ./samples --db /tmp/mu.db

# 3) 打开界面
cargo run -p mu-ui
#    界面里填音乐目录 → 点"扫描" → 双击曲目播放

# 4) 只跑领域单测
cargo test -p mu-core

# 5) 单独验证取词链路(不起窗口,含网络源)
cargo run -p mu-ui -- --cli --lyrics "Coldplay" "Yellow" 267

# 6) 不开窗口直接改标签(key=value,支持 title/artist/album/genre/year/track/disc)
cargo run -p mu-ui -- --cli --db /tmp/mu.db --set-tag "samples/夜航星/01 夜航星.mp3" title="夜航星" year=2021
```

命令行参数:

| 参数 | 说明 |
|---|---|
| `--db <path>` | 曲库数据库路径,默认 `$XDG_DATA_HOME/mu/library.db` |
| `--scan <dir>` | 启动时/CLI 模式下扫描该目录 |
| `--cli` | 无头模式,只扫描并打印曲库,不启动界面 |
| `--lyrics <艺人> <标题> [秒]` | 配合 `--cli`,直接跑一遍取词并打印前几行 |
| `--set-tag <文件> key=value …` | 配合 `--cli`,写入标签并同步数据库 |

环境变量:

| 变量 | 说明 |
|---|---|
| `MU_AUDIO=null` | 强制空音频引擎(按真实时钟模拟),无音频设备的 CI/云主机可用 |
| `MU_LYRICS_OFFLINE=1` | 只用本地 `.lrc` 与标签内嵌,不联网 |
| `MU_LYRICS_CACHE_HOURS` | LRCLib 结果缓存时长,默认 168 |
| `MU_ARTWORK_CACHE` | 封面缓存目录,默认 `~/.cache/mu/artwork` |
| `MU_FFMPEG` | 指定 ffmpeg 路径(文件或目录) |

配置文件都在 `%APPDATA%\mu\`(其它平台 `$XDG_CONFIG_HOME/mu` 或 `~/.config/mu`):

| 文件 | 内容 |
| --- | --- |
| `theme.txt` | 只存配色名,如 `柔光`(默认) / `晨雾蓝` / `午夜紫灰` |
| `settings.ini` | `volume=` / `scan_path=` / `window=宽x高`,删掉某一行就回到默认值 |
| `library.db` | 曲库(SQLite)。Windows 上就放在这个目录里;其它平台按 XDG 放在 `~/.local/share/mu/library.db` |

> 想换曲库位置:命令行加 `--db <路径>`。0.1.2 及更早的 Windows 版会把 `library.db` 建在**启动时的工作目录**下(`mu\library.db`),升级后想带走旧曲库,把它挪到 `%APPDATA%\mu\` 即可。

## 下载

到 [Releases](https://github.com/hhym/mu-rs/releases/latest) 取现成包,不用自己编:

| 文件 | 平台 | 说明 |
| --- | --- | --- |
| `mu-rs-windows-x86_64.zip` | Windows 10/11 x64 | 解压跑 `mu.exe`,静态 CRT,不装 VC++ 运行库,无控制台窗口 |
| `mu-rs-linux-x86_64-portable.tar.gz` | Linux | 解压 `./run.sh`,自带 10 个非 glibc 依赖库(alsa/fontconfig/freetype/…) |
| `mu-rs-linux-x86_64.zip` | Linux | 单文件版,需系统已装上述库 |

Linux 包在 Ubuntu 22.04 上构建(glibc 2.35),覆盖 22.04 及更新的发行版。

## 构建

```sh
cargo build --release -p mu-ui          # 产物 target/release/mu(.exe)
cargo test  --release --workspace       # 62 项单测
```

Windows 侧 `.cargo/config.toml` 里开了 `+crt-static`,产物不依赖 VC++ 运行库,可单文件分发;
这一改会让依赖全量重编一次(本机约 54 分钟),之后增量正常。Linux 不需要额外配置。

Windows 的 release 构建带 `windows_subsystem = "windows"`,启动时不弹黑色控制台窗口;
调试构建仍保留控制台方便看日志。此时 `--cli` 会在启动后 `AttachConsole` 挂到调用者
终端(cmd / PowerShell 里照样能看到扫描结果),双击启动则安安静静只出界面。

自己发包不用碰这两台机器:改 `Cargo.toml` 的版本号、在 `CHANGELOG.md` 补一节、打 tag 推上去,
`.github/workflows/release.yml` 会在 Windows 和 Linux 上各建一次、打包并挂到 release。
Linux 便携包用 `scripts/package-linux-portable.sh` 现打,本地想复现同款包:

```sh
cargo build --release -p mu-ui
./scripts/package-linux-portable.sh target/release/mu dist/linux-portable
```

## 快捷键

| 按键 | 作用 |
| --- | --- |
| `空格` | 播放 / 暂停 |
| `←` `→` | 退 / 进 5 秒 |
| `↑` `↓` | 音量 ±5% |
| `Enter` | 搜索框、目录框里回车即执行 |

焦点在搜索框里时,按键照旧输给输入框;点一下列表任意位置就回到快捷键。

## 当前能力

- 目录递归扫描 + SQLite 索引,按 `(mtime, size)` 增量更新
- 标签读取:ID3v1/v2、APEv2、FLAC、MP4/M4A、WAV、OGG 等(经 lofty);标签读不出时用 ffprobe 兜底入库
- 解码双路径:原生 symphonia(mp3/flac/ogg/opus/wav/m4a/aac/alac)+ ffmpeg 进程(ape/wma/wv/tak/dsd/mpc/dts/ac3),自动切换
- 曲库排序(艺人 → 专辑 → 碟号 → 音轨号)、快速搜索、多条件 AND/OR 检索
- 播放:载入/暂停/继续/跳转/音量/播完自动下一首;队列支持顺序、列表循环、单曲循环、随机
- 外部解码器自动发现:`MU_FFMPEG` 环境变量 > PATH > `C:\ffmpeg\bin`
- 三栏布局(0.2.0 起):左侧栏切页(曲库 / 正在播放 / 播放队列 / 播放列表),中间上半是曲目表(`# / 标题 / 艺术家 / 专辑 / 时长`)加右侧「正在播放」大封面卡,中间下半是横跨的歌词卡(右上「编辑歌词」),右侧是常驻播放队列栏(`N 首待播` / `清空` / `随机排序`,点行即播);切页时表格与队列一起换,点第 N 行播的就是第 N 首
- 播放列表:填文件路径 → 导入 m3u/m3u8、xspf、wpl、iTunes `Library.xml`、ttpl;库里没有但文件还在的现读标签补进来,文件已不在的留占位行并在标题里标出「N 首文件找不到」;「导出 m3u8」把当前列表写回文件(会覆盖同名文件)
- 扫描进度:状态栏实时显示「扫描中 123 首:xxx.mp3」,不再是一句无反馈的"正在扫描" 
- 专辑封面:内嵌图(优先 `CoverFront`)+ 同目录 `cover/folder/front.*`;播放条缩略图与右侧详情面板同步显示,封面落盘缓存按 `(路径, mtime, 大小)` 失效
- 歌词:provider 链「同目录 `.lrc` → 标签内嵌 → LRCLib 在线」,界面上按播放进度高亮当前行并自动滚动;在线命中后回写 `.lrc`(不覆盖已有文件),纯文本歌词按整首时长自动铺时间轴
- 标签写入:界面右上「编辑」按钮打开编辑面板(标题/艺人/专辑/年份/音轨号/流派),写入后立刻回读并刷新曲库与正在播放条;CLI 侧 `--set-tag` 同一套逻辑。支持 ID3v2 / Vorbis Comments / MP4 ilst / APEv2,写回时保留封面、歌词与其它自定义帧
- 迷你播放器:右上「迷你」弹出置顶小窗(封面 + 标题 + 播控 + 进度),与主窗口共享播放状态,右下角还原图标收起回主窗口
- 配色方案:右上「配色」打开 15 套配色面板(浅色 / 办公 / 深色 / 朋克 / 简约各 3 套,一行一套宽卡片),点一下立即生效并写入配置文件,下次启动沿用;只维护四色(主色 / 背景 / 文字 / 点缀),二十来个色阶由 Rust 按底色明暗派生,Slint 侧只引用 `Theme.*`
- 图标:界面不再用 ⏮ ▶ ⏸ ⏭ ⤢ 🔊 这类字符当图标,统一换成 [IconPark](https://github.com/bytedance/iconpark) 线性图标(播放控制、迷你窗、工具栏、侧栏、搜索框);每个图标烘「近白 / 深灰」两套 SVG 跟着主题切换,主色按钮上的图标再按主色对比度自动挑深色或浅色
- LRC 解析与时间轴定位(含 `[offset:]`、一行多时间戳)

## 已知缺口

见 [ARCHITECTURE.md](ARCHITECTURE.md) §7:外部解码路径不能原地 seek、无 gapless(需 libmpv)、
标签写入不支持 ID3v1、音乐商店不实现、i18n 未接入;
在线歌词只有 LRCLib 一个源(原版的网易云/QQ/酷狗/虾米接口早已失效)。

## 许可证

GPL-2.0-or-later,与原版一致,全文见 [LICENSE](LICENSE)。原项目版权归 Kreogist Dev Team。

界面图标取自 [IconPark](https://github.com/bytedance/iconpark)(Apache-2.0),只保留了 16 个并按主题重新上色。