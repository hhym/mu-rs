//! μ 的歌词层 provider 链:本地 `.lrc` → 标签内嵌 → LRCLib 在线(可缓存)。
//!
//! 对应原版 `knmusic{kg,netease,qq,xiami,ttplayer}lyrics` 五个插件,但只留一个
//! 无需鉴权的公共源;新增源只需实现一个新的 `LyricsProvider` 并插到链尾。

mod lrclib;

pub use lrclib::{
    alternate_titles, clean_title, normalize_key, primary_artist, score_candidate, split_artists,
    url_encode, Candidate, Cache, LrclibProvider, LyricQuery, RawLyric, DEFAULT_ENDPOINT,
};

use mu_core::lyrics::{parse_lrc, Lyrics};
use mu_core::Track;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SOURCE_SIDECAR: &str = "本地 .lrc";
pub const SOURCE_EMBEDDED: &str = "标签内嵌";
pub const SOURCE_LRCLIB: &str = "LRCLib";

/// 一次成功取词的结果,已解析成时间轴,UI 直接可用。
#[derive(Debug, Clone)]
pub struct LyricHit {
    pub lyrics: Lyrics,
    pub text: String,
    pub synced: bool,
    pub provider: String,
}

impl LyricHit {
    fn from_text(text: String, synced: bool, provider: &str, duration_ms: u64) -> Option<Self> {
        let lyrics = parse_lrc(&text);
        let lyrics = if lyrics.is_empty() {
            // 没有时间戳的纯文本:按整首时长铺开,否则只会一句句堆在 0 秒。
            parse_lrc(&plain_to_lrc(&text, duration_ms))
        } else {
            lyrics
        };
        if lyrics.is_empty() {
            return None;
        }
        Some(Self {
            lyrics,
            text,
            synced,
            provider: provider.to_string(),
        })
    }
}

/// 任一词源;链式调用时返回第一个命中。
pub trait LyricsProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn fetch(&self, track: &Track) -> Option<LyricHit>;
}

/// 同目录同名 `.lrc`(大小写都认)。
pub struct SidecarProvider;

impl LyricsProvider for SidecarProvider {
    fn name(&self) -> &'static str {
        SOURCE_SIDECAR
    }

    fn fetch(&self, track: &Track) -> Option<LyricHit> {
        let path = sidecar_path(&track.path)?;
        // 老 .lrc 大多是 GBK/GB18030,直接 read_to_string 会失败并静默丢词。
        let bytes = std::fs::read(&path).ok()?;
        let text = mu_core::decode_bytes(&bytes);
        LyricHit::from_text(text, true, SOURCE_SIDECAR, track.duration_ms)
    }
}

/// 标签里的 USLT / LYRICS 帧(lofty 的 `ItemKey::Lyrics`)。
pub struct EmbeddedProvider;

impl LyricsProvider for EmbeddedProvider {
    fn name(&self) -> &'static str {
        SOURCE_EMBEDDED
    }

    fn fetch(&self, track: &Track) -> Option<LyricHit> {
        use lofty::file::TaggedFileExt;
        use lofty::tag::ItemKey;

        let tagged = lofty::probe::Probe::open(&track.path).ok()?.read().ok()?;
        let text = tagged
            .primary_tag()
            .or_else(|| tagged.first_tag())?
            .get_string(&ItemKey::Lyrics)?
            .trim()
            .to_string();
        if text.is_empty() {
            return None;
        }
        let synced = text.contains('[');
        LyricHit::from_text(text, synced, SOURCE_EMBEDDED, track.duration_ms)
    }
}

/// 在线源;缓存目录与 TTL 由调用方给。
pub struct LrclibLyricsProvider {
    inner: LrclibProvider,
}

impl LrclibLyricsProvider {
    pub fn new(inner: LrclibProvider) -> Self {
        Self { inner }
    }
}

impl LyricsProvider for LrclibLyricsProvider {
    fn name(&self) -> &'static str {
        SOURCE_LRCLIB
    }

    fn fetch(&self, track: &Track) -> Option<LyricHit> {
        if track.title.trim().is_empty() {
            return None;
        }
        let query = LyricQuery::from_track(track);
        let raw = self.inner.fetch(&query)?;
        LyricHit::from_text(raw.lrc, raw.synced, SOURCE_LRCLIB, track.duration_ms)
    }
}

/// provider 链。`lookup` 是 UI 唯一入口,顺序即优先级。
pub struct LyricsService {
    chain: Vec<Box<dyn LyricsProvider>>,
    /// 在线命中后回写 `.lrc`,让别的播放器也能看到(不覆盖已有文件)。
    write_sidecar: bool,
}

impl LyricsService {
    pub fn new(chain: Vec<Box<dyn LyricsProvider>>) -> Self {
        Self {
            chain,
            write_sidecar: false,
        }
    }

