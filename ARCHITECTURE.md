# μ · Mu 的 Rust 重写:架构方案

对象仓库:<https://github.com/Kreogist/Mu>(C++/Qt5,GPL-2.0,最后一次提交 2019-08)
本文档描述 Rust 版的分层、关键决策、以及从原版迁移时的取舍。

---

## 1. 原版到底由什么组成

原版不是单体播放器,而是"一个内核 + 五类插件"。仓库 579 个 C/C++ 文件里,237 个是插件 SDK 头文件。

| 原版目录 | 职责 | 插件数 |
|---|---|---|
| `src/core` | 插件管理器、主窗口框架 | — |
| `src/plugin/knmusicplugin/plugin/knmusicbackend*` | 音频后端:BASS / GStreamer / mpv / QtAV | 4 |
| `.../knmusictag*` | 标签读写:ID3v1、ID3v2、APEv2、FLAC、M4A、WMA、FFmpeg | 7 |
| `.../knmusic*lyrics` | 在线歌词:网易、QQ、酷狗、虾米、TTPlayer | 5 |
| `.../knmusicplaylist*parser` | 列表格式:m3u、ttpl、wpl、xspf、iTunes XML | 5 |
| `.../knmusicstore*` | 音乐商店(网易后端,已随 API 变更失效) | 1 |
| `.../knmusiclibrary` `knmusicplaylist` `knmusicmainplayer` … | 曲库、列表、播放器、迷你播放器、详情面板等 UI 组件 | 十余个 |

结论:**真正要重写的是 UI 与交互,后端的绝大多数能力在 Rust 生态里有成熟对应物。**

---

## 2. 工作区划分

```
mu-rs/
├── crates/
│   ├── mu-core/        # 领域核心:零 UI、零音频依赖,可单测、可复用(将来做 CLI / 服务端)
│   │   ├── model.rs    #   Track 领域模型
│   │   ├── tagging.rs  #   lofty 读写标签(替代 7 个 tag 插件)
│   │   ├── library.rs  #   目录扫描 + SQLite 索引 + 增量
│   │   ├── query.rs    #   多条件检索(AND/OR)
│   │   ├── queue.rs    #   播放队列状态机(顺序/循环/单曲/随机)
│   │   ├── playlist.rs #   m3u/xspf/wpl/iTunes XML/ttpl 解析
│   │   ├── lyrics.rs   #   LRC 解析与时间轴定位
│   │   └── artwork.rs  #   封面提取(内嵌 / 目录封面)与落盘缓存
│   ├── mu-playback/    # 播放引擎抽象 + rodio 实现 + Null 降级实现
│   ├── mu-lyrics/      # 歌词 provider 链 + LRCLib 客户端 + 磁盘缓存
│   └── mu-ui/          # Slint 界面与事件装配(唯一二进制 mu)
└── samples/            # 演示曲库(ffmpeg 生成)
```

依赖方向严格单向:`mu-ui → {mu-playback, mu-lyrics} → mu-core`。`mu-core` 不依赖另外三者。

**为什么把 core 单独抽出来**:原版的标签解析、列表解析、曲库模型全部和 Qt 的对象系统耦合,导致无法脱离 GUI 测试。Rust 版让这些能力可以在无头环境(CI、服务器、将来的 Web 端)直接用 —— 这不是洁癖,`cargo test -p mu-core` 39 个用例就是这个划分的直接收益。

---

## 3. 关键决策

### 3.1 插件机制:编译期 trait 起步,不照抄 QPluginLoader

原版用 `QPluginLoader` 加载 `.so/.dll`,因为 Qt 的元对象系统自带 ABI 稳定与反射。Rust 没有稳定 ABI,直接平移等于给自己造一个不稳定的 C ABI 层。

分期方案:

| 阶段 | 机制 | 代价 |
|---|---|---|
| M1(当前) | `dyn PlaybackEngine` 等 trait + 编译期实现 + cargo feature 选择 | 加插件要重新编译,但零运行时风险 |
| M2 | wasmtime 沙箱插件,宿主提供 WIT 接口 | 一个插件 = 一个 `.wasm`,可第三方分发;需要设计 ABI 版本化 |
| M3(可选) | 子进程 + JSON-RPC | 适合重型后端(如独立进程的 mpv),崩溃隔离 |

