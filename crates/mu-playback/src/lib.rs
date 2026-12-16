//! 播放引擎。对应原版 Mu 的 `knmusicbackend*` 插件族(BASS / GStreamer / mpv / QtAV)。
//!
//! 解码路径有两条,按文件后缀自动选择:
//! - **原生**:rodio + symphonia(mp3 / flac / ogg / opus / wav / m4a / aac / alac / aiff …),
//!   零外部依赖,能精确 seek;
//! - **外部**:把 ffmpeg 当解码进程(`s16le` PCM 管道),覆盖 symphonia 不支持但 ffmpeg 支持的
//!   容器:APE、WMA、TAK、WV、DSD(dsf/dff)、MPC、DTS、AC3 等。原版的
//!   `knmusicffmpeganalysiser` / `knmusicffmpegtranscoder` 走的就是这条路。
//!
//! 两条路径共用一个 `rodio::Sink`,所以 UI、队列、进度全部无需区分。
//! 后续若接入 libmpv,只需再实现一个 `PlaybackEngine`,调用方零改动。

use anyhow::{Context, Result};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver};
use std::time::{Duration, Instant};

use rodio::source::Source;
use rodio::OutputStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderKind {
    /// 进程内解码(symphonia)。
    Native,
    /// 外部 ffmpeg 进程解码。
    Ffmpeg,
    /// 无音频设备时的模拟引擎。
    None,
}

impl DecoderKind {
    pub fn label(self) -> &'static str {
        match self {
            DecoderKind::Native => "native(symphonia)",
            DecoderKind::Ffmpeg => "ffmpeg pipe",
            DecoderKind::None => "none(模拟)",
        }
    }
}

pub trait PlaybackEngine {
    fn backend_name(&self) -> &'static str;
    /// 当前曲目实际使用的解码路径。
    fn decoder(&self) -> DecoderKind;
    fn state(&self) -> PlaybackState;
    fn load(&mut self, path: &Path, autoplay: bool) -> Result<()>;
    fn play(&mut self) -> Result<()>;
    fn pause(&mut self);
    fn toggle(&mut self) -> Result<()> {
        match self.state() {
            PlaybackState::Playing => {
                self.pause();
                Ok(())
            }
            PlaybackState::Paused | PlaybackState::Idle => self.play(),
        }
    }
    fn stop(&mut self);
    fn set_volume(&mut self, volume: f32);
    fn seek(&mut self, pos: Duration) -> Result<()>;
    fn position(&self) -> Duration;
    fn is_finished(&self) -> bool;
    fn current_path(&self) -> Option<&Path>;
}

// ---------------------------------------------------------------- 外部解码

/// 需要外部解码器的后缀(symphonia 覆盖不到,ffmpeg 能解)。
pub const EXTERNAL_DECODER_EXTS: &[&str] = &[
    "ape", "wma", "wv", "tak", "dsf", "dff", "mpc", "tta", "aa", "ra", "mid", "midi", "dts",
    "dtswav", "ac3", "xm", "umx", "mp3pro", "cda", "mp1", "mp2", "mpa",
];

