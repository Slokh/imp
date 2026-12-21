//! imp's background attention, wired to Discord. Every message is matched against the server's
//! memories: people using one keeps it alive, imp using one makes it less fresh (mind.rs), and
//! "again?" in reply to imp's callback makes it join_only. After people's burst of messages
//! settles in a channel where ambient isn't off, the noticer (noticer.rs) looks. Its look is kept
//! for direct replies; its proposal is logged, and acted on only where the channel's mode allows
//! and the manners hold (ambient.rs).

use std::{collections::HashMap, sync::Arc, time::Duration};

use serde_json::json;

use crate::{
    agent::{Agents, now},
    ambient::{self, Initiative, Kind, Mode, Skip},
    app::App,
    db::Message,
    discord::Id,
    memory::{self, Memory, Said},
    mind::{self, Cue, Moment},
    noticer::{self, Action, Noticed, Room},
    text,
};

/// The noticer looks once people's burst has been quiet this long...
const QUIET_MS: i64 = 20_000;
/// ...and at most once per channel in this long.
const LOOK_GAP_MS: i64 = 3 * 60_000;
/// Messages it reads.
const SHOWN: usize = 20;
/// How long a look still informs direct replies.
const LOOK_FRESH_MS: i64 = 30 * 60_000;
/// The most memories in its index, liveliest first.
const INDEX: usize = 120;
/// How long a server's memories are reused for matching messages.
const MEMORIES_MS: i64 = 60_000;
/// Room for the answer, and for a thinking model's thoughts before it.
const MAX_TOKENS: u32 = 2_000;

/// A channel's burst of people's messages: when the last came, whether a look is waiting on it,
/// and when the noticer last looked.
#[derive(Clone, Copy, Debug, Default)]
pub struct Burst {
    last: i64,
    waiting: bool,
    looked: i64,
}

/// How long until the noticer may look: until the burst has been quiet for QUIET_MS and the last
/// look is LOOK_GAP_MS old. Zero or less: now.
fn wait_ms(burst: &Burst, now: i64) -> i64 {
    (burst.last + QUIET_MS - now).max(burst.looked + LOOK_GAP_MS - now)
}

async fn server_memories(app: &App, guild: &str) -> Result<Arc<Vec<Memory>>, String> {
    let at = now();
    if let Some((read, found)) = app.memories.lock().expect("memories lock").get(guild)
        && at - read < MEMORIES_MS
    {
        return Ok(Arc::clone(found));
    }
    let found = Arc::new(app.db().guild_memories(guild).await?);
    app.memories.lock().expect("memories lock").insert(guild.to_owned(), (at, Arc::clone(&found)));
    Ok(found)
}

/// Every message in a server: who used which memory, people tiring of imp's callbacks, and a
/// nudge to the noticer when a person wrote it.
pub async fn on_message(agents: &Arc<Agents>, message: &Message, stickers: &[String]) {
    if let Err(error) = track(agents.app(), message, stickers).await {
        crate::log(json!({ "event": "memory.untracked", "message": message.id, "error": error }));
    }
    if !message.bot {
        wake(agents, message);
    }
}

async fn track(app: &App, message: &Message, stickers: &[String]) -> Result<(), String> {
    let Some(guild) = message.guild_id.as_deref() else { return Ok(()) };
    let me = app.cache().me.map(|id| id.to_string()).unwrap_or_default();
    let mine = !me.is_empty() && message.author_id == me;
    if message.bot && !mine {
        return Ok(());
    }
    let memories = server_memories(app, guild).await?;
    let db = app.db();
    for found in memory::mentioned(&memories, &Said::new(&message.content, stickers)) {
        if !mine {
            db.save_mention(&found.id, &message.channel_id, &message.id, &message.author_id, "said", message.created_at).await?;
        } else if db.save_use(&found.id, &message.channel_id, &message.id, "message", message.created_at).await? {
            crate::log(json!({ "event": "memory.used", "memory": found.id, "channel": message.channel_id, "message": message.id, "how": "message" }));
        }
    }
    // "again?" or "we get it" in reply to imp's callback: imp stops starting that bit.
    if !mine
        && let Some(parent) = &message.reply_to
        && noticer::tired(&message.content)
    {
        for found in db.uses_in(parent).await? {
            tire(app, guild, &found, &message.id).await?;
        }
    }
    Ok(())
}

