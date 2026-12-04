use std::{io, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use nanocode_shell::{Commands, FileSystem, HostInfo, Identity, Limits, Machine, NoCommands};
use nanocode_store_sqlite::{Sqlite, Synchronous};
use nanocode_workspace::{Config, Platform, Workspace};
use nanocode_workspace_fs::{Caps, SqlStore, Store, WorkspaceFs};

const CAPS: Caps = Caps {
    file_bytes: 32 << 20,
    workspace_bytes: 256 << 20,
    paths: 1 << 16,
    ops: 1 << 14,
    path_bytes: 1024,
};
const LIMITS: Limits = Limits {
    fuel: u64::MAX,
    output: 1 << 20,
    file: 32 << 20,
    operations: u64::MAX,
    depth: nanocode_shell::DEFAULT_DEPTH,
};
const DIRECTORY: u32 = 0o755;
const PATH: &str = "/usr/local/bin:/usr/bin:/bin";

pub async fn store(path: &std::path::Path) -> io::Result<Arc<dyn Store>> {
    let host = Sqlite::waiting(path, Synchronous::Normal, Duration::from_secs(5)).map_err(io::Error::other)?;
    let migrated = SqlStore::migrate(&host).await.map_err(io::Error::other)?;
    Ok(Arc::new(SqlStore::open(Arc::new(host), &migrated)))
}

pub fn root(channel: u64) -> PathBuf {
    PathBuf::from(format!("/imp/{channel}"))
}

pub fn start(store: Arc<dyn Store>, root: &std::path::Path) -> io::Result<Workspace> {
    let key = root.to_string_lossy().into_owned();
    let home = key.clone().into_bytes();
    Workspace::start(Config {
        files: Arc::new(move || -> Rc<dyn FileSystem> {
            let opened = nanocode_sync::block_on(open(Arc::clone(&store), &key));
            Rc::new(opened.expect("the workspace store opens"))
        }),
        machine: Arc::new(|| -> Rc<dyn Machine> { Rc::new(Platform) }),
        fetch: None,
        credentials: None,
        commands: Arc::new(|| -> Rc<dyn Commands> { Rc::new(NoCommands) }),
        identity: Identity {
            info: HostInfo::default(),
            pid: 1,
            user: b"imp".to_vec(),
            group: b"imp".to_vec(),
            home: home.clone(),
        },
        limits: LIMITS,
        env: vec![
            (b"HOME".to_vec(), home.clone()),
            (b"PWD".to_vec(), home),
            (b"USER".to_vec(), b"imp".to_vec()),
            (b"PATH".to_vec(), PATH.as_bytes().to_vec()),
        ],
        without: Vec::new(),
        strict: false,
        git: false,
        slice: 4096,
    })
}

async fn open(store: Arc<dyn Store>, root: &str) -> io::Result<WorkspaceFs> {
    store.load(root).await?;
    let files = WorkspaceFs::open(store, root, CAPS, Rc::new(Platform)).await?;
    let mut path = Vec::with_capacity(root.len());
    for part in root.split('/').filter(|part| !part.is_empty()) {
        path.push(b'/');
        path.extend_from_slice(part.as_bytes());
        match files.mkdir(&path, DIRECTORY).get().await {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
    }
    Ok(files)
}
