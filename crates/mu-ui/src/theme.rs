//! 15 套配色方案。
//!
//! 方案文本只给四个原色(主色 / 背景 / 文字 / 点缀),界面要用到二十来个色阶,
//! 所以在 Rust 里按背景明暗派生一整套:暗底往上提亮、亮底往下压暗,
//! Slint 那边只负责引用 `Theme.*`,不做任何亮度判断 —— 避免两边各算一套、各自漂移。
//!
//! 注意:Slint 的 global 是**按窗口实例**存的,主窗口和迷你窗各有一份 `Theme`,
//! 所以 apply 必须两边都写,少写一处就会出现"主界面换了色、小窗还是旧的"。

use slint::{Color, ComponentHandle};
use std::path::PathBuf;

use crate::app_ui::{MainWindow, MiniWindow, Theme};

pub struct PaletteDef {
    pub name: &'static str,
    pub group: &'static str,
    /// 主色:按钮 / 选中态。
    pub primary: u32,
    /// 背景:页面底色。
    pub bg: u32,
    /// 文字:正文与标题。
    pub text: u32,
    /// 点缀:播放键 / 进度 / 即时反馈。
    pub accent: u32,
}

/// 顺序与文档一致:浅色 → 办公 → 深色 → 朋克 → 简约 → 柔光。
pub const THEMES: [PaletteDef; 16] = [
    PaletteDef { name: "晨雾蓝", group: "浅色系", primary: 0x5B8DEF, bg: 0xF6F9FF, text: 0x1F2A37, accent: 0xFFB84C },
    PaletteDef { name: "樱粉白", group: "浅色系", primary: 0xF06292, bg: 0xFFF7FA, text: 0x33232A, accent: 0x7C5CFF },
    PaletteDef { name: "薄荷青", group: "浅色系", primary: 0x2FBF9B, bg: 0xF2FBF8, text: 0x19352B, accent: 0xFF8C5A },
    PaletteDef { name: "石墨蓝", group: "办公系", primary: 0x3A5A78, bg: 0xF5F7F9, text: 0x1E2733, accent: 0x4A90D9 },
    PaletteDef { name: "藏青灰", group: "办公系", primary: 0x2C3E50, bg: 0xFAFAFA, text: 0x212529, accent: 0x2E86AB },
    PaletteDef { name: "灰绿米", group: "办公系", primary: 0x4F6E63, bg: 0xF4F6F5, text: 0x243029, accent: 0xB08D57 },
    PaletteDef { name: "暗夜墨蓝", group: "深色系", primary: 0x1E2A3A, bg: 0x0E1420, text: 0xE6EDF5, accent: 0x4C9AFF },
    PaletteDef { name: "深空灰橙", group: "深色系", primary: 0x262626, bg: 0x141414, text: 0xEDEDED, accent: 0xFF8A3D },
    PaletteDef { name: "午夜紫灰", group: "深色系", primary: 0x2A2438, bg: 0x161320, text: 0xE8E6F0, accent: 0xA78BFA },
    PaletteDef { name: "赛博青洋红", group: "朋克系", primary: 0x0ABDC6, bg: 0x000B1E, text: 0xEAFDFF, accent: 0xEA00D9 },
    PaletteDef { name: "电光紫青", group: "朋克系", primary: 0x7B2FF7, bg: 0x0D0B1A, text: 0xE8E6F0, accent: 0x00E5FF },
    PaletteDef { name: "酸绿玫红", group: "朋克系", primary: 0x00F5A0, bg: 0x101014, text: 0xF2FFF8, accent: 0xFF2E88 },
    PaletteDef { name: "极简黑白", group: "简约系", primary: 0x111111, bg: 0xFFFFFF, text: 0x111111, accent: 0x111111 },
    PaletteDef { name: "暖灰单色", group: "简约系", primary: 0x2B2B2B, bg: 0xF7F6F4, text: 0x1A1A1A, accent: 0xD97757 },
    PaletteDef { name: "冷灰蓝点", group: "简约系", primary: 0x111827, bg: 0xFFFFFF, text: 0x111827, accent: 0x2563EB },
    // 柔光:参考文献是"浅灰绿底 + 奶油白浮起卡片 + 松绿主色"的拟物柔光风,
    // 卡片不是靠描边分层,而是靠上下两条柔和渐变 + 外投影,所以单列一个分组。
    PaletteDef { name: "柔光", group: "柔光系", primary: 0x4C7668, bg: 0xE8EDE9, text: 0x2F3734, accent: 0x365C50 },
];

