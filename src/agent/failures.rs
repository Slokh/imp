//! Telling failures apart, and what people see of them.

use std::time::Duration;

const FAILED: &str = "Something went wrong on my side, so I could not finish that. Try again in a moment.";
const NO_CREDITS: &str = "I'm out of model credits, so I can't answer until they're topped up. Try again after that.";
const REFUSED: &str = "The model I run on refused that one, so I couldn't answer it. Rewording sometimes gets past it.";
pub(super) const REFUSAL: &str = "the model refused";
const RETRY_AFTER: Duration = Duration::from_secs(20);
const BUSY: &str = "Too many requests are going through me at once right now. Try again in a couple of minutes.";

/// How long to wait before retrying a transient failure: the provider's Retry-After when it
/// gives one (OpenRouter's in-flight limit asks for minutes), within reason, else RETRY_AFTER.
pub fn retry_after(error: &str) -> Duration {
    // The header comes last; "Retry-After" also appears earlier in OpenRouter's hint text.
    let seconds = error.rsplit("Retry-After").next().filter(|_| error.contains("Retry-After")).and_then(|rest| {
        let digits: String = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
        digits.parse::<u64>().ok()
    });
    seconds.map_or(RETRY_AFTER, |seconds| Duration::from_secs(seconds.clamp(5, 180)))
}

/// A failure that clears up on its own: credits held by requests still in flight, rate limits, overload.
pub(super) fn transient(error: &str) -> bool {
    [
        "in-flight requests",
        "HTTP 429",
        "HTTP 500",
        "HTTP 502",
        "HTTP 503",
        "HTTP 504",
        "HTTP 529",
        "overloaded",
        "returned 429",
        "returned 500",
        "returned 503",
        "high demand",
    ]
    .iter()
    .any(|sign| error.contains(sign))
}

/// The model declined the request (Claude's stop_reason=refusal), which a retry in the same session won't change.
pub(super) fn refused(error: &str) -> bool {
    error.contains("refusal") || error.contains(REFUSAL)
}

/// What people see when a turn fails: out of credits is said plainly, since retrying won't help.
pub(super) fn failed_reply(error: &str) -> &'static str {
    if refused(error) {
        REFUSED
    } else if error.contains("in-flight requests") {
        BUSY
    } else if error.contains("HTTP 402") || error.contains("billing_error") {
        NO_CREDITS
    } else {
        FAILED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_told_apart() {
        let refusal = "invalid task request: Claude Messages: provider refused the request (stop_reason=refusal); turn stopped";
        assert!(refused(refusal) && !transient(refusal));
        assert_eq!(failed_reply(refusal), REFUSED);
        let busy = "Messages HTTP 402: {\"message\":\"This request would exceed your available credits given your current in-flight requests.\"}";
        assert!(transient(busy));
        assert_eq!(failed_reply(busy), BUSY);
        assert_eq!(retry_after(r#"HTTP 402: {"headers":{"Retry-After":"120"}}"#), Duration::from_secs(120));
        assert_eq!(retry_after("HTTP 529: overloaded"), RETRY_AFTER);
        let openrouter = r#"Messages HTTP 402: {"metadata":{"remedy_hint":"Retry after your in-flight requests settle (see the Retry-After header). Adding credits at https://openrouter.ai/settings/credits raises your in-flight budget.","headers":{"Retry-After":"120"}}}"#;
        assert_eq!(retry_after(openrouter), Duration::from_secs(120));
        let broke = "Messages HTTP 402: {\"message\":\"This request's maximum cost exceeds your available credits.\"}";
        assert!(!transient(broke));
        assert_eq!(failed_reply(broke), NO_CREDITS);
        assert!(transient("Messages HTTP 529: overloaded"));
    }

    #[test]
    fn out_of_credits_is_said_plainly() {
        assert_eq!(failed_reply(r#"Messages HTTP 402: {"type":"error","error":{"type":"billing_error"}}"#), NO_CREDITS);
        assert_eq!(failed_reply("Messages HTTP 500: overloaded"), FAILED);
    }
}
