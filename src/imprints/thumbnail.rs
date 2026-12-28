use std::fmt::Write as _;

use super::metadata::{Card, Look};

// The workspace cannot publish files under _imp, so a generated cover can use this path.
pub(super) const FILE: &str = "_imp/cover.svg";
/// The same drawing for a Discord card, which can't show an SVG.
pub(super) const PNG: &str = "_imp/cover.png";

fn seed(slug: &str) -> u32 {
    slug.bytes().fold(2_166_136_261_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(16_777_619))
}

pub(super) fn look(slug: &str, card: Option<&Card>) -> Look {
    card.and_then(|card| card.look.clone()).unwrap_or_else(|| Look::from_seed(seed(slug)))
}

pub(super) fn render(slug: &str, card: Option<&Card>) -> String {
    let seed = seed(slug);
    let Look { paper, ink, pop, .. } = look(slug, card);
    // Tiles crop to the shape they need, so every drawing stays inside the middle square.
    let mut svg =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360" viewBox="0 0 640 360"><rect width="640" height="360" fill="{paper}"/>"#);
    match (seed >> 8) % 4 {
        0 => {
            for i in 0..8 {
                let r = 46 + 18 * i;
                let _ = write!(
                    svg,
                    r#"<ellipse cx="320" cy="180" rx="{r}" ry="{}" transform="rotate(-24 320 180)" fill="none" stroke="{ink}" stroke-width="7"/>"#,
                    r / 2
                );
            }
            let _ = write!(svg, r#"<circle cx="320" cy="180" r="38" fill="{pop}"/>"#);
        }
        1 => {
            for i in 0..5 {
                let x = 169 + 63 * i;
                let y = 165 - ((seed >> i) % 4) * 22;
                let _ = write!(svg, r#"<rect x="{x}" y="{y}" width="50" height="{}" rx="24" fill="{}" />"#, 263 - y, if i == 2 { &pop } else { &ink });
            }
        }
        2 => {
            for i in 0..5 {
                let y = 80 + i * 50;
                let _ = write!(
                    svg,
                    r#"<path d="M180 {y} Q250 {} 320 {y} T460 {y}" stroke="{}" fill="none" stroke-linecap="round" stroke-width="{}"/>"#,
                    y + 72,
                    if i == 2 { &pop } else { &ink },
                    if i == 2 { 26 } else { 9 }
                );
            }
        }
        _ => {
            for i in 0..6 {
                let r = 100 - i * 15;
                let _ = write!(
                    svg,
                    r#"<rect x="{}" y="{}" width="{}" height="{}" rx="14" transform="rotate(45 320 180)" fill="{}"/>"#,
                    320 - r,
                    180 - r,
                    2 * r,
                    2 * r,
                    if i % 2 == 0 { &ink } else { &pop }
                );
            }
        }
    }
    svg.push_str("</svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_cover_is_stable_small_and_varies_by_name() {
        let first = render("paper-planes", None);
        assert_eq!(first, render("paper-planes", None));
        assert_ne!(first, render("paper-boats", None));
        assert!(first.starts_with("<svg") && first.ends_with("</svg>") && first.len() < 4096);
        assert!(first.contains(&look("paper-planes", None).paper));
        assert!(!render("<script>", None).contains("<script>"));
    }
}
