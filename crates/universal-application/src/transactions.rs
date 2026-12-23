//! Crash-recoverable filesystem transactions for destructive output operations.
//!
//! A transaction journal is written beside the affected output directory as a
//! private `.universal-transaction-<id>.json` file. Every phase transition is
//! persisted before the next filesystem operation, so an interrupted
//! replacement or restore can be rolled back or completed on the next run.
//! Recovery validates that every path recorded in a journal is a sibling of
//! the journal itself before touching anything.

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{ApplicationError, UniversalApplication};
use universal_core::Envelope;

const TRANSACTION_PREFIX: &str = ".universal-transaction-";
const TRANSACTION_SUFFIX: &str = ".json";
const MAX_TRANSACTION_SCAN_ENTRIES: usize = 100_000;
const MAX_TRANSACTION_DEPTH: usize = 64;
const MAX_TRANSACTIONS: usize = 1024;
const MAX_JOURNAL_BYTES: u64 = 64 * 1024;

pub const RECOVERY_CONFIRMATION: &str = "UNIVERSAL-RECOVER-CONFIRMED";

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

fn journal_name(transaction_id: &str) -> String {
    format!("{TRANSACTION_PREFIX}{transaction_id}{TRANSACTION_SUFFIX}")
}

/// A journaled filesystem transaction.
pub struct TransactionJournal {
    path: PathBuf,
    transaction_id: String,
    operation: &'static str,
    destination: PathBuf,
    staging: Option<PathBuf>,
    backup: Option<PathBuf>,
    committed: bool,
}

impl TransactionJournal {
    pub fn begin(
        parent: &Path,
        operation: &'static str,
        destination: &Path,
        staging: Option<&Path>,
        backup: Option<&Path>,
    ) -> Result<Self, ApplicationError> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?
            .as_nanos();
        let transaction_id = format!("{}-{nonce}", std::process::id());
        if transaction_id
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || byte == b'-'))
        {
            return Err(ApplicationError::UnsafeOutput(
                "transaction ID contains unsafe characters".to_string(),
            ));
        }
        let journal = Self {
            path: parent.join(journal_name(&transaction_id)),
            transaction_id,
            operation,
            destination: destination.to_path_buf(),
            staging: staging.map(Path::to_path_buf),
            backup: backup.map(Path::to_path_buf),
            committed: false,
        };
        journal.write("staged")?;
        Ok(journal)
    }

    pub fn advance(&self, phase: &str) -> Result<(), ApplicationError> {
        self.write(phase)
    }

    pub fn commit(mut self) -> Result<(), ApplicationError> {
        match fs::remove_file(&self.path) {
            Ok(()) => {
                self.committed = true;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.committed = true;
                Ok(())
            }
            Err(error) => Err(ApplicationError::Io(error)),
        }
    }

    fn write(&self, phase: &str) -> Result<(), ApplicationError> {
        let record = serde_json::json!({
            "schema_version": 1,
            "transaction_id": self.transaction_id,
            "operation": self.operation,
            "destination": self.destination,
            "staging": self.staging,
            "backup": self.backup,
            "phase": phase,
            "process_id": std::process::id(),
            "created_at_unix_ms": unix_time_ms()
        });
        let bytes = serde_json::to_vec_pretty(&record)
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
        // Write a fresh private file and rename it over the journal instead of
        // truncating whatever now sits at the journal path: a swapped symlink
        // is replaced, never followed.
        let parent = self.path.parent().ok_or_else(|| {
            ApplicationError::UnsafeOutput(
                "transaction journal has no parent directory".to_string(),
            )
        })?;
        let file_name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "journal".to_string());
        let temporary = parent.join(format!(
            ".{file_name}.tmp-{}-{}",
            std::process::id(),
            JOURNAL_WRITE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let write = (|| -> Result<(), ApplicationError> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            use std::io::Write;
            let mut file = options.open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)?;
            Ok(())
        })();
        if write.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        write
    }
}