async fn tire(app: &App, guild: &str, memory: &str, by: &str) -> Result<(), String> {
    if app.db().set_join_only(memory).await? {
        app.memories_changed(guild);
        crate::log(json!({ "event": "memory.tired", "memory": memory, "message": by }));
    }
    Ok(())
}

/// A reaction someone added: imp reacting with a memory's custom emoji uses it; people laughing at
/// imp's callback is a small plus for the bit (never for its freshness), and a 👎 or 😐 on it
/// makes it join_only.
pub async fn on_reaction(app: &App, reaction: &crate::db::Reaction, guild: &str) {
    if let Err(error) = reacted(app, reaction, guild).await {
        crate::log(json!({ "event": "memory.untracked", "message": reaction.message_id, "error": error }));
    }
}

async fn reacted(app: &App, reaction: &crate::db::Reaction, guild: &str) -> Result<(), String> {
    let me = app.cache().me.map(|id| id.to_string()).unwrap_or_default();
    let db = app.db();
    if !me.is_empty() && reaction.user_id == me {
        let Some(memory::Alias::Id(id)) = memory::alias(&reaction.emoji) else { return Ok(()) };
        let memories = server_memories(app, guild).await?;
        for found in memory::with_id(&memories, &id) {
            if db.save_use(&found.id, &reaction.channel_id, &reaction.message_id, "reaction", reaction.at).await? {
                crate::log(
                    json!({ "event": "memory.used", "memory": found.id, "channel": reaction.channel_id, "message": reaction.message_id, "how": "reaction" }),
                );
            }
        }
        return Ok(());
    }
    let used = db.uses_in(&reaction.message_id).await?;
    for found in &used {
        if noticer::tired_reaction(&reaction.emoji) {
            tire(app, guild, found, &reaction.message_id).await?;
        } else if noticer::laugh(&reaction.emoji) {
            db.save_mention(found, &reaction.channel_id, &reaction.message_id, &reaction.user_id, "laugh", reaction.at).await?;
        }
    }
    Ok(())
}

/// Starts the wait for a burst to settle, unless one is already waiting.
fn wake(agents: &Arc<Agents>, message: &Message) {
    let app = agents.app();
    let Ok(channel) = message.channel_id.parse::<Id>() else { return };
    if app.ambient_mode(channel) == Mode::Off || app.config.noticer_model.is_none() {
        return;
    }
    let start = {
        let mut bursts = app.bursts.lock().expect("bursts lock");
        let burst = bursts.entry(message.channel_id.clone()).or_default();
        burst.last = now();
        !std::mem::replace(&mut burst.waiting, true)
    };
    if start {
        let agents = Arc::clone(agents);
        nanocode_executor::spawn(async move { settle(&agents, channel).await });
    }
}

async fn settle(agents: &Arc<Agents>, channel: Id) {
    let key = channel.to_string();
    loop {
        let wait = {
            let mut bursts = agents.app().bursts.lock().expect("bursts lock");
            let burst = bursts.entry(key.clone()).or_default();
            let at = now();
            let wait = wait_ms(burst, at);
            if wait <= 0 {
                burst.waiting = false;
                burst.looked = at;
            }
            wait
        };
        if wait <= 0 {
            break;
        }
        nanocode_executor::sleep(Duration::from_millis(wait as u64)).await;
    }
    if let Err(error) = look(agents, channel).await {
        crate::log(json!({ "event": "noticer.failed", "channel": key, "error": error }));
    }
}

/// The cues a look gives: what people are using is referenced, what the moment echoes is cued.
fn cues_of(noticed: &Noticed) -> HashMap<String, Cue> {
    let mut cues: HashMap<String, Cue> = noticed.cued.iter().cloned().collect();
    cues.extend(noticed.referenced.iter().map(|id| (id.clone(), Cue::Referenced)));
    cues
}

