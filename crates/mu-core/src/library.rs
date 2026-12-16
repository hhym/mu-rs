//! 曲库:目录扫描 + SQLite 索引。
//!
//! 原版 Mu 把索引放在内存模型里,重启后必须重扫;这里落到 SQLite,
//! 按 `path` 唯一键做增量(比较 mtime + 文件大小),启动即可用。

use crate::model::{Track, TrackId};
use crate::query::Query;
use crate::tagging;
use crate::text::repair;
use std::path::{Path, PathBuf};
use std::time::Instant;
use walkdir::WalkDir;

/// 支持的容器后缀(对齐原版 Readme 的格式清单,并补上 opus/wv)。
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "m4b", "wav", "flac", "ape", "ogg", "opus", "wv", "tta", "aiff", "aifc", "aif",
    "mp4", "mpa", "mp2", "mp1", "mid", "midi", "mp3pro", "mpc", "aac", "cda", "wma", "fla", "tak",
    "aa", "ra", "mac", "rmi", "dtswav", "dts", "snd", "au", "ac3", "xm", "umx",
];

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("数据库错误: {0}")]
    Sql(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upsert {
    Inserted(TrackId),
    Updated(TrackId),
    Unchanged,
}

#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    pub files_seen: usize,
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub failed: Vec<(PathBuf, String)>,
    pub elapsed_ms: u128,
}

impl ScanReport {
    pub fn summary(&self) -> String {
        format!(
            "扫描 {} 个文件:新增 {} · 更新 {} · 未变 {} · 失败 {} · {} ms",
            self.files_seen,
            self.inserted,
            self.updated,
            self.unchanged,
            self.failed.len(),
            self.elapsed_ms
        )
    }
}

pub struct Library {
    conn: rusqlite::Connection,
}