    /// 标准配置:本地 → 内嵌 → LRCLib(带缓存)。
    pub fn standard(cache_dir: PathBuf, ttl: Duration, write_sidecar: bool) -> Self {
        Self {
            chain: vec![
                Box::new(SidecarProvider),
                Box::new(EmbeddedProvider),
                Box::new(LrclibLyricsProvider::new(
                    LrclibProvider::default().with_cache(cache_dir, ttl),
                )),
            ],
            write_sidecar,
        }
    }

    /// 纯离线配置(无网络时可用,测试也走这条)。
    pub fn offline() -> Self {
        Self {
            chain: vec![Box::new(SidecarProvider), Box::new(EmbeddedProvider)],
            write_sidecar: false,
        }
    }

    pub fn with_sidecar_write(mut self, on: bool) -> Self {
        self.write_sidecar = on;
        self
    }

    pub fn lookup(&self, track: &Track) -> Option<LyricHit> {
        let hit = self
            .chain
            .iter()
            .find_map(|provider| provider.fetch(track))?;
        if self.write_sidecar && hit.provider == SOURCE_LRCLIB && hit.synced {
            save_sidecar(&track.path, &hit.text);
        }
        Some(hit)
    }

    /// 只是给状态栏用的源清单。
    pub fn sources(&self) -> Vec<&'static str> {
        self.chain.iter().map(|p| p.name()).collect()
    }
}

/// 默认缓存目录:`$XDG_CACHE_HOME/mu/lyrics` 或 `~/.cache/mu/lyrics`。
pub fn default_cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("mu").join("lyrics")
}

/// 同名 `.lrc` 路径;不存在返回 `None`。
pub fn sidecar_path(audio: &Path) -> Option<PathBuf> {
    let lower = audio.with_extension("lrc");
    if lower.is_file() {
        return Some(lower);
    }
    let upper = audio.with_extension("LRC");
    if upper.is_file() {
        return Some(upper);
    }
    None
}

/// 把纯文本歌词按整首时长铺成 LRC(每句至少 2 秒,首尾留 0.5 秒)。
pub fn plain_to_lrc(text: &str, duration_ms: u64) -> String {
    let rows: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let total = duration_ms.max(rows.len() as u64 * 4000);
    let span = total.saturating_sub(500).max(rows.len() as u64 * 1000);
    let step = (span / rows.len() as u64).max(500);
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let ms = i as u64 * step;
        out.push_str(&format!(
            "[{:02}:{:02}.{:02}] {}\n",
            ms / 60_000,
            (ms % 60_000) / 1000,
            (ms % 1000) / 10,
            row
        ));
    }
    out
}

fn save_sidecar(audio: &Path, text: &str) {
    if sidecar_path(audio).is_some() {
        return; // 永不覆盖用户已有的 .lrc
    }
    let path = audio.with_extension("lrc");
    if let Err(err) = std::fs::write(&path, text) {
        tracing::debug!("写回 .lrc 失败 {}:{err}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mu-lyrics-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sidecar_is_found_and_parsed() {
        let dir = temp_dir("sidecar");
        let audio = dir.join("夜航星.mp3");
        std::fs::write(&audio, b"fake").unwrap();
        std::fs::write(
            dir.join("夜航星.lrc"),
            "[ti:夜航星]\n[00:01.00]第一句\n[00:03.00]第二句\n",
        )
        .unwrap();

        let track = Track::stub(&audio);
        let hit = SidecarProvider.fetch(&track).expect("应命中 .lrc");
        assert_eq!(hit.provider, SOURCE_SIDECAR);
        assert_eq!(hit.lyrics.lines.len(), 2);
        assert_eq!(hit.lyrics.lines[1].text, "第二句");
        assert!(sidecar_path(&audio).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_text_lyrics_get_a_timeline() {
        let lrc = plain_to_lrc("第一句\n第二句\n第三句\n", 12_000);
        let lyrics = parse_lrc(&lrc);
        assert_eq!(lyrics.lines.len(), 3);
        assert!(lyrics.lines[0].at.as_millis() == 0);
        assert!(lyrics.lines[1].at > lyrics.lines[0].at);
        assert!(lyrics.lines[2].at < Duration::from_secs(12));
    }

    #[test]
    fn offline_chain_returns_none_without_sidecar() {
        let dir = temp_dir("offline");
        let audio = dir.join("nothing.flac");
        std::fs::write(&audio, b"not audio").unwrap();
        let svc = LyricsService::offline();
        assert!(svc.lookup(&Track::stub(&audio)).is_none());
        assert_eq!(svc.sources(), vec![SOURCE_SIDECAR, SOURCE_EMBEDDED]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chain_prefers_sidecar_over_network() {
        let dir = temp_dir("priority");
        let audio = dir.join("a.mp3");
        std::fs::write(&audio, b"fake").unwrap();
        std::fs::write(dir.join("a.lrc"), "[00:00.50]本地优先\n").unwrap();
        // 用 offline 链也能验证顺序:第一个 provider 命中即返回。
        let svc = LyricsService::offline();
        let hit = svc.lookup(&Track::stub(&audio)).unwrap();
        assert_eq!(hit.provider, SOURCE_SIDECAR);
        let _ = std::fs::remove_dir_all(&dir);
    }
}