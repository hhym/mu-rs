//! 播放列表读写。原版为 m3u / ttpl / wpl / xspf / iTunes XML 各写一个解析插件,
//! 这里用同一套 `PlaylistFile` 抽象:解析只负责"给出相对路径列表",路径解析统一在这里做。

use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum PlaylistError {
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("解析失败: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistFormat {
    M3u,
    Xspf,
    Wpl,
    /// iTunes / Music 导出的 `Library.xml`(plist 格式)。
    Itunes,
    /// Tag&Rename 的 `.ttpl`。
    Ttpl,
}

impl PlaylistFormat {
    pub fn from_extension(path: &Path) -> Option<Self> {
        match path
            .extension()?
            .to_string_lossy()
            .to_lowercase()
            .as_str()
        {
            "m3u" | "m3u8" => Some(Self::M3u),
            "xspf" => Some(Self::Xspf),
            "wpl" => Some(Self::Wpl),
            "ttpl" => Some(Self::Ttpl),
            // `.xml` 在这个场景里只可能是 iTunes 的 Library.xml。
            "xml" => Some(Self::Itunes),
            _ => None,
        }
    }
}

/// 读到的是"原始条目":可能带 #EXTINF 时长信息,也可能是绝对/相对路径。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub title: Option<String>,
    pub duration_secs: Option<u32>,
}

pub struct PlaylistFile {
    pub name: String,
    pub entries: Vec<Entry>,
}

/// 自动识别格式并解析;返回的路径已按播放列表所在目录解析为绝对路径。
pub fn read(path: &Path) -> Result<PlaylistFile, PlaylistError> {
    let format = PlaylistFormat::from_extension(path)
        .ok_or_else(|| PlaylistError::Parse(format!("不支持的播放列表后缀: {}", path.display())))?;
    // 播放列表常是 GBK 或带 BOM 的 UTF-8,统一走编码嗅探。
    let text = crate::text::decode_bytes(&std::fs::read(path)?);
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let raw = match format {
        PlaylistFormat::M3u => parse_m3u(&text),
        PlaylistFormat::Xspf => parse_xspf(&text)?,
        PlaylistFormat::Wpl => parse_wpl(&text)?,
        PlaylistFormat::Itunes => parse_itunes_xml(&text)?,
        PlaylistFormat::Ttpl => parse_ttpl(&text)?,
    };
    Ok(PlaylistFile {
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名列表".into()),
        entries: raw
            .into_iter()
            .map(|mut e| {
                if e.path.is_relative() {
                    e.path = base.join(&e.path);
                }
                e
            })
            .collect(),
    })
}

pub fn parse_m3u(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut pending: Option<Entry> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            // #EXTINF:245,不才 - 夜航星
            let (dur, title) = rest.split_once(',').unwrap_or((rest, ""));
            let duration_secs = dur.trim().parse::<f64>().ok().map(|d| d as u32);
            pending = Some(Entry {
                path: PathBuf::new(),
                title: (!title.trim().is_empty()).then(|| title.trim().to_string()),
                duration_secs,
            });
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let mut entry = pending.take().unwrap_or(Entry {
            path: PathBuf::new(),
            title: None,
            duration_secs: None,
        });
        entry.path = PathBuf::from(line);
        out.push(entry);
    }
    out
}

pub fn parse_xspf(text: &str) -> Result<Vec<Entry>, PlaylistError> {
    let doc = roxmltree::Document::parse(text)
        .map_err(|e| PlaylistError::Parse(format!("XSPF XML 无效: {e}")))?;
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("track")) {
        let mut entry = Entry {
            path: PathBuf::new(),
            title: None,
            duration_secs: None,
        };
        for child in node.children().filter(|n| n.is_element()) {
            if child.has_tag_name("location") {
                // XSPF 的 location 是 file:// URI,宽松处理:去掉 scheme 即可。
                let loc = child.text().unwrap_or("").trim();
                entry.path = PathBuf::from(
                    loc.strip_prefix("file://").unwrap_or(loc),
                );
            } else if child.has_tag_name("title") {
                entry.title = child.text().map(|s| s.trim().to_string());
            } else if child.has_tag_name("duration") {
                // XSPF 的 duration 单位是毫秒。
                entry.duration_secs = child
                    .text()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .map(|ms| (ms / 1000) as u32);
            }
        }
        if !entry.path.as_os_str().is_empty() {
            out.push(entry);
        }
    }
    Ok(out)
}

