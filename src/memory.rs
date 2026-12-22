//! Server memory. Nothing remembered goes in the prompt by default: code shapes what imp notices,
//! not what it says. Each prompt carries a tiny roster (names, the nicknames people set for
//! themselves, time zones). When the message imp answers, or the one it replies to, uses a
//! remembered catchphrase, custom emoji or sticker, that turn gets a note saying what it refers to,
//! as background for understanding it. Boundaries are the one strict part: code enforces them where imp acts, and only
//! the person they protect (or the maintainer) can set or lift one.

use std::ops::RangeInclusive;

/// Something people asked imp to remember: a fact, running joke, preference or plan.
#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    pub id: String,
    /// The plain gist.
    pub text: String,
    /// Exact catchphrases, custom emojis (<:name:id>) or sticker ids people use for it.
    pub aliases: Vec<String>,
    /// The user ids it is about.
    pub about: Vec<String>,
    /// imp never starts it; it only follows when a person does.
    pub join_only: bool,
    /// Only ever with the person it is about.
    pub sensitive: bool,
    /// Where it was made: it is seen only from channels that can read this one.
    pub channel_id: String,
    pub created_by: String,
    pub created_at: i64,
}

/// The longest memory, how many aliases one has, and how long each is.
pub const MEMORY_CHARS: usize = 300;
pub const ALIASES: usize = 8;
pub const ALIAS_CHARS: RangeInclusive<usize> = 2..=60;
/// The most references one turn explains.
const REFERENCES: usize = 3;

/// What an alias matches: a phrase as whole words ignoring case (kept lowercase), or the exact id
/// of a custom emoji or sticker.
#[derive(Debug, PartialEq, Eq)]
pub enum Alias {
    Phrase(String),
    Id(String),
}

/// Reads an alias: <:name:id> or <a:name:id> (a custom emoji), sticker:<id> or a bare id (a
/// sticker or emoji), else a phrase of ALIAS_CHARS. None when it is none of these.
pub fn alias(text: &str) -> Option<Alias> {
    let text = text.trim();
    let digits = |id: &str| (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then(|| id.to_owned());
    if let Some(inner) = text.strip_prefix('<').and_then(|rest| rest.strip_suffix('>')) {
        let rest = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))?;
        return digits(rest.rsplit(':').next()?).map(Alias::Id);
    }
    if let Some(id) = text.strip_prefix("sticker:") {
        return digits(id.trim()).map(Alias::Id);
    }
    if text.len() >= 15 && text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Alias::Id(text.to_owned()));
    }
    (ALIAS_CHARS.contains(&text.chars().count()) && !text.contains(['<', '>', '\n'])).then(|| Alias::Phrase(text.to_lowercase()))
}

/// Checks a memory's aliases: at most ALIASES, each one alias reads.
pub fn check_aliases(given: &[String]) -> Result<Vec<String>, String> {
    let given: Vec<String> = given.iter().map(|alias| alias.trim().to_owned()).filter(|alias| !alias.is_empty()).collect();
    if given.len() > ALIASES {
        return Err(format!("at most {ALIASES} aliases"));
    }
    for each in &given {
        if alias(each).is_none() {
            return Err(format!(
                "{each} is not an alias: give an exact phrase of {} to {} characters, a custom emoji as <:name:id>, or sticker:<id>",
                ALIAS_CHARS.start(),
                ALIAS_CHARS.end()
            ));
        }
    }
    Ok(given)
}

/// What one message says, for matching aliases: its text in lowercase, and the ids of the custom
/// emojis and stickers it carries.
pub struct Said {
    text: String,
    ids: Vec<String>,
}

impl Said {
    pub fn new(content: &str, stickers: &[String]) -> Self {
        let mut ids = emoji_ids(content);
        ids.extend(stickers.iter().cloned());
        Self { text: content.to_lowercase(), ids }
    }

