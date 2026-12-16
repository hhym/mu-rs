//! 轻量设置持久化(音量、上次扫描目录、窗口尺寸)。
//!
//! 只存四五个标量,不值得上 serde + toml:用 `key=value` 逐行写,
//! 读的时候未知键直接忽略、坏行跳过 —— 以后加字段不会让老配置文件读不动,
//! 手改错了也不会让程序起不来。
//!
//! 文件位置和 `theme.txt` 同目录(`%APPDATA%\mu\` 或 `~/.config/mu/`),
//! 但主题名单独一个文件、不塞进来:主题切换是热路径,写起来会比其它设置频繁。

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
 pub volume: f32,
 /// 上次扫描的音乐目录,下次启动回填到输入框。
 pub scan_path: String,
 /// 主窗口尺寸;`None` 表示用 Slint 里声明的默认 1080×700。
 pub window: Option<(u32, u32)>,
}

impl Default for Settings {
 fn default() -> Self {
  Self { volume: 0.8, scan_path: String::new(), window: None }
 }
}

/// `%APPDATA%\mu\settings.ini`,其它平台落到 `$XDG_CONFIG_HOME/mu` 或 `~/.config/mu`。
pub fn path() -> PathBuf {
 crate::theme::config_path().with_file_name("settings.ini")
}

fn parse(text: &str) -> Settings {
 let mut s = Settings::default();
 for line in text.lines() {
  let line = line.trim();
  if line.is_empty() || line.starts_with('#') {
   continue;
  }
  let Some((key, value)) = line.split_once('=') else { continue };
  let (key, value) = (key.trim(), value.trim());
  match key {
   "volume" => {
    if let Ok(v) = value.parse::<f32>() {
     if v.is_finite() {
      s.volume = v.clamp(0.0, 1.0);
     }
    }
   }
   "scan_path" => s.scan_path = value.to_string(),
   "window" => {
    // "1080x700";尺寸过小基本是手改坏了(拖到 0×0 的窗口没法再拖回来)。
    if let Some((w, h)) = value.split_once('x') {
     if let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) {
      if (640..=10000).contains(&w) && (480..=10000).contains(&h) {
       s.window = Some((w, h));
      }
     }
    }
   }
   _ => {}
  }
 }
 s
}

fn render(s: &Settings) -> String {
 let mut out = String::from("# mu 设置,删掉某一行就回到默认值\n");
 out.push_str(&format!("volume={:.3}\n", s.volume.clamp(0.0, 1.0)));
 if !s.scan_path.is_empty() {
  out.push_str(&format!("scan_path={}\n", s.scan_path));
 }
 if let Some((w, h)) = s.window {
  out.push_str(&format!("window={w}x{h}\n"));
 }
 out
}

pub fn load() -> Settings {
 load_from(&path())
}

pub fn save(s: &Settings) {
 save_to(&path(), s);
}

fn load_from(p: &Path) -> Settings {
 match std::fs::read_to_string(p) {
  Ok(text) => parse(&text),
  Err(_) => Settings::default(),
 }
}

fn save_to(p: &Path, s: &Settings) {
 if let Some(dir) = p.parent() {
  let _ = std::fs::create_dir_all(dir);
 }
 if let Err(err) = std::fs::write(p, render(s)) {
  tracing::warn!("设置写入失败({}):{err}", p.display());
 }
}

#[cfg(test)]
mod tests {
 use super::*;

 fn temp(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("mu-settings-{}-{name}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  dir.join("settings.ini")
 }

 #[test]
 fn round_trips_through_file() {
  let p = temp("round");
  let s = Settings { volume: 0.35, scan_path: "D:\\音乐 库".into(), window: Some((1200, 800)) };
  save_to(&p, &s);
  assert_eq!(load_from(&p), s);
 }

 #[test]
 fn missing_file_gives_defaults() {
  let p = temp("missing").with_file_name("nope.ini");
  assert_eq!(load_from(&p), Settings::default());
 }

 #[test]
 fn unknown_keys_and_junk_lines_are_ignored() {
  let text = "# 注释\nfoo=bar\nvolume=0.5\n\n坏行没有等号\nwindow=1080x700\n";
  let s = parse(text);
  assert_eq!(s.volume, 0.5);
  assert_eq!(s.window, Some((1080, 700)));
 }

 #[test]
 fn out_of_range_values_get_clamped_or_dropped() {
  // 音量越界夹到 0..1;窗口尺寸离谱(手改或异常 DPI)整条丢弃,回落到默认布局。
  assert_eq!(parse("volume=9").volume, 1.0);
  assert_eq!(parse("volume=-3").volume, 0.0);
  assert_eq!(parse("volume=NaN").volume, 0.8);
  assert_eq!(parse("window=10x10").window, None);
  assert_eq!(parse("window=abc").window, None);
 }

 #[test]
 fn empty_scan_path_is_not_written() {
  let p = temp("empty-scan");
  save_to(&p, &Settings::default());
  let text = std::fs::read_to_string(&p).unwrap();
  assert!(!text.contains("scan_path"));
  assert!(text.contains("volume="));
 }
}