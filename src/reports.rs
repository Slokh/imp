//! Tells the maintainer's Claude about a report the moment it is saved, by starting a Claude Code
//! scheduled task through its API trigger. Off without IMP_REPORTS_HOOK, and it makes no model call here.

use std::time::Duration;

use nanocode_http::Client;
use serde_json::{Value, json};

use crate::app::App;

const TIMEOUT: Duration = Duration::from_secs(10);
/// The API takes 65,536 characters.
const TEXT_CHARS: usize = 60_000;

/// Where to send reports: the trigger's URL and its token.
#[derive(Clone)]
pub struct Hook {
    url: String,
    token: String,
}

impl Hook {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.split_whitespace().collect::<Vec<_>>()[..] {
            [url, token] if url.starts_with("http") => Ok(Self { url: url.to_owned(), token: token.to_owned() }),
            _ => Err("IMP_REPORTS_HOOK must be the trigger's URL, a space and its token".into()),
        }
    }

    async fn send(&self, text: &str) -> Result<(), String> {
        let client = Client::builder().build().map_err(|error| error.to_string())?;
        let request = client
            .post(self.url.as_str())
            .header("authorization", format!("Bearer {}", self.token))
            .header("anthropic-version", "2026-10-21")
            .json(&json!({ "text": text }))
            .send();
        let response = nanocode_executor::timeout(TIMEOUT, request).await.map_err(|_| "it timed out")?.map_err(|error| error.to_string())?;
        let status = response.status();
        if status.is_success() { Ok(()) } else { Err(format!("HTTP {status}")) }
    }
}

/// Sends a saved report with what it takes to understand it. Each try could start a second
/// session, so it tries once; when that fails the maintainer hears it from imp instead.
pub async fn announce(app: &App, id: &str, follow_up: bool, report: &str, evidence: &[(&str, Value)]) {
    let Some(hook) = &app.config.reports_hook else { return };
    let Err(error) = hook.send(&message(id, follow_up, report, evidence)).await else { return };
    crate::log(json!({ "event": "feedback.unsent", "id": id, "error": error }));
    let payload = json!({ "allowed_mentions": { "parse": [] }, "content": format!("Report {id} is saved, but I couldn't pass it to Claude: {error}.") });
    if let Err(error) = app.rest.send_private(app.config.maintainer, &payload).await {
        crate::log(json!({ "event": "feedback.untold", "id": id, "error": error.to_string() }));
    }
}

fn message(id: &str, follow_up: bool, report: &str, evidence: &[(&str, Value)]) -> String {
    let kind = if follow_up { "Follow-up to report" } else { "Report" };
    let mut text = format!("{kind} {id}\n\n{report}\n");
    for (title, found) in evidence {
        text.push_str(&format!("\n{title}:\n{found}\n"));
    }
    text.chars().take(TEXT_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hook_is_a_url_and_a_token() {
        let hook = Hook::parse("https://example.com/fire secret").unwrap();
        assert_eq!((hook.url.as_str(), hook.token.as_str()), ("https://example.com/fire", "secret"));
        for bad in ["https://example.com/fire", "secret", "secret https://example.com/fire", "https://example.com/fire a b"] {
            assert!(Hook::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_report_comes_first_and_long_evidence_is_cut() {
        let text = message("7", true, "search is slow", &[("What imp did", json!("é".repeat(TEXT_CHARS)))]);
        assert!(text.starts_with("Follow-up to report 7\n\nsearch is slow\n\nWhat imp did:\n"));
        assert_eq!(text.chars().count(), TEXT_CHARS);
    }
}
