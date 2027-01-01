//! JSON import/export functionality
//! Matches web app export format

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chrono::{DateTime, Utc};
use regex::{Captures, Regex};
use rusqlite::Connection;
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::Path;

use crate::{
    db::Database,
    models::{validation::is_uuid, Attachment, ColorDefinition, Note},
    repository::{atomically, attachment::AttachmentRepository, History, NoteRepository, SettingsRepository},
    ui::regex,
};

/// Export format (matches web app)
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportData {
    pub version: String,
    #[serde(rename = "exportDate")]
    pub export_date: String,
    pub notes: Vec<ExportNote>,
    /// Category names and tag colours, which saved searches depend on
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<ExportSettings>,
}

/// The settings an export carries, in the web's shape
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ExportSettings {
    #[serde(rename = "colorPalette", default, skip_serializing_if = "Option::is_none")]
    pub color_palette: Option<HashMap<String, ExportColour>>,
    #[serde(rename = "tagColors", default, skip_serializing_if = "Option::is_none")]
    pub tag_colors: Option<HashMap<String, String>>,
}

/// A colour of the palette: its hex values and the name of its category
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportColour {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark: Option<String>,
    #[serde(rename = "displayName", default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// This vault's category names (readable) and tag colours, for an export. None when the
/// vault has set neither, as the web leaves them out then.
pub fn export_settings(conn: &rusqlite::Connection, key: &[u8; 32]) -> Result<Option<ExportSettings>> {
    let settings = SettingsRepository::new(conn).get_with_key(Some(key))?;
    if settings.color_palette.is_none() && settings.tag_colors.is_none() {
        return Ok(None);
    }
    let color_palette = settings.color_palette.map(|palette| {
        palette.into_iter()
            .map(|(colour, definition)| (colour, ExportColour {
                light: Some(definition.light),
                dark: Some(definition.dark),
                display_name: definition.display_name,
            }))
            .collect()
    });
    Ok(Some(ExportSettings { color_palette, tag_colors: settings.tag_colors }))
}

/// Take a file's category names and tag colours. The file speaks for what it holds: a
/// colour it lists gets the file's name (or none), keeping this vault's hex values; a
/// colour this vault doesn't have is added if the file gives its hex values. A tag the
/// file gives a colour gets it. Everything else stays as it was.
fn import_settings(conn: &rusqlite::Connection, imported: ExportSettings, key: &[u8; 32]) -> Result<()> {
    let repo = SettingsRepository::new(conn);
    let mut settings = repo.get_with_key(Some(key))?;

    if let Some(colours) = imported.color_palette {
        let mut palette = settings.get_color_palette();
        for (colour, entry) in colours {
            let name = entry.display_name.map(|name| name.trim().to_string()).filter(|name| !name.is_empty());
            match (palette.get_mut(&colour), entry.light, entry.dark) {
                (Some(definition), _, _) => definition.display_name = name,
                (None, Some(light), Some(dark)) => {
                    palette.insert(colour, ColorDefinition { light, dark, display_name: name });
                }
                (None, _, _) => tracing::warn!("Colour {colour} in the file has no hex values, so it isn't added"),
            }
        }
        settings.color_palette = Some(palette);
    }

    if let Some(tag_colours) = imported.tag_colors {
        let mut tags = settings.tag_colors.take().unwrap_or_default();
        for (tag, colour) in tag_colours {
            // Tags are looked up by their lowercase name
            tags.insert(tag.to_lowercase(), colour);
        }
        settings.tag_colors = (!tags.is_empty()).then_some(tags);
    }

    repo.update_with_key(&settings, Some(key))
}

/// An id from a file, which may come from anywhere: anything but a UUID counts as absent.
fn uuid_or_none<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(id) if is_uuid(&id) => Some(id),
        _ => None,
    })
}

/// An attachment in an export, with its contents
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportAttachment {
    /// What references in the note's text call it. Older exports have none.
    #[serde(default, deserialize_with = "uuid_or_none", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub filename: String,
    #[serde(rename = "mimeType", default)]
    pub mime_type: String,
    /// Base64 of the file
    pub data: String,
}

/// Exported note (decrypted)
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportNote {
    pub id: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "modifiedAt")]
    pub modified_at: String,
    pub content: String,
    pub tags: Vec<String>,
    #[serde(default)]
    pub attachments: Vec<ExportAttachment>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub locked: bool,
    /// Older exports and other clients' have no such field, and hold no deleted notes
    #[serde(default)]
    pub deleted: bool,
    #[serde(rename = "deletedAt", default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    #[serde(rename = "wordWrap")]
    pub word_wrap: Option<bool>,
    #[serde(rename = "syntaxLanguage")]
    pub syntax_language: Option<String>,
    pub color: Option<String>,
}

/// A note in export form, attachments included. An attachment whose file isn't on this
/// device can't be included, and doesn't stop the export.
pub fn export_note(note: &Note, attachments: &AttachmentRepository<'_>, key: &[u8; 32]) -> ExportNote {
    let attachments = note.attachments.iter()
        .filter_map(|attachment| match attachments.get(&attachment.id, key) {
            Ok(Some((_, _, _, data))) => Some(ExportAttachment {
                id: Some(attachment.id.clone()),
                filename: attachment.filename.clone(),
                mime_type: attachment.mime_type.clone(),
                data: BASE64.encode(data),
            }),
            Ok(None) => {
                tracing::warn!("Attachment {} has no file here, so it isn't in the export", attachment.id);
                None
            }
            Err(e) => {
                tracing::warn!("Attachment {} couldn't be read for export: {e}", attachment.id);
                None
            }
        })
        .collect();

    ExportNote {
        id: note.id.clone(),
        created_at: note.created_at.to_rfc3339(),
        modified_at: note.modified_at.to_rfc3339(),
        content: note.content.clone(),
        tags: note.tags.clone(),
        attachments,
        pinned: note.pinned,
        archived: note.archived,
        locked: note.locked,
        deleted: note.deleted,
        deleted_at: note.deleted_at.map(|at| at.to_rfc3339()),
        word_wrap: Some(note.word_wrap),
        syntax_language: Some(note.syntax_name()),
        color: note.color.clone(),
    }
}

