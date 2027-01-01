//! Schedules, message triggers, and the polls and events imp waits on.

use nanocode::durability::{SqlAccess, SqlRow};

use super::{Db, Result, array, messages::Message, number, text, value};

use crate::{discord::cache::Readable, watch::Watch};

/// A poll or event of imp's that it comes back to when it closes or starts.
#[derive(Clone, Debug, PartialEq)]
pub struct Awaited {
    /// The poll's message, or the event.
    pub id: String,
    pub poll: bool,
    pub guild_id: String,
    /// Where to say it.
    pub channel_id: String,
    /// Who asked for it.
    pub author_id: String,
    pub due_at: i64,
    /// A poll about something people will do together, so its winner can become an event.
    pub plan: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    pub id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub author_id: String,
    pub author_name: String,
    pub due_at: i64,
    pub every_ms: Option<i64>,
    pub prompt: String,
    pub watch: Option<Watch>,
    pub last_value: Option<String>,
    pub expires_at: Option<i64>,
    pub pings: Vec<String>,
    pub follow_up: bool,
    pub post: bool,
    pub on_message: Option<OnMessage>,
}

/// What a message trigger waits for: a message in a channel, from someone, containing some text, or sharing a kind of file or a link to a site.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct OnMessage {
    pub channel_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
    /// File name endings, lowercase and without the dot: one of the message's files has one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Sites, such as printables.com: the message links to one. With files too, either will do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Reactions to add to each matching message, with no turn: votes on what people post.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub react: Vec<String>,
}

impl OnMessage {
    pub fn narrow(&self) -> bool {
        self.from.is_some() || self.contains.is_some() || self.shares()
    }

    /// Whether it looks for files or links, which are rarer than chat.
    pub fn shares(&self) -> bool {
        !self.files.is_empty() || !self.links.is_empty()
    }

    pub fn matches(&self, message: &Message) -> bool {
        message.channel_id == self.channel_id
            && self.from.as_ref().is_none_or(|from| *from == message.author_id)
            && self.contains.as_ref().is_none_or(|text| message.content.to_lowercase().contains(&text.to_lowercase()))
            && (!self.shares() || self.has_file(message) || self.has_link(message))
    }

    /// Whether a message could still ask for an entry in words: all that keeps it from matching is having no such file or link.
    pub fn in_words(&self, message: &Message) -> bool {
        self.shares() && !self.matches(message) && OnMessage { files: Vec::new(), links: Vec::new(), ..self.clone() }.matches(message)
    }

    fn has_file(&self, message: &Message) -> bool {
        message.attachments.iter().any(|file| {
            let name = file.name.to_lowercase();
            self.files.iter().any(|ending| name.strip_suffix(ending.as_str()).is_some_and(|stem| stem.ends_with('.')))
        })
    }

    fn has_link(&self, message: &Message) -> bool {
        let words = message.content.split(|c: char| c.is_whitespace() || "<>()[]\"".contains(c));
        words
            .filter_map(crate::web::page_url)
            .any(|(_, host)| self.links.iter().any(|site| host.strip_suffix(site.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))))
    }
}

pub struct NewSchedule<'a> {
    pub guild: &'a str,
    pub channel: &'a str,
    pub author_id: &'a str,
    pub author_name: &'a str,
    pub due_at: i64,
    pub every_ms: Option<i64>,
    pub prompt: &'a str,
    pub watch: Option<&'a Watch>,
    pub expires_at: Option<i64>,
    pub pings: &'a str,
    pub follow_up: bool,
    pub post: bool,
    pub on_message: Option<&'a OnMessage>,
}

/// The columns to_schedule reads.
macro_rules! select_schedule {
    ($rest:literal) => {
        concat!("SELECT id::text, channel_id, author_id, author_name, due_at::text, every_ms::text, prompt, watch, last_value, expires_at::text, pings, follow_up::text, post::text, on_message, guild_id FROM schedules ", $rest)
    };
}

