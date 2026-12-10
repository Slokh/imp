use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use nanocode_workspace::Workspace;
use nanocode_workspace_fs::Store;

use crate::{
    config::Config,
    db::Db,
    discord::{Cache, Id, Rest, rest::File},
};

pub struct App {
    pub cache: Mutex<Cache>,
    pub config: Config,
    pub db: Db,
    pub rest: Rest,
    pub store: Arc<dyn Store>,
    pub web: Arc<crate::web::Web>,
    pub images: Option<crate::image::Images>,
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
    pub channel: Id,
    pub files: Mutex<Vec<File>>,
    pub request: Id,
    pub root: PathBuf,
    pub session: String,
    pub workspace: Workspace,
    searchable: OnceLock<Vec<String>>,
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
        }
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
        let (channel, thread) = place.unwrap_or_else(|| {
            (crate::agent::channel_of(session).unwrap_or_default(), crate::agent::thread_of(session).unwrap_or_default().to_owned())
        });
        let root = crate::workspace::root(channel, &thread);
        let workspace = crate::workspace::start(Arc::clone(&self.store), &root)?;
        workspaces.insert(session.to_owned(), (root.clone(), workspace.clone()));
        Ok((root, workspace))
    }

    pub fn place(&self, session: &str, channel: Id, thread: &str) {
        self.places.lock().expect("places lock").entry(session.to_owned()).or_insert_with(|| (channel, thread.to_owned()));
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

    pub fn begin(&self, session: &str, channel: Id, request: Id) -> std::io::Result<Arc<Turn>> {
        let (root, workspace) = self.workspace(session)?;
        let turn = Arc::new(Turn {
            channel,
            files: Mutex::new(Vec::new()),
            request,
            root,
            session: session.to_owned(),
            workspace,
            searchable: OnceLock::new(),
        });
        self.turns.lock().expect("turns lock").insert(session.to_owned(), Arc::clone(&turn));
        Ok(turn)
    }

    pub fn end(&self, session: &str) {
        self.turns.lock().expect("turns lock").remove(session);
    }
}

impl Turn {
    pub fn searchable(&self, app: &App) -> Vec<String> {
        if let Some(found) = self.searchable.get() {
            return found.clone();
        }
        // While the member list loads, only the current channel is safe to read; the
        // answer isn't kept, so a later call in the turn sees the full list once known.
        let found = app.cache().searchable(self.channel);
        match found {
            Some(found) => self.searchable.get_or_init(|| found).clone(),
            None => vec![self.channel.to_string()],
        }
    }

    pub fn take_files(&self) -> Vec<File> {
        std::mem::take(&mut *self.files.lock().expect("files lock"))
    }
}
