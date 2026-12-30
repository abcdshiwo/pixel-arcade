use std::sync::OnceLock;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use image::RgbaImage;

use super::render::fill_rect;

static OG_FONTS: OnceLock<Vec<FontVec>> = OnceLock::new();

pub(crate) fn system_fonts() -> &'static [FontVec] {
    OG_FONTS.get_or_init(load_system_fonts).as_slice()
}

fn push_font_face(out: &mut Vec<FontVec>, bytes: &[u8], index: u32) {
    if let Ok(font) = FontVec::try_from_vec_and_index(bytes.to_vec(), index) {
        out.push(font);
    }
}

fn load_system_fonts() -> Vec<FontVec> {
    let mut out = Vec::new();
    let mut custom_paths: Vec<String> = Vec::new();

    if let Ok(custom) = std::env::var("OG_FONT_PATH") {
        for part in custom.split([';', ',']) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                custom_paths.push(trimmed.to_string());
            }
        }
    }

    for path in custom_paths {
        if let Ok(bytes) = std::fs::read(&path) {
            push_font_face(&mut out, &bytes, 0);
        }
    }

    // Platform font fallback chain ordered by script coverage:
    // 1. Primary CJK SC + Latin
    // 2. Japanese (JP)
    // 3. Korean (KR)
    // 4. Symbols (♥ ★ ™ ® © geometric symbols)
    // 5. Monochrome outline emoji (when supported by ab_glyph)
    // 6. General Latin / fallback CJK
    let candidates: &[(&str, &[u32])] = &[
        // Windows
        (r"C:\Windows\Fonts\msyh.ttc", &[0]),
        (r"C:\Windows\Fonts\YuGothM.ttc", &[0]),
        (r"C:\Windows\Fonts\YuGothR.ttc", &[0]),
        (r"C:\Windows\Fonts\malgun.ttf", &[0]),
        (r"C:\Windows\Fonts\seguisym.ttf", &[0]),
        (r"C:\Windows\Fonts\seguiemj.ttf", &[0]),
        (r"C:\Windows\Fonts\msyhbd.ttc", &[0]),
        (r"C:\Windows\Fonts\simhei.ttf", &[0]),
        (r"C:\Windows\Fonts\Deng.ttf", &[0]),
        (r"C:\Windows\Fonts\arial.ttf", &[0]),
        // Linux / Debian / Docker (NotoSansCJK TTC faces: 0=JP, 1=KR, 2=SC, 3=TC)
        (
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            &[2, 0, 1],
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            &[2, 0, 1],
        ),
        (
            "/usr/share/fonts/opentype/noto/NotoSansSC-Regular.otf",
            &[0],
        ),
        (
            "/usr/share/fonts/opentype/noto/NotoSansJP-Regular.otf",
            &[0],
        ),
        (
            "/usr/share/fonts/opentype/noto/NotoSansKR-Regular.otf",
            &[0],
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSansSC-Regular.ttf",
            &[0],
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSansJP-Regular.ttf",
            &[0],
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSansKR-Regular.ttf",
            &[0],
        ),
        ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", &[0]),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", &[0]),
        (
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
            &[0],
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf",
            &[0],
        ),
        ("/usr/share/fonts/truetype/symbola/Symbola.ttf", &[0]),
        (
            "/usr/share/fonts/truetype/ancient-scripts/Symbola_hint.ttf",
            &[0],
        ),
        ("/usr/share/fonts/truetype/noto/NotoEmoji-Regular.ttf", &[0]),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", &[0]),
    ];

    for (path, indices) in candidates {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        for &idx in *indices {
            push_font_face(&mut out, &bytes, idx);
        }
    }

    if find_font_for_char(&out, '游').is_none() {
        tracing::warn!(
            "no Chinese font found, share images will omit Chinese text; install fonts-noto-cjk or set OG_FONT_PATH"
        );
    }

    out
}

fn is_ignored_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{FE0E}' // text presentation selector
            | '\u{FE0F}' // emoji presentation selector
            | '\u{200B}' // zero-width space
            | '\u{200C}' // ZWNJ
            | '\u{200D}' // ZWJ
            | '\u{2060}' // word joiner
            | '\u{FEFF}' // BOM
            | '\u{00AD}' // soft hyphen
    ) || ('\u{1F3FB}'..='\u{1F3FF}').contains(&ch) // emoji skin tone modifiers
}