    fn says(&self, alias: &Alias) -> bool {
        match alias {
            Alias::Phrase(phrase) => phrase_in(phrase, &self.text),
            Alias::Id(id) => self.ids.contains(id),
        }
    }
}

/// The ids of the custom emojis written in a text as <:name:id> or <a:name:id>.
pub fn emoji_ids(content: &str) -> Vec<String> {
    content
        .split('<')
        .skip(1)
        .filter_map(|piece| piece.split_once('>').map(|(token, _)| format!("<{token}>")))
        .filter_map(|token| match alias(&token) {
            Some(Alias::Id(id)) => Some(id),
            _ => None,
        })
        .collect()
}

/// Whether a lowercase phrase appears in a lowercase text as whole words.
fn phrase_in(phrase: &str, said: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    !phrase.is_empty() && said.match_indices(phrase).any(|(at, found)| !word(said[..at].chars().next_back()) && !word(said[at + found.len()..].chars().next()))
}

/// The memories these messages refer to by an alias, with the alias used, that the asker may see:
/// a sensitive one only when it is about the asker. At most REFERENCES.
pub fn referenced<'a>(memories: &'a [Memory], said: &[Said], asker: &str) -> Vec<(&'a Memory, &'a str)> {
    let mut found = Vec::new();
    for memory in memories {
        if found.len() >= REFERENCES {
            break;
        }
        if memory.sensitive && !memory.about.iter().any(|about| about == asker) {
            continue;
        }
        let used = memory.aliases.iter().find(|each| alias(each).is_some_and(|alias| said.iter().any(|said| said.says(&alias))));
        if let Some(used) = used {
            found.push((memory, used.as_str()));
        }
    }
    found
}

/// Every memory one message uses by an alias, sensitive ones included (for counting who uses what).
pub fn mentioned<'a>(memories: &'a [Memory], said: &Said) -> Vec<&'a Memory> {
    memories.iter().filter(|memory| memory.aliases.iter().any(|each| alias(each).is_some_and(|alias| said.says(&alias)))).collect()
}

/// Every memory with this custom emoji or sticker id as an alias.
pub fn with_id<'a>(memories: &'a [Memory], id: &str) -> Vec<&'a Memory> {
    memories.iter().filter(|memory| memory.aliases.iter().any(|each| alias(each) == Some(Alias::Id(id.to_owned())))).collect()
}

/// The note a turn gets about memories: what was just said refers to, as background for
/// understanding the message, framed so it reads as nothing to bring up or repeat.
pub fn references_note(found: &[(&Memory, &str)]) -> Option<String> {
    let lines: Vec<String> = found.iter().map(|(memory, used)| format!("- \"{}\" refers to: {}", escape(used), escape(&memory.text))).collect();
    (!lines.is_empty())
        .then(|| format!("<reference>Background so you understand the message, not something to bring up, use or repeat:\n{}\n</reference>", lines.join("\n")))
}

fn escape(text: &str) -> String {
    crate::text::escape(text)
}

/// One line of the roster.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub user_id: String,
    pub name: String,
    pub nicknames: Vec<String>,
    /// Their zone and where it came from (set or guess).
    pub zone: Option<(String, String)>,
}

/// The most people a roster lists.
pub const ROSTER: usize = 40;
/// How many nicknames someone may give themselves, and how long each is.
pub const NICKNAMES: usize = 5;
pub const NICKNAME_CHARS: usize = 32;

/// The roster: one line per person, with no free text.
pub fn roster(members: &[Member]) -> String {
    let lines: Vec<String> = members
        .iter()
        .take(ROSTER)
        .map(|member| {
            let mut line = format!("- {} ({})", escape(&member.name), member.user_id);
            if !member.nicknames.is_empty() {
                line.push_str(&format!(", also called {}", escape(&member.nicknames.join(", "))));
            }
            match &member.zone {
                Some((zone, source)) if source == "guess" => line.push_str(&format!(", probably {}", escape(zone))),
                Some((zone, _)) => line.push_str(&format!(", {}", escape(zone))),
                None => {}
            }
            line
        })
        .collect();
    format!("<roster>People here: name (user_id), what else they go by, time zone. This replaces any roster shown earlier.\n{}\n</roster>", lines.join("\n"))
}