fn to_schedule(row: &SqlRow) -> Schedule {
    Schedule {
        id: text(row, 0),
        guild_id: text(row, 14),
        channel_id: text(row, 1),
        author_id: text(row, 2),
        author_name: text(row, 3),
        due_at: number(row, 4).unwrap_or_default(),
        every_ms: number(row, 5),
        prompt: text(row, 6),
        watch: value(row, 7).and_then(|watch| serde_json::from_str(&watch).ok()),
        last_value: value(row, 8),
        expires_at: number(row, 9),
        pings: text(row, 10).split_whitespace().map(str::to_owned).collect(),
        follow_up: text(row, 11) == "true",
        post: text(row, 12) == "true",
        on_message: value(row, 13).and_then(|on| serde_json::from_str(&on).ok()),
    }
}

impl Db {
    /// Saves a schedule and gives its id.
    pub async fn add_schedule(&self, new: &NewSchedule<'_>, now: i64) -> Result<String> {
        let every = new.every_ms.map(|every| every.to_string()).unwrap_or_default();
        let watch = new.watch.and_then(|watch| serde_json::to_string(watch).ok()).unwrap_or_default();
        let expires = new.expires_at.map(|at| at.to_string()).unwrap_or_default();
        let on_message = new.on_message.and_then(|on| serde_json::to_string(on).ok()).unwrap_or_default();
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.add_schedule",
                "INSERT INTO schedules (guild_id, channel_id, author_id, author_name, due_at, every_ms, prompt, created_at, watch, expires_at, pings, follow_up, post, on_message)
                 VALUES ($1, $2, $3, $4, $5::bigint, NULLIF($6, '')::bigint, $7, $8::bigint, NULLIF($9, ''), NULLIF($10, '')::bigint, $11, $12::boolean, $13::boolean, NULLIF($14, ''))
                 RETURNING id::text",
                &[new.guild, new.channel, new.author_id, new.author_name, &new.due_at.to_string(), &every, new.prompt, &now.to_string(), &watch, &expires, new.pings, &new.follow_up.to_string(), &new.post.to_string(), &on_message],
            )
            .await?;
        rows.first().map(|row| text(row, 0)).ok_or_else(|| "the schedule has no id".into())
    }

    /// The schedules in these channels, soonest first.
    pub async fn schedules(&self, channels: &Readable) -> Result<Vec<Schedule>> {
        const SQL: &str = select_schedule!("WHERE guild_id = $1 AND channel_id = ANY($2::text[]) ORDER BY schedules.due_at");
        let rows = self.query(SqlAccess::Read, "imp.schedules", SQL, &[channels.guild(), &array(channels.ids())]).await?;
        Ok(rows.iter().map(to_schedule).collect())
    }

    pub async fn cancel_schedule(&self, id: &str, channels: &Readable) -> Result<bool> {
        self.changed(
            "imp.cancel_schedule",
            "DELETE FROM schedules WHERE guild_id = $1 AND id::text = $2 AND channel_id = ANY($3::text[]) RETURNING id::text",
            &[channels.guild(), id, &array(channels.ids())],
        )
        .await
    }

    /// The schedules due in these servers. In those that spent their day's limit, one that may start a turn waits.
    pub async fn due_schedules(&self, guilds: &[String], spent: &[String], now: i64) -> Result<Vec<Schedule>> {
        const SQL: &str = select_schedule!(
            "WHERE guild_id = ANY($1::text[]) AND due_at <= $2::bigint
             AND (guild_id <> ALL($3::text[]) OR post OR on_message IS NOT NULL OR watch::jsonb->>'op' = 'live') ORDER BY schedules.due_at LIMIT 20"
        );
        let rows = self.query(SqlAccess::Read, "imp.due_schedules", SQL, &[&array(guilds), &now.to_string(), &array(spent)]).await?;
        Ok(rows.iter().map(to_schedule).collect())
    }

    /// Takes a due schedule's run: moves it to next, or drops it when there is none. False when
    /// it was cancelled or already taken.
    pub async fn claim_schedule(&self, schedule: &Schedule, next: Option<i64>) -> Result<bool> {
        let due = schedule.due_at.to_string();
        let rows = match next {
            Some(next) => {
                self.query(
                    SqlAccess::Write,
                    "imp.advance_schedule",
                    "UPDATE schedules SET due_at = $4::bigint WHERE guild_id = $1 AND id::text = $2 AND due_at = $3::bigint RETURNING id::text",
                    &[&schedule.guild_id, &schedule.id, &due, &next.to_string()],
                )
                .await?
            }
            None => {
                self.query(
                    SqlAccess::Write,
                    "imp.end_schedule",
                    "DELETE FROM schedules WHERE guild_id = $1 AND id::text = $2 AND due_at = $3::bigint RETURNING id::text",
                    &[&schedule.guild_id, &schedule.id, &due],
                )
                .await?
            }
        };
        Ok(!rows.is_empty())
    }

    /// Keeps what a watch saw for its next check.
    pub async fn watched(&self, guild: &str, id: &str, value: &str) -> Result<()> {
        self.query(SqlAccess::Write, "imp.watched", "UPDATE schedules SET last_value = $3 WHERE guild_id = $1 AND id::text = $2", &[guild, id, value]).await?;
        Ok(())
    }

    /// The message triggers waiting on a channel.
    pub async fn message_triggers(&self, guild: &str, channel_id: &str) -> Result<Vec<Schedule>> {
        const SQL: &str = select_schedule!("WHERE guild_id = $1 AND on_message IS NOT NULL AND (on_message::jsonb)->>'channel_id' = $2");
        let rows = self.query(SqlAccess::Read, "imp.message_triggers", SQL, &[guild, channel_id]).await?;
        Ok(rows.iter().map(to_schedule).collect())
    }

    /// Claims a message trigger's firing unless it fired within its cooldown. Gives the time it fired,
    /// which no other firing of it has, even for messages that arrive together.
    pub async fn fire_trigger(&self, guild: &str, id: &str, cooldown_ms: i64, now: i64) -> Result<Option<i64>> {
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.fire_trigger",
                "UPDATE schedules SET last_value = greatest($4::bigint, last_value::bigint + 1)::text
                 WHERE guild_id = $1 AND id::text = $2 AND (last_value IS NULL OR $3::bigint = 0 OR last_value::bigint + $3::bigint <= $4::bigint) RETURNING last_value",
                &[guild, id, &cooldown_ms.to_string(), &now.to_string()],
            )
            .await?;
        Ok(rows.first().and_then(|row| number(row, 0)))
    }

    /// Counts a schedule's failure in a row: how many now, who set it and what it does.
    pub async fn schedule_failed(&self, guild: &str, id: &str) -> Result<Option<(i64, String, String)>> {
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.schedule_failed",
                "UPDATE schedules SET failures = failures + 1 WHERE guild_id = $1 AND id::text = $2 RETURNING failures::text, author_id, left(prompt, 120)",
                &[guild, id],
            )
            .await?;
        Ok(rows.first().map(|row| (number(row, 0).unwrap_or(0), text(row, 1), text(row, 2))))
    }

    pub async fn schedule_ok(&self, guild: &str, id: &str) -> Result<()> {
        const SQL: &str = "UPDATE schedules SET failures = 0 WHERE guild_id = $1 AND id::text = $2 AND failures > 0 RETURNING id::text";
        self.execute("imp.schedule_ok", SQL, &[guild, id]).await
    }

    /// Drops a schedule that ended (a watch that fired or expired); false when it was already gone.
    pub async fn end_schedule(&self, guild: &str, id: &str) -> Result<bool> {
        const SQL: &str = "DELETE FROM schedules WHERE guild_id = $1 AND id::text = $2 RETURNING id::text";
        self.changed("imp.drop_schedule", SQL, &[guild, id]).await
    }

    /// Keeps a poll or event to come back to; saving one again moves its time.
    pub async fn save_awaited(&self, awaited: &Awaited) -> Result<()> {
        self.execute(
            "imp.save_awaited",
            "INSERT INTO awaited (id, poll, guild_id, channel_id, author_id, due_at, plan) VALUES ($1, $2::boolean, $3, $4, $5, $6::bigint, $7::boolean)
             ON CONFLICT (id) DO UPDATE SET due_at = excluded.due_at",
            &[
                &awaited.id,
                &awaited.poll.to_string(),
                &awaited.guild_id,
                &awaited.channel_id,
                &awaited.author_id,
                &awaited.due_at.to_string(),
                &awaited.plan.to_string(),
            ],
        )
        .await
    }

    /// The polls and events due in these servers.
    pub async fn due_awaited(&self, guilds: &[String], now: i64) -> Result<Vec<Awaited>> {
        const SQL: &str = "SELECT id, poll::text, guild_id, channel_id, author_id, due_at::text, plan::text FROM awaited WHERE guild_id = ANY($1::text[]) AND due_at <= $2::bigint ORDER BY awaited.due_at LIMIT 20";
        let rows = self.query(SqlAccess::Read, "imp.due_awaited", SQL, &[&array(guilds), &now.to_string()]).await?;
        let awaited = |row: &SqlRow| Awaited {
            id: text(row, 0),
            poll: text(row, 1) == "true",
            guild_id: text(row, 2),
            channel_id: text(row, 3),
            author_id: text(row, 4),
            due_at: number(row, 5).unwrap_or(0),
            plan: text(row, 6) == "true",
        };
        Ok(rows.iter().map(awaited).collect())
    }

    /// Lets go of a poll or event; true for the one caller that then speaks about it.
    pub async fn claim_awaited(&self, guild: &str, id: &str) -> Result<bool> {
        const SQL: &str = "DELETE FROM awaited WHERE guild_id = $1 AND id = $2 RETURNING id";
        self.changed("imp.claim_awaited", SQL, &[guild, id]).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Attachment;

    #[test]
    fn message_triggers_match_channel_author_and_text() {
        let message = Message {
            attachments: Vec::new(),
            author_id: "7".into(),
            author_name: "sam".into(),
            bot: false,
            channel_id: "1".into(),
            content: "Who's up for Game Night?".into(),
            created_at: 0,
            guild_id: "g1".into(),
            id: "9".into(),
            reply_to: None,
        };
        let on = |from: Option<&str>, contains: Option<&str>| OnMessage {
            channel_id: "1".into(),
            from: from.map(Into::into),
            contains: contains.map(Into::into),
            files: Vec::new(),
            links: Vec::new(),
            react: Vec::new(),
        };
        assert!(on(Some("7"), None).matches(&message));
        assert!(on(None, Some("game night")).matches(&message));
        assert!(!on(Some("8"), None).matches(&message));
        assert!(!on(Some("7"), Some("movie")).matches(&message));
        assert!(!OnMessage { channel_id: "2".into(), ..on(Some("7"), None) }.matches(&message));

        let prints = OnMessage { files: vec!["stl".into(), "gcode.3mf".into()], ..on(None, None) };
        let file = |name: &str| Message { attachments: vec![Attachment { name: name.into(), size: 1, kind: None, url: String::new() }], ..message.clone() };
        for (name, matched) in [("Dragon.STL", true), ("a.gcode.3mf", true), ("a.3mf", false), ("nostl", false), ("stl.png", false)] {
            assert_eq!(prints.matches(&file(name)), matched, "{name}");
        }
        assert!(!prints.matches(&message));

        let shared = OnMessage { links: vec!["printables.com".into()], ..prints };
        let said = |content: &str| Message { content: content.into(), ..message.clone() };
        assert!(shared.matches(&file("a.stl")));
        for (content, matched) in [
            ("this one https://www.Printables.com/model/1-dragon", true),
            ("[dragon](https://printables.com/model/1)", true),
            ("<https://printables.com>", true),
            ("https://notprintables.com/model/1", false),
            ("https://example.com/printables.com", false),
            ("printables.com is good", false),
            ("i want a 3d printer now", false),
        ] {
            assert_eq!(shared.matches(&said(content)), matched, "{content}");
            assert_eq!(shared.in_words(&said(content)), !matched, "{content}");
        }
        assert!(!OnMessage { from: Some("8".into()), ..shared }.in_words(&message));
        assert!(!on(None, Some("movie")).in_words(&message));
    }
}
