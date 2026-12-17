//! μ · Mu 桌面端入口。
//!
//! 线程模型:UI 在 Slint 事件循环里跑;目录扫描放到独立线程,结果通过 mpsc
//! 回传给事件循环里的定时器(避免把非 Send 的播放状态跨线程移动)。

// 发布版是 GUI 程序,不弹控制台窗口;CLI 模式在运行时挂到父控制台,输出照旧可见。
// 调试版保留控制台,方便看日志。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use mu_core::lyrics::{LyricWindow, Lyrics};
use mu_core::tagging::{parse_edit, write_tags, TagEdit};
use mu_core::{Library, Query, Queue, ScanReport, Track};
use mu_lyrics::{LyricHit, LyricsService};
use mu_playback::{create_engine, DecoderKind, PlaybackEngine, PlaybackState};
use slint::{ModelRc, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

// 主界面与迷你窗都在同一个 app.slint 里,一次编译、一次 include。
// (分成两个编译单元的话,Theme 这个 global 会有两份实例,迷你窗拿不到新配色。)
mod app_ui {
    include!(concat!(env!("OUT_DIR"), "/app.rs"));
}
pub use app_ui::*;

/// 配色方案表与派生色计算。
mod theme;
/// 音量 / 上次扫描目录 / 窗口尺寸的持久化。
mod settings;

type SharedState = Rc<RefCell<AppState>>;
type SharedModel = Rc<VecModel<TrackRow>>;

struct AppState {
    lib: Library,
    /// 曲库全量(已排序)。
    all: Vec<Track>,
    /// 当前筛选/搜索后的可见列表,也是队列的下标基准。
    view: Vec<Track>,
    queue: Queue,
    engine: Box<dyn PlaybackEngine>,
    volume: f32,
    filter: String,
    /// 正在后台扫描时持有的接收端。
    scan_rx: Option<Receiver<ScanMsg>>,
    /// 歌词 provider 链(内部已含缓存目录)。
    lyric_service: Arc<LyricsService>,
    /// 当前曲目的歌词;`None` 表示还没取到或确实没有。
    lyrics: Option<Lyrics>,
    lyric_source: String,
    /// 后台取词线程的接收端,带上它属于哪首曲目。
    lyric_rx: Option<(PathBuf, Receiver<(Option<LyricHit>, Option<PathBuf>)>)>,
    /// (取词版本, 当前高亮行) — 只有变化时才重画歌词窗口。
    lyric_mark: Option<(u64, Option<usize>)>,
    lyric_version: u64,
    /// 封面落盘缓存目录;后台线程把封面写成文件,UI 线程只需要路径。
    cover_dir: PathBuf,
    /// 已加载的封面,主窗口与迷你窗口共用同一份。
    cover: Option<slint::Image>,
    /// 当前页:曲库 / 队列 / 播放列表。
    page: String,
    /// 播放列表页的数据源;导入后按路径换出曲库里已有的完整曲目。
    playlist: Vec<Track>,
    playlist_name: String,
    playlist_missing: usize,
    playlist_source: String,
    /// 设置里有待落盘的改动(音量拖动时每帧都写文件没必要,攒到 tick 里写)。
    settings_dirty: bool,
    /// 内存里的那份设置,落盘时整份覆盖。
    settings: settings::Settings,
    /// 右栏播放队列的数据源(与 view 一一对应,只是字段更少)。
    queue_model: Rc<VecModel<QueueRow>>,
}

impl AppState {
    fn apply_filter(&mut self) {
        self.view = if self.filter.trim().is_empty() {
            self.all.clone()
        } else {
            Query::quick(&self.filter).filter(self.all.iter())
        };
    }

    fn current_track(&self) -> Option<&Track> {
        self.queue.current_index().and_then(|i| self.view.get(i))
    }

    /// 按当前页重建可见列表。`view` 既是表格数据源,也是队列下标基准,
    /// 所以切页时必须把队列一起换掉,否则点第 3 行播的是别的歌。
    fn rebuild_view(&mut self) {
        // set_items 会把游标清空,切页时正在播的那首要按路径重新钉回去,
        // 否则切到"队列"页再回来,播放条上的曲子就对不上了。
        let current_path = self.current_track().map(|t| t.path.clone());
        self.view = match self.page.as_str() {
            "播放列表" => self.playlist.clone(),
            "队列" | "正在播放" => self.queue.items().to_vec(),
            _ => {
                if self.filter.trim().is_empty() {
                    self.all.clone()
                } else {
                    Query::quick(&self.filter).filter(self.all.iter())
                }
            }
        };
        let view = self.view.clone();
        self.queue.set_items(view);
        if let Some(path) = current_path {
            if let Some(i) = self.view.iter().position(|t| t.path == path) {
                self.queue.set_current(i);
            }
        }
    }

    /// 播放列表页顶部的说明文字。
    fn playlist_note(&self) -> String {
        match self.page.as_str() {
            "播放列表" => {
                if self.playlist.is_empty() {
                    String::new()
                } else {
                    let mut note = format!("{} · {} 首", self.playlist_name, self.playlist.len());
                    if self.playlist_missing > 0 {
                        note.push_str(&format!("({} 首文件找不到)", self.playlist_missing));
                    }
                    note
                }
            }
            "队列" => format!("播放队列 · {} 首", self.queue.len()),
            "正在播放" => match self.current_track() {
                Some(t) => format!("正在播放:{} · 队列 {} 首", t.title, self.queue.len()),
                None => "还没有在播的曲目".to_string(),
            },
            _ => String::new(),
        }
    }
}

/// 扫描线程回传的消息:进度与最终结果分开发,进度才能边扫边画。
enum ScanMsg {
    Progress(usize, String),
    Done(Result<ScanReport, String>),
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_cli = args.iter().any(|a| a == "--cli");

    // 发布版没有自带控制台:被 cmd / PowerShell 用 --cli 调用时挂到父控制台,
    // 否则打印的内容会无处可去。双击启动(无父控制台)时 AttachConsole 失败并返回,
    // 不影响后面的 GUI 流程。
    if is_cli {
        attach_parent_console();
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,slint=warn".into()),
        )
        .init();

    let db_path = arg_value(&args, "--db")
        .map(PathBuf::from)
        .unwrap_or_else(default_db_path);

    // 无头模式:只扫库并打印结果,便于在服务器/CI 上验证整条索引链路。
    if is_cli {
        return run_cli(&db_path, arg_value(&args, "--scan").map(PathBuf::from), &args);
    }

    let lib = Library::open(&db_path)?;
    let all = lib.all()?;
    let (engine, fallback_note) = create_engine();
    if let Some(note) = &fallback_note {
        tracing::warn!("音频后端降级:{note}");
    }

    let cache_hours: u64 = std::env::var("MU_LYRICS_CACHE_HOURS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(168);
    let lyric_service = if std::env::var("MU_LYRICS_OFFLINE").is_ok() {
        LyricsService::offline()
    } else {
        LyricsService::standard(
            mu_lyrics::default_cache_dir(),
            Duration::from_secs(cache_hours * 3600),
            true,
        )
    };

    // 设置必须在建窗口之前读:音量和上次的扫描目录都要在第一次绘制前就位。
    let mut saved = settings::load();
    saved.volume = saved.volume.clamp(0.0, 1.0);

    let queue_model: Rc<VecModel<QueueRow>> = Rc::new(VecModel::default());
    let mut state = AppState {
        lib,
        all,
        view: Vec::new(),
        queue: Queue::new(),
        engine,
        volume: saved.volume,
        filter: String::new(),
        scan_rx: None,
        lyric_service: Arc::new(lyric_service),
        lyrics: None,
        lyric_source: String::new(),
        lyric_rx: None,
        lyric_mark: None,
        lyric_version: 0,
        cover_dir: cover_cache_dir(),
        cover: None,
        page: "曲库".to_string(),
        playlist: Vec::new(),
        playlist_name: String::new(),
        playlist_missing: 0,
        playlist_source: String::new(),
        settings_dirty: false,
        settings: saved,
        queue_model: queue_model.clone(),
    };
    state.rebuild_view();
    let backend = state.engine.backend_name();
    let started = std::time::Instant::now();
    tracing::info!("已载入 {} 首曲目,音频后端:{}", state.all.len(), backend);

    let ui = MainWindow::new()?;
    let mini = MiniWindow::new()?;
    // 启动耗时分段打点:库/音频后端的时间在建窗口之前,这里到窗口建好为止的都是
    // Slint + GPU/软件渲染的初始化;用户看到"双击没反应"基本就耗在这一段。
    tracing::info!("窗口创建耗时 {:?}(含 slint 后端初始化)", started.elapsed());
    let model: SharedModel = Rc::new(VecModel::<TrackRow>::default());
    ui.set_tracks(ModelRc::from(model.clone()));
    ui.set_queue_rows(ModelRc::from(queue_model.clone()));
    let lyric_model: Rc<VecModel<LyricLine>> = Rc::new(VecModel::default());
    ui.set_lyric_lines(ModelRc::from(lyric_model.clone()));
    let st: SharedState = Rc::new(RefCell::new(state));

    // 上次的音量与扫描目录在建完窗口后立刻回填,免得先闪一下默认值。
    // 窗口尺寸不能在这里改:窗口还没显示,首帧会按 app.slint 里的默认尺寸重新布局并覆盖它。
    {
        let s = st.borrow();
        ui.set_volume(s.volume);
        ui.set_scan_path(s.settings.scan_path.clone().into());
    }
    refresh_list(&st, &model);
    ui.set_status_text(status_line(&st.borrow()).into());

    // ── 配色方案 ────────────────────────────────────────────
    let theme_at = theme::load_saved();
    theme::apply(&ui, &mini, &theme::THEMES[theme_at]);
    let theme_model: Rc<VecModel<ThemeItem>> = Rc::new(VecModel::default());
    ui.set_themes(ModelRc::from(theme_model.clone()));
    ui.set_theme_name(theme::THEMES[theme_at].name.into());
    refresh_themes(&theme_model, theme_at);
    {
        let ui_weak = ui.as_weak();
        ui.on_open_theme(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_theme_open(true);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_theme(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_theme_open(false);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let mini_weak = mini.as_weak();
        let theme_model = theme_model.clone();
        ui.on_apply_theme(move |idx| {
            let i = idx.max(0) as usize;
            if i >= theme::THEMES.len() {
                return;
            }
            let (Some(ui), Some(mini)) = (ui_weak.upgrade(), mini_weak.upgrade()) else { return };
            let def = &theme::THEMES[i];
            theme::apply(&ui, &mini, def);
            theme::save(def.name);
            refresh_themes(&theme_model, i);
            ui.set_theme_name(def.name.into());
            ui.set_status_text(format!("配色已切换:{} · {}", def.group, def.name).into());
        });
    }

    // ── 扫描 ────────────────────────────────────────────────
    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        let db = db_path.clone();
        ui.on_scan(move |path| {
            let dir = PathBuf::from(path.to_string());
            let Some(ui) = ui_weak.upgrade() else { return };
            if dir.as_os_str().is_empty() {
                ui.set_status_text("请先填写音乐目录".into());
                return;
            }
            if !dir.is_dir() {
                ui.set_status_text(format!("不是有效目录:{}", dir.display()).into());
                return;
            }
            // 记住这次扫的目录,下次启动直接回填。
            {
                let mut st = st.borrow_mut();
                st.settings.scan_path = dir.to_string_lossy().into_owned();
                st.settings_dirty = true;
            }
            let (tx, rx) = channel();
            let db = db.clone();
            let scan_dir = dir.clone();
            let progress = tx.clone();
            std::thread::spawn(move || {
                let opened = Library::open(&db).map_err(|e| e.to_string());
                let result = opened.and_then(|mut lib| {
                    lib.scan_dir_with_progress(&scan_dir, |n, path| {
                        // 进度消息丢了几条无所谓,别让它拖慢扫描。
                        let _ = progress.send(ScanMsg::Progress(
                            n,
                            path.file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        ));
                    })
                    .map_err(|e| e.to_string())
                });
                let _ = tx.send(ScanMsg::Done(result));
            });
            st.borrow_mut().scan_rx = Some(rx);
            ui.set_status_text(format!("正在扫描 {} …", dir.display()).into());
        });
    }

    // ── 搜索 ────────────────────────────────────────────────
    {
        let st = st.clone();
        let model = model.clone();
        ui.on_search(move |text| {
            {
                let mut s = st.borrow_mut();
                s.filter = text.to_string();
                // 搜索只过滤曲库页;在播放列表/队列页输入关键字不会把列表清空。
                if s.page == "曲库" {
                    s.rebuild_view();
                }
            }
            refresh_list(&st, &model);
        });
    }

    // ── 侧栏切页 ─────────────────────────────────────────────
    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_goto(move |page| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let (note, status) = {
                let mut s = st.borrow_mut();
                s.page = page.to_string();
                s.rebuild_view();
                (s.playlist_note(), status_line(&s))
            };
            ui.set_page(page.clone());
            ui.set_playlist_note(note.into());
            refresh_list(&st, &model);
            ui.set_status_text(status.into());
        });
    }

    // ── 播放列表:导入 / 导出 ─────────────────────────────────
    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_load_playlist(move |path| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let file = PathBuf::from(path.to_string());
            if file.as_os_str().is_empty() {
                ui.set_status_text("先填播放列表文件路径(或音乐目录里的 .m3u8)".into());
                return;
            }
            let parsed = match mu_core::playlist::read(&file) {
                Ok(parsed) => parsed,
                Err(err) => {
                    ui.set_status_text(format!("导入失败:{err}").into());
                    return;
                }
            };

            let mut items = Vec::with_capacity(parsed.entries.len());
            let mut missing = 0usize;
            let (note, count) = {
                let mut s = st.borrow_mut();
                for entry in &parsed.entries {
                    // 库里有就直接用(省一次读盘);没有但文件还在,现读一次标签。
                    if let Ok(Some(track)) = s.lib.find_by_path(&entry.path) {
                        items.push(track);
                        continue;
                    }
                    if entry.path.is_file() {
                        if let Ok(track) = mu_core::tagging::read_track(&entry.path) {
                            items.push(track);
                            continue;
                        }
                    }
                    // 文件已不在:留一条占位,让用户看得见"缺了哪首",而不是静默少几行。
                    missing += 1;
                    let mut stub = Track::stub(&entry.path);
                    if let Some(title) = &entry.title {
                        stub.title = title.clone();
                    }
                    if let Some(secs) = entry.duration_secs {
                        stub.duration_ms = secs as u64 * 1000;
                    }
                    items.push(stub);
                }
                s.playlist = items;
                s.playlist_name = parsed.name.clone();
                s.playlist_missing = missing;
                s.playlist_source = file.display().to_string();
                s.page = "播放列表".to_string();
                s.rebuild_view();
                (s.playlist_note(), s.playlist.len())
            };

            ui.set_page("播放列表".into());
            // 输入框保留用户填的路径:导出要复用它,换成列表名会导出到 cwd。
            ui.set_playlist_note(note.into());
            refresh_list(&st, &model);
            ui.set_status_text(
                format!(
                    "已导入 {}:{} 首{}",
                    parsed.name,
                    count,
                    if missing > 0 {
                        format!("({} 个文件找不到)", missing)
                    } else {
                        String::new()
                    }
                )
                .into(),
            );
        });
    }

    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        ui.on_export_playlist(move |path| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut target = PathBuf::from(path.to_string());
            if target.as_os_str().is_empty() {
                ui.set_status_text("先填导出路径,例如 /home/me/我的歌单.m3u8".into());
                return;
            }
            if target.extension().is_none() {
                target.set_extension("m3u8");
            }
            let s = st.borrow();
            if s.view.is_empty() {
                ui.set_status_text("当前列表是空的,没东西可导出".into());
                return;
            }
            let count = s.view.len();
            match mu_core::playlist::write_m3u(&target, &s.view) {
                Ok(()) => ui.set_status_text(
                    format!("已导出 {} 首 → {}", count, target.display()).into(),
                ),
                Err(err) => ui.set_status_text(format!("导出失败:{err}").into()),
            }
        });
    }

    // ── 迷你播放器 ───────────────────────────────────────────
    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        let mini_weak = mini.as_weak();
        ui.on_open_mini(move || {
            if let Some(mini) = mini_weak.upgrade() {
                // 贴着主窗口右下角弹出来,不要盖在列表上。
                let _ = mini.show();
                // 顺序有讲究:先 show 再挪,否则窗口映射时位置会被覆盖回默认值。
                if let Some(ui) = ui_weak.upgrade() {
                    let pos = ui.window().position();
                    let size = ui.window().size();
                    let mini_size = mini.window().size();
                    let x = pos.x + size.width as i32 - mini_size.width as i32 - 40;
                    let y = pos.y + size.height as i32 - mini_size.height as i32 - 150; // 让开底部播放条
                    let _ = mini.window().set_position(slint::PhysicalPosition::new(x, y));
                    sync_mini(&st, &mini, &ui);
                }
            }
        });
    }

    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        let mini_weak = mini.as_weak();
        mini.on_toggle_play(move || {
            let playing = toggle_playback(&st);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_playing(playing);
            }
            if let Some(mini) = mini_weak.upgrade() {
                mini.set_playing(playing);
            }
        });
    }

    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        mini.on_next_track(move || {
            go_next(&st, &ui_weak, &model);
        });
    }

    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        mini.on_prev_track(move || {
            go_prev(&st, &ui_weak, &model);
        });
    }

    {
        let mini_weak = mini.as_weak();
        let ui_weak = ui.as_weak();
        mini.on_restore(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let _ = ui.show();
                let _ = ui.window().set_minimized(false);
            }
            if let Some(mini) = mini_weak.upgrade() {
                let _ = mini.hide();
            }
        });
    }

    // ── 标签编辑 ─────────────────────────────────────────────
    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_editor(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = st.borrow();
            let Some(t) = s.current_track().cloned() else {
                ui.set_status_text("先在列表里选一首歌再编辑标签".into());
                return;
            };
            ui.set_editor_file(t.path.display().to_string().into());
            ui.set_edit_title(t.title.clone().into());
            ui.set_edit_artist(t.artist.clone().into());
            ui.set_edit_album(t.album.clone().into());
            ui.set_edit_genre(t.genre.clone().into());
            ui.set_edit_year(t.year.map(|v| v.to_string()).unwrap_or_default().into());
            ui.set_edit_track(
                t.track_no
                    .map(|v| v.to_string())
                    .unwrap_or_default()
                    .into(),
            );
            ui.set_editor_note("".into());
            ui.set_editor_open(true);
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_close_editor(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_editor_open(false);
            }
        });
    }

    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_save_editor(move |title, artist, album, year, genre, track_no| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Some(current) = st.borrow().current_track().cloned() else {
                ui.set_editor_note("✗ 当前没有选中曲目".into());
                return;
            };

            // 文本字段:没改就不传(避免无意义的整块重写);清空则显式写空串。
            let text = |new: &str, old: &str| -> Option<String> {
                if new.trim() == old {
                    None
                } else {
                    Some(new.trim().to_string())
                }
            };
            let number = |new: &str, old: Option<u32>| -> Result<Option<u32>, String> {
                let new = new.trim();
                if new.is_empty() {
                    return Ok(None);
                }
                let v: u32 = new.parse().map_err(|_| format!("不是数字:{new}"))?;
                Ok(if Some(v) == old { None } else { Some(v) })
            };

            let (year, track_no) = match (
                number(&year, current.year),
                number(&track_no, current.track_no),
            ) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(e), _) | (_, Err(e)) => {
                    ui.set_editor_note(format!("✗ 年份/音轨号 {e}").into());
                    return;
                }
            };

            let edit = TagEdit {
                title: text(&title, &current.title),
                artist: text(&artist, &current.artist),
                album: text(&album, &current.album),
                genre: text(&genre, &current.genre),
                year,
                track_no,
                ..TagEdit::default()
            };

            if edit.is_empty() {
                ui.set_editor_note("没有改动".into());
                ui.set_editor_open(false);
                return;
            }

            match write_tags(&current.path, &edit) {
                Ok(updated) => {
                    // 文件写成功后立刻回写数据库,列表与播放条才不会与磁盘脱节。
                    let mut s = st.borrow_mut();
                    if let Err(err) = s.lib.upsert(&updated) {
                        tracing::error!("标签已写入但数据库更新失败:{err}");
                    }
                    // 正在播的那首可能刚好被改,按路径把当前索引重新钉回去。
                    let playing = s.current_track().map(|t| t.path.clone());
                    match s.lib.all() {
                        Ok(all) => {
                            s.all = all;
                            s.apply_filter();
                            let view = s.view.clone();
                            s.queue.set_items(view);
                            if let Some(path) = playing {
                                if let Some(idx) = s
                                    .queue
                                    .items()
                                    .iter()
                                    .position(|t| t.path == path)
                                {
                                    s.queue.set_current(idx);
                                }
                            }
                        }
                        Err(err) => tracing::error!("重新读取曲库失败:{err}"),
                    }
                    drop(s);
                    refresh_list(&st, &model);
                    // 改的正是当前曲目时,底部的"正在播放"也要跟着换名字。
                    if let Some(t) = st.borrow().current_track().cloned() {
                        ui.set_now_title(t.title.clone().into());
                        ui.set_now_subtitle(t.subtitle().into());
                    }
                    ui.set_status_text(format!("标签已写入:{}", updated.title).into());
                    ui.set_editor_open(false);
                    ui.set_editor_note("".into());
                }
                Err(err) => {
                    ui.set_editor_note(format!("✗ 写入失败:{err}").into());
                }
            }
        });
    }

    // ── 播放控制 ─────────────────────────────────────────────
    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_play_index(move |idx| {
            play_at(&st, &ui_weak, &model, idx as usize, true);
        });
    }

    // 右栏队列:点行播放
    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_queue_play(move |idx| {
            play_at(&st, &ui_weak, &model, idx as usize, true);
        });
    }

    // 右栏队列:清空(停播 + 队列腾空,与"切页重建队列"同一套收尾)
    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_queue_clear(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            {
                let mut s = st.borrow_mut();
                s.engine.stop();
                s.queue.set_items(Vec::new());
                s.lyrics = None;
                s.lyric_source.clear();
                s.lyric_version += 1;
                s.lyric_mark = None;
                s.cover = None;
            }
            ui.set_playing(false);
            ui.set_progress(0.0);
            ui.set_position_text("0:00".into());
            ui.set_duration_text("0:00".into());
            ui.set_now_title("未在播放".into());
            ui.set_now_subtitle("".into());
            ui.set_now_album("".into());
            ui.set_has_cover(false);
            ui.set_lyric_lines(ModelRc::from(Rc::new(VecModel::<LyricLine>::default())));
            ui.set_lyric_source("".into());
            refresh_list(&st, &model);
            ui.set_status_text("播放队列已清空".into());
        });
    }

    // 右栏队列:随机排序(切随机标志,同时决定下一首是不是乱序)
    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        ui.on_queue_shuffle(move || {
            let on = {
                let mut s = st.borrow_mut();
                let on = !s.queue.shuffle();
                s.queue.set_shuffle(on);
                on
            };
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_shuffle_on(on);
                ui.set_status_text(
                    if on { "随机播放已开启" } else { "随机播放已关闭" }.into(),
                );
            }
        });
    }

    // 「编辑歌词」:有同名 .lrc 就用系统默认程序打开;没有就提示怎么取词。
    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_lyrics(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let track = st.borrow().current_track().map(|t| t.path.clone());
            let Some(path) = track else {
                ui.set_status_text("先播一首,再编辑它的歌词".into());
                return;
            };
            let lrc = path.with_extension("lrc");
            if !lrc.exists() {
                ui.set_status_text(format!("没有同名歌词文件:{}", lrc.display()).into());
                return;
            }
            match open_with_default(&lrc) {
                Ok(()) => ui.set_status_text(format!("已打开歌词:{}", lrc.display()).into()),
                Err(err) => ui.set_status_text(format!("打开失败:{err}").into()),
            }
        });
    }

    // 启动时把随机状态同步给界面(设置里没存,但队列默认顺序)
    ui.set_shuffle_on(false);

    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_play(move || {
            if st.borrow().current_track().is_none() {
                play_at(&st, &ui_weak, &model, 0, true);
                return;
            }
            let playing = toggle_playback(&st);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_playing(playing);
            }
        });
    }

    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_next_track(move || {
            go_next(&st, &ui_weak, &model);
        });
    }

    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        ui.on_prev_track(move || {
            go_prev(&st, &ui_weak, &model);
        });
    }

    {
        let st = st.clone();
        ui.on_seek(move |ratio| {
            let mut s = st.borrow_mut();
            let target_ms = match s.current_track() {
                Some(t) => (t.duration_ms as f64 * ratio.clamp(0.0, 1.0) as f64) as u64,
                None => return,
            };
            if let Err(err) = s.engine.seek(Duration::from_millis(target_ms)) {
                tracing::warn!("跳转失败:{err:#}");
            }
        });
    }

    {
        let st = st.clone();
        ui.on_set_volume(move |v| {
            let mut s = st.borrow_mut();
            s.volume = v;
            s.engine.set_volume(v);
            s.settings.volume = v;
            s.settings_dirty = true;
        });
    }

    // 键盘 ←/→:相对跳转,尾部和头部都不越界。
    {
        let st = st.clone();
        ui.on_seek_by(move |delta| {
            let mut s = st.borrow_mut();
            let Some(dur_ms) = s.current_track().map(|t| t.duration_ms) else { return };
            let dur = Duration::from_millis(dur_ms);
            let cur = s.engine.position();
            let target = if delta >= 0.0 {
                (cur + Duration::from_secs_f32(delta as f32)).min(dur)
            } else {
                cur.saturating_sub(Duration::from_secs_f32(-delta as f32))
            };
            if let Err(err) = s.engine.seek(target) {
                tracing::warn!("跳转失败:{err:#}");
            }
        });
    }

    // 键盘 ↑/↓:音量 ±5%,同时把滑块位置同步过去。
    {
        let st = st.clone();
        let ui_weak = ui.as_weak();
        ui.on_nudge_volume(move |delta| {
            let v = {
                let mut s = st.borrow_mut();
                let v = (s.volume + delta as f32).clamp(0.0, 1.0);
                s.volume = v;
                s.engine.set_volume(v);
                s.settings.volume = v;
                s.settings_dirty = true;
                v
            };
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_volume(v);
                ui.set_status_text(format!("音量 {:.0}%", v * 100.0).into());
            }
        });
    }

    // ── 定时器:进度刷新 / 自动切歌 / 回收扫描结果 ───────────────
    let tick = Timer::default();
    {
        let st = st.clone();
        let model = model.clone();
        let ui_weak = ui.as_weak();
        let mini_weak = mini.as_weak();
        tick.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            let Some(ui) = ui_weak.upgrade() else { return };

            // 0) 设置落盘:音量滑块拖动时每帧写文件没必要,攒到 tick 里写。
            {
                let pending = {
                    let mut s = st.borrow_mut();
                    if s.settings_dirty {
                        s.settings_dirty = false;
                        Some(s.settings.clone())
                    } else {
                        None
                    }
                };
                if let Some(cfg) = pending {
                    settings::save(&cfg);
                }
            }

            // 1) 扫描结果:一轮 tick 里把已经排队的消息全抽干,进度才不会跳帧。
            let mut done: Option<Result<ScanReport, String>> = None;
            loop {
                // 每次只借一小会儿:中间要 set_status_text,不能握着 RefCell 的借用。
                let msg = {
                    let s = st.borrow();
                    s.scan_rx.as_ref().and_then(|rx| rx.try_recv().ok())
                };
                match msg {
                    Some(ScanMsg::Progress(n, name)) => {
                        ui.set_status_text(format!("扫描中 {n} 首:{name}").into());
                    }
                    Some(ScanMsg::Done(res)) => {
                        done = Some(res);
                        st.borrow_mut().scan_rx = None;
                        break;
                    }
                    None => break,
                }
            }
            if let Some(result) = done {
                match result {
                    Ok(report) => {
                        {
                            let mut s = st.borrow_mut();
                            if let Ok(all) = s.lib.all() {
                                s.all = all;
                            }
                            s.rebuild_view();
                        }
                        refresh_list(&st, &model);
                        ui.set_status_text(report.summary().into());
                    }
                    Err(err) => ui.set_status_text(format!("扫描失败:{err}").into()),
                }
            }

            // 2) 播放进度
            let (pos, dur, finished, playing) = {
                let s = st.borrow();
                (
                    s.engine.position(),
                    s.current_track().map(|t| t.duration_ms).unwrap_or(0),
                    s.engine.is_finished(),
                    s.engine.state() == PlaybackState::Playing,
                )
            };
            ui.set_playing(playing);
            if dur > 0 {
                ui.set_position_text(mu_core::model::format_mmss(pos).into());
                ui.set_duration_text(
                    mu_core::model::format_mmss(Duration::from_millis(dur)).into(),
                );
                ui.set_progress((pos.as_millis() as f64 / dur as f64).clamp(0.0, 1.0) as f32);
            } else if st.borrow().current_track().is_none() {
                ui.set_position_text("0:00".into());
                ui.set_duration_text("0:00".into());
                ui.set_progress(0.0);
            }

            // 2.5) 歌词:后台取词回收 + 滚动窗口
            let fetched = {
                let mut s = st.borrow_mut();
                let received = match s.lyric_rx.as_ref() {
                    Some((path, rx)) => match rx.try_recv() {
                        Ok(hit) => Some((path.clone(), hit)),
                        Err(_) => None,
                    },
                    None => None,
                };
                if received.is_some() {
                    s.lyric_rx = None;
                }
                received
            };
            if let Some((path, (hit, cover))) = fetched {
                let mut s = st.borrow_mut();
                let still_current = s.current_track().map(|t| t.path == path).unwrap_or(false);
                if still_current {
                    match cover {
                        Some(file) => match slint::Image::load_from_path(&file) {
                            Ok(img) => {
                                ui.set_cover(img.clone());
                                ui.set_has_cover(true);
                                s.cover = Some(img);
                            }
                            Err(err) => {
                                tracing::warn!("封面加载失败 {}:{err}", file.display());
                                ui.set_has_cover(false);
                            }
                        },
                        None => ui.set_has_cover(false),
                    }
                    match hit {
                        Some(h) => {
                            tracing::info!(
                                "歌词:{} · {} 行 → {}",
                                h.provider,
                                h.lyrics.lines.len(),
                                path.display()
                            );
                            s.lyric_source = format!("{} · {} 行", h.provider, h.lyrics.lines.len());
                            s.lyrics = Some(h.lyrics);
                        }
                        None => {
                            s.lyric_source = "未找到歌词".into();
                            s.lyrics = None;
                        }
                    }
                    s.lyric_mark = None;
                }
                // 已经切歌:这轮结果直接丢掉,新曲目的请求会覆盖状态。
            }

            {
                let mut rebuild: Option<(Vec<LyricLine>, String)> = None;
                {
                    let mut s = st.borrow_mut();
                    let active = s.lyrics.as_ref().and_then(|l| l.index_at(pos));
                    let mark = (s.lyric_version, active);
                    if s.lyric_mark != Some(mark) {
                        s.lyric_mark = Some(mark);
                        let rows = s
                            .lyrics
                            .as_ref()
                            .map(|l| lyric_rows(&l.window(pos, 4)))
                            .unwrap_or_default();
                        rebuild = Some((rows, s.lyric_source.clone()));
                    }
                }
                if let Some((rows, source)) = rebuild {
                    lyric_model.set_vec(rows);
                    ui.set_lyric_source(source.into());
                }
            }

            // 2.8) 迷你窗口跟随主窗口(只在可见时更新,省一次属性推送)
            if let Some(mini) = mini_weak.upgrade() {
                if mini.window().is_visible() {
                    if let Some(ui) = ui_weak.upgrade() {
                        sync_mini(&st, &mini, &ui);
                    }
                }
            }

            // 3) 播完自动下一首
            if finished {
                // advance() 的返回值才是"有没有下一首"。原来丢掉它、只读 current_index(),
                // 到队尾(顺序播放)时游标原地不动,于是无限重播最后一首。
                let advanced = {
                    let mut s = st.borrow_mut();
                    s.queue.advance().is_some()
                };
                let idx = if advanced {
                    let s = st.borrow();
                    s.queue.current_index()
                } else {
                    None
                };
                if let Some(i) = idx {
                    play_at(&st, &ui_weak, &model, i, true);
                } else {
                    // 队尾且非循环:必须把引擎也停掉。
                    // 只改界面的话引擎仍是 Playing + sink 空,下一轮 tick 又会判"播完",
                    // 而 advance() 在游标为空时会回落到第一首 —— 表现就是最后一首无限重播。
                    st.borrow_mut().engine.stop();
                    ui.set_playing(false);
                    ui.set_progress(0.0);
                    ui.set_position_text("0:00".into());
                    ui.set_now_title("未在播放".into());
                    ui.set_now_subtitle("".into());
                    ui.set_now_album("".into());
                }
            }
        });
    }

    // 窗口尺寸要在窗口真正显示之后再改:建完窗口立刻 set_size 会被首帧布局覆盖回去
    // (Windows 上实测必现——重启后永远回到 1080×700)。
    if let Some((w, h)) = st.borrow().settings.window {
        ui.show()?;
        ui.window().set_size(slint::PhysicalSize::new(w, h));
    }
    ui.run()?;

    // 关窗之后把窗口尺寸和当前音量记下来,下次原样恢复。
    {
        let size = ui.window().size();
        let mut s = st.borrow_mut();
        s.settings.window = Some((size.width, size.height));
        s.settings.volume = s.volume;
    }
    {
        let s = st.borrow();
        settings::save(&s.settings);
    }
    Ok(())
}

