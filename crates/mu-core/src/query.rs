//! 多条件检索。原版 Mu 的 "Advanced Search" 是一个条件列表 + AND/OR 组合,
//! 这里保留同样的语义,但字段与操作符收敛成枚举,便于 UI 直接渲染成下拉框。

use crate::model::Track;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Genre,
    Format,
    Path,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Title => "标题",
            Field::Artist => "艺人",
            Field::Album => "专辑",
            Field::AlbumArtist => "专辑艺人",
            Field::Genre => "流派",
            Field::Format => "格式",
            Field::Path => "路径",
        }
    }

    fn value<'a>(self, t: &'a Track) -> String {
        match self {
            Field::Title => t.title.clone(),
            Field::Artist => t.artist.clone(),
            Field::Album => t.album.clone(),
            Field::AlbumArtist => t.album_artist.clone(),
            Field::Genre => t.genre.clone(),
            Field::Format => t.format.clone(),
            Field::Path => t.path.to_string_lossy().into_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Contains,
    NotContains,
    Equals,
}

impl Op {
    pub fn label(self) -> &'static str {
        match self {
            Op::Contains => "包含",
            Op::NotContains => "不包含",
            Op::Equals => "等于",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    And,
    Or,
}

#[derive(Debug, Clone)]
pub struct Condition {
    pub field: Field,
    pub op: Op,
    pub value: String,
}

impl Condition {
    pub fn new(field: Field, op: Op, value: impl Into<String>) -> Self {
        Self {
            field,
            op,
            value: value.into(),
        }
    }

    fn matches(&self, t: &Track) -> bool {
        let hay = self.field.value(t).to_lowercase();
        let needle = self.value.to_lowercase();
        match self.op {
            Op::Contains => hay.contains(&needle),
            Op::NotContains => !hay.contains(&needle),
            Op::Equals => hay == needle,
        }
    }
}

/// 空条件列表视为"匹配全部"。
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub conditions: Vec<Condition>,
    pub mode: Option<Mode>,
}

impl Query {
    pub fn mode(&self) -> Mode {
        self.mode.unwrap_or(Mode::And)
    }

    /// 单关键词快速搜索:标题/艺人/专辑任一命中即算命中。
    pub fn quick(keyword: &str) -> Self {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Self::default();
        }
        Self {
            conditions: vec![
                Condition::new(Field::Title, Op::Contains, keyword),
                Condition::new(Field::Artist, Op::Contains, keyword),
                Condition::new(Field::Album, Op::Contains, keyword),
            ],
            mode: Some(Mode::Or),
        }
    }

    pub fn matches(&self, t: &Track) -> bool {
        if self.conditions.is_empty() {
            return true;
        }
        match self.mode() {
            Mode::And => self.conditions.iter().all(|c| c.matches(t)),
            Mode::Or => self.conditions.iter().any(|c| c.matches(t)),
        }
    }

    pub fn filter<'a>(&'a self, tracks: impl IntoIterator<Item = &'a Track>) -> Vec<Track> {
        tracks.into_iter().filter(|t| self.matches(t)).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn track(title: &str, artist: &str) -> Track {
        let mut t = Track::stub(Path::new("a.mp3"));
        t.title = title.into();
        t.artist = artist.into();
        t
    }

    #[test]
    fn quick_search_is_or_across_three_fields() {
        let q = Query::quick("夜");
        assert!(q.matches(&track("夜航星", "不才")));
        assert!(q.matches(&track("x", "夜晚")));
        assert!(!q.matches(&track("白天", "某人")));
    }

    #[test]
    fn and_mode_requires_every_condition() {
        let q = Query {
            conditions: vec![
                Condition::new(Field::Artist, Op::Equals, "不才"),
                Condition::new(Field::Title, Op::Contains, "夜"),
            ],
            mode: Some(Mode::And),
        };
        assert!(q.matches(&track("夜航星", "不才")));
        assert!(!q.matches(&track("夜航星", "别人")));
    }

    #[test]
    fn empty_query_matches_all() {
        let q = Query::default();
        assert_eq!(q.filter([track("a", "b")].iter()).len(), 1);
    }
}