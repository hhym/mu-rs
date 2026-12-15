//! LRCLib 客户端:一次 `/api/get` 多次尝试,再用 `/api/search` 打分兜底。
//!
//! 移植自葫芦音乐插件 `lrclib-lyrics` 的取词策略,但去掉了 JS 运行时的中间层:
//! 命中结果按 `(艺人, 标题, 专辑, 时长)` 缓存成 JSON,命中失败也缓存,避免反复打
//! 公共接口;网络错误不写缓存(下次播放还会再试)。

use anyhow::Result;
use mu_core::Track;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_ENDPOINT: &str = "https://lrclib.net";
const USER_AGENT: &str = "MuRs/0.1.0 (Mu Rust rewrite; +https://github.com/Kreogist/Mu)";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);
/// 低于该分数的候选宁可不显示 —— 唱错词比没歌词更糟。
const MIN_SCORE: i32 = 45;

/// 一次取词请求需要的元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricQuery {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: u64,
}

impl LyricQuery {
    pub fn from_track(t: &Track) -> Self {
        Self {
            artist: primary_artist(&t.artist),
            title: clean_title(&t.title),
            album: t.album.clone(),
            duration_ms: t.duration_ms,
        }
    }

    fn signature(&self) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.artist, self.title, self.album, self.duration_ms
        )
    }
}

/// 一首取到的歌词:原文(可能带时间戳)+ 是否带同步时间轴。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLyric {
    pub lrc: String,
    pub synced: bool,
}

// ── 纯函数:标题清洗 / 归一化 / 打分(全部可单测) ─────────────────

/// 去掉音轨号与宣传噪声,但保留 `(Taylor's Version)` 这类区分版本的括注。
pub fn clean_title(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    s = strip_track_number(&s);
    s = strip_brackets_with(&s, &["official", "video", "audio", "lyric", "mv", "live", "remix"]);
    s = strip_feat(&s);
    collapse_spaces(&s)
}

fn strip_track_number(s: &str) -> String {
    let t = s.trim_start();
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 3 {
        return s.to_string();
    }
    let rest = &t[digits.len()..];
    let rest = rest.trim_start();
    match rest.chars().next() {
        Some('.' | '-' | '_' | ')') => rest[1..].trim_start().to_string(),
        _ => s.to_string(),
    }
}

