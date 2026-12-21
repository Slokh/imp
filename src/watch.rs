//! Watches: a schedule that checks a public URL on its interval without the model, and
//! runs a turn only when the condition holds (or the watch expires). Quiet checks cost no tokens.
//! A live watch instead keeps one message up to date: each check fills a template from the
//! JSON reply and edits the message when the text changed, with no model turn at all.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The shortest interval between a watch's checks, and how long one may run.
pub const MIN_EVERY_MINUTES: i64 = 5;
pub const DEFAULT_DAYS: i64 = 7;
pub const MAX_DAYS: i64 = 30;
const VALUE_CHARS: usize = 300;
/// A live watch's interval, and how long it may run (hours).
pub const LIVE_EVERY_MINUTES: std::ops::RangeInclusive<i64> = 1..=60;
pub const LIVE_DEFAULT_HOURS: i64 = 3;
pub const LIVE_MAX_HOURS: i64 = 12;
/// The longest live template; Discord takes 2,000 characters a message.
pub const TEMPLATE_CHARS: usize = 1_800;
const MESSAGE_CHARS: usize = 2_000;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub url: String,
    /// A dotted path into a JSON reply, such as bitcoin.usd or events.0.status.type.completed; the whole page when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub op: Op,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// For live: the message, with {{dotted.path}} placeholders filled from the JSON reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Above,
    Below,
    Equals,
    Contains,
    Changes,
    Live,
}

/// One check's result: whether the watch fires, the value it saw (shown to the model) and what to keep for the next check.
#[derive(Debug, PartialEq)]
pub struct Checked {
    pub fired: bool,
    pub seen: String,
    pub keep: String,
}

impl Watch {
    /// Checks the watch's settings when it is created.
    pub fn validate(&self) -> Result<(), String> {
        crate::web::page_url(&self.url).ok_or("watch.url must be a public http or https link")?;
        match self.op {
            Op::Changes => Ok(()),
            Op::Live => {
                let template = self.template.as_deref().unwrap_or_default();
                if template.chars().count() > TEMPLATE_CHARS {
                    return Err(format!("watch.template must be at most {TEMPLATE_CHARS} characters"));
                }
                if placeholders(template).is_empty() {
                    return Err("watch.template needs at least one {{path}} placeholder for live".into());
                }
                Ok(())
            }
            Op::Above | Op::Below => self.value.as_deref().and_then(number).map(drop).ok_or("watch.value must be a number for above and below".into()),
            Op::Equals | Op::Contains => {
                self.value.as_deref().filter(|value| !value.trim().is_empty()).map(drop).ok_or("watch.value is required for equals and contains".into())
            }
        }
    }

    /// Fetches the URL and evaluates the condition against it.
    pub async fn check(&self, last: Option<&str>) -> Result<Checked, String> {
        let fetched = crate::fetch::fetch(&self.url).await?;
        self.evaluate(&String::from_utf8_lossy(&fetched.bytes), last)
    }

    /// Fetches the URL and fills a live watch's template from it.
    pub async fn live(&self) -> Result<Rendered, String> {
        let fetched = crate::fetch::fetch(&self.url).await?;
        render(self.template.as_deref().unwrap_or_default(), &String::from_utf8_lossy(&fetched.bytes))
    }

    pub fn evaluate(&self, body: &str, last: Option<&str>) -> Result<Checked, String> {
        let seen = match self.path.as_deref() {
            Some(path) => {
                let reply: Value = serde_json::from_str(body).map_err(|_| "the reply is not JSON, so path can't be read".to_owned())?;
                lookup(&reply, path).ok_or(format!("nothing at {path} in the reply"))?
            }
            None => body.to_owned(),
        };
        let wanted = self.value.as_deref().unwrap_or_default();
        let (fired, keep) = match self.op {
            Op::Above | Op::Below => {
                let (now, target) = (number(&seen).ok_or(format!("{} is not a number", cut(&seen)))?, number(wanted).unwrap_or_default());
                (if self.op == Op::Above { now > target } else { now < target }, cut(&seen))
            }
            Op::Equals => (seen.trim().eq_ignore_ascii_case(wanted.trim()), cut(&seen)),
            Op::Contains => (seen.to_lowercase().contains(&wanted.trim().to_lowercase()), cut(&seen)),
            Op::Live => return Err("a live watch renders its template rather than checking a condition".into()),
            Op::Changes => {
                // A whole page is kept as a fingerprint; a value is kept as itself, so the turn can say what it was.
                let keep = if self.path.is_some() { cut(&seen) } else { format!("{:08x}", crate::agent::fingerprint(&seen)) };
                (last.is_some_and(|last| last != keep), keep)
            }
        };
        Ok(Checked { fired, seen: cut(&seen), keep })
    }
}

/// The value at a dotted path (bitcoin.usd, events.0.status) in a JSON reply, as text.
fn lookup(reply: &Value, path: &str) -> Option<String> {
    let found = path.split('.').filter(|part| !part.is_empty()).try_fold(reply, |value, part| match value {
        Value::Array(items) => part.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => value.get(part),
    })?;
    Some(match found {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    })
}

/// The {{path}} placeholders in a template, as (byte range, trimmed path).
fn placeholders(template: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = template[from..].find("{{").map(|at| from + at) {
        let Some(close) = template[open + 2..].find("}}").map(|at| open + 2 + at) else { break };
        let path = template[open + 2..close].trim();
        if !path.is_empty() && !path.contains(char::is_whitespace) {
            found.push((open..close + 2, path));
        }
        from = close + 2;
    }
    found
}

/// A live template filled in, and the paths the reply had nothing at (shown as ?).
#[derive(Debug, PartialEq)]
pub struct Rendered {
    pub text: String,
    pub missing: Vec<String>,
}