pub fn parse_wpl(text: &str) -> Result<Vec<Entry>, PlaylistError> {
    let doc = roxmltree::Document::parse(text)
        .map_err(|e| PlaylistError::Parse(format!("WPL XML 无效: {e}")))?;
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("media")) {
        if let Some(src) = node.attribute("src") {
            out.push(Entry {
                path: PathBuf::from(src),
                title: None,
                duration_secs: None,
            });
        }
    }
    Ok(out)
}

/// 导出为 m3u8(UTF-8),路径写成绝对路径,便于被其它播放器直接打开。
/// iTunes `Library.xml`:plist 里一串 `<key>Name</key><string>…</string>` 后面紧跟
/// `<key>Location</key><string>file://…</string>`。只关心这两项(加上 `Total Time`)。
pub fn parse_itunes_xml(text: &str) -> Result<Vec<Entry>, PlaylistError> {
    let doc = roxmltree::Document::parse(text)
        .map_err(|e| PlaylistError::Parse(format!("iTunes XML 解析失败: {e}")))?;
    let mut entries = Vec::new();
    let mut name: Option<String> = None;
    let mut total_ms: Option<u32> = None;

    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() != "key" {
            continue;
        }
        let key = node.text().unwrap_or("").trim();
        let Some(value) = node.next_sibling_element() else {
            continue;
        };
        let text_of = || value.text().unwrap_or("").trim().to_string();
        match key {
            "Name" => name = Some(text_of()),
            "Total Time" => total_ms = text_of().parse::<u64>().ok().map(|ms| (ms / 1000) as u32),
            "Location" => {
                let Some(path) = file_url_to_path(&text_of()) else {
                    continue;
                };
                entries.push(Entry {
                    path,
                    title: name.take(),
                    duration_secs: total_ms.take(),
                });
            }
            _ => {}
        }
    }
    Ok(entries)
}

/// Tag&Rename 的 `.ttpl`:每个 `<Song>` 一个条目。
pub fn parse_ttpl(text: &str) -> Result<Vec<Entry>, PlaylistError> {
    let doc = roxmltree::Document::parse(text)
        .map_err(|e| PlaylistError::Parse(format!("ttpl 解析失败: {e}")))?;
    let mut entries = Vec::new();
    for song in doc.descendants().filter(|n| {
        n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Song")
    }) {
        let child = |name: &str| {
            song.children()
                .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case(name))
                .and_then(|c| c.text())
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
        };
        let Some(path) = child("FileName").or_else(|| child("Filename")) else {
            continue;
        };
        entries.push(Entry {
            path: PathBuf::from(path),
            title: child("Title"),
            duration_secs: child("Duration").and_then(|d| d.parse::<f64>().ok()).map(|d| d as u32),
        });
    }
    Ok(entries)
}

