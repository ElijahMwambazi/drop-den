//! Ownership of the transfer storage directory.
//!
//! `DROP_DEN_STORAGE_DIR` is operator input, so the backend must never assume that every entry
//! inside it belongs to Drop Den. Destructive cleanup is therefore limited to entries it can
//! prove it created:
//!
//! * The storage root carries a marker file (`.drop-den-storage`) holding a random root id. The
//!   marker is written only into an empty directory, or into a legacy directory in which every
//!   entry is a transfer the database already knows about. Any other non-empty unmarked
//!   directory is refused, and nothing in it is touched.
//! * Each transfer directory has a record, `<root>/.drop-den-records/<transfer id>`, naming the
//!   root id and the transfer id. Records live beside the transfer directories, never inside
//!   them, because a transfer directory holds a client-chosen filename and a payload could
//!   otherwise collide with, or overwrite, its own record. Only a direct, non-symlink child whose
//!   name and record both match is a candidate.
//! * Removal is limited to the transfer's own payload: the record also names the one file
//!   Drop Den put in that directory. Removing a transfer deletes that file and then the
//!   directory only if it is empty. Anything else found inside (a sibling file, a nested
//!   directory, a payload that cannot be established) is preserved and counted, never deleted.
//!
//! A name that merely looks like a UUID or a ZIP file proves nothing and is always preserved.

use crate::models::Transfer;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const ROOT_MARKER: &str = ".drop-den-storage";
pub const RECORDS_DIR: &str = ".drop-den-records";
const FORMAT_VERSION: u64 = 1;
const MAX_RECORD_BYTES: u64 = 1024;

#[derive(Debug)]
pub enum StorageError {
    /// The configured directory cannot safely be used. The message is safe to log.
    Refused(String),
    Io(io::Error),
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageError::Refused(reason) => write!(f, "{reason}"),
            StorageError::Io(error) => write!(f, "storage directory error: {error}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        StorageError::Io(error)
    }
}

/// A verified storage root. Only `open` (and `for_tests`) can construct one.
#[derive(Clone, Debug)]
pub struct StorageRoot {
    path: PathBuf,
    id: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub removed: usize,
    pub preserved_unknown: usize,
}

fn refuse(reason: impl Into<String>) -> StorageError {
    StorageError::Refused(reason.into())
}

fn marker_json(id: &str) -> String {
    serde_json::json!({ "version": FORMAT_VERSION, "root_id": id }).to_string()
}

fn record_json(root_id: &str, transfer_id: &str, payload: Option<&str>) -> String {
    serde_json::json!({
        "version": FORMAT_VERSION,
        "root_id": root_id,
        "transfer_id": transfer_id,
        "payload": payload,
    })
    .to_string()
}

/// A payload is a single plain file name inside the transfer directory.
fn valid_payload_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

struct Record {
    root_id: String,
    payload: Option<String>,
}

fn is_uuid(name: &str) -> bool {
    Uuid::parse_str(name).is_ok_and(|parsed| parsed.hyphenated().to_string() == name)
}

/// Reads a small regular file without following a symlink. `None` for anything else.
async fn read_small_regular_file(path: &Path) -> Option<String> {
    let metadata = tokio::fs::symlink_metadata(path).await.ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_RECORD_BYTES {
        return None;
    }
    tokio::fs::read_to_string(path).await.ok()
}

async fn read_marker(root: &Path) -> Result<Option<String>, StorageError> {
    let path = root.join(ROOT_MARKER);
    match tokio::fs::symlink_metadata(&path).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let parsed = read_small_regular_file(&path)
        .await
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let id = parsed.as_ref().and_then(|value| {
        (value["version"].as_u64() == Some(FORMAT_VERSION))
            .then(|| value["root_id"].as_str())
            .flatten()
            .filter(|id| is_uuid(id))
            .map(str::to_owned)
    });
    id.map(Some).ok_or_else(|| {
        refuse(format!(
            "the storage directory has a {ROOT_MARKER} file that is not a valid Drop Den marker; refusing to use it"
        ))
    })
}

