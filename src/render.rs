//! SVG to PNG, so the model can draw charts and cards as SVG and post them as images.
//! The fonts are built in (the image has none), and images an SVG links come only from
//! the workspace, never the host's files or the network.

use std::{collections::HashMap, sync::Arc};

use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{ImageHrefResolver, ImageKind, Options, Tree},
};

const FONTS: [&[u8]; 3] = [
    include_bytes!("../assets/fonts/DejaVuSans.ttf"),
    include_bytes!("../assets/fonts/DejaVuSans-Bold.ttf"),
    include_bytes!("../assets/fonts/DejaVuSansMono.ttf"),
];
/// The longest side of a rendered PNG, in pixels.
const MAX_SIDE: f32 = 4096.0;
/// Images one SVG may link.
pub const MAX_LINKED: usize = 16;

/// The image paths an SVG links with href (data: URIs are inline and need no loading).
pub fn linked(svg: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in svg.split("href=").skip(1) {
        let Some(quote) = part.chars().next().filter(|quote| *quote == '"' || *quote == '\'') else { continue };
        let Some(value) = part[1..].split(quote).next() else { continue };
        let value = value.trim();
        if !value.is_empty() && !value.starts_with('#') && !value.starts_with("data:") && !found.iter().any(|known| known == value) {
            found.push(value.to_owned());
        }
    }
    found.truncate(MAX_LINKED);
    found
}

/// Renders an SVG at twice its size (less when that would pass MAX_SIDE) as a PNG.
/// linked maps each href to the bytes of the image it names.
pub fn png(svg: &[u8], linked: HashMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
    let mut options = Options { font_family: "DejaVu Sans".to_owned(), ..Options::default() };
    let fonts = options.fontdb_mut();
    for font in FONTS {
        fonts.load_font_data(font.to_vec());
    }
    fonts.set_serif_family("DejaVu Sans");
    fonts.set_sans_serif_family("DejaVu Sans");
    fonts.set_cursive_family("DejaVu Sans");
    fonts.set_fantasy_family("DejaVu Sans");
    fonts.set_monospace_family("DejaVu Sans Mono");
    options.image_href_resolver = ImageHrefResolver {
        resolve_data: ImageHrefResolver::default_data_resolver(),
        resolve_string: Box::new(move |href, _| {
            let data = Arc::new(linked.get(href.trim())?.clone());
            match crate::tools::image_type(&data)? {
                "image/png" => Some(ImageKind::PNG(data)),
                "image/jpeg" => Some(ImageKind::JPEG(data)),
                "image/gif" => Some(ImageKind::GIF(data)),
                _ => Some(ImageKind::WEBP(data)),
            }
        }),
    };
    let tree = Tree::from_data(svg, &options).map_err(|error| format!("The SVG could not be read: {error}"))?;
    let size = tree.size();
    let scale = (MAX_SIDE / size.width().max(size.height())).min(2.0);
    let (width, height) = ((size.width() * scale).ceil() as u32, (size.height() * scale).ceil() as u32);
    let mut pixmap = Pixmap::new(width.max(1), height.max(1)).ok_or("The SVG has no size to render")?;
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_images_an_svg_links() {
        let svg = r##"<svg><image href="a.png"/><image xlink:href='/imp/1/2/b.jpg'/><use href="#x"/><image href="data:image/png;base64,AA"/><image href="a.png"/></svg>"##;
        assert_eq!(linked(svg), ["a.png", "/imp/1/2/b.jpg"]);
    }

    #[test]
    fn renders_text_and_linked_images_at_twice_the_size() {
        let mut dot = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(4, 4).write_to(&mut dot, image::ImageFormat::Png).unwrap();
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#123"/>
            <text x="10" y="60" font-family="Helvetica" font-size="40" font-weight="bold" fill="#fff">Wrapped</text>
            <image href="dot.png" x="150" y="10" width="40" height="40"/><image href="/etc/hosts" width="1" height="1"/></svg>"##;
        let png = png(svg, HashMap::from([("dot.png".to_owned(), dot.into_inner())])).unwrap();
        let drawn = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(drawn.dimensions(), (400, 200));
        // The text drew in white, so the built-in font loaded for a font the image doesn't have.
        assert!(drawn.pixels().any(|pixel| pixel.0[0] > 200 && pixel.0[1] > 200));
    }
}