fn find_font_for_char(fonts: &[FontVec], ch: char) -> Option<(usize, &FontVec)> {
    for (idx, font) in fonts.iter().enumerate() {
        let gid = font.glyph_id(ch);
        if gid.0 != 0 && font.outline_glyph(gid.with_scale(24.0)).is_some() {
            return Some((idx, font));
        }
    }
    None
}

fn is_renderable_char(fonts: &[FontVec], ch: char) -> bool {
    ch == ' ' || find_font_for_char(fonts, ch).is_some() || bitmap_glyph_5x7(ch).is_some()
}

/// Normalize whitespace/control characters and strip invisible selectors or
/// characters that have no renderable glyph in any fallback font, collapsing
/// consecutive spaces so missing emoji/symbols do not leave blank gaps.
pub(crate) fn normalize_text_for_render(fonts: &[FontVec], raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true; // trims leading spaces

    for ch in raw.chars() {
        if is_ignored_format_char(ch) {
            continue;
        }
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };

        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }

        if !is_renderable_char(fonts, mapped) {
            continue;
        }

        out.push(mapped);
        prev_space = false;
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub(crate) fn char_advance(fonts: &[FontVec], ch: char, px_size: f32) -> f32 {
    if ch == ' ' {
        return (px_size * 0.34).max(4.0);
    }
    if let Some((_, font)) = find_font_for_char(fonts, ch) {
        let scaled = font.as_scaled(PxScale::from(px_size));
        return scaled.h_advance(font.glyph_id(ch));
    }
    if bitmap_glyph_5x7(ch).is_some() {
        let scale = (px_size / 8.5).round().max(1.0);
        return 6.0 * scale;
    }
    0.0
}

pub(crate) fn measure_text_width(fonts: &[FontVec], text: &str, px_size: f32) -> f32 {
    let mut width = 0.0f32;
    let mut prev: Option<(usize, ab_glyph::GlyphId)> = None;
    for ch in text.chars() {
        if ch == ' ' {
            prev = None;
            width += (px_size * 0.34).max(4.0);
            continue;
        }
        if let Some((font_idx, font)) = find_font_for_char(fonts, ch) {
            let scaled = font.as_scaled(PxScale::from(px_size));
            let gid = font.glyph_id(ch);
            if let Some((prev_idx, prev_gid)) = prev
                && prev_idx == font_idx
            {
                width += scaled.kern(prev_gid, gid);
            }
            width += scaled.h_advance(gid);
            prev = Some((font_idx, gid));
        } else {
            prev = None;
            width += char_advance(&[], ch, px_size);
        }
    }
    width
}

pub(crate) fn ellipsize_to_width(
    fonts: &[FontVec],
    text: &str,
    px_size: f32,
    max_width: f32,
) -> String {
    let normalized = normalize_text_for_render(fonts, text);
    ellipsize_normalized(fonts, &normalized, px_size, max_width)
}

fn ellipsize_normalized(fonts: &[FontVec], text: &str, px_size: f32, max_width: f32) -> String {
    if measure_text_width(fonts, text, px_size) <= max_width {
        return text.to_string();
    }
    let dots = "...";
    let dots_w = measure_text_width(fonts, dots, px_size);
    let budget = (max_width - dots_w).max(0.0);

    let mut out = String::new();
    let mut acc = 0.0f32;
    for ch in text.chars() {
        let adv = char_advance(fonts, ch, px_size);
        if acc + adv > budget {
            break;
        }
        out.push(ch);
        acc += adv;
    }
    let trimmed = out.trim_end().to_string();
    format!("{trimmed}{dots}")
}

fn is_break_after_char(ch: char) -> bool {
    if ch == ' ' {
        return true;
    }
    if matches!(
        ch,
        '-' | '_' | '/' | '·' | '|' | ')' | ']' | '）' | '】' | '》' | '、' | '，' | '。'
    ) {
        return true;
    }
    // Allow breaking cleanly between CJK / Kana / Hangul / fullwidth characters
    let code = ch as u32;
    (0x2E80..=0x9FFF).contains(&code)
        || (0xAC00..=0xD7AF).contains(&code)
        || (0xF900..=0xFAFF).contains(&code)
        || (0xFF00..=0xFFEF).contains(&code)
        || (0x20000..=0x2CEAF).contains(&code)
}

fn is_sticky_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '!' | '?'
            | ','
            | '.'
            | ':'
            | ';'
            | ')'
            | ']'
            | '！'
            | '？'
            | '，'
            | '。'
            | '、'
            | '：'
            | '；'
            | '）'
            | '】'
            | '》'
            | '”'
            | '’'
    )
}