pub fn needs_external_decoder(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| EXTERNAL_DECODER_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// 复用 `mu-core` 的工具查找逻辑(环境变量 / PATH / Windows 常见位置)。
pub fn find_ffmpeg() -> Option<String> {
    mu_core::ffmpeg::find_ffmpeg()
}

/// 拉起 ffmpeg 解码:`-ss` 做定位,输出固定 44.1kHz / 立体声 / s16le 裸 PCM。
fn spawn_ffmpeg(bin: &str, path: &Path, start: Duration) -> Result<(Child, Receiver<Vec<f32>>)> {
    let mut cmd = Command::new(bin);
    cmd.arg("-v").arg("error").arg("-nostdin");
    if start > Duration::from_millis(1) {
        cmd.arg("-ss").arg(format!("{:.3}", start.as_secs_f64()));
    }
    cmd.arg("-i")
        .arg(path)
        .arg("-vn")
        .arg("-f")
        .arg("s16le")
        .arg("-ar")
        .arg("44100")
        .arg("-ac")
        .arg("2")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("无法启动 ffmpeg: {bin}"))?;
    let stdout = child.stdout.take().context("拿不到 ffmpeg 的输出管道")?;

    // 有界通道 = 天然背压:下游不消费,管道写满后 ffmpeg 自己会阻塞。
    let (tx, rx) = sync_channel::<Vec<f32>>(32);
    std::thread::spawn(move || {
        let mut reader = stdout;
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut samples = Vec::with_capacity(n / 2);
                    for pair in buf[..n].chunks_exact(2) {
                        samples.push(i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0);
                    }
                    if tx.send(samples).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    Ok((child, rx))
}

/// 把 PCM 通道包装成 rodio 音源。
pub struct PcmDeck {
    rx: Receiver<Vec<f32>>,
    buf: Vec<f32>,
    pos: usize,
    rate: u32,
    channels: u16,
}

impl PcmDeck {
    fn new(rx: Receiver<Vec<f32>>, rate: u32, channels: u16) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
            rate,
            channels,
        }
    }
}

impl Iterator for PcmDeck {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if self.pos < self.buf.len() {
                let s = self.buf[self.pos];
                self.pos += 1;
                return Some(s);
            }
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return None, // ffmpeg 退出 = 播完
            }
        }
    }
}

impl Source for PcmDeck {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.channels
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// 两条解码路径的统一音源,引擎只面对它。
enum Deck {
    Native(rodio::Decoder<std::io::BufReader<File>>),
    Piped(PcmDeck),
}

impl Iterator for Deck {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        match self {
            Deck::Native(d) => d.next(),
            Deck::Piped(p) => p.next(),
        }
    }
}

impl Source for Deck {
    fn current_span_len(&self) -> Option<usize> {
        match self {
            Deck::Native(d) => d.current_span_len(),
            Deck::Piped(p) => p.current_span_len(),
        }
    }
    fn channels(&self) -> rodio::ChannelCount {
        match self {
            Deck::Native(d) => d.channels(),
            Deck::Piped(p) => p.channels(),
        }
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        match self {
            Deck::Native(d) => d.sample_rate(),
            Deck::Piped(p) => p.sample_rate(),
        }
    }
    fn total_duration(&self) -> Option<Duration> {
        match self {
            Deck::Native(d) => d.total_duration(),
            Deck::Piped(p) => p.total_duration(),
        }
    }

    /// 原生解码可精确跳转,直接交给 rodio 的 Decoder(symphonia 支持随机访问)。
    ///
    /// 这个转发是必需的:rodio 的 `Sink::try_seek` 会先问整条音源链能不能 seek,
    /// `Deck` 不实现就一律报 `Seeking is not supported by source: mu_playback::Deck`,
    /// 结果进度条拖动和 ←/→ 在 mp3/flac 上完全无效(只有 ffmpeg 路径靠重启进程绕过了)。
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        match self {
            Deck::Native(d) => d.try_seek(pos),
            // ffmpeg 管道是一条活字节流,没有时间轴可跳;引擎层走"杀进程 + -ss 重启"。
            Deck::Piped(_) => Err(rodio::source::SeekError::NotSupported {
                underlying_source: "PcmDeck(ffmpeg pipe)",
            }),
        }
    }
}

// ---------------------------------------------------------------- rodio 后端

