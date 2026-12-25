use std::fmt::Write as _;

// The workspace cannot publish files under _imp. Only our illustrated covers use this path.
pub(super) const FILE: &str = "_imp/cover.svg";

pub(super) fn render(slug: &str) -> String {
    let seed = slug.bytes().fold(2_166_136_261_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(16_777_619));
    let (base, shade, ink, accent) = [
        ("#211938", "#36264e", "#bfa4ef", "#f5cb9a"),
        ("#132c31", "#1c494a", "#68d2b9", "#e8dca2"),
        ("#382326", "#592d3b", "#f2a79d", "#f9d075"),
        ("#201e40", "#303766", "#99aff8", "#d6f2a0"),
        ("#36251f", "#553729", "#f2bb80", "#fbdfaa"),
        ("#2b2036", "#493054", "#d6a2e5", "#f5bed2"),
    ][(seed % 6) as usize];
    let shift = (seed >> 16) % 48;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360" viewBox="0 0 640 360"><rect width="640" height="360" fill="{base}"/><circle cx="{}" cy="180" r="218" fill="{shade}"/>"#,
        290 + shift
    );
    match (seed >> 8) % 4 {
        0 => {
            for i in 0..8 {
                let r = 46 + 18 * i;
                let _ = write!(
                    svg,
                    r#"<ellipse cx="320" cy="180" rx="{r}" ry="{}" transform="rotate(-24 320 180)" fill="none" stroke="{ink}" stroke-opacity=".58" stroke-width="3"/>"#,
                    r / 2
                );
            }
            let _ = write!(svg, r#"<circle cx="320" cy="180" r="29" fill="{accent}"/>"#);
        }
        1 => {
            for i in 0..5 {
                let x = 123 + 63 * i + shift;
                let y = 156 - ((seed >> i) % 4) * 22;
                let _ =
                    write!(svg, r#"<rect x="{x}" y="{y}" width="50" height="{}" rx="24" fill="{}" opacity=".9"/>"#, 254 - y, if i == 2 { accent } else { ink });
            }
        }
        2 => {
            for i in 0..5 {
                let y = 88 + i * 44;
                let _ = write!(
                    svg,
                    r#"<path d="M90 {y} Q180 {} 260 {y} T430 {y} T550 {y}" stroke="{}" fill="none" stroke-linecap="round" stroke-width="{}"/>"#,
                    y + 72,
                    if i == 2 { accent } else { ink },
                    if i == 2 { 13 } else { 4 }
                );
            }
        }
        _ => {
            for i in 0..6 {
                let r = 130 - i * 19;
                let _ = write!(
                    svg,
                    r#"<rect x="{}" y="{}" width="{}" height="{}" rx="14" transform="rotate(45 320 180)" fill="{}" stroke="{ink}" stroke-width="3"/>"#,
                    320 - r,
                    180 - r,
                    2 * r,
                    2 * r,
                    if i == 5 {
                        accent
                    } else if i % 2 == 0 {
                        shade
                    } else {
                        base
                    }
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
    fn rendered_cover_is_stable_small_and_varies_by_site() {
        let first = render("paper-planes");
        assert_eq!(first, render("paper-planes"));
        assert_ne!(first, render("paper-boats"));
        assert!(first.starts_with("<svg") && first.ends_with("</svg>") && first.len() < 4096);
        assert!(!render("<script>").contains("<script>"));
    }
}