/// An export would have replaced a file, and nobody has said it may.
#[derive(Debug, thiserror::Error)]
#[error("{}", t!("export.file_exists"))]
pub struct ExportFileExists;

/// Write a decrypted export, readable by this user alone.
///
/// The file only appears under its name once it's complete. A file already there stays,
/// unless `overwrite` says otherwise, and then it's replaced rather than rewritten, or it
/// would keep whatever permissions it had.
pub fn write_private(path: &Path, contents: &[u8], overwrite: bool) -> Result<()> {
    write_private_with(path, overwrite, |file| {
        file.write_all(contents).context("Failed to write export file")
    })
}

/// [`write_private`] for contents that are written a piece at a time, such as a backup,
/// which can be far larger than is worth holding in memory twice.
pub fn write_private_with(
    path: &Path,
    overwrite: bool,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    if !overwrite && path.exists() {
        return Err(ExportFileExists.into());
    }

    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };

    // A temporary file is private from the moment it exists
    let mut file = tempfile::NamedTempFile::new_in(folder).context("Failed to create export file")?;
    write(file.as_file_mut())?;
    file.as_file_mut().flush().context("Failed to write export file")?;

    let placed = if overwrite { file.persist(path) } else { file.persist_noclobber(path) };
    match placed {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Err(ExportFileExists.into()),
        Err(e) => Err(e.error).context("Failed to create export file"),
    }
}

/// Export notes to JSON file
pub fn export_notes<P: AsRef<Path>>(
    db: &Database,
    key: &[u8; 32],
    path: P,
    overwrite: bool,
) -> Result<usize> {
    let repo = NoteRepository::new(db.connection());
    let attachments = AttachmentRepository::new(db.connection());

    // Load all notes (including deleted for complete backup)
    let notes = repo.list(true, key)?;

    // Convert to export format
    let export_notes: Vec<ExportNote> = notes.iter()
        .map(|note| export_note(note, &attachments, key))
        .collect();

    let export_data = ExportData {
        version: "1.0".to_string(),
        export_date: Utc::now().to_rfc3339(),
        notes: export_notes,
        settings: export_settings(db.connection(), key)?,
    };

    // Write to file
    let json = serde_json::to_vec_pretty(&export_data).context("Failed to write JSON")?;
    write_private(path.as_ref(), &json, overwrite)?;

    Ok(notes.len())
}

/// What an import does with a note the vault already has. A note it doesn't have is
/// always added.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ImportStrategy {
    /// Take the file's copy if it is newer
    #[default]
    Newer,
    /// Keep the vault's note
    Skip,
    /// Take the file's copy, whatever its date
    Replace,
    /// Keep both: the file's copy is added under a new id
    Merge,
}

/// What an import did with the notes in a file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ImportSummary {
    /// Notes this vault didn't have
    pub created: usize,
    /// Notes the file held a newer copy of
    pub updated: usize,
    /// Notes this vault already had, at least as new as the file's
    pub skipped: usize,
    /// Entries that couldn't be used, and attachments that couldn't be stored
    pub failed: usize,
    /// Entries from the recycle bin, which are never imported
    pub binned: usize,
}

/// The target of a link, image or `[label]:` definition that points at an attachment.
/// The same pattern as the web's `rewriteAttachmentReferences`.
fn attachment_target() -> &'static Regex {
    regex!(r#"(?m)(\]\(\s*<?|^[ \t>]*\[(?:\\.|[^\\\]\n])+\]:[ \t]*<?)attachment:([^\s<>()"']+)"#)
}

