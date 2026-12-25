use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use nanocode_workspace::Workspace;
use nanocode_workspace_fs::Store;

use crate::{
    actions::{Made, Offer},
    config::Config,
    db::Db,
    discord::{Cache, Id, Rest, cache::Readable, rest::File},
};

pub struct App {
    pub cache: Mutex<Cache>,
    pub config: Config,
    /// Set when the maintainer switched the model: imp restarts after the turn's reply to load it.
    pub restart: std::sync::atomic::AtomicBool,
    pub db: Db,
    pub rest: Rest,
    pub store: Arc<dyn Store>,
    pub web: Arc<crate::web::Web>,
    pub sites: OnceLock<crate::sites::Sites>,
    arcade_launches: Mutex<HashMap<Id, (String, i64)>>,
    arcade_shares: Mutex<HashMap<Id, i64>>,
    pub images: Option<crate::image::Images>,
    /// Paid outside APIs, when the maintainer connected Mercator (mercator.rs).
    pub mercator: OnceLock<crate::mercator::Mercator>,
    /// The bot's own emojis (usable in any server), loaded on READY.
    pub bot_emojis: Mutex<Vec<String>>,
    /// Payloads for the gateway connection, such as presence updates.
    pub gateway: nanocode_sync::unbounded::Sender<serde_json::Value>,
    turns: Mutex<HashMap<String, Arc<Turn>>>,
    workspaces: Mutex<HashMap<String, (PathBuf, Workspace)>>,
    /// The channel and reply chain of each session, for ids that don't spell them out.
    places: Mutex<HashMap<String, (Id, String)>>,
    /// The schedule behind each scheduled turn's session, so that turn can set one follow-up.
    scheduled: Mutex<HashMap<String, Scheduled>>,
    /// Replay sessions and when their original message was sent (see Turn::as_of).
    replay_times: Mutex<HashMap<String, i64>>,
    /// What this process's replayed turns have cost, in USD (replay.rs stops at its cap).
    pub replay_usd: Mutex<f64>,
    /// The maintainer kept in the `maintainer` setting, loaded on start.
    maintainer: Mutex<Option<u64>>,
    /// Each reply chain's session generation ("channel:thread"), loaded on start.
    generations: Mutex<HashMap<String, u32>>,
    /// Where ambient is on, as the maintainer set it (the ambient setting), loaded on start.
    ambient: Mutex<crate::ambient::Modes>,
    /// Channels where someone paused ambient chime-ins (the ambient_paused setting), loaded on start.
    pauses: Mutex<crate::ambient::Pauses>,
    /// Each server's roster and when it was made, so a busy channel doesn't rebuild it every turn.
    pub rosters: Mutex<HashMap<Id, (i64, String)>>,
    /// Who posted the images imp saved, by a hash of their bytes, so a copy or crop of a protected
    /// image is still known as theirs (see memory::Kind::ProtectArt).
    posted: Mutex<HashMap<u64, String>>,
    /// What imp is doing on its own in each channel (hangout.rs).
    pub hangouts: Mutex<HashMap<Id, crate::hangout::Place>>,
    /// Each server's memories and when they were read, for matching every message against them.
    pub memories: Mutex<HashMap<String, KeptMemories>>,
}

/// A server's memories and when they were read.
pub type KeptMemories = (i64, Arc<Vec<crate::memory::Memory>>);

/// The most image hashes App::posted keeps before it starts over.
const POSTED: usize = 20_000;

/// A hash of some bytes, for App::posted.
pub fn bytes_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Who a scheduled turn runs for: the schedule's author, who it may ping, and whether
/// it is itself a follow-up (which can't set another, so schedules can't chain).
#[derive(Clone)]
pub struct Scheduled {
    pub author_id: String,
    pub author_name: String,
    pub pings: Vec<String>,
    pub follow_up: bool,
}

