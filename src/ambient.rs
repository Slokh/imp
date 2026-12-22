//! Ambient initiative: where the maintainer turned it on, imp now and then joins a conversation
//! nobody asked it into, stays a few minutes and leaves (hangout.rs), or just reacts. Each channel
//! has a mode: off, react (reactions only) or on.
//! Code keeps the manners, and checks them before anything is paid for: a real conversation has to
//! be going, each is looked at once, being ignored makes imp wait longer, and daily ceilings and a
//! budget hold for the whole server. Anyone can pause it in a channel for a few hours ("imp, chill").

use std::collections::BTreeMap;

use crate::db::Message;

/// How long imp waits before joining another conversation in a channel: after one where people
/// answered it, after one where they ignored it, and after ignoring it twice or more in a row.
const CHANNEL_GAPS_MS: [i64; 3] = [2 * 3_600_000, 4 * 3_600_000, 12 * 3_600_000];
/// At most this many conversations joined per server in a day.
pub const SERVER_DAILY: usize = 6;
pub const DAY_MS: i64 = 24 * 3_600_000;
/// What the whole server's ambient may cost in a day, and the room one more turn needs in it. A
/// turn that searches the web can go over by what it costs; the next one then waits.
pub const DAILY_USD: f64 = 0.30;
const TURN_USD: f64 = 0.05;
/// A conversation is going when this many messages from this many people, passing the word back and
/// forth this many times, came in this long.
pub const TALK_MS: i64 = 10 * 60_000;
const TALK_MESSAGES: usize = 5;
const TALK_PEOPLE: usize = 2;
const TALK_TURNS: usize = 3;
/// Quiet this long ends a conversation.
const LULL_MS: i64 = 30 * 60_000;
/// How long imp stays in a conversation it joined, and the most lines it says there.
pub const STAY_MS: i64 = 10 * 60_000;
pub const STAY_LINES: usize = 4;
/// At most one unprompted reaction per channel in this long, and this many per server in a day.
pub const REACT_GAP_MS: i64 = 20 * 60_000;
pub const REACTIONS_DAILY: usize = 12;

/// What a channel's ambient does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    /// Reactions only.
    React,
    /// Reactions and short lines.
    On,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "off" => Some(Self::Off),
            "react" => Some(Self::React),
            "on" => Some(Self::On),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::React => "react",
            Self::On => "on",
        }
    }

    /// Whether imp may do this unprompted here.
    pub const fn permits(self, kind: Kind) -> bool {
        matches!((self, kind), (Self::On, _) | (Self::React, Kind::React))
    }
}

/// Where ambient is on: each server's own mode (off unless set) and the channels that differ from it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Modes {
    servers: BTreeMap<u64, Mode>,
    channels: BTreeMap<u64, Mode>,
}

impl Modes {
    /// Reads the saved setting: channel:mode and *server:mode pairs separated by spaces. A bare
    /// channel id (the setting from before modes) is on.
    pub fn parse(saved: &str) -> Self {
        let mut modes = Self::default();
        for entry in saved.split_whitespace() {
            let (id, mode) = entry.split_once(':').unwrap_or((entry, "on"));
            let Some(mode) = Mode::parse(mode) else { continue };
            let (id, into) = id.strip_prefix('*').map_or((id, &mut modes.channels), |id| (id, &mut modes.servers));
            if let Ok(id) = id.parse() {
                into.insert(id, mode);
            }
        }
        modes
    }

    /// The setting to save.
    pub fn saved(&self) -> String {
        let servers = self.servers.iter().map(|(id, mode)| format!("*{id}:{}", mode.as_str()));
        servers.chain(self.channels.iter().map(|(id, mode)| format!("{id}:{}", mode.as_str()))).collect::<Vec<_>>().join(" ")
    }

    /// The mode of a server's channels that aren't set on their own.
    pub fn server(&self, server: u64) -> Mode {
        self.servers.get(&server).copied().unwrap_or_default()
    }

