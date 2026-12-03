//! A resource rename and its package revision share a durable commit record.
use super::*;
use std::fs::{self, File, OpenOptions};

pub(crate) const JOURNAL: &str = ".agena-skill-resource-transaction";
pub(crate) const LOCK: &str = ".agena-skill-resource.lock";
const RECORD: &str = "record.json";
const ORIGINAL: &str = "original";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    relative: String,
    had_original: bool,
    created_hash: Option<String>,
    next_revision: u64,
}

pub(super) struct ResourceTransaction {
    directory: PathBuf,
    record: Record,
}

impl ResourceTransaction {
    pub(super) fn prepare(
        package: &Path,
        candidate: &Path,
        existed: bool,
        staged: Option<&tempfile::NamedTempFile>,
        next_revision: u64,
    ) -> Result<Self> {
        let relative = path_string(candidate.strip_prefix(package).map_err(|_| {
            SkillError::invalid("Resource transaction must stay inside its package")
        })?)?;
        let pending = tempfile::Builder::new()
            .prefix(".agena-skill-pending-")
            .tempdir_in(package)?;
        if existed {
            // Preserve the original inode and its metadata while the live name
            // remains available to readers.
            fs::hard_link(candidate, pending.path().join(ORIGINAL))?;
        }
        let created_hash = if !existed {
            let staged = staged.ok_or_else(|| SkillError::invalid("Missing staged resource"))?;
            Some(hash_bytes(&read_file(staged.path(), MAX_DOCUMENT_BYTES)?))
        } else {
            None
        };
        let record = Record {
            relative,
            had_original: existed,
            created_hash,
            next_revision,
        };
        let bytes =
            serde_json::to_vec(&record).map_err(|error| SkillError::invalid(error.to_string()))?;
        atomic_write(&pending.path().join(RECORD), &bytes)?;
        sync_directory(pending.path())?;
        let directory = package.join(JOURNAL);
        fs::rename(pending.path(), &directory)?;
        sync_directory(package)?;
        Ok(Self { directory, record })
    }