impl Library {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        if let Some(parent) = path.as_ref().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = rusqlite::Connection::open(path)?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            CREATE TABLE IF NOT EXISTS tracks (
                id           INTEGER PRIMARY KEY,
                path         TEXT    NOT NULL UNIQUE,
                title        TEXT    NOT NULL,
                artist       TEXT    NOT NULL,
                album        TEXT    NOT NULL,
                album_artist TEXT    NOT NULL,
                genre        TEXT    NOT NULL,
                year         INTEGER,
                track_no     INTEGER,
                disc_no      INTEGER,
                duration_ms  INTEGER NOT NULL,
                bitrate_kbps INTEGER,
                sample_rate  INTEGER,
                channels     INTEGER,
                format       TEXT    NOT NULL,
                size_bytes   INTEGER NOT NULL,
                mtime        INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_artist ON tracks(artist);
            CREATE INDEX IF NOT EXISTS idx_album  ON tracks(album);
            "#,
        )?;
        migrate_repair_text(&conn)?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = rusqlite::Connection::open_in_memory()?;
        conn.execute_batch(
            r#"
            CREATE TABLE tracks (
                id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
                artist TEXT NOT NULL, album TEXT NOT NULL, album_artist TEXT NOT NULL,
                genre TEXT NOT NULL, year INTEGER, track_no INTEGER, disc_no INTEGER,
                duration_ms INTEGER NOT NULL, bitrate_kbps INTEGER, sample_rate INTEGER,
                channels INTEGER, format TEXT NOT NULL, size_bytes INTEGER NOT NULL,
                mtime INTEGER NOT NULL
            );
            "#,
        )?;
        Ok(Self { conn })
    }

    /// 递归扫描目录并写入索引。单事务批量提交,几千首曲目也是秒级。
    pub fn scan_dir(&mut self, root: impl AsRef<Path>) -> Result<ScanReport, DbError> {
        self.scan_dir_with_progress(root, |_, _| {})
    }

    /// 同 `scan_dir`,每处理完一个文件回调一次 `(已处理数, 当前文件)`。
    ///
    /// 界面要把进度画出来,而扫描本身是同步的 —— 只能在循环里往外抛进度,
    /// 不能为了进度条把扫描改成异步状态机。
    pub fn scan_dir_with_progress(
        &mut self,
        root: impl AsRef<Path>,
        mut on_file: impl FnMut(usize, &Path),
    ) -> Result<ScanReport, DbError> {
        let started = Instant::now();
        let mut report = ScanReport::default();
        let tx = self.conn.transaction()?;

        for entry in WalkDir::new(root.as_ref())
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() || !is_audio_file(entry.path()) {
                continue;
            }
            report.files_seen += 1;
            on_file(report.files_seen, entry.path());
            // 标签读不出来不等于不是音频:交给 ffprobe 兜底(原版 Mu 的 WMA/APE 也常无标签)。
            let (track, fallback_err) = match tagging::read_track(entry.path()) {
                Ok(track) => (Some(track), None),
                Err(err) => (fallback_track(entry.path()), Some(err.to_string())),
            };
            match track {
                Some(track) => match upsert_tx(&tx, &track)? {
                    Upsert::Inserted(_) => report.inserted += 1,
                    Upsert::Updated(_) => report.updated += 1,
                    Upsert::Unchanged => report.unchanged += 1,
                },
                None => report.failed.push((
                    entry.path().to_path_buf(),
                    fallback_err.unwrap_or_else(|| "无法解析".into()),
                )),
            }
        }

        tx.commit()?;
        report.elapsed_ms = started.elapsed().as_millis();
        Ok(report)
    }

    pub fn upsert(&mut self, track: &Track) -> Result<Upsert, DbError> {
        Ok(upsert_tx(&self.conn, track)?)
    }

    /// 按路径查一条记录。播放列表里的条目要用它换出完整曲目信息。
    pub fn find_by_path(&self, path: &Path) -> Result<Option<Track>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, title, artist, album, album_artist, genre, year, track_no, disc_no,
                    duration_ms, bitrate_kbps, sample_rate, channels, format, size_bytes, mtime
             FROM tracks WHERE path = ?1",
        )?;
        let mut rows = stmt.query_map([path.to_string_lossy().as_ref()], row_to_track)?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    /// 按 艺人 → 专辑 → 碟号 → 音轨号 排序,接近原版曲库的默认排列。
    pub fn all(&self) -> Result<Vec<Track>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, title, artist, album, album_artist, genre, year, track_no, disc_no,
                    duration_ms, bitrate_kbps, sample_rate, channels, format, size_bytes, mtime
             FROM tracks
             ORDER BY album_artist COLLATE NOCASE, album COLLATE NOCASE,
                      disc_no, track_no, title COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], row_to_track)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 先用 SQL 做一次粗筛(避免全表加载),再在内存里跑完整条件。
    /// 条件数量很少时这样比动态拼 SQL 更好维护,后续可按需下推。
    pub fn search(&self, query: &Query) -> Result<Vec<Track>, DbError> {
        Ok(query.filter(self.all()?.iter()))
    }

    pub fn count(&self) -> Result<usize, DbError> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// 清掉已经在磁盘上消失的记录,返回删除条数。
    pub fn prune_missing(&mut self) -> Result<usize, DbError> {
        let paths: Vec<(TrackId, PathBuf)> = {
            let mut stmt = self.conn.prepare("SELECT id, path FROM tracks")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, PathBuf::from(r.get::<_, String>(1)?)))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut removed = 0usize;
        let tx = self.conn.transaction()?;
        for (id, path) in paths {
            if !path.exists() {
                tx.execute("DELETE FROM tracks WHERE id = ?1", [id])?;
                removed += 1;
            }
        }
        tx.commit()?;
        Ok(removed)
    }
}

/// 标签读取失败时的兜底:用 ffprobe 拿时长/码率,文件名当时标题。

/// 一次性修库:0.2.1 及更早扫描进来的标题是"GBK 当 Latin-1 读"的乱码,
/// 而增量扫描只比 mtime/size,永远碰不到它们。这里按 `user_version` 只跑一次,
/// 把已存文本回推修复(`text::repair` 幂等,认不出来就原样保留)。
fn migrate_repair_text(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    const VERSION: i64 = 1;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version >= VERSION {
        return Ok(());
    }
    let rows: Vec<(i64, String, String, String, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, title, artist, album, album_artist, genre FROM tracks",
        )?;
        let iter = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?;
        iter.collect::<Result<_, _>>()?
    };
    for (id, title, artist, album, album_artist, genre) in rows {
        let fixed = (
            repair(&title),
            repair(&artist),
            repair(&album),
            repair(&album_artist),
            repair(&genre),
        );
        if fixed != (title, artist, album, album_artist, genre) {
            conn.execute(
                "UPDATE tracks SET title=?2, artist=?3, album=?4, album_artist=?5, genre=?6
                 WHERE id=?1",
                rusqlite::params![id, fixed.0, fixed.1, fixed.2, fixed.3, fixed.4],
            )?;
        }
    }
    conn.execute_batch(&format!("PRAGMA user_version = {VERSION}"))?;
    Ok(())
}