static JOURNAL_WRITE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryRecord {
    pub journal: String,
    pub transaction_id: String,
    pub operation: String,
    pub phase: String,
    pub action: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryReport {
    pub schema_version: u32,
    pub dry_run: bool,
    pub scanned_journals: usize,
    pub recovered: Vec<RecoveryRecord>,
    pub incomplete: Vec<RecoveryRecord>,
}

struct ParsedJournal {
    path: PathBuf,
    transaction_id: String,
    operation: String,
    phase: String,
    destination: PathBuf,
    staging: Option<PathBuf>,
    backup: Option<PathBuf>,
}

fn parse_journal(path: &Path, parent: &Path) -> Result<ParsedJournal, ApplicationError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(ApplicationError::UnsafeOutput(format!(
            "transaction journal is not a regular file: {}",
            path.display()
        )));
    }
    if metadata.len() > MAX_JOURNAL_BYTES {
        return Err(ApplicationError::UnsafeOutput(format!(
            "transaction journal exceeds the {MAX_JOURNAL_BYTES}-byte limit: {}",
            path.display()
        )));
    }
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?).map_err(|error| {
        ApplicationError::UnsafeOutput(format!("invalid transaction journal: {error}"))
    })?;
    let transaction_id = value["transaction_id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .ok_or_else(|| {
            ApplicationError::UnsafeOutput("transaction journal has an invalid ID".to_string())
        })?;
    if path.file_name().and_then(|name| name.to_str())
        != Some(journal_name(transaction_id).as_str())
    {
        return Err(ApplicationError::UnsafeOutput(
            "transaction journal name does not match its recorded ID".to_string(),
        ));
    }
    if value["schema_version"].as_u64() != Some(1) {
        return Err(ApplicationError::UnsafeOutput(
            "transaction journal has an unsupported schema version".to_string(),
        ));
    }
    let sibling = |field: &str| -> Result<Option<PathBuf>, ApplicationError> {
        match value.get(field) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(value) => {
                let path = value.as_str().ok_or_else(|| {
                    ApplicationError::UnsafeOutput(format!(
                        "transaction journal `{field}` is not a path"
                    ))
                })?;
                let path = PathBuf::from(path);
                if !path.is_absolute()
                    || path.parent() != Some(parent)
                    || path.file_name().is_none()
                {
                    return Err(ApplicationError::UnsafeOutput(format!(
                        "transaction journal `{field}` is not a sibling of the journal"
                    )));
                }
                Ok(Some(path))
            }
        }
    };
    let destination = sibling("destination")?.ok_or_else(|| {
        ApplicationError::UnsafeOutput("transaction journal has no destination".to_string())
    })?;
    let staging = sibling("staging")?;
    let backup = sibling("backup")?;
    let recorded = [
        ("destination", Some(&destination)),
        ("staging", staging.as_ref()),
        ("backup", backup.as_ref()),
    ];
    for (field, candidate) in recorded {
        let Some(candidate) = candidate else { continue };
        if candidate == path {
            return Err(ApplicationError::UnsafeOutput(format!(
                "transaction journal `{field}` references the journal itself"
            )));
        }
        if field != "destination"
            && !candidate
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        {
            return Err(ApplicationError::UnsafeOutput(format!(
                "transaction journal `{field}` is not a private sibling directory"
            )));
        }
    }
    if staging.is_some() && staging == backup
        || staging.as_deref() == Some(destination.as_path())
        || backup.as_deref() == Some(destination.as_path())
    {
        return Err(ApplicationError::UnsafeOutput(
            "transaction journal records the same path for different roles".to_string(),
        ));
    }
    Ok(ParsedJournal {
        path: path.to_path_buf(),
        transaction_id: transaction_id.to_string(),
        operation: value["operation"].as_str().unwrap_or("unknown").to_string(),
        phase: value["phase"].as_str().unwrap_or("unknown").to_string(),
        destination,
        staging,
        backup,
    })
}

