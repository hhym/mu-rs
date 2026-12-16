//! 专辑封面:优先读音频文件里的内嵌图,其次同目录的 `cover/folder/front.*`。
//!
//! UI 只吃一个磁盘路径(Slint 的 `Image` 从文件加载),所以这里负责把字节落到
//! 缓存目录,并用 `(路径, mtime, 大小)` 派生文件名,曲目被替换后不会读到旧图。

use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// 一张封面:原始字节 + 建议扩展名(刻意不解析图片本身)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cover {
    pub bytes: Vec<u8>,
    pub ext: &'static str,
}

/// 常见的封面文件名(比较时统一转小写)。
const COVER_NAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.jpeg",
    "front.png",
    "album.jpg",
    "albumart.jpg",
];

/// 内嵌封面;优先标成 `FrontCover` 的那张,没有就取第一张。
pub fn embedded_cover(audio: &Path) -> Option<Cover> {
    let tagged = lofty::probe::Probe::open(audio).ok()?.read().ok()?;
    let tags: Vec<_> = tagged.tags().iter().collect();
    let mut first: Option<Cover> = None;
    for tag in tags {
        for pic in tag.pictures() {
            let cover = Cover {
                bytes: pic.data().to_vec(),
                ext: ext_of(pic.mime_type(), pic.data()),
            };
            if cover.bytes.is_empty() {
                continue;
            }
            if pic.pic_type() == PictureType::CoverFront {
                return Some(cover);
            }
            first.get_or_insert(cover);
        }
    }
    first
}

/// 同目录 `cover.* / folder.* / front.* / album.*`(大小写不敏感)。
pub fn folder_cover(dir: &Path) -> Option<Cover> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !COVER_NAMES.contains(&name.as_str()) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(entry.path()) {
            if bytes.is_empty() {
                continue;
            }
            return Some(Cover {
                bytes: bytes.clone(),
                ext: ext_of(None, &bytes),
            });
        }
    }
    None
}

/// 内嵌优先,其次封面文件。
pub fn find_cover(audio: &Path) -> Option<Cover> {
    if let Some(cover) = embedded_cover(audio) {
        return Some(cover);
    }
    audio.parent().and_then(folder_cover)
}

/// 把封面落到缓存目录,返回可直接交给 UI 加载的路径。
pub fn cached_cover(audio: &Path, cache_dir: &Path) -> Option<PathBuf> {
    let (mtime, size) = file_stamp(audio);
    let key = fnv1a(&format!("{}\u{1f}{mtime}\u{1f}{size}", audio.display()));
    // 先看缓存:命中就直接返回,避免重复解析标签。
    for ext in ["jpg", "png"] {
        let candidate = cache_dir.join(format!("{key:016x}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let cover = find_cover(audio)?;
    std::fs::create_dir_all(cache_dir).ok()?;
    let path = cache_dir.join(format!("{key:016x}.{}", cover.ext));
    std::fs::write(&path, &cover.bytes).ok()?;
    Some(path)
}

fn file_stamp(path: &Path) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (mtime, meta.len())
        }
        Err(_) => (0, 0),
    }
}

fn ext_of(mime: Option<&lofty::picture::MimeType>, data: &[u8]) -> &'static str {
    match mime {
        Some(lofty::picture::MimeType::Jpeg) => "jpg",
        Some(lofty::picture::MimeType::Png) => "png",
        Some(lofty::picture::MimeType::Gif) => "gif",
        Some(lofty::picture::MimeType::Bmp) => "bmp",
        Some(lofty::picture::MimeType::Tiff) => "tiff",
        _ => sniff_ext(data),
    }
}

/// 没有 mime 时按魔数猜:UI 只需要一个能加载的扩展名。
fn sniff_ext(data: &[u8]) -> &'static str {
    if data.starts_with(&[0xFF, 0xD8]) {
        "jpg"
    } else if data.starts_with(b"\x89PNG") {
        "png"
    } else if data.starts_with(b"GIF8") {
        "gif"
    } else if data.starts_with(b"BM") {
        "bmp"
    } else {
        "jpg"
    }
}

fn fnv1a(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mu-art-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 用 ffmpeg 造一首带内嵌封面的 mp3,验证真链路(不是构造的假标签)。
    #[test]
    fn extracts_embedded_cover_from_mp3() {
        let dir = temp_dir("embedded");
        let cover = dir.join("cover.jpg");
        let audio = dir.join("song.mp3");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=purple:s=320x320:d=1"])
            .args(["-frames:v", "1", "-q:v", "6"])
            .arg(&cover)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("跳过:本机没有可用的 ffmpeg");
            return;
        }
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .arg("-i")
            .arg(&cover)
            .args(["-map", "0:a", "-map", "1:v", "-c:a", "libmp3lame"])
            .args(["-c:v", "mjpeg", "-id3v2_version", "3"])
            .args(["-metadata:s:v", "title=Album cover"])
            .args(["-metadata:s:v", "comment=Cover (front)"])
            .arg(&audio)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("跳过:本机没有可用的 ffmpeg");
            return;
        }

        let cover = embedded_cover(&audio).expect("应读到内嵌封面");
        assert!(!cover.bytes.is_empty());
        assert_eq!(cover.ext, "jpg");
        assert_eq!(&cover.bytes[..2], &[0xFF, 0xD8]);

        // 缓存目录应是可复用的路径。
        let cache = dir.join("cache");
        let first = cached_cover(&audio, &cache).expect("应写入缓存");
        assert!(first.is_file());
        let second = cached_cover(&audio, &cache).expect("第二次应命中缓存");
        assert_eq!(first, second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_cover_is_found_case_insensitively() {
        let dir = temp_dir("folder");
        std::fs::write(dir.join("Cover.JPG"), [0xFF, 0xD8, 0x00, 0x11, 0x22]).unwrap();
        let audio = dir.join("a.flac");
        std::fs::write(&audio, b"not audio").unwrap();
        let cover = folder_cover(&dir).expect("应命中 Cover.JPG");
        assert_eq!(cover.ext, "jpg");
        // 没有标签的文件:find_cover 退回目录封面。
        assert!(find_cover(&audio).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_cover_is_none() {
        let dir = temp_dir("none");
        let audio = dir.join("a.mp3");
        std::fs::write(&audio, b"not audio").unwrap();
        assert!(find_cover(&audio).is_none());
        assert!(cached_cover(&audio, &dir.join("cache")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sniff_ext_reads_magic_bytes() {
        assert_eq!(sniff_ext(&[0xFF, 0xD8, 0x00]), "jpg");
        assert_eq!(sniff_ext(b"\x89PNG\r\n"), "png");
        assert_eq!(sniff_ext(b"GIF89a"), "gif");
        assert_eq!(sniff_ext(b"unknown"), "jpg");
    }
}