#[cfg(test)]
thread_local! {
    /// How often this thread has looked at a reference, so a test can tell that the work
    /// grows with the text and not with the text times the attachments
    static REFERENCE_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_reference_step() {
    #[cfg(test)]
    REFERENCE_STEPS.with(|steps| steps.set(steps.get() + 1));
}

/// Length of a UUID written without hyphens
const UNHYPHENATED_LENGTH: usize = 32;

/// Every id a note's text may refer to an attachment by: each reference as written, and
/// what would be the id if it's one without hyphens, which anything may follow.
fn referenced_ids(content: &str) -> HashSet<&str> {
    let mut ids = HashSet::new();
    for found in attachment_target().captures_iter(content) {
        count_reference_step();
        let reference = found.get(2).expect("the group isn't optional").as_str();
        ids.insert(reference);
        ids.extend(reference.get(..UNHYPHENATED_LENGTH));
    }
    ids
}

/// Point attachment references in a note's text at new ids, given by old id. A reference
/// is the id itself, or the id without hyphens and then anything, such as ".png", and it
/// keeps the form it was written in. Any other reference stays as written, and so does an
/// id that isn't a link's target.
pub fn rewrite_attachment_references(content: &str, new_ids: &HashMap<String, String>) -> String {
    let unhyphenated: HashMap<String, String> = new_ids.iter()
        .map(|(old, new)| (old.replace('-', ""), new.replace('-', "")))
        .collect();
    let repoint = |reference: &str| {
        count_reference_step();
        if let Some(new) = new_ids.get(reference) {
            return Some(new.clone());
        }
        let (id, suffix) = reference.split_at_checked(UNHYPHENATED_LENGTH)?;
        Some(format!("{}{suffix}", unhyphenated.get(id)?))
    };

    attachment_target()
        .replace_all(content, |found: &Captures| match repoint(&found[2]) {
            Some(reference) => format!("{}attachment:{reference}", &found[1]),
            None => found[0].to_string(),
        })
        .into_owned()
}

/// Store an imported note's attachments under new ids, returning what was stored, the new
/// id for each of the file's, and how many couldn't be stored. New ids because the file's
/// aren't known to be unique here. If the file repeats an id, the first one stored has it.
fn store_attachments(
    repo: &AttachmentRepository<'_>,
    attachments: &[ExportAttachment],
    key: &[u8; 32],
) -> (Vec<Attachment>, HashMap<String, String>, usize) {
    let mut stored = Vec::new();
    let mut new_ids = HashMap::new();
    let mut failed = 0;

    for attachment in attachments {
        let id = uuid::Uuid::new_v4().to_string();
        let mime_type = if attachment.mime_type.is_empty() {
            "application/octet-stream"
        } else {
            attachment.mime_type.as_str()
        };

        let saved = BASE64.decode(&attachment.data).map_err(anyhow::Error::from).and_then(|data| {
            let size = data.len() as i64;
            repo.store(&id, &attachment.filename, mime_type, size, &data, key).map(|_| size)
        });

        match saved {
            Ok(size) => {
                if let Some(old_id) = &attachment.id {
                    new_ids.entry(old_id.clone()).or_insert_with(|| id.clone());
                }
                stored.push(Attachment {
                    id: id.clone(),
                    filename: attachment.filename.clone(),
                    mime_type: mime_type.to_string(),
                    size,
                    data: id,
                    thumbnail_data: None,
                });
            }
            Err(e) => {
                tracing::warn!("Skipping an attachment that couldn't be imported: {e}");
                failed += 1;
            }
        }
    }

    (stored, new_ids, failed)
}

/// Store the attachments that a file's text for a note refers to and the vault's copy of
/// the note lacks. Returns the same as [`store_attachments`].
///
/// One the note holds under another id, as after an earlier import, isn't stored again:
/// its references go to the one that's there.
fn store_referenced(
    repo: &AttachmentRepository<'_>,
    local: &[Attachment],
    imported: &ExportNote,
    key: &[u8; 32],
) -> (Vec<Attachment>, HashMap<String, String>, usize) {
    let mut stored = Vec::new();
    let mut new_ids = HashMap::new();
    let mut failed = 0;
    let referenced = referenced_ids(&imported.content);
    let local_ids: HashSet<&str> = local.iter().map(|a| a.id.as_str()).collect();

    for attachment in &imported.attachments {
        let Some(id) = &attachment.id else { continue };
        let is_referenced = referenced.contains(id.as_str()) || referenced.contains(id.replace('-', "").as_str());
        if new_ids.contains_key(id) || local_ids.contains(id.as_str()) || !is_referenced {
            continue;
        }

        let held = BASE64.decode(&attachment.data).ok().and_then(|data| {
            local.iter().find(|a| {
                a.filename == attachment.filename
                    && a.size == data.len() as i64
                    && matches!(repo.get(&a.id, key), Ok(Some((_, _, _, held))) if held == data)
            })
        });
        if let Some(held) = held {
            new_ids.insert(id.clone(), held.id.clone());
            continue;
        }

        let (added, ids, failures) = store_attachments(repo, std::slice::from_ref(attachment), key);
        stored.extend(added);
        new_ids.extend(ids);
        failed += failures;
    }

    (stored, new_ids, failed)
}

/// Bring a note this vault already has up to date with a newer copy from a file.
///
/// The file only speaks for what it holds. Attachments stay, because an export may have
/// none of them, and so does being in the bin, which a file saying nothing doesn't undo.
/// The caller adds the files the new text refers to, with [`store_referenced`].
fn update_from_file(local: &mut Note, imported: ExportNote, modified_at: DateTime<Utc>) {
    local.modified_at = modified_at;
    local.content = imported.content;
    local.tags = imported.tags;
    local.pinned = imported.pinned;
    local.archived = imported.archived;
    local.locked = imported.locked;
    local.word_wrap = imported.word_wrap.unwrap_or(local.word_wrap);
    if let Some(name) = imported.syntax_language {
        local.set_syntax_name(&name);
    }
    local.color = imported.color;
    local.version += 1;
}

/// Add one note from a file to a vault that doesn't have it.
fn create_from_file(
    repo: &NoteRepository<'_>,
    attachments: &AttachmentRepository<'_>,
    imported: ExportNote,
    id: String,
    timestamps: (DateTime<Utc>, DateTime<Utc>),
    key: &[u8; 32],
) -> Result<usize> {
    let (created_at, modified_at) = timestamps;
    let (stored, new_ids, failed) = store_attachments(attachments, &imported.attachments, key);

    let mut note = Note::new(rewrite_attachment_references(&imported.content, &new_ids));
    note.id = id;
    note.created_at = created_at;
    note.modified_at = modified_at;
    note.tags = imported.tags;
    note.attachments = stored;
    note.pinned = imported.pinned;
    note.archived = imported.archived;
    note.locked = imported.locked;
    note.word_wrap = imported.word_wrap.unwrap_or(true);
    if let Some(name) = imported.syntax_language {
        note.set_syntax_name(&name);
    }
    note.color = imported.color;
    // The server may know this note, and the file can't speak for its whole list
    note.attachments_complete = false;
    // Previews can render, and a file can come from anywhere
    note.show_preview = Some(false);

    repo.create(&note, key)?;
    Ok(failed)
}

/// Import notes from JSON file.
///
/// A note the vault already has is dealt with as `strategy` says, and an entry from the
/// bin (`deleted: true`) is skipped, as every client does. It all goes in one
/// transaction, so a failure partway through leaves the vault as it was.
pub fn import_notes<P: AsRef<Path>>(
    db: &Database,
    key: &[u8; 32],
    path: P,
    strategy: ImportStrategy,
) -> Result<ImportSummary> {
    let file = File::open(path.as_ref())
        .context("Failed to open import file")?;
    let reader = BufReader::new(file);

    let export_data: ExportData = serde_json::from_reader(reader)
        .context("Failed to parse JSON")?;

    atomically(db.connection(), || store_import(db.connection(), key, export_data, strategy))
}

fn store_import(conn: &Connection, key: &[u8; 32], export_data: ExportData, strategy: ImportStrategy) -> Result<ImportSummary> {
    let repo = NoteRepository::new(conn);
    let attachments = AttachmentRepository::new(conn);
    let mut summary = ImportSummary::default();

    if let Some(settings) = export_data.settings {
        import_settings(conn, settings, key)?;
    }

    for mut imported in export_data.notes {
        // A note from someone's bin is not brought back, by this or any other client
        if imported.deleted {
            summary.binned += 1;
            continue;
        }

        // The file may come from anywhere. An id that isn't one gets replaced.
        let id = if is_uuid(&imported.id) {
            imported.id.clone()
        } else {
            uuid::Uuid::new_v4().to_string()
        };

        let (Ok(created_at), Ok(modified_at)) = (
            imported.created_at.parse::<DateTime<Utc>>(),
            imported.modified_at.parse::<DateTime<Utc>>(),
        ) else {
            summary.failed += 1;
            continue;
        };

        match repo.get(&id, key) {
            Ok(Some(local)) => match strategy {
                ImportStrategy::Skip => summary.skipped += 1,
                ImportStrategy::Newer if local.modified_at >= modified_at => summary.skipped += 1,
                ImportStrategy::Newer | ImportStrategy::Replace => {
                    let (stored, new_ids, failed) = store_referenced(&attachments, &local.attachments, &imported, key);
                    imported.content = rewrite_attachment_references(&imported.content, &new_ids);
                    summary.failed += failed;
                    repo.change(&local, key, History::KeepReplaced, |note| {
                        update_from_file(note, imported, modified_at);
                        note.attachments.extend(stored);
                        Ok(())
                    })?;
                    summary.updated += 1;
                }
                ImportStrategy::Merge => {
                    let new_id = uuid::Uuid::new_v4().to_string();
                    summary.failed += create_from_file(&repo, &attachments, imported, new_id, (created_at, modified_at), key)?;
                    summary.created += 1;
                }
            },
            Ok(None) => {
                summary.failed += create_from_file(&repo, &attachments, imported, id, (created_at, modified_at), key)?;
                summary.created += 1;
            }
            // The row is there but unreadable, so replacing it could lose a note
            Err(e) => {
                tracing::warn!("Skipping note {id}, which this vault has but can't read: {e}");
                summary.failed += 1;
            }
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::CryptoService;
    use tempfile::NamedTempFile;

    /// Get test password from environment variable or use default.
    /// Set JOTTERY_TEST_PASSWORD env var to override.
    fn test_password() -> String {
        static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        PASSWORD
            .get_or_init(|| {
                std::env::var("JOTTERY_TEST_PASSWORD")
                    .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
            })
            .clone()
    }

    #[test]
    fn test_export_import_roundtrip() {
        let password = test_password();
        let crypto = CryptoService::new();
        let salt = crypto.generate_salt();
        let key = crypto.derive_key(&password, &salt, 100_000).unwrap();

        // Create temporary database
        let db = Database::in_memory(&password).unwrap();
        let repo = NoteRepository::new(db.connection());

        // Create test notes
        let note1 = Note::new("Test note 1".to_string());
        let note2 = Note::new("Test note 2".to_string());

        repo.create(&note1, &key).unwrap();
        repo.create(&note2, &key).unwrap();

        // Export
        let export_file = NamedTempFile::new().unwrap();
        let count = export_notes(&db, &key, export_file.path(), true).unwrap();
        assert_eq!(count, 2);

        // Create new database and import
        let db2 = Database::in_memory(&password).unwrap();
        let imported = import_notes(&db2, &key, export_file.path(), ImportStrategy::Newer).unwrap();
        assert_eq!(imported.created, 2);

        // Verify
        let repo2 = NoteRepository::new(db2.connection());
        let notes = repo2.list(false, &key).unwrap();
        assert_eq!(notes.len(), 2);
    }

    /// A vault with one note, its key, and a file to import from.
    fn vault_with(note: &Note) -> (Database, [u8; 32]) {
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        NoteRepository::new(db.connection()).create(note, &key).unwrap();
        (db, key)
    }

    fn file_holding(notes: serde_json::Value) -> NamedTempFile {
        let file = NamedTempFile::new().unwrap();
        let data = serde_json::json!({ "version": "1.0", "exportDate": "2026-01-01T00:00:00Z", "notes": notes });
        std::fs::write(file.path(), data.to_string()).unwrap();
        file
    }

    fn exported(note: &Note, content: &str, modified_at: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "id": note.id,
            "createdAt": note.created_at.to_rfc3339(),
            "modifiedAt": modified_at.to_rfc3339(),
            "content": content,
            "tags": [],
            "pinned": false,
        })
    }

    #[test]
    fn an_older_copy_in_a_file_does_not_replace_a_newer_note() {
        let note = Note::new("Written today".to_string());
        let (db, key) = vault_with(&note);
        let file = file_holding(serde_json::json!([exported(&note, "Last year's text", note.modified_at - chrono::Duration::days(365))]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { skipped: 1, ..Default::default() });
        let kept = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(kept.content, "Written today");
    }

    #[test]
    fn a_newer_copy_in_a_file_keeps_the_notes_attachments() {
        let mut note = Note::new("Has a file".to_string());
        note.attachments.push(Attachment {
            id: uuid::Uuid::new_v4().to_string(),
            filename: "keep.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size: 3,
            data: String::new(),
            thumbnail_data: None,
        });
        let (db, key) = vault_with(&note);
        let file = file_holding(serde_json::json!([exported(&note, "Edited", note.modified_at + chrono::Duration::days(1))]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { updated: 1, ..Default::default() });
        let updated = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(updated.content, "Edited");
        assert_eq!(updated.attachments.len(), 1);
    }

    #[test]
    fn a_newer_copy_in_a_file_leaves_a_note_in_the_bin() {
        let mut note = Note::new("Binned".to_string());
        note.deleted = true;
        note.deleted_at = Some(Utc::now());
        let (db, key) = vault_with(&note);
        let file = file_holding(serde_json::json!([exported(&note, "Edited", note.modified_at + chrono::Duration::days(1))]));

        import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        let updated = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert!(updated.deleted);
        assert!(updated.deleted_at.is_some());
    }

    #[test]
    fn a_new_note_brings_its_attachments() {
        let note = Note::new("Elsewhere".to_string());
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let mut entry = exported(&note, "From a file", note.modified_at);
        entry["attachments"] = serde_json::json!([
            { "filename": "hello.txt", "mimeType": "text/plain", "data": BASE64.encode("hello") },
            { "filename": "broken.txt", "mimeType": "text/plain", "data": "!!! not base64 !!!" },
        ]);
        let file = file_holding(serde_json::json!([entry]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { created: 1, failed: 1, ..Default::default() });
        let stored = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(stored.attachments.len(), 1);
        let (_, _, _, data) = AttachmentRepository::new(db.connection())
            .get(&stored.attachments[0].id, &key).unwrap().unwrap();
        assert_eq!(data, b"hello");
    }

    #[test]
    fn exporting_and_importing_keeps_attachments() {
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let attachment_id = uuid::Uuid::new_v4().to_string();
        let mut note = Note::new("With a file".to_string());
        note.attachments.push(Attachment {
            id: attachment_id.clone(),
            filename: "keep.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size: 3,
            data: attachment_id.clone(),
            thumbnail_data: None,
        });
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        AttachmentRepository::new(db.connection())
            .store(&attachment_id, "keep.txt", "text/plain", 3, b"abc", &key)
            .unwrap();

        let file = NamedTempFile::new().unwrap();
        export_notes(&db, &key, file.path(), true).unwrap();

        let other = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        import_notes(&other, &key, file.path(), ImportStrategy::Newer).unwrap();

        let imported = NoteRepository::new(other.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(imported.attachments[0].filename, "keep.txt");
    }

    /// Every client skips a binned entry, so a file can't bring the bin back to life
    #[test]
    fn an_entry_from_the_bin_is_skipped() {
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let binned = Note::new("Binned".to_string());
        let mut entry = exported(&binned, "Binned", binned.modified_at);
        entry["deleted"] = serde_json::json!(true);
        entry["deletedAt"] = serde_json::json!(binned.modified_at.to_rfc3339());
        let live = Note::new("Live".to_string());
        let file = file_holding(serde_json::json!([entry, exported(&live, "Live", live.modified_at)]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { created: 1, binned: 1, ..Default::default() });
        let repo = NoteRepository::new(db.connection());
        assert!(repo.get(&binned.id, &key).unwrap().is_none());
        assert!(repo.get(&live.id, &key).unwrap().is_some());
    }

    /// Nor can it replace a note this vault has
    #[test]
    fn a_newer_binned_copy_in_a_file_leaves_the_note_alone() {
        let note = Note::new("Still here".to_string());
        let (db, key) = vault_with(&note);
        let mut entry = exported(&note, "Binned elsewhere", note.modified_at + chrono::Duration::days(1));
        entry["deleted"] = serde_json::json!(true);
        let file = file_holding(serde_json::json!([entry]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { binned: 1, ..Default::default() });
        let kept = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(kept.content, "Still here");
        assert!(!kept.deleted);
    }

    /// What each strategy does with a note the vault has, given an older and a newer copy
    fn import_with(strategy: ImportStrategy, days: i64) -> (ImportSummary, Vec<Note>) {
        let note = Note::new("In the vault".to_string());
        let (db, key) = vault_with(&note);
        let file = file_holding(serde_json::json!([exported(&note, "From the file", note.modified_at + chrono::Duration::days(days))]));

        let summary = import_notes(&db, &key, file.path(), strategy).unwrap();
        let mut notes = NoteRepository::new(db.connection()).list(false, &key).unwrap();
        notes.sort_by_key(|n| n.content.clone());
        (summary, notes)
    }

    #[test]
    fn skip_leaves_a_note_the_vault_has_even_for_a_newer_copy() {
        let (summary, notes) = import_with(ImportStrategy::Skip, 1);
        assert_eq!(summary, ImportSummary { skipped: 1, ..Default::default() });
        assert_eq!(notes.iter().map(|n| n.content.as_str()).collect::<Vec<_>>(), ["In the vault"]);
    }

    #[test]
    fn replace_takes_the_files_copy_even_when_it_is_older() {
        let (summary, notes) = import_with(ImportStrategy::Replace, -1);
        assert_eq!(summary, ImportSummary { updated: 1, ..Default::default() });
        assert_eq!(notes.iter().map(|n| n.content.as_str()).collect::<Vec<_>>(), ["From the file"]);
    }

    #[test]
    fn merge_keeps_both_with_the_files_copy_under_a_new_id() {
        let (summary, notes) = import_with(ImportStrategy::Merge, -1);
        assert_eq!(summary, ImportSummary { created: 1, ..Default::default() });
        assert_eq!(notes.iter().map(|n| n.content.as_str()).collect::<Vec<_>>(), ["From the file", "In the vault"]);
        assert_ne!(notes[0].id, notes[1].id);
    }

    /// Category names and tag colours as the web writes them in an export
    fn web_shaped_file() -> NamedTempFile {
        let file = NamedTempFile::new().unwrap();
        let data = serde_json::json!({
            "version": "1.0",
            "exportDate": "2026-01-01T00:00:00Z",
            "notes": [],
            "settings": {
                "colorPalette": {
                    "red": { "light": "#FFE5E5", "dark": "#5C1A1A", "displayName": "Urgent" },
                    "blue": { "light": "#E5F0FF", "dark": "#1A3A5C" },
                    "teal": { "light": "#E0FFFF", "dark": "#1A4D4D", "displayName": "Ocean" }
                },
                "tagColors": { "Finance": "orange" }
            },
            "skipped": { "notes": 0, "attachments": 0 }
        });
        std::fs::write(file.path(), data.to_string()).unwrap();
        file
    }

    #[test]
    fn a_web_export_brings_its_category_names_and_tag_colours() {
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let repo = crate::repository::SettingsRepository::new(db.connection());
        let mut settings = repo.get_with_key(Some(&key)).unwrap();
        let mut palette = settings.get_color_palette();
        palette.get_mut("blue").unwrap().display_name = Some("Work".to_string());
        settings.color_palette = Some(palette);
        settings.tag_colors = Some([("home".to_string(), "green".to_string())].into());
        repo.update_with_key(&settings, Some(&key)).unwrap();

        import_notes(&db, &key, web_shaped_file().path(), ImportStrategy::Newer).unwrap();

        let settings = repo.get_with_key(Some(&key)).unwrap();
        let palette = settings.get_color_palette();
        assert_eq!(palette["red"].display_name.as_deref(), Some("Urgent"));
        // The file names blue without a name, so it has none
        assert_eq!(palette["blue"].display_name, None);
        assert_eq!(palette["teal"].display_name.as_deref(), Some("Ocean"));
        assert_eq!(settings.get_tag_color("finance").as_deref(), Some("orange"));
        assert_eq!(settings.get_tag_color("home").as_deref(), Some("green"));
        assert_eq!(settings.get_color_key_by_display_name("urgent").as_deref(), Some("red"));
    }

    #[test]
    fn category_names_and_tag_colours_survive_an_export_and_import() {
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        import_notes(&db, &key, web_shaped_file().path(), ImportStrategy::Newer).unwrap();

        let file = NamedTempFile::new().unwrap();
        export_notes(&db, &key, file.path(), true).unwrap();

        // The file holds the names as the web writes them: readable, under settings
        let written: serde_json::Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
        assert_eq!(written["settings"]["colorPalette"]["red"]["displayName"], "Urgent");
        assert_eq!(written["settings"]["colorPalette"]["red"]["light"], "#FFE5E5");
        assert_eq!(written["settings"]["tagColors"]["finance"], "orange");

        let other = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        import_notes(&other, &key, file.path(), ImportStrategy::Newer).unwrap();
        let settings = crate::repository::SettingsRepository::new(other.connection()).get_with_key(Some(&key)).unwrap();
        assert_eq!(settings.get_color_palette()["red"].display_name.as_deref(), Some("Urgent"));
        assert_eq!(settings.get_tag_color("finance").as_deref(), Some("orange"));
    }

    #[test]
    fn an_entry_that_cannot_be_used_costs_that_entry() {
        let note = Note::new("Good".to_string());
        let mut bad_date = exported(&Note::new("Bad".to_string()), "Bad", note.modified_at);
        bad_date["modifiedAt"] = serde_json::json!("not a date");
        let mut odd_id = exported(&Note::new("Odd".to_string()), "Odd id", note.modified_at);
        odd_id["id"] = serde_json::json!("../../note");
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let file = file_holding(serde_json::json!([bad_date, exported(&note, "Good", note.modified_at), odd_id]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { created: 2, failed: 1, ..Default::default() });
        let stored = NoteRepository::new(db.connection()).list(true, &key).unwrap();
        assert!(stored.iter().all(|note| is_uuid(&note.id)));
    }

    /// One transaction: nothing stays behind if the import can't finish.
    #[test]
    fn a_failed_import_changes_nothing() {
        let note = Note::new("Good".to_string());
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let second = Note::new("Second".to_string());
        let file = file_holding(serde_json::json!([
            exported(&note, "Good", note.modified_at),
            exported(&second, "Second", note.modified_at),
        ]));

        // Make the second write impossible, after the first has gone in
        db.connection().execute_batch(
            "CREATE TRIGGER refuse_second AFTER INSERT ON notes
             WHEN (SELECT COUNT(*) FROM notes) > 1
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        ).unwrap();

        assert!(import_notes(&db, &key, file.path(), ImportStrategy::Newer).is_err());
        assert_eq!(NoteRepository::new(db.connection()).count(true).unwrap(), 0);
    }

    #[test]
    #[cfg(unix)]
    fn an_export_is_readable_by_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("export.json");

        write_private(&path, b"decrypted", false).unwrap();

        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn an_export_leaves_a_file_alone_unless_told_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("export.json");
        std::fs::write(&path, "already here").unwrap();

        let error = write_private(&path, b"decrypted", false).unwrap_err();

        assert!(error.is::<ExportFileExists>());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "already here");
    }

    /// Writing over it would keep whatever permissions the old file had.
    #[test]
    #[cfg(unix)]
    fn an_export_that_overwrites_takes_the_loose_permissions_away() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("export.json");
        std::fs::write(&path, "already here").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_private(&path, b"decrypted", true).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"decrypted");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    const STRATEGIES: [ImportStrategy; 4] =
        [ImportStrategy::Newer, ImportStrategy::Skip, ImportStrategy::Replace, ImportStrategy::Merge];

    /// A vault whose one note refers to its file, and that vault's export
    fn vault_with_a_reference() -> (Database, [u8; 32], Note, NamedTempFile) {
        let id = uuid::Uuid::new_v4().to_string();
        let mut note = Note::new(format!("![a](attachment:{id})"));
        note.attachments.push(Attachment {
            id: id.clone(), filename: "a.png".to_string(), mime_type: "image/png".to_string(),
            size: 3, data: id.clone(), thumbnail_data: None,
        });
        let (db, key) = vault_with(&note);
        AttachmentRepository::new(db.connection()).store(&id, "a.png", "image/png", 3, b"png", &key).unwrap();
        let file = NamedTempFile::new().unwrap();
        export_notes(&db, &key, file.path(), true).unwrap();
        (db, key, note, file)
    }

    fn assert_reference_resolves(db: &Database, key: &[u8; 32], note: &Note) {
        assert_eq!(note.attachments.len(), 1);
        let id = &note.attachments[0].id;
        assert_eq!(note.content, format!("![a](attachment:{id})"));
        let (_, _, _, data) = AttachmentRepository::new(db.connection()).get(id, key).unwrap().unwrap();
        assert_eq!(data, b"png");
    }

    #[test]
    fn an_export_names_each_attachments_id() {
        let (_db, _key, note, file) = vault_with_a_reference();
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
        assert_eq!(json["version"], "1.0");
        assert_eq!(json["notes"][0]["attachments"][0]["id"], note.attachments[0].id.as_str());
    }

    #[test]
    fn references_resolve_in_an_empty_vault() {
        for strategy in STRATEGIES {
            let (_source, key, note, file) = vault_with_a_reference();
            let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
            import_notes(&db, &key, file.path(), strategy).unwrap();
            let imported = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
            assert_reference_resolves(&db, &key, &imported);
        }
    }

    #[test]
    fn references_resolve_in_a_vault_with_the_note() {
        for strategy in STRATEGIES {
            let (db, key, _, file) = vault_with_a_reference();
            import_notes(&db, &key, file.path(), strategy).unwrap();
            let notes = NoteRepository::new(db.connection()).list(false, &key).unwrap();
            assert_eq!(notes.len(), if strategy == ImportStrategy::Merge { 2 } else { 1 });
            for note in &notes {
                assert_reference_resolves(&db, &key, note);
            }
        }
    }

    /// The vault's note lost the file, or got it under another id from an earlier import
    #[test]
    fn an_updated_note_gets_the_file_its_new_text_refers_to_once() {
        for strategy in [ImportStrategy::Newer, ImportStrategy::Replace] {
            let (_source, key, note, file) = vault_with_a_reference();
            let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
            let repo = NoteRepository::new(db.connection());
            let mut bare = note.clone();
            bare.content = "No picture".to_string();
            bare.attachments.clear();
            bare.modified_at = note.modified_at - chrono::Duration::days(1);
            repo.create(&bare, &key).unwrap();

            for _ in 0..2 {
                let summary = import_notes(&db, &key, file.path(), strategy).unwrap();
                assert_eq!(summary.failed, 0);
                assert_reference_resolves(&db, &key, &repo.get(&note.id, &key).unwrap().unwrap());
            }
        }
    }

    #[test]
    fn an_unusable_attachment_id_counts_as_absent() {
        for id in [None, Some(serde_json::json!(42)), Some(serde_json::json!("not-a-uuid"))] {
            let note = Note::new(String::new());
            let key = CryptoService::new().generate_master_key();
            let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
            let mut attachment = serde_json::json!({ "filename": "a.png", "mimeType": "image/png", "data": BASE64.encode("png") });
            if let Some(id) = id {
                attachment["id"] = id;
            }
            let mut entry = exported(&note, "![a](attachment:not-a-uuid)", note.modified_at);
            entry["attachments"] = serde_json::json!([attachment]);
            let file = file_holding(serde_json::json!([entry]));

            let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

            assert_eq!(summary, ImportSummary { created: 1, ..Default::default() });
            let stored = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
            assert_eq!(stored.content, "![a](attachment:not-a-uuid)");
            assert_eq!(stored.attachments.len(), 1);
        }
    }

    /// Unusual but valid: the first one stored is the one a reference shows
    #[test]
    fn a_repeated_attachment_id_maps_to_the_first_one_stored() {
        let id = uuid::Uuid::new_v4().to_string();
        let note = Note::new(String::new());
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let mut entry = exported(&note, &format!("![a](attachment:{id})"), note.modified_at);
        entry["attachments"] = serde_json::json!([
            { "id": id, "filename": "a.png", "mimeType": "image/png", "data": BASE64.encode("first") },
            { "id": id, "filename": "a.png", "mimeType": "image/png", "data": BASE64.encode("second") },
        ]);
        let file = file_holding(serde_json::json!([entry]));

        import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        let stored = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        let files: Vec<Vec<u8>> = stored.attachments.iter()
            .map(|a| AttachmentRepository::new(db.connection()).get(&a.id, &key).unwrap().unwrap().3)
            .collect();
        assert_eq!(files, [b"first".to_vec(), b"second".to_vec()]);
        assert_eq!(stored.content, format!("![a](attachment:{})", stored.attachments[0].id));
    }

    #[test]
    fn a_reference_to_another_notes_attachment_is_left_as_written() {
        let (_source, key, a, file) = vault_with_a_reference();
        let b = Note::new(String::new());
        let b_text = format!("![theirs](attachment:{})", a.attachments[0].id);
        let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
        data["notes"].as_array_mut().unwrap().push(exported(&b, &b_text, b.modified_at));
        let file = file_holding(data["notes"].take());
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();

        import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        let repo = NoteRepository::new(db.connection());
        assert_eq!(repo.get(&b.id, &key).unwrap().unwrap().content, b_text);
        assert_reference_resolves(&db, &key, &repo.get(&a.id, &key).unwrap().unwrap());
    }

    const OLD: &str = "1f2e3d4c-5b6a-4798-8a9b-0c1d2e3f4a5b";
    const NEW: &str = "9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d";

    fn rewritten(content: &str) -> String {
        rewrite_attachment_references(content, &HashMap::from([(OLD.to_string(), NEW.to_string())]))
    }

    #[test]
    fn image_link_and_definition_targets_are_rewritten() {
        let text = |id: &str| format!(
            "![a \\[1\\]](attachment:{id})\n[Attachment: b](attachment:{id} \"title\")\n![c](<attachment:{id}>)\n\n[pic]: attachment:{id}\n> [quoted]: <attachment:{id}>",
        );
        assert_eq!(rewritten(&text(OLD)), text(NEW));
    }

    #[test]
    fn an_unhyphenated_reference_keeps_its_form_and_suffix() {
        let text = |id: &str| format!("![a](attachment:{0}.png) ![b](attachment:{0})", id.replace('-', ""));
        assert_eq!(rewritten(&text(OLD)), text(NEW));
    }

    #[test]
    fn an_id_outside_an_attachment_target_is_left_alone() {
        let text = format!("{OLD}\nattachment:{OLD}\n[x](https://example.com/{OLD})\n[attachment:{OLD}](note:abc)");
        assert_eq!(rewritten(&text), text);
    }

    #[test]
    fn an_unknown_id_or_a_filename_is_left_alone() {
        let text = "![a](attachment:00000000-0000-4000-8000-000000000000) [b](attachment:report.pdf)";
        assert_eq!(rewritten(text), text);
    }

    /// A file can hold any number of both, and the vault is locked while it's imported
    #[test]
    fn each_reference_is_looked_at_once_however_many_attachments_there_are() {
        const COUNT: usize = 500;
        let ids: Vec<String> = (0..COUNT).map(|_| uuid::Uuid::new_v4().to_string()).collect();
        // Every other one in the unhyphenated form
        let text = |ids: &[String]| ids.iter().enumerate()
            .map(|(i, id)| if i % 2 == 0 { format!("![a](attachment:{id})\n") } else { format!("![a](attachment:{}.png)\n", id.replace('-', "")) })
            .collect::<String>();
        let note = Note::new("No pictures".to_string());
        let mut entry = exported(&note, &text(&ids), note.modified_at);
        entry["attachments"] = ids.iter().enumerate()
            .map(|(i, id)| serde_json::json!({ "id": id, "filename": format!("{i}.png"), "mimeType": "image/png", "data": BASE64.encode("png") }))
            .collect();
        let file = file_holding(serde_json::json!([entry]));

        // A new note's text is rewritten; an updated one's is also searched for what it refers to
        let (with_note, key) = vault_with(&note);
        let empty = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        for (db, passes) in [(empty, 1), (with_note, 2)] {
            REFERENCE_STEPS.set(0);
            import_notes(&db, &key, file.path(), ImportStrategy::Replace).unwrap();
            assert_eq!(REFERENCE_STEPS.get(), passes * COUNT);

            let stored = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
            let new_ids: Vec<String> = stored.attachments.iter().map(|a| a.id.clone()).collect();
            assert_eq!(new_ids.len(), COUNT);
            assert_eq!(stored.content, text(&new_ids));
        }
    }

    #[test]
    fn a_reference_with_a_character_across_the_ids_end_is_left_alone() {
        let text = format!("![a](attachment:{}é.png)", "a".repeat(31));
        assert_eq!(rewritten(&text), text);
    }
}
