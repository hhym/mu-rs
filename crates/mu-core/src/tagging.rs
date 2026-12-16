//! 标签读取。原版 Mu 为每种容器写了独立插件(ID3v1/ID3v2/APEv2/FLAC/M4A/WMA/FFmpeg),
//! Rust 侧统一交给 `lofty`,一个入口覆盖全部格式。

use crate::model::Track;
use crate::text::repair;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::prelude::{Accessor, ItemKey};
use lofty::probe::Probe;
use lofty::tag::{Tag, TagExt, TagType};

#[derive(Debug, thiserror::Error)]
pub enum TagError {
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("无法识别的音频格式或已损坏: {0}")]
    Unsupported(String),
    #[error("该格式不支持写入标签: {0}")]
    NotWritable(String),
}

/// 一次标签编辑。`None` = 保持原值不动,`Some("")` = 显式清空。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagEdit {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub year: Option<u32>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
}

impl TagEdit {
    pub fn is_empty(&self) -> bool {
        self == &TagEdit::default()
    }
}

/// `key=value` 形式的批量编辑,供 CLI / 将来的编辑框复用。
///
/// 支持的键:`title artist album album_artist genre year track disc`;
/// 未知键直接报错 —— 静默忽略拼错的字段比报错更难查。
pub fn parse_edit(pairs: &[(String, String)]) -> Result<TagEdit, TagError> {
    let mut edit = TagEdit::default();
    for (key, value) in pairs {
        let value = value.trim().to_string();
        let num = || {
            value
                .parse::<u32>()
                .map_err(|_| TagError::Unsupported(format!("{key} 需要正整数,收到 {value:?}")))
        };
        match key.to_lowercase().as_str() {
            "title" => edit.title = Some(value),
            "artist" => edit.artist = Some(value),
            "album" => edit.album = Some(value),
            "album_artist" | "albumartist" => edit.album_artist = Some(value),
            "genre" => edit.genre = Some(value),
            "year" => edit.year = Some(num()?),
            "track" | "track_no" => edit.track_no = Some(num()?),
            "disc" | "disc_no" => edit.disc_no = Some(num()?),
            other => {
                return Err(TagError::Unsupported(format!("未知的标签字段:{other}")));
            }
        }
    }
    Ok(edit)
}

/// 写入标签并返回重新读取后的曲目信息(供调用方同步数据库)。
///
/// 只改传入的字段;原文件里的其它标签(封面、歌词、自定义帧)原样保留 ——
/// lofty 是"读整块标签 → 改字段 → 整体写回",所以这里必须先读后写。
pub fn write_tags(path: &Path, edit: &TagEdit) -> Result<Track, TagError> {
    if edit.is_empty() {
        return read_track(path);
    }
    let mut tagged = Probe::open(path)
        .map_err(|e| TagError::Unsupported(e.to_string()))?
        .read()
        .map_err(|e| TagError::Unsupported(e.to_string()))?;

    let tag_type = default_tag_type(tagged.file_type())
        .ok_or_else(|| TagError::NotWritable(format!("{:?}", tagged.file_type())))?;

    // 没有标签区就先建一个(新建标签时写回会顺带把容器头补齐)。
    if tagged.primary_tag_mut().is_none() {
        tagged.insert_tag(Tag::new(tag_type));
    }
    let file_type = tagged.file_type();
    let tag = tagged
        .primary_tag_mut()
        .ok_or_else(|| TagError::NotWritable(format!("{file_type:?}")))?;

    if let Some(v) = &edit.title {
        tag.set_title(v.clone());
    }
    if let Some(v) = &edit.artist {
        tag.set_artist(v.clone());
    }
    if let Some(v) = &edit.album {
        tag.set_album(v.clone());
    }
    if let Some(v) = &edit.album_artist {
        tag.insert_text(ItemKey::AlbumArtist, v.clone());
    }
    if let Some(v) = &edit.genre {
        tag.set_genre(v.clone());
    }
    if let Some(v) = edit.year {
        tag.set_year(v);
    }
    if let Some(v) = edit.track_no {
        tag.set_track(v);
    }
    if let Some(v) = edit.disc_no {
        tag.set_disk(v);
    }

    tag.save_to_path(path, WriteOptions::default())
        .map_err(|e| TagError::Unsupported(e.to_string()))?;

    read_track(path)
}

/// 每种容器默认写哪种标签区(与 lofty 的写回实现一致)。
fn default_tag_type(file_type: FileType) -> Option<TagType> {
    match file_type {
        FileType::Mpeg | FileType::Aiff | FileType::Wav => Some(TagType::Id3v2),
        FileType::Flac | FileType::Opus | FileType::Vorbis | FileType::Speex => {
            Some(TagType::VorbisComments)
        }
        FileType::Mp4 => Some(TagType::Mp4Ilst),
        FileType::Ape => Some(TagType::Ape),
        FileType::WavPack => Some(TagType::Ape),
        _ => None,
    }
}