/// 「柔光」这套不只是换色:卡片要浮起来(渐变 + 外投影)、圆角要更圆。
pub const SOFT_THEME: &str = "柔光";

/// 认不出来的名字(或被手工删了)都落到这一套。新装用户默认就是柔光。
pub const DEFAULT_THEME: &str = "柔光";

type Rgb = (u8, u8, u8);

fn rgb(hex: u32) -> Rgb {
    (((hex >> 16) & 0xFF) as u8, ((hex >> 8) & 0xFF) as u8, (hex & 0xFF) as u8)
}

/// 线性混合:`t` 为 b 的占比。
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

/// 感知亮度(0..1),只用来判断"这是深色底吗"和"主色上该放白字还是黑字"。
fn luminance(c: Rgb) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
}

pub fn is_dark(def: &PaletteDef) -> bool {
    luminance(rgb(def.bg)) < 0.35
}

/// 四色铺开成界面要用的全部色阶。
struct Resolved {
    bg: Rgb,
    surface: Rgb,
    surface_alt: Rgb,
    surface_deep: Rgb,
    surface_raise: Rgb,
    row_hover: Rgb,
    selection: Rgb,
    border: Rgb,
    border_strong: Rgb,
    input_bg: Rgb,
    text: Rgb,
    text_muted: Rgb,
    text_faint: Rgb,
    primary: Rgb,
    primary_hover: Rgb,
    on_primary: Rgb,
    /// 主色上的前景是不是深色 —— 图标没法染色,只能靠它挑浅色图还是深色图。
    on_primary_dark: bool,
    accent: Rgb,
    danger: Rgb,
    track: Rgb,
    /// 卡片渐变的上下两端。普通配色两端同色(等于平面卡片),柔光是一浅一深的浮起面。
    card_hi: Rgb,
    card_lo: Rgb,
    /// 卡片外投影;不用柔光时给全透明,Slint 那边直接照读。
    shadow: Color,
    soft: bool,
    scrim_alpha: u8,
    dark: bool,
}

