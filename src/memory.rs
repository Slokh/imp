//! Tiered server memory. Rules always apply; a note about a person shows when they take part in
//! the conversation; a running joke (a bit) shows only when something just said cues it, at most
//! once a day, and less often the longer it has gone unused, so imp doesn't repeat it constantly.

/// What a note is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A boundary, preference or lasting fact that must always apply.
    Rule,
    /// Something about one member.
    Person,
    /// A running joke or piece of lore, brought up by its cues.
    Bit,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "rule" => Some(Self::Rule),
            "person" => Some(Self::Person),
            "bit" => Some(Self::Bit),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Person => "person",
            Self::Bit => "bit",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: String,
    pub kind: Kind,
    pub text: String,
    /// Whom a person note is about.
    pub person: Option<String>,
    /// The phrases that bring a bit up.
    pub cues: Vec<String>,
    pub created_at: i64,
    pub last_shown: Option<i64>,
}

/// A bit shows at most once in this long.
pub const COOLDOWN_MS: i64 = 24 * 3_600_000;
/// A bit's chance of showing falls from 1 to FLOOR over this many days unused.
const FADE_DAYS: f64 = 45.0;
const FLOOR: f64 = 0.3;
/// The most bits one prompt offers.
const BITS_SHOWN: usize = 2;
/// The latest rules a prompt shows.
pub const RULES_SHOWN: usize = 60;
/// A bit's cues: how many, and how long each.
pub const CUES: std::ops::RangeInclusive<usize> = 2..=5;
pub const CUE_CHARS: std::ops::RangeInclusive<usize> = 2..=60;

/// Who takes part in a turn and what was just said in it.
pub struct Moment<'a> {
    pub people: &'a [String],
    pub said: &'a str,
}

/// The notes one prompt shows.
#[derive(Debug, Default, PartialEq)]
pub struct Picked<'a> {
    pub rules: Vec<&'a Note>,
    pub people: Vec<&'a Note>,
    pub bits: Vec<&'a Note>,
}

/// How likely a cued bit is to show now: never within COOLDOWN_MS of when it last showed, then
/// 1.0 fading linearly to FLOOR at FADE_DAYS since it last showed (or was made), and FLOOR after.
pub fn chance(note: &Note, now: i64) -> f64 {
    if note.last_shown.is_some_and(|at| now - at < COOLDOWN_MS) {
        return 0.0;
    }
    let days = (now - note.last_shown.unwrap_or(note.created_at)).max(0) as f64 / 86_400_000.0;
    1.0 - (1.0 - FLOOR) * (days / FADE_DAYS).min(1.0)
}

/// Whether a phrase appears in the text as whole words, ignoring case. said must be lowercase.
pub fn cued(cue: &str, said: &str) -> bool {
    let cue = cue.trim().to_lowercase();
    if cue.is_empty() {
        return false;
    }
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    said.match_indices(&cue).any(|(at, found)| !word(said[..at].chars().next_back()) && !word(said[at + found.len()..].chars().next()))
}

/// Picks what a prompt shows: every rule (the latest RULES_SHOWN), the notes about people taking
/// part, and the cued bits that pass their cooldown and a roll against their chance. roll gives
/// numbers in [0, 1).
pub fn pick<'a>(notes: &'a [Note], moment: &Moment<'_>, now: i64, roll: &mut impl FnMut() -> f64) -> Picked<'a> {
    let mut picked = Picked::default();
    let said = moment.said.to_lowercase();
    for note in notes {
        match note.kind {
            Kind::Rule => picked.rules.push(note),
            Kind::Person => {
                if note.person.as_ref().is_some_and(|person| moment.people.contains(person)) {
                    picked.people.push(note);
                }
            }
            Kind::Bit => {
                if picked.bits.len() < BITS_SHOWN && note.cues.iter().any(|cue| cued(cue, &said)) {
                    let chance = chance(note, now);
                    if chance > 0.0 && roll() < chance {
                        picked.bits.push(note);
                    }
                }
            }
        }
    }
    let extra = picked.rules.len().saturating_sub(RULES_SHOWN);
    picked.rules.drain(..extra);
    picked
}

/// The user ids mentioned in a text as <@id> or <@!id>.
pub fn mentioned(text: &str) -> Vec<String> {
    text.split("<@")
        .skip(1)
        .filter_map(|rest| {
            let id: String = rest.trim_start_matches('!').chars().take_while(char::is_ascii_digit).collect();
            (!id.is_empty() && rest.trim_start_matches('!')[id.len()..].starts_with('>')).then_some(id)
        })
        .collect()
}

/// Checks a bit's cues: CUES of them, each CUE_CHARS long, and none only a mention or a person's
/// name (is_name), since a name alone would bring the bit up whenever they're mentioned.
pub fn check_cues(cues: &[String], is_name: impl Fn(&str) -> bool) -> Result<Vec<String>, String> {
    let cues: Vec<String> = cues.iter().map(|cue| cue.trim().to_owned()).filter(|cue| !cue.is_empty()).collect();
    if !CUES.contains(&cues.len()) {
        return Err(format!("a bit needs {} to {} cues: short phrases that would naturally bring it up", CUES.start(), CUES.end()));
    }
    for cue in &cues {
        if !CUE_CHARS.contains(&cue.chars().count()) {
            return Err(format!("each cue must be {} to {} characters: {cue}", CUE_CHARS.start(), CUE_CHARS.end()));
        }
        if cue.contains("<@") || is_name(cue) {
            return Err(format!("{cue} is just a person; give phrases about the joke itself"));
        }
    }
    Ok(cues)
}

