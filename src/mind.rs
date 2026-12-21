//! What comes to mind: the one hidden recall mechanism, for direct replies and for the noticer's
//! proposals. A memory's chance is its cue (how the moment touches it) times how alive it is in
//! the group (people using it lately) times how fresh it is for imp (low right after imp used it,
//! recovering over days, slower when imp keeps going back to it), rolled with seeded noise so a
//! replay of the same message comes out the same. Usually nothing comes to mind, and that's fine.
//!
//! Gates: a sensitive memory never comes to mind; a join_only one only when people reference it;
//! and a memory is imp's to bring up only once people (not imp) have used it on a few days, so the
//! group owns its bits. Referenced memories always come along, as background (memory.rs).

use std::collections::HashMap;

use crate::memory::{Memory, Rng};

pub const DAY_MS: i64 = 24 * 3_600_000;
/// How fast people's use of a memory fades, in days.
const FADE_DAYS: f64 = 5.0;
/// How alive a memory nobody used lately still is.
const FLOOR: f64 = 0.25;
/// How long a memory takes to feel fresh again after imp used it once, in days.
const RECOVERY_DAYS: f64 = 1.5;
/// imp's uses in this long slow its recovery.
const RETURNS_MS: i64 = 14 * DAY_MS;
/// Used this recently, a memory never comes to mind (people can still reference it).
pub const LATELY_MS: i64 = 12 * 3_600_000;
/// People must have used a memory on this many days before imp may bring it up.
pub const HUMAN_DAYS: usize = 2;
/// The most memories that come to mind at once.
pub const AT_MOST: usize = 3;
/// What a laugh at imp's callback counts for, against a person using the bit themselves.
pub const LAUGH: f64 = 0.3;
/// How far back the archive is searched for people's uses of a new memory's aliases.
pub const BACKFILL_MS: i64 = 90 * DAY_MS;

/// How the moment touches a memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cue {
    None,
    /// The moment loosely echoes it.
    Weak,
    /// The moment plainly echoes it.
    Strong,
    /// A person is using it right now.
    Referenced,
}

/// Where recall happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// imp answers someone.
    Reply,
    /// imp's own initiative; open when the room is open to it.
    Ambient { open: bool },
}

/// What people and imp did with a memory lately.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    /// When people used it, with how much each counts (a laugh counts less).
    pub heard: Vec<(i64, f64)>,
    /// The days people (not imp) said it.
    pub days: usize,
    /// When imp used it.
    pub used: Vec<i64>,
}

/// How alive a memory is in the group, in [FLOOR, 1).
pub fn activation(heard: &[(i64, f64)], now: i64) -> f64 {
    let fade = FADE_DAYS * DAY_MS as f64;
    let sum: f64 = heard.iter().filter(|(at, _)| *at <= now).map(|(at, weight)| weight * (-((now - at) as f64) / fade).exp()).sum();
    FLOOR + (1.0 - FLOOR) * (1.0 - (-sum).exp())
}

/// How fresh a memory is for imp, in [0, 1]: 1 when imp never used it, near 0 right after.
pub fn freshness(used: &[i64], now: i64) -> f64 {
    let Some(last) = used.iter().filter(|at| **at <= now).max() else { return 1.0 };
    let returns = used.iter().filter(|at| **at <= now && now - **at < RETURNS_MS).count().max(1) as f64;
    1.0 - (-((now - last) as f64) / (RECOVERY_DAYS * DAY_MS as f64 * returns)).exp()
}

/// Whether imp used a memory so recently it shouldn't come to mind.
pub fn used_lately(used: &[i64], now: i64) -> bool {
    used.iter().any(|at| *at <= now && now - at < LATELY_MS)
}

/// Whether people made a memory theirs, so imp may bring it up.
pub const fn owned(days: usize) -> bool {
    days >= HUMAN_DAYS
}

fn cue_weight(cue: Cue, moment: Moment) -> f64 {
    match (cue, moment) {
        (Cue::Referenced, _) => 1.0,
        (Cue::Strong, _) => 0.6,
        (Cue::Weak, _) => 0.25,
        (Cue::None, Moment::Ambient { open: true }) => 0.03,
        (Cue::None, _) => 0.0,
    }
}