pub struct Turn {
    /// Who asked, when they did it with a form rather than a message (menu::form).
    pub asker: Option<Id>,
    /// The events and schedules made this turn.
    pub made: Mutex<Vec<Offer>>,
    pub game_hub: Mutex<Option<String>>,
    /// Nobody asked for it, so it only looks things up and talks (tools::call).
    pub unprompted: bool,
    pub channel: Id,
    pub files: Mutex<Vec<File>>,
    pub request: Id,
    pub root: PathBuf,
    pub session: String,
    pub workspace: Workspace,
    searchable: OnceLock<Readable>,
    /// In a replay, when the original message was sent: archive reads see nothing newer, so
    /// the rerun can't find the reply people saw or notes made later.
    pub as_of: Option<i64>,
    /// How many times each exact tool call (name and input) failed this turn.
    pub failures: Mutex<HashMap<u32, u32>>,
    /// What Mercator runs spent this turn, in USD.
    pub mercator_spent: Mutex<f64>,
    pub web_budget: Arc<crate::web::Budget>,
    /// The file generate_image attached last: a newer image replaces it, so a redo doesn't post both.
    pub generated: Mutex<Option<String>>,
}

impl App {
    pub fn new(
        config: Config,
        db: Db,
        rest: Rest,
        store: Arc<dyn Store>,
        web: Arc<crate::web::Web>,
        images: Option<crate::image::Images>,
        gateway: nanocode_sync::unbounded::Sender<serde_json::Value>,
    ) -> Self {
        Self {
            bot_emojis: Mutex::new(Vec::new()),
            gateway,
            images,
            mercator: OnceLock::new(),
            sites: OnceLock::new(),
            arcade_launches: Mutex::default(),
            arcade_shares: Mutex::default(),
            web,
            cache: Mutex::new(Cache::default()),
            config,
            db,
            rest,
            store,
            turns: Mutex::new(HashMap::new()),
            workspaces: Mutex::new(HashMap::new()),
            places: Mutex::new(HashMap::new()),
            scheduled: Mutex::new(HashMap::new()),
            generations: Mutex::new(HashMap::new()),
            maintainer: Mutex::new(None),
            ambient: Mutex::default(),
            pauses: Mutex::default(),
            rosters: Mutex::default(),
            posted: Mutex::default(),
            hangouts: Mutex::default(),
            memories: Mutex::default(),
            replay_times: Mutex::new(HashMap::new()),
            replay_usd: Mutex::default(),
            restart: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Discord's Activity callback launches the app, but doesn't pass the selected game.
    pub fn arcade_launch(&self, user: Id, site: &str) -> bool {
        let now = crate::agent::now();
        let mut launches = self.arcade_launches.lock().expect("arcade launches lock");
        launches.retain(|_, (_, expires)| *expires > now);
        if launches.len() >= 128 && !launches.contains_key(&user) {
            return false;
        }
        launches.insert(user, (site.to_owned(), now + 180_000));
        true
    }

    pub fn arcade_game(&self, user: Id) -> Option<String> {
        let now = crate::agent::now();
        let launches = self.arcade_launches.lock().expect("arcade launches lock");
        launches.get(&user).filter(|(_, expires)| *expires > now).map(|(site, _)| site.clone())
    }

    /// Bound chat traffic from Activity pages without adding any work when nobody shares.
    pub fn allow_arcade_share(&self, user: Id, now: i64) -> bool {
        let mut shares = self.arcade_shares.lock().expect("arcade shares lock");
        shares.retain(|_, until| *until > now);
        if shares.len() >= 256 || shares.contains_key(&user) {
            return false;
        }
        shares.insert(user, now + 10_000);
        true
    }

    pub fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().expect("cache lock")
    }

    pub const fn db(&self) -> &Db {
        &self.db
    }

    pub fn turn(&self, session: &str) -> Option<Arc<Turn>> {
        self.turns.lock().expect("turns lock").get(session).cloned()
    }

    pub fn workspace(&self, session: &str) -> std::io::Result<(PathBuf, Workspace)> {
        let mut workspaces = self.workspaces.lock().expect("workspaces lock");
        if let Some(found) = workspaces.get(session) {
            return Ok(found.clone());
        }
        let place = self.places.lock().expect("places lock").get(session).cloned();
        let (channel, thread) =
            place.unwrap_or_else(|| (crate::agent::channel_of(session).unwrap_or_default(), crate::agent::thread_of(session).unwrap_or_default().to_owned()));
        let root = crate::workspace::root(channel, &thread);
        let workspace = crate::workspace::start(Arc::clone(&self.store), &root)?;
        workspaces.insert(session.to_owned(), (root.clone(), workspace.clone()));
        Ok((root, workspace))
    }

    pub fn place(&self, session: &str, channel: Id, thread: &str) {
        self.places.lock().expect("places lock").entry(session.to_owned()).or_insert_with(|| (channel, thread.to_owned()));
    }

    /// The server imp is in and its maintainer's user id (see maintainer_of).
    pub fn maintainer(&self) -> Option<(Id, Id)> {
        let cache = self.cache();
        let guild = cache.guilds().next()?;
        Some((guild.id, self.maintainer_of(guild)))
    }

    /// Who maintains imp: IMP_MAINTAINER, else the `maintainer` setting, else the server owner.
    pub fn maintainer_of(&self, guild: &crate::discord::cache::Guild) -> Id {
        self.config.maintainer.or(*self.maintainer.lock().expect("maintainer lock")).unwrap_or(guild.owner())
    }

    /// A server owner's implicit local authority does not grant access to other servers.
    pub fn global_maintainer(&self, user: Id) -> bool {
        self.config.maintainer.or(*self.maintainer.lock().expect("maintainer lock")) == Some(user)
    }

    pub fn set_replay_time(&self, session: &str, at: i64) {
        self.replay_times.lock().expect("replay times lock").insert(session.to_owned(), at);
    }

    pub fn replay_time(&self, session: &str) -> Option<i64> {
        self.replay_times.lock().expect("replay times lock").get(session).copied()
    }

    pub fn load_maintainer(&self, saved: Option<String>) {
        *self.maintainer.lock().expect("maintainer lock") = saved.and_then(|id| id.trim().parse().ok());
    }

    /// The ambient setting, as ambient::Modes reads it.
    pub fn load_ambient(&self, saved: Option<String>) {
        *self.ambient() = crate::ambient::Modes::parse(&saved.unwrap_or_default());
    }

    /// Where ambient is on, as the maintainer set it.
    pub fn ambient(&self) -> std::sync::MutexGuard<'_, crate::ambient::Modes> {
        self.ambient.lock().expect("ambient lock")
    }