    /// A channel's mode. Where the server's isn't off, a thread follows its parent channel, so
    /// turning a channel off covers its threads; elsewhere only what was named is on.
    pub fn get(&self, server: u64, channel: u64, parent: Option<u64>) -> Mode {
        let own = self.channels.get(&channel);
        match self.server(server) {
            Mode::Off => own.copied().unwrap_or_default(),
            mode => own.or_else(|| self.channels.get(&parent?)).copied().unwrap_or(mode),
        }
    }

    /// Sets some channels' mode, leaving the rest as they are.
    pub fn set(&mut self, server: u64, channels: &[u64], mode: Mode) {
        for channel in channels {
            if mode == Mode::Off && self.server(server) == Mode::Off {
                self.channels.remove(channel);
            } else {
                self.channels.insert(*channel, mode);
            }
        }
    }

    /// Sets the whole server's mode. No channel keeps its own; ours says which channels are the server's.
    pub fn set_everywhere(&mut self, server: u64, mode: Mode, ours: impl Fn(u64) -> bool) {
        self.channels.retain(|channel, _| !ours(*channel));
        match mode {
            Mode::Off => drop(self.servers.remove(&server)),
            mode => drop(self.servers.insert(server, mode)),
        }
    }

    /// Sets a mode in these channels alone: on or react only here means off elsewhere, and off only
    /// here means the server's mode elsewhere (on, when it was off).
    pub fn set_only(&mut self, server: u64, channels: &[u64], mode: Mode, ours: impl Fn(u64) -> bool) {
        let elsewhere = match (mode, self.server(server)) {
            (Mode::Off, Mode::Off) => Mode::On,
            (Mode::Off, mode) => mode,
            _ => Mode::Off,
        };
        self.set_everywhere(server, elsewhere, ours);
        self.set(server, channels, mode);
    }

    /// The channels set on their own, with their modes.
    pub fn channels(&self) -> Vec<(u64, Mode)> {
        self.channels.iter().map(|(channel, mode)| (*channel, *mode)).collect()
    }
}

/// What the ledger keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// imp joined a conversation with a line.
    Line,
    /// It said something more while it stayed.
    Follow,
    /// People answered or reacted to it.
    Answered,
    /// The cheap model read a conversation.
    Check,
    React,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Follow => "follow",
            Self::Answered => "answered",
            Self::Check => "check",
            Self::React => "react",
        }
    }

    pub fn parse(text: &str) -> Self {
        [Self::Follow, Self::Answered, Self::Check, Self::React].into_iter().find(|kind| kind.as_str() == text).unwrap_or(Self::Line)
    }
}

/// Something imp did unprompted: where, what, at whom (whose message), with which emoji.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Initiative {
    pub channel: String,
    pub kind: Kind,
    pub user: String,
    pub emoji: String,
    pub at: i64,
}

/// Why imp stayed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Mode,
    Paused,
    Engaged,
    Boundary,
    ChannelGap,
    ServerLimit,
    Budget,
    SameEmoji,
    /// People moved on while it was thinking.
    Late,
}

impl Skip {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Paused => "paused",
            Self::Engaged => "engaged",
            Self::Boundary => "boundary",
            Self::ChannelGap => "channel_gap",
            Self::ServerLimit => "server_limit",
            Self::Budget => "budget",
            Self::SameEmoji => "same_emoji",
            Self::Late => "late",
        }
    }
}

/// The conversation at the end of these messages (oldest first): everything since people were last
/// quiet for LULL_MS. Bots don't keep one going.
pub fn conversation(messages: &[Message]) -> &[Message] {
    let mut start = messages.len();
    let mut next: Option<i64> = None;
    for (index, message) in messages.iter().enumerate().rev().filter(|(_, message)| !message.bot) {
        if next.is_some_and(|next| next - message.created_at >= LULL_MS) {
            break;
        }
        next = Some(message.created_at);
        start = index;
    }
    &messages[start..]
}