/// The records directory, or `None` if it is missing or is not a real directory.
async fn records_dir(root: &Path) -> Option<PathBuf> {
    let dir = root.join(RECORDS_DIR);
    let metadata = tokio::fs::symlink_metadata(&dir).await.ok()?;
    metadata.file_type().is_dir().then_some(dir)
}

/// Parses a record file. `Some` only for a well-formed record whose transfer id is
/// `transfer_id`. An unusable payload name reads as "no payload".
async fn read_record(path: &Path, transfer_id: &str) -> Option<Record> {
    let text = read_small_regular_file(path).await?;
    let value = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    if value["version"].as_u64() != Some(FORMAT_VERSION)
        || value["transfer_id"].as_str() != Some(transfer_id)
    {
        return None;
    }
    let root_id = value["root_id"]
        .as_str()
        .filter(|id| is_uuid(id))?
        .to_owned();
    let payload = value["payload"]
        .as_str()
        .filter(|name| valid_payload_name(name))
        .map(str::to_owned);
    Some(Record { root_id, payload })
}

async fn read_root_record(root: &Path, transfer_id: &str) -> Option<Record> {
    let dir = records_dir(root).await?;
    read_record(&dir.join(transfer_id), transfer_id).await
}

/// True for an empty regular file named `.gitkeep`, the placeholder the repository ships in
/// its default storage directory.
async fn is_empty_gitkeep(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".gitkeep")
        && tokio::fs::symlink_metadata(path)
            .await
            .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.len() == 0)
}

/// True if `<root>/.drop-den-records` is a real directory holding only well-formed records
/// (possibly from an interrupted adoption). Anything else in it is unknown.
async fn records_dir_holds_only_records(root: &Path) -> bool {
    let Some(dir) = records_dir(root).await else {
        return false;
    };
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return false;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_uuid(&name) || read_record(&entry.path(), &name).await.is_none() {
            return false;
        }
    }
    true
}

async fn write_record(
    root: &Path,
    root_id: &str,
    transfer_id: &str,
    payload: Option<&str>,
) -> io::Result<()> {
    let dir = root.join(RECORDS_DIR);
    match tokio::fs::symlink_metadata(&dir).await {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "records path is not a directory",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            tokio::fs::create_dir(&dir).await?
        }
        Err(error) => return Err(error),
    }
    let path = dir.join(transfer_id);
    // Never write through a symlink planted at the record path.
    if let Ok(metadata) = tokio::fs::symlink_metadata(&path).await {
        if !metadata.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "transfer record path is not a regular file",
            ));
        }
        tokio::fs::remove_file(&path).await?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await?;
    tokio::io::AsyncWriteExt::write_all(
        &mut file,
        record_json(root_id, transfer_id, payload).as_bytes(),
    )
    .await?;
    tokio::io::AsyncWriteExt::flush(&mut file).await
}

