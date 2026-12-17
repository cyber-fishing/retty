//! Font-backed SVG / SVGZ rasterization for Scratchpad images.
//!
//! Rune's `ImageCache::load` deliberately isolates SVG decoding from host OS fonts and
//! builds with empty `FontSet`, causing `<text>` / `<tspan>` elements in Markdown SVG
//! diagrams to disappear. Here we sniff SVG/SVGZ payloads and rasterize them via
//! `rune::svg_rgba_with_options` with validated CJK + Latin fonts (host OS sans-serif
//! when present, plus Retty's bundled fonts as guaranteed cross-platform fallback).

use rune::{ImageError, SvgRasterOptions, svg_rgba_with_options};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Leave headroom below `rune-svg`'s 64 MiB combined font budget for Retty's bundled fonts (~5 MiB).
const MAX_SYSTEM_FONT_BYTES: usize = 54 << 20;

const BUNDLED_MANROPE: &[u8] = include_bytes!("../../assets/fonts/Manrope.ttf");
const BUNDLED_JETBRAINS_REGULAR: &[u8] =
    include_bytes!("../../assets/fonts/JetBrainsMonoNLNerdFontMono-Regular.ttf");
const BUNDLED_JETBRAINS_BOLD: &[u8] =
    include_bytes!("../../assets/fonts/JetBrainsMonoNLNerdFontMono-Bold.ttf");

const PROBE_LATIN_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><text x="1" y="13" font-size="12" fill="#ffffff">A</text></svg>"##;
const PROBE_CJK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><text x="1" y="13" font-size="12" fill="#ffffff">&#x4E2D;</text></svg>"##;

static SVG_RASTER_OPTIONS: OnceLock<SvgRasterOptions> = OnceLock::new();

struct FontCandidate {
    family: &'static str,
    regular: PathBuf,
    bold: Option<PathBuf>,
    require_cjk: bool,
}

/// Returns `true` when `bytes` looks like an SVG XML document or gzip-compressed SVGZ.
///
/// False positives (e.g. non-SVG XML or arbitrary gzip) are harmless because callers fall back
/// to `ImageCache::load` whenever `rasterize_svg` returns `Err`.
pub(crate) fn is_svg_bytes(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let trimmed = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let Some(first_non_ws) = trimmed.iter().position(|b| !b.is_ascii_whitespace()) else {
        return false;
    };
    if trimmed[first_non_ws] != b'<' {
        return false;
    }
    let head = &trimmed[first_non_ws..trimmed.len().min(first_non_ws + 2048)];
    contains_ascii_icase(head, b"<svg")
        || head.starts_with(b"<?xml")
        || head.starts_with(b"<!--")
        || contains_ascii_icase(&head[..head.len().min(64)], b"<!doctype svg")
}

fn contains_ascii_icase(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Rasterizes an SVG or SVGZ payload into straight-alpha sRGB RGBA8 with `<text>` font support.
pub(crate) fn rasterize_svg(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ImageError> {
    svg_rgba_with_options(bytes, svg_raster_options())
}

fn svg_raster_options() -> &'static SvgRasterOptions {
    SVG_RASTER_OPTIONS.get_or_init(build_svg_raster_options)
}

fn has_ink(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0)
}

fn validate_font_blob(blob: &Arc<[u8]>, family: &str, require_cjk: bool) -> bool {
    let probe = SvgRasterOptions::new(16)
        .font_bytes(Arc::clone(blob))
        .fallback_family(family);
    let Ok((_, _, latin)) = svg_rgba_with_options(PROBE_LATIN_SVG, &probe) else {
        return false;
    };
    if !has_ink(&latin) {
        return false;
    }
    if require_cjk {
        let Ok((_, _, cjk)) = svg_rgba_with_options(PROBE_CJK_SVG, &probe) else {
            return false;
        };
        if !has_ink(&cjk) {
            return false;
        }
    }
    true
}