/// Refuse to delete or rename through a symlink, junction or other reparse
/// point. Recovery paths come from a journal, which is data, not authority.
fn require_real_directory(path: &Path) -> Result<(), ApplicationError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ApplicationError::UnsafeOutput(format!(
            "transaction path is not a regular directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn scan_journals(root: &Path) -> Result<Vec<ParsedJournal>, ApplicationError> {
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut journals = Vec::new();
    let mut scanned = 0usize;
    while let Some((directory, depth)) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            scanned += 1;
            if scanned > MAX_TRANSACTION_SCAN_ENTRIES {
                return Err(universal_project::ProjectError::Scan(format!(
                    "transaction scan exceeds the {MAX_TRANSACTION_SCAN_ENTRIES}-entry limit"
                ))
                .into());
            }
            let entry = entry?;
            let file_type = entry.file_type()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if file_type.is_dir() {
                if crate::is_ignored_history_directory(&name) {
                    continue;
                }
                if depth >= MAX_TRANSACTION_DEPTH {
                    return Err(universal_project::ProjectError::Scan(format!(
                        "transaction scan exceeds the maximum directory depth of {MAX_TRANSACTION_DEPTH}"
                    ))
                    .into());
                }
                pending.push((entry.path(), depth + 1));
                continue;
            }
            if !file_type.is_file()
                || !name.starts_with(TRANSACTION_PREFIX)
                || !name.ends_with(TRANSACTION_SUFFIX)
            {
                continue;
            }
            if journals.len() >= MAX_TRANSACTIONS {
                return Err(universal_project::ProjectError::Scan(format!(
                    "transaction scan exceeds the {MAX_TRANSACTIONS}-journal limit"
                ))
                .into());
            }
            let parent = entry
                .path()
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| {
                    ApplicationError::UnsafeOutput("transaction journal has no parent".to_string())
                })?;
            journals.push(parse_journal(&entry.path(), &parent)?);
        }
    }
    journals.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(journals)
}

