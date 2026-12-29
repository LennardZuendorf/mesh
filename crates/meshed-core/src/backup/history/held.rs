use super::{Held, Inventory};
use crate::backup::read::Cursor;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeSeq};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Write},
    sync::Arc,
};

/// An immutable capture report. Independent readers share a private,
/// unlinked file and never share its seek position.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(try_from = "Vec<Held>")]
pub struct HeldList {
    rows: Option<Arc<File>>,
    evidence: Option<[u8; 32]>,
    count: usize,
}

impl HeldList {
    /// Legacy saved reports carry paths and reasons only. Such reports may
    /// be displayed, but a live capture must supply any non-empty proof.
    pub(super) fn bind(mut self, inventory: &Inventory) -> io::Result<Self> {
        self.evidence = self.digest(inventory)?;
        Ok(self)
    }

    fn digest(&self, inventory: &Inventory) -> io::Result<Option<[u8; 32]>> {
        if self.is_empty() {
            return Ok(Some([0; 32]));
        }
        let mut digest = Sha256::new();
        let mut entries = inventory.entries();
        for row in self.iter() {
            let row = row?;
            let entry = loop {
                let entry = entries.next().ok_or_else(super::invalid)??;
                if entry.path >= row.path {
                    break entry;
                }
            };
            if entry.path != row.path {
                return Err(super::invalid());
            }
            let Some(stamp) = entry.held_stamp()? else {
                return Ok(None);
            };
            digest.update(serde_json::to_vec(&row)?);
            digest.update(stamp);
        }
        Ok(Some(digest.finalize().into()))
    }

    pub(super) fn pin(&self) -> io::Result<[u8; 32]> {
        if self.is_empty() {
            Ok([0; 32])
        } else {
            self.evidence.ok_or_else(super::invalid)
        }
    }

    pub(super) fn verify_live(
        &self,
        root: &File,
        policy: &crate::backup::scan::ScanPolicy,
    ) -> io::Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        self.verify(&crate::backup::scan::scan(root, policy)?)
    }

    pub fn verify(&self, inventory: &Inventory) -> io::Result<()> {
        if self.digest(inventory)? != Some(self.pin()?) {
            return Err(super::invalid());
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = io::Result<Held>> {
        let mut reader = self
            .rows
            .as_ref()
            .map(|file| BufReader::new(Cursor(file, 0)));
        let mut line = Vec::new();
        (0..self.count).map(move |_| {
            line.clear();
            reader
                .as_mut()
                .ok_or_else(super::invalid)?
                .read_until(b'\n', &mut line)?;
            Ok(serde_json::from_slice(&line)?)
        })
    }
}

// Save records from earlier versions used an inline array. The daemon
// bounds those inputs before decoding and now stores an empty array.
impl TryFrom<Vec<Held>> for HeldList {
    type Error = io::Error;
    fn try_from(entries: Vec<Held>) -> io::Result<Self> {
        let mut writer = HeldWriter::default();
        for entry in entries {
            writer.push(entry)?;
        }
        writer.finish()
    }
}

impl Serialize for HeldList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for entry in self.iter() {
            seq.serialize_element(&entry.map_err(serde::ser::Error::custom)?)?;
        }
        seq.end()
    }
}

#[derive(Default)]
pub(super) struct HeldWriter {
    rows: Option<BufWriter<File>>,
    count: usize,
}

impl HeldWriter {
    pub(super) fn push(&mut self, entry: Held) -> io::Result<()> {
        let out = match &mut self.rows {
            Some(out) => out,
            None => self.rows.insert(BufWriter::new(tempfile::tempfile()?)),
        };
        serde_json::to_writer(&mut *out, &entry)?;
        out.write_all(b"\n")?;
        self.count += 1;
        Ok(())
    }

    pub(super) fn finish(self) -> io::Result<HeldList> {
        Ok(HeldList {
            evidence: None,
            rows: self
                .rows
                .map(BufWriter::into_inner)
                .transpose()?
                .map(Arc::new),
            count: self.count,
        })
    }
}