/// Whether people are really talking to each other right now, not one person posting alone.
pub fn talking(messages: &[Message], now: i64) -> bool {
    let people: Vec<&str> =
        messages.iter().filter(|message| !message.bot && now - message.created_at < TALK_MS).map(|message| message.author_id.as_str()).collect();
    let distinct: std::collections::BTreeSet<&str> = people.iter().copied().collect();
    let turns = 1 + people.windows(2).filter(|pair| pair[0] != pair[1]).count();
    people.len() >= TALK_MESSAGES && distinct.len() >= TALK_PEOPLE && turns >= TALK_TURNS
}

/// Whether the cheap model already read this conversation.
pub fn looked_at(channel: &str, began: i64, acts: &[Initiative]) -> bool {
    acts.iter().any(|act| act.kind == Kind::Check && act.channel == channel && act.at >= began)
}

/// Whether there is room in the day's budget for one more turn.
pub fn affordable(spent: f64) -> Result<(), Skip> {
    if spent + TURN_USD > DAILY_USD { Err(Skip::Budget) } else { Ok(()) }
}

/// Whether imp may join a conversation in this channel, from the server's acts in the last days
/// (oldest first).
pub fn may_join(channel: &str, now: i64, acts: &[Initiative]) -> Result<(), Skip> {
    let mut last = None;
    let mut ignored = 0;
    for act in acts.iter().filter(|act| act.channel == channel) {
        match act.kind {
            Kind::Line => {
                last = Some(act.at);
                ignored += 1;
            }
            Kind::Answered => ignored = 0,
            _ => {}
        }
    }
    if last.is_some_and(|last| now - last < CHANNEL_GAPS_MS[ignored.min(CHANNEL_GAPS_MS.len() - 1)]) {
        return Err(Skip::ChannelGap);
    }
    if acts.iter().filter(|act| act.kind == Kind::Line && now - act.at < DAY_MS).count() >= SERVER_DAILY {
        return Err(Skip::ServerLimit);
    }
    Ok(())
}

/// Whether imp may react unprompted: reactions keep their own gap and ceiling, and never repeat
/// the same emoji on the same person within a day.
pub fn may_react(channel: &str, user: &str, emoji: &str, now: i64, acts: &[Initiative]) -> Result<(), Skip> {
    let today: Vec<&Initiative> = acts.iter().filter(|act| act.kind == Kind::React && now - act.at < DAY_MS).collect();
    if today.iter().any(|act| act.channel == channel && now - act.at < REACT_GAP_MS) {
        return Err(Skip::ChannelGap);
    }
    if today.len() >= REACTIONS_DAILY {
        return Err(Skip::ServerLimit);
    }
    if today.iter().any(|act| act.user == user && act.emoji == emoji) {
        return Err(Skip::SameEmoji);
    }
    Ok(())
}

/// The longest pause anyone can ask for, and the pause when they give no length, in hours.
pub const PAUSE_HOURS: f64 = 6.0;
const DEFAULT_PAUSE_HOURS: f64 = 3.0;

/// When a pause of this many hours from now ends.
pub fn pause_until(hours: Option<f64>, now: i64) -> Result<i64, String> {
    let hours = hours.unwrap_or(DEFAULT_PAUSE_HOURS);
    if hours <= 0.0 || hours > PAUSE_HOURS {
        return Err(format!("a pause lasts more than 0 and at most {PAUSE_HOURS} hours"));
    }
    Ok(now + (hours * 3_600_000.0) as i64)
}

/// The channels where someone paused chime-ins, and when each pause ends.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pauses(BTreeMap<u64, i64>);

impl Pauses {
    /// Reads the saved setting: channel:until pairs separated by spaces.
    pub fn parse(saved: &str) -> Self {
        Self(
            saved
                .split_whitespace()
                .filter_map(|pair| pair.split_once(':'))
                .filter_map(|(channel, until)| Some((channel.parse().ok()?, until.parse().ok()?)))
                .collect(),
        )
    }

    pub fn paused(&self, channel: u64, now: i64) -> bool {
        self.0.get(&channel).is_some_and(|until| *until > now)
    }