/// 按下标载入并播放;队列游标由调用方维护。
fn play_at(st: &SharedState, ui_weak: &slint::Weak<MainWindow>, model: &SharedModel, idx: usize, autoplay: bool) {
    let loaded = {
        let mut s = st.borrow_mut();
        // 队列被「清空」过之后再点曲目,先把队列按当前页重灌一遍,
        // 否则歌在放、右栏却还是"队列为空",下一首也没得推。
        if s.queue.len() != s.view.len() {
            let items = s.view.clone();
            s.queue.set_items(items);
        }
        if s.queue.current_index() != Some(idx) {
            s.queue.set_current(idx);
        }
        let Some(track) = s.view.get(idx).cloned() else {
            return;
        };
        match s.engine.load(&track.path, autoplay) {
            Ok(()) => {
                let volume = s.volume;
                s.engine.set_volume(volume);
                let playing = s.engine.state() == PlaybackState::Playing;
                tracing::info!("解码:{} → {}", s.engine.decoder().label(), track.path.display());

                // 取词可能要走网络,放到后台线程;结果由定时器回收到 UI。
                s.lyrics = None;
                s.lyric_source.clear();
                s.lyric_version += 1;
                s.lyric_mark = None;
                let (tx, rx): (_, Receiver<(Option<LyricHit>, Option<PathBuf>)>) = channel();
                let svc = s.lyric_service.clone();
                let probe = track.clone();
                let cover_dir = s.cover_dir.clone();
                std::thread::spawn(move || {
                    // 歌词可能要联网,封面要读标签+写缓存:一起放后台,别卡 UI。
                    let hit = svc.lookup(&probe);
                    let cover = mu_core::artwork::cached_cover(&probe.path, &cover_dir);
                    let _ = tx.send((hit, cover));
                });
                s.lyric_rx = Some((track.path.clone(), rx));
                if let Some(ui) = ui_weak.upgrade() {
                    // 切歌瞬间先清掉旧封面,别让上一首的图挂着。
                    ui.set_has_cover(false);
                }
                (track, playing)
            }
            Err(err) => {
                tracing::error!("载入失败:{err:#}");
                return;
            }
        }
    };
    let (track, playing) = loaded;
    if let Some(ui) = ui_weak.upgrade() {
        ui.set_now_title(track.title.clone().into());
        ui.set_now_subtitle(track.subtitle().into());
        ui.set_now_album(
            if track.album.is_empty() { "未知专辑".to_string() } else { format!("《{}》", track.album) }.into(),
        );
        ui.set_playing(playing);
        ui.set_progress(0.0);
        ui.set_duration_text(track.duration_text().into());
        let note = st.borrow().playlist_note();
        ui.set_playlist_note(note.into());
        refresh_list(st, model);
    }
}

