//! Pictures of ECU screens, drawn from the same items as the on-screen canvas
//! (SVG rendered to PNG with resvg, so it works without a visible window).

use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use resvg::{tiny_skia, usvg};
use slint::Color;

use crate::ScreenItem;

const FONT: &str =
    "Arial, Helvetica, 'Helvetica Neue', 'Segoe UI', 'DejaVu Sans', 'Liberation Sans', sans-serif";
const HEADER: f32 = 34.0;
/// pixels per layout unit in the picture (the screen opens at about 0.8)
const ZOOM: f32 = 1.0;
/// render at 3x: values stay sharp when zoomed in
const SCALE: f32 = 3.0;
/// Largest PNG, in pixels (about 480 MB while drawing): bigger screens are drawn
/// at a little less than [`SCALE`].
const MAX_PIXELS: f32 = 120_000_000.0;

fn fontdb() -> Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
    .clone()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn rgb(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.red(), c.green(), c.blue())
}

fn opacity(c: Color) -> f32 {
    c.alpha() as f32 / 255.0
}

/// Break text into lines that fit `width` (estimated glyph widths).
fn wrap(text: &str, width: f32, px: f32) -> Vec<String> {
    let per = (width / (px * 0.55)).max(1.0) as usize;
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let need = line.chars().count() + word.chars().count() + usize::from(!line.is_empty());
            if need > per && !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        out.push(line);
    }
    out
}

/// One block of text, vertically centred in (x, y, w, h).
#[allow(clippy::too_many_arguments)]
fn text_block(
    svg: &mut String,
    text: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    px: f32,
    color: &str,
    weight: u32,
    italic: bool,
    align: i32,
    single: bool,
) {
    if text.trim().is_empty() || w <= 0.0 {
        return;
    }
    let lines = if single {
        vec![text.replace('\n', " ")]
    } else {
        wrap(text, w, px)
    };
    let lh = px * 1.2;
    let total = lh * lines.len() as f32;
    let mut ty = y + (h - total) / 2.0 + px * 0.95;
    let (anchor, tx) = match align {
        1 => ("end", x + w),
        2 => ("middle", x + w / 2.0),
        _ => ("start", x),
    };
    for l in lines {
        let _ = writeln!(
            svg,
            r#"<text x="{tx:.1}" y="{ty:.1}" font-size="{px:.1}" fill="{color}" font-weight="{weight}" font-style="{}" text-anchor="{anchor}">{}</text>"#,
            if italic { "italic" } else { "normal" },
            esc(&l)
        );
        ty += lh;
    }
}

fn picture_data(img: &slint::Image) -> Option<String> {
    let buf = img.to_rgba8()?;
    let rgba = image::RgbaImage::from_raw(buf.width(), buf.height(), buf.as_bytes().to_vec())?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(png))
}

/// The screen as one SVG document (vector: any zoom stays sharp).
pub fn screen_svg(items: &[ScreenItem], w: f32, h: f32, bg: Color, title: &str) -> String {
    let body = screen_body(items, w, h, bg);
    page_svg(&body, w * ZOOM, 0.0, h * ZOOM, title)
}

/// Header band plus the part of `body` from `top`, `ph` high.
fn page_svg(body: &str, pw: f32, top: f32, ph: f32, title: &str) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{pw:.0}" height="{:.0}" viewBox="0 0 {pw:.1} {:.1}" font-family="{FONT}">"#,
        ph + HEADER,
        ph + HEADER
    );
    let _ = writeln!(
        s,
        r##"<rect width="{pw:.1}" height="{HEADER}" fill="#161b22"/><rect y="{:.1}" width="{pw:.1}" height="3" fill="#2ec4a6"/>"##,
        HEADER - 3.0
    );
    text_block(
        &mut s,
        title,
        10.0,
        0.0,
        pw - 20.0,
        HEADER - 3.0,
        14.0,
        "#ffffff",
        700,
        false,
        0,
        true,
    );
    let _ = writeln!(
        s,
        r#"<svg x="0" y="{HEADER}" width="{pw:.1}" height="{ph:.1}" viewBox="0 {top:.1} {pw:.1} {ph:.1}">"#
    );
    s.push_str(body);
    s.push_str("</svg></svg>\n");
    s
}

