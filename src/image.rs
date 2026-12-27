use std::time::Duration;

use nanocode_http::Client;
use serde_json::{Value, json};

use crate::text;

const TIMEOUT: Duration = Duration::from_secs(120);
const GEMINI: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const OPENROUTER: &str = "https://openrouter.ai/api/v1/chat/completions";

/// Where images are made: Gemini's API directly, or the same models through OpenRouter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Gemini,
    OpenRouter,
}

pub struct Images {
    backend: Backend,
    client: Client,
    key: String,
    model: String,
}

#[derive(Debug)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    /// What the provider says the call cost in dollars; 0 when it doesn't say.
    pub cost: f64,
}

const SIZE: &str = "2K";
/// The aspect ratios both providers take.
pub const ASPECTS: [&str; 10] = ["1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"];

impl Images {
    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn new(backend: Backend, key: String, model: String) -> Result<Self, String> {
        let client = Client::builder().build().map_err(|error| error.to_string())?;
        Ok(Self { backend, client, key, model })
    }

    /// Makes one image at 2K (1K is the provider default, and looks soft in chat), in aspect, such as 16:9, or 1:1.
    pub async fn generate(&self, prompt: &str, references: &[(String, Vec<u8>)], aspect: Option<&str>) -> Result<Image, String> {
        let aspect = aspect.unwrap_or("1:1");
        let request = match self.backend {
            Backend::Gemini => {
                let mut parts = vec![json!({ "text": prompt })];
                parts.extend(references.iter().map(|(mime, bytes)| json!({ "inline_data": { "data": text::base64(bytes), "mime_type": mime } })));
                let body = json!({
                    "contents": [{ "parts": parts, "role": "user" }],
                    "generationConfig": { "responseModalities": ["IMAGE", "TEXT"], "imageConfig": { "aspectRatio": aspect, "imageSize": SIZE } },
                });
                self.client.post(format!("{GEMINI}/{}:generateContent", self.model)).header("x-goog-api-key", self.key.as_str()).json(&body).send()
            }
            Backend::OpenRouter => {
                let mut content = vec![json!({ "type": "text", "text": prompt })];
                content.extend(
                    references
                        .iter()
                        .map(|(mime, bytes)| json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{}", text::base64(bytes)) } })),
                );
                let body = json!({
                    "model": self.model,
                    "modalities": ["image", "text"],
                    "image_config": { "aspect_ratio": aspect, "image_size": SIZE },
                    "messages": [{ "role": "user", "content": content }],
                });
                self.client.post(OPENROUTER).header("authorization", format!("Bearer {}", self.key)).json(&body).send()
            }
        };
        let response = nanocode_executor::timeout(TIMEOUT, request)
            .await
            .map_err(|_| format!("timed out after {} seconds", TIMEOUT.as_secs()))?
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let reply = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", reply.chars().take(300).collect::<String>()));
        }
        let reply: Value = serde_json::from_str(&reply).map_err(|error| error.to_string())?;
        match self.backend {
            Backend::Gemini => {
                crate::log(json!({ "event": "image.call", "model": self.model, "usage": reply["usageMetadata"] }));
                first_image(&reply)
            }
            Backend::OpenRouter => {
                crate::log(json!({ "event": "image.call", "model": self.model, "usage": reply["usage"] }));
                first_routed_image(&reply).map(|image| Image { cost: crate::web::cost(&reply), ..image })
            }
        }
    }
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => "png",
    }
}

fn first_routed_image(reply: &Value) -> Result<Image, String> {
    let message = &reply["choices"][0]["message"];
    for image in message["images"].as_array().into_iter().flatten() {
        let url = image["image_url"]["url"].as_str().unwrap_or_default();
        let Some((mime, data)) = url.strip_prefix("data:").and_then(|url| url.split_once(";base64,")) else {
            continue;
        };
        return Ok(Image { bytes: text::unbase64(data).ok_or("the image data was not base64")?, extension: extension(mime), cost: 0.0 });
    }
    let said = message["content"].as_str().unwrap_or_default();
    let choice = &reply["choices"][0];
    let reason = choice["native_finish_reason"].as_str().or_else(|| choice["finish_reason"].as_str()).unwrap_or("no image");
    Err(format!("the model returned no image ({reason}){}", if said.is_empty() { String::new() } else { format!(": {said}") }))
}

