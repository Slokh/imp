//! Watches: a schedule that checks a public URL on its interval without the model, and
//! runs a turn only when the condition holds (or the watch expires). Quiet checks cost no tokens.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The shortest interval between a watch's checks, and how long one may run.
pub const MIN_EVERY_MINUTES: i64 = 5;
pub const DEFAULT_DAYS: i64 = 7;
pub const MAX_DAYS: i64 = 30;
const VALUE_CHARS: usize = 300;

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
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Above,
    Below,
    Equals,
    Contains,
    Changes,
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

    pub fn evaluate(&self, body: &str, last: Option<&str>) -> Result<Checked, String> {
        let seen = match self.path.as_deref() {
            Some(path) => {
                let reply: Value = serde_json::from_str(body).map_err(|_| "the reply is not JSON, so path can't be read".to_owned())?;
                let found = path.split('.').filter(|part| !part.is_empty()).try_fold(&reply, |value, part| match value {
                    Value::Array(items) => part.parse::<usize>().ok().and_then(|index| items.get(index)),
                    _ => value.get(part),
                });
                match found {
                    Some(Value::String(text)) => text.clone(),
                    Some(value) => value.to_string(),
                    None => return Err(format!("nothing at {path} in the reply")),
                }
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
            Op::Changes => {
                // A whole page is kept as a fingerprint; a value is kept as itself, so the turn can say what it was.
                let keep = if self.path.is_some() { cut(&seen) } else { format!("{:08x}", crate::agent::fingerprint(&seen)) };
                (last.is_some_and(|last| last != keep), keep)
            }
        };
        Ok(Checked { fired, seen: cut(&seen), keep })
    }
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
        Watch { url: "https://example.com/x".into(), path: path.map(str::to_owned), op, value: value.map(str::to_owned) }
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