impl StorageRoot {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Validates the configured directory and returns a root that cleanup may act on.
    ///
    /// `inventory` maps every transfer id in the database to its stored path, including rows
    /// that startup is about to prune as expired or missing. It is used only to recognise a
    /// legacy installation. `protected` lists paths (the data directory and database) that must not
    /// sit inside the storage root. Nothing is deleted here. A directory that is refused is left
    /// exactly as it was found, except that a missing directory is created.
    pub async fn open(
        path: &Path,
        protected: &[&Path],
        inventory: &HashMap<String, String>,
    ) -> Result<Self, StorageError> {
        match tokio::fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(refuse(
                    "the storage directory is a symbolic link; refusing to use it",
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(refuse("the storage path exists but is not a directory"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tokio::fs::create_dir_all(path).await?;
            }
            Err(error) => return Err(error.into()),
        }

        let canonical = tokio::fs::canonicalize(path).await?;
        if canonical.parent().is_none() {
            return Err(refuse("the storage directory is the filesystem root"));
        }
        for protected_path in protected {
            let protected_canonical = match tokio::fs::canonicalize(protected_path).await {
                Ok(canonical) => canonical,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if protected_canonical.starts_with(&canonical) {
                return Err(refuse(
                    "the storage directory contains the Drop Den data or database; use a separate directory",
                ));
            }
        }

        if let Some(id) = read_marker(path).await? {
            return Ok(Self {
                path: path.to_path_buf(),
                id,
            });
        }
        Self::adopt(path, inventory).await
    }

    /// First use of an unmarked directory. Only an empty directory, or one holding nothing but
    /// transfers the database already owns, may be adopted automatically.
    async fn adopt(path: &Path, inventory: &HashMap<String, String>) -> Result<Self, StorageError> {
        let mut entries = tokio::fs::read_dir(path).await?;
        let mut legacy = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Left by an interrupted earlier adoption; the retry rewrites its records.
            if name == RECORDS_DIR && records_dir_holds_only_records(path).await {
                continue;
            }
            // The repository ships an empty `.gitkeep` in its default storage directory. It is
            // neither evidence of ownership nor a reason to refuse, and it is never touched.
            if is_empty_gitkeep(&entry.path()).await {
                continue;
            }
            let is_known_dir = entry.file_type().await.is_ok_and(|kind| kind.is_dir())
                && inventory.get(&name).is_some_and(|stored_path| {
                    Path::new(stored_path).parent() == Some(entry.path().as_path())
                });
            if !is_known_dir {
                return Err(refuse(
                    "the storage directory is not empty and is not a Drop Den storage directory. \
Nothing was changed or deleted. Point DROP_DEN_STORAGE_DIR at an empty directory, or follow \
the legacy storage migration steps in docs/SECURITY.md",
                ));
            }
            let payload = inventory
                .get(&name)
                .and_then(|stored_path| Path::new(stored_path).file_name())
                .and_then(|file| file.to_str())
                .filter(|file| valid_payload_name(file))
                .map(str::to_owned);
            legacy.push((name, payload));
        }

        let id = Uuid::new_v4().to_string();
        // Records first, marker last: a crash in between leaves an unmarked directory that the
        // next start adopts the same way.
        for (name, payload) in &legacy {
            write_record(path, &id, name, payload.as_deref()).await?;
        }
        let mut marker = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path.join(ROOT_MARKER))
            .await?;
        tokio::io::AsyncWriteExt::write_all(&mut marker, marker_json(&id).as_bytes()).await?;
        tokio::io::AsyncWriteExt::flush(&mut marker).await?;
        if !legacy.is_empty() {
            tracing::info!(
                transfers = legacy.len(),
                "marked existing transfer storage as owned by Drop Den"
            );
        }
        Ok(Self {
            path: path.to_path_buf(),
            id,
        })
    }

    /// Creates `<root>/<transfer_id>` with its ownership record.
    pub async fn create_transfer_dir(&self, transfer_id: &str) -> io::Result<PathBuf> {
        if !is_uuid(transfer_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "transfer id is not a UUID",
            ));
        }
        let dir = self.path.join(transfer_id);
        tokio::fs::create_dir(&dir).await?;
        if let Err(error) = write_record(&self.path, &self.id, transfer_id, None).await {
            let _ = tokio::fs::remove_dir(&dir).await;
            return Err(error);
        }
        Ok(dir)
    }

    /// The record of a direct, non-symlink child directory of this root that carries a record for
    /// this root and for its own name. `None` for anything else.
    async fn owned_record(&self, dir: &Path) -> Option<Record> {
        if dir.parent() != Some(self.path.as_path()) {
            return None;
        }
        let name = dir.file_name()?.to_str()?;
        if !is_uuid(name) {
            return None;
        }
        match tokio::fs::symlink_metadata(dir).await {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            _ => return None,
        }
        read_root_record(&self.path, name)
            .await
            .filter(|record| record.root_id == self.id)
    }

    /// Names the single file Drop Den stores in a transfer directory, so removal can be limited
    /// to it. Call before writing the file.
    pub async fn register_payload(&self, dir: &Path, filename: &str) -> io::Result<()> {
        if !valid_payload_name(filename) || self.owned_record(dir).await.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot register a payload for this directory",
            ));
        }
        let name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        write_record(&self.path, &self.id, name, Some(filename)).await
    }

    /// Removes one transfer's payload and then its directory, if, and only if, this root owns
    /// the directory. Only the payload named in the record is deleted. The directory is removed
    /// only when it is then empty; anything else in it is preserved. Returns whether the
    /// directory is gone.
    pub async fn remove_transfer_dir(&self, dir: &Path) -> bool {
        let Some(record) = self.owned_record(dir).await else {
            tracing::warn!("refusing to remove a directory this storage root does not own");
            return false;
        };
        if let Some(payload) = &record.payload {
            let payload_path = dir.join(payload);
            if tokio::fs::symlink_metadata(&payload_path)
                .await
                .is_ok_and(|metadata| metadata.file_type().is_file())
            {
                if let Err(error) = tokio::fs::remove_file(&payload_path).await {
                    tracing::warn!(error = %error, "failed to remove transfer payload");
                    return false;
                }
            }
        }
        match tokio::fs::remove_dir(dir).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                tracing::warn!(
                    "kept a transfer directory that holds files Drop Den did not store there"
                );
                return false;
            }
        }
        if let (Some(name), Some(records)) = (dir.file_name(), records_dir(&self.path).await) {
            let _ = tokio::fs::remove_file(records.join(name)).await;
        }
        true
    }

    /// Removes owned transfer directories the database no longer references. Every other entry
    /// is preserved; a single sanitised warning reports how many.
    pub async fn reconcile(&self, known: &HashMap<String, Transfer>) -> ReconcileReport {
        let known_ids = known.keys().map(String::as_str).collect::<HashSet<_>>();
        let known_dirs = known
            .values()
            .filter_map(|transfer| Path::new(&transfer.stored_path).parent())
            .collect::<HashSet<_>>();
        let mut report = ReconcileReport::default();
        let Ok(mut entries) = tokio::fs::read_dir(&self.path).await else {
            return report;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ROOT_MARKER || name == RECORDS_DIR {
                continue;
            }
            if known_ids.contains(name.as_str()) || known_dirs.contains(path.as_path()) {
                continue;
            }
            if is_empty_gitkeep(&path).await {
                continue;
            }
            if self.owned_record(&path).await.is_some() && self.remove_transfer_dir(&path).await {
                report.removed += 1;
            } else {
                report.preserved_unknown += 1;
            }
        }
        self.remove_stale_records().await;
        if report.preserved_unknown > 0 {
            tracing::warn!(
                count = report.preserved_unknown,
                "left entries in the storage directory that Drop Den cannot prove it created or that hold other files"
            );
        }
        report
    }

    /// Deletes records whose transfer directory no longer exists.
    async fn remove_stale_records(&self) {
        let Some(records) = records_dir(&self.path).await else {
            return;
        };
        let Ok(mut entries) = tokio::fs::read_dir(&records).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Only a well-formed record for this root is ours to delete.
            if is_uuid(&name)
                && read_record(&entry.path(), &name)
                    .await
                    .is_some_and(|record| record.root_id == self.id)
                && tokio::fs::symlink_metadata(self.path.join(&name))
                    .await
                    .is_err()
            {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }
    }

    #[cfg(test)]
    pub async fn for_tests(path: &Path) -> Self {
        Self::open(path, &[], &HashMap::new())
            .await
            .expect("test storage root")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TransferStatus;
    use chrono::Utc;

    fn temp_root() -> PathBuf {
        std::env::temp_dir().join(format!("drop-den-storage-test-{}", Uuid::new_v4()))
    }

    fn known_transfer(root: &Path, id: &str) -> Transfer {
        let now = Utc::now();
        Transfer {
            id: id.to_owned(),
            filename: "a.txt".into(),
            mime_type: "text/plain".into(),
            size: 1,
            sender_device_id: None,
            target_device_id: None,
            status: TransferStatus::Available,
            stored_path: root.join(id).join("a.txt").to_string_lossy().into_owned(),
            created_at: now,
            expires_at: now + chrono::Duration::hours(1),
        }
    }

    async fn record_matches(root: &Path, root_id: &str, transfer_id: &str) -> bool {
        read_root_record(root, transfer_id)
            .await
            .is_some_and(|record| record.root_id == root_id)
    }

    fn inventory_of(root: &Path, id: &str) -> HashMap<String, String> {
        HashMap::from([(
            id.to_owned(),
            root.join(id).join("a.txt").to_string_lossy().into_owned(),
        )])
    }

    async fn write(path: &Path, text: &str) {
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, text).await.unwrap();
    }

    async fn exists(path: &Path) -> bool {
        tokio::fs::symlink_metadata(path).await.is_ok()
    }

    #[tokio::test]
    async fn empty_directory_is_adopted_and_marked() {
        let root = temp_root();
        tokio::fs::create_dir_all(&root).await.unwrap();
        StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .unwrap();
        assert!(exists(&root.join(ROOT_MARKER)).await);
        // A second start reuses the same marker.
        let first = read_marker(&root).await.unwrap();
        StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .unwrap();
        assert_eq!(first, read_marker(&root).await.unwrap());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn unknown_non_empty_directory_is_refused_and_untouched() {
        let root = temp_root();
        write(&root.join("notes.txt"), "keep").await;
        write(&root.join(Uuid::new_v4().to_string()).join("a.txt"), "keep").await;
        let error = StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Refused(_)));
        assert!(!exists(&root.join(ROOT_MARKER)).await);
        assert!(exists(&root.join("notes.txt")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn legacy_directory_of_known_transfers_is_adopted_with_records() {
        let root = temp_root();
        let id = Uuid::new_v4().to_string();
        write(&root.join(&id).join("a.txt"), "data").await;
        let inventory = inventory_of(&root, &id);
        let storage = StorageRoot::open(&root, &[], &inventory).await.unwrap();
        assert!(record_matches(&root, &storage.id, &id).await);
        assert!(exists(&root.join(&id).join("a.txt")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn legacy_directory_with_one_unknown_entry_is_refused() {
        let root = temp_root();
        let id = Uuid::new_v4().to_string();
        write(&root.join(&id).join("a.txt"), "data").await;
        write(&root.join("Documents").join("report.txt"), "mine").await;
        let inventory = inventory_of(&root, &id);
        assert!(StorageRoot::open(&root, &[], &inventory).await.is_err());
        assert!(!exists(&root.join(ROOT_MARKER)).await);
        assert!(!exists(&root.join(RECORDS_DIR)).await);
        assert!(exists(&root.join("Documents").join("report.txt")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn invalid_marker_is_refused() {
        for content in ["", "not json", r#"{"version":2,"root_id":"x"}"#] {
            let root = temp_root();
            write(&root.join(ROOT_MARKER), content).await;
            assert!(StorageRoot::open(&root, &[], &HashMap::new())
                .await
                .is_err());
            tokio::fs::remove_dir_all(root).await.unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_root_or_marker_is_refused() {
        let base = temp_root();
        let real = base.join("real");
        tokio::fs::create_dir_all(&real).await.unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(StorageRoot::open(&link, &[], &HashMap::new())
            .await
            .is_err());

        let marker_target = base.join("elsewhere");
        write(&marker_target, &marker_json(&Uuid::new_v4().to_string())).await;
        let root = base.join("root");
        tokio::fs::create_dir_all(&root).await.unwrap();
        std::os::unix::fs::symlink(&marker_target, root.join(ROOT_MARKER)).unwrap();
        assert!(StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .is_err());
        tokio::fs::remove_dir_all(base).await.unwrap();
    }

    #[tokio::test]
    async fn root_containing_the_database_is_refused() {
        let base = temp_root();
        let database = base.join("drop-den.sqlite");
        write(&database, "db").await;
        let error = StorageRoot::open(&base, &[database.as_path()], &HashMap::new())
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Refused(_)));
        assert!(exists(&database).await);
        assert!(!exists(&base.join(ROOT_MARKER)).await);
        tokio::fs::remove_dir_all(base).await.unwrap();
    }

    #[tokio::test]
    async fn reconcile_removes_only_owned_orphans() {
        let root = temp_root();
        let storage = StorageRoot::for_tests(&root).await;

        let kept_id = Uuid::new_v4().to_string();
        let kept_dir = storage.create_transfer_dir(&kept_id).await.unwrap();
        write(&kept_dir.join("a.txt"), "live").await;
        let known = HashMap::from([(kept_id.clone(), known_transfer(&root, &kept_id))]);

        let orphan_id = Uuid::new_v4().to_string();
        let orphan = storage.create_transfer_dir(&orphan_id).await.unwrap();
        storage.register_payload(&orphan, "a.txt").await.unwrap();
        write(&orphan.join("a.txt"), "orphan").await;

        // Unowned lookalikes and unrelated files.
        let bare_uuid = root.join(Uuid::new_v4().to_string());
        write(&bare_uuid.join("a.txt"), "other").await;
        let other_root = Uuid::new_v4().to_string();
        let foreign_id = Uuid::new_v4().to_string();
        let foreign = root.join(&foreign_id);
        write(&foreign.join("a.txt"), "other").await;
        write(
            &root.join(RECORDS_DIR).join(&foreign_id),
            &record_json(&other_root, &foreign_id, None),
        )
        .await;
        let mismatched_id = Uuid::new_v4().to_string();
        let mismatched = root.join(&mismatched_id);
        write(&mismatched.join("a.txt"), "other").await;
        write(
            &root.join(RECORDS_DIR).join(&mismatched_id),
            &record_json(&storage.id, &Uuid::new_v4().to_string(), None),
        )
        .await;
        let zip = root.join(format!(".download-{}.zip", Uuid::new_v4()));
        write(&zip, "zip").await;
        let inbox = root.join("inbox");
        write(&inbox.join("keep.txt"), "mine").await;
        let loose = root.join("report.docx");
        write(&loose, "mine").await;

        let report = storage.reconcile(&known).await;

        assert_eq!(report.removed, 1);
        assert_eq!(report.preserved_unknown, 6);
        assert!(!exists(&orphan).await);
        assert!(exists(&kept_dir.join("a.txt")).await);
        for preserved in [&bare_uuid, &foreign, &mismatched, &zip, &inbox, &loose] {
            assert!(exists(preserved).await, "{preserved:?} must survive");
        }
        assert!(exists(&root.join(ROOT_MARKER)).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn payload_named_like_a_record_neither_breaks_adoption_nor_removal() {
        // Legacy transfer whose client-chosen filename equals the old in-directory record name.
        let root = temp_root();
        let id = Uuid::new_v4().to_string();
        write(&root.join(&id).join(".drop-den-transfer"), "payload").await;
        let inventory = HashMap::from([(
            id.clone(),
            root.join(&id)
                .join(".drop-den-transfer")
                .to_string_lossy()
                .into_owned(),
        )]);
        let storage = StorageRoot::open(&root, &[], &inventory).await.unwrap();
        let payload = tokio::fs::read_to_string(root.join(&id).join(".drop-den-transfer"))
            .await
            .unwrap();
        assert_eq!(payload, "payload");

        // New upload with the same filename: the payload cannot clobber the record.
        let new_id = Uuid::new_v4().to_string();
        let dir = storage.create_transfer_dir(&new_id).await.unwrap();
        storage
            .register_payload(&dir, ".drop-den-transfer")
            .await
            .unwrap();
        write(&dir.join(".drop-den-transfer"), "overwritten").await;
        assert!(storage.remove_transfer_dir(&dir).await);
        assert!(!exists(&dir).await);
        assert!(!exists(&root.join(RECORDS_DIR).join(&new_id)).await);
        assert!(exists(&root.join(ROOT_MARKER)).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn interrupted_adoption_is_resumed_on_the_next_start() {
        let root = temp_root();
        let id = Uuid::new_v4().to_string();
        write(&root.join(&id).join("a.txt"), "data").await;
        let inventory = inventory_of(&root, &id);
        // A crash after records were written but before the marker.
        write_record(&root, &Uuid::new_v4().to_string(), &id, Some("a.txt"))
            .await
            .unwrap();
        assert!(!exists(&root.join(ROOT_MARKER)).await);

        let storage = StorageRoot::open(&root, &[], &inventory).await.unwrap();
        assert!(record_matches(&root, &storage.id, &id).await);
        assert!(exists(&root.join(&id).join("a.txt")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn unrecognised_records_directory_blocks_adoption() {
        let root = temp_root();
        write(&root.join(RECORDS_DIR).join("notes.txt"), "mine").await;
        assert!(StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .is_err());
        assert!(exists(&root.join(RECORDS_DIR).join("notes.txt")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn reconcile_keeps_unrecognised_files_in_the_records_directory() {
        let root = temp_root();
        let storage = StorageRoot::for_tests(&root).await;
        let id = Uuid::new_v4().to_string();
        storage.create_transfer_dir(&id).await.unwrap();
        let notes = root.join(RECORDS_DIR).join("notes.txt");
        write(&notes, "mine").await;
        let wrong_root = root.join(RECORDS_DIR).join(Uuid::new_v4().to_string());
        let wrong_id = wrong_root
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        write(
            &wrong_root,
            &record_json(&Uuid::new_v4().to_string(), &wrong_id, None),
        )
        .await;
        let garbage = root.join(RECORDS_DIR).join(Uuid::new_v4().to_string());
        write(&garbage, "not a record").await;

        storage.reconcile(&HashMap::new()).await;

        assert!(exists(&notes).await);
        assert!(exists(&wrong_root).await);
        assert!(exists(&garbage).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn removal_deletes_only_the_payload_and_keeps_everything_else() {
        let root = temp_root();
        let storage = StorageRoot::for_tests(&root).await;
        let id = Uuid::new_v4().to_string();
        let dir = storage.create_transfer_dir(&id).await.unwrap();
        storage.register_payload(&dir, "a.txt").await.unwrap();
        write(&dir.join("a.txt"), "payload").await;
        write(&dir.join("keep.txt"), "mine").await;
        write(&dir.join("nested").join("deep.txt"), "mine").await;

        assert!(!storage.remove_transfer_dir(&dir).await);
        assert!(!exists(&dir.join("a.txt")).await);
        assert!(exists(&dir.join("keep.txt")).await);
        assert!(exists(&dir.join("nested").join("deep.txt")).await);
        // The directory stays owned, and reconciliation preserves it as well.
        let report = storage.reconcile(&HashMap::new()).await;
        assert_eq!(report.removed, 0);
        assert_eq!(report.preserved_unknown, 1);
        assert!(exists(&dir.join("keep.txt")).await);
        assert!(exists(&dir.join("nested").join("deep.txt")).await);

        // Once the extras are gone the directory can be removed normally.
        tokio::fs::remove_file(dir.join("keep.txt")).await.unwrap();
        tokio::fs::remove_dir_all(dir.join("nested")).await.unwrap();
        assert!(storage.remove_transfer_dir(&dir).await);
        assert!(!exists(&dir).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn legacy_transfer_with_missing_payload_keeps_unrelated_files_through_startup() {
        let root = temp_root();
        let id = Uuid::new_v4().to_string();
        write(&root.join(&id).join("keep.txt"), "mine").await;
        // The database row names a.txt, which no longer exists; loading drops the row.
        let inventory = inventory_of(&root, &id);
        let storage = StorageRoot::open(&root, &[], &inventory).await.unwrap();
        let report = storage.reconcile(&HashMap::new()).await;
        assert_eq!(report.removed, 0);
        assert!(exists(&root.join(&id).join("keep.txt")).await);
        // And again on the next start.
        let storage = StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .unwrap();
        storage.reconcile(&HashMap::new()).await;
        assert!(exists(&root.join(&id).join("keep.txt")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn shipped_gitkeep_is_preserved_and_ignored_at_first_start_and_restart() {
        let root = temp_root();
        write(&root.join(".gitkeep"), "").await;
        let storage = StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .unwrap();
        assert!(exists(&root.join(ROOT_MARKER)).await);
        assert!(exists(&root.join(".gitkeep")).await);
        let report = storage.reconcile(&HashMap::new()).await;
        assert_eq!(report, ReconcileReport::default());
        StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .unwrap();
        assert!(exists(&root.join(".gitkeep")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn gitkeep_does_not_excuse_other_or_unusual_entries() {
        // An unrelated file beside the placeholder is still refused.
        let root = temp_root();
        write(&root.join(".gitkeep"), "").await;
        write(&root.join("notes.txt"), "mine").await;
        assert!(StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .is_err());
        assert!(!exists(&root.join(ROOT_MARKER)).await);
        assert!(exists(&root.join(".gitkeep")).await);
        tokio::fs::remove_dir_all(root).await.unwrap();

        // A `.gitkeep` with content, or a directory of that name, is not the placeholder.
        let root = temp_root();
        write(&root.join(".gitkeep"), "content").await;
        assert!(StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .is_err());
        tokio::fs::remove_dir_all(&root).await.unwrap();
        let root = temp_root();
        tokio::fs::create_dir_all(root.join(".gitkeep"))
            .await
            .unwrap();
        assert!(StorageRoot::open(&root, &[], &HashMap::new())
            .await
            .is_err());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn stale_records_are_pruned_by_reconcile() {
        let root = temp_root();
        let storage = StorageRoot::for_tests(&root).await;
        let id = Uuid::new_v4().to_string();
        let dir = storage.create_transfer_dir(&id).await.unwrap();
        tokio::fs::remove_dir(&dir).await.unwrap();
        assert!(exists(&root.join(RECORDS_DIR).join(&id)).await);
        storage.reconcile(&HashMap::new()).await;
        assert!(!exists(&root.join(RECORDS_DIR).join(&id)).await);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconcile_never_follows_a_symlink() {
        let base = temp_root();
        let root = base.join("root");
        let storage = StorageRoot::for_tests(&root).await;
        let outside = base.join("outside");
        write(&outside.join("keep.txt"), "mine").await;
        let id = Uuid::new_v4().to_string();
        std::os::unix::fs::symlink(&outside, root.join(&id)).unwrap();
        storage.reconcile(&HashMap::new()).await;
        assert!(exists(&outside.join("keep.txt")).await);
        assert!(!storage.remove_transfer_dir(&root.join(&id)).await);
        assert!(exists(&outside.join("keep.txt")).await);
        tokio::fs::remove_dir_all(base).await.unwrap();
    }

    #[tokio::test]
    async fn remove_transfer_dir_refuses_unowned_or_foreign_paths() {
        let base = temp_root();
        let root = base.join("root");
        let storage = StorageRoot::for_tests(&root).await;
        let unowned = root.join(Uuid::new_v4().to_string());
        write(&unowned.join("a.txt"), "x").await;
        let outside = base.join("outside");
        write(&outside.join("a.txt"), "x").await;
        let nested_id = Uuid::new_v4().to_string();
        let owned = storage.create_transfer_dir(&nested_id).await.unwrap();
        let nested = owned.join("nested");
        write(&nested.join("a.txt"), "x").await;

        assert!(!storage.remove_transfer_dir(&unowned).await);
        assert!(!storage.remove_transfer_dir(&outside).await);
        assert!(!storage.remove_transfer_dir(&root).await);
        assert!(!storage.remove_transfer_dir(&nested).await);
        assert!(!storage.remove_transfer_dir(&owned.join("..")).await);
        for path in [&unowned, &outside, &nested, &owned] {
            assert!(exists(path).await, "{path:?} must survive");
        }
        // No payload was registered, and the directory is not empty, so it is kept.
        assert!(!storage.remove_transfer_dir(&owned).await);
        assert!(exists(&nested.join("a.txt")).await);
        tokio::fs::remove_dir_all(base).await.unwrap();
    }
}
