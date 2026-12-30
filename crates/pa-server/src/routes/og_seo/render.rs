use std::io::Cursor;

use ab_glyph::FontVec;
use bytes::Bytes;
use image::imageops::{FilterType, resize};
use image::{ImageFormat, ImageReader, Limits, Rgba, RgbaImage};
use qrcode::{Color as QrColor, QrCode};

use crate::error::{AppError, AppResult};

use super::text::{
    draw_text_centered, draw_text_line, draw_wrapped_text, draw_wrapped_text_centered,
    measure_text_width,
};

pub(crate) const OG_WIDTH: u32 = 1200;
pub(crate) const OG_HEIGHT: u32 = 630;
pub(crate) const OG_SQUARE_SIZE: u32 = 600;

pub(crate) const MAX_THUMB_WIDTH: u32 = 2048;
pub(crate) const MAX_THUMB_HEIGHT: u32 = 2048;
pub(crate) const MAX_THUMB_PIXELS: u64 = 4_194_304; // 2048 * 2048
pub(crate) const MAX_THUMB_DECODE_ALLOC: u64 = 32 * 1024 * 1024; // 32 MiB

pub(crate) struct RoomPosterSpec<'a> {
    pub site_title: &'a str,
    pub room_code: &'a str,
    pub rom_title: &'a str,
    pub rom_platform: &'a str,
    pub rom_set_name: &'a str,
    pub host_username: &'a str,
    pub allow_play: bool,
    pub has_password: bool,
    pub is_protected: bool,
    pub host_online: bool,
    pub online_count: usize,
    pub join_url: &'a str,
    pub thumbnail: Option<&'a RgbaImage>,
}

fn thumbnail_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_THUMB_WIDTH);
    limits.max_image_height = Some(MAX_THUMB_HEIGHT);
    limits.max_alloc = Some(MAX_THUMB_DECODE_ALLOC);
    limits
}

/// Safely check image dimensions before allocating pixel buffers, rejecting
/// decompression bombs and malformed images gracefully by returning `None`.
pub(crate) fn decode_thumbnail_rgba_bounded(buf: &[u8]) -> Option<RgbaImage> {
    if buf.is_empty() {
        return None;
    }

    let mut dim_reader = ImageReader::new(Cursor::new(buf))
        .with_guessed_format()
        .ok()?;
    dim_reader.limits(thumbnail_limits());
    let (w, h) = dim_reader.into_dimensions().ok()?;

    if w == 0
        || h == 0
        || w > MAX_THUMB_WIDTH
        || h > MAX_THUMB_HEIGHT
        || (w as u64).saturating_mul(h as u64) > MAX_THUMB_PIXELS
    {
        return None;
    }

    let mut decode_reader = ImageReader::new(Cursor::new(buf))
        .with_guessed_format()
        .ok()?;
    decode_reader.limits(thumbnail_limits());
    decode_reader.decode().ok().map(|img| img.to_rgba8())
}

pub(crate) fn encode_png_bytes(img: &RgbaImage) -> AppResult<Bytes> {
    let mut buf = Vec::with_capacity(128 * 1024);
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .map_err(|e| AppError::Internal(format!("encode OG PNG error: {e}")))?;
    Ok(Bytes::from(buf))
}

fn platform_theme_color(platform: &str) -> [u8; 3] {
    match platform.to_ascii_lowercase().as_str() {
        "arcade" => [245, 158, 11],
        "nes" | "fc" => [239, 68, 68],
        "snes" | "sfc" => [139, 92, 246],
        "gba" | "gb" | "gbc" => [59, 130, 246],
        "md" | "genesis" | "sms" | "gg" => [14, 165, 233],
        "psx" | "ps1" => [99, 102, 241],
        "nds" => [16, 185, 129],
        "pce" | "ngp" | "ws" => [236, 72, 153],
        _ => [99, 102, 241],
    }
}

#[inline]
pub(crate) fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let alpha = color[3] as u32;
    if alpha == 0 {
        return;
    }
    let px = img.get_pixel_mut(x as u32, y as u32);
    if alpha >= 255 {
        *px = Rgba([color[0], color[1], color[2], 255]);
        return;
    }
    let inv = 255 - alpha;
    let r = ((color[0] as u32 * alpha + px[0] as u32 * inv + 127) / 255) as u8;
    let g = ((color[1] as u32 * alpha + px[1] as u32 * inv + 127) / 255) as u8;
    let b = ((color[2] as u32 * alpha + px[2] as u32 * inv + 127) / 255) as u8;
    *px = Rgba([r, g, b, 255]);
}

pub(crate) fn fill_rect(img: &mut RgbaImage, x0: i32, y0: i32, w: i32, h: i32, color: [u8; 4]) {
    if w <= 0 || h <= 0 {
        return;
    }
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(img.width() as i32);
    let ey = (y0 + h).min(img.height() as i32);
    for y in sy..ey {
        for x in sx..ex {
            blend_pixel(img, x, y, color);
        }
    }
}