/// A small seedable random source (SplitMix64), so selection can be tested.
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Seeded from the clock.
    pub fn from_clock() -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos());
        Self::new(nanos as u64 ^ (nanos >> 64) as u64)
    }

    /// A number in [0, 1).
    pub fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1_u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;

    fn note(id: &str, kind: Kind, person: Option<&str>, cues: &[&str], created_at: i64, last_shown: Option<i64>) -> Note {
        Note {
            id: id.into(),
            kind,
            text: format!("note {id}"),
            person: person.map(Into::into),
            cues: cues.iter().map(|cue| (*cue).to_owned()).collect(),
            created_at,
            last_shown,
        }
    }

    fn ids(notes: &[&Note]) -> Vec<String> {
        notes.iter().map(|note| note.id.clone()).collect()
    }

    #[test]
    fn rules_always_show_and_people_only_when_taking_part() {
        let notes =
            [note("1", Kind::Rule, None, &[], 0, None), note("2", Kind::Person, Some("7"), &[], 0, None), note("3", Kind::Person, Some("8"), &[], 0, None)];
        let people = ["7".to_owned()];
        let picked = pick(&notes, &Moment { people: &people, said: "hello" }, DAY, &mut || 0.0);
        assert_eq!((ids(&picked.rules), ids(&picked.people)), (vec!["1".to_owned()], vec!["2".to_owned()]));
        let picked = pick(&notes, &Moment { people: &[], said: "" }, DAY, &mut || 0.0);
        assert_eq!((picked.rules.len(), picked.people.len()), (1, 0));
    }

    #[test]
    fn bits_show_only_when_a_whole_cue_is_said() {
        let notes = [note("1", Kind::Bit, None, &["the couch", "ikea"], 0, None)];
        let shown = |said: &str| pick(&notes, &Moment { people: &[], said }, DAY, &mut || 0.0).bits.len();
        assert_eq!(shown("we finally got THE COUCH up the stairs"), 1);
        assert_eq!(shown("ikea!"), 1);
        assert_eq!(shown("the couches are in"), 0);
        assert_eq!(shown("ikeas"), 0);
        assert_eq!(shown("nothing here"), 0);
    }

    #[test]
    fn bits_wait_a_day_after_showing() {
        let now = 100 * DAY;
        let recent = note("1", Kind::Bit, None, &["ikea"], 0, Some(now - DAY + 1));
        let older = note("2", Kind::Bit, None, &["ikea"], 0, Some(now - DAY));
        assert_eq!(chance(&recent, now), 0.0);
        assert!(chance(&older, now) > 0.98);
        let notes = [recent, older];
        let picked = pick(&notes, &Moment { people: &[], said: "ikea" }, now, &mut || 0.0);
        assert_eq!(ids(&picked.bits), ["2"]);
    }

    #[test]
    fn bits_fade_the_longer_they_go_unused() {
        let fresh = note("1", Kind::Bit, None, &["ikea"], 0, None);
        assert_eq!(chance(&fresh, 0), 1.0);
        assert!((chance(&fresh, 45 * DAY / 2) - 0.65).abs() < 1e-9);
        assert!((chance(&fresh, 45 * DAY) - 0.3).abs() < 1e-9);
        assert!((chance(&fresh, 400 * DAY) - 0.3).abs() < 1e-9);
        // Shown 45 days ago fades the same as made 45 days ago.
        let shown = note("2", Kind::Bit, None, &["ikea"], 0, Some(10 * DAY));
        assert!((chance(&shown, 55 * DAY) - 0.3).abs() < 1e-9);
        // A roll at or over the chance hides it.
        let notes = [note("3", Kind::Bit, None, &["ikea"], 0, None)];
        let moment = Moment { people: &[], said: "ikea" };
        assert!(pick(&notes, &moment, 45 * DAY, &mut || 0.31).bits.is_empty());
        assert_eq!(pick(&notes, &moment, 45 * DAY, &mut || 0.29).bits.len(), 1);
    }

    #[test]
    fn seeded_rolls_repeat_and_spread() {
        let (mut a, mut b) = (Rng::new(7), Rng::new(7));
        let rolls: Vec<f64> = (0..1000).map(|_| a.next()).collect();
        assert!(rolls.iter().all(|roll| (0.0..1.0).contains(roll)));
        assert_eq!(rolls[..5], (0..5).map(|_| b.next()).collect::<Vec<_>>()[..]);
        let low = rolls.iter().filter(|roll| **roll < 0.3).count();
        assert!((200..400).contains(&low), "{low}");
    }

    #[test]
    fn at_most_two_bits_and_the_latest_rules() {
        let mut notes: Vec<Note> = (0..70).map(|id| note(&id.to_string(), Kind::Rule, None, &[], 0, None)).collect();
        notes.extend((70..74).map(|id| note(&id.to_string(), Kind::Bit, None, &["ikea"], 0, None)));
        let picked = pick(&notes, &Moment { people: &[], said: "ikea" }, 0, &mut || 0.0);
        assert_eq!((picked.rules.len(), picked.rules[0].id.as_str(), picked.bits.len()), (RULES_SHOWN, "10", 2));
    }

    #[test]
    fn mentions_and_cues_are_read() {
        assert_eq!(mentioned("hey <@123> and <@!456>, not <@abc> or <@789"), ["123", "456"]);
        let names = |text: &str| text.eq_ignore_ascii_case("sam");
        assert!(check_cues(&["the couch".into(), "ikea".into()], names).is_ok());
        assert!(check_cues(&["the couch".into()], names).is_err());
        assert!(check_cues(&["the couch".into(), "Sam".into()], names).is_err());
        assert!(check_cues(&["the couch".into(), "<@123>".into()], names).is_err());
    }
}