fn strip_brackets_with(s: &str, needles: &[&str]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        match rest[open..].find(']') {
            Some(close) => {
                let inner = &rest[open + 1..open + close];
                let lower = inner.to_lowercase();
                if needles.iter().any(|n| lower.contains(n)) {
                    out.push(' ');
                } else {
                    out.push_str(&rest[open..=open + close]);
                }
                rest = &rest[open + close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_feat(s: &str) -> String {
    let lower = s.to_lowercase();
    for marker in [" - feat", " – feat", " - ft.", " – ft.", " (feat", " [feat"] {
        if let Some(i) = lower.find(marker) {
            return s[..i].trim_end().to_string();
        }
    }
    s.to_string()
}

fn collapse_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `/api/get` 的第二次机会:`(Remastered)`、`- Live` 这类后缀常常本地有、LRCLib 没有。
pub fn alternate_titles(title: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        let s = collapse_spaces(&s);
        if !s.is_empty() && s != title && !out.contains(&s) {
            out.push(s);
        }
    };
    let no_brackets = {
        let mut t = title.to_string();
        while let (Some(a), Some(b)) = (t.find('('), t.find(')')) {
            if a < b {
                t.replace_range(a..=b, " ");
            } else {
                break;
            }
        }
        while let (Some(a), Some(b)) = (t.find('['), t.find(']')) {
            if a < b {
                t.replace_range(a..=b, " ");
            } else {
                break;
            }
        }
        t
    };
    let mut trimmed = no_brackets.clone();
    let lower = trimmed.to_lowercase();
    for marker in [" - live", " – live", " - remix", " - remaster", " - instrumental", " - acoustic"] {
        if let Some(i) = lower.find(marker) {
            trimmed.truncate(i);
        }
    }
    add(trimmed);
    add(no_brackets);
    out.truncate(2);
    out
}

/// 艺人字段里的多艺人写法:`A / B`、`A; B`、`A feat. B`。
pub fn split_artists(raw: &str) -> Vec<String> {
    raw.split(['/', ';', '、', '&'])
        .flat_map(|p| p.split(" feat.").flat_map(|q| q.split(" ft.")))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn primary_artist(raw: &str) -> String {
    split_artists(raw).into_iter().next().unwrap_or_default()
}

/// 归一化:NFKC 力度太重的依赖不引,这里只做大小写 + 标点折叠。
pub fn normalize_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let mapped = match ch {
            '“' | '”' | '‘' | '’' => ' ',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        };
        out.extend(mapped.to_lowercase());
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_s: f64,
    pub synced: bool,
}

/// 标题 45 / 艺人 25 / 专辑 8 / 时长 12 / 同步轴 10,错配扣分。
pub fn score_candidate(cand: &Candidate, q: &LyricQuery) -> i32 {
    let want_title = normalize_key(&clean_title(&q.title));
    let got_title = normalize_key(&clean_title(&cand.title));
    if want_title.is_empty() || got_title.is_empty() {
        return 0;
    }
    let mut score = 0;
    if got_title == want_title {
        score += 45;
    } else if got_title.contains(&want_title) || want_title.contains(&got_title) {
        score += 30;
    } else {
        let a: HashSet<&str> = want_title.split(' ').filter(|s| !s.is_empty()).collect();
        let shared = got_title
            .split(' ')
            .filter(|w| a.contains(w))
            .count();
        if shared == 0 {
            return 0;
        }
        score += (20 * shared) as i32 / a.len().max(1) as i32;
    }

    let want_artist = normalize_key(&q.artist);
    let got_artist = normalize_key(&cand.artist);
    if !want_artist.is_empty() && !got_artist.is_empty() {
        if got_artist == want_artist {
            score += 25;
        } else if got_artist.contains(&want_artist) || want_artist.contains(&got_artist) {
            score += 18;
        } else if split_artists(&q.artist)
            .iter()
            .map(|n| normalize_key(n))
            .any(|n| !n.is_empty() && (got_artist.contains(&n) || n.contains(&got_artist)))
        {
            score += 10;
        } else {
            score -= 8;
        }
    }

    let want_album = normalize_key(&q.album);
    let got_album = normalize_key(&cand.album);
    if !want_album.is_empty() && !got_album.is_empty() {
        if got_album == want_album || got_album.contains(&want_album) {
            score += 8;
        }
    }

    if q.duration_ms > 0 && cand.duration_s > 0.0 {
        let want_s = q.duration_ms as f64 / 1000.0;
        let diff = (cand.duration_s - want_s).abs();
        if diff <= 2.0 {
            score += 12;
        } else if diff <= 5.0 {
            score += 6;
        } else if diff > 20.0 {
            score -= 6;
        }
    }
    if cand.synced {
        score += 10;
    }
    score
}

/// 百分号编码:只保留 RFC 3986 的非保留字符,中文全部转义。
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ── 缓存 ──────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
struct CacheEntry {
    fetched_at: u64,
    lrc: Option<String>,
    synced: bool,
}

#[derive(Debug, Clone)]
pub struct Cache {
    dir: PathBuf,
    ttl: Duration,
}

impl Cache {
    pub fn new(dir: PathBuf, ttl: Duration) -> Self {
        Self { dir, ttl }
    }

    fn file(&self, q: &LyricQuery) -> PathBuf {
        self.dir.join(format!("{:016x}.json", fnv1a(&q.signature())))
    }

    pub fn read(&self, q: &LyricQuery) -> Option<Option<RawLyric>> {
        if self.ttl.is_zero() {
            return None;
        }
        let text = std::fs::read_to_string(self.file(q)).ok()?;
        let entry: CacheEntry = serde_json::from_str(&text).ok()?;
        let now = unix_now();
        if now.saturating_sub(entry.fetched_at) > self.ttl.as_secs() {
            return None;
        }
        Some(entry.lrc.map(|lrc| RawLyric {
            lrc,
            synced: entry.synced,
        }))
    }

    pub fn write(&self, q: &LyricQuery, hit: &Option<RawLyric>) {
        if self.ttl.is_zero() {
            return;
        }
        let entry = CacheEntry {
            fetched_at: unix_now(),
            lrc: hit.as_ref().map(|h| h.lrc.clone()),
            synced: hit.as_ref().map(|h| h.synced).unwrap_or(false),
        };
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        if let Ok(text) = serde_json::to_string(&entry) {
            let _ = std::fs::write(self.file(q), text);
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fnv1a(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

// ── 客户端 ────────────────────────────────────────────────────

#[derive(Clone)]
pub struct LrclibProvider {
    endpoint: String,
    timeout: Duration,
    cache: Option<Cache>,
    /// 用系统根证书构造的 TLS 配置;构造失败时退回 ureq 默认值。
    tls: Option<Arc<rustls::ClientConfig>>,
}

impl std::fmt::Debug for LrclibProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LrclibProvider")
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .field("cache", &self.cache)
            .finish()
    }
}

/// 系统信任库里的根证书 + 抓包里常见的自签中间证书,只能靠系统库。
fn system_tls() -> Option<Arc<rustls::ClientConfig>> {
    // rustls 0.23.48 起 ring::default_provider 被标记过时(缺后量子算法);
    // 这里只跑 LRCLib 的普通 TLS,显式取默认 provider 就够,不必引入 aws-lc-rs。
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let result = rustls_native_certs::load_native_certs();
    if result.certs.is_empty() {
        tracing::debug!("读不到系统根证书,回退到内置根证书");
        return None;
    }
    let mut roots = rustls::RootCertStore::empty();
    let mut added = 0usize;
    for cert in result.certs {
        if roots.add(cert).is_ok() {
            added += 1;
        }
    }
    if added == 0 {
        return None;
    }
    Some(Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

impl Default for LrclibProvider {
    fn default() -> Self {
        Self::new(DEFAULT_ENDPOINT)
    }
}

impl LrclibProvider {
    pub fn new(endpoint: &str) -> Self {
        Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            timeout: DEFAULT_TIMEOUT,
            cache: None,
            tls: system_tls(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_cache(mut self, dir: PathBuf, ttl: Duration) -> Self {
        self.cache = Some(Cache::new(dir, ttl));
        self
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// 取词主入口:缓存 → `/api/get` 多次尝试 → `/api/search` 打分。
    pub fn fetch(&self, q: &LyricQuery) -> Option<RawLyric> {
        if let Some(cache) = &self.cache {
            if let Some(hit) = cache.read(q) {
                tracing::debug!("LRCLib 缓存命中:{q:?}");
                return hit;
            }
        }
        // 公共接口偶发 5xx/超时:重试一次再放弃,但绝不把失败写进缓存。
        for attempt in 0..2u32 {
            let mut network_error = false;
            let exact = self.exact_match(q).inspect_err(|err| {
                network_error = true;
                tracing::warn!("LRCLib /api/get 失败:{err:#}");
            });
            let hit = match exact {
                Ok(hit) => hit,
                Err(_) => None,
            };
            let hit = match hit {
                Some(hit) => Some(hit),
                None if network_error => None,
                None => self
                    .search_fallback(q)
                    .inspect_err(|err| tracing::warn!("LRCLib /api/search 失败:{err:#}"))
                    .ok()
                    .flatten(),
            };
            if !network_error {
                if let Some(cache) = &self.cache {
                    cache.write(q, &hit);
                }
                return hit;
            }
            if attempt == 0 {
                std::thread::sleep(Duration::from_millis(600));
            }
        }
        None
    }

    fn exact_match(&self, q: &LyricQuery) -> Result<Option<RawLyric>> {
        if q.artist.is_empty() || q.title.is_empty() {
            return Ok(None);
        }
        // 专辑名经常是合辑名,丢掉它命中率最高;时长也留一次不带的机会。
        let mut attempts: Vec<(String, String, u64)> =
            vec![(q.title.clone(), q.album.clone(), q.duration_ms)];
        if !q.album.is_empty() {
            attempts.push((q.title.clone(), String::new(), q.duration_ms));
        }
        attempts.push((q.title.clone(), String::new(), 0));
        for alt in alternate_titles(&q.title) {
            attempts.push((alt, String::new(), 0));
        }

        let mut seen: HashSet<String> = HashSet::new();
        for (title, album, dur) in attempts {
            if !seen.insert(format!("{title}\u{1f}{album}\u{1f}{dur}")) {
                continue;
            }
            let mut url = format!(
                "{}/api/get?artist_name={}&track_name={}",
                self.endpoint,
                url_encode(&q.artist),
                url_encode(&title)
            );
            if !album.is_empty() {
                url.push_str(&format!("&album_name={}", url_encode(&album)));
            }
            if dur > 0 {
                url.push_str(&format!("&duration={}", dur / 1000));
            }
            let Some(json) = self.get_json(&url)? else {
                continue;
            };
            let Some(hit) = json_to_lyric(&json, q.duration_ms) else {
                continue;
            };
            let cand = Candidate {
                title: str_field(&json, "trackName"),
                artist: str_field(&json, "artistName"),
                album: str_field(&json, "albumName"),
                duration_s: json
                    .get("duration")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                synced: hit.synced,
            };
            if score_candidate(&cand, q) >= MIN_SCORE {
                return Ok(Some(hit));
            }
        }
        Ok(None)
    }

    fn search_fallback(&self, q: &LyricQuery) -> Result<Option<RawLyric>> {
        if q.title.is_empty() {
            return Ok(None);
        }
        let mut urls: Vec<String> = Vec::new();
        let mut push = |params: Vec<(&str, String)>| {
            let mut url = format!("{}/api/search?", self.endpoint);
            let mut first = true;
            for (k, v) in params {
                if v.trim().is_empty() {
                    continue;
                }
                if !first {
                    url.push('&');
                }
                first = false;
                url.push_str(&format!("{}={}", k, url_encode(v.trim())));
            }
            if !urls.contains(&url) {
                urls.push(url);
            }
        };
        let combined = format!("{} {}", q.title, q.artist);
        push(vec![("q", combined)]);
        push(vec![("q", q.title.clone())]);
        push(vec![
            ("track_name", q.title.clone()),
            ("artist_name", q.artist.clone()),
        ]);
        for alt in alternate_titles(&q.title) {
            push(vec![("track_name", alt), ("artist_name", q.artist.clone())]);
        }

        let mut best: Option<(i32, RawLyric)> = None;
        for url in urls {
            let Some(json) = self.get_json(&url)? else {
                continue;
            };
            let Some(items) = json.as_array() else { continue };
            for item in items.iter().take(12) {
                let Some(hit) = json_to_lyric(item, q.duration_ms) else {
                    continue;
                };
                let cand = Candidate {
                    title: str_field(item, "trackName"),
                    artist: str_field(item, "artistName"),
                    album: str_field(item, "albumName"),
                    duration_s: item
                        .get("duration")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    synced: hit.synced,
                };
                let score = score_candidate(&cand, q);
                if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best = Some((score, hit));
                }
            }
            if best.as_ref().map(|(s, _)| *s >= 60).unwrap_or(false) {
                break;
            }
        }
        Ok(best.filter(|(s, _)| *s >= MIN_SCORE).map(|(_, h)| h))
    }

    /// `Ok(None)` 表示确定的 400/404 未命中;`Err` 表示网络/TLS 层失败(不该缓存)。
    fn get_json(&self, url: &str) -> Result<Option<Value>> {
        let mut builder = ureq::AgentBuilder::new()
            .timeout(self.timeout)
            .user_agent(USER_AGENT);
        if let Some(tls) = &self.tls {
            builder = builder.tls_config(tls.clone());
        }
        let agent = builder.build();
        match agent.get(url).set("Accept", "application/json").call() {
            Ok(resp) => Ok(Some(
                resp.into_json::<Value>()
                    .map_err(|e| anyhow::anyhow!("LRCLib 返回非法 JSON:{e}"))?,
            )),
            Err(ureq::Error::Status(400 | 404, _)) => Ok(None),
            Err(ureq::Error::Status(code, _)) => {
                anyhow::bail!("LRCLib answered {code}")
            }
            Err(err) => anyhow::bail!("LRCLib request failed: {err}"),
        }
    }
}

fn str_field(json: &Value, key: &str) -> String {
    json.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `syncedLyrics` 优先,其次 `plainLyrics`(按整首时长铺开时间轴)。
fn json_to_lyric(json: &Value, duration_ms: u64) -> Option<RawLyric> {
    if json.get("instrumental").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let synced = json
        .get("syncedLyrics")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !synced.is_empty() {
        return Some(RawLyric {
            lrc: synced.to_string(),
            synced: true,
        });
    }
    let plain = json
        .get("plainLyrics")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if plain.is_empty() {
        return None;
    }
    Some(RawLyric {
        lrc: super::plain_to_lrc(plain, duration_ms),
        synced: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(artist: &str, title: &str, album: &str, secs: u64) -> LyricQuery {
        LyricQuery {
            artist: artist.into(),
            title: title.into(),
            album: album.into(),
            duration_ms: secs * 1000,
        }
    }

    #[test]
    fn clean_title_strips_noise_but_keeps_version_notes() {
        assert_eq!(clean_title("05. Yellow"), "Yellow");
        assert_eq!(clean_title("Yellow [Official Video]"), "Yellow");
        assert_eq!(clean_title("Yellow - feat. Someone"), "Yellow");
        assert_eq!(clean_title("Yellow (Taylor's Version)"), "Yellow (Taylor's Version)");
        assert_eq!(clean_title("76.マリーゴールド"), "マリーゴールド");
    }

    #[test]
    fn alternate_titles_drop_brackets_and_live_suffix() {
        let alts = alternate_titles("Yellow (Remastered 2011)");
        assert!(alts.contains(&"Yellow".to_string()), "{alts:?}");
        let alts = alternate_titles("Yellow - Live");
        assert!(alts.contains(&"Yellow".to_string()), "{alts:?}");
        assert!(alternate_titles("Yellow").is_empty());
    }

    #[test]
    fn artists_split_and_primary() {
        assert_eq!(split_artists("A / B"), vec!["A", "B"]);
        assert_eq!(primary_artist("不才 / 灰澈"), "不才");
        assert_eq!(primary_artist(""), "");
    }

    #[test]
    fn exact_title_scores_high_wrong_title_scores_zero() {
        let q = q("Coldplay", "Yellow", "Parachutes", 267);
        let good = Candidate {
            title: "Yellow".into(),
            artist: "Coldplay".into(),
            album: "Parachutes".into(),
            duration_s: 266.0,
            synced: true,
        };
        assert!(score_candidate(&good, &q) >= 90);

        let wrong = Candidate {
            title: "Clocks".into(),
            artist: "Coldplay".into(),
            album: "A Rush of Blood".into(),
            duration_s: 300.0,
            synced: true,
        };
        assert_eq!(score_candidate(&wrong, &q), 0);

        let long_other = Candidate {
            title: "Yellow".into(),
            artist: "Some Cover Band".into(),
            album: String::new(),
            duration_s: 400.0,
            synced: false,
        };
        assert!(score_candidate(&long_other, &q) < MIN_SCORE);
    }

    #[test]
    fn url_encode_handles_chinese() {
        assert_eq!(url_encode("Yellow"), "Yellow");
        assert_eq!(url_encode("夜航星"), "%E5%A4%9C%E8%88%AA%E6%98%9F");
        assert_eq!(url_encode("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn cache_round_trip_in_temp_dir() {
        let dir = std::env::temp_dir().join(format!("mu-lyrics-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = Cache::new(dir.clone(), Duration::from_secs(3600));
        let q = q("Coldplay", "Yellow", "", 267);
        assert!(cache.read(&q).is_none());

        let hit = Some(RawLyric {
            lrc: "[00:01.00]hi".into(),
            synced: true,
        });
        cache.write(&q, &hit);
        assert_eq!(cache.read(&q).unwrap(), hit);

        cache.write(&q, &None);
        assert_eq!(cache.read(&q), Some(None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_ttl_disables_cache() {
        let dir = std::env::temp_dir().join(format!("mu-lyrics-nocache-{}", std::process::id()));
        let cache = Cache::new(dir, Duration::ZERO);
        let q = q("a", "b", "", 0);
        cache.write(&q, &Some(RawLyric { lrc: "x".into(), synced: false }));
        assert!(cache.read(&q).is_none());
    }
}