/// `file:///C:/x/a.mp3` / `file://localhost/x/a.mp3` → 本地路径,含 %XX 解码。
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    // Windows 上是 `/C:/…`,去掉前导斜杠。
    let trimmed = decoded
        .strip_prefix('/')
        .filter(|r| r.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(&decoded);
    Some(PathBuf::from(trimmed))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn write_m3u(path: &Path, tracks: &[crate::model::Track]) -> Result<(), PlaylistError> {
    let mut text = String::from("#EXTM3U\n");
    for t in tracks {
        text.push_str(&format!(
            "#EXTINF:{},{}\n{}\n",
            t.duration_ms / 1000,
            if t.artist.is_empty() {
                t.title.clone()
            } else {
                format!("{} - {}", t.artist, t.title)
            },
            t.path.display()
        ));
    }
    std::fs::write(path, text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itunes_xml_reads_location_and_total_time() {
        let src = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>Tracks</key><dict>
    <key>1</key><dict>
      <key>Name</key><string>夜航星</string>
      <key>Total Time</key><integer>72000</integer>
      <key>Location</key><string>file:///home/me/Music/%E5%A4%9C%E8%88%AA%E6%98%9F.mp3</string>
    </dict>
    <key>2</key><dict>
      <key>Name</key><string>Yellow</string>
      <key>Total Time</key><integer>266000</integer>
      <key>Location</key><string>file://localhost/C:/Music/Yellow.mp3</string>
    </dict>
  </dict>
</dict></plist>"#;
        let entries = parse_itunes_xml(src).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title.as_deref(), Some("夜航星"));
        assert_eq!(entries[0].duration_secs, Some(72));
        // %XX 要解码,否则中文文件名永远打不开。
        assert!(entries[0].path.to_string_lossy().contains("夜航星.mp3"));
        // Windows 的 file:///C:/… 去掉前导斜杠。
        assert_eq!(entries[1].path, PathBuf::from("C:/Music/Yellow.mp3"));
    }

    #[test]
    fn ttpl_reads_song_entries() {
        let src = r#"<?xml version="1.0"?>
<Playlist>
  <Song><FileName>/music/a.mp3</FileName><Title>星间叙事</Title><Duration>9.5</Duration></Song>
  <Song><FileName>/music/b.flac</FileName><Title>旧磁带</Title></Song>
  <Song><Title>没有文件名,应跳过</Title></Song>
</Playlist>"#;
        let entries = parse_ttpl(src).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title.as_deref(), Some("星间叙事"));
        assert_eq!(entries[0].duration_secs, Some(9));
        assert_eq!(entries[1].title.as_deref(), Some("旧磁带"));
    }

    #[test]
    fn format_from_extension_covers_new_ones() {
        assert_eq!(
            PlaylistFormat::from_extension(Path::new("Library.xml")),
            Some(PlaylistFormat::Itunes)
        );
        assert_eq!(
            PlaylistFormat::from_extension(Path::new("list.TTPL")),
            Some(PlaylistFormat::Ttpl)
        );
    }

    #[test]
    fn m3u_keeps_extinf_metadata() {
        let src = "#EXTM3U\n#EXTINF:245,不才 - 夜航星\n/music/night.flac\n\n#EXTINF:12,短曲\nrel.mp3\n";
        let entries = parse_m3u(src);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].duration_secs, Some(245));
        assert_eq!(entries[0].title.as_deref(), Some("不才 - 夜航星"));
        assert_eq!(entries[1].path, PathBuf::from("rel.mp3"));
    }

    #[test]
    fn xspf_reads_location_title_duration() {
        let src = r#"<?xml version="1.0"?>
        <playlist version="1" xmlns="http://xspf.org/ns/0/">
          <trackList>
            <track><location>file:///m/a.flac</location><title>A</title><duration>185000</duration></track>
          </trackList>
        </playlist>"#;
        let e = parse_xspf(src).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].path, PathBuf::from("/m/a.flac"));
        assert_eq!(e[0].duration_secs, Some(185));
    }

    #[test]
    fn wpl_reads_media_src() {
        let src = r#"<smil><body><seq><media src="C:\m\a.mp3"/></seq></body></smil>"#;
        assert_eq!(parse_wpl(src).unwrap()[0].path, PathBuf::from(r"C:\m\a.mp3"));
    }

    #[test]
    fn extension_detection() {
        assert_eq!(
            PlaylistFormat::from_extension(Path::new("a.M3U8")),
            Some(PlaylistFormat::M3u)
        );
        assert_eq!(PlaylistFormat::from_extension(Path::new("a.jpg")), None);
    }
}