use std::io::Cursor;

use image::{ImageFormat, Rgba, RgbaImage};

use super::render::{
    RoomPosterSpec, decode_thumbnail_rgba_bounded, render_rom_poster, render_rom_square_poster,
    render_room_poster, render_room_square_poster, render_site_poster, render_site_square_poster,
};
use super::text::{normalize_text_for_render, system_fonts, wrap_lines};
use super::{
    escape_html, format_sitemap_index, parse_canonical_positive_id, parse_og_target,
    sitemap_shard_count,
};
use crate::config::{is_valid_host_authority, parse_origin};

#[test]
fn escapes_all_html_special_characters() {
    assert_eq!(
        escape_html(r#""><script>alert('xss' & 1)</script>"#),
        "&quot;&gt;&lt;script&gt;alert(&#39;xss&#39; &amp; 1)&lt;/script&gt;"
    );
}

#[test]
fn validates_canonical_ids_and_host_authorities() {
    assert_eq!(parse_canonical_positive_id("1"), Some(1));
    assert_eq!(parse_canonical_positive_id("42"), Some(42));
    assert_eq!(parse_canonical_positive_id("0"), None);
    assert_eq!(parse_canonical_positive_id("0001"), None);
    assert_eq!(parse_canonical_positive_id("+1"), None);
    assert_eq!(parse_canonical_positive_id("1 "), None);
    assert_eq!(parse_canonical_positive_id("abc"), None);

    assert_eq!(parse_og_target("42.png"), Some(("42", false)));
    assert_eq!(parse_og_target("42-square.png"), Some(("42", true)));
    assert_eq!(parse_og_target("AB23CD.png"), Some(("AB23CD", false)));
    assert_eq!(parse_og_target("AB23CD-square.png"), Some(("AB23CD", true)));
    assert_eq!(parse_og_target("42.jpg"), None);

    assert!(is_valid_host_authority("arcade.example.com"));
    assert!(is_valid_host_authority("localhost:3000"));
    assert!(is_valid_host_authority("[::1]:3000"));
    assert!(!is_valid_host_authority("::::"));
    assert!(!is_valid_host_authority("evil..example.com"));
    assert!(!is_valid_host_authority("user@arcade.example.com"));
    assert!(!is_valid_host_authority("arcade.example.com/path"));
    assert!(!is_valid_host_authority("bad host"));

    assert_eq!(
        parse_origin("PUBLIC_ORIGIN", "https://arcade.example.com/").ok(),
        Some("https://arcade.example.com".to_string())
    );
    assert_eq!(
        parse_origin("PUBLIC_ORIGIN", "http://localhost:8080").ok(),
        Some("http://localhost:8080".to_string())
    );
    assert!(parse_origin("PUBLIC_ORIGIN", "https://arcade.example.com/sub").is_err());
    assert!(parse_origin("PUBLIC_ORIGIN", "https://user:pass@arcade.example.com").is_err());
    assert!(parse_origin("PUBLIC_ORIGIN", "ftp://arcade.example.com").is_err());
}

#[test]
fn rejects_oversized_image_dimensions_before_decoding() {
    // Minimal 6000x6000 solid PNG header bomb (< 200 KiB compressed)
    let mut bomb = RgbaImage::from_pixel(2100, 2100, Rgba([255, 0, 0, 255]));
    let _ = bomb.get_pixel_mut(0, 0);
    let mut png_bytes = Vec::new();
    bomb.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .expect("encode oversized test PNG");
    assert!(
        decode_thumbnail_rgba_bounded(&png_bytes).is_none(),
        "2100x2100 image must be rejected before full decode"
    );

    // Valid small PNG succeeds
    let valid = RgbaImage::from_pixel(64, 48, Rgba([10, 200, 30, 255]));
    let mut valid_bytes = Vec::new();
    valid
        .write_to(&mut Cursor::new(&mut valid_bytes), ImageFormat::Png)
        .expect("encode valid test PNG");
    let decoded = decode_thumbnail_rgba_bounded(&valid_bytes).expect("valid PNG decodes");
    assert_eq!(decoded.dimensions(), (64, 48));

    // Malformed garbage returns None gracefully
    assert!(decode_thumbnail_rgba_bounded(b"not-an-image").is_none());
}

#[test]
fn sitemap_sharding_math_and_index_format() {
    assert_eq!(sitemap_shard_count(10, 50_000), 1);
    assert_eq!(sitemap_shard_count(49_998, 50_000), 1);
    assert_eq!(sitemap_shard_count(49_999, 50_000), 2);
    assert_eq!(sitemap_shard_count(100_000, 50_000), 3);

    let index = format_sitemap_index("https://arcade.example.com", 2);
    assert!(index.contains("<sitemapindex"));
    assert!(index.contains("<loc>https://arcade.example.com/sitemaps/1.xml</loc>"));
    assert!(index.contains("<loc>https://arcade.example.com/sitemaps/2.xml</loc>"));
}

#[test]
fn normalizes_control_chars_and_wraps_ascii_words_cleanly() {
    let fonts = system_fonts();
    let normalized = normalize_text_for_render(fonts, "  第一行标题\n第二行标题\t\t缩进  ");
    assert_eq!(normalized, "第一行标题 第二行标题 缩进");

    // Long ASCII word boundary wrapping should not slice short words mid-word
    let lines = wrap_lines(
        fonts,
        "Cadillacs and Dinosaurs Super Turbo Championship Edition 1993",
        40.0,
        360.0,
        2,
    );
    assert_eq!(lines.len(), 2);
    assert!(lines[1].ends_with("..."), "lines={lines:?}");
    assert_eq!(lines[0], "Cadillacs and Dinosaurs", "lines={lines:?}");

    // Fullwidth exclamation mark must stick to preceding character, never orphaned at line start
    let cjk_lines = wrap_lines(
        fonts,
        "🔥🎮 魂斗罗 Contra ⭐🕹️ 一起双打！🚀",
        48.0,
        608.0,
        2,
    );
    assert!(
        cjk_lines.iter().all(|l| !l.starts_with('！')),
        "punctuation orphaned at line start: {cjk_lines:?}"
    );
}

#[test]
fn bitmap_fallback_renders_full_1200x630_and_600x600_posters_without_system_font() {
    let site = render_site_poster(
        &[],
        "像素游戏厅",
        "Pixel Arcade",
        "https://arcade.example.com",
    );
    assert_eq!(site.dimensions(), (1200, 630));

    let site_sq = render_site_square_poster(&[], "像素游戏厅", "Pixel Arcade");
    assert_eq!(site_sq.dimensions(), (600, 600));

    let rom = render_rom_poster(&[], "像素游戏厅", "METAL SLUG X", "arcade", "mslugx", None);
    assert_eq!(rom.dimensions(), (1200, 630));

    let rom_sq = render_rom_square_poster(&[], "像素游戏厅", "METAL SLUG X", "arcade", None);
    assert_eq!(rom_sq.dimensions(), (600, 600));

    let spec = RoomPosterSpec {
        site_title: "像素游戏厅",
        room_code: "AB23CD",
        rom_title: "METAL SLUG X",
        rom_platform: "arcade",
        rom_set_name: "mslugx",
        host_username: "player1",
        allow_play: true,
        has_password: true,
        is_protected: true,
        host_online: true,
        online_count: 1,
        join_url: "https://arcade.example.com/join/AB23CD",
        thumbnail: None,
    };
    let room = render_room_poster(&[], &spec);
    assert_eq!(room.dimensions(), (1200, 630));
    let room_sq = render_room_square_poster(&[], &spec);
    assert_eq!(room_sq.dimensions(), (600, 600));
}