/// 直接读引擎状态切换播放/暂停,返回切换后的状态。
fn toggle_playback(st: &SharedState) -> bool {
    let mut s = st.borrow_mut();
    if let Err(err) = s.engine.toggle() {
        tracing::error!("切换播放状态失败:{err:#}");
    }
    s.engine.state() == PlaybackState::Playing
}

fn go_next(st: &SharedState, ui_weak: &slint::Weak<MainWindow>, model: &SharedModel) {
    let advanced = {
        let mut s = st.borrow_mut();
        s.queue.advance().is_some()
    };
    let idx = if advanced {
        let s = st.borrow();
        s.queue.current_index()
    } else {
        None
    };
    if let Some(i) = idx {
        play_at(st, ui_weak, model, i, true);
    }
}

fn go_prev(st: &SharedState, ui_weak: &slint::Weak<MainWindow>, model: &SharedModel) {
    let idx = {
        let mut s = st.borrow_mut();
        s.queue.rewind();
        s.queue.current_index()
    };
    if let Some(i) = idx {
        play_at(st, ui_weak, model, i, true);
    }
}

/// 把"当前播放"这份状态推给迷你窗口:标题、封面、进度、按钮图标。
fn sync_mini(st: &SharedState, mini: &MiniWindow, ui: &MainWindow) {
    let (title, subtitle, playing, progress, pos_text, dur_text, cover) = {
        let s = st.borrow();
        let (playing, pos, dur) = (
            s.engine.state() == PlaybackState::Playing,
            s.engine.position(),
            s.current_track().map(|t| t.duration_ms).unwrap_or(0),
        );
        (
            s.current_track()
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "未在播放".to_string()),
            s.current_track().map(|t| t.subtitle()).unwrap_or_default(),
            playing,
            if dur > 0 {
                (pos.as_millis() as f64 / dur as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            },
            mu_core::model::format_mmss(pos),
            mu_core::model::format_mmss(Duration::from_millis(dur)),
            s.cover.clone(),
        )
    };
    mini.set_track_title(title.into());
    mini.set_track_subtitle(subtitle.into());
    mini.set_playing(playing);
    mini.set_progress(progress);
    mini.set_position_text(pos_text.into());
    mini.set_duration_text(dur_text.into());
    if let Some(img) = cover {
        mini.set_cover(img);
        mini.set_has_cover(true);
    } else {
        mini.set_has_cover(false);
    }
    // 主窗口还在的时候把它也一并激活,避免"迷你开着但主窗口是灰的"。
    let _ = ui;
}

