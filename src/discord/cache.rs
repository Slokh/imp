use std::collections::{HashMap, HashSet};

use serde_json::Value;
use twilight_model::{
    channel::{
        Channel, ChannelType, Message,
        message::{Embed, MessageReferenceType, sticker::StickerFormatType},
        permission_overwrite::{PermissionOverwrite, PermissionOverwriteType},
    },
    gateway::{event::DispatchEvent, payload::incoming::GuildCreate},
    guild::{Member, Permissions, Role},
    id::{
        Id as TwilightId,
        marker::{GuildMarker, RoleMarker, UserMarker},
    },
    user::User,
};
use twilight_util::permission_calculator::PermissionCalculator;

use super::Id;
use crate::db;

const READABLE: Permissions = Permissions::VIEW_CHANNEL.union(Permissions::READ_MESSAGE_HISTORY);

/// The channels everyone who can read a channel can also read, all in its server: what a reply there may draw on.
/// Only the cache makes one, so a lookup that takes a Readable can't be handed any other list.
/// It always holds the channel it was made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readable {
    guild: String,
    channels: Vec<String>,
}

impl Readable {
    fn only(guild: Option<&Guild>, channel: Id) -> Self {
        Self { guild: guild.map(|guild| guild.id.to_string()).unwrap_or_default(), channels: vec![channel.to_string()] }
    }

    #[cfg(test)]
    pub fn of(channels: &[&str]) -> Self {
        Self { guild: "g1".into(), channels: channels.iter().map(|&id| id.to_owned()).collect() }
    }

    #[cfg(test)]
    pub fn within(self, guild: &str) -> Self {
        Self { guild: guild.into(), ..self }
    }

    /// The server they are in; empty when imp doesn't know the channel.
    pub fn guild(&self) -> &str {
        &self.guild
    }

    pub fn contains(&self, channel: &str) -> bool {
        self.channels.iter().any(|id| id == channel)
    }

    /// Just this channel when it is readable, else nothing.
    pub fn narrow(mut self, channel: Id) -> Self {
        let channel = channel.to_string();
        self.channels.retain(|id| *id == channel);
        self
    }

    pub fn ids(&self) -> &[String] {
        &self.channels
    }
}

#[derive(Default)]
pub struct Cache {
    pub me: Option<Id>,
    pub application: Option<Id>,
    pub my_name: String,
    guilds: HashMap<Id, Guild>,
    channel_guild: HashMap<Id, Id>,
}

pub struct Guild {
    pub id: Id,
    pub name: String,
    pub icon: Option<String>,
    pub emojis: Vec<String>,
    owner: Id,
    /// Where Discord says who joined, if the server picked a channel for that.
    system: Option<Id>,
    roles: HashMap<Id, Role>,
    channels: HashMap<Id, Channel>,
    members: HashMap<Id, Person>,
    /// Every member chunk asked for on GUILD_CREATE has arrived. Until then the
    /// member list is partial, so no channel's audience can be known.
    members_ready: bool,
}

#[derive(Clone)]
struct Person {
    name: String,
    roles: Vec<Id>,
    username: String,
}

impl Cache {
    pub fn apply(&mut self, event: &DispatchEvent) -> Option<Id> {
        match event {
            DispatchEvent::Ready(ready) => {
                self.me = Some(ready.user.id.get());
                self.application = Some(ready.application.id.get());
                self.my_name = ready.user.name.clone();
            }
            DispatchEvent::GuildCreate(created) => {
                if let GuildCreate::Available(guild) = created.as_ref() {
                    let id = guild.id.get();
                    let mut cached = Guild {
                        id,
                        name: guild.name.clone(),
                        icon: guild.icon.map(|hash| hash.to_string()),
                        emojis: emojis(&guild.emojis),
                        owner: guild.owner_id.get(),
                        system: guild.system_channel_id.map(|id| id.get()),
                        roles: guild.roles.iter().map(|role| (role.id.get(), role.clone())).collect(),
                        channels: HashMap::new(),
                        members: HashMap::new(),
                        members_ready: false,
                    };
                    for member in &guild.members {
                        cached.members.insert(member.user.id.get(), person(member));
                    }
                    self.guilds.insert(id, cached);
                    for channel in guild.channels.iter().chain(guild.threads.iter()) {
                        self.put_channel(id, channel.clone());
                    }
                    return Some(id);
                }
            }
            DispatchEvent::GuildUpdate(update) => {
                if let Some(guild) = self.guilds.get_mut(&update.id.get()) {
                    guild.name.clone_from(&update.name);
                    guild.icon = update.icon.map(|hash| hash.to_string());
                    guild.owner = update.owner_id.get();
                    guild.system = update.system_channel_id.map(|id| id.get());
                }
            }
            DispatchEvent::GuildEmojisUpdate(update) => {
                if let Some(guild) = self.guilds.get_mut(&update.guild_id.get()) {
                    guild.emojis = emojis(&update.emojis);
                }
            }
            DispatchEvent::GuildDelete(deleted) => {
                let id = deleted.id.get();
                self.guilds.remove(&id);
                self.channel_guild.retain(|_, guild| *guild != id);
            }
            DispatchEvent::ChannelCreate(channel) => self.put_any(&channel.0),
            DispatchEvent::ChannelUpdate(channel) => self.put_any(&channel.0),
            DispatchEvent::ThreadCreate(channel) => self.put_any(&channel.0),
            DispatchEvent::ThreadUpdate(channel) => self.put_any(&channel.0),
            DispatchEvent::ChannelDelete(channel) => self.remove_channel(channel.0.id.get()),
            DispatchEvent::ThreadDelete(thread) => self.remove_channel(thread.id.get()),
            DispatchEvent::ThreadListSync(sync) => {
                for thread in &sync.threads {
                    self.put_channel(sync.guild_id.get(), thread.clone());
                }
            }
            DispatchEvent::RoleCreate(role) => self.put_role(role.guild_id, &role.role),
            DispatchEvent::RoleUpdate(role) => self.put_role(role.guild_id, &role.role),
            DispatchEvent::RoleDelete(role) => {
                if let Some(guild) = self.guilds.get_mut(&role.guild_id.get()) {
                    guild.roles.remove(&role.role_id.get());
                }
            }
            DispatchEvent::MemberAdd(member) => self.put_member(member.guild_id, &member.member),
            DispatchEvent::MemberUpdate(update) => {
                if let Some(guild) = self.guilds.get_mut(&update.guild_id.get()) {
                    guild.members.insert(
                        update.user.id.get(),
                        Person {
                            name: update.nick.clone().unwrap_or_else(|| user_name(&update.user)),
                            roles: update.roles.iter().map(|role| role.get()).collect(),
                            username: update.user.name.clone(),
                        },
                    );
                }
            }
            DispatchEvent::MemberRemove(removed) => {
                if let Some(guild) = self.guilds.get_mut(&removed.guild_id.get()) {
                    guild.members.remove(&removed.user.id.get());
                }
            }
            DispatchEvent::MemberChunk(chunk) => {
                for member in &chunk.members {
                    self.put_member(chunk.guild_id, member);
                }
                if chunk.chunk_index + 1 >= chunk.chunk_count
                    && let Some(guild) = self.guilds.get_mut(&chunk.guild_id.get())
                {
                    guild.members_ready = true;
                }
            }
            _ => {}
        }
        None
    }

