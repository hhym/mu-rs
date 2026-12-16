//! μ 的领域核心:不依赖任何 UI 与音频后端,可独立测试。
//!
//! 分层对应原版 C++ 的插件 SDK:
//! - `tagging`  ← knmusictag* (ID3v1/ID3v2/APEv2/FLAC/M4A/WMA)
//! - `library`  ← knmusiclibrary (曲库模型 + 检索)
//! - `playlist` ← knmusicplaylist* (m3u/xspf/wpl/ttpl/iTunes XML)
//! - `lyrics`   ← 歌词 provider 的解析部分
//! - `queue`    ← 播放控制的状态机

pub mod artwork;
pub mod ffmpeg;
pub mod library;
pub mod lyrics;
pub mod model;
pub mod playlist;
pub mod query;
pub mod queue;
pub mod tagging;
pub mod text;

pub use artwork::Cover;
pub use library::{Library, ScanReport, AUDIO_EXTENSIONS};
pub use model::{Track, TrackId};
pub use query::{Condition, Field, Mode, Op, Query};
pub use queue::{Queue, Repeat};
pub use text::{decode_bytes, repair as repair_text};