    fn load(package: &Path) -> Result<Option<Self>> {
        let directory = package.join(JOURNAL);
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(SkillError::invalid(
                    "Invalid skill resource journal directory",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let bytes = read_file(&directory.join(RECORD), MAX_DOCUMENT_BYTES)?;
        let record: Record = serde_json::from_slice(&bytes).map_err(|error| {
            SkillError::invalid(format!("Invalid skill resource journal: {error}"))
        })?;
        if resource_path(&record.relative)? != record.relative
            || record.next_revision == 0
            || record.had_original == record.created_hash.is_some()
        {
            return Err(SkillError::invalid("Invalid skill resource journal record"));
        }
        Ok(Some(Self { directory, record }))
    }

    fn is_committed(&self, package: &Path) -> Result<bool> {
        let revision = read_state(&package.join(STATE_FILE))?.revision;
        if revision == self.record.next_revision {
            return Ok(true);
        }
        if revision == self.record.next_revision - 1 {
            return Ok(false);
        }
        Err(SkillError::conflict(
            "Skill state changed while a resource transaction was pending",
        ))
    }

    pub(super) fn relative(&self) -> &str {
        &self.record.relative
    }

    pub(super) fn original(&self) -> Option<PathBuf> {
        self.record
            .had_original
            .then(|| self.directory.join(ORIGINAL))
    }

    fn restore(&self, package: &Path) -> Result<()> {
        let candidate = checked_resource(package, &self.record.relative, true)?;
        let parent = candidate.parent().expect("resource has a directory");
        if let Some(original) = self.original() {
            let backup = fs::symlink_metadata(&original)?;
            if !backup.is_file() {
                return Err(SkillError::invalid(
                    "Skill resource backup is not a regular file",
                ));
            }
            let rollback = tempfile::Builder::new()
                .prefix(".agena-skill-rollback-")
                .tempdir_in(parent)?;
            let restored = rollback.path().join(ORIGINAL);
            fs::hard_link(original, &restored)?;
            fs::rename(restored, &candidate)?;
        } else if candidate.try_exists()? {
            let content = read_file(&candidate, MAX_DOCUMENT_BYTES)?;
            if self.record.created_hash.as_deref() != Some(&hash_bytes(&content)) {
                return Err(SkillError::conflict(
                    "Uncommitted skill resource changed before recovery",
                ));
            }
            fs::remove_file(&candidate)?;
        }
        sync_directory(parent)
    }

    fn retire(self, package: &Path) -> Result<()> {
        // Remove the recovery record from view atomically before cleaning it
        // up, so interruption during cleanup cannot expose a partial journal.
        let cleanup = tempfile::Builder::new()
            .prefix(".agena-skill-cleanup-")
            .tempdir_in(package)?;
        fs::rename(self.directory, cleanup.path().join(JOURNAL))?;
        sync_directory(package)?;
        Ok(())
    }
}

pub(super) fn recover(package: &Path) -> Result<()> {
    if let Some(transaction) = ResourceTransaction::load(package)? {
        if !transaction.is_committed(package)? {
            transaction.restore(package)?;
        }
        transaction.retire(package)?;
    }
    Ok(())
}

pub(super) fn commit_resource(
    package: &Path,
    candidate: &Path,
    existed: bool,
    staged: Option<tempfile::NamedTempFile>,
    state: tempfile::NamedTempFile,
    next_revision: u64,
    commit_state: impl FnOnce(tempfile::NamedTempFile, &Path) -> Result<()>,
) -> Result<()> {
    let transaction =
        ResourceTransaction::prepare(package, candidate, existed, staged.as_ref(), next_revision)?;
    let publication = match staged {
        Some(staged) if existed => persist(staged, candidate),
        Some(staged) => fs::hard_link(staged.path(), candidate).map_err(Into::into),
        None => fs::remove_file(candidate).map_err(Into::into),
    };
    if let Err(error) = publication {
        let _ = transaction.retire(package);
        return Err(error);
    }
    // The state rename commits the new revision. Before that point the journal
    // restores both the old resource and the previous revision after a crash.
    let parent = candidate.parent().expect("resource has a directory");
    let result =
        sync_directory(parent).and_then(|()| commit_state(state, &package.join(STATE_FILE)));
    if let Err(error) = result {
        if let Err(restore) = transaction.restore(package) {
            return Err(SkillError::new(
                SkillErrorKind::Io,
                format!(
                    "{error}. Resource rollback failed: {restore}. Recovery data retained at {}.",
                    transaction.directory.display(),
                ),
            ));
        }
        let _ = transaction.retire(package);
        return Err(error);
    }
    // A committed journal can be retired by the next mutation if cleanup fails.
    if sync_directory(package).is_ok() {
        let _ = transaction.retire(package);
    }
    Ok(())
}

pub(super) fn lock_for_write(package: &Path) -> Result<File> {
    let path = package.join(LOCK);
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            check_lock(&path)?;
            OpenOptions::new().read(true).write(true).open(path)?
        }
        Err(error) => return Err(error.into()),
    };
    file.lock()?;
    Ok(file)
}

fn check_lock(path: &Path) -> std::io::Result<()> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid skill resource lock",
        ));
    }
    Ok(())
}

fn lock_for_read(package: &Path) -> Result<Option<File>> {
    let path = package.join(LOCK);
    match check_lock(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(()) => {}
    }
    let file = File::open(path)?;
    file.lock_shared()?;
    Ok(Some(file))
}

pub(super) fn read<T>(
    package: &Path,
    view: impl Fn(Option<&ResourceTransaction>) -> Result<T>,
) -> Result<T> {
    let locked_view = || {
        let transaction = ResourceTransaction::load(package)?;
        let pending = match transaction.as_ref() {
            Some(transaction) if !transaction.is_committed(package)? => Some(transaction),
            _ => None,
        };
        view(pending)
    };
    if let Some(_lock) = lock_for_read(package)? {
        return locked_view();
    }
    let result = view(None);
    if let Some(_lock) = lock_for_read(package)? {
        // A first writer may have created the lock while we were reading.
        return locked_view();
    }
    result
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> Result<()> {
    File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_directory(_directory: &Path) -> Result<()> {
    Ok(())
}
