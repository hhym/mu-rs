//! 播放队列:顺序 / 列表循环 / 单曲循环 / 随机,以及"上一首、下一首"的索引推进。
//! 与 UI 和播放引擎解耦,便于单测。

use crate::model::{Track, TrackId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn label(self) -> &'static str {
        match self {
            Repeat::Off => "顺序播放",
            Repeat::All => "列表循环",
            Repeat::One => "单曲循环",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Debug, Default)]
pub struct Queue {
    items: Vec<Track>,
    cursor: Option<usize>,
    repeat: Repeat,
    shuffle: bool,
    /// 随机播放时的历史栈,保证"上一首"可用。
    history: Vec<usize>,
    rng_state: u64,
}

impl Queue {
    pub fn new() -> Self {
        Self {
            rng_state: 0x9E37_79B9_7F4A_7C15,
            repeat: Repeat::Off,
            ..Default::default()
        }
    }

    pub fn set_items(&mut self, items: Vec<Track>) {
        self.items = items;
        self.history.clear();
        self.cursor = None;
    }

    pub fn items(&self) -> &[Track] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn set_repeat(&mut self, r: Repeat) {
        self.repeat = r;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
    }

    pub fn current_index(&self) -> Option<usize> {
        self.cursor
    }

    pub fn current(&self) -> Option<&Track> {
        self.cursor.and_then(|i| self.items.get(i))
    }

    pub fn set_current(&mut self, index: usize) -> Option<&Track> {
        if index >= self.items.len() {
            return None;
        }
        if let Some(prev) = self.cursor {
            self.history.push(prev);
        }
        self.cursor = Some(index);
        self.current()
    }

    /// 推进到下一首。返回 `None` 表示队列播完(应停止播放)。
    pub fn advance(&mut self) -> Option<&Track> {
        if self.items.is_empty() {
            return None;
        }
        let next = match (self.repeat, self.shuffle) {
            (Repeat::One, _) => self.cursor,
            (_, true) => {
                // xorshift64:无外部依赖的确定性伪随机,方便测试
                self.rng_state ^= self.rng_state << 13;
                self.rng_state ^= self.rng_state >> 7;
                self.rng_state ^= self.rng_state << 17;
                if self.items.len() == 1 {
                    Some(0)
                } else {
                    Some((self.rng_state % self.items.len() as u64) as usize)
                }
            }
            (Repeat::All, false) => Some(match self.cursor {
                Some(i) => (i + 1) % self.items.len(),
                None => 0,
            }),
            (Repeat::Off, false) => match self.cursor {
                Some(i) if i + 1 < self.items.len() => Some(i + 1),
                Some(_) => None,
                None => Some(0),
            },
        };
        match next {
            Some(i) => {
                if let Some(prev) = self.cursor {
                    self.history.push(prev);
                }
                self.cursor = Some(i);
                self.current()
            }
            None => {
                self.cursor = None;
                None
            }
        }
    }

    pub fn rewind(&mut self) -> Option<&Track> {
        if self.items.is_empty() {
            return None;
        }
        let prev = match self.history.pop() {
            Some(i) => Some(i),
            None => match self.cursor {
                Some(i) if i > 0 => Some(i - 1),
                Some(_) => {
                    if self.repeat == Repeat::All {
                        Some(self.items.len() - 1)
                    } else {
                        Some(0)
                    }
                }
                None => Some(0),
            },
        };
        self.cursor = prev;
        self.current()
    }

    /// 在队列里定位某条曲目(按数据库 id)。
    pub fn index_of(&self, id: TrackId) -> Option<usize> {
        self.items.iter().position(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tracks(n: usize) -> Vec<Track> {
        (0..n)
            .map(|i| {
                let mut t = Track::stub(&PathBuf::from(format!("{i}.mp3")));
                t.id = i as TrackId;
                t.title = format!("t{i}");
                t
            })
            .collect()
    }

    #[test]
    fn sequential_stops_at_end() {
        let mut q = Queue::new();
        q.set_items(tracks(2));
        assert_eq!(q.advance().unwrap().title, "t0");
        assert_eq!(q.advance().unwrap().title, "t1");
        assert!(q.advance().is_none());
    }

    #[test]
    fn repeat_all_wraps() {
        let mut q = Queue::new();
        q.set_items(tracks(2));
        q.set_repeat(Repeat::All);
        q.set_current(1);
        assert_eq!(q.advance().unwrap().title, "t0");
    }

    #[test]
    fn repeat_one_stays() {
        let mut q = Queue::new();
        q.set_items(tracks(3));
        q.set_repeat(Repeat::One);
        q.set_current(1);
        assert_eq!(q.advance().unwrap().title, "t1");
        assert_eq!(q.advance().unwrap().title, "t1");
    }

    #[test]
    fn rewind_walks_back_without_history() {
        let mut q = Queue::new();
        q.set_items(tracks(3));
        q.set_current(2);
        assert_eq!(q.rewind().unwrap().title, "t1");
        assert_eq!(q.rewind().unwrap().title, "t0");
    }

    #[test]
    fn rewind_prefers_history_stack() {
        let mut q = Queue::new();
        q.set_items(tracks(3));
        q.set_current(2); // 历史:[]
        q.set_current(1); // 历史:[2]
        assert_eq!(q.rewind().unwrap().title, "t2");
    }

    #[test]
    fn shuffle_stays_in_bounds() {
        let mut q = Queue::new();
        q.set_items(tracks(5));
        q.set_shuffle(true);
        for _ in 0..50 {
            let t = q.advance().unwrap();
            assert!(t.title.starts_with('t'));
        }
    }
}