/// Fills a live template's {{path}} placeholders from a JSON reply, cut to fit a Discord message.
pub fn render(template: &str, body: &str) -> Result<Rendered, String> {
    let reply: Value = serde_json::from_str(body).map_err(|_| "the reply is not JSON, so the template can't be filled".to_owned())?;
    let (mut text, mut missing, mut last) = (String::new(), Vec::new(), 0);
    for (span, path) in placeholders(template) {
        text.push_str(&template[last..span.start]);
        match lookup(&reply, path) {
            Some(value) => text.push_str(&cut(&value)),
            None => {
                text.push('?');
                missing.push(path.to_owned());
            }
        }
        last = span.end;
    }
    text.push_str(&template[last..]);
    Ok(Rendered { text: text.chars().take(MESSAGE_CHARS).collect(), missing })
}

/// A live watch's interval and lifetime in ms, from every_minutes (required, 1 to 60) and
/// expires_in_hours (1 to 12; 3 when left out).
pub fn live_timing(every_minutes: Option<i64>, hours: Option<i64>) -> Result<(i64, i64), String> {
    let every = every_minutes.ok_or("every_minutes is required for a live watch")?;
    if !LIVE_EVERY_MINUTES.contains(&every) {
        return Err(format!("every_minutes must be {} to {} for a live watch", LIVE_EVERY_MINUTES.start(), LIVE_EVERY_MINUTES.end()));
    }
    let hours = hours.unwrap_or(LIVE_DEFAULT_HOURS);
    if !(1..=LIVE_MAX_HOURS).contains(&hours) {
        return Err(format!("a live watch runs 1 to {LIVE_MAX_HOURS} hours"));
    }
    Ok((every * 60_000, hours * 3_600_000))
}

fn number(text: &str) -> Option<f64> {
    text.trim().trim_matches('"').replace([',', '$', '%', ' '], "").parse().ok().filter(|value: &f64| value.is_finite())
}

fn cut(text: &str) -> String {
    text.chars().take(VALUE_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(path: Option<&str>, op: Op, value: Option<&str>) -> Watch {
        Watch { url: "https://example.com/x".into(), path: path.map(str::to_owned), op, value: value.map(str::to_owned), template: None }
    }

    #[test]
    fn live_templates_fill_from_json_paths() {
        let reply = r#"{"game":{"home":{"name":"Hawks","score":3},"clock":"4:12"},"plays":["goal"]}"#;
        let rendered = render("{{game.home.name}} {{ game.home.score }} ({{game.clock}}) last: {{plays.0}} {{game.away}} {{ }}", reply).unwrap();
        assert_eq!(rendered.text, "Hawks 3 (4:12) last: goal ? {{ }}");
        assert_eq!(rendered.missing, ["game.away"]);
        assert!(render("{{a}}", "<html>").is_err());
        assert_eq!(render("{{a}}", &format!(r#"{{"a":"{}"}}"#, "x".repeat(5000))).unwrap().text.chars().count(), VALUE_CHARS);
        let live = |template: &str| Watch { template: Some(template.into()), ..watch(None, Op::Live, None) };
        assert!(live("Score: {{game.home.score}}").validate().is_ok());
        assert!(live("no placeholders").validate().is_err());
        assert!(live(&format!("{{{{a}}}}{}", "x".repeat(TEMPLATE_CHARS))).validate().is_err());
        assert!(watch(None, Op::Live, None).evaluate(reply, None).is_err());
    }

    #[test]
    fn live_watches_tick_fast_and_end_within_hours() {
        assert_eq!(live_timing(Some(1), None), Ok((60_000, 3 * 3_600_000)));
        assert_eq!(live_timing(Some(60), Some(12)), Ok((3_600_000, 12 * 3_600_000)));
        assert!(live_timing(None, None).is_err());
        assert!(live_timing(Some(0), None).is_err());
        assert!(live_timing(Some(61), None).is_err());
        assert!(live_timing(Some(5), Some(13)).is_err());
        assert!(live_timing(Some(5), Some(0)).is_err());
    }

    #[test]
    fn conditions_read_a_json_path_or_the_whole_page() {
        let price = r#"{"bitcoin":{"usd":"101,250.5"},"events":[{"status":{"completed":true}}]}"#;
        assert!(watch(Some("bitcoin.usd"), Op::Above, Some("100000")).evaluate(price, None).unwrap().fired);
        assert!(!watch(Some("bitcoin.usd"), Op::Below, Some("100000")).evaluate(price, None).unwrap().fired);
        assert!(watch(Some("events.0.status.completed"), Op::Equals, Some("TRUE")).evaluate(price, None).unwrap().fired);
        assert!(watch(Some("events.1.status"), Op::Equals, Some("x")).evaluate(price, None).is_err());
        assert!(watch(None, Op::Contains, Some("Completed")).evaluate(price, None).unwrap().fired);
        assert!(watch(Some("x"), Op::Changes, None).evaluate("<html>", None).is_err());
    }

    #[test]
    fn changes_fires_only_against_an_earlier_check() {
        let page = watch(None, Op::Changes, None);
        let first = page.evaluate("v1", None).unwrap();
        assert!(!first.fired);
        assert!(!page.evaluate("v1", Some(&first.keep)).unwrap().fired);
        assert!(page.evaluate("v2", Some(&first.keep)).unwrap().fired);
    }

    #[test]
    fn settings_are_checked_when_created() {
        assert!(watch(None, Op::Above, Some("abc")).validate().is_err());
        assert!(watch(None, Op::Contains, None).validate().is_err());
        assert!(Watch { url: "http://127.0.0.1/".into(), ..watch(None, Op::Changes, None) }.validate().is_err());
        assert!(watch(None, Op::Changes, None).validate().is_ok());
    }
}