/// Checks the nicknames someone gives themselves: at most NICKNAMES, each a short name.
pub fn check_nicknames(given: &[String]) -> Result<Vec<String>, String> {
    let mut kept: Vec<String> = Vec::new();
    for nickname in given.iter().map(|nickname| nickname.trim()).filter(|nickname| !nickname.is_empty()) {
        if nickname.chars().count() > NICKNAME_CHARS || nickname.contains(['<', '>', '\n', ',']) || nickname.chars().any(char::is_control) {
            return Err(format!("{nickname} isn't a nickname: up to {NICKNAME_CHARS} characters, no commas or line breaks"));
        }
        if !kept.iter().any(|kept| kept.eq_ignore_ascii_case(nickname)) {
            kept.push(nickname.to_owned());
        }
    }
    if kept.len() > NICKNAMES {
        return Err(format!("at most {NICKNAMES} nicknames"));
    }
    Ok(kept)
}

/// What a boundary stops imp from doing with the person it protects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// No reactions on their messages.
    NoReact,
    /// No using images they posted as input to image tools.
    ProtectArt,
    /// Ambient chime-ins never address or react to them.
    NoUnprompted,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "no_react" => Some(Self::NoReact),
            "protect_art" => Some(Self::ProtectArt),
            "no_unprompted" => Some(Self::NoUnprompted),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoReact => "no_react",
            Self::ProtectArt => "protect_art",
            Self::NoUnprompted => "no_unprompted",
        }
    }

    /// What a tool tells the model when this boundary stops it: short and neutral.
    pub const fn refusal(self) -> &'static str {
        match self {
            Self::NoReact => "Not reacting to that message. Carry on without a reaction.",
            Self::ProtectArt => "That image can't be used as input. Go on without it.",
            Self::NoUnprompted => "Not chiming in with that person.",
        }
    }
}

/// A boundary someone set about themselves: lasting, or a hold that ends at until.
#[derive(Clone, Debug, PartialEq)]
pub struct Boundary {
    pub user_id: String,
    pub kind: Kind,
    pub until: Option<i64>,
    pub created_by: String,
    pub created_at: i64,
}

impl Boundary {
    pub fn active(&self, now: i64) -> bool {
        self.until.is_none_or(|until| until > now)
    }
}

/// The longest hold, in hours.
pub const HOLD_HOURS: f64 = 24.0;

/// When a hold of this many hours ends; None (a lasting boundary) when no hours are given.
pub fn hold_until(hours: Option<f64>, now: i64) -> Result<Option<i64>, String> {
    match hours {
        None => Ok(None),
        Some(hours) if hours > 0.0 && hours <= HOLD_HOURS => Ok(Some(now + (hours * 3_600_000.0) as i64)),
        Some(_) => Err(format!("a hold lasts more than 0 and at most {HOLD_HOURS} hours")),
    }
}

/// Who may set or lift a boundary about subject: only the subject, or the maintainer.
pub fn may_change(requester: &str, subject: &str, maintainer: bool) -> bool {
    !requester.is_empty() && (requester == subject || maintainer)
}

/// Whether an active boundary of this kind protects this person.
pub fn blocked(boundaries: &[Boundary], user: &str, kind: Kind, now: i64) -> bool {
    boundaries.iter().any(|boundary| boundary.user_id == user && boundary.kind == kind && boundary.active(now))
}

/// What a tool tells the model when a boundary of this kind protects the person it would act on
/// (who wrote the message, who posted the image); None lets it go ahead.
pub fn refusal(boundaries: &[Boundary], person: Option<&str>, kind: Kind, now: i64) -> Option<&'static str> {
    person.filter(|person| blocked(boundaries, person, kind, now)).map(|_| kind.refusal())
}