fn point_rounded_rect_alpha(px: i32, py: i32, x0: i32, y0: i32, w: i32, h: i32, r: i32) -> f32 {
    if px < x0 || py < y0 || px >= x0 + w || py >= y0 + h {
        return 0.0;
    }
    if r <= 0 {
        return 1.0;
    }
    let r = r.min(w / 2).min(h / 2);
    let cx = if px < x0 + r {
        (x0 + r) as f32 - 0.5
    } else if px >= x0 + w - r {
        (x0 + w - r) as f32 - 0.5
    } else {
        return 1.0;
    };
    let cy = if py < y0 + r {
        (y0 + r) as f32 - 0.5
    } else if py >= y0 + h - r {
        (y0 + h - r) as f32 - 0.5
    } else {
        return 1.0;
    };
    let dx = px as f32 - cx;
    let dy = py as f32 - cy;
    let dist = (dx * dx + dy * dy).sqrt();
    let edge = r as f32;
    (edge + 0.5 - dist).clamp(0.0, 1.0)
}

fn fill_rounded_rect(
    img: &mut RgbaImage,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    radius: i32,
    color: [u8; 4],
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(img.width() as i32);
    let ey = (y0 + h).min(img.height() as i32);
    for y in sy..ey {
        for x in sx..ex {
            let cov = point_rounded_rect_alpha(x, y, x0, y0, w, h, radius);
            if cov > 0.0 {
                let a = ((color[3] as f32) * cov).round() as u8;
                blend_pixel(img, x, y, [color[0], color[1], color[2], a]);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect(
    img: &mut RgbaImage,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    radius: i32,
    thickness: i32,
    color: [u8; 4],
) {
    if w <= 0 || h <= 0 || thickness <= 0 {
        return;
    }
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(img.width() as i32);
    let ey = (y0 + h).min(img.height() as i32);
    let inner_r = (radius - thickness).max(0);
    for y in sy..ey {
        for x in sx..ex {
            let outer = point_rounded_rect_alpha(x, y, x0, y0, w, h, radius);
            if outer <= 0.0 {
                continue;
            }
            let inner = point_rounded_rect_alpha(
                x,
                y,
                x0 + thickness,
                y0 + thickness,
                w - thickness * 2,
                h - thickness * 2,
                inner_r,
            );
            let ring = (outer - inner).clamp(0.0, 1.0);
            if ring > 0.0 {
                let a = ((color[3] as f32) * ring).round() as u8;
                blend_pixel(img, x, y, [color[0], color[1], color[2], a]);
            }
        }
    }
}

fn render_arcade_background(
    img: &mut RgbaImage,
    accent: [u8; 3],
    secondary: [u8; 3],
    card_margin: i32,
    glow1_center: (f32, f32, f32, f32),
    glow2_center: (f32, f32, f32, f32),
) {
    let w_u = img.width();
    let h_u = img.height();
    let w = w_u as f32;
    let h = h_u as f32;

    for y in 0..h_u {
        let fy = y as f32 / h;
        for x in 0..w_u {
            let fx = x as f32 / w;
            let t = (fx * 0.55 + fy * 0.45).clamp(0.0, 1.0);

            let mut r = 11.0 + (21.0 - 11.0) * t;
            let mut g = 16.0 + (28.0 - 16.0) * t;
            let mut b = 32.0 + (51.0 - 32.0) * t;

            let dx1 = (x as f32 - glow1_center.0) / glow1_center.2;
            let dy1 = (y as f32 - glow1_center.1) / glow1_center.3;
            let d1 = (1.0 - (dx1 * dx1 + dy1 * dy1)).max(0.0);
            let glow1 = d1 * d1 * 0.22;
            r += accent[0] as f32 * glow1;
            g += accent[1] as f32 * glow1;
            b += accent[2] as f32 * glow1;

            let dx2 = (x as f32 - glow2_center.0) / glow2_center.2;
            let dy2 = (y as f32 - glow2_center.1) / glow2_center.3;
            let d2 = (1.0 - (dx2 * dx2 + dy2 * dy2)).max(0.0);
            let glow2 = d2 * d2 * 0.16;
            r += secondary[0] as f32 * glow2;
            g += secondary[1] as f32 * glow2;
            b += secondary[2] as f32 * glow2;

            img.put_pixel(
                x,
                y,
                Rgba([
                    r.clamp(0.0, 255.0) as u8,
                    g.clamp(0.0, 255.0) as u8,
                    b.clamp(0.0, 255.0) as u8,
                    255,
                ]),
            );
        }
    }

    for x in (0..w_u as i32).step_by(24) {
        fill_rect(img, x, 0, 1, h_u as i32, [148, 163, 184, 13]);
    }
    for y in (0..h_u as i32).step_by(24) {
        fill_rect(img, 0, y, w_u as i32, 1, [148, 163, 184, 13]);
    }

    let cw = w_u as i32 - card_margin * 2;
    let ch = h_u as i32 - card_margin * 2;
    fill_rounded_rect(img, card_margin, card_margin, cw, ch, 24, [13, 19, 36, 218]);
    stroke_rounded_rect(
        img,
        card_margin,
        card_margin,
        cw,
        ch,
        24,
        2,
        [accent[0], accent[1], accent[2], 145],
    );

    let bar_start = card_margin + 16;
    let bar_end = w_u as i32 - card_margin - 16;
    let bar_len = (bar_end - bar_start).max(1) as f32;
    for x in bar_start..bar_end {
        let ratio = (x - bar_start) as f32 / bar_len;
        let cr = (accent[0] as f32 * (1.0 - ratio) + secondary[0] as f32 * ratio) as u8;
        let cg = (accent[1] as f32 * (1.0 - ratio) + secondary[1] as f32 * ratio) as u8;
        let cb = (accent[2] as f32 * (1.0 - ratio) + secondary[2] as f32 * ratio) as u8;
        fill_rect(img, x, card_margin, 1, 5, [cr, cg, cb, 245]);
        fill_rect(img, x, card_margin + 5, 1, 4, [cr, cg, cb, 65]);
    }
}

fn draw_crt_showcase_panel(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    accent: [u8; 3],
    platform_label: &str,
    sub_code: &str,
    thumbnail: Option<&RgbaImage>,
) {
    let px = 56;
    let py = 76;
    let pw = 440;
    let ph = 478;

    fill_rounded_rect(img, px, py, pw, ph, 20, [7, 11, 22, 245]);
    stroke_rounded_rect(
        img,
        px,
        py,
        pw,
        ph,
        20,
        2,
        [accent[0], accent[1], accent[2], 120],
    );

    let sx = 74;
    let sy = 94;
    let sw = 404;
    let sh = 408;

    fill_rounded_rect(img, sx, sy, sw, sh, 12, [12, 18, 34, 255]);

    if let Some(thumb) = thumbnail
        && thumb.width() > 0
        && thumb.height() > 0
    {
        blit_thumbnail_in_crt(img, thumb, sx, sy, sw as u32, sh as u32, 12);
    } else {
        draw_stylized_pixel_crt_art(img, fonts, sx, sy, sw, sh, accent, platform_label);
    }

    for y in (sy..(sy + sh)).step_by(3) {
        fill_rect(img, sx, y, sw, 1, [5, 8, 18, 34]);
    }
    fill_rounded_rect(img, sx + 6, sy + 6, sw - 12, 32, 8, [255, 255, 255, 14]);
    stroke_rounded_rect(img, sx, sy, sw, sh, 12, 1, [148, 163, 184, 70]);

    fill_rounded_rect(
        img,
        sx + 4,
        520,
        12,
        12,
        6,
        [accent[0], accent[1], accent[2], 240],
    );
    fill_rounded_rect(img, sx + 7, 523, 6, 6, 3, [255, 255, 255, 200]);

    let footer_label = if sub_code.is_empty() {
        platform_label.to_string()
    } else {
        format!("{platform_label} // {sub_code}")
    };
    draw_text_line(
        img,
        fonts,
        sx + 24,
        516,
        16.0,
        sw - 30,
        [148, 163, 184, 225],
        &footer_label,
    );
}

fn blit_thumbnail_in_crt(
    canvas: &mut RgbaImage,
    thumb: &RgbaImage,
    sx: i32,
    sy: i32,
    sw: u32,
    sh: u32,
    radius: i32,
) {
    let tw = thumb.width() as f32;
    let th = thumb.height() as f32;
    let target_w = sw as f32;
    let target_h = sh as f32;

    // Resize directly from &RgbaImage without cloning the source buffer.
    let cover_scale = (target_w / tw).max(target_h / th);
    let bg_w = ((tw * cover_scale).round() as u32).max(sw);
    let bg_h = ((th * cover_scale).round() as u32).max(sh);
    let bg_rgba = resize(thumb, bg_w, bg_h, FilterType::Nearest);
    let bg_ox = (bg_w.saturating_sub(sw)) / 2;
    let bg_oy = (bg_h.saturating_sub(sh)) / 2;

    for dy in 0..sh {
        for dx in 0..sw {
            if point_rounded_rect_alpha(
                sx + dx as i32,
                sy + dy as i32,
                sx,
                sy,
                sw as i32,
                sh as i32,
                radius,
            ) <= 0.0
            {
                continue;
            }
            let p = bg_rgba.get_pixel(bg_ox + dx, bg_oy + dy);
            let r = (p[0] as u32 * 38 / 100) as u8;
            let g = (p[1] as u32 * 38 / 100) as u8;
            let b = (p[2] as u32 * 44 / 100) as u8;
            canvas.put_pixel(
                (sx + dx as i32) as u32,
                (sy + dy as i32) as u32,
                Rgba([r, g, b, 255]),
            );
        }
    }

    let fit_scale = (target_w / tw).min(target_h / th);
    let fg_w = ((tw * fit_scale).round() as u32).clamp(1, sw);
    let fg_h = ((th * fit_scale).round() as u32).clamp(1, sh);
    let filter = if thumb.width() <= 384 && thumb.height() <= 384 {
        FilterType::Nearest
    } else {
        FilterType::Triangle
    };
    let fg_rgba = resize(thumb, fg_w, fg_h, filter);

    let ox = sx + ((sw - fg_w) / 2) as i32;
    let oy = sy + ((sh - fg_h) / 2) as i32;

    for dy in 0..fg_h {
        for dx in 0..fg_w {
            let px = ox + dx as i32;
            let py = oy + dy as i32;
            let mask = point_rounded_rect_alpha(px, py, sx, sy, sw as i32, sh as i32, radius);
            if mask <= 0.0 {
                continue;
            }
            let src = fg_rgba.get_pixel(dx, dy);
            let a = ((src[3] as f32) * mask).round() as u8;
            blend_pixel(canvas, px, py, [src[0], src[1], src[2], a]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_stylized_pixel_crt_art(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    accent: [u8; 3],
    platform_label: &str,
) {
    for dy in 0..sh {
        for dx in 0..sw {
            if point_rounded_rect_alpha(sx + dx, sy + dy, sx, sy, sw, sh, 12) <= 0.0 {
                continue;
            }
            let nx = (dx as f32 - sw as f32 * 0.5) / (sw as f32 * 0.55);
            let ny = (dy as f32 - sh as f32 * 0.45) / (sh as f32 * 0.55);
            let glow = (1.0 - (nx * nx + ny * ny)).max(0.0);
            let g2 = glow * glow * 0.34;
            let r = (13.0 + accent[0] as f32 * g2).clamp(0.0, 255.0) as u8;
            let g = (20.0 + accent[1] as f32 * g2).clamp(0.0, 255.0) as u8;
            let b = (38.0 + accent[2] as f32 * g2).clamp(0.0, 255.0) as u8;
            img.put_pixel((sx + dx) as u32, (sy + dy) as u32, Rgba([r, g, b, 255]));
        }
    }

    let compact = sh < 320;
    let cart_w = if compact { 150 } else { 200 };
    let cart_h = if compact { 138 } else { 186 };
    let cart_x = sx + (sw - cart_w) / 2;
    let cart_y = sy + if compact { (sh - cart_h) / 2 - 22 } else { 68 };

    for &(px_off, py_off, sz, alpha) in &[
        (24, 24, 4, 150u8),
        (sw - 34, 30, 4, 170),
        (36, sh - 52, 4, 130),
        (sw - 42, sh - 60, 5, 160),
    ] {
        fill_rect(
            img,
            sx + px_off,
            sy + py_off,
            sz,
            sz,
            [accent[0], accent[1], accent[2], alpha],
        );
    }

    fill_rounded_rect(img, cart_x, cart_y, cart_w, cart_h, 14, [24, 34, 58, 250]);
    fill_rect(
        img,
        cart_x + 18,
        cart_y - 8,
        cart_w - 36,
        12,
        [30, 42, 70, 250],
    );
    stroke_rounded_rect(
        img,
        cart_x,
        cart_y,
        cart_w,
        cart_h,
        14,
        2,
        [accent[0], accent[1], accent[2], 210],
    );

    let ridge_end = cart_y + if compact { 32 } else { 42 };
    for ry in (cart_y + 14..ridge_end).step_by(8) {
        fill_rect(img, cart_x + 18, ry, cart_w - 36, 3, [15, 23, 42, 220]);
    }

    let lbl_x = cart_x + if compact { 16 } else { 22 };
    let lbl_y = cart_y + if compact { 38 } else { 52 };
    let lbl_w = cart_w - if compact { 32 } else { 44 };
    let lbl_h = if compact { 82 } else { 108 };
    fill_rounded_rect(
        img,
        lbl_x,
        lbl_y,
        lbl_w,
        lbl_h,
        10,
        [accent[0], accent[1], accent[2], 52],
    );
    stroke_rounded_rect(
        img,
        lbl_x,
        lbl_y,
        lbl_w,
        lbl_h,
        10,
        1,
        [accent[0], accent[1], accent[2], 170],
    );

    const PAD_SPRITE: [&str; 10] = [
        "....########....",
        "..############..",
        ".##############.",
        "###.+..####.A###",
        "##.+++.####..###",
        "###.+..###B..###",
        "################",
        "#####......#####",
        ".###........###.",
        "..##........##..",
    ];
    let ps = if compact { 5 } else { 6 };
    let pad_ox = lbl_x + (lbl_w - 16 * ps) / 2;
    let pad_oy = lbl_y + (lbl_h - 10 * ps) / 2;
    for (row_idx, row_str) in PAD_SPRITE.iter().enumerate() {
        for (col_idx, ch) in row_str.chars().enumerate() {
            let color = match ch {
                '#' => Some([226, 232, 240, 245]),
                '+' => Some([accent[0], accent[1], accent[2], 255]),
                'A' => Some([244, 63, 94, 255]),
                'B' => Some([16, 185, 129, 255]),
                _ => None,
            };
            if let Some(c) = color {
                fill_rect(
                    img,
                    pad_ox + (col_idx as i32) * ps,
                    pad_oy + (row_idx as i32) * ps,
                    ps,
                    ps,
                    c,
                );
            }
        }
    }

    let pill_w = if compact { 152 } else { 180 };
    let pill_h = if compact { 32 } else { 38 };
    let pill_x = sx + (sw - pill_w) / 2;
    let pill_y = cart_y + cart_h + if compact { 16 } else { 32 };
    fill_rounded_rect(
        img,
        pill_x,
        pill_y,
        pill_w,
        pill_h,
        10,
        [accent[0], accent[1], accent[2], 48],
    );
    stroke_rounded_rect(
        img,
        pill_x,
        pill_y,
        pill_w,
        pill_h,
        10,
        1,
        [accent[0], accent[1], accent[2], 200],
    );
    draw_text_centered(
        img,
        fonts,
        pill_x,
        pill_y + if compact { 6 } else { 8 },
        pill_w,
        if compact { 17.0 } else { 21.0 },
        [248, 250, 252, 245],
        platform_label,
    );

    if !compact {
        draw_text_centered(
            img,
            fonts,
            sx + 20,
            sy + 344,
            sw - 40,
            18.0,
            [148, 163, 184, 230],
            "PIXEL ARCADE 1P + 2P",
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_badge(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    x: i32,
    y: i32,
    px_size: f32,
    bg_rgb: [u8; 3],
    fg_rgba: [u8; 4],
    text: &str,
) -> i32 {
    let text_w = measure_text_width(fonts, text, px_size).ceil() as i32;
    let pad_x = 16;
    let h = (px_size * 1.65).round() as i32;
    let w = (text_w + pad_x * 2).max(56);

    fill_rounded_rect(
        img,
        x,
        y,
        w,
        h,
        h / 2,
        [bg_rgb[0], bg_rgb[1], bg_rgb[2], 42],
    );
    stroke_rounded_rect(
        img,
        x,
        y,
        w,
        h,
        h / 2,
        1,
        [bg_rgb[0], bg_rgb[1], bg_rgb[2], 195],
    );

    let text_y = y + ((h as f32 - px_size) * 0.45).round() as i32;
    draw_text_line(img, fonts, x + pad_x, text_y, px_size, w, fg_rgba, text);
    w
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_badge_centered(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    center_x: i32,
    y: i32,
    px_size: f32,
    bg_rgb: [u8; 3],
    fg_rgba: [u8; 4],
    text: &str,
) {
    let text_w = measure_text_width(fonts, text, px_size).ceil() as i32;
    let w = (text_w + 32).max(56);
    draw_pill_badge(
        img,
        fonts,
        center_x - w / 2,
        y,
        px_size,
        bg_rgb,
        fg_rgba,
        text,
    );
}

fn draw_qr_code_box(img: &mut RgbaImage, box_x: i32, box_y: i32, box_size: i32, url: &str) {
    fill_rounded_rect(
        img,
        box_x,
        box_y,
        box_size,
        box_size,
        12,
        [255, 255, 255, 255],
    );
    stroke_rounded_rect(
        img,
        box_x,
        box_y,
        box_size,
        box_size,
        12,
        2,
        [16, 185, 129, 220],
    );

    let Ok(qr) = QrCode::new(url.as_bytes()) else {
        return;
    };
    let modules = qr.width() as i32;
    if modules <= 0 {
        return;
    }
    let colors = qr.to_colors();

    let quiet_margin = 10;
    let available = (box_size - quiet_margin * 2).max(modules);
    let module_px = (available / modules).max(1);
    let total_px = modules * module_px;
    let start_x = box_x + (box_size - total_px) / 2;
    let start_y = box_y + (box_size - total_px) / 2;

    for row in 0..modules {
        for col in 0..modules {
            if colors[(row * modules + col) as usize] == QrColor::Dark {
                fill_rect(
                    img,
                    start_x + col * module_px,
                    start_y + row * module_px,
                    module_px,
                    module_px,
                    [11, 16, 32, 255],
                );
            }
        }
    }
}

fn room_status_badge(
    is_protected: bool,
    host_online: bool,
    allow_play: bool,
    online_count: usize,
) -> (&'static str, [u8; 3]) {
    if !host_online {
        return ("房主暂离 · 等候重连", [100, 116, 139]);
    }
    if is_protected {
        return ("房间开放中 · 点链接进房", [16, 185, 129]);
    }
    if !allow_play {
        ("游玩中 · 可围观", [14, 165, 233])
    } else if online_count < 2 {
        ("缺 2P · 来一起玩", [16, 185, 129])
    } else {
        ("在线双打 · 多人同房游玩中", [99, 102, 241])
    }
}

// ============================================================================
// 1200x630 Landscape OG Posters
// ============================================================================

pub(crate) fn render_site_poster(
    fonts: &[FontVec],
    site_title: &str,
    site_subtitle: &str,
    footer_text: &str,
) -> RgbaImage {
    let mut img = RgbaImage::new(OG_WIDTH, OG_HEIGHT);
    let accent = [99, 102, 241];
    let secondary = [16, 185, 129];

    render_arcade_background(
        &mut img,
        accent,
        secondary,
        24,
        (276.0, 315.0, 380.0, 320.0),
        (1040.0, 90.0, 460.0, 340.0),
    );
    draw_crt_showcase_panel(&mut img, fonts, accent, "14 PLATFORMS", "ONLINE", None);

    let rx = 536;
    let rw = 608;

    let mut bx = rx;
    bx += draw_pill_badge(
        &mut img,
        fonts,
        bx,
        84,
        19.0,
        accent,
        [224, 231, 255, 255],
        "PIXEL ARCADE",
    ) + 12;
    draw_pill_badge(
        &mut img,
        fonts,
        bx,
        84,
        19.0,
        secondary,
        [209, 250, 229, 255],
        "1P + 2P 在线双打",
    );

    let after_title_y = draw_wrapped_text(
        &mut img,
        fonts,
        rx,
        148,
        52.0,
        rw,
        2,
        [248, 250, 252, 255],
        site_title,
    );

    let sub_y = after_title_y + 12;
    draw_text_line(
        &mut img,
        fonts,
        rx,
        sub_y,
        26.0,
        rw,
        [165, 180, 252, 245],
        site_subtitle,
    );

    let desc1_y = (sub_y + 46).max(322);
    draw_text_line(
        &mut img,
        fonts,
        rx,
        desc1_y,
        22.0,
        rw,
        [203, 213, 225, 240],
        "支持街机 · FC · SFC · GBA · MD · PS1 等 14 大经典平台",
    );
    let desc2_y = desc1_y + 34;
    draw_text_line(
        &mut img,
        fonts,
        rx,
        desc2_y,
        22.0,
        rw,
        [203, 213, 225, 240],
        "免装客户端即点即玩 · 一键开房和朋友一起来玩",
    );

    let chips_y = (desc2_y + 48).clamp(418, 444);
    let mut cx = rx;
    for &(label, rgb) in &[
        ("ARCADE", [245, 158, 11]),
        ("NES", [239, 68, 68]),
        ("SNES", [139, 92, 246]),
        ("GBA", [59, 130, 246]),
        ("MD", [14, 165, 233]),
        ("PS1", [99, 102, 241]),
    ] {
        let used = draw_pill_badge(
            &mut img,
            fonts,
            cx,
            chips_y,
            17.0,
            rgb,
            [241, 245, 249, 245],
            label,
        );
        cx += used + 10;
        if cx > 1070 {
            break;
        }
    }

    fill_rect(&mut img, rx, 496, rw, 1, [148, 163, 184, 55]);
    draw_text_line(
        &mut img,
        fonts,
        rx,
        516,
        20.0,
        rw,
        [148, 163, 184, 230],
        footer_text,
    );

    img
}

pub(crate) fn render_rom_poster(
    fonts: &[FontVec],
    site_title: &str,
    rom_title: &str,
    rom_platform: &str,
    rom_set_name: &str,
    thumbnail: Option<&RgbaImage>,
) -> RgbaImage {
    let mut img = RgbaImage::new(OG_WIDTH, OG_HEIGHT);
    let accent = platform_theme_color(rom_platform);
    let secondary = [99, 102, 241];
    let plat_upper = rom_platform.to_ascii_uppercase();

    render_arcade_background(
        &mut img,
        accent,
        secondary,
        24,
        (276.0, 315.0, 380.0, 320.0),
        (1040.0, 90.0, 460.0, 340.0),
    );
    draw_crt_showcase_panel(
        &mut img,
        fonts,
        accent,
        &plat_upper,
        &rom_set_name.to_ascii_uppercase(),
        thumbnail,
    );

    let rx = 536;
    let rw = 608;

    let mut bx = rx;
    bx += draw_pill_badge(
        &mut img,
        fonts,
        bx,
        84,
        19.0,
        accent,
        [248, 250, 252, 255],
        &plat_upper,
    ) + 12;
    draw_pill_badge(
        &mut img,
        fonts,
        bx,
        84,
        19.0,
        [16, 185, 129],
        [209, 250, 229, 255],
        "在线游玩 · INSTANT PLAY",
    );

    let after_title_y = draw_wrapped_text(
        &mut img,
        fonts,
        rx,
        154,
        48.0,
        rw,
        2,
        [248, 250, 252, 255],
        rom_title,
    );

    let desc_y = (after_title_y + 20).max(292);
    draw_text_line(
        &mut img,
        fonts,
        rx,
        desc_y,
        24.0,
        rw,
        [203, 213, 225, 240],
        "免装客户端浏览器即点即玩 · 支持手柄、云存档与双人联机",
    );

    let badge_y = (desc_y + 62).max(378);
    let mut cx = rx;
    for &(label, rgb) in &[
        ("云端存档", [99, 102, 241]),
        ("手柄即插即用", [14, 165, 233]),
        ("一起来玩 · 在线双打", [16, 185, 129]),
    ] {
        let used = draw_pill_badge(
            &mut img,
            fonts,
            cx,
            badge_y,
            19.0,
            rgb,
            [241, 245, 249, 245],
            label,
        );
        cx += used + 12;
    }

    fill_rect(&mut img, rx, 482, rw, 1, [148, 163, 184, 55]);
    let brand_line = format!("{site_title} · PIXEL ARCADE");
    draw_text_line(
        &mut img,
        fonts,
        rx,
        506,
        22.0,
        rw,
        [226, 232, 240, 240],
        &brand_line,
    );

    img
}

pub(crate) fn render_room_poster(fonts: &[FontVec], spec: &RoomPosterSpec<'_>) -> RgbaImage {
    let mut img = RgbaImage::new(OG_WIDTH, OG_HEIGHT);
    let accent = if spec.is_protected {
        [99, 102, 241]
    } else if spec.host_online {
        [16, 185, 129]
    } else {
        [100, 116, 139]
    };
    let plat_color = if spec.is_protected {
        [245, 158, 11]
    } else {
        platform_theme_color(spec.rom_platform)
    };
    let plat_upper = if spec.is_protected {
        "PRIVATE".to_string()
    } else {
        spec.rom_platform.to_ascii_uppercase()
    };
    let crt_sub = if spec.is_protected {
        "CO-OP".to_string()
    } else {
        spec.rom_set_name.to_ascii_uppercase()
    };
    let crt_thumb = if spec.is_protected {
        None
    } else {
        spec.thumbnail
    };

    render_arcade_background(
        &mut img,
        accent,
        plat_color,
        24,
        (276.0, 315.0, 380.0, 320.0),
        (1040.0, 90.0, 460.0, 340.0),
    );
    draw_crt_showcase_panel(&mut img, fonts, accent, &plat_upper, &crt_sub, crt_thumb);

    let rx = 536;
    let rw = 608;

    let mut bx = rx;
    bx += draw_pill_badge(
        &mut img,
        fonts,
        bx,
        82,
        19.0,
        accent,
        [209, 250, 229, 255],
        "一起来玩 · CO-OP",
    ) + 10;

    if !spec.is_protected {
        bx += draw_pill_badge(
            &mut img,
            fonts,
            bx,
            82,
            19.0,
            plat_color,
            [248, 250, 252, 255],
            &plat_upper,
        ) + 10;
    }

    if spec.has_password {
        draw_pill_badge(
            &mut img,
            fonts,
            bx,
            82,
            19.0,
            [245, 158, 11],
            [254, 243, 199, 255],
            "需密码",
        );
    } else if spec.is_protected {
        draw_pill_badge(
            &mut img,
            fonts,
            bx,
            82,
            19.0,
            [245, 158, 11],
            [254, 243, 199, 255],
            "私密房间",
        );
    }

    let display_title = if spec.is_protected {
        "好友邀你一起玩"
    } else {
        spec.rom_title
    };
    let after_title_y = draw_wrapped_text(
        &mut img,
        fonts,
        rx,
        146,
        45.0,
        rw,
        2,
        [248, 250, 252, 255],
        display_title,
    );

    let info_y = (after_title_y + 16).clamp(264, 304);
    let host_line = if spec.is_protected {
        "凭邀请链接或密码加入房间".to_string()
    } else {
        format!("房主 @{} · HOST", spec.host_username)
    };
    draw_text_line(
        &mut img,
        fonts,
        rx,
        info_y,
        25.0,
        rw,
        [226, 232, 240, 245],
        &host_line,
    );

    let (seat_badge, seat_rgb) = room_status_badge(
        spec.is_protected,
        spec.host_online,
        spec.allow_play,
        spec.online_count,
    );
    draw_pill_badge(
        &mut img,
        fonts,
        rx,
        info_y + 42,
        20.0,
        seat_rgb,
        [240, 253, 244, 255],
        seat_badge,
    );

    let code_box_w = 450;
    let code_box_h = 136;
    let code_box_y = 410;
    fill_rounded_rect(
        &mut img,
        rx,
        code_box_y,
        code_box_w,
        code_box_h,
        14,
        [15, 23, 42, 235],
    );
    stroke_rounded_rect(
        &mut img,
        rx,
        code_box_y,
        code_box_w,
        code_box_h,
        14,
        2,
        [accent[0], accent[1], accent[2], 175],
    );

    draw_text_line(
        &mut img,
        fonts,
        rx + 22,
        code_box_y + 14,
        17.0,
        code_box_w - 44,
        [148, 163, 184, 230],
        "房间码 · ROOM CODE",
    );

    let spaced_code: String = spec
        .room_code
        .chars()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    draw_text_line(
        &mut img,
        fonts,
        rx + 22,
        code_box_y + 42,
        44.0,
        code_box_w - 44,
        [52, 211, 153, 255],
        &spaced_code,
    );

    let footer_hint = format!("{} · 点链接或扫码即刻进房", spec.site_title);
    draw_text_line(
        &mut img,
        fonts,
        rx + 22,
        code_box_y + 102,
        17.0,
        code_box_w - 44,
        [148, 163, 184, 220],
        &footer_hint,
    );

    draw_qr_code_box(&mut img, 1008, code_box_y, 136, spec.join_url);

    img
}

// ============================================================================
// 600x600 Square Thumbnails (for WeChat / QQ mobile card cropping)
// ============================================================================

fn draw_square_crt(
    img: &mut RgbaImage,
    fonts: &[FontVec],
    accent: [u8; 3],
    platform_label: &str,
    thumbnail: Option<&RgbaImage>,
) {
    let px = 148;
    let py = 60;
    let pw = 304;
    let ph = 268;
    fill_rounded_rect(img, px, py, pw, ph, 18, [7, 11, 22, 245]);
    stroke_rounded_rect(
        img,
        px,
        py,
        pw,
        ph,
        18,
        2,
        [accent[0], accent[1], accent[2], 130],
    );

    let sx = px + 14;
    let sy = py + 14;
    let sw = pw - 28;
    let sh = ph - 28;
    fill_rounded_rect(img, sx, sy, sw, sh, 12, [12, 18, 34, 255]);

    if let Some(thumb) = thumbnail
        && thumb.width() > 0
        && thumb.height() > 0
    {
        blit_thumbnail_in_crt(img, thumb, sx, sy, sw as u32, sh as u32, 12);
    } else {
        draw_stylized_pixel_crt_art(img, fonts, sx, sy, sw, sh, accent, platform_label);
    }

    for y in (sy..(sy + sh)).step_by(3) {
        fill_rect(img, sx, y, sw, 1, [5, 8, 18, 32]);
    }
    stroke_rounded_rect(img, sx, sy, sw, sh, 12, 1, [148, 163, 184, 70]);
}

pub(crate) fn render_site_square_poster(
    fonts: &[FontVec],
    site_title: &str,
    site_subtitle: &str,
) -> RgbaImage {
    let mut img = RgbaImage::new(OG_SQUARE_SIZE, OG_SQUARE_SIZE);
    let accent = [99, 102, 241];
    let secondary = [16, 185, 129];

    render_arcade_background(
        &mut img,
        accent,
        secondary,
        20,
        (300.0, 200.0, 280.0, 240.0),
        (500.0, 500.0, 260.0, 240.0),
    );
    draw_square_crt(&mut img, fonts, accent, "14 PLATFORMS", None);

    draw_pill_badge_centered(
        &mut img,
        fonts,
        300,
        346,
        16.0,
        secondary,
        [209, 250, 229, 255],
        "1P + 2P 在线双打",
    );

    let after_title = draw_wrapped_text_centered(
        &mut img,
        fonts,
        48,
        396,
        38.0,
        504,
        2,
        [248, 250, 252, 255],
        site_title,
    );

    draw_text_centered(
        &mut img,
        fonts,
        48,
        (after_title + 10).min(510),
        504,
        20.0,
        [165, 180, 252, 240],
        site_subtitle,
    );

    fill_rect(&mut img, 80, 536, 440, 1, [148, 163, 184, 55]);
    draw_text_centered(
        &mut img,
        fonts,
        48,
        548,
        504,
        16.0,
        [148, 163, 184, 220],
        "PIXEL ARCADE · 免装即点即玩",
    );
    img
}

pub(crate) fn render_rom_square_poster(
    fonts: &[FontVec],
    site_title: &str,
    rom_title: &str,
    rom_platform: &str,
    thumbnail: Option<&RgbaImage>,
) -> RgbaImage {
    let mut img = RgbaImage::new(OG_SQUARE_SIZE, OG_SQUARE_SIZE);
    let accent = platform_theme_color(rom_platform);
    let plat_upper = rom_platform.to_ascii_uppercase();

    render_arcade_background(
        &mut img,
        accent,
        [99, 102, 241],
        20,
        (300.0, 200.0, 280.0, 240.0),
        (500.0, 500.0, 260.0, 240.0),
    );
    draw_square_crt(&mut img, fonts, accent, &plat_upper, thumbnail);

    draw_pill_badge_centered(
        &mut img,
        fonts,
        300,
        346,
        16.0,
        accent,
        [248, 250, 252, 255],
        &plat_upper,
    );

    let after_title = draw_wrapped_text_centered(
        &mut img,
        fonts,
        48,
        396,
        36.0,
        504,
        2,
        [248, 250, 252, 255],
        rom_title,
    );

    draw_text_centered(
        &mut img,
        fonts,
        48,
        (after_title + 8).min(506),
        504,
        19.0,
        [203, 213, 225, 235],
        "浏览器即点即玩 · 支持双人联机",
    );

    fill_rect(&mut img, 80, 536, 440, 1, [148, 163, 184, 55]);
    let footer = format!("{site_title} · PIXEL ARCADE");
    draw_text_centered(
        &mut img,
        fonts,
        48,
        548,
        504,
        16.0,
        [148, 163, 184, 225],
        &footer,
    );
    img
}

pub(crate) fn render_room_square_poster(fonts: &[FontVec], spec: &RoomPosterSpec<'_>) -> RgbaImage {
    let mut img = RgbaImage::new(OG_SQUARE_SIZE, OG_SQUARE_SIZE);
    let accent = if spec.is_protected {
        [99, 102, 241]
    } else if spec.host_online {
        [16, 185, 129]
    } else {
        [100, 116, 139]
    };
    let plat_color = if spec.is_protected {
        [245, 158, 11]
    } else {
        platform_theme_color(spec.rom_platform)
    };
    let crt_label = if spec.is_protected {
        "PRIVATE".to_string()
    } else {
        spec.rom_platform.to_ascii_uppercase()
    };
    let crt_thumb = if spec.is_protected {
        None
    } else {
        spec.thumbnail
    };

    render_arcade_background(
        &mut img,
        accent,
        plat_color,
        20,
        (300.0, 200.0, 280.0, 240.0),
        (500.0, 500.0, 260.0, 240.0),
    );
    draw_square_crt(&mut img, fonts, accent, &crt_label, crt_thumb);

    let (seat_badge, seat_rgb) = room_status_badge(
        spec.is_protected,
        spec.host_online,
        spec.allow_play,
        spec.online_count,
    );
    draw_pill_badge_centered(
        &mut img,
        fonts,
        300,
        346,
        16.0,
        seat_rgb,
        [240, 253, 244, 255],
        seat_badge,
    );

    let display_title = if spec.is_protected {
        "好友邀你一起玩"
    } else {
        spec.rom_title
    };
    let after_title = draw_wrapped_text_centered(
        &mut img,
        fonts,
        48,
        396,
        34.0,
        504,
        2,
        [248, 250, 252, 255],
        display_title,
    );

    let sub = if spec.is_protected {
        format!("房间码 {} · 凭链接或密码加入", spec.room_code)
    } else {
        format!("房主 @{} · 房间码 {}", spec.host_username, spec.room_code)
    };
    draw_text_centered(
        &mut img,
        fonts,
        48,
        (after_title + 8).min(506),
        504,
        19.0,
        [52, 211, 153, 255],
        &sub,
    );

    fill_rect(&mut img, 80, 536, 440, 1, [148, 163, 184, 55]);
    let footer = format!("{} · 一起来玩", spec.site_title);
    draw_text_centered(
        &mut img,
        fonts,
        48,
        548,
        504,
        16.0,
        [148, 163, 184, 225],
        &footer,
    );
    img
}