    pub fn ambient_mode(&self, channel: Id) -> crate::ambient::Mode {
        let (server, parent) = {
            let cache = self.cache();
            cache.guild_of(channel).map_or((0, None), |guild| (guild.id, guild.thread_parent(channel)))
        };
        self.ambient().get(server, channel, parent)
    }

    /// Forgets a server's memories read for matching, after one changed.
    pub fn memories_changed(&self, guild: &str) {
        self.memories.lock().expect("memories lock").remove(guild);
    }

    /// The ambient_paused setting.
    pub fn load_pauses(&self, saved: Option<String>) {
        *self.pauses.lock().expect("pauses lock") = crate::ambient::Pauses::parse(&saved.unwrap_or_default());
    }

    pub fn ambient_paused(&self, channel: Id, now: i64) -> bool {
        self.pauses.lock().expect("pauses lock").paused(channel, now)
    }

    /// Pauses ambient in a channel until a time (None lifts the pause), returning the setting to save.
    pub fn pause_ambient(&self, channel: Id, until: Option<i64>, now: i64) -> String {
        self.pauses.lock().expect("pauses lock").set(channel, until, now)
    }

    /// The channels where ambient is paused, and until when.
    pub fn ambient_pauses(&self, now: i64) -> Vec<(Id, i64)> {
        self.pauses.lock().expect("pauses lock").running(now)
    }

    /// Notes who posted an image imp saved.
    pub fn note_posted(&self, bytes: &[u8], author: &str) {
        let mut posted = self.posted.lock().expect("posted lock");
        if posted.len() >= POSTED {
            posted.clear();
        }
        posted.insert(bytes_hash(bytes), author.to_owned());
    }

    /// Who posted an image with exactly these bytes, when imp saved it.
    pub fn posted_by(&self, bytes: &[u8]) -> Option<String> {
        self.posted.lock().expect("posted lock").get(&bytes_hash(bytes)).cloned()
    }