/// One look at a channel: ask the noticer, keep what it saw, log its proposal and maybe act on it.
async fn look(agents: &Arc<Agents>, channel: Id) -> Result<(), String> {
    let app = agents.app();
    let at = now();
    let mode = app.ambient_mode(channel);
    if mode == Mode::Off || app.ambient_paused(channel, at) {
        return Ok(());
    }
    let Some(model) = app.config.noticer_model.clone() else { return Ok(()) };
    let key = channel.to_string();
    let db = app.db();
    let recent = db.recent(&key, None, None, SHOWN).await?;
    let (Some(last), me) = (recent.last(), app.cache().me.map(|id| id.to_string()).unwrap_or_default()) else { return Ok(()) };
    let Some(guild) = last.guild_id.clone() else { return Ok(()) };
    // Only memories this channel may see, and never a sensitive one.
    let mut readable = app.cache().searchable(channel).unwrap_or_default();
    readable.push(key.clone());
    let memories: Vec<Memory> =
        server_memories(app, &guild).await?.iter().filter(|memory| !memory.sensitive && readable.contains(&memory.channel_id)).cloned().collect();
    let activity = db.activity(&memories.iter().map(|memory| memory.id.clone()).collect::<Vec<_>>(), at).await?;
    let none = mind::Activity::default();
    let lively = |memory: &Memory| mind::activation(&activity.get(&memory.id).unwrap_or(&none).heard, at);
    let mut ranked: Vec<&Memory> = memories.iter().collect();
    ranked.sort_by(|a, b| lively(b).total_cmp(&lively(a)).then(b.created_at.cmp(&a.created_at)));
    ranked.truncate(INDEX);
    let index: Vec<String> = ranked.iter().map(|memory| noticer::index_line(memory)).collect();
    let shown: Vec<String> = ranked.iter().map(|memory| memory.id.clone()).collect();
    let due = db.due_loops(&key, at).await?;
    let name = app.cache().my_name.clone();
    let system = noticer::system(&name, &agents.emojis(channel).await);
    let chat = recent.iter().map(|message| text::render(message, "chat")).collect::<Vec<_>>().join("\n");
    let user = noticer::user(at, &index, &due, &chat);
    let reply = crate::llm::ask_on(&app.config, &model, crate::llm::Ask { system: &system, user, max_tokens: MAX_TOKENS, web: None }).await?;
    let loop_ids: Vec<String> = due.iter().map(|(id, _)| id.clone()).collect();
    let people: Vec<String> = recent.iter().filter(|message| !message.bot).map(|message| message.id.clone()).collect();
    let noticed = noticer::parse(&reply.text, &shown, &loop_ids, &people);
    app.noticed.lock().expect("noticed lock").insert(key.clone(), (at, noticed.clone()));

    // What imp's own latest message drew on, by the noticer's reading.
    if let Some(own) = recent.iter().rev().find(|message| message.author_id == me) {
        for memory in &noticed.you_used {
            if db.save_use(memory, &key, &own.id, "noticer", own.created_at).await? {
                crate::log(json!({ "event": "memory.used", "memory": memory, "channel": key, "message": own.id, "how": "noticer" }));
            }
        }
    }
    for each in &noticed.loops {
        db.add_loop(&guild, &key, &each.text, at + (each.due_in_hours * 3_600_000.0) as i64, &each.message_id, at).await?;
    }
    let cues = cues_of(&noticed);
    let in_mind: Vec<String> = mind::sample(&memories, &cues, &activity, Moment::Ambient { open: noticed.room == Room::Open }, at, mind::seed(&last.id))
        .iter()
        .map(|memory| memory.id.clone())
        .collect();
    let proposal = &noticed.proposal;
    crate::log(json!({
        "event": "noticer.proposal",
        "channel": key,
        "mode": mode.as_str(),
        "action": proposal.action.as_str(),
        "reason": proposal.reason,
        "memories": proposal.memories,
        "follow_up": proposal.follow_up,
        "room": noticed.room.as_str(),
        "referenced": noticed.referenced,
        "cued": noticed.cued.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "in_mind": in_mind,
        "loops": noticed.loops.len(),
        "cost": reply.cost,
    }));
    if proposal.action == Action::Silent {
        return Ok(());
    }
    let skip = |skip: Skip, would: Option<&str>| {
        let event = if skip == Skip::Stale { "noticer.stale" } else { "noticer.skipped" };
        crate::log(json!({ "event": event, "channel": key, "message": last.id, "skip": skip.as_str(), "would": would }));
    };
    let plan = match vet(agents, channel, &guild, &noticed, &in_mind, &recent, &me, at).await? {
        Ok(plan) => plan,
        Err(why) => {
            skip(why, None);
            return Ok(());
        }
    };
    // Shadow never acts, and react mode only reacts: what it would have done is logged.
    if !mode.permits(plan.kind) {
        skip(Skip::Mode, Some(plan.kind.as_str()));
        return Ok(());
    }
    let guild_key = guild.clone();
    if !agents.start_chime(&guild_key) {
        skip(Skip::Busy, None);
        return Ok(());
    }
    let acted = act(app, channel, &guild, &plan, proposal, last.created_at, at).await;
    agents.end_chime(&guild_key);
    match acted? {
        Ok(()) => crate::log(
            json!({ "event": "noticer.acted", "channel": key, "message": plan.target.id, "kind": plan.kind.as_str(), "memories": proposal.memories }),
        ),
        Err(why) => skip(why, None),
    }
    Ok(())
}