fn resolve(def: &PaletteDef) -> Resolved {
    let bg = rgb(def.bg);
    let text = rgb(def.text);
    let primary = rgb(def.primary);
    let accent = rgb(def.accent);
    let dark = luminance(bg) < 0.35;

    let white = (255u8, 255u8, 255u8);
    let black = (0u8, 0u8, 0u8);

    // 深色底:所有层级靠"往白里混"提亮;亮色底反过来往黑里压,才不会糊成一片。
    let (surface, surface_alt, surface_deep, surface_raise, row_hover, input_bg) = if dark {
        (
            mix(bg, white, 0.055),
            mix(bg, white, 0.085),
            mix(bg, black, 0.35),
            mix(bg, white, 0.14),
            mix(bg, white, 0.07),
            mix(bg, white, 0.10),
        )
    } else {
        (
            mix(bg, black, 0.030),
            mix(bg, black, 0.050),
            mix(bg, black, 0.080),
            mix(bg, black, 0.105),
            mix(bg, black, 0.050),
            mix(bg, black, 0.050),
        )
    };

    let border = if dark { mix(bg, white, 0.16) } else { mix(bg, text, 0.14) };
    let border_strong = if dark { mix(bg, white, 0.24) } else { mix(bg, text, 0.26) };
    // 浅色底上 faint 要再多压一点,否则时长/专辑名这类次要文字对比度掉到 3:1 以下。
    let (text_muted, text_faint) = if dark {
        (mix(bg, text, 0.68), mix(bg, text, 0.42))
    } else {
        (mix(bg, text, 0.76), mix(bg, text, 0.56))
    };
    let primary_hover = if dark { mix(primary, white, 0.18) } else { mix(primary, black, 0.14) };
    // 主色上的字:白字和深字各算一次对比度,取更高的那个。
    // 单看"亮度 > 0.5 就压深字"不够 —— 薄荷青(#2FBF9B)亮度 0.42,白字只有 2.3:1,深字有 8:1。
    let ink = (17u8, 20u8, 26u8);
    let l = luminance(primary);
    let with_white = 1.05 / (l + 0.05);
    let with_ink = (l + 0.05) / (luminance(ink) + 0.05);
    let on_primary_dark = with_ink >= with_white;
    let on_primary = if on_primary_dark { ink } else { white };
    let selection = mix(surface, primary, 0.20);
    let track = mix(surface, primary, 0.22);
    let danger = if dark { (255u8, 139u8, 139u8) } else { (200u8, 46u8, 46u8) };
    let scrim_alpha = if dark { 200u8 } else { 90u8 };

    // 柔光:卡片比底色更亮(近白的奶油面),阴影用底色压暗的灰绿,不描边。
    let soft = def.name == SOFT_THEME;
    let (card_hi, card_lo, shadow) = if soft {
        (
            mix(bg, white, 0.86),
            mix(bg, white, 0.08),
            Color::from_argb_u8(66, 118, 134, 126),
        )
    } else if dark {
        (surface, surface, Color::from_argb_u8(0, 0, 0, 0))
    } else {
        (surface, surface, Color::from_argb_u8(0, 0, 0, 0))
    };

    Resolved {
        bg, surface, surface_alt, surface_deep, surface_raise, row_hover, selection,
        border, border_strong, input_bg, text, text_muted, text_faint,
        primary, primary_hover, on_primary, on_primary_dark, accent, danger, track,
        card_hi, card_lo, shadow, soft, scrim_alpha, dark,
    }
}

/// 写进某个窗口的 `Theme`(每个窗口一份,必须逐个写)。
fn write(g: Theme<'_>, r: &Resolved) {
    let c = |x: Rgb| Color::from_rgb_u8(x.0, x.1, x.2);
    g.set_bg(c(r.bg));
    g.set_surface(c(r.surface));
    g.set_surface_alt(c(r.surface_alt));
    g.set_surface_deep(c(r.surface_deep));
    g.set_surface_raise(c(r.surface_raise));
    g.set_row_hover(c(r.row_hover));
    g.set_selection(c(r.selection));
    g.set_border(c(r.border));
    g.set_border_strong(c(r.border_strong));
    g.set_input_bg(c(r.input_bg));
    g.set_text(c(r.text));
    g.set_text_muted(c(r.text_muted));
    g.set_text_faint(c(r.text_faint));
    g.set_primary(c(r.primary));
    g.set_primary_hover(c(r.primary_hover));
    g.set_on_primary(c(r.on_primary));
    g.set_on_primary_dark(r.on_primary_dark);
    g.set_accent(c(r.accent));
    g.set_danger(c(r.danger));
    g.set_track(c(r.track));
    g.set_card_hi(c(r.card_hi));
    g.set_card_lo(c(r.card_lo));
    g.set_shadow(r.shadow);
    g.set_soft(r.soft);
    g.set_scrim(Color::from_argb_u8(r.scrim_alpha, 0, 0, 0));
    g.set_dark(r.dark);
}

/// 套用一套配色:主窗口 + 迷你窗都写。
pub fn apply(ui: &MainWindow, mini: &MiniWindow, def: &PaletteDef) {
    let r = resolve(def);
    write(ui.global::<Theme>(), &r);
    write(mini.global::<Theme>(), &r);
}

pub fn index_of(name: &str) -> Option<usize> {
    THEMES.iter().position(|t| t.name == name)
}

/// `%APPDATA%\mu\theme.txt`,其它平台落到 `$XDG_CONFIG_HOME/mu` 或 `~/.config/mu`。
pub fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("mu").join("theme.txt")
}