    pub fn load_generations(&self, saved: Vec<(String, u32)>) {
        self.generations.lock().expect("generations lock").extend(saved);
    }

    /// The session generation of a reply chain; 0 until its session had to be replaced.
    pub fn generation(&self, channel: Id, thread: &str) -> u32 {
        self.generations.lock().expect("generations lock").get(&format!("{channel}:{thread}")).copied().unwrap_or(0)
    }

    /// Moves a reply chain on to a fresh session, returning the new generation.
    pub async fn next_generation(&self, channel: Id, thread: &str) -> u32 {
        let key = format!("{channel}:{thread}");
        let generation = {
            let mut generations = self.generations.lock().expect("generations lock");
            let generation = generations.entry(key.clone()).or_insert(0);
            *generation += 1;
            *generation
        };
        if let Err(error) = self.db.save_generation(&key, generation).await {
            crate::log(serde_json::json!({ "event": "generation.unsaved", "thread": key, "error": error }));
        }
        generation
    }

    pub fn set_scheduled(&self, session: &str, scheduled: Scheduled) {
        self.scheduled.lock().expect("scheduled lock").insert(session.to_owned(), scheduled);
    }

    pub fn scheduled(&self, session: &str) -> Option<Scheduled> {
        self.scheduled.lock().expect("scheduled lock").get(session).cloned()
    }

    pub fn forget_workspace(&self, session: &str) {
        self.workspaces.lock().expect("workspaces lock").remove(session);
    }

    pub fn begin(
        &self,
        session: &str,
        channel: Id,
        request: Id,
        asker: Option<Id>,
        unprompted: bool,
        web_budget: Arc<crate::web::Budget>,
    ) -> std::io::Result<Arc<Turn>> {
        let (root, workspace) = self.workspace(session)?;
        let turn = Arc::new(Turn {
            asker,
            made: Mutex::default(),
            game_hub: Mutex::default(),
            unprompted,
            channel,
            files: Mutex::new(Vec::new()),
            generated: Mutex::default(),
            request,
            root,
            session: session.to_owned(),
            workspace,
            searchable: OnceLock::new(),
            as_of: self.replay_times.lock().expect("replay times lock").get(session).copied(),
            failures: Mutex::new(HashMap::new()),
            mercator_spent: Mutex::new(0.0),
            web_budget,
        });
        self.turns.lock().expect("turns lock").insert(session.to_owned(), Arc::clone(&turn));
        Ok(turn)
    }

    pub fn end(&self, session: &str) {
        self.turns.lock().expect("turns lock").remove(session);
    }
}

impl Turn {
    /// Keeps something this turn made, so its reply can offer to change it.
    pub fn note_made(&self, made: Made, id: &str, asker: &str) {
        self.unmade(made, id);
        self.made.lock().expect("made lock").push(Offer { made, id: id.to_owned(), asker: asker.to_owned() });
    }

    pub fn unmade(&self, made: Made, id: &str) {
        self.made.lock().expect("made lock").retain(|offer| offer.made != made || offer.id != id);
    }

    /// An archive read's upper time bound, capped at as_of in a replay.
    pub fn before(&self, before: Option<i64>) -> Option<i64> {
        match (before, self.as_of) {
            (Some(before), Some(at)) => Some(before.min(at + 1)),
            (None, Some(at)) => Some(at + 1),
            (before, None) => before,
        }
    }

    /// What this turn's reply may draw on: every tool that returns server content goes through it.
    pub fn searchable(&self, app: &App) -> Readable {
        if let Some(found) = self.searchable.get() {
            return found.clone();
        }
        // While the member list loads, only the current channel is safe to read; the
        // answer isn't kept, so a later call in the turn sees the full list once known.
        let found = app.cache().searchable(self.channel);
        match found {
            Some(found) => self.searchable.get_or_init(|| found).clone(),
            None => app.cache().readable(self.channel),
        }
    }

    pub fn take_files(&self) -> Vec<File> {
        std::mem::take(&mut *self.files.lock().expect("files lock"))
    }
}