/// What imp would do: react or speak, on which message.
struct Plan {
    kind: Kind,
    target: Message,
}

/// Checks a proposal against what code enforces: the room, what's in mind, whether imp is already
/// in the conversation, boundaries and the manners (ambient.rs). Reads only, so shadow can run it.
#[allow(clippy::too_many_arguments)]
async fn vet(
    agents: &Agents,
    channel: Id,
    guild: &str,
    noticed: &Noticed,
    in_mind: &[String],
    recent: &[Message],
    me: &str,
    at: i64,
) -> Result<Result<Plan, Skip>, String> {
    let app = agents.app();
    let proposal = &noticed.proposal;
    let kind = match proposal.action {
        Action::React(_) => Kind::React,
        Action::Speak(_) => Kind::Line,
        Action::Silent => return Ok(Err(Skip::Mode)),
    };
    if noticed.room == Room::Serious {
        return Ok(Err(Skip::Serious));
    }
    if !noticer::grounded(proposal, in_mind, &noticed.referenced) {
        return Ok(Err(Skip::NotInMind));
    }
    // imp spoke last, or someone asked imp something since: the conversation already has it.
    let since_mine = recent.iter().rposition(|message| message.author_id == me).map_or(0, |at| at + 1);
    if recent.last().is_some_and(|message| message.author_id == me) || recent[since_mine..].iter().any(|message| agents.was_asked(&message.id)) {
        return Ok(Err(Skip::Engaged));
    }
    let Some(target) = recent.iter().rev().find(|message| !message.bot).cloned() else { return Ok(Err(Skip::Engaged)) };
    let db = app.db();
    let boundaries = db.boundaries(guild, &[], at).await?;
    let blocked = |kind| memory::blocked(&boundaries, &target.author_id, kind, at);
    let held = blocked(memory::Kind::NoUnprompted)
        || match &proposal.action {
            Action::React(_) => blocked(memory::Kind::NoReact),
            Action::Speak(line) => {
                let protected: Vec<(String, String)> = {
                    let cache = app.cache();
                    let found = cache.guild_of(channel);
                    boundaries
                        .iter()
                        .filter(|boundary| boundary.kind == memory::Kind::NoUnprompted)
                        .map(|boundary| {
                            let name = boundary.user_id.parse().ok().and_then(|id| found.and_then(|guild| guild.member_name(id))).unwrap_or_default();
                            (boundary.user_id.clone(), name.to_owned())
                        })
                        .collect()
                };
                ambient::addresses(line, &protected)
            }
            Action::Silent => false,
        };
    if held {
        return Ok(Err(Skip::Boundary));
    }
    let acts = db.chimes_since(guild, at - ambient::DAY_MS).await?;
    let key = channel.to_string();
    let last_line = acts.iter().filter(|act| act.kind == Kind::Line && act.channel == key).map(|act| act.at).max();
    let humans = match last_line {
        Some(line) => Some(db.humans_since(&key, line).await?),
        None => None,
    };
    let emoji = match &proposal.action {
        Action::React(emoji) => emoji.as_str(),
        _ => "",
    };
    Ok(ambient::may_act(kind, &key, &target.author_id, emoji, at, &acts, humans).map(|()| Plan { kind, target }))
}