**不建议**用 `libloading` 加载 Rust `cdylib` 做插件:编译器版本、panic 策略、std 版本任何一项不一致都会 UB。

### 3.2 音频后端:双解码路径(原生 + ffmpeg 进程)

一个 `RodioEngine` 内部有两条解码路径,共用同一个 `rodio::Sink`,上层无感:

| 路径 | 适用 | 实现 | 定位 |
|---|---|---|---|
| 原生 | mp3 / flac / ogg / opus / wav / m4a / aac / alac / aiff | rodio + symphonia,进程内解码 | `sink.try_seek` 精确跳转 |
| 外部 | ape / wma / wv / tak / dsd(dsf,dff) / mpc / dts / ac3 … | 拉起 `ffmpeg` 输出 `s16le` PCM,经有界通道喂给 rodio | 重启解码进程 + 时间基准前移 |

选择逻辑:先看后缀表,原生解码失败再回退到 ffmpeg;文件不存在时直接报错,不回退(否则会拿到"启动即退"的空管道 —— 这条是实测踩出来的)。

- 为什么不是 libmpv:骨架阶段需要**可验证**。本机 `apt` 不可用、装不上 libmpv,写一套未测过的 FFI 比不写更糟。ffmpeg 进程方案在这里能端到端跑通(单测里真跑 ffmpeg 解一首 WMA),且覆盖的格式面比 symphonia 大得多。
- 代价:外部路径无法原地 seek(要重启进程)、无 gapless、PCM 固定 44.1kHz/立体声。这三项正是 libmpv 的强项,后续按同一 `PlaybackEngine` trait 加 `MpvEngine` 即可替换,UI 零改动。
- 没有音频设备时(云主机/CI)自动降级为 `NullEngine`,用系统时钟模拟进度,保证 UI 与索引链路仍可运行、可截图验证。

### 3.3 UI:Slint

原版界面是重度自绘(Qt Widgets + 自定义 paintEvent + 动画:主窗口头部、迷你播放器、详情面板、滚动动效)。

迷你播放器拆成独立的 `.slint` 文件(`ui/mini.slint`)编译成第二个窗口,`Window.always-on-top` 由 winit 后端透传成 `_NET_WM_STATE_ABOVE`;两个窗口共享同一份 `AppState`,由主窗口的 200ms tick 在迷你窗可见时把标题、封面、进度同步过去 —— 不开独立线程,避免两个 UI 线程抢状态。

- Slint:声明式 + 原生自绘、单文件 `.slint` 描述、可编译进二进制、体积小、启动快,最贴合"自己画控件"的需求。
- Tauri 视觉自由度最高,但 Qt 级自绘动画在 Web 里要重做,且要背一个 WebView 运行时。
- egui 是即时模式,做不出这种"桌面感"和精细布局。

### 3.4 存储:SQLite(WAL)+ 增量扫描

原版曲库只在内存里,重启必须重扫。Rust 版:

- `path` 唯一键,`(mtime, size)` 变化才重读标签 → 二次启动几乎零成本。
- `PRAGMA journal_mode=WAL`,扫描走单事务批量提交,几千首秒级完成。
- 索引 `artist` / `album`,为将来下推 SQL 检索留好路。

### 3.5 检索:先用内存筛选,SQL 下推留作优化

`Query` 是条件列表 + AND/OR,与 UI 的下拉框一一对应。当前实现先 `all()` 再内存过滤 —— 万首以内无感,超过后再把条件编译成 SQL `WHERE`,不影响调用方。

### 3.6 歌词 provider 不进 core

`lyrics.rs` 只做 LRC 解析、"当前时刻该显示哪一句"以及给 UI 的滚动窗口(`Lyrics::window`)。抓取需要网络、超时、缓存、版权边界,放进 `mu-core` 会污染领域模型,因此独立成 `mu-lyrics` crate,链式 provider:

| provider | 来源 | 说明 |
|---|---|---|
| `SidecarProvider` | 同目录同名 `.lrc`(大小写都认) | 优先级最高,用户自己放的词永远优先 |
| `EmbeddedProvider` | 标签内嵌(lofty `ItemKey::Lyrics`) | mp3 的 USLT / flac 的 LYRICS 等 |
| `LrclibLyricsProvider` | [LRCLib](https://lrclib.net) 公共接口 | `/api/get` 多次尝试 → `/api/search` 打分兜底 |

LRCLib 客户端移植了自有插件 `lrclib-lyrics` 的取词策略并做了取舍:

- **缓存按 `(艺人, 标题, 专辑, 时长)` 落盘**(`~/.cache/mu/lyrics/<fnv>.json`),默认 168 小时;命中失败也缓存,网络/TLS 错误不缓存(下次播放会重试)。
- **打分而不是取第一条**:标题 45 / 艺人 25 / 专辑 8 / 时长 12 / 同步轴 10,低于 45 分宁可不显示 —— 唱错词比没歌词更糟。
- **纯文本也会铺时间轴**:`plainLyrics` 按整首时长均分,避免整段歌词全挤在 0 秒。
- **回写 `.lrc`**:在线命中且是同步歌词时写一份到音频同目录(已存在则绝不覆盖),这样别的播放器也能看到。
- **TLS 用系统根证书**(`rustls-native-certs`)而非内置 webpki 根:云环境/公司网关的中间证书只装在系统信任库里,内置根会报 `UnknownIssuer`。

### 3.7 封面与"谁负责解码图片"

`artwork.rs` 只做三件事:找图(内嵌优先 `CoverFront`,其次同目录 `cover/folder/front/album.*`)、按魔数猜扩展名、把字节写到缓存目录。**它不解析图片** —— Slint 的 `Image` 自己会解码,多引一个图像库只会让编译时间和二进制膨胀。

缓存键是 `(路径, mtime, 大小)` 的 FNV-1a,而不是文件路径本身:同一路径换了封面能自动失效,也不需要维护"清理缓存"的逻辑。UI 只拿到一个磁盘路径,`Image::load_from_path` 之后跟内存里的 `Image` 没区别。

### 3.8 线程模型补充

线程模型上,取词一律在后台线程做(可能要走网络,`/api/get` 超时 8 秒),结果经 mpsc 回到 UI 定时器;只有"曲目还对得上"的结果才被采纳。

### 3.9 配色方案:四色进,二十色出

15 套配色每套只给四个原色(主色 / 背景 / 文字 / 点缀),而界面要用到 `surface`、`border`、`text_muted`、`track`、`scrim` 等二十来个色阶。**派生只在 Rust 侧做**(`mu-ui/src/theme.rs`):Slint 里只有一个 `export global Theme` 声明这些色值,不做任何亮度判断 —— 两边各算一套的话,同一个"次要文字"在两个地方会算出不同的灰度。

派生规则很简单:先按背景亮度判定深浅(`luminance(bg) < 0.35`),深底所有层级"往白里混"提亮、浅底反过来"往黑里压"降暗;`border`/`text_muted`/`text_faint` 在浅底上压得更狠(次要文字要守住 3:1);`on_primary` 按主色亮度自动选黑字或白字(酸绿、薄荷这类高明度主色给白字会糊)。单测直接断言 15 套的正文 ≥4.5:1、主色上的文字 ≥3:1、次要文字 ≥3:1。

两个坑值得记下来:

1. **Slint 的 global 是按窗口实例存的**,不是进程单例。主窗口和迷你播放器各有一份 `Theme`,Rust 必须两个 `global::<Theme>()` 都写,否则会出现"主界面换了色、小窗还是旧配色"。
2. 早期把 `mini.slint` 单独编译(两次 `slint_build::compile`),`import { Theme } from "app.slint"` 在迷你窗那一侧会被**在编译期折叠成常量**,生成的 `mini.rs` 里连 `Theme` 字样都没有,导致小窗永远停在默认色。现在两个窗口写在同一个 `app.slint` 里、只编译一次,global 才真正共享。

持久化只存一个名字:`%APPDATA%\mu\theme.txt`(其它平台 `$XDG_CONFIG_HOME/mu` 或 `~/.config/mu`),启动时按名字查表,查不到就回落到默认的「午夜紫灰」。

### 3.10 图标:IconPark + 按主题烘两套颜色

界面里原来用字符当图标(⏮ ▶ ⏸ ⏭ ⤢ 🔊),字体一换就变成彩色 emoji 或方块,而且大小对不齐。现在统一换成 [IconPark](https://github.com/bytedance/iconpark)(Apache-2.0)的 16 个线性图标,放在 `crates/mu-ui/ui/icons/`。

关键约束:**Slint 的 `Image` 没有 tint/colorize**,图标颜色只能在 SVG 文件里定死。于是每个图标烘两个变体:

| 文件 | 颜色 | 用在哪 |
| --- | --- | --- |
| `<name>-w.svg` | `#E3E8F2` 近白 | 深色主题下的所有图标 |
| `<name>-d.svg` | `#1F2A37` 深灰 | 浅色主题下的所有图标 |

主色按钮上的图标(播放键、工具栏四个按钮)不能只看主题深浅 —— 薄荷青、酸绿这类高明度主色上必须用深色图标。所以 `theme.rs` 的 `resolve()` 在算 `on_primary` 的同时多下发一个布尔 `on_primary_dark`,Slint 侧据此挑深/浅那套;单测 `icon_choice_matches_on_primary` 断言两者严格一致(薄荷青必须为 `true`)。

Slint 侧只有一个 `export global Icons`(两套 image 数组 + 16 个下标常量)和 `component Icon`(按 `Theme.dark` / `on_primary_dark` 选 source),用起来就是 `Icon { icon-id: Icons.play; size: 14px; }`。

### 3.11 工具栏图标:图标 + 文字,不做纯图标

四个工具栏按钮(扫描 / 迷你 / 编辑 / 配色)先做成**纯图标**(40px 宽、17px 图标),实际截图发现两个问题:午夜紫灰那套主色 `#2A2438` 和工具栏底色 `#1A1B24` 几乎同色,四个图标看起来像浮在右上角、没有按钮轮廓;去掉中文标签后也失去了"这里是干什么"的线索。最终回到**图标 + 文字**(76px 宽、14px 图标),`MuButton` 里保留 `icon-only` 开关但默认 `false`,以后要试纯图标方案直接打开即可,不用改组件。

### 3.12 窗口与发布形态:GUI 子系统 + CLI 挂父终端

发布版 `mu.exe` 加 `windows_subsystem = "windows"`(仅在 `not(debug_assertions)` 时生效),双击启动不再弹黑色控制台窗口;调试版仍带控制台,日志直接可看。

副作用是进程不再自带 stdout,`--cli` 的输出会无处可去。处理办法是 `main()` 一开始就读 args、判 `--cli`,是 CLI 就 `AttachConsole(ATTACH_PARENT_PROCESS)` 挂到调用者终端,再初始化 tracing;从资源管理器双击时该调用失败,忽略返回值即可。符号用 `#[link(name = "kernel32")] extern "system"` 直接声明,不为此引入 `windows-sys` 直接依赖。

PE 头 Subsystem 字段为 2(GUI),进程窗口枚举里不再出现 `ConsoleWindowClass`;真机验收时用这两点判断改动是否真的生效,而不是只看"没弹窗"。

### 3.14 发布:打 tag 即自动出包

v0.1.0 的 Windows 包是手工编、手工传的:改一次代码要在 Windows 真机上跑十分钟 `cargo build`,再把 zip 传上去。这条路没法长期用,于是把发布也交给 CI(`.github/workflows/release.yml`,触发条件是 push `v*` tag):

- 两个平台各建各的包,命名沿用 v0.1.0(`mu-rs-windows-x86_64.zip`、`mu-rs-linux-x86_64-portable.tar.gz`、`mu-rs-linux-x86_64.zip`),老链接不会失效。
- Linux 打包逻辑抽成 `scripts/package-linux-portable.sh`,本地和 CI 共用一份:用 `ldd` 列出依赖,只拷非 glibc 的库(glibc 必须用运行机器自带的,拷过去直接崩),`run.sh` 通过 `LD_LIBRARY_PATH` 指回包内 `lib/`。构建机固定在 ubuntu-22.04,因为它的 glibc 2.35 正好是本项目的最低要求,顺带把「哪些发行版能用」这件事钉死。
- release 说明由 CHANGELOG 的对应小节拼出来(awk 取 `## [x.y.z]` 到下一个 `## [` 之间),再追加一张「下哪个」的表。好处是版本说明只有一处维护地,坏处是**忘了写 CHANGELOG 会让发布 job 直接失败**——这是故意的,宁可红也不要发一个没说明的版本。
- 发布 job 先 `gh release view` 探一下:存在就 `upload --clobber` + `edit --notes-file`,不存在就 `create`,所以重打同一个 tag 是幂等的。

### 3.15 砍掉音乐商店

原版 `knmusicstoreneteasebackend` 依赖 2018 年前的网易接口,已不可用。重写版不复活它。

### 3.16 键盘快捷键:窗口级 FocusScope,焦点是会丢的

快捷键挂在窗口根上一个**空尺寸的 `FocusScope`** 里,`Window.forward-focus` 指过去,启动即持有键盘焦点。这样不需要给每个控件绑快捷键,也不会和输入框打架:焦点进了 `MuInput`,按键自然进输入框,`Space` 就是空格而不是播放。

代价是焦点"会被输入框拿走且拿不回来",所以列表行点击、搜索框和目录框的回车都补了一句 `keys.focus()`。这是 Slint 里手写焦点管理的常见套路,值得记住的是:**别指望按钮点击后焦点自动回到根节点**。

### 3.17 播放位置:自己记时钟,不用 `Sink::get_pos()`

`position()` 原来是 `seek_base + sink.get_pos()`。`get_pos` 是 rodio 内部按样本计数算出来的,一旦发生过 seek 就和真实播放位置脱节 —— 实测 seek 到 3:49,读回来是 4:19,进度条和歌词高亮跟着一起乱。

改成三个字段:时间基准 `seek_base`、本轮 play 起点 `run_started`、累计暂停时长 `paused_elapsed`,
`position() = seek_base + paused_elapsed + run_started.elapsed()`。这套账自己维护,不依赖解码器内部状态,进度、相对跳转(`←/→`)、歌词高亮至少彼此自洽。ffmpeg 路径本来就是"重启进程 + 时间基准前移",同一套账正好通用。

### 3.18 队尾必须真的停:一个 `current_index()` 引发的无限重播

`Queue::advance()` 返回 `Option<&Track>` 说明"有没有下一首",而 UI 里写的是 `advance(); current_index()` —— 返回值被丢掉。顺序播放(`Repeat::Off`)到最后一首时游标原地不动,于是"播完 → 又载入同一首";更糟的是只改了界面状态、引擎还是 `Playing`+空 sink,下一轮 tick 继续判"播完",解码进程被反复重启。

修法两层:用 `advance().is_some()` 决定要不要往下走;队尾时调用 `engine.stop()` 把状态真的落到 `Idle`。顺带发现 `sink.empty()` 在音源刚接上时会短暂为真,tick 200ms 很容易撞上,于是加 800ms 宽限再认定"播完"。


### 3.19 Windows:曲库路径与窗口尺寸

两处只在 Windows 上才发作的问题,都是"用 Linux 的默认值去推 Windows"造成的。

**曲库路径。** `default_db_path()` 只认 `XDG_DATA_HOME` / `HOME`,这两个变量在 Windows 上通常都不存在,`unwrap_or_else(|| PathBuf::from("."))` 就把库放到了**当前工作目录**:从资源管理器双击、从终端、从快捷方式启动,拿到的可能是三个不同的空库;同一目录下再开一个实例,还会撞上 `database is locked`。现在 `cfg(windows)` 分支直接取 `theme::config_path().with_file_name("library.db")`,即 `%APPDATA%\mu\library.db`,与 `settings.ini`、`theme.txt` 同目录;其它平台仍走 XDG。

**窗口尺寸记不住。** 两层原因:

1. `app.slint` 的根元素写死 `width: 1080px; height: 700px`,根元素尺寸于是变成 `min == max == preferred`,窗口既拖不动大小,`window().set_size()` 也会被布局立刻夹回默认值;
2. `set_size()` 在窗口显示之前调用,首帧布局会再覆盖一次。

所以根元素改成 `preferred-width/height` + 下限(`0.2.0` 起为 `min-width: 1000px; min-height: 600px`),尺寸恢复挪到 `ui.show()` 之后、`ui.run()` 之前。实测 `window=1200x820` → 启动即 1200×820,关掉再开仍是 1200×820。

> 单测跑在 Linux 上验不到这两处,回归只能靠真机;`db_path_is_user_scoped()` 用 `cfg` 分支分别断言"和配置目录同层"(Windows)与"末级目录叫 `mu`"(其它平台)。

### 3.20 三栏布局:队列从"页面"变成"常驻侧栏"

`0.2.0` 按目标草图重排了主窗口,结构从「侧栏 | 曲目表 | 详情+歌词竖栏」变成:

```
侧栏(190) | 中央列:曲目表(stretch) + 正在播放卡(268) / 歌词卡(preferred 210,min 120) | 队列栏(272)
```

几处踩到的 Slint 细节值得记下来:

- **可见性不进布局**这件事要分开看:卡和队列栏是用 `visible: root.width >= 940px / 1000px` 让位的,
  而不是把 `width` 绑定到 `root.width` —— 后者会构成 `Rectangle.width -> Layout -> root -> Rectangle.width`
  的绑定环(Slint 会给 deprecation 警告,运行时可能 panic)。
- **flex 项必须有 `horizontal-stretch`**:曲目行的标题原来是包在 `VerticalLayout` 里的,换成一整行之后
  忘了给 `Text` 加 `horizontal-stretch: 1`,标题就退化成"…"(Text 只拿最小宽度)。同理中央列本身也要
  `horizontal-stretch: 1`,否则整列按首选宽度排,右边留一条谁都不认领的空白。
- **矮窗口先压歌词,别挤掉播放条**:歌词卡用 `preferred-height: 210px; min-height: 120px`,两个 `ScrollView`
  加 `min-height: 0`,中央 `VerticalLayout` 也 `min-height: 0`,这样窗口往下缩时被压缩的是可滚动区。
- 队列栏的"N 首待播"直接在 Slint 里由模型长度派生(`property <string> queue-note: "\{root.queue-rows.length} 首待播"`),
  不再让 Rust 同步第二份数字。

队列本身仍是 `mu-core` 的 `Queue`(顺序 / 列表循环 / 单曲循环 / 随机),侧栏只是它的一个视图:
`清空` 调 `queue.set_items(vec![])` 并 `engine.stop()`,`随机排序` 翻 `queue.set_shuffle()`。
`play_at()` 里补了一句"队列长度和当前页不一致就先按当前页重灌",否则清空后点曲目会出现
"歌在放、队列为空、下一首没得推"。

### 3.21 标签乱码:Latin-1 形态的回推

中文圈的老 MP3 大量存在同一类坏标签:ID3v2 文本帧的编码字节写成 `0x00`(声明 ISO-8859-1),
内容却是 GBK 字节。`lofty` 严格照声明解码,于是 `经典歌曲` 变成 `¾­µä¸èÇú`。
这不是 `lofty` 的 bug —— 文件本身就是自相矛盾的,只能在解析层做**可逆回推**。

`mu-core/src/text.rs` 的两层入口:

- `repair(&str)`:单字符串修复。先确认字符串里没有 CJK(有 CJK 就说明解码是对的,直接放过),
  再把"被当成单字节字符集解出来"的字符还原成原始字节 —— 真 Latin-1(≤U+00FF 一一对应)
  和 Windows-1252(`0x80..0x9F` 映射成 `œ € ™`,Windows 侧更常见)两种来路都认。
  然后按「严格 UTF-8 → GBK」重新解码,只认可信结果。
- `decode_bytes(&[u8])`:整文件解码,顺序是 BOM(UTF-8 / UTF-16LE / UTF-16BE)→ 严格 UTF-8
  → GBK → 有损 UTF-8。`.lrc` 和播放列表都走它。

两个防误伤的口径很关键,都是被单测逼出来的:

- **GBK 分支要求解出至少两个汉字**。单字节的西文重音恰好能拼成合法 GBK 双字节
  (`Björk` 的 `ö`+`r` → `鰎`),不设这个门槛就会把正常西文歌名改坏。
- **UTF-8 分支要求结果含 CJK**。否则 `Ã©tude` 这类本来就是"UTF-8 被当 Latin-1 读"的二手文本
  会被反复"修"成大杂烩。

旧库怎么修:增量扫描只比 `mtime + size_bytes`,标签变了但文件时间没变的条目永远碰不到。
所以 `Library::open()` 里按 `PRAGMA user_version` 跑一次性 `migrate_repair_text`,
把 `title / artist / album / album_artist / genre` 五列过一遍 `repair` 再写回;
修复本身幂等,认不出来就原样保留,重复打开不会累积改动。

验证:`cargo test -p mu-core` 里 `text::*` 五组用例 + `library::open_repairs_mojibake_already_in_db`
(伪造一条 0.2.1 时代的坏记录,打开后应变成「0001经典歌曲 - 微山湖」)。
端到端则用一段把 GBK 字节写进 `TIT2`、编码字节填 `0x00` 的 MP3 过 `--cli --scan`,
输出必须是正常中文。

---

## 4. 线程与事件模型

```
┌─────────────── Slint 事件循环(主线程) ───────────────┐
│  AppState { lib, all, view, queue, engine, scan_rx }  │
│  每 200ms:tick 定时器                                  │
│    1) 从 mpsc 收扫描结果 → 重载列表                    │
│    2) engine.position() → 刷新进度条                   │
│    3) engine.is_finished() → queue.advance() → 载下一首 │
└───────────────────────────────────────────────────────┘
             ▲ mpsc              │ spawn
             │                   ▼
┌────────────── 扫描线程 ──────────────┐
│  自己的 Library 连接(rusqlite 连接   │
│  是 Send 但不 Send+Sync,按线程隔离)   │
└──────────────────────────────────────┘
```

关键点:`AppState` 含非 Send 的播放引擎,所以**不跨线程传递**;扫描线程只回传 `Result<ScanReport, String>`。这比 `Arc<Mutex<_>>` 更简单,也避免了在事件循环里做文件 IO。

---

## 5. 数据模型

```sql
CREATE TABLE tracks (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,      -- 增量扫描的唯一键
    title, artist, album, album_artist, genre TEXT NOT NULL,
    year, track_no, disc_no INTEGER,
    duration_ms INTEGER NOT NULL,
    bitrate_kbps, sample_rate, channels INTEGER,
    format TEXT NOT NULL,           -- 容器名,如 MP3 / FLAC
    size_bytes INTEGER NOT NULL,
    mtime INTEGER NOT NULL
);
```

`Track` 把原版拆开的"标签对象 + 文件属性对象"合并成一个结构,UI 与检索层只面对它。

---

## 6. 分期计划

| 阶段 | 交付 | 状态 |
|---|---|---|
| M0 | 工程骨架、领域模型、索引(含扫描进度回调)、检索、队列、LRC、列表解析(含 iTunes XML / ttpl) | ✅ 完成,39 个单测 |
| M1 | Slint 主界面:曲目表、搜索、播放条、进度、音量 | ✅ 本次完成 |
| M2 | ~~ffmpeg 外部解码~~ ✅;~~扫描进度~~ ✅(状态栏实时条数 + 文件名);libmpv 后端(gapless/EQ/无损 seek);扫描失败列表 UI | 部分完成 |
| M3 | ~~歌词面板 + `mu-lyrics` provider(本地/内嵌/LRCLib)~~ ✅;~~专辑封面 + 详情面板~~ ✅;~~标签写入(编辑面板 + CLI)~~ ✅;~~迷你播放器(置顶小窗)~~ ✅;~~播放列表页(导入/导出/m3u8)~~ ✅ | ✅ 完成 |
| M4 | 插件 ABI:wasmtime + WIT;第三方后端/标签插件 | 待做 |
| M5 | 打包:Windows/msi、macOS/dmg、Linux/AppImage;i18n | 待做 |

---

## 7. 与原版的能力缺口(明确列出,避免误解)

- 格式覆盖:原生路径覆盖 mp3/flac/ogg/opus/wav/m4a/aac/alac/aiff;**ape、wma、wv、tak、dsd、mpc、dts、ac3 走 ffmpeg 进程**,已实测可播(**ffmpeg 路径**的 seek 是「杀进程 + `-ss` 重新拉起」,精度受关键帧影响,不是原地跳转,也无 gapless;**原生路径**(mp3/flac/ogg/m4a…)是可精确跳转的,只要 `Deck` 把 `try_seek` 转给解码器)。系统里没有 ffmpeg 时这些格式会明确报错,而不是静默失败。
- 标签写入:支持 ID3v2 / Vorbis Comments / MP4 ilst / APEv2,策略是「读整块标签 → 改字段 → 整体写回」,原有封面、歌词、自定义帧保留;写入后回读并同步数据库。ID3v1 不单独写(只在缺失标签区时新建主标签),没有标签区的容器(Mp4/Asf 等)按 lofty 默认行为建标签。
- 无标签容器的入库:lofty 读不出(WMA/ASF 等)时用 ffprobe 兜底拿时长/码率,文件名当标题 —— 不让"标签不支持"变成"整首歌消失"。
- 列表格式:m3u/m3u8、xspf、wpl、iTunes XML(`file://` → 路径、`%XX` 解码)、ttpl(`<Song><FileName>`)都能解析;写入只做了 m3u8 导出(导出即写 `#EXTINF` + 绝对路径)。
- 播放列表与曲库的关系:导入时按路径查库命中就用库里那条,没命中但文件存在就现场读标签并**不入库**(只活在该列表里),文件不存在则留占位行。
- 音乐商店:不实现。
- 多语言:i18n 未接入。
- 许可证:GPL-2.0-or-later,与原版一致,分发时必须保持开源。

---

## 8. 构建与验证

```bash
cargo build --workspace          # 构建
cargo test -p mu-core            # 47 个领域单测(含编码回推 6 组)
cargo test -p mu-lyrics          # 11 个取词/缓存单测
cargo test -p mu-playback        # 7 个解码/引擎单测(含 2 个 seek 回归)
cargo test -p mu-ui              # 13 个配色 + 设置 + 库路径单测
cargo test                       # 合计 78 个
cargo run -p mu-ui -- --cli --scan ./samples --db /tmp/mu.db   # 无头验证索引链路
cargo run -p mu-ui               # 图形界面
```

无显示环境(云主机)可用 `xvfb-run -a ./target/debug/mu` 启动并截图。

CI(`.github/workflows/ci.yml`)跑两件事:

- **Linux**:装 alsa/fontconfig/freetype/xkbcommon 等构建依赖 + ffmpeg,跑 `cargo test --workspace`。缺 ffmpeg 时,那几个「用真文件造样本」的用例会打印「跳过」直接返回,不会把整条流水线弄红。
- **Windows**:`cargo build --release` 之后先读 PE 头断言「没有 vcruntime/msvcp 引用 + Subsystem=2(GUI)」,再造一个 1 秒 WAV 跑 `--cli --scan`,断言输出里有「新增 1 / 曲库共 1 首」。最后上传 `mu.exe` 作为 artifact。

Windows 那步必须用 `Start-Process -Wait -PassThru`:GUI 子系统程序在 PowerShell 里用 `& exe` 调用是**不等**的,`$LASTEXITCODE` 拿到的是上一条命令的返回值——第一版 CI 就是这么误判成功的。

发布走 `.github/workflows/release.yml`(见 §3.14),和日常 CI 分开:日常 CI 每次 push 都跑单测,发布流水线只在打 tag 时跑,免得每次提交都产出三个几十 MB 的包。发布流水线里也带了一次 Linux 便携包冒烟——用 `env -i` 清空环境跑 `run.sh --scan`,验证「包内库够不够用」,这是 `ldd` 拷库那套最容易被忽略的失败点。
v0.1.1 是这条流水线第一次真正跑出来的版本:tag `v0.1.1` 推上去 7 分 48 秒后,release 上多了三个资产
(`mu-rs-windows-x86_64.zip` 11,212,087 B / `mu-rs-linux-x86_64-portable.tar.gz` 15,308,055 B /
`mu-rs-linux-x86_64.zip` 13,877,394 B),说明只有一处维护地(CHANGELOG)这件事是成立的。
拿到 CI 产物后又复核了一遍:`mu.exe` 23,814,144 B、PE 头 Subsystem=2、二进制里搜不到 `vcruntime140.dll`;
Linux 便携包 `env -i ./run.sh --cli --scan` 正常扫库,Xvfb 下界面照常起得来——冷缓存下 Windows 那一步是主耗时项,
之后有缓存会快一截。
