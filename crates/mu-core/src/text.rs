//! 文本编码修复。
//!
//! 中文圈里大量老 MP3 的 ID3v2 帧把编码字节写成 `0x00`(声明 ISO-8859-1),
//! 实际内容却是 GBK 字节。`lofty` 严格照声明解码,于是曲名变成
//! `0001¾­µä¸èÇú - Î¢É½ºþ` 这种"半个汉字 + 一堆重音符号"的乱码。
//!
//! 这里在解析层做一次**可逆回推**:把已经按 Latin-1 解出来的字符串还原成
//! 原始字节,再重新判断是 UTF-8 还是 GBK。只有当回推结果确实是像样的中文
//! (`UTF-8` 严格合法,或 `GBK` 全表命中且解出 CJK)时才替换,否则原样返回 ——
//! 宁可留一个重音符号,也不能把正常的西文歌名改坏。
//!
//! 同一份逻辑也用于 `.lrc` / 播放列表等整文件解码(`decode_bytes`)。

use encoding_rs::GBK;

/// 是否含 CJK(汉字/假名/全角标点)。
pub fn has_cjk(s: &str) -> bool {
    cjk_count(s) > 0
}

fn cjk_count(s: &str) -> usize {
    s.chars()
        .filter(|c| {
            matches!(*c as u32,
                0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
                | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
        })
        .count()
}

/// 把"被当成单字节字符集解出来"的字符串还原成原始字节。
///
/// 两个可能的来路都认:真 Latin-1(0x80..0xFF 一一对应)和 Windows-1252
/// (`0x80..0x9F` 那一段被映射成 `œ € ™` 之类的符号,Windows 上更常见)。
fn to_original_bytes(s: &str) -> Option<Vec<u8>> {
    if s.chars().all(|c| (c as u32) <= 0xFF) {
        return Some(s.chars().map(|c| c as u32 as u8).collect());
    }
    let (cow, _, had_errors) = encoding_rs::WINDOWS_1252.encode(s);
    if !had_errors && !cow.is_empty() {
        return Some(cow.into_owned());
    }
    None
}

/// 尝试把一段字节解成"像样的文本";失败返回 `None`。
fn decode_strict(bytes: &[u8]) -> Option<String> {
    // 1) 本来就是合法 UTF-8(常见于声明 0x00 但实际写 UTF-8 的标签)。
    if let Ok(s) = std::str::from_utf8(bytes) {
        if has_cjk(s) {
            return Some(s.to_string());
        }
        return None;
    }
    // 2) GBK(大陆老工具、千千静听、酷狗等的默认编码)。
    //    单字节的西文重音也能拼出个别合法 GBK 双字节(如 `ö`+`r`),
    //    所以要求解出来的汉字至少两个,避免把 `Björk` 改成 `Bj鰎k`。
    let (cow, _, had_errors) = GBK.decode(bytes);
    if !had_errors && cjk_count(&cow) >= 2 {
        return Some(cow.into_owned());
    }
    None
}

/// 修复单条字符串的乱码;不认识就原样返回。
pub fn repair(s: &str) -> String {
    if s.is_empty() || has_cjk(s) {
        return s.to_string();
    }
    let Some(bytes) = to_original_bytes(s) else {
        return s.to_string();
    };
    decode_strict(&bytes).unwrap_or_else(|| s.to_string())
}

/// 整文件/整段落解码:认 BOM,否则 UTF-8 → GBK → 有损 UTF-8。
pub fn decode_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let (cow, _, had_errors) = GBK.decode(bytes);
    if !had_errors {
        return cow.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_gbk_declared_as_latin1() {
        // "经典歌曲 - 微山湖" 的 GBK 字节被当成 Latin-1 解出来的样子。
        let broken = "0001¾­µä¸èÇú - Î¢É½ºþ";
        assert_eq!(repair(broken), "0001经典歌曲 - 微山湖");
    }

    #[test]
    fn repairs_utf8_declared_as_latin1() {
        let broken = "å¤œèˆªæ˜Ÿ";
        assert_eq!(repair(broken), "夜航星");
    }

    #[test]
    fn leaves_ascii_and_real_latin1_alone() {
        assert_eq!(repair("Coldplay - Yellow"), "Coldplay - Yellow");
        assert_eq!(repair("Café del Mar"), "Café del Mar");
        assert_eq!(repair("Björk"), "Björk");
        assert_eq!(repair(""), "");
    }

    #[test]
    fn leaves_proper_chinese_alone() {
        assert_eq!(repair("夜航星"), "夜航星");
        assert_eq!(repair("测试音 A"), "测试音 A");
    }

    #[test]
    fn decodes_files_with_bom_and_gbk() {
        assert_eq!(decode_bytes(b"\xEF\xBB\xBF\xE5\xA4\x9C"), "夜");
        let gbk = [0xBE, 0xAD, 0xB5, 0xE4]; // 经典
        assert_eq!(decode_bytes(&gbk), "经典");
        let utf16le = [0xFF, 0xFE, 0x1C, 0x59]; // 夜
        assert_eq!(decode_bytes(&utf16le), "夜");
        assert_eq!(decode_bytes(b"plain ascii"), "plain ascii");
    }

    #[test]
    fn repairs_cp1252_round_trip() {
        // Windows 上很多解码器给的是 CP1252 而不是真 Latin-1(0x9C → œ)。
        assert_eq!(repair("Bj\u{00F6}rk"), "Bj\u{00F6}rk");
        assert_eq!(repair("â€œhelloâ€\u{009D}"), "â€œhelloâ€\u{009D}");
    }

    #[test]
    fn does_not_touch_normal_text() {
        for s in ["夜航星", "Coldplay", "Ã©tude", "100% Pure"] {
            assert_eq!(repair(s), s, "{s} 不该被改写");
        }
    }
}