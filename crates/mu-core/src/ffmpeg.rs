//! ffmpeg/ffprobe 外部工具的最小封装。
//!
//! 两处用到:
//! - 扫描时:`lofty` 读不出标签的文件(如 WMA/ASF),仍用 `ffprobe` 探出时长与编码参数后入库,
//!   避免"标签不支持 = 整个文件被丢掉";
//! - 播放时:`mu-playback` 用 `ffmpeg` 进程解 symphonia 不支持的容器。

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbeInfo {
    pub duration_ms: u64,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub codec: Option<String>,
}

/// 在 PATH 与环境变量里找工具。`MU_FFMPEG` 可显式指定 ffmpeg 路径。
pub fn find_tool(name: &str) -> Option<String> {
    if name == "ffmpeg" {
        if let Ok(p) = std::env::var("MU_FFMPEG") {
            let p = p.trim().to_string();
            if !p.is_empty() {
                if Path::new(&p).is_dir() {
                    let candidate = Path::new(&p).join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
                    if candidate.is_file() {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                } else {
                    return Some(p);
                }
            }
        }
    }

    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            for file in [name.to_string(), format!("{name}.exe")] {
                let candidate = dir.join(file);
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }

    // Windows 上常见的绿色版安装位置
    let fallbacks: [PathBuf; 2] = [
        PathBuf::from(r"C:\ffmpeg\bin"),
        PathBuf::from(r"C:\Program Files\ffmpeg\bin"),
    ];
    for dir in fallbacks {
        let candidate = dir.join(format!("{name}.exe"));
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn find_ffmpeg() -> Option<String> {
    find_tool("ffmpeg")
}

pub fn find_ffprobe() -> Option<String> {
    find_tool("ffprobe")
}

/// 用 ffprobe 读出时长/码率/采样率/声道/编码名。工具缺失或文件读不了都返回 `None`。
pub fn probe(path: &Path) -> Option<ProbeInfo> {
    let bin = find_ffprobe()?;
    let output = Command::new(bin)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration,bit_rate",
            "-show_entries",
            "stream=codec_name,sample_rate,channels",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let info = parse_probe_output(&text);
    (info.duration_ms > 0).then_some(info)
}

/// 解析 `key=value` 形式的 ffprobe 输出(取第一条流的参数)。
pub fn parse_probe_output(text: &str) -> ProbeInfo {
    let mut info = ProbeInfo::default();
    let mut codec_seen = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "duration" => {
                if let Ok(secs) = value.parse::<f64>() {
                    if info.duration_ms == 0 && secs > 0.0 {
                        info.duration_ms = (secs * 1000.0).round() as u64;
                    }
                }
            }
            "bit_rate" => {
                if let Ok(bps) = value.parse::<u64>() {
                    info.bitrate_kbps = Some((bps / 1000) as u32);
                }
            }
            "sample_rate" if info.sample_rate.is_none() => {
                info.sample_rate = value.parse::<u32>().ok();
            }
            "channels" if info.channels.is_none() => {
                info.channels = value.parse::<u8>().ok();
            }
            "codec_name" if !codec_seen => {
                codec_seen = true;
                info.codec = Some(value.to_string());
            }
            _ => {}
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "codec_name=wmav2\nsample_rate=44100\nchannels=1\nduration=8.033000\nbit_rate=112225\n";

    #[test]
    fn parses_probe_fields() {
        let info = parse_probe_output(SAMPLE);
        assert_eq!(info.duration_ms, 8033);
        assert_eq!(info.bitrate_kbps, Some(112));
        assert_eq!(info.sample_rate, Some(44_100));
        assert_eq!(info.channels, Some(1));
        assert_eq!(info.codec.as_deref(), Some("wmav2"));
    }

    #[test]
    fn ignores_garbage_and_missing_duration() {
        let info = parse_probe_output("N/A\nbroken-line\nduration=N/A\n");
        assert_eq!(info.duration_ms, 0);
        assert!(info.codec.is_none());
    }
}