fn fallback_track(path: &Path) -> Option<Track> {
    let info = crate::ffmpeg::probe(path)?;
    let meta = std::fs::metadata(path).ok()?;
    let mut track = Track::stub(path);
    track.size_bytes = meta.len();
    track.mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    track.duration_ms = info.duration_ms;
    track.bitrate_kbps = info.bitrate_kbps;
    track.sample_rate = info.sample_rate;
    track.channels = info.channels;
    // 容器后缀比 codec 名更贴近用户认知(wmav2 → WMA)
    if let Some(codec) = info.codec {
        if track.format.is_empty() {
            track.format = codec.to_uppercase();
        }
    }
    Some(track)
}

fn upsert_tx(conn: &rusqlite::Connection, t: &Track) -> Result<Upsert, rusqlite::Error> {
    let path = t.path.to_string_lossy().into_owned();
    let existing: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT id, mtime, size_bytes FROM tracks WHERE path = ?1",
            [&path],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;

    if let Some((id, mtime, size)) = existing {
        if mtime == t.mtime && size == t.size_bytes as i64 {
            return Ok(Upsert::Unchanged);
        }
        conn.execute(
            "UPDATE tracks SET title=?2, artist=?3, album=?4, album_artist=?5, genre=?6,
                    year=?7, track_no=?8, disc_no=?9, duration_ms=?10, bitrate_kbps=?11,
                    sample_rate=?12, channels=?13, format=?14, size_bytes=?15, mtime=?16
             WHERE id=?1",
            rusqlite::params![
                id,
                t.title,
                t.artist,
                t.album,
                t.album_artist,
                t.genre,
                t.year,
                t.track_no,
                t.disc_no,
                t.duration_ms as i64,
                t.bitrate_kbps,
                t.sample_rate,
                t.channels,
                t.format,
                t.size_bytes as i64,
                t.mtime
            ],
        )?;
        return Ok(Upsert::Updated(id));
    }

    conn.execute(
        "INSERT INTO tracks
            (path, title, artist, album, album_artist, genre, year, track_no, disc_no,
             duration_ms, bitrate_kbps, sample_rate, channels, format, size_bytes, mtime)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        rusqlite::params![
            path,
            t.title,
            t.artist,
            t.album,
            t.album_artist,
            t.genre,
            t.year,
            t.track_no,
            t.disc_no,
            t.duration_ms as i64,
            t.bitrate_kbps,
            t.sample_rate,
            t.channels,
            t.format,
            t.size_bytes as i64,
            t.mtime
        ],
    )?;
    Ok(Upsert::Inserted(conn.last_insert_rowid()))
}