    pub fn put_any(&mut self, channel: &Channel) {
        if let Some(guild) = channel.guild_id {
            self.put_channel(guild.get(), channel.clone());
        }
    }

    fn put_channel(&mut self, guild_id: Id, channel: Channel) {
        let id = channel.id.get();
        if let Some(guild) = self.guilds.get_mut(&guild_id) {
            guild.channels.insert(id, channel);
            self.channel_guild.insert(id, guild_id);
        }
    }

    fn remove_channel(&mut self, id: Id) {
        if let Some(guild) = self.channel_guild.remove(&id).and_then(|guild| self.guilds.get_mut(&guild)) {
            guild.channels.remove(&id);
        }
    }

    fn put_role(&mut self, guild_id: TwilightId<GuildMarker>, role: &Role) {
        if let Some(guild) = self.guilds.get_mut(&guild_id.get()) {
            guild.roles.insert(role.id.get(), role.clone());
        }
    }

    fn put_member(&mut self, guild_id: TwilightId<GuildMarker>, member: &Member) {
        if let Some(guild) = self.guilds.get_mut(&guild_id.get()) {
            guild.members.insert(member.user.id.get(), person(member));
        }
    }

    pub fn guild_of(&self, channel_id: Id) -> Option<&Guild> {
        self.channel_guild.get(&channel_id).and_then(|guild| self.guilds.get(guild))
    }

    pub fn guild(&self, id: Id) -> Option<&Guild> {
        self.guilds.get(&id)
    }

    /// A person addressed imp: they mentioned it, mentioned its own bot role (the
    /// role Discord manages for it, which shares its name), or replied to it.
    pub fn addresses_me(&self, message: &Message) -> bool {
        let Some(me) = self.me else { return false };
        if message.author.bot {
            return false;
        }
        let my_role = |role: &TwilightId<RoleMarker>| {
            message
                .guild_id
                .and_then(|guild| self.guilds.get(&guild.get()))
                .and_then(|guild| guild.roles.get(&role.get()))
                .and_then(|role| role.tags.as_ref())
                .and_then(|tags| tags.bot_id)
                .is_some_and(|bot| bot.get() == me)
        };
        message.mentions.iter().any(|user| user.id.get() == me)
            || message.mention_roles.iter().any(my_role)
            || message.referenced_message.as_ref().is_some_and(|parent| parent.author.id.get() == me)
    }

    pub fn convert(&self, message: &Message) -> db::Message {
        // Messages read over REST don't name their server.
        let guild_id = message.guild_id.map(|id| id.get()).or_else(|| self.channel_guild.get(&message.channel_id.get()).copied());
        let guild = guild_id.and_then(|id| self.guilds.get(&id));
        let author_name = message
            .member
            .as_ref()
            .and_then(|member| member.nick.clone())
            .or_else(|| guild.and_then(|guild| guild.members.get(&message.author.id.get())).map(|person| person.name.clone()))
            .unwrap_or_else(|| user_name(&message.author));

        let forwarded = forwarded(message);
        let mut content = with_previews(self.clean(guild, message, &message.content), &message.embeds);
        for snapshot in &forwarded {
            let text = with_previews(self.clean(guild, message, &snapshot.content), &snapshot.embeds);
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(&format!("[forwarded message] {text}"));
        }

        db::Message {
            attachments: message
                .attachments
                .iter()
                .map(|file| db::Attachment { kind: file.content_type.clone(), name: file.filename.clone(), size: file.size, url: file.url.clone() })
                .chain(forwarded.iter().flat_map(|snapshot| snapshot.attachments.iter().cloned()))
                .collect(),
            author_id: message.author.id.to_string(),
            author_name,
            bot: message.author.bot,
            channel_id: message.channel_id.to_string(),
            content,
            created_at: message.timestamp.as_micros() / 1000,
            guild_id: guild_id.map(|id| id.to_string()).unwrap_or_default(),
            id: message.id.to_string(),
            reply_to: message
                .reference
                .as_ref()
                .filter(|reference| reference.kind == MessageReferenceType::Default)
                .and_then(|reference| reference.message_id)
                .map(|id| id.to_string()),
        }
    }