/// 用系统默认程序打开一个文件(Windows 用 `cmd /c start`,其它平台 `xdg-open`)。
/// 只在「编辑歌词」里用,失败就把错误交给调用方显示到状态栏。
fn open_with_default(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg("start").arg("").arg(path);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    cmd.spawn().map(|_| ())
}

/// 封面缓存目录:`~/.cache/mu/artwork`。
fn cover_cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MU_ARTWORK_CACHE") {
        return PathBuf::from(dir);
    }
    mu_lyrics::default_cache_dir()
        .parent()
        .map(|p| p.join("artwork"))
        .unwrap_or_else(std::env::temp_dir)
}

fn lyric_rows(w: &LyricWindow) -> Vec<LyricLine> {
    w.lines
        .iter()
        .enumerate()
        .map(|(i, text)| LyricLine {
            text: text.clone().into(),
            active: w.active == Some(i),
        })
        .collect()
}

fn rows_of(st: &SharedState) -> Vec<TrackRow> {
    let s = st.borrow();
    let cur = s.queue.current_index();
    s.view
        .iter()
        .enumerate()
        .map(|(i, t)| TrackRow {
            idx: i as i32,
            title: t.title.clone().into(),
            subtitle: t.subtitle().into(),
            artist: if t.artist.is_empty() { "未知艺人".to_string() } else { t.artist.clone() }.into(),
            album: if t.album.is_empty() { "未知专辑".to_string() } else { t.album.clone() }.into(),
            duration: t.duration_text().into(),
            playing: cur == Some(i),
        })
        .collect()
}

