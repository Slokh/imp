use std::time::Duration;

use nanocode_http::Client;
use serde_json::{Value, json};

use crate::text;

const TIMEOUT: Duration = Duration::from_secs(120);
const API: &str = "https://generativelanguage.googleapis.com/v1beta/models";

pub struct Images {
    client: Client,
    key: String,
    model: String,
}

#[derive(Debug)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
}

impl Images {
    pub fn new(key: String, model: String) -> Result<Self, String> {
        let client = Client::builder().build().map_err(|error| error.to_string())?;
        Ok(Self { client, key, model })
    }

    pub async fn generate(&self, prompt: &str, references: &[(String, Vec<u8>)]) -> Result<Image, String> {
        let mut parts = vec![json!({ "text": prompt })];
        parts.extend(references.iter().map(|(mime, bytes)| json!({ "inline_data": { "data": text::base64(bytes), "mime_type": mime } })));
        let body = json!({
            "contents": [{ "parts": parts, "role": "user" }],
            "generationConfig": { "responseModalities": ["IMAGE", "TEXT"] },
        });
        let request = self
            .client
            .post(format!("{API}/{}:generateContent", self.model))
            .header("x-goog-api-key", self.key.as_str())
            .json(&body)
            .send();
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
        crate::log(json!({ "event": "image.call", "model": self.model, "usage": reply["usageMetadata"] }));
        first_image(&reply)
    }
}

fn first_image(reply: &Value) -> Result<Image, String> {
    let parts = reply["candidates"][0]["content"]["parts"].as_array().cloned().unwrap_or_default();
    for part in &parts {
        let inline = if part["inlineData"].is_object() { &part["inlineData"] } else { &part["inline_data"] };
        if let Some(data) = inline["data"].as_str() {
            let mime = inline["mimeType"].as_str().or_else(|| inline["mime_type"].as_str()).unwrap_or("image/png");
            let extension = match mime {
                "image/jpeg" => "jpg",
                "image/webp" => "webp",
                _ => "png",
            };
            return Ok(Image { bytes: text::unbase64(data).ok_or("the image data was not base64")?, extension });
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
}