/// Acts on a vetted plan, unless the moment passed (people kept talking since the look) or the
/// channel was paused meanwhile; then keeps the act and what it drew on.
async fn act(app: &App, channel: Id, guild: &str, plan: &Plan, proposal: &noticer::Proposal, seen: i64, at: i64) -> Result<Result<(), Skip>, String> {
    let key = channel.to_string();
    let db = app.db();
    if app.ambient_paused(channel, now()) {
        return Ok(Err(Skip::Paused));
    }
    let newer = db.recent(&key, Some(seen), None, SHOWN).await?;
    if ambient::stale(seen, &newer) {
        return Ok(Err(Skip::Stale));
    }
    let target: Id = plan.target.id.parse().map_err(|_| "bad message id")?;
    let (emoji, used_in, how) = match &proposal.action {
        Action::React(emoji) => {
            app.rest.react(channel, target, emoji).await.map_err(|error| error.to_string())?;
            (emoji.clone(), plan.target.id.clone(), "reaction")
        }
        Action::Speak(line) => {
            let payload = json!({
                "allowed_mentions": { "parse": [], "replied_user": false },
                "content": text::strip_prompt_tags(line),
                "enforce_nonce": true,
                "message_reference": { "fail_if_not_exists": false, "message_id": plan.target.id },
                "nonce": format!("a{target}"),
            });
            let sent = app.rest.send(channel, &payload, &[]).await.map_err(|error| error.to_string())?;
            (String::new(), sent["id"].as_str().unwrap_or_default().to_owned(), "line")
        }
        Action::Silent => return Ok(Ok(())),
    };
    db.save_chime(guild, &Initiative { channel: key.clone(), kind: plan.kind, user: plan.target.author_id.clone(), emoji, at }).await?;
    if !used_in.is_empty() {
        for memory in &proposal.memories {
            db.save_use(memory, &key, &used_in, how, at).await?;
        }
    }
    if plan.kind == Kind::Line
        && let Some(follow_up) = &proposal.follow_up
    {
        db.close_loop(follow_up).await?;
    }
    Ok(Ok(()))
}

/// What a direct reply's prompt gets about memories (memory.rs): what the message refers to, what
/// people around are referencing by the noticer's last look, and now and then what comes to mind.
/// It reads the last look already kept, so it adds no model call.
pub async fn recall(app: &App, channel: Id, session: &str, asker: &str, said: &[Said], message: &str) -> Option<String> {
    let mut readable = app.cache().searchable(channel).unwrap_or_default();
    readable.push(channel.to_string());
    let replay = app.replay_time(session);
    let at = replay.unwrap_or_else(now);
    let memories = app.db().memories(&readable, replay.map_or(i64::MAX, |at| at + 1)).await.ok()?;
    let found = memory::referenced(&memories, said, asker);
    let mut cues: HashMap<String, Cue> = found.iter().map(|(memory, _)| (memory.id.clone(), Cue::Referenced)).collect();
    // A replay has no look of its own time, so it goes without.
    let look = match replay {
        Some(_) => None,
        None => app.noticed.lock().expect("noticed lock").get(&channel.to_string()).filter(|(when, _)| at - when < LOOK_FRESH_MS).map(|(_, look)| look.clone()),
    };
    let mut around: Vec<&Memory> = Vec::new();
    if let Some(look) = &look {
        for id in &look.referenced {
            if let Some(memory) = memories.iter().find(|memory| memory.id == *id && !memory.sensitive)
                && !cues.contains_key(id)
            {
                around.push(memory);
                cues.insert(id.clone(), Cue::Referenced);
            }
        }
        for (id, cue) in &look.cued {
            cues.entry(id.clone()).or_insert(*cue);
        }
    }
    let cued: Vec<String> = cues.iter().filter(|(_, cue)| **cue != Cue::Referenced).map(|(id, _)| id.clone()).collect();
    let in_mind = match cued.is_empty() {
        true => Vec::new(),
        false => {
            let activity = app.db().activity(&cued, at).await.unwrap_or_default();
            mind::sample(&memories, &cues, &activity, Moment::Reply, at, mind::seed(message))
        }
    };
    if !in_mind.is_empty() {
        crate::log(json!({ "event": "memory.in_mind", "message": message, "memories": in_mind.iter().map(|memory| &memory.id).collect::<Vec<_>>() }));
    }
    memory::references_note(&found, &around, &in_mind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_noticer_waits_for_a_quiet_gap_and_looks_at_most_every_few_minutes() {
        let t = 10 * LOOK_GAP_MS;
        let burst = Burst { last: t, waiting: true, looked: 0 };
        assert_eq!(wait_ms(&burst, t), QUIET_MS);
        assert!(wait_ms(&burst, t + QUIET_MS) <= 0);
        // A look a minute ago: wait for the gap even when the burst is quiet.
        let recent = Burst { looked: t + QUIET_MS - 60_000, ..burst };
        assert_eq!(wait_ms(&recent, t + QUIET_MS), LOOK_GAP_MS - 60_000);
    }

    #[test]
    fn a_look_turns_into_cues_with_references_winning() {
        let noticed = Noticed { referenced: vec!["1".into()], cued: vec![("1".into(), Cue::Weak), ("2".into(), Cue::Strong)], ..Noticed::default() };
        let cues = cues_of(&noticed);
        assert_eq!(cues.get("1"), Some(&Cue::Referenced));
        assert_eq!(cues.get("2"), Some(&Cue::Strong));
    }
}