/// The chance a memory comes to mind now.
pub fn weight(memory: &Memory, cue: Cue, activity: &Activity, moment: Moment, now: i64) -> f64 {
    if memory.sensitive {
        return 0.0;
    }
    if cue == Cue::Referenced {
        return 1.0;
    }
    if memory.join_only || !owned(activity.days) || used_lately(&activity.used, now) {
        return 0.0;
    }
    cue_weight(cue, moment) * activation(&activity.heard, now) * freshness(&activity.used, now)
}

/// The memories that come to mind, most likely first, at most AT_MOST; referenced ones aren't
/// sampled (they come along as background). Empty is normal.
pub fn sample<'a>(
    memories: &'a [Memory],
    cues: &HashMap<String, Cue>,
    activity: &HashMap<String, Activity>,
    moment: Moment,
    now: i64,
    seed: u64,
) -> Vec<&'a Memory> {
    let mut rng = Rng::new(seed);
    let none = Activity::default();
    let mut found: Vec<(&Memory, f64)> = Vec::new();
    for memory in memories {
        let cue = cues.get(&memory.id).copied().unwrap_or(Cue::None);
        let chance = weight(memory, cue, activity.get(&memory.id).unwrap_or(&none), moment, now);
        // Every memory rolls, so one memory's chance doesn't shift another's roll.
        let roll = rng.next();
        if cue != Cue::Referenced && chance > 0.0 && roll < chance {
            found.push((memory, chance));
        }
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    found.into_iter().take(AT_MOST).map(|(memory, _)| memory).collect()
}

/// A seed from a message id, so the same message rolls the same way.
pub fn seed(message: &str) -> u64 {
    message.parse().unwrap_or_else(|_| u64::from(crate::agent::fingerprint(message)))
}