impl UniversalApplication {
    pub fn recover_transactions(
        &self,
        directory: &Path,
        run: bool,
        confirmation: Option<&str>,
    ) -> Result<Envelope<RecoveryReport>, ApplicationError> {
        if run && confirmation != Some(RECOVERY_CONFIRMATION) {
            return Err(ApplicationError::UnsafeOutput(format!(
                "recovery requires the exact typed confirmation {RECOVERY_CONFIRMATION}"
            )));
        }
        let root = directory.canonicalize()?;
        let journals = scan_journals(&root)?;
        let mut report = RecoveryReport {
            schema_version: 1,
            dry_run: !run,
            scanned_journals: journals.len(),
            recovered: Vec::new(),
            incomplete: Vec::new(),
        };
        for journal in journals {
            let destination_exists = journal.destination.exists();
            let staging_exists = journal.staging.as_ref().is_some_and(|path| path.exists());
            let backup_exists = journal.backup.as_ref().is_some_and(|path| path.exists());
            let (action, complete) = match journal.phase.as_str() {
                "staged" => {
                    if run && staging_exists {
                        let staging = journal.staging.as_ref().expect("staging path");
                        require_real_directory(staging)?;
                        fs::remove_dir_all(staging)?;
                    }
                    ("discarded-staging", true)
                }
                "destination-moved" | "published" => {
                    if !destination_exists && backup_exists {
                        if run {
                            let backup = journal.backup.as_ref().expect("backup path");
                            require_real_directory(backup)?;
                            fs::rename(backup, &journal.destination)?;
                            if staging_exists {
                                let staging = journal.staging.as_ref().expect("staging path");
                                require_real_directory(staging)?;
                                fs::remove_dir_all(staging)?;
                            }
                        }
                        ("restored-backup", true)
                    } else if destination_exists {
                        if run && staging_exists {
                            let staging = journal.staging.as_ref().expect("staging path");
                            require_real_directory(staging)?;
                            fs::remove_dir_all(staging)?;
                        }
                        ("kept-published-output", true)
                    } else {
                        ("unresolved", false)
                    }
                }
                _ => ("unresolved", false),
            };
            let record = RecoveryRecord {
                journal: journal.path.to_string_lossy().to_string(),
                transaction_id: journal.transaction_id,
                operation: journal.operation,
                phase: journal.phase,
                action: action.to_string(),
            };
            if complete {
                if run {
                    fs::remove_file(&journal.path)?;
                }
                report.recovered.push(record);
            } else {
                report.incomplete.push(record);
            }
        }
        Ok(Envelope::success(
            if run { "recovered" } else { "inspected" },
            report,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir() -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "universal-transaction-test-{}-{nonce}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    }

    fn write_journal(
        parent: &Path,
        id: &str,
        phase: &str,
        destination: &Path,
        staging: Option<&Path>,
        backup: Option<&Path>,
    ) {
        let record = serde_json::json!({
            "schema_version": 1,
            "transaction_id": id,
            "operation": "replace-scaffold",
            "destination": destination,
            "staging": staging,
            "backup": backup,
            "phase": phase,
            "process_id": 1,
            "created_at_unix_ms": 1
        });
        fs::write(
            parent.join(journal_name(id)),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn inspects_without_modifying_and_requires_confirmation_to_run() {
        let root = temp_dir();
        let destination = root.join("output");
        let staging = root.join(".stage");
        fs::create_dir(&destination).unwrap();
        fs::create_dir(&staging).unwrap();
        write_journal(&root, "tx-1", "staged", &destination, Some(&staging), None);

        let report = UniversalApplication
            .recover_transactions(&root, false, None)
            .unwrap();
        assert!(report.data.dry_run);
        assert_eq!(report.data.recovered[0].action, "discarded-staging");
        assert!(staging.exists());
        assert!(root.join(journal_name("tx-1")).exists());

        let unconfirmed = UniversalApplication.recover_transactions(&root, true, None);
        assert!(matches!(
            unconfirmed,
            Err(ApplicationError::UnsafeOutput(_))
        ));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovers_each_journal_phase_and_reports_unresolved_state() {
        let root = temp_dir();

        // staged: rollback removes the staging directory.
        let destination = root.join("staged-output");
        let staging = root.join(".staged-staging");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep.txt"), "old").unwrap();
        fs::create_dir(&staging).unwrap();
        write_journal(
            &root,
            "tx-staged",
            "staged",
            &destination,
            Some(&staging),
            None,
        );

        // destination-moved: the destination is missing and must be restored.
        let moved_destination = root.join("moved-output");
        let moved_staging = root.join(".moved-staging");
        let moved_backup = root.join(".moved-backup");
        fs::create_dir(&moved_staging).unwrap();
        fs::create_dir(&moved_backup).unwrap();
        fs::write(moved_backup.join("restored.txt"), "backup").unwrap();
        write_journal(
            &root,
            "tx-moved",
            "destination-moved",
            &moved_destination,
            Some(&moved_staging),
            Some(&moved_backup),
        );

        // published: the new output stays and the journal is cleared.
        let published_destination = root.join("published-output");
        let published_backup = root.join(".published-backup");
        fs::create_dir(&published_destination).unwrap();
        fs::create_dir(&published_backup).unwrap();
        write_journal(
            &root,
            "tx-published",
            "published",
            &published_destination,
            None,
            Some(&published_backup),
        );

        // unresolved: neither destination nor backup exists.
        let lost_destination = root.join("lost-output");
        write_journal(
            &root,
            "tx-lost",
            "destination-moved",
            &lost_destination,
            None,
            None,
        );

        let report = UniversalApplication
            .recover_transactions(&root, true, Some(RECOVERY_CONFIRMATION))
            .unwrap();
        assert_eq!(report.data.scanned_journals, 4);
        assert_eq!(report.data.recovered.len(), 3);
        assert_eq!(report.data.incomplete.len(), 1);
        assert_eq!(report.data.incomplete[0].transaction_id, "tx-lost");
        assert!(root.join(journal_name("tx-lost")).exists());

        assert!(!staging.exists());
        assert_eq!(
            fs::read_to_string(destination.join("keep.txt")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(moved_destination.join("restored.txt")).unwrap(),
            "backup"
        );
        assert!(!moved_staging.exists());
        assert!(published_destination.exists());
        assert!(!root.join(journal_name("tx-published")).exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_journals_that_reference_paths_outside_their_directory() {
        let root = temp_dir();
        let outside = temp_dir();
        let destination = outside.join("output");
        fs::create_dir(&destination).unwrap();
        write_journal(
            &root,
            "tx-escape",
            "destination-moved",
            &destination,
            None,
            None,
        );

        let error = UniversalApplication
            .recover_transactions(&root, false, None)
            .unwrap_err();
        assert!(
            matches!(error, ApplicationError::UnsafeOutput(_)),
            "{error}"
        );

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn rejects_tampered_journal_metadata() {
        let root = temp_dir();
        let destination = root.join("output");
        fs::create_dir(&destination).unwrap();

        // Journal file name must match the recorded transaction ID.
        let record = serde_json::json!({
            "schema_version": 1,
            "transaction_id": "tx-1",
            "operation": "replace-scaffold",
            "destination": destination,
            "staging": null,
            "backup": null,
            "phase": "staged",
            "process_id": 1,
            "created_at_unix_ms": 1
        });
        let mismatch = root.join(journal_name("tx-other"));
        fs::write(&mismatch, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(matches!(
            UniversalApplication.recover_transactions(&root, false, None),
            Err(ApplicationError::UnsafeOutput(_))
        ));
        fs::remove_file(&mismatch).unwrap();

        // Unsupported schema versions are refused.
        let mut unsupported = record.clone();
        unsupported["schema_version"] = serde_json::json!(2);
        let path = root.join(journal_name("tx-1"));
        fs::write(&path, serde_json::to_vec(&unsupported).unwrap()).unwrap();
        assert!(matches!(
            UniversalApplication.recover_transactions(&root, false, None),
            Err(ApplicationError::UnsafeOutput(_))
        ));
        fs::remove_file(&path).unwrap();

        // Recorded paths must be private siblings, distinct, and not the journal.
        for tampered in [
            serde_json::json!({"staging": root.join("visible-staging")}),
            serde_json::json!({"staging": root.join(".staging"), "backup": root.join(".staging")}),
            serde_json::json!({"destination": path.clone()}),
            serde_json::json!({"destination": "relative-output"}),
        ] {
            let mut record = record.clone();
            for (key, value) in tampered.as_object().unwrap() {
                record[key] = value.clone();
            }
            fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
            assert!(
                matches!(
                    UniversalApplication.recover_transactions(&root, false, None),
                    Err(ApplicationError::UnsafeOutput(_))
                ),
                "accepted tampered journal {tampered}"
            );
            fs::remove_file(&path).unwrap();
        }

        // Oversized and non-file journals are refused.
        fs::write(&path, vec![b' '; (MAX_JOURNAL_BYTES + 1) as usize]).unwrap();
        assert!(matches!(
            UniversalApplication.recover_transactions(&root, false, None),
            Err(ApplicationError::UnsafeOutput(_))
        ));
        fs::remove_file(&path).unwrap();
        // A directory that merely shares the journal name is not a journal and
        // is ignored by the scanner instead of being read.
        fs::create_dir(&path).unwrap();
        let report = UniversalApplication
            .recover_transactions(&root, false, None)
            .unwrap();
        assert_eq!(report.data.scanned_journals, 0);
        fs::remove_dir(&path).unwrap();

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn recovery_refuses_symlinked_staging_directories() {
        let root = temp_dir();
        let destination = root.join("output");
        fs::create_dir(&destination).unwrap();
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("victim.txt"), "victim").unwrap();
        let staging = root.join(".universal-staging-linked");
        std::os::unix::fs::symlink(&outside, &staging).unwrap();
        write_journal(
            &root,
            "tx-linked",
            "staged",
            &destination,
            Some(&staging),
            None,
        );

        let error = UniversalApplication
            .recover_transactions(&root, true, Some(RECOVERY_CONFIRMATION))
            .unwrap_err();
        assert!(matches!(error, ApplicationError::UnsafeOutput(_)));
        assert_eq!(
            fs::read_to_string(outside.join("victim.txt")).unwrap(),
            "victim"
        );
        fs::remove_file(&staging).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn recovery_refuses_junction_staging_directories() {
        let root = temp_dir();
        let destination = root.join("output");
        fs::create_dir(&destination).unwrap();
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("victim.txt"), "victim").unwrap();
        let staging = root.join(".universal-staging-junction");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&staging)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success(), "could not create junction");
        write_journal(
            &root,
            "tx-junction",
            "staged",
            &destination,
            Some(&staging),
            None,
        );

        let error = UniversalApplication
            .recover_transactions(&root, true, Some(RECOVERY_CONFIRMATION))
            .unwrap_err();
        assert!(matches!(error, ApplicationError::UnsafeOutput(_)));
        assert_eq!(
            fs::read_to_string(outside.join("victim.txt")).unwrap(),
            "victim"
        );
        let _ = fs::remove_dir(&staging);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn successful_replacement_leaves_no_journal_behind() {
        let root = temp_dir();
        let destination = root.join("existing");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep.txt"), "original").unwrap();
        let spec = crate::ArchitectureSpec {
            schema_version: 1,
            project_name: "journal-replacement".to_string(),
            mode: "scaffold".to_string(),
            targets: std::collections::BTreeMap::from([(
                "frontend".to_string(),
                universal_core::TargetSpec {
                    language: "typescript".to_string(),
                    framework: Some("react".to_string()),
                    platform: Some("web".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        UniversalApplication
            .replace_scaffold(&spec, &destination, "UNIVERSAL-REPLACE-CONFIRMED")
            .unwrap();

        assert!(destination.join("frontend/package.json").is_file());
        let journals = fs::read_dir(&root)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(TRANSACTION_PREFIX)
            })
            .count();
        assert_eq!(journals, 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn phase_writes_replace_a_swapped_journal_link_instead_of_truncating_its_target() {
        let root = temp_dir();
        let destination = root.join("output");
        fs::create_dir(&destination).unwrap();
        let staging = root.join(".staging");
        fs::create_dir(&staging).unwrap();
        let journal = TransactionJournal::begin(
            &root,
            "replace-scaffold",
            &destination,
            Some(&staging),
            None,
        )
        .unwrap();
        let victim = root.join("victim.json");
        fs::write(&victim, "untouched").unwrap();
        // A hard link shares the inode on every platform: an in-place truncate
        // would destroy the victim, while an atomic replace only swaps the name.
        fs::remove_file(&journal.path).unwrap();
        fs::hard_link(&victim, &journal.path).unwrap();

        journal.advance("published").unwrap();

        assert_eq!(fs::read_to_string(&victim).unwrap(), "untouched");
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(&journal.path).unwrap()).unwrap();
        assert_eq!(written["phase"], "published");
        // The temporary sibling used for the atomic write is gone.
        let temporaries = fs::read_dir(&root)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp-")
            })
            .count();
        assert_eq!(temporaries, 0);
        fs::remove_dir_all(root).unwrap();
    }
}