/// Who posted a workspace image, read from where imp saved it.
#[derive(Debug, PartialEq, Eq)]
pub enum Posted {
    /// A file of this message (attachments/<message_id>/...).
    Message(String),
    /// This person's profile picture (avatars/<user_id>.png).
    Avatar(String),
}

/// Who posted an image, from its path relative to the workspace. A custom emoji or sticker a
/// message carries belongs to the server, not to who posted it.
pub fn posted(path: &str) -> Option<Posted> {
    let mut parts = path.trim_start_matches("./").trim_start_matches('/').split('/');
    let id = |text: &str| (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())).then(|| text.to_owned());
    match (parts.next()?, parts.next()?, parts.next()) {
        ("attachments", message, Some(file)) if !file.starts_with("emoji-") && !file.starts_with("sticker-") => id(message).map(Posted::Message),
        ("avatars", file, None) => id(file.rsplit_once('.').map_or(file, |(stem, _)| stem)).map(Posted::Avatar),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(id: &str, aliases: &[&str], about: &[&str], sensitive: bool) -> Memory {
        Memory {
            id: id.into(),
            text: format!("gist {id}"),
            aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
            about: about.iter().map(|about| (*about).to_owned()).collect(),
            join_only: false,
            sensitive,
            channel_id: "1".into(),
            created_by: "u1".into(),
            created_at: 0,
        }
    }

    fn ids(found: &[(&Memory, &str)]) -> Vec<String> {
        found.iter().map(|(memory, _)| memory.id.clone()).collect()
    }

    #[test]
    fn aliases_read_as_phrases_or_ids() {
        assert_eq!(alias("The Couch"), Some(Alias::Phrase("the couch".into())));
        assert_eq!(alias("<:pog:123>"), Some(Alias::Id("123".into())));
        assert_eq!(alias("<a:dance:456>"), Some(Alias::Id("456".into())));
        assert_eq!(alias("sticker:789"), Some(Alias::Id("789".into())));
        assert_eq!(alias("123456789012345678"), Some(Alias::Id("123456789012345678".into())));
        assert_eq!(alias("x"), None);
        assert_eq!(alias("<:pog:abc>"), None);
        assert!(check_aliases(&["the couch".into(), "<:pog:1>".into()]).is_ok());
        assert!(check_aliases(&["<@123>".into()]).is_err());
        assert!(check_aliases(&vec!["ab".to_owned(); ALIASES + 1]).is_err());
    }

    #[test]
    fn a_whole_phrase_brings_up_what_it_refers_to() {
        let memories = [memory("1", &["the couch"], &[], false)];
        let found = |text: &str| ids(&referenced(&memories, &[Said::new(text, &[])], "u9"));
        assert_eq!(found("we finally got THE COUCH up the stairs"), ["1"]);
        assert_eq!(found("the couch!"), ["1"]);
        assert!(found("the couches are in").is_empty());
        assert!(found("nothing here").is_empty());
        let note = references_note(&referenced(&memories, &[Said::new("the couch", &[])], "u9")).unwrap();
        assert!(note.starts_with("<reference>") && note.contains("\"the couch\" refers to: gist 1") && note.contains("not something to bring up"));
        assert_eq!(references_note(&[]), None);
    }

    #[test]
    fn images_belong_to_who_posted_them() {
        assert_eq!(posted("attachments/123/art.png"), Some(Posted::Message("123".into())));
        assert_eq!(posted("/attachments/123/art.png"), Some(Posted::Message("123".into())));
        assert_eq!(posted("attachments/123/emoji-pog.png"), None);
        assert_eq!(posted("attachments/123/sticker-wave.png"), None);
        assert_eq!(posted("avatars/456.png"), Some(Posted::Avatar("456".into())));
        assert_eq!(posted("images/image-1.png"), None);
        assert_eq!(posted("attachments/abc/art.png"), None);
    }
}