/// A Postgres regex that finds an alias in a message, as memory::Said matches it (case is
/// ignored by the query): a phrase as whole words, or a custom emoji by its id.
pub fn pattern(alias: &str) -> Option<String> {
    match crate::memory::alias(alias)? {
        crate::memory::Alias::Phrase(phrase) => {
            let escaped: String = phrase.chars().flat_map(|c| if r"\.^$*+?()[]{}|-".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
            Some(format!("(^|[^[:alnum:]]){escaped}([^[:alnum:]]|$)"))
        }
        crate::memory::Alias::Id(id) => Some(format!("<a?:[^:>]*:{id}>")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;
    const NOW: i64 = 1_000 * DAY_MS;

    fn memory(id: &str) -> Memory {
        Memory {
            id: id.into(),
            text: format!("gist {id}"),
            aliases: Vec::new(),
            about: Vec::new(),
            join_only: false,
            sensitive: false,
            channel_id: "1".into(),
            created_by: "u1".into(),
            created_at: 0,
        }
    }

    /// People used it on a few days, lately.
    fn alive() -> Activity {
        Activity { heard: vec![(NOW - DAY_MS, 1.0), (NOW - 2 * DAY_MS, 1.0), (NOW - HOUR, 1.0)], days: 3, used: Vec::new() }
    }

    #[test]
    fn a_stronger_cue_and_a_livelier_memory_weigh_more() {
        let m = memory("1");
        let strong = weight(&m, Cue::Strong, &alive(), Moment::Reply, NOW);
        let weak = weight(&m, Cue::Weak, &alive(), Moment::Reply, NOW);
        assert!(strong > weak && weak > 0.0);
        assert_eq!(weight(&m, Cue::Referenced, &Activity::default(), Moment::Reply, NOW), 1.0);
        let quiet = Activity { heard: vec![(NOW - 60 * DAY_MS, 1.0), (NOW - 61 * DAY_MS, 1.0)], days: 2, used: Vec::new() };
        assert!(weight(&m, Cue::Strong, &quiet, Moment::Reply, NOW) < strong);
        assert!(activation(&[], NOW) >= FLOOR && activation(&alive().heard, NOW) < 1.0);
        // Uncued, it comes to mind only in an open moment of imp's own, and rarely.
        assert_eq!(weight(&m, Cue::None, &alive(), Moment::Reply, NOW), 0.0);
        assert_eq!(weight(&m, Cue::None, &alive(), Moment::Ambient { open: false }, NOW), 0.0);
        let open = weight(&m, Cue::None, &alive(), Moment::Ambient { open: true }, NOW);
        assert!(open > 0.0 && open < weak);
    }

    #[test]
    fn freshness_drops_after_use_and_recovers_over_days_slower_with_repeats() {
        assert_eq!(freshness(&[], NOW), 1.0);
        let once = [NOW - HOUR];
        assert!(freshness(&once, NOW) < 0.05);
        let day = freshness(&[NOW - DAY_MS], NOW);
        let days = freshness(&[NOW - 4 * DAY_MS], NOW);
        assert!(day < days && days > 0.8 && day < 0.6);
        // Going back to it again and again slows the recovery.
        let often = [NOW - 4 * DAY_MS, NOW - 6 * DAY_MS, NOW - 8 * DAY_MS];
        assert!(freshness(&often, NOW) < days);
        // Right after imp used it, it doesn't come to mind at all.
        let used = Activity { used: vec![NOW - HOUR], ..alive() };
        assert!(used_lately(&used.used, NOW));
        assert_eq!(weight(&memory("1"), Cue::Strong, &used, Moment::Reply, NOW), 0.0);
        assert!(weight(&memory("1"), Cue::Strong, &Activity { used: vec![NOW - 13 * HOUR], ..alive() }, Moment::Reply, NOW) > 0.0);
        // A laugh adds life, but never freshness.
        let laughed = Activity { heard: [used.heard.clone(), vec![(NOW, LAUGH)]].concat(), ..used.clone() };
        assert!(activation(&laughed.heard, NOW) > activation(&used.heard, NOW));
        assert_eq!(freshness(&laughed.used, NOW), freshness(&used.used, NOW));
    }

    #[test]
    fn join_only_sensitive_and_unowned_memories_only_come_along_when_referenced() {
        let join_only = Memory { join_only: true, ..memory("1") };
        let sensitive = Memory { sensitive: true, ..memory("2") };
        assert_eq!(weight(&join_only, Cue::Strong, &alive(), Moment::Reply, NOW), 0.0);
        assert_eq!(weight(&join_only, Cue::None, &alive(), Moment::Ambient { open: true }, NOW), 0.0);
        assert_eq!(weight(&join_only, Cue::Referenced, &alive(), Moment::Reply, NOW), 1.0);
        assert_eq!(weight(&sensitive, Cue::Referenced, &alive(), Moment::Reply, NOW), 0.0);
        // People used it on one day only: not imp's to bring up yet.
        let once = Activity { days: 1, ..alive() };
        assert!(!owned(1) && owned(HUMAN_DAYS));
        assert_eq!(weight(&memory("3"), Cue::Strong, &once, Moment::Reply, NOW), 0.0);
        assert!(weight(&memory("3"), Cue::Strong, &alive(), Moment::Reply, NOW) > 0.0);
    }

    #[test]
    fn sampling_is_seeded_capped_and_often_empty() {
        let memories: Vec<Memory> = (0..10).map(|id| memory(&id.to_string())).collect();
        let cues: HashMap<String, Cue> = memories.iter().map(|m| (m.id.clone(), Cue::Strong)).collect();
        let activity: HashMap<String, Activity> = memories.iter().map(|m| (m.id.clone(), alive())).collect();
        let ids = |seed| sample(&memories, &cues, &activity, Moment::Reply, NOW, seed).iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(42), ids(42));
        assert!((0..50).all(|seed| ids(seed).len() <= AT_MOST));
        assert!((0..50).any(|seed| ids(seed) != ids(42)));
        // With only weak cues and no recent life, most rolls bring nothing.
        let weak: HashMap<String, Cue> = memories.iter().take(1).map(|m| (m.id.clone(), Cue::Weak)).collect();
        let empty = (0..200).filter(|seed| sample(&memories, &weak, &activity, Moment::Reply, NOW, *seed).is_empty()).count();
        assert!(empty > 120, "{empty}");
        // Referenced memories come along as background, never as a sample.
        let referenced: HashMap<String, Cue> = memories.iter().map(|m| (m.id.clone(), Cue::Referenced)).collect();
        assert!(sample(&memories, &referenced, &activity, Moment::Reply, NOW, 1).is_empty());
        assert_eq!(seed("1234"), 1234);
        assert_eq!(seed("x"), seed("x"));
    }

    #[test]
    fn alias_patterns_escape_phrases_and_match_emoji_ids() {
        assert_eq!(pattern("The Couch").unwrap(), "(^|[^[:alnum:]])the couch([^[:alnum:]]|$)");
        assert_eq!(pattern("c++ (lol)").unwrap(), r"(^|[^[:alnum:]])c\+\+ \(lol\)([^[:alnum:]]|$)");
        assert_eq!(pattern("<:pog:42>").unwrap(), "<a?:[^:>]*:42>");
        assert_eq!(pattern("x"), None);
    }
}
