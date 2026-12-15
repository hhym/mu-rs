//! LRC 歌词解析与时间轴定位。原版靠五个在线 provider 抓歌词,这里只保留解析与同步核心,
//! provider 属于插件层(见 ARCHITECTURE.md 的 plugin trait),不放进 core。

use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub at: Duration,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Lyrics {
    /// 按时间升序,可直接二分查找。
    pub lines: Vec<LyricLine>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub offset: i64,
}

impl Lyrics {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// 当前时刻应显示的歌词下标。返回 `None` 表示还没唱到第一句。
    pub fn index_at(&self, pos: Duration) -> Option<usize> {
        if self.lines.is_empty() {
            return None;
        }
        let adjusted = pos.as_millis() as i64 - self.offset;
        if adjusted < 0 {
            return None;
        }
        let ms = adjusted as u64;
        match self.lines.binary_search_by_key(&ms, |l| l.at.as_millis() as u64) {
            Ok(i) => Some(i),
            Err(0) => None,
            Err(i) => Some(i - 1),
        }
    }

    pub fn line_at(&self, pos: Duration) -> Option<&LyricLine> {
        self.index_at(pos).map(|i| &self.lines[i])
    }

    /// 给 UI 用的滚动窗口:高亮行尽量居中,两端自动收窄。
    ///
    /// 界面不必自己算滚动偏移,只要用 `context` 行上下文重画一块固定高度即可。
    pub fn window(&self, pos: Duration, context: usize) -> LyricWindow {
        let active = self.index_at(pos);
        let total = self.lines.len();
        if total == 0 {
            return LyricWindow::default();
        }
        let focus = active.unwrap_or(0);
        let start = focus.saturating_sub(context);
        let end = (focus + context + 1).min(total);
        LyricWindow {
            lines: self.lines[start..end]
                .iter()
                .map(|l| l.text.clone())
                .collect(),
            active: active.map(|a| a - start),
        }
    }
}

/// `Lyrics::window` 的结果:`active` 是 `lines` 内的相对下标。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricWindow {
    pub lines: Vec<String>,
    pub active: Option<usize>,
}

/// 解析 LRC。支持 `[mm:ss.xx]`、`[mm:ss:xx]`、一行多时间戳、以及 `[ar:]/[ti:]/[offset:]` 元信息标签。
pub fn parse_lrc(text: &str) -> Lyrics {
    let mut lyrics = Lyrics::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut stamps: Vec<Duration> = Vec::new();
        let mut rest = line;
        // 逐段剥离行首的 [..] 标签。
        loop {
            if !rest.starts_with('[') {
                break;
            }
            let Some(end) = rest.find(']') else { break };
            let tag = &rest[1..end];
            if let Some(d) = parse_timestamp(tag) {
                stamps.push(d);
            } else if let Some(v) = tag.strip_prefix("ar:") {
                lyrics.artist = Some(v.trim().to_string());
            } else if let Some(v) = tag.strip_prefix("ti:") {
                lyrics.title = Some(v.trim().to_string());
            } else if let Some(v) = tag.strip_prefix("offset:") {
                if let Ok(n) = v.trim().parse::<i64>() {
                    lyrics.offset = n;
                }
            }
            rest = &rest[end + 1..];
        }
        let content = rest.trim();
        if stamps.is_empty() || content.is_empty() {
            continue;
        }
        for at in stamps {
            lyrics.lines.push(LyricLine {
                at,
                text: content.to_string(),
            });
        }
    }
    lyrics.lines.sort_by_key(|l| l.at);
    lyrics
}

