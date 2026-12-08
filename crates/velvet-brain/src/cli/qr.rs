//! Compact UTF-8 terminal QR code renderer backed by `qrcodegen` (Nayuki ISO/IEC 18004).
//!
//! Uses Unicode half-block characters (`▀`, `▄`, `█`, ` `) so each terminal row
//! packs two QR rows, keeping the code roughly square and scannable from a phone
//! camera directly off a terminal window.

use anyhow::{Context, Result};
use qrcodegen::{QrCode, QrCodeEcc};

/// Minimum quiet-zone width in modules (ISO/IEC 18004 specifies 4 modules).
const QUIET_ZONE: i32 = 4;

/// Render `text` as a compact UTF-8 half-block QR code.
///
/// - When `use_ansi` is `true`, each row uses explicit black-on-white ANSI colors
///   (`\x1b[30;47m` ... `\x1b[0m`) so dark modules are always black ink on white paper
///   regardless of whether the terminal uses a dark or light theme.
/// - When `use_ansi` is `false` (e.g. `NO_COLOR` set or captured output), renders plain
///   Unicode half-blocks assuming a dark terminal background (`█` = white quiet zone /
///   light module, ` ` = dark module).
pub(super) fn render_terminal_qr(text: &str, use_ansi: bool) -> Result<String> {
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium)
        .context("could not encode setup URL as a QR code")?;
    Ok(render_matrix(&qr, use_ansi))
}

/// Render `text` as a crisp, self-contained SVG QR code using Velvet's
/// Warm Ivory (`#F2EFEA`) quiet zone and Mineral Obsidian (`#0A0908`) modules.
pub(crate) fn render_svg_qr(text: &str) -> Result<String> {
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium)
        .context("could not encode URL as a QR code")?;
    let size = qr.size();
    let total = size + QUIET_ZONE * 2;
    let mut path = String::with_capacity((size * size) as usize * 6);
    for y in 0..size {
        let mut x = 0;
        while x < size {
            if !qr.get_module(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < size && qr.get_module(x, y) {
                x += 1;
            }
            let run = x - start;
            use std::fmt::Write;
            let _ = write!(
                path,
                "M{},{}h{}v1h-{}z",
                start + QUIET_ZONE,
                y + QUIET_ZONE,
                run,
                run
            );
        }
    }
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {total} {total}" shape-rendering="crispEdges" role="img" aria-label="QR code"><rect width="100%" height="100%" fill="#F2EFEA"/><path d="{path}" fill="#0A0908"/></svg>"##
    ))
}

fn render_matrix(qr: &QrCode, use_ansi: bool) -> String {
    let size = qr.size();
    let total = size + QUIET_ZONE * 2;
    let is_dark = |x: i32, y: i32| -> bool {
        let qx = x - QUIET_ZONE;
        let qy = y - QUIET_ZONE;
        qx >= 0 && qy >= 0 && qx < size && qy < size && qr.get_module(qx, qy)
    };

    let mut out = String::new();
    let mut y = 0;
    while y < total {
        if use_ansi {
            out.push_str("\x1b[30;47m");
        }
        for x in 0..total {
            let top_dark = is_dark(x, y);
            let bottom_dark = if y + 1 < total {
                is_dark(x, y + 1)
            } else {
                false
            };
            let ch = if use_ansi {
                // Foreground = black (dark), Background = white (light)
                match (top_dark, bottom_dark) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                }
            } else {
                // Dark terminal fallback: Foreground = light, Background = dark
                match (top_dark, bottom_dark) {
                    (false, false) => '█',
                    (false, true) => '▀',
                    (true, false) => '▄',
                    (true, true) => ' ',
                }
            };
            out.push(ch);
        }
        if use_ansi {
            out.push_str("\x1b[0m");
        }
        y += 2;
        if y < total {
            out.push('\n');
        }
    }
    out
}

/// True when ANSI color escape sequences should be emitted on stdout.
pub(super) fn should_use_ansi() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("TERM")
        .ok()
        .is_some_and(|term| term.eq_ignore_ascii_case("dumb"))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_half_block_qr_with_uniform_width_and_quiet_zone() {
        let url = "http://192.168.1.50:7420/remote#setup?token=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let plain = render_terminal_qr(url, false).unwrap();
        let lines: Vec<&str> = plain.lines().collect();
        assert!(
            lines.len() >= 18 && lines.len() <= 35,
            "unexpected height: {}",
            lines.len()
        );

        let width = lines[0].chars().count();
        assert!(width >= 37, "expected >= 37 modules wide, got {width}");
        for line in &lines {
            assert_eq!(
                line.chars().count(),
                width,
                "all rows must have identical width"
            );
            assert!(
                line.chars().all(|c| matches!(c, '█' | '▀' | '▄' | ' ')),
                "unexpected character in plain QR"
            );
        }
        // Top two half-block rows (4 modules) must be solid quiet zone (`█` in plain mode).
        assert!(lines[0].chars().all(|c| c == '█'));
        assert!(lines[1].chars().all(|c| c == '█'));
        // Left and right 4-module borders must be solid quiet zone.
        for line in &lines {
            let chars: Vec<char> = line.chars().collect();
            assert!(chars[..4].iter().all(|&c| c == '█'));
            assert!(chars[width - 4..].iter().all(|&c| c == '█'));
        }
    }

    #[test]
    fn ansi_qr_wraps_every_row_with_black_on_white_and_reset() {
        let rendered = render_terminal_qr("http://192.168.1.50:7420/remote", true).unwrap();
        for line in rendered.lines() {
            assert!(line.starts_with("\x1b[30;47m"));
            assert!(line.ends_with("\x1b[0m"));
        }
        // Verify exact bit-for-bit polarity inversion vs plain mode.
        let plain = render_terminal_qr("http://192.168.1.50:7420/remote", false).unwrap();
        let ansi_stripped: Vec<String> = rendered
            .lines()
            .map(|l| {
                l.strip_prefix("\x1b[30;47m")
                    .unwrap()
                    .strip_suffix("\x1b[0m")
                    .unwrap()
                    .chars()
                    .map(|c| match c {
                        '█' => ' ',
                        ' ' => '█',
                        '▀' => '▄',
                        '▄' => '▀',
                        other => other,
                    })
                    .collect()
            })
            .collect();
        assert_eq!(ansi_stripped.join("\n"), plain);
    }

    #[test]
    fn renders_valid_svg_qr_with_velvet_palette_and_quiet_zone() {
        let svg = render_svg_qr("http://velvet.local:7420").unwrap();
        assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg""#));
        assert!(svg.contains(r##"fill="#F2EFEA""##));
        assert!(svg.contains(r##"fill="#0A0908""##));
        assert!(
            svg.contains("M4,4h7v1h-7z"),
            "top-left finder bar starts after 4-module quiet zone"
        );
        assert!(svg.ends_with("</svg>"));
        assert_ne!(
            svg,
            render_svg_qr("http://192.168.1.50:7420").unwrap(),
            "different URLs must encode distinct QR paths"
        );
    }
}
