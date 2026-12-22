//! Ambient initiative: where the maintainer turned it on, imp notices the conversation in the
//! background (noticer.rs) and now and then reacts or adds a short line nobody asked for. Each
//! channel has a mode: off, react (reactions only) or on.
//! Code keeps the manners: a proposal goes stale when people kept talking, imp never double-texts,
//! and daily ceilings and variety hold for reactions as for lines. Anyone can pause it in a channel
//! for a few hours ("imp, chill").

use std::collections::BTreeMap;

/// At most one uninvited line per channel in this long.
pub const CHANNEL_GAP_MS: i64 = 2 * 3_600_000;
/// At most this many uninvited lines per server in a day.
pub const SERVER_DAILY: usize = 6;
pub const DAY_MS: i64 = 24 * 3_600_000;
/// People's messages a channel needs since imp's last uninvited line there.
pub const HUMANS_BETWEEN: i64 = 8;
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

    /// Whether imp may act on a proposal of this kind here.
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

/// An unprompted act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Line,
    React,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::React => "react",
        }
    }

    pub fn parse(text: &str) -> Self {
        if text == "react" { Self::React } else { Self::Line }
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

/// Why a proposal didn't happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Mode,
    Paused,
    Serious,
    NotInMind,
    Engaged,
    Boundary,
    DoubleText,
    ChannelGap,
    ServerLimit,
    TooSoon,
    SameEmoji,
    Busy,
    Stale,
}

impl Skip {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Paused => "paused",
            Self::Serious => "serious",
            Self::NotInMind => "not_in_mind",
            Self::Engaged => "engaged",
            Self::Boundary => "boundary",
            Self::DoubleText => "double_text",
            Self::ChannelGap => "channel_gap",
            Self::ServerLimit => "server_limit",
            Self::TooSoon => "too_soon",
            Self::SameEmoji => "same_emoji",
            Self::Busy => "busy",
            Self::Stale => "stale",
        }
    }
}

/// The manners an unprompted act keeps, from the server's acts in the last day and how many of
/// people's messages the channel had since imp's last uninvited line there (None: there was none).
/// A line waits until someone posted after imp's last one (no double-texting), then for the
/// channel gap, the server's daily ceiling and a stretch of conversation. A reaction keeps its own
/// gap and ceiling, and never repeats the same emoji on the same person within a day.
pub fn may_act(kind: Kind, channel: &str, user: &str, emoji: &str, now: i64, acts: &[Initiative], humans_since_line: Option<i64>) -> Result<(), Skip> {
    let today: Vec<&Initiative> = acts.iter().filter(|act| now - act.at < DAY_MS && act.kind == kind).collect();
    match kind {
        Kind::Line => {
            if humans_since_line == Some(0) {
                return Err(Skip::DoubleText);
            }
            if today.iter().any(|act| act.channel == channel && now - act.at < CHANNEL_GAP_MS) {
                return Err(Skip::ChannelGap);
            }
            if today.len() >= SERVER_DAILY {
                return Err(Skip::ServerLimit);
            }
            if humans_since_line.is_some_and(|humans| humans < HUMANS_BETWEEN) {
                return Err(Skip::TooSoon);
            }
        }
        Kind::React => {
            if today.iter().any(|act| act.channel == channel && now - act.at < REACT_GAP_MS) {
                return Err(Skip::ChannelGap);
            }
            if today.len() >= REACTIONS_DAILY {
                return Err(Skip::ServerLimit);
            }
            if today.iter().any(|act| act.user == user && act.emoji == emoji) {
                return Err(Skip::SameEmoji);
            }
        }
    }
    Ok(())
}

/// Whether people posted after the noticer's snapshot ended (bots don't count): then the moment
/// it judged has passed.
pub fn stale(snapshot_end: i64, newer: &[crate::db::Message]) -> bool {
    newer.iter().any(|message| !message.bot && message.created_at > snapshot_end)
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

    #[test]
    fn no_double_texting_and_lines_keep_their_limits() {
        let now = 100 * HOUR;
        let line = |channel: &str, hours_ago: i64| act(Kind::Line, channel, "u", "", now - hours_ago * HOUR);
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &[], None), Ok(()));
        // Nobody spoke since imp's last line: never a second one, however long ago it was.
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &[line("a", 30)], Some(0)), Err(Skip::DoubleText));
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &[line("a", 30)], Some(HUMANS_BETWEEN - 1)), Err(Skip::TooSoon));
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &[line("a", 1)], Some(50)), Err(Skip::ChannelGap));
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &[line("a", 2)], Some(50)), Ok(()));
        let busy: Vec<_> = (3..3 + SERVER_DAILY as i64).map(|hours| line("b", hours)).collect();
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &busy, Some(50)), Err(Skip::ServerLimit));
        // Reactions don't count against lines.
        let reactions: Vec<_> = (0..20).map(|n| act(Kind::React, "b", "u", "👍", now - n * HOUR)).collect();
        assert_eq!(may_act(Kind::Line, "a", "u", "", now, &reactions, None), Ok(()));
    }

    #[test]
    fn reactions_have_a_ceiling_and_variety() {
        let now = 100 * HOUR;
        let react = |channel: &str, user: &str, emoji: &str, minutes_ago: i64| act(Kind::React, channel, user, emoji, now - minutes_ago * 60_000);
        assert_eq!(may_act(Kind::React, "a", "u1", "😂", now, &[], None), Ok(()));
        assert_eq!(may_act(Kind::React, "a", "u1", "😂", now, &[react("a", "u2", "🔥", 5)], None), Err(Skip::ChannelGap));
        // The same emoji on the same person within a day: no.
        assert_eq!(may_act(Kind::React, "a", "u1", "😂", now, &[react("b", "u1", "😂", 600)], None), Err(Skip::SameEmoji));
        assert_eq!(may_act(Kind::React, "a", "u1", "🔥", now, &[react("b", "u1", "😂", 600)], None), Ok(()));
        assert_eq!(may_act(Kind::React, "a", "u1", "😂", now, &[react("b", "u1", "😂", 24 * 60)], None), Ok(()));
        let many: Vec<_> = (0..REACTIONS_DAILY as i64).map(|n| react("b", &format!("u{n}"), "🔥", 30 + n)).collect();
        assert_eq!(may_act(Kind::React, "a", "u1", "😂", now, &many, None), Err(Skip::ServerLimit));
    }

    #[test]
    fn a_proposal_goes_stale_when_people_kept_talking() {
        let message = |at: i64, bot: bool| crate::db::Message {
            attachments: Vec::new(),
            author_id: "u".into(),
            author_name: "u".into(),
            bot,
            channel_id: "c".into(),
            content: String::new(),
            created_at: at,
            guild_id: None,
            id: at.to_string(),
            reply_to: None,
        };
        assert!(!stale(10, &[]));
        assert!(!stale(10, &[message(10, false), message(11, true)]));
        assert!(stale(10, &[message(11, false)]));
    }
}