    fn clean(&self, guild: Option<&Guild>, message: &Message, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('<') {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            let Some(end) = rest.find('>') else { break };
            let token = &rest[1..end];
            let replaced = mention(token).and_then(|(kind, id)| match kind {
                '@' => message
                    .mentions
                    .iter()
                    .find(|user| user.id.get() == id)
                    .map(|user| user.member.as_ref().and_then(|member| member.nick.clone()).unwrap_or_else(|| user.name.clone()))
                    .or_else(|| guild.and_then(|guild| guild.members.get(&id)).map(|person| person.name.clone()))
                    .map(|name| format!("@{name}")),
                '#' => guild.and_then(|guild| guild.channels.get(&id)).and_then(|channel| channel.name.clone()).map(|name| format!("#{name}")),
                '&' => guild.and_then(|guild| guild.roles.get(&id)).map(|role| format!("@{}", role.name)),
                _ => None,
            });
            match replaced {
                Some(text) => {
                    out.push_str(&text);
                    rest = &rest[end + 1..];
                }
                None => {
                    out.push('<');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// Whether this person may create server events (Create Events counts as Manage Events, see gateway.rs).
    pub fn can_make_events(&self, guild: &Guild, channel_id: Id, user_id: Id) -> bool {
        self.allows(guild, channel_id, user_id, Permissions::MANAGE_EVENTS)
    }

    pub fn can_read(&self, guild: &Guild, channel_id: Id, user_id: Id) -> bool {
        self.allows(guild, channel_id, user_id, READABLE)
    }

    /// Whether this person can post in the channel; a thread takes its own send permission.
    pub fn can_post(&self, guild: &Guild, channel_id: Id, user_id: Id) -> bool {
        let send = match guild.channels.get(&channel_id) {
            Some(channel) if is_thread(channel.kind) => Permissions::SEND_MESSAGES_IN_THREADS,
            _ => Permissions::SEND_MESSAGES,
        };
        self.allows(guild, channel_id, user_id, Permissions::VIEW_CHANNEL | send)
    }

    /// Whether imp is sure it can't post in a channel. One it doesn't know yet is not.
    pub fn muted(&self, channel_id: Id) -> bool {
        let Some((guild, me)) = self.guild_of(channel_id).zip(self.me) else { return false };
        let parent = guild.channels.get(&channel_id).filter(|channel| is_thread(channel.kind)).map(|thread| thread.parent_id);
        let placed = parent.is_none_or(|parent| parent.is_some_and(|parent| guild.channels.contains_key(&parent.get())));
        placed && guild.members.contains_key(&me) && !self.can_post(guild, channel_id, me)
    }

    /// Where imp introduces itself: the channel Discord says who joined in, or else the text channel the most people
    /// read, the oldest of several. None when it can't post in any.
    pub fn hello_channel(&self, guild: Id) -> Option<Id> {
        let (me, guild) = (self.me?, self.guilds.get(&guild)?);
        if let Some(system) = guild.system.filter(|id| self.can_post(guild, *id, me)) {
            return Some(system);
        }
        let texts = guild.channels.values().filter(|channel| channel.kind == ChannelType::GuildText).map(|channel| channel.id.get());
        let readers = |id: Id| guild.members.keys().filter(|member| self.can_read(guild, id, **member)).count();
        texts.filter(|id| self.can_post(guild, *id, me)).max_by_key(|id| (readers(*id), std::cmp::Reverse(*id)))
    }

    /// Whether this person can delete others' messages in the channel.
    pub fn can_moderate(&self, guild: &Guild, channel_id: Id, user_id: Id) -> bool {
        self.allows(guild, channel_id, user_id, Permissions::VIEW_CHANNEL | Permissions::MANAGE_MESSAGES)
    }

    fn allows(&self, guild: &Guild, channel_id: Id, user_id: Id, wanted: Permissions) -> bool {
        let Some(person) = guild.members.get(&user_id) else { return false };
        Self::with_roles(guild, channel_id, user_id, &person.roles, wanted)
    }

    /// Catalogs cannot infer private thread membership from parent permissions.
    pub fn can_discover(&self, guild: &Guild, channel_id: Id, user: Id, live_roles: Option<&[Id]>) -> bool {
        let Some(channel) = guild.channels.get(&channel_id) else { return false };
        if channel.kind == ChannelType::PrivateThread {
            return false;
        }
        match live_roles {
            Some(roles) => Self::with_roles(guild, channel_id, user, roles, READABLE),
            None => self.can_read(guild, channel_id, user),
        }
    }

    fn with_roles(guild: &Guild, channel_id: Id, user_id: Id, user_roles: &[Id], wanted: Permissions) -> bool {
        let Some(channel) = guild.channels.get(&channel_id) else { return false };
        // A thread is as open as its channel, so once that is deleted nobody can be said to read it.
        let base = match is_thread(channel.kind) {
            true => channel.parent_id.and_then(|parent| guild.channels.get(&parent.get())),
            false => Some(channel),
        };
        let Some(base) = base else { return false };

        let everyone = guild.roles.get(&guild.id).map_or(Permissions::empty(), |role| role.permissions);
        let roles: Vec<(TwilightId<RoleMarker>, Permissions)> =
            user_roles.iter().filter_map(|role| guild.roles.get(role)).map(|role| (role.id, role.permissions)).collect();
        let overwrites: &[PermissionOverwrite] = base.permission_overwrites.as_deref().unwrap_or(&[]);
        // The calculator drops every text permission from a voice channel, so its chat is worked out as
        // a kind that keeps them all. Discord shows that chat only to people who can connect.
        let (kind, wanted) = match base.kind {
            ChannelType::GuildVoice | ChannelType::GuildStageVoice if wanted != Permissions::VIEW_CHANNEL => {
                (ChannelType::GuildCategory, wanted | Permissions::CONNECT)
            }
            kind => (kind, wanted),
        };
        PermissionCalculator::new(TwilightId::<GuildMarker>::new(guild.id), TwilightId::<UserMarker>::new(user_id), everyone, &roles)
            .owner_id(TwilightId::new(guild.owner))
            .in_channel(kind, overwrites)
            .contains(wanted)
    }

    /// The channels a reply in `from` may draw on. While the member list loads that is only
    /// `from` itself; searchable says when the full answer is known.
    pub fn readable(&self, from: Id) -> Readable {
        self.searchable(from).unwrap_or_else(|| Readable::only(self.guild_of(from), from))
    }

    /// The channels everyone who can read `from` can also read, or None while the
    /// member list is still loading and the audience can't be known yet.
    pub fn searchable(&self, from: Id) -> Option<Readable> {
        let Some(guild) = self.guild_of(from) else { return Some(Readable::only(None, from)) };
        let audience = self.audience(guild, from)?;
        // Nobody seems to see a channel deleted while imp answers in it, which doesn't open the others.
        if audience.is_empty() {
            return Some(Readable::only(Some(guild), from));
        }
        let mut ids = vec![from.to_string()];
        for channel in guild.channels.values() {
            let id = channel.id.get();
            if id == from || !is_text(channel.kind) || channel.kind == ChannelType::PrivateThread {
                continue;
            }
            if audience.iter().all(|member| self.can_read(guild, id, *member)) {
                ids.push(id.to_string());
            }
        }
        Some(Readable { guild: guild.id.to_string(), channels: ids })
    }

    /// Whether everyone who sees `from` can see that `channel` exists.
    pub fn shows(&self, from: Id, channel: Id) -> bool {
        let Some(guild) = self.guild_of(from) else { return false };
        let audience = self.audience(guild, from).unwrap_or_default();
        from == channel || (!audience.is_empty() && audience.iter().all(|member| self.allows(guild, channel, *member, Permissions::VIEW_CHANNEL)))
    }

    /// Who sees what imp posts in a channel, or None while the member list is still loading. That takes no permission to
    /// read its history: new messages reach everyone who sees the channel.
    fn audience(&self, guild: &Guild, from: Id) -> Option<Vec<Id>> {
        if !guild.members_ready {
            return None;
        }
        // A voice channel's chat shows only to people who can connect.
        let sees = match guild.channels.get(&from).map(|channel| channel.kind) {
            Some(ChannelType::GuildVoice | ChannelType::GuildStageVoice) => Permissions::VIEW_CHANNEL | Permissions::CONNECT,
            _ => Permissions::VIEW_CHANNEL,
        };
        // Members with the same roles read the same channels, unless a channel names
        // them in an overwrite or they own the server, so one of each role set will do.
        let personal: HashSet<Id> = guild
            .channels
            .values()
            .flat_map(|channel| channel.permission_overwrites.iter().flatten())
            .filter(|overwrite| overwrite.kind == PermissionOverwriteType::Member)
            .map(|overwrite| overwrite.id.get())
            .collect();
        let mut role_sets = HashSet::new();
        let members = guild.members.iter().filter(|(id, person)| {
            if **id == guild.owner || personal.contains(*id) {
                return true;
            }
            let mut roles = person.roles.clone();
            roles.sort_unstable();
            role_sets.insert(roles)
        });
        Some(members.map(|(id, _)| *id).filter(|member| self.allows(guild, from, *member, sees)).collect())
    }

    /// The server where an event may change which channels imp can read.
    pub fn access_changed(&self, event: &DispatchEvent) -> Option<Id> {
        match event {
            DispatchEvent::ChannelCreate(channel) => channel.0.guild_id.map(|guild| guild.get()),
            DispatchEvent::ChannelUpdate(channel) => channel.0.guild_id.map(|guild| guild.get()),
            DispatchEvent::RoleUpdate(role) => Some(role.guild_id.get()),
            DispatchEvent::MemberUpdate(member) if Some(member.user.id.get()) == self.me => Some(member.guild_id.get()),
            _ => None,
        }
    }

    /// Every channel imp can read in a server, those that only hold threads too.
    pub fn open_to_me(&self, guild: Id) -> HashSet<Id> {
        let channels = self.guilds.get(&guild).map(|guild| self.readable_by_me(guild)).unwrap_or_default();
        channels.into_iter().chain(self.thread_parents(guild)).collect()
    }

    /// Channels imp can read that hold threads (text, announcement, forum and media).
    pub fn thread_parents(&self, guild: Id) -> Vec<Id> {
        let (Some(me), Some(guild)) = (self.me, self.guilds.get(&guild)) else { return Vec::new() };
        guild.channels.keys().copied().filter(|id| guild.is_parent(*id) && self.can_read(guild, *id, me)).collect()
    }

    pub fn readable_by_me(&self, guild: &Guild) -> Vec<Id> {
        let Some(me) = self.me else { return Vec::new() };
        guild
            .channels
            .values()
            .filter(|channel| is_text(channel.kind) && channel.kind != ChannelType::PrivateThread)
            .map(|channel| channel.id.get())
            .filter(|id| self.can_read(guild, *id, me))
            .collect()
    }
}

pub struct ChannelRow {
    pub guild: String,
    pub id: String,
    pub kind: String,
    pub name: String,
    pub parent: Option<String>,
}

impl Cache {
    pub fn channel_rows(&self, guild: Id, only: Option<&[Id]>) -> Vec<ChannelRow> {
        let Some(found) = self.guilds.get(&guild) else { return Vec::new() };
        found
            .channels
            .values()
            .filter(|channel| only.is_none_or(|ids| ids.contains(&channel.id.get())))
            .map(|channel| ChannelRow {
                guild: guild.to_string(),
                id: channel.id.to_string(),
                kind: kind_name(channel.kind).to_owned(),
                name: channel.name.clone().unwrap_or_default(),
                parent: channel.parent_id.map(|parent| parent.to_string()),
            })
            .collect()
    }
}

fn kind_name(kind: ChannelType) -> &'static str {
    match kind {
        ChannelType::GuildText => "text",
        ChannelType::GuildVoice => "voice",
        ChannelType::GuildCategory => "category",
        ChannelType::GuildAnnouncement => "announcement",
        ChannelType::AnnouncementThread | ChannelType::PublicThread => "thread",
        ChannelType::PrivateThread => "private_thread",
        ChannelType::GuildStageVoice => "stage",
        ChannelType::GuildForum => "forum",
        ChannelType::GuildMedia => "media",
        _ => "other",
    }
}

fn emojis(list: &[twilight_model::guild::Emoji]) -> Vec<String> {
    list.iter().filter(|emoji| emoji.available).map(|emoji| format!("<{}:{}:{}>", if emoji.animated { "a" } else { "" }, emoji.name, emoji.id)).collect()
}

/// A file a message carries: an attachment (its own or one in a message it forwards),
/// or a custom emoji or sticker in it, which Discord serves as an image.
pub struct Carried {
    pub name: String,
    pub url: String,
}

/// Custom emojis beyond this many in one message are left out.
const CARRIED_EMOJIS: usize = 8;

pub fn carried(message: &Message) -> Vec<Carried> {
    let mut files: Vec<Carried> = message.attachments.iter().map(|file| Carried { name: file.filename.clone(), url: file.url.clone() }).collect();
    files.extend(forwarded(message).into_iter().flat_map(|snapshot| snapshot.attachments).map(|file| Carried { name: file.name, url: file.url }));
    for (name, id) in custom_emojis(&message.content).into_iter().take(CARRIED_EMOJIS) {
        files.push(Carried { name: format!("emoji-{name}.png"), url: format!("https://cdn.discordapp.com/emojis/{id}.png") });
    }
    for sticker in &message.sticker_items {
        let extension = match sticker.format_type {
            StickerFormatType::Png | StickerFormatType::Apng => "png",
            StickerFormatType::Gif => "gif",
            _ => continue,
        };
        let name: String = sticker.name.chars().map(|character| if character.is_ascii_alphanumeric() { character } else { '_' }).take(40).collect();
        files.push(Carried { name: format!("sticker-{name}.{extension}"), url: format!("https://media.discordapp.net/stickers/{}.{extension}", sticker.id) });
    }
    files
}

/// The custom emojis written in a message, as (name, id), each once. Animated ones
/// come as their first frame.
fn custom_emojis(content: &str) -> Vec<(String, u64)> {
    let mut found: Vec<(String, u64)> = Vec::new();
    for piece in content.split('<').skip(1) {
        let Some((token, _)) = piece.split_once('>') else { continue };
        let Some(rest) = token.strip_prefix("a:").or_else(|| token.strip_prefix(':')) else { continue };
        let Some((name, id)) = rest.split_once(':') else { continue };
        let Ok(id) = id.parse::<u64>() else { continue };
        let valid = !name.is_empty() && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_');
        if valid && !found.iter().any(|(_, seen)| *seen == id) {
            found.push((name.to_owned(), id));
        }
    }
    found
}

/// A member's picture: their server avatar, else their own, else Discord's default.
pub fn avatar_url(guild: Id, member: &serde_json::Value) -> Option<String> {
    let user = &member["user"];
    let id = user["id"].as_str()?;
    Some(match (member["avatar"].as_str(), user["avatar"].as_str()) {
        (Some(hash), _) => format!("https://cdn.discordapp.com/guilds/{guild}/users/{id}/avatars/{hash}.png?size=1024"),
        (None, Some(hash)) => format!("https://cdn.discordapp.com/avatars/{id}/{hash}.png?size=1024"),
        (None, None) => format!("https://cdn.discordapp.com/embed/avatars/{}.png", (id.parse::<u64>().ok()? >> 22) % 6),
    })
}

/// A message someone forwarded: Discord sends its words and files, not who wrote it.
struct Forwarded {
    content: String,
    embeds: Vec<Embed>,
    attachments: Vec<db::Attachment>,
}

/// twilight keeps a snapshot's fields to itself, so they're read from its JSON.
fn forwarded(message: &Message) -> Vec<Forwarded> {
    let read = |snapshot| {
        let mut snapshot: Value = serde_json::to_value(snapshot).ok()?;
        let message = &mut snapshot["message"];
        let file = |file: &Value| {
            Some(db::Attachment {
                kind: file["content_type"].as_str().map(str::to_owned),
                name: file["filename"].as_str()?.to_owned(),
                size: file["size"].as_u64().unwrap_or(0),
                url: file["url"].as_str()?.to_owned(),
            })
        };
        Some(Forwarded {
            content: message["content"].as_str().unwrap_or_default().to_owned(),
            attachments: message["attachments"].as_array().into_iter().flatten().filter_map(file).collect(),
            embeds: serde_json::from_value(message["embeds"].take()).unwrap_or_default(),
        })
    };
    message.message_snapshots.iter().filter_map(read).collect()
}

fn with_previews(mut content: String, embeds: &[Embed]) -> String {
    for embed in embeds {
        let parts: Vec<&str> = [embed.title.as_deref(), embed.description.as_deref()].into_iter().flatten().filter(|part| !part.trim().is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&format!("[link preview: {}]", parts.join(" — ")));
    }
    content
}

impl Guild {
    /// A channel that can hold threads.
    pub fn is_parent(&self, id: Id) -> bool {
        self.channels.get(&id).is_some_and(|channel| {
            matches!(channel.kind, ChannelType::GuildText | ChannelType::GuildAnnouncement | ChannelType::GuildForum | ChannelType::GuildMedia)
        })
    }

    pub fn member_name(&self, id: Id) -> Option<&str> {
        self.members.get(&id).map(|person| person.name.as_str())
    }

    /// Whether someone runs this server: they own it, or a role of theirs has Administrator or Manage Server.
    pub fn managed_by(&self, user: Id) -> bool {
        let manages = |role: &Id| self.roles.get(role).is_some_and(|role| role.permissions.intersects(Permissions::ADMINISTRATOR | Permissions::MANAGE_GUILD));
        self.owner == user || self.members.get(&user).is_some_and(|person| manages(&self.id) || person.roles.iter().any(manages))
    }

    pub fn has_role(&self, user: Id, role: Id) -> bool {
        self.members.get(&user).is_some_and(|person| person.roles.contains(&role))
    }

    pub fn role_name(&self, id: Id) -> Option<&str> {
        self.roles.get(&id).map(|role| role.name.as_str())
    }

    /// The one role someone means by its name, @mention or id. Discord gives everyone a role with the server's id.
    pub fn find_role(&self, reference: &str) -> Result<(Id, String), String> {
        let wanted = reference.trim().trim_start_matches("<@&").trim_end_matches('>').trim_start_matches('@').to_lowercase();
        let mut found = self.roles.values().filter(|role| role.id.to_string() == wanted || role.name.trim_start_matches('@').to_lowercase() == wanted);
        match (found.next(), found.next()) {
            (Some(role), None) if role.id.get() == self.id => Err("That's everyone. Pick another role".into()),
            (Some(role), None) => Ok((role.id.get(), role.name.clone())),
            (None, _) => Err(format!("No role is called {reference}")),
            _ => Err(format!("More than one role is called {reference}; give its id")),
        }
    }

    pub fn channel_name(&self, id: Id) -> Option<&str> {
        self.channels.get(&id).and_then(|channel| channel.name.as_deref())
    }

    /// A channel's kind and name, such as to tell a voice channel from a text one.
    pub fn channel_info(&self, id: Id) -> Option<(ChannelType, String)> {
        self.channels.get(&id).map(|channel| (channel.kind, channel.name.clone().unwrap_or_default()))
    }

    pub fn find_channel(&self, reference: &str) -> Option<Id> {
        let wanted = reference.trim().trim_start_matches("<#").trim_end_matches('>').trim_start_matches('#').to_lowercase();
        self.channels
            .values()
            .find(|channel| channel.id.to_string() == wanted || channel.name.as_deref().is_some_and(|name| name.to_lowercase() == wanted))
            .map(|channel| channel.id.get())
    }

    pub fn find_members(&self, reference: &str) -> Vec<String> {
        let wanted = reference.trim().trim_start_matches("<@").trim_start_matches('!').trim_end_matches('>').trim_start_matches('@').to_lowercase();
        self.members
            .iter()
            .filter(|(id, person)| id.to_string() == wanted || person.username.to_lowercase() == wanted || person.name.to_lowercase().contains(&wanted))
            .map(|(id, _)| id.to_string())
            .collect()
    }
}

pub fn is_thread(kind: ChannelType) -> bool {
    matches!(kind, ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::AnnouncementThread)
}

pub fn is_text(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::GuildText
            | ChannelType::GuildAnnouncement
            | ChannelType::GuildVoice
            | ChannelType::GuildStageVoice
            | ChannelType::PublicThread
            | ChannelType::PrivateThread
            | ChannelType::AnnouncementThread
    )
}

fn mention(token: &str) -> Option<(char, Id)> {
    let (kind, id) = if let Some(id) = token.strip_prefix("@&") {
        ('&', id)
    } else if let Some(id) = token.strip_prefix("@!") {
        ('@', id)
    } else if let Some(id) = token.strip_prefix('@') {
        ('@', id)
    } else {
        ('#', token.strip_prefix('#')?)
    };
    id.parse().ok().map(|id| (kind, id))
}

fn person(member: &Member) -> Person {
    Person {
        name: member.nick.clone().unwrap_or_else(|| user_name(&member.user)),
        roles: member.roles.iter().map(|role| role.get()).collect(),
        username: member.user.name.clone(),
    }
}

fn user_name(user: &User) -> String {
    user.global_name.clone().unwrap_or_else(|| user.name.clone())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const GUILD: Id = 1;
    const GENERAL: Id = 10;
    const MODS: Id = 11;
    const MOD_ROLE: Id = 2;

    fn role(id: Id, permissions: Permissions) -> Role {
        serde_json::from_value(json!({
            "id": id.to_string(), "name": "r", "color": 0, "hoist": false, "managed": false,
            "mentionable": false, "permissions": permissions.bits().to_string(), "position": 0, "flags": 0,
        }))
        .unwrap()
    }

    fn channel(id: Id, name: &str, hidden_from_everyone_but: Option<Id>) -> Channel {
        let overwrites = match hidden_from_everyone_but {
            None => json!([]),
            Some(role) => json!([
                { "id": GUILD.to_string(), "type": 0, "allow": "0", "deny": Permissions::VIEW_CHANNEL.bits().to_string() },
                { "id": role.to_string(), "type": 0, "allow": Permissions::VIEW_CHANNEL.bits().to_string(), "deny": "0" },
            ]),
        };
        serde_json::from_value(json!({ "id": id.to_string(), "type": 0, "name": name, "guild_id": GUILD.to_string(), "permission_overwrites": overwrites }))
            .unwrap()
    }

    fn cache(members_ready: bool) -> Cache {
        let member = |roles: Vec<Id>| Person { name: "m".into(), roles, username: "m".into() };
        let guild = Guild {
            id: GUILD,
            name: "server".into(),
            icon: None,
            emojis: Vec::new(),
            owner: 99,
            system: None,
            roles: HashMap::from([(GUILD, role(GUILD, READABLE)), (MOD_ROLE, role(MOD_ROLE, Permissions::empty()))]),
            channels: HashMap::from([(GENERAL, channel(GENERAL, "general", None)), (MODS, channel(MODS, "mods", Some(MOD_ROLE)))]),
            members: (100..200).map(|id| (id, member(Vec::new()))).chain([(5, member(vec![MOD_ROLE])), (6, member(vec![MOD_ROLE]))]).collect(),
            members_ready,
        };
        Cache {
            me: Some(5),
            application: None,
            my_name: "imp".into(),
            guilds: HashMap::from([(GUILD, guild)]),
            channel_guild: HashMap::from([(GENERAL, GUILD), (MODS, GUILD)]),
        }
    }

    #[test]
    fn a_voice_channels_chat_is_open_to_whoever_can_connect() {
        for kind in [ChannelType::GuildVoice, ChannelType::GuildStageVoice] {
            let mut cache = cache(true);
            let guild = cache.guilds.get_mut(&GUILD).unwrap();
            guild.channels.get_mut(&MODS).unwrap().kind = kind;
            guild.roles.insert(GUILD, role(GUILD, READABLE | Permissions::SEND_MESSAGES));
            let guild = cache.guild(GUILD).unwrap();
            assert!(!cache.can_read(guild, MODS, 5), "seeing the channel is not enough");

            let guild = cache.guilds.get_mut(&GUILD).unwrap();
            guild.roles.insert(MOD_ROLE, role(MOD_ROLE, Permissions::CONNECT));
            let guild = cache.guild(GUILD).unwrap();
            assert!(cache.can_read(guild, MODS, 5) && cache.can_post(guild, MODS, 5));
            assert!(!cache.can_read(guild, MODS, 100), "hidden from everyone else");
            assert!(cache.readable_by_me(guild).contains(&MODS));
        }
    }

    #[test]
    fn hello_goes_where_joins_show_or_where_the_most_people_read() {
        const OLD_MODS: Id = 9;
        let mut cache = cache(true);
        assert_eq!(cache.hello_channel(GUILD), None, "it can post nowhere");
        let guild = cache.guilds.get_mut(&GUILD).unwrap();
        guild.roles.insert(GUILD, role(GUILD, READABLE | Permissions::SEND_MESSAGES));
        guild.channels.insert(OLD_MODS, channel(OLD_MODS, "old-mods", Some(MOD_ROLE)));
        guild.channels.insert(12, channel(12, "random", None));
        assert_eq!(cache.hello_channel(GUILD), Some(GENERAL));
        cache.guilds.get_mut(&GUILD).unwrap().system = Some(12);
        assert_eq!(cache.hello_channel(GUILD), Some(12));
        cache.guilds.get_mut(&GUILD).unwrap().system = Some(404);
        assert_eq!(cache.hello_channel(GUILD), Some(GENERAL));
    }

    fn sorted(readable: Option<Readable>) -> Option<Vec<String>> {
        readable.map(|Readable { channels: mut ids, .. }| {
            ids.sort();
            ids
        })
    }

    fn message(content: &str, mention_roles: &[Id]) -> Message {
        serde_json::from_value(json!({
            "id": "500", "channel_id": GENERAL.to_string(), "guild_id": GUILD.to_string(),
            "author": { "id": "100", "username": "m", "discriminator": "0", "avatar": null },
            "content": content, "timestamp": "2026-12-05T00:00:00+00:00", "edited_timestamp": null,
            "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": mention_roles.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
            "attachments": [], "embeds": [], "pinned": false, "type": 0,
        }))
        .unwrap()
    }

    #[test]
    fn a_server_is_run_by_its_owner_and_roles_that_manage_it() {
        let mut cache = cache(true);
        let guild = cache.guilds.get_mut(&GUILD).unwrap();
        assert!(guild.managed_by(99) && !guild.managed_by(6) && !guild.managed_by(100));
        assert!(guild.has_role(6, MOD_ROLE) && !guild.has_role(100, MOD_ROLE));
        guild.roles.insert(MOD_ROLE, serde_json::from_value(json!({ "id": MOD_ROLE.to_string(), "name": "Mods", "permissions": "0", "color": 0, "hoist": false, "managed": false, "mentionable": false, "position": 0, "flags": 0 })).unwrap());
        for reference in ["mods", " @Mods", &format!("<@&{MOD_ROLE}>"), &MOD_ROLE.to_string()] {
            assert_eq!(guild.find_role(reference), Ok((MOD_ROLE, "Mods".to_owned())), "{reference}");
        }
        assert!(guild.find_role("mod").is_err() && guild.find_role(&GUILD.to_string()).is_err());
        for (permission, manages) in [(Permissions::MANAGE_MESSAGES, false), (Permissions::MANAGE_GUILD, true), (Permissions::ADMINISTRATOR, true)] {
            guild.roles.insert(MOD_ROLE, role(MOD_ROLE, permission));
            assert_eq!((guild.managed_by(6), guild.managed_by(100)), (manages, false));
        }
    }

    #[test]
    fn a_message_carries_its_custom_emojis_once_but_not_mentions() {
        let found = custom_emojis("look <:pepe_hi:123> <a:dance:456> <@789> <#5> <:pepe_hi:123> <:bad name:7> <:x:notid>");
        assert_eq!(found, vec![("pepe_hi".to_owned(), 123), ("dance".to_owned(), 456)]);
        let files = carried(&message("draw <a:dance:456> as a knight", &[]));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "emoji-dance.png");
        assert_eq!(files[0].url, "https://cdn.discordapp.com/emojis/456.png");
    }

    #[test]
    fn a_forward_brings_its_words_and_files() {
        let mut sent = message("look", &[]);
        sent.message_snapshots = serde_json::from_value(json!([{ "message": {
            "type": 0, "content": "the old mill", "embeds": [], "timestamp": "2026-12-01T12:00:00.000000+00:00", "edited_timestamp": null,
            "flags": 0, "mentions": [], "mention_roles": [],
            "attachments": [{ "id": "7", "filename": "mill.png", "size": 3, "url": "https://x.test/mill.png", "proxy_url": "https://x.test/mill.png", "content_type": "image/png" }],
        } }]))
        .unwrap();
        let found = forwarded(&sent);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].content, "the old mill");
        assert_eq!((found[0].attachments[0].name.as_str(), found[0].attachments[0].size), ("mill.png", 3));
    }

    #[test]
    fn avatars_prefer_the_server_one_then_the_users_then_the_default() {
        let member = |server: Value, own: Value| json!({ "avatar": server, "user": { "id": "1000000000000000000", "avatar": own } });
        assert_eq!(
            avatar_url(9, &member(json!("s"), json!("u"))).unwrap(),
            "https://cdn.discordapp.com/guilds/9/users/1000000000000000000/avatars/s.png?size=1024"
        );
        assert_eq!(avatar_url(9, &member(Value::Null, json!("u"))).unwrap(), "https://cdn.discordapp.com/avatars/1000000000000000000/u.png?size=1024");
        assert_eq!(
            avatar_url(9, &member(Value::Null, Value::Null)).unwrap(),
            format!("https://cdn.discordapp.com/embed/avatars/{}.png", (1000000000000000000u64 >> 22) % 6)
        );
    }

    #[test]
    fn mentioning_my_bot_role_addresses_me_but_other_roles_do_not() {
        const MY_ROLE: Id = 3;
        let mut cache = cache(true);
        let mut mine = role(MY_ROLE, Permissions::empty());
        mine.managed = true;
        mine.tags = Some(serde_json::from_value(json!({ "bot_id": "5" })).unwrap());
        cache.guilds.get_mut(&GUILD).unwrap().roles.insert(MY_ROLE, mine);
        assert!(cache.addresses_me(&message("<@&3> hi", &[MY_ROLE])));
        assert!(!cache.addresses_me(&message("<@&2> hi", &[MOD_ROLE])));
        assert!(!cache.addresses_me(&message("hi", &[])));
    }

    #[test]
    fn search_scope_is_unknown_until_the_member_list_loads() {
        assert_eq!(cache(false).searchable(GENERAL), None);
    }

    #[test]
    fn a_public_channel_cannot_see_a_mods_channel_but_mods_see_both() {
        let cache = cache(true);
        assert_eq!(sorted(cache.searchable(GENERAL)), Some(vec![GENERAL.to_string()]));
        assert_eq!(sorted(cache.searchable(MODS)), Some(vec![GENERAL.to_string(), MODS.to_string()]));
    }

    #[test]
    fn a_deleted_channels_threads_are_open_to_nobody() {
        const THREAD: Id = 12;
        let mut cache = cache(true);
        let thread = json!({ "id": THREAD.to_string(), "type": 11, "name": "plans", "guild_id": GUILD.to_string(), "parent_id": MODS.to_string() });
        cache.put_any(&serde_json::from_value(thread).unwrap());
        assert!(cache.searchable(MODS).unwrap().contains("12") && !cache.searchable(GENERAL).unwrap().contains("12"));
        cache.remove_channel(MODS);
        assert!(!cache.searchable(GENERAL).unwrap().contains("12"));
        assert_eq!(sorted(cache.searchable(THREAD)), Some(vec![THREAD.to_string()]));
    }

    #[test]
    fn a_channel_shows_where_everyone_can_see_it() {
        let cache = cache(true);
        assert!(cache.shows(MODS, GENERAL) && cache.shows(MODS, MODS) && !cache.shows(GENERAL, MODS) && !cache.shows(GENERAL, 404));
        assert!(!self::cache(false).shows(MODS, GENERAL));
    }

    #[test]
    fn a_reply_is_seen_by_people_who_cannot_read_the_channels_history() {
        let mut cache = cache(true);
        let guild = cache.guilds.get_mut(&GUILD).unwrap();
        guild.roles.insert(GUILD, role(GUILD, Permissions::VIEW_CHANNEL));
        guild.roles.insert(MOD_ROLE, role(MOD_ROLE, READABLE));
        assert_eq!(sorted(cache.searchable(GENERAL)), Some(vec![GENERAL.to_string()]));
        // Nor may a channel whose history nobody can read draw on everything.
        cache.guilds.get_mut(&GUILD).unwrap().roles.insert(MOD_ROLE, role(MOD_ROLE, Permissions::empty()));
        assert_eq!(sorted(cache.searchable(GENERAL)), Some(vec![GENERAL.to_string()]));
    }
}