fn read_bounded_font(path: &Path, max_bytes: usize) -> Option<Arc<[u8]>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > max_bytes as u64 {
        return None;
    }
    std::fs::read(path).ok().map(Arc::from)
}

fn build_svg_raster_options() -> SvgRasterOptions {
    let mut opts = SvgRasterOptions::new(0);
    let mut fallback_family: Option<&'static str> = None;

    for candidate in platform_font_candidates() {
        let Some(regular) = read_bounded_font(&candidate.regular, MAX_SYSTEM_FONT_BYTES) else {
            continue;
        };
        if !validate_font_blob(&regular, candidate.family, candidate.require_cjk) {
            continue;
        }
        let regular_len = regular.len();
        opts = opts.font_bytes(regular);
        fallback_family = Some(candidate.family);

        if let Some(bold_path) = &candidate.bold {
            let bold_budget = MAX_SYSTEM_FONT_BYTES.saturating_sub(regular_len);
            if let Some(bold) = read_bounded_font(bold_path, bold_budget)
                && validate_font_blob(&bold, candidate.family, candidate.require_cjk)
            {
                opts = opts.font_bytes(bold);
            }
        }
        break;
    }

    // Always append Retty's bundled fonts so Latin text & explicit font requests work on every
    // platform even when no system fonts are installed (e.g. minimal containers or CI).
    opts = opts
        .font_bytes(BUNDLED_MANROPE)
        .font_bytes(BUNDLED_JETBRAINS_REGULAR)
        .font_bytes(BUNDLED_JETBRAINS_BOLD)
        .fallback_family(fallback_family.unwrap_or("Manrope"));

    opts
}