    /// Pauses a channel until a time (None lifts its pause), returning the setting to save, which
    /// keeps only pauses still running.
    pub fn set(&mut self, channel: u64, until: Option<i64>, now: i64) -> String {
        match until {
            Some(until) => drop(self.0.insert(channel, until)),
            None => drop(self.0.remove(&channel)),
        }
        self.0.retain(|_, until| *until > now);
        self.0.iter().map(|(channel, until)| format!("{channel}:{until}")).collect::<Vec<_>>().join(" ")
    }

    /// The paused channels and when each pause ends.
    pub fn running(&self, now: i64) -> Vec<(u64, i64)> {
        self.0.iter().filter(|(_, until)| **until > now).map(|(channel, until)| (*channel, *until)).collect()
    }
}

/// Whether a line names someone it must not address, by @mention or whole-word name.
pub fn addresses(reply: &str, people: &[(String, String)]) -> bool {
    let lower = reply.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    people.iter().any(|(id, name)| {
        let name = name.trim().to_lowercase();
        reply.contains(&format!("<@{id}>"))
            || reply.contains(&format!("<@!{id}>"))
            || (!name.is_empty()
                && lower.match_indices(&name).any(|(at, found)| !word(lower[..at].chars().next_back()) && !word(lower[at + found.len()..].chars().next())))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    #[test]
    fn modes_read_the_old_setting_and_only_on_speaks() {
        let modes = Modes::parse("1 2:on 3:react 5:loud 6:shadow x:on *y:on");
        assert_eq!(modes.channels(), [(1, Mode::On), (2, Mode::On), (3, Mode::React)]);
        assert_eq!((modes.get(8, 1, None), modes.get(8, 9, None), modes.server(8)), (Mode::On, Mode::Off, Mode::Off));
        assert_eq!(modes.saved(), "1:on 2:on 3:react");
        // React only reacts; on does both.
        for kind in [Kind::Line, Kind::React] {
            assert!(!Mode::Off.permits(kind) && Mode::On.permits(kind));
        }
        assert!(Mode::React.permits(Kind::React) && !Mode::React.permits(Kind::Line));
    }

    #[test]
    fn the_maintainer_sets_channels_or_the_whole_server() {
        // Channels 1 to 9 are server 100's; 50 is another server's.
        let ours = |channel: u64| channel < 10;
        let mut modes = Modes::parse("1:on 50:on");
        let on = |modes: &Modes| (1..5).filter(|channel| modes.get(100, *channel, None) == Mode::On).collect::<Vec<_>>();
        // "Enable everywhere", then "disable in 2".
        modes.set_everywhere(100, Mode::On, ours);
        assert_eq!((on(&modes), modes.saved().as_str()), (vec![1, 2, 3, 4], "*100:on 50:on"));
        modes.set(100, &[2], Mode::Off);
        assert_eq!((on(&modes), Modes::parse(&modes.saved()) == modes), (vec![1, 3, 4], true));
        // A thread follows its channel, unless it was set itself.
        assert_eq!((modes.get(100, 7, Some(2)), modes.get(100, 7, Some(1))), (Mode::Off, Mode::On));
        modes.set(100, &[7], Mode::On);
        assert_eq!(modes.get(100, 7, Some(2)), Mode::On);
        // "Disable only in 3" turns 2 back on.
        modes.set_only(100, &[3], Mode::Off, ours);
        assert_eq!(on(&modes), [1, 2, 4]);
        // "Enable only in 1 and 4"; their threads weren't named.
        modes.set_only(100, &[1, 4], Mode::On, ours);
        assert_eq!((on(&modes), modes.get(100, 7, Some(1))), (vec![1, 4], Mode::Off));
        // From off, "disable only in 3" means on elsewhere; from react, it stays react.
        modes.set_only(100, &[3], Mode::Off, ours);
        assert_eq!(on(&modes), [1, 2, 4]);
        modes.set_everywhere(100, Mode::React, ours);
        modes.set_only(100, &[3], Mode::Off, ours);
        assert_eq!((modes.get(100, 1, None), modes.get(100, 3, None)), (Mode::React, Mode::Off));
        // "Disable everywhere" leaves the other server alone.
        modes.set_everywhere(100, Mode::Off, ours);
        assert_eq!((on(&modes), modes.saved().as_str()), (vec![], "50:on"));
    }

    #[test]
    fn anyone_can_pause_a_channel_for_a_few_hours() {
        assert_eq!(pause_until(None, 0), Ok(3 * HOUR));
        assert_eq!(pause_until(Some(6.0), 10), Ok(10 + 6 * HOUR));
        assert!(pause_until(Some(6.5), 0).is_err());
        assert!(pause_until(Some(0.0), 0).is_err());
        let mut pauses = Pauses::default();
        let saved = pauses.set(1, Some(2 * HOUR), 0);
        assert!(pauses.paused(1, 2 * HOUR - 1) && !pauses.paused(1, 2 * HOUR) && !pauses.paused(2, 0));
        assert_eq!(Pauses::parse(&saved), pauses);
        assert_eq!(pauses.set(2, Some(5 * HOUR), 3 * HOUR), format!("2:{}", 5 * HOUR));
        assert_eq!(pauses.running(3 * HOUR), [(2, 5 * HOUR)]);
        assert_eq!(pauses.set(2, None, 3 * HOUR), "");
        assert_eq!(Pauses::parse("bad 3:x 4:9"), Pauses([(4, 9)].into_iter().collect()));
    }

    #[test]
    fn a_line_addressing_a_protected_person_is_caught() {
        let people = [("7".to_owned(), "Sam".to_owned())];
        assert!(addresses("nice one sam", &people));
        assert!(addresses("<@7> lol", &people));
        assert!(!addresses("samples are in", &people));
        assert!(!addresses("nice", &[]));
    }

    fn act(kind: Kind, channel: &str, user: &str, emoji: &str, at: i64) -> Initiative {
        Initiative { channel: channel.into(), kind, user: user.into(), emoji: emoji.into(), at }
    }

    const MINUTE: i64 = 60_000;

    fn message(author: &str, at: i64) -> Message {
        Message {
            attachments: Vec::new(),
            author_id: author.into(),
            author_name: author.into(),
            bot: author == "bot",
            channel_id: "c".into(),
            content: String::new(),
            created_at: at,
            guild_id: None,
            id: at.to_string(),
            reply_to: None,
        }
    }

    #[test]
    fn only_people_talking_to_each_other_is_a_conversation() {
        let now = 1_000 * MINUTE;
        let chat = |authors: &[&str]| -> Vec<Message> {
            authors.iter().enumerate().map(|(n, author)| message(author, now - (authors.len() - n) as i64 * MINUTE)).collect()
        };
        assert!(talking(&chat(&["a", "a", "b", "b", "a"]), now));
        assert!(!talking(&chat(&["a", "b", "a", "b"]), now), "too few messages");
        assert!(!talking(&chat(&["a", "a", "a", "a", "a", "a"]), now), "one person");
        assert!(!talking(&chat(&["a", "a", "a", "a", "b"]), now), "one remark after a monologue");
        assert!(!talking(&chat(&["a", "bot", "b", "bot", "a", "bot"]), now), "bots don't count");
        assert!(!talking(&chat(&["a", "b", "a", "b", "a"]), now + TALK_MS), "over by now");
    }

    #[test]
    fn a_conversation_starts_after_the_last_long_quiet() {
        let chat = [message("a", 0), message("b", 40 * MINUTE), message("a", 50 * MINUTE), message("bot", 60 * MINUTE), message("b", 79 * MINUTE)];
        assert_eq!(conversation(&chat)[0].created_at, 40 * MINUTE);
        // A bot posting in the quiet doesn't bridge it.
        let bridged = [message("a", 0), message("bot", 20 * MINUTE), message("b", 40 * MINUTE)];
        assert_eq!(conversation(&bridged)[0].created_at, 40 * MINUTE);
        assert!(conversation(&[]).is_empty());
        // Each is looked at once.
        let looked = |at: i64| looked_at("c", 40 * MINUTE, &[act(Kind::Check, "c", "", "", at)]);
        assert!(looked(45 * MINUTE) && !looked(30 * MINUTE));
        assert!(!looked_at("other", 40 * MINUTE, &[act(Kind::Check, "c", "", "", 45 * MINUTE)]));
    }

    #[test]
    fn being_ignored_makes_imp_wait_longer() {
        let now = 100 * HOUR;
        let line = |hours: i64| act(Kind::Line, "a", "u", "", now - hours * HOUR);
        let answered = |hours: i64| act(Kind::Answered, "a", "u", "", now - hours * HOUR);
        let gap = Err(Skip::ChannelGap);
        assert_eq!(may_join("a", now, &[]), Ok(()));
        // Answered: two hours. Ignored: four. Ignored twice in a row: twelve.
        assert_eq!((may_join("a", now, &[line(1), answered(1)]), may_join("a", now, &[line(2), answered(2)])), (gap, Ok(())));
        assert_eq!((may_join("a", now, &[line(3)]), may_join("a", now, &[line(4)])), (gap, Ok(())));
        assert_eq!((may_join("a", now, &[line(20), line(11)]), may_join("a", now, &[line(20), line(12)])), (gap, Ok(())));
        // An answer starts it over, and another channel's lines don't hold this one.
        assert_eq!(may_join("a", now, &[line(20), line(10), answered(10), line(4)]), Ok(()));
        assert_eq!(may_join("b", now, &[line(1)]), Ok(()));
        let busy: Vec<_> = (0..SERVER_DAILY).map(|_| line(13)).collect();
        assert_eq!(may_join("b", now, &busy), Err(Skip::ServerLimit));
        // Reactions, checks and later lines in a stay don't count as joining.
        let rest: Vec<_> = [Kind::React, Kind::Check, Kind::Follow].into_iter().cycle().take(20).map(|kind| act(kind, "a", "u", "", now)).collect();
        assert_eq!(may_join("a", now, &rest), Ok(()));
    }

    #[test]
    fn the_day_has_a_budget() {
        assert_eq!((affordable(0.0), affordable(0.24)), (Ok(()), Ok(())));
        assert_eq!((affordable(0.26), affordable(1.0)), (Err(Skip::Budget), Err(Skip::Budget)));
    }

    #[test]
    fn the_ledger_reads_back_every_kind() {
        for kind in [Kind::Line, Kind::Follow, Kind::Answered, Kind::Check, Kind::React] {
            assert_eq!(Kind::parse(kind.as_str()), kind);
        }
    }

    #[test]
    fn reactions_have_a_ceiling_and_variety() {
        let now = 100 * HOUR;
        let react = |channel: &str, user: &str, emoji: &str, minutes_ago: i64| act(Kind::React, channel, user, emoji, now - minutes_ago * MINUTE);
        assert_eq!(may_react("a", "u1", "😂", now, &[]), Ok(()));
        assert_eq!(may_react("a", "u1", "😂", now, &[react("a", "u2", "🔥", 5)]), Err(Skip::ChannelGap));
        // The same emoji on the same person within a day: no.
        assert_eq!(may_react("a", "u1", "😂", now, &[react("b", "u1", "😂", 600)]), Err(Skip::SameEmoji));
        assert_eq!(may_react("a", "u1", "🔥", now, &[react("b", "u1", "😂", 600)]), Ok(()));
        assert_eq!(may_react("a", "u1", "😂", now, &[react("b", "u1", "😂", 24 * 60)]), Ok(()));
        let many: Vec<_> = (0..REACTIONS_DAILY as i64).map(|n| react("b", &format!("u{n}"), "🔥", 30 + n)).collect();
        assert_eq!(may_react("a", "u1", "😂", now, &many), Err(Skip::ServerLimit));
    }
}