fn parse_timestamp(tag: &str) -> Option<Duration> {
    let (mm, rest) = tag.split_once(':')?;
    let minutes: u64 = mm.trim().parse().ok()?;
    // 秒与毫秒既可能是 "12.34" 也可能是 "12:34"
    let (sec_str, frac_str) = match rest.split_once(['.', ':']) {
        Some((s, f)) => (s, Some(f)),
        None => (rest, None),
    };
    let seconds: u64 = sec_str.trim().parse().ok()?;
    let frac: u64 = match frac_str {
        Some(f) => {
            let f = f.trim();
            if f.is_empty() {
                0
            } else {
                // "5" 表示 500ms,两位是 10ms 单位
                let padded = format!("{f:0<3}");
                padded[..3].parse().unwrap_or(0)
            }
        }
        None => 0,
    };
    Some(Duration::from_millis(minutes * 60_000 + seconds * 1_000 + frac))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "[ti:夜航星]\n[ar:不才]\n[offset:0]\n[00:12.50]第一句\n[00:20.00][01:05.00]重复句\n";

    #[test]
    fn parses_meta_and_multiple_stamps() {
        let l = parse_lrc(SRC);
        assert_eq!(l.title.as_deref(), Some("夜航星"));
        assert_eq!(l.artist.as_deref(), Some("不才"));
        assert_eq!(l.lines.len(), 3);
        assert_eq!(l.lines[0].at, Duration::from_millis(12_500));
        assert_eq!(l.lines[2].at, Duration::from_millis(65_000));
    }

    #[test]
    fn index_at_tracks_playhead() {
        let l = parse_lrc(SRC);
        assert_eq!(l.index_at(Duration::from_secs(5)), None);
        assert_eq!(l.line_at(Duration::from_secs(13)).unwrap().text, "第一句");
        assert_eq!(l.line_at(Duration::from_secs(40)).unwrap().text, "重复句");
    }

    #[test]
    fn offset_shifts_timeline() {
        let l = parse_lrc("[offset:500]\n[00:01.00]x\n");
        assert_eq!(l.index_at(Duration::from_millis(1200)), None); // 1.2s - 0.5s = 0.7s < 1s
        assert!(l.index_at(Duration::from_millis(1600)).is_some());
    }

    #[test]
    fn ignores_broken_lines() {
        let l = parse_lrc("纯文本\n[00:xx]坏时间\n[00:03.00]好\n");
        assert_eq!(l.lines.len(), 1);
    }

    #[test]
    fn window_centres_active_line_and_clamps_at_edges() {
        let mut src = String::new();
        for i in 0..20 {
            src.push_str(&format!("[{:02}:{:02}.00]第{i}句\n", i / 60, i % 60));
        }
        let l = parse_lrc(&src);

        // 中间:10s 落在第 10 句,上下文 4 行 → 9 行,高亮在第 4 位。
        let w = l.window(Duration::from_secs(10), 4);
        assert_eq!(w.lines.len(), 9);
        assert_eq!(w.lines[0], "第6句");
        assert_eq!(w.active, Some(4));
        assert_eq!(w.lines[w.active.unwrap()], "第10句");

        // 开头:左侧放不下 4 行,窗口从第 0 句开始,高亮跟着贴边。
        let w = l.window(Duration::from_secs(1), 4);
        assert_eq!(w.lines[0], "第0句");
        assert_eq!(w.lines.len(), 6);
        assert_eq!(w.active, Some(1));

        // 第 0 句就在 0 秒:一开播就算在高亮第一句。
        let w = l.window(Duration::from_secs(0), 4);
        assert_eq!(w.active, Some(0));
        assert_eq!(w.lines.len(), 5);

        // 真正"还没唱到第一句"的曲子:显示最前几句,但不高亮。
        let late = parse_lrc("[00:02.00]a\n[00:03.00]b\n");
        let w = late.window(Duration::from_millis(500), 4);
        assert_eq!(w.active, None);
        assert_eq!(w.lines.len(), 2);

        // 结尾:右侧收窄。
        let w = l.window(Duration::from_secs(19), 4);
        assert_eq!(w.lines.len(), 5);
        assert_eq!(w.active, Some(4));
    }

    #[test]
    fn empty_lyrics_window_is_empty() {
        let l = parse_lrc("");
        let w = l.window(Duration::from_secs(3), 4);
        assert!(w.lines.is_empty());
        assert_eq!(w.active, None);
    }
}