pub struct RodioEngine {
    // 必须持有 OutputStream,drop 掉声音就没了。
    stream: OutputStream,
    sink: rodio::Sink,
    state: PlaybackState,
    volume: f32,
    path: Option<PathBuf>,
    decoder: DecoderKind,
    ffmpeg: Option<String>,
    child: Option<Child>,
    /// 时间基准:seek 之后从这里重新计时。
    ///
    /// 为什么不用 `Sink::get_pos()`:它由 rodio 内部按样本计数,跳转之后和真实播放位置
    /// 对不上(实测 seek 到 3:49 却读回 4:19),UI 进度条会自己乱跳。这里改成
    /// "seek 点 + 单调时钟",进度、相对跳转、歌词高亮都用同一份时间,至少保证自洽。
    seek_base: Duration,
    /// 本轮 play 的开始时刻;`None` 表示当前不在播。
    run_started: Option<Instant>,
    /// 之前几次 play/pause 累计的时长。
    paused_elapsed: Duration,
}

impl RodioEngine {
    pub fn new() -> Result<Self> {
        let stream = rodio::OutputStreamBuilder::open_default_stream()
            .context("打开默认音频输出设备失败")?;
        let sink = rodio::Sink::connect_new(stream.mixer());
        sink.pause();
        let ffmpeg = find_ffmpeg();
        match &ffmpeg {
            Some(p) => tracing::info!("外部解码器: {p}"),
            None => tracing::warn!("未找到 ffmpeg,APE/WMA 等格式将无法播放"),
        }
        Ok(Self {
            stream,
            sink,
            state: PlaybackState::Idle,
            volume: 0.8,
            path: None,
            decoder: DecoderKind::Native,
            ffmpeg,
            child: None,
            seek_base: Duration::ZERO,
            run_started: None,
            paused_elapsed: Duration::ZERO,
        })
    }

    pub fn ffmpeg_path(&self) -> Option<&str> {
        self.ffmpeg.as_deref()
    }

    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn fresh_sink(&mut self) {
        self.sink.stop();
        self.sink = rodio::Sink::connect_new(self.stream.mixer());
        self.sink.set_volume(self.volume);
    }

    /// 打开音源:按后缀选路,原生解码失败时再回退到 ffmpeg。
    fn open_deck(&mut self, path: &Path, start: Duration) -> Result<(Deck, DecoderKind)> {
        // 文件根本不在这里就别回退到 ffmpeg —— 否则会拿到一个"成功启动但立刻退出"的空管道。
        if !path.is_file() {
            anyhow::bail!("文件不存在: {}", path.display());
        }
        let mut native_error: Option<anyhow::Error> = None;

        if !needs_external_decoder(path) {
            match File::open(path)
                .map_err(anyhow::Error::from)
                .and_then(|f| rodio::Decoder::try_from(f).map_err(anyhow::Error::from))
            {
                Ok(decoder) => return Ok((Deck::Native(decoder), DecoderKind::Native)),
                Err(err) => native_error = Some(err),
            }
        }

        if let Some(bin) = self.ffmpeg.clone() {
            let (child, rx) = spawn_ffmpeg(&bin, path, start)?;
            self.child = Some(child);
            return Ok((Deck::Piped(PcmDeck::new(rx, 44_100, 2)), DecoderKind::Ffmpeg));
        }

        Err(native_error.unwrap_or_else(|| {
            anyhow::anyhow!(
                "{} 需要外部解码器,但系统未找到 ffmpeg(可设置 MU_FFMPEG)",
                path.display()
            )
        }))
    }
}

impl Drop for RodioEngine {
    fn drop(&mut self) {
        self.kill_child();
    }
}

