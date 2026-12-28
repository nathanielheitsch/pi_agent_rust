//! Proof of an unchanged JSONL prefix. Keep the vector and its proof together:
//! callers may replace, swap or mutate the public `Session::entries` field.

use super::{
    ContentBlock, EntryBase, PersistenceTimer, SessionEntry, SessionMessage, UserContent,
    open_existing_session_file_for_read,
};
use crate::error::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{BufReader, Read};
use std::path::Path;

/// Session rows. A mutable borrow invalidates any proof, even if the caller
/// edits a nested value without changing the length or the allocation.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionEntries {
    rows: Vec<SessionEntry>,
    #[serde(skip)]
    prefix: Option<Prefix>,
}

impl From<Vec<SessionEntry>> for SessionEntries {
    fn from(rows: Vec<SessionEntry>) -> Self {
        Self { rows, prefix: None }
    }
}

impl std::ops::Deref for SessionEntries {
    type Target = Vec<SessionEntry>;

    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

impl std::ops::DerefMut for SessionEntries {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.prefix = None;
        &mut self.rows
    }
}

impl<'a> IntoIterator for &'a SessionEntries {
    type Item = &'a SessionEntry;
    type IntoIter = std::slice::Iter<'a, SessionEntry>;

    fn into_iter(self) -> Self::IntoIter {
        self.rows.iter()
    }
}

impl IntoIterator for SessionEntries {
    type Item = SessionEntry;
    type IntoIter = std::vec::IntoIter<SessionEntry>;

    fn into_iter(self) -> Self::IntoIter {
        self.rows.into_iter()
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Prefix {
    count: usize,
    bytes: u64,
    digest: [u8; 32],
}

/// Hash the same stream that the parser consumes, including blank lines, CRLF
/// and the header. A second open after parsing could bless a different file.
pub(super) struct Source {
    file: std::fs::File,
    hash: Sha256,
    bytes: u64,
    terminated: bool,
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        if n != 0 {
            self.hash.update(&buf[..n]);
            self.bytes += n as u64;
            self.terminated = buf[n - 1] == b'\n';
        }
        Ok(n)
    }
}

impl Source {
    pub(super) fn open(path: &Path) -> Result<BufReader<Self>> {
        Ok(BufReader::with_capacity(
            64 * 1024,
            Self {
                file: open_existing_session_file_for_read(path)?,
                hash: Sha256::new(),
                bytes: 0,
                terminated: false,
            },
        ))
    }

    pub(super) fn finish(mut self, count: usize, suffix: &[u8]) -> Option<Prefix> {
        if !self.terminated {
            return None;
        }
        self.hash.update(suffix);
        Some(Prefix {
            count,
            bytes: self.bytes + suffix.len() as u64,
            digest: self.hash.finalize().into(),
        })
    }
}

// A JSONL digest alone cannot attest to the contents of an attachment sidecar.
pub(super) fn inline(entry: &SessionEntry) -> bool {
    let SessionEntry::Message(row) = entry else {
        return !matches!(entry, SessionEntry::ContextFold(_));
    };
    let blocks = match &row.message {
        SessionMessage::User {
            content: UserContent::Blocks(blocks),
            ..
        }
        | SessionMessage::ToolResult {
            content: blocks, ..
        } => blocks,
        SessionMessage::Assistant { message } => &message.content,
        _ => return true,
    };
    !blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::Image(_) | ContentBlock::Media(_)))
}

impl SessionEntries {
    pub fn into_vec(self) -> Vec<SessionEntry> {
        self.rows
    }

    pub(super) fn clone_for_session(&self) -> Self {
        Self {
            rows: self.rows.clone(),
            prefix: self.prefix,
        }
    }

    /// Appending messages leaves old rows untouched. The suffix is checked
    /// independently before writing; metadata changes use full reconciliation.
    pub fn push(&mut self, entry: SessionEntry) {
        if !matches!(entry, SessionEntry::Message(_)) {
            self.prefix = None;
        }
        self.rows.push(entry);
    }

    pub(super) fn attest(&mut self, proof: Option<Prefix>) {
        self.prefix = proof.filter(|p| p.count == self.rows.len());
    }

    /// Only a fresh linear suffix can bypass graph reconciliation. Derive
    /// membership and index data from these rows, never from a session whose
    /// public vector may have been replaced.
    pub(super) fn candidate(&self, start: usize) -> Option<Candidate> {
        let prefix = self.prefix.filter(|p| p.count == start)?;
        let (old, new) = self.rows.split_at(start);
        if new.is_empty() {
            return None;
        }
        let mut parent = old.last()?.base_id()?;
        let mut ids = HashSet::with_capacity(new.len());
        for row in new {
            let EntryBase { id, parent_id, .. } = row.base();
            let id = id.as_ref()?;
            if parent_id.as_ref() != Some(parent) || !ids.insert(id) || !inline(row) {
                return None;
            }
            parent = id;
        }
        if old
            .iter()
            .any(|row| row.base_id().is_none_or(|id| ids.contains(id)))
        {
            return None;
        }
        Some(Candidate {
            prefix,
            rows: new.to_vec(),
            stats: crate::session_index::session_stats(self.as_slice()),
            binding: crate::session_workdir::latest_workdir_binding(self).cloned(),
        })
    }
}

pub(super) struct Candidate {
    prefix: Prefix,
    rows: Vec<SessionEntry>,
    stats: (u64, Option<String>),
    binding: Option<SessionEntry>,
}

impl Candidate {
    pub(super) fn try_append(
        self,
        path: &Path,
        root: &Path,
        id: &str,
    ) -> Result<Option<(super::SessionHeader, Option<Prefix>)>> {
        super::validate_jsonl_entries_for_write(&self.rows)?;
        let _append = PersistenceTimer::start("session_jsonl_append");
        let path = super::resolve_session_persistence_path(path)?;
        super::ensure_session_file_writable(&path)?;
        let _lock = super::lock_session_persistence(&path)?;
        let Some((header, source)) = self.verify(&path)? else {
            return Ok(None);
        };
        if header.id != id {
            return Err(crate::error::Error::session(
                "persisted session header ID does not match the in-memory session ID",
            ));
        }
        let mut encoder = super::attachments::EntryEncoder::new(&path);
        let (bytes, cacheable) = super::encode_append(&mut encoder, &self.rows, true)?;
        super::publish_jsonl_append(
            &path,
            root,
            &header,
            self.binding.as_slice(),
            self.stats,
            &encoder,
            &bytes,
        )?;
        let next = if cacheable {
            source.finish(self.prefix.count + self.rows.len(), &bytes)
        } else {
            None
        };
        Ok(Some((header, next)))
    }

    /// Called under the persistence lock, before generation or sidecar changes.
    /// Length can reject a candidate but never authorizes a write.
    fn verify(&self, path: &Path) -> Result<Option<(super::SessionHeader, Source)>> {
        let _timer = PersistenceTimer::start("jsonl_append_open_validate");
        let mut reader = Source::open(path)?;
        if reader.get_ref().file.metadata()?.len() != self.prefix.bytes {
            return Ok(None);
        }
        let header = super::read_append_header(&mut reader)?;
        std::io::copy(&mut reader, &mut std::io::sink())?;
        let source = reader.into_inner();
        let digest: [u8; 32] = source.hash.clone().finalize().into();
        if source.bytes != self.prefix.bytes || digest != self.prefix.digest {
            return Ok(None);
        }
        Ok(Some((header, source)))
    }
}