fn split_wrap_tokens(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut buf = String::new();
    for ch in text.chars() {
        if ch == ' ' {
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            tokens.push(" ".to_string());
        } else if is_sticky_punctuation(ch) {
            if !buf.is_empty() {
                buf.push(ch);
                tokens.push(std::mem::take(&mut buf));
            } else if let Some(last) = tokens.last_mut().filter(|t| t.as_str() != " ") {
                last.push(ch);
            } else {
                buf.push(ch);
                tokens.push(std::mem::take(&mut buf));
            }
        } else if is_break_after_char(ch) {
            buf.push(ch);
            tokens.push(std::mem::take(&mut buf));
        } else {
            buf.push(ch);
        }
    }
    if !buf.is_empty() {
        tokens.push(buf);
    }
    tokens
}

pub(crate) fn wrap_lines(
    fonts: &[FontVec],
    raw_text: &str,
    px_size: f32,
    max_width: f32,
    max_lines: usize,
) -> Vec<String> {
    let text = normalize_text_for_render(fonts, raw_text);
    if text.is_empty() || max_lines == 0 {
        return Vec::new();
    }

    let tokens = split_wrap_tokens(&text);
    let mut lines = Vec::new();
    let mut idx = 0;

    while idx < tokens.len() && lines.len() < max_lines {
        if lines.len() + 1 == max_lines {
            let rem = tokens[idx..].concat();
            let trimmed = rem.trim_start();
            lines.push(ellipsize_normalized(fonts, trimmed, px_size, max_width));
            break;
        }

        let mut line = String::new();
        let mut width = 0.0f32;
        while idx < tokens.len() {
            let tok = &tokens[idx];
            if line.is_empty() && tok == " " {
                idx += 1;
                continue;
            }
            let tok_w = measure_text_width(fonts, tok, px_size);
            if !line.is_empty() && width + tok_w > max_width {
                break;
            }
            if line.is_empty() && tok_w > max_width {
                // Single token exceeds line width: break by character
                let chars: Vec<char> = tok.chars().collect();
                let mut take = 0;
                let mut cw = 0.0f32;
                while take < chars.len() {
                    let adv = char_advance(fonts, chars[take], px_size);
                    if take > 0 && cw + adv > max_width {
                        break;
                    }
                    line.push(chars[take]);
                    cw += adv;
                    take += 1;
                }
                let rest: String = chars[take..].iter().collect();
                if rest.is_empty() {
                    idx += 1;
                } else {
                    // Push remainder to continue on the next line
                    let mut remaining_tokens = Vec::with_capacity(tokens.len() - idx);
                    remaining_tokens.push(rest);
                    remaining_tokens.extend_from_slice(&tokens[idx + 1..]);
                    lines.push(line.trim_end().to_string());
                    return finish_wrap_lines(
                        fonts,
                        lines,
                        &remaining_tokens,
                        px_size,
                        max_width,
                        max_lines,
                    );
                }
                break;
            }
            line.push_str(tok);
            width += tok_w;
            idx += 1;
        }
        lines.push(line.trim_end().to_string());
    }

    lines
}

