use std::{
    collections::{HashMap, HashSet},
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
    spend::Spend,
};

/// The Imprint an Activity should open, and until when; kept by server and person.
type Launch = (Option<String>, i64);

pub struct App {
    pub cache: Mutex<Cache>,
    pub config: Config,
    /// The message that had the maintainer's model switched: imp restarts after its reply to load it.
    pub restart: OnceLock<Id>,
    pub db: Db,
    pub rest: Rest,
    pub store: Arc<dyn Store>,
    pub web: Arc<crate::web::Web>,
    pub imprints: OnceLock<crate::imprints::Imprints>,
    launches: Mutex<HashMap<(Id, Id), Launch>>,
    shares: Mutex<HashMap<(Id, Id), i64>>,
    pub images: Option<crate::image::Images>,
    /// Paid outside APIs, when the maintainer connected Mercator (mercator.rs).
    pub mercator: OnceLock<crate::mercator::Mercator>,
    /// The bot's own emojis (usable in any server), loaded on READY.
    pub bot_emojis: Mutex<Vec<String>>,
    /// Payloads for the gateway connection, such as presence updates.
    pub gateway: nanocode_sync::unbounded::Sender<serde_json::Value>,
    turns: Mutex<HashMap<String, Arc<Turn>>>,
    workspaces: Mutex<HashMap<String, (PathBuf, Workspace)>>,
    /// The channel and reply chain of each session.
    places: Mutex<HashMap<String, (Id, String)>>,
    /// The schedule behind each scheduled turn's session, so that turn can set one follow-up.
    scheduled: Mutex<HashMap<String, Scheduled>>,
    /// Each reply chain's session generation ("channel:thread"), loaded on start.
    generations: Mutex<HashMap<String, u32>>,
    /// The servers imp is on in.
    active: Mutex<HashSet<Id>>,
    /// The channels being read back to their start for the first time (archive.rs).
    unread: Mutex<HashSet<Id>>,
    /// Each server's roster and when it was made, so a busy channel doesn't rebuild it every turn.
    pub rosters: Mutex<HashMap<Id, (i64, String)>>,
    /// Who posted the images imp saved, by a hash of their bytes, so a copy or crop of a protected
    /// image is still known as theirs (see memory::Kind::ProtectArt).
    posted: Mutex<HashMap<u64, String>>,
}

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
    pub library: Mutex<bool>,
    /// The button that makes the settings change asked for this turn (settings.rs).
    pub confirm: Mutex<Option<serde_json::Value>>,
    /// The server the request came from: everything a tool reads or changes is its.
    pub guild: Id,
    pub channel: Id,
    pub files: Mutex<Vec<File>>,
    pub request: Id,
    /// Where what this turn costs is recorded.
    pub spend: Spend,
    pub root: PathBuf,
    pub session: String,
    pub workspace: Workspace,
    searchable: OnceLock<Readable>,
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
            imprints: OnceLock::new(),
            launches: Mutex::default(),
            shares: Mutex::default(),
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
            active: Mutex::default(),
            unread: Mutex::default(),
            rosters: Mutex::default(),
            posted: Mutex::default(),
            restart: OnceLock::new(),
        }
    }

    /// Discord's Activity callback opens the launcher, but doesn't say which Imprint was pressed. None is the library.
    pub fn launch(&self, guild: Id, user: Id, imprint: Option<String>) -> bool {
        let now = crate::agent::now();
        let mut launches = self.launches.lock().expect("launches lock");
        launches.retain(|_, (_, expires)| *expires > now);
        if launches.len() >= 128 && !launches.contains_key(&(guild, user)) {
            return false;
        }
        launches.insert((guild, user), (imprint, now + 180_000));
        true
    }

    pub fn launched(&self, guild: Id, user: Id) -> Option<String> {
        let now = crate::agent::now();
        let launches = self.launches.lock().expect("launches lock");
        launches.get(&(guild, user)).filter(|(_, expires)| *expires > now).and_then(|(imprint, _)| imprint.clone())
    }

    /// Bound chat traffic from Activity pages without adding any work when nobody shares.
    pub fn allow_share(&self, guild: Id, user: Id, now: i64) -> bool {
        let mut shares = self.shares.lock().expect("shares lock");
        shares.retain(|_, until| *until > now);
        if shares.len() >= 256 || shares.contains_key(&(guild, user)) {
            return false;
        }
        shares.insert((guild, user), now + 10_000);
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
        let (channel, thread) = place.ok_or_else(|| std::io::Error::other("the session has no channel"))?;
        let root = crate::workspace::root(channel, &thread);
        let workspace = crate::workspace::start(Arc::clone(&self.store), &root)?;
        workspaces.insert(session.to_owned(), (root.clone(), workspace.clone()));
        Ok((root, workspace))
    }

    pub fn place(&self, session: &str, channel: Id, thread: &str) {
        self.places.lock().expect("places lock").entry(session.to_owned()).or_insert_with(|| (channel, thread.to_owned()));
    }

    /// Whether imp is on in a server: it is there, and approved (servers.rs).
    pub fn active(&self, guild: Id) -> bool {
        self.active.lock().expect("active lock").contains(&guild)
    }

    /// Notes that channels are being read for the first time, or no longer are.
    pub fn set_unread(&self, channels: &[Id], unread: bool) {
        let mut known = self.unread.lock().expect("unread lock");
        for channel in channels {
            if unread {
                known.insert(*channel)
            } else {
                known.remove(channel)
            };
        }
    }

    pub fn unread(&self) -> HashSet<Id> {
        self.unread.lock().expect("unread lock").clone()
    }

    /// Whether a server spent its limit for today, or all of them theirs. One that can't be checked goes on.
    pub async fn spent(&self, guild: &str) -> bool {
        match self.db.left_today(crate::agent::now()).await {
            Ok(left) => left.get(guild).is_some_and(|left| *left <= 0.0),
            Err(error) => {
                crate::log(serde_json::json!({ "event": "limit.unread", "guild": guild, "error": error }));
                false
            }
        }
    }

    /// Whether someone runs a server, so may say who else is imp's admin there: imp's maintainer runs them all.
    pub fn runs(&self, guild: Id, user: Id) -> bool {
        user == self.config.maintainer || self.cache().guild(guild).is_some_and(|guild| guild.managed_by(user))
    }

    /// Whether someone is imp's admin in a server: they run it, or have the role its admins picked.
    pub async fn admin(&self, guild: Id, user: Id) -> bool {
        if self.runs(guild, user) {
            return true;
        }
        let Ok(Ok(role)) = self.db.admin_role(&guild.to_string()).await.map(|role| role.parse()) else { return false };
        self.cache().guild(guild).is_some_and(|guild| guild.has_role(user, role))
    }

    /// Someone's zone in a server, and whether they set it or it is the default there.
    pub async fn zone(&self, guild: &str, user: &str) -> (String, &'static str) {
        match self.db.zone(guild, user).await {
            Ok(Some((zone, theirs))) => (zone, if theirs { "set" } else { "default" }),
            _ => (self.config.time_zone.clone(), "default"),
        }
    }

    pub fn set_active(&self, guild: Id, on: bool) {
        let mut active = self.active.lock().expect("active lock");
        if on {
            active.insert(guild)
        } else {
            active.remove(&guild)
        };
    }

    /// The servers imp is on in.
    pub fn active_ids(&self) -> Vec<String> {
        self.active.lock().expect("active lock").iter().map(Id::to_string).collect()
    }

    /// Forgets what is kept in memory of a server whose data was deleted.
    pub fn forget_server(&self, guild: Id) {
        self.rosters.lock().expect("rosters lock").remove(&guild);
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
    pub async fn next_generation(&self, guild: &str, channel: Id, thread: &str) -> u32 {
        let key = format!("{channel}:{thread}");
        let generation = {
            let mut generations = self.generations.lock().expect("generations lock");
            let generation = generations.entry(key.clone()).or_insert(0);
            *generation += 1;
            *generation
        };
        if let Err(error) = self.db.save_generation(guild, &key, generation).await {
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
        (guild, channel): (Id, Id),
        request: Id,
        asker: Option<Id>,
        web_budget: Arc<crate::web::Budget>,
        spend: Spend,
    ) -> std::io::Result<Arc<Turn>> {
        let (root, workspace) = self.workspace(session)?;
        let turn = Arc::new(Turn {
            asker,
            made: Mutex::default(),
            library: Mutex::default(),
            confirm: Mutex::default(),
            guild,
            channel,
            files: Mutex::new(Vec::new()),
            generated: Mutex::default(),
            request,
            spend,
            root,
            session: session.to_owned(),
            workspace,
            searchable: OnceLock::new(),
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