/// 读取单个文件的全部元数据。
///
/// 标签缺失时**不报错**:回退为文件名,时长/码率来自解码器探测。
/// 只有文件读不出来(损坏/非音频)才算失败。
pub fn read_track(path: &Path) -> Result<Track, TagError> {
    let meta = fs::metadata(path)?;
    let mut track = Track::stub(path);
    track.size_bytes = meta.len();
    track.mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let tagged = Probe::open(path)
        .map_err(|e| TagError::Unsupported(e.to_string()))?
        .read()
        .map_err(|e| TagError::Unsupported(e.to_string()))?;

    let props = tagged.properties();
    track.duration_ms = props.duration().as_millis() as u64;
    track.bitrate_kbps = props.audio_bitrate().map(|v| v as u32);
    track.sample_rate = props.sample_rate();
    track.channels = props.channels().map(|c| c as u8);
    track.format = friendly_format(&format!("{:?}", tagged.file_type()));

    // primary_tag 是容器首选的标签区(如 ID3v2 优先于 ID3v1),缺失再看第一个可用标签。
    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        // 帧编码声明为 ISO-8859-1、内容其实是 GBK/UTF-8 的老文件很多,
        // 解析入口统一过一遍乱码回推(见 `text::repair`)。
        if let Some(v) = tag.title() {
            let v = repair(v.trim());
            if !v.is_empty() {
                track.title = v;
            }
        }
        if let Some(v) = tag.artist() {
            track.artist = repair(v.trim());
        }
        if let Some(v) = tag.album() {
            track.album = repair(v.trim());
        }
        if let Some(v) = tag.get_string(&ItemKey::AlbumArtist) {
            track.album_artist = repair(v.trim());
        }
        if track.album_artist.is_empty() {
            track.album_artist = track.artist.clone();
        }
        if let Some(v) = tag.genre() {
            track.genre = repair(v.trim());
        }
        track.year = tag.year();
        track.track_no = tag.track();
        track.disc_no = tag.disk();
    } else {
        track.album_artist = track.artist.clone();
    }

    Ok(track)
}

/// lofty 的 `FileType` 调试名对用户不友好(MPEG/Mpeg 其实都是 MP3),这里做一次收敛。
fn friendly_format(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "mpeg" | "mp3" => "MP3".into(),
        "flac" => "FLAC".into(),
        "aac" => "AAC".into(),
        "mp4" | "m4a" => "M4A".into(),
        "oggvorbis" | "vorbis" => "OGG".into(),
        "opus" => "OPUS".into(),
        "wav" | "wave" => "WAV".into(),
        "aiff" => "AIFF".into(),
        "ape" => "APE".into(),
        "wavpack" => "WV".into(),
        "speex" => "SPEEX".into(),
        other => other.to_uppercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mu-tag-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一段 1 秒正弦波测试音频。返回 false 表示本机没有可用的 ffmpeg,
    /// 调用方应直接跳过 —— 单测不该因为环境缺工具就变红。
    fn gen_sine(path: &Path, extra: &[&str]) -> bool {
        let mut cmd = std::process::Command::new("ffmpeg");
        cmd.args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1"]);
        cmd.args(extra);
        cmd.arg(path);
        cmd.status().map(|s| s.success()).unwrap_or(false)
    }

    #[test]
    fn writes_mp3_tags_and_reads_them_back() {
        let dir = temp_dir("mp3");
        let path = dir.join("a.mp3");
        if !gen_sine(&path, &["-c:a", "libmp3lame"]) {
            eprintln!("跳过:本机没有可用的 ffmpeg");
            return;
        }

        let edit = TagEdit {
            title: Some("夜航星".into()),
            artist: Some("不才".into()),
            album: Some("夜航星".into()),
            album_artist: Some("不才".into()),
            genre: Some("Electronic".into()),
            year: Some(2021),
            track_no: Some(3),
            disc_no: Some(1),
        };
        let track = write_tags(&path, &edit).expect("写入应成功");
        assert_eq!(track.title, "夜航星");
        assert_eq!(track.artist, "不才");
        assert_eq!(track.genre, "Electronic");
        assert_eq!(track.year, Some(2021));
        assert_eq!(track.track_no, Some(3));
        assert_eq!(track.disc_no, Some(1));

        // 部分编辑不能把别的字段抹掉。
        let partial = TagEdit {
            genre: Some("Synthwave".into()),
            ..Default::default()
        };
        let track = write_tags(&path, &partial).unwrap();
        assert_eq!(track.genre, "Synthwave");
        assert_eq!(track.title, "夜航星");
        assert_eq!(track.artist, "不才");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_flac_vorbis_comments() {
        let dir = temp_dir("flac");
        let path = dir.join("a.flac");
        if !gen_sine(&path, &[]) {
            eprintln!("跳过:本机没有可用的 ffmpeg");
            return;
        }
        let track = write_tags(
            &path,
            &TagEdit {
                title: Some("旧磁带".into()),
                artist: Some("灰澈".into()),
                ..Default::default()
            },
        )
        .expect("flac 写入应成功");
        assert_eq!(track.title, "旧磁带");
        assert_eq!(track.format, "FLAC");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_edit_rejects_unknown_and_bad_numbers() {
        let ok = parse_edit(&[
            ("title".into(), " T ".into()),
            ("track".into(), "2".into()),
        ])
        .unwrap();
        assert_eq!(ok.title.as_deref(), Some("T"));
        assert_eq!(ok.track_no, Some(2));

        assert!(parse_edit(&[("titel".into(), "x".into())]).is_err());
        assert!(parse_edit(&[("year".into(), "abc".into())]).is_err());
    }

    #[test]
    fn missing_file_is_io_error() {
        let err = read_track(Path::new("/definitely/not/here.mp3")).unwrap_err();
        assert!(matches!(err, TagError::Io(_)));
    }
}