/// 右栏播放队列的行:只带标题/艺人,够窄栏用。
fn queue_rows_of(st: &SharedState) -> Vec<QueueRow> {
    let s = st.borrow();
    let cur = s.queue.current_index();
    s.queue
        .items()
        .iter()
        .enumerate()
        .map(|(i, t)| QueueRow {
            idx: i as i32,
            title: t.title.clone().into(),
            artist: if t.artist.is_empty() { "未知艺人".to_string() } else { t.artist.clone() }.into(),
            playing: cur == Some(i),
        })
        .collect()
}

fn refresh_list(st: &SharedState, model: &SharedModel) {
    model.set_vec(rows_of(st));
    // 右栏队列与曲目表共用同一份 view,一起刷新,免得两处不同步。
    let qrows = queue_rows_of(st);
    st.borrow().queue_model.set_vec(qrows);
}

/// 重建配色面板的 15 张卡(只有 active 会变,但 Slint 不支持原地改元素,
/// 重建整表最省事,15 个元素也不值得优化)。
fn refresh_themes(model: &Rc<VecModel<ThemeItem>>, active: usize) {
    let rows: Vec<ThemeItem> = theme::THEMES
        .iter()
        .enumerate()
        .map(|(i, t)| ThemeItem {
            index: i as i32,
            name: t.name.into(),
            group: t.group.into(),
            primary: slint::Color::from_rgb_u8(((t.primary >> 16) & 0xFF) as u8, ((t.primary >> 8) & 0xFF) as u8, (t.primary & 0xFF) as u8),
            bg: slint::Color::from_rgb_u8(((t.bg >> 16) & 0xFF) as u8, ((t.bg >> 8) & 0xFF) as u8, (t.bg & 0xFF) as u8),
            text: slint::Color::from_rgb_u8(((t.text >> 16) & 0xFF) as u8, ((t.text >> 8) & 0xFF) as u8, (t.text & 0xFF) as u8),
            accent: slint::Color::from_rgb_u8(((t.accent >> 16) & 0xFF) as u8, ((t.accent >> 8) & 0xFF) as u8, (t.accent & 0xFF) as u8),
            dark: theme::is_dark(t),
            active: i == active,
        })
        .collect();
    model.set_vec(rows);
}