pub fn load_saved() -> usize {
    let text = std::fs::read_to_string(config_path()).unwrap_or_default();
    index_of(text.trim()).unwrap_or_else(|| index_of(DEFAULT_THEME).unwrap_or(0))
}

pub fn save(name: &str) {
    let path = config_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(err) = std::fs::write(&path, name) {
        tracing::warn!("配色写入失败({}):{err}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_palettes_have_distinct_names() {
        let mut names: Vec<&str> = THEMES.iter().map(|t| t.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 16);
    }

    #[test]
    fn dark_flag_follows_background() {
        for t in &THEMES {
            let dark = is_dark(t);
            match t.group {
                "深色系" | "朋克系" => assert!(dark, "{} 应该是深色底", t.name),
                "浅色系" | "办公系" | "简约系" | "柔光系" => assert!(!dark, "{} 应该是浅色底", t.name),
                other => panic!("未知分组 {other}"),
            }
        }
    }

    #[test]
    fn on_primary_keeps_contrast() {
        for t in &THEMES {
            let r = resolve(t);
            let p = luminance(r.primary);
            let on = luminance(r.on_primary);
            let ratio = (p + 0.05) / (on + 0.05);
            let ratio = if ratio < 1.0 { 1.0 / ratio } else { ratio };
            assert!(ratio >= 3.0, "{} 主色上的文字对比度只有 {ratio:.1}", t.name);
        }
    }

    #[test]
    fn body_text_beats_background() {
        for t in &THEMES {
            let r = resolve(t);
            let a = luminance(r.text) + 0.05;
            let b = luminance(r.bg) + 0.05;
            let ratio = if a > b { a / b } else { b / a };
            assert!(ratio >= 4.5, "{} 正文对比度只有 {ratio:.1}", t.name);
        }
    }

    #[test]
    fn muted_text_stays_readable() {
        for t in &THEMES {
            let r = resolve(t);
            let a = luminance(r.text_faint) + 0.05;
            let b = luminance(r.bg) + 0.05;
            let ratio = if a > b { a / b } else { b / a };
            assert!(ratio >= 3.0, "{} 次要文字对比度只有 {ratio:.1}", t.name);
        }
    }

    #[test]
    fn default_theme_is_soft() {
        assert_eq!(index_of(DEFAULT_THEME), Some(THEMES.len() - 1));
        assert_eq!(DEFAULT_THEME, SOFT_THEME);
    }

    #[test]
    fn saved_name_round_trips() {
        assert_eq!(index_of("酸绿玫红").map(|i| THEMES[i].bg), Some(0x101014));
        assert_eq!(index_of("柔光").map(|i| THEMES[i].primary), Some(0x4C7668));
        assert!(index_of("不存在的主题").is_none());
    }

    /// 柔光是唯一一套"浮起卡片"的配色:卡片两端色必须一浅一深,否则卡片会隐形。
    #[test]
    fn soft_theme_has_floating_cards() {
        for t in &THEMES {
            let r = resolve(t);
            if t.name == SOFT_THEME {
                assert!(r.soft);
                assert_ne!(r.card_hi, r.card_lo, "柔光卡片的两端色不能相同");
                assert!(luminance(r.card_hi) > luminance(r.bg), "柔光卡片应比底色更亮");
            } else {
                assert!(!r.soft, "{} 不该走浮起卡片", t.name);
                assert_eq!(r.card_hi, r.card_lo);
            }
        }
    }

    /// 图标不能染色,只能靠 on_primary_dark 挑深/浅两套 SVG,所以它必须和 on_primary 严格一致。
    #[test]
    fn icon_choice_matches_on_primary() {
        let ink = (17u8, 20u8, 26u8);
        for t in &THEMES {
            let r = resolve(t);
            assert_eq!(r.on_primary_dark, r.on_primary == ink, "{} 的主色前景色与图标选择不一致", t.name);
        }
        // 亮主色(薄荷青 #2FBF9B)必须是深色前景,否则白图标/白字在亮底上看不见。
        let mint = THEMES.iter().find(|t| t.name == "薄荷青").unwrap();
        assert!(resolve(mint).on_primary_dark);
    }
}