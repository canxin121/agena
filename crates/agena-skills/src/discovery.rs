//! Discovery caches hold directory entries and parsed headers. Every lookup
//! still checks the current permission filter and the corresponding file stamp.

use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};

use crate::SkillMetadata;

const MAX_WORKSPACES: usize = 8;
const MAX_CACHED_DIRECTORIES: usize = 2048;
const MAX_CACHED_CHILDREN: usize = 20_000;
const MAX_CACHED_HEADERS: usize = 1024;
const MAX_CACHE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CACHED_HEADER_BYTES: usize = 8192;

type WorkspaceCache = (PathBuf, Arc<Mutex<DiscoveryCache>>);
static WORKSPACES: LazyLock<Mutex<VecDeque<WorkspaceCache>>> = LazyLock::new(Mutex::default);

pub(crate) fn workspace_cache(workspace: &Path) -> Arc<Mutex<DiscoveryCache>> {
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_owned());
    let Ok(mut entries) = WORKSPACES.lock() else {
        return Arc::default();
    };
    let entry = entries
        .iter()
        .position(|(path, _)| path == &workspace)
        .and_then(|index| entries.remove(index))
        .unwrap_or_else(|| (workspace, Arc::default()));
    let cache = entry.1.clone();
    entries.push_front(entry);
    entries.truncate(MAX_WORKSPACES);
    cache
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stamp {
    modified: SystemTime,
    created: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    pub(crate) fn new(metadata: &Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        Some(Self {
            modified: metadata.modified().ok()?,
            created: metadata.created().ok(),
            len: metadata.len(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        })
    }

    pub(crate) fn read(path: &Path) -> Option<Self> {
        let metadata = fs::symlink_metadata(path).ok()?;
        metadata.is_file().then(|| Self::new(&metadata)).flatten()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Header {
    pub metadata: Option<SkillMetadata>,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Kind {
    Directory,
    File,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Directory {
    pub children: Vec<(String, Kind)>,
    pub count: usize,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct DiscoveryCache {
    #[serde(default)]
    scope: String,
    directories: BTreeMap<PathBuf, (Stamp, Directory)>,
    headers: BTreeMap<PathBuf, (Stamp, Header)>,
    #[serde(skip)]
    cached_children: usize,
    #[serde(skip)]
    dirty: bool,
}

impl DiscoveryCache {
    pub(crate) fn header(&self, path: &Path, stamp: &Stamp) -> Option<Header> {
        self.headers
            .get(path)
            .filter(|(old, _)| old == stamp)
            .map(|(_, value)| value.clone())
    }

    pub(crate) fn cache_header(&mut self, path: PathBuf, stamp: Stamp, value: Header) {
        if serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() <= MAX_CACHED_HEADER_BYTES) {
            if self.headers.len() >= MAX_CACHED_HEADERS && !self.headers.contains_key(&path) {
                self.headers.pop_first();
            }
            self.headers.insert(path, (stamp, value));
            self.dirty = true;
        }
    }

    pub(crate) fn directory(&self, path: &Path, stamp: &Stamp) -> Option<Directory> {
        self.directories
            .get(path)
            .filter(|(old, _)| old == stamp)
            .map(|(_, value)| value.clone())
    }

    pub(crate) fn cache_directory(&mut self, path: PathBuf, stamp: Stamp, value: Directory) {
        if let Some((_, previous)) = self.directories.remove(&path) {
            self.cached_children -= previous.children.len();
        }
        while self.directories.len() >= MAX_CACHED_DIRECTORIES
            || self.cached_children + value.children.len() > MAX_CACHED_CHILDREN
        {
            let Some((_, (_, entry))) = self.directories.pop_first() else {
                return;
            };
            self.cached_children -= entry.children.len();
        }
        self.cached_children += value.children.len();
        self.directories.insert(path, (stamp, value));
        self.dirty = true;
    }

    pub(crate) fn load(path: &Path, scope: &str) -> Self {
        let load = || {
            let file = fs::File::open(path).ok()?;
            if file.metadata().ok()?.len() > MAX_CACHE_BYTES {
                return None;
            }
            serde_json::from_reader(io::BufReader::new(file.take(MAX_CACHE_BYTES))).ok()
        };
        let mut cache: Self = load().unwrap_or_default();
        if cache.scope != scope {
            return Self {
                scope: scope.to_owned(),
                ..Self::default()
            };
        }
        cache.cached_children = cache
            .directories
            .values()
            .map(|(_, value)| value.children.len())
            .sum();
        cache
    }

    pub(crate) fn save(&mut self, path: &Path) {
        if !self.dirty {
            return;
        }
        let save = || -> std::result::Result<(), Box<dyn std::error::Error>> {
            let mut temporary = tempfile::NamedTempFile::new_in(
                path.parent()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
            )?;
            {
                let mut writer =
                    io::BufWriter::new(CappedWriter(&mut temporary, MAX_CACHE_BYTES as usize));
                serde_json::to_writer(&mut writer, self)?;
                writer.flush()?;
            }
            temporary.persist(path)?;
            Ok(())
        };
        if save().is_ok() {
            self.dirty = false;
        }
    }
}

struct CappedWriter<W>(W, usize);

impl<W: Write> Write for CappedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.1 {
            return Err(io::Error::other(
                "skill discovery cache exceeds its byte budget",
            ));
        }
        let written = self.0.write(bytes)?;
        self.1 -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