impl PlaybackEngine for RodioEngine {
    fn backend_name(&self) -> &'static str {
        "rodio/symphonia + ffmpeg"
    }

    fn decoder(&self) -> DecoderKind {
        self.decoder
    }

    fn state(&self) -> PlaybackState {
        self.state
    }

    fn load(&mut self, path: &Path, autoplay: bool) -> Result<()> {
        self.kill_child();
        self.seek_base = Duration::ZERO;
        self.paused_elapsed = Duration::ZERO;
        let (deck, kind) = self
            .open_deck(path, Duration::ZERO)
            .with_context(|| format!("载入失败: {}", path.display()))?;
        self.fresh_sink();
        self.sink.append(deck);
        self.path = Some(path.to_path_buf());
        self.decoder = kind;
        if autoplay {
            self.sink.play();
            self.state = PlaybackState::Playing;
            self.run_started = Some(Instant::now());
        } else {
            self.sink.pause();
            self.state = PlaybackState::Paused;
            self.run_started = None;
        }
        Ok(())
    }

    fn play(&mut self) -> Result<()> {
        if self.path.is_none() {
            anyhow::bail!("尚未载入曲目");
        }
        self.sink.play();
        self.state = PlaybackState::Playing;
        if self.run_started.is_none() {
            self.run_started = Some(Instant::now());
        }
        Ok(())
    }

    fn pause(&mut self) {
        if self.state == PlaybackState::Playing {
            self.sink.pause();
            self.state = PlaybackState::Paused;
            if let Some(t) = self.run_started.take() {
                self.paused_elapsed += t.elapsed();
            }
        }
    }

    fn stop(&mut self) {
        self.kill_child();
        self.sink.stop();
        self.state = PlaybackState::Idle;
        self.path = None;
        self.seek_base = Duration::ZERO;
        self.run_started = None;
        self.paused_elapsed = Duration::ZERO;
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.sink.set_volume(self.volume);
    }

    fn seek(&mut self, pos: Duration) -> Result<()> {
        let Some(path) = self.path.clone() else {
            anyhow::bail!("尚未载入曲目");
        };
        let was_playing = self.state == PlaybackState::Playing;
        match self.decoder {
            DecoderKind::Ffmpeg => {
                // 外部进程无法原地跳转:重启解码进程,并把时间基准前移。
                self.kill_child();
                let (deck, kind) = self.open_deck(&path, pos)?;
                self.fresh_sink();
                self.sink.append(deck);
                self.decoder = kind;
                self.seek_base = pos;
                self.paused_elapsed = Duration::ZERO;
                self.run_started = if was_playing { Some(Instant::now()) } else { None };
                if was_playing {
                    self.sink.play();
                    self.state = PlaybackState::Playing;
                } else {
                    self.sink.pause();
                    self.state = PlaybackState::Paused;
                }
                Ok(())
            }
            _ => {
                self.sink
                    .try_seek(pos)
                    .map_err(|e| anyhow::anyhow!("跳转失败: {e}"))?;
                self.seek_base = pos;
                self.paused_elapsed = Duration::ZERO;
                self.run_started = if was_playing { Some(Instant::now()) } else { None };
                Ok(())
            }
        }
    }

    fn position(&self) -> Duration {
        let running = self.run_started.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
        self.seek_base + self.paused_elapsed + running
    }

    fn is_finished(&self) -> bool {
        if self.state != PlaybackState::Playing || !self.sink.empty() {
            return false;
        }
        // sink 空不等于播完:刚接上音源时(尤其 ffmpeg 管道的首包还没到)也会短暂为空,
        // 200ms 的 tick 撞上就会误判"播完"→ 自动换下一首 → 重新载入 → 再误判,
        // 表现为解码进程每秒重启两三次、曲目永远播不出去。这里按时间给 800ms 宽限,
        // 真实曲目结束时位置早就超过这个值,不影响正常的自动下一首。
        let pos = self.position();
        let done = pos > Duration::from_millis(800);
        if done {
            tracing::debug!("is_finished 触发:pos={pos:?} decoder={:?}", self.decoder);
        }
        done
    }

    fn current_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

// ---------------------------------------------------------------- Null 后端

/// 无音频设备(云主机/CI)时的降级实现:用系统时钟模拟播放进度。
pub struct NullEngine {
    state: PlaybackState,
    path: Option<PathBuf>,
    duration: Duration,
    anchor: Instant,
    base: Duration,
    volume: f32,
}

impl Default for NullEngine {
    fn default() -> Self {
        Self {
            state: PlaybackState::Idle,
            path: None,
            duration: Duration::ZERO,
            anchor: Instant::now(),
            base: Duration::ZERO,
            volume: 0.8,
        }
    }
}