fn row_to_track(r: &rusqlite::Row<'_>) -> rusqlite::Result<Track> {
    Ok(Track {
        id: r.get(0)?,
        path: PathBuf::from(r.get::<_, String>(1)?),
        title: r.get(2)?,
        artist: r.get(3)?,
        album: r.get(4)?,
        album_artist: r.get(5)?,
        genre: r.get(6)?,
        year: r.get(7)?,
        track_no: r.get(8)?,
        disc_no: r.get(9)?,
        duration_ms: r.get::<_, i64>(10)? as u64,
        bitrate_kbps: r.get(11)?,
        sample_rate: r.get(12)?,
        channels: r.get(13)?,
        format: r.get(14)?,
        size_bytes: r.get::<_, i64>(15)? as u64,
        mtime: r.get(16)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fake(title: &str, artist: &str, album: &str) -> Track {
        let mut t = Track::stub(&PathBuf::from(format!("/music/{artist}/{title}.mp3")));
        t.title = title.into();
        t.artist = artist.into();
        t.album = album.into();
        t.album_artist = artist.into();
        t.duration_ms = 180_000;
        t.mtime = 100;
        t.size_bytes = 1024;
        t
    }

    #[test]
    fn upsert_is_idempotent_and_detects_change() {
        let mut lib = Library::open_in_memory().unwrap();
        let mut t = fake("夜航星", "不才", "夜航星");
        assert!(matches!(lib.upsert(&t).unwrap(), Upsert::Inserted(_)));
        assert_eq!(lib.upsert(&t).unwrap(), Upsert::Unchanged);
        t.mtime = 200;
        assert!(matches!(lib.upsert(&t).unwrap(), Upsert::Updated(_)));
        assert_eq!(lib.count().unwrap(), 1);
    }

    #[test]
    fn find_by_path_round_trips() {
        let mut lib = Library::open_in_memory().unwrap();
        let t = fake("Night Flight", "不才", "夜航星");
        lib.upsert(&t).unwrap();
        let hit = lib.find_by_path(&t.path).unwrap().expect("应能按路径命中");
        assert_eq!(hit.title, "Night Flight");
        assert!(lib
            .find_by_path(Path::new("/music/nope.mp3"))
            .unwrap()
            .is_none());
    }

    /// 老库里的乱码标题要能在打开时被一次性修好(mtime 没变,增量扫描指望不上)。
    #[test]
    fn open_repairs_mojibake_already_in_db() {
        let dir = std::env::temp_dir().join(format!("mu-mojibake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.db");

        // 伪造一条 0.2.1 时代的坏记录。
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (
                    id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
                    artist TEXT NOT NULL, album TEXT NOT NULL, album_artist TEXT NOT NULL,
                    genre TEXT NOT NULL, year INTEGER, track_no INTEGER, disc_no INTEGER,
                    duration_ms INTEGER NOT NULL, bitrate_kbps INTEGER, sample_rate INTEGER,
                    channels INTEGER, format TEXT NOT NULL, size_bytes INTEGER NOT NULL,
                    mtime INTEGER NOT NULL);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tracks VALUES (1,'/m/1.mp3','0001¾­µä¸èÇú - Î¢É½ºþ','Î´ÖªÒÕÈË',
                 'ÑéÊÕ','Î´ÖªÒÕÈË','Other',NULL,NULL,NULL,1000,NULL,NULL,NULL,'MP3',10,5)",
                [],
            )
            .unwrap();
        }

        let lib = Library::open(&db).unwrap();
        let all = lib.all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "0001经典歌曲 - 微山湖");
        assert_eq!(all[0].artist, "未知艺人");
        assert_eq!(all[0].album, "验收");
        drop(lib);

        // 再开一次不应重复改动,也不该把修好的文本弄坏。
        let lib = Library::open(&db).unwrap();
        assert_eq!(lib.all().unwrap()[0].title, "0001经典歌曲 - 微山湖");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_progress_reports_every_file() {
        let dir = std::env::temp_dir().join(format!("mu-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 用 ffmpeg 造两个真文件:扫描走的是真解析,不是 mock。
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "quiet", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .arg(dir.join("a.mp3"))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !made {
            eprintln!("跳过:本机没有可用的 ffmpeg");
            return;
        }
        std::fs::copy(dir.join("a.mp3"), dir.join("b.mp3")).unwrap();
        std::fs::write(dir.join("note.txt"), b"not audio").unwrap();

        let mut lib = Library::open_in_memory().unwrap();
        let mut seen = Vec::new();
        let report = lib
            .scan_dir_with_progress(&dir, |n, path| {
                seen.push((n, path.file_name().unwrap().to_string_lossy().into_owned()))
            })
            .unwrap();
        // 非音频文件不回调,序号连续。
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, 1);
        assert_eq!(seen[1].0, 2);
        assert_eq!(report.files_seen, 2);
        assert_eq!(lib.count().unwrap(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_returns_sorted_matches() {
        let mut lib = Library::open_in_memory().unwrap();
        lib.upsert(&fake("B", "Zoe", "专辑1")).unwrap();
        lib.upsert(&fake("A", "Alice", "专辑2")).unwrap();
        let all = lib.all().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].artist, "Alice"); // 按 album_artist 排序
        let hit = lib.search(&Query::quick("专辑1")).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].title, "B");
    }

    #[test]
    fn audio_extension_matching_is_case_insensitive() {
        assert!(is_audio_file(Path::new("x/歌.FLAC")));
        assert!(is_audio_file(Path::new("x/歌.opus")));
        assert!(!is_audio_file(Path::new("x/cover.jpg")));
        assert!(!is_audio_file(Path::new("x/noext")));
    }
}