fn status_line(s: &AppState) -> String {
    let shown = if s.filter.trim().is_empty() {
        s.all.len()
    } else {
        s.view.len()
    };
    let decoder = match s.engine.decoder() {
        DecoderKind::None => "",
        other => other.label(),
    };
    if decoder.is_empty() {
        format!("{} / {} 首 · {}", shown, s.all.len(), s.engine.backend_name())
    } else {
        format!("{} / {} 首 · {}", shown, s.all.len(), decoder)
    }
}

// 发布版主程序是 windows 子系统,自身没有控制台句柄。被终端调用时
// AttachConsole(ATTACH_PARENT_PROCESS) 会复用调用者的控制台,stdout/stderr
// 随后就能正常写入;从资源管理器双击启动时该调用失败,忽略返回值即可。
// 直接声明 Win32 符号,省掉一个 windows-sys 直接依赖(kernel32 本来就链接)。
#[cfg(all(windows, not(debug_assertions)))]
fn attach_parent_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(all(windows, not(debug_assertions))))]
fn attach_parent_console() {}

fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

/// 曲库文件位置:Windows 放 `%APPDATA%\mu\library.db`(与 settings.ini / theme.txt 同目录),
/// 其它平台沿用 XDG 习惯。
///
/// Windows 上没有 `HOME` / `XDG_DATA_HOME`,老写法会回落到 `"./"` —— 曲库跟着当前工作目录走:
/// 换个目录启动就是空曲库,双开还会锁在同一个库里报 "database is locked"。
fn default_db_path() -> PathBuf {
    #[cfg(windows)]
    {
        crate::theme::config_path().with_file_name("library.db")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("mu").join("library.db")
    }
}