impl NullEngine {
    fn elapsed(&self) -> Duration {
        match self.state {
            PlaybackState::Playing => self.base + self.anchor.elapsed(),
            _ => self.base,
        }
    }

    /// UI 用它把真实时长告诉模拟引擎。
    pub fn set_duration(&mut self, d: Duration) {
        self.duration = d;
    }
}

impl PlaybackEngine for NullEngine {
    fn backend_name(&self) -> &'static str {
        "null(无音频设备,模拟时钟)"
    }

    fn decoder(&self) -> DecoderKind {
        DecoderKind::None
    }

    fn state(&self) -> PlaybackState {
        self.state
    }

    fn load(&mut self, path: &Path, autoplay: bool) -> Result<()> {
        self.path = Some(path.to_path_buf());
        self.base = Duration::ZERO;
        self.anchor = Instant::now();
        self.state = if autoplay {
            PlaybackState::Playing
        } else {
            PlaybackState::Paused
        };
        Ok(())
    }

    fn play(&mut self) -> Result<()> {
        self.anchor = Instant::now();
        self.state = PlaybackState::Playing;
        Ok(())
    }

    fn pause(&mut self) {
        self.base = self.elapsed();
        self.state = PlaybackState::Paused;
    }

    fn stop(&mut self) {
        self.base = Duration::ZERO;
        self.state = PlaybackState::Idle;
        self.path = None;
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    fn seek(&mut self, pos: Duration) -> Result<()> {
        self.base = pos;
        self.anchor = Instant::now();
        Ok(())
    }

    fn position(&self) -> Duration {
        self.elapsed()
    }

    fn is_finished(&self) -> bool {
        self.duration > Duration::ZERO
            && self.state == PlaybackState::Playing
            && self.elapsed() >= self.duration
    }

    fn current_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

/// 优先真实音频后端,失败则退回 Null 后端并说明原因。
pub fn create_engine() -> (Box<dyn PlaybackEngine>, Option<String>) {
    // `MU_AUDIO=null` 强制空引擎:无音频设备的 CI/云主机上仍能按真实时钟验证歌词同步与自动切歌。
    if matches!(std::env::var("MU_AUDIO").as_deref(), Ok("null" | "none" | "off")) {
        tracing::info!("音频后端: null(按 MU_AUDIO 强制)");
        return (Box::new(NullEngine::default()), None);
    }
    match RodioEngine::new() {
        Ok(e) => {
            tracing::info!("音频后端: {}", e.backend_name());
            (Box::new(e), None)
        }
        Err(err) => {
            tracing::warn!("音频后端不可用,降级为 Null 引擎: {err:#}");
            (Box::new(NullEngine::default()), Some(err.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_decoder_routing() {
        assert!(needs_external_decoder(Path::new("a.APE")));
        assert!(needs_external_decoder(Path::new("a.wma")));
        assert!(needs_external_decoder(Path::new("a.dsf")));
        assert!(!needs_external_decoder(Path::new("a.flac")));
        assert!(!needs_external_decoder(Path::new("a.mp3")));
    }

    /// 手搓一个 1 秒 8kHz 单声道静音 WAV,不依赖 ffmpeg。
    fn write_silent_wav(path: &Path, frames: u32) {
        let data_len = frames * 2;
        let mut buf = Vec::with_capacity(44 + data_len as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_len).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes()); // fmt 块长度
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&1u16.to_le_bytes()); // 单声道
        buf.extend_from_slice(&8000u32.to_le_bytes());
        buf.extend_from_slice(&(8000u32 * 2).to_le_bytes()); // 每秒字节数
        buf.extend_from_slice(&2u16.to_le_bytes()); // 块对齐
        buf.extend_from_slice(&16u16.to_le_bytes()); // 位深
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.extend_from_slice(&vec![0u8; data_len as usize]);
        std::fs::write(path, buf).unwrap();
    }

    /// 回归测试:`Deck` 必须把 try_seek 转给底层 Decoder。
    /// 少了这段转发,rodio 会报 "Seeking is not supported by source",mp3/flac 上
    /// 进度条拖动和 ←/→ 全部静默失效(只有 ffmpeg 路径靠重启进程绕过)。
    #[test]
    fn native_deck_forwards_seek() {
        let path = std::env::temp_dir().join(format!("mu-seek-{}.wav", std::process::id()));
        write_silent_wav(&path, 8000);
        let file = File::open(&path).unwrap();
        let mut deck = Deck::Native(rodio::Decoder::try_from(file).unwrap());
        assert!(deck.try_seek(Duration::from_millis(500)).is_ok());
        assert_eq!(deck.sample_rate(), 8000);
        assert!(deck.total_duration().is_some_and(|d| d >= Duration::from_millis(900)));
        let _ = std::fs::remove_file(&path);
    }

    /// ffmpeg 管道没有时间轴:必须明确拒绝,让引擎层走"杀进程 + -ss 重启"。
    #[test]
    fn piped_deck_refuses_seek() {
        let (tx, rx) = sync_channel(1);
        let mut deck = Deck::Piped(PcmDeck::new(rx, 44_100, 2));
        assert!(deck.try_seek(Duration::from_secs(1)).is_err());
        drop(tx);
    }

    #[test]
    fn pcm_deck_concatenates_chunks_and_ends() {
        let (tx, rx) = sync_channel(4);
        tx.send(vec![0.5, -0.5]).unwrap();
        tx.send(vec![0.25]).unwrap();
        drop(tx);
        let mut deck = PcmDeck::new(rx, 44_100, 2);
        assert_eq!(deck.channels(), 2);
        assert_eq!(deck.sample_rate(), 44_100);
        assert_eq!(deck.next(), Some(0.5));
        assert_eq!(deck.next(), Some(-0.5));
        assert_eq!(deck.next(), Some(0.25));
        assert_eq!(deck.next(), None);
    }

    #[test]
    fn null_engine_simulates_progress_and_ending() {
        let mut e = NullEngine::default();
        e.set_duration(Duration::from_millis(60));
        e.load(Path::new("/tmp/a.mp3"), true).unwrap();
        assert_eq!(e.state(), PlaybackState::Playing);
        std::thread::sleep(Duration::from_millis(90));
        assert!(e.is_finished());
        e.pause();
        assert_eq!(e.state(), PlaybackState::Paused);
        e.seek(Duration::from_millis(10)).unwrap();
        assert!(e.position() >= Duration::from_millis(10));
    }

    #[test]
    fn missing_file_fails_instead_of_panicking() {
        if let Ok(mut e) = RodioEngine::new() {
            assert!(e.load(Path::new("/definitely/missing.mp3"), true).is_err());
        }
    }

    /// 真跑一次 ffmpeg:生成 wma(原生解码器不支持)并确认 PCM 管道有数据。
    #[test]
    fn ffmpeg_pipe_decodes_wma() {
        let Some(bin) = find_ffmpeg() else {
            eprintln!("跳过:机器上没有 ffmpeg");
            return;
        };
        let dir = std::env::temp_dir().join("mu-ffmpeg-test");
        let _ = std::fs::create_dir_all(&dir);
        let wma = dir.join("probe.wma");
        let status = Command::new(&bin)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args(["-c:a", "wmav2", "-b:a", "96k"])
            .arg(&wma)
            .status()
            .expect("生成 wma 失败");
        assert!(status.success());

        let (_child, rx) = spawn_ffmpeg(&bin, &wma, Duration::ZERO).unwrap();
        let mut deck = PcmDeck::new(rx, 44_100, 2);
        let mut count = 0usize;
        while let Some(s) = deck.next() {
            assert!(s.is_finite());
            count += 1;
            if count > 44_100 {
                break;
            }
        }
        assert!(count > 1_000, "解码出的样本太少: {count}");
    }
}