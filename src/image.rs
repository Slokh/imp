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
                self.client
                    .post(format!("{GEMINI}/{}:generateContent", self.model))
                    .header("x-goog-api-key", self.key.as_str())
                    .json(&body)
                    .send()
            }
            Backend::OpenRouter => {
                let mut content = vec![json!({ "type": "text", "text": prompt })];
                content.extend(references.iter().map(|(mime, bytes)| {
                    json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{}", text::base64(bytes)) } })
                }));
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
}