/// 无头模式:验证"扫描 → 落库 → 检索"整条链路。
///
/// 输出一次性写出并忽略写入错误:被 `| head` 截断时不应该 panic。
fn run_cli(db: &Path, scan: Option<PathBuf>, args: &[String]) -> anyhow::Result<()> {
    use std::io::Write;

    let mut lib = Library::open(db)?;
    let mut out = String::new();
    if let Some(dir) = scan {
        out.push_str(&format!("扫描目录:{}\n", dir.display()));
        let report = lib.scan_dir(&dir)?;
        out.push_str(&format!("{}\n", report.summary()));
        for (path, err) in &report.failed {
            out.push_str(&format!("  ✗ {} — {}\n", path.display(), err));
        }
    }
    // `--lyrics <艺人> <标题> [秒数]`:不起窗口,直接验证取词链路(含网络源)。
    if let Some(i) = args.iter().position(|a| a == "--lyrics") {
        let artist = args.get(i + 1).cloned().unwrap_or_default();
        let title = args.get(i + 2).cloned().unwrap_or_default();
        let secs: u64 = args.get(i + 3).and_then(|s| s.parse().ok()).unwrap_or(0);
        let track = Track {
            title,
            artist,
            duration_ms: secs * 1000,
            ..Track::stub(Path::new("__probe__"))
        };
        let svc = LyricsService::standard(
            mu_lyrics::default_cache_dir(),
            Duration::from_secs(3600),
            false,
        );
        match svc.lookup(&track) {
            Some(hit) => {
                out.push_str(&format!(
                    "\n歌词来源:{}({} 行,同步轴:{})\n",
                    hit.provider,
                    hit.lyrics.lines.len(),
                    if hit.synced { "是" } else { "否" }
                ));
                for line in hit.lyrics.lines.iter().take(8) {
                    out.push_str(&format!(
                        "  {:>5}  {}\n",
                        mu_core::model::format_mmss(line.at),
                        line.text
                    ));
                }
            }
            None => out.push_str("\n没取到歌词(离线或 LRCLib 未收录)\n"),
        }
        let _ = std::io::stdout().write_all(out.as_bytes());
        return Ok(());
    }

    // `--set-tag <文件> key=value …`:不开窗口也能验证/批量改标签。
    if let Some(i) = args.iter().position(|a| a == "--set-tag") {
        let Some(path) = args.get(i + 1) else {
            anyhow::bail!("--set-tag 需要文件路径");
        };
        let pairs: Vec<(String, String)> = args
            .iter()
            .skip(i + 2)
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let edit = parse_edit(&pairs)?;
        let track = write_tags(Path::new(path), &edit)?;
        lib.upsert(&track)?;
        out.push_str(&format!(
            "已写入标签:{}\n  标题 {} / 艺人 {} / 专辑 {} / 年份 {} / 音轨 {} / 流派 {}\n",
            path,
            track.title,
            track.artist,
            track.album,
            track.year.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            track
                .track_no
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into()),
            if track.genre.is_empty() { "-" } else { &track.genre },
        ));
        let _ = std::io::stdout().write_all(out.as_bytes());
        return Ok(());
    }

    let tracks = lib.all()?;
    out.push_str(&format!("\n曲库共 {} 首:\n", tracks.len()));
    for t in tracks.iter().take(20) {
        let artist = if t.artist.is_empty() {
            "未知艺人"
        } else {
            t.artist.as_str()
        };
        out.push_str(&format!(
            "  {:>5}  {:<40}  {} kbps  {}\n",
            t.duration_text(),
            format!("{artist} — {}", t.title),
            t.bitrate_kbps.unwrap_or(0),
            t.format
        ));
    }
    if tracks.len() > 20 {
        out.push_str(&format!("  … 其余 {} 首省略\n", tracks.len() - 20));
    }
    let _ = std::io::stdout().write_all(out.as_bytes());
    Ok(())
}

#[cfg(test)]
mod db_path_tests {
    use super::default_db_path;

    /// 曲库文件必须落在"用户配置目录"里,而不是跟着当前工作目录走。
    #[test]
    fn db_path_is_user_scoped() {
        let p = default_db_path();
        assert_eq!(p.file_name().unwrap(), "library.db");
        let dir = p.parent().unwrap();
        #[cfg(windows)]
        assert_eq!(dir, crate::theme::config_path().parent().unwrap());
        #[cfg(not(windows))]
        assert_eq!(dir.file_name().unwrap(), "mu");
    }
}