fn first_image(reply: &Value) -> Result<Image, String> {
    let parts = reply["candidates"][0]["content"]["parts"].as_array().cloned().unwrap_or_default();
    for part in &parts {
        let inline = if part["inlineData"].is_object() { &part["inlineData"] } else { &part["inline_data"] };
        if let Some(data) = inline["data"].as_str() {
            let mime = inline["mimeType"].as_str().or_else(|| inline["mime_type"].as_str()).unwrap_or("image/png");
            return Ok(Image { bytes: text::unbase64(data).ok_or("the image data was not base64")?, extension: extension(mime), cost: 0.0 });
        }
    }
    let said: String = parts.iter().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join(" ");
    let reason = reply["candidates"][0]["finishReason"].as_str().unwrap_or("no image");
    Err(format!("the model returned no image ({reason}){}", if said.is_empty() { String::new() } else { format!(": {said}") }))
}

/// The image type from the file's first bytes, so a mislabeled file still uploads correctly.
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

pub fn decode(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    image::load_from_memory(bytes).map_err(|error| format!("The image could not be read: {error}"))
}

/// An image re-encoded as JPEG, shrinking its longer side until it fits in limit bytes.
pub fn fit_jpeg(bytes: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let decoded = decode(bytes)?;
    let mut side = decoded.width().max(decoded.height());
    loop {
        let sized =
            if side < decoded.width().max(decoded.height()) { decoded.resize(side, side, image::imageops::FilterType::Lanczos3) } else { decoded.clone() };
        let mut out = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&sized.to_rgb8()).map_err(|error| error.to_string())?;
        let out = out.into_inner();
        if out.len() <= limit || side <= 256 {
            return Ok(out);
        }
        side = side * 3 / 4;
    }
}

/// An image re-encoded as PNG, no more than side pixels on its longer side.
pub fn shrink(bytes: &[u8], side: u32) -> Result<Vec<u8>, String> {
    let mut decoded = decode(bytes)?;
    if decoded.width() > side || decoded.height() > side {
        decoded = decoded.resize(side, side, image::imageops::FilterType::Lanczos3);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    decoded.write_to(&mut out, image::ImageFormat::Png).map_err(|error| error.to_string())?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_first_inline_image_or_explains_why_not() {
        let reply = json!({ "candidates": [{ "content": { "parts": [{ "text": "here" }, { "inlineData": { "mimeType": "image/jpeg", "data": "Zm9v" } }] } }] });
        let image = first_image(&reply).unwrap();
        assert_eq!((image.bytes.as_slice(), image.extension), (b"foo".as_slice(), "jpg"));
        let refused = json!({ "candidates": [{ "finishReason": "IMAGE_SAFETY", "content": { "parts": [{ "text": "no" }] } }] });
        assert!(first_image(&refused).unwrap_err().contains("IMAGE_SAFETY"));
    }

    #[test]
    fn reads_the_first_routed_image_or_explains_why_not() {
        let reply = json!({ "choices": [{ "message": { "content": null, "images": [{ "type": "image_url", "image_url": { "url": "data:image/webp;base64,Zm9v" } }] } }] });
        let image = first_routed_image(&reply).unwrap();
        assert_eq!((image.bytes.as_slice(), image.extension), (b"foo".as_slice(), "webp"));
        let refused = json!({ "choices": [{ "finish_reason": "stop", "native_finish_reason": "IMAGE_SAFETY", "message": { "content": "no" } }] });
        assert!(first_routed_image(&refused).unwrap_err().contains("IMAGE_SAFETY): no"));
    }

    #[test]
    fn big_images_fit_discords_limit() {
        let mut pixels = image::RgbImage::new(1200, 900);
        for (x, y, pixel) in pixels.enumerate_pixels_mut() {
            *pixel = image::Rgb([(x * 7 % 256) as u8, (y * 13 % 256) as u8, ((x ^ y) % 256) as u8]);
        }
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(pixels).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let fitted = fit_jpeg(&png.into_inner(), 200_000).unwrap();
        assert!(fitted.len() <= 200_000);
        assert_eq!(image_type(&fitted), Some("image/jpeg"));
    }

    #[test]
    fn small_images_stay_small() {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(512, 256).write_to(&mut out, image::ImageFormat::Png).unwrap();
        let shrunk = image::load_from_memory(&shrink(out.get_ref(), 128).unwrap()).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (128, 64));
    }

    #[test]
    fn avatar_type_comes_from_the_bytes() {
        assert_eq!(image_type(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(image_type(b"\xFF\xD8\xFF\xE0"), Some("image/jpeg"));
        assert_eq!(image_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_type(b"hello"), None);
    }
}