/// Every item of the screen, in layout coordinates.
fn screen_body(items: &[ScreenItem], w: f32, h: f32, bg: Color) -> String {
    let z = ZOOM;
    let pw = w * z;
    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<rect width="{pw:.1}" height="{:.1}" fill="{}"/>"#,
        h * z,
        rgb(bg)
    );
    for (n, it) in items.iter().enumerate() {
        let (x, y, iw, ih) = (it.x * z, it.y * z, it.w * z, it.h * z);
        if iw <= 0.0 || ih <= 0.0 {
            continue;
        }
        let px = (it.font_px * z).max(9.0);
        let _ = writeln!(
            s,
            r#"<clipPath id="c{n}"><rect x="{x:.1}" y="{y:.1}" width="{iw:.1}" height="{ih:.1}"/></clipPath><g clip-path="url(#c{n})">"#
        );
        let weight = if it.bold { 700 } else { 400 };
        match it.kind {
            0 => {
                if it.has_bg {
                    let _ = writeln!(
                        s,
                        r#"<rect x="{x:.1}" y="{y:.1}" width="{iw:.1}" height="{ih:.1}" rx="3" fill="{}" fill-opacity="{:.2}"/>"#,
                        rgb(it.bg),
                        opacity(it.bg)
                    );
                }
                text_block(
                    &mut s,
                    &it.text,
                    x + 3.0,
                    y,
                    iw - 6.0,
                    ih,
                    px,
                    &rgb(it.fg),
                    weight,
                    it.italic,
                    it.align,
                    false,
                );
            }
            4 => {
                if let Some(data) = picture_data(&it.picture) {
                    let _ = writeln!(
                        s,
                        r#"<image x="{x:.1}" y="{y:.1}" width="{iw:.1}" height="{ih:.1}" preserveAspectRatio="xMidYMid meet" href="data:image/png;base64,{data}"/>"#
                    );
                }
            }
            1 | 2 => {
                let cap = (it.caption_w * z).max(0.0);
                if cap > 0.0 {
                    if it.has_bg {
                        let _ = writeln!(
                            s,
                            r#"<rect x="{x:.1}" y="{y:.1}" width="{cap:.1}" height="{ih:.1}" rx="3" fill="{}" fill-opacity="{:.2}"/>"#,
                            rgb(it.bg),
                            opacity(it.bg)
                        );
                    }
                    text_block(
                        &mut s,
                        &it.text,
                        x + 4.0,
                        y,
                        cap - 8.0,
                        ih,
                        px,
                        &rgb(it.fg),
                        weight,
                        false,
                        0,
                        false,
                    );
                }
                let gap = if it.kind == 1 { 2.0 } else { 0.0 };
                let vx = x + cap + gap;
                let vw = (iw - cap - gap).max(0.0);
                let (stroke, color) = if it.kind == 1 {
                    ("#c5ccd4", "#0b3d91")
                } else {
                    ("#9aa5b1", "#b00020")
                };
                // orange: the ECU gave no answer for this field
                let (fill, stroke) = if it.missing {
                    ("#ff9f1a", "#e06c00")
                } else {
                    ("#ffffff", stroke)
                };
                let _ = writeln!(
                    s,
                    r##"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="3" fill="{fill}" stroke="{stroke}"/>"##,
                    vx + 0.5,
                    y + 0.5,
                    (vw - 1.0).max(0.0),
                    (ih - 1.0).max(0.0)
                );
                text_block(
                    &mut s,
                    &it.value,
                    vx + 5.0,
                    y,
                    vw - 10.0,
                    ih,
                    px,
                    color,
                    600,
                    false,
                    0,
                    true,
                );
            }
            3 => {
                let _ = writeln!(
                    s,
                    r##"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="5" fill="#f7f8fa" stroke="#9aa5b1"/>"##,
                    x + 0.5,
                    y + 0.5,
                    (iw - 1.0).max(0.0),
                    (ih - 1.0).max(0.0)
                );
                text_block(
                    &mut s,
                    &it.text,
                    x + 3.0,
                    y,
                    iw - 6.0,
                    ih,
                    px,
                    "#1f2933",
                    if it.bold { 700 } else { 500 },
                    false,
                    2,
                    false,
                );
            }
            _ => {}
        }
        let _ = writeln!(s, "</g>");
    }
    s
}

/// Render an SVG document to PNG bytes.
pub fn svg_to_png(svg: &str) -> Result<Vec<u8>, String> {
    let opt = usvg::Options {
        fontdb: fontdb(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &opt).map_err(|e| e.to_string())?;
    let size = tree.size();
    // one long picture at full resolution; only a giant screen is scaled
    // down a little, so that it still fits in memory
    let area = (size.width() * size.height()).max(1.0);
    let scale = SCALE.min((MAX_PIXELS / area).sqrt()).max(1.0);
    let (w, h) = (
        (size.width() * scale).ceil() as u32,
        (size.height() * scale).ceil() as u32,
    );
    let mut pix = tiny_skia::Pixmap::new(w.max(1), h.max(1)).ok_or("picture too large")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pix.as_mut(),
    );
    pix.encode_png().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_small_screen() {
        let items = vec![
            ScreenItem {
                kind: 0,
                x: 10.0,
                y: 10.0,
                w: 200.0,
                h: 30.0,
                text: "LANGUAGE <&>".into(),
                fg: Color::from_rgb_u8(0, 0, 0),
                font_px: 12.0,
                ..Default::default()
            },
            ScreenItem {
                kind: 1,
                x: 10.0,
                y: 50.0,
                w: 300.0,
                h: 24.0,
                text: "Country".into(),
                value: "Hungary".into(),
                caption_w: 120.0,
                font_px: 12.0,
                ..Default::default()
            },
        ];
        let svg = screen_svg(
            &items,
            320.0,
            90.0,
            Color::from_rgb_u8(255, 255, 255),
            "Test",
        );
        assert!(svg.contains("LANGUAGE &lt;&amp;&gt;"));
        let png = svg_to_png(&svg).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn wraps_long_text() {
        assert_eq!(wrap("aaa bbb ccc", 30.0, 10.0).len(), 3);
        assert_eq!(wrap("one\ntwo", 1000.0, 10.0), vec!["one", "two"]);
    }
}
