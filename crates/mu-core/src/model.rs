//! 领域模型:一个 `Track` 对应磁盘上的一个音频文件及其标签元数据。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type TrackId = i64;

/// 一条曲目记录。
///
/// 原版 Mu 把"标签"和"文件属性"分成两套对象(`KNMusicAnalysisItem` + `KNMusicDetailInfo`),
/// 这里合并成一个结构:UI 与查询层只面对 `Track`,不需要再区分来源插件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    /// 数据库主键,未入库时为 `-1`。
    pub id: TrackId,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    /// 时长(毫秒),由解码器探测得到。
    pub duration_ms: u64,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    /// 容器/编码的简短名,如 `MP3`、`FLAC`。
    pub format: String,
    pub size_bytes: u64,
    /// 修改时间(Unix 秒),用于增量扫描。
    pub mtime: i64,
}

impl Track {
    /// 无标签信息时的兜底曲目(标题取文件名)。
    pub fn stub(path: &Path) -> Self {
        Self {
            id: -1,
            path: path.to_path_buf(),
            title: path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "(未知曲目)".into()),
            artist: String::new(),
            album: String::new(),
            album_artist: String::new(),
            genre: String::new(),
            year: None,
            track_no: None,
            disc_no: None,
            duration_ms: 0,
            bitrate_kbps: None,
            sample_rate: None,
            channels: None,
            format: path
                .extension()
                .map(|e| e.to_string_lossy().to_uppercase())
                .unwrap_or_default(),
            size_bytes: 0,
            mtime: 0,
        }
    }

    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms)
    }

    /// `m:ss`,用于列表与播放条。
    pub fn duration_text(&self) -> String {
        format_mmss(self.duration())
    }

    /// 列表里的副标题:`艺人 · 专辑`,缺失部分自动省略。
    pub fn subtitle(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if !self.artist.is_empty() {
            parts.push(&self.artist);
        }
        if !self.album.is_empty() {
            parts.push(&self.album);
        }
        parts.join(" · ")
    }
}

pub fn format_mmss(d: Duration) -> String {
    let secs = d.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_uses_file_stem() {
        let t = Track::stub(Path::new("/music/a/夜航星.flac"));
        assert_eq!(t.title, "夜航星");
        assert_eq!(t.format, "FLAC");
        assert_eq!(t.id, -1);
    }

    #[test]
    fn duration_text_pads_seconds() {
        let mut t = Track::stub(Path::new("x.mp3"));
        t.duration_ms = 245_000;
        assert_eq!(t.duration_text(), "4:05");
    }
}