fn platform_font_candidates() -> Vec<FontCandidate> {
    #[cfg(target_os = "macos")]
    {
        vec![
            FontCandidate {
                family: "PingFang SC",
                regular: PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "PingFang SC",
                regular: PathBuf::from("/System/Library/Fonts/Supplemental/PingFang.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "Hiragino Sans GB",
                regular: PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "Heiti SC",
                regular: PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
                bold: Some(PathBuf::from("/System/Library/Fonts/STHeiti Medium.ttc")),
                require_cjk: true,
            },
            FontCandidate {
                family: "Arial Unicode MS",
                regular: PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "Helvetica",
                regular: PathBuf::from("/System/Library/Fonts/Helvetica.ttc"),
                bold: None,
                require_cjk: false,
            },
        ]
    }

    #[cfg(target_os = "windows")]
    {
        let fonts_dir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        vec![
            FontCandidate {
                family: "Microsoft YaHei",
                regular: fonts_dir.join("msyh.ttc"),
                bold: Some(fonts_dir.join("msyhbd.ttc")),
                require_cjk: true,
            },
            FontCandidate {
                family: "SimHei",
                regular: fonts_dir.join("simhei.ttf"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "SimSun",
                regular: fonts_dir.join("simsun.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "Segoe UI",
                regular: fonts_dir.join("segoeui.ttf"),
                bold: Some(fonts_dir.join("segoeuib.ttf")),
                require_cjk: false,
            },
            FontCandidate {
                family: "Arial",
                regular: fonts_dir.join("arial.ttf"),
                bold: Some(fonts_dir.join("arialbd.ttf")),
                require_cjk: false,
            },
        ]
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![
            FontCandidate {
                family: "Noto Sans CJK SC",
                regular: PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
                )),
                require_cjk: true,
            },
            FontCandidate {
                family: "Noto Sans CJK SC",
                regular: PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
                )),
                require_cjk: true,
            },
            FontCandidate {
                family: "Noto Sans CJK SC",
                regular: PathBuf::from("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Bold.ttc",
                )),
                require_cjk: true,
            },
            FontCandidate {
                family: "Noto Sans CJK SC",
                regular: PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc",
                )),
                require_cjk: true,
            },
            FontCandidate {
                family: "Noto Sans SC",
                regular: PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansSC-Regular.otf"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/opentype/noto/NotoSansSC-Bold.otf",
                )),
                require_cjk: true,
            },
            FontCandidate {
                family: "Noto Sans SC",
                regular: PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansSC-Regular.otf"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/noto-cjk/NotoSansSC-Bold.otf",
                )),
                require_cjk: true,
            },
            FontCandidate {
                family: "WenQuanYi Zen Hei",
                regular: PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "WenQuanYi Zen Hei",
                regular: PathBuf::from("/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "WenQuanYi Micro Hei",
                regular: PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "Droid Sans Fallback",
                regular: PathBuf::from("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf"),
                bold: None,
                require_cjk: true,
            },
            FontCandidate {
                family: "DejaVu Sans",
                regular: PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                )),
                require_cjk: false,
            },
            FontCandidate {
                family: "DejaVu Sans",
                regular: PathBuf::from("/usr/share/fonts/TTF/DejaVuSans.ttf"),
                bold: Some(PathBuf::from("/usr/share/fonts/TTF/DejaVuSans-Bold.ttf")),
                require_cjk: false,
            },
            FontCandidate {
                family: "Liberation Sans",
                regular: PathBuf::from(
                    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                ),
                bold: Some(PathBuf::from(
                    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
                )),
                require_cjk: false,
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_svg_and_svgz_without_matching_png() {
        assert!(is_svg_bytes(
            br#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#
        ));
        assert!(is_svg_bytes(
            b"\xef\xbb\xbf  <?xml version=\"1.0\"?><svg></svg>"
        ));
        assert!(is_svg_bytes(&[0x1f, 0x8b, 0x08, 0x00]));
        assert!(!is_svg_bytes(b"\x89PNG\r\n\x1a\n"));
        assert!(!is_svg_bytes(b"hello world"));
    }

    #[test]
    fn rasterize_svg_renders_text_only_svg_into_visible_ink() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="48" viewBox="0 0 160 48">
            <text x="10" y="34" font-family="sans-serif" font-size="24" fill="#ff3366">Retty SVG</text>
        </svg>"##;

        let (w, h, rgba) = rasterize_svg(svg).expect("text-only SVG must rasterize");
        assert_eq!((w, h), (320, 96));
        let ink_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 32)
            .count();
        assert!(
            ink_pixels > 200,
            "expected visible SVG <text> glyph ink pixels, got only {ink_pixels}"
        );
    }

    #[test]
    fn rasterize_svg_renders_explicit_bold_and_unknown_families() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="140" height="48" viewBox="0 0 140 48">
            <text x="8" y="34" font-family="NonExistentFont, Helvetica, Arial" font-weight="700" font-size="24" fill="#22cc88">OK 123</text>
        </svg>"##;

        let (w, h, rgba) = rasterize_svg(svg).expect("unknown font-family SVG must fall back");
        assert_eq!((w, h), (280, 96));
        let ink_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 32)
            .count();
        assert!(
            ink_pixels > 120,
            "expected visible fallback <text> ink pixels, got {ink_pixels}"
        );
    }

    #[test]
    fn rasterize_svg_renders_cjk_text_when_cjk_system_font_is_available() {
        let has_cjk_candidate = platform_font_candidates()
            .into_iter()
            .filter(|c| c.require_cjk)
            .any(|c| c.regular.is_file());
        if !has_cjk_candidate {
            return;
        }
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="180" height="56" viewBox="0 0 180 56">
            <text x="12" y="38" font-family="sans-serif" font-size="26" fill="#ffffff">架构图状态机</text>
        </svg>"##;
        let (w, h, rgba) = rasterize_svg(svg.as_bytes()).expect("CJK SVG must rasterize");
        assert_eq!((w, h), (360, 112));
        let ink_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 32)
            .count();
        assert!(
            ink_pixels > 400,
            "expected visible CJK <text> glyph ink pixels, got {ink_pixels}"
        );
    }
}