fn finish_wrap_lines(
    fonts: &[FontVec],
    mut lines: Vec<String>,
    tokens: &[String],
    px_size: f32,
    max_width: f32,
    max_lines: usize,
) -> Vec<String> {
    let rem = tokens.concat();
    let trimmed = rem.trim_start();
    if !trimmed.is_empty() && lines.len() < max_lines {
        let mut more = wrap_lines(fonts, trimmed, px_size, max_width, max_lines - lines.len());
        lines.append(&mut more);
    }
    lines
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_wrapped_text(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    x: i32,
    y: i32,
    px_size: f32,
    max_width: i32,
    max_lines: usize,
    color: [u8; 4],
    text: &str,
) -> i32 {
    let line_step = (px_size * 1.24).round() as i32;
    let lines = wrap_lines(fonts, text, px_size, max_width as f32, max_lines);

    let mut cur_y = y;
    for line in &lines {
        draw_raw_text(img, fonts, x, cur_y, px_size, color, line);
        cur_y += line_step;
    }
    cur_y
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_wrapped_text_centered(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    x: i32,
    y: i32,
    px_size: f32,
    box_width: i32,
    max_lines: usize,
    color: [u8; 4],
    text: &str,
) -> i32 {
    let line_step = (px_size * 1.24).round() as i32;
    let lines = wrap_lines(fonts, text, px_size, box_width as f32, max_lines);

    let mut cur_y = y;
    for line in &lines {
        let w = measure_text_width(fonts, line, px_size).round() as i32;
        let start_x = x + ((box_width - w).max(0) / 2);
        draw_raw_text(img, fonts, start_x, cur_y, px_size, color, line);
        cur_y += line_step;
    }
    cur_y
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_centered(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    x: i32,
    y: i32,
    box_width: i32,
    px_size: f32,
    color: [u8; 4],
    text: &str,
) {
    let fitted = ellipsize_to_width(fonts, text, px_size, box_width as f32);
    let w = measure_text_width(fonts, &fitted, px_size).round() as i32;
    let start_x = x + ((box_width - w).max(0) / 2);
    draw_raw_text(img, fonts, start_x, y, px_size, color, &fitted);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_line(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    x: i32,
    y: i32,
    px_size: f32,
    max_width: i32,
    color: [u8; 4],
    text: &str,
) {
    let fitted = ellipsize_to_width(fonts, text, px_size, max_width as f32);
    draw_raw_text(img, fonts, x, y, px_size, color, &fitted);
}

pub(crate) fn draw_raw_text(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    x: i32,
    y: i32,
    px_size: f32,
    color: [u8; 4],
    text: &str,
) {
    let mut caret_x = x as f32;
    let mut prev: Option<(usize, ab_glyph::GlyphId)> = None;
    let bmp_scale = (px_size / 8.5).round().max(1.0) as i32;
    let bmp_y = y + ((px_size - (7 * bmp_scale) as f32) * 0.5).max(0.0).round() as i32;
    let primary_ascent = fonts
        .first()
        .map(|f| f.as_scaled(PxScale::from(px_size)).ascent());

    for ch in text.chars() {
        if ch == ' ' {
            prev = None;
            caret_x += (px_size * 0.34).max(4.0);
            continue;
        }

        if let Some((font_idx, font)) = find_font_for_char(fonts, ch) {
            let scale = PxScale::from(px_size);
            let scaled = font.as_scaled(scale);
            let gid = font.glyph_id(ch);
            if let Some((prev_idx, prev_gid)) = prev
                && prev_idx == font_idx
            {
                caret_x += scaled.kern(prev_gid, gid);
            }
            let baseline_y = y as f32 + primary_ascent.unwrap_or_else(|| scaled.ascent());
            let glyph = gid.with_scale_and_position(scale, point(caret_x, baseline_y));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    if cov > 0.01 {
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        let a = ((color[3] as f32) * cov.clamp(0.0, 1.0)).round() as u8;
                        super::render::blend_pixel(img, px, py, [color[0], color[1], color[2], a]);
                    }
                });
            }
            caret_x += scaled.h_advance(gid);
            prev = Some((font_idx, gid));
            continue;
        }

        prev = None;
        if let Some(rows) = bitmap_glyph_5x7(ch) {
            draw_bitmap_glyph_5x7(img, caret_x.round() as i32, bmp_y, bmp_scale, color, rows);
            caret_x += (6 * bmp_scale) as f32;
        }
    }
}

fn draw_bitmap_glyph_5x7(
    img: &mut RgbaImage,
    x0: i32,
    y0: i32,
    scale: i32,
    color: [u8; 4],
    rows: [u8; 7],
) {
    for (r_idx, row_bits) in rows.iter().enumerate() {
        for col in 0..5 {
            if (row_bits >> (4 - col)) & 1 == 1 {
                fill_rect(
                    img,
                    x0 + col * scale,
                    y0 + (r_idx as i32) * scale,
                    scale,
                    scale,
                    color,
                );
            }
        }
    }
}

pub(crate) fn bitmap_glyph_5x7(ch: char) -> Option<[u8; 7]> {
    let c = ch.to_ascii_uppercase();
    let rows = match c {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '@' => [
            0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        ',' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '+' => [
            0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '(' | '[' => [
            0b00110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b00110,
        ],
        ')' | ']' => [
            0b01100, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01100,
        ],
        '|' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        '?' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100,
        ],
        '·' | '*' => [
            0b00000, 0b00000, 0b00100, 0b01110, 0b00100, 0b00000, 0b00000,
        ],
        _ => return None,
    };
    Some(rows)
}
